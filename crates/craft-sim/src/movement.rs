use super::*;
use crate::util::*;

/// 近战攻击冷却期间的“保持交战”容差：目标仅因击退/漂移短暂超出攻击距离时原地等待，
/// 避免每个 tick 在“进入射程停步/被击退出射程再追一步”之间高频往返抽搐。
const ATTACK_HOLD_MARGIN: f32 = 0.75;

/// 确定性快速整数哈希器（流场缓存热路径查找）。
#[derive(Default)]
pub(crate) struct FastKeyHasher(u64);

impl Hasher for FastKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0 ^ u64::from(v))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(29);
    }

    fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }
}

pub(crate) type FlowCacheMap = HashMap<(i32, i32), FlowField, BuildHasherDefault<FastKeyHasher>>;

pub(crate) struct SteerResolution {
    pub(crate) moved: bool,
    pub(crate) abandoned: bool,
}

/// 单位移动一步的结果。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SteerOutcome {
    Moved,
    Arrived,
    Blocked,
    Unreachable,
}

/// 骑射风筝决策：后撤 / 原地停步（达到 leash 或后撤受阻）/ 正常执行原指令。
#[derive(Copy, Clone, Debug, PartialEq)]
enum KiteCommand {
    None,
    Retreat(Vec2),
    Hold,
}

/// 动量更新步进预计算参数（按 LOD stride 预先算好，避免热路径逐单位求 exp/除法）。
#[derive(Clone, Copy)]
pub(crate) struct MomentumStep {
    pub(crate) inv_dt: f32,
    pub(crate) alpha: f32,
    pub(crate) stagger_decay: f32,
    pub(crate) cooldown_decay: f32,
}

impl MomentumStep {
    fn for_dt(dt: f32) -> Self {
        Self {
            inv_dt: 1.0 / dt,
            alpha: (dt / (dt + MOMENTUM_TRACK_TIME)).min(1.0),
            stagger_decay: dt / STAGGER_RECOVERY_TIME,
            cooldown_decay: dt,
        }
    }
}

pub(crate) struct AcquireCtx<'a> {
    pub(crate) terrain: &'a dyn TerrainQuery,
    pub(crate) idx: usize,
    pub(crate) cur_target: Option<UnitId>,
    pub(crate) refresh: bool,
    pub(crate) radius: f32,
    pub(crate) tick_index: u64,
    /// 该单位活跃更新序列号（LOD 降频时用于 LOS 刷新相位，stride=1 时等于 tick_index）。
    pub(crate) active_tick: u64,
}

/// 导航网格连通分量标签（按当前 `NavGrid` 缓存的静态拓扑）。
///
/// 用于 O(1) 判断两点是否可达，避免为追逐移动目标反复计算整张流场。
pub(crate) struct NavReach {
    pub(crate) width: usize,
    pub(crate) depth: usize,
    pub(crate) labels: Vec<u32>,
}

impl NavReach {
    pub(crate) fn new(nav: &NavGrid) -> Self {
        let width = nav.width();
        let depth = nav.depth();
        let mut labels = vec![0u32; width.saturating_mul(depth)];
        if width == 0 || depth == 0 {
            return Self {
                width,
                depth,
                labels,
            };
        }
        const DIRS: [(i32, i32); 8] = [
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (1, -1),
            (-1, 1),
            (-1, -1),
        ];
        let mut stack: Vec<(i32, i32)> = Vec::new();
        let mut next_label = 1u32;
        for z in 0..depth {
            for x in 0..width {
                let idx = z * width + x;
                if labels[idx] != 0 || !nav.is_walkable(x as i32, z as i32) {
                    continue;
                }
                let label = next_label;
                next_label = next_label.wrapping_add(1).max(1);
                labels[idx] = label;
                stack.clear();
                stack.push((x as i32, z as i32));
                while let Some((cx, cz)) = stack.pop() {
                    for &(dx, dz) in &DIRS {
                        let nx = cx + dx;
                        let nz = cz + dz;
                        if nx < 0 || nz < 0 || nx >= width as i32 || nz >= depth as i32 {
                            continue;
                        }
                        let nidx = nz as usize * width + nx as usize;
                        if labels[nidx] != 0 {
                            continue;
                        }
                        // 双向均可通行才视为连通，保证判可达结果不依赖遍历方向。
                        if !nav.can_step((cx, cz), (nx, nz)) || !nav.can_step((nx, nz), (cx, cz)) {
                            continue;
                        }
                        labels[nidx] = label;
                        stack.push((nx, nz));
                    }
                }
            }
        }
        Self {
            width,
            depth,
            labels,
        }
    }

    pub(crate) fn label_of(&self, cell: (i32, i32)) -> u32 {
        if cell.0 < 0
            || cell.1 < 0
            || cell.0 as usize >= self.width
            || cell.1 as usize >= self.depth
        {
            return 0;
        }
        self.labels[cell.1 as usize * self.width + cell.0 as usize]
    }

    pub(crate) fn same_component(&self, a: (i32, i32), b: (i32, i32)) -> bool {
        let la = self.label_of(a);
        let lb = self.label_of(b);
        la != 0 && la == lb
    }
}

/// 邻边通行性检查记录：(起点单元, 终点单元, 旧可通行性)。
pub(crate) type NavEdgeCheck = ((i32, i32), (i32, i32), bool);

/// 导航网格 8 邻域偏移（用于增量地形更新的通行关系检查）。
pub(crate) const NAV_EDGE_NEIGHBORS: [(i32, i32); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// 从已算出的流场读取当前单元步进方向；`(可通行, 方向)`。
pub(crate) fn flow_step_from_field(field: &FlowField, cur_cell: (i32, i32)) -> (bool, Vec2) {
    if !field.is_reachable() {
        return (false, Vec2::ZERO);
    }
    if !field.distance_at_cell(cur_cell.0, cur_cell.1).is_finite() {
        return (false, Vec2::ZERO);
    }
    let dir = field.dir_at_cell(cur_cell.0, cur_cell.1);
    if dir.is_finite() && dir.length_squared() > 1e-8 {
        (true, dir)
    } else {
        (true, Vec2::ZERO)
    }
}

/// 判断流场中 `from` 单元的方向是否恰好指向相邻单元 `to`（即路径树使用了该有向边）。
pub(crate) fn flow_points_along_edge(field: &FlowField, from: (i32, i32), to: (i32, i32)) -> bool {
    if !field.is_reachable() {
        return false;
    }
    let dir = field.dir_at_cell(from.0, from.1);
    if dir.length_squared() <= 1e-8 {
        return false;
    }
    let dx = (to.0 - from.0) as f32;
    let dz = (to.1 - from.1) as f32;
    let len = (dx * dx + dz * dz).sqrt();
    if !len.is_finite() || len <= 0.0 {
        return false;
    }
    let expect = Vec2::new(dx / len, dz / len);
    let dot = dir.normalize().dot(expect);
    dot > 0.999
}

/// 汇总附近敌人的最近距离与远离合力方向（用于溃逃选向）。
pub(crate) fn nearby_enemies_summary(
    units: &[Unit],
    candidates: &[u32],
    team: TeamId,
    pos: Vec2,
) -> (Option<(UnitId, f32)>, Vec2) {
    let mut best: Option<(f32, u32)> = None;
    let mut repulse = Vec2::ZERO;
    for &uid in candidates {
        let Some(u) = units.get(uid as usize) else {
            continue;
        };
        if !u.alive || u.team == team || !u.pos.is_finite() {
            continue;
        }
        let dx = pos.x - u.pos.x;
        let dz = pos.y - u.pos.z;
        let d2 = dx * dx + dz * dz;
        if !d2.is_finite() {
            continue;
        }
        let better = match best {
            None => true,
            Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
        };
        if better {
            best = Some((d2, uid));
        }
        let dist = d2.sqrt();
        if dist > 1e-4 {
            repulse += Vec2::new(dx / dist, dz / dist) / (dist + 1.0);
        }
    }
    let nearest = best.map(|(d2, uid)| (UnitId(uid), d2.sqrt()));
    (nearest, repulse)
}

impl SimWorld {
    /// 预计算目标点所在单元共享流场（场景加载后预热，避免首个模拟步集中计算尖峰）。
    pub fn precompute_flow_at(&mut self, point: Vec2) {
        if let Some(cell) = self.resolve_walkable_cell(point, 8)
            && !self.flow_cache.contains_key(&cell)
        {
            if self.flow_cache.len() >= MAX_FLOW_CACHE {
                self.flow_cache.clear();
            }
            let field = FlowField::compute(&self.nav_grid, cell);
            self.flow_cache.insert(cell, field);
        }
    }

    /// 将任意点映射到网格内单元（界外夹到边界单元）。
    pub(crate) fn clamped_cell(&self, point: Vec2) -> Option<(i32, i32)> {
        if !point.is_finite() {
            return None;
        }
        let cs = self.nav_grid.cell_size();
        if !cs.is_finite() || cs <= 0.0 {
            return None;
        }
        let w = self.nav_grid.width();
        let d = self.nav_grid.depth();
        if w == 0 || d == 0 {
            return None;
        }
        let origin = self.nav_grid.origin();
        let fx = ((point.x - origin.x) / cs).floor();
        let fz = ((point.y - origin.y) / cs).floor();
        if !fx.is_finite() || !fz.is_finite() {
            return None;
        }
        Some((
            fx.clamp(0.0, (w - 1) as f32) as i32,
            fz.clamp(0.0, (d - 1) as f32) as i32,
        ))
    }

    /// 从 `origin_cell` 出发按确定性环形扫描找最近的可行走单元。
    pub(crate) fn nearest_walkable_cell(&self, origin_cell: (i32, i32), max_ring: i32) -> Option<(i32, i32)> {
        if self.nav_grid.is_walkable(origin_cell.0, origin_cell.1) {
            return Some(origin_cell);
        }
        let w = self.nav_grid.width() as i32;
        let d = self.nav_grid.depth() as i32;
        if w <= 0 || d <= 0 {
            return None;
        }
        let cx = origin_cell.0.clamp(0, w - 1);
        let cz = origin_cell.1.clamp(0, d - 1);
        if self.nav_grid.is_walkable(cx, cz) {
            return Some((cx, cz));
        }
        for r in 1..=max_ring.max(0) {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs() != r && dz.abs() != r {
                        continue;
                    }
                    let (x, z) = (cx + dx, cz + dz);
                    if x >= 0 && z >= 0 && x < w && z < d && self.nav_grid.is_walkable(x, z) {
                        return Some((x, z));
                    }
                }
            }
        }
        None
    }

    pub(crate) fn resolve_walkable_cell(&self, point: Vec2, max_ring: i32) -> Option<(i32, i32)> {
        let cell = self.clamped_cell(point)?;
        self.nearest_walkable_cell(cell, max_ring)
    }

    pub(crate) fn is_walkable_at(&self, p: Vec2) -> bool {
        match self.nav_grid.world_to_cell(p) {
            Some(cell) => self.nav_grid.is_walkable(cell.0, cell.1),
            None => false,
        }
    }

    /// 生成落点解析：可行走则原样；否则移动到最近可行走单元中心并取其地表高度。
    pub(crate) fn resolve_spawn_position(&self, pos: Vec2) -> (Vec2, f32) {
        let pos = if pos.is_finite() { pos } else { Vec2::ZERO };
        if let Some(cell) = self.nav_grid.world_to_cell(pos)
            && let Some(h) = self.nav_grid.height(cell.0, cell.1)
            && h.is_finite()
        {
            return (pos, h);
        }
        if let Some(cell) = self.resolve_walkable_cell(pos, 64)
            && let Some(h) = self.nav_grid.height(cell.0, cell.1)
            && h.is_finite()
        {
            return (self.nav_grid.cell_center(cell.0, cell.1), h);
        }
        // 网格内完全无可行走单元时的安全兜底。
        (pos, 0.0)
    }

    /// 返回 (目标是否从当前位置可达, 流场方向单位向量)。
    /// 取得（必要时受预算约束计算）目标单元共享流场，并查询所在单元方向。
    /// 返回 `None` 表示本步预算耗尽、暂无法用流场（调用方退回直线/滑动）。
    pub(crate) fn flow_step_at(
        &mut self,
        cell: (i32, i32),
        cur_cell: (i32, i32),
    ) -> Option<(bool, Vec2)> {
        let Self {
            flow_cache,
            nav_grid,
            flow_budget,
            ..
        } = self;
        if let Some(field) = flow_cache.get(&cell) {
            return Some(flow_step_from_field(field, cur_cell));
        }
        if *flow_budget == 0 {
            return None;
        }
        *flow_budget -= 1;
        if flow_cache.len() >= MAX_FLOW_CACHE {
            flow_cache.clear();
        }
        let field = FlowField::compute(nav_grid, cell);
        let result = flow_step_from_field(&field, cur_cell);
        flow_cache.insert(cell, field);
        Some(result)
    }

    pub(crate) fn replan_flow_target(&mut self, point: Vec2) {
        if let Some(cell) = self.resolve_walkable_cell(point, 8) {
            self.flow_cache.remove(&cell);
        }
    }

    /// 将目标点量化到 `block` 格方块中心的规范坐标（用于共享流场目标单元）。
    pub(crate) fn quantized_flow_point(&self, p: Vec2, block: i32) -> Vec2 {
        let block = block.max(1);
        let Some((cx, cz)) = self.nav_grid.world_to_cell(p) else {
            return p;
        };
        let w = self.nav_grid.width() as i32;
        let d = self.nav_grid.depth() as i32;
        if w <= 0 || d <= 0 {
            return p;
        }
        let qx = (cx.div_euclid(block) * block + block / 2).clamp(0, w - 1);
        let qz = (cz.div_euclid(block) * block + block / 2).clamp(0, d - 1);
        let cell = self.nav_grid.cell_size();
        let o = self.nav_grid.origin();
        Vec2::new(o.x + (qx as f32 + 0.5) * cell, o.y + (qz as f32 + 0.5) * cell)
    }

    /// 解析流场目标点所在可通行单元；相同目标点（同队/同部署连续单位）走单条目缓存。
    pub(crate) fn resolve_flow_target_cell(&mut self, point: Vec2) -> Option<(i32, i32)> {
        let key = ((point.x.to_bits() as u64) << 32) | point.y.to_bits() as u64;
        if let Some((cached_key, cell)) = self.goal_cell_cache
            && cached_key == key
        {
            return Some(cell);
        }
        let cell = self.resolve_walkable_cell(point, 8)?;
        self.goal_cell_cache = Some((key, cell));
        Some(cell)
    }

    /// 地形合法移动：目标位置必须在可通行单元，且与当前单元可 `can_step`；
    /// 否则尝试仅 X / 仅 Z 滑动，仍不行则原地不动。
    pub(crate) fn try_move_xz(&self, cur: Vec2, desired: Vec2) -> Vec2 {
        self.try_move_xz_cached(cur, None, desired)
    }

    pub(crate) fn try_move_xz_cached(
        &self,
        cur: Vec2,
        cur_cell: Option<(i32, i32)>,
        desired: Vec2,
    ) -> Vec2 {
        if !cur.is_finite() || !desired.is_finite() {
            return cur;
        }
        let Some(mut cell) = cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)) else {
            return cur;
        };
        if !self.nav_grid.is_walkable(cell.0, cell.1) {
            return cur;
        }
        let delta = desired - cur;
        let dist = delta.length();
        if !dist.is_finite() || dist <= 1e-9 {
            return cur;
        }
        // 大步长（如 LOD 倍乘 dt 或高速骑兵）拆分为不超过半格的子步，
        // 避免终点跨两个导航格被 can_step 拒绝而侧滑/漂移。
        let max_seg = (self.nav_grid.cell_size() * 0.5).max(0.25);
        if dist <= max_seg {
            return self.try_move_xz_segment(cur, cell, desired);
        }
        let dir = delta / dist;
        let steps = ((dist / max_seg).ceil() as usize).clamp(2, 64);
        let seg_len = dist / steps as f32;
        let mut pos = cur;
        for step in 0..steps {
            let target = if step + 1 == steps {
                desired
            } else {
                pos + dir * seg_len
            };
            let next = self.try_move_xz_segment(pos, cell, target);
            if (next - pos).length() <= 1e-6 {
                break;
            }
            pos = next;
            let Some(next_cell) = self.nav_grid.world_to_cell(pos) else {
                break;
            };
            cell = next_cell;
        }
        pos
    }

    pub(crate) fn try_move_xz_segment(&self, cur: Vec2, cur_cell: (i32, i32), desired: Vec2) -> Vec2 {
        let legal = |cand: Vec2| -> bool {
            match self.nav_grid.world_to_cell(cand) {
                Some(cell) if cell == cur_cell => true,
                Some(cell) => {
                    self.nav_grid.is_walkable(cell.0, cell.1)
                        && self.nav_grid.can_step(cur_cell, cell)
                }
                None => false,
            }
        };
        if legal(desired) {
            return desired;
        }
        let slide_x = Vec2::new(desired.x, cur.y);
        if (slide_x.x - cur.x).abs() > 1e-6 && legal(slide_x) {
            return slide_x;
        }
        let slide_z = Vec2::new(cur.x, desired.y);
        if (slide_z.y - cur.y).abs() > 1e-6 && legal(slide_z) {
            return slide_z;
        }
        cur
    }

    pub(crate) fn bump_stuck(&mut self, idx: usize) -> u32 {
        let u = &mut self.units[idx];
        u.stuck_ticks = u.stuck_ticks.saturating_add(1);
        u.stuck_ticks
    }

    /// 位于不可行走/界外单元时，朝最近可行走单元中心脱离；返回是否移动。
    pub(crate) fn escape_unwalkable(&mut self, idx: usize, dt: f32) -> bool {
        let (alive, cur, yaw, speed, old_y) = {
            let u = &self.units[idx];
            (
                u.alive,
                Vec2::new(u.pos.x, u.pos.z),
                u.yaw,
                u.stats.speed,
                u.pos.y,
            )
        };
        if !alive || !cur.is_finite() {
            return false;
        }
        if self.is_walkable_at(cur) {
            return false;
        }
        let Some((_, target_cell)) = self
            .resolve_walkable_cell(cur, 8)
            .map(|c| (c, self.nav_grid.cell_center(c.0, c.1)))
        else {
            return false;
        };
        let delta = target_cell - cur;
        let dist = delta.length();
        if !dist.is_finite() || dist <= ARRIVE_EPS {
            return false;
        }
        let step_speed = if speed.is_finite() && speed > 0.0 {
            speed
        } else {
            0.1
        };
        let step = (step_speed * dt).min(dist);
        if !step.is_finite() || step <= 0.0 {
            return false;
        }
        let dir = delta / dist;
        let new_xz = cur + dir * step;
        if !new_xz.is_finite() {
            return false;
        }
        let new_y = match self.nav_grid.world_to_cell(new_xz) {
            Some(c) => match self.nav_grid.height(c.0, c.1) {
                Some(h) if h.is_finite() => h,
                _ => old_y,
            },
            None => old_y,
        };
        let target_yaw = delta.x.atan2(delta.y);
        let new_yaw = smooth_yaw(yaw, target_yaw, TURN_RATE * dt);
        {
            let u = &mut self.units[idx];
            u.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
            u.yaw = new_yaw;
            u.stuck_ticks = 0;
        }
        true
    }

    /// 朝 `dest` 移动一个 tick；`flow_target` 存在时远端沿缓存流场前进，
    /// 近端直接收敛到阵型槽位/目标；路径不可达时不回退直线（返回 Unreachable）。
    pub(crate) fn steer_unit(
        &mut self,
        idx: usize,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            idx,
            dest,
            flow_target,
            direct_radius,
            speed,
            dt,
            false,
            Vec2::ZERO,
        )
    }

    /// 阵型槽位移动：流场采样/可达性判定使用“小队阵型锚点 = 自身位置 - 槽位偏移”，
    /// 使全队沿同一流场方向平移，而不是各自朝目标格收敛导致行军途中阵型被压扁。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn steer_formation(
        &mut self,
        idx: usize,
        dest_slot: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        slot: Vec2,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            idx,
            dest_slot,
            flow_target,
            direct_radius,
            speed,
            dt,
            false,
            slot,
        )
    }

    /// 追逐移动目标时优先直线推进，仅在受阻时按需计算流场（避免目标跨格频繁重算）。
    pub(crate) fn steer_pursuit(
        &mut self,
        idx: usize,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            idx,
            dest,
            flow_target,
            direct_radius,
            speed,
            dt,
            true,
            Vec2::ZERO,
        )
    }

    /// 应用一次合法位移并更新贴地高度、朝向与卡死计数。
    pub(crate) fn apply_steer_move(
        &mut self,
        idx: usize,
        new_xz: Vec2,
        moved_vec: Vec2,
        old_y: f32,
        yaw: f32,
        dt: f32,
    ) -> SteerOutcome {
        let new_y = match self.nav_grid.surface_height_at_world(new_xz) {
            Some(h) if h.is_finite() => h,
            _ => old_y,
        };
        let target_yaw = moved_vec.x.atan2(moved_vec.y);
        let new_yaw = smooth_yaw(yaw, target_yaw, TURN_RATE * dt);
        let u = &mut self.units[idx];
        u.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
        u.yaw = new_yaw;
        u.stuck_ticks = 0;
        SteerOutcome::Moved
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn steer_unit_internal(
        &mut self,
        idx: usize,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
        direct_first: bool,
        formation_slot: Vec2,
    ) -> SteerOutcome {
        let (alive, cur, yaw, old_y) = {
            let u = &self.units[idx];
            (u.alive, Vec2::new(u.pos.x, u.pos.z), u.yaw, u.pos.y)
        };
        if !alive || !dest.is_finite() || !cur.is_finite() {
            return SteerOutcome::Blocked;
        }
        if !speed.is_finite() || speed <= 0.0 || !dt.is_finite() || dt <= 0.0 {
            return SteerOutcome::Blocked;
        }
        // 目标点（含阵型槽位偏移后的落点）可能越出地图：按单位半径夹到地图内部，
        // 只压回真正越界的落点，保留距边缘仍合法的阵型槽位，避免把边缘横队压成一条线。
        let unit_radius = self
            .units
            .get(idx)
            .map(|u| u.stats.radius.max(0.0))
            .unwrap_or(0.0);
        let dest = self.clamp_to_map_with_margin(dest, unit_radius);
        let delta = dest - cur;
        let dist = delta.length();
        if !dist.is_finite() {
            return SteerOutcome::Blocked;
        }
        if dist <= ARRIVE_EPS {
            self.units[idx].stuck_ticks = 0;
            return SteerOutcome::Arrived;
        }
        let direct_dir = delta / dist;
        let step = (speed * dt).min(dist);
        if !step.is_finite() || step <= 0.0 {
            return SteerOutcome::Blocked;
        }

        let mut flow_cell: Option<(i32, i32)> = None;
        let mut flow_probe_cell: Option<(i32, i32)> = None;
        let mut cur_cell: Option<(i32, i32)> = None;
        let mut near_target = true;
        let formation_anchor = cur - formation_slot;
        if let Some(ft) = flow_target {
            // 追击移动目标时把流场目标量化到块中心，减少流场反复整图重算。
            let flow_point = if direct_first
                && (ft - cur).length() > PURSUIT_FLOW_QUANTIZE_DISTANCE
            {
                self.quantized_flow_point(ft, PURSUIT_FLOW_BLOCK_CELLS)
            } else {
                ft
            };
            let Some(cell) = self.resolve_flow_target_cell(flow_point) else {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            };
            let Some(unit_cell) = self.nav_grid.world_to_cell(cur) else {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            };
            // 阵型移动以阵型锚点（全队同一位置）采样流场，保证各槽位沿同一方向平移；
            // 若锚点落入不可通行格，退回本单位所在格，避免整队误判不可达。
            let probe_point = if formation_slot.length_squared() > 1e-8 {
                formation_anchor
            } else {
                cur
            };
            let probe_cell = self
                .nav_grid
                .world_to_cell(probe_point)
                .filter(|c| self.nav_grid.is_walkable(c.0, c.1))
                .unwrap_or(unit_cell);
            if !self.reach.same_component(probe_cell, cell) {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            }
            cur_cell = Some(unit_cell);
            flow_probe_cell = Some(probe_cell);
            flow_cell = Some(cell);
            let d_ft = (ft - probe_point).length();
            near_target = d_ft <= direct_radius.max(0.5) || dist <= DIRECT_NEAR;
        }

        // 快路径：追逐目标且开阔地直达一步完全合法时直接前进，无需计算/查询流场。
        let mut direct_candidate: Option<Vec2> = None;
        if direct_first {
            let cand = self.try_move_xz_cached(cur, cur_cell, cur + direct_dir * step);
            if (cand - cur).length() >= step * 0.999 {
                return self.apply_steer_move(idx, cand, cand - cur, old_y, yaw, dt);
            }
            direct_candidate = Some(cand);
        }
        let mut flow_dir = Vec2::ZERO;
        if flow_target.is_some()
            && !near_target
            && let Some(cell) = flow_cell
        {
            let Some(step_cell) = flow_probe_cell
                .or_else(|| cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)))
            else {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            };
            if let Some((reachable, fdir)) = self.flow_step_at(cell, step_cell) {
                if !reachable {
                    self.bump_stuck(idx);
                    return SteerOutcome::Unreachable;
                }
                flow_dir = fdir;
            }
        }
        let dir = if flow_target.is_some()
            && !near_target
            && flow_dir.length_squared() > 1e-8
        {
            flow_dir
        } else {
            direct_dir
        };
        let (mut new_xz, mut moved_vec) = if dir == direct_dir {
            let cand = match direct_candidate {
                Some(cand) => cand,
                None => self.try_move_xz_cached(cur, cur_cell, cur + direct_dir * step),
            };
            (cand, cand - cur)
        } else {
            let cand = self.try_move_xz_cached(cur, cur_cell, cur + dir * step);
            (cand, cand - cur)
        };
        if moved_vec.length() <= 1e-6 {
            // 直达/流场受阻时按需补算流场方向绕行。
            if flow_dir.length_squared() <= 1e-8
                && let Some(cell) = flow_cell
            {
                let Some(step_cell) = flow_probe_cell
                    .or_else(|| cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)))
                else {
                    self.bump_stuck(idx);
                    return SteerOutcome::Unreachable;
                };
                if let Some((reachable, fdir)) = self.flow_step_at(cell, step_cell) {
                    if !reachable {
                        self.bump_stuck(idx);
                        return SteerOutcome::Unreachable;
                    }
                    flow_dir = fdir;
                }
            }
            if flow_dir.length_squared() > 1e-8 && (dir - flow_dir).length() > 1e-3 {
                let cand = self.try_move_xz_cached(cur, cur_cell, cur + flow_dir * step);
                let mv = cand - cur;
                if mv.length() > 1e-6 {
                    new_xz = cand;
                    moved_vec = mv;
                }
            }
        }
        if moved_vec.length() <= 1e-6 {
            // 沿垂直方向滑动，避免凸角锁死。
            let (s, c) = std::f32::consts::FRAC_PI_2.sin_cos();
            for sign in [1.0f32, -1.0f32] {
                let (ss, cc) = (s * sign, c);
                let perp = Vec2::new(dir.x * cc - dir.y * ss, dir.x * ss + dir.y * cc);
                let cand = self.try_move_xz_cached(cur, cur_cell, cur + perp * step);
                let mv = cand - cur;
                if mv.length() > 1e-6 {
                    new_xz = cand;
                    moved_vec = mv;
                    break;
                }
            }
        }
        let moved_len = moved_vec.length();
        if !moved_len.is_finite() || moved_len <= 1e-6 {
            self.bump_stuck(idx);
            return SteerOutcome::Blocked;
        }
        self.apply_steer_move(idx, new_xz, moved_vec, old_y, yaw, dt)
    }

    // -----------------------------------------------------------------------
    // AI / 指令行为与移动
    // -----------------------------------------------------------------------

    /// 清理小队成员的当前目标（进入溃逃/重整时调用）。
    pub(crate) fn clear_squad_member_targets(&mut self, sid: usize) {
        let Some(sq) = self.squads.get(sid) else {
            return;
        };
        let members = sq.members.clone();
        for uid in members {
            if let Some(u) = self.units.get_mut(uid.0 as usize) {
                u.target = None;
            }
        }
    }

    /// 小队从溃逃中重整：恢复士气并重新开始索敌。
    pub(crate) fn rally_squad(&mut self, sid: usize) {
        let members = {
            let Some(sq) = self.squads.get_mut(sid) else {
                return;
            };
            sq.routing = false;
            sq.calm_ticks = 0;
            sq.morale = sq.morale.max(MORALE_RALLY_VALUE);
            sq.target = None;
            sq.cleanup_target = None;
            sq.cleanup_sweep = None;
            sq.next_target_refresh = self.tick_index;
            sq.members.clone()
        };
        for uid in members {
            if let Some(u) = self.units.get_mut(uid.0 as usize)
                && u.alive
            {
                u.target = None;
                u.avoid_targets.clear();
                u.stuck_ticks = 0;
            }
        }
    }

    /// 将坐标夹到导航地图内部（留 2m 边距），用于溃逃目标。
    pub(crate) fn clamp_to_map(&self, p: Vec2) -> Vec2 {
        self.clamp_to_map_with_margin(p, 2.0)
    }

    /// 将点夹到地图内，按 `margin` 内缩（用于指令目标 2m 安全边距 / 阵型槽位按单位半径夹紧）。
    pub(crate) fn clamp_to_map_with_margin(&self, p: Vec2, margin: f32) -> Vec2 {
        if !p.is_finite() {
            return p;
        }
        let cell = self.nav_grid.cell_size();
        let w = self.nav_grid.width() as f32 * cell;
        let d = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite() || cell <= 0.0 || !w.is_finite() || !d.is_finite() || w <= 0.0 || d <= 0.0
        {
            return p;
        }
        let o = self.nav_grid.origin();
        let margin = margin.max(0.0);
        let mx = (w * 0.5).min(margin);
        let mz = (d * 0.5).min(margin);
        Vec2::new(
            p.x.clamp(o.x + mx, o.x + w - mx),
            p.y.clamp(o.y + mz, o.y + d - mz),
        )
    }

    /// 更新各小队的士气崩溃/溃逃/重整状态（每 tick 在共享索敌前执行）。
    pub(crate) fn update_squad_rout(&mut self, tick_index: u64, scratch: &mut Vec<u32>) {
        let squad_total = self.squads.len();
        for sid in 0..squad_total {
            let leader_idx = {
                let Some(sq) = self.squads.get(sid) else {
                    continue;
                };
                sq.members.iter().copied().find_map(|id| {
                    self.units
                        .get(id.0 as usize)
                        .filter(|u| u.alive && !u.manual_order)
                        .map(|_| id.0 as usize)
                })
            };
            let Some(leader_idx) = leader_idx else {
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.target = None;
                    sq.cleanup_target = None;
                    sq.cleanup_sweep = None;
                    sq.routing = false;
                    sq.calm_ticks = 0;
                }
                continue;
            };
            let (team, leader_pos, stats) = {
                let u = &self.units[leader_idx];
                (u.team, u.pos, u.stats)
            };
            let leader_pos2 = Vec2::new(leader_pos.x, leader_pos.z);
            let (routing, due, initial, morale) = {
                let sq = &self.squads[sid];
                (
                    sq.routing,
                    tick_index >= sq.next_target_refresh,
                    sq.initial_members,
                    sq.morale,
                )
            };

            if routing {
                if !due {
                    continue;
                }
                // 只在局部威胁范围内统计敌人：避免每支溃逃小队全局扫描 10 万级敌群。
                let scan_radius = stats.vision_range.max(24.0) * 1.5;
                self.acquire_grid
                    .collect_enemies(team, leader_pos2, scan_radius, scratch);
                let (nearest, repulse) = nearby_enemies_summary(
                    &self.units,
                    scratch,
                    team,
                    leader_pos2,
                );
                let (retarget_due, last_damage) = {
                    let sq = &self.squads[sid];
                    (tick_index >= sq.rout_next_retarget, sq.last_damage_tick)
                };
                let since_damage = tick_index.saturating_sub(last_damage);
                let next_calm = if since_damage >= u64::from(ROUT_CALM_TICKS) {
                    ROUT_CALM_TICKS
                } else {
                    0
                };
                if retarget_due {
                    if let Some(sq) = self.squads.get_mut(sid) {
                        sq.rout_next_retarget =
                            tick_index.saturating_add(ROUT_RETARGET_TICKS);
                    }
                    // 远离附近敌群的整体合力方向（被包围时退化为远离最近敌人）。
                    let flee_dir = if repulse.length_squared() > 0.04 {
                        Some(repulse.normalize())
                    } else {
                        nearest.and_then(|(enemy_id, _)| {
                            let epos = self.units[enemy_id.0 as usize].pos;
                            let d = leader_pos2 - Vec2::new(epos.x, epos.z);
                            let len = d.length();
                            (len.is_finite() && len > 1e-4).then(|| d / len)
                        })
                    };
                    if let Some(dir) = flee_dir {
                        let existing = self.squads[sid].rout_target;
                        let to_target = existing - leader_pos2;
                        let target_len = to_target.length();
                        // 滞回：新方向与当前撤离方向大角度冲突时保留原方向，避免敌群中折返；
                        // 但若原目标正朝向最近敌人（威胁换侧/被包围），立即改向。
                        let toward_nearest = nearest
                            .map(|(enemy_id, _)| {
                                let epos = self.units[enemy_id.0 as usize].pos;
                                let to_enemy =
                                    Vec2::new(epos.x, epos.z) - leader_pos2;
                                to_target.dot(to_enemy) > 0.0
                            })
                            .unwrap_or(false);
                        let keep_direction = target_len > 4.0
                            && to_target.dot(dir) < 0.2 * target_len
                            && !toward_nearest;
                        if !keep_direction {
                            let target =
                                self.clamp_to_map(leader_pos2 + dir * ROUT_FLEE_DISTANCE);
                            if let Some(sq) = self.squads.get_mut(sid) {
                                sq.rout_target = target;
                            }
                        }
                    }
                }
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.calm_ticks = next_calm;
                    sq.next_target_refresh =
                        tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
                if next_calm >= ROUT_CALM_TICKS {
                    self.rally_squad(sid);
                }
                continue;
            }

            if initial >= MIN_ROUT_SQUAD_SIZE && morale <= MORALE_ROUT_THRESHOLD {
                // 士气崩溃：向远离附近敌群的方向撤离，不再执行进攻指令。
                let scan_radius = stats.vision_range.max(24.0) * 1.5;
                self.acquire_grid
                    .collect_enemies(team, leader_pos2, scan_radius, scratch);
                let (nearest, repulse) =
                    nearby_enemies_summary(&self.units, scratch, team, leader_pos2);
                let flee_dir = if repulse.length_squared() > 0.04 {
                    Some(repulse.normalize())
                } else {
                    nearest.and_then(|(enemy_id, _)| {
                        let epos = self.units[enemy_id.0 as usize].pos;
                        let d = leader_pos2 - Vec2::new(epos.x, epos.z);
                        let len = d.length();
                        (len.is_finite() && len > 1e-4).then(|| d / len)
                    })
                };
                let rout_target = match flee_dir {
                    Some(dir) => self.clamp_to_map(leader_pos2 + dir * ROUT_FLEE_DISTANCE),
                    None => leader_pos2,
                };
                self.clear_squad_member_targets(sid);
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.routing = true;
                    sq.rout_target = rout_target;
                    sq.rout_next_retarget = tick_index.saturating_add(ROUT_RETARGET_TICKS);
                    sq.calm_ticks = 0;
                    sq.target = None;
                    sq.cleanup_target = None;
                    sq.cleanup_sweep = None;
                    sq.next_target_refresh =
                        tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
            }
        }
    }

    /// 刷新到期或失效的小队共享目标（每 tick 在单位决策前执行一次）。
    pub(crate) fn refresh_squad_targets(
        &mut self,
        terrain: &dyn TerrainQuery,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        self.update_squad_rout(tick_index, scratch);
        let squad_total = self.squads.len();
        for sid in 0..squad_total {
            let stance = self.squads[sid].stance;
            if stance == Stance::HoldFire {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            }
            if self.squads[sid].routing {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            }
            let leader = self.squads[sid].members.iter().copied().find(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive && !u.manual_order)
                    .unwrap_or(false)
            });
            let Some(leader_id) = leader else {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            };
            let leader_idx = leader_id.0 as usize;
            let stats = self.units[leader_idx].stats;
            let (leader_team, leader_pos2) = {
                let u = &self.units[leader_idx];
                (u.team, Vec2::new(u.pos.x, u.pos.z))
            };
            let order = self.squads[sid].order.clone();
            let order_offset = self.squads[sid].order_offset;
            // 玩家接管的小队只执行常规攻击移动（视野内索敌），不套用 AI 的清剿/向地图中心集结，
            // 否则到达点击区域后会自行离开目标点（不同兵种速度不同时表现为部分编队跑偏）。
            let manual_control = self.squads[sid].manual_control;
            let attack_move_dest = match &order {
                Some(Order::AttackMove { target }) => Some(*target),
                _ => None,
            };
            let is_charge = matches!(order, Some(Order::Charge { .. }));
            let radius = if is_charge {
                stats.vision_range
            } else {
                auto_acquire_radius(stats, stance)
            };
            let due = tick_index >= self.squads[sid].next_target_refresh;
            let cached = self.squads[sid].target;
            let cached_ok = match cached {
                Some(t) => self.quick_target_usable(leader_idx, t, radius, tick_index),
                None => false,
            };
            if !due {
                if cached.is_some() && !cached_ok {
                    // 目标失效/超视野/被避开：清空并尽快重索（最多 3 tick 错峰延迟）。
                    self.squads[sid].target = None;
                    let stagger = sid as u64 % 4;
                    self.squads[sid].next_target_refresh = tick_index.saturating_add(stagger);
                }
                continue;
            }
            let cur = if cached_ok { cached } else { None };
            let target =
                self.acquire_for_origin(leader_idx, cur, radius, terrain, tick_index, scratch);
            self.squads[sid].target = target;
            self.squads[sid].next_target_refresh = tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);

            // 到达攻击移动目标点后若常规视野内没有敌人，转为清剿：
            // 1) 附近存在导航可达敌人（忽略 LOS）时直接追近；
            // 2) 附近无可达敌人且视野内也没有被墙隔开的敌人时，向地图中心集结，
            //    让双方残兵重新接触，避免远距离追逐移动目标导致永久僵持；
            // 3) 视野内存在被墙/断崖隔开的敌人时保持原驻守语义。
            let leader_slot = self.units[leader_idx].slot_offset;
            let leader_anchor = leader_pos2 - order_offset - leader_slot;
            let near_dest = attack_move_dest
                .is_some_and(|dest| (leader_anchor - dest).length() <= DIRECT_NEAR + 1.0);
            if near_dest {
                self.squads[sid].reached_dest = true;
            }
            let prior_sweep = self.squads[sid].cleanup_sweep;
            let mut cleanup = None;
            // 一旦进入清剿集结状态就保留集结点，直到新指令/溃逃/姿态切换，
            // 避免击杀目标后因远离原 dest 又折返、到达后再往中心跑的往复。
            let mut sweep = if manual_control { None } else { prior_sweep };
            if attack_move_dest.is_none() || stance != Stance::Aggressive {
                sweep = None;
            }
            if !manual_control
                && target.is_none()
                && stance == Stance::Aggressive
                && attack_move_dest.is_some()
            {
                let prev_cleanup = self.squads[sid].cleanup_target;
                let existing = prev_cleanup.filter(|&t| {
                    is_valid_enemy_target(&self.units, leader_team, t)
                        && !avoid_unreachable(
                            &self.units[leader_idx].avoid_targets,
                            t,
                            tick_index,
                        )
                        && {
                            let u = &self.units[t.0 as usize];
                            let cpos = Vec2::new(u.pos.x, u.pos.z);
                            (cpos - leader_pos2).length() <= CLEANUP_LEASH_RADIUS
                        }
                });
                if existing.is_some() {
                    cleanup = existing;
                } else {
                    // 用小队目标中心判定到达（成员槽位可能因伤亡/位移偏离自身槽位）。
                    let was_sweeping = prior_sweep.is_some();
                    if near_dest || was_sweeping {
                        let avoid = &self.units[leader_idx].avoid_targets;
                        let exclude_until = tick_index.saturating_add(LOS_AVOID_TICKS);
                        if let Some(leader_cell) = self.nav_grid.world_to_cell(leader_pos2) {
                            let nav = &self.nav_grid;
                            let reach = &self.reach;
                            cleanup = self
                                .acquire_grid
                                .nearest_enemy(
                                    leader_team,
                                    leader_pos2,
                                    CLEANUP_ENGAGE_RADIUS,
                                    Some((avoid, exclude_until)),
                                    |_, p| {
                                        nav.world_to_cell(p)
                                            .map(|cell| reach.same_component(leader_cell, cell))
                                            .unwrap_or(false)
                                    },
                                )
                                .map(|(id, _)| UnitId(id));
                        }
                        if cleanup.is_none() {
                            let auto_radius = auto_acquire_radius(stats, stance);
                            self.acquire_grid.collect_enemies(
                                leader_team,
                                leader_pos2,
                                auto_radius,
                                scratch,
                            );
                            let has_close_blocked = scratch.iter().any(|&uid| {
                                self.units
                                    .get(uid as usize)
                                    .map(|u| u.alive && u.team != leader_team)
                                    .unwrap_or(false)
                            });
                            if !has_close_blocked {
                                sweep = Some(self.map_center());
                            }
                        }
                    }
                }
            }
            self.squads[sid].cleanup_target = cleanup;
            self.squads[sid].cleanup_sweep = sweep;
        }
    }

    /// 导航地图中心点（清剿集结点）。
    pub(crate) fn map_center(&self) -> Vec2 {
        let cell = self.nav_grid.cell_size();
        let w = self.nav_grid.width() as f32 * cell;
        let d = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite()
            || cell <= 0.0
            || !w.is_finite()
            || !d.is_finite()
            || w <= 0.0
            || d <= 0.0
        {
            return Vec2::ZERO;
        }
        let o = self.nav_grid.origin();
        self.clamp_to_map(Vec2::new(o.x + w * 0.5, o.y + d * 0.5))
    }

    /// 小队当前的清剿集结点（无则返回 None）。
    pub(crate) fn cleanup_sweep_for(&self, idx: usize) -> Option<Vec2> {
        let u = self.units.get(idx)?;
        if !u.alive || u.manual_order {
            return None;
        }
        let sid = u.squad?;
        let sq = self.squads.get(sid.0 as usize)?;
        if !matches!(sq.order, Some(Order::AttackMove { .. }))
            || sq.stance != Stance::Aggressive
            || sq.routing
            || sq.manual_control
        {
            return None;
        }
        sq.cleanup_sweep
    }

    /// 成员是否可执行小队登记的清剿目标（已到达目标后由小队统一登记，成员直接执行）。
    pub(crate) fn cleanup_target_for(&self, idx: usize, tick_index: u64) -> Option<UnitId> {
        let u = self.units.get(idx)?;
        if !u.alive || u.manual_order {
            return None;
        }
        let sid = u.squad?;
        let sq = self.squads.get(sid.0 as usize)?;
        if !matches!(sq.order, Some(Order::AttackMove { .. }))
            || sq.stance != Stance::Aggressive
            || sq.routing
            || sq.manual_control
        {
            return None;
        }
        let target = sq.cleanup_target?;
        if !is_valid_enemy_target(&self.units, u.team, target) {
            return None;
        }
        // 清剿目标允许忽略普通 LOS 避让继续靠近，但真正不可达时放弃该成员。
        if avoid_unreachable(&u.avoid_targets, target, tick_index) {
            return None;
        }
        Some(target)
    }

    /// 刷新并评估骑射威胁/风筝决策：返回后撤方向或原地停步（leash 上限/受阻）。
    fn update_skirmish_decision(
        &mut self,
        idx: usize,
        active_tick: u64,
        sk: SkirmisherDef,
        scratch: &mut Vec<u32>,
    ) -> KiteCommand {
        let (team, pos2, retreating, next_refresh) = {
            let u = &self.units[idx];
            (
                u.team,
                Vec2::new(u.pos.x, u.pos.z),
                u.kite_retreating,
                u.next_threat_refresh,
            )
        };
        if active_tick >= next_refresh {
            self.acquire_grid
                .collect_enemies(team, pos2, sk.kite_stop, scratch);
            let mut best: Option<(f32, u32)> = None;
            for &uid in scratch.iter() {
                if uid as usize == idx {
                    continue;
                }
                let Some(v) = self.units.get(uid as usize) else {
                    continue;
                };
                if !v.alive || v.team == team || !v.pos.is_finite() {
                    continue;
                }
                let dx = v.pos.x - pos2.x;
                let dz = v.pos.z - pos2.y;
                let d2 = dx * dx + dz * dz;
                if !d2.is_finite() || d2 > sk.kite_stop * sk.kite_stop {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
                };
                if better {
                    best = Some((d2, uid));
                }
            }
            let u = &mut self.units[idx];
            u.skirmish_threat = best.map(|(_, uid)| UnitId(uid));
            u.next_threat_refresh =
                active_tick.saturating_add(sk.threat_refresh_ticks.max(1));
        }
        let cached = self.units[idx].skirmish_threat;
        let mut threat: Option<(UnitId, f32, Vec2)> = None;
        if let Some(tid) = cached
            && let Some(v) = self.units.get(tid.0 as usize)
            && v.alive
            && v.team != team
            && v.pos.is_finite()
        {
            let tp = Vec2::new(v.pos.x, v.pos.z);
            let dist = (tp - pos2).length();
            if dist.is_finite()
                && dist < sk.kite_stop
                && (retreating || dist <= sk.kite_start)
            {
                threat = Some((tid, dist, tp));
            }
        }
        let Some((tid, dist, threat_pos)) = threat else {
            let u = &mut self.units[idx];
            u.skirmish_threat = None;
            u.kite_retreating = false;
            u.kite_blocked = false;
            u.kite_anchor = pos2;
            return KiteCommand::None;
        };
        let (mut retreating, blocked, anchor) = {
            let u = &self.units[idx];
            (u.kite_retreating, u.kite_blocked, u.kite_anchor)
        };
        if blocked {
            let u = &mut self.units[idx];
            u.skirmish_threat = Some(tid);
            u.kite_retreating = false;
            u.kite_blocked = true;
            return KiteCommand::Hold;
        }
        if dist <= sk.kite_start {
            retreating = true;
        }
        if dist >= sk.kite_stop {
            let u = &mut self.units[idx];
            u.skirmish_threat = None;
            u.kite_retreating = false;
            u.kite_blocked = false;
            u.kite_anchor = pos2;
            return KiteCommand::None;
        }
        if !retreating {
            let u = &mut self.units[idx];
            u.kite_retreating = false;
            u.kite_anchor = pos2;
            return KiteCommand::None;
        }
        self.units[idx].skirmish_threat = Some(tid);
        self.units[idx].kite_retreating = true;
        if (pos2 - anchor).length() >= sk.leash_radius {
            return KiteCommand::Hold;
        }
        let d = pos2 - threat_pos;
        let len = d.length();
        let away = if len.is_finite() && len > 1e-4 {
            d / len
        } else {
            Vec2::new(1.0, 0.0)
        };
        KiteCommand::Retreat(away)
    }

    pub(crate) fn update_ai_and_movement(
        &mut self,
        terrain: &dyn TerrainQuery,
        dt: f32,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        let unit_total = self.units.len();
        let momentum_steps = [
            MomentumStep::for_dt(dt),
            MomentumStep::for_dt(dt * 2.0),
            MomentumStep::for_dt(dt * 4.0),
        ];
        for idx in 0..unit_total {
            if !self.units[idx].alive {
                continue;
            }
            // 模拟 LOD：L1/L2 小队按 SquadId 哈希相位错峰降频更新，移动步长按 dt 倍乘补偿；
            // 攻击冷却在 update_combat 中每 tick 统一递减，避免 LOD 量化攻击间隔。
            let stride = self.units[idx].lod_stride.max(1) as u64;
            let phase = self.units[idx].lod_phase as u64;
            if stride > 1 && tick_index % stride != phase {
                continue;
            }
            let dt = dt * stride as f32;
            let momentum_step = momentum_steps[((stride as usize).saturating_sub(1)).min(2)];
            let start_pos = self.units[idx].pos;
            let start_xz = Vec2::new(start_pos.x, start_pos.z);
            if self.escape_unwalkable(idx, dt) {
                self.update_unit_momentum(idx, start_xz, momentum_step);
                self.units[idx].state = UnitState::Moving;
                self.units[idx].charge = 0.0;
                continue;
            }
            // 旋转大剑期间原地施放：不移动、不转向，仅保留动量/失调衰减。
            if self.units[idx].spin_timer > 0.0 {
                self.update_unit_momentum(idx, start_xz, momentum_step);
                self.units[idx].state = UnitState::Attacking;
                self.units[idx].charge = 0.0;
                continue;
            }

            let (
                order,
                stance,
                formation_radius,
                routing,
                rout_target,
                order_offset,
                reached_dest,
                slot,
                team,
                mut stats,
                cur_target,
                attack_cooldown,
                charge,
                stagger,
                impact_cooldown,
                kind,
                solo_control,
                charge_arrived,
                weapon_mode,
            ) = {
                let u = &self.units[idx];
                let squad = u.squad.and_then(|sid| self.squads.get(sid.0 as usize));
                let stance = u.effective_stance(&self.squads);
                let solo_control = u.uses_solo_order();
                let (
                    order,
                    formation_radius,
                    routing,
                    rout_target,
                    order_offset,
                    reached_dest,
                ) = if solo_control {
                    // 独立单位或单兵独立指令：忽略小队阵型/偏移/溃逃状态，按自身指令行动。
                    (u.order.clone(), 0.0, false, Vec2::ZERO, Vec2::ZERO, false)
                } else if let Some(sq) = squad {
                    (
                        sq.order.clone(),
                        sq.formation_radius,
                        sq.routing,
                        sq.rout_target,
                        sq.order_offset,
                        sq.reached_dest,
                    )
                } else {
                    (u.order.clone(), 0.0, false, Vec2::ZERO, Vec2::ZERO, false)
                };
                let slot = if u.manual_order {
                    Vec2::ZERO
                } else {
                    u.slot_offset
                };
                (
                    order,
                    stance,
                    formation_radius,
                    routing,
                    rout_target,
                    order_offset,
                    reached_dest,
                    slot,
                    u.team,
                    u.stats,
                    u.target,
                    u.attack_cooldown,
                    u.charge,
                    u.stagger,
                    u.impact_cooldown,
                    u.kind,
                    solo_control,
                    u.charge_arrived,
                    u.weapon_mode,
                )
            };
            let skirmisher = kind.def().skirmisher;
            let active = kind.active_weapon(weapon_mode);
            let weapon_range = active.range;
            let weapon_is_ranged = active.is_ranged;
            let cur_pos = start_pos;
            // 动量系统：碰撞失调降低移速（所有兵种通用）；骑兵冲锋再叠加移速加成。
            if stagger > 0.0 {
                stats.speed *= (1.0 - STAGGER_SPEED_SLOW * stagger.clamp(0.0, 1.0)).max(0.2);
            }
            if !routing && kind == UnitKind::Cavalry {
                stats.speed *= 1.0 + CAVALRY_CHARGE_SPEED_BONUS * charge.clamp(0.0, 1.0);
            }
            // 压入接触：高冲锋骑兵或冲锋指令下的近战单位不提前停在攻击距离外，
            // 而是保持冲势直到身体接触，由动量碰撞结算冲撞伤害、击退与减速。
            let pressing = !weapon_is_ranged
                && skirmisher.is_none()
                && stagger < PRESS_STAGGER_LIMIT
                && impact_cooldown <= 0.0
                && ((!charge_arrived
                    && order
                        .as_ref()
                        .is_some_and(|o| matches!(o, Order::Charge { .. })))
                    || (kind == UnitKind::Cavalry && charge >= PRESS_CHARGE_MIN));
            let pos2 = start_xz;
            // 单位相对共享指令目标的总偏移 = 小队编组偏移 + 小队内阵型槽位。
            let slot_total = order_offset + slot;
            if routing {
                // 溃逃：只向撤离点移动，不索敌、不执行原进攻指令。
                // 溃逃按撤离方向直线移动（受阻时滑步），不申请流场：
                // 每支溃逃小队撤离点不同，若逐个建流场会持续触发整图计算尖峰。
                let outcome = self.steer_unit(
                    idx,
                    rout_target,
                    None,
                    0.0,
                    stats.speed * ROUT_SPEED_MULT,
                    dt,
                );
                let _ = self.resolve_order_steer(idx, outcome, rout_target);
                self.update_unit_momentum(idx, start_xz, momentum_step);
                let u = &mut self.units[idx];
                u.target = None;
                u.state = UnitState::Routing;
                u.charge = 0.0;
                continue;
            }
            // 以该单位的“活跃更新序号”计算索敌/LOS 刷新相位：stride=1 时等价于原 tick_index 节奏，
            // stride>1 时按活跃 tick 轮转，避免与 tick 周期混叠导致部分单位永不刷新。
            let active_tick = tick_index / stride;
            let refresh = active_tick
                .wrapping_add(idx as u64)
                .is_multiple_of(ACQUIRE_STRIDE);
            let auto_radius = auto_acquire_radius(stats, stance);
            let mut new_target: Option<UnitId> = None;
            let mut moved = false;

            // 骑射风筝：仅弓模式、非 HoldFire、且指令允许自动后撤时生效；
            // Move/Retreat/Hold/Stop/Charge 保持原指令行为，不被风筝覆盖。
            let kite_command = match (&order, skirmisher, weapon_mode, stance) {
                (None, Some(sk), WeaponMode::Bow, st) if st != Stance::HoldFire => {
                    self.update_skirmish_decision(idx, active_tick, sk, scratch)
                }
                (Some(Order::AttackMove { .. }), Some(sk), WeaponMode::Bow, st)
                    if st != Stance::HoldFire =>
                {
                    self.update_skirmish_decision(idx, active_tick, sk, scratch)
                }
                (Some(Order::AttackTarget { .. }), Some(sk), WeaponMode::Bow, st)
                    if st != Stance::HoldFire =>
                {
                    self.update_skirmish_decision(idx, active_tick, sk, scratch)
                }
                _ => KiteCommand::None,
            };
            if kite_command != KiteCommand::None {
                // 后撤/停步时仍保持自动索敌（移动中可开火，回马箭依赖该目标）。
                new_target = match &order {
                    Some(Order::AttackTarget { target: tid })
                        if is_valid_enemy_target(&self.units, team, *tid) =>
                    {
                        Some(*tid)
                    }
                    _ => self.acquire_auto(
                        AcquireCtx {
                            terrain,
                            idx,
                            cur_target,
                            refresh,
                            radius: auto_radius,
                            tick_index,
                            active_tick,
                        },
                        scratch,
                    ),
                };
                if let KiteCommand::Retreat(away) = kite_command {
                    let retreat_speed = stats.speed;
                    let dest = self.clamp_to_map(pos2 + away * (skirmisher.map_or(8.0, |s| s.kite_stop) + 2.0));
                    let outcome = self.steer_unit(idx, dest, None, 0.0, retreat_speed, dt);
                    match outcome {
                        SteerOutcome::Moved => moved = true,
                        SteerOutcome::Arrived => {}
                        SteerOutcome::Blocked | SteerOutcome::Unreachable => {
                            if self.units[idx].stuck_ticks >= SKIRMISH_STUCK_LIMIT
                                || outcome == SteerOutcome::Unreachable
                            {
                                let u = &mut self.units[idx];
                                u.kite_blocked = true;
                                u.kite_retreating = false;
                                u.stuck_ticks = 0;
                            }
                        }
                    }
                }
            } else {
            match &order {
                Some(Order::Hold) | Some(Order::Stop) => {
                    if stance != Stance::HoldFire {
                        new_target = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                    }
                }
                Some(Order::Move { target: dest }) => {
                    if stance != Stance::HoldFire {
                        new_target = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                    }
                    let dest_slot = *dest + slot_total;
                    let outcome = self.steer_formation(
                        idx,
                        dest_slot,
                        Some(*dest),
                        formation_radius,
                        slot_total,
                        stats.speed,
                        dt,
                    );
                    moved |= self.resolve_order_steer(idx, outcome, *dest);
                }
                Some(Order::AttackMove { target: dest }) => {
                    // 行军阶段（尚未抵达目标阵位、也不在清剿阶段）：
                    // 保持阵型槽位推进，仅攻击自身射程内的敌人；不能因为小队共享目标在视野内
                    // 就让全体成员脱离阵型追向同一个敌人坐标，否则整队会挤成一条长队/团块。
                    let dest_slot = *dest + slot_total;
                    let at_dest = (((pos2 - slot_total) - *dest).length()) <= DIRECT_NEAR;
                    let still_marching = if solo_control {
                        !at_dest
                    } else {
                        !reached_dest
                    };
                    let in_cleanup = self.cleanup_sweep_for(idx).is_some()
                        || self.cleanup_target_for(idx, tick_index).is_some();
                    if stance == Stance::Aggressive && still_marching && !in_cleanup {
                        let enemy = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: weapon_range,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                        let mut can_hit = false;
                        if let Some(enemy) = enemy {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            can_hit = !pressing
                                && dist <= weapon_range
                                && attack_los_clear_with_ranged(
                                    terrain,
                                    &stats,
                                    weapon_is_ranged,
                                    cur_pos,
                                    epos3,
                                );
                            new_target = Some(enemy);
                        }
                        if !can_hit {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                stats.speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    } else if stance == Stance::HoldFire {
                        let outcome = self.steer_formation(
                            idx,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            stats.speed,
                            dt,
                        );
                        moved |= self.resolve_order_steer(idx, outcome, *dest);
                    } else {
                        let (enemy, from_cleanup) = match self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        ) {
                            Some(enemy) => (Some(enemy), false),
                            None if stance == Stance::Aggressive => (
                                self.cleanup_target_for(idx, tick_index),
                                true,
                            ),
                            None => (None, false),
                        };
                        if let Some(enemy) = enemy {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            let can_hit = !(pressing && stance == Stance::Aggressive)
                                && dist <= weapon_range
                                && attack_los_clear_with_ranged(
                                    terrain,
                                    &stats,
                                    weapon_is_ranged,
                                    cur_pos,
                                    epos3,
                                );
                            if can_hit {
                                new_target = Some(enemy);
                            } else if stance == Stance::Aggressive {
                                // 清剿目标用纯直线追击（受阻滑步），不申请整图流场：
                                // 追移动目标若持续建流场会不断重算并挤占其他单位流场预算。
                                let outcome = if from_cleanup {
                                    self.steer_unit(idx, epos, None, 0.0, stats.speed, dt)
                                } else {
                                    self.steer_pursuit(
                                        idx,
                                        epos,
                                        Some(epos),
                                        0.0,
                                        stats.speed,
                                        dt,
                                    )
                                };
                                let res = self
                                    .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                moved |= res.moved;
                                if res.abandoned {
                                    new_target = None;
                                    // 敌人不可达/卡死：恢复向原行军目标推进。
                                    let dest_slot = *dest + slot_total;
                                    let o2 = self.steer_formation(
                                        idx,
                                        dest_slot,
                                        Some(*dest),
                                        formation_radius,
                                        slot_total,
                                        stats.speed,
                                        dt,
                                    );
                                    moved |= self.resolve_order_steer(idx, o2, *dest);
                                } else {
                                    new_target = Some(enemy);
                                }
                            } else {
                                // Defensive：射程外或无法攻击时继续朝目标行军。
                                new_target = Some(enemy);
                                let dest_slot = *dest + slot_total;
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    stats.speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        } else if let Some(point) = self.cleanup_sweep_for(idx) {
                            // 附近无可达敌人：向集结点（地图中心）靠拢，促成残兵再接触。
                            // 直线+滑步移动，不建流场（集结点固定且开阔，避免流场缓存抖动）。
                            let outcome =
                                self.steer_unit(idx, point, None, 0.0, stats.speed, dt);
                            moved |= self.resolve_order_steer(idx, outcome, point);
                        } else {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                stats.speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    }
                }
                Some(Order::AttackTarget { target: tid }) => {
                    if is_valid_enemy_target(&self.units, team, *tid) {
                        new_target = Some(*tid);
                        let tpos3 = self.units[tid.0 as usize].pos;
                        let tpos = Vec2::new(tpos3.x, tpos3.z);
                        let dist = (tpos - pos2).length();
                        let can_hit = !pressing
                            && dist <= weapon_range
                            && attack_los_clear_with_ranged(
                                terrain,
                                &stats,
                                weapon_is_ranged,
                                cur_pos,
                                tpos3,
                            );
                        if !can_hit {
                            let outcome =
                                self.steer_pursuit(idx, tpos, Some(tpos), 0.0, stats.speed, dt);
                            match outcome {
                                SteerOutcome::Moved => moved = true,
                                SteerOutcome::Unreachable => {
                                    // 停止并记录状态，等待地形/目标变化后重试。
                                    self.units[idx].stuck_ticks = 0;
                                }
                                SteerOutcome::Blocked => {
                                    if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                                        self.replan_flow_target(tpos);
                                        self.units[idx].stuck_ticks = 0;
                                    }
                                }
                                SteerOutcome::Arrived => {}
                            }
                        }
                    } else if stance != Stance::HoldFire {
                        new_target = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                    }
                }
                Some(Order::Charge { target: dest }) => {
                    // 弓骑兵 Charge 语义为放弃自动风筝、以基础全速压上，不享受骑兵冲锋加成。
                    let charge_speed = if skirmisher.is_some() {
                        stats.speed
                    } else {
                        stats.speed * CHARGE_SPEED_MULT
                    };
                    let dest_slot = *dest + slot_total;
                    // 抵达标记必须持久化：若每 tick 用瞬时距离重建 `at_dest`，单位在抵达点附近
                    // 追击敌人离开 0.5m 后又会返回阵位，随后再追击，形成高频左右抽搐。
                    let mut arrived = charge_arrived;
                    if !arrived && ((pos2 - slot_total) - *dest).length() <= CHARGE_ARRIVE_RADIUS {
                        arrived = true;
                        self.units[idx].charge_arrived = true;
                    }
                    if stance == Stance::HoldFire {
                        if !arrived {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                charge_speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    } else {
                        let enemy = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: stats.vision_range,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                        if let Some(enemy) = enemy {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            let line_clear = attack_los_clear_with_ranged(
                                terrain,
                                &stats,
                                weapon_is_ranged,
                                cur_pos,
                                epos3,
                            );
                            let can_hit =
                                !pressing && dist <= weapon_range && line_clear;
                            let hold_attack = !pressing
                                && cur_target == Some(enemy)
                                && attack_cooldown > 0.0
                                && dist <= weapon_range + ATTACK_HOLD_MARGIN
                                && line_clear;
                            // 弓骑兵 Charge 语义为全速压上：射程内也不停步，边压边射。
                            let keep_pressing = skirmisher.is_some();
                            if (can_hit || hold_attack) && !keep_pressing {
                                new_target = Some(enemy);
                            } else if arrived && !keep_pressing {
                                // 已抵达冲锋目标：持续追击附近敌人，不再因离开抵达圈而折返。
                                let outcome = self.steer_pursuit(
                                    idx,
                                    epos,
                                    Some(epos),
                                    0.0,
                                    charge_speed,
                                    dt,
                                );
                                let res = self
                                    .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                moved |= res.moved;
                                new_target = if res.abandoned { None } else { Some(enemy) };
                            } else {
                                // 冲锋途中按阵型/楔形整体推进，避免所有成员追向同一敌人坐标挤成细长队。
                                new_target = Some(enemy);
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    charge_speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        } else if !arrived {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                charge_speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    }
                }
                Some(Order::Retreat { target: dest }) => {
                    // 弓骑兵在强制撤退途中仍可对射程内自动索敌目标开火（不改变路线）。
                    new_target = if skirmisher.is_some() && stance != Stance::HoldFire {
                        self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        )
                    } else {
                        None
                    };
                    let dest_slot = *dest + slot_total;
                    let outcome = self.steer_formation(
                        idx,
                        dest_slot,
                        Some(*dest),
                        formation_radius,
                        slot_total,
                        stats.speed,
                        dt,
                    );
                    moved |= self.resolve_order_steer(idx, outcome, *dest);
                }
                // None 或防御性残留的 SetFormation/SetStance：待命/自动索敌。
                _ => {
                    if stance != Stance::HoldFire {
                        let enemy = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                        new_target = enemy;
                        if let Some(enemy) = enemy
                            && stance == Stance::Aggressive
                        {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            let can_hit = !pressing
                                && dist <= weapon_range
                                && attack_los_clear_with_ranged(
                                    terrain,
                                    &stats,
                                    weapon_is_ranged,
                                    cur_pos,
                                    epos3,
                                );
                            // 当前武器射程判定（Sword 模式为 2.0m）：2.0–3.0m 滞回区间内仍继续贴近，
                            // 避免停在原地打不到；拉开到 3.0m 后战斗阶段会切回弓并按骑射规则行动。
                            if !can_hit {
                                let outcome =
                                    self.steer_pursuit(idx, epos, Some(epos), 0.0, stats.speed, dt);
                                let res = self
                                    .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                moved |= res.moved;
                                if res.abandoned {
                                    new_target = None;
                                }
                            }
                        }
                    }
                }
            }
            }

            let u = &mut self.units[idx];
            u.target = new_target;
            u.state = if moved {
                UnitState::Moving
            } else {
                UnitState::Idle
            };
            // 骑兵冲锋值同时驱动冲锋移速/伤害加成；长矛兵只借用该值表现平端长矛冲锋姿态。
            if u.kind.def().can_charge {
                if moved {
                    u.charge = (u.charge + dt / CAVALRY_CHARGE_BUILD_TIME).min(1.0);
                } else {
                    u.charge = (u.charge - dt / CAVALRY_CHARGE_DECAY_TIME).max(0.0);
                }
            } else {
                u.charge = 0.0;
            }
            self.update_unit_momentum(idx, start_xz, momentum_step);
        }
    }

    /// 根据本 tick 实际位移更新单位动量，并衰减撞击失调与撞击冷却。
    #[inline]
    pub(crate) fn update_unit_momentum(&mut self, idx: usize, start_xz: Vec2, step: MomentumStep) {
        let u = &mut self.units[idx];
        let cur = Vec2::new(u.pos.x, u.pos.z);
        let delta = cur - start_xz;
        if delta.length_squared() <= 1e-12
            && u.momentum.length_squared() <= 1e-6
            && u.stagger <= 0.0
            && u.impact_cooldown <= 0.0
        {
            return;
        }
        let mass = u.kind.mass();
        let target = if delta.is_finite() {
            delta * (mass * step.inv_dt)
        } else {
            Vec2::ZERO
        };
        let p = u.momentum + (target - u.momentum) * step.alpha;
        u.momentum = if p.is_finite() { p } else { Vec2::ZERO };
        u.stagger = (u.stagger - step.stagger_decay).max(0.0);
        u.impact_cooldown = (u.impact_cooldown - step.cooldown_decay).max(0.0);
    }

    pub(crate) fn mark_target_avoid(&mut self, idx: usize, target: UnitId, tick_index: u64, ttl: u64) {
        let u = &mut self.units[idx];
        let expires = tick_index.saturating_add(ttl);
        if let Some(entry) = u.avoid_targets.iter_mut().find(|(id, _)| *id == target) {
            entry.1 = expires;
        } else {
            if u.avoid_targets.len() >= MAX_AVOID_TARGETS {
                u.avoid_targets.remove(0);
            }
            u.avoid_targets.push((target, expires));
        }
    }

    pub(crate) fn resolve_target_steer(
        &mut self,
        idx: usize,
        outcome: SteerOutcome,
        flow_target: Vec2,
        target: UnitId,
        tick_index: u64,
    ) -> SteerResolution {
        match outcome {
            SteerOutcome::Moved => SteerResolution {
                moved: true,
                abandoned: false,
            },
            SteerOutcome::Arrived => SteerResolution {
                moved: false,
                abandoned: false,
            },
            SteerOutcome::Unreachable => {
                self.mark_target_avoid(idx, target, tick_index, UNREACHABLE_AVOID_TICKS);
                self.units[idx].stuck_ticks = 0;
                SteerResolution {
                    moved: false,
                    abandoned: true,
                }
            }
            SteerOutcome::Blocked => {
                if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                    self.replan_flow_target(flow_target);
                    self.units[idx].stuck_ticks = 0;
                    self.mark_target_avoid(idx, target, tick_index, UNREACHABLE_AVOID_TICKS);
                    SteerResolution {
                        moved: false,
                        abandoned: true,
                    }
                } else {
                    SteerResolution {
                        moved: false,
                        abandoned: false,
                    }
                }
            }
        }
    }

    pub(crate) fn resolve_order_steer(
        &mut self,
        idx: usize,
        outcome: SteerOutcome,
        flow_target: Vec2,
    ) -> bool {
        match outcome {
            SteerOutcome::Moved => true,
            SteerOutcome::Arrived => false,
            SteerOutcome::Unreachable => {
                self.units[idx].stuck_ticks = 0;
                false
            }
            SteerOutcome::Blocked => {
                if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                    self.replan_flow_target(flow_target);
                    self.units[idx].stuck_ticks = 0;
                }
                false
            }
        }
    }

    /// 单位是否可在当前 tick 直接复用目标（存活敌方、未被避开、自身有效）。
    pub(crate) fn shared_target_usable(&self, origin_idx: usize, target: UnitId, tick_index: u64) -> bool {
        let Some(origin) = self.units.get(origin_idx) else {
            return false;
        };
        if !origin.alive {
            return false;
        }
        let Some(t) = self.units.get(target.0 as usize) else {
            return false;
        };
        if !t.alive || t.team == origin.team || !t.pos.is_finite() {
            return false;
        }
        !avoid_active(&origin.avoid_targets, target, tick_index)
    }

    pub(crate) fn quick_target_usable(
        &self,
        origin_idx: usize,
        target: UnitId,
        radius: f32,
        tick_index: u64,
    ) -> bool {
        if !(radius > 0.0 && radius.is_finite()) {
            return false;
        }
        if !self.shared_target_usable(origin_idx, target, tick_index) {
            return false;
        }
        let origin = &self.units[origin_idx];
        let t = &self.units[target.0 as usize];
        let dx = t.pos.x - origin.pos.x;
        let dz = t.pos.z - origin.pos.z;
        let d2 = dx * dx + dz * dz;
        d2.is_finite() && d2 <= radius * radius
    }

    /// 从粗粒度索敌网格查询最近可见敌人；仅对必要候选做 LOS 检测。
    pub(crate) fn acquire_for_origin(
        &mut self,
        origin_idx: usize,
        cur_target: Option<UnitId>,
        radius: f32,
        terrain: &dyn TerrainQuery,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) -> Option<UnitId> {
        if !(radius > 0.0 && radius.is_finite()) {
            return None;
        }
        let (team, cur_pos, stats, alive, weapon_mode) = {
            let u = self.units.get(origin_idx)?;
            (u.team, u.pos, u.stats, u.alive, u.weapon_mode)
        };
        let is_ranged = self.units[origin_idx]
            .kind
            .active_weapon(weapon_mode)
            .is_ranged;
        if !alive || !cur_pos.is_finite() {
            return None;
        }
        let pos2 = Vec2::new(cur_pos.x, cur_pos.z);
        self.units[origin_idx]
            .avoid_targets
            .retain(|&(_, expires)| expires > tick_index);

        // 1. 已有目标仍有效时只做一次 LOS 校验。
        if let Some(t) = cur_target
            && self.quick_target_usable(origin_idx, t, radius, tick_index)
        {
            let tp = self.units[t.0 as usize].pos;
            if attack_los_clear_with_ranged(terrain, &stats, is_ranged, cur_pos, tp) {
                return Some(t);
            }
            self.mark_target_avoid(origin_idx, t, tick_index, LOS_AVOID_TICKS);
        }

        // 2. 粗网格候选（已按阵营与精确半径过滤）。
        self.acquire_grid
            .collect_enemies(team, pos2, radius, scratch);
        if scratch.is_empty() {
            return None;
        }
        let radius2 = radius * radius;

        // 常见路径：不排序，直接单遍找最近候选，LOS 通过即返回。
        let nearest = {
            let units = &self.units;
            let avoid = &units[origin_idx].avoid_targets;
            let avoid_empty = avoid.is_empty();
            let mut best: Option<(f32, u32)> = None;
            for &uid in scratch.iter() {
                let Some(u) = units.get(uid as usize) else {
                    continue;
                };
                if !u.alive || u.team == team {
                    continue;
                }
                let dx = u.pos.x - pos2.x;
                let dz = u.pos.z - pos2.y;
                let d2 = dx * dx + dz * dz;
                if !d2.is_finite() || d2 > radius2 {
                    continue;
                }
                if !avoid_empty && avoid_active(avoid, UnitId(uid), tick_index) {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
                };
                if better {
                    best = Some((d2, uid));
                }
            }
            best.map(|(_, uid)| uid)
        };
        if let Some(uid) = nearest {
            let tp = self.units[uid as usize].pos;
            if attack_los_clear_with_ranged(terrain, &stats, is_ranged, cur_pos, tp) {
                return Some(UnitId(uid));
            }
        }

        // 3. 最近候选被遮挡（少见）：按距离+id 排序后线性扫描，最多记录 8 个遮挡目标。
        {
            let units = &self.units;
            let dist2_of = |uid: u32| -> f32 {
                match units.get(uid as usize) {
                    Some(u) => {
                        let dx = u.pos.x - pos2.x;
                        let dz = u.pos.z - pos2.y;
                        dx * dx + dz * dz
                    }
                    None => f32::INFINITY,
                }
            };
            scratch.sort_unstable_by(|&a, &b| {
                dist2_of(a).total_cmp(&dist2_of(b)).then_with(|| a.cmp(&b))
            });
        }
        let mut blocked = [UnitId(0); 8];
        let mut blocked_len = 0usize;
        let mut selected: Option<UnitId> = None;
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive || u.team == team {
                continue;
            }
            let dx = u.pos.x - pos2.x;
            let dz = u.pos.z - pos2.y;
            let d2 = dx * dx + dz * dz;
            if !d2.is_finite() || d2 > radius2 {
                continue;
            }
            let tid = UnitId(uid);
            if avoid_active(&self.units[origin_idx].avoid_targets, tid, tick_index) {
                continue;
            }
            if !attack_los_clear_with_ranged(terrain, &stats, is_ranged, cur_pos, u.pos) {
                if blocked_len < blocked.len() {
                    blocked[blocked_len] = tid;
                    blocked_len += 1;
                }
                continue;
            }
            selected = Some(tid);
            break;
        }
        for &tid in &blocked[..blocked_len] {
            self.mark_target_avoid(origin_idx, tid, tick_index, LOS_AVOID_TICKS);
        }
        selected
    }

    pub(crate) fn acquire_auto(&mut self, ctx: AcquireCtx<'_>, scratch: &mut Vec<u32>) -> Option<UnitId> {
        let AcquireCtx {
            terrain,
            idx,
            cur_target,
            refresh,
            radius,
            tick_index,
            active_tick,
        } = ctx;
        if !(radius > 0.0 && radius.is_finite()) {
            return None;
        }
        let (cur_pos, stats, squad, manual_targeting, weapon_mode) = {
            let u = &self.units[idx];
            (
                u.pos,
                u.stats,
                u.squad,
                u.manual_order || u.manual_stance.is_some(),
                u.weapon_mode,
            )
        };
        let is_ranged = self.units[idx].kind.active_weapon(weapon_mode).is_ranged;
        if !cur_pos.is_finite() {
            return None;
        }

        // 单兵独立指令/姿态不共享小队目标缓存，避免被小队姿态/目标刷新节奏牵制。
        if !manual_targeting
            && let Some(sid) = squad
            && let Some(squad) = self.squads.get(sid.0 as usize)
        {
            // 小队成员优先复用共享目标，避免每单位重复索敌。
            if let Some(t) = squad.target {
                if self.quick_target_usable(idx, t, radius, tick_index) {
                    let los_due = active_tick
                        .wrapping_add((idx as u64).wrapping_mul(7))
                        .is_multiple_of(MEMBER_LOS_CHECK_STRIDE);
                    let tp = self.units[t.0 as usize].pos;
                    if !(los_due
                        && !attack_los_clear_with_ranged(terrain, &stats, is_ranged, cur_pos, tp))
                    {
                        return Some(t);
                    }
                    self.mark_target_avoid(idx, t, tick_index, LOS_AVOID_TICKS);
                }
                // 共享目标不可用（成员 LOS 被挡/避开）：保留单位级缓存与兜底查询。
                if let Some(t) = cur_target
                    && self.quick_target_usable(idx, t, radius, tick_index)
                {
                    if !refresh {
                        return Some(t);
                    }
                    let tp = self.units[t.0 as usize].pos;
                    if attack_los_clear_with_ranged(terrain, &stats, is_ranged, cur_pos, tp) {
                        return Some(t);
                    }
                    self.mark_target_avoid(idx, t, tick_index, LOS_AVOID_TICKS);
                }
                if refresh {
                    return self
                        .acquire_for_origin(idx, None, radius, terrain, tick_index, scratch);
                }
                return None;
            }
            // 小队暂无共享目标：由小队级错峰刷新统一查询，成员不再各自扫图。
            return None;
        }

        // 单兵：沿用按单位 id 错峰的刷新节奏。
        if let Some(t) = cur_target
            && self.quick_target_usable(idx, t, radius, tick_index)
        {
            if !refresh {
                return Some(t);
            }
            let tp = self.units[t.0 as usize].pos;
            if attack_los_clear_with_ranged(terrain, &stats, is_ranged, cur_pos, tp) {
                return Some(t);
            }
            self.mark_target_avoid(idx, t, tick_index, LOS_AVOID_TICKS);
        }
        if !refresh {
            return None;
        }
        self.acquire_for_origin(idx, None, radius, terrain, tick_index, scratch)
    }

    // -----------------------------------------------------------------------
    // 群体分离
    // -----------------------------------------------------------------------

    /// O(N) 重建索敌粗网格（仅存活单位）。
    pub(crate) fn rebuild_acquire_grid(&mut self) {
        let Self {
            units,
            acquire_grid,
            ..
        } = self;
        acquire_grid.rebuild(units.iter().enumerate().filter_map(|(idx, u)| {
            if u.alive {
                Some((idx as u32, u.team, Vec2::new(u.pos.x, u.pos.z)))
            } else {
                None
            }
        }));
    }
}

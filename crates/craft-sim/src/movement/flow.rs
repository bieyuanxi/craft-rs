use super::super::*;
use crate::tuning::*;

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

    #[inline]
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

    #[inline]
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
#[inline]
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
    #[inline]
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
    #[inline]
    pub(crate) fn nearest_walkable_cell(
        &self,
        origin_cell: (i32, i32),
        max_ring: i32,
    ) -> Option<(i32, i32)> {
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

    #[inline]
    pub(crate) fn resolve_walkable_cell(&self, point: Vec2, max_ring: i32) -> Option<(i32, i32)> {
        let cell = self.clamped_cell(point)?;
        self.nearest_walkable_cell(cell, max_ring)
    }

    #[inline]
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
    #[inline]
    pub(crate) fn flow_step_at(
        &mut self,
        cell: (i32, i32),
        cur_cell: (i32, i32),
    ) -> Option<(bool, Vec2)> {
        let Self {
            flow_cache,
            flow_budget,
            nav_grid,
            flow_prefetch,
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
        let field = match flow_prefetch.take_staged(cell) {
            Some(field) => field,
            None => {
                flow_prefetch.note_sync_fallback();
                FlowField::compute(nav_grid, cell)
            }
        };
        let result = flow_step_from_field(&field, cur_cell);
        flow_cache.insert(cell, field);
        Some(result)
    }

    #[inline]
    pub(crate) fn replan_flow_target(&mut self, point: Vec2) {
        if let Some(cell) = self.resolve_walkable_cell(point, 8) {
            self.flow_cache.remove(&cell);
        }
    }

    /// 将目标点量化到 `block` 格方块中心的规范坐标（用于共享流场目标单元）。
    #[inline]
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
        Vec2::new(
            o.x + (qx as f32 + 0.5) * cell,
            o.y + (qz as f32 + 0.5) * cell,
        )
    }

    /// 解析流场目标点所在可通行单元；相同目标点（同队/同部署连续单位）走单条目缓存。
    #[inline]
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
}

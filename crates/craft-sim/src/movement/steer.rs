use super::super::*;
use crate::tuning::*;
use crate::util::*;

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

/// 动量更新步进预计算参数（按 LOD stride 预先算好，避免热路径逐单位求 exp/除法）。
#[derive(Clone, Copy)]
pub(crate) struct MomentumStep {
    pub(crate) inv_dt: f32,
    pub(crate) alpha: f32,
    pub(crate) stagger_decay: f32,
    pub(crate) cooldown_decay: f32,
}

impl MomentumStep {
    pub(super) fn for_dt(dt: f32) -> Self {
        Self {
            inv_dt: 1.0 / dt,
            alpha: (dt / (dt + MOMENTUM_TRACK_TIME)).min(1.0),
            stagger_decay: dt / STAGGER_RECOVERY_TIME,
            cooldown_decay: dt,
        }
    }
}

impl SimWorld {
    /// 地形合法移动：目标位置必须在可通行单元，且与当前单元可 `can_step`；
    /// 否则尝试仅 X / 仅 Z 滑动，仍不行则原地不动。
    #[inline]
    pub(crate) fn try_move_xz(&self, cur: Vec2, desired: Vec2) -> Vec2 {
        self.try_move_xz_cached(cur, None, desired)
    }

    #[inline]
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

    #[inline]
    pub(crate) fn try_move_xz_segment(
        &self,
        cur: Vec2,
        cur_cell: (i32, i32),
        desired: Vec2,
    ) -> Vec2 {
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

    #[inline]
    pub(crate) fn bump_stuck(&mut self, idx: usize) -> u32 {
        let u = &mut self.units[idx];
        u.stuck_ticks = u.stuck_ticks.saturating_add(1);
        u.stuck_ticks
    }

    /// 位于不可行走/界外单元时，朝最近可行走单元中心脱离；返回是否移动。
    #[inline]
    pub(crate) fn escape_unwalkable(&mut self, idx: usize, dt: f32) -> bool {
        let (alive, cur, yaw, speed, old_y) = {
            let u = &self.units[idx];
            let pos = self.hot_units.pos[idx];
            (
                u.alive,
                Vec2::new(pos.x, pos.z),
                u.yaw,
                u.stats().speed,
                pos.y,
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
            u.yaw = new_yaw;
            u.stuck_ticks = 0;
        }
        self.hot_units
            .set_pos(idx, Vec3::new(new_xz.x, new_y, new_xz.y));
        true
    }

    /// 朝 `dest` 移动一个 tick；`flow_target` 存在时远端沿缓存流场前进，
    /// 近端直接收敛到阵型槽位/目标；路径不可达时不回退直线（返回 Unreachable）。
    #[inline]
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
    #[inline]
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
    #[inline]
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
    #[inline]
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
        u.yaw = new_yaw;
        u.stuck_ticks = 0;
        self.hot_units
            .set_pos(idx, Vec3::new(new_xz.x, new_y, new_xz.y));
        SteerOutcome::Moved
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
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
            let pos = self.hot_units.pos[idx];
            (u.alive, Vec2::new(pos.x, pos.z), u.yaw, pos.y)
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
            .map(|u| u.stats().radius.max(0.0))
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
            let flow_point = if direct_first && (ft - cur).length() > PURSUIT_FLOW_QUANTIZE_DISTANCE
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
            let Some(step_cell) =
                flow_probe_cell.or_else(|| cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)))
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
        let dir = if flow_target.is_some() && !near_target && flow_dir.length_squared() > 1e-8 {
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

    /// 根据本 tick 实际位移更新单位动量，并衰减撞击失调与撞击冷却。
    #[inline]
    pub(crate) fn update_unit_momentum(&mut self, idx: usize, start_xz: Vec2, step: MomentumStep) {
        let cur_pos = self.hot_units.pos[idx];
        let u = &mut self.units[idx];
        let cur = Vec2::new(cur_pos.x, cur_pos.z);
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
}

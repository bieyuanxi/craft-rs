use super::super::super::*;
use super::super::steer::{MomentumStep, SteerOutcome};
use super::{MoveState, MoveView, OptFlow};
use crate::tuning::*;
use crate::util::*;

#[derive(Clone, Copy)]
struct MoveStep {
    pos: Vec2,
    /// 候选位置所在导航格（若已计算；与 `pos` 的 `world_to_cell` 一致）。
    cell: Option<(i32, i32)>,
}

type FallbackStep = (Vec2, Option<(i32, i32)>, Vec2);

impl<'a> MoveView<'a> {
    #[inline]
    pub(super) fn clamp_to_map(&self, p: Vec2) -> Vec2 {
        self.clamp_to_map_with_margin(p, 2.0)
    }

    #[inline]
    pub(super) fn clamp_to_map_with_margin(&self, p: Vec2, margin: f32) -> Vec2 {
        if !p.is_finite() {
            return p;
        }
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

    #[inline]
    fn clamped_cell(&self, point: Vec2) -> Option<(i32, i32)> {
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

    #[inline]
    fn nearest_walkable_cell(&self, origin_cell: (i32, i32), max_ring: i32) -> Option<(i32, i32)> {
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
    pub(super) fn resolve_walkable_cell(&self, point: Vec2, max_ring: i32) -> Option<(i32, i32)> {
        let cell = self.clamped_cell(point)?;
        self.nearest_walkable_cell(cell, max_ring)
    }

    #[inline]
    fn quantized_flow_point(&self, p: Vec2, block: i32) -> Vec2 {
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

    #[inline]
    fn resolve_flow_target_cell(&self, point: Vec2) -> Option<(i32, i32)> {
        self.resolve_walkable_cell(point, 8)
    }

    #[inline]
    fn resolve_flow_target_cell_cached(
        &self,
        state: &mut MoveState,
        point: Vec2,
    ) -> Option<(i32, i32)> {
        let key = (point.x.to_bits() as u64, point.y.to_bits() as u64);
        if let Some((cached_key, cell)) = state.flow_target_cache
            && cached_key == key
        {
            return cell;
        }
        let cell = self.resolve_flow_target_cell(point);
        state.flow_target_cache = Some((key, cell));
        cell
    }

    #[inline]
    fn target_reach_label(&self, state: &mut MoveState, cell: (i32, i32)) -> u32 {
        if let Some((cached_cell, label)) = state.target_label_cache
            && cached_cell == cell
        {
            return label;
        }
        let label = self.reach.label_of(cell);
        state.target_label_cache = Some((cell, label));
        label
    }

    #[inline]
    fn try_move_xz_cached(
        &self,
        cur: Vec2,
        cur_cell: Option<(i32, i32)>,
        desired: Vec2,
        cur_known_walkable: bool,
    ) -> MoveStep {
        if !cur.is_finite() || !desired.is_finite() {
            return MoveStep {
                pos: cur,
                cell: cur_cell,
            };
        }
        let Some(cell) = cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)) else {
            return MoveStep {
                pos: cur,
                cell: None,
            };
        };
        if !cur_known_walkable && !self.nav_grid.is_walkable(cell.0, cell.1) {
            return MoveStep {
                pos: cur,
                cell: Some(cell),
            };
        }
        let delta = desired - cur;
        let dist = delta.length();
        if !dist.is_finite() || dist <= 1e-9 {
            return MoveStep {
                pos: cur,
                cell: Some(cell),
            };
        }
        let max_seg = (self.nav_grid.cell_size() * 0.5).max(0.25);
        if dist <= max_seg {
            return self.try_move_xz_segment(cur, cell, desired);
        }
        self.try_move_xz_long(cur, cell, desired, delta / dist, dist, max_seg)
    }

    /// 大步长（LOD 倍乘 dt 或高速骑兵）多段推进的冷路径。
    #[inline(never)]
    fn try_move_xz_long(
        &self,
        cur: Vec2,
        mut cell: (i32, i32),
        desired: Vec2,
        dir: Vec2,
        dist: f32,
        max_seg: f32,
    ) -> MoveStep {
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
            if (next.pos - pos).length() <= 1e-6 {
                break;
            }
            pos = next.pos;
            let Some(next_cell) = next.cell.or_else(|| self.nav_grid.world_to_cell(pos)) else {
                return MoveStep { pos, cell: None };
            };
            cell = next_cell;
        }
        MoveStep {
            pos,
            cell: Some(cell),
        }
    }

    #[inline]
    fn try_move_xz_segment(&self, cur: Vec2, cur_cell: (i32, i32), desired: Vec2) -> MoveStep {
        match self.nav_grid.world_to_cell(desired) {
            Some(cell) if cell == cur_cell => {
                return MoveStep {
                    pos: desired,
                    cell: Some(cell),
                };
            }
            Some(cell)
                if self.nav_grid.is_walkable(cell.0, cell.1)
                    && self.nav_grid.can_step(cur_cell, cell) =>
            {
                return MoveStep {
                    pos: desired,
                    cell: Some(cell),
                };
            }
            _ => {}
        }
        self.try_move_xz_segment_slide(cur, cur_cell, desired)
    }

    /// 直接目标被阻挡时的 X/Z 轴滑动与滞留冷路径。
    #[inline(never)]
    fn try_move_xz_segment_slide(
        &self,
        cur: Vec2,
        cur_cell: (i32, i32),
        desired: Vec2,
    ) -> MoveStep {
        let legal = |cand: Vec2| -> Option<(i32, i32)> {
            match self.nav_grid.world_to_cell(cand) {
                Some(cell) if cell == cur_cell => Some(cell),
                Some(cell)
                    if self.nav_grid.is_walkable(cell.0, cell.1)
                        && self.nav_grid.can_step(cur_cell, cell) =>
                {
                    Some(cell)
                }
                _ => None,
            }
        };
        let slide_x = Vec2::new(desired.x, cur.y);
        if (slide_x.x - cur.x).abs() > 1e-6
            && let Some(cell) = legal(slide_x)
        {
            return MoveStep {
                pos: slide_x,
                cell: Some(cell),
            };
        }
        let slide_z = Vec2::new(cur.x, desired.y);
        if (slide_z.y - cur.y).abs() > 1e-6
            && let Some(cell) = legal(slide_z)
        {
            return MoveStep {
                pos: slide_z,
                cell: Some(cell),
            };
        }
        MoveStep {
            pos: cur,
            cell: Some(cur_cell),
        }
    }

    /// 位于不可行走/界外单元时，朝最近可行走单元中心脱离；返回是否移动。
    #[inline]
    pub(super) fn escape_unwalkable(&self, state: &mut MoveState, dt: f32) -> bool {
        let alive = self.units[state.idx].alive;
        let cur = Vec2::new(state.pos.x, state.pos.z);
        let old_y = state.pos.y;
        if !alive || !cur.is_finite() {
            return false;
        }
        // `nav_cell/nav_height` 已由调用方在本 tick 按同一位置计算；高度存在即当前格可走。
        if state.nav_height.is_some() {
            return false;
        }
        let yaw = state.yaw;
        let speed = self.units[state.idx].stats().speed;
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
        state.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
        state.yaw = new_yaw;
        state.stuck_ticks = 0;
        true
    }

    #[inline]
    pub(super) fn bump_stuck(state: &mut MoveState) -> u32 {
        state.stuck_ticks = state.stuck_ticks.saturating_add(1);
        state.stuck_ticks
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn steer_unit(
        &self,
        state: &mut MoveState,
        flow: &mut OptFlow<'_>,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            state,
            flow,
            dest,
            flow_target,
            direct_radius,
            speed,
            dt,
            false,
            Vec2::ZERO,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn steer_formation(
        &self,
        state: &mut MoveState,
        flow: &mut OptFlow<'_>,
        dest_slot: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        slot: Vec2,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            state,
            flow,
            dest_slot,
            flow_target,
            direct_radius,
            speed,
            dt,
            false,
            slot,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn steer_pursuit(
        &self,
        state: &mut MoveState,
        flow: &mut OptFlow<'_>,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            state,
            flow,
            dest,
            flow_target,
            direct_radius,
            speed,
            dt,
            true,
            Vec2::ZERO,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_steer_move(
        &self,
        state: &mut MoveState,
        new_xz: Vec2,
        moved_vec: Vec2,
        old_y: f32,
        yaw: f32,
        dt: f32,
        new_cell: Option<(i32, i32)>,
    ) -> SteerOutcome {
        let new_cell = new_cell.or_else(|| self.nav_grid.world_to_cell(new_xz));
        let sampled_height = if let (Some(cell), Some(cached_cell), Some(h)) =
            (new_cell, state.nav_cell, state.nav_height)
            && cell == cached_cell
        {
            Some(h)
        } else {
            new_cell.and_then(|cell| self.nav_grid.height(cell.0, cell.1))
        };
        let new_y = match sampled_height {
            Some(h) if h.is_finite() => h,
            _ => old_y,
        };
        let target_yaw = moved_vec.x.atan2(moved_vec.y);
        let new_yaw = smooth_yaw(yaw, target_yaw, TURN_RATE * dt);
        state.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
        state.yaw = new_yaw;
        state.stuck_ticks = 0;
        state.nav_cell = new_cell;
        state.nav_height = sampled_height;
        SteerOutcome::Moved
    }

    /// 初始移动被阻挡/极短时的流场重试与垂直滑动冷路径。
    /// 返回 None 表示流场判定不可达（已记录 stuck）。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn steer_blocked_fallback(
        &self,
        state: &mut MoveState,
        flow: &mut OptFlow<'_>,
        cur: Vec2,
        cur_cell: Option<(i32, i32)>,
        cur_known_walkable: bool,
        dir: Vec2,
        step: f32,
        mut flow_dir: Vec2,
        flow_cell: Option<(i32, i32)>,
        flow_probe_cell: Option<(i32, i32)>,
    ) -> Option<FallbackStep> {
        if flow_dir.length_squared() <= 1e-8
            && let Some(cell) = flow_cell
        {
            let Some(step_cell) = flow_probe_cell
                .or_else(|| cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)))
            else {
                Self::bump_stuck(state);
                return None;
            };
            if let Some((reachable, fdir)) = flow.step_at(cell, step_cell) {
                if !reachable {
                    Self::bump_stuck(state);
                    return None;
                }
                flow_dir = fdir;
            }
        }
        let mut new_xz = cur;
        let mut new_cell = cur_cell;
        let mut moved_vec = Vec2::ZERO;
        if flow_dir.length_squared() > 1e-8 && (dir - flow_dir).length() > 1e-3 {
            let cand = self.try_move_xz_cached(
                cur,
                cur_cell,
                cur + flow_dir * step,
                cur_known_walkable,
            );
            let mv = cand.pos - cur;
            if mv.length() > 1e-6 {
                new_xz = cand.pos;
                new_cell = cand.cell;
                moved_vec = mv;
            }
        }
        if moved_vec.length() <= 1e-6 {
            let (s, c) = std::f32::consts::FRAC_PI_2.sin_cos();
            for sign in [1.0f32, -1.0f32] {
                let (ss, cc) = (s * sign, c);
                let perp = Vec2::new(dir.x * cc - dir.y * ss, dir.x * ss + dir.y * cc);
                let cand =
                    self.try_move_xz_cached(cur, cur_cell, cur + perp * step, cur_known_walkable);
                let mv = cand.pos - cur;
                if mv.length() > 1e-6 {
                    new_xz = cand.pos;
                    new_cell = cand.cell;
                    moved_vec = mv;
                    break;
                }
            }
        }
        Some((new_xz, new_cell, moved_vec))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn steer_unit_internal(
        &self,
        state: &mut MoveState,
        flow: &mut OptFlow<'_>,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
        direct_first: bool,
        formation_slot: Vec2,
    ) -> SteerOutcome {
        let alive = self.units[state.idx].alive;
        let cur = Vec2::new(state.pos.x, state.pos.z);
        let yaw = state.yaw;
        let old_y = state.pos.y;
        if !alive || !dest.is_finite() || !cur.is_finite() {
            return SteerOutcome::Blocked;
        }
        if !speed.is_finite() || speed <= 0.0 || !dt.is_finite() || dt <= 0.0 {
            return SteerOutcome::Blocked;
        }
        let unit_radius = self
            .units
            .get(state.idx)
            .map(|u| u.stats().radius.max(0.0))
            .unwrap_or(0.0);
        let dest = self.clamp_to_map_with_margin(dest, unit_radius);
        let delta = dest - cur;
        let dist = delta.length();
        if !dist.is_finite() {
            return SteerOutcome::Blocked;
        }
        if dist <= ARRIVE_EPS {
            state.stuck_ticks = 0;
            return SteerOutcome::Arrived;
        }
        let direct_dir = delta / dist;
        let step = (speed * dt).min(dist);
        if !step.is_finite() || step <= 0.0 {
            return SteerOutcome::Blocked;
        }

        let mut flow_cell: Option<(i32, i32)> = None;
        let mut flow_probe_cell: Option<(i32, i32)> = None;
        // 本 tick 已算好的当前位置格；无流场时也可安全复用于移动合法性检查。
        let mut cur_cell: Option<(i32, i32)> = state.nav_cell;
        let cur_known_walkable = state.nav_cell.is_some() && state.nav_height.is_some();
        let mut near_target = true;
        let formation_anchor = cur - formation_slot;
        if let Some(ft) = flow_target {
            let flow_point = if direct_first && (ft - cur).length() > PURSUIT_FLOW_QUANTIZE_DISTANCE
            {
                self.quantized_flow_point(ft, PURSUIT_FLOW_BLOCK_CELLS)
            } else {
                ft
            };
            let Some(cell) = self.resolve_flow_target_cell_cached(state, flow_point) else {
                Self::bump_stuck(state);
                return SteerOutcome::Unreachable;
            };
            let Some(unit_cell) = state.nav_cell else {
                Self::bump_stuck(state);
                return SteerOutcome::Unreachable;
            };
            let probe_point = if formation_slot.length_squared() > 1e-8 {
                formation_anchor
            } else {
                cur
            };
            let probe_cell = self
                .nav_grid
                .walkable_cell_at_world(probe_point)
                .unwrap_or(unit_cell);
            let target_label = self.target_reach_label(state, cell);
            let probe_label = self.reach.label_of(probe_cell);
            if probe_label == 0 || probe_label != target_label {
                Self::bump_stuck(state);
                return SteerOutcome::Unreachable;
            }
            cur_cell = Some(unit_cell);
            flow_probe_cell = Some(probe_cell);
            flow_cell = Some(cell);
            let d_ft = (ft - probe_point).length();
            near_target = d_ft <= direct_radius.max(0.5) || dist <= DIRECT_NEAR;
        }

        let mut direct_candidate: Option<MoveStep> = None;
        if direct_first {
            let cand =
                self.try_move_xz_cached(cur, cur_cell, cur + direct_dir * step, cur_known_walkable);
            if (cand.pos - cur).length() >= step * 0.999 {
                return self.apply_steer_move(
                    state,
                    cand.pos,
                    cand.pos - cur,
                    old_y,
                    yaw,
                    dt,
                    cand.cell,
                );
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
                Self::bump_stuck(state);
                return SteerOutcome::Unreachable;
            };
            if let Some((reachable, fdir)) = flow.step_at(cell, step_cell) {
                if !reachable {
                    Self::bump_stuck(state);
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
        let initial = if dir == direct_dir {
            match direct_candidate {
                Some(cand) => cand,
                None => self.try_move_xz_cached(
                    cur,
                    cur_cell,
                    cur + direct_dir * step,
                    cur_known_walkable,
                ),
            }
        } else {
            self.try_move_xz_cached(cur, cur_cell, cur + dir * step, cur_known_walkable)
        };
        let mut new_xz = initial.pos;
        let mut new_cell = initial.cell;
        let mut moved_vec = initial.pos - cur;
        if moved_vec.length() <= 1e-6 {
            let Some(fallback) = self.steer_blocked_fallback(
                state,
                flow,
                cur,
                cur_cell,
                cur_known_walkable,
                dir,
                step,
                flow_dir,
                flow_cell,
                flow_probe_cell,
            ) else {
                return SteerOutcome::Unreachable;
            };
            new_xz = fallback.0;
            new_cell = fallback.1;
            moved_vec = fallback.2;
        }
        let moved_len = moved_vec.length();
        if !moved_len.is_finite() || moved_len <= 1e-6 {
            Self::bump_stuck(state);
            return SteerOutcome::Blocked;
        }
        self.apply_steer_move(state, new_xz, moved_vec, old_y, yaw, dt, new_cell)
    }

    #[inline]
    pub(super) fn update_unit_momentum(
        &self,
        state: &mut MoveState,
        start_xz: Vec2,
        step: MomentumStep,
    ) {
        let cur = Vec2::new(state.pos.x, state.pos.z);
        let delta = cur - start_xz;
        if delta.length_squared() <= 1e-12
            && state.momentum.length_squared() <= 1e-6
            && state.stagger <= 0.0
            && state.impact_cooldown <= 0.0
        {
            return;
        }
        let mass = self.units[state.idx].kind.mass();
        let target = if delta.is_finite() {
            delta * (mass * step.inv_dt)
        } else {
            Vec2::ZERO
        };
        let p = state.momentum + (target - state.momentum) * step.alpha;
        state.momentum = if p.is_finite() { p } else { Vec2::ZERO };
        state.stagger = (state.stagger - step.stagger_decay).max(0.0);
        state.impact_cooldown = (state.impact_cooldown - step.cooldown_decay).max(0.0);
    }
}

use super::super::*;
use super::steer::{SteerOutcome, SteerResolution};
use crate::tuning::*;
use crate::util::*;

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

impl SimWorld {
    #[inline]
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

    #[inline]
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
    #[inline]
    pub(crate) fn shared_target_usable(
        &self,
        origin_idx: usize,
        target: UnitId,
        tick_index: u64,
    ) -> bool {
        let Some(origin) = self.units.get(origin_idx) else {
            return false;
        };
        if !origin.alive {
            return false;
        }
        let Some(t) = self.units.get(target.0 as usize) else {
            return false;
        };
        let tpos = self.hot_units.pos[target.0 as usize];
        if !t.alive || t.team == origin.team || !tpos.is_finite() {
            return false;
        }
        if !origin.has_avoid_targets {
            return true;
        }
        !avoid_active(self.avoid_targets_for(origin_idx), target, tick_index)
    }

    #[inline]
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
        let origin_pos = self.hot_units.pos[origin_idx];
        let target_pos = self.hot_units.pos[target.0 as usize];
        let dx = target_pos.x - origin_pos.x;
        let dz = target_pos.z - origin_pos.z;
        let d2 = dx * dx + dz * dz;
        d2.is_finite() && d2 <= radius * radius
    }

    /// 从粗粒度索敌网格查询最近可见敌人；仅对必要候选做 LOS 检测。
    #[inline]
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
            (
                u.team,
                self.hot_units.pos[origin_idx],
                u.stats(),
                u.alive,
                self.weapon_mode(origin_idx),
            )
        };
        let active = self.units[origin_idx].kind.active_weapon(weapon_mode);
        if !alive || !cur_pos.is_finite() {
            return None;
        }
        let pos2 = Vec2::new(cur_pos.x, cur_pos.z);
        self.retain_avoid_targets(origin_idx, tick_index);

        // 1. 已有目标仍有效时只做一次 LOS 校验。
        if let Some(t) = cur_target
            && self.quick_target_usable(origin_idx, t, radius, tick_index)
        {
            let tp = self.hot_units.pos[t.0 as usize];
            if attack_los_clear(terrain, &stats, active, cur_pos, tp) {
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
            let hot_pos = &self.hot_units.pos;
            let avoid = self.avoid_targets_for(origin_idx);
            let avoid_empty = avoid.is_empty();
            let mut best: Option<(f32, u32)> = None;
            for &uid in scratch.iter() {
                let Some(u) = units.get(uid as usize) else {
                    continue;
                };
                if !u.alive || u.team == team {
                    continue;
                }
                let upos = hot_pos[uid as usize];
                let dx = upos.x - pos2.x;
                let dz = upos.z - pos2.y;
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
            let tp = self.hot_units.pos[uid as usize];
            if attack_los_clear(terrain, &stats, active, cur_pos, tp) {
                return Some(UnitId(uid));
            }
        }

        // 3. 最近候选被遮挡（少见）：按距离+id 排序后线性扫描，最多记录 8 个遮挡目标。
        {
            let units = &self.units;
            let hot_pos = &self.hot_units.pos;
            let dist2_of = |uid: u32| -> f32 {
                match units.get(uid as usize) {
                    Some(_) => {
                        let upos = hot_pos[uid as usize];
                        let dx = upos.x - pos2.x;
                        let dz = upos.z - pos2.y;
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
            let upos = self.hot_units.pos[uid as usize];
            let dx = upos.x - pos2.x;
            let dz = upos.z - pos2.y;
            let d2 = dx * dx + dz * dz;
            if !d2.is_finite() || d2 > radius2 {
                continue;
            }
            let tid = UnitId(uid);
            if avoid_active(self.avoid_targets_for(origin_idx), tid, tick_index) {
                continue;
            }
            if !attack_los_clear(terrain, &stats, active, cur_pos, upos) {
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

    #[inline]
    pub(crate) fn acquire_auto(
        &mut self,
        ctx: AcquireCtx<'_>,
        scratch: &mut Vec<u32>,
    ) -> Option<UnitId> {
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
                self.hot_units.pos[idx],
                u.stats(),
                u.squad,
                u.manual_order || u.manual_stance.is_some(),
                self.weapon_mode(idx),
            )
        };
        let active = self.units[idx].kind.active_weapon(weapon_mode);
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
                    let tp = self.hot_units.pos[t.0 as usize];
                    if !(los_due && !attack_los_clear(terrain, &stats, active, cur_pos, tp)) {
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
                    let tp = self.hot_units.pos[t.0 as usize];
                    if attack_los_clear(terrain, &stats, active, cur_pos, tp) {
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
            let tp = self.hot_units.pos[t.0 as usize];
            if attack_los_clear(terrain, &stats, active, cur_pos, tp) {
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
    // 索敌网格
    // -----------------------------------------------------------------------

    /// O(N) 重建索敌粗网格（仅存活单位）；大规模稳态使用固定分片并行重建。
    pub(crate) fn rebuild_acquire_grid(&mut self) {
        const ACQUIRE_PARALLEL_MIN_UNITS: usize = 32_768;
        #[cfg(debug_assertions)]
        self.debug_verify_hot_columns();
        let Self {
            units,
            hot_units,
            acquire_grid,
            stage_pool,
            teams: team_stats,
            ..
        } = self;
        let rebuild_serial = |acquire_grid: &mut AcquireGrid| {
            acquire_grid.rebuild(units.iter().enumerate().filter_map(|(idx, u)| {
                if u.alive {
                    let pos = hot_units.pos[idx];
                    Some((idx as u32, u.team, Vec2::new(pos.x, pos.z)))
                } else {
                    None
                }
            }));
        };
        // 小场景（例如 10k 两个阵营各约 5k）串行扫描已经足够快，避免分片桶与归并固定开销。
        if units.len() < ACQUIRE_PARALLEL_MIN_UNITS || stage_pool.workers() <= 1 {
            rebuild_serial(acquire_grid);
            return;
        }
        let teams_aligned = acquire_grid.team_count() == team_stats.len()
            && acquire_grid
                .team_ids()
                .all(|team| team_stats.contains_key(&team));
        if teams_aligned {
            acquire_grid.rebuild_from_hot_parallel(hot_units, stage_pool);
        } else {
            rebuild_serial(acquire_grid);
        }
    }
}

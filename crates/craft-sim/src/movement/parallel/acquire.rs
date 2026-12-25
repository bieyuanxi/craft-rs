use super::super::super::*;
use super::super::skirmish::KiteCommand;
use super::super::steer::{SteerOutcome, SteerResolution};
use super::{MoveState, MoveView, OptFlow};
use crate::tuning::*;
use crate::util::*;

impl MoveState {
    #[inline]
    pub(super) fn avoid_targets(&self) -> &[(UnitId, u64)] {
        if self.has_avoid_targets {
            &self.avoid
        } else {
            &[]
        }
    }

    #[inline]
    pub(super) fn retain_avoid_targets(&mut self, tick_index: u64) {
        if !self.has_avoid_targets {
            return;
        }
        let before = self.avoid.len();
        self.avoid.retain(|&(_, expires)| expires > tick_index);
        if self.avoid.is_empty() {
            self.has_avoid_targets = false;
            self.avoid_dirty = true;
        } else if self.avoid.len() != before {
            self.avoid_dirty = true;
        }
    }

    #[inline]
    pub(super) fn mark_target_avoid(&mut self, target: UnitId, tick_index: u64, ttl: u64) {
        let expires = tick_index.saturating_add(ttl);
        if let Some(entry) = self.avoid.iter_mut().find(|(id, _)| *id == target) {
            entry.1 = expires;
        } else {
            if self.avoid.len() >= MAX_AVOID_TARGETS {
                self.avoid.remove(0);
            }
            self.avoid.push((target, expires));
        }
        self.has_avoid_targets = true;
        self.avoid_dirty = true;
    }

    #[inline]
    fn mark_horse_dirty(&mut self) {
        if self.horse.is_some() {
            self.horse_dirty = true;
        }
    }
}

pub(super) fn resolve_target_steer(
    state: &mut MoveState,
    flow: &mut OptFlow<'_>,
    outcome: SteerOutcome,
    _flow_target: Vec2,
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
            state.mark_target_avoid(target, tick_index, UNREACHABLE_AVOID_TICKS);
            state.stuck_ticks = 0;
            SteerResolution {
                moved: false,
                abandoned: true,
            }
        }
        SteerOutcome::Blocked => {
            if state.stuck_ticks >= STUCK_LIMIT {
                flow.replan();
                state.stuck_ticks = 0;
                state.mark_target_avoid(target, tick_index, UNREACHABLE_AVOID_TICKS);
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

pub(super) fn resolve_order_steer(
    state: &mut MoveState,
    flow: &mut OptFlow<'_>,
    outcome: SteerOutcome,
    _flow_target: Vec2,
) -> bool {
    match outcome {
        SteerOutcome::Moved => true,
        SteerOutcome::Arrived => false,
        SteerOutcome::Unreachable => {
            state.stuck_ticks = 0;
            false
        }
        SteerOutcome::Blocked => {
            if state.stuck_ticks >= STUCK_LIMIT {
                flow.replan();
                state.stuck_ticks = 0;
            }
            false
        }
    }
}

impl MoveView<'_> {
    #[inline]
    pub(super) fn shared_target_usable(
        &self,
        state: &MoveState,
        target: UnitId,
        tick_index: u64,
    ) -> bool {
        let Some(origin) = self.units.get(state.idx) else {
            return false;
        };
        if !origin.alive {
            return false;
        }
        let Some(t) = self.units.get(target.0 as usize) else {
            return false;
        };
        let tpos = self.hot_pos[target.0 as usize];
        if !t.alive || t.team == origin.team || !tpos.is_finite() {
            return false;
        }
        if !state.has_avoid_targets {
            return true;
        }
        !avoid_active(state.avoid_targets(), target, tick_index)
    }

    #[inline]
    pub(super) fn quick_target_usable(
        &self,
        state: &MoveState,
        target: UnitId,
        radius: f32,
        tick_index: u64,
    ) -> bool {
        if !(radius > 0.0 && radius.is_finite()) {
            return false;
        }
        if !self.shared_target_usable(state, target, tick_index) {
            return false;
        }
        let tpos = self.hot_pos[target.0 as usize];
        let dx = tpos.x - state.pos.x;
        let dz = tpos.z - state.pos.z;
        let d2 = dx * dx + dz * dz;
        d2.is_finite() && d2 <= radius * radius
    }

    #[inline]
    pub(super) fn acquire_for_origin(
        &self,
        state: &mut MoveState,
        cur_target: Option<UnitId>,
        radius: f32,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) -> Option<UnitId> {
        if !(radius > 0.0 && radius.is_finite()) {
            return None;
        }
        let idx = state.idx;
        let (team, cur_pos, stats, alive, weapon_mode) = {
            let u = self.units.get(idx)?;
            (
                u.team,
                state.pos,
                u.stats(),
                u.alive,
                state
                    .horse
                    .as_ref()
                    .map_or(WeaponMode::Bow, |h| h.weapon_mode),
            )
        };
        let active = self.units[idx].kind.active_weapon(weapon_mode);
        if !alive || !cur_pos.is_finite() {
            return None;
        }
        let pos2 = Vec2::new(cur_pos.x, cur_pos.z);
        state.retain_avoid_targets(tick_index);

        if let Some(t) = cur_target
            && self.quick_target_usable(state, t, radius, tick_index)
        {
            let tp = self.hot_pos[t.0 as usize];
            if attack_los_clear(self.terrain, &stats, active, cur_pos, tp) {
                return Some(t);
            }
            state.mark_target_avoid(t, tick_index, LOS_AVOID_TICKS);
        }

        self.acquire_grid
            .collect_enemies(team, pos2, radius, scratch);
        if scratch.is_empty() {
            return None;
        }
        let radius2 = radius * radius;

        let nearest = {
            let units = self.units;
            let hot_pos = self.hot_pos;
            let avoid = state.avoid_targets();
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
            let tp = self.hot_pos[uid as usize];
            if attack_los_clear(self.terrain, &stats, active, cur_pos, tp) {
                return Some(UnitId(uid));
            }
        }

        {
            let units = self.units;
            let hot_pos = self.hot_pos;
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
            let upos = self.hot_pos[uid as usize];
            let dx = upos.x - pos2.x;
            let dz = upos.z - pos2.y;
            let d2 = dx * dx + dz * dz;
            if !d2.is_finite() || d2 > radius2 {
                continue;
            }
            let tid = UnitId(uid);
            if avoid_active(state.avoid_targets(), tid, tick_index) {
                continue;
            }
            if !attack_los_clear(self.terrain, &stats, active, cur_pos, upos) {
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
            state.mark_target_avoid(tid, tick_index, LOS_AVOID_TICKS);
        }
        selected
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn acquire_auto(
        &self,
        state: &mut MoveState,
        cur_target: Option<UnitId>,
        refresh: bool,
        radius: f32,
        tick_index: u64,
        active_tick: u64,
        scratch: &mut Vec<u32>,
    ) -> Option<UnitId> {
        if !(radius > 0.0 && radius.is_finite()) || !state.pos.is_finite() {
            return None;
        }
        let u = &self.units[state.idx];
        let manual_targeting = u.manual_order || u.manual_stance.is_some();
        if !manual_targeting
            && let Some(sid) = u.squad
            && let Some(squad) = self.squads.get(sid.0 as usize)
            && squad.target.is_none()
        {
            return None;
        }
        self.acquire_auto_slow(
            state,
            cur_target,
            refresh,
            radius,
            tick_index,
            active_tick,
            scratch,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_auto_slow(
        &self,
        state: &mut MoveState,
        cur_target: Option<UnitId>,
        refresh: bool,
        radius: f32,
        tick_index: u64,
        active_tick: u64,
        scratch: &mut Vec<u32>,
    ) -> Option<UnitId> {
        let idx = state.idx;
        let cur_pos = state.pos;
        if !cur_pos.is_finite() {
            return None;
        }
        let (squad, manual_targeting) = {
            let u = &self.units[idx];
            (u.squad, u.manual_order || u.manual_stance.is_some())
        };

        let los_clear = |state: &MoveState, target: UnitId| -> bool {
            let u = &self.units[idx];
            let stats = u.stats();
            let weapon_mode = state
                .horse
                .as_ref()
                .map_or(WeaponMode::Bow, |h| h.weapon_mode);
            let active = u.kind.active_weapon(weapon_mode);
            let tp = self.hot_pos[target.0 as usize];
            attack_los_clear(self.terrain, &stats, active, cur_pos, tp)
        };

        if !manual_targeting
            && let Some(sid) = squad
            && let Some(squad) = self.squads.get(sid.0 as usize)
        {
            if let Some(t) = squad.target {
                if self.quick_target_usable(state, t, radius, tick_index) {
                    let los_due = active_tick
                        .wrapping_add((idx as u64).wrapping_mul(7))
                        .is_multiple_of(MEMBER_LOS_CHECK_STRIDE);
                    if !(los_due && !los_clear(state, t)) {
                        return Some(t);
                    }
                    state.mark_target_avoid(t, tick_index, LOS_AVOID_TICKS);
                }
                if let Some(t) = cur_target
                    && self.quick_target_usable(state, t, radius, tick_index)
                {
                    if !refresh {
                        return Some(t);
                    }
                    if los_clear(state, t) {
                        return Some(t);
                    }
                    state.mark_target_avoid(t, tick_index, LOS_AVOID_TICKS);
                }
                if refresh {
                    return self.acquire_for_origin(state, None, radius, tick_index, scratch);
                }
                return None;
            }
            return None;
        }

        if let Some(t) = cur_target
            && self.quick_target_usable(state, t, radius, tick_index)
        {
            if !refresh {
                return Some(t);
            }
            if los_clear(state, t) {
                return Some(t);
            }
            state.mark_target_avoid(t, tick_index, LOS_AVOID_TICKS);
        }
        if !refresh {
            return None;
        }
        self.acquire_for_origin(state, None, radius, tick_index, scratch)
    }

    /// 刷新并评估骑射威胁/风筝决策：返回后撤方向或原地停步（leash 上限/受阻）。
    pub(super) fn update_skirmish_decision(
        &self,
        state: &mut MoveState,
        active_tick: u64,
        sk: SkirmisherDef,
        scratch: &mut Vec<u32>,
    ) -> KiteCommand {
        let idx = state.idx;
        let (team, pos2, retreating, next_refresh) = {
            let u = &self.units[idx];
            (
                u.team,
                Vec2::new(state.pos.x, state.pos.z),
                state.horse.as_ref().is_some_and(|s| s.kite_retreating),
                state.horse.as_ref().map_or(0, |s| s.next_threat_refresh),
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
                let vpos = self.hot_pos[uid as usize];
                if !v.alive || v.team == team || !vpos.is_finite() {
                    continue;
                }
                let dx = vpos.x - pos2.x;
                let dz = vpos.z - pos2.y;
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
            if let Some(state_h) = state.horse.as_mut() {
                state_h.skirmish_threat = best.map(|(_, uid)| UnitId(uid));
                state_h.next_threat_refresh =
                    active_tick.saturating_add(sk.threat_refresh_ticks.max(1));
                state.horse_dirty = true;
            }
        }
        let cached = state.horse.as_ref().and_then(|s| s.skirmish_threat);
        let mut threat: Option<(UnitId, f32, Vec2)> = None;
        if let Some(tid) = cached
            && let Some(v) = self.units.get(tid.0 as usize)
            && v.alive
            && v.team != team
            && self.hot_pos[tid.0 as usize].is_finite()
        {
            let vpos = self.hot_pos[tid.0 as usize];
            let tp = Vec2::new(vpos.x, vpos.z);
            let dist = (tp - pos2).length();
            if dist.is_finite() && dist < sk.kite_stop && (retreating || dist <= sk.kite_start) {
                threat = Some((tid, dist, tp));
            }
        }
        let Some((tid, dist, threat_pos)) = threat else {
            if state.horse.is_some() {
                if let Some(state_h) = state.horse.as_mut() {
                    state_h.skirmish_threat = None;
                    state_h.kite_retreating = false;
                    state_h.kite_blocked = false;
                    state_h.kite_anchor = pos2;
                }
                state.horse_dirty = true;
            }
            return KiteCommand::None;
        };
        let (mut retreating, blocked, anchor) = match state.horse.as_ref() {
            Some(state_h) => (
                state_h.kite_retreating,
                state_h.kite_blocked,
                state_h.kite_anchor,
            ),
            None => (false, false, pos2),
        };
        if blocked {
            if state.horse.is_some() {
                if let Some(state_h) = state.horse.as_mut() {
                    state_h.skirmish_threat = Some(tid);
                    state_h.kite_retreating = false;
                    state_h.kite_blocked = true;
                }
                state.mark_horse_dirty();
            }
            return KiteCommand::Hold;
        }
        if dist <= sk.kite_start {
            retreating = true;
        }
        if dist >= sk.kite_stop {
            if state.horse.is_some() {
                if let Some(state_h) = state.horse.as_mut() {
                    state_h.skirmish_threat = None;
                    state_h.kite_retreating = false;
                    state_h.kite_blocked = false;
                    state_h.kite_anchor = pos2;
                }
                state.horse_dirty = true;
            }
            return KiteCommand::None;
        }
        if !retreating {
            if state.horse.is_some() {
                if let Some(state_h) = state.horse.as_mut() {
                    state_h.kite_retreating = false;
                    state_h.kite_anchor = pos2;
                }
                state.horse_dirty = true;
            }
            return KiteCommand::None;
        }
        if state.horse.is_some() {
            if let Some(state_h) = state.horse.as_mut() {
                state_h.skirmish_threat = Some(tid);
                state_h.kite_retreating = true;
            }
            state.horse_dirty = true;
        }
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

    #[inline]
    pub(super) fn cleanup_target_for(&self, state: &MoveState, tick_index: u64) -> Option<UnitId> {
        let u = self.units.get(state.idx)?;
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
        if !is_valid_enemy_target(self.units, u.team, target) {
            return None;
        }
        if avoid_unreachable(state.avoid_targets(), target, tick_index) {
            return None;
        }
        Some(target)
    }

    #[inline]
    pub(super) fn spin_timer(&self, idx: usize) -> f32 {
        if self
            .units
            .get(idx)
            .is_none_or(|u| u.kind != UnitKind::RoseKnight)
        {
            return 0.0;
        }
        self.rose_states
            .get(&(idx as u32))
            .map_or(0.0, |state| state.spin_timer)
    }
}

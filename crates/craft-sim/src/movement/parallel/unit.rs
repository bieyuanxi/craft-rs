use super::super::super::*;
use super::super::MoveUnitCtx;
use super::super::skirmish::KiteCommand;
use super::super::steer::{MomentumStep, SteerOutcome};
use super::{AvoidUpdate, MoveShardOut, MoveSide, MoveState, MoveView, OptFlow, acquire};
use crate::parallel::shard_range;
use crate::tuning::*;
use crate::util::*;

impl AvoidUpdate {
    fn from_slice(entries: &[(UnitId, u64)]) -> Self {
        let len = entries.len().min(MAX_AVOID_TARGETS);
        let mut out = [(UnitId(0), 0u64); MAX_AVOID_TARGETS];
        out[..len].copy_from_slice(&entries[..len]);
        Self {
            len: len as u8,
            entries: out,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_shard(
    view: &MoveView<'_>,
    block_start: usize,
    block_end: usize,
    shards: usize,
    shard: usize,
    out: &mut MoveShardOut,
    budget_available: bool,
    momentum_steps: [MomentumStep; 3],
    dt: f32,
    tick_index: u64,
) {
    out.units.clear();
    out.sides.clear();
    out.any_replan = false;
    out.first_miss = None;
    out.state.clear_steer_caches();
    let mut flow = OptFlow::new(view.flow_cache, budget_available);
    let len = block_end - block_start;
    let range = shard_range(len, shards, shard);
    for off in range {
        let idx = block_start + off;
        let u = &view.units[idx];
        if !u.alive {
            continue;
        }
        let stride = u.lod_stride.max(1) as u64;
        let phase = u.lod_phase as u64;
        if stride > 1 && tick_index % stride != phase {
            continue;
        }
        out.state.load(view, idx);
        flow.begin_unit();
        compute_unit(
            view,
            &mut out.state,
            &mut out.scratch,
            &mut flow,
            momentum_steps,
            dt,
            tick_index,
        );
        if out.state.replan_requested {
            out.any_replan = true;
        }
        if out.first_miss.is_none()
            && let Some(cell) = out.state.first_miss_cell
        {
            out.first_miss = Some((idx as u32, cell));
        }
        let avoid_dirty = out.state.avoid_dirty;
        let horse_dirty = out.state.horse_dirty;
        out.units.push(out.state.to_out());
        if avoid_dirty || horse_dirty {
            let avoid = avoid_dirty.then(|| AvoidUpdate::from_slice(&out.state.avoid));
            let horse = horse_dirty.then(|| out.state.horse.clone()).flatten();
            if avoid.is_some() || horse.is_some() {
                out.sides.push(MoveSide {
                    idx: idx as u32,
                    horse,
                    avoid,
                });
            }
        }
    }
}

fn compute_unit(
    view: &MoveView<'_>,
    state: &mut MoveState,
    scratch: &mut Vec<u32>,
    flow: &mut OptFlow<'_>,
    momentum_steps: [MomentumStep; 3],
    dt: f32,
    tick_index: u64,
) {
    compute_unit_inner(view, state, scratch, flow, momentum_steps, dt, tick_index);
    state.first_miss_cell = flow.first_miss;
    state.replan_requested = flow.replanned;
}

fn compute_unit_inner(
    view: &MoveView<'_>,
    state: &mut MoveState,
    scratch: &mut Vec<u32>,
    flow: &mut OptFlow<'_>,
    momentum_steps: [MomentumStep; 3],
    dt: f32,
    tick_index: u64,
) {
    let idx = state.idx;
    let stride = view.units[idx].lod_stride.max(1) as u64;
    let dt = dt * stride as f32;
    let momentum_step = momentum_steps[((stride as usize).saturating_sub(1)).min(2)];
    let start_pos = state.pos;
    let start_xz = Vec2::new(start_pos.x, start_pos.z);
    // 每个活跃单位本 tick 只做一次世界->导航格映射；后续脱困/流场/移动/高度采样复用。
    let nav_cell = start_xz
        .is_finite()
        .then(|| view.nav_grid.world_to_cell(start_xz))
        .flatten();
    let nav_height = nav_cell.and_then(|c| view.nav_grid.height(c.0, c.1));
    state.nav_cell = nav_cell;
    state.nav_height = nav_height;
    if view.escape_unwalkable(state, dt) {
        view.update_unit_momentum(state, start_xz, momentum_step);
        state.state = UnitState::Moving;
        state.charge = 0.0;
        return;
    }
    // 旋转大剑期间原地施放：不移动、不转向，仅保留动量/失调衰减。
    if view.spin_timer(idx) > 0.0 {
        view.update_unit_momentum(state, start_xz, momentum_step);
        state.state = UnitState::Attacking;
        state.charge = 0.0;
        return;
    }

    let (
        MoveUnitCtx {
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
        },
        squad_cleanup,
    ) = {
        let u = &view.units[idx];
        let squad = u.squad.and_then(|sid| view.squads.get(sid.0 as usize));
        let stance = if let Some(stance) = u.manual_stance {
            stance
        } else if let Some(sq) = squad {
            sq.stance
        } else {
            u.stance
        };
        let solo_control = u.uses_solo_order();
        let (order, formation_radius, routing, rout_target, order_offset, reached_dest) =
            if solo_control {
                (view.orders[idx], 0.0, false, Vec2::ZERO, Vec2::ZERO, false)
            } else if let Some(sq) = squad {
                (
                    sq.order,
                    sq.formation_radius,
                    sq.routing,
                    sq.rout_target,
                    sq.order_offset,
                    sq.reached_dest,
                )
            } else {
                (view.orders[idx], 0.0, false, Vec2::ZERO, Vec2::ZERO, false)
            };
        let slot = if u.manual_order {
            Vec2::ZERO
        } else {
            u.slot_offset
        };
        // 非单兵控制的小队成员：把清剿判定所需上下文一次性带出，避免每 tick 重复查小队/单位。
        let squad_cleanup = if solo_control {
            None
        } else {
            squad.map(|sq| {
                (
                    sq.stance,
                    sq.routing,
                    sq.manual_control,
                    sq.cleanup_sweep,
                    sq.cleanup_target,
                )
            })
        };
        (
            MoveUnitCtx {
                order,
                stance,
                formation_radius,
                routing,
                rout_target,
                order_offset,
                reached_dest,
                slot,
                team: u.team,
                stats: u.stats(),
                cur_target: u.target,
                attack_cooldown: u.attack_cooldown,
                charge: u.charge,
                stagger: u.stagger,
                impact_cooldown: u.impact_cooldown,
                kind: u.kind,
                solo_control,
                charge_arrived: u.charge_arrived,
                weapon_mode: state
                    .horse
                    .as_ref()
                    .map_or(WeaponMode::Bow, |h| h.weapon_mode),
            },
            squad_cleanup,
        )
    };
    let skirmisher = kind.def().skirmisher;
    let shock_cavalry = kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY);
    let active = kind.active_weapon(weapon_mode);
    let weapon_range = active.range;
    let weapon_is_ranged = active.is_ranged;
    let cur_pos = start_pos;
    if stagger > 0.0 {
        stats.speed *= (1.0 - STAGGER_SPEED_SLOW * stagger.clamp(0.0, 1.0)).max(0.2);
    }
    if !routing && shock_cavalry {
        stats.speed *= 1.0 + CAVALRY_CHARGE_SPEED_BONUS * charge.clamp(0.0, 1.0);
    }
    let pressing = !weapon_is_ranged
        && skirmisher.is_none()
        && stagger < PRESS_STAGGER_LIMIT
        && impact_cooldown <= 0.0
        && ((!charge_arrived
            && order
                .as_ref()
                .is_some_and(|o| matches!(o, Order::Charge { .. })))
            || (shock_cavalry && charge >= PRESS_CHARGE_MIN));
    let pos2 = start_xz;
    let slot_total = order_offset + slot;
    if routing {
        let outcome = view.steer_unit(
            state,
            flow,
            rout_target,
            None,
            0.0,
            stats.speed * ROUT_SPEED_MULT,
            dt,
        );
        let _ = acquire::resolve_order_steer(state, flow, outcome, rout_target);
        view.update_unit_momentum(state, start_xz, momentum_step);
        state.target = None;
        state.state = UnitState::Routing;
        state.charge = 0.0;
        return;
    }
    let active_tick = tick_index / stride;
    let refresh = active_tick
        .wrapping_add(idx as u64)
        .is_multiple_of(ACQUIRE_STRIDE);
    let auto_radius = auto_acquire_radius(stats, stance);
    let mut new_target: Option<UnitId> = None;
    let mut moved = false;

    let kite_command = match (&order, skirmisher, weapon_mode, stance) {
        (None, Some(sk), WeaponMode::Bow, st) if st != Stance::HoldFire => {
            view.update_skirmish_decision(state, active_tick, sk, scratch)
        }
        (Some(Order::AttackMove { .. }), Some(sk), WeaponMode::Bow, st)
            if st != Stance::HoldFire =>
        {
            view.update_skirmish_decision(state, active_tick, sk, scratch)
        }
        (Some(Order::AttackTarget { .. }), Some(sk), WeaponMode::Bow, st)
            if st != Stance::HoldFire =>
        {
            view.update_skirmish_decision(state, active_tick, sk, scratch)
        }
        _ => KiteCommand::None,
    };
    if kite_command != KiteCommand::None {
        new_target = match &order {
            Some(Order::AttackTarget { target: tid })
                if is_valid_enemy_target(view.units, team, *tid) =>
            {
                Some(*tid)
            }
            _ => view.acquire_auto(
                state,
                cur_target,
                refresh,
                auto_radius,
                tick_index,
                active_tick,
                scratch,
            ),
        };
        if let KiteCommand::Retreat(away) = kite_command {
            let retreat_speed = stats.speed;
            let dest =
                view.clamp_to_map(pos2 + away * (skirmisher.map_or(8.0, |s| s.kite_stop) + 2.0));
            let outcome = view.steer_unit(state, flow, dest, None, 0.0, retreat_speed, dt);
            match outcome {
                SteerOutcome::Moved => moved = true,
                SteerOutcome::Arrived => {}
                SteerOutcome::Blocked | SteerOutcome::Unreachable => {
                    if state.stuck_ticks >= SKIRMISH_STUCK_LIMIT
                        || outcome == SteerOutcome::Unreachable
                    {
                        state.stuck_ticks = 0;
                        let mut dirty = false;
                        if let Some(horse) = state.horse.as_mut() {
                            horse.kite_blocked = true;
                            horse.kite_retreating = false;
                            dirty = true;
                        }
                        if dirty {
                            state.horse_dirty = true;
                        }
                    }
                }
            }
        }
    } else {
        match &order {
            Some(Order::Hold) | Some(Order::Stop) => {
                if stance != Stance::HoldFire {
                    new_target = view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        auto_radius,
                        tick_index,
                        active_tick,
                        scratch,
                    );
                }
            }
            Some(Order::Move { target: dest }) => {
                if stance != Stance::HoldFire {
                    new_target = view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        auto_radius,
                        tick_index,
                        active_tick,
                        scratch,
                    );
                }
                let dest_slot = *dest + slot_total;
                let outcome = view.steer_formation(
                    state,
                    flow,
                    dest_slot,
                    Some(*dest),
                    formation_radius,
                    slot_total,
                    stats.speed,
                    dt,
                );
                moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
            }
            Some(Order::AttackMove { target: dest }) => {
                let dest_slot = *dest + slot_total;
                // 小队成员使用 AI 维护的 reached_dest；仅单兵控制才需要每 tick 计算距离。
                let still_marching = if solo_control {
                    (((pos2 - slot_total) - *dest).length()) > DIRECT_NEAR
                } else {
                    !reached_dest
                };
                let cleanup_eligible = squad_cleanup.is_some_and(
                    |(sq_stance, sq_routing, sq_manual_control, _, _)| {
                        sq_stance == Stance::Aggressive && !sq_routing && !sq_manual_control
                    },
                );
                let cleanup_sweep = if cleanup_eligible {
                    squad_cleanup.and_then(|(_, _, _, sweep, _)| sweep)
                } else {
                    None
                };
                let cleanup_target = if cleanup_eligible {
                    squad_cleanup
                        .and_then(|(_, _, _, _, target)| target)
                        .filter(|&target| {
                            is_valid_enemy_target(view.units, team, target)
                                && !avoid_unreachable(state.avoid_targets(), target, tick_index)
                        })
                } else {
                    None
                };
                let in_cleanup = cleanup_sweep.is_some() || cleanup_target.is_some();
                if stance == Stance::Aggressive && still_marching && !in_cleanup {
                    let enemy = view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        weapon_range,
                        tick_index,
                        active_tick,
                        scratch,
                    );
                    let mut can_hit = false;
                    if let Some(enemy) = enemy {
                        let epos3 = view.units[enemy.0 as usize].pos;
                        let epos = Vec2::new(epos3.x, epos3.z);
                        let dist = (epos - pos2).length();
                        can_hit = !pressing
                            && dist <= weapon_range
                            && attack_los_clear(view.terrain, &stats, active, cur_pos, epos3);
                        new_target = Some(enemy);
                    }
                    if !can_hit {
                        let outcome = view.steer_formation(
                            state,
                            flow,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            stats.speed,
                            dt,
                        );
                        moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                    }
                } else if stance == Stance::HoldFire {
                    let outcome = view.steer_formation(
                        state,
                        flow,
                        dest_slot,
                        Some(*dest),
                        formation_radius,
                        slot_total,
                        stats.speed,
                        dt,
                    );
                    moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                } else {
                    let (enemy, from_cleanup) = match view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        auto_radius,
                        tick_index,
                        active_tick,
                        scratch,
                    ) {
                        Some(enemy) => (Some(enemy), false),
                        None if stance == Stance::Aggressive => {
                            (view.cleanup_target_for(state, tick_index), true)
                        }
                        None => (None, false),
                    };
                    if let Some(enemy) = enemy {
                        let epos3 = view.units[enemy.0 as usize].pos;
                        let epos = Vec2::new(epos3.x, epos3.z);
                        let dist = (epos - pos2).length();
                        let can_hit = !(pressing && stance == Stance::Aggressive)
                            && dist <= weapon_range
                            && attack_los_clear(view.terrain, &stats, active, cur_pos, epos3);
                        if can_hit {
                            new_target = Some(enemy);
                        } else if stance == Stance::Aggressive {
                            let outcome = if from_cleanup {
                                view.steer_unit(state, flow, epos, None, 0.0, stats.speed, dt)
                            } else {
                                view.steer_pursuit(
                                    state,
                                    flow,
                                    epos,
                                    Some(epos),
                                    0.0,
                                    stats.speed,
                                    dt,
                                )
                            };
                            let res = acquire::resolve_target_steer(
                                state, flow, outcome, epos, enemy, tick_index,
                            );
                            moved |= res.moved;
                            if res.abandoned {
                                new_target = None;
                                let dest_slot = *dest + slot_total;
                                let o2 = view.steer_formation(
                                    state,
                                    flow,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    stats.speed,
                                    dt,
                                );
                                moved |= acquire::resolve_order_steer(state, flow, o2, *dest);
                            } else {
                                new_target = Some(enemy);
                            }
                        } else {
                            new_target = Some(enemy);
                            let dest_slot = *dest + slot_total;
                            let outcome = view.steer_formation(
                                state,
                                flow,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                stats.speed,
                                dt,
                            );
                            moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                        }
                    } else if let Some(point) = cleanup_sweep {
                        let outcome =
                            view.steer_unit(state, flow, point, None, 0.0, stats.speed, dt);
                        moved |= acquire::resolve_order_steer(state, flow, outcome, point);
                    } else {
                        let outcome = view.steer_formation(
                            state,
                            flow,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            stats.speed,
                            dt,
                        );
                        moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                    }
                }
            }
            Some(Order::AttackTarget { target: tid }) => {
                if is_valid_enemy_target(view.units, team, *tid) {
                    new_target = Some(*tid);
                    let tpos3 = view.units[tid.0 as usize].pos;
                    let tpos = Vec2::new(tpos3.x, tpos3.z);
                    let dist = (tpos - pos2).length();
                    let can_hit = !pressing
                        && dist <= weapon_range
                        && attack_los_clear(view.terrain, &stats, active, cur_pos, tpos3);
                    if !can_hit {
                        let outcome =
                            view.steer_pursuit(state, flow, tpos, Some(tpos), 0.0, stats.speed, dt);
                        match outcome {
                            SteerOutcome::Moved => moved = true,
                            SteerOutcome::Unreachable => {
                                state.stuck_ticks = 0;
                            }
                            SteerOutcome::Blocked => {
                                if state.stuck_ticks >= STUCK_LIMIT {
                                    flow.replan();
                                    state.stuck_ticks = 0;
                                }
                            }
                            SteerOutcome::Arrived => {}
                        }
                    }
                } else if stance != Stance::HoldFire {
                    new_target = view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        auto_radius,
                        tick_index,
                        active_tick,
                        scratch,
                    );
                }
            }
            Some(Order::Charge { target: dest }) => {
                let charge_speed = if skirmisher.is_some() {
                    stats.speed
                } else {
                    stats.speed * CHARGE_SPEED_MULT
                };
                let dest_slot = *dest + slot_total;
                let mut arrived = charge_arrived;
                if !arrived && ((pos2 - slot_total) - *dest).length() <= CHARGE_ARRIVE_RADIUS {
                    arrived = true;
                    state.charge_arrived = true;
                }
                if stance == Stance::HoldFire {
                    if !arrived {
                        let outcome = view.steer_formation(
                            state,
                            flow,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            charge_speed,
                            dt,
                        );
                        moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                    }
                } else {
                    let enemy = view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        stats.vision_range,
                        tick_index,
                        active_tick,
                        scratch,
                    );
                    if let Some(enemy) = enemy {
                        let epos3 = view.units[enemy.0 as usize].pos;
                        let epos = Vec2::new(epos3.x, epos3.z);
                        let dist = (epos - pos2).length();
                        let line_clear =
                            attack_los_clear(view.terrain, &stats, active, cur_pos, epos3);
                        let can_hit = !pressing && dist <= weapon_range && line_clear;
                        let hold_attack = !pressing
                            && cur_target == Some(enemy)
                            && attack_cooldown > 0.0
                            && dist <= weapon_range + ATTACK_HOLD_MARGIN
                            && line_clear;
                        let keep_pressing = skirmisher.is_some();
                        if (can_hit || hold_attack) && !keep_pressing {
                            new_target = Some(enemy);
                        } else if arrived && !keep_pressing {
                            let outcome = view.steer_pursuit(
                                state,
                                flow,
                                epos,
                                Some(epos),
                                0.0,
                                charge_speed,
                                dt,
                            );
                            let res = acquire::resolve_target_steer(
                                state, flow, outcome, epos, enemy, tick_index,
                            );
                            moved |= res.moved;
                            new_target = if res.abandoned { None } else { Some(enemy) };
                        } else {
                            new_target = Some(enemy);
                            let outcome = view.steer_formation(
                                state,
                                flow,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                charge_speed,
                                dt,
                            );
                            moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                        }
                    } else if !arrived {
                        let outcome = view.steer_formation(
                            state,
                            flow,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            charge_speed,
                            dt,
                        );
                        moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
                    }
                }
            }
            Some(Order::Retreat { target: dest }) => {
                new_target = if skirmisher.is_some() && stance != Stance::HoldFire {
                    view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        auto_radius,
                        tick_index,
                        active_tick,
                        scratch,
                    )
                } else {
                    None
                };
                let dest_slot = *dest + slot_total;
                let outcome = view.steer_formation(
                    state,
                    flow,
                    dest_slot,
                    Some(*dest),
                    formation_radius,
                    slot_total,
                    stats.speed,
                    dt,
                );
                moved |= acquire::resolve_order_steer(state, flow, outcome, *dest);
            }
            _ => {
                if stance != Stance::HoldFire {
                    let enemy = view.acquire_auto(
                        state,
                        cur_target,
                        refresh,
                        auto_radius,
                        tick_index,
                        active_tick,
                        scratch,
                    );
                    new_target = enemy;
                    if let Some(enemy) = enemy
                        && stance == Stance::Aggressive
                    {
                        let epos3 = view.units[enemy.0 as usize].pos;
                        let epos = Vec2::new(epos3.x, epos3.z);
                        let dist = (epos - pos2).length();
                        let can_hit = !pressing
                            && dist <= weapon_range
                            && attack_los_clear(view.terrain, &stats, active, cur_pos, epos3);
                        if !can_hit {
                            let outcome = view.steer_pursuit(
                                state,
                                flow,
                                epos,
                                Some(epos),
                                0.0,
                                stats.speed,
                                dt,
                            );
                            let res = acquire::resolve_target_steer(
                                state, flow, outcome, epos, enemy, tick_index,
                            );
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

    state.target = new_target;
    state.state = if moved {
        UnitState::Moving
    } else {
        UnitState::Idle
    };
    if kind.def().can_charge {
        if moved {
            state.charge = (state.charge + dt / CAVALRY_CHARGE_BUILD_TIME).min(1.0);
        } else {
            state.charge = (state.charge - dt / CAVALRY_CHARGE_DECAY_TIME).max(0.0);
        }
    } else {
        state.charge = 0.0;
    }
    view.update_unit_momentum(state, start_xz, momentum_step);
}

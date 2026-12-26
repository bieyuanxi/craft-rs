//! Phase 2.3 弓骑兵骑射/风筝移动（SparseSet `HorseArcherState`）。
//!
//! 在主 Movement 系统之前运行：仅遍历带 `HorseArcherState` 的弓骑兵实体，
//! 维护 4 tick 错峰威胁缓存与 9m→14m 滞回后撤（最大 leash 18m），
//! 后撤受阻或脱战则回退到通用目标追击/流场移动内核；主 `move_units` 跳过弓骑兵。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{UnitId, Vec2};
use craft_sim_api::UnitState;
use craft_sim_kernel::UnitKind;

use crate::acquire::EcsAcquireGrid;
use crate::components::{
    HorseArcherState, SimHealth, SimIdentity, SimLod, SimMotion, SimOrderState, SimPose,
};
use crate::movement::{MoveCtx, TURN_RATE, move_one, try_move_xz, wrap_angle};
use crate::orders::{OrderMode, Stance};
use crate::resources::{SimClock, SimDenseIndex, SimNav, SimSpecialUnits, SimSquads, StageTimings};

#[inline]
fn turn_toward(pose: &mut SimPose, target_pos: Vec2, dt: f32) {
    let cur = Vec2::new(pose.pos.x, pose.pos.z);
    let delta = target_pos - cur;
    let dist = delta.length();
    if dist <= 1e-4 {
        return;
    }
    let desired = delta.x.atan2(delta.y);
    let max_turn = TURN_RATE * dt;
    let diff = wrap_angle(desired - pose.yaw);
    pose.yaw += diff.clamp(-max_turn, max_turn);
}

/// 弓骑兵移动/风筝系统：必须在 `movement::move_units` 之前运行。
#[allow(clippy::too_many_arguments)]
pub fn update_skirmishers(
    mut query: Query<(
        &SimIdentity,
        &SimHealth,
        &mut SimPose,
        &mut SimMotion,
        &SimOrderState,
        &SimLod,
        &mut HorseArcherState,
    )>,
    grid: Res<EcsAcquireGrid>,
    dense_index: Res<SimDenseIndex>,
    nav: Option<Res<SimNav>>,
    clock: Res<SimClock>,
    special: Res<SimSpecialUnits>,
    squads: Res<SimSquads>,
    mut timings: ResMut<StageTimings>,
) {
    let started = Instant::now();
    if special.horse_archers.is_empty() {
        timings.skirmish_ms = 0.0;
        return;
    }
    let Some(nav) = nav else {
        timings.skirmish_ms = 0.0;
        return;
    };
    let dt = clock.dt;
    let tick = clock.tick;
    let ranges: [f32; UnitKind::COUNT] = std::array::from_fn(|idx| {
        UnitKind::from_index(idx).map_or(0.0, |kind| kind.default_stats().attack_range)
    });
    let ctx = MoveCtx {
        dense_index: &dense_index,
        acquire: &grid,
        ranges: &ranges,
        squads: &squads,
    };

    for (identity, health, mut pose, mut motion, order, lod, mut state) in query.iter_mut() {
        if health.hp <= 0.0 {
            continue;
        }
        let stride = lod.stride.max(1) as u64;
        if stride > 1 && tick % stride != u64::from(lod.phase) {
            continue;
        }
        let dt_eff = dt * stride as f32;
        let kind = identity.kind;
        let Some(sk) = kind.def().skirmisher else {
            // 非骑射兵种若意外带有该组件，回退到通用移动。
            move_one(
                identity,
                &mut pose,
                &mut motion,
                order,
                &nav.grid,
                &nav.flows,
                &ctx,
                dt_eff,
            );
            continue;
        };
        let cur = Vec2::new(pose.pos.x, pose.pos.z);
        if order.state == UnitState::Routing {
            state.kite_target = None;
            state.kite_retreating = false;
            state.kite_blocked = false;
            move_one(
                identity,
                &mut pose,
                &mut motion,
                order,
                &nav.grid,
                &nav.flows,
                &ctx,
                dt_eff,
            );
            continue;
        }

        // 风筝仅对 Auto/AttackMove/AttackTarget 且非 HoldFire 生效；
        // Move/Retreat/Hold/Stop/Charge 保持指令路线（与主线骑射规则一致）。
        let kite_allowed = order.stance != Stance::HoldFire
            && matches!(
                order.order_mode,
                OrderMode::Auto | OrderMode::AttackMove | OrderMode::AttackTarget
            );
        if !kite_allowed {
            state.kite_target = None;
            state.kite_retreating = false;
            state.kite_blocked = false;
            state.kite_anchor = cur;
            move_one(
                identity,
                &mut pose,
                &mut motion,
                order,
                &nav.grid,
                &nav.flows,
                &ctx,
                dt_eff,
            );
            continue;
        }

        // 4 tick 错峰刷新最近威胁缓存（粗网格查询半径 = kite_stop）。
        if tick >= state.next_threat_refresh {
            state.kite_target = grid
                .nearest_enemy(identity.team, cur, sk.kite_stop)
                .map(|(id, _)| UnitId(id));
            state.next_threat_refresh = tick.saturating_add(sk.threat_refresh_ticks.max(1));
        }

        let mut threat: Option<(Vec2, f32)> = None;
        if let Some(tid) = state.kite_target
            && let Some(td) = dense_index.get(tid)
            && td < grid.dense_alive.len()
            && grid.dense_alive[td] != 0
            && grid.dense_team[td] != identity.team.0
        {
            let tp = grid.dense_pos[td];
            let dist = (tp - cur).length();
            if dist.is_finite()
                && dist < sk.kite_stop
                && (state.kite_retreating || dist <= sk.kite_start)
            {
                threat = Some((tp, dist));
            }
        }

        let Some((threat_pos, threat_dist)) = threat else {
            state.kite_target = None;
            state.kite_retreating = false;
            state.kite_blocked = false;
            state.kite_anchor = cur;
            move_one(
                identity,
                &mut pose,
                &mut motion,
                order,
                &nav.grid,
                &nav.flows,
                &ctx,
                dt_eff,
            );
            continue;
        };

        if state.kite_blocked {
            motion.momentum = Vec2::ZERO;
            turn_toward(&mut pose, threat_pos, dt_eff);
            continue;
        }
        if threat_dist <= sk.kite_start {
            state.kite_retreating = true;
        }
        if !state.kite_retreating {
            state.kite_anchor = cur;
            move_one(
                identity,
                &mut pose,
                &mut motion,
                order,
                &nav.grid,
                &nav.flows,
                &ctx,
                dt_eff,
            );
            continue;
        }
        if (cur - state.kite_anchor).length() >= sk.leash_radius {
            motion.momentum = Vec2::ZERO;
            turn_toward(&mut pose, threat_pos, dt_eff);
            continue;
        }

        let d = cur - threat_pos;
        let len = d.length();
        let away = if len.is_finite() && len > 1e-4 {
            d / len
        } else {
            Vec2::new(1.0, 0.0)
        };
        let speed = if identity.speed.is_finite() && identity.speed > 0.0 {
            identity.speed
        } else {
            0.0
        };
        let step = speed * dt_eff;
        if step <= 0.0 {
            motion.momentum = Vec2::ZERO;
            continue;
        }
        let desired = cur + away * step;
        let next = try_move_xz(&nav.grid, cur, desired);
        let moved = next - cur;
        if moved.length() <= 1e-5 {
            state.kite_blocked = true;
            motion.momentum = Vec2::ZERO;
            motion.stuck_ticks = motion.stuck_ticks.saturating_add(1);
            continue;
        }
        motion.stuck_ticks = 0;
        pose.pos.x = next.x;
        pose.pos.z = next.y;
        pose.pos.y = nav.grid.surface_height_at_world(next).unwrap_or(pose.pos.y);
        motion.momentum = if dt_eff > 0.0 {
            moved / dt_eff
        } else {
            Vec2::ZERO
        };
        let desired_yaw = away.x.atan2(away.y);
        let max_turn = TURN_RATE * dt_eff;
        let diff = wrap_angle(desired_yaw - pose.yaw);
        pose.yaw += diff.clamp(-max_turn, max_turn);
    }
    timings.skirmish_ms = started.elapsed().as_secs_f64() * 1000.0;
}

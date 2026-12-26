//! Phase 1 Movement 垂直切片：连续热 Table 列切片 + 共享流场 + 私有 TaskPool 分片。
//!
//! 该内核复用 `craft-nav` 的 `NavGrid`/`FlowField`（与主线同源的流场采样与移动约束），
//! 省略完整 AI/战斗/阵型/骑射等冷逻辑，用于验证 ECS 列布局与确定性并行架构的可测收益。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{UnitId, Vec2};
use craft_nav::{FlowField, NavGrid};
use craft_sim_api::UnitState;
use craft_sim_kernel::{UnitKind, UnitTraits};

use crate::acquire::EcsAcquireGrid;
use crate::components::{
    SimHealth, SimIdentity, SimLod, SimMotion, SimOrderState, SimPose, SkirmisherState,
};
use crate::orders::{OrderMode, Stance};
use crate::resources::{
    SimClock, SimDenseIndex, SimFlowPrefetch, SimIndex, SimNav, SimPool, SimSquads, StageTimings,
};
use crate::separation::{SEP_MAX_SPEED, SepScratch, sep_cell_span};

/// 固定逻辑分片数，与物理 worker 数解耦；仅影响任务切分，不改变每单位结果。
const MOVEMENT_SHARDS: usize = 64;
pub(crate) const TURN_RATE: f32 = 10.0;
const DIRECT_NEAR: f32 = 4.0;
/// 连续受阻达到该 tick 数后登记 `SkirmisherState` 不可达避让（约 1s @32Hz）。
const STUCK_AVOID_TICKS: u32 = 32;
/// 卡死避让 TTL（约 10s @32Hz，与主线 UNREACHABLE_AVOID_TICKS 同口径）。
const STUCK_AVOID_TTL_TICKS: u64 = 320;
/// AttackMove 行军途中按单位错峰检查近身敌人的步长（tick）；错峰保证确定性并避免每 tick 全员查询。
const LOCAL_ENGAGE_STRIDE: u64 = 4;

#[derive(Clone, Copy)]
pub(crate) struct MoveCtx<'a> {
    pub(crate) dense_index: &'a SimDenseIndex,
    pub(crate) acquire: &'a EcsAcquireGrid,
    pub(crate) ranges: &'a [f32; UnitKind::COUNT],
    pub(crate) squads: &'a SimSquads,
}

#[inline]
pub(crate) fn sample_flow_dir(flows: &[Option<FlowField>], slot: u16, pos: Vec2) -> Vec2 {
    flows
        .get(slot as usize)
        .and_then(Option::as_ref)
        .map(|flow| flow.sample_world(pos))
        .unwrap_or(Vec2::ZERO)
}

#[inline]
pub(crate) fn wrap_angle(mut a: f32) -> f32 {
    let pi = std::f32::consts::PI;
    let tau = std::f32::consts::TAU;
    a = (a + pi).rem_euclid(tau) - pi;
    if a < -pi { a + tau } else { a }
}

#[inline]
fn move_segment(grid: &NavGrid, cur: Vec2, cur_cell: (i32, i32), desired: Vec2) -> Vec2 {
    let legal = |cand: Vec2| -> bool {
        match grid.world_to_cell(cand) {
            Some(cell) if cell == cur_cell => true,
            Some(cell) => grid.is_walkable(cell.0, cell.1) && grid.can_step(cur_cell, cell),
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
pub(crate) fn try_move_xz(grid: &NavGrid, cur: Vec2, desired: Vec2) -> Vec2 {
    if !cur.is_finite() || !desired.is_finite() {
        return cur;
    }
    let Some(cell) = grid.world_to_cell(cur) else {
        return cur;
    };
    if !grid.is_walkable(cell.0, cell.1) {
        return cur;
    }
    let delta = desired - cur;
    let dist = delta.length();
    if !dist.is_finite() || dist <= 1e-9 {
        return cur;
    }
    let max_seg = (grid.cell_size() * 0.5).max(0.25);
    if dist <= max_seg {
        return move_segment(grid, cur, cell, desired);
    }
    let dir = delta / dist;
    let steps = ((dist / max_seg).ceil() as usize).clamp(2, 64);
    let seg_len = dist / steps as f32;
    let mut pos = cur;
    let mut c = cell;
    for step in 0..steps {
        let target = if step + 1 == steps {
            desired
        } else {
            pos + dir * seg_len
        };
        let next = move_segment(grid, pos, c, target);
        if (next - pos).length() <= 1e-6 {
            break;
        }
        pos = next;
        let Some(next_cell) = grid.world_to_cell(pos) else {
            break;
        };
        c = next_cell;
    }
    pos
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn move_one(
    identity: &SimIdentity,
    pose: &mut SimPose,
    motion: &mut SimMotion,
    order: &SimOrderState,
    grid: &NavGrid,
    flows: &[Option<FlowField>],
    ctx: &MoveCtx<'_>,
    dt: f32,
) {
    let mut cur = Vec2::new(pose.pos.x, pose.pos.z);
    // 击退脉冲位移（分离/能力冲击写入 motion.knockback），指数衰减。
    if motion.knockback.length_squared() > 1e-8 {
        let desired = cur + motion.knockback * dt;
        let next = try_move_xz(grid, cur, desired);
        pose.pos.x = next.x;
        pose.pos.z = next.y;
        pose.pos.y = grid.surface_height_at_world(next).unwrap_or(pose.pos.y);
        cur = Vec2::new(pose.pos.x, pose.pos.z);
        motion.knockback *= (-6.0 * dt).exp();
        if motion.knockback.length_squared() < 1e-6 {
            motion.knockback = Vec2::ZERO;
        }
    }

    let kind = identity.kind;
    let def = kind.def();
    let can_charge = def.can_charge;
    let shock_cavalry = def.traits.contains(UnitTraits::SHOCK_CAVALRY);
    let routing = order.state == UnitState::Routing;
    let squad = order
        .squad
        .and_then(|sid| ctx.squads.states.get(sid.0 as usize));
    let slot_total = if routing {
        Vec2::ZERO
    } else {
        squad.map_or(Vec2::ZERO, |s| s.order_offset) + order.slot_offset
    };
    let base_speed = if identity.speed.is_finite() && identity.speed > 0.0 {
        identity.speed
    } else {
        0.0
    };
    let stagger_factor = (1.0 - 0.5 * motion.stagger.clamp(0.0, 1.0)).max(0.5);
    let mut speed = base_speed * stagger_factor;
    motion.stagger = (motion.stagger - dt * 0.35).max(0.0);

    let target_info = order.target.and_then(|tid| {
        let td = ctx.dense_index.get(tid)?;
        if td >= ctx.acquire.dense_alive.len()
            || ctx.acquire.dense_alive[td] == 0
            || ctx.acquire.dense_team[td] == identity.team.0
        {
            return None;
        }
        let target_pos = ctx.acquire.dense_pos[td];
        let delta = target_pos - cur;
        let dist = delta.length();
        dist.is_finite().then_some((target_pos, delta, dist))
    });

    let mut move_dir: Option<Vec2> = None;
    let mut move_dist = 0.0_f32;
    let mut charge_building = false;

    let mode = order.order_mode;
    let stance = order.stance;
    if routing {
        if let Some(target) = order.order_target {
            speed *= crate::acquire::ROUT_SPEED_MULT;
            let delta = target - cur;
            let dist = delta.length();
            if dist.is_finite() && dist > 1e-3 {
                move_dir = Some(delta / dist);
                move_dist = dist;
            }
        }
    } else if mode == OrderMode::Retreat {
        if let Some(target) = order.order_target {
            let dest = target + slot_total;
            let delta = dest - cur;
            let dist = delta.length();
            if delta.is_finite() && dist > 1e-3 {
                let direct = delta / dist;
                let probe = cur - slot_total;
                let flow_dir = sample_flow_dir(flows, order.flow_slot, probe);
                let dir = if dist > DIRECT_NEAR && flow_dir.length_squared() > 1e-8 {
                    flow_dir.normalize()
                } else {
                    direct
                };
                move_dir = Some(dir);
                move_dist = dist;
            }
        }
    } else if let Some((_target_pos, delta, dist)) = target_info {
        let range = ctx.ranges[kind.index()];
        // Move 指令保持阵型行军；其余行动指令进入射程后停步交给 Combat。
        if dist <= range && mode != OrderMode::Move {
            motion.momentum = Vec2::ZERO;
            motion.stuck_ticks = 0;
            if dist > 1e-4 {
                let dir = delta / dist;
                let target_yaw = dir.x.atan2(dir.y);
                let max_turn = TURN_RATE * dt;
                let diff = wrap_angle(target_yaw - pose.yaw);
                pose.yaw += diff.clamp(-max_turn, max_turn);
            }
            if can_charge {
                motion.charge = (motion.charge - dt / 0.7).max(0.0);
            }
            return;
        }
        let chase = match mode {
            OrderMode::Charge | OrderMode::AttackTarget => true,
            OrderMode::AttackMove => {
                stance == Stance::Aggressive
                    && squad.is_some_and(|s| s.attack_move && s.reached_dest)
            }
            OrderMode::Auto => stance == Stance::Aggressive,
            OrderMode::Hold | OrderMode::Stop | OrderMode::Move | OrderMode::Retreat => false,
        };
        if chase {
            if mode == OrderMode::Charge {
                speed *= 1.4;
                if shock_cavalry {
                    speed *= 1.0 + 0.35 * motion.charge.clamp(0.0, 1.0);
                }
            }
            if dist > 1e-4 {
                move_dir = Some(delta / dist);
                move_dist = (dist - range).max(0.0);
            }
            charge_building = can_charge || mode == OrderMode::Charge;
        } else if let Some(target) = order.order_target {
            let dest = target + slot_total;
            let delta = dest - cur;
            let dist = delta.length();
            if delta.is_finite() && dist > 1e-3 {
                let direct = delta / dist;
                let dir = if dist > DIRECT_NEAR {
                    let flow_dir = sample_flow_dir(flows, order.flow_slot, cur);
                    if flow_dir.length_squared() > 1e-8 {
                        flow_dir.normalize()
                    } else {
                        direct
                    }
                } else {
                    direct
                };
                move_dir = Some(dir);
                move_dist = dist;
                charge_building = can_charge;
            }
        } else {
            // Hold/Stop 等无移动目标指令：射程外原地待命。
            motion.momentum = Vec2::ZERO;
            motion.stuck_ticks = 0;
            if can_charge {
                motion.charge = (motion.charge - dt / 0.7).max(0.0);
            }
            return;
        }
    } else if let Some(target) = order.order_target {
        let (dest, use_flow) = if let Some(squad) = squad
            && mode.is_attack_move()
            && squad.reached_dest
            && let Some(sweep) = squad.cleanup_sweep
        {
            (sweep, false)
        } else {
            (target + slot_total, true)
        };
        let delta = dest - cur;
        let dist = delta.length();
        if delta.is_finite() && dist > 1e-3 {
            let direct = delta / dist;
            let dir = if use_flow && dist > DIRECT_NEAR {
                let probe = cur - slot_total;
                let flow_dir = sample_flow_dir(flows, order.flow_slot, probe);
                if flow_dir.length_squared() > 1e-8 {
                    flow_dir.normalize()
                } else {
                    direct
                }
            } else {
                direct
            };
            move_dir = Some(dir);
            move_dist = dist;
            charge_building = can_charge;
        }
    }

    if charge_building && can_charge {
        motion.charge = (motion.charge + dt / 1.2).clamp(0.0, 1.0);
    } else if can_charge {
        motion.charge = (motion.charge - dt / 0.7).max(0.0);
    }

    let Some(dir) = move_dir else {
        motion.momentum = Vec2::ZERO;
        motion.stuck_ticks = 0;
        return;
    };
    let step = (speed * dt).min(move_dist.max(0.0));
    if step <= 0.0 {
        motion.momentum = Vec2::ZERO;
        return;
    }
    let desired = cur + dir * step;
    let mut next = try_move_xz(grid, cur, desired);
    let mut moved = next - cur;
    if moved.length() <= 1e-6 {
        // 沿垂直方向滑动，避免凸角/障碍边缘锁死（与主线 steering 一致）。
        let perp = Vec2::new(-dir.y, dir.x);
        for sign in [1.0f32, -1.0f32] {
            let cand_dir = Vec2::new(perp.x * sign, perp.y * sign);
            let cand = try_move_xz(grid, cur, cur + cand_dir * step);
            let cand_moved = cand - cur;
            if cand_moved.length() > 1e-6 {
                next = cand;
                moved = cand_moved;
                break;
            }
        }
    }
    if moved.length() <= 1e-6 {
        motion.momentum = Vec2::ZERO;
        motion.stuck_ticks = motion.stuck_ticks.saturating_add(1);
        return;
    }
    motion.stuck_ticks = 0;
    pose.pos.x = next.x;
    pose.pos.z = next.y;
    pose.pos.y = grid.surface_height_at_world(next).unwrap_or(pose.pos.y);
    motion.momentum = if dt > 0.0 { moved / dt } else { Vec2::ZERO };
    let target_yaw = moved.x.atan2(moved.y);
    let max_turn = TURN_RATE * dt;
    let diff = wrap_angle(target_yaw - pose.yaw);
    pose.yaw += diff.clamp(-max_turn, max_turn);
}

/// AttackMove 行军途中近身接敌：主线在行军时逐单位检测武器射程内敌人并停步开火/接战；
/// ECS v3 的小队共享目标只覆盖队长附近目标，若只依赖共享目标会让大量队员穿过敌阵继续行军。
/// 这里用上一 tick 的 Separation 细网格做确定性的错峰近身索敌，找到射程内最近敌人后把该单位
/// `order.target` 覆盖为本地目标并停步，后续由 Combat 阶段正常攻击。
#[allow(clippy::too_many_arguments)]
fn engage_local_enemy_attack_move(
    identities: &[SimIdentity],
    healths: &[SimHealth],
    dense: usize,
    pose: &mut SimPose,
    motion: &mut SimMotion,
    order: &mut SimOrderState,
    ctx: &MoveCtx<'_>,
    sep: &SepScratch,
    dt: f32,
    tick: u64,
) {
    if healths.get(dense).is_none_or(|h| h.hp <= 0.0)
        || order.order_mode != OrderMode::AttackMove
        || order.stance != Stance::Aggressive
        || matches!(order.state, UnitState::Routing | UnitState::Dead)
    {
        return;
    }
    let identity = &identities[dense];
    let range = ctx.ranges[identity.kind.index()];
    if !range.is_finite() || range <= 0.0 {
        return;
    }
    let cur = Vec2::new(pose.pos.x, pose.pos.z);
    if !cur.is_finite() {
        return;
    }
    // 当前目标仍在射程内：已进入交战，保持停步（Combat 阶段接敌）。
    if let Some(tid) = order.target
        && let Some(td) = ctx.dense_index.get(tid)
        && td < ctx.acquire.dense_alive.len()
        && ctx.acquire.dense_alive[td] != 0
        && ctx.acquire.dense_team[td] != identity.team.0
    {
        let tpos = ctx.acquire.dense_pos[td];
        let dist = (tpos - cur).length();
        if dist.is_finite() && dist <= range {
            motion.momentum = Vec2::ZERO;
            return;
        }
    }
    if tick.wrapping_add(u64::from(identity.sim_id.0)) % LOCAL_ENGAGE_STRIDE != 0 {
        return;
    }
    if sep.grid_tick == 0 || sep.cols == 0 || sep.rows == 0 {
        return;
    }
    let margin = range + SEP_MAX_SPEED * dt.max(0.0) + 0.05;
    let Some((x0, x1, z0, z1)) = sep_cell_span(
        sep,
        cur.x - margin,
        cur.x + margin,
        cur.y - margin,
        cur.y + margin,
    ) else {
        return;
    };
    let max_range2 = range * range;
    let cols = sep.cols;
    let mut best: Option<(f32, u32, usize)> = None;
    for cz in z0..=z1 {
        for cx in x0..=x1 {
            let mut raw = sep.heads[cz * cols + cx];
            while raw != u32::MAX {
                let cand = raw as usize;
                raw = sep.next[cand];
                if cand >= ctx.acquire.dense_alive.len()
                    || ctx.acquire.dense_alive[cand] == 0
                    || ctx.acquire.dense_team[cand] == identity.team.0
                {
                    continue;
                }
                let Some(cand_identity) = identities.get(cand) else {
                    continue;
                };
                let cpos = ctx.acquire.dense_pos[cand];
                let dx = cpos.x - cur.x;
                let dz = cpos.y - cur.y;
                let dist2 = dx * dx + dz * dz;
                if !dist2.is_finite() || dist2 > max_range2 {
                    continue;
                }
                let sim_id = cand_identity.sim_id.0;
                let better = match best {
                    None => true,
                    Some((bd, bid, _)) => dist2 < bd || (dist2 == bd && sim_id < bid),
                };
                if better {
                    best = Some((dist2, sim_id, cand));
                }
            }
        }
    }
    if let Some((_, _, target_dense)) = best {
        let target_id = identities[target_dense].sim_id;
        order.target = Some(target_id);
        motion.momentum = Vec2::ZERO;
        motion.stuck_ticks = 0;
        if let Some(tpos) = ctx.acquire.dense_pos.get(target_dense) {
            let delta = *tpos - cur;
            if delta.length_squared() > 1e-8 {
                let desired = delta.x.atan2(delta.y);
                let max_turn = TURN_RATE * dt;
                pose.yaw += wrap_angle(desired - pose.yaw).clamp(-max_turn, max_turn);
            }
        }
        if identity.kind.def().can_charge {
            motion.charge = (motion.charge - dt / 0.7).max(0.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn move_range(
    identities: &[SimIdentity],
    healths: &[SimHealth],
    base_dense: usize,
    poses: &mut [SimPose],
    motions: &mut [SimMotion],
    orders: &mut [SimOrderState],
    lods: &[SimLod],
    sep: &SepScratch,
    grid: &NavGrid,
    flows: &[Option<FlowField>],
    ctx: &MoveCtx<'_>,
    dt: f32,
    tick: u64,
    stuck_requests: &mut Vec<(u32, u32)>,
) {
    for i in 0..poses.len() {
        let dense = base_dense + i;
        if healths[dense].hp <= 0.0 || identities[dense].kind == UnitKind::HorseArcher {
            continue;
        }
        let lod = &lods[i];
        let stride = lod.stride.max(1) as u64;
        if stride > 1 && tick % stride != u64::from(lod.phase) {
            continue;
        }
        let dt = dt * stride as f32;
        move_one(
            &identities[dense],
            &mut poses[i],
            &mut motions[i],
            &orders[i],
            grid,
            flows,
            ctx,
            dt,
        );
        engage_local_enemy_attack_move(
            identities,
            healths,
            dense,
            &mut poses[i],
            &mut motions[i],
            &mut orders[i],
            ctx,
            sep,
            dt,
            tick,
        );
        if motions[i].stuck_ticks >= STUCK_AVOID_TICKS {
            motions[i].stuck_ticks = 0;
            if !orders[i].manual_order
                && let Some(target) = orders[i].target
            {
                stuck_requests.push((identities[dense].sim_id.0, target.0));
            }
        }
    }
}

/// 将本 tick 实际位移同步为 `UnitState::Moving/Idle`（保留 Routing/Dead），
/// 供 GUI 投影/渲染层驱动行走肢体动画；主线移动阶段同样每 tick 维护该状态。
pub fn refresh_movement_states(world: &mut World) {
    let mut query = world.query_filtered::<(&SimHealth, &SimMotion, &mut SimOrderState), ()>();
    let Ok(iter) = query.contiguous_iter_mut(world) else {
        return;
    };
    for (healths, motions, mut orders) in iter {
        let orders = orders.bypass_change_detection();
        for i in 0..orders.len() {
            if healths[i].hp <= 0.0 {
                continue;
            }
            if matches!(orders[i].state, UnitState::Routing | UnitState::Dead) {
                continue;
            }
            orders[i].state = if motions[i].momentum.length_squared() > 1e-8 {
                UnitState::Moving
            } else {
                UnitState::Idle
            };
        }
    }
}

/// Movement 前置：后台投机预取 + 按确定性 due_tick 每 tick 安装最多 1 张到期流场。
/// 后台完成时序不影响结果与哈希：未就绪时同步计算等价的 `FlowField`。
pub fn prepare_flow_fields(world: &mut World) {
    let started = Instant::now();
    let tick = world.resource::<SimClock>().tick;
    let has_requests = world
        .get_resource::<SimNav>()
        .is_some_and(|nav| !nav.flow_requests.is_empty());
    if !has_requests {
        let mut timings = world.resource_mut::<StageTimings>();
        timings.flow_ms = 0.0;
        timings.flow_sync_ms = 0.0;
        return;
    }
    let mut sync_ms = 0.0f64;
    world.resource_scope(|world, mut nav: Mut<SimNav>| {
        world.resource_scope(|_world, prefetch: Mut<SimFlowPrefetch>| {
            prefetch.sync_epoch(nav.flow_epoch);
            prefetch.drain_results();
            prefetch.submit_pending(&mut nav);
            for _ in 0..SimNav::FLOW_COMPUTE_BUDGET_PER_TICK {
                let Some(request) = nav.first_due_request(tick) else {
                    break;
                };
                let field = match prefetch.take_staged(nav.flow_epoch, request.slot, request.cell) {
                    Some(field) => {
                        prefetch.note_staged_hit();
                        field
                    }
                    None => {
                        prefetch.note_sync_fallback();
                        let t = Instant::now();
                        let field = FlowField::compute(&nav.grid, request.cell);
                        sync_ms += t.elapsed().as_secs_f64() * 1000.0;
                        field
                    }
                };
                nav.remove_first_request();
                nav.install_flow(request.slot, field);
            }
            prefetch.submit_pending(&mut nav);
        });
    });
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut timings = world.resource_mut::<StageTimings>();
    timings.flow_ms = elapsed_ms;
    timings.flow_sync_ms = sync_ms;
}

/// Movement 阶段：独占系统通过 `Query::contiguous_iter_mut` 获取热 Table 列切片，
/// 在私有 `bevy_tasks::TaskPool` 上按固定分片并行执行。
pub fn move_units(world: &mut World) {
    let started = Instant::now();
    if world.get_resource::<SimNav>().is_none() {
        world.resource_mut::<StageTimings>().movement_ms = 0.0;
        return;
    }
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let ranges: [f32; UnitKind::COUNT] = std::array::from_fn(|idx| {
        UnitKind::from_index(idx).map_or(0.0, |kind| kind.default_stats().attack_range)
    });
    let mut stuck_requests: Vec<(u32, u32)> = Vec::new();
    world.resource_scope(|world, nav: Mut<SimNav>| {
        world.resource_scope(|world, acquire: Mut<EcsAcquireGrid>| {
            world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
                world.resource_scope(|world, squads: Mut<SimSquads>| {
                    world.resource_scope(|world, pool: Mut<SimPool>| {
                        world.resource_scope(|world, sep: Mut<SepScratch>| {
                            let mut query = world.query_filtered::<(
                                &SimIdentity,
                                &SimHealth,
                                &mut SimPose,
                                &mut SimMotion,
                                &mut SimOrderState,
                                &SimLod,
                            ), ()>();
                            let Ok(iter) = query.contiguous_iter_mut(world) else {
                                return;
                            };
                            for (
                                identities,
                                healths,
                                mut poses,
                                mut motions,
                                mut orders,
                                lods,
                            ) in iter
                            {
                                let poses = poses.bypass_change_detection();
                                let motions = motions.bypass_change_detection();
                                let orders = orders.bypass_change_detection();
                                let len = identities.len();
                                if len == 0 {
                                    continue;
                                }
                                let ctx = MoveCtx {
                                    dense_index: &dense_index,
                                    acquire: &acquire,
                                    ranges: &ranges,
                                    squads: &squads,
                                };
                                if pool.workers <= 1 || len < 4096 {
                                    move_range(
                                        identities,
                                        healths,
                                        0,
                                        poses,
                                        motions,
                                        orders,
                                        lods,
                                        &sep,
                                        &nav.grid,
                                        &nav.flows,
                                        &ctx,
                                        dt,
                                        tick,
                                        &mut stuck_requests,
                                    );
                                    continue;
                                }
                                let chunk_size = len.div_ceil(MOVEMENT_SHARDS).max(1);
                                let mut works: Vec<(
                                    usize,
                                    &mut [SimPose],
                                    &mut [SimMotion],
                                    &mut [SimOrderState],
                                )> = Vec::new();
                                let mut p_iter = poses.chunks_mut(chunk_size);
                                let mut m_iter = motions.chunks_mut(chunk_size);
                                let mut o_iter = orders.chunks_mut(chunk_size);
                                let mut base = 0usize;
                                while let (Some(p_chunk), Some(m_chunk), Some(o_chunk)) =
                                    (p_iter.next(), m_iter.next(), o_iter.next())
                                {
                                    let chunk_len = p_chunk.len();
                                    works.push((base, p_chunk, m_chunk, o_chunk));
                                    base += chunk_len;
                                }
                                let grid = &nav.grid;
                                let flows = &nav.flows;
                                let sep_ref = &sep;
                                let ranges_ref = &ranges;
                                let chunk_requests = pool.pool().scope(|scope| {
                                    for (base, p_chunk, m_chunk, o_chunk) in works {
                                        let chunk_len = p_chunk.len();
                                        let lod_slice = &lods[base..base + chunk_len];
                                        scope.spawn(async move {
                                            debug_assert_eq!(p_chunk.len(), chunk_len);
                                            debug_assert_eq!(m_chunk.len(), chunk_len);
                                            debug_assert_eq!(o_chunk.len(), chunk_len);
                                            let mut reqs = Vec::new();
                                            let chunk_ctx = MoveCtx {
                                                dense_index: ctx.dense_index,
                                                acquire: ctx.acquire,
                                                ranges: ranges_ref,
                                                squads: ctx.squads,
                                            };
                                            move_range(
                                                identities,
                                                healths,
                                                base,
                                                p_chunk,
                                                m_chunk,
                                                o_chunk,
                                                lod_slice,
                                                sep_ref,
                                                grid,
                                                flows,
                                                &chunk_ctx,
                                                dt,
                                                tick,
                                                &mut reqs,
                                            );
                                            reqs
                                        });
                                    }
                                });
                                for reqs in chunk_requests {
                                    stuck_requests.extend(reqs);
                                }
                            }
                        });
                    });
                });
            });
        });
    });
    if !stuck_requests.is_empty() {
        stuck_requests.sort_unstable();
        stuck_requests.dedup();
        let tick = world.resource::<SimClock>().tick;
        let entities: Vec<(Entity, UnitId)> = {
            let index = world.resource::<SimIndex>();
            stuck_requests
                .into_iter()
                .filter_map(|(unit, target)| {
                    index
                        .get(UnitId(unit))
                        .map(|entity| (entity, UnitId(target)))
                })
                .collect()
        };
        for (entity, target) in entities {
            world.entity_mut(entity).insert(SkirmisherState {
                avoid_target: Some(target),
                avoid_until_tick: tick.saturating_add(STUCK_AVOID_TTL_TICKS),
            });
        }
    }
    world.resource_mut::<StageTimings>().movement_ms = started.elapsed().as_secs_f64() * 1000.0;
}

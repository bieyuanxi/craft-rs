//! Phase 2.2 火场地形/灼烧阶段（SparseSet `Burning` 能力组件）。
//!
//! - 火油罐弹丸落地时在 `projectile` 阶段生成 `SimFirePatch`（4s 火场、2.8m 半径），
//!   同时结算 1.5m 初始爆燃；
//! - Fire 阶段每 0.125s 刷新火场范围内敌方单位的 `Burning` SparseSet 组件；
//! - 灼烧按真实 tick 每 0.5s 跳伤 4 点（经 `effective_damage` 远程护甲/克制结算），
//!   火场结束后余烬 1.5s；`Burning` 动态增删不改变热 Table 布局；
//! - 复用 Separation 链式桶网格（含位移 slack）查询火场候选，避免额外空间索引重建。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{TeamId, Vec2, Vec3};
use craft_sim_api::{SimEvent, UnitState};
use craft_sim_kernel::{UnitKind, effective_damage};

use crate::combat::{DEATH_MORALE_COST, HIT_MORALE_COEF};
use crate::components::{Burning, SimCombat, SimHealth, SimIdentity, SimOrderState, SimPose};
use crate::resources::{
    SimClock, SimEventBuffer, SimFireState, SimIndex, SimParams, SimSquads, StageTimings,
};
use crate::separation::{SEP_MAX_SPEED, SepScratch, sep_cell_span};

pub(crate) const FIRE_PATCH_SECONDS: f32 = 4.0;
pub(crate) const FIRE_PATCH_REFRESH_SECONDS: f32 = 0.125;
pub(crate) const FIRE_BURN_LINGER_SECONDS: f32 = 1.5;
pub(crate) const FIRE_BURN_TICK_SECONDS: f32 = 0.5;
pub(crate) const FIRE_PATCH_RADIUS: f32 = 2.8;
pub(crate) const FIRE_IMPACT_RADIUS: f32 = 1.5;
pub(crate) const FIRE_IMPACT_DAMAGE: f32 = 6.0;
pub(crate) const FIRE_BURN_DAMAGE: f32 = 4.0;
pub(crate) const FIRE_BURN_MORALE: f32 = 0.008;
pub(crate) const FIRE_VERTICAL_TOLERANCE: f32 = 2.0;
pub(crate) const MAX_FIRE_PATCHES: usize = 256;

#[inline]
pub(crate) fn seconds_to_ticks(seconds: f32, hz: u32) -> u32 {
    (seconds * hz.max(1) as f32).round().max(1.0) as u32
}

/// 火场候选查询（复用分离网格 + 当前位姿精确过滤）。
#[allow(clippy::too_many_arguments)]
fn patch_candidates(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    center: Vec3,
    radius: f32,
    owner_team: TeamId,
    slack: f32,
    out: &mut Vec<usize>,
) {
    out.clear();
    if radius <= 0.0 || !radius.is_finite() {
        return;
    }
    let c2 = Vec2::new(center.x, center.z);
    let margin = radius + slack + 0.05;
    let Some((x0, x1, z0, z1)) = sep_cell_span(
        scratch,
        c2.x - margin,
        c2.x + margin,
        c2.y - margin,
        c2.y + margin,
    ) else {
        return;
    };
    let r2 = radius * radius;
    let cols = scratch.cols;
    for cz in z0..=z1 {
        for cx in x0..=x1 {
            let mut raw = scratch.heads[cz * cols + cx];
            while raw != u32::MAX {
                let dense = raw as usize;
                raw = scratch.next[dense];
                let Some(id) = identities.get(dense) else {
                    continue;
                };
                if id.team == owner_team {
                    continue;
                }
                let Some(health) = healths.get(dense) else {
                    continue;
                };
                if health.hp <= 0.0 {
                    continue;
                }
                let pose = &poses[dense];
                if (pose.pos.y - center.y).abs() > FIRE_VERTICAL_TOLERANCE {
                    continue;
                }
                let p = Vec2::new(pose.pos.x, pose.pos.z);
                if (p - c2).length_squared() <= r2 + 1e-4 {
                    out.push(dense);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
}

/// Fire 阶段：推进火场生命周期/刷新 Burning、结算灼烧跳伤并清理过期/死亡 Burning 组件。
pub fn fire_system(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let hz = world.resource::<SimParams>().tick_hz.max(1);
    let has_patches = world
        .get_resource::<SimFireState>()
        .is_some_and(|f| !f.patches.is_empty());
    let has_burning = has_patches
        || world
            .get_resource::<SimFireState>()
            .is_some_and(|f| f.burning_active)
        || world
            .query_filtered::<Entity, With<Burning>>()
            .iter(world)
            .next()
            .is_some();
    if !has_patches && !has_burning {
        if let Some(mut fire) = world.get_resource_mut::<SimFireState>() {
            fire.burning_active = false;
        }
        world.resource_mut::<StageTimings>().fire_ms = 0.0;
        return;
    }

    let slack = SEP_MAX_SPEED * dt.max(0.0) + 1e-3;
    let refresh_interval = seconds_to_ticks(FIRE_PATCH_REFRESH_SECONDS, hz);
    let linger_ticks = seconds_to_ticks(FIRE_BURN_LINGER_SECONDS, hz);
    let burn_interval = seconds_to_ticks(FIRE_BURN_TICK_SECONDS, hz);
    let mut ignitions: Vec<(Entity, u32, UnitKind)> = Vec::new();

    // 1) 推进火场计时；到期刷新 tick 时收集范围内敌方单位，随后添加/刷新 Burning。
    world.resource_scope(|world, mut fire: Mut<SimFireState>| {
        if fire.patches.is_empty() {
            return;
        }
        world.resource_scope(|world, sep: Mut<SepScratch>| {
            world.resource_scope(|world, sim_index: Mut<SimIndex>| {
                let mut query = world.query_filtered::<(&SimIdentity, &SimPose, &SimHealth), ()>();
                let tables: Vec<(&[SimIdentity], &[SimPose], &[SimHealth])> = query
                    .contiguous_iter(world)
                    .map(|iter| iter.collect())
                    .unwrap_or_default();
                let single = (tables.len() == 1 && sep.grid_tick == tick).then_some(tables[0]);
                let mut buf: Vec<usize> = Vec::new();
                for patch in fire.patches.iter_mut() {
                    if patch.remaining_ticks == 0 {
                        continue;
                    }
                    if patch.refresh_countdown == 0 {
                        if let Some((identities, poses, healths)) = single {
                            patch_candidates(
                                &sep,
                                identities,
                                poses,
                                healths,
                                patch.pos,
                                patch.radius,
                                patch.owner_team,
                                slack,
                                &mut buf,
                            );
                            for &dense in &buf {
                                if let Some(identity) = identities.get(dense)
                                    && let Some(entity) = sim_index.get(identity.sim_id)
                                {
                                    ignitions.push((entity, linger_ticks, patch.attacker));
                                }
                            }
                        }
                        patch.refresh_countdown = refresh_interval;
                    }
                    patch.refresh_countdown = patch.refresh_countdown.saturating_sub(1);
                    patch.remaining_ticks = patch.remaining_ticks.saturating_sub(1);
                }
                fire.patches.retain(|p| p.remaining_ticks > 0);
            });
        });
    });

    for (entity, ticks, attacker) in ignitions {
        if let Some(mut burning) = world.get_mut::<Burning>(entity) {
            burning.ticks_remaining = ticks;
            burning.remaining = ticks as f32 * dt;
            burning.burn_ratio = 1.0;
        } else {
            world.entity_mut(entity).insert(Burning {
                remaining: ticks as f32 * dt,
                burn_ratio: 1.0,
                tick_timer: 0,
                ticks_remaining: ticks,
                attacker,
            });
        }
    }

    // 2) 灼烧跳伤与生命周期（所有 Burning 实体按 SparseSet 迭代；死亡/到期移除组件）。
    let mut to_remove: Vec<Entity> = Vec::new();
    let mut burn_deaths: Vec<SimEvent> = Vec::new();
    let mut kept_burning = false;
    world.resource_scope(|world, mut squads: Mut<SimSquads>| {
        let mut query = world.query_filtered::<(
            Entity,
            &mut Burning,
            &mut SimHealth,
            &mut SimOrderState,
            &mut SimCombat,
            &SimIdentity,
            &SimPose,
        ), With<Burning>>();
        for (entity, mut burning, mut health, mut order, mut combat, identity, pose) in
            query.iter_mut(world)
        {
            let should_damage = burning.tick_timer == 0;
            if should_damage {
                let damage =
                    effective_damage(burning.attacker, identity.kind, FIRE_BURN_DAMAGE, true);
                let squad_id = order.squad;
                if let Some(sid) = squad_id
                    && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                {
                    let max_hp = identity.kind.default_stats().max_hp;
                    if max_hp.is_finite() && max_hp > 0.0 {
                        let ratio = (damage / max_hp).clamp(0.0, 1.0);
                        let hit_loss = HIT_MORALE_COEF * ratio / sq.member_count.max(8) as f32;
                        sq.morale = (sq.morale - hit_loss).clamp(0.0, 1.0);
                        sq.last_damage_tick = sq.last_damage_tick.max(tick);
                    }
                }
                health.hp -= damage;
                if health.hp <= 0.0 {
                    health.hp = 0.0;
                    order.state = UnitState::Dead;
                    order.target = None;
                    *combat = SimCombat::default();
                    burn_deaths.push(SimEvent::UnitDied {
                        id: identity.sim_id,
                        team: identity.team,
                        kind: identity.kind,
                        pos: pose.pos,
                    });
                    if let Some(sid) = squad_id
                        && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                    {
                        let share = DEATH_MORALE_COST / sq.member_count.max(1) as f32;
                        sq.morale = (sq.morale - share).clamp(0.0, 1.0);
                        sq.last_damage_tick = sq.last_damage_tick.max(tick);
                    }
                    burning.ticks_remaining = 0;
                    to_remove.push(entity);
                    continue;
                }
                // 灼烧额外士气冲击（骑兵类 ×1.5）。
                if let Some(sid) = squad_id
                    && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                {
                    let mult = if matches!(identity.kind, UnitKind::Cavalry | UnitKind::HorseArcher)
                    {
                        1.5
                    } else {
                        1.0
                    };
                    sq.morale = (sq.morale - FIRE_BURN_MORALE * mult).clamp(0.0, 1.0);
                    sq.last_damage_tick = sq.last_damage_tick.max(tick);
                }
            }
            if should_damage {
                burning.tick_timer = burn_interval;
            }
            burning.tick_timer = burning.tick_timer.saturating_sub(1);
            burning.ticks_remaining = burning.ticks_remaining.saturating_sub(1);
            burning.remaining = burning.ticks_remaining as f32 * dt;
            burning.burn_ratio =
                (burning.ticks_remaining as f32 / linger_ticks as f32).clamp(0.0, 1.0);
            if burning.ticks_remaining == 0 {
                burning.tick_timer = 0;
                to_remove.push(entity);
            } else {
                kept_burning = true;
            }
        }
    });
    for entity in to_remove {
        world.entity_mut(entity).remove::<Burning>();
    }
    if !burn_deaths.is_empty() {
        world
            .resource_mut::<SimEventBuffer>()
            .events
            .extend(burn_deaths);
    }
    world.resource_mut::<SimFireState>().burning_active = kept_burning;

    world.resource_mut::<StageTimings>().fire_ms = started.elapsed().as_secs_f64() * 1000.0;
}

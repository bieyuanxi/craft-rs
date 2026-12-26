//! Phase 2.1 弹丸阶段：复用 Separation 网格（含位移 slack）做扫掠碰撞与溅射查询。
//!
//! 关键优化：不再每 tick 为弹丸重建 500k 单位细网格，而是直接复用 Separation 阶段已经
//! 建好的链式桶网格（网格位置为分离位移前坐标），查询时按分离最大位移 `SEP_MAX_SPEED*dt`
//! 扩大 AABB，并用当前 `SimPose` 精确过滤/命中判定；进入本阶段时只读取组件列切片。
//! 仍不依赖地形体素（平坦 y<=0 地面命中）。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{TeamId, TerrainQuery, Vec2, Vec3};
use craft_sim_kernel::{ProjectileKind, UnitKind, effective_damage};
use craft_voxel::VoxelWorld;

use crate::arrows::{ScheduledArrow, SimArrowShots};
use crate::combat::{
    ARTILLERY_MORALE_SHOCK, DamageQueue, SimProjectile, SimProjectiles, apply_damage_queue,
};
use crate::components::{SimHealth, SimIdentity, SimOrderState, SimPose};
use crate::fire::{
    FIRE_IMPACT_DAMAGE, FIRE_IMPACT_RADIUS, FIRE_PATCH_RADIUS, FIRE_PATCH_SECONDS,
    MAX_FIRE_PATCHES, seconds_to_ticks,
};
use crate::resources::{
    SimClock, SimDenseIndex, SimFirePatch, SimFireState, SimNav, SimParams, SimPool, SimTerrain,
    SimTerrainEvents, StageTimings,
};
use crate::separation::{SEP_MAX_SPEED, SepScratch};

const SEP_CELL_EMPTY: u32 = u32::MAX;
const MAX_SUBSTEP_DIST: f32 = 0.5;
const MAX_SUBSTEPS: usize = 64;
const UNIT_HIT_HEIGHT: f32 = 2.2;
const LONG_ARROW_SPEED_FACTOR_MIN: f32 = 0.70;
const LONG_ARROW_SPEED_FACTOR_MAX: f32 = 1.25;

#[inline]
fn alive_effective(healths: &[SimHealth], dmg: &DamageQueue, dense: usize) -> bool {
    healths
        .get(dense)
        .copied()
        .unwrap_or(SimHealth { hp: 0.0 })
        .hp
        - dmg.pending(dense)
        > 0.0
}

#[inline]
fn cell_span(
    scratch: &SepScratch,
    lo_x: f32,
    hi_x: f32,
    lo_z: f32,
    hi_z: f32,
) -> Option<(usize, usize, usize, usize)> {
    if scratch.cols == 0 || scratch.rows == 0 || scratch.cell_size <= 0.0 {
        return None;
    }
    let inv = 1.0 / scratch.cell_size;
    let max_cx = (scratch.cols - 1) as f32;
    let max_cz = (scratch.rows - 1) as f32;
    let fx0 = ((lo_x - scratch.origin.x) * inv).floor();
    let fx1 = ((hi_x - scratch.origin.x) * inv).floor();
    let fz0 = ((lo_z - scratch.origin.y) * inv).floor();
    let fz1 = ((hi_z - scratch.origin.y) * inv).floor();
    if !fx0.is_finite() || !fx1.is_finite() || !fz0.is_finite() || !fz1.is_finite() {
        return None;
    }
    Some((
        fx0.clamp(0.0, max_cx) as usize,
        fx1.clamp(0.0, max_cx) as usize,
        fz0.clamp(0.0, max_cz) as usize,
        fz1.clamp(0.0, max_cz) as usize,
    ))
}

/// 收集扫掠线段 (prev,next) 所有可能命中的敌方单位候选（不含 pending damage 过滤）。
/// 并行阶段只做只读空间查询；pending 伤害跳过与最终选择在顺序结算阶段保持原语义。
#[allow(clippy::too_many_arguments)]
fn collect_segment_candidates(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    prev: Vec3,
    next: Vec3,
    team: TeamId,
    slack: f32,
    out: &mut Vec<ProjectileCandidate>,
) {
    if scratch.grid_tick == 0 || identities.is_empty() {
        return;
    }
    let p0 = Vec2::new(prev.x, prev.z);
    let p1 = Vec2::new(next.x, next.z);
    let margin = scratch.max_radius.max(0.0) + slack + 0.05;
    let Some((x0, x1, z0, z1)) = cell_span(
        scratch,
        p0.x.min(p1.x) - margin,
        p0.x.max(p1.x) + margin,
        p0.y.min(p1.y) - margin,
        p0.y.max(p1.y) + margin,
    ) else {
        return;
    };
    let seg = p1 - p0;
    let seg_len2 = seg.length_squared();
    let cols = scratch.cols;
    for cz in z0..=z1 {
        for cx in x0..=x1 {
            let mut raw = scratch.heads[cz * cols + cx];
            while raw != SEP_CELL_EMPTY {
                let dense = raw as usize;
                raw = scratch.next[dense];
                let Some(id) = identities.get(dense) else {
                    continue;
                };
                if id.team == team || healths.get(dense).is_none_or(|h| h.hp <= 0.0) {
                    continue;
                }
                let r = id.radius.max(0.0);
                if r <= 0.0 {
                    continue;
                }
                let pose = &poses[dense];
                let center = Vec2::new(pose.pos.x, pose.pos.z);
                let f = p0 - center;
                let c = f.length_squared() - r * r;
                let t = if c <= 0.0 {
                    0.0
                } else if seg_len2 > 1e-12 {
                    let b = 2.0 * f.dot(seg);
                    let disc = b * b - 4.0 * seg_len2 * c;
                    if disc < 0.0 {
                        continue;
                    }
                    let sq = disc.sqrt();
                    let t0 = (-b - sq) / (2.0 * seg_len2);
                    let t1 = (-b + sq) / (2.0 * seg_len2);
                    if (0.0..=1.0).contains(&t0) {
                        t0
                    } else if (0.0..=1.0).contains(&t1) {
                        t1
                    } else {
                        continue;
                    }
                } else {
                    continue;
                };
                let y = prev.y + (next.y - prev.y) * t;
                let base = pose.pos.y;
                if !y.is_finite() || y < base - 0.05 || y > base + UNIT_HIT_HEIGHT {
                    continue;
                }
                out.push(ProjectileCandidate {
                    dense: dense as u32,
                    t,
                });
            }
        }
    }
}

/// 按原始 `segment_hit` 的 (t, SimId) 顺序选择第一个仍存活（含 pending damage 判定）的候选。
fn choose_hit_candidate(
    candidates: &[ProjectileCandidate],
    identities: &[SimIdentity],
    healths: &[SimHealth],
    dmg: &DamageQueue,
) -> Option<(usize, f32)> {
    let mut best: Option<(f32, u32, usize)> = None;
    for cand in candidates {
        let dense = cand.dense as usize;
        if dense >= identities.len() || !alive_effective(healths, dmg, dense) {
            continue;
        }
        let sim_id = identities[dense].sim_id.0;
        let better = match best {
            None => true,
            Some((bt, bid, _)) => cand.t < bt || (cand.t == bt && sim_id < bid),
        };
        if better {
            best = Some((cand.t, sim_id, dense));
        }
    }
    best.map(|(t, _, dense)| (dense, t))
}

#[derive(Clone, Copy, Debug)]
struct ProjectileCandidate {
    dense: u32,
    t: f32,
}

const PLAN_SKIP: u8 = 0;
const PLAN_DEAD: u8 = 1;
const PLAN_ALIVE: u8 = 2;

#[derive(Clone, Copy)]
struct ProjectilePlan {
    state: u8,
    end_pos: Vec3,
    end_vel: Vec3,
    substep_start: u32,
    substep_count: u16,
}

#[derive(Clone, Copy)]
struct SubstepPlan {
    prev: Vec3,
    delta: Vec3,
    impact_speed: f32,
    terrain_hit: Option<Vec3>,
    ground_hit: Option<Vec3>,
    candidate_start: u32,
    candidate_count: u32,
    invalid: bool,
}

struct ProjectileShardPlan {
    start: usize,
    plans: Vec<ProjectilePlan>,
    substeps: Vec<SubstepPlan>,
    candidates: Vec<ProjectileCandidate>,
}

#[allow(clippy::too_many_arguments)]
fn build_projectile_shard(
    start: usize,
    end: usize,
    projectiles: &[SimProjectile],
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    scratch: &SepScratch,
    nav: &SimNav,
    terrain: &VoxelWorld,
    params: &SimParams,
    dt: f32,
    slack: f32,
) -> ProjectileShardPlan {
    let len = end - start;
    let mut result = ProjectileShardPlan {
        start,
        plans: Vec::with_capacity(len),
        substeps: Vec::with_capacity(len.saturating_mul(2)),
        candidates: Vec::new(),
    };
    let max_unit_y = nav.max_height as f32 + 2.3;
    for proj in &projectiles[start..end] {
        if !proj.alive {
            result.plans.push(ProjectilePlan {
                state: PLAN_SKIP,
                end_pos: proj.pos,
                end_vel: proj.velocity,
                substep_start: 0,
                substep_count: 0,
            });
            continue;
        }
        let age = proj.age + dt;
        if age > params.max_projectile_time {
            result.plans.push(ProjectilePlan {
                state: PLAN_DEAD,
                end_pos: proj.pos,
                end_vel: proj.velocity,
                substep_start: 0,
                substep_count: 0,
            });
            continue;
        }
        let raw_g = params.gravity * proj.gravity_multiplier;
        let g = if raw_g.is_finite() { raw_g } else { 0.0 };
        let speed = proj.velocity.length();
        if !speed.is_finite() {
            result.plans.push(ProjectilePlan {
                state: PLAN_DEAD,
                end_pos: proj.pos,
                end_vel: proj.velocity,
                substep_start: 0,
                substep_count: 0,
            });
            continue;
        }
        let total_step = speed * dt;
        let sub_count = if total_step.is_finite() && total_step > 0.0 {
            ((total_step / MAX_SUBSTEP_DIST).ceil() as usize).clamp(1, MAX_SUBSTEPS)
        } else {
            1
        };
        let sub_dt = dt / sub_count as f32;
        let mut pos = proj.pos;
        let mut vel = proj.velocity;
        let substep_start = result.substeps.len() as u32;
        for _ in 0..sub_count {
            let prev = pos;
            vel.y -= g * sub_dt;
            let next = prev + vel * sub_dt;
            let impact_speed = vel.length();
            let mut substep = SubstepPlan {
                prev,
                delta: next - prev,
                impact_speed,
                terrain_hit: None,
                ground_hit: None,
                candidate_start: result.candidates.len() as u32,
                candidate_count: 0,
                invalid: false,
            };
            if !prev.is_finite() || !next.is_finite() {
                substep.invalid = true;
                result.substeps.push(substep);
                break;
            }
            let delta = next - prev;
            let len = delta.length();
            let near_terrain = |p: Vec3| -> bool {
                match nav.grid.surface_height_at_world(Vec2::new(p.x, p.z)) {
                    Some(h) => p.y <= h + 0.5,
                    None => p.y <= 0.5,
                }
            };
            let check_terrain = len > 1e-6
                && (near_terrain(prev)
                    || near_terrain(next)
                    || near_terrain(prev + delta * 0.5));
            if check_terrain {
                let dir = delta / len;
                if let Some(hit) = terrain.raycast(prev, dir, len)
                    && hit.distance >= -1e-4
                    && hit.distance <= len + 1e-4
                    && hit.point.is_finite()
                {
                    substep.terrain_hit = Some(hit.point);
                    result.substeps.push(substep);
                    break;
                }
            }
            let cand_start = result.candidates.len();
            if prev.y.min(next.y) <= max_unit_y {
                collect_segment_candidates(
                    scratch,
                    identities,
                    poses,
                    healths,
                    prev,
                    next,
                    proj.team,
                    slack,
                    &mut result.candidates,
                );
            }
            substep.candidate_start = cand_start as u32;
            substep.candidate_count = (result.candidates.len() - cand_start) as u32;
            if next.y <= 0.0 && prev.y > 0.0 {
                let t = (prev.y / (prev.y - next.y)).clamp(0.0, 1.0);
                substep.ground_hit = Some(prev + delta * t);
            }
            let stop = substep.ground_hit.is_some();
            result.substeps.push(substep);
            pos = next;
            if stop {
                break;
            }
        }
        let substep_count = (result.substeps.len() as u32 - substep_start).min(u16::MAX as u32) as u16;
        result.plans.push(ProjectilePlan {
            state: PLAN_ALIVE,
            end_pos: pos,
            end_vel: vel,
            substep_start,
            substep_count,
        });
    }
    result
}

fn splash_candidates(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    dmg: &DamageQueue,
    center: Vec2,
    radius: f32,
    team: TeamId,
    slack: f32,
    out: &mut Vec<usize>,
) {
    out.clear();
    if radius <= 0.0 || !radius.is_finite() {
        return;
    }
    let margin = radius + slack + 0.05;
    let Some((x0, x1, z0, z1)) = cell_span(
        scratch,
        center.x - margin,
        center.x + margin,
        center.y - margin,
        center.y + margin,
    ) else {
        return;
    };
    let r2 = radius * radius;
    let cols = scratch.cols;
    for cz in z0..=z1 {
        for cx in x0..=x1 {
            let mut raw = scratch.heads[cz * cols + cx];
            while raw != SEP_CELL_EMPTY {
                let dense = raw as usize;
                raw = scratch.next[dense];
                let Some(id) = identities.get(dense) else {
                    continue;
                };
                if id.team == team || !alive_effective(healths, dmg, dense) {
                    continue;
                }
                let pose = &poses[dense];
                let p = Vec2::new(pose.pos.x, pose.pos.z);
                if (p - center).length_squared() <= r2 + 1e-4 {
                    out.push(dense);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
}

fn long_arrow_speed_factor(attacker: UnitKind, impact_speed: f32) -> f32 {
    if !impact_speed.is_finite() || impact_speed <= 0.0 {
        return LONG_ARROW_SPEED_FACTOR_MIN;
    }
    let v_ref = attacker.default_stats().projectile_speed;
    if !v_ref.is_finite() || v_ref <= 0.0 {
        return 1.0;
    }
    (impact_speed / v_ref).clamp(LONG_ARROW_SPEED_FACTOR_MIN, LONG_ARROW_SPEED_FACTOR_MAX)
}

#[allow(clippy::too_many_arguments)]
fn apply_impact(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    orders: &[SimOrderState],
    terrain_events: &mut SimTerrainEvents,
    proj: &SimProjectile,
    hit: Option<usize>,
    impact_pos: Vec3,
    impact_speed: f32,
    slack: f32,
    tick_hz: u32,
    dmg: &mut DamageQueue,
    fire: &mut SimFireState,
    splash_buf: &mut Vec<usize>,
) {
    if proj.kind == ProjectileKind::FirePot {
        // 火油罐：1.5m 初始爆燃（6 远程伤害）+ 2.8m 持续 4s 火场。
        let center = hit
            .and_then(|dense| poses.get(dense).map(|p| p.pos))
            .unwrap_or(impact_pos);
        splash_candidates(
            scratch,
            identities,
            poses,
            healths,
            dmg,
            Vec2::new(center.x, center.z),
            FIRE_IMPACT_RADIUS,
            proj.team,
            slack,
            splash_buf,
        );
        let base_damage = if proj.damage.is_finite() && proj.damage >= 0.0 {
            proj.damage
        } else {
            FIRE_IMPACT_DAMAGE
        };
        for &dense in splash_buf.iter() {
            let target_kind = identities[dense].kind;
            let final_damage = effective_damage(proj.attacker, target_kind, base_damage, true);
            dmg.add(dense, final_damage);
        }
        if fire.patches.len() < MAX_FIRE_PATCHES {
            let seed = fire.next_seed;
            fire.next_seed = fire.next_seed.wrapping_add(1);
            fire.patches.push(SimFirePatch {
                pos: center,
                radius: FIRE_PATCH_RADIUS,
                remaining_ticks: seconds_to_ticks(FIRE_PATCH_SECONDS, tick_hz),
                refresh_countdown: 0,
                owner_team: proj.team,
                attacker: proj.attacker,
                seed,
            });
        }
        return;
    }
    if proj.splash_radius > 0.0 {
        // 爆炸开坑请求（Terrain 阶段统一移除体素并增量同步导航高度）。
        if impact_pos.is_finite() {
            terrain_events
                .explosions
                .push((impact_pos, proj.splash_radius));
        }
        // 炮兵威慑：冲击半径 1.8× 溅射半径，按小队去重各扣一次士气。
        let shock_radius = (proj.splash_radius * 1.8).max(proj.splash_radius);
        let mut shock_buf: Vec<usize> = Vec::new();
        splash_candidates(
            scratch,
            identities,
            poses,
            healths,
            dmg,
            Vec2::new(impact_pos.x, impact_pos.z),
            shock_radius,
            proj.team,
            slack,
            &mut shock_buf,
        );
        let mut shocked: Vec<(u16, usize)> = Vec::new();
        for &dense in &shock_buf {
            if let Some(sid) = orders.get(dense).and_then(|o| o.squad) {
                shocked.push((sid.0 as u16, dense));
            }
        }
        shocked.sort_unstable();
        shocked.dedup_by_key(|(sid, _)| *sid);
        for &(_, dense) in &shocked {
            dmg.add_morale(dense, ARTILLERY_MORALE_SHOCK);
        }
        splash_candidates(
            scratch,
            identities,
            poses,
            healths,
            dmg,
            Vec2::new(impact_pos.x, impact_pos.z),
            proj.splash_radius,
            proj.team,
            slack,
            splash_buf,
        );
        let base_damage = if proj.damage.is_finite() && proj.damage >= 0.0 {
            proj.damage
        } else {
            FIRE_IMPACT_DAMAGE
        };
        for &dense in splash_buf.iter() {
            let target_kind = identities[dense].kind;
            let final_damage = effective_damage(proj.attacker, target_kind, base_damage, true);
            dmg.add(dense, final_damage);
        }
        return;
    }
    let Some(dense) = hit else {
        return;
    };
    let target_kind = identities[dense].kind;
    let raw = if proj.kind == ProjectileKind::LongArrow {
        proj.damage * long_arrow_speed_factor(proj.attacker, impact_speed)
    } else {
        proj.damage
    };
    let final_damage = effective_damage(proj.attacker, target_kind, raw, true);
    dmg.add(dense, final_damage);
}

fn out_of_bounds(scratch: &SepScratch, pos: Vec3) -> bool {
    if !pos.is_finite() || pos.y < -64.0 {
        return true;
    }
    let margin = 32.0;
    let width_m = scratch.cols as f32 * scratch.cell_size;
    let depth_m = scratch.rows as f32 * scratch.cell_size;
    pos.x < scratch.origin.x - margin
        || pos.x > scratch.origin.x + width_m + margin
        || pos.z < scratch.origin.y - margin
        || pos.z > scratch.origin.y + depth_m + margin
}

/// 箭矢落点邻近覆盖半径：同队齐射会在同一 tick 集中命中同一目标，目标 pending 死亡后
/// 将剩余箭矢按落点就近分配给周围敌方单位，近似原逐箭穿越阵型后的再命中；超过该半径则记 miss。
const ARROW_IMPACT_PAD: f32 = 2.25;

#[inline]
fn arrow_hits_unit(id: &SimIdentity, pose: &SimPose, impact_pos: Vec3) -> bool {
    if !impact_pos.is_finite() {
        return false;
    }
    let dx = pose.pos.x - impact_pos.x;
    let dz = pose.pos.z - impact_pos.z;
    let radius = id.radius.max(0.0) + ARROW_IMPACT_PAD;
    let y = impact_pos.y;
    dx * dx + dz * dz <= radius * radius
        && y >= pose.pos.y - 0.05
        && y <= pose.pos.y + UNIT_HIT_HEIGHT
}

/// 落点解析：优先检查预定目标，其后在落点附近复用 Separation 网格选择最近存活敌方单位。
#[allow(clippy::too_many_arguments)]
fn resolve_arrow_impact(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    dmg: &DamageQueue,
    dense_index: &SimDenseIndex,
    shot: &ScheduledArrow,
    slack: f32,
) -> Option<usize> {
    if let Some(dense) = dense_index.get(shot.target) {
        if let (Some(id), Some(pose)) = (identities.get(dense), poses.get(dense))
            && id.team != shot.team
            && alive_effective(healths, dmg, dense)
            && arrow_hits_unit(id, pose, shot.impact_pos)
        {
            return Some(dense);
        }
    }
    let impact = shot.impact_pos;
    if !impact.is_finite() || scratch.grid_tick == 0 || identities.is_empty() {
        return None;
    }
    let margin = scratch.max_radius.max(0.0) + ARROW_IMPACT_PAD + slack + 0.05;
    let Some((x0, x1, z0, z1)) = cell_span(
        scratch,
        impact.x - margin,
        impact.x + margin,
        impact.z - margin,
        impact.z + margin,
    ) else {
        return None;
    };
    let cols = scratch.cols;
    let mut best: Option<(f32, u32, usize)> = None;
    for cz in z0..=z1 {
        for cx in x0..=x1 {
            let mut raw = scratch.heads[cz * cols + cx];
            while raw != SEP_CELL_EMPTY {
                let dense = raw as usize;
                raw = scratch.next[dense];
                let Some(id) = identities.get(dense) else {
                    continue;
                };
                if id.team == shot.team || !alive_effective(healths, dmg, dense) {
                    continue;
                }
                let Some(pose) = poses.get(dense) else {
                    continue;
                };
                if !arrow_hits_unit(id, pose, impact) {
                    continue;
                }
                let dx = pose.pos.x - impact.x;
                let dz = pose.pos.z - impact.z;
                let dist2 = dx * dx + dz * dz;
                let sim_id = id.sim_id.0;
                let better = match best {
                    None => true,
                    Some((bd, bid, _)) => dist2 < bd || (dist2 == bd && sim_id < bid),
                };
                if better {
                    best = Some((dist2, sim_id, dense));
                }
            }
        }
    }
    best.map(|(_, _, dense)| dense)
}

/// Projectile 阶段：先结算到期普通箭矢延迟命中，再推进保留的少量物理弹丸（炮弹/火油罐等）。
/// 物理弹丸仍按固定分片并行预计算、原始弹丸顺序串行结算，共享同一 DamageQueue pending 语义。
pub fn projectile_system(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let projectile_count = world
        .get_resource::<SimProjectiles>()
        .map_or(0, |p| p.items.len());
    let due_arrow_count = world
        .get_resource::<SimArrowShots>()
        .and_then(|a| a.pending.get(&tick))
        .map_or(0, Vec::len);
    if projectile_count == 0 && due_arrow_count == 0 {
        world.resource_mut::<StageTimings>().projectile_ms = 0.0;
        return;
    }
    let terrain = world.resource::<SimTerrain>().0.clone();
    world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
        world.resource_scope(|world, mut arrows: Mut<SimArrowShots>| {
            world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
                world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
                    world.resource_scope(|world, params: Mut<SimParams>| {
                        world.resource_scope(|world, mut fire: Mut<SimFireState>| {
                            world.resource_scope(
                                |world, mut terrain_events: Mut<SimTerrainEvents>| {
                                    world.resource_scope(|world, nav: Mut<SimNav>| {
                                        world.resource_scope(|world, scratch: Mut<SepScratch>| {
                                            world.resource_scope(|world, pool: Mut<SimPool>| {
                                                if scratch.grid_tick != tick {
                                                    return;
                                                }
                                                let slack = SEP_MAX_SPEED * dt.max(0.0) + 1e-3;
                                                let mut splash_buf: Vec<usize> = Vec::new();
                                                let identities: &[SimIdentity];
                                                let poses: &[SimPose];
                                                let healths: &[SimHealth];
                                                let orders: &[SimOrderState];
                                                {
                                                    let mut query = world.query_filtered::<(
                                                        &SimIdentity,
                                                        &SimPose,
                                                        &SimHealth,
                                                        &SimOrderState,
                                                    ), ()>();
                                                    let Ok(iter) = query.contiguous_iter(world)
                                                    else {
                                                        return;
                                                    };
                                                    let tables: Vec<(
                                                        &[SimIdentity],
                                                        &[SimPose],
                                                        &[SimHealth],
                                                        &[SimOrderState],
                                                    )> = iter.collect();
                                                    if tables.len() != 1 {
                                                        return;
                                                    }
                                                    (identities, poses, healths, orders) =
                                                        tables[0];
                                                }
                                                let dense = identities.len();
                                                if dense == 0 {
                                                    projectiles.items.clear();
                                                    arrows.pending.clear();
                                                    return;
                                                }
                                                dmg.begin_tick(dense);

                                                // 1) 普通箭矢延迟命中：仅处理当前 tick 桶，按入桶顺序结算。
                                                if let Some(shots) = arrows.pending.remove(&tick) {
                                                    for shot in shots {
                                                        if let Some(hit_dense) =
                                                            resolve_arrow_impact(
                                                                &scratch,
                                                                identities,
                                                                poses,
                                                                healths,
                                                                &dmg,
                                                                &dense_index,
                                                                &shot,
                                                                slack,
                                                            )
                                                        {
                                                            let target_kind =
                                                                identities[hit_dense].kind;
                                                            let final_damage = effective_damage(
                                                                shot.attacker,
                                                                target_kind,
                                                                shot.raw_damage,
                                                                true,
                                                            );
                                                            dmg.add(hit_dense, final_damage);
                                                            arrows.total_impacted =
                                                                arrows.total_impacted.saturating_add(1);
                                                        } else {
                                                            arrows.total_missed =
                                                                arrows.total_missed.saturating_add(1);
                                                        }
                                                    }
                                                }

                                                // 2) 保留的物理弹丸（炮弹/火油罐等）原并行预计算 + 顺序结算路径。
                                                let len = projectiles.items.len();
                                                if len > 0 {
                                                    let threads = pool.workers.max(1);
                                                    let shard_count = if threads > 1 && len >= 512 {
                                                        threads.min(len)
                                                    } else {
                                                        1
                                                    };
                                                    let chunk_size = len.div_ceil(shard_count).max(1);
                                                    let actual_shards = len.div_ceil(chunk_size);
                                                    let mut shard_plans: Vec<
                                                        Option<ProjectileShardPlan>,
                                                    > = (0..actual_shards).map(|_| None).collect();
                                                    if actual_shards > 1 && threads > 1 {
                                                        let pool_ref = pool.pool();
                                                        let projectiles_ref: &[SimProjectile] =
                                                            &projectiles.items;
                                                        let scratch_ref: &SepScratch = &scratch;
                                                        let nav_ref: &SimNav = &nav;
                                                        let terrain_ref: &VoxelWorld = &terrain;
                                                        let params_ref: &SimParams = &params;
                                                        pool_ref.scope(|scope| {
                                                            for (shard_idx, out) in
                                                                shard_plans.iter_mut().enumerate()
                                                            {
                                                                let start = shard_idx * chunk_size;
                                                                let end =
                                                                    (start + chunk_size).min(len);
                                                                scope.spawn(async move {
                                                                    *out = Some(
                                                                        build_projectile_shard(
                                                                            start,
                                                                            end,
                                                                            projectiles_ref,
                                                                            identities,
                                                                            poses,
                                                                            healths,
                                                                            scratch_ref,
                                                                            nav_ref,
                                                                            terrain_ref,
                                                                            params_ref,
                                                                            dt,
                                                                            slack,
                                                                        ),
                                                                    );
                                                                });
                                                            }
                                                        });
                                                    } else {
                                                        for shard_idx in 0..actual_shards {
                                                            let start = shard_idx * chunk_size;
                                                            let end =
                                                                (start + chunk_size).min(len);
                                                            shard_plans[shard_idx] = Some(
                                                                build_projectile_shard(
                                                                    start,
                                                                    end,
                                                                    &projectiles.items,
                                                                    identities,
                                                                    poses,
                                                                    healths,
                                                                    &scratch,
                                                                    &nav,
                                                                    &terrain,
                                                                    &params,
                                                                    dt,
                                                                    slack,
                                                                ),
                                                            );
                                                        }
                                                    }

                                                    for shard in shard_plans.into_iter().flatten()
                                                    {
                                                        for (offset, plan) in
                                                            shard.plans.iter().enumerate()
                                                        {
                                                            let idx = shard.start + offset;
                                                            if plan.state == PLAN_SKIP {
                                                                continue;
                                                            }
                                                            let mut proj = projectiles.items[idx];
                                                            proj.age += dt;
                                                            if plan.state == PLAN_DEAD {
                                                                proj.alive = false;
                                                                projectiles.items[idx] = proj;
                                                                continue;
                                                            }
                                                            let start =
                                                                plan.substep_start as usize;
                                                            let end = start
                                                                + plan.substep_count as usize;
                                                            let mut resolved = false;
                                                            for substep in
                                                                &shard.substeps[start..end]
                                                            {
                                                                if substep.invalid {
                                                                    proj.alive = false;
                                                                    resolved = true;
                                                                    break;
                                                                }
                                                                if let Some(hit_pos) =
                                                                    substep.terrain_hit
                                                                {
                                                                    apply_impact(
                                                                        &scratch,
                                                                        identities,
                                                                        poses,
                                                                        healths,
                                                                        orders,
                                                                        &mut terrain_events,
                                                                        &proj,
                                                                        None,
                                                                        hit_pos,
                                                                        substep.impact_speed,
                                                                        slack,
                                                                        params.tick_hz,
                                                                        &mut dmg,
                                                                        &mut fire,
                                                                        &mut splash_buf,
                                                                    );
                                                                    proj.alive = false;
                                                                    resolved = true;
                                                                    break;
                                                                }
                                                                if substep.candidate_count > 0 {
                                                                    let cs =
                                                                        substep.candidate_start
                                                                            as usize;
                                                                    let ce = cs
                                                                        + substep.candidate_count
                                                                            as usize;
                                                                    if let Some((hit_dense, t)) =
                                                                        choose_hit_candidate(
                                                                            &shard.candidates
                                                                                [cs..ce],
                                                                            identities,
                                                                            healths,
                                                                            &dmg,
                                                                        )
                                                                    {
                                                                        let hit_pos = substep.prev
                                                                            + substep.delta * t;
                                                                        apply_impact(
                                                                            &scratch,
                                                                            identities,
                                                                            poses,
                                                                            healths,
                                                                            orders,
                                                                            &mut terrain_events,
                                                                            &proj,
                                                                            Some(hit_dense),
                                                                            hit_pos,
                                                                            substep.impact_speed,
                                                                            slack,
                                                                            params.tick_hz,
                                                                            &mut dmg,
                                                                            &mut fire,
                                                                            &mut splash_buf,
                                                                        );
                                                                        proj.alive = false;
                                                                        resolved = true;
                                                                        break;
                                                                    }
                                                                }
                                                                if let Some(impact_pos) =
                                                                    substep.ground_hit
                                                                {
                                                                    apply_impact(
                                                                        &scratch,
                                                                        identities,
                                                                        poses,
                                                                        healths,
                                                                        orders,
                                                                        &mut terrain_events,
                                                                        &proj,
                                                                        None,
                                                                        impact_pos,
                                                                        substep.impact_speed,
                                                                        slack,
                                                                        params.tick_hz,
                                                                        &mut dmg,
                                                                        &mut fire,
                                                                        &mut splash_buf,
                                                                    );
                                                                    proj.alive = false;
                                                                    resolved = true;
                                                                    break;
                                                                }
                                                            }
                                                            if !resolved && proj.alive {
                                                                proj.pos = plan.end_pos;
                                                                proj.velocity = plan.end_vel;
                                                                if out_of_bounds(
                                                                    &scratch,
                                                                    proj.pos,
                                                                ) {
                                                                    proj.alive = false;
                                                                }
                                                            }
                                                            projectiles.items[idx] = proj;
                                                        }
                                                    }
                                                    projectiles.items.retain(|p| p.alive);
                                                }
                                                apply_damage_queue(world, &dmg);
                                            });
                                        });
                                    });
                                },
                            );
                        });
                    });
                });
            });
        });
    });
    world.resource_mut::<StageTimings>().projectile_ms = started.elapsed().as_secs_f64() * 1000.0;
}

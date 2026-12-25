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

use crate::combat::{
    ARTILLERY_MORALE_SHOCK, DamageQueue, SimProjectile, SimProjectiles, apply_damage_queue,
};
use crate::components::{SimHealth, SimIdentity, SimOrderState, SimPose};
use crate::fire::{
    FIRE_IMPACT_DAMAGE, FIRE_IMPACT_RADIUS, FIRE_PATCH_RADIUS, FIRE_PATCH_SECONDS,
    MAX_FIRE_PATCHES, seconds_to_ticks,
};
use crate::resources::{
    SimClock, SimFirePatch, SimFireState, SimNav, SimParams, SimTerrain, SimTerrainEvents,
    StageTimings,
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

/// 查询扫掠线段 (prev,next) 最近命中的敌方单位。网格桶按分离前位置建，
/// 调用方已把 AABB 按 `max_radius + slack` 扩大；候选命中用当前位姿精确判定。
#[allow(clippy::too_many_arguments)]
fn segment_hit(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    dmg: &DamageQueue,
    prev: Vec3,
    next: Vec3,
    team: TeamId,
    slack: f32,
) -> Option<(usize, Vec3)> {
    if scratch.grid_tick == 0 || identities.is_empty() {
        return None;
    }
    let p0 = Vec2::new(prev.x, prev.z);
    let p1 = Vec2::new(next.x, next.z);
    let margin = scratch.max_radius.max(0.0) + slack + 0.05;
    let (x0, x1, z0, z1) = cell_span(
        scratch,
        p0.x.min(p1.x) - margin,
        p0.x.max(p1.x) + margin,
        p0.y.min(p1.y) - margin,
        p0.y.max(p1.y) + margin,
    )?;
    let seg = p1 - p0;
    let seg_len2 = seg.length_squared();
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
                if id.team == team || !alive_effective(healths, dmg, dense) {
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
                let sim_id = id.sim_id.0;
                let better = match best {
                    None => true,
                    Some((bt, bid, _)) => t < bt || (t == bt && sim_id < bid),
                };
                if better {
                    best = Some((t, sim_id, dense));
                }
            }
        }
    }
    best.map(|(t, _, dense)| (dense, prev + (next - prev) * t))
}

#[allow(clippy::too_many_arguments)]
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

/// Projectile 阶段：复用 Separation 网格推进弹丸子步、处理单位/地面命中并应用伤害队列。
pub fn projectile_system(world: &mut World) {
    let started = Instant::now();
    if world
        .get_resource::<SimProjectiles>()
        .is_none_or(|p| p.items.is_empty())
    {
        world.resource_mut::<StageTimings>().projectile_ms = 0.0;
        return;
    }
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let terrain = world.resource::<SimTerrain>().0.clone();
    world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
        world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
            world.resource_scope(|world, params: Mut<SimParams>| {
                world.resource_scope(|world, mut fire: Mut<SimFireState>| {
                    world.resource_scope(|world, mut terrain_events: Mut<SimTerrainEvents>| {
                        world.resource_scope(|world, nav: Mut<SimNav>| {
                            world.resource_scope(|world, scratch: Mut<SepScratch>| {
                                if scratch.grid_tick != tick {
                                    return;
                                }
                                let slack = SEP_MAX_SPEED * dt.max(0.0) + 1e-3;
                                let mut splash_buf: Vec<usize> = Vec::new();
                                {
                                    let mut query = world.query_filtered::<(
                                        &SimIdentity,
                                        &SimPose,
                                        &SimHealth,
                                        &SimOrderState,
                                    ), ()>(
                                    );
                                    let Ok(iter) = query.contiguous_iter(world) else {
                                        return;
                                    };
                                    #[allow(clippy::type_complexity)]
                                    let tables: Vec<(
                                        &[SimIdentity],
                                        &[SimPose],
                                        &[SimHealth],
                                        &[SimOrderState],
                                    )> = iter.collect();
                                    if tables.len() != 1 {
                                        return;
                                    }
                                    let (identities, poses, healths, orders) = tables[0];
                                    let dense = identities.len();
                                    if dense == 0 {
                                        projectiles.items.clear();
                                        return;
                                    }
                                    dmg.begin_tick(dense);
                                    for proj in projectiles.items.iter_mut() {
                                        if !proj.alive {
                                            continue;
                                        }
                                        proj.age += dt;
                                        if proj.age > params.max_projectile_time {
                                            proj.alive = false;
                                            continue;
                                        }
                                        let raw_g = params.gravity * proj.gravity_multiplier;
                                        let g = if raw_g.is_finite() { raw_g } else { 0.0 };
                                        let speed = proj.velocity.length();
                                        if !speed.is_finite() {
                                            proj.alive = false;
                                            continue;
                                        }
                                        let total_step = speed * dt;
                                        let sub_count =
                                            if total_step.is_finite() && total_step > 0.0 {
                                                ((total_step / MAX_SUBSTEP_DIST).ceil() as usize)
                                                    .clamp(1, MAX_SUBSTEPS)
                                            } else {
                                                1
                                            };
                                        let sub_dt = dt / sub_count as f32;
                                        let mut resolved = false;
                                        for _ in 0..sub_count {
                                            let prev = proj.pos;
                                            let mut vel = proj.velocity;
                                            vel.y -= g * sub_dt;
                                            let next = prev + vel * sub_dt;
                                            proj.velocity = vel;
                                            if !prev.is_finite() || !next.is_finite() {
                                                proj.alive = false;
                                                resolved = true;
                                                break;
                                            }
                                            let impact_speed = vel.length();
                                            // 地形体素扫掠（先于单位命中，与主线顺序一致）；
                                            // 仅在子步接近地表高度时才做体素 DDA，空中高抛/平射大部分跳过。
                                            let delta = next - prev;
                                            let len = delta.length();
                                            let near_terrain = |p: Vec3| -> bool {
                                                match nav
                                                    .grid
                                                    .surface_height_at_world(Vec2::new(p.x, p.z))
                                                {
                                                    Some(h) => p.y <= h + 0.5,
                                                    None => p.y <= 0.5,
                                                }
                                            };
                                            let check_terrain = len > 1e-6
                                                && (near_terrain(prev)
                                                    || near_terrain(next)
                                                    || near_terrain(prev + (next - prev) * 0.5));
                                            if check_terrain {
                                                let dir = delta / len;
                                                if let Some(hit) = terrain.raycast(prev, dir, len)
                                                    && hit.distance >= -1e-4
                                                    && hit.distance <= len + 1e-4
                                                    && hit.point.is_finite()
                                                {
                                                    apply_impact(
                                                        &scratch,
                                                        identities,
                                                        poses,
                                                        healths,
                                                        orders,
                                                        &mut terrain_events,
                                                        proj,
                                                        None,
                                                        hit.point,
                                                        impact_speed,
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
                                            let max_unit_y = nav.max_height as f32 + 2.3;
                                            if prev.y.min(next.y) <= max_unit_y
                                                && let Some((hit_dense, hit_pos)) = segment_hit(
                                                    &scratch, identities, poses, healths, &dmg,
                                                    prev, next, proj.team, slack,
                                                )
                                            {
                                                apply_impact(
                                                    &scratch,
                                                    identities,
                                                    poses,
                                                    healths,
                                                    orders,
                                                    &mut terrain_events,
                                                    proj,
                                                    Some(hit_dense),
                                                    hit_pos,
                                                    impact_speed,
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
                                            if next.y <= 0.0 && prev.y > 0.0 {
                                                let t =
                                                    (prev.y / (prev.y - next.y)).clamp(0.0, 1.0);
                                                let impact_pos = prev + (next - prev) * t;
                                                apply_impact(
                                                    &scratch,
                                                    identities,
                                                    poses,
                                                    healths,
                                                    orders,
                                                    &mut terrain_events,
                                                    proj,
                                                    None,
                                                    impact_pos,
                                                    impact_speed,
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
                                            proj.pos = next;
                                        }
                                        if !resolved
                                            && proj.alive
                                            && out_of_bounds(&scratch, proj.pos)
                                        {
                                            proj.alive = false;
                                        }
                                    }
                                    drop(tables);
                                }
                                projectiles.items.retain(|p| p.alive);
                                apply_damage_queue(world, &dmg);
                            });
                        });
                    });
                });
            });
        });
    });
    world.resource_mut::<StageTimings>().projectile_ms = started.elapsed().as_secs_f64() * 1000.0;
}

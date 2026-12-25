//! Phase 2.0 弹丸阶段：细粒度空间网格 + 子步扫掠碰撞 + 直接/溅射伤害。
//!
//! 不依赖地形体素（Phase 2.0 平坦地图），用 y<=0 作为地面命中；弹丸在战斗阶段生成后
//! 当 tick 即推进，结算伤害通过 `DamageQueue` 统一应用，保持热 Table 不因死亡变化。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{TeamId, Vec2, Vec3};
use craft_sim_kernel::{ProjectileKind, UnitKind, effective_damage};

use crate::combat::{DamageQueue, SimProjectile, SimProjectiles, apply_damage_queue};
use crate::components::{SimHealth, SimIdentity, SimPose};
use crate::resources::{SimClock, SimNav, SimParams, StageTimings};

const PROJ_CELL_EMPTY: u32 = u32::MAX;
const PROJ_CELL_SIZE: f32 = 4.0;
const MAX_SUBSTEP_DIST: f32 = 0.5;
const MAX_SUBSTEPS: usize = 64;
const UNIT_HIT_HEIGHT: f32 = 2.2;
const LONG_ARROW_SPEED_FACTOR_MIN: f32 = 0.70;
const LONG_ARROW_SPEED_FACTOR_MAX: f32 = 1.25;

#[derive(Resource)]
pub struct ProjectileGrid {
    origin: Vec2,
    width_m: f32,
    depth_m: f32,
    cell_size: f32,
    cols: usize,
    rows: usize,
    heads: Vec<u32>,
    tails: Vec<u32>,
    next: Vec<u32>,
    touched: Vec<u32>,
    // 稠密镜像（index = 热 Table 稠密下标）
    pos: Vec<Vec2>,
    radius: Vec<f32>,
    team: Vec<u8>,
    kind: Vec<UnitKind>,
    hp: Vec<f32>,
    id: Vec<u32>,
    max_radius: f32,
}

impl Default for ProjectileGrid {
    fn default() -> Self {
        Self {
            origin: Vec2::ZERO,
            width_m: 0.0,
            depth_m: 0.0,
            cell_size: PROJ_CELL_SIZE,
            cols: 0,
            rows: 0,
            heads: Vec::new(),
            tails: Vec::new(),
            next: Vec::new(),
            touched: Vec::new(),
            pos: Vec::new(),
            radius: Vec::new(),
            team: Vec::new(),
            kind: Vec::new(),
            hp: Vec::new(),
            id: Vec::new(),
            max_radius: 0.0,
        }
    }
}

impl ProjectileGrid {
    fn configure(&mut self, origin: Vec2, width_m: f32, depth_m: f32) {
        let origin = if origin.is_finite() {
            origin
        } else {
            Vec2::ZERO
        };
        let width_m = if width_m.is_finite() && width_m > 0.0 {
            width_m
        } else {
            1.0
        };
        let depth_m = if depth_m.is_finite() && depth_m > 0.0 {
            depth_m
        } else {
            1.0
        };
        let cols = ((width_m / self.cell_size).ceil() as usize).max(1);
        let rows = ((depth_m / self.cell_size).ceil() as usize).max(1);
        let changed = self.cols != cols
            || self.rows != rows
            || self.origin != origin
            || (self.width_m - width_m).abs() > 1e-4
            || (self.depth_m - depth_m).abs() > 1e-4;
        self.origin = origin;
        self.width_m = width_m;
        self.depth_m = depth_m;
        self.cols = cols;
        self.rows = rows;
        if changed {
            let cells = cols.saturating_mul(rows);
            self.heads = vec![PROJ_CELL_EMPTY; cells];
            self.tails = vec![PROJ_CELL_EMPTY; cells];
            self.touched.clear();
        } else {
            for &cell in &self.touched {
                self.heads[cell as usize] = PROJ_CELL_EMPTY;
            }
            self.touched.clear();
        }
        self.next.clear();
        self.pos.clear();
        self.radius.clear();
        self.team.clear();
        self.kind.clear();
        self.hp.clear();
        self.id.clear();
        self.max_radius = 0.0;
    }

    fn rebuild(&mut self, world: &mut World) {
        let (origin, width_m, depth_m) = {
            let nav = world.resource::<SimNav>();
            let cs = nav.grid.cell_size();
            let cs = if cs.is_finite() && cs > 0.0 { cs } else { 1.0 };
            (
                nav.grid.origin(),
                nav.grid.width() as f32 * cs,
                nav.grid.depth() as f32 * cs,
            )
        };
        self.configure(origin, width_m, depth_m);
        let mut query = world.query_filtered::<(&SimIdentity, &SimPose, &SimHealth), ()>();
        let Ok(iter) = query.contiguous_iter(world) else {
            return;
        };
        let cols = self.cols.max(1);
        let max_cx = (cols - 1) as f32;
        let max_cz = (self.rows.max(1) - 1) as f32;
        let inv = 1.0 / self.cell_size;
        let ox = self.origin.x;
        let oz = self.origin.y;
        for (identities, poses, healths) in iter {
            let len = identities.len();
            self.pos.reserve(len);
            self.radius.reserve(len);
            self.team.reserve(len);
            self.kind.reserve(len);
            self.hp.reserve(len);
            self.id.reserve(len);
            self.next.reserve(len);
            for i in 0..len {
                let dense = self.pos.len();
                let pos = Vec2::new(poses[i].pos.x, poses[i].pos.z);
                let radius = identities[i].radius.max(0.0);
                self.pos.push(pos);
                self.radius.push(radius);
                self.team.push(identities[i].team.0);
                self.kind.push(identities[i].kind);
                self.hp.push(healths[i].hp);
                self.id.push(identities[i].sim_id.0);
                self.next.push(PROJ_CELL_EMPTY);
                if healths[i].hp <= 0.0 || !pos.is_finite() {
                    continue;
                }
                self.max_radius = self.max_radius.max(radius);
                let fx = ((pos.x - ox) * inv).floor();
                let fz = ((pos.y - oz) * inv).floor();
                if !fx.is_finite() || !fz.is_finite() {
                    continue;
                }
                let cx = fx.clamp(0.0, max_cx) as usize;
                let cz = fz.clamp(0.0, max_cz) as usize;
                let cell = cz * cols + cx;
                let idx = dense as u32;
                let head = self.heads[cell];
                if head == PROJ_CELL_EMPTY {
                    self.heads[cell] = idx;
                    self.tails[cell] = idx;
                    self.touched.push(cell as u32);
                } else {
                    let tail = self.tails[cell];
                    self.next[tail as usize] = idx;
                    self.tails[cell] = idx;
                }
            }
        }
    }

    #[inline]
    fn alive_effective(&self, dense: usize, dmg: &DamageQueue) -> bool {
        self.hp.get(dense).copied().unwrap_or(0.0) - dmg.pending(dense) > 0.0
    }

    /// 查询扫掠线段 (prev,next) 最近命中的敌方单位；平距取更小 UnitId。
    fn segment_hit(
        &self,
        prev: Vec3,
        next: Vec3,
        team: &TeamId,
        dmg: &DamageQueue,
    ) -> Option<(usize, Vec3)> {
        if self.rows == 0 || self.cols == 0 || self.max_radius <= 0.0 {
            return None;
        }
        let p0 = Vec2::new(prev.x, prev.z);
        let p1 = Vec2::new(next.x, next.z);
        let margin = self.max_radius + 0.05;
        let lo_x = p0.x.min(p1.x) - margin;
        let hi_x = p0.x.max(p1.x) + margin;
        let lo_z = p0.y.min(p1.y) - margin;
        let hi_z = p0.y.max(p1.y) + margin;
        let inv = 1.0 / self.cell_size;
        let x0 =
            (((lo_x - self.origin.x) * inv).floor()).clamp(0.0, (self.cols - 1) as f32) as usize;
        let x1 =
            (((hi_x - self.origin.x) * inv).floor()).clamp(0.0, (self.cols - 1) as f32) as usize;
        let z0 =
            (((lo_z - self.origin.y) * inv).floor()).clamp(0.0, (self.rows - 1) as f32) as usize;
        let z1 =
            (((hi_z - self.origin.y) * inv).floor()).clamp(0.0, (self.rows - 1) as f32) as usize;
        let seg = p1 - p0;
        let seg_len2 = seg.length_squared();
        let mut best: Option<(f32, u32, usize)> = None;
        for cz in z0..=z1 {
            for cx in x0..=x1 {
                let mut raw = self.heads[cz * self.cols + cx];
                while raw != PROJ_CELL_EMPTY {
                    let dense = raw as usize;
                    raw = self.next[dense];
                    if self.team[dense] == team.0 || !self.alive_effective(dense, dmg) {
                        continue;
                    }
                    let center = self.pos[dense];
                    let r = self.radius[dense];
                    if r <= 0.0 {
                        continue;
                    }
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
                    if !y.is_finite() || y < -0.05 || y > UNIT_HIT_HEIGHT {
                        continue;
                    }
                    let id = self.id[dense];
                    let better = match best {
                        None => true,
                        Some((bt, bid, _)) => t < bt || (t == bt && id < bid),
                    };
                    if better {
                        best = Some((t, id, dense));
                    }
                }
            }
        }
        best.map(|(t, _, dense)| (dense, prev + (next - prev) * t))
    }

    fn splash_candidates(
        &self,
        center: Vec2,
        radius: f32,
        team: TeamId,
        dmg: &DamageQueue,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        if radius <= 0.0 || !radius.is_finite() || self.rows == 0 || self.cols == 0 {
            return;
        }
        let inv = 1.0 / self.cell_size;
        let x0 = (((center.x - radius - self.origin.x) * inv).floor())
            .clamp(0.0, (self.cols - 1) as f32) as usize;
        let x1 = (((center.x + radius - self.origin.x) * inv).floor())
            .clamp(0.0, (self.cols - 1) as f32) as usize;
        let z0 = (((center.y - radius - self.origin.y) * inv).floor())
            .clamp(0.0, (self.rows - 1) as f32) as usize;
        let z1 = (((center.y + radius - self.origin.y) * inv).floor())
            .clamp(0.0, (self.rows - 1) as f32) as usize;
        let r2 = radius * radius;
        for cz in z0..=z1 {
            for cx in x0..=x1 {
                let mut raw = self.heads[cz * self.cols + cx];
                while raw != PROJ_CELL_EMPTY {
                    let dense = raw as usize;
                    raw = self.next[dense];
                    if self.team[dense] == team.0 || !self.alive_effective(dense, dmg) {
                        continue;
                    }
                    let d = self.pos[dense] - center;
                    if d.length_squared() <= r2 + 1e-4 {
                        out.push(dense);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    fn out_of_bounds(&self, pos: Vec3) -> bool {
        if !pos.is_finite() || pos.y < -64.0 {
            return true;
        }
        let margin = 32.0;
        let min_x = self.origin.x - margin;
        let max_x = self.origin.x + self.width_m + margin;
        let min_z = self.origin.y - margin;
        let max_z = self.origin.y + self.depth_m + margin;
        pos.x < min_x || pos.x > max_x || pos.z < min_z || pos.z > max_z
    }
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

fn apply_impact(
    grid: &ProjectileGrid,
    proj: &SimProjectile,
    hit: Option<(usize, Vec3)>,
    impact_pos: Vec3,
    impact_speed: f32,
    dmg: &mut DamageQueue,
    splash_buf: &mut Vec<usize>,
) {
    if proj.splash_radius > 0.0 {
        grid.splash_candidates(
            Vec2::new(impact_pos.x, impact_pos.z),
            proj.splash_radius,
            proj.team,
            dmg,
            splash_buf,
        );
        for &d in splash_buf.iter() {
            let target_kind = grid.kind[d];
            let final_damage = effective_damage(proj.attacker, target_kind, proj.damage, true);
            dmg.add(d, final_damage);
        }
        return;
    }
    let Some((dense, _)) = hit else {
        return;
    };
    let target_kind = grid.kind[dense];
    let raw = if proj.kind == ProjectileKind::LongArrow {
        proj.damage * long_arrow_speed_factor(proj.attacker, impact_speed)
    } else {
        proj.damage
    };
    let final_damage = effective_damage(proj.attacker, target_kind, raw, true);
    dmg.add(dense, final_damage);
}

/// Projectile 阶段：推进所有弹丸子步、处理单位/地面命中并应用伤害队列。
pub fn projectile_system(world: &mut World) {
    let started = Instant::now();
    if world
        .get_resource::<SimProjectiles>()
        .is_none_or(|p| p.items.is_empty())
    {
        world.resource_mut::<StageTimings>().projectile_ms = 0.0;
        return;
    }
    let dt = world.resource::<SimClock>().dt;
    world.resource_scope(|world, mut grid: Mut<ProjectileGrid>| {
        world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
            world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
                world.resource_scope(|world, params: Mut<SimParams>| {
                    grid.rebuild(world);
                    let dense = grid.pos.len();
                    if dense == 0 {
                        projectiles.items.clear();
                        return;
                    }
                    dmg.begin_tick(dense);
                    let mut splash_buf: Vec<usize> = Vec::new();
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
                        let sub_count = if total_step.is_finite() && total_step > 0.0 {
                            ((total_step / MAX_SUBSTEP_DIST).ceil() as usize).clamp(1, MAX_SUBSTEPS)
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
                            if let Some((hit_dense, hit_pos)) =
                                grid.segment_hit(prev, next, &proj.team, &dmg)
                            {
                                apply_impact(
                                    &grid,
                                    proj,
                                    Some((hit_dense, hit_pos)),
                                    hit_pos,
                                    impact_speed,
                                    &mut dmg,
                                    &mut splash_buf,
                                );
                                proj.alive = false;
                                resolved = true;
                                break;
                            }
                            // 平坦地面 y=0 命中。
                            if next.y <= 0.0 && prev.y > 0.0 {
                                let t = (prev.y / (prev.y - next.y)).clamp(0.0, 1.0);
                                let impact_pos = prev + (next - prev) * t;
                                apply_impact(
                                    &grid,
                                    proj,
                                    None,
                                    impact_pos,
                                    impact_speed,
                                    &mut dmg,
                                    &mut splash_buf,
                                );
                                proj.alive = false;
                                resolved = true;
                                break;
                            }
                            proj.pos = next;
                        }
                        if !resolved && proj.alive && grid.out_of_bounds(proj.pos) {
                            proj.alive = false;
                        }
                    }
                    projectiles.items.retain(|p| p.alive);
                    apply_damage_queue(world, &dmg);
                });
            });
        });
    });
    world.resource_mut::<StageTimings>().projectile_ms = started.elapsed().as_secs_f64() * 1000.0;
}

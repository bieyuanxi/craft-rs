//! Phase 2.0 战斗阶段：基础近战前摇/命中 + 远程弹丸发射（不含能力/士气/地形 LOS）。
//!
//! 数据流：
//! 1. 从连续热 Table 列切片复制只读快照（位置/阵营/兵种/生命），用于跨单位目标读取；
//! 2. 单遍顺序遍历攻击者列，按 `SimId` 升序推进冷却/前摇/攻击决策，伤害写入稀疏
//!    `DamageQueue`（允许本 tick 内后续单位立即感知目标死亡，保持顺序确定性）；
//! 3. 统一将 `DamageQueue` 应用到 `SimHealth` / `SimOrderState` / `SimCombat`，死亡单位不
//!    从热 Table 移除，仅设为 `hp=0`、`state=Dead`，保持列布局稳定。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{Rng, TeamId, UnitId, Vec2, Vec3};
use craft_sim_api::UnitState;
use craft_sim_kernel::{
    AttackPhase, EYE_HEIGHT, ProjectileKind, UnitKind, WeaponMode, apply_spread,
    apply_spread_with_speed, effective_damage, launch_pitch, solve_high_arc_velocity,
    solve_launch_velocity,
};

use crate::components::{SimCombat, SimHealth, SimIdentity, SimOrderState, SimPose};
use crate::resources::{SimClock, SimDenseIndex, SimParams, StageTimings};

const TURN_RATE: f32 = 10.0;

/// 稀疏伤害队列：每 tick 递增 epoch，仅触碰实际受伤单位槽位。
#[derive(Resource, Default)]
pub struct DamageQueue {
    values: Vec<f32>,
    stamps: Vec<u32>,
    touched: Vec<u32>,
    epoch: u32,
}

impl DamageQueue {
    pub fn begin_tick(&mut self, dense: usize) {
        if self.values.len() != dense {
            self.values.clear();
            self.values.resize(dense, 0.0);
            self.stamps.clear();
            self.stamps.resize(dense, 0);
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
        self.touched.clear();
    }

    #[inline]
    pub fn add(&mut self, dense: usize, damage: f32) {
        if !damage.is_finite() || damage <= 0.0 || dense >= self.values.len() {
            return;
        }
        if self.stamps[dense] != self.epoch {
            self.stamps[dense] = self.epoch;
            self.values[dense] = damage;
            self.touched.push(dense as u32);
        } else {
            self.values[dense] += damage;
        }
    }

    #[inline]
    pub fn pending(&self, dense: usize) -> f32 {
        if self.stamps.get(dense).copied().unwrap_or(0) == self.epoch {
            self.values[dense]
        } else {
            0.0
        }
    }

    pub fn touched(&self) -> &[u32] {
        &self.touched
    }
}

/// 战斗只读快照缓存（复用容量）。
#[derive(Resource, Default)]
pub struct CombatScratch {
    pos: Vec<Vec2>,
    team: Vec<u8>,
    kind: Vec<UnitKind>,
    hp: Vec<f32>,
}

/// 弹丸实体（资源内 Vec，按发射顺序确定性推进/结算）。
#[derive(Clone, Copy, Debug)]
pub struct SimProjectile {
    pub kind: ProjectileKind,
    pub owner: UnitId,
    pub attacker: UnitKind,
    pub team: TeamId,
    pub pos: Vec3,
    pub velocity: Vec3,
    pub launch_pitch: f32,
    pub gravity_multiplier: f32,
    pub damage: f32,
    pub splash_radius: f32,
    pub age: f32,
    pub alive: bool,
}

#[derive(Resource, Default)]
pub struct SimProjectiles {
    pub items: Vec<SimProjectile>,
}

#[inline]
fn wrap_angle(mut a: f32) -> f32 {
    let pi = std::f32::consts::PI;
    let tau = std::f32::consts::TAU;
    a = (a + pi).rem_euclid(tau) - pi;
    if a < -pi { a + tau } else { a }
}

#[inline]
fn smooth_yaw(cur: f32, target: f32, max_delta: f32) -> f32 {
    cur + wrap_angle(target - cur).clamp(-max_delta, max_delta)
}

fn projectile_kind_for(kind: UnitKind, stats: &craft_sim_kernel::UnitStats) -> ProjectileKind {
    if let Some(projectile) = kind.def().projectile_kind {
        return projectile;
    }
    if stats.splash_radius > 0.0 {
        ProjectileKind::Cannonball
    } else {
        ProjectileKind::Bullet
    }
}

/// 将 `DamageQueue` 应用到单位健康/状态列；单热 Table 设计下保持 O(touched)。
pub(crate) fn apply_damage_queue(world: &mut World, dmg: &DamageQueue) {
    if dmg.touched.is_empty() {
        return;
    }
    let mut query =
        world.query_filtered::<(&mut SimHealth, &mut SimCombat, &mut SimOrderState), ()>();
    let Ok(iter) = query.contiguous_iter_mut(world) else {
        return;
    };
    let mut base = 0usize;
    for (mut healths, mut combats, mut orders) in iter {
        let healths = healths.bypass_change_detection();
        let combats = combats.bypass_change_detection();
        let orders = orders.bypass_change_detection();
        let len = healths.len();
        for &raw in dmg.touched() {
            let dense = raw as usize;
            if dense < base || dense >= base + len {
                continue;
            }
            let i = dense - base;
            let amount = dmg.pending(dense);
            if amount <= 0.0 {
                continue;
            }
            healths[i].hp -= amount;
            if healths[i].hp <= 0.0 {
                healths[i].hp = 0.0;
                orders[i].state = UnitState::Dead;
                orders[i].target = None;
                combats[i] = SimCombat::default();
            }
        }
        base += len;
    }
}

/// Combat 阶段：基础近战/远程攻击状态机与弹丸生成。
pub fn combat_system(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    world.resource_scope(|world, mut scratch: Mut<CombatScratch>| {
        world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
            world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
                world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
                    world.resource_scope(|world, params: Mut<SimParams>| {
                        // 1) 只读快照。
                        scratch.pos.clear();
                        scratch.team.clear();
                        scratch.kind.clear();
                        scratch.hp.clear();
                        {
                            let mut query =
                                world.query_filtered::<(&SimIdentity, &SimPose, &SimHealth), ()>();
                            if let Ok(iter) = query.contiguous_iter(world) {
                                for (identities, poses, healths) in iter {
                                    let len = identities.len();
                                    scratch.pos.reserve(len);
                                    scratch.team.reserve(len);
                                    scratch.kind.reserve(len);
                                    scratch.hp.reserve(len);
                                    for i in 0..len {
                                        scratch.pos.push(Vec2::new(poses[i].pos.x, poses[i].pos.z));
                                        scratch.team.push(identities[i].team.0);
                                        scratch.kind.push(identities[i].kind);
                                        scratch.hp.push(healths[i].hp);
                                    }
                                }
                            }
                        }
                        let dense = scratch.pos.len();
                        if dense == 0 {
                            return;
                        }
                        {
                            let clock = world.resource::<SimClock>();
                            let _ = clock;
                        }
                        dmg.begin_tick(dense);

                        // 2) 顺序决策 + 伤害入队 + 弹丸入列。
                        let mut query = world.query_filtered::<(
                            &SimIdentity,
                            &mut SimPose,
                            &mut SimCombat,
                            &mut SimOrderState,
                        ), ()>();
                        let Ok(iter) = query.contiguous_iter_mut(world) else {
                            return;
                        };
                        let mut base = 0usize;
                        for (identities, mut poses, mut combats, mut orders) in iter {
                            let poses = poses.bypass_change_detection();
                            let combats = combats.bypass_change_detection();
                            let orders = orders.bypass_change_detection();
                            let len = identities.len();
                            for i in 0..len {
                                let dense_idx = base + i;
                                let self_hp = scratch.hp.get(dense_idx).copied().unwrap_or(0.0)
                                    - dmg.pending(dense_idx);
                                let combat = &mut combats[i];
                                if self_hp <= 0.0 {
                                    continue;
                                }
                                if combat.attack_cooldown > 0.0 {
                                    combat.attack_cooldown = (combat.attack_cooldown - dt).max(0.0);
                                }
                                if combat.attack_phase == AttackPhase::Recovery
                                    && combat.attack_cooldown <= 0.0
                                {
                                    combat.attack_phase = AttackPhase::Idle;
                                }
                                let identity = identities[i];
                                let order = &mut orders[i];
                                let Some(tid) = order.target else {
                                    if combat.attack_phase == AttackPhase::Windup {
                                        *combat = SimCombat {
                                            attack_cooldown: combat.attack_cooldown,
                                            ..SimCombat::default()
                                        };
                                    }
                                    continue;
                                };
                                let Some(target_dense) = dense_index.get(tid) else {
                                    order.target = None;
                                    if combat.attack_phase == AttackPhase::Windup {
                                        *combat = SimCombat {
                                            attack_cooldown: combat.attack_cooldown,
                                            ..SimCombat::default()
                                        };
                                    }
                                    continue;
                                };
                                let target_hp =
                                    scratch.hp.get(target_dense).copied().unwrap_or(0.0)
                                        - dmg.pending(target_dense);
                                let target_team =
                                    scratch.team.get(target_dense).copied().unwrap_or(255);
                                if target_hp <= 0.0 || target_team == identity.team.0 {
                                    order.target = None;
                                    if combat.attack_phase == AttackPhase::Windup {
                                        *combat = SimCombat {
                                            attack_cooldown: combat.attack_cooldown,
                                            ..SimCombat::default()
                                        };
                                    }
                                    continue;
                                }
                                let target_pos = scratch.pos[target_dense];
                                let cur = Vec2::new(poses[i].pos.x, poses[i].pos.z);
                                let dx = target_pos.x - cur.x;
                                let dz = target_pos.y - cur.y;
                                let dist = (dx * dx + dz * dz).sqrt();
                                if !dist.is_finite() {
                                    continue;
                                }
                                let target_kind = scratch.kind[target_dense];
                                let kind = identity.kind;
                                let active = kind.active_weapon(WeaponMode::Bow);
                                let stats = kind.default_stats();

                                // 近战前摇：逐 tick 转向目标并推进；归零当 tick 命中。
                                if combat.attack_phase == AttackPhase::Windup {
                                    let Some(windup_target) = combat.windup_target else {
                                        combat.attack_phase = AttackPhase::Idle;
                                        combat.windup_timer = 0.0;
                                        combat.windup_total = 0.0;
                                        continue;
                                    };
                                    if windup_target != tid {
                                        combat.attack_phase = AttackPhase::Idle;
                                        combat.windup_timer = 0.0;
                                        combat.windup_total = 0.0;
                                        combat.windup_target = None;
                                        continue;
                                    }
                                    let desired_yaw = if dist > 1e-4 {
                                        dx.atan2(dz)
                                    } else {
                                        poses[i].yaw
                                    };
                                    poses[i].yaw =
                                        smooth_yaw(poses[i].yaw, desired_yaw, TURN_RATE * dt);
                                    order.state = UnitState::Attacking;
                                    let remaining = combat.windup_timer - dt;
                                    if remaining > 0.0 {
                                        combat.windup_timer = remaining;
                                        continue;
                                    }
                                    let windup_total = combat.windup_total;
                                    let interval = active.interval.max(0.0);
                                    combat.attack_phase = AttackPhase::Recovery;
                                    combat.windup_timer = 0.0;
                                    combat.windup_total = 0.0;
                                    combat.windup_target = None;
                                    combat.attack_cooldown = (interval - windup_total).max(0.0);
                                    if dist <= active.range {
                                        let final_damage = effective_damage(
                                            kind,
                                            target_kind,
                                            active.damage,
                                            false,
                                        );
                                        dmg.add(target_dense, final_damage);
                                    }
                                    continue;
                                }

                                if dist > active.range {
                                    continue;
                                }
                                let desired_yaw = if dist > 1e-4 {
                                    dx.atan2(dz)
                                } else {
                                    poses[i].yaw
                                };
                                poses[i].yaw =
                                    smooth_yaw(poses[i].yaw, desired_yaw, TURN_RATE * dt);
                                if combat.attack_cooldown > 0.0 {
                                    continue;
                                }
                                let interval = active.interval.max(0.0);
                                if !active.is_ranged {
                                    let windup = active.windup.max(0.0);
                                    if windup > 0.0 {
                                        combat.attack_phase = AttackPhase::Windup;
                                        combat.windup_timer = windup;
                                        combat.windup_total = windup;
                                        combat.windup_target = Some(tid);
                                        order.state = UnitState::Attacking;
                                    } else {
                                        combat.attack_phase = AttackPhase::Recovery;
                                        combat.attack_cooldown = interval;
                                        order.state = UnitState::Attacking;
                                        let final_damage = effective_damage(
                                            kind,
                                            target_kind,
                                            active.damage,
                                            false,
                                        );
                                        dmg.add(target_dense, final_damage);
                                    }
                                    continue;
                                }

                                // 远程/火炮：开火即生成弹丸并进入 Recovery。
                                let origin = Vec3::new(
                                    poses[i].pos.x,
                                    poses[i].pos.y + EYE_HEIGHT,
                                    poses[i].pos.z,
                                );
                                let aim = Vec3::new(target_pos.x, EYE_HEIGHT, target_pos.y);
                                let gravity = params.gravity * stats.projectile_gravity;
                                let velocity = if stats.high_arc {
                                    let Some(v) = solve_high_arc_velocity(
                                        origin,
                                        aim,
                                        stats.projectile_speed_min,
                                        stats.projectile_speed,
                                        gravity,
                                    ) else {
                                        continue;
                                    };
                                    v
                                } else {
                                    solve_launch_velocity(
                                        origin,
                                        aim,
                                        stats.projectile_speed,
                                        gravity,
                                    )
                                };
                                let seed = params.seed
                                    ^ u64::from(identity.sim_id.0)
                                        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                                    ^ tick.wrapping_mul(0xD1B5_4A32_D192_ED03)
                                    ^ u64::from(kind.tag());
                                let mut rng = Rng::from_seed(seed);
                                let velocity = if stats.high_arc {
                                    apply_spread_with_speed(
                                        velocity,
                                        stats.spread,
                                        stats.speed_spread,
                                        &mut rng,
                                    )
                                } else {
                                    apply_spread(velocity, stats.spread, &mut rng)
                                };
                                let shot_pitch = launch_pitch(velocity);
                                let kind_proj = projectile_kind_for(kind, &stats);
                                projectiles.items.push(SimProjectile {
                                    kind: kind_proj,
                                    owner: identity.sim_id,
                                    attacker: kind,
                                    team: identity.team,
                                    pos: origin,
                                    velocity,
                                    launch_pitch: shot_pitch,
                                    gravity_multiplier: stats.projectile_gravity,
                                    damage: active.damage,
                                    splash_radius: stats.splash_radius,
                                    age: 0.0,
                                    alive: true,
                                });
                                combat.attack_phase = AttackPhase::Recovery;
                                combat.windup_timer = 0.0;
                                combat.windup_total = 0.0;
                                combat.windup_target = None;
                                combat.attack_cooldown = interval;
                                order.state = UnitState::Attacking;
                            }
                            base += len;
                        }

                        // 3) 应用战斗阶段直接伤害。
                        apply_damage_queue(world, &dmg);
                    });
                });
            });
        });
    });
    world.resource_mut::<StageTimings>().combat_ms = started.elapsed().as_secs_f64() * 1000.0;
}

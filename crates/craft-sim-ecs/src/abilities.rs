//! Phase 2.3 特殊能力战斗系统（SparseSet `RoseKnightSkill` / `HorseArcherState`）。
//!
//! 与基础 `combat_system` 拆分：仅当场景存在玫瑰骑士/弓骑兵时运行，不再给普通兵种热循环
//! 增加寄存器/参数压力；内部仍使用连续热列切片做决策，通过小快照读 SparseSet 能力组件并把
//! 变化写回。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{Rng, UnitId, Vec2, Vec3};
use craft_sim_api::UnitState;
use craft_sim_kernel::{
    AttackPhase, EYE_HEIGHT, ProjectileKind, UnitKind, WeaponMode, apply_spread,
    apply_spread_with_speed, effective_damage, launch_pitch, solve_high_arc_velocity,
    solve_launch_velocity,
};
use craft_voxel::VoxelWorld;

use crate::arrows::{ArrowLaunch, SimArrowShots};
use crate::combat::{
    DamageQueue, SimProjectile, SimProjectiles, apply_damage_queue, apply_flank_if_rear,
    attack_los_clear,
};
use crate::components::{
    HorseArcherState, RoseKnightSkill, SimCombat, SimHealth, SimIdentity, SimMotion, SimOrderState,
    SimPose,
};
use crate::orders::Stance;
use crate::resources::{
    SimClock, SimDenseIndex, SimIndex, SimParams, SimSpecialUnits, SimTerrain, StageTimings,
};
use crate::separation::{SEP_MAX_SPEED, SepScratch, sep_query_radius_indices};

const TURN_RATE: f32 = 10.0;

/// 特殊能力单位本 tick 需要写回的热列变化。
#[derive(Clone, Copy, Debug)]
struct SpecialAction {
    dense: u32,
    combat: SimCombat,
    yaw: Option<f32>,
    state: Option<UnitState>,
    clear_target: bool,
}

/// 特殊能力战斗缓冲（跨 tick 复用容量）。
#[derive(Resource, Default)]
pub struct SpecialScratch {
    actions: Vec<SpecialAction>,
    rose_entries: Vec<(usize, RoseKnightSkill)>,
    horse_entries: Vec<(usize, HorseArcherState)>,
    rose_updates: Vec<(UnitId, RoseKnightSkill)>,
    horse_updates: Vec<(UnitId, HorseArcherState)>,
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

#[inline]
fn lookup_rose(entries: &[(usize, RoseKnightSkill)], dense: usize) -> RoseKnightSkill {
    match entries.binary_search_by_key(&dense, |(d, _)| *d) {
        Ok(idx) => entries[idx].1,
        Err(_) => RoseKnightSkill::default(),
    }
}

#[inline]
fn lookup_horse(entries: &[(usize, HorseArcherState)], dense: usize) -> HorseArcherState {
    match entries.binary_search_by_key(&dense, |(d, _)| *d) {
        Ok(idx) => entries[idx].1,
        Err(_) => HorseArcherState::default(),
    }
}

/// 近战命中时的玫瑰重斩伤害倍率与状态更新；返回 (raw_multiplier, 是否需要写回能力状态)。
fn heavy_strike(
    kind: UnitKind,
    rose_state: &mut Option<RoseKnightSkill>,
    rose_updates: &mut Vec<(UnitId, RoseKnightSkill)>,
    unit_id: UnitId,
) -> (f32, bool, f32) {
    let Some(heavy) = kind.def().special.and_then(|s| s.heavy) else {
        return (1.0, false, 0.0);
    };
    let Some(rose) = rose_state.as_mut() else {
        return (1.0, false, 0.0);
    };
    if rose.heavy_cooldown > 0.0 {
        return (1.0, false, 0.0);
    }
    rose.heavy_cooldown = heavy.cooldown;
    rose.heavy_strike_ready = false;
    rose_updates.push((unit_id, *rose));
    (heavy.damage_mult, true, heavy.stagger)
}

#[allow(clippy::too_many_arguments)]
fn emit_action(
    actions: &mut Vec<SpecialAction>,
    dense: usize,
    combat: SimCombat,
    yaw: Option<f32>,
    state: Option<UnitState>,
    clear_target: bool,
) {
    actions.push(SpecialAction {
        dense: dense as u32,
        combat,
        yaw,
        state,
        clear_target,
    });
}

/// 特殊能力兵种战斗决策（玫瑰骑士/弓骑兵；读取并写回 SparseSet 能力状态）。
#[allow(clippy::too_many_arguments)]
fn decide_special_unit(
    dense: usize,
    i: usize,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    combats: &[SimCombat],
    orders: &[SimOrderState],
    motions: &[SimMotion],
    dense_index: &SimDenseIndex,
    dmg: &mut DamageQueue,
    projectiles: &mut SimProjectiles,
    arrows: &mut SimArrowShots,
    params: &SimParams,
    actions: &mut Vec<SpecialAction>,
    ranges: &[f32; UnitKind::COUNT],
    terrain: &VoxelWorld,
    sep: &SepScratch,
    slack: f32,
    rose_entries: &[(usize, RoseKnightSkill)],
    horse_entries: &[(usize, HorseArcherState)],
    rose_updates: &mut Vec<(UnitId, RoseKnightSkill)>,
    horse_updates: &mut Vec<(UnitId, HorseArcherState)>,
    dt: f32,
    tick: u64,
) {
    let self_hp = healths[i].hp - dmg.pending(dense);
    if self_hp <= 0.0 {
        return;
    }
    let mut combat = combats[i];
    let mut cooldown_changed = false;
    if combat.attack_cooldown > 0.0 {
        combat.attack_cooldown = (combat.attack_cooldown - dt).max(0.0);
        cooldown_changed = true;
    }
    if combat.attack_phase == AttackPhase::Recovery && combat.attack_cooldown <= 0.0 {
        combat.attack_phase = AttackPhase::Idle;
        cooldown_changed = true;
    }

    let identity = &identities[i];
    let kind = identity.kind;
    let mut rose_state = (kind == UnitKind::RoseKnight).then(|| lookup_rose(rose_entries, dense));
    let mut horse_state =
        (kind == UnitKind::HorseArcher).then(|| lookup_horse(horse_entries, dense));
    let order = &orders[i];
    if order.state == UnitState::Routing || order.stance == Stance::HoldFire {
        if let Some(rose) = rose_state.as_mut()
            && rose.spin_timer > 0.0
        {
            rose.spin_timer = 0.0;
            rose.spin_progress = 0.0;
            rose_updates.push((identity.sim_id, *rose));
        }
        let needs_reset = combat.attack_phase != AttackPhase::Idle
            || combat.windup_timer != 0.0
            || combat.windup_total != 0.0
            || combat.windup_target.is_some()
            || combat.blocked_ticks != 0;
        if needs_reset {
            emit_action(
                actions,
                dense,
                SimCombat {
                    attack_cooldown: combat.attack_cooldown,
                    ..SimCombat::default()
                },
                None,
                None,
                false,
            );
        } else if cooldown_changed {
            emit_action(actions, dense, combat, None, None, false);
        }
        return;
    }
    if rose_state.is_some_and(|r| r.spin_timer > 0.0) {
        // 旋转大剑进行中：保持攻击姿态并跳过普通攻击。
        emit_action(
            actions,
            dense,
            combat,
            None,
            Some(UnitState::Attacking),
            false,
        );
        return;
    }
    let Some(tid) = order.target else {
        if combat.attack_phase == AttackPhase::Windup {
            emit_action(
                actions,
                dense,
                SimCombat {
                    attack_cooldown: combat.attack_cooldown,
                    ..SimCombat::default()
                },
                None,
                None,
                false,
            );
        } else if cooldown_changed {
            emit_action(actions, dense, combat, None, None, false);
        }
        return;
    };
    let Some(target_dense) = dense_index.get(tid) else {
        emit_action(
            actions,
            dense,
            if combat.attack_phase == AttackPhase::Windup {
                SimCombat {
                    attack_cooldown: combat.attack_cooldown,
                    ..SimCombat::default()
                }
            } else {
                combat
            },
            None,
            None,
            true,
        );
        return;
    };
    if target_dense >= identities.len() {
        emit_action(actions, dense, combat, None, None, true);
        return;
    }
    let target_hp = healths[target_dense].hp - dmg.pending(target_dense);
    let target_identity = identities[target_dense];
    if target_hp <= 0.0 || target_identity.team == identity.team {
        emit_action(
            actions,
            dense,
            if combat.attack_phase == AttackPhase::Windup {
                SimCombat {
                    attack_cooldown: combat.attack_cooldown,
                    ..SimCombat::default()
                }
            } else {
                combat
            },
            None,
            None,
            true,
        );
        return;
    }
    let target_pose = &poses[target_dense];
    let target_pos = Vec2::new(target_pose.pos.x, target_pose.pos.z);
    let cur = Vec2::new(poses[i].pos.x, poses[i].pos.z);
    let dx = target_pos.x - cur.x;
    let dz = target_pos.y - cur.y;
    let dist = (dx * dx + dz * dz).sqrt();
    if !dist.is_finite() {
        return;
    }
    let target_kind = target_identity.kind;

    // 弓骑兵：换武器锁定滞回（2.2m 切短剑 / 3.0m 切回弓）。
    let mut weapon_mode = WeaponMode::Bow;
    if let Some(horse) = horse_state.as_mut() {
        weapon_mode = horse.weapon_mode;
        if horse.weapon_swap_timer > 0.0 {
            if cooldown_changed {
                emit_action(actions, dense, combat, None, None, false);
            }
            return;
        }
        if let Some(sk) = kind.def().skirmisher {
            let switch_to = match horse.weapon_mode {
                WeaponMode::Bow if dist <= sk.melee_enter_distance => Some(WeaponMode::Sword),
                WeaponMode::Sword if dist >= sk.melee_exit_distance => Some(WeaponMode::Bow),
                _ => None,
            };
            if let Some(mode) = switch_to {
                horse.weapon_mode = mode;
                horse.weapon_swap_timer = sk.swap_time;
                horse.weapon_swap_total = sk.swap_time;
                horse.weapon_swap_progress = 0.0;
                horse_updates.push((identity.sim_id, *horse));
                emit_action(
                    actions,
                    dense,
                    SimCombat {
                        attack_cooldown: combat.attack_cooldown,
                        ..SimCombat::default()
                    },
                    None,
                    None,
                    false,
                );
                return;
            }
            weapon_mode = horse.weapon_mode;
        }
    }

    // 近战前摇：逐 tick 转向目标并推进；归零当 tick 命中。
    if combat.attack_phase == AttackPhase::Windup {
        let Some(windup_target) = combat.windup_target else {
            emit_action(
                actions,
                dense,
                SimCombat {
                    attack_phase: AttackPhase::Idle,
                    attack_cooldown: combat.attack_cooldown,
                    ..SimCombat::default()
                },
                None,
                None,
                false,
            );
            return;
        };
        if windup_target != tid {
            emit_action(
                actions,
                dense,
                SimCombat {
                    attack_phase: AttackPhase::Idle,
                    attack_cooldown: combat.attack_cooldown,
                    ..SimCombat::default()
                },
                None,
                None,
                false,
            );
            return;
        }
        let desired_yaw = if dist > 1e-4 {
            dx.atan2(dz)
        } else {
            poses[i].yaw
        };
        let new_yaw = smooth_yaw(poses[i].yaw, desired_yaw, TURN_RATE * dt);
        let remaining = combat.windup_timer - dt;
        if remaining > 0.0 {
            emit_action(
                actions,
                dense,
                SimCombat {
                    windup_timer: remaining,
                    ..combat
                },
                Some(new_yaw),
                Some(UnitState::Attacking),
                false,
            );
            return;
        }
        let windup_total = combat.windup_total;
        let active = kind.active_weapon(weapon_mode);
        let interval = active.interval.max(0.0);
        let out_combat = SimCombat {
            attack_phase: AttackPhase::Recovery,
            attack_cooldown: (interval - windup_total).max(0.0),
            ..SimCombat::default()
        };
        let stats = kind.default_stats();
        if dist <= active.range
            && attack_los_clear(
                terrain,
                active.is_ranged,
                stats.high_arc,
                poses[i].pos,
                target_pose.pos,
            )
        {
            apply_flank_if_rear(poses, target_dense, cur, target_pos, dmg);
            let (mult, heavy_triggered, heavy_stagger) =
                heavy_strike(kind, &mut rose_state, rose_updates, identity.sim_id);
            let final_damage = effective_damage(kind, target_kind, active.damage * mult, false);
            dmg.add(target_dense, final_damage);
            if heavy_triggered {
                dmg.add_morale(target_dense, 0.08);
                dmg.add_impulse(target_dense, Vec2::ZERO, heavy_stagger);
            }
        }
        emit_action(
            actions,
            dense,
            out_combat,
            Some(new_yaw),
            Some(UnitState::Attacking),
            false,
        );
        return;
    }

    // 玫瑰骑士旋转大剑：目标进入技能半径且冷却就绪时优先释放。
    if let Some(rose) = rose_state.as_mut()
        && let Some(spin) = kind.def().special.and_then(|s| s.spin)
        && rose.spin_cooldown <= 0.0
        && dist <= spin.radius
        && attack_los_clear(terrain, false, false, poses[i].pos, target_pose.pos)
    {
        let desired_yaw = if dist > 1e-4 {
            dx.atan2(dz)
        } else {
            poses[i].yaw
        };
        let new_yaw = smooth_yaw(poses[i].yaw, desired_yaw, TURN_RATE * dt);
        let mut buf: Vec<usize> = Vec::new();
        sep_query_radius_indices(
            sep,
            identities,
            poses,
            healths,
            cur,
            spin.radius,
            slack,
            &mut buf,
        );
        let raw = kind.default_stats().attack_damage * spin.damage_mult;
        for &victim_dense in &buf {
            if victim_dense == dense {
                continue;
            }
            let Some(victim) = identities.get(victim_dense).copied() else {
                continue;
            };
            if victim.team == identity.team {
                continue;
            }
            if healths[victim_dense].hp - dmg.pending(victim_dense) <= 0.0 {
                continue;
            }
            if !attack_los_clear(terrain, false, false, poses[i].pos, poses[victim_dense].pos) {
                continue;
            }
            let final_damage = effective_damage(kind, victim.kind, raw, false);
            dmg.add(victim_dense, final_damage);
            dmg.add_morale(victim_dense, 0.05);
            let vx = poses[victim_dense].pos.x - poses[i].pos.x;
            let vz = poses[victim_dense].pos.z - poses[i].pos.z;
            let len = (vx * vx + vz * vz).sqrt();
            let dir = if len > 1e-6 {
                Vec2::new(vx / len, vz / len)
            } else {
                Vec2::ZERO
            };
            dmg.add_impulse(victim_dense, dir * spin.knockback, spin.stagger);
        }
        rose.spin_timer = spin.duration;
        rose.spin_cooldown = spin.cooldown;
        rose.spin_progress = 0.0;
        rose.heavy_strike_ready = rose.heavy_cooldown <= 0.0;
        rose_updates.push((identity.sim_id, *rose));
        emit_action(
            actions,
            dense,
            SimCombat {
                attack_cooldown: combat.attack_cooldown,
                ..SimCombat::default()
            },
            Some(new_yaw),
            Some(UnitState::Attacking),
            false,
        );
        return;
    }

    let active_range = if let Some(horse) = horse_state {
        kind.active_weapon(horse.weapon_mode).range
    } else {
        ranges[kind.index()]
    };
    if dist > active_range {
        if cooldown_changed {
            emit_action(actions, dense, combat, None, None, false);
        }
        return;
    }
    let desired_yaw = if dist > 1e-4 {
        dx.atan2(dz)
    } else {
        poses[i].yaw
    };
    let new_yaw = smooth_yaw(poses[i].yaw, desired_yaw, TURN_RATE * dt);
    let active = kind.active_weapon(weapon_mode);
    let stats = kind.default_stats();
    if !attack_los_clear(
        terrain,
        active.is_ranged,
        stats.high_arc,
        poses[i].pos,
        target_pose.pos,
    ) {
        emit_action(actions, dense, combat, Some(new_yaw), None, false);
        return;
    }
    if combat.attack_cooldown > 0.0 {
        emit_action(actions, dense, combat, Some(new_yaw), None, false);
        return;
    }
    let interval = active.interval.max(0.0);
    if !active.is_ranged {
        let windup = active.windup.max(0.0);
        if windup > 0.0 {
            emit_action(
                actions,
                dense,
                SimCombat {
                    attack_phase: AttackPhase::Windup,
                    attack_cooldown: combat.attack_cooldown,
                    windup_timer: windup,
                    windup_total: windup,
                    windup_target: Some(tid),
                    blocked_ticks: 0,
                },
                Some(new_yaw),
                Some(UnitState::Attacking),
                false,
            );
        } else {
            apply_flank_if_rear(poses, target_dense, cur, target_pos, dmg);
            let (mult, heavy_triggered, heavy_stagger) =
                heavy_strike(kind, &mut rose_state, rose_updates, identity.sim_id);
            let final_damage = effective_damage(kind, target_kind, active.damage * mult, false);
            dmg.add(target_dense, final_damage);
            if heavy_triggered {
                dmg.add_morale(target_dense, 0.08);
                dmg.add_impulse(target_dense, Vec2::ZERO, heavy_stagger);
            }
            emit_action(
                actions,
                dense,
                SimCombat {
                    attack_phase: AttackPhase::Recovery,
                    attack_cooldown: interval,
                    ..SimCombat::default()
                },
                Some(new_yaw),
                Some(UnitState::Attacking),
                false,
            );
        }
        return;
    }

    // 远程/火炮：开火即生成弹丸并进入 Recovery。
    let origin = Vec3::new(poses[i].pos.x, poses[i].pos.y + EYE_HEIGHT, poses[i].pos.z);
    let aim = Vec3::new(
        target_pose.pos.x,
        target_pose.pos.y + EYE_HEIGHT,
        target_pose.pos.z,
    );
    let gravity = params.gravity * stats.projectile_gravity;
    let velocity = if stats.high_arc {
        let Some(v) = solve_high_arc_velocity(
            origin,
            aim,
            stats.projectile_speed_min,
            stats.projectile_speed,
            gravity,
        ) else {
            emit_action(actions, dense, combat, Some(new_yaw), None, false);
            return;
        };
        v
    } else {
        solve_launch_velocity(origin, aim, stats.projectile_speed, gravity)
    };
    let seed = params.seed
        ^ u64::from(identity.sim_id.0).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ tick.wrapping_mul(0xD1B5_4A32_D192_ED03)
        ^ u64::from(kind.tag());
    let mut rng = Rng::from_seed(seed);
    let spread = if let Some(sk) = kind.def().skirmisher {
        let actual_speed = motions[i].momentum.length() / kind.mass().max(1e-3);
        let ratio = if stats.speed > 0.0 {
            (actual_speed / stats.speed).clamp(0.0, 1.0)
        } else {
            0.0
        };
        stats.spread + sk.move_spread * ratio
    } else {
        stats.spread
    };
    let velocity = if stats.high_arc {
        apply_spread_with_speed(velocity, spread, stats.speed_spread, &mut rng)
    } else {
        apply_spread(velocity, spread, &mut rng)
    };
    let shot_pitch = launch_pitch(velocity);
    let kind_proj = projectile_kind_for(kind, &stats);
    if matches!(kind_proj, ProjectileKind::Arrow | ProjectileKind::LongArrow) {
        let _ = arrows.schedule_arrow(
            ArrowLaunch {
                kind: kind_proj,
                owner: identity.sim_id,
                attacker: kind,
                team: identity.team,
                target: tid,
                origin,
                aim,
                velocity,
                gravity,
                damage: active.damage,
                launch_pitch: shot_pitch,
            },
            tick,
            dt,
            params.max_projectile_time,
        );
    } else {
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
    }
    emit_action(
        actions,
        dense,
        SimCombat {
            attack_phase: AttackPhase::Recovery,
            attack_cooldown: interval,
            ..SimCombat::default()
        },
        Some(new_yaw),
        Some(UnitState::Attacking),
        false,
    );
}

/// Combat 阶段：基础近战/远程攻击状态机、特殊能力与弹丸生成。
pub fn special_combat_system(world: &mut World) {
    let started = Instant::now();
    let has_special = world
        .get_resource::<SimSpecialUnits>()
        .is_some_and(|s| !s.rose_knights.is_empty() || !s.horse_archers.is_empty());
    if !has_special {
        world.resource_mut::<StageTimings>().combat_special_ms = 0.0;
        return;
    }
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let terrain = world.resource::<SimTerrain>().0.clone();
    world.resource_scope(|world, mut scratch: Mut<SpecialScratch>| {
        world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
            world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
                world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
                    world.resource_scope(|world, mut arrows: Mut<SimArrowShots>| {
                        world.resource_scope(|world, params: Mut<SimParams>| {
                        world.resource_scope(|world, sep: Mut<SepScratch>| {
                            world.resource_scope(|world, sim_index: Mut<SimIndex>| {
                                world.resource_scope(|world, special: Mut<SimSpecialUnits>| {
                                    let dense = dense_index.map_len();
                                    dmg.begin_tick(dense);
                                    scratch.actions.clear();
                                    scratch.rose_entries.clear();
                                    scratch.horse_entries.clear();
                                    scratch.rose_updates.clear();
                                    scratch.horse_updates.clear();

                                    // 0) 特殊能力计时递减（SparseSet）与本 tick 小快照。
                                    for &unit_id in special.rose_knights.iter() {
                                        let Some(entity) = sim_index.get(unit_id) else {
                                            continue;
                                        };
                                        let hp =
                                            world.get::<SimHealth>(entity).map_or(0.0, |h| h.hp);
                                        if hp <= 0.0 {
                                            continue;
                                        }
                                        let kind =
                                            world.get::<SimIdentity>(entity).map(|id| id.kind);
                                        let spin =
                                            kind.and_then(|k| k.def().special.and_then(|s| s.spin));
                                        let Some(mut skill) =
                                            world.get_mut::<RoseKnightSkill>(entity)
                                        else {
                                            continue;
                                        };
                                        skill.spin_timer = (skill.spin_timer - dt).max(0.0);
                                        skill.spin_cooldown = (skill.spin_cooldown - dt).max(0.0);
                                        skill.heavy_cooldown = (skill.heavy_cooldown - dt).max(0.0);
                                        if let Some(spin) = spin {
                                            skill.spin_progress = if skill.spin_timer > 0.0 {
                                                (1.0 - skill.spin_timer / spin.duration)
                                                    .clamp(0.0, 1.0)
                                            } else {
                                                0.0
                                            };
                                        } else {
                                            skill.spin_progress = 0.0;
                                        }
                                        skill.heavy_strike_ready = skill.heavy_cooldown <= 0.0;
                                        let snapshot = *skill;
                                        if let Some(d) = dense_index.get(unit_id) {
                                            scratch.rose_entries.push((d, snapshot));
                                        }
                                    }
                                    scratch.rose_entries.sort_unstable_by_key(|(d, _)| *d);
                                    for &unit_id in special.horse_archers.iter() {
                                        let Some(entity) = sim_index.get(unit_id) else {
                                            continue;
                                        };
                                        let hp =
                                            world.get::<SimHealth>(entity).map_or(0.0, |h| h.hp);
                                        if hp <= 0.0 {
                                            continue;
                                        }
                                        let Some(mut state) =
                                            world.get_mut::<HorseArcherState>(entity)
                                        else {
                                            continue;
                                        };
                                        if state.weapon_swap_timer > 0.0 {
                                            state.weapon_swap_timer =
                                                (state.weapon_swap_timer - dt).max(0.0);
                                            if state.weapon_swap_timer <= 0.0 {
                                                state.weapon_swap_total = 0.0;
                                            }
                                        }
                                        state.weapon_swap_progress = if state.weapon_swap_timer
                                            > 0.0
                                            && state.weapon_swap_total > 0.0
                                        {
                                            (1.0 - state.weapon_swap_timer
                                                / state.weapon_swap_total)
                                                .clamp(0.0, 1.0)
                                        } else {
                                            0.0
                                        };
                                        let snapshot = *state;
                                        if let Some(d) = dense_index.get(unit_id) {
                                            scratch.horse_entries.push((d, snapshot));
                                        }
                                    }
                                    scratch.horse_entries.sort_unstable_by_key(|(d, _)| *d);

                                    let slack = SEP_MAX_SPEED * dt.max(0.0) + 1e-3;
                                    let ranges: [f32; UnitKind::COUNT] =
                                        std::array::from_fn(|idx| {
                                            UnitKind::from_index(idx).map_or(0.0, |kind| {
                                                kind.default_stats().attack_range
                                            })
                                        });
                                    let SpecialScratch {
                                        actions,
                                        rose_entries,
                                        horse_entries,
                                        rose_updates,
                                        horse_updates,
                                    } = &mut *scratch;
                                    {
                                        let mut query = world.query_filtered::<(
                                            &SimIdentity,
                                            &SimPose,
                                            &SimHealth,
                                            &SimCombat,
                                            &SimOrderState,
                                            &SimMotion,
                                        ), ()>(
                                        );
                                        if let Ok(iter) = query.contiguous_iter(world) {
                                            let mut base = 0usize;
                                            for (
                                                identities,
                                                poses,
                                                healths,
                                                combats,
                                                orders,
                                                motions,
                                            ) in iter
                                            {
                                                for i in 0..identities.len() {
                                                    let kind = identities[i].kind;
                                                    if !matches!(
                                                        kind,
                                                        UnitKind::RoseKnight
                                                            | UnitKind::HorseArcher
                                                    ) {
                                                        continue;
                                                    }
                                                    decide_special_unit(
                                                        base + i,
                                                        i,
                                                        identities,
                                                        poses,
                                                        healths,
                                                        combats,
                                                        orders,
                                                        motions,
                                                        &dense_index,
                                                        &mut dmg,
                                                        &mut projectiles,
                                                        &mut arrows,
                                                        &params,
                                                        actions,
                                                        &ranges,
                                                        &terrain,
                                                        &sep,
                                                        slack,
                                                        rose_entries,
                                                        horse_entries,
                                                        rose_updates,
                                                        horse_updates,
                                                        dt,
                                                        tick,
                                                    );
                                                }
                                                base += identities.len();
                                            }
                                        }
                                    }

                                    if !actions.is_empty() {
                                        let mut query = world.query_filtered::<(
                                            &mut SimPose,
                                            &mut SimCombat,
                                            &mut SimOrderState,
                                        ), ()>(
                                        );
                                        if let Ok(iter) = query.contiguous_iter_mut(world) {
                                            let mut action_idx = 0usize;
                                            let mut base = 0usize;
                                            for (mut poses, mut combats, mut orders) in iter {
                                                let poses = poses.bypass_change_detection();
                                                let combats = combats.bypass_change_detection();
                                                let orders = orders.bypass_change_detection();
                                                let table_end = base + poses.len();
                                                while action_idx < actions.len() {
                                                    let action = actions[action_idx];
                                                    let dense_idx = action.dense as usize;
                                                    if dense_idx >= table_end {
                                                        break;
                                                    }
                                                    let local = dense_idx - base;
                                                    if let Some(yaw) = action.yaw {
                                                        poses[local].yaw = yaw;
                                                    }
                                                    combats[local] = action.combat;
                                                    if let Some(state) = action.state {
                                                        orders[local].state = state;
                                                    }
                                                    if action.clear_target {
                                                        orders[local].target = None;
                                                    }
                                                    action_idx += 1;
                                                }
                                                base = table_end;
                                            }
                                        }
                                    }
                                    apply_damage_queue(world, &dmg);
                                    for &(unit_id, state) in rose_updates.iter() {
                                        if let Some(entity) = sim_index.get(unit_id)
                                            && let Some(mut slot) = world
                                                .entity_mut(entity)
                                                .get_mut::<RoseKnightSkill>()
                                        {
                                            *slot = state;
                                        }
                                    }
                                    for &(unit_id, state) in horse_updates.iter() {
                                        if let Some(entity) = sim_index.get(unit_id)
                                            && let Some(mut slot) = world
                                                .entity_mut(entity)
                                                .get_mut::<HorseArcherState>()
                                        {
                                            *slot = state;
                                        }
                                    }
                                });
                            });
                        });
                    });
                    });
                });
            });
        });
    });
    world.resource_mut::<StageTimings>().combat_special_ms =
        started.elapsed().as_secs_f64() * 1000.0;
}

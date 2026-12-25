//! Phase 2.0/2.1 战斗阶段：基础近战前摇/命中 + 远程弹丸发射（不含能力/士气/地形 LOS）。
//!
//! Phase 2.1 将“全量只读快照复制 + 单遍可变决策”改为：
//! 1. 仅对 `SimCombat` 做一遍冷却/收招递减；
//! 2. 决策阶段直接读取热 Table 连续列切片（不复制 pos/team/kind/hp 数组），
//!    目标信息按 `SimDenseIndex` 直接读取目标列；伤害写入稀疏 `DamageQueue`；
//! 3. 仅将真正发生变化的战斗单位写入可复用 `CombatAction` 列表，随后单遍应用到
//!    `SimPose.yaw / SimCombat / SimOrderState.state|target`，再统一应用伤害队列。
//!
//! 死亡单位始终保留在热 Table 中（仅 `hp=0`、`state=Dead`），不触发 archetype/Table 迁移。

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
use crate::resources::{SimClock, SimDenseIndex, SimParams, SimSquads, StageTimings};

const TURN_RATE: f32 = 10.0;
/// 每次受击的基础士气损失系数（按伤害/最大生命与小队初始人数归一）。
pub(crate) const HIT_MORALE_COEF: f32 = 0.08;
/// 每阵亡一人的额外士气惩罚（按小队初始人数分摊）。
pub(crate) const DEATH_MORALE_COST: f32 = 0.5;

/// 稀疏伤害队列：每 tick 递增 epoch，仅触碰实际受伤单位槽位。
#[derive(Resource, Default)]
pub struct DamageQueue {
    values: Vec<f32>,
    stamps: Vec<u32>,
    touched: Vec<u32>,
    morale_values: Vec<f32>,
    morale_stamps: Vec<u32>,
    morale_touched: Vec<u32>,
    epoch: u32,
}

impl DamageQueue {
    pub fn begin_tick(&mut self, dense: usize) {
        if self.values.len() != dense {
            self.values.clear();
            self.values.resize(dense, 0.0);
            self.stamps.clear();
            self.stamps.resize(dense, 0);
            self.morale_values.clear();
            self.morale_values.resize(dense, 0.0);
            self.morale_stamps.clear();
            self.morale_stamps.resize(dense, 0);
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.morale_stamps.fill(0);
            self.epoch = 1;
        }
        self.touched.clear();
        self.morale_touched.clear();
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

    /// 追加对目标所属小队的额外士气打击（能力/侧后攻击等）。
    #[inline]
    pub fn add_morale(&mut self, dense: usize, amount: f32) {
        if !amount.is_finite() || amount <= 0.0 || dense >= self.morale_values.len() {
            return;
        }
        if self.morale_stamps[dense] != self.epoch {
            self.morale_stamps[dense] = self.epoch;
            self.morale_values[dense] = amount;
            self.morale_touched.push(dense as u32);
        } else {
            self.morale_values[dense] += amount;
        }
    }

    #[inline]
    pub fn pending_morale(&self, dense: usize) -> f32 {
        if self.morale_stamps.get(dense).copied().unwrap_or(0) == self.epoch {
            self.morale_values[dense]
        } else {
            0.0
        }
    }

    pub fn morale_touched(&self) -> &[u32] {
        &self.morale_touched
    }
}

/// 单个攻击者本 tick 需要写回的变化（仅活跃/有状态变化的单位产出）。
#[derive(Clone, Copy, Debug)]
struct CombatAction {
    dense: u32,
    combat: SimCombat,
    yaw: Option<f32>,
    state: Option<UnitState>,
    clear_target: bool,
}

/// 战斗动作缓冲（跨 tick 复用容量）。
#[derive(Resource, Default)]
pub struct CombatScratch {
    actions: Vec<CombatAction>,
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

/// 将 `DamageQueue` 应用到单位健康/状态列，并同步扣减小队士气（受击/阵亡/额外士气打击）。
pub(crate) fn apply_damage_queue(world: &mut World, dmg: &DamageQueue) {
    if dmg.touched.is_empty() && dmg.morale_touched.is_empty() {
        return;
    }
    let tick = world.resource::<SimClock>().tick;
    world.resource_scope(|world, mut squads: Mut<SimSquads>| {
        let mut query = world.query_filtered::<(
            &SimIdentity,
            &mut SimHealth,
            &mut SimCombat,
            &mut SimOrderState,
        ), ()>();
        let Ok(iter) = query.contiguous_iter_mut(world) else {
            return;
        };
        let mut base = 0usize;
        for (identities, mut healths, mut combats, mut orders) in iter {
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
                let squad_id = orders[i].squad;
                if let Some(sid) = squad_id
                    && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                {
                    let max_hp = identities[i].kind.default_stats().max_hp;
                    if max_hp.is_finite() && max_hp > 0.0 {
                        let ratio = (amount / max_hp).clamp(0.0, 1.0);
                        let hit_loss = HIT_MORALE_COEF * ratio / sq.member_count.max(8) as f32;
                        sq.morale = (sq.morale - hit_loss).clamp(0.0, 1.0);
                        sq.last_damage_tick = sq.last_damage_tick.max(tick);
                    }
                }
                healths[i].hp -= amount;
                if healths[i].hp <= 0.0 {
                    healths[i].hp = 0.0;
                    orders[i].state = UnitState::Dead;
                    orders[i].target = None;
                    combats[i] = SimCombat::default();
                    if let Some(sid) = squad_id
                        && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                    {
                        let share = DEATH_MORALE_COST / sq.member_count.max(1) as f32;
                        sq.morale = (sq.morale - share).clamp(0.0, 1.0);
                        sq.last_damage_tick = sq.last_damage_tick.max(tick);
                    }
                }
            }
            for &raw in dmg.morale_touched() {
                let dense = raw as usize;
                if dense < base || dense >= base + len {
                    continue;
                }
                let i = dense - base;
                if healths[i].hp <= 0.0 {
                    continue;
                }
                let amount = dmg.pending_morale(dense);
                if amount <= 0.0 {
                    continue;
                }
                if let Some(sid) = orders[i].squad
                    && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                {
                    sq.morale = (sq.morale - amount).clamp(0.0, 1.0);
                    sq.last_damage_tick = sq.last_damage_tick.max(tick);
                }
            }
            base += len;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_action(
    actions: &mut Vec<CombatAction>,
    dense: usize,
    combat: SimCombat,
    yaw: Option<f32>,
    state: Option<UnitState>,
    clear_target: bool,
) {
    actions.push(CombatAction {
        dense: dense as u32,
        combat,
        yaw,
        state,
        clear_target,
    });
}

/// 单单位战斗决策（只读列切片 + 稀疏伤害队列/弹丸队列）。
#[allow(clippy::too_many_arguments)]
fn decide_combat_unit(
    dense: usize,
    i: usize,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    combats: &[SimCombat],
    orders: &[SimOrderState],
    dense_index: &SimDenseIndex,
    dmg: &mut DamageQueue,
    projectiles: &mut SimProjectiles,
    params: &SimParams,
    actions: &mut Vec<CombatAction>,
    ranges: &[f32; UnitKind::COUNT],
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
    let order = &orders[i];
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
    let identity = identities[i];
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
    let kind = identity.kind;
    let target_kind = target_identity.kind;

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
        let active = kind.active_weapon(WeaponMode::Bow);
        let interval = active.interval.max(0.0);
        let out_combat = SimCombat {
            attack_phase: AttackPhase::Recovery,
            attack_cooldown: (interval - windup_total).max(0.0),
            ..SimCombat::default()
        };
        if dist <= active.range {
            let final_damage = effective_damage(kind, target_kind, active.damage, false);
            dmg.add(target_dense, final_damage);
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

    if dist > ranges[kind.index()] {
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
    if combat.attack_cooldown > 0.0 {
        emit_action(actions, dense, combat, Some(new_yaw), None, false);
        return;
    }
    let active = kind.active_weapon(WeaponMode::Bow);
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
                },
                Some(new_yaw),
                Some(UnitState::Attacking),
                false,
            );
        } else {
            let final_damage = effective_damage(kind, target_kind, active.damage, false);
            dmg.add(target_dense, final_damage);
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
    let aim = Vec3::new(target_pos.x, EYE_HEIGHT, target_pos.y);
    let stats = kind.default_stats();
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
    let velocity = if stats.high_arc {
        apply_spread_with_speed(velocity, stats.spread, stats.speed_spread, &mut rng)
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

/// Combat 阶段：基础近战/远程攻击状态机与弹丸生成。
pub fn combat_system(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let mut decide_ms = 0.0f64;
    let mut apply_ms = 0.0f64;
    world.resource_scope(|world, mut scratch: Mut<CombatScratch>| {
        world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
            world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
                world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
                    world.resource_scope(|world, params: Mut<SimParams>| {
                        let dense = dense_index.map_len();
                        dmg.begin_tick(dense);
                        scratch.actions.clear();

                        // 1) 只读列切片决策（冷却/收招也惰性在决策中推进并随动作写回）。
                        let ranges: [f32; UnitKind::COUNT] = std::array::from_fn(|idx| {
                            UnitKind::from_index(idx)
                                .map_or(0.0, |kind| kind.default_stats().attack_range)
                        });
                        let t1 = Instant::now();
                        {
                            let mut query = world.query_filtered::<(
                                &SimIdentity,
                                &SimPose,
                                &SimHealth,
                                &SimCombat,
                                &SimOrderState,
                            ), ()>();
                            if let Ok(iter) = query.contiguous_iter(world) {
                                let mut base = 0usize;
                                for (identities, poses, healths, combats, orders) in iter {
                                    for i in 0..identities.len() {
                                        if matches!(
                                            identities[i].kind,
                                            UnitKind::RoseKnight | UnitKind::HorseArcher
                                        ) {
                                            continue;
                                        }
                                        decide_combat_unit(
                                            base + i,
                                            i,
                                            identities,
                                            poses,
                                            healths,
                                            combats,
                                            orders,
                                            &dense_index,
                                            &mut dmg,
                                            &mut projectiles,
                                            &params,
                                            &mut scratch.actions,
                                            &ranges,
                                            dt,
                                            tick,
                                        );
                                    }
                                    base += identities.len();
                                }
                            }
                        }
                        decide_ms = t1.elapsed().as_secs_f64() * 1000.0;

                        // 3) 应用动作 + 伤害队列。
                        let t2 = Instant::now();
                        if !scratch.actions.is_empty() {
                            let mut query = world.query_filtered::<
                                (&mut SimPose, &mut SimCombat, &mut SimOrderState),
                                (),
                            >();
                            if let Ok(iter) = query.contiguous_iter_mut(world) {
                                let mut action_idx = 0usize;
                                let mut base = 0usize;
                                for (mut poses, mut combats, mut orders) in iter {
                                    let poses = poses.bypass_change_detection();
                                    let combats = combats.bypass_change_detection();
                                    let orders = orders.bypass_change_detection();
                                    let table_end = base + poses.len();
                                    while action_idx < scratch.actions.len() {
                                        let action = scratch.actions[action_idx];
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
                        apply_ms = t2.elapsed().as_secs_f64() * 1000.0;
                    });
                });
            });
        });
    });
    {
        let mut timings = world.resource_mut::<StageTimings>();
        timings.combat_ms = started.elapsed().as_secs_f64() * 1000.0;
        timings.combat_decide_ms = decide_ms;
        timings.combat_apply_ms = apply_ms;
    }
}

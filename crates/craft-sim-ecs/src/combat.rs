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
use craft_core::{Rng, TeamId, TerrainQuery, UnitId, Vec2, Vec3};
use craft_sim_api::{SimEvent, UnitState};
use craft_sim_kernel::{
    AttackPhase, EYE_HEIGHT, ProjectileKind, UnitKind, UnitTraits, WeaponMode, apply_spread,
    apply_spread_with_speed, effective_damage, launch_pitch, solve_high_arc_velocity,
    solve_launch_velocity,
};
use craft_voxel::VoxelWorld;

use crate::arrows::{ArrowLaunch, SimArrowShots};
use crate::components::{
    SimCombat, SimHealth, SimIdentity, SimMotion, SimOrderState, SimPose, SkirmisherState,
};
use crate::orders::Stance;
use crate::resources::{
    SimClock, SimDenseIndex, SimEventBuffer, SimIndex, SimParams, SimPool, SimSquads, SimTerrain,
    StageTimings,
};

const TURN_RATE: f32 = 10.0;
const MELEE_SIGHT_HEIGHT: f32 = 0.6;
/// 射程内但 LOS 连续受阻达到该 tick 数后登记临时避让（约 0.5s @32Hz）。
const LOS_AVOID_BLOCKED_TICKS: u32 = 16;
/// 临时避让 TTL（约 2s @32Hz；与主线 LOS_AVOID_TICKS 同口径）。
const LOS_AVOID_TTL_TICKS: u64 = 64;
const LOS_TOLERANCE: f32 = 1e-3;
const LOS_TARGET_EPS: f32 = 0.05;
/// Combat 活跃单位并行过滤分片数（与主线一致，小场景走串行）。
const COMBAT_ACTIVE_SHARDS: usize = 8;
const COMBAT_PARALLEL_MIN_UNITS: usize = 32_768;

type CombatTable<'a> = (
    &'a [SimIdentity],
    &'a [SimPose],
    &'a [SimHealth],
    &'a [SimCombat],
    &'a [SimOrderState],
    &'a [SimMotion],
);

/// 攻击视线：高抛远程跳过直线视线；远程眼位 1.2m、近战低位 0.6m。
pub(crate) fn attack_los_clear(
    terrain: &VoxelWorld,
    is_ranged: bool,
    high_arc: bool,
    from: Vec3,
    to: Vec3,
) -> bool {
    if is_ranged && high_arc {
        return true;
    }
    let h = if is_ranged {
        EYE_HEIGHT
    } else {
        MELEE_SIGHT_HEIGHT
    };
    let from = Vec3::new(from.x, from.y + h, from.z);
    let to = Vec3::new(to.x, to.y + h, to.z);
    let delta = to - from;
    let dist = delta.length();
    if !dist.is_finite() || dist <= 1e-4 {
        return true;
    }
    let dir = delta / dist;
    match terrain.raycast(from, dir, dist) {
        Some(hit) => !(hit.distance > LOS_TOLERANCE && hit.distance < dist - LOS_TARGET_EPS),
        None => true,
    }
}
/// 每次受击的基础士气损失系数（按伤害/最大生命与小队初始人数归一）。
pub(crate) const HIT_MORALE_COEF: f32 = 0.08;
/// 每阵亡一人的额外士气惩罚（按小队初始人数分摊）。
pub(crate) const DEATH_MORALE_COST: f32 = 0.5;
pub(crate) const FLANK_MORALE_DAMAGE: f32 = 0.01;
pub(crate) const ARTILLERY_MORALE_SHOCK: f32 = 0.03;

/// 稀疏伤害队列：每 tick 递增 epoch，仅触碰实际受伤单位槽位。
#[derive(Resource, Default)]
pub struct DamageQueue {
    values: Vec<f32>,
    stamps: Vec<u32>,
    touched: Vec<u32>,
    morale_values: Vec<f32>,
    morale_stamps: Vec<u32>,
    morale_touched: Vec<u32>,
    flank_values: Vec<f32>,
    flank_stamps: Vec<u32>,
    flank_touched: Vec<u32>,
    impulse_values: Vec<Vec2>,
    impulse_stagger: Vec<f32>,
    impulse_stamps: Vec<u32>,
    impulse_touched: Vec<u32>,
    epoch: u32,
}

impl DamageQueue {
    /// 场景加载时预分配稀疏队列缓冲，避免首个伤害 tick 的分配尖峰。
    pub fn prewarm(&mut self, dense: usize) {
        self.begin_tick(dense);
    }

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
            self.flank_values.clear();
            self.flank_values.resize(dense, 0.0);
            self.flank_stamps.clear();
            self.flank_stamps.resize(dense, 0);
            self.impulse_values.clear();
            self.impulse_values.resize(dense, Vec2::ZERO);
            self.impulse_stagger.clear();
            self.impulse_stagger.resize(dense, 0.0);
            self.impulse_stamps.clear();
            self.impulse_stamps.resize(dense, 0);
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.morale_stamps.fill(0);
            self.flank_stamps.fill(0);
            self.impulse_stamps.fill(0);
            self.epoch = 1;
        }
        self.touched.clear();
        self.morale_touched.clear();
        self.flank_touched.clear();
        self.impulse_touched.clear();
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

    /// 追加侧后攻击士气（应用时按 8/initial_members 缩放）。
    #[inline]
    pub fn add_flank_morale(&mut self, dense: usize, amount: f32) {
        if !amount.is_finite() || amount <= 0.0 || dense >= self.flank_values.len() {
            return;
        }
        if self.flank_stamps[dense] != self.epoch {
            self.flank_stamps[dense] = self.epoch;
            self.flank_values[dense] = amount;
            self.flank_touched.push(dense as u32);
        } else {
            self.flank_values[dense] += amount;
        }
    }

    #[inline]
    pub fn pending_flank_morale(&self, dense: usize) -> f32 {
        if self.flank_stamps.get(dense).copied().unwrap_or(0) == self.epoch {
            self.flank_values[dense]
        } else {
            0.0
        }
    }

    /// 追加击退速度脉冲与失调值。
    #[inline]
    pub fn add_impulse(&mut self, dense: usize, knockback: Vec2, stagger: f32) {
        if dense >= self.impulse_values.len() {
            return;
        }
        let knockback = if knockback.is_finite() {
            knockback
        } else {
            Vec2::ZERO
        };
        let stagger = if stagger.is_finite() {
            stagger.max(0.0)
        } else {
            0.0
        };
        if knockback == Vec2::ZERO && stagger <= 0.0 {
            return;
        }
        if self.impulse_stamps[dense] != self.epoch {
            self.impulse_stamps[dense] = self.epoch;
            self.impulse_values[dense] = knockback;
            self.impulse_stagger[dense] = stagger;
            self.impulse_touched.push(dense as u32);
        } else {
            self.impulse_values[dense] += knockback;
            self.impulse_stagger[dense] += stagger;
        }
    }

    #[inline]
    pub fn pending_impulse(&self, dense: usize) -> (Vec2, f32) {
        if self.impulse_stamps.get(dense).copied().unwrap_or(0) == self.epoch {
            (self.impulse_values[dense], self.impulse_stagger[dense])
        } else {
            (Vec2::ZERO, 0.0)
        }
    }
}

/// 近战命中时检查侧后攻击并追加侧后士气。
pub(crate) fn apply_flank_if_rear(
    poses: &[SimPose],
    target: usize,
    cur: Vec2,
    target_pos: Vec2,
    dmg: &mut DamageQueue,
) {
    let dx = target_pos.x - cur.x;
    let dz = target_pos.y - cur.y;
    let to_attacker = Vec2::new(-dx, -dz);
    let len = to_attacker.length();
    if len <= 1e-6 {
        return;
    }
    let yaw = poses[target].yaw;
    let forward = Vec2::new(yaw.sin(), yaw.cos());
    if forward.dot(to_attacker / len) < -0.35 {
        dmg.add_flank_morale(target, FLANK_MORALE_DAMAGE);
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
    reset_charge: bool,
}

/// 战斗动作缓冲（跨 tick 复用容量）。
#[derive(Resource, Default)]
pub struct CombatScratch {
    actions: Vec<CombatAction>,
    avoid_requests: Vec<(UnitId, UnitId)>,
    /// 并行活跃单位过滤分片缓冲（跨 tick 复用容量）。
    active_shards: Vec<Vec<u32>>,
    cooldown_shards: Vec<Vec<(u32, SimCombat, Option<f32>)>>,
    active: u32,
    in_range: u32,
    melee_in_range: u32,
    shots: [u32; 9],
    shot_seen: Vec<bool>,
    unique_shooters_by_kind: [u32; 9],
    total_shots: u64,
}

impl CombatScratch {
    /// 累计参与过开火的单位数（按兵种）与总开火次数；仅诊断，不进入状态哈希。
    pub fn unique_shooters_by_kind(&self) -> [u32; 9] {
        self.unique_shooters_by_kind
    }

    pub fn total_shots(&self) -> u64 {
        self.total_shots
    }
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
    if dmg.touched.is_empty()
        && dmg.morale_touched.is_empty()
        && dmg.flank_touched.is_empty()
        && dmg.impulse_touched.is_empty()
    {
        return;
    }
    let tick = world.resource::<SimClock>().tick;
    let mut deaths: Vec<SimEvent> = Vec::new();
    world.resource_scope(|world, mut squads: Mut<SimSquads>| {
        let mut query = world.query_filtered::<(
            &SimIdentity,
            &SimPose,
            &mut SimHealth,
            &mut SimCombat,
            &mut SimOrderState,
            &mut SimMotion,
        ), ()>();
        let Ok(iter) = query.contiguous_iter_mut(world) else {
            return;
        };
        let mut base = 0usize;
        for (identities, poses, mut healths, mut combats, mut orders, mut motions) in iter {
            let healths = healths.bypass_change_detection();
            let combats = combats.bypass_change_detection();
            let orders = orders.bypass_change_detection();
            let motions = motions.bypass_change_detection();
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
                    deaths.push(SimEvent::UnitDied {
                        id: identities[i].sim_id,
                        team: identities[i].team,
                        kind: identities[i].kind,
                        pos: poses[i].pos,
                    });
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
            for &raw in dmg.flank_touched.iter() {
                let dense = raw as usize;
                if dense < base || dense >= base + len {
                    continue;
                }
                let i = dense - base;
                if healths[i].hp <= 0.0 {
                    continue;
                }
                let amount = dmg.pending_flank_morale(dense);
                if amount <= 0.0 {
                    continue;
                }
                if let Some(sid) = orders[i].squad
                    && let Some(sq) = squads.states.get_mut(sid.0 as usize)
                {
                    let scale = 8.0 / sq.member_count.max(8) as f32;
                    sq.morale = (sq.morale - amount * scale).clamp(0.0, 1.0);
                    sq.last_damage_tick = sq.last_damage_tick.max(tick);
                }
            }
            for &raw in dmg.impulse_touched.iter() {
                let dense = raw as usize;
                if dense < base || dense >= base + len {
                    continue;
                }
                let i = dense - base;
                if healths[i].hp <= 0.0 {
                    continue;
                }
                let (knockback, stagger) = dmg.pending_impulse(dense);
                motions[i].knockback += knockback;
                motions[i].stagger = (motions[i].stagger + stagger).clamp(0.0, 1.0);
            }
            base += len;
        }
    });
    if !deaths.is_empty() {
        world
            .resource_mut::<SimEventBuffer>()
            .events
            .extend(deaths);
    }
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
        reset_charge: false,
    });
}

/// 冲锋伤害倍率与命中后冲势消耗：仅 SHOCK_CAVALRY 骑乘重骑享受 1+charge 加成。
#[inline]
fn charge_damage_multiplier(kind: UnitKind, charge: f32) -> f32 {
    if kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) {
        1.0 + charge.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// 并行过滤与串行路径共用的战斗单位分类结果。
/// 分类保持 worker 数无关：同一输入在 1/2/4/8 worker 下走相同快路径与决策顺序。
enum CombatFastClass {
    Skip,
    Cooldown { combat: SimCombat, yaw: Option<f32> },
    Active,
}

/// 分类单位是否需要完整 `decide_combat_unit`：
/// - 远处/冷却中的单位在判空后仅回写冷却/转向（并行或串行相同）；
/// - 射程内且冷却归零、前摇、目标失效等情况进入完整决策。
#[allow(clippy::too_many_arguments)]
fn classify_combat_unit(
    dense: usize,
    kind: UnitKind,
    combat: SimCombat,
    order: &SimOrderState,
    cur_pos: Vec3,
    yaw: f32,
    team: TeamId,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    dense_index: &SimDenseIndex,
    ranges: &[f32; UnitKind::COUNT],
    dt: f32,
) -> CombatFastClass {
    if matches!(kind, UnitKind::RoseKnight | UnitKind::HorseArcher)
        || healths.get(dense).is_none_or(|h| h.hp <= 0.0)
    {
        return CombatFastClass::Skip;
    }
    if order.stance == Stance::HoldFire || order.state == UnitState::Routing {
        let needs_reset = combat.attack_phase != AttackPhase::Idle
            || combat.windup_timer != 0.0
            || combat.windup_total != 0.0
            || combat.windup_target.is_some()
            || combat.blocked_ticks != 0;
        return if needs_reset {
            CombatFastClass::Active
        } else {
            CombatFastClass::Skip
        };
    }
    let fast_phase = matches!(
        combat.attack_phase,
        AttackPhase::Idle | AttackPhase::Recovery
    ) && combat.windup_timer == 0.0
        && combat.windup_total == 0.0
        && combat.windup_target.is_none();
    if !fast_phase {
        return CombatFastClass::Active;
    }
    let mut updated = combat;
    if updated.attack_cooldown > 0.0 {
        updated.attack_cooldown = (updated.attack_cooldown - dt).max(0.0);
    }
    if updated.attack_phase == AttackPhase::Recovery && updated.attack_cooldown <= 0.0 {
        updated.attack_phase = AttackPhase::Idle;
    }
    let changed = updated.attack_cooldown != combat.attack_cooldown
        || updated.attack_phase != combat.attack_phase;
    let Some(tid) = order.target else {
        return if changed {
            CombatFastClass::Cooldown {
                combat: updated,
                yaw: None,
            }
        } else {
            CombatFastClass::Skip
        };
    };
    let Some(td) = dense_index.get(tid) else {
        return CombatFastClass::Active;
    };
    if td >= healths.len()
        || td >= poses.len()
        || td >= identities.len()
        || healths[td].hp <= 0.0
        || identities[td].team == team
    {
        return CombatFastClass::Active;
    }
    let tp = poses[td].pos;
    let dx = tp.x - cur_pos.x;
    let dz = tp.z - cur_pos.z;
    let dist2 = dx * dx + dz * dz;
    if !dist2.is_finite() {
        return CombatFastClass::Active;
    }
    let range = ranges[kind.index()];
    if dist2 > range * range {
        return if changed {
            CombatFastClass::Cooldown {
                combat: updated,
                yaw: None,
            }
        } else {
            CombatFastClass::Skip
        };
    }
    if updated.attack_cooldown > 0.0 {
        let dist = dist2.sqrt();
        let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
        let max_turn = TURN_RATE * dt;
        let new_yaw = smooth_yaw(yaw, desired_yaw, max_turn);
        let yaw_changed = new_yaw != yaw;
        if changed || yaw_changed {
            return CombatFastClass::Cooldown {
                combat: updated,
                yaw: yaw_changed.then_some(new_yaw),
            };
        }
        return CombatFastClass::Skip;
    }
    CombatFastClass::Active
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
    motions: &[SimMotion],
    dense_index: &SimDenseIndex,
    dmg: &mut DamageQueue,
    projectiles: &mut SimProjectiles,
    arrows: &mut SimArrowShots,
    params: &SimParams,
    scratch: &mut CombatScratch,
    ranges: &[f32; UnitKind::COUNT],
    terrain: &VoxelWorld,
    dt: f32,
    tick: u64,
) {
    let actions = &mut scratch.actions;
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
    if order.stance == Stance::HoldFire || order.state == UnitState::Routing {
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
        }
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
        let stats = kind.default_stats();
        let mut reset_charge = false;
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
            let charge_mult = charge_damage_multiplier(kind, motions[i].charge);
            let final_damage =
                effective_damage(kind, target_kind, active.damage * charge_mult, false);
            dmg.add(target_dense, final_damage);
            if kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) {
                reset_charge = true;
            }
        }
        actions.push(CombatAction {
            dense: dense as u32,
            combat: out_combat,
            yaw: Some(new_yaw),
            state: Some(UnitState::Attacking),
            clear_target: false,
            reset_charge,
        });
        return;
    }

    if dist > ranges[kind.index()] {
        if cooldown_changed {
            emit_action(actions, dense, combat, None, None, false);
        }
        return;
    }
    scratch.in_range = scratch.in_range.saturating_add(1);
    let desired_yaw = if dist > 1e-4 {
        dx.atan2(dz)
    } else {
        poses[i].yaw
    };
    let new_yaw = smooth_yaw(poses[i].yaw, desired_yaw, TURN_RATE * dt);
    let active = kind.active_weapon(WeaponMode::Bow);
    if !active.is_ranged {
        scratch.melee_in_range = scratch.melee_in_range.saturating_add(1);
    }
    let stats = kind.default_stats();
    if !attack_los_clear(
        terrain,
        active.is_ranged,
        stats.high_arc,
        poses[i].pos,
        target_pose.pos,
    ) {
        combat.blocked_ticks = combat.blocked_ticks.saturating_add(1);
        if combat.blocked_ticks >= LOS_AVOID_BLOCKED_TICKS {
            combat.blocked_ticks = 0;
            scratch.avoid_requests.push((identity.sim_id, tid));
        }
        emit_action(actions, dense, combat, Some(new_yaw), None, false);
        return;
    }
    combat.blocked_ticks = 0;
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
            let charge_mult = charge_damage_multiplier(kind, motions[i].charge);
            let final_damage =
                effective_damage(kind, target_kind, active.damage * charge_mult, false);
            dmg.add(target_dense, final_damage);
            let reset_charge = kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY);
            actions.push(CombatAction {
                dense: dense as u32,
                combat: SimCombat {
                    attack_phase: AttackPhase::Recovery,
                    attack_cooldown: interval,
                    ..SimCombat::default()
                },
                yaw: Some(new_yaw),
                state: Some(UnitState::Attacking),
                clear_target: false,
                reset_charge,
            });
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
    let velocity = if stats.high_arc {
        apply_spread_with_speed(velocity, stats.spread, stats.speed_spread, &mut rng)
    } else {
        apply_spread(velocity, stats.spread, &mut rng)
    };
    let shot_pitch = launch_pitch(velocity);
    let kind_proj = projectile_kind_for(kind, &stats);
    scratch.shots[kind.index()] = scratch.shots[kind.index()].saturating_add(1);
    if scratch.shot_seen.len() <= dense {
        scratch.shot_seen.resize(dense + 1, false);
    }
    if !scratch.shot_seen[dense] {
        scratch.shot_seen[dense] = true;
        scratch.unique_shooters_by_kind[kind.index()] =
            scratch.unique_shooters_by_kind[kind.index()].saturating_add(1);
    }
    scratch.total_shots = scratch.total_shots.saturating_add(1);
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

/// Combat 阶段：基础近战/远程攻击状态机与弹丸生成。
pub fn combat_system(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    let mut decide_ms = 0.0f64;
    let mut apply_ms = 0.0f64;
    let terrain = world.resource::<SimTerrain>().0.clone();
    world.resource_scope(|world, mut scratch: Mut<CombatScratch>| {
        world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
            world.resource_scope(|world, mut dmg: Mut<DamageQueue>| {
                world.resource_scope(|world, mut projectiles: Mut<SimProjectiles>| {
                    world.resource_scope(|world, mut arrows: Mut<SimArrowShots>| {
                        world.resource_scope(|world, params: Mut<SimParams>| {
                        world.resource_scope(|world, pool: Mut<SimPool>| {
                            let dense = dense_index.map_len();
                            dmg.begin_tick(dense);
                            scratch.actions.clear();
                            scratch.avoid_requests.clear();
                            scratch.active = 0;
                            scratch.in_range = 0;
                            scratch.melee_in_range = 0;
                            scratch.shots = [0; 9];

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
                                    &SimMotion,
                                ), ()>();
                                if let Ok(iter) = query.contiguous_iter(world) {
                                    let tables: Vec<CombatTable<'_>> = iter.collect();
                                    let total_units: usize = tables.iter().map(|t| t.0.len()).sum();
                                    let parallel = tables.len() == 1
                                        && pool.workers > 1
                                        && total_units >= COMBAT_PARALLEL_MIN_UNITS;
                                    if parallel {
                                        let (identities, poses, healths, combats, orders, motions) =
                                            tables[0];
                                        let len = identities.len();
                                        let chunk_size = len.div_ceil(COMBAT_ACTIVE_SHARDS).max(1);
                                        let shard_count = len.div_ceil(chunk_size);
                                        if scratch.active_shards.len() < shard_count {
                                            scratch
                                                .active_shards
                                                .resize_with(shard_count, Vec::new);
                                        }
                                        if scratch.cooldown_shards.len() < shard_count {
                                            scratch
                                                .cooldown_shards
                                                .resize_with(shard_count, Vec::new);
                                        }
                                        {
                                            let CombatScratch {
                                                active_shards,
                                                cooldown_shards,
                                                ..
                                            } = &mut *scratch;
                                            let active_slices = &mut active_shards[..shard_count];
                                            let cooldown_slices =
                                                &mut cooldown_shards[..shard_count];
                                            for shard in active_slices.iter_mut() {
                                                shard.clear();
                                            }
                                            for shard in cooldown_slices.iter_mut() {
                                                shard.clear();
                                            }
                                            let dense_ref: &SimDenseIndex = &dense_index;
                                            let ranges_ref = ranges;
                                            pool.pool().scope(|scope| {
                                                for (shard_idx, (active_out, cooldown_out)) in
                                                    active_slices
                                                        .iter_mut()
                                                        .zip(cooldown_slices.iter_mut())
                                                        .enumerate()
                                                {
                                                    let start = shard_idx * chunk_size;
                                                    let end = (start + chunk_size).min(len);
                                                    let ids = &identities[start..end];
                                                    let cs = &combats[start..end];
                                                    let os = &orders[start..end];
                                                    scope.spawn(async move {
                                                        for i in 0..ids.len() {
                                                            let dense = start + i;
                                                            let id = ids[i];
                                                            match classify_combat_unit(
                                                                dense,
                                                                id.kind,
                                                                cs[i],
                                                                &os[i],
                                                                poses[dense].pos,
                                                                poses[dense].yaw,
                                                                id.team,
                                                                identities,
                                                                poses,
                                                                healths,
                                                                dense_ref,
                                                                &ranges_ref,
                                                                dt,
                                                            ) {
                                                                CombatFastClass::Skip => {}
                                                                CombatFastClass::Cooldown {
                                                                    combat,
                                                                    yaw,
                                                                } => cooldown_out.push((
                                                                    dense as u32,
                                                                    combat,
                                                                    yaw,
                                                                )),
                                                                CombatFastClass::Active => {
                                                                    active_out.push(dense as u32);
                                                                }
                                                            }
                                                        }
                                                    });
                                                }
                                            });
                                        }
                                        let active_shards =
                                            std::mem::take(&mut scratch.active_shards);
                                        scratch.active =
                                            active_shards.iter().map(|s| s.len() as u32).sum();
                                        for shard in &active_shards {
                                            for &dense_idx in shard {
                                                let i = dense_idx as usize;
                                                decide_combat_unit(
                                                    i,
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
                                                    &mut scratch,
                                                    &ranges,
                                                    &terrain,
                                                    dt,
                                                    tick,
                                                );
                                            }
                                        }
                                        scratch.active_shards = active_shards;
                                        let cooldown_shards =
                                            std::mem::take(&mut scratch.cooldown_shards);
                                        for shard in &cooldown_shards {
                                            for &(dense, combat, yaw) in shard {
                                                scratch.actions.push(CombatAction {
                                                    dense,
                                                    combat,
                                                    yaw,
                                                    state: None,
                                                    clear_target: false,
                                                    reset_charge: false,
                                                });
                                            }
                                        }
                                        scratch.cooldown_shards = cooldown_shards;
                                        if !scratch.actions.is_empty() {
                                            scratch.actions.sort_unstable_by_key(|a| a.dense);
                                        }
                                    } else {
                                        let mut base = 0usize;
                                        for (
                                            identities,
                                            poses,
                                            healths,
                                            combats,
                                            orders,
                                            motions,
                                        ) in tables
                                        {
                                            for i in 0..identities.len() {
                                                let dense = base + i;
                                                match classify_combat_unit(
                                                    dense,
                                                    identities[i].kind,
                                                    combats[i],
                                                    &orders[i],
                                                    poses[i].pos,
                                                    poses[i].yaw,
                                                    identities[i].team,
                                                    identities,
                                                    poses,
                                                    healths,
                                                    &dense_index,
                                                    &ranges,
                                                    dt,
                                                ) {
                                                    CombatFastClass::Skip => {}
                                                    CombatFastClass::Cooldown { combat, yaw } => {
                                                        scratch.actions.push(CombatAction {
                                                            dense: dense as u32,
                                                            combat,
                                                            yaw,
                                                            state: None,
                                                            clear_target: false,
                                                            reset_charge: false,
                                                        });
                                                    }
                                                    CombatFastClass::Active => {
                                                        scratch.active =
                                                            scratch.active.saturating_add(1);
                                                        decide_combat_unit(
                                                            dense,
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
                                                            &mut scratch,
                                                            &ranges,
                                                            &terrain,
                                                            dt,
                                                            tick,
                                                        );
                                                    }
                                                }
                                            }
                                            base += identities.len();
                                        }
                                    }
                                }
                            }
                            decide_ms = t1.elapsed().as_secs_f64() * 1000.0;

                            // 3) 应用动作 + 伤害队列。
                            let t2 = Instant::now();
                            if !scratch.actions.is_empty() {
                                let mut query = world.query_filtered::<(
                                    &mut SimPose,
                                    &mut SimCombat,
                                    &mut SimOrderState,
                                    &mut SimMotion,
                                ), ()>();
                                if let Ok(iter) = query.contiguous_iter_mut(world) {
                                    let mut action_idx = 0usize;
                                    let mut base = 0usize;
                                    for (mut poses, mut combats, mut orders, mut motions) in iter {
                                        let poses = poses.bypass_change_detection();
                                        let combats = combats.bypass_change_detection();
                                        let orders = orders.bypass_change_detection();
                                        let motions = motions.bypass_change_detection();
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
                                            if action.reset_charge {
                                                motions[local].charge = 0.0;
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
        });
    });
    let avoid_requests = std::mem::take(&mut world.resource_mut::<CombatScratch>().avoid_requests);
    if !avoid_requests.is_empty() {
        let tick = world.resource::<SimClock>().tick;
        let mut requests = avoid_requests;
        requests.sort_unstable();
        requests.dedup();
        let targets: Vec<(Entity, UnitId)> = {
            let index = world.resource::<SimIndex>();
            requests
                .into_iter()
                .filter_map(|(unit, target)| index.get(unit).map(|entity| (entity, target)))
                .collect()
        };
        for (entity, target) in targets {
            world.entity_mut(entity).insert(SkirmisherState {
                avoid_target: Some(target),
                avoid_until_tick: tick.saturating_add(LOS_AVOID_TTL_TICKS),
            });
        }
    }
    let (active_count, in_range_count, melee_in_range_count, action_count, shots) = {
        let scratch = world.resource::<CombatScratch>();
        (
            scratch.active,
            scratch.in_range,
            scratch.melee_in_range,
            scratch.actions.len() as u32,
            scratch.shots,
        )
    };
    {
        let mut timings = world.resource_mut::<StageTimings>();
        timings.combat_active = active_count;
        timings.combat_in_range = in_range_count;
        timings.combat_melee_in_range = melee_in_range_count;
        timings.combat_actions = action_count;
        timings.combat_shots = shots;
        timings.combat_ms = started.elapsed().as_secs_f64() * 1000.0;
        timings.combat_decide_ms = decide_ms;
        timings.combat_apply_ms = apply_ms;
    }
}

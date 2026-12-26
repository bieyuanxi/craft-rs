//! 箭矢聚合调度模型：普通箭/高抛箭在开火时确定性计算弹道与命中 tick，
//! 进入按命中 tick 分桶的延迟伤害队列，不再每 tick 逐支推进与网格碰撞。
//!
//! 该模型把普通箭矢从 `SimProjectiles` 热路径拆出，保留：
//! - 开火 tick 的确定性散布/弹道解算；
//! - 按命中 tick 分桶的确定性结算顺序（桶内保持发射顺序）；
//! - 目标死亡后的邻近落点判定（复用 Separation 网格，仍受 pending damage 语义约束）；
//! - 视觉层只消费 `fired_fx` 事件流，由 GPU 展开箭矢表现，不参与权威状态。

use std::collections::BTreeMap;

use bevy_ecs::prelude::*;
use craft_core::{TeamId, UnitId, Vec3};
use craft_sim_kernel::{ProjectileKind, UnitKind};

/// 计划在指定 tick 结算的普通箭矢命中。
#[derive(Clone, Copy, Debug)]
pub struct ScheduledArrow {
    pub kind: ProjectileKind,
    pub owner: UnitId,
    pub attacker: UnitKind,
    pub team: TeamId,
    pub target: UnitId,
    /// 已在开火时按高抛箭速度因子折算后的原始伤害；命中时再乘目标兵种减伤。
    pub raw_damage: f32,
    /// 开火时算出的预期落点（目标瞄准点附近的弹道位置）。
    pub impact_pos: Vec3,
}

/// 开火时生成的表现层箭矢描述（不进入状态哈希；由 GPU 按解析弹道展开）。
#[derive(Clone, Copy, Debug)]
pub struct ArrowShotFx {
    pub kind: ProjectileKind,
    pub team: TeamId,
    pub owner: UnitId,
    pub attacker: UnitKind,
    pub origin: Vec3,
    pub velocity: Vec3,
    /// 向下加速度（m/s²，正值；对应 y 轴负方向）。
    pub gravity: f32,
    pub launch_pitch: f32,
    /// 精确飞行时间（秒）；表现层在此时间点到达 `impact_pos`。
    pub flight_time: f32,
    /// 计划命中 tick 偏移（ceil(flight_time/dt)，至少 1）。
    pub flight_ticks: u32,
}

/// 开火时传给 `SimArrowShots::schedule_arrow` 的参数。
#[derive(Clone, Copy, Debug)]
pub struct ArrowLaunch {
    pub kind: ProjectileKind,
    pub owner: UnitId,
    pub attacker: UnitKind,
    pub team: TeamId,
    pub target: UnitId,
    pub origin: Vec3,
    pub aim: Vec3,
    pub velocity: Vec3,
    pub gravity: f32,
    pub damage: f32,
    pub launch_pitch: f32,
}

/// 普通箭矢延迟命中队列 + 本 tick 表现层开火事件。
#[derive(Resource, Default)]
pub struct SimArrowShots {
    /// 按命中 tick 分桶（BTreeMap 保证遍历/哈希顺序确定），桶内保持发射顺序。
    pub pending: BTreeMap<u64, Vec<ScheduledArrow>>,
    /// 本 tick 新开火的表现层描述；由 `tick_begin` 清空，不参与权威哈希。
    pub fired_fx: Vec<ArrowShotFx>,
    /// 诊断计数（不参与哈希）。
    pub total_fired: u64,
    pub total_impacted: u64,
    pub total_missed: u64,
}

impl SimArrowShots {
    pub fn pending_count(&self) -> usize {
        self.pending.values().map(Vec::len).sum()
    }

    /// 调度一支普通箭/高抛箭；返回是否成功进入延迟队列。
    #[allow(clippy::too_many_arguments)]
    pub fn schedule_arrow(
        &mut self,
        launch: ArrowLaunch,
        tick: u64,
        dt: f32,
        max_projectile_time: f32,
    ) -> bool {
        if !matches!(
            launch.kind,
            ProjectileKind::Arrow | ProjectileKind::LongArrow
        ) {
            return false;
        }
        if !launch.origin.is_finite()
            || !launch.aim.is_finite()
            || !launch.velocity.is_finite()
            || !launch.damage.is_finite()
            || !dt.is_finite()
            || dt <= 0.0
        {
            return false;
        }
        let gravity = if launch.gravity.is_finite() {
            launch.gravity.max(0.0)
        } else {
            0.0
        };
        let dx = launch.aim.x - launch.origin.x;
        let dz = launch.aim.z - launch.origin.z;
        let horizontal_dist = (dx * dx + dz * dz).sqrt();
        let horizontal_speed =
            (launch.velocity.x * launch.velocity.x + launch.velocity.z * launch.velocity.z).sqrt();
        let flight_time = if horizontal_dist > 1e-4 && horizontal_speed > 1e-5 {
            horizontal_dist / horizontal_speed
        } else {
            dt
        };
        if !flight_time.is_finite() || flight_time <= 0.0 {
            return false;
        }
        let max_ticks = ((max_projectile_time.max(dt) / dt).ceil() as u64).max(1);
        let flight_ticks = ((flight_time / dt).ceil() as u64).max(1);
        if flight_ticks > max_ticks {
            return false;
        }
        let gvec = Vec3::new(0.0, -gravity, 0.0);
        let impact_pos = launch.origin
            + launch.velocity * flight_time
            + gvec * (0.5 * flight_time * flight_time);
        let impact_speed = (launch.velocity + gvec * flight_time).length();
        let raw_damage = if launch.kind == ProjectileKind::LongArrow {
            launch.damage * long_arrow_speed_factor(launch.attacker, impact_speed)
        } else {
            launch.damage
        };
        let impact_tick = tick.saturating_add(flight_ticks);
        self.pending
            .entry(impact_tick)
            .or_default()
            .push(ScheduledArrow {
                kind: launch.kind,
                owner: launch.owner,
                attacker: launch.attacker,
                team: launch.team,
                target: launch.target,
                raw_damage,
                impact_pos,
            });
        self.fired_fx.push(ArrowShotFx {
            kind: launch.kind,
            team: launch.team,
            owner: launch.owner,
            attacker: launch.attacker,
            origin: launch.origin,
            velocity: launch.velocity,
            gravity,
            launch_pitch: launch.launch_pitch,
            flight_time,
            flight_ticks: flight_ticks.min(u32::MAX as u64) as u32,
        });
        self.total_fired = self.total_fired.saturating_add(1);
        true
    }
}

const LONG_ARROW_SPEED_FACTOR_MIN: f32 = 0.70;
const LONG_ARROW_SPEED_FACTOR_MAX: f32 = 1.25;

pub(crate) fn long_arrow_speed_factor(attacker: UnitKind, impact_speed: f32) -> f32 {
    if !impact_speed.is_finite() || impact_speed <= 0.0 {
        return LONG_ARROW_SPEED_FACTOR_MIN;
    }
    let v_ref = attacker.default_stats().projectile_speed;
    if !v_ref.is_finite() || v_ref <= 0.0 {
        return 1.0;
    }
    (impact_speed / v_ref).clamp(LONG_ARROW_SPEED_FACTOR_MIN, LONG_ARROW_SPEED_FACTOR_MAX)
}

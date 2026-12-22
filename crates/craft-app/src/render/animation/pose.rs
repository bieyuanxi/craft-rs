//! 单位渲染姿态计算：插值、步态、攻击包络与冲锋姿态。

use bevy::prelude::*;
use craft_sim::{AttackEnvelope, UnitActionDef, UnitKind, UnitState, WeaponMode};

use crate::presentation::UnitSnapshot;

/// 最短路径角度插值（处理 -π/π 跨界）。
pub(crate) fn lerp_yaw(a: f32, b: f32, t: f32) -> f32 {
    let mut delta = b - a;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta < -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    a + delta * t
}

/// 一次攻击动作的进度与包络（弓手按完整攻击间隔播放“拉弓→放箭”循环）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AttackAnim {
    /// 0..=1 的动作进度。
    pub(crate) progress: f32,
    /// 0..=1 的躯干动作强度。
    pub(crate) envelope: f32,
}

/// 当前武器动作参数（双武器单位按 weapon_mode 选择短剑动作）。
fn active_action(kind: UnitKind, weapon_mode: WeaponMode) -> UnitActionDef {
    kind.active_weapon(weapon_mode).action
}

/// 各兵种攻击动作周期（秒）：弓手与真实攻击间隔对齐，放箭时刻正好在周期回绕处。
fn attack_duration(kind: UnitKind, weapon_mode: WeaponMode) -> f32 {
    let action = active_action(kind, weapon_mode);
    if let Some(duration) = action.fixed_attack_duration {
        return duration;
    }
    let interval = kind.active_weapon(weapon_mode).interval;
    if interval.is_finite() && interval > 0.0 {
        interval
    } else {
        2.2
    }
}

/// 攻击动作：不在攻击动作时间内返回 None。
pub(crate) fn attack_anim(
    kind: UnitKind,
    weapon_mode: WeaponMode,
    attack_elapsed: f32,
) -> Option<AttackAnim> {
    let duration = attack_duration(kind, weapon_mode);
    if !attack_elapsed.is_finite() || attack_elapsed < 0.0 || attack_elapsed >= duration {
        return None;
    }
    let progress = (attack_elapsed / duration).clamp(0.0, 1.0);
    let envelope = if active_action(kind, weapon_mode).envelope == AttackEnvelope::Decay {
        (1.0 - progress).powi(2)
    } else {
        (std::f32::consts::PI * progress).sin()
    };
    Some(AttackAnim {
        progress,
        envelope,
    })
}

/// 由已求得的攻击动作包络计算躯干前冲/前倾，避免同一单位重复求值。
pub(crate) fn attack_body_pose_from_anim(
    kind: UnitKind,
    weapon_mode: WeaponMode,
    anim: Option<AttackAnim>,
) -> (f32, f32) {
    let Some(anim) = anim else {
        return (0.0, 0.0);
    };
    let env = anim.envelope;
    let action = active_action(kind, weapon_mode);
    (action.body_lunge * env, action.body_lean * env)
}

/// 单位本 tick 的共享姿态结果：GPU 实例化与 CPU 回退都由此读取，
/// 保证插值、步态起伏、攻击前冲/前倾与冲锋加成只有一份实现。
#[derive(Clone, Copy, Debug)]
pub(crate) struct UnitPose {
    pub pos: Vec3,
    pub yaw: f32,
    pub charge: f32,
    pub walk_swing: f32,
    pub bob: f32,
    pub lunge: f32,
    pub lean: f32,
    pub attack: Option<AttackAnim>,
    pub spin_progress: f32,
}

/// 根据当前快照与上一 tick 快照计算单位渲染姿态。
pub(crate) fn compute_unit_pose(
    s: &UnitSnapshot,
    prev: Option<&UnitSnapshot>,
    alpha: f32,
    elapsed: f32,
) -> UnitPose {
    let (pos, mut yaw) = match prev {
        Some(p) => (p.pos.lerp(s.pos, alpha), lerp_yaw(p.yaw, s.yaw, alpha)),
        None => (s.pos, s.yaw),
    };
    let spin_progress = if s.spin_progress.is_finite() {
        s.spin_progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // 旋转大剑：角色整体随技能进度绕竖轴旋转两周（首尾均回到原朝向，衔接无跳变）。
    if spin_progress > 0.0 {
        yaw += spin_progress * std::f32::consts::TAU * 2.0;
    }
    // 溃逃单位同样在持续移动，应继续播放行走/奔跑摆动动画；旋转大剑期间原地不动。
    let moving = spin_progress <= 0.0 && matches!(s.state, UnitState::Moving | UnitState::Routing);
    // 骑兵/长矛兵移动时按冲锋值额外前倾/前冲，形成“提速冲锋”的视觉姿态。
    let charge = if s.kind.def().can_charge && moving {
        s.charge.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // 冲锋时步频加快、起伏加大，表现战马加速奔跑；静止单位无需计算三角摆动。
    let (walk_sin, walk_swing, bob) = if moving {
        let phase = elapsed * (9.0 + 2.5 * charge) + s.id.0 as f32 * 0.37;
        let sin = phase.sin();
        (sin, sin, sin * (0.06 + 0.05 * charge))
    } else {
        (0.0, 0.0, 0.0)
    };
    // 旋转大剑期间由技能姿态接管武器与双臂，屏蔽普通攻击包络。
    let attack = if spin_progress > 0.0 {
        None
    } else {
        attack_anim(s.kind, s.weapon_mode, s.attack_elapsed)
    };
    let (mut lunge, mut lean) = attack_body_pose_from_anim(s.kind, s.weapon_mode, attack);
    if spin_progress > 0.0 {
        lean += 0.06 * (spin_progress * std::f32::consts::TAU * 2.0).sin().abs();
    }
    if charge > 0.0 {
        lunge += 0.14 * charge;
        lean += 0.18 * charge + walk_sin * 0.035 * charge;
    }
    UnitPose {
        pos,
        yaw,
        charge,
        walk_swing,
        bob,
        lunge,
        lean,
        attack,
        spin_progress,
    }
}


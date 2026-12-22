//! 阵亡倒地动画姿态计算。

use bevy::prelude::*;

use crate::game::{DEATH_FX_LIFE, DeathFx};
use crate::render::models::unit_visual_def;

/// 死亡动画分段（秒）：
/// 受击后仰 `0..DEATH_HIT_TIME` → 失力倒地 `DEATH_FALL_START..0.60` →
/// 落地回弹 `0.60..0.82` → 沉入地面 `DEATH_SINK_START..life`。
const DEATH_HIT_TIME: f32 = 0.16;
const DEATH_FALL_START: f32 = 0.12;
const DEATH_FALL_TIME: f32 = 0.48;
const DEATH_SETTLE_TIME: f32 = 0.22;
const DEATH_SINK_START: f32 = 0.82;

/// 死亡动画的共享姿态：GPU 实例化与 CPU 回退都从同一结果计算根节点平移/旋转/缩放。
#[derive(Clone, Copy, Debug)]
pub(crate) struct DeathPose {
    /// 局部原点（脚底）的世界位置；已包含绕倒地枢轴的补偿、受击弹起与沉入位移。
    pub(crate) base: Vec3,
    /// 世界旋转：单位朝向 × 倒地旋转（含倒地时的轻微扭转）。
    pub(crate) rotation: Quat,
    /// 沉入阶段轻微收缩，配合下沉让尸体彻底没入地面。
    pub(crate) scale: f32,
}

fn death_hash01(x: u32, index: u32) -> f32 {
    let mut h = x ^ index.wrapping_mul(0x9E37_79B9);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^= h >> 16;
    (h & 0x00FF_FFFF) as f32 / 16_777_215.0
}

/// 计算单个阵亡单位的尸体姿态（纯表现层）：
/// 1. 受击瞬间轻微向倒地反方向仰起并小跳；
/// 2. 随后失力向一侧/后方加速倒下，倒地时伴随轻微水平扭转；
/// 3. 触地后小幅回弹一次再稳定躺平；
/// 4. 最后阶段下沉并略收缩，彻底沉入地面后由调用方移除。
///
/// 倒地方向由确定性种子决定（多数向后倒，其余向侧方/前方），同一对局回放画面一致。
pub(crate) fn death_pose(fx: &DeathFx) -> DeathPose {
    let life = if fx.life.is_finite() && fx.life > 0.0 {
        fx.life
    } else {
        DEATH_FX_LIFE
    };
    let age = if fx.age.is_finite() {
        fx.age.clamp(0.0, life)
    } else {
        0.0
    };
    let yaw = if fx.yaw.is_finite() { fx.yaw } else { 0.0 };

    let hit_t = (age / DEATH_HIT_TIME).clamp(0.0, 1.0);
    let hit_lean = if age < DEATH_HIT_TIME {
        (std::f32::consts::PI * hit_t).sin() * -0.16
    } else {
        0.0
    };
    let hit_hop = if age < DEATH_HIT_TIME {
        (std::f32::consts::PI * hit_t).sin() * 0.06
    } else {
        0.0
    };

    // 多数单位被正面命中后向后倒（相对朝向 π），少数向侧/前方倒，增加混战层次。
    let fall_dir_local = match fx.seed % 10 {
        0..=5 => std::f32::consts::PI,
        6 | 7 => std::f32::consts::FRAC_PI_2,
        8 => -std::f32::consts::FRAC_PI_2,
        _ => 0.0,
    } + (death_hash01(fx.seed, 11) - 0.5) * 0.6;
    let target_angle = 1.40 + death_hash01(fx.seed, 37) * 0.14;
    let twist = (death_hash01(fx.seed, 23) - 0.5) * 0.35;

    let fall_t = ((age - DEATH_FALL_START) / DEATH_FALL_TIME).clamp(0.0, 1.0);
    // 加速下落（t^1.85）比匀速更接近失力倒地的重力感。
    let fall_curve = fall_t.powf(1.85);
    let settle_start = DEATH_FALL_START + DEATH_FALL_TIME;
    let settle_t = ((age - settle_start) / DEATH_SETTLE_TIME).clamp(0.0, 1.0);
    let bounce_wave = if settle_t > 0.0 && settle_t < 1.0 {
        (std::f32::consts::PI * settle_t).sin() * (1.0 - settle_t)
    } else {
        0.0
    };
    let angle = hit_lean + fall_curve * target_angle - bounce_wave * 0.13;
    let hop = hit_hop + bounce_wave * 0.035;

    let sink_span = (life - DEATH_SINK_START).max(0.05);
    let sink_t = ((age - DEATH_SINK_START) / sink_span).clamp(0.0, 1.0);
    let sink_ease = sink_t * sink_t * (3.0 - 2.0 * sink_t);
    let visual = unit_visual_def(fx.kind);
    let model_height = visual.lod2_size.y.max(1.0);
    let sink_depth = (0.45 + model_height * 0.35) * sink_ease;
    let scale = 1.0 - 0.08 * sink_ease;

    // 绕脚踝上方的枢轴倒地：枢轴高度按模型厚度估算，使躺平后身体贴近地面。
    let pivot = Vec3::new(
        0.0,
        (visual.lod2_size.z * 0.45).clamp(0.16, 0.42),
        0.0,
    );
    let dir_local = Vec3::new(fall_dir_local.sin(), 0.0, fall_dir_local.cos());
    let axis_local = Vec3::Y.cross(dir_local).normalize_or_zero();
    let fall_rot = Quat::from_rotation_y(twist * fall_curve)
        * Quat::from_axis_angle(axis_local, angle);
    let yaw_q = Quat::from_rotation_y(yaw);
    let rotation = yaw_q * fall_rot;
    let base = fx.pos
        + yaw_q * (pivot - fall_rot * pivot)
        + Vec3::new(0.0, hop - sink_depth, 0.0);
    DeathPose {
        base,
        rotation,
        scale,
    }
}


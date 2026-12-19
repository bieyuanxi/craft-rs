//! 弹道解算与散布。
//!
//! 约定：`UnitStats::spread` 为散布半角（弧度，>= 0），对弹丸水平瞄准方向
//! 施加均匀分布于 `[-spread, +spread]` 的偏航扰动；使用模拟内部确定性 RNG。

use craft_core::{Rng, Vec3};

/// 求解从 `origin` 命中 `target` 的低伸弹道初速度向量。
///
/// 给定水平距离 d、高差 dy、初速 v、重力 g：
/// - g == 0：直线瞄准 `atan2(dy, d)`；
/// - g > 0：解 `dy = d*tanθ - g*d²/(2*v²*cos²θ)`，取较小仰角（低伸弹道）；
/// - 无解（目标超出最大射程）：取 45°。
pub(crate) fn solve_launch_velocity(origin: Vec3, target: Vec3, speed: f32, gravity: f32) -> Vec3 {
    solve_launch_velocity_arc(origin, target, speed, gravity, false)
}

/// 弹道求解（可选高抛）：`high_arc = true` 时取二次方程较大仰角根，
/// 形成高抛物线吊射（用于抛射弓手，可越过前线/障碍覆盖更远目标）。
pub(crate) fn solve_launch_velocity_arc(
    origin: Vec3,
    target: Vec3,
    speed: f32,
    gravity: f32,
    high_arc: bool,
) -> Vec3 {
    if !speed.is_finite() || speed <= 0.0 || !origin.is_finite() || !target.is_finite() {
        return Vec3::ZERO;
    }
    let dx = target.x - origin.x;
    let dz = target.z - origin.z;
    let d = (dx * dx + dz * dz).sqrt();
    let dy = target.y - origin.y;
    if !d.is_finite() || !dy.is_finite() {
        return Vec3::ZERO;
    }
    if d <= 1e-4 {
        // 垂直或重合：直接竖直向上/向下。
        let vy = if dy >= 0.0 { speed } else { -speed };
        return Vec3::new(0.0, vy, 0.0);
    }
    let hdir = Vec3::new(dx / d, 0.0, dz / d);
    let g = if gravity.is_finite() && gravity > 0.0 {
        gravity
    } else {
        0.0
    };
    let theta = if g <= 1e-6 {
        dy.atan2(d)
    } else {
        let v2 = speed * speed;
        let a = g * d * d / (2.0 * v2);
        let c = dy + a;
        let disc = d * d - 4.0 * a * c;
        if disc >= 0.0 {
            let root = disc.sqrt();
            let numer = if high_arc { d + root } else { d - root };
            let t = numer / (2.0 * a);
            t.atan()
        } else {
            std::f32::consts::FRAC_PI_4
        }
    };
    let vh = speed * theta.cos();
    let vv = speed * theta.sin();
    Vec3::new(hdir.x * vh, vv, hdir.z * vh)
}

/// 速度向量的发射俯仰角（弧度，向上为正；零向量/非有限值返回 0）。
pub(crate) fn launch_pitch(velocity: Vec3) -> f32 {
    if !velocity.is_finite() {
        return 0.0;
    }
    let horizontal = (velocity.x * velocity.x + velocity.z * velocity.z).sqrt();
    if horizontal <= 1e-6 && velocity.y.abs() <= 1e-6 {
        return 0.0;
    }
    velocity.y.atan2(horizontal)
}

/// 对初速度叠加散布扰动（半角 `spread`，仅对水平瞄准方向做一次均匀偏航采样）。
pub(crate) fn apply_spread(vel: Vec3, spread: f32, rng: &mut Rng) -> Vec3 {
    if !vel.is_finite() || vel.length_squared() <= 1e-12 {
        return vel;
    }
    if !spread.is_finite() || spread <= 0.0 {
        return vel;
    }
    let yaw_offset = (rng.next_f32() * 2.0 - 1.0) * spread;
    let (s, c) = yaw_offset.sin_cos();
    let vx = vel.x * c - vel.z * s;
    let vz = vel.x * s + vel.z * c;
    Vec3::new(vx, vel.y, vz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_target_low_arc_has_small_elevation() {
        let origin = Vec3::new(0.0, 1.2, 0.0);
        let target = Vec3::new(20.0, 1.2, 0.0);
        let v = solve_launch_velocity(origin, target, 22.0, 9.8);
        assert!(v.x > 0.0);
        assert!(v.y > 0.0 && v.y < 5.0, "vy={}", v.y);
        assert!((v.length() - 22.0).abs() < 1e-3);
        // 低伸弹道应命中目标（解析抛物线验证）。
        let d = 20.0;
        let vh = v.x;
        let t = d / vh;
        let y = origin.y + v.y * t - 0.5 * 9.8 * t * t;
        assert!((y - target.y).abs() < 0.05, "y={y}");
    }

    #[test]
    fn high_target_and_unreachable_fallbacks() {
        let origin = Vec3::new(0.0, 0.0, 0.0);
        let target = Vec3::new(10.0, 5.0, 0.0);
        let v = solve_launch_velocity(origin, target, 20.0, 9.8);
        let t = 10.0 / v.x;
        let y = v.y * t - 0.5 * 9.8 * t * t;
        assert!((y - 5.0).abs() < 0.1, "y={y}");

        // 目标超出最大射程：无解时 fallback 45°。
        let far = Vec3::new(0.0, 0.0, 1000.0);
        let v = solve_launch_velocity(origin, far, 10.0, 9.8);
        assert!((v.y - v.z).abs() < 1e-2, "45 deg fallback: {v:?}");
    }

    #[test]
    fn high_arc_uses_upper_root_and_lands_on_target() {
        let origin = Vec3::new(0.0, 1.2, 0.0);
        let target = Vec3::new(0.0, 1.2, 25.0);
        let low = solve_launch_velocity(origin, target, 22.0, 9.8);
        let high = solve_launch_velocity_arc(origin, target, 22.0, 9.8, true);
        assert!(high.y > low.y * 2.0 && high.y > 12.0, "high={high:?}, low={low:?}");
        assert!((high.length() - 22.0).abs() < 1e-3);
        let vh = high.z;
        let t = 25.0 / vh;
        let y = origin.y + high.y * t - 0.5 * 9.8 * t * t;
        assert!((y - target.y).abs() < 0.1, "high arc should land on target: y={y}, t={t}");
        // 抛物线最高点显著高于目标（高抛吊射）。
        let apex = origin.y + high.y * high.y / (2.0 * 9.8);
        assert!(apex > 15.0, "apex={apex}");
    }

    #[test]
    fn spread_zero_keeps_velocity_and_seed_is_deterministic() {
        let v = Vec3::new(10.0, 3.0, 0.0);
        let mut rng = Rng::from_seed(7);
        assert_eq!(apply_spread(v, 0.0, &mut rng), v);
        let mut a = Rng::from_seed(7);
        let mut b = Rng::from_seed(7);
        let sa = apply_spread(v, 0.03, &mut a);
        let sb = apply_spread(v, 0.03, &mut b);
        assert_eq!(sa, sb);
        assert!((sa.length() - v.length()).abs() < 1e-4);
        assert_eq!(sa.y, v.y);
        assert!(sa.z.abs() > 0.0);
    }

    #[test]
    fn zero_gravity_is_straight_aim() {
        let origin = Vec3::new(0.0, 0.0, 0.0);
        let target = Vec3::new(3.0, 4.0, 0.0);
        let v = solve_launch_velocity(origin, target, 10.0, 0.0);
        assert!((v.x - 6.0).abs() < 1e-3);
        assert!((v.y - 8.0).abs() < 1e-3);
    }
}

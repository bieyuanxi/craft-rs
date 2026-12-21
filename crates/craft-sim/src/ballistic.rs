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

/// 高抛弓兵分段弹道求解：中远距固定 45° 按目标距离解算初速，近距固定 `min_speed`
/// 并退化为低弧；若 45° 所需初速超过 `max_speed` 或上坡导致 45° 无解，则退回
/// 固定 `max_speed` 的高弧根；仍不可达时返回 `None`（本 tick 不开火）。
///
/// 设水平距离 `d`、高差 `dy`、齐射角 `θ0 = 45°`：
/// - 45° 所需初速 `v45 = sqrt(g * d^2 / (d - dy))`，要求 `d > dy` 且 `v_min <= v45 <= v_max`；
/// - `v45 < v_min`（近距/下坡）时固定 `v = v_min`，解 `A u^2 - d u + (dy + A) = 0`
///   并取较小根 `u = tanθ <= 1`（低弧兜底）。
///
/// 两支路在 `v45 = v_min` 处角度、速度连续，`d → 0` 时仰角平滑趋近 0°。
pub(crate) fn solve_high_arc_velocity(
    origin: Vec3,
    target: Vec3,
    min_speed: f32,
    max_speed: f32,
    gravity: f32,
) -> Option<Vec3> {
    if !origin.is_finite() || !target.is_finite() {
        return None;
    }
    if !min_speed.is_finite() || !max_speed.is_finite() {
        return None;
    }
    let v_min = min_speed.max(0.0);
    let v_max = max_speed.max(0.0);
    if v_min <= 0.0 || v_max < v_min {
        return None;
    }
    let dx = target.x - origin.x;
    let dz = target.z - origin.z;
    let d = (dx * dx + dz * dz).sqrt();
    let dy = target.y - origin.y;
    if !d.is_finite() || !dy.is_finite() {
        return None;
    }
    if d <= 1e-4 {
        // 同轴目标：保持旧高抛语义，向上/向下发射（速度取上限以覆盖高差）。
        let vy = if dy >= 0.0 { v_max } else { -v_max };
        return Some(Vec3::new(0.0, vy, 0.0));
    }
    let hdir = Vec3::new(dx / d, 0.0, dz / d);
    let g = if gravity.is_finite() && gravity > 0.0 {
        gravity
    } else {
        0.0
    };
    if g <= 1e-6 {
        return Some(launch_velocity_at(dy.atan2(d), v_min, hdir));
    }
    // 1) 中远距：固定 45°，按距离与高差解算初速。
    if d > dy + 1e-4 {
        let v45 = (g * d * d / (d - dy)).sqrt();
        if v45.is_finite() && v45 >= v_min && v45 <= v_max {
            return Some(launch_velocity_at(
                std::f32::consts::FRAC_PI_4,
                v45,
                hdir,
            ));
        }
    }
    // 2) 近距或所需初速低于下限：固定 v_min，取低弧根（角 ≤ 45°）。
    if let Some(vel) = low_arc_at_speed(v_min, d, dy, g, hdir) {
        return Some(vel);
    }
    // 3) 45° 超上限或上坡无解：退回固定 v_max 的高弧根，仍不可达则不开火。
    let a = g * d * d / (2.0 * v_max * v_max);
    let c = dy + a;
    let disc = d * d - 4.0 * a * c;
    if disc >= 0.0 {
        let t = (d + disc.sqrt()) / (2.0 * a);
        return Some(launch_velocity_at(t.atan(), v_max, hdir));
    }
    None
}

fn launch_velocity_at(theta: f32, speed: f32, hdir: Vec3) -> Vec3 {
    let vh = speed * theta.cos();
    let vv = speed * theta.sin();
    Vec3::new(hdir.x * vh, vv, hdir.z * vh)
}

/// 固定初速低弧根：解 `A u^2 - d u + (dy + A) = 0`，仅接受 `u <= tan 45°` 的低弧解。
fn low_arc_at_speed(speed: f32, d: f32, dy: f32, gravity: f32, hdir: Vec3) -> Option<Vec3> {
    if speed <= 0.0 || gravity <= 0.0 {
        return None;
    }
    let a = gravity * d * d / (2.0 * speed * speed);
    let c = dy + a;
    let disc = d * d - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let u = (d - disc.sqrt()) / (2.0 * a);
    if !u.is_finite() || u > 1.0 + 1e-4 {
        return None;
    }
    Some(launch_velocity_at(u.atan(), speed, hdir))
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

/// 对初速度叠加水平偏航散布（半角 `spread`，不改变仰角与速度大小）。
pub(crate) fn apply_spread(vel: Vec3, spread: f32, rng: &mut Rng) -> Vec3 {
    apply_spread_with_speed(vel, spread, 0.0, rng)
}

/// 对初速度叠加箭雨散布：水平偏航（半角 `spread`）与速度相对散布（半幅 `speed_spread`）。
/// 速度缩放保持仰角不变，45° 下射程 `d ∝ v²` 形成纵向落点覆盖；随机数消耗顺序固定为
/// 先偏航后速度，保证每单位 `u.rng` 确定性可复现。
pub(crate) fn apply_spread_with_speed(
    vel: Vec3,
    spread: f32,
    speed_spread: f32,
    rng: &mut Rng,
) -> Vec3 {
    if !vel.is_finite() || vel.length_squared() <= 1e-12 {
        return vel;
    }
    let mut out = vel;
    if spread.is_finite() && spread > 0.0 {
        let yaw_offset = (rng.next_f32() * 2.0 - 1.0) * spread;
        let (s, c) = yaw_offset.sin_cos();
        let vx = out.x * c - out.z * s;
        let vz = out.x * s + out.z * c;
        out = Vec3::new(vx, out.y, vz);
    }
    if speed_spread.is_finite() && speed_spread > 0.0 {
        let factor = 1.0 + (rng.next_f32() * 2.0 - 1.0) * speed_spread.clamp(0.0, 1.0);
        out *= factor;
    }
    out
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

    fn landing_error(origin: Vec3, target: Vec3, v: Vec3, g: f32) -> f32 {
        let dx = target.x - origin.x;
        let dz = target.z - origin.z;
        let d = (dx * dx + dz * dz).sqrt();
        let vh = (v.x * v.x + v.z * v.z).sqrt();
        assert!(vh > 1e-4, "水平速度应非零: {v:?}");
        let t = d / vh;
        let y = origin.y + v.y * t - 0.5 * g * t * t;
        (y - target.y).abs()
    }

    #[test]
    fn high_arc_piecewise_45deg_min_speed_and_continuity() {
        let g = 9.8;
        let origin = Vec3::new(0.0, 1.2, 0.0);
        let target_at = |d: f32| Vec3::new(0.0, 1.2, d);

        // 中远距（≥ v_min²/g ≈ 33.06m）：固定 45° 齐射，初速随距离增大且不超过 v_max。
        let far = target_at(55.0);
        let v_far = solve_high_arc_velocity(origin, far, 18.0, 28.0, g).expect("55m 应可解");
        let speed_far = v_far.length();
        let pitch_far = v_far.y.atan2(v_far.z);
        assert!((pitch_far - std::f32::consts::FRAC_PI_4).abs() < 1e-4);
        assert!((speed_far - (g * 55.0_f32).sqrt()).abs() < 1e-3);
        assert!(speed_far <= 28.0 + 1e-4);
        assert!(landing_error(origin, far, v_far, g) < 0.05);

        // 近距：固定 v_min=18，退化为低弧且角度 ≤ 45°。
        let near = target_at(10.0);
        let v_near = solve_high_arc_velocity(origin, near, 18.0, 28.0, g).expect("近距应可解");
        assert!((v_near.length() - 18.0).abs() < 1e-4);
        let pitch_near = v_near.y.atan2(v_near.z);
        assert!(pitch_near > 0.0 && pitch_near < std::f32::consts::FRAC_PI_4);
        assert!(landing_error(origin, near, v_near, g) < 0.05);

        // 边界 d0 = v_min²/g 两侧角度与初速连续（最大射程边界附近角度随 √(d0-d) 收敛，
        // 取极小邻域验证连续性）。
        let d0 = 18.0 * 18.0 / g;
        let below = solve_high_arc_velocity(origin, target_at(d0 - 0.001), 18.0, 28.0, g).unwrap();
        let above = solve_high_arc_velocity(origin, target_at(d0 + 0.001), 18.0, 28.0, g).unwrap();
        let pb = below.y.atan2(below.z);
        let pa = above.y.atan2(above.z);
        assert!(
            (pb - pa).abs() < 0.01,
            "分段边界角度应连续: below={pb}, above={pa}"
        );
        assert!(
            (below.length() - above.length()).abs() < 0.05,
            "分段边界速度应连续: {} vs {}",
            below.length(),
            above.length()
        );
    }

    #[test]
    fn high_arc_uphill_falls_back_to_vmax_and_rejects_unreachable() {
        let g = 9.8;
        let origin = Vec3::new(0.0, 0.0, 0.0);
        // 30m 水平、+20m 上坡：45° 所需初速超过 v_max=28，退回固定 v_max 高弧。
        let uphill = Vec3::new(0.0, 20.0, 30.0);
        let v = solve_high_arc_velocity(origin, uphill, 18.0, 28.0, g)
            .expect("上坡在 v_max 抛射包络内应可解");
        assert!((v.length() - 28.0).abs() < 1e-3);
        let pitch = v.y.atan2(v.z);
        assert!(
            pitch > std::f32::consts::FRAC_PI_4,
            "回退高弧应高于 45°: {pitch}"
        );
        assert!(landing_error(origin, uphill, v, g) < 0.1);

        // 超出 v_max 最大抛射高度（~40m）：返回 None，由战斗层跳过开火。
        let unreachable = Vec3::new(0.0, 50.0, 10.0);
        assert!(solve_high_arc_velocity(origin, unreachable, 18.0, 28.0, g).is_none());
    }

    #[test]
    fn high_arc_speed_spread_varies_range_but_preserves_angle() {
        let g = 9.8;
        let origin = Vec3::new(0.0, 1.2, 0.0);
        let target = Vec3::new(0.0, 1.2, 50.0);
        let base = solve_high_arc_velocity(origin, target, 18.0, 28.0, g).unwrap();
        let base_pitch = base.y.atan2(base.z);
        let base_h = (base.x * base.x + base.z * base.z).sqrt();
        let mut rng = Rng::from_seed(0x5EED);
        let mut rng2 = Rng::from_seed(0x5EED);
        let mut seen_low = false;
        let mut seen_high = false;
        for _ in 0..64 {
            let v = apply_spread_with_speed(base, 0.055, 0.06, &mut rng);
            // 同种子序列可复现。
            let v2 = apply_spread_with_speed(base, 0.055, 0.06, &mut rng2);
            assert_eq!(v, v2);
            // 速度缩放不改变发射仰角；偏航散布改变水平方向但保持水平速率比例。
            let pitch = v.y.atan2((v.x * v.x + v.z * v.z).sqrt());
            assert!((pitch - base_pitch).abs() < 1e-4, "pitch={pitch}");
            let h = (v.x * v.x + v.z * v.z).sqrt();
            let ratio = h / base_h;
            assert!(
                (0.94 - 1e-3..=1.06 + 1e-3).contains(&ratio),
                "速度散布比例超界: {ratio}"
            );
            if ratio < 0.98 {
                seen_low = true;
            }
            if ratio > 1.02 {
                seen_high = true;
            }
        }
        assert!(seen_low && seen_high, "速度散布应同时产生近/远落点");
    }
}

use super::*;
use crate::tuning::*;

/// 目标是否仍处于避让有效期内。
pub(crate) fn avoid_active(avoid: &[(UnitId, u64)], target: UnitId, tick_index: u64) -> bool {
    avoid
        .iter()
        .any(|&(id, expires)| id == target && expires > tick_index)
}

/// 目标是否因不可达/卡死被避让（避让期显著长于 LOS 临时避让）。
pub(crate) fn avoid_unreachable(avoid: &[(UnitId, u64)], target: UnitId, tick_index: u64) -> bool {
    let threshold = tick_index.saturating_add(LOS_AVOID_TICKS);
    avoid
        .iter()
        .any(|&(id, expires)| id == target && expires > threshold)
}

/// 按姿态计算自动索敌半径（Defensive 不追击视野外目标，HoldFire 不索敌）。
pub(crate) fn auto_acquire_radius(stats: UnitStats, stance: Stance) -> f32 {
    match stance {
        Stance::HoldFire => 0.0,
        Stance::Defensive => stats.attack_range.max(4.0).min(stats.vision_range),
        Stance::Aggressive => stats.vision_range,
    }
}

pub(crate) fn is_valid_enemy_target(units: &[Unit], team: TeamId, target: UnitId) -> bool {
    units
        .get(target.0 as usize)
        .map(|u| u.alive && u.team != team)
        .unwrap_or(false)
}

/// 攻击判定所需视线：仅当前武器为远程且 `high_arc` 时跳过直线地形视线（由抛物线弹丸与地形碰撞兜底）；
/// 其余单位按当前武器档案决定高低眼位（弓骑兵切短剑后使用近战低位视线）。
pub(crate) fn attack_los_clear(
    terrain: &dyn TerrainQuery,
    stats: &UnitStats,
    weapon: ActiveWeapon,
    from: Vec3,
    to: Vec3,
) -> bool {
    if weapon.is_ranged && stats.high_arc {
        return true;
    }
    attack_line_clear(terrain, weapon.is_ranged, from, to)
}

/// 攻击视线检查：远程用 1.2m 眼位，近战用 0.6m 低位（1m 矮墙可阻挡）。
/// 调用方必须显式传入当前武器是否远程，禁止从 `UnitStats` 隐式推断。
pub(crate) fn attack_line_clear(
    terrain: &dyn TerrainQuery,
    is_ranged: bool,
    from: Vec3,
    to: Vec3,
) -> bool {
    let h = if is_ranged {
        EYE_HEIGHT
    } else {
        MELEE_SIGHT_HEIGHT
    };
    let from = Vec3::new(from.x, from.y + h, from.z);
    let to = Vec3::new(to.x, to.y + h, to.z);
    has_line_of_sight(terrain, from, to)
}

/// 视线检查：从 `from` 眼位到 `to` 眼位，地形起点/终点附近命中不视为遮挡。
pub(crate) fn has_line_of_sight(terrain: &dyn TerrainQuery, from: Vec3, to: Vec3) -> bool {
    let delta = to - from;
    let dist = delta.length();
    if !dist.is_finite() || dist <= 1e-4 {
        return true;
    }
    let dir = delta / dist;
    match terrain.raycast(from, dir, dist) {
        Some(hit) => {
            // 忽略自身起点的极近命中，以及到达目标处的命中。
            !(hit.distance > LOS_TOLERANCE && hit.distance < dist - LOS_TARGET_EPS)
        }
        None => true,
    }
}

#[inline]
pub(crate) fn smooth_yaw(current: f32, target: f32, max_delta: f32) -> f32 {
    let diff = wrap_angle(target - current);
    if diff.abs() <= max_delta {
        wrap_angle(target)
    } else {
        wrap_angle(current + diff.signum() * max_delta)
    }
}

#[inline]
pub(crate) fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    let shifted = angle + std::f32::consts::PI;
    // 常见单位朝向/角度均落在 [-2π, 2π] 的加法范围内：直接按区间折叠，
    // 与 `rem_euclid` 逐位等价（移位值为整数倍 TAU 时取整余数，仅单次舍入），
    // 避免每单位每 tick 调用 libm fmodf；极端输入回退原实现。
    let wrapped = if shifted >= 0.0 && shifted < tau {
        shifted
    } else if shifted >= tau && shifted < tau * 2.0 {
        shifted - tau
    } else if shifted >= -tau && shifted < 0.0 {
        shifted + tau
    } else {
        shifted.rem_euclid(tau)
    };
    wrapped - std::f32::consts::PI
}

/// 小队模拟 LOD 错峰相位（按 SquadId 哈希，与 `update_ai_and_movement` 保持一致）。
#[inline]
pub(crate) fn squad_lod_phase(sid: SquadId, stride: u64) -> u64 {
    if stride <= 1 {
        0
    } else {
        ((sid.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) % stride
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::RayHit;

    /// 在 `z` 处放置一堵高度为 `height` 的无限宽竖直墙，用于校验不同眼位的视线高度。
    struct LowWallTerrain {
        z: f32,
        height: f32,
    }

    impl TerrainQuery for LowWallTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }

        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }

        fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
            if !origin.is_finite() || !dir.is_finite() || max_distance <= 0.0 {
                return None;
            }
            let len = dir.length();
            if len <= 1e-6 {
                return None;
            }
            let d = dir / len;
            if d.z.abs() <= 1e-6 {
                return None;
            }
            let t = (self.z - origin.z) / d.z;
            if !(0.0..=max_distance).contains(&t) {
                return None;
            }
            let p = origin + d * t;
            if p.y >= 0.0 && p.y <= self.height {
                Some(RayHit {
                    distance: t,
                    point: p,
                    normal: Vec3::new(0.0, 0.0, -1.0),
                    block: 1,
                })
            } else {
                None
            }
        }
    }

    #[test]
    fn wrap_angle_fast_path_matches_rem_euclid_bitwise() {
        let old = |angle: f32| {
            if !angle.is_finite() {
                return 0.0;
            }
            let tau = std::f32::consts::TAU;
            (angle + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI
        };
        let values = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            std::f32::consts::PI,
            -std::f32::consts::PI,
            std::f32::consts::TAU,
            -std::f32::consts::TAU,
            std::f32::consts::FRAC_PI_2,
            -std::f32::consts::FRAC_PI_2,
            100.0,
            -100.0,
            f32::MAX,
            f32::MIN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for &value in &values {
            assert_eq!(
                wrap_angle(value).to_bits(),
                old(value).to_bits(),
                "angle={value:?}"
            );
        }
        let mut bits = 0u32;
        loop {
            let value = f32::from_bits(bits);
            if value.is_finite() && value.abs() <= 16.0 {
                assert_eq!(
                    wrap_angle(value).to_bits(),
                    old(value).to_bits(),
                    "bits={bits:#x} angle={value:?}"
                );
            }
            bits = bits.wrapping_add(0x10001);
            if bits < 0x10001 {
                break;
            }
        }
    }

    #[test]
    fn attack_los_uses_active_weapon_sight_height() {
        // 1m 墙：近战 0.6m 低位视线被挡；远程 1.2m 眼位可越过。
        let terrain = LowWallTerrain {
            z: 1.5,
            height: 1.0,
        };
        let from = Vec3::new(0.0, 0.0, 0.0);
        let to = Vec3::new(0.0, 0.0, 3.0);
        let stats = UnitKind::HorseArcher.default_stats();
        let bow = UnitKind::HorseArcher.active_weapon(WeaponMode::Bow);
        let sword = UnitKind::HorseArcher.active_weapon(WeaponMode::Sword);

        assert!(
            attack_los_clear(&terrain, &stats, bow, from, to),
            "弓模式 1.2m 眼位应越过 1m 矮墙"
        );
        assert!(
            !attack_los_clear(&terrain, &stats, sword, from, to),
            "短剑模式 0.6m 低位视线应被 1m 矮墙阻挡"
        );
        assert!(!attack_line_clear(&terrain, false, from, to));
    }

    #[test]
    fn high_arc_skips_straight_los_only_for_ranged_weapon() {
        let terrain = LowWallTerrain {
            z: 1.5,
            height: 10.0,
        };
        let from = Vec3::new(0.0, 0.0, 0.0);
        let to = Vec3::new(0.0, 0.0, 3.0);
        let stats = UnitKind::HighArcArcher.default_stats();
        let bow = UnitKind::HighArcArcher.active_weapon(WeaponMode::Bow);
        assert!(
            attack_los_clear(&terrain, &stats, bow, from, to),
            "高抛远程武器应跳过直线地形视线"
        );

        // 若高抛兵种理论上切到近战武器，不应继续跳过直线视线。
        let melee = ActiveWeapon {
            is_ranged: false,
            ..bow
        };
        assert!(
            !attack_los_clear(&terrain, &stats, melee, from, to),
            "近战武器应使用低位直线视线，即使 stats.high_arc 为 true"
        );
    }
}

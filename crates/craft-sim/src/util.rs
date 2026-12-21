use super::*;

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

/// 攻击判定所需视线：高抛单位（`high_arc`）无需直线地形视线，由抛物线弹丸与地形碰撞兜底；
/// 其余单位按当前武器是否远程决定高低眼位（弓骑兵切短剑后使用近战低位视线）。
pub(crate) fn attack_los_clear_with_ranged(
    terrain: &dyn TerrainQuery,
    stats: &UnitStats,
    is_ranged: bool,
    from: Vec3,
    to: Vec3,
) -> bool {
    stats.high_arc || attack_line_clear_with_ranged(terrain, is_ranged, from, to)
}

/// 攻击视线检查：远程用 1.2m 眼位，近战用 0.6m 低位（1m 矮墙可阻挡）。
pub(crate) fn attack_line_clear(
    terrain: &dyn TerrainQuery,
    stats: &UnitStats,
    from: Vec3,
    to: Vec3,
) -> bool {
    let is_ranged = stats.projectile_speed.is_finite() && stats.projectile_speed > 0.0;
    attack_line_clear_with_ranged(terrain, is_ranged, from, to)
}

pub(crate) fn attack_line_clear_with_ranged(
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

pub(crate) fn smooth_yaw(current: f32, target: f32, max_delta: f32) -> f32 {
    let diff = wrap_angle(target - current);
    if diff.abs() <= max_delta {
        wrap_angle(target)
    } else {
        wrap_angle(current + diff.signum() * max_delta)
    }
}

pub(crate) fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    (angle + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI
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

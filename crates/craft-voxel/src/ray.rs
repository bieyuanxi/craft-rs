//! Amanatides-Woo 体素 DDA 射线查询。

use super::{CHUNK_SIZE, VoxelWorld};
use craft_core::{IVec3, RayHit, Vec3};

const MAX_STEPS: u32 = 4_000_000;
/// f32 能精确表示连续整数的上限（2^24）；超出后单元格坐标换算不可靠，直接拒绝。
const MAX_ORIGIN_COORD: f32 = 16_777_216.0;

#[inline]
fn slab_enter_exit(
    lo: [f32; 3],
    hi: [f32; 3],
    origin: [f32; 3],
    d: [f32; 3],
    max_distance: f32,
) -> Option<(f32, f32)> {
    let mut t_enter = 0.0_f32;
    let mut t_exit = max_distance;
    for i in 0..3 {
        if d[i] == 0.0 {
            if origin[i] < lo[i] || origin[i] >= hi[i] {
                return None;
            }
        } else {
            let inv = 1.0 / d[i];
            let mut t1 = (lo[i] - origin[i]) * inv;
            let mut t2 = (hi[i] - origin[i]) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            if t1 > t_enter {
                t_enter = t1;
            }
            if t2 < t_exit {
                t_exit = t2;
            }
            if t_enter > t_exit {
                return None;
            }
        }
    }
    if t_exit < 0.0 || t_enter > max_distance {
        return None;
    }
    Some((t_enter, t_exit))
}

pub(crate) fn raycast(
    world: &VoxelWorld,
    origin: Vec3,
    dir: Vec3,
    max_distance: f32,
) -> Option<RayHit> {
    if !origin.is_finite() || !dir.is_finite() {
        return None;
    }
    if !max_distance.is_finite() || max_distance < 0.0 {
        return None;
    }
    if origin.x.abs() > MAX_ORIGIN_COORD
        || origin.y.abs() > MAX_ORIGIN_COORD
        || origin.z.abs() > MAX_ORIGIN_COORD
    {
        return None;
    }
    let len = dir.length();
    if !len.is_finite() || len <= 0.0 {
        return None;
    }
    let d = dir / len;

    let mut cell_x = origin.x.floor() as i32;
    let mut cell_y = origin.y.floor() as i32;
    let mut cell_z = origin.z.floor() as i32;

    let start_id = world.get_block(IVec3::new(cell_x, cell_y, cell_z));
    if world.is_solid_id(start_id) {
        return Some(RayHit {
            distance: 0.0,
            point: origin,
            normal: -d,
            block: start_id.0,
        });
    }
    if max_distance == 0.0 {
        return None;
    }

    let (lo_chunk, hi_chunk) = world.chunk_bounds?;
    let cs = CHUNK_SIZE as f32;
    let lo = [
        lo_chunk.x as f32 * cs,
        lo_chunk.y as f32 * cs,
        lo_chunk.z as f32 * cs,
    ];
    let hi = [
        (hi_chunk.x as f32 + 1.0) * cs,
        (hi_chunk.y as f32 + 1.0) * cs,
        (hi_chunk.z as f32 + 1.0) * cs,
    ];
    let o = [origin.x, origin.y, origin.z];
    let dv = [d.x, d.y, d.z];
    let (_t_enter, t_exit) = slab_enter_exit(lo, hi, o, dv, max_distance)?;

    let inf = f32::INFINITY;
    let mut step_x = if d.x > 0.0 {
        1
    } else if d.x < 0.0 {
        -1
    } else {
        0
    };
    let mut step_y = if d.y > 0.0 {
        1
    } else if d.y < 0.0 {
        -1
    } else {
        0
    };
    let mut step_z = if d.z > 0.0 {
        1
    } else if d.z < 0.0 {
        -1
    } else {
        0
    };

    let mut t_delta_x = if step_x != 0 { 1.0 / d.x.abs() } else { inf };
    let mut t_delta_y = if step_y != 0 { 1.0 / d.y.abs() } else { inf };
    let mut t_delta_z = if step_z != 0 { 1.0 / d.z.abs() } else { inf };
    // 极小方向分量导致步进间隔不可表示时，视为该轴无有效步进。
    if !t_delta_x.is_finite() {
        step_x = 0;
        t_delta_x = inf;
    }
    if !t_delta_y.is_finite() {
        step_y = 0;
        t_delta_y = inf;
    }
    if !t_delta_z.is_finite() {
        step_z = 0;
        t_delta_z = inf;
    }
    if step_x == 0 && step_y == 0 && step_z == 0 {
        return None;
    }

    let mut t_max_x = match step_x {
        1 => (cell_x as f32 + 1.0 - origin.x) * t_delta_x,
        -1 => (origin.x - cell_x as f32) * t_delta_x,
        _ => inf,
    };
    let mut t_max_y = match step_y {
        1 => (cell_y as f32 + 1.0 - origin.y) * t_delta_y,
        -1 => (origin.y - cell_y as f32) * t_delta_y,
        _ => inf,
    };
    let mut t_max_z = match step_z {
        1 => (cell_z as f32 + 1.0 - origin.z) * t_delta_z,
        -1 => (origin.z - cell_z as f32) * t_delta_z,
        _ => inf,
    };
    if !t_max_x.is_finite() && !t_max_y.is_finite() && !t_max_z.is_finite() {
        return None;
    }

    for _ in 0..MAX_STEPS {
        let (t_hit, axis) = if t_max_x <= t_max_y && t_max_x <= t_max_z {
            (t_max_x, 0u8)
        } else if t_max_y <= t_max_z {
            (t_max_y, 1u8)
        } else {
            (t_max_z, 2u8)
        };
        if !t_hit.is_finite() || t_hit < 0.0 {
            return None;
        }
        if t_hit > max_distance || t_hit > t_exit {
            return None;
        }
        let normal = match axis {
            0 => {
                cell_x = cell_x.saturating_add(step_x);
                t_max_x += t_delta_x;
                Vec3::new(-step_x as f32, 0.0, 0.0)
            }
            1 => {
                cell_y = cell_y.saturating_add(step_y);
                t_max_y += t_delta_y;
                Vec3::new(0.0, -step_y as f32, 0.0)
            }
            _ => {
                cell_z = cell_z.saturating_add(step_z);
                t_max_z += t_delta_z;
                Vec3::new(0.0, 0.0, -step_z as f32)
            }
        };
        let id = world.get_block(IVec3::new(cell_x, cell_y, cell_z));
        if world.is_solid_id(id) {
            return Some(RayHit {
                distance: t_hit,
                point: origin + d * t_hit,
                normal,
                block: id.0,
            });
        }
    }
    None
}

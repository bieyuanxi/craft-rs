//! Amanatides-Woo 体素 DDA 射线查询。

use super::VoxelWorld;
use craft_core::{IVec3, RayHit, Vec3};

const MAX_STEPS: u32 = 4_000_000;
const EPS: f32 = 1e-5;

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

    let step_x = if d.x > 0.0 {
        1
    } else if d.x < 0.0 {
        -1
    } else {
        0
    };
    let step_y = if d.y > 0.0 {
        1
    } else if d.y < 0.0 {
        -1
    } else {
        0
    };
    let step_z = if d.z > 0.0 {
        1
    } else if d.z < 0.0 {
        -1
    } else {
        0
    };

    let inf = f32::INFINITY;
    let t_delta_x = if step_x != 0 {
        1.0 / d.x.abs()
    } else {
        inf
    };
    let t_delta_y = if step_y != 0 {
        1.0 / d.y.abs()
    } else {
        inf
    };
    let t_delta_z = if step_z != 0 {
        1.0 / d.z.abs()
    } else {
        inf
    };

    let mut t_max_x = if step_x > 0 {
        (cell_x as f32 + 1.0 - origin.x) * t_delta_x
    } else if step_x < 0 {
        (origin.x - cell_x as f32) * t_delta_x
    } else {
        inf
    };
    let mut t_max_y = if step_y > 0 {
        (cell_y as f32 + 1.0 - origin.y) * t_delta_y
    } else if step_y < 0 {
        (origin.y - cell_y as f32) * t_delta_y
    } else {
        inf
    };
    let mut t_max_z = if step_z > 0 {
        (cell_z as f32 + 1.0 - origin.z) * t_delta_z
    } else if step_z < 0 {
        (origin.z - cell_z as f32) * t_delta_z
    } else {
        inf
    };

    for _ in 0..MAX_STEPS {
        let (t_hit, axis) = if t_max_x <= t_max_y && t_max_x <= t_max_z {
            (t_max_x, 0u8)
        } else if t_max_y <= t_max_z {
            (t_max_y, 1u8)
        } else {
            (t_max_z, 2u8)
        };
        if !t_hit.is_finite() || t_hit > max_distance + EPS {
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
            let dist = t_hit.min(max_distance).max(0.0);
            return Some(RayHit {
                distance: dist,
                point: origin + d * dist,
                normal,
                block: id.0,
            });
        }
    }
    None
}

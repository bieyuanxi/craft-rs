//! Phase 2.7 地形爆炸开坑与导航增量同步。
//!
//! Projectile 在溅射命中时把 `(impact_pos, splash_radius)` 写入 `SimTerrainEvents`；
//! 本系统在 Fire 阶段之前统一：
//! - 按 `explosion_carve_radius = (splash_radius * 0.25).clamp(0.6, 1.2)` 调用
//!   `VoxelWorld::explode` 移除方块；
//! - 对受影响列重新采样 `surface_top`，用 `NavGrid::set_surface` 增量更新高度；
//! - 地形静态生成后 Arc 独占，`Arc::make_mut` 原位修改，不复制整张地图。

use std::sync::Arc;
use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::Vec2;

use crate::resources::{SimNav, SimTerrain, SimTerrainEvents, StageTimings};

pub fn explosion_carve_radius(splash_radius: f32) -> f32 {
    (splash_radius * 0.25).clamp(0.6, 1.2)
}

/// 消费本 tick 爆炸请求：移除体素并增量同步 NavGrid 高度。
pub fn terrain_update_system(world: &mut World) {
    let started = Instant::now();
    let explosions = {
        let Some(mut events) = world.get_resource_mut::<SimTerrainEvents>() else {
            return;
        };
        if events.explosions.is_empty() {
            world.resource_mut::<StageTimings>().terrain_ms = 0.0;
            return;
        }
        std::mem::take(&mut events.explosions)
    };
    world.resource_scope(|world, mut terrain: Mut<SimTerrain>| {
        let voxel = Arc::make_mut(&mut terrain.0);
        let mut removed_columns: Vec<(i32, i32)> = Vec::new();
        for (pos, radius) in explosions {
            if !pos.is_finite() || !radius.is_finite() || radius <= 0.0 {
                continue;
            }
            let carve = explosion_carve_radius(radius);
            let removed = voxel.explode(pos, carve);
            for block in removed {
                removed_columns.push((block.x, block.z));
            }
        }
        if removed_columns.is_empty() {
            return;
        }
        removed_columns.sort_unstable();
        removed_columns.dedup();
        world.resource_scope(|_world, mut nav: Mut<SimNav>| {
            let max_y = nav.max_height as i32;
            for (x, z) in removed_columns {
                let Some((cx, cz)) = nav
                    .grid
                    .world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
                else {
                    continue;
                };
                let new_h = voxel.surface_top(x, z, max_y);
                if nav.grid.height(cx, cz) != new_h {
                    nav.grid.set_surface(cx, cz, new_h);
                }
            }
            // 地形已改变：既有共享流场可能不再准确；清空后 Movement 会回退直线+滑动转向。
            nav.flows.clear();
        });
    });
    world.resource_mut::<StageTimings>().terrain_ms = started.elapsed().as_secs_f64() * 1000.0;
}

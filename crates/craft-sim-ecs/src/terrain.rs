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
use craft_core::{IVec3, Vec2};
use craft_sim_api::SimEvent;

use crate::resources::{
    SimEventBuffer, SimNav, SimTerrain, SimTerrainDigest, SimTerrainEvents,
    SimTerrainPatchBuffer, StageTimings,
};

type NavEdgeCheck = ((i32, i32), (i32, i32), bool);

pub fn explosion_carve_radius(splash_radius: f32) -> f32 {
    (splash_radius * 0.25).clamp(0.6, 1.2)
}

/// 消费本 tick 爆炸请求：移除体素并增量同步 NavGrid 高度。
pub fn terrain_update_system(world: &mut World) {
    let started = Instant::now();
    world
        .resource_mut::<SimTerrainPatchBuffer>()
        .removed_blocks
        .clear();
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
    if !explosions.is_empty() {
        let mut event_buf = world.resource_mut::<SimEventBuffer>();
        for &(pos, radius) in &explosions {
            event_buf.events.push(SimEvent::Explosion { pos, radius });
        }
    }
    world.resource_scope(|world, mut terrain: Mut<SimTerrain>| {
        let voxel = Arc::make_mut(&mut terrain.0);
        let mut removed_columns: Vec<(i32, i32)> = Vec::new();
        let mut removed_blocks: Vec<IVec3> = Vec::new();
        for (pos, radius) in explosions {
            if !pos.is_finite() || !radius.is_finite() || radius <= 0.0 {
                continue;
            }
            let carve = explosion_carve_radius(radius);
            let removed = voxel.explode(pos, carve);
            for block in removed {
                removed_columns.push((block.x, block.z));
                removed_blocks.push(block);
            }
        }
        if removed_columns.is_empty() {
            return;
        }
        removed_blocks.sort_by_key(|p| (p.x, p.y, p.z));
        removed_columns.sort_unstable();
        removed_columns.dedup();
        world.resource_scope(|_world, mut nav: Mut<SimNav>| {
            let max_y = nav.max_height as i32;
            let mut updates: Vec<(i32, i32, Option<f32>)> = Vec::new();
            for (x, z) in removed_columns {
                let Some((cx, cz)) = nav
                    .grid
                    .world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
                else {
                    continue;
                };
                let new_h = voxel.surface_top(x, z, max_y);
                if nav.grid.height(cx, cz) != new_h {
                    updates.push((cx, cz, new_h));
                }
            }
            if updates.is_empty() {
                return;
            }
            // 与主线一致：只有邻接 can_step 拓扑真正改变时才失效流场；
            // 仅高度变化（流动方向仍由同拓扑格心方向决定）时保留共享流场。
            const NAV_NEIGHBORS: [(i32, i32); 8] = [
                (-1, -1),
                (0, -1),
                (1, -1),
                (-1, 0),
                (1, 0),
                (-1, 1),
                (0, 1),
                (1, 1),
            ];
            let w = nav.grid.width() as i32;
            let d = nav.grid.depth() as i32;
            let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
            for &(cx, cz, _) in &updates {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let x = cx + dx;
                        let z = cz + dz;
                        if x >= 0 && z >= 0 && x < w && z < d {
                            region.push((x, z));
                        }
                    }
                }
            }
            region.sort_unstable();
            region.dedup();
            let mut edge_checks: Vec<NavEdgeCheck> = Vec::with_capacity(region.len() * 8);
            for &(ax, az) in &region {
                for &(dx, dz) in &NAV_NEIGHBORS {
                    let bx = ax + dx;
                    let bz = az + dz;
                    if bx >= 0 && bz >= 0 && bx < w && bz < d {
                        edge_checks.push((
                            (ax, az),
                            (bx, bz),
                            nav.grid.can_step((ax, az), (bx, bz)),
                        ));
                    }
                }
            }
            for &(cx, cz, new_h) in &updates {
                nav.grid.set_surface(cx, cz, new_h);
            }
            let topology_changed = edge_checks
                .iter()
                .any(|&(a, b, old)| nav.grid.can_step(a, b) != old);
            if topology_changed {
                // 旧槽位保留 None 墓碑，Movement 回退直线+滑动转向，
                // 旧单位引用不会误读未来新槽位。
                nav.invalidate_flows();
            }
        });
        world
            .resource_mut::<SimTerrainDigest>()
            .record_removed(&removed_blocks);
        world
            .resource_mut::<SimTerrainPatchBuffer>()
            .removed_blocks
            .extend_from_slice(&removed_blocks);
    });
    world.resource_mut::<StageTimings>().terrain_ms = started.elapsed().as_secs_f64() * 1000.0;
}

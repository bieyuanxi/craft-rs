//! 地形权威更新与导航同步的共享规则。
//!
//! 契约要点：
//! - 爆炸开坑半径、方块移除与导航增量同步只在此处实现一次；
//! - 无头会话（`GameSession`）与窗口后台模拟线程（worker）共用同一套函数；
//! - 主线程渲染副本只按 `TerrainPatch` 应用方块移除，不再自行计算开坑规则。

use craft_core::{IVec3, Vec2};
use craft_sim::{SimEvent, SimWorld};
use craft_voxel::{BlockId, VoxelWorld};

/// 8 邻域偏移，用于检测地形高度变化是否改变可通行关系。
const NAV_NEIGHBORS: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];

/// 初始地形版本号；每次成功移除方块后递增。
pub const INITIAL_TERRAIN_VERSION: u64 = 0;

/// 爆炸溅射半径 → 地形开坑半径（唯一实现）。
///
/// 地形破坏半径小于战斗溅射半径，保证坑深可控、不破坏世界底板。
pub fn explosion_carve_radius(splash_radius: f32) -> f32 {
    (splash_radius * 0.25).clamp(0.6, 1.2)
}

/// 一步模拟产生的权威地形变更补丁。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerrainPatch {
    /// 产生该补丁的模拟 tick。
    pub tick: u64,
    /// 应用后的地形版本号（严格递增）。
    pub version: u64,
    /// 本步被移除的方块坐标（按 `(x, y, z)` 升序）。
    pub removed_blocks: Vec<IVec3>,
    /// 应用补丁后权威世界的实心方块总数（用于检测渲染副本漂移）。
    pub solid_count: usize,
}

/// 一步爆炸地形处理的完整结果。
#[derive(Clone, Debug, Default)]
pub struct TerrainStepOutcome {
    /// 本步产生的地形补丁；没有方块被移除时为 `None`。
    pub patch: Option<TerrainPatch>,
    /// 是否更新了导航单元高度。
    pub nav_updated: bool,
    /// 导航可通行拓扑是否发生变化（决定流场缓存是否需要失效）。
    pub nav_topology_changed: bool,
}

/// 处理一步内全部爆炸事件：按统一开坑规则移除方块、批量同步导航并生成补丁。
///
/// 这是无头会话与窗口 worker 共用的唯一实现；调用方不得再自行计算开坑半径。
pub fn apply_explosion_events(
    sim: &mut SimWorld,
    world: &mut VoxelWorld,
    events: &[SimEvent],
    world_height: usize,
    tick: u64,
    terrain_version: &mut u64,
) -> TerrainStepOutcome {
    let mut removed_blocks: Vec<IVec3> = Vec::new();
    for ev in events {
        if let SimEvent::Explosion { pos, radius } = ev {
            let carve_radius = explosion_carve_radius(*radius);
            removed_blocks.extend(world.explode(*pos, carve_radius));
        }
    }
    if removed_blocks.is_empty() {
        return TerrainStepOutcome::default();
    }
    removed_blocks.sort_by_key(|p| (p.x, p.y, p.z));
    let (nav_updated, nav_topology_changed) =
        sync_nav_after_removal(sim, world, &removed_blocks, world_height);
    *terrain_version += 1;
    TerrainStepOutcome {
        patch: Some(TerrainPatch {
            tick,
            version: *terrain_version,
            solid_count: world.solid_count(),
            removed_blocks,
        }),
        nav_updated,
        nav_topology_changed,
    }
}

/// 将权威地形补丁应用到渲染侧世界副本：只按补丁移除方块，不重新计算开坑规则。
///
/// 返回实际移除的方块数；若与 `patch.removed_blocks.len()` 不一致，说明副本已漂移。
pub fn apply_terrain_patch(world: &mut VoxelWorld, patch: &TerrainPatch) -> usize {
    let mut removed = 0usize;
    for &pos in &patch.removed_blocks {
        if world.set_block(pos, BlockId::AIR) {
            removed += 1;
        }
    }
    removed
}

/// 将爆炸破坏的方块列增量同步到导航网格：仅重采样受影响列，
/// 并检测是否改变相邻单元的可通行关系。
fn sync_nav_after_removal(
    sim: &mut SimWorld,
    world: &VoxelWorld,
    removed_blocks: &[IVec3],
    world_height: usize,
) -> (bool, bool) {
    let mut removed_columns: Vec<(i32, i32)> = removed_blocks.iter().map(|p| (p.x, p.z)).collect();
    removed_columns.sort_unstable();
    removed_columns.dedup();
    let mut updates: Vec<(i32, i32, Option<f32>)> = Vec::with_capacity(removed_columns.len());
    let mut topology_changed = false;
    {
        let old_nav = sim.nav_grid();
        let mut new_nav = old_nav.clone();
        let max_y = world_height as i32;
        for &(x, z) in removed_columns.iter() {
            let Some((cx, cz)) = old_nav.world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
            else {
                continue;
            };
            let new_h = world.surface_top(x, z, max_y);
            if old_nav.height(cx, cz) != new_h {
                new_nav.set_surface(cx, cz, new_h);
                updates.push((cx, cz, new_h));
            }
        }
        if !updates.is_empty() {
            // 受高度变化影响的边不仅包括与变化格相邻的边，也包括变化格作为对角拐角
            // 参与的邻格对角边；取变化格 3×3 膨胀区域内的全部双向 `can_step` 对比。
            let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
            for &(cx, cz, _) in &updates {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        region.push((cx + dx, cz + dz));
                    }
                }
            }
            region.sort_unstable();
            region.dedup();
            'outer: for &(ax, az) in &region {
                for &(dx, dz) in &NAV_NEIGHBORS {
                    let bx = ax + dx;
                    let bz = az + dz;
                    if old_nav.can_step((ax, az), (bx, bz)) != new_nav.can_step((ax, az), (bx, bz))
                    {
                        topology_changed = true;
                        break 'outer;
                    }
                }
            }
        }
    }
    if updates.is_empty() {
        return (false, false);
    }
    sim.patch_nav_cells(&updates, topology_changed);
    (true, topology_changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::build_nav;
    use craft_core::{TerrainQuery, Vec3};
    use craft_sim::SimConfig;
    use craft_voxel::{BlockRegistry, WorldGenConfig};

    fn test_world() -> (VoxelWorld, SimWorld) {
        let cfg = WorldGenConfig {
            seed: 7,
            size_x: 32,
            size_z: 32,
            max_height: 24,
            base_height: 8.0,
            hill_amplitude: 1.0,
        };
        let world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        let nav = build_nav(&world, 32, 32, 24);
        let sim = SimWorld::new(nav, SimConfig::default());
        (world, sim)
    }

    #[test]
    fn carve_radius_clamps_small_and_large_splash() {
        assert!((explosion_carve_radius(1.0) - 0.6).abs() < 1e-6);
        assert!((explosion_carve_radius(4.0) - 1.0).abs() < 1e-6);
        assert!((explosion_carve_radius(100.0) - 1.2).abs() < 1e-6);
    }

    #[test]
    fn explosion_patch_replays_exactly_on_render_copy() {
        let (mut world, mut sim) = test_world();
        let mut render_world = world.clone();
        let top = world.surface_top(16, 16, 24).expect("测试地图列应有地表");
        let events = vec![SimEvent::Explosion {
            pos: Vec3::new(16.5, top - 0.5, 16.5),
            radius: 8.0,
        }];
        let mut version = INITIAL_TERRAIN_VERSION;
        let outcome = apply_explosion_events(&mut sim, &mut world, &events, 24, 1, &mut version);
        let patch = outcome.patch.expect("爆炸应移除地表方块并生成补丁");
        assert_eq!(patch.tick, 1);
        assert_eq!(patch.version, 1);
        assert!(!patch.removed_blocks.is_empty());
        assert_eq!(patch.solid_count, world.solid_count());

        let applied = apply_terrain_patch(&mut render_world, &patch);
        assert_eq!(applied, patch.removed_blocks.len());
        assert_eq!(render_world.solid_count(), patch.solid_count);
        assert_eq!(
            render_world.content_hash(),
            world.content_hash(),
            "应用补丁后渲染副本应与权威世界完全一致"
        );
        assert_eq!(
            render_world.surface_height(16, 16),
            world.surface_height(16, 16)
        );

        // 重复应用同一补丁不应再移除任何方块（用于检测漂移）。
        assert_eq!(apply_terrain_patch(&mut render_world, &patch), 0);

        // 无爆炸事件或爆炸未移除方块时，不产生补丁且版本号不变。
        let empty: Vec<SimEvent> = Vec::new();
        let none = apply_explosion_events(&mut sim, &mut world, &empty, 24, 2, &mut version);
        assert!(none.patch.is_none());
        assert_eq!(version, 1);
        let impact = vec![SimEvent::Impact {
            pos: Vec3::new(16.5, top - 0.5, 16.5),
            kind: craft_sim::ProjectileKind::Cannonball,
        }];
        let none = apply_explosion_events(&mut sim, &mut world, &impact, 24, 3, &mut version);
        assert!(none.patch.is_none());
        assert_eq!(version, 1);
    }

    #[test]
    fn explosion_replay_is_deterministic() {
        let (mut world_a, mut sim_a) = test_world();
        let (mut world_b, mut sim_b) = test_world();
        let top_a = world_a.surface_top(16, 16, 24).expect("列应有地表");
        let top_b = world_a.surface_top(12, 20, 24).expect("列应有地表");
        let events = vec![
            SimEvent::Explosion {
                pos: Vec3::new(16.5, top_a - 0.5, 16.5),
                radius: 8.0,
            },
            SimEvent::Explosion {
                pos: Vec3::new(12.5, top_b - 0.5, 20.5),
                radius: 6.0,
            },
        ];
        let mut version_a = INITIAL_TERRAIN_VERSION;
        let mut version_b = INITIAL_TERRAIN_VERSION;
        let out_a =
            apply_explosion_events(&mut sim_a, &mut world_a, &events, 24, 1, &mut version_a);
        let out_b =
            apply_explosion_events(&mut sim_b, &mut world_b, &events, 24, 1, &mut version_b);
        assert!(out_a.patch.is_some(), "测试爆炸应产生地形补丁");
        assert_eq!(version_a, version_b);
        assert_eq!(out_a.patch, out_b.patch);
        assert_eq!(out_a.nav_updated, out_b.nav_updated);
        assert_eq!(out_a.nav_topology_changed, out_b.nav_topology_changed);
        assert_eq!(world_a.content_hash(), world_b.content_hash());
    }

    #[test]
    fn repeated_explosions_keep_render_copy_and_nav_in_sync() {
        let (mut world, mut sim) = test_world();
        let mut render_world = world.clone();
        let mut version = INITIAL_TERRAIN_VERSION;
        for i in 0..64u64 {
            let x = 4.0 + ((i * 7) % 24) as f32 + 0.5;
            let z = 4.0 + ((i * 11) % 24) as f32 + 0.5;
            let top = world.surface_top(x as i32, z as i32, 24).unwrap_or(8.0);
            let events = vec![SimEvent::Explosion {
                pos: Vec3::new(x, top - 0.5, z),
                radius: 4.0 + (i % 5) as f32,
            }];
            let outcome =
                apply_explosion_events(&mut sim, &mut world, &events, 24, i + 1, &mut version);
            if let Some(patch) = outcome.patch {
                assert_eq!(patch.version, version);
                let applied = apply_terrain_patch(&mut render_world, &patch);
                assert_eq!(applied, patch.removed_blocks.len(), "iteration {i}");
                assert_eq!(
                    render_world.solid_count(),
                    patch.solid_count,
                    "iteration {i}"
                );
                assert_eq!(
                    render_world.content_hash(),
                    world.content_hash(),
                    "iteration {i}"
                );
            }
        }
        assert!(version > 0, "连续爆炸应产生地形变更");
        // 导航增量同步结果应与从最终地形重新采样完全一致，无漂移。
        let recomputed = build_nav(&world, 32, 32, 24);
        let nav = sim.nav_grid();
        for z in 0..32 {
            for x in 0..32 {
                assert_eq!(
                    nav.height(x, z),
                    recomputed.height(x, z),
                    "导航单元 ({x},{z}) 出现漂移"
                );
            }
        }
    }
}

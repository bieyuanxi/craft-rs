use super::*;
use craft_core::TerrainQuery;

fn test_registry() -> BlockRegistry {
    BlockRegistry::default_blocks()
}

fn block(id: u16) -> BlockId {
    BlockId(id)
}

fn world_hash(world: &VoxelWorld, cfg: &WorldGenConfig) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for z in 0..cfg.size_z {
        for x in 0..cfg.size_x {
            for y in 0..cfg.max_height {
                let id = world.get_block(IVec3::new(x as i32, y as i32, z as i32));
                h ^= id.0 as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01B3);
            }
        }
    }
    h
}

#[test]
fn registry_default_blocks_are_consistent() {
    let reg = test_registry();
    assert_eq!(reg.blocks().len(), 7);
    let air = reg.get(block(block_ids::AIR)).unwrap();
    assert_eq!(air.name, "air");
    assert!(!air.solid);
    assert!(!air.opaque);
    assert!(!air.walkable);
    assert_eq!(air.color, [0.0, 0.0, 0.0]);
    assert_eq!(air.blast_resistance, 0.0);

    let expected = [
        (block_ids::GRASS, 1.0, [0.13, 0.52, 0.13]),
        (block_ids::DIRT, 1.0, [0.42, 0.28, 0.15]),
        (block_ids::STONE, 4.0, [0.50, 0.50, 0.52]),
        (block_ids::SAND, 1.0, [0.84, 0.76, 0.44]),
        (block_ids::WOOD, 2.0, [0.46, 0.29, 0.13]),
        (block_ids::BRICK, 5.0, [0.65, 0.18, 0.14]),
    ];
    for (id, blast, color) in expected {
        let def = reg.get(block(id)).unwrap();
        assert_eq!(def.id.0, id);
        assert!(def.solid && def.opaque && def.walkable);
        assert_eq!(def.blast_resistance, blast);
        assert_eq!(def.color, color);
    }
    assert!(reg.get(block(99)).is_none());

    let mut reg = test_registry();
    let base = BlockDef {
        id: block(7),
        name: "glass".to_string(),
        solid: true,
        opaque: false,
        walkable: true,
        color: [0.8, 0.9, 1.0],
        hardness: 0.3,
        blast_resistance: 0.5,
    };
    let mut bad_id = base.clone();
    bad_id.id = block(9);
    assert!(reg.register(bad_id).is_err());
    let mut empty_name = base.clone();
    empty_name.name = "   ".to_string();
    assert!(reg.register(empty_name).is_err());
    let mut dup = base.clone();
    dup.name = "stone".to_string();
    assert!(reg.register(dup).is_err());
    assert!(reg.register(base).is_ok());
    assert_eq!(reg.blocks().len(), 8);
    assert!(reg.get(block(7)).is_some());
}

#[test]
fn chunk_local_bounds_and_mutation() {
    let mut c = Chunk::new();
    assert!(c.is_empty());
    assert_eq!(c.get(0, 0, 0), BlockId::AIR);
    assert_eq!(c.get(-1, 0, 0), BlockId::AIR);
    assert_eq!(c.get(32, 0, 0), BlockId::AIR);
    assert_eq!(c.get(0, 32, 0), BlockId::AIR);
    assert_eq!(c.get(0, 0, 32), BlockId::AIR);
    assert!(!c.set(32, 0, 0, block(block_ids::STONE)));
    assert!(!c.set(0, -1, 0, block(block_ids::STONE)));

    assert!(c.set(0, 0, 0, block(block_ids::STONE)));
    assert!(!c.set(0, 0, 0, block(block_ids::STONE)));
    assert!(!c.is_empty());
    assert_eq!(c.get(0, 0, 0), block(block_ids::STONE));
    assert!(c.set(31, 31, 31, block(block_ids::DIRT)));
    assert_eq!(c.get(31, 31, 31), block(block_ids::DIRT));
    assert!(c.set(0, 0, 0, BlockId::AIR));
    assert!(!c.is_empty());
    assert!(c.set(31, 31, 31, BlockId::AIR));
    assert!(c.is_empty());
}

#[test]
fn generation_is_deterministic_and_structured() {
    let cfg = WorldGenConfig {
        seed: 42,
        size_x: 64,
        size_z: 48,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 3.0,
    };
    let a = VoxelWorld::generate(test_registry(), &cfg);
    let b = VoxelWorld::generate(test_registry(), &cfg);
    assert_eq!(world_hash(&a, &cfg), world_hash(&b, &cfg));
    assert!(a.solid_count() > 0);
    assert!(a.chunk_count() > 0);
    assert_eq!(a.chunk_count(), a.chunks.len());

    let mut top_blocks = 0;
    for z in 0..cfg.size_z as i32 {
        for x in 0..cfg.size_x as i32 {
            let top = a
                .surface_top(x, z, 31)
                .expect("generated column has surface");
            let top_y = top as i32 - 1;
            assert!((1..=31).contains(&top_y));
            let id = a.get_block(IVec3::new(x, top_y, z));
            assert!(id.0 == block_ids::GRASS || id.0 == block_ids::SAND);
            let below = a.get_block(IVec3::new(x, top_y - 1, z));
            assert_eq!(below.0, block_ids::DIRT);
            assert_eq!(a.get_block(IVec3::new(x, 0, z)).0, block_ids::STONE);
            top_blocks += 1;
        }
    }
    assert_eq!(top_blocks, cfg.size_x * cfg.size_z);

    let mut other_cfg = cfg.clone();
    other_cfg.seed = 43;
    let c = VoxelWorld::generate(test_registry(), &other_cfg);
    assert_ne!(world_hash(&a, &cfg), world_hash(&c, &cfg));

    let empty_cfg = WorldGenConfig {
        size_x: 0,
        ..cfg.clone()
    };
    let empty = VoxelWorld::generate(test_registry(), &empty_cfg);
    assert_eq!(empty.solid_count(), 0);
    assert_eq!(empty.chunk_count(), 0);
    assert!(mesh_chunk(&empty, IVec3::ZERO).is_empty());

    let flatten_cfg = WorldGenConfig {
        size_x: 8,
        size_z: 8,
        max_height: 2,
        base_height: 2.0,
        hill_amplitude: 0.0,
        seed: 1,
    };
    let flat = VoxelWorld::generate(test_registry(), &flatten_cfg);
    assert_eq!(flat.get_block(IVec3::new(0, 1, 0)).0, block_ids::GRASS);
    assert_eq!(flat.get_block(IVec3::new(0, 2, 0)), BlockId::AIR);

    let tiny = VoxelWorld::generate(
        test_registry(),
        &WorldGenConfig {
            size_x: 4,
            size_z: 4,
            max_height: 1,
            base_height: 5.0,
            hill_amplitude: 1.0,
            seed: 3,
        },
    );
    assert!(tiny.solid_count() > 0);
    for z in 0..4 {
        for x in 0..4 {
            assert_eq!(tiny.get_block(IVec3::new(x, 1, z)), BlockId::AIR);
        }
    }
}

#[test]
fn negative_coordinates_and_dirty_tracking() {
    let mut w = VoxelWorld::new(test_registry());
    let p = IVec3::new(-1, -2, -33);
    assert_eq!(w.get_block(p), BlockId::AIR);
    assert!(w.set_block(p, block(block_ids::STONE)));
    assert!(!w.set_block(p, block(block_ids::STONE)));
    assert_eq!(w.get_block(p), block(block_ids::STONE));
    assert_eq!(w.solid_count(), 1);
    assert_eq!(w.chunk_count(), 1);
    let dirty = w.take_dirty_chunks();
    assert!(dirty.contains(&IVec3::new(-1, -1, -2)));
    assert!(dirty.contains(&IVec3::new(0, -1, -2)));
    assert!(dirty.contains(&IVec3::new(-1, -1, -1)));
    assert!(
        dirty
            .windows(2)
            .all(|p| { (p[0].x, p[0].y, p[0].z) <= (p[1].x, p[1].y, p[1].z) })
    );
    assert!(w.take_dirty_chunks().is_empty());

    assert!(w.set_block(p, BlockId::AIR));
    assert_eq!(w.get_block(p), BlockId::AIR);
    assert_eq!(w.solid_count(), 0);
    assert_eq!(w.chunk_count(), 0);
    let dirty = w.take_dirty_chunks();
    assert!(dirty.contains(&IVec3::new(-1, -1, -2)));

    let mut w = VoxelWorld::new(test_registry());
    assert!(w.set_block(IVec3::new(31, 5, 5), block(block_ids::STONE)));
    assert!(w.set_block(IVec3::new(32, 5, 5), block(block_ids::STONE)));
    let dirty = w.take_dirty_chunks();
    assert_eq!(dirty, vec![IVec3::new(0, 0, 0), IVec3::new(1, 0, 0)]);
    assert!(w.set_block(IVec3::new(32, 7, 7), block(block_ids::STONE)));
    let dirty = w.take_dirty_chunks();
    assert_eq!(dirty, vec![IVec3::new(0, 0, 0), IVec3::new(1, 0, 0)]);
    w.mark_all_dirty();
    let dirty = w.take_dirty_chunks();
    assert_eq!(dirty, vec![IVec3::new(0, 0, 0), IVec3::new(1, 0, 0)]);
}

#[test]
fn surface_top_nav_heights_and_column_cache_updates() {
    let cfg = WorldGenConfig {
        seed: 5,
        size_x: 40,
        size_z: 40,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 0.0,
    };
    let mut w = VoxelWorld::generate(test_registry(), &cfg);
    assert_eq!(w.surface_top(3, 4, 31), Some(9.0));
    assert_eq!(w.surface_top(3, 4, 7), Some(8.0));
    assert_eq!(w.surface_top(3, 4, -1), None);
    assert_eq!(w.surface_top(3, 4, 0), Some(1.0));
    assert_eq!(TerrainQuery::surface_height(&w, 3, 4), Some(9.0));
    assert_eq!(w.surface_top(1000, 1000, 31), None);
    assert_eq!(TerrainQuery::surface_height(&w, 1000, 1000), None);

    let heights = w.nav_heights(0, 0, 4, 3, 5, 31);
    assert_eq!(heights.len(), 12);
    assert!(heights.iter().all(|h| *h == Some(9.0)));
    let none = w.nav_heights(0, 0, 4, 3, 0, 31);
    assert_eq!(none, vec![None; 12]);
    let neg = w.nav_heights(0, 0, 2, 2, -3, 31);
    assert_eq!(neg, vec![None; 4]);

    assert!(w.set_block(IVec3::new(0, 20, 0), block(block_ids::STONE)));
    assert_eq!(w.surface_top(0, 0, 63), Some(21.0));
    assert_eq!(TerrainQuery::surface_height(&w, 0, 0), Some(21.0));
    assert_eq!(w.surface_top(0, 0, 19), Some(9.0));
    assert!(w.set_block(IVec3::new(0, 20, 0), BlockId::AIR));
    assert_eq!(w.surface_top(0, 0, 63), Some(9.0));
    assert_eq!(TerrainQuery::surface_height(&w, 0, 0), Some(9.0));

    assert!(w.set_block(IVec3::new(-5, 3, -7), block(block_ids::WOOD)));
    assert_eq!(w.surface_top(-5, -7, 31), Some(4.0));
    assert_eq!(TerrainQuery::surface_height(&w, -5, -7), Some(4.0));
    assert_eq!(w.surface_top(-5, -7, -1), None);

    let mgr = w.nav_heights(0, 0, 3, 2, 10, 31);
    assert_eq!(mgr.len(), 6);
    assert!(mgr.iter().all(|h| *h == Some(9.0)));
}

#[test]
fn explosion_removes_weak_blocks_inside_radius_and_keeps_resistant() {
    let cfg = WorldGenConfig {
        seed: 9,
        size_x: 32,
        size_z: 32,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 0.0,
    };
    let mut w = VoxelWorld::generate(test_registry(), &cfg);
    assert!(w.set_block(IVec3::new(16, 30, 16), block(block_ids::STONE)));
    assert!(w.set_block(IVec3::new(17, 30, 16), block(block_ids::BRICK)));
    let before = w.solid_count();
    let center = Vec3::new(16.5, 8.5, 16.5);
    let removed = w.explode(center, 1.5);
    assert!(!removed.is_empty());
    assert!(removed.contains(&IVec3::new(16, 8, 16)));
    assert!(removed.windows(2).all(|p| {
        let a = (p[0].x, p[0].y, p[0].z);
        let b = (p[1].x, p[1].y, p[1].z);
        a <= b
    }));
    for p in &removed {
        let bc = Vec3::new(p.x as f32 + 0.5, p.y as f32 + 0.5, p.z as f32 + 0.5);
        assert!((bc - center).length() <= 1.5 + 1e-5);
        assert_eq!(w.get_block(*p), BlockId::AIR);
    }
    assert_eq!(before - w.solid_count(), removed.len());
    assert_eq!(w.surface_top(16, 16, 8), Some(7.0));
    assert_eq!(w.surface_top(12, 12, 63), Some(9.0));
    assert!(w.take_dirty_chunks().contains(&IVec3::new(0, 0, 0)));

    let weak_before = w.solid_count();
    let none = w.explode(Vec3::new(16.5, 30.5, 16.5), 0.0);
    assert!(none.is_empty());
    assert_eq!(w.solid_count(), weak_before);
    assert!(w.explode(center, -2.0).is_empty());
    assert!(w.explode(center, f32::NAN).is_empty());
    assert!(w.explode(center, f32::INFINITY).is_empty());

    let removed = w.explode(Vec3::new(16.5, 30.5, 16.5), 3.0);
    assert!(
        removed.is_empty(),
        "stone(4.0) and brick(5.0) resist radius 3"
    );
    assert_eq!(w.get_block(IVec3::new(16, 30, 16)).0, block_ids::STONE);
    assert_eq!(w.get_block(IVec3::new(17, 30, 16)).0, block_ids::BRICK);

    let removed = w.explode(Vec3::new(16.5, 30.5, 16.5), 4.5);
    assert!(removed.contains(&IVec3::new(16, 30, 16)));
    assert!(!removed.contains(&IVec3::new(17, 30, 16)));
    assert_eq!(w.get_block(IVec3::new(17, 30, 16)).0, block_ids::BRICK);
}

#[test]
fn dda_raycast_hits_expected_blocks_and_faces() {
    let reg = test_registry();
    let mut w = VoxelWorld::new(reg);
    assert!(w.set_block(IVec3::new(5, 5, 5), block(block_ids::STONE)));
    assert!(w.set_block(IVec3::new(-2, 5, 5), block(block_ids::WOOD)));
    assert!(w.set_block(IVec3::new(5, 5, 2), block(block_ids::BRICK)));

    let hit = w
        .raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::X, 10.0)
        .expect("+X hit");
    assert!((hit.distance - 4.5).abs() < 1e-4);
    assert!((hit.point - Vec3::new(5.0, 5.5, 5.5)).length() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(-1.0, 0.0, 0.0));
    assert_eq!(hit.block, block_ids::STONE);

    let hit = w
        .raycast(Vec3::new(10.5, 5.5, 5.5), Vec3::new(-1.0, 0.0, 0.0), 10.0)
        .expect("-X hit");
    assert!((hit.distance - 4.5).abs() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(1.0, 0.0, 0.0));
    assert_eq!(hit.block, block_ids::STONE);

    let hit = w
        .raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::new(7.0, 0.0, 0.0), 10.0)
        .expect("non-unit dir normalizes");
    assert!((hit.distance - 4.5).abs() < 1e-4);
    assert_eq!(hit.block, block_ids::STONE);

    let hit = w
        .raycast(Vec3::new(5.5, 0.0, 5.5), Vec3::Y, 10.0)
        .expect("+Y hit");
    assert!((hit.distance - 5.0).abs() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(0.0, -1.0, 0.0));
    assert_eq!(hit.block, block_ids::STONE);

    let hit = w
        .raycast(Vec3::new(5.5, 10.0, 5.5), Vec3::NEG_Y, 10.0)
        .expect("-Y hit");
    assert!((hit.distance - 4.0).abs() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(0.0, 1.0, 0.0));

    let hit = w
        .raycast(Vec3::new(5.5, 5.5, 0.0), Vec3::Z, 10.0)
        .expect("+Z hit");
    assert!((hit.distance - 2.0).abs() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(0.0, 0.0, -1.0));
    assert_eq!(hit.block, block_ids::BRICK);

    let hit = w
        .raycast(Vec3::new(5.5, 5.5, 10.0), Vec3::NEG_Z, 10.0)
        .expect("-Z hit");
    assert!((hit.distance - 4.0).abs() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(0.0, 0.0, 1.0));
    assert_eq!(hit.block, block_ids::STONE);

    let hit = w
        .raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::NEG_X, 10.0)
        .expect("negative world coord hit");
    assert!((hit.distance - 1.5).abs() < 1e-4);
    assert_eq!(hit.normal, Vec3::new(1.0, 0.0, 0.0));
    assert_eq!(hit.block, block_ids::WOOD);

    let hit = w
        .raycast(Vec3::new(5.5, 5.5, 5.5), Vec3::X, 10.0)
        .expect("inside solid");
    assert_eq!(hit.distance, 0.0);
    assert_eq!(hit.point, Vec3::new(5.5, 5.5, 5.5));
    assert_eq!(hit.normal, Vec3::new(-1.0, 0.0, 0.0));
    assert_eq!(hit.block, block_ids::STONE);

    let near = w
        .raycast(Vec3::new(0.000001, 5.5, 5.5), Vec3::X, 10.0)
        .expect("near boundary");
    assert!((near.distance - (5.0 - 0.000001)).abs() < 1e-4);
    let boundary = w
        .raycast(Vec3::new(5.0, 5.5, 5.5), Vec3::X, 10.0)
        .expect("exact boundary in solid cell");
    assert_eq!(boundary.distance, 0.0);

    assert!(w.raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::X, 4.0).is_none());
    assert!(
        w.raycast(Vec3::new(0.5, 20.0, 5.5), Vec3::Y, 100.0)
            .is_none()
    );
    assert!(
        w.raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::ZERO, 10.0)
            .is_none()
    );
    assert!(
        w.raycast(
            Vec3::new(0.5, 5.5, 5.5),
            Vec3::new(f32::NAN, 0.0, 0.0),
            10.0
        )
        .is_none()
    );
    assert!(w.raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::X, -1.0).is_none());
    assert!(
        w.raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::X, f32::NAN)
            .is_none()
    );
}

fn triangle_normal(mesh: &MeshData, tri: usize) -> [f32; 3] {
    let i0 = mesh.indices[tri * 3] as usize;
    let i1 = mesh.indices[tri * 3 + 1] as usize;
    let i2 = mesh.indices[tri * 3 + 2] as usize;
    let a = Vec3::from(mesh.positions[i0]);
    let b = Vec3::from(mesh.positions[i1]);
    let c = Vec3::from(mesh.positions[i2]);
    let n = (b - a).cross(c - a);
    [n.x, n.y, n.z]
}

#[test]
fn mesh_empty_and_single_block_winding() {
    let mut w = VoxelWorld::new(test_registry());
    assert!(mesh_chunk(&w, IVec3::new(3, -2, 1)).is_empty());
    assert!(w.set_block(IVec3::new(0, 0, 0), block(block_ids::STONE)));
    let mesh = mesh_chunk(&w, IVec3::ZERO);
    assert_eq!(mesh.positions.len(), 24);
    assert_eq!(mesh.indices.len(), 36);
    assert_eq!(mesh.normals.len(), 24);
    assert_eq!(mesh.colors.len(), 24);
    for t in 0..12 {
        let n = triangle_normal(&mesh, t);
        let stored = Vec3::from(mesh.normals[mesh.indices[t * 3] as usize]);
        let nn = Vec3::from(n);
        assert!(nn.length() > 0.0);
        assert!(nn.normalize().dot(stored) > 0.99);
    }
    for c in &mesh.colors {
        assert!((c[3] - 1.0).abs() < 1e-6);
        assert!(c[0] > 0.0 && c[0] <= 1.0);
    }
    for p in &mesh.positions {
        assert!((0.0..=1.0).contains(&p[0]));
        assert!((0.0..=1.0).contains(&p[1]));
        assert!((0.0..=1.0).contains(&p[2]));
    }
}

#[test]
fn mesh_greedy_merges_flat_layer_and_culls_cross_chunk_faces() {
    let mut w = VoxelWorld::new(test_registry());
    for z in 0..32 {
        for x in 0..32 {
            assert!(w.set_block(IVec3::new(x, 0, z), block(block_ids::STONE)));
        }
    }
    let mesh = mesh_chunk(&w, IVec3::ZERO);
    assert_eq!(
        mesh.positions.len(),
        24,
        "32x32 flat layer should merge to 6 quads"
    );
    assert_eq!(mesh.indices.len(), 36);
    for t in 0..12 {
        let n = Vec3::from(triangle_normal(&mesh, t));
        let stored = Vec3::from(mesh.normals[mesh.indices[t * 3] as usize]);
        assert!(n.normalize().dot(stored) > 0.99);
    }
    assert!(mesh.positions.iter().any(|p| p[0] == 32.0 && p[2] == 32.0));
    assert!(mesh.positions.iter().any(|p| p[1] == 1.0));

    let mut w = VoxelWorld::new(test_registry());
    assert!(w.set_block(IVec3::new(31, 0, 0), block(block_ids::STONE)));
    assert!(w.set_block(IVec3::new(32, 0, 0), block(block_ids::STONE)));
    let left = mesh_chunk(&w, IVec3::ZERO);
    let right = mesh_chunk(&w, IVec3::new(1, 0, 0));
    assert_eq!(left.indices.len(), 30, "neighbor hides +X face (5 quads)");
    assert_eq!(right.indices.len(), 30, "neighbor hides -X face (5 quads)");
    let left_normals: Vec<[f32; 3]> = left.normals.clone();
    assert!(!left_normals.contains(&[1.0, 0.0, 0.0]));
    assert!(right.normals.contains(&[1.0, 0.0, 0.0]));
    assert!(!right.normals.contains(&[-1.0, 0.0, 0.0]));
    assert!(left.normals.contains(&[-1.0, 0.0, 0.0]));
    for p in &left.positions {
        assert!(p[0] <= 32.0);
    }
}

#[test]
fn empty_world_is_safe() {
    let mut w = VoxelWorld::new(test_registry());
    assert_eq!(w.solid_count(), 0);
    assert_eq!(w.chunk_count(), 0);
    assert_eq!(w.get_block(IVec3::new(i32::MIN, 0, i32::MAX)), BlockId::AIR);
    assert!(!w.set_block(IVec3::new(1, 2, 3), BlockId::AIR));
    assert_eq!(w.surface_top(0, 0, 63), None);
    assert_eq!(TerrainQuery::surface_height(&w, 0, 0), None);
    assert!(w.raycast(Vec3::ZERO, Vec3::X, 10.0).is_none());
    assert!(w.explode(Vec3::new(0.0, 0.0, 0.0), 2.0).is_empty());
    assert!(mesh_chunk(&w, IVec3::ZERO).is_empty());
    assert!(w.take_dirty_chunks().is_empty());
    w.mark_all_dirty();
    assert!(w.take_dirty_chunks().is_empty());
    assert_eq!(w.registry().blocks().len(), 7);
}

#[test]
fn explosion_preserves_world_floor_and_surface() {
    let cfg = WorldGenConfig {
        seed: 11,
        size_x: 24,
        size_z: 24,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 0.0,
    };
    let mut w = VoxelWorld::generate(test_registry(), &cfg);
    let initial = w.solid_count();
    let mut total_removed = 0usize;
    for cy in [8.5_f32, 5.5, 2.5] {
        let before = w.solid_count();
        let removed = w.explode(Vec3::new(12.5, cy, 12.5), 5.0);
        assert!(!removed.is_empty());
        assert!(removed.iter().all(|p| p.y > 0));
        assert_eq!(before - w.solid_count(), removed.len());
        total_removed += removed.len();
    }
    assert_eq!(initial - w.solid_count(), total_removed);
    assert_eq!(w.get_block(IVec3::new(12, 0, 12)).0, block_ids::STONE);
    assert_eq!(w.get_block(IVec3::new(12, -1, 12)), BlockId::AIR);
    assert_eq!(w.surface_top(12, 12, 63), Some(1.0));
    assert_eq!(TerrainQuery::surface_height(&w, 12, 12), Some(1.0));

    let nav = w.nav_heights(0, 0, 24, 24, 1, 63);
    assert_eq!(nav.len(), 24 * 24);
    assert!(nav.iter().all(|h| h.is_some()));
    assert_eq!(w.nav_heights(12, 12, 1, 1, 1, 63), vec![Some(1.0)]);
}

#[test]
fn explosion_blast_resistance_boundary_uses_le_semantics() {
    let mut w = VoxelWorld::new(test_registry());
    let brick_pos = IVec3::new(0, 10, 0);
    let stone_pos = IVec3::new(100, 10, 0);
    let wood_pos = IVec3::new(-100, 10, 0);
    let grass_pos = IVec3::new(0, 10, 100);
    assert!(w.set_block(brick_pos, block(block_ids::BRICK)));
    assert!(w.set_block(stone_pos, block(block_ids::STONE)));
    assert!(w.set_block(wood_pos, block(block_ids::WOOD)));
    assert!(w.set_block(grass_pos, block(block_ids::GRASS)));

    let center = |p: IVec3| Vec3::new(p.x as f32 + 0.5, p.y as f32 + 0.5, p.z as f32 + 0.5);

    // brick resistance = 5.0
    let r = w.explode(center(brick_pos), 4.9);
    assert!(!r.contains(&brick_pos));
    assert_eq!(w.get_block(brick_pos).0, block_ids::BRICK);
    let r = w.explode(center(brick_pos), 5.0);
    assert!(r.contains(&brick_pos));
    assert_eq!(w.get_block(brick_pos), BlockId::AIR);

    // stone resistance = 4.0
    let r = w.explode(center(stone_pos), 3.9);
    assert!(!r.contains(&stone_pos));
    assert_eq!(w.get_block(stone_pos).0, block_ids::STONE);
    let r = w.explode(center(stone_pos), 4.0);
    assert!(r.contains(&stone_pos));
    assert_eq!(w.get_block(stone_pos), BlockId::AIR);

    // wood resistance = 2.0
    let r = w.explode(center(wood_pos), 1.9);
    assert!(!r.contains(&wood_pos));
    let r = w.explode(center(wood_pos), 2.0);
    assert!(r.contains(&wood_pos));

    // grass resistance = 1.0
    let r = w.explode(center(grass_pos), 0.9);
    assert!(!r.contains(&grass_pos));
    assert_eq!(w.get_block(grass_pos).0, block_ids::GRASS);
    let r = w.explode(center(grass_pos), 1.0);
    assert!(r.contains(&grass_pos));
    assert_eq!(w.get_block(grass_pos), BlockId::AIR);

    let reg = test_registry();
    assert_eq!(
        reg.get(block(block_ids::BRICK)).unwrap().blast_resistance,
        5.0
    );
    assert_eq!(
        reg.get(block(block_ids::STONE)).unwrap().blast_resistance,
        4.0
    );
    assert_eq!(
        reg.get(block(block_ids::WOOD)).unwrap().blast_resistance,
        2.0
    );
    assert_eq!(
        reg.get(block(block_ids::GRASS)).unwrap().blast_resistance,
        1.0
    );
}

#[test]
fn raycast_robustness_and_distance_boundaries() {
    let mut w = VoxelWorld::new(test_registry());
    let stone_pos = IVec3::new(5, 5, 5);
    assert!(w.set_block(stone_pos, block(block_ids::STONE)));
    let origin = Vec3::new(0.5, 5.5, 5.5);

    // Huge / invalid inputs must reject quickly rather than spin.
    assert!(
        w.raycast(Vec3::new(1.0e30, 5.5, 5.5), Vec3::NEG_X, 1.0e30)
            .is_none()
    );
    assert!(
        w.raycast(Vec3::new(1.0e9, 5.5, 5.5), Vec3::NEG_X, 1.0)
            .is_none()
    );
    assert!(
        w.raycast(Vec3::new(1.0e20, 1.0e20, 1.0e20), Vec3::X, 10.0)
            .is_none()
    );
    assert!(w.raycast(origin, Vec3::X, f32::INFINITY).is_none());
    assert!(
        w.raycast(origin, Vec3::new(f32::INFINITY, 0.0, 0.0), 10.0)
            .is_none()
    );
    // Huge max_distance with a miss still exits at the world AABB.
    assert!(
        w.raycast(Vec3::new(0.5, 5.5, 5.5), Vec3::NEG_Y, f32::MAX)
            .is_none()
    );

    // max_distance = 0: only a start inside solid is a hit.
    assert!(w.raycast(origin, Vec3::X, 0.0).is_none());
    let inside0 = w
        .raycast(Vec3::new(5.5, 5.5, 5.5), Vec3::X, 0.0)
        .expect("inside solid at distance 0");
    assert_eq!(inside0.distance, 0.0);

    // Hit distance exactly equal vs slightly exceeding max_distance.
    let hit = w.raycast(origin, Vec3::X, 10.0).expect("+X hit");
    assert!((hit.distance - 4.5).abs() < 1e-4);
    assert!(w.raycast(origin, Vec3::X, hit.distance - 1e-6).is_none());
    assert!(w.raycast(origin, Vec3::X, hit.distance - 1e-3).is_none());
    let equal = w
        .raycast(origin, Vec3::X, hit.distance)
        .expect("distance equal to max_distance hits");
    assert_eq!(equal.distance, hit.distance);
    assert_eq!(equal.point, hit.point);
    assert_eq!(equal.normal, hit.normal);
    assert_eq!(equal.block, hit.block);
    let more = w
        .raycast(origin, Vec3::X, hit.distance + 1e-3)
        .expect("max_distance above hit distance hits");
    assert_eq!(more.distance, hit.distance);
    assert_eq!(more.point, hit.point);

    // Negative direction with tight max_distance boundary.
    let neg_origin = Vec3::new(10.5, 5.5, 5.5);
    let neg_hit = w
        .raycast(neg_origin, Vec3::NEG_X, 4.5)
        .expect("-X boundary hit");
    assert!((neg_hit.distance - 4.5).abs() < 1e-4);
    assert_eq!(neg_hit.normal, Vec3::new(1.0, 0.0, 0.0));
    assert!(w.raycast(neg_origin, Vec3::NEG_X, 4.4999).is_none());

    // Starting exactly on the block boundary moving into the block.
    let boundary_hit = w
        .raycast(Vec3::new(6.0, 5.5, 5.5), Vec3::NEG_X, 1.0)
        .expect("boundary hit at distance 0");
    assert_eq!(boundary_hit.distance, 0.0);
    assert_eq!(boundary_hit.normal, Vec3::new(1.0, 0.0, 0.0));
    assert_eq!(boundary_hit.block, block_ids::STONE);
}

#[test]
fn surface_top_and_surface_height_stay_consistent() {
    let cfg = WorldGenConfig {
        seed: 5,
        size_x: 8,
        size_z: 8,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 0.0,
    };
    let mut w = VoxelWorld::generate(test_registry(), &cfg);
    let x = 3;
    let z = 4;
    assert_eq!(w.surface_top(x, z, 31), Some(9.0));
    assert_eq!(w.surface_top(x, z, 7), Some(8.0));
    assert_eq!(TerrainQuery::surface_height(&w, x, z), Some(9.0));

    // Add above the existing column.
    assert!(w.set_block(IVec3::new(x, 20, z), block(block_ids::STONE)));
    assert_eq!(w.surface_top(x, z, 63), Some(21.0));
    assert_eq!(w.surface_top(x, z, 19), Some(9.0));
    assert_eq!(TerrainQuery::surface_height(&w, x, z), Some(21.0));
    // Remove the added top.
    assert!(w.set_block(IVec3::new(x, 20, z), BlockId::AIR));
    assert_eq!(w.surface_top(x, z, 63), Some(9.0));
    assert_eq!(TerrainQuery::surface_height(&w, x, z), Some(9.0));
    // Remove the surface block.
    assert!(w.set_block(IVec3::new(x, 8, z), BlockId::AIR));
    assert_eq!(w.surface_top(x, z, 63), Some(8.0));
    assert_eq!(TerrainQuery::surface_height(&w, x, z), Some(8.0));

    // Negative-y writes on an existing column do not change the surface.
    assert!(w.set_block(IVec3::new(x, -2, z), block(block_ids::STONE)));
    assert_eq!(w.surface_top(x, z, 63), Some(8.0));
    assert_eq!(TerrainQuery::surface_height(&w, x, z), Some(8.0));

    // A brand-new column with only negative-y blocks has no surface.
    let nx = -5;
    let nz = -7;
    assert_eq!(w.surface_top(nx, nz, 63), None);
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), None);
    assert!(w.set_block(IVec3::new(nx, -3, nz), block(block_ids::WOOD)));
    assert_eq!(w.get_block(IVec3::new(nx, -3, nz)).0, block_ids::WOOD);
    assert_eq!(w.surface_top(nx, nz, 63), None);
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), None);

    assert!(w.set_block(IVec3::new(nx, 2, nz), block(block_ids::STONE)));
    assert_eq!(w.surface_top(nx, nz, 63), Some(3.0));
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), Some(3.0));
    assert!(w.set_block(IVec3::new(nx, -1, nz), block(block_ids::DIRT)));
    assert_eq!(w.surface_top(nx, nz, 63), Some(3.0));
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), Some(3.0));
    assert!(w.set_block(IVec3::new(nx, 5, nz), block(block_ids::STONE)));
    assert_eq!(w.surface_top(nx, nz, 63), Some(6.0));
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), Some(6.0));
    assert!(w.set_block(IVec3::new(nx, 5, nz), BlockId::AIR));
    assert_eq!(w.surface_top(nx, nz, 63), Some(3.0));
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), Some(3.0));
    // Removing the only non-negative block leaves only negative-y blocks.
    assert!(w.set_block(IVec3::new(nx, 2, nz), BlockId::AIR));
    assert_eq!(w.surface_top(nx, nz, 63), None);
    assert_eq!(TerrainQuery::surface_height(&w, nx, nz), None);

    // Fully removing a generated column down through y = 0 also yields None.
    for y in 0..=8 {
        w.set_block(IVec3::new(x, y, z), BlockId::AIR);
    }
    assert_eq!(w.surface_top(x, z, 63), None);
    assert_eq!(TerrainQuery::surface_height(&w, x, z), None);
}

#[test]
fn set_block_rejects_unregistered_ids() {
    let mut w = VoxelWorld::new(test_registry());
    let bad = BlockId(999);
    assert!(!w.set_block(IVec3::new(0, 0, 0), bad));
    assert_eq!(w.get_block(IVec3::new(0, 0, 0)), BlockId::AIR);
    assert_eq!(w.solid_count(), 0);
    assert_eq!(w.chunk_count(), 0);
    assert!(w.take_dirty_chunks().is_empty());

    let pos = IVec3::new(1, 1, 1);
    assert!(w.set_block(pos, block(block_ids::STONE)));
    w.take_dirty_chunks();
    assert!(!w.set_block(pos, bad));
    assert_eq!(w.get_block(pos).0, block_ids::STONE);
    assert_eq!(w.solid_count(), 1);
    assert!(w.take_dirty_chunks().is_empty());
}

#[test]
fn large_world_generation_and_meshing_smoke() {
    let cfg = WorldGenConfig::default();
    let w = VoxelWorld::generate(test_registry(), &cfg);
    assert!(w.solid_count() > 400_000);
    assert!(w.chunk_count() > 0);
    let chunks: Vec<IVec3> = {
        let mut v: Vec<IVec3> = w.chunks.keys().copied().collect();
        v.sort_by_key(|p| (p.x, p.y, p.z));
        v
    };
    let mut total_tris = 0usize;
    for cpos in chunks {
        let mesh = mesh_chunk(&w, cpos);
        assert_eq!(mesh.positions.len(), mesh.normals.len());
        assert_eq!(mesh.positions.len(), mesh.colors.len());
        assert_eq!(mesh.indices.len() % 3, 0);
        total_tris += mesh.indices.len() / 3;
    }
    assert!(total_tris > 0);
}

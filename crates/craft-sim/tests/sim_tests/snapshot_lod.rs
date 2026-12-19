//! craft-sim 集成测试子模块：snapshot_lod。

use super::common::*;

#[test]
fn simulation_lod_quotas_assign_deterministic_strides_and_preserve_speed() {
    let grid = flat_grid();
    let cfg = SimConfig {
        l0_quota: 20,
        l1_quota: 20,
        separation_strength: 0.0,
        ..SimConfig::default()
    };
    let mut w = SimWorld::new(grid, cfg);
    let terrain = MockTerrain::flat();
    for i in 0..4 {
        let x = 10.0 + i as f32 * 10.0;
        let sq = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(x, 15.0),
            20,
            Formation::Column,
        );
        w.issue_squad_order(sq, Order::AttackMove { target: Vec2::new(x, 35.0) });
    }
    assert_eq!(
        w.sim_lod_counts(),
        [80, 0, 0],
        "default before assignment is L0"
    );
    w.assign_simulation_lod();
    let counts = w.sim_lod_counts();
    assert_eq!(counts, [20, 20, 40], "round-robin tiers: {counts:?}");
    assert!(counts[0] <= 20, "L0 quota respected: {counts:?}");
    assert!(counts[1] <= 20, "L1 quota respected: {counts:?}");
    assert!(counts[2] > 0, "overflow units downgrade to L2: {counts:?}");
    assert_eq!(counts.iter().sum::<usize>(), 80);

    // L1/L2 错峰降频后仍以等价速度推进：运行 120 tick 后三层移动距离应接近。
    let start: Vec<Vec3> = (0..w.unit_count())
        .map(|i| w.unit_position(UnitId(i as u32)).unwrap())
        .collect();
    for _ in 0..120 {
        w.tick(&terrain);
    }
    let mut moved = [0.0f32; 3];
    let mut counts_seen = [0.0f32; 3];
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    for s in &snap {
        let start_pos = start[s.id.0 as usize];
        let d = ((s.pos.x - start_pos.x).powi(2) + (s.pos.z - start_pos.z).powi(2)).sqrt();
        let tier = match s.id.0 {
            0..20 => 0,
            20..40 => 1,
            _ => 2,
        };
        moved[tier] += d;
        counts_seen[tier] += 1.0;
    }
    let avg: Vec<f32> = (0..3)
        .map(|t| moved[t] / counts_seen[t].max(1.0))
        .collect();
    for (tier, &d) in avg.iter().enumerate() {
        let ratio = d / avg[0].max(0.001);
        assert!(
            ratio > 0.9 && ratio < 1.1,
            "LOD tier {tier} movement should match L0 (avg={avg:?})"
        );
    }
}

#[test]
fn l2_authoritative_snapshot_steps_only_on_lod_boundaries() {
    let cfg = SimConfig {
        l0_quota: 0,
        l1_quota: 0,
        separation_strength: 0.0,
        ..SimConfig::default()
    };
    let mut w = SimWorld::new(flat_grid(), cfg);
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(32.0, 10.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(
        sq,
        Order::Move {
            target: Vec2::new(32.0, 60.0),
        },
    );
    w.assign_simulation_lod();
    assert_eq!(w.sim_lod_counts(), [0, 0, 1], "unit must be L2");
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert_eq!(snap[0].lod_stride, 4, "权威快照应携带 LOD 元数据");
    let mut prev_z = snap[0].pos.z;
    let mut moved_steps = 0usize;
    for _ in 0..28 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        let authoritative = w.unit_position(snap[0].id).unwrap();
        assert_eq!(snap[0].pos, authoritative, "模拟快照应输出权威位置");
        let z = snap[0].pos.z;
        if (z - prev_z).abs() > 1e-6 {
            moved_steps += 1;
        }
        prev_z = z;
    }
    // 模拟层不再做每 tick 平滑：L2 单位只在每 4 tick 的更新边界推进，渲染平滑由投影层负责。
    assert!(
        moved_steps <= 8,
        "L2 权威快照应仅按 stride 边界更新，不应每 tick 平滑: moved_steps={moved_steps}"
    );
    assert!(moved_steps >= 5, "L2 单位仍应正常推进: moved_steps={moved_steps}");
}

#[test]
fn l2_unit_routes_around_wall_gap() {
    let cfg = SimConfig {
        l0_quota: 0,
        l1_quota: 0,
        ..SimConfig::default()
    };
    let mut w = SimWorld::new(wall_gap_grid(), cfg);
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(8.0, 10.0),
        1,
        Formation::Line,
    );
    let blue = w.squad_members(sq)[0];
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0));
    w.issue_order(&[enemy], Order::Hold);
    w.assign_simulation_lod();
    assert_eq!(w.sim_lod_counts(), [1, 0, 1], "squad member must be L2");
    let mut max_z = 10.0f32;
    let mut max_x = 8.0f32;
    for _ in 0..1400 {
        w.tick(&terrain);
        if let Some(p) = w.unit_position(blue) {
            max_z = max_z.max(p.z);
            max_x = max_x.max(p.x);
        }
    }
    assert!(
        max_z > 23.0 && max_x > 15.5,
        "L2 pursuit must route around wall gap: max_z={max_z}, max_x={max_x}"
    );
}

#[test]
fn l2_cavalry_large_step_moves_straight_without_cross_cell_drift() {
    let cfg = SimConfig {
        l0_quota: 0,
        l1_quota: 0,
        separation_strength: 0.0,
        ..SimConfig::default()
    };
    let mut w = SimWorld::new(flat_grid(), cfg);
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(32.0, 10.0),
        1,
        Formation::Line,
    );
    let cav = w.squad_members(sq)[0];
    w.issue_squad_order(
        sq,
        Order::Move {
            target: Vec2::new(32.0, 55.0),
        },
    );
    w.assign_simulation_lod();
    assert_eq!(w.sim_lod_counts(), [0, 0, 1], "cavalry squad must be L2");
    let start = w.unit_position(cav).unwrap();
    run_ticks(&mut w, &terrain, 64);
    let end = w.unit_position(cav).unwrap();
    assert!(
        end.z - start.z > 8.0,
        "L2 cavalry should keep most of its speed: start={start:?} end={end:?}"
    );
    assert!(
        (end.x - start.x).abs() < 0.6,
        "L2 cavalry must not drift sideways on cross-cell steps: start={start:?} end={end:?}"
    );
}

//! craft-sim 集成测试子模块：determinism。

use super::common::*;

#[test]
fn determinism_same_construction_and_orders_same_result() {
    let a = deterministic_run(0x1234_5678);
    let b = deterministic_run(0x1234_5678);
    assert_eq!(a.len(), b.len());
    for (tick, (x, y)) in a.iter().zip(b.iter()).enumerate() {
        assert_eq!(x, y, "state mismatch at tick {tick}");
    }
    // 默认 new 也使用内部固定种子，可复现。
    let mut w1 = flat_world();
    let mut w2 = flat_world();
    let terrain = MockTerrain::flat();
    let run = |w: &mut SimWorld| {
        let s = w.spawn_squad(
            UnitKind::Archer,
            TeamId(0),
            Vec2::new(10.0, 10.0),
            3,
            Formation::Line,
        );
        let t = w.spawn_squad(
            UnitKind::Cannon,
            TeamId(1),
            Vec2::new(30.0, 10.0),
            1,
            Formation::Line,
        );
        w.issue_squad_order(
            s,
            Order::AttackMove {
                target: Vec2::new(30.0, 10.0),
            },
        );
        w.issue_squad_order(t, Order::Hold);
        for _ in 0..30 {
            w.tick(&terrain);
        }
        let mut snap = Vec::new();
        w.units_snapshot(&mut snap);
        let mut ev = Vec::new();
        w.drain_events(&mut ev);
        (snap, ev)
    };
    let ra = run(&mut w1);
    let rb = run(&mut w2);
    assert_eq!(ra, rb);
}

#[test]
fn edge_cases_are_safe_and_do_not_panic() {
    let terrain = MockTerrain::flat();

    // 空世界 tick / 快照 / 事件。
    let mut w = flat_world();
    for _ in 0..3 {
        w.tick(&terrain);
    }
    let mut events = Vec::new();
    w.drain_events(&mut events);
    assert!(events.is_empty());
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert!(snap.is_empty());
    let mut psnap = Vec::new();
    w.projectiles_snapshot(&mut psnap);
    assert!(psnap.is_empty());
    assert_eq!(w.unit_count(), 0);
    assert_eq!(w.squad_count(), 0);
    assert_eq!(w.projectile_count(), 0);

    // 无效 id / 空选择。
    w.issue_order(
        &[UnitId(42)],
        Order::Move {
            target: Vec2::new(1.0, 1.0),
        },
    );
    w.issue_order(&[], Order::Stop);
    w.issue_squad_order(SquadId(9), Order::Hold);
    assert!(w.squad_of(UnitId(0)).is_none());
    assert!(w.unit_position(UnitId(0)).is_none());
    assert!(w.squad_members(SquadId(0)).is_empty());
    assert_eq!(w.team_stats(TeamId(5)), TeamStats::default());

    // 空小队、网格外生成、NaN 坐标生成。
    let empty_sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(5.0, 5.0),
        0,
        Formation::Line,
    );
    assert!(w.squad_members(empty_sq).is_empty());
    assert_eq!(w.squad_count(), 1);
    let out_id = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(-50.0, 200.0));
    assert!(w.unit_position(out_id).unwrap().is_finite());
    let nan_id = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(f32::NAN, f32::NAN));
    assert!(w.unit_position(nan_id).unwrap().is_finite());

    // 无效 AttackTarget / 自身目标 / 已死亡目标。
    let alive = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(10.0, 10.0));
    w.issue_order(
        &[alive],
        Order::AttackTarget {
            target: UnitId(9999),
        },
    );
    run_ticks(&mut w, &terrain, 10);
    w.issue_order(&[alive], Order::AttackTarget { target: alive });
    run_ticks(&mut w, &terrain, 5);
    w.issue_order(&[alive], Order::SetFormation(Formation::Square));
    w.issue_order(&[alive], Order::SetStance(Stance::Defensive));
    w.issue_order(&[alive], Order::Stop);
    w.issue_order(&[alive], Order::Stop);
    run_ticks(&mut w, &terrain, 5);
    w.drain_events(&mut events);
    let mut snap2 = Vec::new();
    w.units_snapshot(&mut snap2);
    assert!(
        snap2
            .iter()
            .all(|s| s.pos.is_finite() && s.hp_ratio.is_finite())
    );

    // 异常配置：tick_hz=0、负重力、零分离、零弹丸存活时间。
    let weird = SimConfig {
        tick_hz: 0,
        gravity: -1.0,
        separation_strength: 0.0,
        max_projectile_time: 0.0,
        l0_quota: u32::MAX,
        l1_quota: u32::MAX,
        fire_friendly_fire: false,
        max_fire_patches: 256,
        parallel_workers: None,
    };
    let mut w2 = SimWorld::new(flat_grid(), weird);
    w2.spawn_squad(
        UnitKind::Cannon,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        2,
        Formation::Square,
    );
    let enemy = w2.spawn_squad(
        UnitKind::Archer,
        TeamId(1),
        Vec2::new(20.0, 10.0),
        2,
        Formation::Line,
    );
    w2.issue_squad_order(enemy, Order::Hold);
    for _ in 0..5 {
        w2.tick(&terrain);
    }
    let mut snap3 = Vec::new();
    w2.units_snapshot(&mut snap3);
    assert!(
        snap3
            .iter()
            .all(|s| s.pos.is_finite() && s.hp_ratio.is_finite())
    );
    assert!(w2.projectile_count() <= 64);

    // 替换导航网格后单位位于不可通行区域。
    let mut w3 = flat_world();
    let id = w3.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(5.0, 5.0));
    let mut heights = vec![Some(0.0); GRID * GRID];
    heights[5 * GRID + 5] = None;
    let grid2 = NavGrid::from_surface_heights(GRID, GRID, 1.0, Vec2::ZERO, 1.0, heights);
    w3.set_nav_grid(grid2);
    w3.issue_order(
        &[id],
        Order::Move {
            target: Vec2::new(20.0, 20.0),
        },
    );
    run_ticks(&mut w3, &terrain, 20);
    let p = w3.unit_position(id).unwrap();
    assert!(p.is_finite());
    let mut ev = Vec::new();
    w3.drain_events(&mut ev);
    let mut ev2 = Vec::new();
    w3.drain_events(&mut ev2);
    assert!(ev2.is_empty());

    // 重复调用 issue_order/issue_squad_order/快照覆盖写入不累积。
    let mut w4 = flat_world();
    let sq = w4.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(15.0, 15.0),
        3,
        Formation::Wedge,
    );
    for _ in 0..5 {
        w4.issue_squad_order(
            sq,
            Order::Move {
                target: Vec2::new(18.0, 15.0),
            },
        );
        w4.tick(&terrain);
    }
    let mut s4 = Vec::new();
    w4.units_snapshot(&mut s4);
    assert_eq!(s4.len(), 3);
    let mut s4b = Vec::new();
    w4.units_snapshot(&mut s4b);
    assert_eq!(s4, s4b);
}

#[test]
fn parallel_separation_pool_path_is_deterministic() {
    let run = || {
        let mut world = flat_world();
        let terrain = MockTerrain::flat();
        for idx in 0..8_200usize {
            let x = 2.0 + (idx % 128) as f32 * 0.45;
            let z = 2.0 + (idx / 128) as f32 * 0.45;
            world.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(x, z));
        }
        for _ in 0..2 {
            world.tick(&terrain);
        }
        let mut snap = Vec::new();
        world.units_snapshot(&mut snap);
        snap
    };
    let a = run();
    let b = run();
    assert_eq!(a.len(), 8_200);
    assert_eq!(a, b);
}

#[test]
fn stage_profiling_records_finite_samples_without_changing_simulation() {
    let terrain = MockTerrain::flat();
    let mut plain = flat_world();
    let mut profiled = flat_world();
    profiled.set_stage_profiling(true);
    for world in [&mut plain, &mut profiled] {
        let a = world.spawn_squad(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(16.0, 20.0),
            8,
            Formation::Line,
        );
        let b = world.spawn_squad(
            UnitKind::Cavalry,
            TeamId(1),
            Vec2::new(24.0, 20.0),
            6,
            Formation::Line,
        );
        world.issue_squad_order(
            a,
            Order::AttackMove {
                target: Vec2::new(24.0, 20.0),
            },
        );
        world.issue_squad_order(
            b,
            Order::AttackMove {
                target: Vec2::new(16.0, 20.0),
            },
        );
    }
    for _ in 0..40 {
        plain.tick(&terrain);
        profiled.tick(&terrain);
    }
    let samples = profiled.stage_samples();
    assert_eq!(samples.len(), 40, "每个有效 tick 应记录一条分阶段样本");
    for sample in samples {
        for value in [
            sample.ai_ms,
            sample.acquire_ms,
            sample.movement_ms,
            sample.separation_ms,
            sample.combat_ms,
            sample.projectile_ms,
        ] {
            assert!(value.is_finite() && value >= 0.0, "阶段耗时非法: {value}");
        }
    }
    let mut plain_units = Vec::new();
    let mut profiled_units = Vec::new();
    plain.units_snapshot(&mut plain_units);
    profiled.units_snapshot(&mut profiled_units);
    assert_eq!(plain_units, profiled_units, "阶段计时不得改变模拟结果");
    let mut plain_proj = Vec::new();
    let mut profiled_proj = Vec::new();
    plain.projectiles_snapshot(&mut plain_proj);
    profiled.projectiles_snapshot(&mut profiled_proj);
    assert_eq!(plain_proj, profiled_proj);
    assert_eq!(plain.all_team_stats(), profiled.all_team_stats());
    profiled.set_stage_profiling(false);
    assert!(profiled.stage_samples().is_empty());
}

#[test]
fn parallel_movement_is_deterministic_across_worker_counts() {
    use craft_nav::NavGrid;
    use std::collections::BTreeSet;

    fn build(workers: usize) -> SimWorld {
        let grid = 256usize;
        let nav = NavGrid::from_surface_heights(
            grid,
            grid,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); grid * grid],
        );
        let cfg = SimConfig {
            parallel_workers: Some(workers),
            ..SimConfig::default()
        };
        let mut world = SimWorld::with_seed(nav, cfg, 0x0068_5EED);
        let mut team0 = Vec::with_capacity(8_300);
        let mut team1 = Vec::with_capacity(8_300);
        for i in 0..8_300usize {
            let x = 4.0 + (i % 91) as f32 * 1.2;
            let z = 4.0 + (i / 91) as f32 * 1.2;
            team0.push(world.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(x, z)));
            team1.push(world.spawn_unit(
                UnitKind::Archer,
                TeamId(1),
                Vec2::new(x + 130.0, z + 130.0),
            ));
        }
        let team0_set: BTreeSet<UnitId> = team0.into_iter().collect();
        let team1_set: BTreeSet<UnitId> = team1.into_iter().collect();
        let team0_ids: Vec<UnitId> = team0_set.into_iter().collect();
        let team1_ids: Vec<UnitId> = team1_set.into_iter().collect();
        world.issue_order(
            &team0_ids,
            Order::AttackMove {
                target: Vec2::new(190.0, 190.0),
            },
        );
        world.issue_order(
            &team1_ids,
            Order::AttackMove {
                target: Vec2::new(60.0, 60.0),
            },
        );
        world
    }

    let run = |workers: usize| {
        let mut world = build(workers);
        assert_eq!(world.parallel_workers(), workers);
        let terrain = MockTerrain::flat();
        for _ in 0..3 {
            world.tick(&terrain);
        }
        let mut snap = Vec::new();
        world.units_snapshot(&mut snap);
        snap
    };
    let baseline = run(1);
    assert_eq!(baseline.len(), 16_600);
    for workers in [2usize, 4, 8] {
        assert_eq!(run(workers), baseline, "workers={workers} 结果必须一致");
    }
    assert_eq!(run(4), baseline, "同 worker 数重复运行必须一致");
}

#[test]
fn drain_events_clears_reused_output_buffer() {
    let mut world = flat_world();
    let mut out = vec![SimEvent::UnitDied {
        id: UnitId(999),
        team: TeamId(1),
        kind: UnitKind::Swordsman,
        pos: Vec3::ZERO,
    }];
    world.drain_events(&mut out);
    assert!(
        out.is_empty(),
        "drain_events must clear stale events in a recycled output buffer"
    );
    // No new events this tick: a second drain must also leave the buffer empty.
    world.drain_events(&mut out);
    assert!(out.is_empty());
}

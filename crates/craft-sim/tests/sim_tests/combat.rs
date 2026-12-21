//! craft-sim 集成测试子模块：combat。

use super::common::*;

#[test]
fn chase_orders_route_around_wall_gap() {
    for kind in [
        WallEncounter::AutoChase,
        WallEncounter::AttackMove,
        WallEncounter::AttackTarget,
        WallEncounter::Charge,
    ] {
        let (max_z, damaged) = run_wall_encounter(kind);
        assert!(
            max_z > 23.0,
            "{kind:?}: unit should route around wall gap via z>=24, max_z={max_z}"
        );
        assert!(damaged, "unit should reach and engage enemy after routing");
    }
}

#[test]
fn unreachable_targets_do_not_lock_units() {
    let terrain = MockTerrain::flat();

    // Idle 自动追击不可达目标：不直线撞墙、不冻结，保持原地/不互伤。
    {
        let mut w = SimWorld::new(full_wall_grid(), SimConfig::default());
        let solo = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(8.0, 10.0));
        let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0));
        w.issue_order(&[enemy], Order::Hold);
        run_ticks(&mut w, &terrain, 240);
        let p = w.unit_position(solo).unwrap();
        assert!(
            p.x < 9.0,
            "unreachable auto-chase must not grind into wall: {p:?}"
        );
        let mut snap = Vec::new();
        w.units_snapshot(&mut snap);
        let e = snap.iter().find(|s| s.id == enemy).unwrap();
        assert_eq!(e.hp_ratio, 1.0);
    }

    // AttackTarget 不可达：停止并记录状态，不穿墙/不移动。
    {
        let mut w = SimWorld::new(full_wall_grid(), SimConfig::default());
        let sq = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(8.0, 10.0),
            1,
            Formation::Line,
        );
        let solo = w.squad_members(sq)[0];
        let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0));
        w.issue_order(&[enemy], Order::Hold);
        w.issue_squad_order(sq, Order::AttackTarget { target: enemy });
        run_ticks(&mut w, &terrain, 240);
        let p = w.unit_position(solo).unwrap();
        assert!(
            p.x < 9.0,
            "unreachable AttackTarget should stop safely: {p:?}"
        );
        let mut snap = Vec::new();
        w.units_snapshot(&mut snap);
        let s = snap.iter().find(|s| s.id == solo).unwrap();
        assert_eq!(s.state, UnitState::Idle);
        let e = snap.iter().find(|s| s.id == enemy).unwrap();
        assert_eq!(e.hp_ratio, 1.0);
    }

    // AttackMove 遇不可达敌人：释放该目标并恢复向原 dest 推进。
    {
        let mut w = SimWorld::new(full_wall_grid(), SimConfig::default());
        let sq = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(8.0, 10.0),
            1,
            Formation::Line,
        );
        let solo = w.squad_members(sq)[0];
        let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0));
        w.issue_order(&[enemy], Order::Hold);
        let dest = Vec2::new(10.0, 20.0);
        w.issue_squad_order(sq, Order::AttackMove { target: dest });
        run_ticks(&mut w, &terrain, 300);
        let p = w.unit_position(solo).unwrap();
        assert!(
            (p.x - dest.x).abs() < 1.2 && (p.z - dest.y).abs() < 1.2,
            "AttackMove should resume original dest after abandoning unreachable enemy: {p:?}"
        );
    }

    // 最近敌人不可达时应改选另一个可达敌人。
    {
        let mut w = SimWorld::new(full_wall_grid(), SimConfig::default());
        let attacker = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(8.0, 10.0));
        let unreachable = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0));
        let reachable = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(8.0, 25.0));
        for e in [unreachable, reachable] {
            w.issue_order(&[e], Order::SetStance(Stance::HoldFire));
            w.issue_order(&[e], Order::Hold);
        }
        run_ticks(&mut w, &terrain, 500);
        let mut snap = Vec::new();
        w.units_snapshot(&mut snap);
        let unreachable_snap = snap.iter().find(|s| s.id == unreachable).unwrap();
        assert_eq!(unreachable_snap.hp_ratio, 1.0);
        assert!(
            snap.iter().all(|s| s.id != reachable),
            "attacker should abandon unreachable nearest enemy and kill reachable one"
        );
        let p = w.unit_position(attacker).unwrap();
        assert!(
            p.z > 20.0,
            "attacker should have chased reachable enemy, at {p:?}"
        );
    }
}

#[test]
fn defensive_attack_move_keeps_marching_when_enemy_out_of_range() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(13.0, 10.0));
    w.issue_order(&[enemy], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[enemy], Order::Hold);
    w.issue_squad_order(sq, Order::SetStance(Stance::Defensive));
    let dest = Vec2::new(30.0, 10.0);
    w.issue_squad_order(sq, Order::AttackMove { target: dest });

    run_ticks(&mut w, &terrain, 700);
    let member = w.squad_members(sq)[0];
    let p = w.unit_position(member).unwrap();
    assert!(
        (p.x - dest.x).abs() < 1.5 && (p.z - dest.y).abs() < 1.5,
        "Defensive AttackMove must not freeze; should defeat/advance to dest, at {p:?}, enemy={:?}",
        w.team_stats(TeamId(1))
    );
    assert_eq!(w.team_stats(TeamId(1)).alive, 0);
}

#[test]
fn attack_move_does_not_freeze_behind_los_wall() {
    let terrain = MockTerrain::with_wall(14.0, 16.0, 0.0, 24.0, 6.0);
    let mut w = SimWorld::new(wall_gap_grid(), SimConfig::default());
    let sq = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(8.0, 10.0),
        1,
        Formation::Line,
    );
    let archer = w.squad_members(sq)[0];
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0));
    w.issue_order(&[enemy], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[enemy], Order::Hold);
    let start = w.unit_position(archer).unwrap();
    let dest = Vec2::new(20.0, 10.0);
    w.issue_squad_order(sq, Order::AttackMove { target: dest });

    let mut moved_far = false;
    let mut snap = Vec::new();
    for _ in 0..900 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        if let Some(s) = snap.iter().find(|s| s.id == archer)
            && xz_distance(s.pos, start) > 8.0
        {
            moved_far = true;
        }
        if w.team_stats(TeamId(1)).alive == 0 {
            break;
        }
    }
    assert!(
        moved_far,
        "archer with LOS-blocked target must continue marching/reposition, not freeze"
    );
}

#[test]
fn melee_cannot_attack_through_solid_wall() {
    let w_size = 32usize;
    let mut heights = vec![Some(0.0); w_size * w_size];
    for cz in 0..w_size {
        heights[cz * w_size + 14] = None;
    }
    let grid = NavGrid::from_surface_heights(w_size, w_size, 1.0, Vec2::ZERO, 1.0, heights);
    let mut w = SimWorld::new(grid, SimConfig::default());
    let terrain = MockTerrain::with_wall(14.0, 15.0, 0.0, 32.0, 1.0);
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(13.8, 10.0),
        1,
        Formation::Line,
    );
    let attacker = w.squad_members(sq)[0];
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(15.2, 10.0));
    w.issue_order(&[enemy], Order::Hold);
    w.issue_squad_order(sq, Order::AttackTarget { target: enemy });
    run_ticks(&mut w, &terrain, 120);
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    let a = snap.iter().find(|s| s.id == attacker).unwrap();
    let e = snap.iter().find(|s| s.id == enemy).unwrap();
    assert_eq!(a.hp_ratio, 1.0, "no damage through 1m wall");
    assert_eq!(e.hp_ratio, 1.0, "no melee damage through 1m wall");
    assert_eq!(w.team_stats(TeamId(0)).casualties, 0);
    assert_eq!(w.team_stats(TeamId(1)).casualties, 0);
}

#[test]
fn stop_does_not_auto_chase_enemies_in_vision() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let unit = w.squad_members(sq)[0];
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(16.0, 10.0));
    w.issue_order(&[enemy], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[enemy], Order::Hold);
    w.issue_squad_order(sq, Order::Stop);
    let start = w.unit_position(unit).unwrap();
    run_ticks(&mut w, &terrain, 120);
    let end = w.unit_position(unit).unwrap();
    assert!(
        xz_distance(start, end) < 0.05,
        "Stop must keep unit stationary even with enemy in vision: start={start:?} end={end:?}"
    );
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    let e = snap.iter().find(|s| s.id == enemy).unwrap();
    assert_eq!(e.hp_ratio, 1.0);
}

#[test]
fn unwalkable_unit_preserves_height_and_recovers_movement() {
    let terrain = MockTerrain::flat();
    let old_grid =
        NavGrid::from_surface_heights(32, 32, 1.0, Vec2::ZERO, 1.0, vec![Some(3.0); 32 * 32]);
    let mut w = SimWorld::new(old_grid, SimConfig::default());
    let id = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(5.5, 5.5));
    assert!((w.unit_position(id).unwrap().y - 3.0).abs() < 1e-4);

    let mut heights = vec![Some(5.0); 32 * 32];
    heights[5 * 32 + 5] = None;
    let new_grid = NavGrid::from_surface_heights(32, 32, 1.0, Vec2::ZERO, 1.0, heights);
    w.set_nav_grid(new_grid);
    let p = w.unit_position(id).unwrap();
    assert!(
        (p.y - 3.0).abs() < 1e-4,
        "set_nav_grid must preserve old y on unwalkable cell, got {}",
        p.y
    );

    w.issue_order(
        &[id],
        Order::Move {
            target: Vec2::new(12.0, 12.0),
        },
    );
    run_ticks(&mut w, &terrain, 450);
    let end = w.unit_position(id).unwrap();
    assert!(
        (end.x - 12.0).abs() < 0.3 && (end.z - 12.0).abs() < 0.3,
        "unwalkable unit should escape and move to target: {end:?}"
    );
    assert!(
        (end.y - 5.0).abs() < 1e-3,
        "y should update to new walkable surface height: {}",
        end.y
    );

    // spawn 落在不可行走格时移动到最近可行走格。
    let mut spawn_heights = vec![Some(5.0); 32 * 32];
    spawn_heights[10 * 32 + 10] = None;
    let spawn_grid = NavGrid::from_surface_heights(32, 32, 1.0, Vec2::ZERO, 1.0, spawn_heights);
    let mut w2 = SimWorld::new(spawn_grid, SimConfig::default());
    let s = w2.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(10.5, 10.5));
    let sp = w2.unit_position(s).unwrap();
    assert!(sp.is_finite());
    assert!(
        !(sp.x >= 10.0 && sp.x < 11.0 && sp.z >= 10.0 && sp.z < 11.0),
        "spawn should resolve out of unwalkable cell: {sp:?}"
    );
    assert!((sp.y - 5.0).abs() < 1e-3);
}

#[test]
fn cannon_splash_respects_height_difference() {
    let mut heights = vec![Some(0.0); GRID * GRID];
    heights[10 * GRID + 32] = Some(4.0); // 高台单元 (32,10)
    let grid = NavGrid::from_surface_heights(GRID, GRID, 1.0, Vec2::ZERO, 1.0, heights);
    let mut w = SimWorld::new(grid, SimConfig::default());
    let terrain = MockTerrain::flat();
    let _cannon = w.spawn_squad(
        UnitKind::Cannon,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let low1 = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(30.5, 10.5));
    let low2 = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(30.5, 11.5));
    let high = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(32.5, 10.5));
    assert!((w.unit_position(high).unwrap().y - 4.0).abs() < 1e-4);
    for id in [low1, low2, high] {
        w.issue_order(&[id], Order::SetStance(Stance::HoldFire));
        w.issue_order(&[id], Order::Hold);
    }
    // 只跑到第一发炮弹爆炸（避免火炮在 5s 冷却后换目标补刀高台单位）。
    for _ in 0..300 {
        w.tick(&terrain);
        if w.team_stats(TeamId(1)).casualties >= 2 {
            break;
        }
    }
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    let high_snap = snap
        .iter()
        .find(|s| s.id == high)
        .expect("high platform unit should survive");
    assert_eq!(
        high_snap.hp_ratio, 1.0,
        "splash must not hit unit on 4m high platform"
    );
    let stats = w.team_stats(TeamId(1));
    assert_eq!(
        stats.alive, 1,
        "low units should be killed by splash: {stats:?}"
    );
    assert_eq!(stats.casualties, 2);
    assert!(snap.iter().all(|s| s.id != low1 && s.id != low2));
}

#[test]
fn cannon_morale_shock_applies_once_per_squad() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let _cannon = w.spawn_squad(
        UnitKind::Cannon,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let target = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(30.0, 10.0),
        16,
        Formation::Square,
    );
    w.issue_squad_order(target, Order::SetStance(Stance::HoldFire));
    w.issue_squad_order(target, Order::Hold);
    for _ in 0..500 {
        w.tick(&terrain);
        if w.squad_morale(target).unwrap_or(1.0) < 1.0 {
            break;
        }
    }
    let morale = w.squad_morale(target).expect("target squad alive");
    assert!(
        morale > 0.7,
        "one artillery shell must not stack shock per member (morale={morale})"
    );
}

#[test]
fn cannon_morale_shock_respects_height_difference() {
    let mut heights = vec![Some(0.0); GRID * GRID];
    for z in 6..=14 {
        for x in 30..=40 {
            heights[z * GRID + x] = Some(4.0);
        }
    }
    let grid = NavGrid::from_surface_heights(GRID, GRID, 1.0, Vec2::ZERO, 1.0, heights);
    let mut w = SimWorld::new(grid, SimConfig::default());
    let terrain = MockTerrain::flat();
    let _cannon = w.spawn_squad(
        UnitKind::Cannon,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let low = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(26.0, 10.0),
        8,
        Formation::Column,
    );
    let high = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(35.0, 10.0),
        8,
        Formation::Line,
    );
    for sid in [low, high] {
        w.issue_squad_order(sid, Order::SetStance(Stance::HoldFire));
        w.issue_squad_order(sid, Order::Hold);
    }
    assert!((w.unit_position(w.squad_members(high)[0]).unwrap().y - 4.0).abs() < 1e-3);
    for _ in 0..500 {
        w.tick(&terrain);
        if w.squad_morale(low).unwrap_or(1.0) < 1.0 {
            break;
        }
    }
    let low_morale = w.squad_morale(low).expect("low squad alive");
    let high_morale = w.squad_morale(high).expect("high squad alive");
    assert!(
        low_morale < 1.0,
        "low ground squad should suffer artillery morale shock"
    );
    assert_eq!(
        high_morale, 1.0,
        "same shell must not shock squad on 4m platform"
    );
}

#[test]
fn weapon_spread_streams_are_per_unit_independent() {
    let a = collect_main_archer_volleys(false);
    let b = collect_main_archer_volleys(true);
    assert_eq!(
        a, b,
        "adding another firing unit must not change this unit's spread/shots"
    );
    assert!(
        a.iter().any(|v| !v.is_empty()),
        "main archer should fire at least one arrow"
    );
}

#[test]
fn attack_move_cleans_up_far_enemy_after_arriving() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(8.0, 10.0),
        4,
        Formation::Line,
    );
    let enemy = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(40.0, 10.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(enemy, Order::SetStance(Stance::HoldFire));
    w.issue_squad_order(enemy, Order::Hold);
    let dest = Vec2::new(10.0, 20.0);
    // 清剿集结属于 AI 接管行为，用非玩家接管指令验证。
    w.issue_squad_group_order(&[sq], Order::AttackMove { target: dest }, false);

    run_ticks(&mut w, &terrain, 2500);
    assert_eq!(
        w.team_stats(TeamId(1)).alive,
        0,
        "squad should globally clean up remaining enemy after reaching attack-move dest"
    );
}

#[test]
fn squad_routs_on_heavy_losses_and_rallies_after_calm() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        10,
        Formation::Line,
    );
    let sq1 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(24.0, 20.0),
        16,
        Formation::Line,
    );
    w.issue_squad_order(sq0, Order::AttackMove { target: Vec2::new(26.0, 20.0) });
    w.issue_squad_order(sq1, Order::AttackMove { target: Vec2::new(18.0, 20.0) });

    let routed = {
        let mut routed = None;
        for _ in 0..4000 {
            w.tick(&terrain);
            if w.squad_is_routing(sq0) == Some(true) {
                routed = Some(sq0);
                break;
            }
            if w.squad_is_routing(sq1) == Some(true) {
                routed = Some(sq1);
                break;
            }
        }
        routed.expect("heavy casualties should trigger a rout before annihilation")
    };
    let other = if routed == sq0 { sq1 } else { sq0 };
    // 让另一方停火驻守，确保溃逃方脱离威胁后有安定窗口重整。
    w.issue_squad_order(other, Order::SetStance(Stance::HoldFire));
    w.issue_squad_order(other, Order::Hold);

    let mut rallied = false;
    let mut waited = 0;
    for _ in 0..3000 {
        w.tick(&terrain);
        waited += 1;
        if w.squad_members(routed).is_empty() {
            break;
        }
        if w.squad_is_routing(routed) == Some(false) {
            rallied = true;
            break;
        }
    }
    assert!(
        rallied,
        "routed squad should rally after calm period (routed={routed:?}, waited={waited}, alive={}, routing={:?}, morale={:?}, routed_pos={:?}, other_pos={:?}, other_alive={}, other_routing={:?})",
        w.squad_members(routed).len(),
        w.squad_is_routing(routed),
        w.squad_morale(routed),
        centroid(&squad_positions(&w, routed)),
        centroid(&squad_positions(&w, other)),
        w.squad_members(other).len(),
        w.squad_is_routing(other)
    );
    let morale = w.squad_morale(routed).unwrap();
    assert!(
        morale >= 0.5,
        "rallied squad should recover morale, got {morale}"
    );
}

#[test]
fn opposing_attack_moves_resolve_after_reaching_goals() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let blue = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        6,
        Formation::Line,
    );
    let red = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(50.0, 50.0),
        6,
        Formation::Line,
    );
    // 双方均为 AI 接管小队，验证到达后的清剿集结仍能促成再接触。
    w.issue_squad_group_order(
        &[blue],
        Order::AttackMove {
            target: Vec2::new(10.0, 50.0),
        },
        false,
    );
    w.issue_squad_group_order(
        &[red],
        Order::AttackMove {
            target: Vec2::new(50.0, 10.0),
        },
        false,
    );
    run_ticks(&mut w, &terrain, 4000);
    assert!(
        w.team_stats(TeamId(0)).alive == 0 || w.team_stats(TeamId(1)).alive == 0,
        "opposing attack-move survivors should clean each other up: blue={} red={}",
        w.team_stats(TeamId(0)).alive,
        w.team_stats(TeamId(1)).alive
    );
}

#[test]
fn attack_move_marching_preserves_formation_instead_of_chasing_shared_target() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let blue = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(16.0, 8.0),
        32,
        Formation::Square,
    );
    let red = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(16.0, 56.0),
        32,
        Formation::Square,
    );
    let blue_ids = w.squad_members(blue);
    let red_ids = w.squad_members(red);
    let centroid_offsets = |w: &SimWorld, ids: &[UnitId]| -> Vec<Vec2> {
        let positions: Vec<Vec2> = ids
            .iter()
            .map(|&id| {
                let p = w.unit_position(id).expect("成员应存活");
                Vec2::new(p.x, p.z)
            })
            .collect();
        let n = positions.len().max(1) as f32;
        let mut center = Vec2::ZERO;
        for p in &positions {
            center += *p;
        }
        center /= n;
        positions.iter().map(|p| *p - center).collect()
    };
    let base_blue = centroid_offsets(&w, &blue_ids);
    let base_red = centroid_offsets(&w, &red_ids);
    w.issue_squad_order(
        blue,
        Order::AttackMove {
            target: Vec2::new(16.0, 56.0),
        },
    );
    w.issue_squad_order(
        red,
        Order::AttackMove {
            target: Vec2::new(16.0, 8.0),
        },
    );

    // 175 tick：双方已在 18m 视野内、但尚未进入 1.6m 近战接触。
    // 修复前全体成员会脱离阵型追向小队共享的同一个敌人坐标，导致阵型压缩/拉成长队。
    run_ticks(&mut w, &terrain, 175);
    let cur_blue = centroid_offsets(&w, &blue_ids);
    let cur_red = centroid_offsets(&w, &red_ids);
    let max_dev = |base: &[Vec2], cur: &[Vec2]| -> f32 {
        base.iter()
            .zip(cur)
            .map(|(a, b)| (*a - *b).length())
            .fold(0.0f32, f32::max)
    };
    let blue_dev = max_dev(&base_blue, &cur_blue);
    let red_dev = max_dev(&base_red, &cur_red);
    assert!(
        blue_dev < 0.8 && red_dev < 0.8,
        "攻击移动行军阶段应保持阵型相对站位: blue_dev={blue_dev}, red_dev={red_dev}"
    );

    // 继续推进后应正常接触并交战，而不是因为保持队形而停滞。
    run_ticks(&mut w, &terrain, 800);
    let blue_alive = w.squad_members(blue).len();
    let red_alive = w.squad_members(red).len();
    assert!(
        blue_alive < 32 || red_alive < 32,
        "保持阵型推进后仍应在接触时交战: blue={blue_alive}, red={red_alive}"
    );
}

#[test]
fn player_order_interrupts_rout_and_restores_morale() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        10,
        Formation::Line,
    );
    let sq1 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(24.0, 20.0),
        16,
        Formation::Line,
    );
    w.issue_squad_order(sq0, Order::AttackMove { target: Vec2::new(26.0, 20.0) });
    w.issue_squad_order(sq1, Order::AttackMove { target: Vec2::new(18.0, 20.0) });

    let routed = {
        let mut routed = None;
        for _ in 0..4000 {
            w.tick(&terrain);
            if w.squad_is_routing(sq0) == Some(true) {
                routed = Some(sq0);
                break;
            }
            if w.squad_is_routing(sq1) == Some(true) {
                routed = Some(sq1);
                break;
            }
        }
        routed.expect("heavy casualties should trigger a rout before annihilation")
    };
    w.issue_squad_order(routed, Order::Hold);
    assert_eq!(
        w.squad_is_routing(routed),
        Some(false),
        "player order should take over routing squad"
    );
    assert!(
        w.squad_morale(routed).unwrap() >= 0.5,
        "player order should restore base morale"
    );
}

#[test]
fn high_arc_archer_lobs_long_arrows_with_high_trajectory() {
    assert!(UnitKind::HighArcArcher.default_stats().high_arc);
    assert!(!UnitKind::Archer.default_stats().high_arc);

    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let archers = w.spawn_squad(
        UnitKind::HighArcArcher,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    let target = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 38.0),
        32,
        Formation::Square,
    );
    w.issue_squad_order(archers, Order::Hold);
    w.issue_squad_order(target, Order::Hold);

    let mut max_y = 0.0f32;
    let mut saw_long_arrow = false;
    let mut snap = Vec::new();
    for _ in 0..900 {
        w.tick(&terrain);
        w.projectiles_snapshot(&mut snap);
        for p in &snap {
            if p.kind == ProjectileKind::LongArrow {
                saw_long_arrow = true;
                max_y = max_y.max(p.pos.y);
            }
        }
    }
    assert!(saw_long_arrow, "抛射弓手应发射 LongArrow");
    // 28m 已接近 v_min 低弧段：不再是旧 28m/s 高抛根导致的 ~39m 超高抛物线。
    assert!(
        max_y > 3.5 && max_y < 12.0,
        "中距高抛箭应保持合理低弧抛物线高度: max_y={max_y}"
    );
    assert!(
        w.team_stats(TeamId(1)).casualties > 0,
        "高抛箭应能命中静止目标方阵"
    );
}

#[test]
fn archer_projectile_snapshot_carries_owner_and_launch_arc() {
    let terrain = MockTerrain::flat();
    let measure = |kind: UnitKind| -> (UnitId, UnitKind, Vec3, f32) {
        let mut w = flat_world();
        let archer = w.spawn_unit(kind, TeamId(0), Vec2::new(10.0, 10.0));
        let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(26.0, 10.0));
        w.issue_order(&[archer], Order::Hold);
        w.issue_order(&[target], Order::Hold);
        let mut psnap = Vec::new();
        for _ in 0..240 {
            w.tick(&terrain);
            w.projectiles_snapshot(&mut psnap);
            if let Some(p) = psnap.first().copied() {
                return (p.owner, p.attacker, p.velocity, p.launch_pitch);
            }
        }
        panic!("{kind:?} 应在射程内开火");
    };

    // 快照里的弹丸已受一 tick 重力影响：由 v_y + g·dt 还原初速竖直分量后反推发射仰角。
    let launch_pitch_from_velocity = |kind: UnitKind, v: Vec3| -> f32 {
        let g = 9.8 * kind.default_stats().projectile_gravity;
        let h = (v.x * v.x + v.z * v.z).sqrt();
        let vy0 = v.y + g / 32.0;
        vy0.atan2(h)
    };
    let (low_owner, low_attacker, low_v, low_launch_pitch) = measure(UnitKind::Archer);
    assert_eq!(low_attacker, UnitKind::Archer);
    let low_pitch = launch_pitch_from_velocity(low_attacker, low_v);
    assert!(low_owner.0 == 0, "弹丸快照应携带发射者 UnitId");
    assert!(
        (low_launch_pitch - low_pitch).abs() < 1e-3,
        "投射物快照应携带权威发射仰角: got={low_launch_pitch}, derived={low_pitch}"
    );
    assert!(
        low_pitch > 0.0 && low_pitch < 0.5,
        "低伸弓手实际仰角应较小: {low_pitch}"
    );

    let (high_owner, high_attacker, high_v, high_launch_pitch) = measure(UnitKind::HighArcArcher);
    assert_eq!(high_attacker, UnitKind::HighArcArcher);
    assert!(high_owner.0 == 0, "弹丸快照应携带发射者 UnitId");
    let high_pitch = launch_pitch_from_velocity(high_attacker, high_v);
    assert!(
        (high_launch_pitch - high_pitch).abs() < 1e-3,
        "投射物快照应携带权威发射仰角: got={high_launch_pitch}, derived={high_pitch}"
    );
    assert!(
        high_pitch > 0.15 && high_pitch <= std::f32::consts::FRAC_PI_4 + 0.02,
        "近距高抛弓手应用 v_min 低弧兜底且不超过 45°: {high_pitch}"
    );
    assert!(
        high_pitch > low_pitch + 0.1,
        "高抛/低伸弓手仰角应区分: high={high_pitch}, low={low_pitch}"
    );
}

#[test]
fn counter_matrix_and_armor_mitigation() {
    // “马叉弓”克制：长矛克骑兵、骑兵克弓兵、弓兵克长矛兵。
    assert_eq!(UnitKind::Spearman.counter_multiplier(UnitKind::Cavalry), 2.5);
    assert_eq!(UnitKind::Cavalry.counter_multiplier(UnitKind::Archer), 1.6);
    assert_eq!(
        UnitKind::Cavalry.counter_multiplier(UnitKind::HighArcArcher),
        1.6
    );
    assert_eq!(UnitKind::Archer.counter_multiplier(UnitKind::Spearman), 1.35);
    assert_eq!(
        UnitKind::HighArcArcher.counter_multiplier(UnitKind::Spearman),
        1.35
    );
    assert_eq!(UnitKind::Swordsman.counter_multiplier(UnitKind::Cavalry), 1.0);

    // 先乘克制倍率，再按目标护甲减伤。
    let spear_vs_cav = effective_damage(UnitKind::Spearman, UnitKind::Cavalry, 14.0, false);
    let expected = 14.0 * 2.5 * (1.0 - UnitKind::Cavalry.default_stats().melee_armor);
    assert!((spear_vs_cav - expected).abs() < 1e-4);

    let arrow_vs_spear = effective_damage(UnitKind::Archer, UnitKind::Spearman, 12.0, true);
    let expected = 12.0 * 1.35 * (1.0 - UnitKind::Spearman.default_stats().ranged_armor);
    assert!((arrow_vs_spear - expected).abs() < 1e-4);

    // 长矛兵远程护甲低于近战护甲，体现“近战反骑、怕远程”。
    let spear = UnitKind::Spearman.default_stats();
    assert!(spear.melee_armor > spear.ranged_armor);
}

#[test]
fn spearman_beats_cavalry_in_melee() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let spear = w.spawn_unit(UnitKind::Spearman, TeamId(0), Vec2::new(20.0, 20.0));
    let cav = w.spawn_unit(UnitKind::Cavalry, TeamId(1), Vec2::new(22.0, 20.0));
    w.issue_order(&[spear], Order::Hold);
    w.issue_order(
        &[cav],
        Order::AttackMove {
            target: Vec2::new(20.0, 20.0),
        },
    );
    for _ in 0..400 {
        w.tick(&terrain);
        if w.team_stats(TeamId(1)).alive == 0 {
            break;
        }
    }
    assert_eq!(
        w.team_stats(TeamId(1)).alive,
        0,
        "长矛兵应在近战中克制并击杀骑兵"
    );
    assert_eq!(w.team_stats(TeamId(0)).alive, 1, "长矛兵应存活");
}

#[test]
fn cavalry_charge_builds_speed_and_boosts_melee_damage() {
    let terrain = MockTerrain::flat();
    // 1) 持续直行积累冲锋值并显著提速：比较前 8 tick 与满冲锋后的 8 tick 位移。
    let mut w = flat_world();
    let cav = w.spawn_unit(UnitKind::Cavalry, TeamId(0), Vec2::new(10.0, 20.0));
    w.issue_order(
        &[cav],
        Order::AttackMove {
            target: Vec2::new(10.0, 100.0),
        },
    );
    let snap_pos = |w: &SimWorld| -> (Vec3, f32) {
        let mut snap = Vec::new();
        w.units_snapshot(&mut snap);
        (snap[0].pos, snap[0].charge)
    };
    run_ticks(&mut w, &terrain, 8);
    let (p_early, c_early) = snap_pos(&w);
    run_ticks(&mut w, &terrain, 32);
    let (p_mid, _) = snap_pos(&w);
    run_ticks(&mut w, &terrain, 8);
    let (p_late, c_late) = snap_pos(&w);
    let early_dist = xz_distance(Vec3::new(10.0, 0.0, 20.0), p_early);
    let late_dist = xz_distance(p_mid, p_late);
    assert!(c_late > 0.99, "持续移动应积累满冲锋值: {c_late}");
    assert!(
        late_dist > early_dist * 1.2,
        "满冲锋移速应明显高于起步: early={early_dist:.2} late={late_dist:.2} c_early={c_early:.2}"
    );

    let first_hit_loss = |cav_pos: Vec<f32>, target_pos: Vec<f32>| -> f32 {
        let mut w = flat_world();
        let mut snap = Vec::new();
        let _cav = w.spawn_unit(
            UnitKind::Cavalry,
            TeamId(0),
            Vec2::new(cav_pos[0], cav_pos[1]),
        );
        let enemy = w.spawn_unit(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(target_pos[0], target_pos[1]),
        );
        w.issue_order(&[_cav], Order::AttackMove {
            target: Vec2::new(target_pos[0], target_pos[1]),
        });
        w.issue_order(&[enemy], Order::Hold);
        for _ in 0..400 {
            w.tick(&terrain);
            w.units_snapshot(&mut snap);
            if let Some(e) = snap.iter().find(|s| s.id == enemy)
                && e.hp_ratio < 1.0
            {
                // 接敌回合包含冲撞伤害与随后的近战命中帧（前摇结束才结算），
                // 再推进若干 tick 取整回合累计伤害，避免只采到冲撞那一下。
                for _ in 0..10 {
                    w.tick(&terrain);
                }
                w.units_snapshot(&mut snap);
                let after = snap.iter().find(|s| s.id == enemy).unwrap();
                return (1.0 - after.hp_ratio) * 100.0;
            }
        }
        panic!("骑兵未能在限定时间内命中目标");
    };
    // 2) 近身静止开局（无冲锋）首击为基础伤害 20。
    let normal = first_hit_loss(vec![20.0, 20.0], vec![20.0, 21.5]);
    // 3) 冲锋接敌首击应获得满冲锋伤害加成（约 40）。
    let charged = first_hit_loss(vec![20.0, 5.0], vec![20.0, 25.0]);
    assert!(
        (normal - 20.0).abs() < 1.0,
        "无冲锋首击应为基础伤害 20，实际 {normal}"
    );
    assert!(
        charged > normal * 1.6,
        "冲锋首击应显著提高伤害: normal={normal} charged={charged}"
    );
}

#[test]
fn parallel_separation_is_deterministic() {
    let make_world = || {
        let nav = NavGrid::from_surface_heights(
            256,
            256,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 256 * 256],
        );
        let mut w = SimWorld::new(nav, SimConfig::default());
        for i in 0..8 {
            for j in 0..8 {
                w.spawn_squad(
                    UnitKind::Swordsman,
                    TeamId(0),
                    Vec2::new(20.0 + i as f32 * 12.0, 20.0 + j as f32 * 12.0),
                    128,
                    Formation::Square,
                );
            }
        }
        w
    };
    let terrain = MockTerrain::flat();
    let mut w1 = make_world();
    let mut w2 = make_world();
    run_ticks(&mut w1, &terrain, 2);
    run_ticks(&mut w2, &terrain, 2);
    let mut s1 = Vec::new();
    let mut s2 = Vec::new();
    w1.units_snapshot(&mut s1);
    w2.units_snapshot(&mut s2);
    assert_eq!(s1.len(), 8192);
    assert_eq!(s1, s2, "parallel separation must be deterministic");
}

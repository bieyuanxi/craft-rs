//! craft-sim 集成测试子模块：core。

use super::common::*;

// ---------------------------------------------------------------------------

#[test]
fn edge_formation_slots_are_not_compressed_by_movement_clamp() {
    let terrain = MockTerrain::flat();
    let mut w = SimWorld::new(
        flat_grid(),
        SimConfig {
            separation_strength: 0.0,
            ..SimConfig::default()
        },
    );
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(30.0, 30.0),
        4,
        Formation::Line,
    );
    // 目标放在距左边界 2m 的合法位置：横队槽位会横跨 x≈0.35..3.65。
    // 越界槽位只应按单位半径夹紧，而不是把 2m 内仍合法的槽位也压到同一条线上。
    w.issue_squad_order(
        sq,
        Order::Move {
            target: Vec2::new(2.0, 20.0),
        },
    );
    run_ticks(&mut w, &terrain, 400);
    let positions = squad_positions(&w, sq);
    assert_eq!(positions.len(), 4);
    let min_x = positions.iter().map(|p| p.x).fold(f32::MAX, f32::min);
    let max_x = positions.iter().map(|p| p.x).fold(f32::MIN, f32::max);
    assert!(min_x >= 0.3, "单位中心不应越出地图边界: min_x={min_x}");
    assert!(
        min_x < 1.2,
        "边缘槽位应按单位半径夹紧而非被压到 2m 内缩线: min_x={min_x}"
    );
    assert!(
        max_x > 2.8,
        "内侧合法槽位不应被压缩到边界线上: max_x={max_x}"
    );
}

#[test]
fn default_stats_are_self_consistent() {
    let sw = UnitKind::Swordsman.default_stats();
    assert_eq!(
        (
            sw.max_hp,
            sw.speed,
            sw.radius,
            sw.attack_range,
            sw.attack_damage
        ),
        (100.0, 3.2, 0.35, 1.6, 14.0)
    );
    assert_eq!((sw.attack_interval, sw.vision_range), (0.9, 18.0));
    assert_eq!(sw.projectile_speed, 0.0);

    let ar = UnitKind::Archer.default_stats();
    assert_eq!(
        (
            ar.max_hp,
            ar.speed,
            ar.radius,
            ar.attack_range,
            ar.attack_damage
        ),
        (60.0, 2.8, 0.35, 28.0, 12.0)
    );
    assert_eq!(
        (ar.projectile_speed, ar.projectile_gravity, ar.spread),
        (32.0, 1.0, 0.03)
    );
    assert_eq!((ar.splash_radius, ar.vision_range), (0.0, 42.0));

    let cav = UnitKind::Cavalry.default_stats();
    assert_eq!((cav.max_hp, cav.speed, cav.radius), (140.0, 6.0, 0.55));
    assert_eq!(
        (cav.attack_range, cav.attack_damage, cav.vision_range),
        (1.9, 20.0, 26.0)
    );
    assert_eq!(cav.projectile_speed, 0.0);

    let can = UnitKind::Cannon.default_stats();
    assert_eq!((can.max_hp, can.speed, can.radius), (80.0, 1.5, 0.6));
    assert_eq!((can.attack_range, can.attack_damage), (55.0, 60.0));
    assert_eq!((can.projectile_speed, can.projectile_gravity), (35.0, 1.0));
    assert_eq!(
        (can.spread, can.splash_radius, can.vision_range),
        (0.02, 5.0, 60.0)
    );
}

#[test]
fn spawn_squad_generates_members_spacing_and_stats() {
    let mut w = flat_world();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        8,
        Formation::Line,
    );
    assert_eq!(w.squad_count(), 1);
    assert_eq!(w.unit_count(), 8);
    assert_eq!(
        w.team_stats(TeamId(0)),
        TeamStats {
            initial: 8,
            alive: 8,
            casualties: 0
        }
    );
    assert_eq!(w.team_stats(TeamId(9)), TeamStats::default());
    assert_eq!(
        w.all_team_stats(),
        vec![(
            TeamId(0),
            TeamStats {
                initial: 8,
                alive: 8,
                casualties: 0
            }
        )]
    );

    let members = w.squad_members(sq);
    assert_eq!(members.len(), 8);
    assert!(members.windows(2).all(|p| p[0] < p[1]));
    for &id in &members {
        assert_eq!(w.squad_of(id), Some(sq));
    }

    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert_eq!(snap.len(), 8);
    for (i, s) in snap.iter().enumerate() {
        assert_eq!(s.id, UnitId(i as u32));
        assert_eq!(s.team, TeamId(0));
        assert_eq!(s.kind, UnitKind::Swordsman);
        assert!(s.pos.y.abs() < 1e-5);
        assert_eq!(s.yaw, 0.0);
        assert_eq!(s.hp_ratio, 1.0);
        assert_eq!(s.state, UnitState::Idle);
    }

    let min_gap = 2.0 * 0.35 + 0.4;
    let positions: Vec<Vec3> = members
        .iter()
        .map(|id| w.unit_position(*id).unwrap())
        .collect();
    for i in 0..positions.len() {
        for j in (i + 1)..positions.len() {
            let d = xz_distance(positions[i], positions[j]);
            assert!(d >= min_gap - 1e-4, "positions overlap: {d} < {min_gap}");
        }
    }

    // 各阵型人数与最小间距。
    for (k, formation) in [
        Formation::Line,
        Formation::Column,
        Formation::Square,
        Formation::Wedge,
        Formation::Loose,
    ]
    .into_iter()
    .enumerate()
    {
        let mut world = flat_world();
        let center = Vec2::new(20.0, 20.0);
        let s = world.spawn_squad(UnitKind::Swordsman, TeamId(0), center, 5, formation);
        assert_eq!(world.unit_count(), 5);
        assert_eq!(world.squad_count(), 1);
        let pos = squad_positions(&world, s);
        assert_eq!(pos.len(), 5, "formation idx {k}");
        for i in 0..pos.len() {
            for j in (i + 1)..pos.len() {
                let d = xz_distance(pos[i], pos[j]);
                assert!(d >= min_gap - 1e-4, "{formation:?} overlap {d}");
            }
        }
    }
}

#[test]
fn move_order_partial_selection_moves_only_selected_and_full_selection_moves_squad() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        6,
        Formation::Line,
    );
    let members = w.squad_members(sq);
    let start = squad_positions(&w, sq);
    let target = Vec2::new(25.0, 18.0);
    // 仅选中一名成员下令：只应移动该成员，不劫持整支小队。
    w.issue_order(&[members[0]], Order::Move { target });

    w.tick(&terrain);
    let after_one = squad_positions(&w, sq);
    assert!(
        xz_distance(after_one[0], start[0]) > 0.01,
        "selected unit should start moving"
    );
    for (p, s) in after_one.iter().zip(start.iter()).skip(1) {
        assert!(
            xz_distance(*p, *s) < 0.02,
            "unselected squad member should stay put: {p:?} vs {s:?}"
        );
    }

    run_ticks(&mut w, &terrain, 400);
    let end = squad_positions(&w, sq);
    let selected = end[0];
    assert!(
        xz_distance(selected, Vec3::new(target.x, 0.0, target.y)) < 0.6,
        "selected unit {selected:?} should reach target {target:?}"
    );
    for (p, s) in end.iter().zip(start.iter()).skip(1) {
        assert!(
            xz_distance(*p, *s) < 0.05,
            "unselected squad member should remain near start: {p:?} vs {s:?}"
        );
    }

    // 选中整队存活成员时，应恢复整队移动并保持阵型收敛。
    let all = w.squad_members(sq);
    let target_all = Vec2::new(24.0, 20.0);
    w.issue_order(&all, Order::Move { target: target_all });
    run_ticks(&mut w, &terrain, 400);
    let end_all = squad_positions(&w, sq);
    let center = centroid(&end_all);
    assert!(
        (center.x - target_all.x).abs() < 1.5 && (center.z - target_all.y).abs() < 1.5,
        "squad centroid {center:?} should converge to target {target_all:?}"
    );
    for (p, s) in end_all.iter().zip(end.iter()) {
        assert!(
            xz_distance(*p, *s) > 1.0,
            "all selected squad members should move toward new target"
        );
        assert!(p.x > 0.0 && p.x < GRID as f32);
        assert!(p.z > 0.0 && p.z < GRID as f32);
        assert!(p.is_finite());
    }
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert!(snap.iter().all(|s| s.state == UnitState::Idle));

    // 单单位小队可精确到达目标点。
    let sq1 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(5.0, 5.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(
        sq1,
        Order::Move {
            target: Vec2::new(15.0, 25.0),
        },
    );
    run_ticks(&mut w, &terrain, 300);
    let single = w.squad_members(sq1);
    let p = w.unit_position(single[0]).unwrap();
    assert!(
        (p.x - 15.0).abs() < 0.1 && (p.z - 25.0).abs() < 0.1,
        "single unit at {p:?}"
    );
}

#[test]
fn move_order_stays_within_walkable_grid_and_near_edge() {
    let grid =
        NavGrid::from_surface_heights(30, 30, 1.0, Vec2::ZERO, 1.0, vec![Some(0.0); 30 * 30]);
    let mut w = SimWorld::new(grid, SimConfig::default());
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        8,
        Formation::Square,
    );
    let target = Vec2::new(28.0, 28.0);
    w.issue_squad_order(sq, Order::Move { target });
    let mut snap = Vec::new();
    for _ in 0..500 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        for s in &snap {
            assert!(s.pos.is_finite());
            assert!(
                s.pos.x >= 0.0 && s.pos.x <= 30.0 && s.pos.z >= 0.0 && s.pos.z <= 30.0,
                "out of grid: {s:?}"
            );
        }
    }
    let end = squad_positions(&w, sq);
    let center = centroid(&end);
    assert!((center.x - target.x).abs() < 1.5 && (center.z - target.y).abs() < 1.5);
}

#[test]
fn move_order_routes_around_unwalkable_wall() {
    let w_size = 32usize;
    let mut heights = vec![Some(0.0); w_size * w_size];
    // 竖直墙：x 单元 14..=15，z 单元 0..24（在 z>=24 留通道）。
    for cz in 0..24usize {
        for cx in 14..=15usize {
            heights[cz * w_size + cx] = None;
        }
    }
    let grid = NavGrid::from_surface_heights(w_size, w_size, 1.0, Vec2::ZERO, 1.0, heights);
    let mut w = SimWorld::new(grid, SimConfig::default());
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(8.0, 10.0),
        1,
        Formation::Line,
    );
    let target = Vec2::new(20.0, 10.0);
    w.issue_squad_order(sq, Order::Move { target });
    let mut snap = Vec::new();
    for _ in 0..1400 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        for s in &snap {
            if let Some((cx, cz)) = w.nav_grid().world_to_cell(Vec2::new(s.pos.x, s.pos.z)) {
                assert!(
                    !(14..=15).contains(&cx) || cz >= 24,
                    "unit entered wall cell ({cx},{cz}) at {:?}",
                    s.pos
                );
            }
        }
    }
    let members = w.squad_members(sq);
    let p = w.unit_position(members[0]).unwrap();
    assert!(
        xz_distance(p, Vec3::new(target.x, 0.0, target.y)) < 1.5,
        "unit should route around wall, ended at {p:?}"
    );
}

#[test]
fn melee_combat_causes_casualties_and_unit_died_events() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        4,
        Formation::Line,
    );
    let sq1 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(24.0, 20.0),
        4,
        Formation::Line,
    );
    w.issue_squad_order(
        sq0,
        Order::AttackMove {
            target: Vec2::new(26.0, 20.0),
        },
    );
    w.issue_squad_order(
        sq1,
        Order::AttackMove {
            target: Vec2::new(18.0, 20.0),
        },
    );

    let mut died: Vec<(UnitId, TeamId, Vec3)> = Vec::new();
    let mut ticks_run = 0usize;
    let mut events = Vec::new();
    for _ in 0..2500 {
        w.tick(&terrain);
        ticks_run += 1;
        w.drain_events(&mut events);
        for e in events.iter() {
            if let SimEvent::UnitDied { id, team, pos, .. } = e {
                died.push((*id, *team, *pos));
            }
        }
        let a0 = w.team_stats(TeamId(0)).alive;
        let a1 = w.team_stats(TeamId(1)).alive;
        if a0 == 0 || a1 == 0 {
            break;
        }
    }
    let s0 = w.team_stats(TeamId(0));
    let s1 = w.team_stats(TeamId(1));
    assert!(
        s0.alive == 0 || s1.alive == 0,
        "one side should be wiped out (ticks={ticks_run}, s0={s0:?}, s1={s1:?})"
    );
    assert_eq!(s0.initial + s1.initial, 8);
    assert_eq!(s0.alive + s1.alive + s0.casualties + s1.casualties, 8);
    assert_eq!(s0.initial, s0.alive + s0.casualties);
    assert_eq!(s1.initial, s1.alive + s1.casualties);
    assert_eq!(died.len(), s0.casualties + s1.casualties);
    assert!(!died.is_empty());
    assert_eq!(w.unit_count(), s0.alive + s1.alive);

    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert_eq!(snap.len(), w.unit_count());
    assert!(
        snap.iter()
            .all(|s| s.state != UnitState::Dead && s.hp_ratio > 0.0)
    );

    for (id, team, pos) in &died {
        assert!(w.unit_position(*id).is_none());
        assert!(w.squad_of(*id).is_none());
        assert!(!w.squad_members(sq0).contains(id));
        assert!(!w.squad_members(sq1).contains(id));
        assert!(pos.is_finite() && pos.y.abs() < 1e-4);
        if *team == TeamId(0) {
            assert!(!w.squad_members(sq0).contains(id));
        }
    }
    // 剩余成员列表仅存活单位，按 id 升序。
    let m0 = w.squad_members(sq0);
    assert!(m0.windows(2).all(|p| p[0] < p[1]));
    assert_eq!(m0.len(), s0.alive);
}

#[test]
fn archer_fires_arrow_with_gravity_and_damages_enemy() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let archer_sq = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let target_sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 10.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(target_sq, Order::Hold);

    let mut psnap: Vec<ProjectileSnapshot> = Vec::new();
    let mut snap: Vec<SimSnapshot> = Vec::new();
    let mut events = Vec::new();
    let mut first_arrow: Option<ProjectileSnapshot> = None;
    let mut prev_arrow: Option<ProjectileSnapshot> = None;
    let mut gravity_seen = false;
    let mut impact_seen = false;
    let mut damage_seen = false;
    let mut saw_projectile = false;

    for _ in 0..800 {
        w.tick(&terrain);
        w.projectiles_snapshot(&mut psnap);
        if let Some(arrow) = psnap.first().copied() {
            assert_eq!(arrow.kind, ProjectileKind::Arrow);
            assert_eq!(arrow.team, TeamId(0));
            saw_projectile = true;
            if first_arrow.is_none() {
                first_arrow = Some(arrow);
                assert!(
                    arrow.pos.y > 0.8 && arrow.pos.y < 3.0,
                    "arrow starts near shooter eye height: {:?}",
                    arrow.pos
                );
            }
            if let Some(prev) = prev_arrow
                && arrow.velocity.y < prev.velocity.y - 0.1
            {
                gravity_seen = true;
            }
            prev_arrow = Some(arrow);
        } else {
            prev_arrow = None;
        }
        w.drain_events(&mut events);
        for e in events.iter() {
            if let SimEvent::Impact {
                kind: ProjectileKind::Arrow,
                ..
            } = e
            {
                impact_seen = true;
            }
        }
        w.units_snapshot(&mut snap);
        if snap.iter().any(|s| s.team == TeamId(1) && s.hp_ratio < 1.0) {
            damage_seen = true;
        }
        if impact_seen && damage_seen {
            break;
        }
    }
    assert!(saw_projectile, "archer should fire an arrow");
    assert_eq!(first_arrow.unwrap().kind, ProjectileKind::Arrow);
    assert!(
        gravity_seen,
        "arrow velocity.y should decrease under gravity"
    );
    assert!(impact_seen, "arrow should emit Impact event");
    assert!(damage_seen, "arrow should damage target");
    assert_eq!(w.team_stats(TeamId(1)).alive, 1);
    let _ = archer_sq;
}

#[test]
fn ranged_units_do_not_fire_through_terrain_wall() {
    let mut w = flat_world();
    let terrain = MockTerrain::with_wall(14.0, 15.0, 0.0, 64.0, 6.0);
    let _archer = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let target_sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 10.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(target_sq, Order::Hold);
    let mut events = Vec::new();
    for _ in 0..200 {
        w.tick(&terrain);
        assert_eq!(
            w.projectile_count(),
            0,
            "no projectile should pass terrain wall"
        );
        w.drain_events(&mut events);
        assert!(events.iter().all(|e| !matches!(e, SimEvent::Impact { .. })));
    }
    let target = w.squad_members(target_sq);
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    let t = snap.iter().find(|s| s.id == target[0]).unwrap();
    assert_eq!(t.hp_ratio, 1.0);
}

#[test]
fn cannon_splash_damages_multiple_enemies_and_emits_explosion() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let _cannon = w.spawn_squad(
        UnitKind::Cannon,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let enemy_sq = w.spawn_squad(
        UnitKind::Archer,
        TeamId(1),
        Vec2::new(31.0, 10.0),
        3,
        Formation::Line,
    );
    w.issue_squad_order(enemy_sq, Order::SetStance(Stance::HoldFire));
    w.issue_squad_order(enemy_sq, Order::Hold);

    assert_eq!(w.team_stats(TeamId(1)).initial, 3);
    let mut saw_shell = false;
    let mut saw_explosion = false;
    let mut saw_shell_impact = false;
    let mut saw_any_damage = false;
    let mut events = Vec::new();
    let mut snap = Vec::new();
    let mut explosion_radius = 0.0f32;
    for _ in 0..400 {
        w.tick(&terrain);
        let mut psnap = Vec::new();
        w.projectiles_snapshot(&mut psnap);
        if psnap.iter().any(|p| p.kind == ProjectileKind::Shell) {
            saw_shell = true;
        }
        w.drain_events(&mut events);
        for e in events.iter() {
            match e {
                SimEvent::Impact {
                    kind: ProjectileKind::Shell,
                    ..
                } => saw_shell_impact = true,
                SimEvent::Explosion { radius, .. } => {
                    saw_explosion = true;
                    explosion_radius = *radius;
                }
                _ => {}
            }
        }
        w.units_snapshot(&mut snap);
        if snap.iter().any(|s| s.team == TeamId(1) && s.hp_ratio < 1.0) {
            saw_any_damage = true;
        }
        if w.team_stats(TeamId(1)).alive == 0 {
            break;
        }
    }
    assert!(saw_shell, "cannon should fire a Shell projectile");
    assert!(saw_shell_impact, "shell should emit Shell Impact event");
    assert!(saw_explosion, "splash should emit Explosion event");
    assert!((explosion_radius - 5.0).abs() < 1e-4);
    assert!(saw_any_damage || w.team_stats(TeamId(1)).alive < 3);
    // 60 伤害恰好击杀 60 血弓手，溅射范围覆盖 3 个密集站位。
    let stats = w.team_stats(TeamId(1));
    assert_eq!(
        stats.alive, 0,
        "splash should kill all 3 clustered archers: {stats:?}"
    );
    assert_eq!(stats.casualties, 3);
    assert_eq!(w.projectile_count(), 0);
}

#[test]
fn separation_reduces_deep_overlap_between_units() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let mut ids = Vec::new();
    for _ in 0..16 {
        ids.push(w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 20.0)));
    }
    run_ticks(&mut w, &terrain, 150);
    let positions: Vec<Vec3> = ids
        .iter()
        .map(|id| w.unit_position(*id).unwrap_or(Vec3::ZERO))
        .collect();
    let min_dist = 2.0 * 0.35;
    let mut min_pair = f32::INFINITY;
    for i in 0..positions.len() {
        assert!(positions[i].is_finite());
        assert!(positions[i].x > 0.0 && positions[i].x < GRID as f32);
        assert!(positions[i].z > 0.0 && positions[i].z < GRID as f32);
        for j in (i + 1)..positions.len() {
            let d = xz_distance(positions[i], positions[j]);
            min_pair = min_pair.min(d);
            assert!(
                d > min_dist * 0.75,
                "deep overlap remains: {d} < {min_dist}"
            );
        }
    }
    assert!(min_pair > min_dist * 0.8, "min pair distance {min_pair}");
}

#[test]
fn hold_fire_stance_prevents_attacks_and_projectiles() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let s0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        1,
        Formation::Line,
    );
    let s1 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(21.0, 20.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(s0, Order::SetStance(Stance::HoldFire));
    w.issue_squad_order(s1, Order::SetStance(Stance::HoldFire));
    let mut events = Vec::new();
    for _ in 0..100 {
        w.tick(&terrain);
        w.drain_events(&mut events);
        assert!(
            events
                .iter()
                .all(|e| !matches!(e, SimEvent::UnitDied { .. }))
        );
    }
    assert_eq!(w.team_stats(TeamId(0)).alive, 1);
    assert_eq!(w.team_stats(TeamId(1)).alive, 1);
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert!(snap.iter().all(|s| s.hp_ratio == 1.0));

    // 远程 HoldFire：不发射弹丸。
    let mut w2 = flat_world();
    let a = w2.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let t = w2.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(16.0, 10.0),
        1,
        Formation::Line,
    );
    w2.issue_squad_order(a, Order::SetStance(Stance::HoldFire));
    w2.issue_squad_order(t, Order::SetStance(Stance::HoldFire));
    for _ in 0..200 {
        w2.tick(&terrain);
        assert_eq!(w2.projectile_count(), 0);
    }
    let mut snap2 = Vec::new();
    w2.units_snapshot(&mut snap2);
    assert!(snap2.iter().all(|s| s.hp_ratio == 1.0));
}

#[test]
fn stop_and_hold_keep_units_stationary() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        4,
        Formation::Line,
    );
    let target = Vec2::new(25.0, 10.0);
    w.issue_squad_order(sq, Order::Move { target });
    run_ticks(&mut w, &terrain, 12);
    let before_stop = squad_positions(&w, sq);
    let center_before_stop = centroid(&before_stop);
    w.issue_squad_order(sq, Order::Stop);
    let mut snap = Vec::new();
    w.units_snapshot(&mut snap);
    assert!(
        snap.iter()
            .filter(|s| s.team == TeamId(0))
            .all(|s| s.state == UnitState::Idle)
    );
    run_ticks(&mut w, &terrain, 20);
    let after_stop = squad_positions(&w, sq);
    for (a, b) in before_stop.iter().zip(after_stop.iter()) {
        assert!(xz_distance(*a, *b) < 0.03, "Stop should halt movement");
    }
    let center_after_stop = centroid(&after_stop);
    assert!(xz_distance(center_before_stop, center_after_stop) < 0.03);

    // 再次移动后再 Hold，同样不再位移。
    w.issue_squad_order(sq, Order::Move { target });
    run_ticks(&mut w, &terrain, 12);
    let before_hold = squad_positions(&w, sq);
    let center_after_move = centroid(&before_hold);
    assert!(xz_distance(center_before_stop, center_after_move) > 0.2);
    w.issue_squad_order(sq, Order::Hold);
    run_ticks(&mut w, &terrain, 20);
    let after_hold = squad_positions(&w, sq);
    for (a, b) in before_hold.iter().zip(after_hold.iter()) {
        assert!(xz_distance(*a, *b) < 0.03, "Hold should prevent movement");
    }
}

#[test]
fn charge_is_faster_and_retreat_reaches_target() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(
        sq,
        Order::Charge {
            target: Vec2::new(20.0, 10.0),
        },
    );
    run_ticks(&mut w, &terrain, 32); // 1.0 s（32Hz 固定步长）
    let members = w.squad_members(sq);
    let p = w.unit_position(members[0]).unwrap();
    // 1.4 * 3.2 = 4.48 m/s，1 秒位移约 4.48m。
    assert!(
        p.x > 13.5 && p.x <= 14.6,
        "charge speed should be ~1.4x base, x={}",
        p.x
    );
    w.issue_squad_order(
        sq,
        Order::Retreat {
            target: Vec2::new(5.0, 10.0),
        },
    );
    run_ticks(&mut w, &terrain, 250);
    let p2 = w.unit_position(w.squad_members(sq)[0]).unwrap();
    assert!(
        (p2.x - 5.0).abs() < 0.2 && (p2.z - 10.0).abs() < 0.2,
        "retreat unit at {p2:?}"
    );
}

#[test]
fn attack_target_focuses_and_falls_back_after_death() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        4,
        Formation::Line,
    );
    let target1 = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(22.5, 20.0));
    let target2 = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(22.5, 23.0));
    w.issue_squad_order(sq, Order::AttackTarget { target: target1 });

    let mut died_first = false;
    let mut died_second = false;
    let mut events = Vec::new();
    for _ in 0..3000 {
        w.tick(&terrain);
        w.drain_events(&mut events);
        for e in events.iter() {
            if let SimEvent::UnitDied { id, .. } = e {
                if *id == target1 {
                    died_first = true;
                }
                if *id == target2 {
                    died_second = true;
                }
            }
        }
        if died_first && died_second {
            break;
        }
    }
    assert!(died_first, "specified AttackTarget should die");
    assert!(
        died_second,
        "after focus target dies, squad should auto-engage next enemy"
    );
}

#[test]
fn set_formation_updates_slots_and_stance_updates_behavior() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(sq, Order::SetFormation(Formation::Column));
    w.issue_squad_order(
        sq,
        Order::Move {
            target: Vec2::new(25.0, 25.0),
        },
    );
    run_ticks(&mut w, &terrain, 500);
    let pos = squad_positions(&w, sq);
    let center = centroid(&pos);
    assert!((center.x - 25.0).abs() < 1.5 && (center.z - 25.0).abs() < 1.5);
    let min_x = pos.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
    let max_x = pos.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
    let min_z = pos.iter().map(|p| p.z).fold(f32::INFINITY, f32::min);
    let max_z = pos.iter().map(|p| p.z).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (max_z - min_z) > (max_x - min_x) + 3.0,
        "column formation should be deeper in Z than wide in X: dx={} dz={}",
        max_x - min_x,
        max_z - min_z
    );

    // Defensive 不追击：敌人在较远视野外但攻击距离内? 这里验证不移动。
    let mut w2 = flat_world();
    let d_sq = w2.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let enemy = w2.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(14.0, 10.0),
        1,
        Formation::Line,
    );
    w2.issue_squad_order(d_sq, Order::SetStance(Stance::Defensive));
    w2.issue_squad_order(enemy, Order::Hold);
    let start = w2.unit_position(w2.squad_members(d_sq)[0]).unwrap();
    run_ticks(&mut w2, &terrain, 40);
    let end = w2.unit_position(w2.squad_members(d_sq)[0]).unwrap();
    assert!(
        xz_distance(start, end) < 0.05,
        "Defensive stance should not chase distant enemy"
    );
}

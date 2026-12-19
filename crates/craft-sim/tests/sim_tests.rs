//! craft-sim 集成测试：平地 MockTerrain + 全 Some(0.0) 导航网格。

use craft_core::{RayHit, TerrainQuery, Vec2, Vec3};
use craft_nav::NavGrid;
use craft_sim::{
    CampaignOrders, Formation, GroupRole, Order, ProjectileKind, ProjectileSnapshot, SimConfig,
    SimEvent, SimWorld, SquadId, Stance, TeamId, TeamStats, UnitId, UnitKind, UnitSnapshot,
    UnitState, effective_damage,
};

const GRID: usize = 64;

#[derive(Clone, Copy)]
struct Wall {
    x0: f32,
    x1: f32,
    z0: f32,
    z1: f32,
    height: f32,
}

/// 平地测试地形：y < 0 为实心，地表高度 0；可选竖直遮挡墙用于视线测试。
struct MockTerrain {
    wall: Option<Wall>,
}

impl MockTerrain {
    fn flat() -> Self {
        Self { wall: None }
    }

    fn with_wall(x0: f32, x1: f32, z0: f32, z1: f32, height: f32) -> Self {
        Self {
            wall: Some(Wall {
                x0,
                x1,
                z0,
                z1,
                height,
            }),
        }
    }

    fn in_wall(&self, p: Vec3) -> bool {
        match self.wall {
            Some(w) => {
                p.y >= 0.0
                    && p.y <= w.height
                    && p.x >= w.x0
                    && p.x <= w.x1
                    && p.z >= w.z0
                    && p.z <= w.z1
            }
            None => false,
        }
    }
}

impl TerrainQuery for MockTerrain {
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        if y < 0 {
            return true;
        }
        let p = Vec3::new(x as f32 + 0.5, y as f32 + 0.5, z as f32 + 0.5);
        self.in_wall(p)
    }

    fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
        Some(0.0)
    }

    fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
        if !origin.is_finite()
            || !dir.is_finite()
            || !max_distance.is_finite()
            || max_distance <= 0.0
        {
            return None;
        }
        let len = dir.length();
        if len < 1e-6 {
            return None;
        }
        let d = dir / len;
        let step = 0.02f32;
        let mut t = 0.0f32;
        loop {
            let p = origin + d * t;
            if p.y <= 0.0 || self.in_wall(p) {
                return Some(RayHit {
                    distance: t,
                    point: p,
                    normal: -d,
                    block: 1,
                });
            }
            if t >= max_distance {
                return None;
            }
            t = (t + step).min(max_distance);
        }
    }
}

fn flat_grid() -> NavGrid {
    NavGrid::from_surface_heights(
        GRID,
        GRID,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(0.0); GRID * GRID],
    )
}

fn flat_world() -> SimWorld {
    SimWorld::new(flat_grid(), SimConfig::default())
}

fn run_ticks(world: &mut SimWorld, terrain: &MockTerrain, ticks: usize) {
    for _ in 0..ticks {
        world.tick(terrain);
    }
}

fn xz_distance(a: Vec3, b: Vec3) -> f32 {
    ((a.x - b.x).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

fn squad_positions(world: &SimWorld, squad: SquadId) -> Vec<Vec3> {
    world
        .squad_members(squad)
        .into_iter()
        .filter_map(|id| world.unit_position(id))
        .collect()
}

fn centroid(positions: &[Vec3]) -> Vec3 {
    if positions.is_empty() {
        return Vec3::ZERO;
    }
    let mut sum = Vec3::ZERO;
    for p in positions {
        sum += *p;
    }
    sum / positions.len() as f32
}

// ---------------------------------------------------------------------------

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
fn move_order_moves_squad_and_converges_to_target() {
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
    // 仅选中一名成员下令，应按小队聚合生效。
    w.issue_order(&[members[0]], Order::Move { target });

    w.tick(&terrain);
    let after_one = squad_positions(&w, sq);
    for (a, b) in start.iter().zip(after_one.iter()) {
        assert!(xz_distance(*a, *b) > 0.01, "unit should start moving");
    }

    run_ticks(&mut w, &terrain, 400);
    let end = squad_positions(&w, sq);
    let center = centroid(&end);
    assert!(
        (center.x - target.x).abs() < 1.5 && (center.z - target.y).abs() < 1.5,
        "squad centroid {center:?} should converge to target {target:?}"
    );
    for p in &end {
        assert!(p.x > 0.0 && p.x < GRID as f32);
        assert!(p.z > 0.0 && p.z < GRID as f32);
        assert!(p.is_finite());
        assert!(xz_distance(*p, Vec3::new(target.x, 0.0, target.y)) < 8.0);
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
    let mut snap: Vec<UnitSnapshot> = Vec::new();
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

// ---------------------------------------------------------------------------

type StepSnapshot = (
    Vec<UnitSnapshot>,
    Vec<ProjectileSnapshot>,
    Vec<SimEvent>,
    Vec<(TeamId, TeamStats)>,
);

fn deterministic_run(seed: u64) -> Vec<StepSnapshot> {
    let mut w = SimWorld::with_seed(flat_grid(), SimConfig::default(), seed);
    let terrain = MockTerrain::flat();
    let a0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(18.0, 20.0),
        8,
        Formation::Line,
    );
    let a1 = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(15.0, 20.0),
        4,
        Formation::Square,
    );
    let a2 = w.spawn_squad(
        UnitKind::Cannon,
        TeamId(0),
        Vec2::new(12.0, 20.0),
        1,
        Formation::Line,
    );
    let b0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(24.0, 20.0),
        8,
        Formation::Line,
    );
    let b1 = w.spawn_squad(
        UnitKind::Archer,
        TeamId(1),
        Vec2::new(27.0, 20.0),
        4,
        Formation::Square,
    );
    let b2 = w.spawn_squad(
        UnitKind::Cannon,
        TeamId(1),
        Vec2::new(30.0, 20.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(
        a0,
        Order::AttackMove {
            target: Vec2::new(24.0, 20.0),
        },
    );
    w.issue_squad_order(
        b0,
        Order::AttackMove {
            target: Vec2::new(18.0, 20.0),
        },
    );
    w.issue_squad_order(
        a1,
        Order::Move {
            target: Vec2::new(16.0, 20.0),
        },
    );
    w.issue_squad_order(
        a2,
        Order::AttackMove {
            target: Vec2::new(30.0, 20.0),
        },
    );
    w.issue_squad_order(b1, Order::SetStance(Stance::Defensive));
    w.issue_squad_order(
        b2,
        Order::Move {
            target: Vec2::new(30.0, 22.0),
        },
    );
    let mut extra = Vec::new();
    for i in 0..12 {
        extra.push(w.spawn_unit(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(20.0 + (i % 3) as f32 * 0.05, 17.0 + (i / 3) as f32 * 0.05),
        ));
    }
    w.issue_order(
        &extra,
        Order::Move {
            target: Vec2::new(20.0, 17.0),
        },
    );

    let mut out = Vec::new();
    for _ in 0..80 {
        w.tick(&terrain);
        let mut us = Vec::new();
        w.units_snapshot(&mut us);
        let mut ps = Vec::new();
        w.projectiles_snapshot(&mut ps);
        let mut ev = Vec::new();
        w.drain_events(&mut ev);
        out.push((us, ps, ev, w.all_team_stats()));
    }
    out
}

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

// ---------------------------------------------------------------------------
// 回归测试：导航绕路、LOS/不可达、不可行走恢复、近战隔墙、Stop、溅射高度、RNG 独立流
// ---------------------------------------------------------------------------

fn wall_gap_grid() -> NavGrid {
    let w_size = 32usize;
    let mut heights = vec![Some(0.0); w_size * w_size];
    for cz in 0..24usize {
        for cx in 14..=15usize {
            heights[cz * w_size + cx] = None;
        }
    }
    NavGrid::from_surface_heights(w_size, w_size, 1.0, Vec2::ZERO, 1.0, heights)
}

fn full_wall_grid() -> NavGrid {
    let w_size = 32usize;
    let mut heights = vec![Some(0.0); w_size * w_size];
    for cz in 0..w_size {
        for cx in 14..=15usize {
            heights[cz * w_size + cx] = None;
        }
    }
    NavGrid::from_surface_heights(w_size, w_size, 1.0, Vec2::ZERO, 1.0, heights)
}

#[derive(Copy, Clone, Debug)]
enum WallEncounter {
    AutoChase,
    AttackMove,
    AttackTarget,
    Charge,
}

fn run_wall_encounter(kind: WallEncounter) -> (f32, bool) {
    let mut w = SimWorld::new(wall_gap_grid(), SimConfig::default());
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
    match kind {
        WallEncounter::AutoChase => {}
        WallEncounter::AttackMove => {
            w.issue_squad_order(
                sq,
                Order::AttackMove {
                    target: Vec2::new(20.0, 10.0),
                },
            );
        }
        WallEncounter::AttackTarget => {
            w.issue_squad_order(sq, Order::AttackTarget { target: enemy });
        }
        WallEncounter::Charge => {
            w.issue_squad_order(
                sq,
                Order::Charge {
                    target: Vec2::new(20.0, 10.0),
                },
            );
        }
    }
    let mut max_z = f32::NEG_INFINITY;
    let mut damaged = false;
    let mut snap = Vec::new();
    for _ in 0..1400 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        if let Some(s) = snap.iter().find(|s| s.id == blue) {
            max_z = max_z.max(s.pos.z);
        }
        if let Some(e) = snap.iter().find(|s| s.id == enemy) {
            if e.hp_ratio < 1.0 {
                damaged = true;
                break;
            }
        } else {
            damaged = true;
            break;
        }
    }
    (max_z, damaged)
}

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

fn collect_main_archer_volleys(with_extra: bool) -> Vec<Vec<ProjectileSnapshot>> {
    let mut w = SimWorld::with_seed(flat_grid(), SimConfig::default(), 0xABCDEF);
    let terrain = MockTerrain::flat();
    let _main = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        1,
        Formation::Line,
    );
    let main_target = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 10.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(main_target, Order::SetStance(Stance::HoldFire));
    w.issue_squad_order(main_target, Order::Hold);
    if with_extra {
        let _extra = w.spawn_squad(
            UnitKind::Archer,
            TeamId(0),
            Vec2::new(50.0, 50.0),
            1,
            Formation::Line,
        );
        let extra_target = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(40.0, 50.0),
            1,
            Formation::Line,
        );
        w.issue_squad_order(extra_target, Order::SetStance(Stance::HoldFire));
        w.issue_squad_order(extra_target, Order::Hold);
    }
    let mut out = Vec::new();
    let mut psnap = Vec::new();
    for _ in 0..200 {
        w.tick(&terrain);
        w.projectiles_snapshot(&mut psnap);
        // 主射手朝 +X，额外射手朝 -X；只比较主射手的弹丸快照序列。
        out.push(
            psnap
                .iter()
                .copied()
                .filter(|p| p.team == TeamId(0) && p.velocity.x > 0.0)
                .collect(),
        );
    }
    out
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
    w.issue_squad_order(sq, Order::AttackMove { target: dest });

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
    w.issue_squad_order(blue, Order::AttackMove { target: Vec2::new(10.0, 50.0) });
    w.issue_squad_order(red, Order::AttackMove { target: Vec2::new(50.0, 10.0) });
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
fn l2_unit_snapshot_advances_smoothly_every_tick() {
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
    let mut prev_z: Option<f32> = None;
    let mut steps = Vec::new();
    for _ in 0..28 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        let z = snap[0].pos.z;
        if let Some(pz) = prev_z {
            steps.push(z - pz);
        }
        prev_z = Some(z);
    }
    let expected = UnitKind::Swordsman.default_stats().speed / 32.0;
    // 跳过启动前几 tick 的边界建立期，之后每 tick 位移应接近匀速步长，
    // 不应出现原实现“3 tick 静止 + 1 tick 跳 4 倍”的阶梯式推进。
    for (i, &d) in steps.iter().enumerate().skip(10) {
        assert!(
            (d - expected).abs() < expected * 0.25,
            "L2 快照应每 tick 平滑推进: step[{i}]={d}, expected≈{expected}, all={steps:?}"
        );
    }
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
    assert!(max_y > 8.0, "高抛箭应形成明显抛物线高度: max_y={max_y}");
    assert!(
        w.team_stats(TeamId(1)).casualties > 0,
        "高抛箭应能命中静止目标方阵"
    );
}

#[test]
fn archer_snapshot_aim_pitch_matches_actual_launch() {
    let terrain = MockTerrain::flat();
    let measure = |kind: UnitKind| -> (f32, Vec3) {
        let mut w = flat_world();
        let archer = w.spawn_unit(kind, TeamId(0), Vec2::new(10.0, 10.0));
        let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(26.0, 10.0));
        w.issue_order(&[archer], Order::Hold);
        w.issue_order(&[target], Order::Hold);
        let mut psnap = Vec::new();
        let mut unsnap = Vec::new();
        for _ in 0..240 {
            w.tick(&terrain);
            w.projectiles_snapshot(&mut psnap);
            if let Some(p) = psnap.first().copied() {
                w.units_snapshot(&mut unsnap);
                let s = unsnap.iter().find(|s| s.id == archer).unwrap();
                return (s.aim_pitch, p.velocity);
            }
        }
        panic!("{kind:?} 应在射程内开火");
    };
    // 未射击前快照仰角为 0。
    let mut w0 = flat_world();
    let id = w0.spawn_unit(UnitKind::HighArcArcher, TeamId(0), Vec2::new(10.0, 10.0));
    let mut snap0 = Vec::new();
    w0.units_snapshot(&mut snap0);
    assert_eq!(snap0.iter().find(|s| s.id == id).unwrap().aim_pitch, 0.0);

    // 快照里的弹丸已受一 tick 重力影响，但水平分速度与初速大小守恒，可由其反推发射仰角。
    let launch_pitch_from_velocity = |kind: UnitKind, v: Vec3| -> f32 {
        let speed = kind.default_stats().projectile_speed;
        let h = (v.x * v.x + v.z * v.z).sqrt();
        let vy0 = (speed * speed - h * h).max(0.0).sqrt();
        vy0.atan2(h)
    };
    let (low_pitch, low_v) = measure(UnitKind::Archer);
    let low_expected = launch_pitch_from_velocity(UnitKind::Archer, low_v);
    assert!(
        (low_pitch - low_expected).abs() < 1e-3,
        "低伸弓手仰角应与实际弹道一致: snap={low_pitch}, vel={low_expected}"
    );
    assert!(
        low_pitch > 0.0 && low_pitch < 0.5,
        "低伸弓手实际仰角应较小: {low_pitch}"
    );

    let (high_pitch, high_v) = measure(UnitKind::HighArcArcher);
    let high_expected = launch_pitch_from_velocity(UnitKind::HighArcArcher, high_v);
    assert!(
        (high_pitch - high_expected).abs() < 1e-3,
        "高抛弓手仰角应与实际弹道一致: snap={high_pitch}, vel={high_expected}"
    );
    assert!(high_pitch > 1.0, "高抛弓手应有明显大仰角: {high_pitch}");
    assert!(
        high_pitch > low_pitch + 0.5,
        "高抛/低伸弓手仰角应显著区分: high={high_pitch}, low={low_pitch}"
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
            if let Some(e) = snap.iter().find(|s| s.id == enemy) {
                let loss = (1.0 - e.hp_ratio) * 100.0;
                if loss > 0.0 {
                    return loss;
                }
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

#[test]
fn stance_change_does_not_interrupt_rout() {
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
    w.issue_squad_order(routed, Order::SetStance(Stance::HoldFire));
    assert_eq!(
        w.squad_is_routing(routed),
        Some(true),
        "non-movement order must not cancel rout"
    );
}

#[test]
fn hierarchy_group_orders_preserve_relative_squad_layout() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let left = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(12.0, 10.0),
        8,
        Formation::Square,
    );
    let right = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(28.0, 10.0),
        8,
        Formation::Square,
    );
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 45.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![left, right]);
    let centroid = |w: &SimWorld, sq: SquadId| -> Vec2 {
        let mut sum = Vec2::ZERO;
        let mut n = 0u32;
        for id in w.squad_members(sq) {
            if let Some(p) = w.unit_position(id) {
                sum += Vec2::new(p.x, p.z);
                n += 1;
            }
        }
        if n > 0 { sum / n as f32 } else { Vec2::ZERO }
    };
    run_ticks(&mut w, &terrain, 150);
    let cl = centroid(&w, left);
    let cr = centroid(&w, right);
    assert!(
        (cl.x - 12.0).abs() < 1.0 && (cr.x - 28.0).abs() < 1.0,
        "同群小队共享目标点时应保持初始横向站位: left={cl:?}, right={cr:?}"
    );
    assert!(
        (cr.x - cl.x - 16.0).abs() < 1.5,
        "同群小队间距不应向同一点收敛: left={cl:?}, right={cr:?}"
    );
    assert!(cl.y > 20.0 && cr.y > 20.0, "两队应共同推进: {cl:?} {cr:?}");
}

#[test]
fn hierarchy_assault_group_follows_advance_then_focus_area() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    let enemy = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 46.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(enemy, Order::Hold);
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 42.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![sq]);
    w.tick(&terrain);
    let target = match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected AI AttackMove, got {other:?}"),
    };
    assert!((target - Vec2::new(20.0, 42.0)).length() < 1.0, "target={target:?}");

    // 设置集火区域覆盖敌军位置：主攻目标应切换到集火区域。
    let orders = CampaignOrders {
        focus_area: Some(Vec2::new(20.0, 46.0)),
        ..CampaignOrders::advance(Vec2::new(20.0, 42.0))
    };
    w.set_campaign_orders(TeamId(0), orders);
    for _ in 0..70 {
        w.tick(&terrain);
    }
    let (_, _, _, _, focus_active) = w.campaign_objectives(TeamId(0)).unwrap();
    assert!(focus_active, "focus area with enemy nearby should activate");
    let target = match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected AI AttackMove after focus, got {other:?}"),
    };
    assert!(
        (target - Vec2::new(20.0, 46.0)).length() < 1.5,
        "assault objective should switch to focus area: {target:?}"
    );
    assert!(w.ai_stats().orders_issued > 0);
    assert!(w.ai_stats().max_us > 0 || w.ai_stats().decisions > 0);
}

#[test]
fn hierarchy_roles_reserve_support_and_defend_behavior() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let reserve = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        8,
        Formation::Line,
    );
    let assault = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(30.0, 20.0),
        8,
        Formation::Line,
    );
    let archer = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        8,
        Formation::Line,
    );
    let defender = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(45.0, 45.0),
        8,
        Formation::Line,
    );
    let enemy = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 55.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(enemy, Order::Hold);
    let mut orders = CampaignOrders::advance(Vec2::new(20.0, 50.0));
    orders.reserve_point = Some(Vec2::new(10.0, 10.0));
    orders.defend_point = Some(Vec2::new(45.0, 45.0));
    w.set_campaign_orders(TeamId(0), orders);
    w.create_battle_group(TeamId(0), GroupRole::Reserve, vec![reserve]);
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![assault]);
    w.create_battle_group(TeamId(0), GroupRole::RangedSupport, vec![archer]);
    w.create_battle_group(TeamId(0), GroupRole::Defend, vec![defender]);
    for _ in 0..4 {
        w.tick(&terrain);
    }
    assert!(matches!(w.squad_order(reserve), Some(Order::Hold)), "reserve must hold");
    assert!(matches!(w.squad_order(defender), Some(Order::Hold)), "defender at point must hold");
    let assault_target = match w.squad_order(assault) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected assault AttackMove, got {other:?}"),
    };
    let support_target = match w.squad_order(archer) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected support AttackMove, got {other:?}"),
    };
    assert!(
        support_target.y < assault_target.y - 10.0,
        "ranged support should trail assault: support={support_target:?}, assault={assault_target:?}"
    );

    // 预备队在保持期内继续待命，超过保持时间后投入主攻。
    for _ in 0..100 {
        w.tick(&terrain);
    }
    assert!(matches!(w.squad_order(reserve), Some(Order::Hold)), "reserve should still hold early");
    for _ in 0..420 {
        w.tick(&terrain);
    }
    match w.squad_order(reserve) {
        Some(Order::AttackMove { target }) => {
            assert!(target.y > 40.0, "committed reserve should advance: {target:?}");
        }
        other => panic!("reserve should commit after hold window, got {other:?}"),
    }
}

#[test]
fn hierarchy_flank_targets_weaker_enemy_wing() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(30.0, 10.0),
        8,
        Formation::Wedge,
    );
    // 左侧（x=12）重兵，右侧（x=48）薄弱。
    for _ in 0..4 {
        let e = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(12.0, 45.0),
            8,
            Formation::Line,
        );
        w.issue_squad_order(e, Order::Hold);
    }
    let right = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(48.0, 45.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(right, Order::Hold);
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(30.0, 40.0)));
    let (_, _, flank_obj, side, _) = w.campaign_objectives(TeamId(0)).unwrap();
    assert_eq!(side, -1.0, "weaker wing is at +X (perp negative side)");
    assert!(flank_obj.x > 50.0, "flank objective should aim at weaker wing: {flank_obj:?}");
    w.create_battle_group(TeamId(0), GroupRole::Flank, vec![sq]);
    w.tick(&terrain);
    match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => {
            assert!((*target - flank_obj).length() < 1.5, "flank group targets {target:?}");
        }
        other => panic!("expected flank AttackMove, got {other:?}"),
    }
}

#[test]
fn player_order_interrupts_hierarchy_ai_until_resumed() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 44.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![sq]);
    w.tick(&terrain);
    assert!(matches!(w.squad_order(sq), Some(Order::AttackMove { .. })));
    assert_eq!(w.squad_is_ai_controlled(sq), Some(true));

    w.issue_squad_order(sq, Order::Move { target: Vec2::new(5.0, 5.0) });
    assert_eq!(w.squad_is_ai_controlled(sq), Some(false));
    for _ in 0..80 {
        w.tick(&terrain);
    }
    match w.squad_order(sq) {
        Some(Order::Move { target }) => assert!((*target - Vec2::new(5.0, 5.0)).length() < 0.1),
        other => panic!("manual order must not be overwritten by AI, got {other:?}"),
    }

    w.resume_squad_ai(sq);
    assert_eq!(w.squad_is_ai_controlled(sq), Some(true));
    for _ in 0..40 {
        w.tick(&terrain);
    }
    match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => {
            assert!((*target - Vec2::new(20.0, 44.0)).length() < 1.5, "target={target:?}");
        }
        other => panic!("AI should resume after resume_squad_ai, got {other:?}"),
    }
}

#[test]
fn momentum_tracks_movement_and_decays_for_all_unit_kinds() {
    let terrain = MockTerrain::flat();
    for kind in [
        UnitKind::Swordsman,
        UnitKind::Archer,
        UnitKind::Cavalry,
        UnitKind::Cannon,
        UnitKind::HighArcArcher,
    ] {
        let mut w = flat_world();
        let id = w.spawn_unit(kind, TeamId(0), Vec2::new(20.0, 5.0));
        w.issue_order(
            &[id],
            Order::Move {
                target: Vec2::new(20.0, 55.0),
            },
        );
        run_ticks(&mut w, &terrain, 64);
        let p = w.unit_momentum(id).expect("unit alive");
        let base = kind.default_stats().speed * kind.mass();
        assert!(
            p.y > base * 0.6 && p.x.abs() < p.y * 0.1,
            "{kind:?} 动量应跟随 +Z 移动建立: p={p:?} base={base}"
        );
        w.issue_order(&[id], Order::Hold);
        run_ticks(&mut w, &terrain, 64);
        let idle = w.unit_momentum(id).unwrap();
        assert!(
            idle.length() < base * 0.05,
            "{kind:?} 停止后动量应衰减: {idle:?}"
        );
    }
}

#[test]
fn cavalry_charge_scatters_formation_and_is_slowed_by_impact() {
    let terrain = MockTerrain::flat();
    let build = || {
        let mut w = flat_world();
        let cav = w.spawn_unit(UnitKind::Cavalry, TeamId(0), Vec2::new(20.0, 8.0));
        let enemies: Vec<UnitId> = (0..5)
            .map(|i| {
                w.spawn_unit(
                    UnitKind::Swordsman,
                    TeamId(1),
                    Vec2::new(18.0 + i as f32, 24.0),
                )
            })
            .collect();
        for &e in &enemies {
            w.issue_order(&[e], Order::SetStance(Stance::HoldFire));
            w.issue_order(&[e], Order::Hold);
        }
        w.issue_order(
            &[cav],
            Order::AttackMove {
                target: Vec2::new(20.0, 24.0),
            },
        );
        let starts: Vec<Vec3> = enemies
            .iter()
            .map(|&e| w.unit_position(e).unwrap())
            .collect();
        (w, cav, enemies, starts)
    };
    let (mut w, cav, enemies, starts) = build();
    let mut max_momentum = 0.0f32;
    let mut max_cav_z = f32::MIN;
    let mut impact_momentum: Option<f32> = None;
    let mut impact_charge: Option<f32> = None;
    let mut impact_stagger = 0.0f32;
    let mut snap = Vec::new();
    for _ in 0..160 {
        w.tick(&terrain);
        if let Some(p) = w.unit_momentum(cav) {
            max_momentum = max_momentum.max(p.length());
        }
        if let Some(pos) = w.unit_position(cav) {
            max_cav_z = max_cav_z.max(pos.z);
        }
        w.units_snapshot(&mut snap);
        let damaged = snap
            .iter()
            .any(|s| s.team == TeamId(1) && s.hp_ratio < 1.0);
        if damaged && impact_momentum.is_none() {
            impact_momentum = Some(w.unit_momentum(cav).unwrap_or(Vec2::ZERO).length());
            impact_charge = snap.iter().find(|s| s.id == cav).map(|s| s.charge);
            impact_stagger = w.unit_stagger(cav).unwrap_or(0.0);
        }
    }
    let impact_momentum = impact_momentum.expect("骑兵冲锋应撞击并伤害敌方阵型");
    let impact_charge = impact_charge.unwrap();
    assert!(
        max_momentum > 4.5 * 6.0,
        "满冲锋动量应显著大于基础速度动量: {max_momentum}"
    );
    assert!(
        impact_momentum < max_momentum * 0.92,
        "撞击应抵消部分动量: max={max_momentum} after={impact_momentum}"
    );
    assert!(
        impact_charge < 0.25,
        "撞击应消耗骑兵冲锋值: {impact_charge}"
    );
    assert!(
        impact_stagger > 0.05,
        "撞击失调应让骑兵减速: stagger={impact_stagger}"
    );
    assert!(
        max_cav_z < 25.6,
        "骑兵不应无减速穿过阵型: max_z={max_cav_z}"
    );
    let displaced = enemies
        .iter()
        .zip(&starts)
        .filter_map(|(&e, &s)| w.unit_position(e).map(|p| xz_distance(p, s)))
        .fold(0.0f32, f32::max);
    assert!(
        displaced > 0.35,
        "冲撞应把阵型成员击退出原位: max_displacement={displaced}"
    );

    // 确定性：同构造重复运行，位置与动量完全一致。
    let (mut w2, cav2, enemies2, _) = build();
    run_ticks(&mut w2, &terrain, 160);
    for (id, id2) in std::iter::once((cav, cav2)).chain(
        enemies
            .iter()
            .copied()
            .zip(enemies2.iter().copied()),
    ) {
        assert_eq!(
            w.unit_position(id),
            w2.unit_position(id2),
            "位置确定性失败: {id:?}"
        );
        if let (Some(p1), Some(p2)) = (w.unit_momentum(id), w2.unit_momentum(id2)) {
            assert_eq!(p1, p2, "动量确定性失败: {id:?}");
        }
    }
}

#[test]
fn friendly_collision_transfers_momentum_without_damage() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let runner = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 10.0));
    let friend = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 16.0));
    w.issue_order(&[friend], Order::Hold);
    w.issue_order(
        &[runner],
        Order::Charge {
            target: Vec2::new(20.0, 16.0),
        },
    );
    let friend_start = w.unit_position(friend).unwrap();
    let mut snap = Vec::new();
    let mut pushed = 0.0f32;
    let mut saw_stagger = false;
    for _ in 0..100 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        assert!(
            snap.iter().all(|s| s.hp_ratio == 1.0),
            "友军碰撞只传递动量，不应造成伤害"
        );
        pushed = pushed.max(xz_distance(
            w.unit_position(friend).unwrap(),
            friend_start,
        ));
        if w.unit_stagger(runner).unwrap_or(0.0) > 0.2 {
            saw_stagger = true;
        }
    }
    assert!(saw_stagger, "撞上友军后动量被抵消，应产生失调减速");
    assert!(
        pushed > 0.15,
        "友军碰撞应把动量传给对方并推开: pushed={pushed}"
    );
}

#[test]
fn momentum_impact_applies_to_non_cavalry_and_is_mass_weighted() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let attacker = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 10.0));
    let target = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(20.0, 18.0));
    w.issue_order(&[target], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[target], Order::Hold);
    w.issue_order(
        &[attacker],
        Order::Charge {
            target: Vec2::new(20.0, 18.0),
        },
    );
    let start = w.unit_position(target).unwrap();
    let mut snap = Vec::new();
    let mut hit = false;
    let mut attacker_stagger_at_hit = 0.0f32;
    let mut target_stagger_at_hit = 0.0f32;
    for _ in 0..120 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        if snap.iter().any(|s| s.id == target && s.hp_ratio < 1.0) {
            hit = true;
            attacker_stagger_at_hit = w.unit_stagger(attacker).unwrap_or(0.0);
            target_stagger_at_hit = w.unit_stagger(target).unwrap_or(0.0);
            break;
        }
    }
    assert!(hit, "非骑兵冲锋指令也应按动量撞击造成伤害");
    assert!(
        attacker_stagger_at_hit > 0.0,
        "撞击应让攻击方产生失调"
    );
    assert!(
        target_stagger_at_hit > attacker_stagger_at_hit,
        "轻单位承受更大失调: attacker={attacker_stagger_at_hit} target={target_stagger_at_hit}"
    );
    run_ticks(&mut w, &terrain, 12);
    let pushed = xz_distance(w.unit_position(target).unwrap(), start);
    assert!(
        pushed > 0.25,
        "弓手应被动量冲击明显击退: pushed={pushed}"
    );
}

//! craft-sim 集成测试公共辅助：平地 MockTerrain、导航网格与场景构造器。

pub use craft_core::{RayHit, TerrainQuery, Vec2, Vec3};
pub use craft_nav::NavGrid;
pub use craft_sim::{
    CampaignOrders, Formation, GroupRole, Order, ProjectileKind, ProjectileSnapshot, SimConfig,
    SimEvent, SimSnapshot, SimWorld, SquadId, Stance, TeamId, TeamStats, UnitId, UnitKind,
    UnitState, effective_damage,
};
pub const GRID: usize = 64;

#[derive(Clone, Copy)]
struct Wall {
    x0: f32,
    x1: f32,
    z0: f32,
    z1: f32,
    height: f32,
}

/// 平地测试地形：y < 0 为实心，地表高度 0；可选竖直遮挡墙用于视线测试。
pub struct MockTerrain {
    wall: Option<Wall>,
}

impl MockTerrain {
    pub fn flat() -> Self {
        Self { wall: None }
    }

    pub fn with_wall(x0: f32, x1: f32, z0: f32, z1: f32, height: f32) -> Self {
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

pub fn flat_grid() -> NavGrid {
    NavGrid::from_surface_heights(
        GRID,
        GRID,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(0.0); GRID * GRID],
    )
}

pub fn flat_world() -> SimWorld {
    SimWorld::new(flat_grid(), SimConfig::default())
}

pub fn run_ticks(world: &mut SimWorld, terrain: &MockTerrain, ticks: usize) {
    for _ in 0..ticks {
        world.tick(terrain);
    }
}

pub fn xz_distance(a: Vec3, b: Vec3) -> f32 {
    ((a.x - b.x).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

pub fn squad_positions(world: &SimWorld, squad: SquadId) -> Vec<Vec3> {
    world
        .squad_members(squad)
        .into_iter()
        .filter_map(|id| world.unit_position(id))
        .collect()
}

pub fn centroid(positions: &[Vec3]) -> Vec3 {
    if positions.is_empty() {
        return Vec3::ZERO;
    }
    let mut sum = Vec3::ZERO;
    for p in positions {
        sum += *p;
    }
    sum / positions.len() as f32
}

pub type StepSnapshot = (
    Vec<SimSnapshot>,
    Vec<ProjectileSnapshot>,
    Vec<SimEvent>,
    Vec<(TeamId, TeamStats)>,
);

pub fn deterministic_run(seed: u64) -> Vec<StepSnapshot> {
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

pub fn wall_gap_grid() -> NavGrid {
    let w_size = 32usize;
    let mut heights = vec![Some(0.0); w_size * w_size];
    for cz in 0..24usize {
        for cx in 14..=15usize {
            heights[cz * w_size + cx] = None;
        }
    }
    NavGrid::from_surface_heights(w_size, w_size, 1.0, Vec2::ZERO, 1.0, heights)
}

pub fn full_wall_grid() -> NavGrid {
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
pub enum WallEncounter {
    AutoChase,
    AttackMove,
    AttackTarget,
    Charge,
}

pub fn run_wall_encounter(kind: WallEncounter) -> (f32, bool) {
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

pub fn collect_main_archer_volleys(with_extra: bool) -> Vec<Vec<ProjectileSnapshot>> {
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

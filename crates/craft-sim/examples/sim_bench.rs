//! 无 Bevy 性能参考：大规模混合兵种 200 tick 耗时打印。
//!
//! 运行：cargo run -p craft-sim --offline --example sim_bench [每方单位数]
//! 注意：本示例不纳入测试断言，仅用于粗略观察单步开销。

use std::time::Instant;

use craft_core::{RayHit, TerrainQuery, Vec2, Vec3};
use craft_nav::NavGrid;
use craft_sim::{Formation, Order, SimConfig, SimWorld, TeamId, UnitKind};

const GRID: usize = 180;
const SQUAD_SIZE: usize = 32;
const TICKS: usize = 200;

struct FlatTerrain;

impl TerrainQuery for FlatTerrain {
    fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
        y < 0
    }

    fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
        Some(0.0)
    }

    fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
        if dir.y >= -1e-6 {
            return None;
        }
        let t = -origin.y / dir.y;
        if !(0.0..=max_distance).contains(&t) {
            return None;
        }
        Some(RayHit {
            distance: t,
            point: origin + dir * t,
            normal: Vec3::Y,
            block: 1,
        })
    }
}

fn main() {
    let per_team = std::env::args()
        .nth(1)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(SQUAD_SIZE * 64)
        .clamp(SQUAD_SIZE, 2500);
    let squads_per_team = per_team.div_ceil(SQUAD_SIZE);
    let cols = (squads_per_team as f32).sqrt().ceil() as usize;
    let rows = squads_per_team.div_ceil(cols);

    let grid = NavGrid::from_surface_heights(
        GRID,
        GRID,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(0.0); GRID * GRID],
    );
    let mut world = SimWorld::new(grid, SimConfig::default());
    let terrain = FlatTerrain;

    let kinds = [
        UnitKind::Swordsman,
        UnitKind::Archer,
        UnitKind::Swordsman,
        UnitKind::Cavalry,
        UnitKind::Archer,
        UnitKind::Cannon,
    ];

    let team_centers = [Vec2::new(40.0, 90.0), Vec2::new(140.0, 90.0)];
    for (team_idx, center) in team_centers.iter().enumerate() {
        let team = TeamId(team_idx as u8);
        let mut spawned = 0usize;
        for si in 0..squads_per_team {
            let count = SQUAD_SIZE.min(per_team - spawned);
            if count == 0 {
                break;
            }
            spawned += count;
            let col = si % cols;
            let row = si / cols;
            let x = center.x + (col as f32 - (cols as f32 - 1.0) * 0.5) * 8.0;
            let z = center.y + (row as f32 - (rows as f32 - 1.0) * 0.5) * 8.0;
            let kind = kinds[si % kinds.len()];
            let sq = world.spawn_squad(kind, team, Vec2::new(x, z), count, Formation::Square);
            let target_x = if team_idx == 0 { 140.0 } else { 40.0 };
            world.issue_squad_order(
                sq,
                Order::AttackMove {
                    target: Vec2::new(target_x, 90.0),
                },
            );
        }
    }
    let units = world.unit_count();
    let start = Instant::now();
    for _ in 0..TICKS {
        world.tick(&terrain);
    }
    let elapsed = start.elapsed();
    let mut events = Vec::new();
    world.drain_events(&mut events);
    let ms = elapsed.as_secs_f64() * 1000.0;
    println!(
        "units={} squads={} ticks={} total={:.2}ms per_tick={:.3}ms alive={} events={}",
        units,
        world.squad_count(),
        TICKS,
        ms,
        ms / TICKS as f64,
        world.unit_count(),
        events.len()
    );
}

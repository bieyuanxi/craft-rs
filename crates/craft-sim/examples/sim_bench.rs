//! 无 Bevy 性能参考：大规模混合兵种单步耗时打印。
//!
//! 运行：cargo run -p craft-sim --offline --release --example sim_bench -- [每方单位数] [mode] [ticks]
//! mode: baseline | separation | acquire | attackmove | all（默认 attackmove）。
//! 默认每方 5000（合计 1 万单位）、120 tick；先预热 5 tick。
//! 注意：本示例不纳入测试断言，仅用于复现单步开销。

use std::time::Instant;

use craft_core::{RayHit, TerrainQuery, Vec2, Vec3};
use craft_nav::NavGrid;
use craft_sim::{Formation, Order, SimConfig, SimWorld, Stance, TeamId, UnitKind};

const GRID: usize = 400;
const SQUAD_SIZE: usize = 32;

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

fn run(mode: &str, per_team: usize, ticks: usize) {
    let grid = NavGrid::from_surface_heights(
        GRID,
        GRID,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(0.0); GRID * GRID],
    );
    let cfg = SimConfig {
        separation_strength: if mode == "baseline" || mode == "acquire" {
            0.0
        } else {
            1.0
        },
        ..Default::default()
    };
    let mut world = SimWorld::new(grid, cfg);
    let terrain = FlatTerrain;
    let kinds = [
        UnitKind::Swordsman,
        UnitKind::Archer,
        UnitKind::Swordsman,
        UnitKind::Cavalry,
        UnitKind::Archer,
        UnitKind::Cannon,
    ];
    let squads_per_team = per_team.div_ceil(SQUAD_SIZE);
    let cols = (squads_per_team as f32).sqrt().ceil() as usize;
    let rows = squads_per_team.div_ceil(cols);
    for (ti, cx) in [60.0f32, 340.0f32].iter().enumerate() {
        let team = TeamId(ti as u8);
        let mut spawned = 0usize;
        for si in 0..squads_per_team {
            let count = SQUAD_SIZE.min(per_team - spawned);
            if count == 0 {
                break;
            }
            spawned += count;
            let col = si % cols;
            let row = si / cols;
            let x = cx + (col as f32 - (cols as f32 - 1.0) * 0.5) * 9.0;
            let z = 200.0 + (row as f32 - (rows as f32 - 1.0) * 0.5) * 9.0;
            let kind = kinds[si % kinds.len()];
            let sq = world.spawn_squad(kind, team, Vec2::new(x, z), count, Formation::Square);
            match mode {
                "baseline" | "separation" => {
                    world.issue_squad_order(sq, Order::SetStance(Stance::HoldFire));
                    world.issue_squad_order(sq, Order::Hold);
                }
                "acquire" => {
                    world.issue_squad_order(sq, Order::SetStance(Stance::Aggressive));
                    world.issue_squad_order(sq, Order::Hold);
                }
                _ => {
                    world.issue_squad_order(sq, Order::SetStance(Stance::Aggressive));
                    let tx = if ti == 0 { 320.0 } else { 80.0 };
                    world.issue_squad_order(
                        sq,
                        Order::AttackMove {
                            target: Vec2::new(tx, 200.0),
                        },
                    );
                }
            }
        }
    }
    let units = world.unit_count();
    for _ in 0..5 {
        world.tick(&terrain);
    }
    let start = Instant::now();
    for _ in 0..ticks {
        world.tick(&terrain);
    }
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    println!(
        "mode={mode} units={} squads={} ticks={} total={:.2}ms per_tick={:.3}ms alive={}",
        units,
        world.squad_count(),
        ticks,
        ms,
        ms / ticks as f64,
        world.unit_count()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let per_team = args
        .get(1)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(5000)
        .max(SQUAD_SIZE);
    let mode = args.get(2).map(|s| s.as_str()).unwrap_or("attackmove");
    let ticks = args
        .get(3)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(120)
        .max(1);
    if mode == "all" {
        for m in ["baseline", "separation", "acquire", "attackmove"] {
            run(m, per_team, ticks);
        }
    } else {
        run(mode, per_team, ticks);
    }
}

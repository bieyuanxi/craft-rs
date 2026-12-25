//! ECS v3 Phase 1 headless 基准入口：与 `craft-tools --headless` 对齐的关键 JSON 指标。

use std::path::PathBuf;
use std::time::Instant;

use bevy_app::App;
use craft_sim_ecs::{
    EcsSimPlugin, EcsSnapshotBuffer, StageTimings, load_scene, setup_scene, step_fixed_tick,
    update_state_hash,
};

fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let n = sorted.len();
    let idx = ((n as f64 * q).ceil() as usize)
        .saturating_sub(1)
        .min(n - 1);
    sorted[idx]
}

fn summarize(mut values: Vec<f64>) -> serde_json::Value {
    if values.is_empty() {
        return serde_json::json!({
            "avg": 0.0, "p50": 0.0, "p95": 0.0, "p99": 0.0, "max": 0.0
        });
    }
    let sum: f64 = values.iter().sum();
    let avg = sum / values.len() as f64;
    values.sort_by(|a, b| a.total_cmp(b));
    let max = *values.last().unwrap_or(&0.0);
    serde_json::json!({
        "avg": avg,
        "p50": percentile(&values, 0.50),
        "p95": percentile(&values, 0.95),
        "p99": percentile(&values, 0.99),
        "max": max,
    })
}

struct Args {
    scene: PathBuf,
    ticks: u64,
    workers: usize,
    report: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        scene: PathBuf::from("scenes/alpha_10k.ron"),
        ticks: 200,
        workers: 4,
        report: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--scene" => args.scene = PathBuf::from(it.next().ok_or("--scene 缺少路径")?),
            "--ticks" => {
                args.ticks = it
                    .next()
                    .ok_or("--ticks 缺少取值")?
                    .parse()
                    .map_err(|_| "--ticks 非法")?;
            }
            "--workers" => {
                args.workers = it
                    .next()
                    .ok_or("--workers 缺少取值")?
                    .parse()
                    .map_err(|_| "--workers 非法")?;
            }
            "--report" => args.report = Some(PathBuf::from(it.next().ok_or("--report 缺少路径")?)),
            "-h" | "--help" => {
                println!(
                    "craft-ecs-bench --scene <FILE> [--ticks N] [--workers N] [--report FILE]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("未知参数 `{other}`")),
        }
    }
    Ok(args)
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("参数错误: {err}");
            std::process::exit(2);
        }
    };
    let scene = match load_scene(&args.scene.to_string_lossy()) {
        Ok(scene) => scene,
        Err(err) => {
            eprintln!("错误: {err}");
            std::process::exit(1);
        }
    };
    let mut app = App::new();
    app.add_plugins(EcsSimPlugin::new(args.workers));
    let setup = setup_scene(app.world_mut(), &scene);

    let mut tick_ms = Vec::with_capacity(args.ticks as usize);
    let mut sim_ms = Vec::with_capacity(args.ticks as usize);
    let mut ai_ms = 0.0f64;
    let mut acquire_ms = 0.0f64;
    let mut acquire_grid_ms = 0.0f64;
    let mut acquire_refresh_ms = 0.0f64;
    let mut acquire_assign_ms = 0.0f64;
    let mut skirmish_ms = 0.0f64;
    let mut movement_ms = 0.0f64;
    let mut separation_ms = 0.0f64;
    let mut combat_ms = 0.0f64;
    let mut combat_decide_ms = 0.0f64;
    let mut combat_apply_ms = 0.0f64;
    let mut combat_special_ms = 0.0f64;
    let mut projectile_ms = 0.0f64;
    let mut flow_ms = 0.0f64;
    let mut terrain_ms = 0.0f64;
    let mut fire_ms = 0.0f64;
    let mut snapshot_ms = 0.0f64;
    for _ in 0..args.ticks {
        let started = Instant::now();
        {
            let world = app.world_mut();
            step_fixed_tick(world);
        }
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        tick_ms.push(total_ms);
        let timings = *app.world().resource::<StageTimings>();
        sim_ms.push((total_ms - timings.snapshot_ms).max(0.0));
        ai_ms += timings.ai_ms;
        acquire_ms += timings.acquire_ms;
        acquire_grid_ms += timings.acquire_grid_ms;
        acquire_refresh_ms += timings.acquire_refresh_ms;
        acquire_assign_ms += timings.acquire_assign_ms;
        skirmish_ms += timings.skirmish_ms;
        movement_ms += timings.movement_ms;
        separation_ms += timings.separation_ms;
        combat_ms += timings.combat_ms;
        combat_decide_ms += timings.combat_decide_ms;
        combat_apply_ms += timings.combat_apply_ms;
        combat_special_ms += timings.combat_special_ms;
        projectile_ms += timings.projectile_ms;
        flow_ms += timings.flow_ms;
        terrain_ms += timings.terrain_ms;
        fire_ms += timings.fire_ms;
        snapshot_ms += timings.snapshot_ms;
    }
    let n = args.ticks.max(1) as f64;
    let hash_started = Instant::now();
    let state_hash = update_state_hash(app.world_mut());
    let hash_ms = hash_started.elapsed().as_secs_f64() * 1000.0;
    let world = app.world();
    let snap = world.resource::<EcsSnapshotBuffer>();
    let report = serde_json::json!({
        "scene": scene.name,
        "scene_path": args.scene.to_string_lossy(),
        "workers": args.workers,
        "ticks": args.ticks,
        "build_ms": setup.build_ms,
        "units": setup.units,
        "squads": setup.squads,
        "unique_flow_targets": setup.unique_flow_targets,
        "tick_ms": summarize(tick_ms),
        "sim_ms": summarize(sim_ms),
        "stage_ms": {
            "ai_avg": ai_ms / n,
            "acquire_avg": acquire_ms / n,
            "acquire_grid_avg": acquire_grid_ms / n,
            "acquire_refresh_avg": acquire_refresh_ms / n,
            "acquire_assign_avg": acquire_assign_ms / n,
            "skirmish_avg": skirmish_ms / n,
            "movement_avg": movement_ms / n,
            "separation_avg": separation_ms / n,
            "combat_avg": combat_ms / n,
            "combat_decide_avg": combat_decide_ms / n,
            "combat_apply_avg": combat_apply_ms / n,
            "combat_special_avg": combat_special_ms / n,
            "projectile_avg": projectile_ms / n,
            "flow_avg": flow_ms / n,
            "terrain_avg": terrain_ms / n,
            "fire_avg": fire_ms / n,
            "snapshot_avg": snapshot_ms / n,
        },
        "alive_units": snap.units.len(),
        "deaths": setup.units.saturating_sub(snap.units.len()),
        "projectiles": world.resource::<craft_sim_ecs::SimProjectiles>().items.len(),
        "flow_computed_total": world.resource::<craft_sim_ecs::SimNav>().flow_computed_total,
        "flow_reserved_total": world.resource::<craft_sim_ecs::SimNav>().flow_reserved_total,
        "hash_ms": hash_ms,
        "state_hash": format!("0x{:016x}", state_hash),
        "hash_schema": craft_sim_ecs::ECS_STATE_HASH_VERSION,
    });
    let text = serde_json::to_string_pretty(&report).expect("serialize report");
    if let Some(path) = &args.report {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(err) = std::fs::write(path, format!("{text}\n")) {
            eprintln!("错误: 写入报告 {} 失败: {err}", path.display());
            std::process::exit(1);
        }
    }
    println!("{text}");
}

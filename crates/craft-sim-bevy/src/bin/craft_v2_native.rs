use std::time::Instant;

use craft_sim_bevy::ScenarioSpec;
use craft_sim_bevy::native::{
    NATIVE_TIMING_NAMES, NativeArch, NativeOptions, PoolMode, run_native_probe,
};
use serde_json::{Map, Value, json};

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p / 100.0).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn summarize(mut values: Vec<f64>) -> Value {
    values.sort_by(|a, b| a.total_cmp(b));
    let avg = values.iter().sum::<f64>() / values.len().max(1) as f64;
    json!({
        "avg": avg,
        "min": values.first().copied().unwrap_or(0.0),
        "p50": percentile(&values, 50.0),
        "p95": percentile(&values, 95.0),
        "p99": percentile(&values, 99.0),
        "max": values.last().copied().unwrap_or(0.0),
    })
}

fn parse_bool(raw: Option<&String>, default: bool) -> bool {
    match raw.map(String::as_str) {
        Some("off" | "false" | "0" | "serial") => false,
        Some("on" | "true" | "1" | "par") => true,
        _ => default,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut scene_path = "scenes/alpha_100k.ron".to_string();
    let mut ticks = 200u64;
    let mut workers = 1usize;
    let mut multithreaded_executor = false;
    let mut arch = NativeArch::Direct;
    let mut intra_parallel = true;
    let mut caps = true;
    let mut aim_work = 1u32;
    let mut pool_mode = PoolMode::Shared;
    let mut acquire = false;
    let mut combat_prod = false;
    let mut sep_prod = false;
    let mut prod_full = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--scene" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    scene_path = v.clone();
                }
            }
            "--ticks" => {
                i += 1;
                ticks = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(ticks);
            }
            "--workers" => {
                i += 1;
                workers = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(workers);
            }
            "--executor" => {
                i += 1;
                multithreaded_executor = args.get(i).is_some_and(|v| v == "multi");
            }
            "--arch" => {
                i += 1;
                arch = match args.get(i).map(String::as_str) {
                    Some("dataflow") => NativeArch::Dataflow,
                    _ => NativeArch::Direct,
                };
            }
            "--kernels" => {
                i += 1;
                intra_parallel = parse_bool(args.get(i), intra_parallel);
            }
            "--caps" => {
                i += 1;
                caps = args.get(i).is_some_and(|v| v != "none" && v != "off");
            }
            "--aim-work" => {
                i += 1;
                aim_work = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(aim_work);
            }
            "--pool" => {
                i += 1;
                pool_mode = match args.get(i).map(String::as_str) {
                    Some("dedicated") => PoolMode::Dedicated,
                    _ => PoolMode::Shared,
                };
            }
            "--acquire" => {
                i += 1;
                acquire = args
                    .get(i)
                    .is_some_and(|v| matches!(v.as_str(), "on" | "true" | "1" | "yes"));
            }
            "--combat-prod" => {
                i += 1;
                combat_prod = args
                    .get(i)
                    .is_some_and(|v| matches!(v.as_str(), "on" | "true" | "1" | "yes"));
            }
            "--sep-prod" => {
                i += 1;
                sep_prod = args
                    .get(i)
                    .is_some_and(|v| matches!(v.as_str(), "on" | "true" | "1" | "yes"));
            }
            "--prod-full" => {
                i += 1;
                prod_full = args
                    .get(i)
                    .is_some_and(|v| matches!(v.as_str(), "on" | "true" | "1" | "yes"));
            }
            _ => {}
        }
        i += 1;
    }

    let spec = ScenarioSpec {
        units: 10_000,
        map_size_x: 512,
        map_size_z: 512,
        seed: 0,
        scene_path: Some(scene_path.clone()),
        scene_ron: None,
    };
    let options = NativeOptions {
        workers,
        multithreaded_executor,
        arch,
        intra_parallel,
        caps,
        aim_work,
        pool_mode,
        acquire,
        combat_prod,
        sep_prod,
        prod_full,
    };
    let started = Instant::now();
    let report = run_native_probe(spec, ticks, options);
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    let tick_summary = summarize(report.tick_ms);
    let tick_avg = tick_summary["avg"].as_f64().unwrap_or(0.0);

    let mut system_ms = Map::new();
    let mut system_sum = 0.0;
    for (name, value) in NATIVE_TIMING_NAMES.iter().zip(report.system_ms.iter()) {
        system_ms.insert((*name).to_string(), json!(value));
        system_sum += *value;
    }

    let out = json!({
        "probe": "craft-v2-native",
        "scene": scene_path,
        "arch": report.arch,
        "units": report.units,
        "ticks": report.ticks,
        "workers": report.workers,
        "executor": report.executor,
        "intra_parallel": report.intra_parallel,
        "caps": report.caps,
        "aim_work": report.aim_work,
        "pool_mode": report.pool_mode,
        "acquire": report.acquire,
        "combat_prod": report.combat_prod,
        "sep_prod": report.sep_prod,
        "prod_full": report.prod_full,
        "prod_shots": report.prod_shots,
        "prod_impacts": report.prod_impacts,
        "prod_explosions": report.prod_explosions,
        "prod_fire_ignited": report.prod_fire_ignited,
        "prod_deaths": report.prod_deaths,
        "prod_damage_events": report.prod_damage_events,
        "prod_routing_events": report.prod_routing_events,
        "prod_spin_casts": report.prod_spin_casts,
        "prod_heavy_hits": report.prod_heavy_hits,
        "prod_weapon_swaps": report.prod_weapon_swaps,
        "combat_damage_events": report.combat_damage_events,
        "sep_prod_affected_events": report.sep_prod_affected_events,
        "build_ms": report.build_ms,
        "wall_ms": wall_ms,
        "rss_kb": report.rss_kb,
        "entity_count": report.entity_count,
        "state_hash": format!("0x{:016x}", report.state_hash),
        "tick_ms": tick_summary,
        "system_ms": system_ms,
        "system_sum_ms": system_sum,
        "parallelism_ratio": if tick_avg > 0.0 { system_sum / tick_avg } else { 0.0 },
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

use std::time::Instant;

use craft_sim_bevy::{ScenarioSpec, run_poc_with};
use serde_json::json;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p / 100.0).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn summarize(mut values: Vec<f64>) -> serde_json::Value {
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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut units = 10_000usize;
    let mut ticks = 200u64;
    let mut map_x = 512usize;
    let mut map_z = 512usize;
    let mut scene_path: Option<String> = None;
    let mut workers = 1usize;
    let mut multithreaded_executor = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--units" => {
                i += 1;
                units = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(units);
            }
            "--ticks" => {
                i += 1;
                ticks = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(ticks);
            }
            "--map" => {
                i += 1;
                map_x = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(map_x);
                map_z = map_x;
            }
            "--scene" => {
                i += 1;
                scene_path = args.get(i).cloned();
            }
            "--workers" => {
                i += 1;
                workers = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(workers);
            }
            "--executor" => {
                i += 1;
                multithreaded_executor = args.get(i).is_some_and(|v| v == "multi");
            }
            "--preset" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    match p.as_str() {
                        "10k" => {
                            units = 10_000;
                            map_x = 256;
                            map_z = 256;
                        }
                        "100k" => {
                            units = 100_000;
                            map_x = 512;
                            map_z = 512;
                        }
                        "300k" => {
                            units = 300_000;
                            map_x = 1536;
                            map_z = 512;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    let scene_label = scene_path
        .clone()
        .unwrap_or_else(|| "synthetic".to_string());
    let spec = ScenarioSpec {
        units,
        map_size_x: map_x,
        map_size_z: map_z,
        seed: 0,
        scene_path,
        scene_ron: None,
    };
    let start = Instant::now();
    let report = run_poc_with(spec, ticks, workers, multithreaded_executor);
    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    let movement_summary = summarize(report.movement_ms);
    let separation_summary = summarize(report.separation_ms);
    let snapshot_summary = summarize(report.snapshot_ms);
    let out = json!({
        "poc": "craft-sim-bevy-phase0",
        "scene": scene_label,
        "units": report.units,
        "alive_units": report.units,
        "ticks_requested": report.ticks,
        "ticks_run": report.ticks,
        "build_ms": report.build_ms,
        "wall_ms": wall_ms,
        "rss_kb": report.rss_kb,
        "entity_count": report.entity_count,
        "state_hash": format!("0x{:016x}", report.state_hash),
        "workers": report.workers,
        "executor": report.executor,
        "tick_ms": summarize(report.tick_ms),
        "stage_ms": {
            "ai": summarize(report.ai_ms),
            "acquire": summarize(report.acquire_ms),
            "movement": movement_summary.clone(),
            "separation": separation_summary.clone(),
            "combat": summarize(report.combat_ms),
            "projectile": summarize(report.projectile_ms),
            "snapshot": snapshot_summary.clone(),
        },
        // Backwards-compatible flat fields for Phase 0 artifacts.
        "movement_ms": movement_summary,
        "separation_ms": separation_summary,
        "snapshot_ms": snapshot_summary,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

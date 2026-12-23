use std::time::Instant;

use craft_sim_bevy::{run_poc, ScenarioSpec};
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
            "--preset" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    match p.as_str() {
                        "10k" => { units = 10_000; map_x = 256; map_z = 256; }
                        "100k" => { units = 100_000; map_x = 512; map_z = 512; }
                        "300k" => { units = 300_000; map_x = 1536; map_z = 512; }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    let spec = ScenarioSpec {
        units,
        map_size_x: map_x,
        map_size_z: map_z,
        seed: 0,
        scene_path,
    };
    let start = Instant::now();
    let report = run_poc(spec, ticks);
    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    let out = json!({
        "poc": "craft-sim-bevy-phase0",
        "units": report.units,
        "ticks": report.ticks,
        "build_ms": report.build_ms,
        "wall_ms": wall_ms,
        "entity_count": report.entity_count,
        "state_hash": format!("0x{:016x}", report.state_hash),
        "executor": report.need_executor,
        "tick_ms": summarize(report.tick_ms),
        "movement_ms": summarize(report.movement_ms),
        "separation_ms": summarize(report.separation_ms),
        "snapshot_ms": summarize(report.snapshot_ms),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

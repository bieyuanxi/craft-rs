//! Same-process GUI/ComputeTaskPool contention probe for the production v1 simulation.
//!
//! Runs the real `GameSession`/`SimWorld` (whose stage parallel kernels use a private Rayon
//! `StagePool`) in a worker thread while the main thread submits render-style burn tasks to
//! the process-global Bevy `ComputeTaskPool`.  Used to check whether v1's private stage pool
//! isolates it from global-pool queueing, and to contrast with the clean-slate v2 probes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bevy_tasks::{ComputeTaskPool, TaskPoolBuilder};
use craft_game::{GameSession, load_scene};
use serde_json::{Value, json};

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

#[inline(never)]
fn burn_iters(iters: u64) -> u64 {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..iters {
        x = x
            .rotate_left(7)
            .wrapping_mul(0xBF58_476D_1CE4_E5B9)
            .wrapping_add(0x94D0_49BB_1331_11EB);
    }
    std::hint::black_box(x)
}

fn parse_bool(raw: Option<&String>, default: bool) -> bool {
    match raw.map(String::as_str) {
        Some("off" | "false" | "0" | "no-load" | "none") => false,
        Some("on" | "true" | "1" | "load") => true,
        _ => default,
    }
}

fn read_rss_kb() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: proc_pidinfo writes proc_taskinfo into our stack buffer with exact size.
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
            let ret = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&raw mut info).cast(),
                size,
            );
            if ret == size {
                return Some(info.pti_resident_size / 1024);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/self/status") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:")
                    && let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse().ok())
                {
                    return Some(kb);
                }
            }
        }
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut scene_path = "scenes/alpha_100k.ron".to_string();
    let mut ticks = 200u64;
    let mut workers = 4usize;
    let mut sim_workers = 4usize;
    let mut load = false;
    let mut load_mode = "pool".to_string();
    let mut render_tasks = 4usize;
    let mut burn = 1_000_000u64;
    let mut frame_ms = 16.6667f64;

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
            "--sim-workers" => {
                i += 1;
                sim_workers = args
                    .get(i)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(sim_workers);
            }
            "--load" => {
                i += 1;
                load = parse_bool(args.get(i), load);
            }
            "--load-mode" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    load_mode = v.clone();
                }
            }
            "--render-tasks" => {
                i += 1;
                render_tasks = args
                    .get(i)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(render_tasks);
            }
            "--burn-iters" => {
                i += 1;
                burn = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(burn);
            }
            "--frame-ms" => {
                i += 1;
                frame_ms = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(frame_ms);
            }
            _ => {}
        }
        i += 1;
    }

    let workers = workers.max(1);
    sim_workers = sim_workers.clamp(1, 16);
    // SAFETY: called once before spawning any threads and before any env read races.
    unsafe {
        std::env::set_var("CRAFT_SIM_WORKERS", sim_workers.to_string());
    }
    let global_pool = ComputeTaskPool::get_or_init(|| {
        TaskPoolBuilder::new()
            .num_threads(workers)
            .thread_name("bevy-v1-contention-compute".to_string())
            .build()
    });

    let ready = Arc::new((Mutex::new(false), Condvar::new()));
    let finished = Arc::new(AtomicBool::new(false));
    let ready_sim = Arc::clone(&ready);
    let finished_sim = Arc::clone(&finished);
    let scene_sim = scene_path.clone();

    let sim = std::thread::spawn(move || {
        let build_started = Instant::now();
        let scene = load_scene(&scene_sim).expect("load scene");
        let mut session = GameSession::from_scene(&scene).expect("build GameSession");
        let build_ms = build_started.elapsed().as_secs_f64() * 1000.0;
        session.set_stage_profiling(true);

        {
            let (lock, cvar) = &*ready_sim;
            let mut ready_flag = lock.lock().expect("ready lock");
            *ready_flag = true;
            cvar.notify_all();
        }

        let mut tick_ms = Vec::with_capacity(ticks as usize);
        let run_started = Instant::now();
        while (tick_ms.len() as u64) < ticks && session.winner().is_none() {
            let started = Instant::now();
            session.step();
            tick_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        let sim_wall_ms = run_started.elapsed().as_secs_f64() * 1000.0;
        let hash = session.state_hash();
        let stage_samples = session.sim().stage_samples().to_vec();
        let mut units_snapshot = Vec::new();
        session.sim().units_snapshot(&mut units_snapshot);
        let tick_count = session.tick_count();
        let sim_workers_actual = session.sim().parallel_workers();
        finished_sim.store(true, Ordering::Release);
        (
            build_ms,
            tick_ms,
            sim_wall_ms,
            hash,
            tick_count,
            units_snapshot.len(),
            stage_samples,
            sim_workers_actual,
        )
    });

    // Wait until the v1 session has completed scene/navigation setup.
    {
        let (lock, cvar) = &*ready;
        let mut ready_flag = lock.lock().expect("ready lock");
        while !*ready_flag {
            ready_flag = cvar.wait(ready_flag).expect("ready wait");
        }
    }

    let load_started = Instant::now();
    let mut waves = 0u64;
    let mut busy_ns = 0u128;
    let mut frames = 0u64;
    if load && load_mode == "frame" {
        let period = Duration::from_secs_f64(frame_ms.max(0.1) / 1000.0);
        let mut next_deadline = Instant::now() + period;
        while !finished.load(Ordering::Acquire) {
            let burst = Instant::now();
            let _ = global_pool.scope(|scope| {
                for _ in 0..render_tasks {
                    scope.spawn(async move { burn_iters(burn) });
                }
            });
            busy_ns += burst.elapsed().as_nanos();
            frames += 1;
            while !finished.load(Ordering::Acquire) {
                let now = Instant::now();
                if now >= next_deadline {
                    break;
                }
                std::thread::sleep((next_deadline - now).min(Duration::from_millis(2)));
            }
            next_deadline += period;
            if next_deadline < Instant::now() {
                next_deadline = Instant::now() + period;
            }
        }
    } else if load {
        while !finished.load(Ordering::Acquire) {
            let _ = global_pool.scope(|scope| {
                for _ in 0..render_tasks {
                    scope.spawn(async move { burn_iters(burn) });
                }
            });
            waves += 1;
        }
    }
    let load_ms = load_started.elapsed().as_secs_f64() * 1000.0;
    let (build_ms, tick_ms, sim_wall_ms, hash, tick_count, units, stages, sim_workers_actual) =
        sim.join().expect("v1 simulation worker");

    let mut ai_ms = 0.0;
    let mut acquire_ms = 0.0;
    let mut movement_ms = 0.0;
    let mut separation_ms = 0.0;
    let mut combat_ms = 0.0;
    let mut projectile_ms = 0.0;
    for s in &stages {
        ai_ms += s.ai_ms as f64;
        acquire_ms += s.acquire_ms as f64;
        movement_ms += s.movement_ms as f64;
        separation_ms += s.separation_ms as f64;
        combat_ms += s.combat_ms as f64;
        projectile_ms += s.projectile_ms as f64;
    }
    let n = stages.len().max(1) as f64;
    let out = json!({
        "probe": "craft-v1-pool-probe",
        "scene": scene_path,
        "ticks_requested": ticks,
        "ticks_run": tick_count,
        "workers": workers,
        "sim_workers": sim_workers_actual,
        "load": load,
        "load_mode": if load { load_mode } else { "off".to_string() },
        "render_tasks": render_tasks,
        "burn_iters": burn,
        "frame_ms": frame_ms,
        "contention": {
            "waves": waves,
            "frames": frames,
            "load_ms": load_ms,
            "busy_ms": busy_ns as f64 / 1_000_000.0,
            "busy_ms_per_frame": if frames > 0 { busy_ns as f64 / 1_000_000.0 / frames as f64 } else { 0.0 },
            "duty_ratio": if load_ms > 0.0 { (busy_ns as f64 / 1_000_000.0) / load_ms } else { 0.0 },
        },
        "build_ms": build_ms,
        "sim_wall_ms": sim_wall_ms,
        "rss_kb": read_rss_kb(),
        "units": units,
        "state_hash": format!("0x{hash:016x}"),
        "tick_ms": summarize(tick_ms),
        "stage_avg_ms": {
            "ai": ai_ms / n,
            "acquire": acquire_ms / n,
            "movement": movement_ms / n,
            "separation": separation_ms / n,
            "combat": combat_ms / n,
            "projectile": projectile_ms / n,
        },
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

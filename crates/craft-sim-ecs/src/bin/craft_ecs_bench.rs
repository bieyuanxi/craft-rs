#![recursion_limit = "512"]

//! ECS v3 headless benchmark：与 `craft-tools --headless` 对齐的关键 JSON 指标，
//! 并补充 warmup、RSS/CPU、流场预取隐藏成本与各阶段分布，避免只比较主线程平均值。

use std::path::PathBuf;
use std::time::Instant;

use bevy_app::App;
use craft_sim_ecs::{
    CombatScratch, EcsSimPlugin, EcsSnapshotBuffer, SimArrowShots, SimFlowPrefetch, SimNav,
    SimProjectiles, StageTimings, load_scene, setup_scene, step_fixed_tick, update_state_hash,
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
            "avg": 0.0, "min": 0.0, "p50": 0.0, "p95": 0.0, "p99": 0.0, "max": 0.0
        });
    }
    let sum: f64 = values.iter().sum();
    let avg = sum / values.len() as f64;
    values.sort_by(|a, b| a.total_cmp(b));
    let min = values[0];
    let max = *values.last().unwrap_or(&0.0);
    serde_json::json!({
        "avg": avg,
        "min": min,
        "p50": percentile(&values, 0.50),
        "p95": percentile(&values, 0.95),
        "p99": percentile(&values, 0.99),
        "max": max,
    })
}

fn avg_of(samples: &[StageTimings], f: impl Fn(&StageTimings) -> f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.iter().map(f).sum::<f64>() / samples.len() as f64
}

fn stage_series(samples: &[StageTimings], f: impl Fn(&StageTimings) -> f64) -> Vec<f64> {
    samples.iter().map(f).collect()
}

/// 当前进程常驻内存（KB）：Linux 读 /proc/self/status；macOS 用 proc_pidinfo；
/// 其余平台返回 None（外部脚本可用 /usr/bin/time 或 ps 补充）。
fn read_rss_kb() -> Option<u64> {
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
    #[cfg(target_os = "macos")]
    {
        // SAFETY: proc_pidinfo 写入调用方提供的 proc_taskinfo 缓冲区，尺寸与类型一致。
        let rss = unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
            let ret = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&raw mut info).cast(),
                size,
            );
            (ret == size).then_some(info.pti_resident_size / 1024)
        };
        if rss.is_some() {
            return rss;
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: getrusage 写入调用方提供的 rusage 结构，RUSAGE_SELF 恒定有效。
        unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) == 0 {
                let raw = usage.ru_maxrss.max(0) as u64;
                #[cfg(target_os = "macos")]
                {
                    return Some(raw / 1024);
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Some(raw);
                }
            }
        }
    }
    None
}

fn peak_rss_kb() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: getrusage 写入调用方提供的 rusage 结构，RUSAGE_SELF 恒定有效。
        unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) == 0 {
                let raw = usage.ru_maxrss.max(0) as u64;
                #[cfg(target_os = "macos")]
                {
                    return Some(raw / 1024);
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Some(raw);
                }
            }
        }
    }
    None
}

/// 进程用户态/内核态 CPU 时间（毫秒）；包含后台流场预取线程与私有池线程。
fn process_cpu_ms() -> Option<(f64, f64)> {
    #[cfg(unix)]
    {
        // SAFETY: getrusage 写入调用方提供的 rusage 结构，RUSAGE_SELF 恒定有效。
        unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) == 0 {
                let user =
                    usage.ru_utime.tv_sec as f64 * 1000.0 + usage.ru_utime.tv_usec as f64 / 1000.0;
                let sys =
                    usage.ru_stime.tv_sec as f64 * 1000.0 + usage.ru_stime.tv_usec as f64 / 1000.0;
                return Some((user, sys));
            }
        }
    }
    None
}

struct Args {
    scene: PathBuf,
    ticks: u64,
    warmup: u64,
    workers: usize,
    report: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        scene: PathBuf::from("scenes/alpha_10k.ron"),
        ticks: 200,
        warmup: 0,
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
            "--warmup" => {
                args.warmup = it
                    .next()
                    .ok_or("--warmup 缺少取值")?
                    .parse()
                    .map_err(|_| "--warmup 非法")?;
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
                    "craft-ecs-bench --scene <FILE> [--ticks N] [--warmup N] [--workers N] [--report FILE]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("未知参数 `{other}`")),
        }
    }
    Ok(args)
}

fn main() {
    let program_start = Instant::now();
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

    for _ in 0..args.warmup {
        let world = app.world_mut();
        step_fixed_tick(world);
    }
    let run_start = Instant::now();
    let mut tick_ms = Vec::with_capacity(args.ticks as usize);
    let mut sim_ms = Vec::with_capacity(args.ticks as usize);
    let mut stage_samples: Vec<StageTimings> = Vec::with_capacity(args.ticks as usize);
    let mut alive_per_tick: Vec<usize> = Vec::with_capacity(args.ticks as usize);
    let mut projectile_per_tick: Vec<usize> = Vec::with_capacity(args.ticks as usize);
    let mut arrow_per_tick: Vec<usize> = Vec::with_capacity(args.ticks as usize);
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
        stage_samples.push(timings);
        alive_per_tick.push(app.world().resource::<EcsSnapshotBuffer>().units.len());
        projectile_per_tick.push(app.world().resource::<SimProjectiles>().items.len());
        arrow_per_tick.push(app.world().resource::<SimArrowShots>().pending_count());
    }
    let wall_ms = run_start.elapsed().as_secs_f64() * 1000.0;
    let hash_started = Instant::now();
    let state_hash = update_state_hash(app.world_mut());
    let hash_ms = hash_started.elapsed().as_secs_f64() * 1000.0;
    let total_wall_ms = program_start.elapsed().as_secs_f64() * 1000.0;
    let (cpu_user_ms, cpu_sys_ms) =
        process_cpu_ms().map_or((None, None), |(u, s)| (Some(u), Some(s)));
    let world = app.world();
    let snap = world.resource::<EcsSnapshotBuffer>();
    let nav = world.resource::<SimNav>();
    let prefetch = world.resource::<SimFlowPrefetch>().metrics();
    let stage_ms = serde_json::json!({
        "ai_avg": avg_of(&stage_samples, |s| s.ai_ms),
        "acquire_avg": avg_of(&stage_samples, |s| s.acquire_ms),
        "acquire_grid_avg": avg_of(&stage_samples, |s| s.acquire_grid_ms),
        "acquire_refresh_avg": avg_of(&stage_samples, |s| s.acquire_refresh_ms),
        "acquire_assign_avg": avg_of(&stage_samples, |s| s.acquire_assign_ms),
        "skirmish_avg": avg_of(&stage_samples, |s| s.skirmish_ms),
        "movement_avg": avg_of(&stage_samples, |s| s.movement_ms),
        "separation_avg": avg_of(&stage_samples, |s| s.separation_ms),
        "combat_avg": avg_of(&stage_samples, |s| s.combat_ms),
        "combat_decide_avg": avg_of(&stage_samples, |s| s.combat_decide_ms),
        "combat_apply_avg": avg_of(&stage_samples, |s| s.combat_apply_ms),
        "combat_special_avg": avg_of(&stage_samples, |s| s.combat_special_ms),
        "projectile_avg": avg_of(&stage_samples, |s| s.projectile_ms),
        "flow_avg": avg_of(&stage_samples, |s| s.flow_ms),
        "flow_sync_avg": avg_of(&stage_samples, |s| s.flow_sync_ms),
        "terrain_avg": avg_of(&stage_samples, |s| s.terrain_ms),
        "fire_avg": avg_of(&stage_samples, |s| s.fire_ms),
        "snapshot_avg": avg_of(&stage_samples, |s| s.snapshot_ms),
    });
    let stage_stats = serde_json::json!({
        "ai": summarize(stage_series(&stage_samples, |s| s.ai_ms)),
        "acquire": summarize(stage_series(&stage_samples, |s| s.acquire_ms)),
        "acquire_grid": summarize(stage_series(&stage_samples, |s| s.acquire_grid_ms)),
        "acquire_refresh": summarize(stage_series(&stage_samples, |s| s.acquire_refresh_ms)),
        "skirmish": summarize(stage_series(&stage_samples, |s| s.skirmish_ms)),
        "movement": summarize(stage_series(&stage_samples, |s| s.movement_ms)),
        "separation": summarize(stage_series(&stage_samples, |s| s.separation_ms)),
        "combat": summarize(stage_series(&stage_samples, |s| s.combat_ms)),
        "combat_decide": summarize(stage_series(&stage_samples, |s| s.combat_decide_ms)),
        "combat_apply": summarize(stage_series(&stage_samples, |s| s.combat_apply_ms)),
        "combat_special": summarize(stage_series(&stage_samples, |s| s.combat_special_ms)),
        "projectile": summarize(stage_series(&stage_samples, |s| s.projectile_ms)),
        "flow": summarize(stage_series(&stage_samples, |s| s.flow_ms)),
        "flow_sync": summarize(stage_series(&stage_samples, |s| s.flow_sync_ms)),
        "terrain": summarize(stage_series(&stage_samples, |s| s.terrain_ms)),
        "fire": summarize(stage_series(&stage_samples, |s| s.fire_ms)),
        "snapshot": summarize(stage_series(&stage_samples, |s| s.snapshot_ms)),
    });
    let first_tick_ms = tick_ms.first().copied().unwrap_or(0.0);
    let mut alive_by_kind = std::collections::BTreeMap::new();
    let mut alive_by_state = std::collections::BTreeMap::new();
    for unit in &snap.units {
        *alive_by_kind
            .entry(unit.kind.tag().to_string())
            .or_insert(0usize) += 1;
        *alive_by_state
            .entry(unit.state.tag().to_string())
            .or_insert(0usize) += 1;
    }
    let active_units = avg_of(&stage_samples, |s| f64::from(s.combat_active));
    let in_range_units = avg_of(&stage_samples, |s| f64::from(s.combat_in_range));
    let melee_in_range_units = avg_of(&stage_samples, |s| f64::from(s.combat_melee_in_range));
    let combat_actions = avg_of(&stage_samples, |s| f64::from(s.combat_actions));
    let shots_avg_by_kind: Vec<f64> = (0..9)
        .map(|k| avg_of(&stage_samples, |s| f64::from(s.combat_shots[k])))
        .collect();
    let shots_total_avg: f64 = (0..args.ticks as usize)
        .map(|i| stage_samples[i].combat_shots.iter().sum::<u32>() as f64)
        .sum::<f64>()
        / args.ticks.max(1) as f64;
    let shots_total_peak = (0..args.ticks as usize)
        .map(|i| stage_samples[i].combat_shots.iter().sum::<u32>())
        .max()
        .unwrap_or(0);
    let unique_shooters = world.resource::<CombatScratch>().unique_shooters_by_kind();
    let total_shots = world.resource::<CombatScratch>().total_shots();
    let shot_totals: Vec<u32> = (0..args.ticks as usize)
        .map(|i| stage_samples[i].combat_shots.iter().sum::<u32>())
        .collect();
    let first_shot_tick = shot_totals
        .iter()
        .position(|&n| n > 0)
        .map(|i| i as u64 + 1);
    let last_shot_tick = shot_totals
        .iter()
        .rposition(|&n| n > 0)
        .map(|i| i as u64 + 1);
    let ticks_with_shots = shot_totals.iter().filter(|&&n| n > 0).count() as u64;
    let mean_shots_per_shot_tick = if ticks_with_shots == 0 {
        0.0
    } else {
        total_shots as f64 / ticks_with_shots as f64
    };
    let mut initial_by_kind = std::collections::BTreeMap::new();
    for dep in &scene.deployments {
        let n = dep.count * dep.squads_x.max(1) * dep.squads_z.max(1);
        *initial_by_kind
            .entry(dep.kind.tag().to_string())
            .or_insert(0usize) += n;
    }
    let first_tick_with = |pred: &dyn Fn(usize) -> bool| -> Option<u64> {
        (0..args.ticks as usize)
            .find(|&i| pred(i))
            .map(|i| i as u64 + 1)
    };
    let first_in_range_tick = first_tick_with(&|i| stage_samples[i].combat_in_range > 0);
    let first_melee_in_range_tick =
        first_tick_with(&|i| stage_samples[i].combat_melee_in_range > 0);
    let first_action_tick = first_tick_with(&|i| stage_samples[i].combat_actions > 0);
    let first_death_tick = (0..args.ticks as usize)
        .find(|&i| alive_per_tick[i] < setup.units)
        .map(|i| i as u64 + 1);
    let first_projectile_tick = first_tick_with(&|i| projectile_per_tick[i] > 0);
    let peak_projectiles = projectile_per_tick.iter().copied().max().unwrap_or(0);
    let avg_projectiles = if projectile_per_tick.is_empty() {
        0.0
    } else {
        projectile_per_tick.iter().sum::<usize>() as f64 / projectile_per_tick.len() as f64
    };
    let peak_arrows = arrow_per_tick.iter().copied().max().unwrap_or(0);
    let avg_arrows = if arrow_per_tick.is_empty() {
        0.0
    } else {
        arrow_per_tick.iter().sum::<usize>() as f64 / arrow_per_tick.len() as f64
    };
    let arrow_totals = {
        let a = world.resource::<SimArrowShots>();
        (a.total_fired, a.total_impacted, a.total_missed)
    };
    let report = serde_json::json!({
        "scene": scene.name,
        "scene_path": args.scene.to_string_lossy(),
        "workers": args.workers,
        "warmup_ticks": args.warmup,
        "ticks": args.ticks,
        "build_ms": setup.build_ms,
        "wall_ms": wall_ms,
        "total_wall_ms": total_wall_ms,
        "cpu_user_ms": cpu_user_ms,
        "cpu_sys_ms": cpu_sys_ms,
        "rss_kb": read_rss_kb(),
        "peak_rss_kb": peak_rss_kb(),
        "units": setup.units,
        "squads": setup.squads,
        "unique_flow_targets": setup.unique_flow_targets,
        "tick_ms": summarize(tick_ms),
        "first_tick_ms": first_tick_ms,
        "sim_ms": summarize(sim_ms),
        "stage_ms": stage_ms,
        "stage_stats": stage_stats,
        "combat_active_avg": active_units,
        "combat_in_range_avg": in_range_units,
        "combat_melee_in_range_avg": melee_in_range_units,
        "combat_actions_avg": combat_actions,
        "combat_shots_avg_by_kind": shots_avg_by_kind,
        "combat_shots_total_avg": shots_total_avg,
        "combat_shots_total_peak": shots_total_peak,
        "unique_shooters_by_kind": unique_shooters,
        "total_shots": total_shots,
        "contact": {
            "first_in_range_tick": first_in_range_tick,
            "first_melee_in_range_tick": first_melee_in_range_tick,
            "first_action_tick": first_action_tick,
            "first_death_tick": first_death_tick,
            "first_shot_tick": first_shot_tick,
            "last_shot_tick": last_shot_tick,
            "ticks_with_shots": ticks_with_shots,
            "zero_shot_ticks": args.ticks.saturating_sub(ticks_with_shots),
            "mean_shots_per_shot_tick": mean_shots_per_shot_tick,
            "first_projectile_tick": first_projectile_tick,
            "peak_projectiles": peak_projectiles,
            "avg_projectiles": avg_projectiles,
            "peak_arrows": peak_arrows,
            "avg_arrows": avg_arrows,
        },
        "alive_units": snap.units.len(),
        "alive_by_kind": alive_by_kind,
        "initial_by_kind": initial_by_kind,
        "alive_by_state": alive_by_state,
        "deaths": setup.units.saturating_sub(snap.units.len()),
        "projectiles": world.resource::<SimProjectiles>().items.len(),
        "arrows_pending": world.resource::<SimArrowShots>().pending_count(),
        "peak_arrows": peak_arrows,
        "avg_arrows": avg_arrows,
        "arrows_fired_total": arrow_totals.0,
        "arrows_impacted_total": arrow_totals.1,
        "arrows_missed_total": arrow_totals.2,
        "flow_computed_total": nav.flow_computed_total,
        "flow_reserved_total": nav.flow_reserved_total,
        "flow_prefetch": {
            "submitted": prefetch.submitted,
            "worker_count": prefetch.worker_count,
            "worker_ms": prefetch.worker_ns as f64 / 1_000_000.0,
            "staged_hits": prefetch.staged_hits,
            "sync_fallbacks": prefetch.sync_fallbacks,
        },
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

//! Same-scene v1 `GameSession` vs v2 clean-slate semantic/event comparison harness.
//!
//! This is the first step of differential validation: it does not require hash equality yet;
//! it reports alive/team/kind counts, per-unit field divergence, projectile/fire counts and
//! cumulative event counters at checkpoints so semantic gaps are actionable.

use std::collections::BTreeMap;
use std::time::Instant;

use craft_game::{GameSession, load_scene};
use craft_sim_api::{FirePatchSnapshot, ProjectileSnapshot, SimEvent, SimSnapshot, UnitState};
use craft_sim_bevy::ScenarioSpec;
use craft_sim_bevy::native::{
    NativeArch, NativeOptions, PoolMode, build_native_app, native_state_hash, native_stats,
    snapshot_native_events, snapshot_native_fire_patches, snapshot_native_projectiles,
    snapshot_native_sim, step_native_app,
};
use craft_sim_kernel::UnitKind;

#[derive(Default)]
struct DiffReport {
    tick: u64,
    v1_alive: usize,
    v2_alive: usize,
    common_alive: usize,
    only_v1_alive: usize,
    only_v2_alive: usize,
    pos_mean: f64,
    pos_p95: f64,
    pos_max: f64,
    pos_max_unit: Option<(u32, UnitKind, u8, craft_core::Vec3, craft_core::Vec3)>,
    hp_abs_mean: f64,
    morale_abs_mean: f64,
    attack_phase_mismatch: usize,
    state_mismatch: usize,
    v1_projectiles: usize,
    v2_projectiles: usize,
    v1_fires: usize,
    v2_fires: usize,
    v1_team_alive: BTreeMap<u8, usize>,
    v2_team_alive: BTreeMap<u8, usize>,
    v1_kind_alive: [usize; 9],
    v2_kind_alive: [usize; 9],
}

fn take_alive_sorted(mut v: Vec<SimSnapshot>) -> Vec<SimSnapshot> {
    v.retain(|s| s.state != UnitState::Dead);
    v.sort_unstable_by_key(|s| s.id.0);
    v
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p / 100.0).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn compare_snapshots(
    tick: u64,
    v1_raw: &[SimSnapshot],
    v2_raw: &[SimSnapshot],
    v1_projectiles: &[ProjectileSnapshot],
    v2_projectiles: &[ProjectileSnapshot],
    v1_fires: &[FirePatchSnapshot],
    v2_fires: &[FirePatchSnapshot],
) -> DiffReport {
    let v1 = take_alive_sorted(v1_raw.to_vec());
    let v2 = take_alive_sorted(v2_raw.to_vec());
    let mut rep = DiffReport {
        tick,
        v1_alive: v1.len(),
        v2_alive: v2.len(),
        v1_projectiles: v1_projectiles.len(),
        v2_projectiles: v2_projectiles.len(),
        v1_fires: v1_fires.len(),
        v2_fires: v2_fires.len(),
        ..Default::default()
    };
    for s in &v1 {
        *rep.v1_team_alive.entry(s.team.0).or_default() += 1;
        if s.kind.index() < 9 {
            rep.v1_kind_alive[s.kind.index()] += 1;
        }
    }
    for s in &v2 {
        *rep.v2_team_alive.entry(s.team.0).or_default() += 1;
        if s.kind.index() < 9 {
            rep.v2_kind_alive[s.kind.index()] += 1;
        }
    }
    let mut pos_diffs = Vec::new();
    let mut hp_sum = 0.0;
    let mut morale_sum = 0.0;
    let mut i = 0usize;
    let mut j = 0usize;
    while i < v1.len() && j < v2.len() {
        let a = &v1[i];
        let b = &v2[j];
        match a.id.0.cmp(&b.id.0) {
            std::cmp::Ordering::Less => {
                rep.only_v1_alive += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                rep.only_v2_alive += 1;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                rep.common_alive += 1;
                let dx = (a.pos.x - b.pos.x) as f64;
                let dy = (a.pos.y - b.pos.y) as f64;
                let dz = (a.pos.z - b.pos.z) as f64;
                let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                pos_diffs.push(dist);
                if dist > rep.pos_max {
                    rep.pos_max = dist;
                    rep.pos_max_unit = Some((a.id.0, a.kind, a.team.0, a.pos, b.pos));
                }
                hp_sum += (a.hp_ratio - b.hp_ratio).abs() as f64;
                morale_sum += (a.morale - b.morale).abs() as f64;
                if a.attack_phase != b.attack_phase {
                    rep.attack_phase_mismatch += 1;
                }
                if a.state != b.state {
                    rep.state_mismatch += 1;
                }
                i += 1;
                j += 1;
            }
        }
    }
    rep.only_v1_alive += v1.len() - i;
    rep.only_v2_alive += v2.len() - j;
    if !pos_diffs.is_empty() {
        pos_diffs.sort_by(|a, b| a.total_cmp(b));
        rep.pos_mean = pos_diffs.iter().sum::<f64>() / pos_diffs.len() as f64;
        rep.pos_p95 = percentile(&pos_diffs, 95.0);
        rep.pos_max = *pos_diffs.last().unwrap_or(&0.0);
        rep.hp_abs_mean = hp_sum / pos_diffs.len() as f64;
        rep.morale_abs_mean = morale_sum / pos_diffs.len() as f64;
    }
    rep
}

fn print_report(rep: &DiffReport, final_hashes: Option<(u64, u64)>) {
    let team = |m: &BTreeMap<u8, usize>| {
        m.iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let kind_diffs: Vec<String> = UnitKind::ALL
        .into_iter()
        .filter_map(|k| {
            let a = rep.v1_kind_alive[k.index()];
            let b = rep.v2_kind_alive[k.index()];
            (a != b).then(|| format!("{}:{a}/{b}", k.def().id))
        })
        .collect();
    println!(
        "tick={:>5} alive={}/{} common={} only_v1={} only_v2={} team=[{} | {}] kind_diff=[{}]",
        rep.tick,
        rep.v1_alive,
        rep.v2_alive,
        rep.common_alive,
        rep.only_v1_alive,
        rep.only_v2_alive,
        team(&rep.v1_team_alive),
        team(&rep.v2_team_alive),
        kind_diffs.join(" ")
    );
    println!(
        "          pos(mean/p95/max)={:.3}/{:.3}/{:.3} hp_abs={:.4} morale_abs={:.4} phase_mismatch={} state_mismatch={} proj={}/{} fire={}/{}",
        rep.pos_mean,
        rep.pos_p95,
        rep.pos_max,
        rep.hp_abs_mean,
        rep.morale_abs_mean,
        rep.attack_phase_mismatch,
        rep.state_mismatch,
        rep.v1_projectiles,
        rep.v2_projectiles,
        rep.v1_fires,
        rep.v2_fires
    );
    if rep.pos_max > 0.01
        && let Some((id, kind, team, p1, p2)) = rep.pos_max_unit
    {
        println!(
            "          worst_pos unit={id} kind={:?} team={team} v1=({:.3},{:.3},{:.3}) v2=({:.3},{:.3},{:.3})",
            kind, p1.x, p1.y, p1.z, p2.x, p2.y, p2.z
        );
    }
    if let Some((h1, h2)) = final_hashes {
        println!("final_state_hash v1=0x{h1:016x} v2=0x{h2:016x} (not expected equal yet)");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut scene_path = "scenes/fire_pot_demo.ron".to_string();
    let mut ticks = 60u64;
    let mut interval = 15u64;
    let mut workers = 4usize;
    let mut multi_executor = false;
    let mut arch = NativeArch::Direct;
    let mut prod_full = true;
    let mut i = 1;
    while i < args.len() {
        let get = |i: usize| args.get(i).cloned();
        match args[i].as_str() {
            "--scene" => {
                i += 1;
                scene_path = get(i).unwrap_or_else(|| panic!("--scene requires value"));
            }
            "--ticks" => {
                i += 1;
                ticks = get(i).and_then(|v| v.parse().ok()).unwrap_or(ticks);
            }
            "--interval" => {
                i += 1;
                interval = get(i).and_then(|v| v.parse().ok()).unwrap_or(interval);
            }
            "--workers" => {
                i += 1;
                workers = get(i).and_then(|v| v.parse().ok()).unwrap_or(workers);
            }
            "--executor" => {
                i += 1;
                multi_executor = get(i).is_some_and(|v| v == "multi");
            }
            "--arch" => {
                i += 1;
                arch = match get(i).as_deref() {
                    Some("dataflow") => NativeArch::Dataflow,
                    _ => NativeArch::Direct,
                };
            }
            "--prod-full" => {
                i += 1;
                prod_full = get(i).is_some_and(|v| matches!(v.as_str(), "on" | "true" | "1"));
            }
            "--help" | "-h" => {
                println!(
                    "craft-compare --scene FILE [--ticks N] [--interval N] [--workers N] [--executor single|multi] [--arch direct|dataflow] [--prod-full on|off]"
                );
                return;
            }
            other => panic!("unknown argument: {other}"),
        }
        i += 1;
    }

    let scene = load_scene(&scene_path).expect("load v1 scene");
    let ron_text = std::fs::read_to_string(&scene_path).expect("read scene text");
    let mut v1 = GameSession::from_scene(&scene).expect("build v1 session");
    v1.set_continue_after_winner(true);
    let spec = ScenarioSpec {
        units: 0,
        map_size_x: scene.map.size_x,
        map_size_z: scene.map.size_z,
        seed: 0,
        scene_path: None,
        scene_ron: Some(ron_text),
    };
    let options = NativeOptions {
        workers,
        multithreaded_executor: multi_executor,
        arch,
        intra_parallel: true,
        caps: false,
        aim_work: 1,
        pool_mode: PoolMode::Shared,
        acquire: false,
        combat_prod: false,
        sep_prod: false,
        prod_full,
    };
    let t0 = Instant::now();
    let mut app = build_native_app(spec, options);
    eprintln!("v2 build_ms={:.2}", t0.elapsed().as_secs_f64() * 1000.0);

    let mut v1_units = Vec::new();
    let mut v2_units = Vec::new();
    let mut v1_proj = Vec::new();
    let mut v2_proj = Vec::new();
    let mut v1_fire = Vec::new();
    let mut v2_fire = Vec::new();
    let mut v2_events: Vec<SimEvent> = Vec::new();

    let snapshot_v1 = |session: &GameSession,
                       units: &mut Vec<SimSnapshot>,
                       proj: &mut Vec<ProjectileSnapshot>,
                       fire: &mut Vec<FirePatchSnapshot>| {
        session.sim().units_snapshot(units);
        session.sim().projectiles_snapshot(proj);
        session.sim().fire_patches_snapshot(fire);
    };

    snapshot_v1(&v1, &mut v1_units, &mut v1_proj, &mut v1_fire);
    snapshot_native_sim(&mut app, &mut v2_units);
    snapshot_native_projectiles(&mut app, &mut v2_proj);
    snapshot_native_fire_patches(&mut app, &mut v2_fire);
    let rep = compare_snapshots(
        0, &v1_units, &v2_units, &v1_proj, &v2_proj, &v1_fire, &v2_fire,
    );
    print_report(&rep, None);

    for tick in 1..=ticks {
        v1.step();
        step_native_app(&mut app);
        if tick % interval.max(1) == 0 || tick == ticks {
            snapshot_v1(&v1, &mut v1_units, &mut v1_proj, &mut v1_fire);
            snapshot_native_sim(&mut app, &mut v2_units);
            snapshot_native_projectiles(&mut app, &mut v2_proj);
            snapshot_native_fire_patches(&mut app, &mut v2_fire);
            v2_events.clear();
            snapshot_native_events(&mut app, &mut v2_events);
            let rep = compare_snapshots(
                tick, &v1_units, &v2_units, &v1_proj, &v2_proj, &v1_fire, &v2_fire,
            );
            print_report(&rep, None);
            let st = native_stats(&app);
            println!(
                "          cumulative v1 deaths/explosions={}/{} v2 deaths/explosions={}/{} v2_shots={} impacts={} fire_ignited={} damage_events={} routing={} spins={} heavy={} swaps={}",
                v1.deaths(),
                v1.explosions(),
                st.deaths,
                st.explosions,
                st.shots,
                st.impacts,
                st.fire_ignited,
                st.damage_events,
                st.routing_events,
                st.spin_casts,
                st.heavy_hits,
                st.weapon_swaps
            );
            let _ = &v2_events;
        }
    }
    println!(
        "final_tick={ticks} final_state_hash v1=0x{:016x} v2=0x{:016x} (not expected equal yet)",
        v1.state_hash(),
        native_state_hash(&app)
    );
}

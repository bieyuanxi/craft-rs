//! Bevy-native v2 PoC (issue #71, Phase 0/1 scaffold).
//!
//! 目标：验证模块化 Bevy ECS/App 插件与显式 Schedule 在固定 tick 下的
//! 依赖边界、确定性与可扩展结构；性能敏感内核保留为纯 Rust 结构并通过
//! 稳定 SimId 与 ECS 交互。

pub mod components;
pub mod extension;
pub mod movement;
pub mod native;
mod native_acquire;
mod native_full;
mod native_sep_prod;
pub mod resources;
pub mod scene;
pub mod schedule;
pub mod separation;
pub mod snapshot;

use std::time::Instant;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::{LogLevel, ScheduleBuildSettings};
use craft_core::Vec2;
use craft_nav::{FlowField, NavGrid};

use crate::components::{
    BlueprintTag, SimHealth, SimId, SimLod, SimMotion, SimMoveStats, SimOrder, SimPose, SimTeam,
};
pub use crate::resources::ScenarioSpec;
use crate::resources::{
    ParallelOptions, SimClock, SimConfig, SimEntityIndex, SimNav, SnapshotBuffer, StageDurations,
    StaticCatalog,
};
use crate::schedule::{SimSet, SimTick};

pub struct CoreSimPlugin;

impl Plugin for CoreSimPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SimConfig>()
            .init_resource::<SimClock>()
            .init_resource::<StageDurations>()
            .init_resource::<SnapshotBuffer>()
            .init_resource::<StaticCatalog>()
            .init_resource::<SimEntityIndex>()
            .init_resource::<ParallelOptions>()
            .init_resource::<separation::SepScratch>();
        app.init_schedule(SimTick);
        app.init_schedule(Startup);
        app.configure_sets(
            SimTick,
            (
                SimSet::TickBegin,
                SimSet::Acquire,
                SimSet::Movement,
                SimSet::Separation,
                SimSet::Combat,
                SimSet::Projectile,
                SimSet::Snapshot,
            )
                .chain(),
        );
        if let Some(schedule) = app.get_schedule_mut(SimTick) {
            schedule.set_build_settings(ScheduleBuildSettings {
                ambiguity_detection: LogLevel::Error,
                hierarchy_detection: LogLevel::Error,
                ..Default::default()
            });
        }
        app.add_systems(SimTick, tick_begin.in_set(SimSet::TickBegin));
    }
}

pub struct ScenarioPlugin;

impl Plugin for ScenarioPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup_scenario);
    }
}

pub struct MovementPlugin;

impl Plugin for MovementPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(SimTick, movement::move_units.in_set(SimSet::Movement));
    }
}

pub struct SeparationPlugin;

impl Plugin for SeparationPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            SimTick,
            separation::separate_units.in_set(SimSet::Separation),
        );
    }
}

pub struct SnapshotPlugin;

impl Plugin for SnapshotPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(SimTick, snapshot::snapshot_units.in_set(SimSet::Snapshot));
    }
}

pub fn tick_begin(mut clock: ResMut<SimClock>, mut stages: ResMut<StageDurations>) {
    clock.tick = clock.tick.wrapping_add(1);
    stages.ai_ms = 0.0;
    stages.acquire_ms = 0.0;
    stages.movement_ms = 0.0;
    stages.separation_ms = 0.0;
    stages.combat_ms = 0.0;
    stages.projectile_ms = 0.0;
    stages.snapshot_ms = 0.0;
}

type PocUnitBundle = (
    SimId,
    SimTeam,
    BlueprintTag,
    SimPose,
    SimMoveStats,
    SimOrder,
    SimHealth,
    SimMotion,
    SimLod,
);

/// Exclusive startup system: builds nav/flow resources and spawns the PoC army from data.
pub fn setup_scenario(world: &mut World) {
    let spec = world.resource::<ScenarioSpec>().clone();
    let catalog = world.resource::<StaticCatalog>().clone();
    let parsed = spec
        .scene_path
        .as_deref()
        .map(scene::load_scene)
        .transpose()
        .unwrap_or_else(|err| panic!("{err}"));
    let (map_x, map_z, tick_hz, seed, deployments) = if let Some(scene) = &parsed {
        (
            scene.map.size_x.max(64),
            scene.map.size_z.max(64),
            scene.tick_hz.max(1),
            scene.seed,
            Some(scene.deployments.as_slice()),
        )
    } else {
        (
            spec.map_size_x.max(64),
            spec.map_size_z.max(64),
            32,
            spec.seed,
            None,
        )
    };
    world.resource_mut::<SimConfig>().tick_hz = tick_hz;
    world.resource_mut::<SimConfig>().seed = seed;
    let grid = NavGrid::from_surface_heights(
        map_x,
        map_z,
        1.0,
        Vec2::ZERO,
        3.0,
        vec![Some(0.0); map_x * map_z],
    );
    let target_cell = (map_x as i32 / 2, map_z as i32 / 2);
    let flow = FlowField::compute(&grid, target_cell);
    let center = Vec2::new(map_x as f32 * 0.5, map_z as f32 * 0.5);

    world.insert_resource(SimEntityIndex::default());
    world.insert_resource(SimNav { grid, flow });

    let templates = &catalog.templates;
    let mut batch: Vec<PocUnitBundle> = Vec::new();
    let mut next_id = 0u32;

    if let Some(deployments) = deployments {
        for dep in deployments {
            let template = templates[dep.kind.index() % templates.len()];
            let total = dep.squads_x * dep.squads_z * dep.count;
            batch.reserve(total);
            let order_target = Vec2::new(
                dep.order.target().map_or(center.x, |p| p.0),
                dep.order.target().map_or(center.y, |p| p.1),
            );
            let side = (dep.count as f64).sqrt().ceil().max(1.0) as usize;
            let spacing = template.radius * 2.0 + 0.4;
            for iz in 0..dep.squads_z {
                for ix in 0..dep.squads_x {
                    let center_squad = Vec2::new(
                        dep.origin.0 + ix as f32 * dep.stride.0,
                        dep.origin.1 + iz as f32 * dep.stride.1,
                    );
                    for member in 0..dep.count {
                        let col = member % side;
                        let row = member / side;
                        let x = (col as f32 - (side as f32 - 1.0) * 0.5) * spacing;
                        let z = (row as f32 - (side as f32 - 1.0) * 0.5) * spacing;
                        let pos = center_squad + Vec2::new(x, z);
                        batch.push((
                            SimId(next_id),
                            SimTeam(dep.team),
                            BlueprintTag(dep.kind.index() as u16),
                            SimPose { pos, yaw: 0.0 },
                            SimMoveStats {
                                speed: template.speed,
                                radius: template.radius,
                                mass: template.mass,
                            },
                            SimOrder {
                                target: order_target,
                            },
                            SimHealth {
                                hp: template.max_hp,
                                max_hp: template.max_hp,
                            },
                            SimMotion::default(),
                            SimLod {
                                stride: 1,
                                phase: 0,
                            },
                        ));
                        next_id += 1;
                    }
                }
            }
        }
    } else {
        let count = spec.units;
        let half_span = map_x.min(map_z) as f32 * 0.375;
        let cols = (count as f64).sqrt().ceil().max(1.0) as usize;
        let rows = count.div_ceil(cols).max(1);
        let sx = half_span * 2.0 / cols as f32;
        let sz = half_span * 2.0 / rows as f32;
        let origin_x = map_x as f32 * 0.5 - half_span;
        let origin_z = map_z as f32 * 0.5 - half_span;
        batch.reserve(count);
        for idx in 0..count {
            let template = templates[idx % templates.len()];
            let col = idx % cols;
            let row = idx / cols;
            let pos = Vec2::new(origin_x + col as f32 * sx, origin_z + row as f32 * sz);
            batch.push((
                SimId(idx as u32),
                SimTeam((idx % 2) as u8),
                BlueprintTag(template.tag),
                SimPose { pos, yaw: 0.0 },
                SimMoveStats {
                    speed: template.speed,
                    radius: template.radius,
                    mass: template.mass,
                },
                SimOrder { target: center },
                SimHealth {
                    hp: template.max_hp,
                    max_hp: template.max_hp,
                },
                SimMotion::default(),
                SimLod {
                    stride: 1,
                    phase: 0,
                },
            ));
        }
    }
    let entities: Vec<Entity> = world.spawn_batch(batch).collect();
    world.resource_mut::<SimEntityIndex>().entities = entities;
}

/// Build the minimal Bevy App with the PoC plugins and run one setup + fixed ticks.
pub fn run_poc(spec: ScenarioSpec, ticks: u64) -> PocReport {
    run_poc_with(spec, ticks, 1, false)
}

/// Run the PoC with explicit worker count and optional Bevy MultiThreadedExecutor.
pub fn run_poc_with(
    spec: ScenarioSpec,
    ticks: u64,
    workers: usize,
    multithreaded_executor: bool,
) -> PocReport {
    use bevy_app::App;
    use bevy_ecs::schedule::{MultiThreadedExecutor, SingleThreadedExecutor};
    let workers = workers.max(1);
    if workers > 1 || multithreaded_executor {
        let _ = bevy_tasks::ComputeTaskPool::get_or_init(|| {
            bevy_tasks::TaskPoolBuilder::new()
                .num_threads(workers)
                .thread_name("bevy-v2-compute".to_string())
                .build()
        });
    }
    let build_start = Instant::now();
    let mut app = App::new();
    app.insert_resource(SimConfig::default());
    app.insert_resource(spec);
    app.insert_resource(ParallelOptions { workers });
    app.add_plugins((
        CoreSimPlugin,
        ScenarioPlugin,
        MovementPlugin,
        SeparationPlugin,
        SnapshotPlugin,
    ));
    app.finish();
    app.cleanup();
    if let Some(schedule) = app.get_schedule_mut(SimTick) {
        if multithreaded_executor {
            schedule.set_executor(MultiThreadedExecutor::new());
        } else {
            // `bevy_ecs` 启用 `multi_threaded` 后默认 executor 变为 MultiThreaded；
            // 需要显式设置单线程 executor，才能让串行基线/CLI 语义名实相符。
            schedule.set_executor(SingleThreadedExecutor::new());
        }
    }
    app.world_mut().run_schedule(Startup);
    let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;
    let cap = ticks as usize;
    let mut tick_ms = Vec::with_capacity(cap);
    let mut ai_ms = Vec::with_capacity(cap);
    let mut acquire_ms = Vec::with_capacity(cap);
    let mut movement_ms = Vec::with_capacity(cap);
    let mut separation_ms = Vec::with_capacity(cap);
    let mut combat_ms = Vec::with_capacity(cap);
    let mut projectile_ms = Vec::with_capacity(cap);
    let mut snapshot_ms = Vec::with_capacity(cap);
    for _ in 0..ticks {
        let start = Instant::now();
        app.world_mut().run_schedule(SimTick);
        tick_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        let stages = *app.world().resource::<StageDurations>();
        ai_ms.push(stages.ai_ms as f64);
        acquire_ms.push(stages.acquire_ms as f64);
        movement_ms.push(stages.movement_ms as f64);
        separation_ms.push(stages.separation_ms as f64);
        combat_ms.push(stages.combat_ms as f64);
        projectile_ms.push(stages.projectile_ms as f64);
        snapshot_ms.push(stages.snapshot_ms as f64);
    }
    let out = app.world().resource::<SnapshotBuffer>();
    PocReport {
        units: out.units.len(),
        ticks,
        build_ms,
        tick_ms,
        ai_ms,
        acquire_ms,
        movement_ms,
        separation_ms,
        combat_ms,
        projectile_ms,
        snapshot_ms,
        state_hash: out.hash,
        entity_count: app.world().entities().len() as usize,
        rss_kb: read_rss_kb(),
        workers,
        executor: if multithreaded_executor {
            "bevy-multi-threaded"
        } else {
            "single-threaded"
        },
    }
}

pub struct PocReport {
    pub units: usize,
    pub ticks: u64,
    pub build_ms: f64,
    pub tick_ms: Vec<f64>,
    pub ai_ms: Vec<f64>,
    pub acquire_ms: Vec<f64>,
    pub movement_ms: Vec<f64>,
    pub separation_ms: Vec<f64>,
    pub combat_ms: Vec<f64>,
    pub projectile_ms: Vec<f64>,
    pub snapshot_ms: Vec<f64>,
    pub state_hash: u64,
    pub entity_count: usize,
    pub rss_kb: Option<u64>,
    pub workers: usize,
    pub executor: &'static str,
}

/// Cross-platform resident set size in KiB for PoC reports (None if unavailable).
pub fn read_rss_kb() -> Option<u64> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_app::{AppLabel, SubApp, Update};
    use bevy_ecs::schedule::ScheduleLabel;

    #[test]
    fn fixed_tick_poc_is_deterministic_on_repeat() {
        let spec = ScenarioSpec {
            units: 2_000,
            map_size_x: 128,
            map_size_z: 128,
            seed: 7,
            scene_path: None,
            scene_ron: None,
        };
        let a = run_poc(spec.clone(), 6);
        let b = run_poc(spec.clone(), 6);
        assert_eq!(a.units, 2_000);
        assert_eq!(a.state_hash, b.state_hash);
        assert_eq!(a.entity_count, b.entity_count);
    }

    #[derive(AppLabel, Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct ProbeSubApp;

    #[derive(Resource, Default)]
    struct MainCounter(u32);

    #[derive(Resource, Default)]
    struct SubObserved {
        counter: u32,
        updates: u32,
    }

    #[test]
    fn subapp_explicit_update_extracts_main_to_sub_in_order() {
        let mut app = App::new();
        app.init_schedule(Update);
        app.insert_resource(MainCounter::default());
        app.add_systems(Update, |mut counter: ResMut<MainCounter>| {
            counter.0 += 1;
        });

        let mut sub = SubApp::new();
        sub.update_schedule = Some(Update.intern());
        sub.insert_resource(MainCounter::default());
        sub.insert_resource(SubObserved::default());
        sub.set_extract(|main_world: &mut World, sub_world: &mut World| {
            let value = main_world.resource::<MainCounter>().0;
            sub_world.resource_mut::<MainCounter>().0 = value;
        });
        sub.add_systems(
            Update,
            |counter: Res<MainCounter>, mut seen: ResMut<SubObserved>| {
                seen.counter = counter.0;
                seen.updates += 1;
            },
        );
        app.insert_sub_app(ProbeSubApp, sub);

        app.world_mut().run_schedule(Update);
        assert_eq!(app.world().resource::<MainCounter>().0, 1);
        // SubApp only updates via explicit extract/update; before that it saw nothing.
        assert_eq!(
            app.sub_app(ProbeSubApp)
                .world()
                .resource::<SubObserved>()
                .updates,
            0
        );
        app.update_sub_app_by_label(ProbeSubApp);
        let seen = app.sub_app(ProbeSubApp).world().resource::<SubObserved>();
        assert_eq!(seen.counter, 1);
        assert_eq!(seen.updates, 1);
    }
}

#[cfg(test)]
mod extension_tests {
    use super::*;
    use crate::components::{Firearm, Flying};
    use crate::extension::{FirearmPlugin, FlightPlugin};
    use bevy_app::App;

    #[test]
    fn capability_plugins_only_affect_entities_with_components() {
        let mut app = App::new();
        app.add_plugins((CoreSimPlugin, FlightPlugin, FirearmPlugin));
        app.finish();
        app.cleanup();
        let normal = app.world_mut().spawn_empty().id();
        let flyer = app.world_mut().spawn(Flying { altitude: 2.0 }).id();
        let gunner = app
            .world_mut()
            .spawn(Firearm {
                ammo: 1,
                reload_timer: 1.0,
            })
            .id();
        app.world_mut().run_schedule(SimTick);
        assert!(app.world().entity(normal).get::<Flying>().is_none());
        assert!(app.world().entity(flyer).get::<Flying>().unwrap().altitude > 2.0);
        assert!(
            app.world()
                .entity(gunner)
                .get::<Firearm>()
                .unwrap()
                .reload_timer
                < 1.0
        );
    }
}

#[cfg(test)]
mod parallel_tests {
    use super::*;

    #[test]
    fn parallel_workers_and_executor_match_single_worker_hash() {
        let spec = ScenarioSpec {
            units: 2_000,
            map_size_x: 128,
            map_size_z: 128,
            seed: 9,
            scene_path: None,
            scene_ron: None,
        };
        let serial = run_poc_with(spec.clone(), 6, 1, false);
        for workers in [2, 4, 8] {
            let parallel = run_poc_with(spec.clone(), 6, workers, false);
            assert_eq!(serial.state_hash, parallel.state_hash, "workers={workers}");
        }
        let multi_executor = run_poc_with(spec, 6, 4, true);
        assert_eq!(serial.state_hash, multi_executor.state_hash);
    }
}

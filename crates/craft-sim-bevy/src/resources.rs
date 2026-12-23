use bevy_ecs::prelude::*;
use craft_core::Vec2;
use craft_nav::{FlowField, NavGrid};

#[derive(Resource, Clone, Copy, Debug)]
pub struct SimConfig {
    pub tick_hz: u32,
    pub seed: u64,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            tick_hz: 32,
            seed: 0x00C0_FFEE_5EED_1234,
        }
    }
}

#[derive(Resource, Default, Clone, Copy, Debug)]
pub struct SimClock {
    pub tick: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct UnitTemplate {
    pub tag: u16,
    pub speed: f32,
    pub radius: f32,
    pub mass: f32,
    pub max_hp: f32,
}

#[derive(Resource, Clone, Debug)]
pub struct StaticCatalog {
    pub templates: Vec<UnitTemplate>,
}

impl Default for StaticCatalog {
    fn default() -> Self {
        Self {
            // 顺序与 scene::UnitKindLite::ALL 一致；数值为 PoC 近似目录，后续迁入 craft-sim-api。
            templates: vec![
                UnitTemplate {
                    tag: 0,
                    speed: 3.2,
                    radius: 0.35,
                    mass: 1.0,
                    max_hp: 100.0,
                },
                UnitTemplate {
                    tag: 1,
                    speed: 2.8,
                    radius: 0.30,
                    mass: 0.8,
                    max_hp: 70.0,
                },
                UnitTemplate {
                    tag: 2,
                    speed: 6.0,
                    radius: 0.55,
                    mass: 4.5,
                    max_hp: 160.0,
                },
                UnitTemplate {
                    tag: 3,
                    speed: 1.5,
                    radius: 0.60,
                    mass: 6.0,
                    max_hp: 200.0,
                },
                UnitTemplate {
                    tag: 4,
                    speed: 2.6,
                    radius: 0.35,
                    mass: 0.9,
                    max_hp: 80.0,
                },
                UnitTemplate {
                    tag: 5,
                    speed: 3.0,
                    radius: 0.35,
                    mass: 1.1,
                    max_hp: 120.0,
                },
                UnitTemplate {
                    tag: 6,
                    speed: 3.4,
                    radius: 0.55,
                    mass: 3.0,
                    max_hp: 1000.0,
                },
                UnitTemplate {
                    tag: 7,
                    speed: 5.6,
                    radius: 0.55,
                    mass: 3.2,
                    max_hp: 150.0,
                },
                UnitTemplate {
                    tag: 8,
                    speed: 3.0,
                    radius: 0.35,
                    mass: 0.9,
                    max_hp: 90.0,
                },
            ],
        }
    }
}

#[derive(Resource, Clone, Debug)]
pub struct ScenarioSpec {
    pub units: usize,
    pub map_size_x: usize,
    pub map_size_z: usize,
    pub seed: u64,
    /// 可选：直接加载现有 `SceneConfig` RON 文件；None 时使用合成编队。
    pub scene_path: Option<String>,
    /// Optional inline RON scene (e.g. handed from a GUI host that already parsed a `SceneConfig`).
    pub scene_ron: Option<String>,
}

impl Default for ScenarioSpec {
    fn default() -> Self {
        Self {
            units: 10_000,
            map_size_x: 512,
            map_size_z: 512,
            seed: 0,
            scene_path: None,
            scene_ron: None,
        }
    }
}

#[derive(Resource)]
pub struct SimNav {
    pub grid: NavGrid,
    pub flow: FlowField,
}

#[derive(Resource, Default)]
pub struct SimEntityIndex {
    pub entities: Vec<Entity>,
}

#[derive(Resource, Default, Clone, Copy, Debug)]
pub struct StageDurations {
    pub ai_ms: f32,
    pub acquire_ms: f32,
    pub movement_ms: f32,
    pub separation_ms: f32,
    pub combat_ms: f32,
    pub projectile_ms: f32,
    pub snapshot_ms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimSnapshotLite {
    pub id: u32,
    pub team: u8,
    pub tag: u16,
    pub pos: Vec2,
    pub yaw: f32,
    pub hp: f32,
}

#[derive(Resource, Default)]
pub struct SnapshotBuffer {
    pub units: Vec<SimSnapshotLite>,
    pub hash: u64,
}

/// `workers == 1` 使用串行路径；`workers > 1` 时使用 Bevy `ComputeTaskPool`
/// 并行执行 per-unit movement 与确定性 4 分片 separation。
#[derive(Resource, Clone, Copy, Debug)]
pub struct ParallelOptions {
    pub workers: usize,
}

impl Default for ParallelOptions {
    fn default() -> Self {
        Self { workers: 1 }
    }
}

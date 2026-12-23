use bevy_ecs::prelude::*;
use craft_core::{Vec2, Vec3};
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
            templates: vec![
                UnitTemplate { tag: 0, speed: 2.2, radius: 0.35, mass: 0.9, max_hp: 100.0 },
                UnitTemplate { tag: 1, speed: 1.8, radius: 0.30, mass: 0.7, max_hp: 70.0 },
                UnitTemplate { tag: 2, speed: 3.6, radius: 0.55, mass: 1.6, max_hp: 140.0 },
            ],
        }
    }
}

#[derive(Resource, Clone, Copy, Debug)]
pub struct ScenarioSpec {
    pub units: usize,
    pub map_size: usize,
    pub seed: u64,
}

impl Default for ScenarioSpec {
    fn default() -> Self {
        Self {
            units: 10_000,
            map_size: 512,
            seed: 0,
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
    pub acquire_ms: f32,
    pub movement_ms: f32,
    pub separation_ms: f32,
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
    pub world_pos_sample: Vec3,
}

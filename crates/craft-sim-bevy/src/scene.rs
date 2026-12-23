//! Minimal pure data loader for existing `SceneConfig` RON files.
//!
//! This is intentionally independent from `craft-game`/`craft-sim` so the v2 PoC can
//! validate a pure, render-free dependency boundary. Later Phase 1 converts these
//! parsed deployments into the shared `craft-sim-api` catalog.

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
pub struct SceneConfig {
    pub name: String,
    pub seed: u64,
    pub tick_hz: u32,
    pub map: MapConfig,
    pub deployments: Vec<DeploymentConfig>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MapConfig {
    pub seed: u64,
    pub size_x: usize,
    pub size_z: usize,
    #[serde(default = "default_max_height")]
    pub max_height: usize,
    #[serde(default = "default_base_height")]
    pub base_height: f32,
    #[serde(default = "default_hill_amplitude")]
    pub hill_amplitude: f32,
}

fn default_max_height() -> usize {
    48
}
fn default_base_height() -> f32 {
    10.0
}
fn default_hill_amplitude() -> f32 {
    3.0
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum UnitKindLite {
    Swordsman,
    Archer,
    Cavalry,
    Cannon,
    HighArcArcher,
    Spearman,
    RoseKnight,
    HorseArcher,
    FirePotThrower,
}

impl UnitKindLite {
    pub const ALL: [Self; 9] = [
        Self::Swordsman,
        Self::Archer,
        Self::Cavalry,
        Self::Cannon,
        Self::HighArcArcher,
        Self::Spearman,
        Self::RoseKnight,
        Self::HorseArcher,
        Self::FirePotThrower,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Swordsman => 0,
            Self::Archer => 1,
            Self::Cavalry => 2,
            Self::Cannon => 3,
            Self::HighArcArcher => 4,
            Self::Spearman => 5,
            Self::RoseKnight => 6,
            Self::HorseArcher => 7,
            Self::FirePotThrower => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub enum FormationLite {
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum StanceLite {
    #[default]
    Aggressive,
    Defensive,
    HoldFire,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub enum OrderLite {
    Move(f32, f32),
    AttackMove(f32, f32),
    AttackTarget(u32),
    Charge(f32, f32),
    Retreat(f32, f32),
    Hold,
    Stop,
    SetFormation(FormationLite),
    SetStance(StanceLite),
}

impl OrderLite {
    pub fn target(self) -> Option<(f32, f32)> {
        match self {
            Self::Move(x, z)
            | Self::AttackMove(x, z)
            | Self::Charge(x, z)
            | Self::Retreat(x, z) => Some((x, z)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeploymentConfig {
    pub team: u8,
    pub kind: UnitKindLite,
    pub formation: FormationLite,
    pub count: usize,
    pub squads_x: usize,
    pub squads_z: usize,
    pub origin: (f32, f32),
    pub stride: (f32, f32),
    pub order: OrderLite,
    #[serde(default)]
    pub stance: StanceLite,
}

pub fn parse_scene(text: &str) -> Result<SceneConfig, String> {
    ron::from_str(text).map_err(|e| format!("parse scene: {e}"))
}

pub fn load_scene(path: &str) -> Result<SceneConfig, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    parse_scene(&text)
}

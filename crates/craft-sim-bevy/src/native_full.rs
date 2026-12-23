//! Full-production semantic extension for the clean-slate native backend (`--prod-full`).
//!
//! This module ports the remaining v1 gameplay kernels that were still missing from the
//! probe: terrain-aware LOS/steering + flow cache, deterministic squad morale/rout, RoseKnight
//! spin/heavy strike, HorseArcher weapon swap, ballistic projectile simulation with splash and
//! LongArrow speed scaling, FirePot initial blast + fire patches + lingering burn, death/events,
//! and production movement speed/steering modifiers.
//!
//! It intentionally lives behind a separate flag so the earlier `--acquire/--combat-prod/
//! --sep-prod` validation hashes stay byte-for-byte reproducible.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use bevy_app::App;
use bevy_ecs::prelude::*;
use craft_core::{IVec3, Rng, TeamId, TerrainQuery, UnitId, Vec2, Vec3};
use craft_nav::{FlowField, NavGrid};
use craft_sim_api::{SimEvent, TerrainPatch};
use craft_sim_kernel::{
    ActiveWeapon, AttackPhase, GroupRole, ProjectileKind, SpinAttackDef, UnitKind, UnitStats,
    UnitTraits, WeaponMode, effective_damage,
};
use craft_spatial::SpatialHash;
use craft_voxel::{BlockRegistry, VoxelWorld, WorldGenConfig};

use crate::native::{
    NativeAiStats, NativeOptions, NativeOrder, NativeTimings, NtAcquireGrid, NtBlueprintTag,
    NtDenseIndex, NtEntityIndex, NtHealth, NtMorale, NtMotion, NtMoveDelta, NtOrder, NtPose,
    NtProdAim, NtProdAttack, NtSimId, NtTeam, T_ACQUIRE, T_COMBAT, T_INTEGRATE, T_MOVE,
    unit_kind_from_tag,
};
use crate::native_sep_prod;
use crate::resources::{SimClock, SimConfig, SimNav};

// ------------------------- Production tuning constants -------------------------

const FIRE_PATCH_SECONDS: f32 = 4.0;
const FIRE_PATCH_REFRESH_SECONDS: f32 = 0.125;
const FIRE_BURN_LINGER_SECONDS: f32 = 1.5;
const FIRE_BURN_TICK_SECONDS: f32 = 0.5;
const FIRE_PATCH_RADIUS: f32 = 2.8;
const FIRE_IMPACT_RADIUS: f32 = 1.5;
const FIRE_IMPACT_DAMAGE: f32 = 6.0;
const FIRE_BURN_DAMAGE: f32 = 4.0;
const FIRE_VERTICAL_TOLERANCE: f32 = 2.0;
const MOUNTED_FIRE_MORALE_MULT: f32 = 1.5;
const MAX_SUBSTEP_DIST: f32 = 0.5;
const MAX_SUBSTEPS: usize = 32;
const HIT_QUERY_MARGIN: f32 = 1.0;
const LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN: f32 = 0.70;
const LONG_ARROW_SPEED_DAMAGE_FACTOR_MAX: f32 = 1.25;
const ARTILLERY_MORALE_SHOCK: f32 = 0.03;
const EYE_HEIGHT: f32 = 1.2;
const MELEE_SIGHT_HEIGHT: f32 = 0.6;
const UNIT_HIT_HEIGHT: f32 = 2.0;
const LOS_TOLERANCE: f32 = 1e-3;
const LOS_TARGET_EPS: f32 = 0.05;
const SPLASH_VERTICAL_TOLERANCE: f32 = 2.0;
const CAVALRY_CHARGE_DAMAGE_BONUS: f32 = 1.0;
const CAVALRY_CHARGE_SPEED_BONUS: f32 = 0.35;
const FLANK_MORALE_DAMAGE: f32 = 0.01;
const TURN_RATE: f32 = 10.0;
const STAGGER_SPEED_SLOW: f32 = 0.8;
const PRESS_CHARGE_MIN: f32 = 0.3;
const PRESS_STAGGER_LIMIT: f32 = 0.3;
const MIN_ROUT_SQUAD_SIZE: u32 = 8;
const MORALE_ROUT_THRESHOLD: f32 = 0.30;
const MORALE_RALLY_VALUE: f32 = 0.55;
const ROUT_CALM_TICKS: u32 = 96;
const ROUT_SPEED_MULT: f32 = 1.15;
const ROUT_FLEE_DISTANCE: f32 = 80.0;
const ROUT_RETARGET_TICKS: u64 = 64;
const ARRIVE_EPS: f32 = 1e-3;
const DIRECT_NEAR: f32 = 2.0;
const HASH_CELL_SIZE: f32 = 4.0;
const STANCE_AGGRESSIVE: u8 = 0;
const STANCE_DEFENSIVE: u8 = 1;
const STANCE_HOLDFIRE: u8 = 2;

// Hierarchical AI tuning mirrored from production craft-sim/src/ai.rs.
const AI_DECISION_INTERVAL: u64 = 32;
const RESERVE_HOLD_TICKS: u64 = 480;
const RESERVE_COMMIT_ALIVE_RATIO: f32 = 0.55;
const SUPPORT_STANDOFF: f32 = 18.0;
const FLANK_OFFSET: f32 = 28.0;
const FLANK_MIDLINE_BAND: f32 = 8.0;
const DEFEND_ARRIVE_RADIUS: f32 = 8.0;
const ORDER_TARGET_EPS: f32 = 2.0;

/// 8-neighborhood offsets used to detect walkability changes after terrain edits.
type TerrainNavEdge = ((i32, i32), (i32, i32), bool);

const TERRAIN_NAV_NEIGHBORS: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];
const FIRE_PATCH_CAP_DEFAULT: usize = 256;
const ACQUIRE_REFRESH_TICKS: u64 = 6;
const SQUAD_ACQUIRE_STRIDE: u64 = 13;

// ------------------------- Capability components (SparseSet) -------------------------

/// Static capability markers derived from `UnitDef` at spawn. They are SparseSet
/// components (zero-sized data) so entity identity/state tables stay unfragmented while
/// systems can filter/compose behavior by capability instead of branching on kind tags.
macro_rules! capability_marker {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Component, Clone, Copy, Debug, Default)]
        #[component(storage = "SparseSet")]
        pub struct $name;
    };
}

capability_marker!(
    /// Mounted unit (Cavalry / HorseArcher).
    NtMounted
);
capability_marker!(
    /// Shock cavalry charge trait.
    NtShockCavalry
);
capability_marker!(
    /// Unit can build charge (Cavalry / Spearman).
    NtCanCharge
);
capability_marker!(
    /// Skirmisher weapon swap / kite behavior (HorseArcher).
    NtSkirmisher
);
capability_marker!(
    /// RoseKnight spin attack capability.
    NtSpinCaster
);
capability_marker!(
    /// RoseKnight heavy strike capability.
    NtHeavyStriker
);
capability_marker!(
    /// Foot archer trait.
    NtFootArcher
);
capability_marker!(
    /// Mounted archer trait.
    NtMountedArcher
);
capability_marker!(
    /// Spear infantry trait.
    NtSpearInfantry
);
capability_marker!(
    /// Artillery trait / splash capability.
    NtArtillery
);
capability_marker!(
    /// FirePotThrower capability.
    NtFirePotThrower
);

/// Attach static capability markers to freshly spawned entities. Called once during Startup.
pub fn attach_capabilities(world: &mut World, entities: &[Entity], kinds: &[UnitKind]) {
    for (&entity, &kind) in entities.iter().zip(kinds.iter()) {
        let def = kind.def();
        let traits = def.traits;
        let mut em = world.entity_mut(entity);
        if traits.contains(UnitTraits::MOUNTED) {
            em.insert(NtMounted);
        }
        if traits.contains(UnitTraits::SHOCK_CAVALRY) {
            em.insert(NtShockCavalry);
        }
        if def.can_charge {
            em.insert(NtCanCharge);
        }
        if def.skirmisher.is_some() {
            em.insert(NtSkirmisher);
        }
        if def.special.and_then(|s| s.spin).is_some() {
            em.insert(NtSpinCaster);
        }
        if def.special.and_then(|s| s.heavy).is_some() {
            em.insert(NtHeavyStriker);
        }
        if traits.contains(UnitTraits::FOOT_ARCHER) {
            em.insert(NtFootArcher);
        }
        if traits.contains(UnitTraits::MOUNTED_ARCHER) {
            em.insert(NtMountedArcher);
        }
        if traits.contains(UnitTraits::SPEAR_INFANTRY) {
            em.insert(NtSpearInfantry);
        }
        if traits.contains(UnitTraits::ARTILLERY) {
            em.insert(NtArtillery);
        }
        if kind == UnitKind::FirePotThrower {
            em.insert(NtFirePotThrower);
        }
    }
}

// ------------------------- State tables -------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct NtProdUnitExt {
    pub squad: u32,
    pub weapon_mode: u8, // 0 = Bow, 1 = Sword
    pub weapon_swap_timer: f32,
    pub weapon_swap_total: f32,
    pub spin_timer: f32,
    pub spin_cooldown: f32,
    pub heavy_cooldown: f32,
    pub burn_remaining_ticks: u32,
    pub burn_tick_timer: u32,
    pub burn_attacker: u16,
    pub impact_seq: u32,
    pub windup_impact_seq: u32,
    pub kite_dir: Vec2,
    pub kite_timer: f32,
    pub kite_anchor: Vec2,
    pub kite_retreating: bool,
    pub slot_offset: Vec2,
    /// 0 = Aggressive, 1 = Defensive, 2 = HoldFire.
    pub stance: u8,
}

impl NtProdUnitExt {
    #[inline]
    pub fn weapon(&self) -> WeaponMode {
        if self.weapon_mode == 1 {
            WeaponMode::Sword
        } else {
            WeaponMode::Bow
        }
    }
    #[inline]
    pub fn set_weapon(&mut self, mode: WeaponMode) {
        self.weapon_mode = mode.tag();
    }
}

#[derive(Clone, Debug)]
pub struct NtSquadState {
    pub team: u8,
    pub initial_members: u32,
    pub alive: u32,
    pub morale: f32,
    pub last_damage_tick: u64,
    pub routing: bool,
    pub rout_target: Vec2,
    pub calm_ticks: u32,
    pub next_rout_retarget: u64,
    pub target_id: u32,
    pub next_target_refresh: u64,
    pub order_offset: Vec2,
    pub formation_radius: f32,
    pub manual_control: bool,
    pub members: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct NtProjectile {
    pub kind: ProjectileKind,
    pub owner: u32,
    pub attacker: UnitKind,
    pub team: u8,
    pub pos: Vec3,
    pub velocity: Vec3,
    pub launch_pitch: f32,
    pub gravity_multiplier: f32,
    pub damage: f32,
    pub splash_radius: f32,
    pub age: f32,
    pub alive: bool,
}

#[derive(Clone, Debug)]
pub struct NtFirePatch {
    pub pos: Vec3,
    pub radius: f32,
    pub remaining_ticks: u32,
    pub refresh_countdown: u32,
    pub owner_team: u8,
    pub attacker: UnitKind,
    pub seed: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NtProdStats {
    pub shots: u64,
    pub impacts: u64,
    pub explosions: u64,
    pub fire_ignited: u64,
    pub deaths: u64,
    pub damage_events: u64,
    pub routing_events: u64,
    pub spin_casts: u64,
    pub heavy_hits: u64,
    pub weapon_swaps: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct NtAiGroupSeed {
    pub(crate) team: u8,
    pub(crate) kind: UnitKind,
    pub(crate) squads: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NtGroupAction {
    Hold,
    AttackMove(Vec2),
}

impl NtGroupAction {
    #[inline]
    fn tag(self) -> u32 {
        match self {
            Self::Hold => 0,
            Self::AttackMove(_) => 1,
        }
    }

    #[inline]
    fn target(self) -> Vec2 {
        match self {
            Self::Hold => Vec2::ZERO,
            Self::AttackMove(target) => target,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NtBattleGroup {
    pub(crate) team: u8,
    pub(crate) role: GroupRole,
    pub(crate) squads: Vec<u32>,
    pub(crate) objective: Vec2,
    pub(crate) home: Vec2,
    pub(crate) squad_offsets: Vec<Vec2>,
    pub(crate) next_decision_tick: u64,
    pub(crate) committed: bool,
    pub(crate) hold_until: u64,
    pub(crate) last_action: Option<NtGroupAction>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct NtCampaign {
    pub(crate) team: u8,
    pub(crate) advance_to: Vec2,
    pub(crate) start_centroid: Vec2,
    pub(crate) axis_dir: Vec2,
    pub(crate) axis_perp: Vec2,
    pub(crate) assault_objective: Vec2,
    pub(crate) support_objective: Vec2,
    pub(crate) flank_objective: Vec2,
    pub(crate) flank_side: f32,
    pub(crate) next_decision_tick: u64,
}

#[derive(Resource)]
pub struct NtProdStore {
    pub units: Vec<NtProdUnitExt>,
    pub rngs: Vec<Rng>,
    pub squads: Vec<NtSquadState>,
    pub projectiles: Vec<NtProjectile>,
    pub fires: Vec<NtFirePatch>,
    pub fire_seq: u32,
    pub burn_units: Vec<u32>,
    pub events: Vec<SimEvent>,
    pub stats: NtProdStats,
    pub gravity: f32,
    pub max_projectile_time: f32,
    pub fire_friendly_fire: bool,
    pub max_fire_patches: usize,
    pub(crate) battle_groups: Vec<NtBattleGroup>,
    pub(crate) campaigns: Vec<NtCampaign>,
    pub ai_stats: NativeAiStats,
    pub terrain_version: u64,
    pub last_terrain_patch: Option<TerrainPatch>,
}

impl Default for NtProdStore {
    fn default() -> Self {
        Self {
            units: Vec::new(),
            rngs: Vec::new(),
            squads: Vec::new(),
            projectiles: Vec::new(),
            fires: Vec::new(),
            fire_seq: 0,
            burn_units: Vec::new(),
            events: Vec::new(),
            stats: NtProdStats::default(),
            gravity: 9.8,
            max_projectile_time: 12.0,
            fire_friendly_fire: false,
            max_fire_patches: 256,
            battle_groups: Vec::new(),
            campaigns: Vec::new(),
            ai_stats: NativeAiStats::default(),
            terrain_version: 0,
            last_terrain_patch: None,
        }
    }
}

impl NtProdStore {
    pub fn push_event(&mut self, event: SimEvent) {
        match &event {
            SimEvent::Impact { .. } => self.stats.impacts += 1,
            SimEvent::Explosion { .. } => self.stats.explosions += 1,
            SimEvent::FireIgnited { .. } => self.stats.fire_ignited += 1,
            SimEvent::UnitDied { .. } => self.stats.deaths += 1,
            SimEvent::Shot { .. } => self.stats.shots += 1,
        }
        self.events.push(event);
    }

    pub fn record_hit_morale(
        &mut self,
        target_id: u32,
        damage: f32,
        max_hp: f32,
        tick: u64,
        died: bool,
    ) {
        self.stats.damage_events += 1;
        let Some(ext) = self.units.get(target_id as usize) else {
            return;
        };
        let sid = ext.squad as usize;
        let Some(sq) = self.squads.get_mut(sid) else {
            return;
        };
        if max_hp.is_finite() && max_hp > 0.0 {
            let ratio = (damage / max_hp).clamp(0.0, 1.0);
            let hit_loss = 0.08 * ratio / sq.initial_members.max(8) as f32;
            sq.morale = (sq.morale - hit_loss).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
        if died {
            sq.alive = sq.alive.saturating_sub(1);
            let share = 0.5 / sq.initial_members.max(1) as f32;
            sq.morale = (sq.morale - share).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
    }

    pub fn add_squad_morale(&mut self, squad: u32, amount: f32, tick: u64) {
        if !amount.is_finite() || amount <= 0.0 {
            return;
        }
        if let Some(sq) = self.squads.get_mut(squad as usize) {
            if sq.alive == 0 {
                return;
            }
            sq.morale = (sq.morale - amount).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
    }

    pub fn squad_morale(&self, squad: u32) -> f32 {
        self.squads.get(squad as usize).map_or(1.0, |sq| sq.morale)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NtUnitInfo {
    pub id: u32,
    pub team: u8,
    pub kind: Option<UnitKind>,
    pub pos: Vec2,
    pub yaw: f32,
    pub hp: f32,
    pub alive: bool,
    pub charge: f32,
    pub stagger: f32,
    pub impact_cooldown: f32,
    pub speed_ratio: f32,
    pub mounted: bool,
    /// Bit 0: skirmisher, bit 1: shock cavalry, bit 2: spin caster, bit 3: heavy striker.
    pub capability_bits: u8,
}

#[derive(Resource)]
pub struct NtProdInfo {
    pub units: Vec<NtUnitInfo>,
    pub spatial: SpatialHash,
}

impl Default for NtProdInfo {
    fn default() -> Self {
        Self {
            units: Vec::new(),
            spatial: SpatialHash::new(HASH_CELL_SIZE),
        }
    }
}

#[derive(Resource, Default)]
pub struct NtFlowCache {
    pub fields: HashMap<(i32, i32), FlowField>,
}

#[derive(Resource)]
pub struct NtTerrain {
    pub world: VoxelWorld,
    /// Dense 1m column surface heights; avoids per-query voxel column scans in hot paths/snapshot.
    heights: Vec<f32>,
    width: usize,
    depth: usize,
    max_height: usize,
}

impl NtTerrain {
    #[inline]
    pub fn height_at(&self, p: Vec2) -> f32 {
        let gx = p.x.floor() as i32;
        let gz = p.y.floor() as i32;
        if gx >= 0 && gz >= 0 && (gx as usize) < self.width && (gz as usize) < self.depth {
            self.heights[gz as usize * self.width + gx as usize]
        } else {
            TerrainQuery::surface_height(&self.world, gx, gz).unwrap_or(0.0)
        }
    }
    pub fn pos3(&self, p: Vec2) -> Vec3 {
        Vec3::new(p.x, self.height_at(p), p.y)
    }
}

// ------------------------- Setup / helpers -------------------------

pub fn build_terrain(
    map: Option<&crate::scene::MapConfig>,
    spec: &crate::resources::ScenarioSpec,
    map_x: usize,
    map_z: usize,
) -> (NavGrid, NtTerrain, bool) {
    if let Some(map) = map {
        let cfg = WorldGenConfig {
            seed: map.seed,
            size_x: map.size_x,
            size_z: map.size_z,
            max_height: map.max_height,
            base_height: map.base_height,
            hill_amplitude: map.hill_amplitude,
        };
        let world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        let heights = world.nav_heights(0, 0, map.size_x, map.size_z, 1, map.max_height as i32);
        let height_cache: Vec<f32> = heights.iter().map(|h| h.unwrap_or(0.0)).collect();
        let grid =
            NavGrid::from_surface_heights(map.size_x, map.size_z, 1.0, Vec2::ZERO, 3.0, heights);
        return (
            grid,
            NtTerrain {
                world,
                heights: height_cache,
                width: map.size_x,
                depth: map.size_z,
                max_height: map.max_height,
            },
            true,
        );
    }
    let cfg = WorldGenConfig {
        seed: spec.seed,
        size_x: map_x,
        size_z: map_z,
        max_height: 4,
        base_height: 1.0,
        hill_amplitude: 0.0,
    };
    let world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
    let heights = world.nav_heights(0, 0, map_x, map_z, 1, 4);
    let height_cache: Vec<f32> = heights.iter().map(|h| h.unwrap_or(0.0)).collect();
    let grid = NavGrid::from_surface_heights(map_x, map_z, 1.0, Vec2::ZERO, 3.0, heights);
    (
        grid,
        NtTerrain {
            world,
            heights: height_cache,
            width: map_x,
            depth: map_z,
            max_height: 4,
        },
        false,
    )
}

pub fn derive_unit_rng(seed: u64, unit_id: u32, kind: UnitKind) -> Rng {
    let kind_salt = kind.def().rng_salt;
    let base = Rng::from_seed(seed);
    let stream = ((unit_id as u64) << 8) ^ kind_salt.wrapping_mul(0xD1B5_4A32_D192_ED03);
    base.fork(stream)
}

#[allow(clippy::too_many_arguments)]
pub fn init_prod_state(
    world: &mut World,
    squad_of: &[u32],
    squad_meta: &[(u8, u32, Vec2, f32, u8)],
    kinds: &[UnitKind],
    positions: &[Vec2],
    slot_offsets: &[Vec2],
    ai_group_seeds: &[NtAiGroupSeed],
    campaign_seeds: &[(u8, Vec2)],
    seed: u64,
) {
    let squad_stances: Vec<u8> = squad_meta.iter().map(|meta| meta.4).collect();
    let mut units = Vec::with_capacity(squad_of.len());
    let mut rngs = Vec::with_capacity(squad_of.len());
    for (idx, &squad) in squad_of.iter().enumerate() {
        let kind = kinds.get(idx).copied().unwrap_or(UnitKind::Swordsman);
        units.push(NtProdUnitExt {
            squad,
            kite_anchor: positions.get(idx).copied().unwrap_or(Vec2::ZERO),
            slot_offset: slot_offsets.get(idx).copied().unwrap_or(Vec2::ZERO),
            stance: squad_stances.get(squad as usize).copied().unwrap_or(0),
            ..NtProdUnitExt::default()
        });
        rngs.push(derive_unit_rng(seed, idx as u32, kind));
    }
    let mut squads: Vec<NtSquadState> = squad_meta
        .iter()
        .map(
            |&(team, count, order_offset, formation_radius, _)| NtSquadState {
                team,
                initial_members: count,
                alive: count,
                morale: 1.0,
                last_damage_tick: 0,
                routing: false,
                rout_target: Vec2::ZERO,
                calm_ticks: 0,
                next_rout_retarget: 0,
                target_id: u32::MAX,
                next_target_refresh: 0,
                order_offset,
                formation_radius,
                manual_control: true,
                members: Vec::new(),
            },
        )
        .collect();
    for (idx, &sid) in squad_of.iter().enumerate() {
        if let Some(sq) = squads.get_mut(sid as usize) {
            sq.members.push(idx as u32);
        }
    }

    // Build AI battle groups/campaigns from scene deployment seeds (mirrors build_scene).
    let mut battle_groups = Vec::with_capacity(ai_group_seeds.len());
    for seed_group in ai_group_seeds {
        let mut home_sum = Vec2::ZERO;
        let mut home_weight = 0usize;
        for &sid in &seed_group.squads {
            let Some(sq) = squads.get(sid as usize) else {
                continue;
            };
            if sq.members.is_empty() {
                continue;
            }
            let mut sum = Vec2::ZERO;
            for &mid in &sq.members {
                sum += positions.get(mid as usize).copied().unwrap_or(Vec2::ZERO);
            }
            let center = sum / sq.members.len() as f32;
            home_sum += center * sq.members.len() as f32;
            home_weight += sq.members.len();
        }
        let home = if home_weight > 0 {
            home_sum / home_weight as f32
        } else {
            Vec2::ZERO
        };
        let mut squad_offsets = Vec::with_capacity(seed_group.squads.len());
        for &sid in &seed_group.squads {
            let offset = squads
                .get(sid as usize)
                .filter(|sq| !sq.members.is_empty())
                .map(|sq| {
                    let mut sum = Vec2::ZERO;
                    for &mid in &sq.members {
                        sum += positions.get(mid as usize).copied().unwrap_or(Vec2::ZERO);
                    }
                    sum / sq.members.len() as f32 - home
                })
                .unwrap_or(Vec2::ZERO);
            squad_offsets.push(offset);
        }
        for &sid in &seed_group.squads {
            if let Some(sq) = squads.get_mut(sid as usize) {
                sq.manual_control = false;
            }
        }
        let next_decision_tick = (battle_groups.len() as u64) % AI_DECISION_INTERVAL;
        battle_groups.push(NtBattleGroup {
            team: seed_group.team,
            role: seed_group.kind.def().group_role,
            squads: seed_group.squads.clone(),
            objective: home,
            home,
            squad_offsets,
            next_decision_tick,
            committed: false,
            hold_until: 0,
            last_action: None,
        });
    }
    let mut campaigns: Vec<NtCampaign> = campaign_seeds
        .iter()
        .map(|&(team, advance_to)| {
            let mut sum = Vec2::ZERO;
            let mut weight = 0usize;
            for sq in &squads {
                if sq.team != team || sq.members.is_empty() {
                    continue;
                }
                let mut squad_sum = Vec2::ZERO;
                for &mid in &sq.members {
                    squad_sum += positions.get(mid as usize).copied().unwrap_or(Vec2::ZERO);
                }
                let center = squad_sum / sq.members.len() as f32;
                sum += center * sq.members.len() as f32;
                weight += sq.members.len();
            }
            let start_centroid = if weight > 0 {
                sum / weight as f32
            } else {
                advance_to
            };
            let mut axis_dir = advance_to - start_centroid;
            if axis_dir.length_squared() <= 1e-4 {
                axis_dir = Vec2::new(0.0, 1.0);
            } else {
                axis_dir = axis_dir.normalize();
            }
            let axis_perp = Vec2::new(-axis_dir.y, axis_dir.x);
            let next_decision_tick = AI_DECISION_INTERVAL
                + (u64::from(team) * (AI_DECISION_INTERVAL / 2)) % AI_DECISION_INTERVAL;
            NtCampaign {
                team,
                advance_to,
                start_centroid,
                axis_dir,
                axis_perp,
                assault_objective: advance_to,
                support_objective: advance_to - axis_dir * SUPPORT_STANDOFF,
                flank_objective: advance_to + axis_perp * FLANK_OFFSET,
                flank_side: 1.0,
                next_decision_tick,
            }
        })
        .collect();
    campaigns.sort_unstable_by_key(|c| c.team);
    // Mirror set_campaign_orders(): refresh initial flank side immediately.
    for camp in &mut campaigns {
        let perp = camp.axis_perp;
        let assault = camp.advance_to;
        let mut side_pos = 0.0f32;
        let mut side_neg = 0.0f32;
        for sq in &squads {
            if sq.team == camp.team || sq.members.is_empty() {
                continue;
            }
            let mut sum = Vec2::ZERO;
            for &mid in &sq.members {
                sum += positions.get(mid as usize).copied().unwrap_or(Vec2::ZERO);
            }
            let center = sum / sq.members.len() as f32;
            let offset = (center - assault).dot(perp);
            let count = sq.members.len() as f32;
            if offset > FLANK_MIDLINE_BAND {
                side_pos += count;
            } else if offset < -FLANK_MIDLINE_BAND {
                side_neg += count;
            }
        }
        let side = if side_pos <= side_neg { 1.0 } else { -1.0 };
        camp.flank_side = side;
        camp.flank_objective = assault + perp * (side * FLANK_OFFSET);
    }
    let _ = seed;
    world.insert_resource(NtProdStore {
        units,
        rngs,
        squads,
        battle_groups,
        campaigns,
        ..NtProdStore::default()
    });
    world.insert_resource(NtProdInfo::default());
}

/// Current AI counters for HUD/report.
pub fn native_ai_stats(app: &App) -> NativeAiStats {
    app.world()
        .get_resource::<NtProdStore>()
        .map_or_default(|s| s.ai_stats)
}

/// Number of AI battle groups created from scene deployments.
pub fn native_battle_groups(app: &App) -> usize {
    app.world()
        .get_resource::<NtProdStore>()
        .map_or(0, |s| s.battle_groups.len())
}

pub fn build_flow_cache(grid: &NavGrid, targets: &[Vec2]) -> NtFlowCache {
    let mut fields = HashMap::new();
    for &target in targets {
        if let Some(cell) = grid.world_to_cell(target) {
            if fields.contains_key(&cell) || fields.len() >= 256 {
                continue;
            }
            fields.insert(cell, FlowField::compute(grid, cell));
        }
    }
    NtFlowCache { fields }
}

#[inline]
pub fn smooth_yaw(current: f32, target: f32, max_delta: f32) -> f32 {
    let diff = wrap_angle(target - current);
    if diff.abs() <= max_delta {
        wrap_angle(target)
    } else {
        wrap_angle(current + diff.signum() * max_delta)
    }
}

#[inline]
pub fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    (angle + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI
}

#[inline]
fn attack_line_clear(terrain: &dyn TerrainQuery, is_ranged: bool, from: Vec3, to: Vec3) -> bool {
    let h = if is_ranged {
        EYE_HEIGHT
    } else {
        MELEE_SIGHT_HEIGHT
    };
    let from = Vec3::new(from.x, from.y + h, from.z);
    let to = Vec3::new(to.x, to.y + h, to.z);
    let delta = to - from;
    let dist = delta.length();
    if !dist.is_finite() || dist <= 1e-4 {
        return true;
    }
    let dir = delta / dist;
    match terrain.raycast(from, dir, dist) {
        Some(hit) => !(hit.distance > LOS_TOLERANCE && hit.distance < dist - LOS_TARGET_EPS),
        None => true,
    }
}

#[inline]
fn attack_los_clear(
    terrain: &dyn TerrainQuery,
    stats: &UnitStats,
    weapon: ActiveWeapon,
    from: Vec3,
    to: Vec3,
) -> bool {
    if weapon.is_ranged && stats.high_arc {
        return true;
    }
    attack_line_clear(terrain, weapon.is_ranged, from, to)
}

pub fn solve_launch_velocity(origin: Vec3, target: Vec3, speed: f32, gravity: f32) -> Vec3 {
    solve_launch_velocity_arc(origin, target, speed, gravity, false)
}

fn solve_launch_velocity_arc(
    origin: Vec3,
    target: Vec3,
    speed: f32,
    gravity: f32,
    high_arc: bool,
) -> Vec3 {
    if !speed.is_finite() || speed <= 0.0 || !origin.is_finite() || !target.is_finite() {
        return Vec3::ZERO;
    }
    let dx = target.x - origin.x;
    let dz = target.z - origin.z;
    let d = (dx * dx + dz * dz).sqrt();
    let dy = target.y - origin.y;
    if !d.is_finite() || !dy.is_finite() {
        return Vec3::ZERO;
    }
    if d <= 1e-4 {
        let vy = if dy >= 0.0 { speed } else { -speed };
        return Vec3::new(0.0, vy, 0.0);
    }
    let hdir = Vec3::new(dx / d, 0.0, dz / d);
    let g = if gravity.is_finite() && gravity > 0.0 {
        gravity
    } else {
        0.0
    };
    let theta = if g <= 1e-6 {
        dy.atan2(d)
    } else {
        let v2 = speed * speed;
        let a = g * d * d / (2.0 * v2);
        let c = dy + a;
        let disc = d * d - 4.0 * a * c;
        if disc >= 0.0 {
            let root = disc.sqrt();
            let numer = if high_arc { d + root } else { d - root };
            let t = numer / (2.0 * a);
            t.atan()
        } else {
            std::f32::consts::FRAC_PI_4
        }
    };
    let vh = speed * theta.cos();
    let vv = speed * theta.sin();
    Vec3::new(hdir.x * vh, vv, hdir.z * vh)
}

fn solve_high_arc_velocity(
    origin: Vec3,
    target: Vec3,
    min_speed: f32,
    max_speed: f32,
    gravity: f32,
) -> Option<Vec3> {
    if !origin.is_finite()
        || !target.is_finite()
        || !min_speed.is_finite()
        || !max_speed.is_finite()
    {
        return None;
    }
    let v_min = min_speed.max(0.0);
    let v_max = max_speed.max(0.0);
    if v_min <= 0.0 || v_max < v_min {
        return None;
    }
    let dx = target.x - origin.x;
    let dz = target.z - origin.z;
    let d = (dx * dx + dz * dz).sqrt();
    let dy = target.y - origin.y;
    if !d.is_finite() || !dy.is_finite() {
        return None;
    }
    if d <= 1e-4 {
        let vy = if dy >= 0.0 { v_max } else { -v_max };
        return Some(Vec3::new(0.0, vy, 0.0));
    }
    let hdir = Vec3::new(dx / d, 0.0, dz / d);
    let g = if gravity.is_finite() && gravity > 0.0 {
        gravity
    } else {
        0.0
    };
    if g <= 1e-6 {
        return Some(launch_velocity_at(dy.atan2(d), v_min, hdir));
    }
    if d > dy + 1e-4 {
        let v45 = (g * d * d / (d - dy)).sqrt();
        if v45.is_finite() && v45 >= v_min && v45 <= v_max {
            return Some(launch_velocity_at(std::f32::consts::FRAC_PI_4, v45, hdir));
        }
    }
    if let Some(vel) = low_arc_at_speed(v_min, d, dy, g, hdir) {
        return Some(vel);
    }
    let a = g * d * d / (2.0 * v_max * v_max);
    let c = dy + a;
    let disc = d * d - 4.0 * a * c;
    if disc >= 0.0 {
        let t = (d + disc.sqrt()) / (2.0 * a);
        return Some(launch_velocity_at(t.atan(), v_max, hdir));
    }
    None
}

fn launch_velocity_at(theta: f32, speed: f32, hdir: Vec3) -> Vec3 {
    let vh = speed * theta.cos();
    let vv = speed * theta.sin();
    Vec3::new(hdir.x * vh, vv, hdir.z * vh)
}

fn low_arc_at_speed(speed: f32, d: f32, dy: f32, gravity: f32, hdir: Vec3) -> Option<Vec3> {
    if speed <= 0.0 || gravity <= 0.0 {
        return None;
    }
    let a = gravity * d * d / (2.0 * speed * speed);
    let c = dy + a;
    let disc = d * d - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let u = (d - disc.sqrt()) / (2.0 * a);
    if !u.is_finite() || u > 1.0 + 1e-4 {
        return None;
    }
    Some(launch_velocity_at(u.atan(), speed, hdir))
}

fn launch_pitch(velocity: Vec3) -> f32 {
    if !velocity.is_finite() {
        return 0.0;
    }
    let horizontal = (velocity.x * velocity.x + velocity.z * velocity.z).sqrt();
    if horizontal <= 1e-6 && velocity.y.abs() <= 1e-6 {
        return 0.0;
    }
    velocity.y.atan2(horizontal)
}

fn apply_spread(vel: Vec3, spread: f32, rng: &mut Rng) -> Vec3 {
    apply_spread_with_speed(vel, spread, 0.0, rng)
}

fn apply_spread_with_speed(vel: Vec3, spread: f32, speed_spread: f32, rng: &mut Rng) -> Vec3 {
    if !vel.is_finite() || vel.length_squared() <= 1e-12 {
        return vel;
    }
    let mut out = vel;
    if spread.is_finite() && spread > 0.0 {
        let yaw_offset = (rng.next_f32() * 2.0 - 1.0) * spread;
        let (s, c) = yaw_offset.sin_cos();
        let vx = out.x * c - out.z * s;
        let vz = out.x * s + out.z * c;
        out = Vec3::new(vx, out.y, vz);
    }
    if speed_spread.is_finite() && speed_spread > 0.0 {
        let factor = 1.0 + (rng.next_f32() * 2.0 - 1.0) * speed_spread.clamp(0.0, 1.0);
        out *= factor;
    }
    out
}

fn projectile_kind_for(kind: UnitKind, stats: &UnitStats) -> ProjectileKind {
    if let Some(projectile) = kind.def().projectile_kind {
        return projectile;
    }
    if stats.splash_radius > 0.0 {
        ProjectileKind::Cannonball
    } else {
        ProjectileKind::Bullet
    }
}

fn long_arrow_speed_factor(attacker: UnitKind, impact_speed: f32) -> f32 {
    if !impact_speed.is_finite() || impact_speed <= 0.0 {
        return LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN;
    }
    let v_ref = attacker.default_stats().projectile_speed;
    if !v_ref.is_finite() || v_ref <= 0.0 {
        return 1.0;
    }
    (impact_speed / v_ref).clamp(
        LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN,
        LONG_ARROW_SPEED_DAMAGE_FACTOR_MAX,
    )
}

fn seconds_to_ticks(seconds: f32, hz: u32) -> u32 {
    (seconds * hz.max(1) as f32).round().max(1.0) as u32
}

fn clamp_to_map(nav: &NavGrid, p: Vec2, margin: f32) -> Vec2 {
    if !p.is_finite() {
        return p;
    }
    let cell = nav.cell_size();
    let w = nav.width() as f32 * cell;
    let d = nav.depth() as f32 * cell;
    if !cell.is_finite() || cell <= 0.0 || w <= 0.0 || d <= 0.0 {
        return p;
    }
    let o = nav.origin();
    let mx = (w * 0.5).min(margin.max(0.0));
    let mz = (d * 0.5).min(margin.max(0.0));
    Vec2::new(
        p.x.clamp(o.x + mx, o.x + w - mx),
        p.y.clamp(o.y + mz, o.y + d - mz),
    )
}

// ------------------------- Info / Acquire / Squads -------------------------

type FullInfoQueryPre<'w, 's> = Query<
    'w,
    's,
    (
        &'static NtDenseIndex,
        &'static NtSimId,
        &'static NtTeam,
        &'static NtBlueprintTag,
        &'static NtPose,
        &'static NtHealth,
        &'static NtMotion,
    ),
>;

type FullInfoQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static NtDenseIndex,
        &'static NtSimId,
        &'static NtTeam,
        &'static NtBlueprintTag,
        &'static NtPose,
        &'static NtHealth,
        &'static NtMotion,
        Has<NtMounted>,
        Has<NtSkirmisher>,
        Has<NtShockCavalry>,
        Has<NtSpinCaster>,
        Has<NtHeavyStriker>,
    ),
>;

fn fill_info_pre(
    info: &mut NtProdInfo,
    d: usize,
    id: u32,
    team: u8,
    tag: NtBlueprintTag,
    pose: &NtPose,
    health: &NtHealth,
) {
    let Some(slot) = info.units.get_mut(d) else {
        return;
    };
    let kind = unit_kind_from_tag(tag);
    slot.id = id;
    slot.team = team;
    slot.kind = Some(kind);
    slot.pos = pose.pos;
    slot.alive = health.hp > 0.0;
}

fn rebuild_info_pre(query: &FullInfoQueryPre, info: &mut NtProdInfo) {
    let total = query.iter().len();
    if info.units.len() != total {
        info.units.clear();
        info.units.resize_with(total, NtUnitInfo::default);
    }
    for (dense, id, team, tag, pose, health, _motion) in query.iter() {
        fill_info_pre(info, dense.0 as usize, id.0, team.0, *tag, pose, health);
    }
}

#[allow(clippy::too_many_arguments)]
fn rebuild_info_post(query: &FullInfoQuery, info: &mut NtProdInfo, rebuild_spatial: bool) {
    let total = query.iter().len();
    if info.units.len() != total {
        info.units.clear();
        info.units.resize_with(total, NtUnitInfo::default);
    }
    for (
        dense,
        id,
        team,
        tag,
        pose,
        health,
        motion,
        has_mounted,
        has_skirmisher,
        has_shock,
        has_spin,
        has_heavy,
    ) in query.iter()
    {
        let d = dense.0 as usize;
        let Some(slot) = info.units.get_mut(d) else {
            continue;
        };
        let kind = unit_kind_from_tag(*tag);
        let speed_ratio = if has_skirmisher {
            let speed = kind.default_stats().speed.max(1e-3);
            let actual = motion.momentum.length() / kind.mass().max(1e-3);
            (actual / speed).clamp(0.0, 1.0)
        } else {
            0.0
        };
        *slot = NtUnitInfo {
            id: id.0,
            team: team.0,
            kind: Some(kind),
            pos: pose.pos,
            yaw: pose.yaw,
            hp: health.hp,
            alive: health.hp > 0.0,
            charge: motion.charge,
            stagger: motion.stagger,
            impact_cooldown: motion.impact_cooldown,
            speed_ratio,
            mounted: has_mounted,
            capability_bits: u8::from(has_skirmisher)
                | (u8::from(has_shock) << 1)
                | (u8::from(has_spin) << 2)
                | (u8::from(has_heavy) << 3),
        };
    }
    if rebuild_spatial {
        let mut entries = Vec::with_capacity(info.units.len());
        for u in &info.units {
            if u.alive {
                entries.push((u.id, u.pos));
            }
        }
        info.spatial.rebuild_unique(entries);
    }
}

pub fn refresh_info_pre(
    query: FullInfoQueryPre,
    mut info: ResMut<NtProdInfo>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    rebuild_info_pre(&query, &mut info);
    timings.finish(T_ACQUIRE, started);
}

pub fn refresh_info_post(
    query: FullInfoQuery,
    mut info: ResMut<NtProdInfo>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    rebuild_info_post(&query, &mut info, false);
    timings.finish(T_COMBAT, started);
}

pub fn rebuild_acquire_full(
    query: Query<(&NtSimId, &NtTeam, &NtPose, &NtHealth)>,
    mut grid: ResMut<NtAcquireGrid>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let entries = query
        .iter()
        .filter_map(|(id, team, pose, hp)| (hp.hp > 0.0).then_some((id.0, team.0, pose.pos)));
    grid.grid.rebuild(entries);
    timings.finish(T_ACQUIRE, started);
}

fn vertical_gap(terrain: &NtTerrain, unit_pos: Vec2, impact_pos: Vec3) -> f32 {
    let base = terrain.height_at(unit_pos);
    let top = base + UNIT_HIT_HEIGHT;
    if impact_pos.y < base {
        base - impact_pos.y
    } else if impact_pos.y > top {
        impact_pos.y - top
    } else {
        0.0
    }
}

fn clamp_scan_direction(p: Vec2, other: Vec2) -> Vec2 {
    let d = p - other;
    let len = d.length();
    if len.is_finite() && len > 1e-4 {
        d / len
    } else {
        Vec2::ZERO
    }
}

#[inline]
fn auto_acquire_radius(stats: UnitStats, stance: u8, vision: f32) -> f32 {
    match stance {
        STANCE_AGGRESSIVE => vision,
        STANCE_DEFENSIVE => stats.attack_range.max(4.0).min(stats.vision_range),
        STANCE_HOLDFIRE => 0.0,
        _ => vision,
    }
}

fn info_squad_alive_centroid(
    store: &NtProdStore,
    info: &NtProdInfo,
    sid: u32,
) -> Option<(Vec2, usize)> {
    let sq = store.squads.get(sid as usize)?;
    let mut sum = Vec2::ZERO;
    let mut count = 0usize;
    for &mid in &sq.members {
        if let Some(u) = info.units.get(mid as usize)
            && u.alive
        {
            sum += u.pos;
            count += 1;
        }
    }
    if count == 0 {
        None
    } else {
        Some((sum / count as f32, count))
    }
}

fn info_group_centroid(store: &NtProdStore, info: &NtProdInfo, squads: &[u32]) -> Option<Vec2> {
    let mut sum = Vec2::ZERO;
    let mut weight = 0usize;
    for &sid in squads {
        if let Some((center, count)) = info_squad_alive_centroid(store, info, sid) {
            sum += center * count as f32;
            weight += count;
        }
    }
    (weight > 0).then(|| sum / weight as f32)
}

fn group_action_close(a: NtGroupAction, b: NtGroupAction) -> bool {
    match (a, b) {
        (NtGroupAction::Hold, NtGroupAction::Hold) => true,
        (NtGroupAction::AttackMove(p), NtGroupAction::AttackMove(q)) => {
            (p - q).length_squared() <= ORDER_TARGET_EPS * ORDER_TARGET_EPS
        }
        _ => false,
    }
}

fn refresh_campaign_v2(camp: &mut NtCampaign, store: &NtProdStore, info: &NtProdInfo) {
    let perp = camp.axis_perp;
    let assault = camp.advance_to;
    let mut side_pos = 0.0f32;
    let mut side_neg = 0.0f32;
    for (sid, sq) in store.squads.iter().enumerate() {
        if sq.team == camp.team {
            continue;
        }
        if let Some((center, count)) = info_squad_alive_centroid(store, info, sid as u32) {
            let offset = (center - assault).dot(perp);
            if offset > FLANK_MIDLINE_BAND {
                side_pos += count as f32;
            } else if offset < -FLANK_MIDLINE_BAND {
                side_neg += count as f32;
            }
        }
    }
    let side = if side_pos <= side_neg { 1.0 } else { -1.0 };
    camp.assault_objective = assault;
    camp.support_objective = assault - camp.axis_dir * SUPPORT_STANDOFF;
    camp.flank_objective = assault + perp * (side * FLANK_OFFSET);
    camp.flank_side = side;
}

fn clamp_group_objective_v2(
    store: &NtProdStore,
    info: &NtProdInfo,
    nav: &NavGrid,
    group: &NtBattleGroup,
    point: Vec2,
) -> Vec2 {
    if !point.is_finite() {
        return point;
    }
    let cell = nav.cell_size();
    let width = nav.width() as f32 * cell;
    let depth = nav.depth() as f32 * cell;
    if !cell.is_finite()
        || cell <= 0.0
        || !width.is_finite()
        || !depth.is_finite()
        || width <= 0.0
        || depth <= 0.0
    {
        return point;
    }
    let origin = nav.origin();
    let mut margin_x = 2.0f32.min(width * 0.5);
    let mut margin_z = 2.0f32.min(depth * 0.5);
    for (si, &sid) in group.squads.iter().enumerate() {
        let Some(sq) = store.squads.get(sid as usize) else {
            continue;
        };
        let mut has_alive = false;
        let mut slot_x = 0.0f32;
        let mut slot_z = 0.0f32;
        let mut radius = 0.0f32;
        for &mid in &sq.members {
            let Some(u) = info.units.get(mid as usize) else {
                continue;
            };
            if !u.alive {
                continue;
            }
            has_alive = true;
            if let Some(ext) = store.units.get(mid as usize) {
                slot_x = slot_x.max(ext.slot_offset.x.abs());
                slot_z = slot_z.max(ext.slot_offset.y.abs());
            }
            if let Some(kind) = u.kind {
                radius = radius.max(kind.default_stats().radius);
            }
        }
        if !has_alive {
            continue;
        }
        let off = group.squad_offsets.get(si).copied().unwrap_or(Vec2::ZERO);
        margin_x = margin_x.max(2.0 + off.x.abs() + slot_x + radius);
        margin_z = margin_z.max(2.0 + off.y.abs() + slot_z + radius);
    }
    margin_x = margin_x.min(width * 0.5);
    margin_z = margin_z.min(depth * 0.5);
    Vec2::new(
        point
            .x
            .clamp(origin.x + margin_x, origin.x + width - margin_x),
        point
            .y
            .clamp(origin.y + margin_z, origin.y + depth - margin_z),
    )
}

fn explosion_carve_radius(splash_radius: f32) -> f32 {
    (splash_radius * 0.25).clamp(0.6, 1.2)
}

/// Apply explosion terrain destruction for the current step (authoritative world + nav + height cache).
/// Returns true when any blocks were removed and a patch was generated.
fn apply_terrain_events_impl(
    store: &mut NtProdStore,
    terrain: &mut NtTerrain,
    nav: &mut SimNav,
    flow: &mut NtFlowCache,
    tick: u64,
) -> bool {
    let mut removed_blocks: Vec<IVec3> = Vec::new();
    for ev in &store.events {
        if let SimEvent::Explosion { pos, radius } = ev {
            let carve = explosion_carve_radius(*radius);
            removed_blocks.extend(terrain.world.explode(*pos, carve));
        }
    }
    if removed_blocks.is_empty() {
        return false;
    }
    removed_blocks.sort_by_key(|p| (p.x, p.y, p.z));
    let mut removed_columns: Vec<(i32, i32)> = removed_blocks.iter().map(|p| (p.x, p.z)).collect();
    removed_columns.sort_unstable();
    removed_columns.dedup();
    let max_y = terrain.max_height as i32;
    let mut updates: Vec<(i32, i32, Option<f32>)> = Vec::new();
    for &(x, z) in &removed_columns {
        let new_h = terrain.world.surface_top(x, z, max_y);
        if x >= 0 && z >= 0 && (x as usize) < terrain.width && (z as usize) < terrain.depth {
            terrain.heights[z as usize * terrain.width + x as usize] = new_h.unwrap_or(0.0);
        }
        let Some((cx, cz)) = nav
            .grid
            .world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
        else {
            continue;
        };
        if nav.grid.height(cx, cz) != new_h {
            updates.push((cx, cz, new_h));
        }
    }
    if !updates.is_empty() {
        let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
        for &(cx, cz, _) in &updates {
            for dz in -1..=1 {
                for dx in -1..=1 {
                    region.push((cx + dx, cz + dz));
                }
            }
        }
        region.sort_unstable();
        region.dedup();
        let mut old_edges: Vec<TerrainNavEdge> = Vec::new();
        for &(ax, az) in &region {
            for &(dx, dz) in &TERRAIN_NAV_NEIGHBORS {
                let from = (ax, az);
                let to = (ax + dx, az + dz);
                old_edges.push((from, to, nav.grid.can_step(from, to)));
            }
        }
        for &(cx, cz, h) in &updates {
            nav.grid.set_surface(cx, cz, h);
        }
        let mut topology_changed = false;
        'outer: for &(from, to, old) in &old_edges {
            if old != nav.grid.can_step(from, to) {
                topology_changed = true;
                break 'outer;
            }
        }
        if topology_changed {
            flow.fields.clear();
        }
    }
    let version = store.terrain_version.wrapping_add(1);
    store.terrain_version = version;
    store.last_terrain_patch = Some(TerrainPatch {
        tick,
        version,
        solid_count: terrain.world.solid_count(),
        removed_blocks,
    });
    true
}

pub fn apply_terrain_full(
    mut store: ResMut<NtProdStore>,
    mut terrain: ResMut<NtTerrain>,
    mut nav: ResMut<SimNav>,
    mut flow: ResMut<NtFlowCache>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let tick = clock.tick;
    let _ = apply_terrain_events_impl(&mut store, &mut terrain, &mut nav, &mut flow, tick);
    timings.finish(T_COMBAT, started);
}

/// Current step's terrain patch, if any explosion removed blocks this tick.
pub fn native_terrain_patch(app: &App) -> Option<TerrainPatch> {
    app.world()
        .get_resource::<NtProdStore>()
        .and_then(|s| s.last_terrain_patch.clone())
}

/// Current authoritative terrain version (increments once per non-empty patch).
pub fn native_terrain_version(app: &App) -> u64 {
    app.world()
        .get_resource::<NtProdStore>()
        .map_or(0, |s| s.terrain_version)
}

/// Production hierarchical AI tick entry: stagger-refresh campaigns and battle groups.
pub fn update_ai_full(
    mut store: ResMut<NtProdStore>,
    info: Res<NtProdInfo>,
    nav: Res<SimNav>,
    clock: Res<SimClock>,
    index: Res<NtEntityIndex>,
    mut order_query: Query<&mut NtOrder>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let tick = clock.tick;
    let store_ref = &mut *store;
    if store_ref.campaigns.is_empty() && store_ref.battle_groups.is_empty() {
        timings.finish(T_ACQUIRE, started);
        return;
    }
    let campaign_due = store_ref
        .campaigns
        .iter()
        .any(|c| tick >= c.next_decision_tick);
    let group_due = store_ref
        .battle_groups
        .iter()
        .any(|g| tick >= g.next_decision_tick);
    if !campaign_due && !group_due {
        timings.finish(T_ACQUIRE, started);
        return;
    }
    let ai_started = Instant::now();
    let mut order_updates: Vec<(u32, NtOrder)> = Vec::new();
    let campaign_count = store_ref.campaigns.len();
    for ci in 0..campaign_count {
        if tick < store_ref.campaigns[ci].next_decision_tick {
            continue;
        }
        let mut camp = store_ref.campaigns[ci];
        refresh_campaign_v2(&mut camp, store_ref, &info);
        camp.next_decision_tick = tick.saturating_add(AI_DECISION_INTERVAL);
        store_ref.campaigns[ci] = camp;
        store_ref.ai_stats.decisions = store_ref.ai_stats.decisions.saturating_add(1);
    }
    let group_count = store_ref.battle_groups.len();
    for gi in 0..group_count {
        if tick < store_ref.battle_groups[gi].next_decision_tick {
            continue;
        }
        let mut g = store_ref.battle_groups[gi].clone();
        g.next_decision_tick = tick.saturating_add(AI_DECISION_INTERVAL);
        let Some(camp) = store_ref
            .campaigns
            .iter()
            .find(|c| c.team == g.team)
            .copied()
        else {
            store_ref.battle_groups[gi] = g;
            store_ref.ai_stats.decisions = store_ref.ai_stats.decisions.saturating_add(1);
            continue;
        };
        let centroid = info_group_centroid(store_ref, &info, &g.squads).unwrap_or(g.home);
        let lateral = (g.home - camp.start_centroid).dot(camp.axis_perp);
        let lane_offset = camp.axis_perp * lateral;
        let (desired, objective_raw) = match g.role {
            GroupRole::Assault => {
                let point = camp.assault_objective + lane_offset;
                (NtGroupAction::AttackMove(point), point)
            }
            GroupRole::RangedSupport => {
                let point = camp.support_objective + lane_offset;
                (NtGroupAction::AttackMove(point), point)
            }
            GroupRole::Flank => {
                let group_side = if lateral.abs() > 1.0 {
                    lateral.signum()
                } else {
                    camp.flank_side
                };
                let point = if group_side == camp.flank_side {
                    camp.flank_objective + camp.axis_perp * lateral
                } else {
                    camp.assault_objective + camp.axis_perp * lateral
                };
                (NtGroupAction::AttackMove(point), point)
            }
            GroupRole::Reserve => {
                let mut initial = 0u32;
                let mut alive = 0u32;
                for sq in &store_ref.squads {
                    if sq.team == g.team {
                        initial = initial.saturating_add(sq.initial_members);
                        alive = alive.saturating_add(sq.alive);
                    }
                }
                let ratio = if initial == 0 {
                    1.0
                } else {
                    alive as f32 / initial as f32
                };
                if !g.committed {
                    if g.hold_until == 0 {
                        g.hold_until = tick.saturating_add(RESERVE_HOLD_TICKS);
                    }
                    if tick >= g.hold_until || ratio < RESERVE_COMMIT_ALIVE_RATIO {
                        g.committed = true;
                    }
                }
                if g.committed {
                    let point = camp.assault_objective + lane_offset;
                    (NtGroupAction::AttackMove(point), point)
                } else {
                    (NtGroupAction::Hold, g.home)
                }
            }
            GroupRole::Defend => {
                let point = camp.advance_to;
                if (centroid - point).length_squared()
                    <= DEFEND_ARRIVE_RADIUS * DEFEND_ARRIVE_RADIUS
                {
                    (NtGroupAction::Hold, point)
                } else {
                    (NtGroupAction::AttackMove(point), point)
                }
            }
        };
        let objective = clamp_group_objective_v2(store_ref, &info, &nav.grid, &g, objective_raw);
        let desired = match desired {
            NtGroupAction::AttackMove(_) => NtGroupAction::AttackMove(objective),
            NtGroupAction::Hold => NtGroupAction::Hold,
        };
        g.objective = objective;
        let unchanged = g
            .last_action
            .is_some_and(|prev| group_action_close(prev, desired));
        if !unchanged {
            let mut applied = 0u32;
            for (si, &sid) in g.squads.iter().enumerate() {
                let Some(sq) = store_ref.squads.get(sid as usize) else {
                    continue;
                };
                if sq.routing || sq.manual_control || sq.alive == 0 {
                    continue;
                }
                let members = sq.members.clone();
                let offset = g.squad_offsets.get(si).copied().unwrap_or(Vec2::ZERO);
                let active = matches!(desired, NtGroupAction::AttackMove(_));
                if let Some(sq_mut) = store_ref.squads.get_mut(sid as usize) {
                    if active {
                        sq_mut.order_offset = if offset.is_finite() {
                            offset
                        } else {
                            Vec2::ZERO
                        };
                    } else {
                        sq_mut.order_offset = Vec2::ZERO;
                    }
                    sq_mut.target_id = u32::MAX;
                    sq_mut.next_target_refresh = 0;
                }
                for mid in members {
                    let Some(u) = info.units.get(mid as usize) else {
                        continue;
                    };
                    if !u.alive {
                        continue;
                    }
                    if let Some(ext) = store_ref.units.get_mut(mid as usize) {
                        ext.kite_retreating = false;
                        ext.kite_timer = 0.0;
                        ext.kite_dir = Vec2::ZERO;
                    }
                    let target = if active { objective } else { u.pos };
                    order_updates.push((
                        mid,
                        NtOrder {
                            target,
                            active,
                            kite_allowed: active,
                        },
                    ));
                }
                applied += 1;
            }
            if applied > 0 {
                g.last_action = Some(desired);
                store_ref.ai_stats.orders_issued =
                    store_ref.ai_stats.orders_issued.saturating_add(applied);
            }
        }
        store_ref.battle_groups[gi] = g;
        store_ref.ai_stats.decisions = store_ref.ai_stats.decisions.saturating_add(1);
    }
    let us = ai_started.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    store_ref.ai_stats.last_us = us;
    store_ref.ai_stats.max_us = store_ref.ai_stats.max_us.max(us);
    timings.finish(T_ACQUIRE, started);
    for (dense, new_order) in order_updates {
        let Some(&entity) = index.entities.get(dense as usize) else {
            continue;
        };
        if let Ok(mut order) = order_query.get_mut(entity) {
            *order = new_order;
        }
    }
}

#[allow(clippy::needless_range_loop)]
pub fn update_squads_full(
    mut store: ResMut<NtProdStore>,
    info: Res<NtProdInfo>,
    grid: Res<NtAcquireGrid>,
    nav: Res<SimNav>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let tick = clock.tick;
    let mut scratch = Vec::new();
    // (sid, routing_flag, rout_target, trigger_kind): trigger_kind 0 = route target update,
    // 1 = entering rout, 2 = rally.
    let mut actions: Vec<(usize, bool, Vec2, u32)> = Vec::new();
    let mut target_updates: Vec<(usize, u32, u64)> = Vec::new();
    for sid in 0..store.squads.len() {
        let sq = &store.squads[sid];
        if sq.alive == 0 {
            continue;
        }
        let mut leader = None;
        for &mid in &sq.members {
            if let Some(u) = info.units.get(mid as usize)
                && u.alive
            {
                leader = Some((mid, u));
                break;
            }
        }
        let Some((leader_id, leader_unit)) = leader else {
            continue;
        };
        let leader_pos = leader_unit.pos;
        if sq.routing {
            let since_damage = tick.saturating_sub(sq.last_damage_tick);
            if since_damage >= u64::from(ROUT_CALM_TICKS) {
                actions.push((sid, false, sq.rout_target, 2));
            } else if tick >= sq.next_rout_retarget {
                grid.grid
                    .collect_enemies(sq.team, leader_pos, 72.0, &mut scratch);
                let mut nearest: Option<(f32, u32)> = None;
                let mut repulse = Vec2::ZERO;
                for &uid in &scratch {
                    let Some(e) = info.units.get(uid as usize) else {
                        continue;
                    };
                    if !e.alive {
                        continue;
                    }
                    let d = leader_pos - e.pos;
                    let d2 = d.length_squared();
                    if !d2.is_finite() {
                        continue;
                    }
                    if nearest.is_none_or(|(bd, bid)| d2 < bd || (d2 == bd && uid < bid)) {
                        nearest = Some((d2, uid));
                    }
                    let dist = d2.sqrt();
                    if dist > 1e-4 {
                        repulse += d / dist / (dist + 1.0);
                    }
                }
                let dir = if repulse.length_squared() > 0.04 {
                    repulse.normalize()
                } else {
                    nearest
                        .and_then(|(_, uid)| info.units.get(uid as usize))
                        .map_or(Vec2::ZERO, |e| clamp_scan_direction(leader_pos, e.pos))
                };
                if dir.length_squared() > 1e-6 {
                    actions.push((sid, true, leader_pos + dir * ROUT_FLEE_DISTANCE, 0));
                }
            }
            continue;
        }
        if sq.initial_members >= MIN_ROUT_SQUAD_SIZE && sq.morale <= MORALE_ROUT_THRESHOLD {
            grid.grid
                .collect_enemies(sq.team, leader_pos, 72.0, &mut scratch);
            let mut nearest: Option<(f32, u32)> = None;
            let mut repulse = Vec2::ZERO;
            for &uid in &scratch {
                let Some(e) = info.units.get(uid as usize) else {
                    continue;
                };
                if !e.alive {
                    continue;
                }
                let d = leader_pos - e.pos;
                let d2 = d.length_squared();
                if !d2.is_finite() {
                    continue;
                }
                if nearest.is_none_or(|(bd, bid)| d2 < bd || (d2 == bd && uid < bid)) {
                    nearest = Some((d2, uid));
                }
                let dist = d2.sqrt();
                if dist > 1e-4 {
                    repulse += d / dist / (dist + 1.0);
                }
            }
            let dir = if repulse.length_squared() > 0.04 {
                repulse.normalize()
            } else {
                nearest
                    .and_then(|(_, uid)| info.units.get(uid as usize))
                    .map_or(Vec2::ZERO, |e| clamp_scan_direction(leader_pos, e.pos))
            };
            let target = if dir.length_squared() > 1e-6 {
                leader_pos + dir * ROUT_FLEE_DISTANCE
            } else {
                leader_pos
            };
            actions.push((sid, true, target, 1));
            continue;
        }
        // Shared squad target refresh (production SQUAD_ACQUIRE_STRIDE cadence).
        let kind = leader_unit.kind.unwrap_or(UnitKind::Swordsman);
        let ext = store
            .units
            .get(leader_id as usize)
            .copied()
            .unwrap_or_default();
        let stance = ext.stance;
        if stance == STANCE_HOLDFIRE {
            if sq.target_id != u32::MAX {
                target_updates.push((sid, u32::MAX, tick.saturating_add(SQUAD_ACQUIRE_STRIDE)));
            }
            continue;
        }
        let weapon = kind.active_weapon(ext.weapon());
        let vision = kind.default_stats().vision_range.max(weapon.range);
        let radius = auto_acquire_radius(kind.default_stats(), stance, vision);
        let cached_valid = sq.target_id != u32::MAX
            && info.units.get(sq.target_id as usize).is_some_and(|t| {
                t.alive
                    && t.team != sq.team
                    && (t.pos - leader_pos).length_squared() <= radius * radius
            });
        if tick >= sq.next_target_refresh || (sq.target_id != u32::MAX && !cached_valid) {
            let target = if cached_valid {
                sq.target_id
            } else {
                grid.grid
                    .nearest_enemy_target(sq.team, leader_pos, radius)
                    .map_or(u32::MAX, |(tid, _, _)| tid)
            };
            target_updates.push((sid, target, tick.saturating_add(SQUAD_ACQUIRE_STRIDE)));
        }
    }
    for (sid, routing, rout_target, trigger_kind) in actions {
        let clamped_target = clamp_to_map(&nav.grid, rout_target, 2.0);
        if trigger_kind == 1 {
            store.stats.routing_events += 1;
        }
        if let Some(sq) = store.squads.get_mut(sid) {
            match trigger_kind {
                1 => {
                    sq.routing = true;
                    sq.calm_ticks = 0;
                    sq.rout_target = clamped_target;
                    sq.next_rout_retarget = tick.saturating_add(ROUT_RETARGET_TICKS);
                    sq.target_id = u32::MAX;
                    sq.next_target_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
                2 => {
                    sq.routing = false;
                    sq.calm_ticks = 0;
                    sq.morale = sq.morale.max(MORALE_RALLY_VALUE);
                    sq.next_target_refresh = 0;
                }
                _ => {
                    if routing {
                        sq.rout_target = clamped_target;
                    }
                }
            }
        }
    }
    for (sid, target, next_refresh) in target_updates {
        if let Some(sq) = store.squads.get_mut(sid) {
            if sq.routing {
                continue;
            }
            if sq.target_id != target || sq.next_target_refresh != next_refresh {
                sq.target_id = target;
                sq.next_target_refresh = next_refresh;
            }
        }
    }
    timings.finish(T_ACQUIRE, started);
}

pub fn acquire_targets_full(
    mut query: Query<(&NtDenseIndex, &NtTeam, &mut NtProdAttack)>,
    info: Res<NtProdInfo>,
    store: Res<NtProdStore>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let tick = clock.tick;
    let Ok(tables) = query.contiguous_iter_mut() else {
        panic!("full acquire query must be dense");
    };
    for (dense_ids, team_ids, mut atk_wraps) in tables {
        let count = dense_ids.len();
        if count == 0 {
            continue;
        }
        let atk_slice = atk_wraps.bypass_change_detection();
        for i in 0..count {
            let dense_idx = dense_ids[i].0 as usize;
            let team = team_ids[i];
            let atk = &mut atk_slice[i].0;
            let Some(u) = info.units.get(dense_idx).copied() else {
                continue;
            };
            if !u.alive {
                atk.has_target = false;
                atk.target_id = u32::MAX;
                atk.damage = 0.0;
                continue;
            }
            let ext = store.units.get(dense_idx).copied().unwrap_or_default();
            if ext.stance == STANCE_HOLDFIRE {
                atk.target_id = u32::MAX;
                atk.has_target = false;
                atk.damage = 0.0;
                continue;
            }
            let squad = store.squads.get(ext.squad as usize);
            let routing = squad.is_some_and(|sq| sq.routing);
            let raw_target = if routing {
                u32::MAX
            } else {
                squad.map_or(u32::MAX, |sq| sq.target_id)
            };
            let valid = raw_target != u32::MAX
                && info
                    .units
                    .get(raw_target as usize)
                    .is_some_and(|t| t.alive && t.team != team.0);
            let mut target = if valid { raw_target } else { u32::MAX };
            if target != u32::MAX && ext.stance == STANCE_DEFENSIVE {
                let radius = u.kind.map_or(f32::INFINITY, |kind| {
                    let stats = kind.default_stats();
                    auto_acquire_radius(stats, STANCE_DEFENSIVE, stats.vision_range)
                });
                if let Some(t) = info.units.get(target as usize)
                    && (t.pos - u.pos).length_squared() > radius * radius
                {
                    target = u32::MAX;
                }
            }
            let has_target = target != u32::MAX;
            if atk.target_id != target || atk.has_target != has_target {
                atk.target_id = target;
                atk.has_target = has_target;
                atk.next_scan_tick = tick.saturating_add(ACQUIRE_REFRESH_TICKS);
            }
            atk.damage = 0.0;
        }
    }
    timings.finish(T_ACQUIRE, started);
}
// ------------------------- Full movement -------------------------

#[allow(clippy::too_many_arguments)]
fn full_steer_one(
    pose: &NtPose,
    order: &NtOrder,
    tag: NtBlueprintTag,
    dense: NtDenseIndex,
    motion: &mut NtMotion,
    dt: f32,
    nav: &SimNav,
    flow_cache: &NtFlowCache,
    store: &NtProdStore,
    info: &NtProdInfo,
) -> Option<(Vec2, f32)> {
    let dense_idx = dense.0 as usize;
    let uinfo = info.units.get(dense_idx)?;
    if !uinfo.alive {
        return None;
    }
    let ext = store.units.get(dense_idx).copied().unwrap_or_default();
    if ext.spin_timer > 0.0 || ext.weapon_swap_timer > 0.0 {
        return None;
    }
    let kind = unit_kind_from_tag(tag);
    let squad = store.squads.get(ext.squad as usize);
    let routing = squad.is_some_and(|sq| sq.routing);
    let kiting = ext.kite_retreating
        && ext.kite_timer > 0.0
        && ext.stance != STANCE_HOLDFIRE
        && ext.weapon() == WeaponMode::Bow
        && kind.def().skirmisher.is_some();
    if !routing && !order.active && !kiting {
        return None;
    }
    let cur = pose.pos;
    let flow_target = order.target;
    let (target, formation_anchor) = if routing {
        (squad.map_or(order.target, |sq| sq.rout_target), cur)
    } else {
        let order_offset = squad.map_or(Vec2::ZERO, |sq| sq.order_offset);
        let slot_total = order_offset + ext.slot_offset;
        (order.target + slot_total, cur - slot_total)
    };
    let to_target = target - cur;
    let dist = to_target.length();
    if !kiting && (!dist.is_finite() || dist <= ARRIVE_EPS) {
        return None;
    }
    let mut speed = kind.default_stats().speed.max(0.0);
    if motion.stagger > 0.0 {
        speed *= (1.0 - STAGGER_SPEED_SLOW * motion.stagger.clamp(0.0, 1.0)).max(0.2);
    }
    if !routing && kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) && motion.charge > 0.0 {
        speed *= 1.0 + CAVALRY_CHARGE_SPEED_BONUS * motion.charge.clamp(0.0, 1.0);
    }
    if routing {
        speed *= ROUT_SPEED_MULT;
    }
    if !speed.is_finite() || speed <= 0.0 {
        return None;
    }
    let max_step = speed * dt;
    let step = if kiting { max_step } else { max_step.min(dist) };
    if !step.is_finite() || step <= 0.0 {
        return None;
    }
    let direct = if dist > 1e-6 {
        to_target / dist
    } else {
        Vec2::ZERO
    };
    let mut dir = direct;
    if kiting {
        // Kiting overrides both arrival at the order target and formation
        // steering; otherwise units that reached their slot stop retreating
        // when an enemy closes in. A zero kite_dir means leash-hold in place.
        if ext.kite_dir.length_squared() <= 1e-6 {
            return None;
        }
        dir = ext.kite_dir.normalize();
    } else if !routing
        && (flow_target - formation_anchor).length() > DIRECT_NEAR
        && let Some(cell) = nav.grid.world_to_cell(flow_target)
        && let Some(field) = flow_cache.fields.get(&cell)
    {
        let d = field.sample_world(formation_anchor);
        if d.length_squared() > 1e-8 {
            dir = d.normalize();
        }
    }
    if !dir.is_finite() || dir.length_squared() <= 1e-8 {
        return None;
    }
    let desired = cur + dir * step;
    let mut new_xz = native_sep_prod::try_move_xz(&nav.grid, cur, desired);
    let mut moved = new_xz - cur;
    if moved.length() <= 1e-6 {
        // Perpendicular slide fallback (production steer fallback).
        let perp_a = Vec2::new(-dir.y, dir.x);
        let perp_b = Vec2::new(dir.y, -dir.x);
        for perp in [perp_a, perp_b] {
            let cand = native_sep_prod::try_move_xz(&nav.grid, cur, cur + perp * step);
            let mv = cand - cur;
            if mv.length() > 1e-6 {
                new_xz = cand;
                moved = mv;
                break;
            }
        }
    }
    if !moved.is_finite() || moved.length() <= 1e-6 {
        motion.steer_stuck = motion.steer_stuck.saturating_add(1);
        return None;
    }
    motion.steer_stuck = 0;
    let target_yaw = moved.x.atan2(moved.y);
    let new_yaw = smooth_yaw(pose.yaw, target_yaw, TURN_RATE * dt);
    Some((new_xz - cur, new_yaw))
}

#[allow(clippy::too_many_arguments)]
pub fn full_move_direct(
    mut query: Query<(
        &mut NtPose,
        &NtOrder,
        &NtBlueprintTag,
        &NtDenseIndex,
        &mut NtMotion,
    )>,
    store: Res<NtProdStore>,
    info: Res<NtProdInfo>,
    flow_cache: Res<NtFlowCache>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    dedicated: Option<Res<crate::native::NativeDedicatedPool>>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let store_ref = &*store;
    let info_ref = &*info;
    let flow_ref = &*flow_cache;
    let nav_ref = &*nav;
    if options.intra_parallel && options.workers > 1 {
        let Ok(tables) = query.contiguous_iter_mut() else {
            panic!("full move query must be dense");
        };
        for (mut poses, orders, tags, dense_ids, mut motions) in tables {
            let count = poses.len();
            if count == 0 {
                continue;
            }
            let pose_slice = poses.bypass_change_detection();
            let motion_slice = motions.bypass_change_detection();
            let shard_len = count.div_ceil(4).max(1);
            crate::native::run_pool_scope(&options, dedicated.as_deref(), |scope| {
                for ((((pose_chunk, order_chunk), tag_chunk), dense_chunk), motion_chunk) in
                    pose_slice
                        .chunks_mut(shard_len)
                        .zip(orders.chunks(shard_len))
                        .zip(tags.chunks(shard_len))
                        .zip(dense_ids.chunks(shard_len))
                        .zip(motion_slice.chunks_mut(shard_len))
                {
                    scope.spawn(async move {
                        for i in 0..pose_chunk.len() {
                            let pose = &mut pose_chunk[i];
                            let start = pose.pos;
                            let motion = &mut motion_chunk[i];
                            if let Some((delta, yaw)) = full_steer_one(
                                pose,
                                &order_chunk[i],
                                tag_chunk[i],
                                dense_chunk[i],
                                motion,
                                dt,
                                nav_ref,
                                flow_ref,
                                store_ref,
                                info_ref,
                            ) {
                                pose.pos += delta;
                                pose.yaw = yaw;
                            }
                            let kind = unit_kind_from_tag(tag_chunk[i]);
                            crate::native::update_motion_prod(motion, start, pose.pos, kind, dt);
                        }
                    });
                }
            });
        }
    } else {
        for (mut pose, order, tag, dense, mut motion) in &mut query {
            let start = pose.pos;
            if let Some((delta, yaw)) = full_steer_one(
                &pose,
                order,
                *tag,
                *dense,
                &mut motion,
                dt,
                nav_ref,
                flow_ref,
                store_ref,
                info_ref,
            ) {
                pose.pos += delta;
                pose.yaw = yaw;
            }
            let kind = unit_kind_from_tag(*tag);
            crate::native::update_motion_prod(&mut motion, start, pose.pos, kind, dt);
        }
    }
    timings.finish(T_MOVE, started);
}

#[allow(clippy::too_many_arguments)]
pub fn full_move_dataflow(
    mut query: Query<(
        &NtDenseIndex,
        &NtOrder,
        &NtBlueprintTag,
        &NtPose,
        &mut NtMoveDelta,
        &mut NtMotion,
    )>,
    store: Res<NtProdStore>,
    info: Res<NtProdInfo>,
    flow_cache: Res<NtFlowCache>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let store_ref = &*store;
    let info_ref = &*info;
    let flow_ref = &*flow_cache;
    let nav_ref = &*nav;
    if options.intra_parallel && options.workers > 1 {
        query
            .par_iter_mut()
            .for_each(move |(dense, order, tag, pose, mut delta, mut motion)| {
                if let Some((mv, yaw)) = full_steer_one(
                    pose,
                    order,
                    *tag,
                    *dense,
                    &mut motion,
                    dt,
                    nav_ref,
                    flow_ref,
                    store_ref,
                    info_ref,
                ) {
                    delta.delta = mv;
                    delta.yaw = yaw;
                    delta.active = true;
                } else {
                    delta.delta = Vec2::ZERO;
                    delta.yaw = pose.yaw;
                    delta.active = false;
                }
            });
    } else {
        for (dense, order, tag, pose, mut delta, mut motion) in &mut query {
            if let Some((mv, yaw)) = full_steer_one(
                pose,
                order,
                *tag,
                *dense,
                &mut motion,
                dt,
                nav_ref,
                flow_ref,
                store_ref,
                info_ref,
            ) {
                delta.delta = mv;
                delta.yaw = yaw;
                delta.active = true;
            } else {
                delta.delta = Vec2::ZERO;
                delta.yaw = pose.yaw;
                delta.active = false;
            }
        }
    }
    timings.finish(T_MOVE, started);
}

// ------------------------- Combat / damage helpers -------------------------

#[allow(clippy::too_many_arguments)]
pub fn apply_damage(
    target_id: u32,
    attacker: UnitKind,
    raw_damage: f32,
    ranged: bool,
    tick: u64,
    extra_stagger: f32,
    extra_knockback: Vec2,
    extra_morale: f32,
    index: &NtEntityIndex,
    healths: &mut Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    info: &mut NtProdInfo,
    store: &mut NtProdStore,
) -> bool {
    let dense = target_id as usize;
    let Some(tinfo) = info.units.get(dense).copied() else {
        return false;
    };
    if !tinfo.alive {
        return false;
    }
    let Some(kind) = tinfo.kind else {
        return false;
    };
    let Some(&entity) = index.entities.get(dense) else {
        return false;
    };
    let final_damage = effective_damage(attacker, kind, raw_damage, ranged);
    if !final_damage.is_finite() || final_damage <= 0.0 {
        return false;
    }
    let Ok((mut health, mut morale, mut motion)) = healths.get_mut(entity) else {
        return false;
    };
    let hp_before = health.hp;
    let died = {
        health.hp = (health.hp - final_damage).max(0.0);
        health.hp <= 0.0 && hp_before > 0.0
    };
    if extra_stagger.is_finite() && extra_stagger > 0.0 {
        motion.stagger = (motion.stagger + extra_stagger).clamp(0.0, 1.0);
    }
    if extra_knockback.is_finite() && extra_knockback.length_squared() > 0.0 {
        motion.knockback += extra_knockback;
    }
    store.record_hit_morale(target_id, final_damage, health.max_hp, tick, died);
    if extra_morale.is_finite() && extra_morale > 0.0 {
        let sid = store.units.get(dense).map(|e| e.squad).unwrap_or(0);
        store.add_squad_morale(sid, extra_morale, tick);
    }
    let ext = store.units.get(dense).copied().unwrap_or_default();
    let sq_morale = store.squad_morale(ext.squad);
    morale.value = sq_morale;
    if let Some(iu) = info.units.get_mut(dense) {
        iu.hp = health.hp;
        iu.alive = health.hp > 0.0;
    }
    if died {
        store.push_event(SimEvent::UnitDied {
            id: UnitId(target_id),
            team: TeamId(tinfo.team),
            kind,
            pos: Vec3::new(tinfo.pos.x, 0.0, tinfo.pos.y),
        });
    }
    died
}

type FullCombatQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static NtDenseIndex,
        &'static NtSimId,
        &'static NtTeam,
        &'static NtBlueprintTag,
        &'static NtOrder,
        &'static mut NtPose,
        &'static mut NtProdAttack,
        &'static mut NtProdAim,
    ),
>;

#[allow(clippy::too_many_arguments)]
pub fn full_combat(
    mut units: FullCombatQuery,
    mut targets: Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    index: Res<NtEntityIndex>,
    mut info: ResMut<NtProdInfo>,
    mut store: ResMut<NtProdStore>,
    terrain: Res<NtTerrain>,
    grid: Res<NtAcquireGrid>,
    cfg: Res<SimConfig>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let tick = clock.tick;
    let info_ref = &mut *info;
    let store_ref = &mut *store;
    let Ok(tables) = units.contiguous_iter_mut() else {
        panic!("full combat query must be dense");
    };
    let mut scratch: Vec<u32> = Vec::new();
    for (dense_ids, _ids, team_ids, tags, orders, mut poses, mut atk_wraps, mut aim_wraps) in tables
    {
        let count = poses.len();
        if count == 0 {
            continue;
        }
        let pose_slice = poses.bypass_change_detection();
        let atk_slice = atk_wraps.bypass_change_detection();
        let aim_slice = aim_wraps.bypass_change_detection();
        for i in 0..count {
            let dense_idx = dense_ids[i].0 as usize;
            let atk = &mut atk_slice[i].0;
            // Fast path before copying the dense unit-info/ext records: most 300k
            // units are idle bow-mode units with no target and no active timers.
            if !atk.has_target
                && atk.phase == AttackPhase::Idle
                && atk.cooldown <= 0.0
                && info_ref.units.get(dense_idx).is_some_and(|u| u.alive)
                && let Some(ext) = store_ref.units.get(dense_idx)
                && ext.weapon_swap_timer <= 0.0
                && ext.spin_timer <= 0.0
                && ext.spin_cooldown <= 0.0
                && ext.heavy_cooldown <= 0.0
                && ext.kite_timer <= 0.0
                && !ext.kite_retreating
                && ext.weapon_mode == 0
            {
                continue;
            }
            let Some(self_info) = info_ref.units.get(dense_idx).copied() else {
                continue;
            };
            let pose = &mut pose_slice[i];
            let aim = &mut aim_slice[i].0;
            let team = team_ids[i];
            let tag = tags[i];
            let capability_bits = self_info.capability_bits;
            let has_skirmisher = capability_bits & 1 != 0;
            let has_shock = capability_bits & 2 != 0;
            let has_spin = capability_bits & 4 != 0;
            let has_heavy = capability_bits & 8 != 0;
            if !self_info.alive {
                atk.target_id = u32::MAX;
                atk.has_target = false;
                atk.damage = 0.0;
                atk.phase = AttackPhase::Idle;
                continue;
            }
            let kind = unit_kind_from_tag(tag);
            // Keep the original fast-path guard for non-bow/skirmisher cases that
            // were not eligible for the pre-copy skip above (e.g. sword-mode
            // skirmishers, which must still swap back to bow).
            let ext = store_ref.units.get(dense_idx).copied().unwrap_or_default();
            if !atk.has_target
                && atk.phase == AttackPhase::Idle
                && atk.cooldown <= 0.0
                && ext.weapon_swap_timer <= 0.0
                && ext.spin_timer <= 0.0
                && ext.spin_cooldown <= 0.0
                && ext.heavy_cooldown <= 0.0
                && ext.kite_timer <= 0.0
                && !ext.kite_retreating
                && (!has_skirmisher || ext.weapon_mode == 0)
            {
                continue;
            }
            atk.cooldown = (atk.cooldown - dt).max(0.0);
            if atk.phase == AttackPhase::Recovery && atk.cooldown <= 0.0 {
                atk.phase = AttackPhase::Idle;
            }
            // Capability timers (real-time decremented).
            if let Some(e) = store_ref.units.get_mut(dense_idx) {
                if e.weapon_swap_timer > 0.0 {
                    e.weapon_swap_timer = (e.weapon_swap_timer - dt).max(0.0);
                    if e.weapon_swap_timer <= 0.0 {
                        e.weapon_swap_total = 0.0;
                    }
                }
                if has_spin || has_heavy {
                    e.spin_timer = (e.spin_timer - dt).max(0.0);
                    e.spin_cooldown = (e.spin_cooldown - dt).max(0.0);
                    e.heavy_cooldown = (e.heavy_cooldown - dt).max(0.0);
                }
                if e.kite_timer > 0.0 {
                    e.kite_timer = (e.kite_timer - dt).max(0.0);
                }
            }
            let _ = ext;
            let ext = store_ref.units.get(dense_idx).copied().unwrap_or_default();
            let squad = store_ref.squads.get(ext.squad as usize);
            if squad.is_some_and(|sq| sq.routing) {
                if atk.phase == AttackPhase::Windup {
                    atk.phase = AttackPhase::Idle;
                    atk.windup_timer = 0.0;
                    atk.windup_total = 0.0;
                    atk.windup_target = u32::MAX;
                }
                continue;
            }
            if ext.stance == STANCE_HOLDFIRE {
                atk.target_id = u32::MAX;
                atk.has_target = false;
                atk.damage = 0.0;
                if atk.phase == AttackPhase::Windup {
                    atk.phase = AttackPhase::Idle;
                    atk.windup_timer = 0.0;
                    atk.windup_total = 0.0;
                    atk.windup_target = u32::MAX;
                }
                if ext.spin_timer > 0.0
                    && let Some(e) = store_ref.units.get_mut(dense_idx)
                {
                    e.spin_timer = 0.0;
                }
                continue;
            }
            if ext.spin_timer > 0.0 {
                continue;
            }
            if ext.weapon_swap_timer > 0.0 {
                continue;
            }
            // Skirmisher weapon swap hysteresis (capability component gated).
            if let Some(sk) = has_skirmisher.then(|| kind.def().skirmisher).flatten() {
                let tid = atk.target_id;
                let target_dist = if atk.has_target
                    && info_ref
                        .units
                        .get(tid as usize)
                        .is_some_and(|t| t.alive && t.team != team.0)
                {
                    info_ref
                        .units
                        .get(tid as usize)
                        .map(|t| (t.pos - pose.pos).length())
                } else {
                    None
                };
                let mode = ext.weapon();
                let switch_to = match mode {
                    WeaponMode::Bow
                        if target_dist.is_some_and(|d| d <= sk.melee_enter_distance) =>
                    {
                        Some(WeaponMode::Sword)
                    }
                    WeaponMode::Sword
                        if target_dist.is_none_or(|d| d >= sk.melee_exit_distance) =>
                    {
                        Some(WeaponMode::Bow)
                    }
                    _ => None,
                };
                if let Some(mode) = switch_to {
                    if let Some(e) = store_ref.units.get_mut(dense_idx) {
                        e.set_weapon(mode);
                        e.weapon_swap_timer = sk.swap_time;
                        e.weapon_swap_total = sk.swap_time;
                    }
                    store_ref.stats.weapon_swaps += 1;
                    atk.phase = AttackPhase::Idle;
                    atk.windup_timer = 0.0;
                    atk.windup_total = 0.0;
                    atk.windup_target = u32::MAX;
                    continue;
                }
            }
            // Skirmisher kite: production uses nearest threat within kite_stop
            // (independent of shared squad target), only on AttackMove-like orders.
            if let Some(sk) = has_skirmisher.then(|| kind.def().skirmisher).flatten() {
                let ext_now = store_ref.units.get(dense_idx).copied().unwrap_or_default();
                let kite_order = orders[i];
                let threat_pos = if kite_order.kite_allowed
                    && ext_now.stance != STANCE_HOLDFIRE
                    && ext_now.weapon() == WeaponMode::Bow
                {
                    grid.grid
                        .collect_enemies(team.0, pose.pos, sk.kite_stop, &mut scratch);
                    let mut best: Option<(f32, u32, Vec2)> = None;
                    for &uid in scratch.iter() {
                        let Some(t) = info_ref.units.get(uid as usize) else {
                            continue;
                        };
                        if !t.alive || t.team == team.0 {
                            continue;
                        }
                        let d2 = (t.pos - pose.pos).length_squared();
                        if !d2.is_finite() {
                            continue;
                        }
                        if best.is_none_or(|(bd, bid, _)| d2 < bd || (d2 == bd && uid < bid)) {
                            best = Some((d2, uid, t.pos));
                        }
                    }
                    best.map(|(_, _, p)| p)
                } else {
                    None
                };
                if let Some(tpos) = threat_pos {
                    let dist = (tpos - pose.pos).length();
                    let anchor_dist = (pose.pos - ext_now.kite_anchor).length();
                    if ext_now.kite_retreating {
                        if dist >= sk.kite_stop {
                            if let Some(e) = store_ref.units.get_mut(dense_idx) {
                                e.kite_retreating = false;
                                e.kite_timer = 0.0;
                                e.kite_dir = Vec2::ZERO;
                                e.kite_anchor = pose.pos;
                            }
                        } else if anchor_dist >= sk.leash_radius {
                            // Leash reached: hold position while threat remains nearby.
                            if let Some(e) = store_ref.units.get_mut(dense_idx) {
                                e.kite_dir = Vec2::ZERO;
                                e.kite_timer = 0.8;
                            }
                        } else {
                            let away = pose.pos - tpos;
                            if away.length_squared() > 1e-8
                                && let Some(e) = store_ref.units.get_mut(dense_idx)
                            {
                                e.kite_dir = away.normalize();
                                e.kite_timer = 0.8;
                            }
                        }
                    } else if dist <= sk.kite_start && anchor_dist < sk.leash_radius {
                        let away = pose.pos - tpos;
                        if away.length_squared() > 1e-8
                            && let Some(e) = store_ref.units.get_mut(dense_idx)
                        {
                            e.kite_anchor = pose.pos;
                            e.kite_retreating = true;
                            e.kite_dir = away.normalize();
                            e.kite_timer = 0.8;
                        }
                    }
                } else if ext_now.kite_retreating
                    && let Some(e) = store_ref.units.get_mut(dense_idx)
                {
                    e.kite_retreating = false;
                    e.kite_timer = 0.0;
                    e.kite_dir = Vec2::ZERO;
                    e.kite_anchor = pose.pos;
                }
            }
            let weapon = kind.active_weapon(ext.weapon());
            let stats = kind.default_stats();
            // Windup hit frame.
            if atk.phase == AttackPhase::Windup {
                let tid = atk.windup_target;
                let target_info = info_ref.units.get(tid as usize).copied();
                let valid = atk.has_target
                    && atk.target_id == tid
                    && target_info.is_some_and(|t| t.alive && t.team != team.0);
                if !valid || ext.impact_seq != ext.windup_impact_seq {
                    atk.phase = AttackPhase::Idle;
                    atk.windup_timer = 0.0;
                    atk.windup_total = 0.0;
                    atk.windup_target = u32::MAX;
                    continue;
                }
                let target = target_info.unwrap();
                let to = target.pos - pose.pos;
                let dist = to.length();
                let desired_yaw = if dist > 1e-4 {
                    to.x.atan2(to.y)
                } else {
                    pose.yaw
                };
                pose.yaw = smooth_yaw(pose.yaw, desired_yaw, TURN_RATE * dt);
                atk.windup_timer -= dt;
                if atk.windup_timer > 0.0 {
                    continue;
                }
                let windup_total = atk.windup_total;
                atk.phase = AttackPhase::Recovery;
                atk.windup_timer = 0.0;
                atk.windup_total = 0.0;
                atk.windup_target = u32::MAX;
                let interval = if weapon.interval.is_finite() {
                    weapon.interval.max(0.0)
                } else {
                    0.0
                };
                atk.cooldown = (interval - windup_total).max(0.0);
                let in_range = dist <= weapon.range;
                let from = terrain.pos3(pose.pos);
                let to3 = terrain.pos3(target.pos);
                let los = attack_los_clear(&terrain.world, &stats, weapon, from, to3);
                if in_range && los {
                    resolve_melee(
                        dense_idx,
                        tid,
                        pose.pos,
                        kind,
                        &ext,
                        &self_info,
                        has_heavy,
                        has_shock,
                        weapon.damage,
                        &mut targets,
                        &index,
                        info_ref,
                        store_ref,
                        terrain.as_ref(),
                        tick,
                    );
                    atk.shots = atk.shots.wrapping_add(1);
                }
                let _ = aim;
                continue;
            }
            if !atk.has_target {
                continue;
            }
            let tid = atk.target_id;
            let Some(target) = info_ref.units.get(tid as usize).copied() else {
                continue;
            };
            if !target.alive || target.team == team.0 {
                continue;
            }
            let to = target.pos - pose.pos;
            let dist = to.length();
            if !dist.is_finite() {
                continue;
            }
            let from = terrain.pos3(pose.pos);
            let to3 = terrain.pos3(target.pos);
            // Spin ability triggers before normal range check (capability component gated).
            if let Some(spin) = has_spin
                .then(|| kind.def().special.and_then(|s| s.spin))
                .flatten()
                && ext.spin_cooldown <= 0.0
                && dist <= spin.radius
                && attack_line_clear(&terrain.world, false, from, to3)
            {
                let desired_yaw = if dist > 1e-4 {
                    to.x.atan2(to.y)
                } else {
                    pose.yaw
                };
                pose.yaw = smooth_yaw(pose.yaw, desired_yaw, TURN_RATE * dt);
                perform_spin(
                    dense_idx,
                    team.0,
                    pose.pos,
                    kind,
                    stats.attack_damage,
                    spin,
                    &mut targets,
                    &index,
                    info_ref,
                    store_ref,
                    terrain.as_ref(),
                    tick,
                );
                store_ref.stats.spin_casts += 1;
                if let Some(e) = store_ref.units.get_mut(dense_idx) {
                    e.spin_timer = spin.duration;
                    e.spin_cooldown = spin.cooldown;
                }
                atk.phase = AttackPhase::Idle;
                atk.windup_timer = 0.0;
                atk.windup_total = 0.0;
                atk.windup_target = u32::MAX;
                continue;
            }
            if dist > weapon.range {
                continue;
            }
            let desired_yaw = if dist > 1e-4 {
                to.x.atan2(to.y)
            } else {
                pose.yaw
            };
            pose.yaw = smooth_yaw(pose.yaw, desired_yaw, TURN_RATE * dt);
            aim.dir = if dist > 1e-4 { to / dist } else { aim.dir };
            aim.lock = (aim.lock + dt).min(1.0);
            if !attack_los_clear(&terrain.world, &stats, weapon, from, to3) {
                continue;
            }
            if atk.cooldown > 0.0 {
                continue;
            }
            let interval = if weapon.interval.is_finite() {
                weapon.interval.max(0.0)
            } else {
                0.0
            };
            if !weapon.is_ranged {
                let pressing = self_info.stagger < PRESS_STAGGER_LIMIT
                    && self_info.impact_cooldown <= 0.0
                    && !has_skirmisher
                    && has_shock
                    && self_info.charge >= PRESS_CHARGE_MIN;
                let target_radius = target.kind.map_or(0.3, |k| k.default_stats().radius);
                if pressing && dist > stats.radius + target_radius {
                    continue;
                }
                if weapon.windup > 0.0 {
                    atk.phase = AttackPhase::Windup;
                    atk.windup_timer = weapon.windup;
                    atk.windup_total = weapon.windup;
                    atk.windup_target = tid;
                    atk.target_id = tid;
                    if let Some(e) = store_ref.units.get_mut(dense_idx) {
                        e.windup_impact_seq = e.impact_seq;
                    }
                    continue;
                }
                atk.phase = AttackPhase::Recovery;
                atk.cooldown = interval;
                resolve_melee(
                    dense_idx,
                    tid,
                    pose.pos,
                    kind,
                    &ext,
                    &self_info,
                    has_heavy,
                    has_shock,
                    weapon.damage,
                    &mut targets,
                    &index,
                    info_ref,
                    store_ref,
                    terrain.as_ref(),
                    tick,
                );
                atk.shots = atk.shots.wrapping_add(1);
            } else {
                let origin = Vec3::new(
                    pose.pos.x,
                    terrain.height_at(pose.pos) + EYE_HEIGHT,
                    pose.pos.y,
                );
                let aim_pos = Vec3::new(
                    target.pos.x,
                    terrain.height_at(target.pos) + EYE_HEIGHT,
                    target.pos.y,
                );
                let gravity = 9.8 * stats.projectile_gravity;
                let velocity = if stats.high_arc {
                    let Some(v) = solve_high_arc_velocity(
                        origin,
                        aim_pos,
                        stats.projectile_speed_min,
                        stats.projectile_speed,
                        gravity,
                    ) else {
                        continue;
                    };
                    v
                } else {
                    solve_launch_velocity(origin, aim_pos, stats.projectile_speed, gravity)
                };
                let velocity = {
                    let rng = &mut store_ref.rngs[dense_idx];
                    if stats.high_arc {
                        apply_spread_with_speed(velocity, stats.spread, stats.speed_spread, rng)
                    } else {
                        let spread = stats.spread
                            + has_skirmisher
                                .then(|| kind.def().skirmisher)
                                .flatten()
                                .map_or(0.0, |sk| sk.move_spread * self_info.speed_ratio);
                        apply_spread(velocity, spread, rng)
                    }
                };
                let shot_pitch = launch_pitch(velocity);
                let kind_proj = projectile_kind_for(kind, &stats);
                store_ref.projectiles.push(NtProjectile {
                    kind: kind_proj,
                    owner: dense_idx as u32,
                    attacker: kind,
                    team: team.0,
                    pos: origin,
                    velocity,
                    launch_pitch: shot_pitch,
                    gravity_multiplier: stats.projectile_gravity,
                    damage: weapon.damage,
                    splash_radius: stats.splash_radius,
                    age: 0.0,
                    alive: true,
                });
                store_ref.push_event(SimEvent::Shot {
                    owner: UnitId(dense_idx as u32),
                    launch_pitch: shot_pitch,
                });
                atk.phase = AttackPhase::Recovery;
                atk.windup_timer = 0.0;
                atk.windup_total = 0.0;
                atk.windup_target = u32::MAX;
                atk.cooldown = interval;
                atk.shots = atk.shots.wrapping_add(1);
            }
        }
    }
    let _ = store_ref;
    timings.finish(T_COMBAT, started);
}

#[allow(clippy::too_many_arguments)]
fn resolve_melee(
    attacker_dense: usize,
    tid: u32,
    attacker_pos: Vec2,
    kind: UnitKind,
    ext: &NtProdUnitExt,
    attacker_info: &NtUnitInfo,
    has_heavy: bool,
    has_shock: bool,
    attack_damage: f32,
    targets: &mut Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    index: &NtEntityIndex,
    info: &mut NtProdInfo,
    store: &mut NtProdStore,
    terrain: &NtTerrain,
    tick: u64,
) {
    let Some(target_info) = info.units.get(tid as usize).copied() else {
        return;
    };
    let target_kind = target_info.kind.unwrap_or(UnitKind::Swordsman);
    let to_attacker = attacker_pos - target_info.pos;
    let forward = Vec2::new(target_info.yaw.sin(), target_info.yaw.cos());
    let len = to_attacker.length();
    let mut extra_morale = 0.0;
    if len > 1e-6 && forward.dot(to_attacker / len) < -0.35 {
        let initial = store
            .units
            .get(tid as usize)
            .and_then(|e| store.squads.get(e.squad as usize))
            .map_or(8, |sq| sq.initial_members);
        let scale = 8.0 / initial.max(8) as f32;
        extra_morale += FLANK_MORALE_DAMAGE * scale;
    }
    let mut charge_mult = 1.0;
    if has_shock {
        charge_mult = 1.0 + CAVALRY_CHARGE_DAMAGE_BONUS * attacker_info.charge.clamp(0.0, 1.0);
    }
    let heavy = has_heavy
        .then(|| kind.def().special.and_then(|s| s.heavy))
        .flatten()
        .filter(|_| ext.heavy_cooldown <= 0.0);
    let heavy_mult = heavy.map_or(1.0, |h| h.damage_mult);
    let raw_damage = attack_damage * charge_mult * heavy_mult;
    let _ = target_kind;
    let mut stagger = heavy.map_or(0.0, |h| h.stagger);
    let _ = (attacker_dense, ext);
    if let Some(h) = heavy {
        extra_morale += h.morale_shock;
        if let Some(e) = store.units.get_mut(attacker_dense) {
            e.heavy_cooldown = h.cooldown;
        }
        store.stats.heavy_hits += 1;
    }
    if has_shock {
        // charge is in motion component; handled loosely through info refresh
        stagger += 0.0;
    }
    let _ = terrain;
    apply_damage(
        tid,
        kind,
        raw_damage,
        false,
        tick,
        stagger,
        Vec2::ZERO,
        extra_morale,
        index,
        targets,
        info,
        store,
    );
}

#[allow(clippy::too_many_arguments)]
fn perform_spin(
    caster_dense: usize,
    caster_team: u8,
    caster_pos: Vec2,
    kind: UnitKind,
    base_attack: f32,
    spin: SpinAttackDef,
    targets: &mut Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    index: &NtEntityIndex,
    info: &mut NtProdInfo,
    store: &mut NtProdStore,
    terrain: &NtTerrain,
    tick: u64,
) {
    let _ = caster_dense;
    let center = caster_pos;
    let radius_sq = spin.radius * spin.radius;
    let mut victims = Vec::new();
    for u in &info.units {
        if !u.alive || u.team == caster_team {
            continue;
        }
        let d = u.pos - center;
        if d.length_squared() > radius_sq {
            continue;
        }
        let from = terrain.pos3(center);
        let to = terrain.pos3(u.pos);
        if !attack_line_clear(&terrain.world, false, from, to) {
            continue;
        }
        victims.push(u.id);
    }
    victims.sort_unstable();
    victims.dedup();
    let raw_base = base_attack * spin.damage_mult;
    for vid in victims {
        let Some(v) = info.units.get(vid as usize).copied() else {
            continue;
        };
        if !v.alive {
            continue;
        }
        let d = v.pos - center;
        let dist = d.length();
        let dir = if dist > 1e-6 { d / dist } else { Vec2::ZERO };
        let _ = kind;
        apply_damage(
            vid,
            kind,
            raw_base,
            false,
            tick,
            spin.stagger,
            dir * spin.knockback,
            spin.morale_shock,
            index,
            targets,
            info,
            store,
        );
    }
}

// ------------------------- Projectiles / Fire -------------------------

fn projectile_out_of_bounds(nav: &NavGrid, pos: Vec3) -> bool {
    if !pos.is_finite() || pos.y < -64.0 {
        return true;
    }
    let w = nav.width();
    let d = nav.depth();
    let cell = nav.cell_size();
    if w == 0 || d == 0 || !cell.is_finite() || cell <= 0.0 {
        return false;
    }
    let origin = nav.origin();
    let margin = 32.0;
    let max_x = origin.x + w as f32 * cell + margin;
    let max_z = origin.y + d as f32 * cell + margin;
    pos.x < origin.x - margin || pos.x > max_x || pos.z < origin.y - margin || pos.z > max_z
}

fn find_projectile_unit_hit(
    prev: Vec3,
    next: Vec3,
    team: u8,
    terrain: &NtTerrain,
    info: &NtProdInfo,
) -> Option<(u32, Vec3)> {
    let p0 = Vec2::new(prev.x, prev.z);
    let p1 = Vec2::new(next.x, next.z);
    if !p0.is_finite() || !p1.is_finite() || !prev.y.is_finite() || !next.y.is_finite() {
        return None;
    }
    let min = Vec2::new(
        p0.x.min(p1.x) - HIT_QUERY_MARGIN,
        p0.y.min(p1.y) - HIT_QUERY_MARGIN,
    );
    let max = Vec2::new(
        p0.x.max(p1.x) + HIT_QUERY_MARGIN,
        p0.y.max(p1.y) + HIT_QUERY_MARGIN,
    );
    let mut ids = Vec::new();
    info.spatial.query_aabb(min, max, &mut ids);
    let seg = p1 - p0;
    let seg_len2 = seg.length_squared();
    let mut best: Option<(u32, f32)> = None;
    for &uid in &ids {
        let Some(u) = info.units.get(uid as usize) else {
            continue;
        };
        if !u.alive || u.team == team {
            continue;
        }
        let center = u.pos;
        let r = u.kind.map_or(0.35, |k| k.default_stats().radius.max(0.0));
        let t = if seg_len2 > 1e-12 {
            let f = p0 - center;
            let b = 2.0 * f.dot(seg);
            let c = f.length_squared() - r * r;
            if c <= 0.0 {
                0.0
            } else {
                let disc = b * b - 4.0 * seg_len2 * c;
                if disc < 0.0 {
                    continue;
                }
                let sq = disc.sqrt();
                let t0 = (-b - sq) / (2.0 * seg_len2);
                let t1 = (-b + sq) / (2.0 * seg_len2);
                if (0.0..=1.0).contains(&t0) {
                    t0
                } else if (0.0..=1.0).contains(&t1) {
                    t1
                } else {
                    continue;
                }
            }
        } else if (p0 - center).length_squared() <= r * r {
            0.0
        } else {
            continue;
        };
        let y = prev.y + (next.y - prev.y) * t;
        let base = terrain.height_at(center);
        if !y.is_finite() || y < base - 0.05 || y > base + UNIT_HIT_HEIGHT {
            continue;
        }
        match best {
            Some((_, bt)) if bt <= t => {}
            _ => best = Some((uid, t)),
        }
    }
    best.map(|(uid, t)| (uid, prev.lerp(next, t)))
}

#[derive(Clone, Copy)]
struct ImpactSpec {
    pos: Vec3,
    kind: ProjectileKind,
    attacker: UnitKind,
    team: u8,
    damage: f32,
    splash_radius: f32,
    impact_speed: f32,
}

#[allow(clippy::too_many_arguments)]
fn handle_impact(
    impact: ImpactSpec,
    hit_unit: Option<u32>,
    terrain: &NtTerrain,
    targets: &mut Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    index: &NtEntityIndex,
    info: &mut NtProdInfo,
    store: &mut NtProdStore,
    cfg: &SimConfig,
    tick: u64,
) {
    store.push_event(SimEvent::Impact {
        pos: impact.pos,
        kind: impact.kind,
    });
    if impact.kind == ProjectileKind::FirePot {
        handle_fire_pot_impact(
            impact, hit_unit, terrain, targets, index, info, store, cfg, tick,
        );
        return;
    }
    if impact.splash_radius.is_finite() && impact.splash_radius > 0.0 {
        store.push_event(SimEvent::Explosion {
            pos: impact.pos,
            radius: impact.splash_radius,
        });
        apply_splash_damage(impact, terrain, targets, index, info, store, tick);
    } else if let Some(uid) = hit_unit {
        let raw_damage = if impact.kind == ProjectileKind::LongArrow {
            impact.damage * long_arrow_speed_factor(impact.attacker, impact.impact_speed)
        } else {
            impact.damage
        };
        apply_damage(
            uid,
            impact.attacker,
            raw_damage,
            true,
            tick,
            0.0,
            Vec2::ZERO,
            0.0,
            index,
            targets,
            info,
            store,
        );
    }
}

fn apply_splash_damage(
    impact: ImpactSpec,
    terrain: &NtTerrain,
    targets: &mut Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    index: &NtEntityIndex,
    info: &mut NtProdInfo,
    store: &mut NtProdStore,
    tick: u64,
) {
    if !impact.pos.is_finite() || !impact.damage.is_finite() || impact.splash_radius < 0.0 {
        return;
    }
    let center = Vec2::new(impact.pos.x, impact.pos.z);
    let radius = impact.splash_radius;
    let shock_radius = (radius * 1.8).max(radius);
    let mut ids = Vec::new();
    info.spatial.query_radius(center, shock_radius, &mut ids);
    let radius2 = radius * radius;
    let shock2 = shock_radius * shock_radius;
    let mut shocked_squads = Vec::new();
    for &uid in &ids {
        let Some(u) = info.units.get(uid as usize).copied() else {
            continue;
        };
        if !u.alive || u.team == impact.team {
            continue;
        }
        let dx = u.pos.x - center.x;
        let dz = u.pos.y - center.y;
        let d2 = dx * dx + dz * dz;
        if d2 > shock2 + 1e-4 {
            continue;
        }
        if vertical_gap(terrain, u.pos, impact.pos) > SPLASH_VERTICAL_TOLERANCE {
            continue;
        }
        if d2 <= radius2 + 1e-4 {
            apply_damage(
                uid,
                impact.attacker,
                impact.damage,
                true,
                tick,
                0.0,
                Vec2::ZERO,
                0.0,
                index,
                targets,
                info,
                store,
            );
        }
        if d2 <= shock2
            && let Some(ext) = store.units.get(uid as usize)
            && !shocked_squads.contains(&ext.squad)
        {
            shocked_squads.push(ext.squad);
        }
    }
    for sid in shocked_squads {
        store.add_squad_morale(sid, ARTILLERY_MORALE_SHOCK, tick);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_fire_pot_impact(
    impact: ImpactSpec,
    hit_unit: Option<u32>,
    terrain: &NtTerrain,
    targets: &mut Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    index: &NtEntityIndex,
    info: &mut NtProdInfo,
    store: &mut NtProdStore,
    cfg: &SimConfig,
    tick: u64,
) {
    let pos = hit_unit
        .and_then(|uid| info.units.get(uid as usize).map(|u| terrain.pos3(u.pos)))
        .unwrap_or(impact.pos);
    if !pos.is_finite() {
        return;
    }
    let center = Vec2::new(pos.x, pos.z);
    let mut ids = Vec::new();
    info.spatial
        .query_radius(center, FIRE_IMPACT_RADIUS, &mut ids);
    let mut victims = Vec::new();
    for &uid in &ids {
        let Some(u) = info.units.get(uid as usize).copied() else {
            continue;
        };
        if !u.alive {
            continue;
        }
        if !store.fire_friendly_fire && u.team == impact.team {
            continue;
        }
        if (u.pos - center).length_squared() > FIRE_IMPACT_RADIUS * FIRE_IMPACT_RADIUS + 1e-4 {
            continue;
        }
        if vertical_gap(terrain, u.pos, pos) > FIRE_VERTICAL_TOLERANCE {
            continue;
        }
        victims.push(uid);
    }
    let base_damage = if impact.damage.is_finite() && impact.damage >= 0.0 {
        impact.damage
    } else {
        FIRE_IMPACT_DAMAGE
    };
    for uid in victims {
        apply_damage(
            uid,
            impact.attacker,
            base_damage,
            true,
            tick,
            0.0,
            Vec2::ZERO,
            0.0,
            index,
            targets,
            info,
            store,
        );
    }
    let cap = if store.max_fire_patches == 0 {
        FIRE_PATCH_CAP_DEFAULT
    } else {
        store.max_fire_patches
    };
    if store.fires.len() >= cap {
        return;
    }
    let seed = store.fire_seq;
    store.fire_seq = store.fire_seq.wrapping_add(1);
    let hz = cfg.tick_hz.max(1);
    store.fires.push(NtFirePatch {
        pos,
        radius: FIRE_PATCH_RADIUS,
        remaining_ticks: seconds_to_ticks(FIRE_PATCH_SECONDS, hz),
        refresh_countdown: 0,
        owner_team: impact.team,
        attacker: impact.attacker,
        seed,
    });
    store.push_event(SimEvent::FireIgnited {
        pos,
        radius: FIRE_PATCH_RADIUS,
    });
}

#[allow(clippy::too_many_arguments)]
pub fn full_projectiles(
    mut projectiles: ResMut<NtProdStore>,
    mut info: ResMut<NtProdInfo>,
    index: Res<NtEntityIndex>,
    terrain: Res<NtTerrain>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    mut targets: Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    if !projectiles.projectiles.is_empty() {
        // Unit spatial index is only needed when projectiles actually query hits/
        // splash this tick; rebuilding it every tick costs O(N) even with no shots.
        let mut entries = Vec::with_capacity(info.units.len());
        for u in &info.units {
            if u.alive {
                entries.push((u.id, u.pos));
            }
        }
        info.spatial.rebuild_unique(entries);
        let dt = 1.0 / cfg.tick_hz.max(1) as f32;
        let tick = clock.tick;
        let store = &mut *projectiles;
        let info_ref = &mut *info;
        let mut active = std::mem::take(&mut store.projectiles);
        let gravity = store.gravity;
        let max_time = store.max_projectile_time;
        for proj in active.iter_mut() {
            if !proj.alive {
                continue;
            }
            proj.age += dt;
            if proj.age > max_time {
                proj.alive = false;
                continue;
            }
            let raw_g = gravity * proj.gravity_multiplier;
            let g = if raw_g.is_finite() { raw_g } else { 0.0 };
            let speed = proj.velocity.length();
            if !speed.is_finite() {
                proj.alive = false;
                continue;
            }
            let total_step = speed * dt;
            let sub_count = if total_step.is_finite() && total_step > 0.0 {
                ((total_step / MAX_SUBSTEP_DIST).ceil() as i64).clamp(1, MAX_SUBSTEPS as i64)
                    as usize
            } else {
                1
            };
            let sub_dt = dt / sub_count as f32;
            let mut resolved = false;
            for _ in 0..sub_count {
                let prev = proj.pos;
                let mut vel = proj.velocity;
                vel.y -= g * sub_dt;
                let next = prev + vel * sub_dt;
                proj.velocity = vel;
                if !prev.is_finite() || !next.is_finite() {
                    proj.alive = false;
                    resolved = true;
                    break;
                }
                let impact_speed = vel.length();
                let delta = next - prev;
                let len = delta.length();
                if len > 1e-6 {
                    let dir = delta / len;
                    if let Some(hit) = TerrainQuery::raycast(&terrain.world, prev, dir, len)
                        && hit.distance >= -1e-4
                        && hit.distance <= len + 1e-4
                        && hit.point.is_finite()
                    {
                        let impact = ImpactSpec {
                            pos: hit.point,
                            kind: proj.kind,
                            attacker: proj.attacker,
                            team: proj.team,
                            damage: proj.damage,
                            splash_radius: proj.splash_radius,
                            impact_speed,
                        };
                        handle_impact(
                            impact,
                            None,
                            &terrain,
                            &mut targets,
                            &index,
                            info_ref,
                            store,
                            &cfg,
                            tick,
                        );
                        proj.alive = false;
                        resolved = true;
                        break;
                    }
                }
                if let Some((hit_uid, hit_pos)) =
                    find_projectile_unit_hit(prev, next, proj.team, &terrain, info_ref)
                {
                    let impact = ImpactSpec {
                        pos: hit_pos,
                        kind: proj.kind,
                        attacker: proj.attacker,
                        team: proj.team,
                        damage: proj.damage,
                        splash_radius: proj.splash_radius,
                        impact_speed,
                    };
                    handle_impact(
                        impact,
                        Some(hit_uid),
                        &terrain,
                        &mut targets,
                        &index,
                        info_ref,
                        store,
                        &cfg,
                        tick,
                    );
                    proj.alive = false;
                    resolved = true;
                    break;
                }
                proj.pos = next;
            }
            if !resolved && proj.alive && projectile_out_of_bounds(&nav.grid, proj.pos) {
                proj.alive = false;
            }
        }
        active.retain(|p| p.alive);
        store.projectiles = active;
    }
    timings.finish(T_INTEGRATE, started);
}

fn ignite_unit_store(store: &mut NtProdStore, uid: u32, linger_ticks: u32, attacker: UnitKind) {
    let Some(ext) = store.units.get_mut(uid as usize) else {
        return;
    };
    let was = ext.burn_remaining_ticks > 0;
    ext.burn_remaining_ticks = linger_ticks;
    if !was {
        ext.burn_tick_timer = 0;
        ext.burn_attacker = attacker.index() as u16;
        match store.burn_units.binary_search(&uid) {
            Ok(_) => {}
            Err(pos) => store.burn_units.insert(pos, uid),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn full_fire(
    mut store_res: ResMut<NtProdStore>,
    mut info: ResMut<NtProdInfo>,
    terrain: Res<NtTerrain>,
    index: Res<NtEntityIndex>,
    cfg: Res<SimConfig>,
    mut targets: Query<(&mut NtHealth, &mut NtMorale, &mut NtMotion)>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let store = &mut *store_res;
    if store.fires.is_empty() && store.burn_units.is_empty() {
        timings.finish(T_COMBAT, started);
        return;
    }
    let tick = clock.tick;
    let hz = cfg.tick_hz.max(1);
    let refresh_interval = seconds_to_ticks(FIRE_PATCH_REFRESH_SECONDS, hz);
    let linger_ticks = seconds_to_ticks(FIRE_BURN_LINGER_SECONDS, hz);
    let burn_interval = seconds_to_ticks(FIRE_BURN_TICK_SECONDS, hz);
    let need_query = store
        .fires
        .iter()
        .any(|p| p.remaining_ticks > 0 && p.refresh_countdown == 0);
    if need_query {
        let mut entries = Vec::new();
        for u in &info.units {
            if u.alive {
                entries.push((u.id, u.pos));
            }
        }
        info.spatial.rebuild_unique(entries);
    }
    let patch_count = store.fires.len();
    for pi in 0..patch_count {
        let (pos, radius, owner_team, attacker, do_refresh) = {
            let p = &store.fires[pi];
            if p.remaining_ticks == 0 {
                continue;
            }
            (
                p.pos,
                p.radius,
                p.owner_team,
                p.attacker,
                p.refresh_countdown == 0,
            )
        };
        if do_refresh {
            let mut ids = Vec::new();
            info.spatial
                .query_radius(Vec2::new(pos.x, pos.z), radius, &mut ids);
            let radius2 = radius * radius;
            let mut ignite = Vec::new();
            for &uid in &ids {
                let Some(u) = info.units.get(uid as usize).copied() else {
                    continue;
                };
                if !u.alive {
                    continue;
                }
                if !store.fire_friendly_fire && u.team == owner_team {
                    continue;
                }
                let dx = u.pos.x - pos.x;
                let dz = u.pos.y - pos.z;
                if dx * dx + dz * dz > radius2 + 1e-4 {
                    continue;
                }
                if vertical_gap(&terrain, u.pos, pos) > FIRE_VERTICAL_TOLERANCE {
                    continue;
                }
                ignite.push(uid);
            }
            for uid in ignite {
                ignite_unit_store(store, uid, linger_ticks, attacker);
            }
            store.fires[pi].refresh_countdown = refresh_interval;
        }
        let p = &mut store.fires[pi];
        p.refresh_countdown = p.refresh_countdown.saturating_sub(1);
        p.remaining_ticks = p.remaining_ticks.saturating_sub(1);
    }
    store.fires.retain(|p| p.remaining_ticks > 0);

    let mut i = 0usize;
    let info_ref = &mut *info;
    while i < store.burn_units.len() {
        let uid = store.burn_units[i];
        let Some(unit_info) = info_ref.units.get(uid as usize).copied() else {
            store.burn_units.remove(i);
            continue;
        };
        let Some(ext) = store.units.get(uid as usize).copied() else {
            store.burn_units.remove(i);
            continue;
        };
        if !unit_info.alive || ext.burn_remaining_ticks == 0 {
            if let Some(e) = store.units.get_mut(uid as usize) {
                e.burn_remaining_ticks = 0;
                e.burn_tick_timer = 0;
            }
            store.burn_units.remove(i);
            continue;
        }
        let should_damage = ext.burn_tick_timer == 0;
        if should_damage {
            let attacker = UnitKind::from_index(ext.burn_attacker as usize)
                .unwrap_or(UnitKind::FirePotThrower);
            apply_damage(
                uid,
                attacker,
                FIRE_BURN_DAMAGE,
                true,
                tick,
                0.0,
                Vec2::ZERO,
                0.0,
                &index,
                &mut targets,
                info_ref,
                store,
            );
            if info_ref.units.get(uid as usize).is_some_and(|u| u.alive) {
                let mult = if info_ref.units[uid as usize].mounted {
                    MOUNTED_FIRE_MORALE_MULT
                } else {
                    1.0
                };
                let sid = store.units[uid as usize].squad;
                store.add_squad_morale(sid, 0.008 * mult, tick);
            }
        }
        let alive_after = info_ref.units.get(uid as usize).is_some_and(|u| u.alive);
        let still = if !alive_after {
            false
        } else if let Some(e) = store.units.get_mut(uid as usize) {
            if should_damage {
                e.burn_tick_timer = burn_interval;
            }
            e.burn_tick_timer = e.burn_tick_timer.saturating_sub(1);
            e.burn_remaining_ticks = e.burn_remaining_ticks.saturating_sub(1);
            e.burn_remaining_ticks > 0
        } else {
            false
        };
        if still {
            i += 1;
        } else {
            if let Some(e) = store.units.get_mut(uid as usize) {
                e.burn_remaining_ticks = 0;
                e.burn_tick_timer = 0;
            }
            store.burn_units.remove(i);
        }
    }
    timings.finish(T_COMBAT, started);
}

// ------------------------- Snapshot/hash helpers -------------------------

#[inline]
fn hash_u32(h: &mut u64, v: u32) {
    *h ^= u64::from(v);
    *h = h.wrapping_mul(0x0000_0100_0000_01B3);
}

#[inline]
fn hash_f32(h: &mut u64, v: f32) {
    hash_u32(h, v.to_bits());
}

#[inline]
fn hash_unit_ext(e: &NtProdUnitExt, h: &mut u64) {
    hash_u32(h, e.squad);
    hash_u32(h, u32::from(e.weapon_mode));
    hash_f32(h, e.weapon_swap_timer);
    hash_f32(h, e.weapon_swap_total);
    hash_f32(h, e.spin_timer);
    hash_f32(h, e.spin_cooldown);
    hash_f32(h, e.heavy_cooldown);
    hash_u32(h, e.burn_remaining_ticks);
    hash_u32(h, e.burn_tick_timer);
    hash_u32(h, u32::from(e.burn_attacker));
    hash_u32(h, e.impact_seq);
    hash_u32(h, e.windup_impact_seq);
    hash_f32(h, e.kite_dir.x);
    hash_f32(h, e.kite_dir.y);
    hash_f32(h, e.kite_timer);
    hash_f32(h, e.slot_offset.x);
    hash_f32(h, e.slot_offset.y);
    hash_f32(h, e.kite_anchor.x);
    hash_f32(h, e.kite_anchor.y);
    hash_u32(h, u32::from(e.kite_retreating));
    hash_u32(h, u32::from(e.stance));
}

fn hash_unit_chunk(units: &[NtProdUnitExt], start: usize, end: usize) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for e in &units[start..end] {
        hash_unit_ext(e, &mut h);
    }
    h
}

/// Deterministic fixed-shard store digest. Four logical chunks are reduced in fixed order;
/// physical workers only schedule chunks, so worker counts produce identical hashes.
pub fn hash_store_digest(
    store: &NtProdStore,
    info: &NtProdInfo,
    options: &NativeOptions,
    dedicated: Option<&crate::native::NativeDedicatedPool>,
) -> u64 {
    let n = store.units.len();
    let shards = if n >= 8192 { 4usize.min(n) } else { 1 };
    let mut parts = vec![0u64; shards];
    let chunk_len = n.div_ceil(shards).max(1);
    if shards > 1 && options.intra_parallel && options.workers > 1 {
        let units_ref = &store.units;
        let parts_slice = &mut parts;
        crate::native::run_pool_scope(options, dedicated, |scope| {
            for (shard, slot) in parts_slice.iter_mut().enumerate() {
                let start = (shard * chunk_len).min(n);
                let end = ((shard + 1) * chunk_len).min(n);
                scope.spawn(async move {
                    *slot = hash_unit_chunk(units_ref, start, end);
                });
            }
        });
    } else {
        for (shard, slot) in parts.iter_mut().enumerate() {
            let start = (shard * chunk_len).min(n);
            let end = ((shard + 1) * chunk_len).min(n);
            *slot = hash_unit_chunk(&store.units, start, end);
        }
    }
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    hash_u32(&mut h, n as u32);
    for p in parts {
        hash_u32(&mut h, (p & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (p >> 32) as u32);
    }
    hash_u32(&mut h, store.squads.len() as u32);
    for sq in &store.squads {
        hash_u32(&mut h, u32::from(sq.team));
        hash_u32(&mut h, sq.initial_members);
        hash_u32(&mut h, sq.alive);
        hash_f32(&mut h, sq.morale);
        hash_u32(&mut h, (sq.last_damage_tick & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (sq.last_damage_tick >> 32) as u32);
        hash_u32(&mut h, u32::from(sq.routing));
        hash_f32(&mut h, sq.rout_target.x);
        hash_f32(&mut h, sq.rout_target.y);
        hash_u32(&mut h, sq.calm_ticks);
        hash_u32(&mut h, sq.target_id);
        hash_u32(&mut h, (sq.next_target_refresh & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (sq.next_target_refresh >> 32) as u32);
        hash_f32(&mut h, sq.order_offset.x);
        hash_f32(&mut h, sq.order_offset.y);
        hash_f32(&mut h, sq.formation_radius);
        hash_u32(&mut h, u32::from(sq.manual_control));
    }
    hash_u32(&mut h, store.projectiles.len() as u32);
    for p in &store.projectiles {
        hash_u32(&mut h, u32::from(p.kind.tag()));
        hash_u32(&mut h, p.owner);
        hash_u32(&mut h, p.attacker.tag() as u32);
        hash_u32(&mut h, u32::from(p.team));
        hash_f32(&mut h, p.pos.x);
        hash_f32(&mut h, p.pos.y);
        hash_f32(&mut h, p.pos.z);
        hash_f32(&mut h, p.velocity.x);
        hash_f32(&mut h, p.velocity.y);
        hash_f32(&mut h, p.velocity.z);
        hash_f32(&mut h, p.launch_pitch);
        hash_f32(&mut h, p.damage);
        hash_f32(&mut h, p.splash_radius);
        hash_f32(&mut h, p.age);
        hash_u32(&mut h, u32::from(p.alive));
    }
    hash_u32(&mut h, store.fires.len() as u32);
    for f in &store.fires {
        hash_f32(&mut h, f.pos.x);
        hash_f32(&mut h, f.pos.y);
        hash_f32(&mut h, f.pos.z);
        hash_f32(&mut h, f.radius);
        hash_u32(&mut h, f.remaining_ticks);
        hash_u32(&mut h, f.refresh_countdown);
        hash_u32(&mut h, u32::from(f.owner_team));
        hash_u32(&mut h, f.attacker.tag() as u32);
        hash_u32(&mut h, f.seed);
    }
    hash_u32(&mut h, store.fire_seq);
    hash_u32(&mut h, store.burn_units.len() as u32);
    hash_u32(&mut h, store.events.len() as u32);
    hash_u32(&mut h, store.battle_groups.len() as u32);
    for g in &store.battle_groups {
        let role_tag = match g.role {
            GroupRole::Assault => 0u32,
            GroupRole::Flank => 1,
            GroupRole::RangedSupport => 2,
            GroupRole::Reserve => 3,
            GroupRole::Defend => 4,
        };
        hash_u32(&mut h, u32::from(g.team));
        hash_u32(&mut h, role_tag);
        hash_u32(&mut h, g.squads.len() as u32);
        for &sid in &g.squads {
            hash_u32(&mut h, sid);
        }
        hash_f32(&mut h, g.objective.x);
        hash_f32(&mut h, g.objective.y);
        hash_f32(&mut h, g.home.x);
        hash_f32(&mut h, g.home.y);
        for off in &g.squad_offsets {
            hash_f32(&mut h, off.x);
            hash_f32(&mut h, off.y);
        }
        hash_u32(&mut h, (g.next_decision_tick & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (g.next_decision_tick >> 32) as u32);
        hash_u32(&mut h, u32::from(g.committed));
        hash_u32(&mut h, (g.hold_until & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (g.hold_until >> 32) as u32);
        if let Some(action) = g.last_action {
            hash_u32(&mut h, action.tag());
            let target = action.target();
            hash_f32(&mut h, target.x);
            hash_f32(&mut h, target.y);
        } else {
            hash_u32(&mut h, 2);
        }
    }
    hash_u32(&mut h, store.campaigns.len() as u32);
    for c in &store.campaigns {
        hash_u32(&mut h, u32::from(c.team));
        hash_f32(&mut h, c.advance_to.x);
        hash_f32(&mut h, c.advance_to.y);
        hash_f32(&mut h, c.start_centroid.x);
        hash_f32(&mut h, c.start_centroid.y);
        hash_f32(&mut h, c.axis_dir.x);
        hash_f32(&mut h, c.axis_dir.y);
        hash_f32(&mut h, c.axis_perp.x);
        hash_f32(&mut h, c.axis_perp.y);
        hash_f32(&mut h, c.assault_objective.x);
        hash_f32(&mut h, c.assault_objective.y);
        hash_f32(&mut h, c.support_objective.x);
        hash_f32(&mut h, c.support_objective.y);
        hash_f32(&mut h, c.flank_objective.x);
        hash_f32(&mut h, c.flank_objective.y);
        hash_f32(&mut h, c.flank_side);
        hash_u32(&mut h, (c.next_decision_tick & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (c.next_decision_tick >> 32) as u32);
    }
    hash_u32(&mut h, (store.terrain_version & 0xFFFF_FFFF) as u32);
    hash_u32(&mut h, (store.terrain_version >> 32) as u32);
    hash_u32(&mut h, store.ai_stats.decisions);
    hash_u32(&mut h, store.ai_stats.orders_issued);
    // Wall-clock telemetry (last_us/max_us) is intentionally excluded from the
    // deterministic state digest; only logical AI state/counters affect hash.
    let s = &store.stats;
    for v in [
        s.shots,
        s.impacts,
        s.explosions,
        s.fire_ignited,
        s.deaths,
        s.damage_events,
        s.routing_events,
        s.spin_casts,
        s.heavy_hits,
        s.weapon_swaps,
    ] {
        hash_u32(&mut h, (v & 0xFFFF_FFFF) as u32);
        hash_u32(&mut h, (v >> 32) as u32);
    }
    let _ = info;
    h
}

/// Apply a player/API command to the production native ECS backend.
///
/// Semantics mirror production `issue_order` at squad granularity: whole selected
/// squads get a shared target with group offsets recomputed from alive squad centroids;
/// partially selected squads get per-unit targets adjusted by existing formation offsets;
/// `AttackTarget` also pins the touched squads' shared target id (subject to vision-cache
/// validation on later ticks).
pub fn apply_native_order(
    app: &mut App,
    team: u8,
    whole_team: bool,
    unit_ids: &[u32],
    order: NativeOrder,
) {
    let world = app.world_mut();
    let selected: Vec<usize> = {
        let info = world.resource::<NtProdInfo>();
        let wanted: HashSet<u32> = if whole_team {
            HashSet::new()
        } else {
            unit_ids.iter().copied().collect()
        };
        info.units
            .iter()
            .enumerate()
            .filter_map(|(idx, u)| {
                if !u.alive || u.team != team {
                    return None;
                }
                if whole_team || wanted.contains(&u.id) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    };
    if selected.is_empty() {
        return;
    }
    // Group whole-squad selections and compute alive-member centroids.
    let touched_squads: Vec<u32> = {
        let store = world.resource::<NtProdStore>();
        let mut sids: Vec<u32> = selected
            .iter()
            .filter_map(|&d| store.units.get(d).map(|e| e.squad))
            .collect();
        sids.sort_unstable();
        sids.dedup();
        sids
    };
    if touched_squads.is_empty() {
        return;
    }
    let (whole_squads, centers) = {
        let info = world.resource::<NtProdInfo>();
        let store = world.resource::<NtProdStore>();
        let mut selected_counts: HashMap<u32, u32> = HashMap::new();
        for &d in &selected {
            if let Some(ext) = store.units.get(d) {
                *selected_counts.entry(ext.squad).or_default() += 1;
            }
        }
        let mut whole: Vec<u32> = Vec::new();
        let mut centers: Vec<(u32, Vec2)> = Vec::new();
        for &sid in &touched_squads {
            let Some(sq) = store.squads.get(sid as usize) else {
                continue;
            };
            let mut alive = 0u32;
            let mut sum = Vec2::ZERO;
            for &mid in &sq.members {
                if let Some(u) = info.units.get(mid as usize)
                    && u.alive
                {
                    alive += 1;
                    sum += u.pos;
                }
            }
            if alive > 0 && selected_counts.get(&sid).copied().unwrap_or(0) == alive {
                whole.push(sid);
                centers.push((sid, sum / alive as f32));
            }
        }
        (whole, centers)
    };
    if let NativeOrder::SetFormation(formation) = order {
        let mut formation_updates: Vec<(usize, Vec2)> = Vec::new();
        let mut squad_radii: Vec<(u32, f32)> = Vec::new();
        {
            let info = world.resource::<NtProdInfo>();
            let store = world.resource::<NtProdStore>();
            for &sid in &whole_squads {
                let Some(sq) = store.squads.get(sid as usize) else {
                    continue;
                };
                let alive: Vec<usize> = sq
                    .members
                    .iter()
                    .filter_map(|&mid| {
                        let idx = mid as usize;
                        info.units.get(idx).is_some_and(|u| u.alive).then_some(idx)
                    })
                    .collect();
                if alive.is_empty() {
                    continue;
                }
                let mut max_radius = 0.0f32;
                for &mid in &alive {
                    if let Some(kind) = info.units[mid].kind {
                        max_radius = max_radius.max(kind.default_stats().radius);
                    }
                }
                let spacing = max_radius * 2.0 + 0.4;
                let offsets =
                    crate::native::native_formation_offsets(formation, alive.len(), spacing);
                let radius = offsets.iter().map(|o| o.length()).fold(0.0f32, f32::max);
                for (mid, off) in alive.into_iter().zip(offsets) {
                    formation_updates.push((mid, off));
                }
                squad_radii.push((sid, radius));
            }
        }
        if formation_updates.is_empty() {
            return;
        }
        let mut store = world.resource_mut::<NtProdStore>();
        for (mid, off) in formation_updates {
            if let Some(ext) = store.units.get_mut(mid) {
                ext.slot_offset = off;
                ext.kite_retreating = false;
                ext.kite_timer = 0.0;
                ext.kite_dir = Vec2::ZERO;
            }
        }
        for (sid, radius) in squad_radii {
            if let Some(sq) = store.squads.get_mut(sid as usize) {
                sq.formation_radius = radius;
                sq.manual_control = true;
            }
        }
        return;
    }
    if let NativeOrder::SetStance(stance) = order {
        let tag = stance.tag();
        {
            let mut store = world.resource_mut::<NtProdStore>();
            for &d in &selected {
                if let Some(ext) = store.units.get_mut(d) {
                    ext.stance = tag;
                    ext.kite_retreating = false;
                    ext.kite_timer = 0.0;
                    ext.kite_dir = Vec2::ZERO;
                }
            }
            for &sid in &touched_squads {
                if let Some(sq) = store.squads.get_mut(sid as usize) {
                    sq.target_id = u32::MAX;
                    sq.next_target_refresh = 0;
                    sq.manual_control = true;
                }
            }
        }
        return;
    }
    let (raw_target, active, kite_allowed, attack_target_id) = match order {
        NativeOrder::Move { target } => (Some(target), true, false, u32::MAX),
        NativeOrder::AttackMove { target } => (Some(target), true, true, u32::MAX),
        NativeOrder::Charge { target } => (Some(target), true, false, u32::MAX),
        NativeOrder::Retreat { target } => (Some(target), true, false, u32::MAX),
        NativeOrder::AttackTarget { target } => {
            let info = world.resource::<NtProdInfo>();
            let Some(t) = info
                .units
                .get(target as usize)
                .filter(|t| t.alive && t.team != team)
            else {
                return;
            };
            (Some(t.pos), true, true, target)
        }
        NativeOrder::Hold | NativeOrder::Stop => (None, false, false, u32::MAX),
        NativeOrder::SetFormation(_) | NativeOrder::SetStance(_) => return,
    };
    let desired_target = raw_target.map(|t| {
        let nav = world.resource::<SimNav>();
        clamp_to_map(&nav.grid, t, 2.0)
    });

    let mut group_offsets: HashMap<u32, Vec2> = HashMap::new();
    if active && !centers.is_empty() {
        let mut sum = Vec2::ZERO;
        for (_, c) in &centers {
            sum += *c;
        }
        let group_center = sum / centers.len() as f32;
        let single = centers.len() == 1;
        for (sid, c) in &centers {
            group_offsets.insert(
                *sid,
                if single {
                    Vec2::ZERO
                } else {
                    *c - group_center
                },
            );
        }
    }

    // Precompute per-unit final targets before mutating store/ECS.
    let updates: Vec<(usize, Entity, Vec2)> = {
        let info = world.resource::<NtProdInfo>();
        let index = world.resource::<NtEntityIndex>();
        let store = world.resource::<NtProdStore>();
        let mut updates = Vec::with_capacity(selected.len());
        for &d in &selected {
            let Some(&entity) = index.entities.get(d) else {
                continue;
            };
            let Some(unit) = info.units.get(d) else {
                continue;
            };
            let ext = store.units.get(d).copied().unwrap_or_default();
            let sid = ext.squad;
            let target = if !active {
                unit.pos
            } else if whole_squads.binary_search(&sid).is_ok() {
                desired_target.unwrap_or(unit.pos)
            } else {
                let offset = store
                    .squads
                    .get(sid as usize)
                    .map_or(Vec2::ZERO, |sq| sq.order_offset)
                    + ext.slot_offset;
                desired_target.unwrap_or(unit.pos) - offset
            };
            updates.push((d, entity, target));
        }
        updates
    };

    // Ensure steering flow is available for the new shared target cell.
    if active && let Some(target) = desired_target {
        let cell = {
            let nav = world.resource::<SimNav>();
            nav.grid.world_to_cell(target)
        };
        if let Some(cell) = cell {
            let need = {
                let flow = world.resource::<NtFlowCache>();
                !flow.fields.contains_key(&cell) && flow.fields.len() < 256
            };
            if need {
                let grid = world.resource::<SimNav>().grid.clone();
                let field = FlowField::compute(&grid, cell);
                world
                    .resource_mut::<NtFlowCache>()
                    .fields
                    .insert(cell, field);
            }
        }
    }

    let tick = world.resource::<SimClock>().tick;
    {
        let mut store = world.resource_mut::<NtProdStore>();
        for &sid in &touched_squads {
            if let Some(sq) = store.squads.get_mut(sid as usize) {
                sq.manual_control = true;
                if active {
                    if let Some(off) = group_offsets.get(&sid) {
                        sq.order_offset = *off;
                    }
                } else {
                    sq.order_offset = Vec2::ZERO;
                }
                if active && attack_target_id != u32::MAX {
                    sq.target_id = attack_target_id;
                    sq.next_target_refresh = tick.saturating_add(10_000);
                } else {
                    sq.target_id = u32::MAX;
                    sq.next_target_refresh = 0;
                }
                if sq.routing {
                    sq.routing = false;
                    sq.calm_ticks = 0;
                    if sq.morale < MORALE_RALLY_VALUE {
                        sq.morale = MORALE_RALLY_VALUE;
                    }
                }
            }
        }
        for &(d, _, _) in &updates {
            if let Some(ext) = store.units.get_mut(d) {
                ext.kite_retreating = false;
                ext.kite_timer = 0.0;
                ext.kite_dir = Vec2::ZERO;
            }
        }
    }
    for (_, entity, target) in updates {
        if let Some(mut order_comp) = world.get_mut::<NtOrder>(entity) {
            *order_comp = NtOrder {
                target,
                active,
                kite_allowed,
            };
        }
    }
}

// ------------------------- Schedule registration -------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::RayHit;

    struct LowWallTerrain {
        z: f32,
        height: f32,
    }

    impl TerrainQuery for LowWallTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }
        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }
        fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
            if !origin.is_finite() || !dir.is_finite() || max_distance <= 0.0 {
                return None;
            }
            let len = dir.length();
            if len <= 1e-6 {
                return None;
            }
            let d = dir / len;
            if d.z.abs() <= 1e-6 {
                return None;
            }
            let t = (self.z - origin.z) / d.z;
            if !(0.0..=max_distance).contains(&t) {
                return None;
            }
            let p = origin + d * t;
            if p.y >= 0.0 && p.y <= self.height {
                Some(RayHit {
                    distance: t,
                    point: p,
                    normal: Vec3::new(0.0, 0.0, -1.0),
                    block: 1,
                })
            } else {
                None
            }
        }
    }

    #[test]
    fn auto_acquire_radius_respects_stance() {
        let stats = UnitKind::Archer.default_stats();
        assert_eq!(
            auto_acquire_radius(stats, STANCE_AGGRESSIVE, stats.vision_range),
            stats.vision_range
        );
        assert_eq!(
            auto_acquire_radius(stats, STANCE_DEFENSIVE, stats.vision_range),
            stats.attack_range.max(4.0).min(stats.vision_range)
        );
        assert_eq!(
            auto_acquire_radius(stats, STANCE_HOLDFIRE, stats.vision_range),
            0.0
        );
    }

    #[test]
    fn ai_timing_telemetry_is_excluded_from_state_hash() {
        let options = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: crate::native::NativeArch::Direct,
            intra_parallel: false,
            caps: false,
            aim_work: 1,
            pool_mode: crate::native::PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: true,
        };
        let info = NtProdInfo::default();
        let mut store = NtProdStore::default();
        store.ai_stats.decisions = 3;
        store.ai_stats.orders_issued = 5;
        store.ai_stats.last_us = 10;
        store.ai_stats.max_us = 20;
        let h1 = hash_store_digest(&store, &info, &options, None);
        store.ai_stats.last_us = 999_999;
        store.ai_stats.max_us = 2_000_000;
        let h2 = hash_store_digest(&store, &info, &options, None);
        assert_eq!(h1, h2, "wall-clock AI timings must not affect state hash");
        store.ai_stats.decisions = 4;
        let h3 = hash_store_digest(&store, &info, &options, None);
        assert_ne!(h1, h3, "logical AI counters still affect state hash");
    }

    #[test]
    fn snapshot_native_events_clears_recycled_buffer_before_appending() {
        use crate::native::{
            NativeArch, NativeOptions, PoolMode, build_native_app, snapshot_native_events,
        };
        use crate::resources::ScenarioSpec;

        let spec = ScenarioSpec {
            units: 1,
            map_size_x: 32,
            map_size_z: 32,
            seed: 5,
            scene_path: None,
            scene_ron: None,
        };
        let options = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: false,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: true,
        };
        let mut app = build_native_app(spec, options);
        let current = SimEvent::Impact {
            pos: Vec3::new(1.0, 2.0, 3.0),
            kind: ProjectileKind::Arrow,
        };
        app.world_mut()
            .resource_mut::<NtProdStore>()
            .push_event(current.clone());
        let mut out = vec![SimEvent::Explosion {
            pos: Vec3::ZERO,
            radius: 9.0,
        }];
        snapshot_native_events(&mut app, &mut out);
        assert_eq!(out, vec![current.clone()]);
        // Reusing the buffer after the store has no events must clear stale data.
        app.world_mut().resource_mut::<NtProdStore>().events.clear();
        snapshot_native_events(&mut app, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn explosion_terrain_patch_updates_world_heights_nav_and_render_copy() {
        use crate::native::{
            NativeArch, NativeOptions, PoolMode, build_native_app, step_native_app,
        };
        use crate::resources::ScenarioSpec;
        use craft_voxel::BlockId;

        let spec = ScenarioSpec {
            units: 2,
            map_size_x: 64,
            map_size_z: 64,
            seed: 71,
            scene_path: None,
            scene_ron: None,
        };
        let options = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: false,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: true,
        };
        let mut app = build_native_app(spec, options);
        step_native_app(&mut app);
        let initial_world = app.world().resource::<NtTerrain>().world.clone();
        let top = initial_world
            .surface_top(20, 20, 4)
            .expect("synthetic terrain column has surface");
        let explosion_pos = Vec3::new(20.5, top - 0.5, 20.5);
        app.world_mut()
            .resource_mut::<NtProdStore>()
            .push_event(SimEvent::Explosion {
                pos: explosion_pos,
                radius: 8.0,
            });
        let patch_applied = {
            let world = app.world_mut();
            world.resource_scope::<NtProdStore, _>(|world, mut store| {
                world.resource_scope::<NtTerrain, _>(|world, mut terrain| {
                    world.resource_scope::<SimNav, _>(|world, mut nav| {
                        world.resource_scope::<NtFlowCache, _>(|_world, mut flow| {
                            apply_terrain_events_impl(
                                &mut store,
                                &mut terrain,
                                &mut nav,
                                &mut flow,
                                7,
                            )
                        })
                    })
                })
            })
        };
        assert!(patch_applied);
        let patch = native_terrain_patch(&app).expect("terrain patch generated");
        assert_eq!(patch.tick, 7);
        assert_eq!(patch.version, 1);
        assert!(!patch.removed_blocks.is_empty());
        assert_eq!(native_terrain_version(&app), 1);

        let mut render_copy = initial_world;
        for &pos in &patch.removed_blocks {
            assert!(render_copy.set_block(pos, BlockId::AIR));
        }
        let authoritative = &app.world().resource::<NtTerrain>().world;
        assert_eq!(render_copy.solid_count(), authoritative.solid_count());
        assert_eq!(patch.solid_count, authoritative.solid_count());
        assert_eq!(render_copy.content_hash(), authoritative.content_hash());

        let terrain = app.world().resource::<NtTerrain>();
        let new_top = authoritative.surface_top(20, 20, 4).unwrap_or(0.0);
        assert!(
            (terrain.height_at(Vec2::new(20.5, 20.5)) - new_top).abs() < 1e-4,
            "dense height cache must follow exploded surface"
        );
        let nav = app.world().resource::<SimNav>();
        let cell = nav.grid.world_to_cell(Vec2::new(20.5, 20.5)).unwrap();
        assert_eq!(
            nav.grid.height(cell.0, cell.1),
            authoritative.surface_top(20, 20, 4)
        );

        // No explosion events -> no further patch/version bump.
        let applied_again = {
            let world = app.world_mut();
            world.resource_scope::<NtProdStore, _>(|world, mut store| {
                world.resource_scope::<NtTerrain, _>(|world, mut terrain| {
                    world.resource_scope::<SimNav, _>(|world, mut nav| {
                        world.resource_scope::<NtFlowCache, _>(|_world, mut flow| {
                            apply_terrain_events_impl(
                                &mut store,
                                &mut terrain,
                                &mut nav,
                                &mut flow,
                                8,
                            )
                        })
                    })
                })
            })
        };
        assert!(!applied_again);
        assert_eq!(native_terrain_version(&app), 1);
        app.world_mut()
            .resource_mut::<NtProdStore>()
            .last_terrain_patch = None;
        assert!(native_terrain_patch(&app).is_none());
    }

    #[test]
    fn production_ai_builds_groups_and_updates_stats() {
        use crate::native::{
            NativeArch, NativeOptions, PoolMode, build_native_app, native_ai_stats,
            native_battle_groups, step_native_app,
        };
        use crate::resources::ScenarioSpec;

        let ron = r#"SceneConfig(
            name: "AI战斗群测试",
            seed: 61,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 2, squads_z: 1, origin: (24.0, 28.0), stride: (6.0, 6.0), order: AttackMove(30.0, 40.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (40.0, 40.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let spec = ScenarioSpec {
            units: 0,
            map_size_x: 64,
            map_size_z: 64,
            seed: 0,
            scene_path: None,
            scene_ron: Some(ron.to_string()),
        };
        let options = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: false,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: true,
        };
        let mut app = build_native_app(spec, options);
        assert_eq!(native_battle_groups(&app), 1);
        {
            let store = app.world().resource::<NtProdStore>();
            assert!(!store.squads[0].manual_control);
            assert!(
                store.squads[2].manual_control,
                "Hold deployment stays manual"
            );
        }
        for _ in 0..48 {
            step_native_app(&mut app);
        }
        let ai = native_ai_stats(&app);
        assert!(ai.decisions > 0, "AI decisions should run");
        assert!(
            ai.orders_issued > 0,
            "AI should issue orders to battle groups"
        );
        assert!(ai.last_us > 0 || ai.max_us > 0 || ai.decisions > 0);
    }

    #[test]
    fn apply_native_order_formation_and_stance_gate_firing() {
        use crate::native::{
            NativeArch, NativeFormation, NativeOptions, NativeStance, PoolMode, build_native_app,
            native_stats, step_native_app,
        };
        use crate::resources::ScenarioSpec;

        let ron = r#"SceneConfig(
            name: "阵型姿态测试",
            seed: 51,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Archer, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (30.0, 32.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (36.0, 32.0), stride: (6.0, 6.0), order: Hold, stance: Defensive),
            ],
        )"#;
        let spec = ScenarioSpec {
            units: 0,
            map_size_x: 64,
            map_size_z: 64,
            seed: 0,
            scene_path: None,
            scene_ron: Some(ron.to_string()),
        };
        let options = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: false,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: true,
        };
        let mut app = build_native_app(spec, options);
        step_native_app(&mut app);
        let baseline_shots = native_stats(&app).shots;
        assert_eq!(
            app.world().resource::<NtProdStore>().units[2].stance,
            1,
            "scene deployment stance must initialize unit stance"
        );

        let initial_slots: Vec<Vec2> = (0..2)
            .map(|i| app.world().resource::<NtProdStore>().units[i].slot_offset)
            .collect();
        apply_native_order(
            &mut app,
            0,
            true,
            &[],
            NativeOrder::SetFormation(NativeFormation::Loose),
        );
        {
            let store = app.world().resource::<NtProdStore>();
            let loose: Vec<Vec2> = (0..2).map(|i| store.units[i].slot_offset).collect();
            assert_ne!(loose, initial_slots, "formation must change slot offsets");
            assert!(loose[0].x < 0.0 && loose[1].x > 0.0);
            assert!((loose[0].y + 0.66).abs() < 1e-3 && (loose[1].y - 0.66).abs() < 1e-3);
            assert!((store.squads[0].formation_radius - 1.056).abs() < 0.02);
        }

        apply_native_order(
            &mut app,
            0,
            true,
            &[],
            NativeOrder::SetStance(NativeStance::HoldFire),
        );
        for _ in 0..40 {
            step_native_app(&mut app);
        }
        assert_eq!(app.world().resource::<NtProdStore>().units[0].stance, 2);
        assert_eq!(
            native_stats(&app).shots,
            baseline_shots,
            "HoldFire must not fire"
        );

        apply_native_order(
            &mut app,
            0,
            true,
            &[],
            NativeOrder::SetStance(NativeStance::Aggressive),
        );
        for _ in 0..90 {
            step_native_app(&mut app);
        }
        assert!(
            native_stats(&app).shots > baseline_shots,
            "Aggressive must resume firing"
        );
    }

    #[test]
    fn production_los_respects_eye_height_melee_height_and_high_arc_skip() {
        let wall = LowWallTerrain {
            z: 1.5,
            height: 1.0,
        };
        let from = Vec3::new(0.0, 0.0, 0.0);
        let to = Vec3::new(0.0, 0.0, 3.0);
        let bow = UnitKind::HighArcArcher.active_weapon(WeaponMode::Bow);
        let stats = UnitKind::HighArcArcher.default_stats();
        assert!(attack_los_clear(&wall, &stats, bow, from, to));
        assert!(!attack_line_clear(&wall, false, from, to));
        assert!(attack_line_clear(&wall, true, from, to));
        let melee = UnitKind::Swordsman.active_weapon(WeaponMode::Bow);
        assert!(!attack_los_clear(
            &wall,
            &UnitKind::Swordsman.default_stats(),
            melee,
            from,
            to
        ));
        // Over a taller wall, ranged eye height is also blocked.
        let tall = LowWallTerrain {
            z: 1.5,
            height: 2.0,
        };
        assert!(!attack_line_clear(&tall, true, from, to));
    }

    #[test]
    fn apply_native_order_updates_target_flags_and_attack_target() {
        use crate::native::{NativeArch, NativeOptions, PoolMode, build_native_app};
        use crate::resources::ScenarioSpec;

        let spec = ScenarioSpec {
            units: 2,
            map_size_x: 32,
            map_size_z: 32,
            seed: 1,
            scene_path: None,
            scene_ron: None,
        };
        let options = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: false,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: true,
        };
        let mut app = build_native_app(spec, options);
        crate::native::step_native_app(&mut app);
        let (e0, e1) = {
            let index = app.world().resource::<NtEntityIndex>();
            (index.entities[0], index.entities[1])
        };
        let unit1_pos = app.world().resource::<NtProdInfo>().units[1].pos;

        apply_native_order(
            &mut app,
            0,
            false,
            &[0],
            NativeOrder::Move {
                target: Vec2::new(10.0, 12.0),
            },
        );
        let order = *app.world().get::<NtOrder>(e0).unwrap();
        assert!(order.active);
        assert!(!order.kite_allowed);
        assert_eq!(order.target, Vec2::new(10.0, 12.0));

        apply_native_order(
            &mut app,
            0,
            false,
            &[0],
            NativeOrder::AttackTarget { target: 1 },
        );
        let order = *app.world().get::<NtOrder>(e0).unwrap();
        assert!(order.active && order.kite_allowed);
        assert_eq!(order.target, unit1_pos);
        assert_eq!(app.world().resource::<NtProdStore>().squads[0].target_id, 1);

        apply_native_order(&mut app, 0, true, &[], NativeOrder::Hold);
        assert!(!app.world().get::<NtOrder>(e0).unwrap().active);
        // Enemy team selection must not affect team 0's orders.
        apply_native_order(&mut app, 1, true, &[], NativeOrder::Stop);
        assert!(app.world().get::<NtOrder>(e1).is_some());
    }

    #[test]
    fn production_ballistics_solve_high_arc_and_speed_spread_is_deterministic() {
        let origin = Vec3::new(0.0, EYE_HEIGHT, 0.0);
        let aim = Vec3::new(30.0, EYE_HEIGHT + 4.0, 40.0);
        let g = 9.8;
        let low = solve_launch_velocity(origin, aim, 28.0, g);
        let high = solve_high_arc_velocity(origin, aim, 18.0, 28.0, g).expect("high arc reachable");
        assert!(low.is_finite() && high.is_finite());
        assert!(launch_pitch(high) > launch_pitch(low));
        let mut a = Rng::from_seed(7);
        let mut b = Rng::from_seed(7);
        let va = apply_spread_with_speed(high, 0.055, 0.06, &mut a);
        let vb = apply_spread_with_speed(high, 0.055, 0.06, &mut b);
        assert_eq!(va, vb);
        assert_ne!(va, high);
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn capability_markers_match_catalog_and_compose_without_kind_components() {
        let mut world = World::new();
        let entities: Vec<Entity> = UnitKind::ALL
            .iter()
            .map(|_| world.spawn_empty().id())
            .collect();
        let kinds = UnitKind::ALL.to_vec();
        attach_capabilities(&mut world, &entities, &kinds);
        for (&entity, &kind) in entities.iter().zip(kinds.iter()) {
            let def = kind.def();
            assert_eq!(
                world.entity(entity).contains::<NtMounted>(),
                def.traits.contains(UnitTraits::MOUNTED),
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtShockCavalry>(),
                def.traits.contains(UnitTraits::SHOCK_CAVALRY),
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtCanCharge>(),
                def.can_charge,
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtSkirmisher>(),
                def.skirmisher.is_some(),
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtSpinCaster>(),
                def.special.and_then(|s| s.spin).is_some(),
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtHeavyStriker>(),
                def.special.and_then(|s| s.heavy).is_some(),
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtArtillery>(),
                def.traits.contains(UnitTraits::ARTILLERY),
                "{kind:?}"
            );
            assert_eq!(
                world.entity(entity).contains::<NtFirePotThrower>(),
                kind == UnitKind::FirePotThrower,
                "{kind:?}"
            );
        }
    }
}

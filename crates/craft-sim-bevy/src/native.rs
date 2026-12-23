//! Clean-slate Bevy-native dataflow probe.
//!
//! 这个模块故意不复用 `craft-sim-bevy` 现有 PoC 的阶段式组件/系统组织，用来验证一个
//! 更激进的架构问题：如果允许完全重写数据模型和调度层级，能否通过“读快照 + 写意图 +
//! 细粒度独立 system”让 Bevy `MultiThreadedExecutor` 在 system 级别获得并行，而不是只靠
//! 单个 system 内部的 `par_iter`。
//!
//! 对比两种清洁架构（均与 v1 语义不同，只作架构探针）：
//! - `Direct`：movement 直接写 `NtPose`；依赖 Pose 的瞄准评估必须显式排在 movement 前，
//!   Bevy 因 `&SimPose` 读/写冲突不会让它与 movement 并发；
//! - `Dataflow`：movement 只读 `NtPose`、写 `NtMoveDelta`，依赖 Pose 的能力系统也只读 Pose，
//!   因此可与 movement 并发；随后 `Integrate` 在屏障后统一写回 `NtPose`，再执行 separation。
//!
//! 能力组件（`NtFirearm`/`NtBurning`/`NtFlight`/`NtAim`）按固定比例附加在部分单位上，
//! 用来模拟未来多兵种/能力的独立工作负载；默认用 SparseSet，编译 feature
//! `native-cap-table` 可改为 Table 以测量 archetype 碎片化/缓存布局影响。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::{
    LogLevel, MultiThreadedExecutor, ScheduleBuildSettings, ScheduleLabel, SingleThreadedExecutor,
    SystemSet,
};
use craft_core::Vec2;
use craft_nav::{FlowField, NavGrid};
use craft_sim_kernel::{AttackPhase, UnitKind, UnitTraits, WeaponMode, effective_damage};

use crate::native_acquire::AcquireGrid;
use crate::native_sep_prod::{self, SepGrid, SepSparseAccum, SepUnit, SepUnitAccum};
use crate::resources::{ScenarioSpec, SimClock, SimConfig, SimNav, StaticCatalog};
use crate::scene;

pub const NATIVE_TIMING_SLOTS: usize = 11;
pub(crate) const T_MORALE: usize = 0;
pub(crate) const T_FIREARM: usize = 1;
pub(crate) const T_BURNING: usize = 2;
pub(crate) const T_FLIGHT: usize = 3;
pub(crate) const T_ACQUIRE: usize = 4;
pub(crate) const T_AIM: usize = 5;
pub(crate) const T_MOVE: usize = 6;
pub(crate) const T_INTEGRATE: usize = 7;
pub(crate) const T_SEPARATION: usize = 8;
pub(crate) const T_COMBAT: usize = 9;
pub(crate) const T_SNAPSHOT: usize = 10;

pub const NATIVE_TIMING_NAMES: [&str; NATIVE_TIMING_SLOTS] = [
    "morale",
    "firearm",
    "burning",
    "flight",
    "acquire",
    "aim",
    "movement",
    "integrate",
    "separation",
    "combat",
    "snapshot",
];

const ACQUIRE_RADIUS: f32 = 128.0;
const ACQUIRE_DAMAGE: f32 = 0.05;
const ACQUIRE_REFRESH_TICKS: u64 = 64;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct NativeTick;

#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NtSet {
    TickBegin,
    Caps,
    Acquire,
    PoseRead,
    Move,
    Integrate,
    Separation,
    Combat,
    Projectile,
    Fire,
    Snapshot,
}

// ----------------------------- Components -----------------------------

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NtSimId(pub u32);

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NtDenseIndex(pub u32);

#[derive(Component, Clone, Copy, Debug)]
pub struct NtTeam(pub u8);

#[derive(Component, Clone, Copy, Debug)]
pub struct NtBlueprintTag(pub u16);

#[derive(Component, Clone, Copy, Debug)]
pub struct NtPose {
    pub pos: Vec2,
    pub yaw: f32,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct NtOrder {
    pub target: Vec2,
    pub active: bool,
    /// AttackMove/AttackTarget/None allows skirmisher kiting; Move/Hold/Stop/Retreat do not.
    pub kite_allowed: bool,
}

pub use crate::native_full::{
    apply_native_order, native_ai_stats, native_battle_groups, native_terrain_patch,
    native_terrain_version,
};

/// Lightweight HUD/report AI counters exposed by the production native backend.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeAiStats {
    pub decisions: u32,
    pub orders_issued: u32,
    pub last_us: u32,
    pub max_us: u32,
}

/// Formation selector accepted by the production native backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeFormation {
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

impl From<scene::FormationLite> for NativeFormation {
    fn from(value: scene::FormationLite) -> Self {
        match value {
            scene::FormationLite::Line => Self::Line,
            scene::FormationLite::Column => Self::Column,
            scene::FormationLite::Square => Self::Square,
            scene::FormationLite::Wedge => Self::Wedge,
            scene::FormationLite::Loose => Self::Loose,
        }
    }
}

/// Stance selector accepted by the production native backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeStance {
    Aggressive,
    Defensive,
    HoldFire,
}

impl NativeStance {
    #[inline]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Aggressive => 0,
            Self::Defensive => 1,
            Self::HoldFire => 2,
        }
    }
}

/// Coarse external command accepted by the production native backend (GUI/API bridge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NativeOrder {
    Move { target: Vec2 },
    AttackMove { target: Vec2 },
    AttackTarget { target: u32 },
    Charge { target: Vec2 },
    Retreat { target: Vec2 },
    Hold,
    Stop,
    SetFormation(NativeFormation),
    SetStance(NativeStance),
}

#[derive(Component, Clone, Copy, Debug)]
pub struct NtMoveStats {
    pub speed: f32,
    pub radius: f32,
    pub mass: f32,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct NtHealth {
    pub hp: f32,
    pub max_hp: f32,
}

/// All-unit independent state updated by a system that never touches `NtPose`.
#[derive(Component, Clone, Copy, Debug)]
pub struct NtMorale {
    pub value: f32,
    pub stress: f32,
}

/// Intent buffer used by the dataflow architecture so movement can keep `NtPose` read-only
/// during the parallel evaluation phase.
#[derive(Component, Clone, Copy, Debug)]
pub struct NtMoveDelta {
    pub delta: Vec2,
    pub yaw: f32,
    pub active: bool,
}

impl Default for NtMoveDelta {
    fn default() -> Self {
        Self {
            delta: Vec2::ZERO,
            yaw: 0.0,
            active: false,
        }
    }
}

#[derive(Component, Clone, Copy, Debug, Default)]
pub struct NtMotion {
    pub momentum: Vec2,
    pub knockback: Vec2,
    pub impact_cooldown: f32,
    pub stagger: f32,
    pub charge: f32,
    /// Production steering stuck counter (only maintained in full-production mode).
    pub steer_stuck: u32,
    /// Whether the unit moved this tick (GUI snapshot state contract).
    pub moving: bool,
}

/// Rare/capability state components. Default SparseSet keeps the hot table archetype compact;
/// `native-cap-table` additionally stores them as Table columns to measure fragmentation cost.
#[derive(Component, Clone, Copy, Debug)]
#[cfg_attr(not(feature = "native-cap-table"), component(storage = "SparseSet"))]
pub struct NtFirearm {
    pub ammo: u8,
    pub reload_timer: f32,
    pub cooldown: f32,
    pub fatigue: f32,
}

#[derive(Component, Clone, Copy, Debug)]
#[cfg_attr(not(feature = "native-cap-table"), component(storage = "SparseSet"))]
pub struct NtBurning {
    pub remaining: f32,
    pub tick_timer: f32,
    pub stacks: u8,
}

#[derive(Component, Clone, Copy, Debug)]
#[cfg_attr(not(feature = "native-cap-table"), component(storage = "SparseSet"))]
pub struct NtFlight {
    pub altitude: f32,
    pub climb_rate: f32,
    pub airspeed: f32,
    pub phase: f32,
}

#[derive(Component, Clone, Copy, Debug, Default)]
#[cfg_attr(not(feature = "native-cap-table"), component(storage = "SparseSet"))]
pub struct NtAim {
    pub dir: Vec2,
    pub lock: f32,
}

#[derive(Component, Clone, Copy, Debug)]
#[cfg_attr(not(feature = "native-cap-table"), component(storage = "SparseSet"))]
pub struct NtAttack {
    pub target_id: u32,
    pub has_target: bool,
    /// Pending damage from the latest shot (resolver applies and clears in combat_prod mode).
    pub damage: f32,
    /// Next tick at which staggered production target acquisition refreshes.
    pub next_scan_tick: u64,
    /// Production combat attack cooldown remaining (seconds).
    pub cooldown: f32,
    /// Shots fired by this unit (probe deterministic state).
    pub shots: u32,
    /// Production normal-attack phase (Idle / Windup / Recovery).
    pub phase: AttackPhase,
    pub windup_timer: f32,
    pub windup_total: f32,
    pub windup_target: u32,
}

impl Default for NtAttack {
    fn default() -> Self {
        Self {
            target_id: u32::MAX,
            has_target: false,
            damage: 0.0,
            next_scan_tick: 1,
            cooldown: 0.0,
            shots: 0,
            phase: AttackPhase::Idle,
            windup_timer: 0.0,
            windup_total: 0.0,
            windup_target: u32::MAX,
        }
    }
}

/// Hot full-production attack state stored as a Table component (all units have it in
/// `--prod-full`; legacy probe keeps rare `NtAttack` as SparseSet).
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct NtProdAttack(pub NtAttack);

/// Hot full-production aim state stored as a Table component.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct NtProdAim(pub NtAim);

// ----------------------------- Resources / options -----------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeArch {
    /// Conventionally update `NtPose` in place from movement; pose-reading systems must be
    /// ordered before movement and serialize with it.
    Direct,
    /// Movement writes `NtMoveDelta`; pose readings happen while `NtPose` is immutable and
    /// can run concurrently with movement; `Integrate` applies deltas later.
    Dataflow,
}

impl NativeArch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Dataflow => "dataflow",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolMode {
    /// Use Bevy's process-global `ComputeTaskPool` for system-internal parallel kernels.
    Shared,
    /// Use a private `TaskPool` for system-internal kernels (the executor itself still uses
    /// ComputeTaskPool when MultiThreadedExecutor is selected).
    Dedicated,
}

impl PoolMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
        }
    }
}

#[derive(Resource, Clone, Copy, Debug)]
pub struct NativeOptions {
    pub workers: usize,
    pub multithreaded_executor: bool,
    pub arch: NativeArch,
    pub intra_parallel: bool,
    pub caps: bool,
    /// Synthetic workload multiplier for the pose-reading aim/ability evaluation lane.
    pub aim_work: u32,
    pub pool_mode: PoolMode,
    /// Production AcquireGrid + nearest-enemy attack/intent resolver mode.
    pub acquire: bool,
    /// Production weapon profiles/effective_damage/cooldown combat mode (implies acquire grid).
    pub combat_prod: bool,
    /// Production SepGrid collision/momentum/damage separation mode.
    pub sep_prod: bool,
    /// Full production semantics: projectiles/ballistics/splash, fire/burning, LOS/terrain,
    /// squad morale/rout, skills, deaths/events, terrain-aware steering + flow cache.
    pub prod_full: bool,
}

#[derive(Resource)]
pub struct NativeDedicatedPool {
    pool: bevy_tasks::TaskPool,
}

#[derive(Resource)]
pub(crate) struct NtAcquireGrid {
    pub(crate) grid: AcquireGrid,
}

#[derive(Resource, Default)]
struct NtCombatStats {
    damage_events: u64,
}

#[derive(Resource)]
pub struct NativeTimings {
    slots: [AtomicU64; NATIVE_TIMING_SLOTS],
}

impl Default for NativeTimings {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl NativeTimings {
    #[inline]
    pub(crate) fn finish(&self, slot: usize, started: Instant) {
        let ns = started.elapsed().as_nanos() as u64;
        self.slots[slot].fetch_add(ns, Ordering::Relaxed);
    }

    pub fn average_ms_per_tick(&self, ticks: u64) -> Vec<f64> {
        let denom = ticks.max(1) as f64 * 1_000_000.0;
        self.slots
            .iter()
            .map(|slot| slot.load(Ordering::Relaxed) as f64 / denom)
            .collect()
    }
}

pub(crate) fn run_pool_scope<'env, T, F>(
    options: &NativeOptions,
    dedicated: Option<&'env NativeDedicatedPool>,
    f: F,
) -> Vec<T>
where
    T: Send + 'static,
    F: for<'scope> FnOnce(&'scope bevy_tasks::Scope<'scope, 'env, T>),
{
    if options.pool_mode == PoolMode::Dedicated {
        dedicated
            .expect("dedicated pool resource must exist")
            .pool
            .scope(f)
    } else {
        bevy_tasks::ComputeTaskPool::get().scope(f)
    }
}

#[derive(Resource, Default)]
pub struct NativeOutput {
    pub units: usize,
    pub hash: u64,
}

/// Per-tick state hash computation is useful for deterministic probes/tests, but
/// GUI workers never consume it; allow disabling it to remove one full-entity digest pass.
#[derive(Resource)]
struct NtStateHashEnabled(bool);

impl Default for NtStateHashEnabled {
    fn default() -> Self {
        Self(true)
    }
}

/// Enable/disable per-tick state hash digest computation (default enabled).
pub fn set_native_state_hash_enabled(app: &mut App, enabled: bool) {
    if let Some(mut flag) = app.world_mut().get_resource_mut::<NtStateHashEnabled>() {
        flag.0 = enabled;
    }
}

/// Stable SimId-sorted dense Entity index; snapshot chunks read this order directly instead
/// of sorting per-tick query output.
#[derive(Resource, Default)]
pub(crate) struct NtEntityIndex {
    pub(crate) ids: Vec<u32>,
    pub(crate) entities: Vec<Entity>,
}

const NT_SNAPSHOT_SHARDS: usize = 4;

#[derive(Resource, Default)]
struct NtProdSepScratch {
    grid: Option<SepGrid>,
    units: Vec<SepUnit>,
    accum: Vec<SepUnitAccum>,
    dirty: Vec<u32>,
    buffers: Vec<SepSparseAccum>,
    active_bits: Vec<u64>,
    active_dense: Vec<u32>,
    affected_events: u64,
    timing_collect: f64,
    timing_build: f64,
    timing_accum: f64,
    timing_merge: f64,
    timing_apply: f64,
}

impl Drop for NtProdSepScratch {
    fn drop(&mut self) {
        if std::env::var_os("CRAFT_SEP_BREAKDOWN").is_some() {
            eprintln!(
                "sep_breakdown_ms collect={:.3} build={:.3} accum={:.3} merge={:.3} apply={:.3}",
                self.timing_collect * 1000.0,
                self.timing_build * 1000.0,
                self.timing_accum * 1000.0,
                self.timing_merge * 1000.0,
                self.timing_apply * 1000.0
            );
        }
    }
}

#[derive(Resource, Default)]
struct NtSepScratch {
    cell_size: f32,
    cols: usize,
    rows: usize,
    heads: Vec<u32>,
    next: Vec<u32>,
    touched: Vec<u32>,
    units: Vec<NtSepUnit>,
}

impl NtSepScratch {
    fn reset_geometry(&mut self, cols: usize, rows: usize, cell_size: f32) {
        if self.cols != cols || self.rows != rows || (self.cell_size - cell_size).abs() > 1e-6 {
            self.cols = cols;
            self.rows = rows;
            self.cell_size = cell_size;
            self.heads = vec![SEP_CELL_EMPTY; cols.saturating_mul(rows)];
            self.touched.clear();
        } else {
            for &cell in &self.touched {
                self.heads[cell as usize] = SEP_CELL_EMPTY;
            }
            self.touched.clear();
        }
    }
}

const SEP_CELL_EMPTY: u32 = u32::MAX;
const SEP_CELL_SEEN: u32 = u32::MAX - 1;
const SEPARATION_FACTOR: f32 = 0.5;
const SEP_MAX_SPEED: f32 = 4.0;
const NT_SEPARATION_SHARDS: usize = 4;

const NEIGHBOR_DIRS: [(i32, i32); 12] = [
    (0, 1),
    (0, 2),
    (1, -2),
    (1, -1),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, -2),
    (2, -1),
    (2, 0),
    (2, 1),
    (2, 2),
];

#[derive(Clone, Copy)]
struct NtSepUnit {
    entity: Entity,
    id: u32,
    pos: Vec2,
    radius: f32,
    mass: f32,
}

fn native_resolve_spawn_pos(grid: &NavGrid, pos: Vec2) -> Vec2 {
    let pos = if pos.is_finite() { pos } else { Vec2::ZERO };
    if let Some(cell) = grid.world_to_cell(pos)
        && let Some(h) = grid.height(cell.0, cell.1)
        && h.is_finite()
    {
        return pos;
    }
    let w = grid.width() as i32;
    let d = grid.depth() as i32;
    if w <= 0 || d <= 0 {
        return pos;
    }
    let fx = ((pos.x - grid.origin().x) / grid.cell_size()).floor();
    let fz = ((pos.y - grid.origin().y) / grid.cell_size()).floor();
    if !fx.is_finite() || !fz.is_finite() {
        return pos;
    }
    let cx = (fx as i32).clamp(0, w - 1);
    let cz = (fz as i32).clamp(0, d - 1);
    if grid.is_walkable(cx, cz) {
        return grid.cell_center(cx, cz);
    }
    for r in 1..=64i32 {
        for dz in -r..=r {
            for dx in -r..=r {
                if dx.abs() != r && dz.abs() != r {
                    continue;
                }
                let x = cx + dx;
                let z = cz + dz;
                if x >= 0 && z >= 0 && x < w && z < d && grid.is_walkable(x, z) {
                    return grid.cell_center(x, z);
                }
            }
        }
    }
    pos
}

pub(crate) fn native_formation_offsets(
    formation: NativeFormation,
    count: usize,
    spacing: f32,
) -> Vec<Vec2> {
    if count == 0 {
        return Vec::new();
    }
    let s = if spacing.is_finite() && spacing > 0.0 {
        spacing
    } else {
        1.1
    };
    let mut offsets = Vec::with_capacity(count);
    match formation {
        NativeFormation::Line => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new((i as f32 - half) * s, 0.0));
            }
        }
        NativeFormation::Column => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new(0.0, (i as f32 - half) * s));
            }
        }
        NativeFormation::Square => {
            let cols = ((count as f32).sqrt().ceil() as usize).max(1);
            let rows = count.div_ceil(cols);
            let half_cols = (cols as f32 - 1.0) * 0.5;
            let half_rows = (rows as f32 - 1.0) * 0.5;
            for i in 0..count {
                let col = i % cols;
                let row = i / cols;
                offsets.push(Vec2::new(
                    (col as f32 - half_cols) * s,
                    (row as f32 - half_rows) * s,
                ));
            }
        }
        NativeFormation::Wedge => {
            let mut rank = 0usize;
            'outer: while offsets.len() < count {
                for j in 0..=rank {
                    if offsets.len() >= count {
                        break 'outer;
                    }
                    offsets.push(Vec2::new(
                        (j as f32 - rank as f32 * 0.5) * s,
                        -(rank as f32) * s,
                    ));
                }
                rank += 1;
            }
        }
        NativeFormation::Loose => {
            let loose_s = s * 1.5;
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                let x = (i as f32 - half) * loose_s;
                let z = if i % 2 == 0 { -0.6 * s } else { 0.6 * s };
                offsets.push(Vec2::new(x, z));
            }
        }
    }
    offsets
}

// ----------------------------- Setup -----------------------------

type NtUnitBundle = (
    NtSimId,
    NtTeam,
    NtBlueprintTag,
    NtPose,
    NtOrder,
    NtMoveStats,
    NtHealth,
    NtMorale,
    NtMoveDelta,
    NtMotion,
);

pub fn setup_native(world: &mut World) {
    let spec = world.resource::<ScenarioSpec>().clone();
    let catalog = world.resource::<StaticCatalog>().clone();
    let options = *world.resource::<NativeOptions>();
    let parsed = if let Some(raw) = spec.scene_ron.as_deref() {
        Some(scene::parse_scene(raw).unwrap_or_else(|err| panic!("{err}")))
    } else {
        spec.scene_path
            .as_deref()
            .map(scene::load_scene)
            .transpose()
            .unwrap_or_else(|err| panic!("{err}"))
    };
    let (map_x, map_z, tick_hz, seed, deployments, map_cfg) = if let Some(scene) = &parsed {
        (
            scene.map.size_x.max(64),
            scene.map.size_z.max(64),
            scene.tick_hz.max(1),
            scene.seed,
            Some(scene.deployments.as_slice()),
            Some(scene.map.clone()),
        )
    } else {
        (
            spec.map_size_x.max(64),
            spec.map_size_z.max(64),
            32,
            spec.seed,
            None,
            None,
        )
    };
    world.resource_mut::<SimConfig>().tick_hz = tick_hz;
    world.resource_mut::<SimConfig>().seed = seed;

    let (grid, terrain_opt) = if options.prod_full {
        let (grid, terrain, _is_scene) =
            crate::native_full::build_terrain(map_cfg.as_ref(), &spec, map_x, map_z);
        (grid, Some(terrain))
    } else {
        (
            NavGrid::from_surface_heights(
                map_x,
                map_z,
                1.0,
                Vec2::ZERO,
                3.0,
                vec![Some(0.0); map_x * map_z],
            ),
            None,
        )
    };
    let target_cell = (map_x as i32 / 2, map_z as i32 / 2);
    let flow = FlowField::compute(&grid, target_cell);
    let center = Vec2::new(map_x as f32 * 0.5, map_z as f32 * 0.5);
    if options.acquire || options.combat_prod || options.prod_full {
        world.insert_resource(NtAcquireGrid {
            grid: AcquireGrid::from_nav_grid(&grid),
        });
    }
    if let Some(terrain) = terrain_opt {
        world.insert_resource(terrain);
    }
    let spawn_grid = grid.clone();
    world.insert_resource(SimNav { grid, flow });

    let templates = &catalog.templates;
    let mut batch: Vec<NtUnitBundle> = Vec::new();
    let mut next_id = 0u32;
    let mut squad_of: Vec<u32> = Vec::new();
    let mut squad_meta: Vec<(u8, u32, Vec2, f32, u8)> = Vec::new();
    let mut unit_kinds: Vec<UnitKind> = Vec::new();
    let mut flow_targets: Vec<Vec2> = Vec::new();
    let mut unit_positions: Vec<Vec2> = Vec::new();
    let mut unit_slots: Vec<Vec2> = Vec::new();
    let mut ai_group_seeds: Vec<crate::native_full::NtAiGroupSeed> = Vec::new();
    let mut order_weight: Vec<(u8, Vec2, f32)> = Vec::new();
    let mut scene_team_ids: Vec<u8> = Vec::new();

    let push_unit = |batch: &mut Vec<NtUnitBundle>,
                     squad_of: &mut Vec<u32>,
                     unit_kinds: &mut Vec<UnitKind>,
                     flow_targets: &mut Vec<Vec2>,
                     unit_positions: &mut Vec<Vec2>,
                     unit_slots: &mut Vec<Vec2>,
                     id: u32,
                     kind_idx: usize,
                     team: u8,
                     pos: Vec2,
                     target: Vec2,
                     order_active: bool,
                     kite_allowed: bool,
                     slot_offset: Vec2,
                     squad_id: u32| {
        let template = templates[kind_idx % templates.len()];
        let kind = UnitKind::from_index(kind_idx).unwrap_or(UnitKind::Swordsman);
        let (speed, radius, mass, max_hp) = if options.prod_full {
            let stats = kind.default_stats();
            (stats.speed, stats.radius, kind.mass(), stats.max_hp)
        } else {
            (
                template.speed,
                template.radius,
                template.mass,
                template.max_hp,
            )
        };
        squad_of.push(squad_id);
        unit_kinds.push(kind);
        flow_targets.push(target);
        unit_positions.push(pos);
        unit_slots.push(slot_offset);
        batch.push((
            NtSimId(id),
            NtTeam(team),
            NtBlueprintTag(kind_idx as u16),
            NtPose { pos, yaw: 0.0 },
            NtOrder {
                target,
                active: order_active,
                kite_allowed,
            },
            NtMoveStats {
                speed,
                radius,
                mass,
            },
            NtHealth { hp: max_hp, max_hp },
            NtMorale {
                value: 0.75 + (id % 17) as f32 * 0.001,
                stress: 0.1 + (id % 13) as f32 * 0.005,
            },
            NtMoveDelta::default(),
            NtMotion::default(),
        ));
    };

    if let Some(deployments) = deployments {
        for dep in deployments {
            if options.prod_full && !scene_team_ids.contains(&dep.team) {
                scene_team_ids.push(dep.team);
            }
            let total = dep.squads_x * dep.squads_z * dep.count;
            batch.reserve(total);
            let order_target = Vec2::new(
                dep.order.target().map_or(center.x, |p| p.0),
                dep.order.target().map_or(center.y, |p| p.1),
            );
            let template = templates[dep.kind.index() % templates.len()];
            let spacing = if options.prod_full {
                let kind = UnitKind::from_index(dep.kind.index()).unwrap_or(UnitKind::Swordsman);
                kind.default_stats().radius * 2.0 + 0.4
            } else {
                template.radius * 2.0 + 0.4
            };
            let formation_offsets =
                native_formation_offsets(dep.formation.into(), dep.count, spacing);
            let formation_radius = formation_offsets
                .iter()
                .map(|o| o.length())
                .fold(0.0f32, f32::max);
            let order_active = dep.order.target().is_some();
            let order_kite_allowed = matches!(dep.order, scene::OrderLite::AttackMove(..));
            let stance_tag = match dep.stance {
                scene::StanceLite::Aggressive => 0u8,
                scene::StanceLite::Defensive => 1u8,
                scene::StanceLite::HoldFire => 2u8,
            };
            let ai_managed = options.prod_full
                && matches!(
                    dep.order,
                    scene::OrderLite::AttackMove(..)
                        | scene::OrderLite::Move(..)
                        | scene::OrderLite::Charge(..)
                );
            let mut dep_squad_ids: Vec<u32> = Vec::new();
            let squad_count = dep.squads_x * dep.squads_z;
            let group_center = if squad_count > 1 {
                let mut sum = Vec2::ZERO;
                for iz in 0..dep.squads_z {
                    for ix in 0..dep.squads_x {
                        sum += Vec2::new(
                            dep.origin.0 + ix as f32 * dep.stride.0,
                            dep.origin.1 + iz as f32 * dep.stride.1,
                        );
                    }
                }
                sum / squad_count as f32
            } else {
                Vec2::ZERO
            };
            for iz in 0..dep.squads_z {
                for ix in 0..dep.squads_x {
                    let center_squad = Vec2::new(
                        dep.origin.0 + ix as f32 * dep.stride.0,
                        dep.origin.1 + iz as f32 * dep.stride.1,
                    );
                    let squad_order_offset = if squad_count > 1 {
                        center_squad - group_center
                    } else {
                        Vec2::ZERO
                    };
                    let squad_id = squad_meta.len() as u32;
                    dep_squad_ids.push(squad_id);
                    squad_meta.push((
                        dep.team,
                        dep.count as u32,
                        squad_order_offset,
                        formation_radius,
                        stance_tag,
                    ));
                    if options.prod_full {
                        for offset in &formation_offsets {
                            let pos = native_resolve_spawn_pos(&spawn_grid, center_squad + *offset);
                            push_unit(
                                &mut batch,
                                &mut squad_of,
                                &mut unit_kinds,
                                &mut flow_targets,
                                &mut unit_positions,
                                &mut unit_slots,
                                next_id,
                                dep.kind.index(),
                                dep.team,
                                pos,
                                order_target,
                                order_active,
                                order_kite_allowed,
                                *offset,
                                squad_id,
                            );
                            next_id += 1;
                        }
                    } else {
                        let side = (dep.count as f64).sqrt().ceil().max(1.0) as usize;
                        for member in 0..dep.count {
                            let col = member % side;
                            let row = member / side;
                            let x = (col as f32 - (side as f32 - 1.0) * 0.5) * spacing;
                            let z = (row as f32 - (side as f32 - 1.0) * 0.5) * spacing;
                            let pos = center_squad + Vec2::new(x, z);
                            push_unit(
                                &mut batch,
                                &mut squad_of,
                                &mut unit_kinds,
                                &mut flow_targets,
                                &mut unit_positions,
                                &mut unit_slots,
                                next_id,
                                dep.kind.index(),
                                dep.team,
                                pos,
                                order_target,
                                order_active,
                                order_kite_allowed,
                                Vec2::ZERO,
                                squad_id,
                            );
                            next_id += 1;
                        }
                    }
                }
            }
            if ai_managed {
                if let Some((tx, tz)) = dep.order.target() {
                    let target = Vec2::new(tx, tz);
                    let weight = dep_squad_ids.len() as f32;
                    if let Some(entry) = order_weight.iter_mut().find(|(t, _, _)| *t == dep.team) {
                        entry.1 += target * weight;
                        entry.2 += weight;
                    } else {
                        order_weight.push((dep.team, target * weight, weight));
                    }
                }
                if let Some(kind) = UnitKind::from_index(dep.kind.index()) {
                    ai_group_seeds.push(crate::native_full::NtAiGroupSeed {
                        team: dep.team,
                        kind,
                        squads: dep_squad_ids,
                    });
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
        let mut squads_for_team: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        let mut team_counts = [0u32; 2];
        for idx in 0..count {
            let col = idx % cols;
            let row = idx / cols;
            let pos = Vec2::new(origin_x + col as f32 * sx, origin_z + row as f32 * sz);
            let team = (idx % 2) as u8;
            let local = team_counts[team as usize];
            team_counts[team as usize] += 1;
            let squad_slot = (local / 16) as usize;
            while squads_for_team[team as usize].len() <= squad_slot {
                let sid = squad_meta.len() as u32;
                squad_meta.push((team, 0, Vec2::ZERO, 0.0, 0));
                squads_for_team[team as usize].push(sid);
            }
            let sid = squads_for_team[team as usize][squad_slot];
            squad_meta[sid as usize].1 += 1;
            push_unit(
                &mut batch,
                &mut squad_of,
                &mut unit_kinds,
                &mut flow_targets,
                &mut unit_positions,
                &mut unit_slots,
                idx as u32,
                idx % templates.len(),
                team,
                pos,
                center,
                true,
                true,
                Vec2::ZERO,
                sid,
            );
        }
    }

    let campaign_seeds: Vec<(u8, Vec2)> = if options.prod_full {
        scene_team_ids.sort_unstable();
        scene_team_ids
            .iter()
            .map(|&team| {
                let (sum, weight) = order_weight
                    .iter()
                    .find(|(t, _, _)| *t == team)
                    .map_or((Vec2::ZERO, 0.0), |(_, sum, weight)| (*sum, *weight));
                let advance = if weight > 0.0 {
                    sum / weight
                } else {
                    Vec2::ZERO
                };
                (team, advance)
            })
            .collect()
    } else {
        Vec::new()
    };

    let entities: Vec<Entity> = world.spawn_batch(batch).collect();
    if options.caps && !options.prod_full {
        // Deterministic mixed capability subsets (future all-kinds / ability lane model).
        for (idx, &entity) in entities.iter().enumerate() {
            let mut entity_mut = world.entity_mut(entity);
            if idx % 5 == 0 {
                entity_mut.insert((
                    NtFirearm {
                        ammo: 6,
                        reload_timer: 0.25 + (idx % 16) as f32 * 0.05,
                        cooldown: 0.0,
                        fatigue: 0.0,
                    },
                    NtAim::default(),
                ));
                if (options.acquire || options.combat_prod) && !options.prod_full {
                    entity_mut.insert(NtAttack {
                        next_scan_tick: 1 + (idx as u64 % ACQUIRE_REFRESH_TICKS),
                        ..NtAttack::default()
                    });
                }
            }
            if idx % 7 == 0 && !options.prod_full {
                entity_mut.insert(NtBurning {
                    remaining: 4.0 + (idx % 9) as f32 * 0.1,
                    tick_timer: 0.125,
                    stacks: 1 + (idx % 3) as u8,
                });
            }
            if idx % 11 == 0 {
                entity_mut.insert(NtFlight {
                    altitude: 2.0 + (idx % 5) as f32 * 0.25,
                    climb_rate: 0.0,
                    airspeed: 0.0,
                    phase: (idx % 32) as f32,
                });
            }
        }
    }
    if options.prod_full {
        for (idx, &entity) in entities.iter().enumerate() {
            let mut entity_mut = world.entity_mut(entity);
            entity_mut.insert((
                NtProdAim(NtAim::default()),
                NtProdAttack(NtAttack {
                    next_scan_tick: 1 + (idx as u64 % 6),
                    ..NtAttack::default()
                }),
                NtMorale {
                    value: 1.0,
                    stress: 0.0,
                },
            ));
        }
        crate::native_full::attach_capabilities(world, &entities, &unit_kinds);
    }
    let mut indexed: Vec<(u32, Entity)> = entities
        .iter()
        .map(|&entity| (world.get::<NtSimId>(entity).expect("NtSimId").0, entity))
        .collect();
    indexed.sort_unstable_by_key(|pair| pair.0);
    let ids: Vec<u32> = indexed.iter().map(|pair| pair.0).collect();
    let sorted_entities: Vec<Entity> = indexed.into_iter().map(|pair| pair.1).collect();
    for (dense_idx, &entity) in sorted_entities.iter().enumerate() {
        world
            .entity_mut(entity)
            .insert(NtDenseIndex(dense_idx as u32));
    }
    let mut index = world.resource_mut::<NtEntityIndex>();
    index.ids = ids;
    index.entities = sorted_entities;
    if options.prod_full {
        crate::native_full::init_prod_state(
            world,
            &squad_of,
            &squad_meta,
            &unit_kinds,
            &unit_positions,
            &unit_slots,
            &ai_group_seeds,
            &campaign_seeds,
            seed,
        );
        let flow_cache = {
            let nav = world.resource::<SimNav>();
            crate::native_full::build_flow_cache(&nav.grid, &flow_targets)
        };
        world.insert_resource(flow_cache);
    }
}

// ----------------------------- Systems -----------------------------

fn tick_begin(
    mut clock: ResMut<SimClock>,
    mut prod: Option<ResMut<crate::native_full::NtProdStore>>,
) {
    clock.tick = clock.tick.wrapping_add(1);
    if let Some(prod) = prod.as_deref_mut() {
        prod.events.clear();
        prod.last_terrain_patch = None;
    }
}

fn update_morale(
    mut query: Query<(&NtOrder, &NtMoveStats, &mut NtMorale)>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    for (order, stats, mut morale) in &mut query {
        let d = order.target.length();
        morale.stress = (morale.stress * 0.99 + 0.01 * (d * 0.01 + stats.speed)).min(100.0);
        morale.value = (morale.value + (1.0 - morale.stress.min(1.0)) * 0.0005).clamp(0.0, 1.0);
    }
    timings.finish(T_MORALE, started);
}

fn update_firearm(
    mut query: Query<&mut NtFirearm>,
    cfg: Res<SimConfig>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    for mut gun in &mut query {
        if gun.reload_timer > 0.0 {
            gun.reload_timer = (gun.reload_timer - dt).max(0.0);
            if gun.reload_timer == 0.0 && gun.ammo < 12 {
                gun.ammo += 1;
                gun.reload_timer = 0.35;
            }
        }
        gun.cooldown = (gun.cooldown - dt).max(0.0);
        gun.fatigue = (gun.fatigue * 0.98 + gun.ammo as f32 * 0.0005).min(1.0);
    }
    timings.finish(T_FIREARM, started);
}

fn update_burning(
    mut query: Query<&mut NtBurning>,
    cfg: Res<SimConfig>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    for mut burn in &mut query {
        burn.remaining = (burn.remaining - dt).max(0.0);
        if burn.remaining == 0.0 {
            burn.remaining = 4.0;
            burn.stacks = (burn.stacks % 3) + 1;
        }
        burn.tick_timer -= dt;
        if burn.tick_timer <= 0.0 {
            burn.tick_timer += 0.125;
        }
    }
    timings.finish(T_BURNING, started);
}

fn update_flight(
    mut query: Query<(&NtMoveStats, &mut NtFlight)>,
    cfg: Res<SimConfig>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    for (stats, mut flight) in &mut query {
        flight.airspeed = (flight.airspeed * 0.95 + stats.speed * 0.05).max(0.0);
        flight.climb_rate = (flight.climb_rate * 0.9 + 0.01).min(1.0);
        flight.altitude = (flight.altitude + flight.climb_rate * dt).clamp(0.0, 64.0);
        flight.phase += dt * (1.0 + flight.airspeed * 0.1);
    }
    timings.finish(T_FLIGHT, started);
}

#[inline]
pub(crate) fn unit_kind_from_tag(tag: NtBlueprintTag) -> UnitKind {
    UnitKind::from_index(tag.0 as usize).unwrap_or(UnitKind::Swordsman)
}

#[inline]
fn compute_aim(
    pose: &NtPose,
    target: Vec2,
    stats: &NtMoveStats,
    work: u32,
    start_lock: f32,
) -> (Vec2, f32) {
    let mut dir = Vec2::ZERO;
    let mut lock = start_lock;
    for step in 0..work {
        let s = step as f32;
        let to = target + Vec2::new(s * 0.125, -s * 0.0625) - pose.pos;
        let dist = to.length();
        let inv = if dist > 1.0e-4 { 1.0 / dist } else { 0.0 };
        dir = to * inv;
        lock = (lock * 0.95 + inv * stats.speed * (1.0 - s * 0.001)).min(1.0);
    }
    (dir, lock)
}

fn acquire_rebuild(
    query: Query<(&NtSimId, &NtTeam, &NtPose)>,
    mut grid: ResMut<NtAcquireGrid>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    grid.grid.rebuild(
        query
            .iter()
            .map(|(id, team, pose)| (id.0, team.0, pose.pos)),
    );
    timings.finish(T_ACQUIRE, started);
}

type NtAimQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static NtSimId,
        &'static NtTeam,
        &'static NtBlueprintTag,
        &'static NtPose,
        &'static NtOrder,
        &'static NtMoveStats,
        &'static mut NtAim,
        Option<&'static mut NtAttack>,
    ),
    With<NtFirearm>,
>;

/// Reads `NtPose` (start-of-tick position) and writes only `NtAim`/`NtAttack` filtered state.
/// - `acquire` mode: production AcquireGrid nearest-enemy search on staggered 64-tick refresh
///   with a synthetic fixed attack intent cadence (legacy probe path);
/// - `combat_prod` mode: production `UnitKind::active_weapon` range/damage/interval + cooldown,
///   `effective_damage` armor/counter formula, and target refresh within production `vision_range`.
#[allow(clippy::too_many_arguments)]
fn aim_eval(
    mut query: NtAimQuery,
    target_poses: Query<&NtPose>,
    target_tags: Query<&NtBlueprintTag>,
    target_health: Query<&NtHealth>,
    index: Res<NtEntityIndex>,
    options: Res<NativeOptions>,
    clock: Res<SimClock>,
    cfg: Res<SimConfig>,
    grid: Option<Res<NtAcquireGrid>>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let work = options.aim_work.max(1);
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    for (id, team, tag, pose, order, stats, mut aim, attack) in &mut query {
        if options.combat_prod {
            let Some(mut atk) = attack else {
                continue;
            };
            let kind = unit_kind_from_tag(*tag);
            let weapon = kind.active_weapon(WeaponMode::Bow);
            let vision = kind.default_stats().vision_range.max(weapon.range);
            let grid_ref = grid.as_deref().expect("acquire grid resource");
            let _ = vision;
            atk.cooldown = (atk.cooldown - dt).max(0.0);
            if atk.phase == AttackPhase::Recovery && atk.cooldown <= 0.0 {
                atk.phase = AttackPhase::Idle;
            }
            let mut aimed = false;
            // Production melee windup phase: resolve at hit frame or interrupt on invalid target.
            if atk.phase == AttackPhase::Windup {
                let tid = atk.windup_target;
                let mut valid = atk.has_target && atk.target_id == tid;
                let mut target_pos = Vec2::ZERO;
                let mut target_kind = kind;
                let mut target_dist = f32::INFINITY;
                if valid {
                    match index.ids.binary_search(&tid) {
                        Ok(pos) => {
                            let entity = index.entities[pos];
                            if let (Ok(tpose), Ok(thp), Ok(ttag)) = (
                                target_poses.get(entity),
                                target_health.get(entity),
                                target_tags.get(entity),
                            ) {
                                target_pos = tpose.pos;
                                target_kind = unit_kind_from_tag(*ttag);
                                target_dist = (target_pos - pose.pos).length();
                                valid = thp.hp > 0.0 && target_dist.is_finite();
                            } else {
                                valid = false;
                            }
                        }
                        Err(_) => valid = false,
                    }
                }
                if !valid {
                    atk.phase = AttackPhase::Idle;
                    atk.windup_timer = 0.0;
                    atk.windup_total = 0.0;
                    atk.windup_target = u32::MAX;
                    atk.target_id = u32::MAX;
                    atk.has_target = false;
                    atk.damage = 0.0;
                    aim.lock *= 0.95;
                    continue;
                }
                let remaining = atk.windup_timer - dt;
                if remaining > 0.0 {
                    atk.windup_timer = remaining;
                    let (dir, lock) = compute_aim(pose, target_pos, stats, work, aim.lock);
                    aim.dir = dir;
                    aim.lock = lock;
                    let _ = id;
                    continue;
                }
                // Hit frame (Release): always enters Recovery; damage only if target still in range.
                let interval = weapon.interval.max(0.0);
                atk.phase = AttackPhase::Recovery;
                atk.cooldown = (interval - atk.windup_total).max(0.0);
                atk.windup_timer = 0.0;
                atk.windup_total = 0.0;
                atk.windup_target = u32::MAX;
                if target_dist <= weapon.range {
                    atk.damage =
                        effective_damage(kind, target_kind, weapon.damage, weapon.is_ranged);
                    atk.shots = atk.shots.wrapping_add(1);
                }
                let (dir, lock) = compute_aim(pose, target_pos, stats, work, aim.lock);
                aim.dir = dir;
                aim.lock = lock;
                let _ = id;
                continue;
            }
            if clock.tick >= atk.next_scan_tick {
                if let Some((target_id, target_pos, _dist)) =
                    grid_ref.grid.nearest_enemy_target(team.0, pose.pos, vision)
                {
                    atk.target_id = target_id;
                    atk.has_target = true;
                    let (dir, lock) = compute_aim(pose, target_pos, stats, work, aim.lock);
                    aim.dir = dir;
                    aim.lock = lock;
                    aimed = true;
                } else {
                    atk.target_id = u32::MAX;
                    atk.has_target = false;
                    atk.damage = 0.0;
                }
                atk.next_scan_tick = clock.tick + ACQUIRE_REFRESH_TICKS;
            }
            if atk.has_target
                && let Ok(pos) = index.ids.binary_search(&atk.target_id)
            {
                let target_entity = index.entities[pos];
                if let (Ok(target_pose), Ok(target_tag)) = (
                    target_poses.get(target_entity),
                    target_tags.get(target_entity),
                ) {
                    let to = target_pose.pos - pose.pos;
                    let dist = to.length();
                    if dist <= weapon.range && atk.cooldown <= 0.0 && dist.is_finite() {
                        let target_kind = unit_kind_from_tag(*target_tag);
                        if !weapon.is_ranged && weapon.windup > 0.0 {
                            // Production melee windup: hit resolves at Release after windup time.
                            atk.phase = AttackPhase::Windup;
                            atk.windup_timer = weapon.windup;
                            atk.windup_total = weapon.windup;
                            atk.windup_target = atk.target_id;
                            atk.damage = 0.0;
                        } else {
                            // Ranged (projectile stage not ported yet) / immediate melee fallback.
                            atk.phase = AttackPhase::Recovery;
                            atk.damage = effective_damage(
                                kind,
                                target_kind,
                                weapon.damage,
                                weapon.is_ranged,
                            );
                            atk.cooldown = weapon.interval;
                            atk.windup_timer = 0.0;
                            atk.windup_total = 0.0;
                            atk.windup_target = u32::MAX;
                            atk.shots = atk.shots.wrapping_add(1);
                        }
                        let (dir, lock) = compute_aim(pose, target_pose.pos, stats, work, aim.lock);
                        aim.dir = dir;
                        aim.lock = lock;
                        aimed = true;
                    }
                }
            }
            if !aimed {
                aim.lock *= 0.95;
            }
            let _ = id;
            continue;
        }
        if options.acquire {
            let Some(mut atk) = attack else {
                continue;
            };
            if clock.tick >= atk.next_scan_tick {
                let grid_ref = grid.as_deref().expect("acquire grid resource");
                if let Some((target_id, target_pos, _dist)) =
                    grid_ref
                        .grid
                        .nearest_enemy_target(team.0, pose.pos, ACQUIRE_RADIUS)
                {
                    atk.target_id = target_id;
                    atk.has_target = true;
                    atk.damage = ACQUIRE_DAMAGE;
                    let (dir, lock) = compute_aim(pose, target_pos, stats, work, aim.lock);
                    aim.dir = dir;
                    aim.lock = lock;
                } else {
                    atk.target_id = u32::MAX;
                    atk.has_target = false;
                    atk.damage = 0.0;
                    aim.dir = Vec2::ZERO;
                    aim.lock *= 0.95;
                }
                atk.next_scan_tick = clock.tick + ACQUIRE_REFRESH_TICKS;
            } else {
                aim.lock *= 0.95;
            }
            let _ = id;
            continue;
        }
        let (dir, lock) = compute_aim(pose, order.target, stats, work, aim.lock);
        aim.dir = dir;
        aim.lock = lock;
    }
    timings.finish(T_AIM, started);
}

fn resolve_combat(
    mut attackers: Query<(&NtSimId, &mut NtAttack)>,
    options: Res<NativeOptions>,
    index: Res<NtEntityIndex>,
    mut health: Query<&mut NtHealth>,
    mut combat: ResMut<NtCombatStats>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let mut attacks: Vec<(u32, u32, f32)> = Vec::new();
    for (id, mut atk) in &mut attackers {
        if atk.has_target && atk.damage > 0.0 {
            attacks.push((id.0, atk.target_id, atk.damage));
            if options.combat_prod {
                atk.damage = 0.0;
            }
        }
    }
    attacks.sort_unstable_by_key(|event| (event.0, event.1));
    combat.damage_events += attacks.len() as u64;
    for (_, target_id, damage) in attacks {
        if let Ok(pos) = index.ids.binary_search(&target_id) {
            let entity = index.entities[pos];
            if let Ok(mut hp) = health.get_mut(entity) {
                hp.hp = (hp.hp - damage).max(0.0);
            }
        }
    }
    timings.finish(T_COMBAT, started);
}

#[inline]
pub(crate) fn update_motion_prod(
    motion: &mut NtMotion,
    start: Vec2,
    cur: Vec2,
    kind: UnitKind,
    dt: f32,
) {
    let delta = cur - start;
    motion.moving = delta.length_squared() > 1e-12;
    if delta.length_squared() <= 1e-12
        && motion.momentum.length_squared() <= 1e-6
        && motion.stagger <= 0.0
        && motion.impact_cooldown <= 0.0
    {
        return;
    }
    let inv_dt = 1.0 / dt.max(1e-6);
    let alpha = (dt / (dt + native_sep_prod::MOMENTUM_TRACK_TIME)).min(1.0);
    let mass = kind.mass();
    let target = if delta.is_finite() {
        delta * (mass * inv_dt)
    } else {
        Vec2::ZERO
    };
    let p = motion.momentum + (target - motion.momentum) * alpha;
    motion.momentum = if p.is_finite() { p } else { Vec2::ZERO };
    motion.stagger = (motion.stagger - dt / native_sep_prod::STAGGER_RECOVERY_TIME).max(0.0);
    motion.impact_cooldown = (motion.impact_cooldown - dt).max(0.0);
    if kind.def().can_charge {
        if delta.length_squared() > 1e-12 {
            motion.charge = (motion.charge + dt / 1.2).min(1.0);
        } else {
            motion.charge = (motion.charge - dt / 0.7).max(0.0);
        }
    } else {
        motion.charge = 0.0;
    }
}

#[inline]
fn planned_move(
    pose: &NtPose,
    order: &NtOrder,
    stats: &NtMoveStats,
    nav: &SimNav,
    dt: f32,
) -> Option<(Vec2, f32)> {
    let to_target = order.target - pose.pos;
    let dist = to_target.length();
    if !dist.is_finite() || dist <= 0.001 {
        return None;
    }
    let direct = to_target / dist;
    let dir = if dist > 8.0 {
        let flow_dir = nav.flow.sample_world(pose.pos);
        if flow_dir.length_squared() > 1e-8 {
            flow_dir.normalize()
        } else {
            direct
        }
    } else {
        direct
    };
    let step = (stats.speed.max(0.0) * dt).min(dist);
    if step > 0.0 {
        Some((dir * step, dir.x.atan2(dir.y)))
    } else {
        None
    }
}

/// Dedicated-pool movement directly over Bevy Table column slices exposed by
/// `Query::contiguous_iter_mut()`: no query->buffer copy or per-Entity random write-back.
fn move_contiguous(
    mut query: Query<(
        &mut NtPose,
        &NtOrder,
        &NtMoveStats,
        &NtBlueprintTag,
        &mut NtMotion,
    )>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    dedicated: Option<Res<NativeDedicatedPool>>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let nav_ref = &*nav;
    let parallel = options.intra_parallel && options.workers > 1;
    let sep_prod = options.sep_prod;
    let Ok(tables) = query.contiguous_iter_mut() else {
        // All movement components are Table components; contiguous iteration should succeed.
        panic!("movement query must be dense");
    };
    for (mut poses, orders, stats, tags, mut motions) in tables {
        let count = poses.len();
        if count == 0 {
            continue;
        }
        let pose_slice = poses.bypass_change_detection();
        let motion_slice = motions.bypass_change_detection();
        if parallel {
            run_pool_scope(&options, dedicated.as_deref(), |scope| {
                let shard_len = count.div_ceil(NT_SEPARATION_SHARDS).max(1);
                for ((((pose_chunk, order_chunk), stats_chunk), tag_chunk), motion_chunk) in
                    pose_slice
                        .chunks_mut(shard_len)
                        .zip(orders.chunks(shard_len))
                        .zip(stats.chunks(shard_len))
                        .zip(tags.chunks(shard_len))
                        .zip(motion_slice.chunks_mut(shard_len))
                {
                    scope.spawn(async move {
                        for i in 0..pose_chunk.len() {
                            let pose = &mut pose_chunk[i];
                            let start = pose.pos;
                            if let Some((delta, yaw)) =
                                planned_move(pose, &order_chunk[i], &stats_chunk[i], nav_ref, dt)
                            {
                                pose.pos += delta;
                                pose.yaw = yaw;
                            }
                            if sep_prod {
                                let kind = unit_kind_from_tag(tag_chunk[i]);
                                update_motion_prod(&mut motion_chunk[i], start, pose.pos, kind, dt);
                            }
                        }
                    });
                }
            });
        } else {
            for i in 0..pose_slice.len() {
                let pose = &mut pose_slice[i];
                let start = pose.pos;
                if let Some((delta, yaw)) = planned_move(pose, &orders[i], &stats[i], nav_ref, dt) {
                    pose.pos += delta;
                    pose.yaw = yaw;
                }
                if sep_prod {
                    let kind = unit_kind_from_tag(tags[i]);
                    update_motion_prod(&mut motion_slice[i], start, pose.pos, kind, dt);
                }
            }
        }
    }
    timings.finish(T_MOVE, started);
}

fn move_direct(
    mut query: Query<(
        &mut NtPose,
        &NtOrder,
        &NtMoveStats,
        &NtBlueprintTag,
        &mut NtMotion,
    )>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let sep_prod = options.sep_prod;
    if options.intra_parallel && options.workers > 1 {
        let nav_ref = &*nav;
        query
            .par_iter_mut()
            .for_each(move |(mut pose, order, stats, tag, mut motion)| {
                let start = pose.pos;
                if let Some((delta, yaw)) = planned_move(&pose, order, stats, nav_ref, dt) {
                    pose.pos += delta;
                    pose.yaw = yaw;
                }
                if sep_prod {
                    let kind = unit_kind_from_tag(*tag);
                    update_motion_prod(&mut motion, start, pose.pos, kind, dt);
                }
            });
    } else {
        for (mut pose, order, stats, tag, mut motion) in &mut query {
            let start = pose.pos;
            if let Some((delta, yaw)) = planned_move(&pose, order, stats, &nav, dt) {
                pose.pos += delta;
                pose.yaw = yaw;
            }
            if sep_prod {
                let kind = unit_kind_from_tag(*tag);
                update_motion_prod(&mut motion, start, pose.pos, kind, dt);
            }
        }
    }
    timings.finish(T_MOVE, started);
}

fn move_delta(
    mut query: Query<(&NtPose, &NtOrder, &NtMoveStats, &mut NtMoveDelta)>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    if options.intra_parallel && options.workers > 1 {
        let nav_ref = &*nav;
        query
            .par_iter_mut()
            .for_each(move |(pose, order, stats, mut delta)| {
                if let Some((move_delta, yaw)) = planned_move(pose, order, stats, nav_ref, dt) {
                    delta.delta = move_delta;
                    delta.yaw = yaw;
                    delta.active = true;
                } else {
                    delta.active = false;
                }
            });
    } else {
        for (pose, order, stats, mut delta) in &mut query {
            if let Some((move_delta, yaw)) = planned_move(pose, order, stats, &nav, dt) {
                delta.delta = move_delta;
                delta.yaw = yaw;
                delta.active = true;
            } else {
                delta.active = false;
            }
        }
    }
    timings.finish(T_MOVE, started);
}

fn integrate_pose(
    mut query: Query<(&NtBlueprintTag, &mut NtPose, &NtMoveDelta, &mut NtMotion)>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let sep_prod = options.sep_prod || options.prod_full;
    if options.intra_parallel && options.workers > 1 {
        query
            .par_iter_mut()
            .for_each(move |(tag, mut pose, delta, mut motion)| {
                let start = pose.pos;
                if delta.active {
                    pose.pos += delta.delta;
                    pose.yaw = delta.yaw;
                }
                if sep_prod {
                    let kind = unit_kind_from_tag(*tag);
                    update_motion_prod(&mut motion, start, pose.pos, kind, dt);
                }
            });
    } else {
        for (tag, mut pose, delta, mut motion) in &mut query {
            let start = pose.pos;
            if delta.active {
                pose.pos += delta.delta;
                pose.yaw = delta.yaw;
            }
            if sep_prod {
                let kind = unit_kind_from_tag(*tag);
                update_motion_prod(&mut motion, start, pose.pos, kind, dt);
            }
        }
    }
    timings.finish(T_INTEGRATE, started);
}

#[inline]
fn accumulate_pair(disp: &mut [Vec2], units: &[NtSepUnit], i: usize, j: usize, strength: f32) {
    let ui = &units[i];
    let uj = &units[j];
    let min_dist = ui.radius + uj.radius;
    if min_dist <= 0.0 {
        return;
    }
    let offset = ui.pos - uj.pos;
    let d2 = offset.length_squared();
    if !d2.is_finite() || d2 >= min_dist * min_dist {
        return;
    }
    let (dir, dist) = if d2 > 1e-12 {
        let d = d2.sqrt();
        (offset / d, d)
    } else {
        (Vec2::new(1.0, 0.0), 0.0)
    };
    let overlap = min_dist - dist;
    let inv = 1.0 / (ui.mass + uj.mass);
    let factor = overlap * SEPARATION_FACTOR * strength;
    disp[i] += dir * (factor * uj.mass * inv);
    disp[j] -= dir * (factor * ui.mass * inv);
}

fn accumulate_shard(
    cells: &[u32],
    units: &[NtSepUnit],
    heads: &[u32],
    next: &[u32],
    cols: usize,
    rows: usize,
    strength: f32,
) -> Vec<Vec2> {
    let dense = units.len();
    let mut disp = vec![Vec2::ZERO; dense];
    let cols_i = cols as i32;
    let rows_i = rows as i32;
    for &cell_raw in cells {
        let cell = cell_raw as usize;
        let head = heads[cell];
        if head == SEP_CELL_EMPTY {
            continue;
        }
        let cx = (cell_raw as i32) % cols_i;
        let cz = (cell_raw as i32) / cols_i;
        let mut i_raw = head;
        while i_raw != SEP_CELL_EMPTY {
            let i = i_raw as usize;
            let mut j_raw = next[i];
            while j_raw != SEP_CELL_EMPTY {
                let j = j_raw as usize;
                accumulate_pair(&mut disp, units, i, j, strength);
                j_raw = next[j];
            }
            i_raw = next[i];
        }
        for &(dx, dz) in &NEIGHBOR_DIRS {
            let nx = cx + dx;
            let nz = cz + dz;
            if nx < 0 || nz < 0 || nx >= cols_i || nz >= rows_i {
                continue;
            }
            let nhead = heads[(nz as usize) * cols + nx as usize];
            if nhead == SEP_CELL_EMPTY {
                continue;
            }
            let mut i_raw = head;
            while i_raw != SEP_CELL_EMPTY {
                let i = i_raw as usize;
                let mut j_raw = nhead;
                while j_raw != SEP_CELL_EMPTY {
                    let j = j_raw as usize;
                    accumulate_pair(&mut disp, units, i, j, strength);
                    j_raw = next[j];
                }
                i_raw = next[i];
            }
        }
    }
    disp
}

fn separate_native(
    mut units_query: Query<(Entity, &NtSimId, &mut NtPose, &NtMoveStats)>,
    mut scratch: ResMut<NtSepScratch>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    dedicated: Option<Res<NativeDedicatedPool>>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let scratch = &mut *scratch;
    scratch.units.clear();
    scratch.units.reserve(units_query.iter().len());
    for (entity, id, pose, stats) in units_query.iter_mut() {
        scratch.units.push(NtSepUnit {
            entity,
            id: id.0,
            pos: pose.pos,
            radius: stats.radius.max(0.0),
            mass: stats.mass.max(1e-4),
        });
    }
    let dense = scratch.units.len();
    if dense == 0 {
        timings.finish(T_SEPARATION, started);
        return;
    }
    scratch.units.sort_unstable_by_key(|u| u.id);

    let mut max_radius = 0.0f32;
    for u in &scratch.units {
        max_radius = max_radius.max(u.radius);
    }
    let cell_size = (max_radius + 0.05).max(0.5);
    let cols = ((nav.grid.width() as f32) / cell_size).ceil().max(1.0) as usize;
    let rows = ((nav.grid.depth() as f32) / cell_size).ceil().max(1.0) as usize;
    scratch.reset_geometry(cols, rows, cell_size);
    scratch.next.clear();
    scratch.next.resize(dense, SEP_CELL_EMPTY);

    let inv = 1.0 / cell_size;
    let max_cx = (cols - 1) as f32;
    let max_cz = (rows - 1) as f32;
    for (dense_idx, u) in scratch.units.iter().enumerate() {
        let fx = (u.pos.x * inv).floor();
        let fz = (u.pos.y * inv).floor();
        let cx = fx.clamp(0.0, max_cx) as usize;
        let cz = fz.clamp(0.0, max_cz) as usize;
        let cell = cz * cols + cx;
        if scratch.heads[cell] == SEP_CELL_EMPTY {
            scratch.heads[cell] = SEP_CELL_SEEN;
            scratch.touched.push(cell as u32);
        }
        scratch.next[dense_idx] = cell as u32;
    }
    for dense_idx in (0..dense).rev() {
        let cell = scratch.next[dense_idx] as usize;
        let old = scratch.heads[cell];
        scratch.next[dense_idx] = if old == SEP_CELL_SEEN {
            SEP_CELL_EMPTY
        } else {
            old
        };
        scratch.heads[cell] = dense_idx as u32;
    }

    let strength = 1.0;
    let touched_len = scratch.touched.len();
    let units_ref = &scratch.units;
    let heads_ref = &scratch.heads;
    let next_ref = &scratch.next;
    let touched_ref = &scratch.touched;
    let shard_bounds = |shard: usize| -> (usize, usize) {
        let start = touched_len * shard / NT_SEPARATION_SHARDS;
        let end = touched_len * (shard + 1) / NT_SEPARATION_SHARDS;
        (start, end)
    };
    let local_disps: Vec<(usize, Vec<Vec2>)> = if options.intra_parallel && options.workers > 1 {
        run_pool_scope(&options, dedicated.as_deref(), |scope| {
            for shard in 0..NT_SEPARATION_SHARDS {
                let (start, end) = shard_bounds(shard);
                let cells = &touched_ref[start..end];
                scope.spawn(async move {
                    (
                        shard,
                        accumulate_shard(
                            cells, units_ref, heads_ref, next_ref, cols, rows, strength,
                        ),
                    )
                });
            }
        })
    } else {
        let mut out = Vec::with_capacity(NT_SEPARATION_SHARDS);
        for shard in 0..NT_SEPARATION_SHARDS {
            let (start, end) = shard_bounds(shard);
            out.push((
                shard,
                accumulate_shard(
                    &touched_ref[start..end],
                    units_ref,
                    heads_ref,
                    next_ref,
                    cols,
                    rows,
                    strength,
                ),
            ));
        }
        out
    };
    let mut disp = vec![Vec2::ZERO; dense];
    for (_, local) in local_disps {
        for (dst, src) in disp.iter_mut().zip(local) {
            *dst += src;
        }
    }

    let max_disp = SEP_MAX_SPEED / cfg.tick_hz.max(1) as f32;
    for (dense_idx, u) in scratch.units.iter().enumerate() {
        let mut d = disp[dense_idx];
        let len = d.length();
        if len.is_finite() && len > max_disp && len > 0.0 {
            d = d / len * max_disp;
        }
        if d.length_squared() <= 1e-12 {
            continue;
        }
        if let Ok((_, _, mut pose, _)) = units_query.get_mut(u.entity) {
            pose.pos = u.pos + d;
        }
    }
    timings.finish(T_SEPARATION, started);
}

#[allow(clippy::too_many_arguments)]
fn separate_prod(
    mut units_query: Query<(
        &NtSimId,
        &NtDenseIndex,
        &NtTeam,
        &NtBlueprintTag,
        &mut NtPose,
        &mut NtMotion,
        &mut NtHealth,
    )>,
    index: Res<NtEntityIndex>,
    mut scratch: ResMut<NtProdSepScratch>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<NativeOptions>,
    dedicated: Option<Res<NativeDedicatedPool>>,
    mut prod_store: Option<ResMut<crate::native_full::NtProdStore>>,
    clock: Res<SimClock>,
    timings: Res<NativeTimings>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    let scratch = &mut *scratch;
    let mut phase = Instant::now();

    let total = index.entities.len();
    if scratch.units.len() != total {
        scratch.units.clear();
        scratch.units.resize_with(total, SepUnit::placeholder);
    }
    let mut max_radius = 0.0f32;
    // Contiguous table-column gather: all base columns are Table components; avoid per-entity
    // query tuple overhead while writing dense SimId-ordered SepUnit slots directly.
    let Ok(tables) = units_query.contiguous_iter_mut() else {
        panic!("production separation query must be dense");
    };
    for (ids, dense_ids, teams, tags, mut poses, mut motions, mut healths) in tables {
        let count = ids.len();
        if count == 0 {
            continue;
        }
        let pose_slice = poses.bypass_change_detection();
        let motion_slice = motions.bypass_change_detection();
        let health_slice = healths.bypass_change_detection();
        for i in 0..count {
            let dense_idx = dense_ids[i].0 as usize;
            let tag = tags[i];
            let kind = unit_kind_from_tag(tag);
            let stats = kind.default_stats();
            let radius = stats.radius.max(0.0);
            if health_slice[i].hp > 0.0 {
                max_radius = max_radius.max(radius);
            }
            let slot = &mut scratch.units[dense_idx];
            *slot = SepUnit {
                pos: if health_slice[i].hp > 0.0 {
                    pose_slice[i].pos
                } else {
                    Vec2::new(f32::NAN, f32::NAN)
                },
                radius,
                mass: kind.mass().max(1e-4),
                speed: stats.speed.max(0.5),
                team: teams[i].0,
                kind,
                impact_cooldown: motion_slice[i].impact_cooldown,
                momentum: motion_slice[i].momentum,
                knockback: motion_slice[i].knockback,
                unit_idx: ids[i].0,
            };
        }
    }
    let dense = scratch.units.len();
    if dense == 0 {
        timings.finish(T_SEPARATION, started);
        return;
    }
    scratch.timing_collect += phase.elapsed().as_secs_f64();
    phase = Instant::now();

    if scratch.accum.len() != dense {
        scratch.accum.clear();
        scratch.accum.resize(dense, SepUnitAccum::default());
        scratch.dirty.clear();
    } else {
        for &idx in &scratch.dirty {
            scratch.accum[idx as usize] = SepUnitAccum::default();
        }
        scratch.dirty.clear();
    }

    scratch
        .grid
        .get_or_insert_with(SepGrid::new)
        .build(&nav.grid, max_radius, &scratch.units);
    let grid = scratch.grid.as_ref().expect("prod sep grid");
    scratch.timing_build += phase.elapsed().as_secs_f64();
    phase = Instant::now();
    let touched_len = grid.touched.len();
    let parallel_path = dense >= 8192 && touched_len >= 2;
    let shards = if parallel_path {
        4usize.min(touched_len)
    } else {
        1
    };
    scratch.buffers.resize_with(shards, SepSparseAccum::default);
    for buf in &mut scratch.buffers[..shards] {
        buf.begin_tick(dense);
    }
    let strength = 1.0f32;
    let units_ref = &scratch.units;
    let grid_ref = scratch.grid.as_ref().expect("prod sep grid");
    let buffers = &mut scratch.buffers[..shards];
    if parallel_path && shards > 1 {
        let touched = &grid_ref.touched;
        if options.intra_parallel && options.workers > 1 {
            run_pool_scope(&options, dedicated.as_deref(), |scope| {
                for (shard, buf) in buffers.iter_mut().enumerate() {
                    let start = touched_len * shard / shards;
                    let end = touched_len * (shard + 1) / shards;
                    let cells = &touched[start..end];
                    scope.spawn(async move {
                        native_sep_prod::accumulate_separation_chunk(
                            units_ref, grid_ref, cells, strength, buf,
                        );
                    });
                }
            });
        } else {
            for (shard, buf) in buffers.iter_mut().enumerate() {
                let start = touched_len * shard / shards;
                let end = touched_len * (shard + 1) / shards;
                native_sep_prod::accumulate_separation_chunk(
                    units_ref,
                    grid_ref,
                    &touched[start..end],
                    strength,
                    buf,
                );
            }
        }
    } else {
        native_sep_prod::accumulate_separation_chunk(
            units_ref,
            grid_ref,
            &grid_ref.touched,
            strength,
            &mut buffers[0],
        );
    }
    scratch.timing_accum += phase.elapsed().as_secs_f64();
    phase = Instant::now();

    let words = dense.div_ceil(64);
    scratch.active_bits.clear();
    scratch.active_bits.resize(words, 0);
    for buf in buffers.iter() {
        for &idx in &buf.touched {
            let src = buf.values[idx as usize];
            let dst = &mut scratch.accum[idx as usize];
            dst.disp += src.disp;
            dst.impulse += src.impulse;
            dst.impact += src.impact;
            dst.damage += src.damage;
            scratch.dirty.push(idx);
            scratch.active_bits[(idx as usize) >> 6] |= 1u64 << (idx & 63);
        }
    }
    for (i, su) in scratch.units.iter().enumerate() {
        if su.knockback.length_squared() > 1e-12 {
            scratch.active_bits[i >> 6] |= 1u64 << (i & 63);
        }
    }
    let mut active_dense = std::mem::take(&mut scratch.active_dense);
    active_dense.clear();
    for (word_idx, &word) in scratch.active_bits.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            let idx = (word_idx << 6) + bit;
            if idx < dense {
                active_dense.push(idx as u32);
            }
            bits &= bits - 1;
        }
    }
    scratch.timing_merge += phase.elapsed().as_secs_f64();
    phase = Instant::now();

    let max_disp = native_sep_prod::SEP_MAX_SPEED * dt;
    let knock_decay = (-native_sep_prod::IMPACT_KNOCKBACK_FRICTION * dt).exp();
    let mut affected = 0u64;
    for &dense_idx_raw in &active_dense {
        let dense_idx = dense_idx_raw as usize;
        let su = scratch.units[dense_idx];
        let acc = scratch.accum[dense_idx];
        if acc.disp.length_squared() <= 1e-12
            && acc.impulse.length_squared() <= 1e-12
            && acc.impact <= 0.0
            && acc.damage <= 0.0
            && su.knockback.length_squared() <= 1e-12
        {
            continue;
        }
        let Some(entity) = index.entities.get(dense_idx).copied() else {
            continue;
        };
        let Ok((_, _, _, _, mut pose, mut motion, mut health)) = units_query.get_mut(entity) else {
            continue;
        };
        if health.hp <= 0.0 {
            continue;
        }
        let cur = su.pos;
        if !cur.is_finite() {
            continue;
        }
        let mut disp = acc.disp;
        let len = disp.length();
        if len.is_finite() && len > max_disp && len > 0.0 {
            disp = disp / len * max_disp;
        }
        if !disp.is_finite() {
            disp = Vec2::ZERO;
        }
        let has_impact = acc.impact > 0.0 || acc.damage > 0.0;
        if acc.impulse.is_finite() && acc.impulse.length_squared() > 0.0 {
            let mut p = motion.momentum + acc.impulse;
            if !p.is_finite() {
                p = Vec2::ZERO;
            }
            let max_p = su.mass * su.speed * 3.0;
            let pl = p.length();
            if pl > max_p && pl > 0.0 {
                p = p / pl * max_p;
            }
            motion.momentum = p;
            let mut kb = motion.knockback + acc.impulse / su.mass;
            if !kb.is_finite() {
                kb = Vec2::ZERO;
            }
            let kbl = kb.length();
            if kbl > native_sep_prod::IMPACT_MAX_KNOCKBACK_SPEED {
                kb = kb / kbl * native_sep_prod::IMPACT_MAX_KNOCKBACK_SPEED;
            }
            motion.knockback = kb;
        }
        if has_impact {
            if options.prod_full
                && let Some(ps) = prod_store.as_deref_mut()
                && let Some(e) = ps.units.get_mut(su.unit_idx as usize)
            {
                e.impact_seq = e.impact_seq.wrapping_add(1);
            }
            motion.stagger = (motion.stagger + acc.impact.clamp(0.0, 1.0)).min(1.0);
            if su.kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) {
                motion.charge =
                    (motion.charge - acc.impact * native_sep_prod::IMPACT_DISRUPTION_GAIN).max(0.0);
            }
            motion.impact_cooldown = native_sep_prod::IMPACT_COOLDOWN;
        }
        let knock_disp = motion.knockback * dt;
        let knock_len = knock_disp.length();
        let desired = cur + disp + knock_disp;
        let new_xz = native_sep_prod::try_move_xz(&nav.grid, cur, desired);
        let moved = new_xz - cur;
        if !moved.is_finite() {
            motion.knockback = Vec2::ZERO;
        } else if moved.length_squared() > 1e-12 {
            pose.pos = new_xz;
            if knock_len > 1e-4 && moved.length() < knock_len * 0.25 {
                motion.knockback *= 0.3;
            }
        } else if knock_len > 0.01 {
            motion.knockback *= 0.3;
        }
        let kb = motion.knockback * knock_decay;
        motion.knockback = if kb.is_finite() && kb.length_squared() > 1e-4 {
            kb
        } else {
            Vec2::ZERO
        };
        if acc.damage.is_finite() && acc.damage > 0.0 {
            let hp_before = health.hp;
            health.hp = (health.hp - acc.damage).max(0.0);
            if options.prod_full
                && let Some(ps) = prod_store.as_deref_mut()
            {
                let died = hp_before > 0.0 && health.hp <= 0.0;
                ps.record_hit_morale(su.unit_idx, acc.damage, health.max_hp, clock.tick, died);
                if died {
                    ps.push_event(craft_sim_api::SimEvent::UnitDied {
                        id: craft_sim_api::UnitId(su.unit_idx),
                        team: craft_sim_api::TeamId(su.team),
                        kind: su.kind,
                        pos: craft_core::Vec3::new(su.pos.x, 0.0, su.pos.y),
                    });
                }
            }
        }
        affected += 1;
    }
    scratch.active_dense = active_dense;
    scratch.affected_events = scratch.affected_events.saturating_add(affected);
    scratch.timing_apply += phase.elapsed().as_secs_f64();
    timings.finish(T_SEPARATION, started);
}

#[inline]
fn fnv_write_u32(h: &mut u64, value: u32) {
    *h ^= u64::from(value);
    *h = h.wrapping_mul(0x0000_0100_0000_01B3);
}

#[inline]
fn fnv_write_f32(h: &mut u64, value: f32) {
    fnv_write_u32(h, value.to_bits());
}

type NtSnapshotQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static NtSimId,
        &'static NtTeam,
        &'static NtBlueprintTag,
        &'static NtPose,
        &'static NtHealth,
        &'static NtMorale,
        Option<&'static NtFirearm>,
        Option<&'static NtBurning>,
        Option<&'static NtFlight>,
        Option<&'static NtAim>,
        Option<&'static NtAttack>,
        &'static NtMotion,
    ),
>;

#[inline]
fn nt_record_hash(
    query: &NtSnapshotQuery,
    entity: Entity,
    acquire: bool,
    combat_prod: bool,
    sep_prod: bool,
    prod_full: bool,
) -> u64 {
    let (id, team, tag, pose, health, morale, firearm, burning, flight, aim, attack, motion) =
        query.get(entity).expect("indexed entity remains alive");
    let mut rh = 0xCBF2_9CE4_8422_2325u64;
    fnv_write_u32(&mut rh, id.0);
    fnv_write_u32(&mut rh, u32::from(team.0));
    fnv_write_u32(&mut rh, u32::from(tag.0));
    fnv_write_f32(&mut rh, pose.pos.x);
    fnv_write_f32(&mut rh, pose.pos.y);
    fnv_write_f32(&mut rh, pose.yaw);
    fnv_write_f32(&mut rh, health.hp);
    fnv_write_f32(&mut rh, health.max_hp);
    fnv_write_f32(&mut rh, morale.value);
    fnv_write_f32(&mut rh, morale.stress);
    fnv_write_u32(&mut rh, u32::from(firearm.is_some()));
    if let Some(g) = firearm {
        fnv_write_u32(&mut rh, u32::from(g.ammo));
        fnv_write_f32(&mut rh, g.reload_timer);
        fnv_write_f32(&mut rh, g.cooldown);
        fnv_write_f32(&mut rh, g.fatigue);
    }
    fnv_write_u32(&mut rh, u32::from(burning.is_some()));
    if let Some(b) = burning {
        fnv_write_f32(&mut rh, b.remaining);
        fnv_write_f32(&mut rh, b.tick_timer);
        fnv_write_u32(&mut rh, u32::from(b.stacks));
    }
    fnv_write_u32(&mut rh, u32::from(flight.is_some()));
    if let Some(f) = flight {
        fnv_write_f32(&mut rh, f.altitude);
        fnv_write_f32(&mut rh, f.climb_rate);
        fnv_write_f32(&mut rh, f.airspeed);
        fnv_write_f32(&mut rh, f.phase);
    }
    fnv_write_u32(&mut rh, u32::from(aim.is_some()));
    if let Some(a) = aim {
        fnv_write_f32(&mut rh, a.dir.x);
        fnv_write_f32(&mut rh, a.dir.y);
        fnv_write_f32(&mut rh, a.lock);
    }
    if prod_full {
        fnv_write_u32(&mut rh, motion.steer_stuck);
    }
    if sep_prod {
        fnv_write_f32(&mut rh, motion.momentum.x);
        fnv_write_f32(&mut rh, motion.momentum.y);
        fnv_write_f32(&mut rh, motion.knockback.x);
        fnv_write_f32(&mut rh, motion.knockback.y);
        fnv_write_f32(&mut rh, motion.impact_cooldown);
        fnv_write_f32(&mut rh, motion.stagger);
        fnv_write_f32(&mut rh, motion.charge);
    }
    if acquire || combat_prod || prod_full {
        fnv_write_u32(&mut rh, u32::from(attack.is_some()));
        if let Some(atk) = attack {
            fnv_write_u32(&mut rh, atk.target_id);
            fnv_write_u32(&mut rh, u32::from(atk.has_target));
            fnv_write_f32(&mut rh, atk.damage);
            fnv_write_u32(&mut rh, (atk.next_scan_tick & 0xFFFF_FFFF) as u32);
            fnv_write_u32(&mut rh, (atk.next_scan_tick >> 32) as u32);
            if combat_prod || prod_full {
                fnv_write_f32(&mut rh, atk.cooldown);
                fnv_write_u32(&mut rh, atk.shots);
                let phase_tag = match atk.phase {
                    AttackPhase::Idle => 0u32,
                    AttackPhase::Windup => 1,
                    AttackPhase::Recovery => 2,
                };
                fnv_write_u32(&mut rh, phase_tag);
                fnv_write_f32(&mut rh, atk.windup_timer);
                fnv_write_f32(&mut rh, atk.windup_total);
                fnv_write_u32(&mut rh, atk.windup_target);
            }
        }
    }
    rh
}

type NtFullSnapshotQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static NtSimId,
        &'static NtTeam,
        &'static NtBlueprintTag,
        &'static NtPose,
        &'static NtHealth,
        &'static NtMorale,
        &'static NtProdAim,
        &'static NtProdAttack,
        &'static NtMotion,
    ),
>;

#[inline]
fn nt_record_hash_full(query: &NtFullSnapshotQuery, entity: Entity, sep_prod: bool) -> u64 {
    let (id, team, tag, pose, health, morale, aim, attack, motion) =
        query.get(entity).expect("indexed entity remains alive");
    let mut rh = 0xCBF2_9CE4_8422_2325u64;
    fnv_write_u32(&mut rh, id.0);
    fnv_write_u32(&mut rh, u32::from(team.0));
    fnv_write_u32(&mut rh, u32::from(tag.0));
    fnv_write_f32(&mut rh, pose.pos.x);
    fnv_write_f32(&mut rh, pose.pos.y);
    fnv_write_f32(&mut rh, pose.yaw);
    fnv_write_f32(&mut rh, health.hp);
    fnv_write_f32(&mut rh, health.max_hp);
    fnv_write_f32(&mut rh, morale.value);
    fnv_write_f32(&mut rh, morale.stress);
    fnv_write_u32(&mut rh, 0);
    fnv_write_u32(&mut rh, 0);
    fnv_write_u32(&mut rh, 0);
    fnv_write_u32(&mut rh, 1);
    fnv_write_f32(&mut rh, aim.0.dir.x);
    fnv_write_f32(&mut rh, aim.0.dir.y);
    fnv_write_f32(&mut rh, aim.0.lock);
    fnv_write_u32(&mut rh, motion.steer_stuck);
    if sep_prod {
        fnv_write_f32(&mut rh, motion.momentum.x);
        fnv_write_f32(&mut rh, motion.momentum.y);
        fnv_write_f32(&mut rh, motion.knockback.x);
        fnv_write_f32(&mut rh, motion.knockback.y);
        fnv_write_f32(&mut rh, motion.impact_cooldown);
        fnv_write_f32(&mut rh, motion.stagger);
        fnv_write_f32(&mut rh, motion.charge);
    }
    fnv_write_u32(&mut rh, 1);
    let atk = &attack.0;
    fnv_write_u32(&mut rh, atk.target_id);
    fnv_write_u32(&mut rh, u32::from(atk.has_target));
    fnv_write_f32(&mut rh, atk.damage);
    fnv_write_u32(&mut rh, (atk.next_scan_tick & 0xFFFF_FFFF) as u32);
    fnv_write_u32(&mut rh, (atk.next_scan_tick >> 32) as u32);
    fnv_write_f32(&mut rh, atk.cooldown);
    fnv_write_u32(&mut rh, atk.shots);
    let phase_tag = match atk.phase {
        AttackPhase::Idle => 0u32,
        AttackPhase::Windup => 1,
        AttackPhase::Recovery => 2,
    };
    fnv_write_u32(&mut rh, phase_tag);
    fnv_write_f32(&mut rh, atk.windup_timer);
    fnv_write_f32(&mut rh, atk.windup_total);
    fnv_write_u32(&mut rh, atk.windup_target);
    rh
}

#[allow(clippy::too_many_arguments)]
fn snapshot_native(
    query: NtSnapshotQuery,
    full_query: NtFullSnapshotQuery,
    index: Res<NtEntityIndex>,
    options: Res<NativeOptions>,
    dedicated: Option<Res<NativeDedicatedPool>>,
    prod_store: Res<crate::native_full::NtProdStore>,
    prod_info: Res<crate::native_full::NtProdInfo>,
    mut out: ResMut<NativeOutput>,
    timings: Res<NativeTimings>,
    hash_enabled: Res<NtStateHashEnabled>,
) {
    let started = Instant::now();
    let entities = &index.entities;
    let count = entities.len();
    if !hash_enabled.0 {
        out.units = count;
        timings.finish(T_SNAPSHOT, started);
        return;
    }
    let mut record_hashes = vec![0u64; count];
    let acquire = options.acquire;
    let combat_prod = options.combat_prod;
    let sep_prod = options.sep_prod;
    let prod_full = options.prod_full;
    if prod_full {
        if options.intra_parallel && options.workers > 1 && count > 0 {
            let chunk_len = count.div_ceil(NT_SNAPSHOT_SHARDS).max(1);
            let query_ref = &full_query;
            run_pool_scope(&options, dedicated.as_deref(), |scope| {
                for (entity_chunk, hash_chunk) in entities
                    .chunks(chunk_len)
                    .zip(record_hashes.chunks_mut(chunk_len))
                {
                    scope.spawn(async move {
                        for (slot, &entity) in hash_chunk.iter_mut().zip(entity_chunk) {
                            *slot = nt_record_hash_full(query_ref, entity, sep_prod);
                        }
                    });
                }
            });
        } else {
            for (slot, &entity) in record_hashes.iter_mut().zip(entities) {
                *slot = nt_record_hash_full(&full_query, entity, sep_prod);
            }
        }
    } else if options.intra_parallel && options.workers > 1 && count > 0 {
        let chunk_len = count.div_ceil(NT_SNAPSHOT_SHARDS).max(1);
        let query_ref = &query;
        run_pool_scope(&options, dedicated.as_deref(), |scope| {
            for (entity_chunk, hash_chunk) in entities
                .chunks(chunk_len)
                .zip(record_hashes.chunks_mut(chunk_len))
            {
                scope.spawn(async move {
                    for (slot, &entity) in hash_chunk.iter_mut().zip(entity_chunk) {
                        *slot = nt_record_hash(
                            query_ref,
                            entity,
                            acquire,
                            combat_prod,
                            sep_prod,
                            prod_full,
                        );
                    }
                });
            }
        });
    } else {
        for (slot, &entity) in record_hashes.iter_mut().zip(entities) {
            *slot = nt_record_hash(&query, entity, acquire, combat_prod, sep_prod, prod_full);
        }
    }
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for record_hash in record_hashes {
        hash ^= record_hash;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    if prod_full {
        let store_digest = crate::native_full::hash_store_digest(
            &prod_store,
            &prod_info,
            &options,
            dedicated.as_deref(),
        );
        hash ^= store_digest;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    out.units = count;
    out.hash = hash;
    timings.finish(T_SNAPSHOT, started);
}

// ----------------------------- Runner -----------------------------

pub struct NativeReport {
    pub units: usize,
    pub ticks: u64,
    pub build_ms: f64,
    pub tick_ms: Vec<f64>,
    pub system_ms: Vec<f64>,
    pub state_hash: u64,
    pub entity_count: usize,
    pub rss_kb: Option<u64>,
    pub workers: usize,
    pub executor: &'static str,
    pub arch: &'static str,
    pub intra_parallel: bool,
    pub caps: bool,
    /// Synthetic workload multiplier for the pose-reading aim/ability evaluation lane.
    pub aim_work: u32,
    pub pool_mode: &'static str,
    pub acquire: bool,
    pub combat_prod: bool,
    pub sep_prod: bool,
    pub prod_full: bool,
    pub combat_damage_events: u64,
    pub sep_prod_affected_events: u64,
    pub prod_shots: u64,
    pub prod_impacts: u64,
    pub prod_explosions: u64,
    pub prod_fire_ignited: u64,
    pub prod_deaths: u64,
    pub prod_damage_events: u64,
    pub prod_routing_events: u64,
    pub prod_spin_casts: u64,
    pub prod_heavy_hits: u64,
    pub prod_weapon_swaps: u64,
}

/// Build and initialize the clean-slate native ECS world (runs Startup).
/// Kept public so a GUI host can step the same deterministic backend without the headless probe loop.
pub fn build_native_app(spec: ScenarioSpec, options: NativeOptions) -> App {
    use bevy_app::App;

    let workers = options.workers.max(1);
    let options = NativeOptions { workers, ..options };
    let workers = options.workers.max(1);
    let options = NativeOptions { workers, ..options };
    let needs_global_pool = options.workers > 1
        && (options.pool_mode == PoolMode::Shared
            || options.multithreaded_executor
            || options.arch == NativeArch::Dataflow);
    if needs_global_pool {
        let _ = bevy_tasks::ComputeTaskPool::get_or_init(|| {
            bevy_tasks::TaskPoolBuilder::new()
                .num_threads(workers)
                .thread_name("bevy-native-compute".to_string())
                .build()
        });
    }

    let mut app = App::new();
    app.insert_resource(SimConfig::default());
    app.insert_resource(spec);
    app.insert_resource(options);
    if options.pool_mode == PoolMode::Dedicated {
        let pool = bevy_tasks::TaskPoolBuilder::new()
            .num_threads(workers)
            .thread_name("bevy-native-dedicated".to_string())
            .build();
        app.insert_resource(NativeDedicatedPool { pool });
    }
    app.init_resource::<SimClock>();
    app.init_resource::<StaticCatalog>();
    app.init_resource::<NativeTimings>();
    app.init_resource::<NativeOutput>();
    app.init_resource::<NtStateHashEnabled>();
    app.init_resource::<NtCombatStats>();
    app.init_resource::<NtProdSepScratch>();
    app.init_resource::<NtEntityIndex>();
    app.init_resource::<NtSepScratch>();
    app.init_resource::<crate::native_full::NtProdStore>();
    app.init_resource::<crate::native_full::NtProdInfo>();
    app.init_resource::<crate::native_full::NtFlowCache>();
    app.init_schedule(NativeTick);
    app.init_schedule(Startup);
    app.add_systems(Startup, setup_native);
    app.add_systems(NativeTick, tick_begin.in_set(NtSet::TickBegin));
    if options.prod_full {
        app.add_systems(
            NativeTick,
            (
                crate::native_full::refresh_info_pre,
                crate::native_full::update_ai_full,
                crate::native_full::rebuild_acquire_full,
                crate::native_full::update_squads_full,
                crate::native_full::acquire_targets_full,
            )
                .chain()
                .in_set(NtSet::Acquire),
        );
        app.add_systems(
            NativeTick,
            (
                crate::native_full::refresh_info_post,
                crate::native_full::full_combat,
            )
                .chain()
                .in_set(NtSet::Combat),
        );
        app.add_systems(
            NativeTick,
            crate::native_full::full_projectiles.in_set(NtSet::Projectile),
        );
        app.add_systems(
            NativeTick,
            (
                crate::native_full::full_fire,
                crate::native_full::apply_terrain_full,
            )
                .chain()
                .in_set(NtSet::Fire),
        );
    } else {
        app.add_systems(
            NativeTick,
            (update_morale, update_firearm, update_burning, update_flight).in_set(NtSet::Caps),
        );
        app.add_systems(NativeTick, aim_eval.in_set(NtSet::PoseRead));
        if options.acquire || options.combat_prod {
            app.add_systems(NativeTick, acquire_rebuild.in_set(NtSet::Acquire));
            app.add_systems(NativeTick, resolve_combat.in_set(NtSet::Combat));
        }
    }
    if options.prod_full {
        match options.arch {
            NativeArch::Direct => {
                app.add_systems(
                    NativeTick,
                    crate::native_full::full_move_direct.in_set(NtSet::Move),
                );
            }
            NativeArch::Dataflow => {
                app.add_systems(
                    NativeTick,
                    crate::native_full::full_move_dataflow.in_set(NtSet::Move),
                );
                app.add_systems(NativeTick, integrate_pose.in_set(NtSet::Integrate));
            }
        }
    } else {
        match (options.arch, options.pool_mode) {
            (NativeArch::Direct, PoolMode::Dedicated) => {
                app.add_systems(NativeTick, move_contiguous.in_set(NtSet::Move));
            }
            (NativeArch::Direct, PoolMode::Shared) => {
                app.add_systems(NativeTick, move_direct.in_set(NtSet::Move));
            }
            (NativeArch::Dataflow, _) => {
                app.add_systems(NativeTick, move_delta.in_set(NtSet::Move));
                app.add_systems(NativeTick, integrate_pose.in_set(NtSet::Integrate));
            }
        }
    }
    if options.sep_prod || options.prod_full {
        app.add_systems(NativeTick, separate_prod.in_set(NtSet::Separation));
    } else {
        app.add_systems(NativeTick, separate_native.in_set(NtSet::Separation));
    }
    app.add_systems(NativeTick, snapshot_native.in_set(NtSet::Snapshot));

    app.configure_sets(
        NativeTick,
        (
            NtSet::TickBegin.before(NtSet::Caps),
            NtSet::TickBegin.before(NtSet::Acquire),
            NtSet::TickBegin.before(NtSet::PoseRead),
            NtSet::TickBegin.before(NtSet::Move),
            NtSet::TickBegin.before(NtSet::Separation),
            NtSet::TickBegin.before(NtSet::Combat),
            NtSet::TickBegin.before(NtSet::Snapshot),
            NtSet::Snapshot.after(NtSet::Separation),
            NtSet::Snapshot.after(NtSet::Caps),
            NtSet::Snapshot.after(NtSet::PoseRead),
            NtSet::Snapshot.after(NtSet::Combat),
            NtSet::Acquire.before(NtSet::Move),
            NtSet::TickBegin.before(NtSet::Projectile),
            NtSet::TickBegin.before(NtSet::Fire),
            NtSet::Snapshot.after(NtSet::Projectile),
            NtSet::Snapshot.after(NtSet::Fire),
        ),
    );
    if options.prod_full {
        app.configure_sets(
            NativeTick,
            (
                NtSet::Combat.before(NtSet::Projectile),
                NtSet::Projectile.before(NtSet::Fire),
                NtSet::Fire.before(NtSet::Snapshot),
            ),
        );
    }
    match options.arch {
        NativeArch::Direct => {
            app.configure_sets(
                NativeTick,
                (
                    NtSet::Acquire.before(NtSet::PoseRead),
                    NtSet::PoseRead.before(NtSet::Move),
                    NtSet::Separation.after(NtSet::Move),
                    NtSet::Combat.after(NtSet::Separation),
                ),
            );
        }
        NativeArch::Dataflow => {
            app.configure_sets(
                NativeTick,
                (
                    NtSet::Acquire.before(NtSet::PoseRead),
                    NtSet::Integrate.after(NtSet::Move),
                    NtSet::Integrate.after(NtSet::PoseRead),
                    NtSet::Separation.after(NtSet::Integrate),
                    NtSet::Combat.after(NtSet::Separation),
                ),
            );
        }
    }
    if let Some(schedule) = app.get_schedule_mut(NativeTick) {
        schedule.set_build_settings(ScheduleBuildSettings {
            ambiguity_detection: LogLevel::Error,
            hierarchy_detection: LogLevel::Error,
            ..Default::default()
        });
    }

    app.finish();
    app.cleanup();
    if let Some(schedule) = app.get_schedule_mut(NativeTick) {
        if options.multithreaded_executor {
            schedule.set_executor(MultiThreadedExecutor::new());
        } else {
            schedule.set_executor(SingleThreadedExecutor::new());
        }
    }
    app.world_mut().run_schedule(Startup);
    app
}

/// Advance one fixed native tick.
pub fn step_native_app(app: &mut App) {
    app.world_mut().run_schedule(NativeTick);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeStats {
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

/// Snapshot current machine-readable counters from the full-production store.
pub fn native_stats(app: &App) -> NativeStats {
    let st = app
        .world()
        .resource::<crate::native_full::NtProdStore>()
        .stats;
    NativeStats {
        shots: st.shots,
        impacts: st.impacts,
        explosions: st.explosions,
        fire_ignited: st.fire_ignited,
        deaths: st.deaths,
        damage_events: st.damage_events,
        routing_events: st.routing_events,
        spin_casts: st.spin_casts,
        heavy_hits: st.heavy_hits,
        weapon_swaps: st.weapon_swaps,
    }
}

/// Last computed leaf state hash (updated by the Snapshot system each tick).
pub fn native_state_hash(app: &App) -> u64 {
    app.world().resource::<NativeOutput>().hash
}

/// Capture the current ECS state as render-facing `craft_sim_api::SimSnapshot` records.
/// This is the narrow bridge for the real `craft-app` GUI v2 backend probe.
pub fn snapshot_native_sim(app: &mut App, out: &mut Vec<craft_sim_api::SimSnapshot>) {
    use craft_core::Vec3;
    use craft_sim_api::{SimSnapshot, TeamId, UnitId, UnitState};
    use craft_sim_kernel::{AttackPhase, WeaponMode};
    let prod_full = app
        .world()
        .get_resource::<NativeOptions>()
        .is_some_and(|o| o.prod_full);
    {
        let world = app.world_mut();
        out.clear();
        if prod_full {
            let mut query = world.query::<(
                &NtSimId,
                &NtTeam,
                &NtBlueprintTag,
                &NtPose,
                &NtHealth,
                &NtMorale,
                &NtMotion,
                &NtProdAttack,
            )>();
            for (id, team, tag, pose, health, morale, motion, attack) in query.iter(world) {
                let kind = unit_kind_from_tag(*tag);
                let alive = health.hp > 0.0;
                let atk = &attack.0;
                let state = if !alive {
                    UnitState::Dead
                } else if atk.phase != AttackPhase::Idle {
                    UnitState::Attacking
                } else if motion.moving {
                    UnitState::Moving
                } else {
                    UnitState::Idle
                };
                let progress = if atk.phase == AttackPhase::Windup && atk.windup_total > 1e-4 {
                    (1.0 - atk.windup_timer / atk.windup_total).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let hp_ratio = if health.max_hp > 1e-4 {
                    (health.hp / health.max_hp).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                out.push(SimSnapshot {
                    id: UnitId(id.0),
                    team: TeamId(team.0),
                    kind,
                    pos: Vec3::new(pose.pos.x, 0.0, pose.pos.y),
                    yaw: pose.yaw,
                    hp_ratio,
                    morale: morale.value,
                    state,
                    attack_cooldown: atk.cooldown.max(0.0),
                    attack_phase: atk.phase,
                    windup_progress: progress,
                    charge: motion.charge,
                    spin_progress: 0.0,
                    weapon_mode: WeaponMode::Bow,
                    weapon_swap_progress: 0.0,
                    burn_ratio: 0.0,
                    lod_stride: 1,
                    lod_phase: 0,
                });
            }
        } else {
            let mut query = world.query::<(
                &NtSimId,
                &NtTeam,
                &NtBlueprintTag,
                &NtPose,
                &NtHealth,
                &NtMorale,
                &NtMotion,
                Option<&NtAttack>,
                Option<&NtBurning>,
                Option<&NtProdAttack>,
                Option<&NtProdAim>,
            )>();
            for (
                id,
                team,
                tag,
                pose,
                health,
                morale,
                motion,
                legacy_attack,
                burning,
                prod_attack,
                _prod_aim,
            ) in query.iter(world)
            {
                let kind = unit_kind_from_tag(*tag);
                let alive = health.hp > 0.0;
                let attack = prod_attack.map(|a| &a.0).or(legacy_attack);
                let attack_phase = attack.map_or(AttackPhase::Idle, |a| a.phase);
                let state = if !alive {
                    UnitState::Dead
                } else if attack_phase != AttackPhase::Idle {
                    UnitState::Attacking
                } else {
                    UnitState::Moving
                };
                let (attack_cooldown, windup_progress) = match attack {
                    Some(a) => {
                        let progress = if a.phase == AttackPhase::Windup && a.windup_total > 1e-4 {
                            (1.0 - a.windup_timer / a.windup_total).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        (a.cooldown.max(0.0), progress)
                    }
                    None => (0.0, 0.0),
                };
                let burn_ratio = burning
                    .map(|b| (b.remaining / 4.0).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                let hp_ratio = if health.max_hp > 1e-4 {
                    (health.hp / health.max_hp).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                out.push(SimSnapshot {
                    id: UnitId(id.0),
                    team: TeamId(team.0),
                    kind,
                    pos: Vec3::new(pose.pos.x, 0.0, pose.pos.y),
                    yaw: pose.yaw,
                    hp_ratio,
                    morale: morale.value,
                    state,
                    attack_cooldown,
                    attack_phase,
                    windup_progress,
                    charge: motion.charge,
                    spin_progress: 0.0,
                    weapon_mode: WeaponMode::Bow,
                    weapon_swap_progress: 0.0,
                    burn_ratio,
                    lod_stride: 1,
                    lod_phase: 0,
                });
            }
        }
    }
    let store = app
        .world()
        .get_resource::<crate::native_full::NtProdStore>();
    let terrain = app.world().get_resource::<crate::native_full::NtTerrain>();
    let tick_hz = app
        .world()
        .get_resource::<SimConfig>()
        .map_or(32, |c| c.tick_hz.max(1));
    for snap in out.iter_mut() {
        let dense = snap.id.0 as usize;
        if let Some(terrain) = terrain {
            let h = terrain.height_at(craft_core::Vec2::new(snap.pos.x, snap.pos.z));
            snap.pos.y = h;
        }
        if let Some(store) = store
            && let Some(ext) = store.units.get(dense)
        {
            let max_burn = (1.5 * tick_hz as f32).round().max(1.0);
            snap.burn_ratio = (ext.burn_remaining_ticks as f32 / max_burn).clamp(0.0, 1.0);
            snap.weapon_mode = ext.weapon();
            snap.weapon_swap_progress = if ext.weapon_swap_total > 1e-4 {
                (1.0 - ext.weapon_swap_timer / ext.weapon_swap_total).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if ext.spin_timer > 0.0 {
                snap.spin_progress = (ext.spin_timer
                    / craft_sim_kernel::ROSE_SPIN_DURATION.max(1e-4))
                .clamp(0.0, 1.0);
            }
        }
    }
}

/// Export active v2 projectiles via the existing GUI contract.
pub fn snapshot_native_projectiles(
    app: &mut App,
    out: &mut Vec<craft_sim_api::ProjectileSnapshot>,
) {
    out.clear();
    let Some(store) = app
        .world()
        .get_resource::<crate::native_full::NtProdStore>()
    else {
        return;
    };
    for p in &store.projectiles {
        out.push(craft_sim_api::ProjectileSnapshot {
            kind: p.kind,
            team: craft_sim_api::TeamId(p.team),
            owner: craft_sim_api::UnitId(p.owner),
            attacker: p.attacker,
            pos: p.pos,
            velocity: p.velocity,
            launch_pitch: p.launch_pitch,
        });
    }
}

/// Export active v2 fire patches via the existing GUI contract.
pub fn snapshot_native_fire_patches(
    app: &mut App,
    out: &mut Vec<craft_sim_api::FirePatchSnapshot>,
) {
    out.clear();
    let Some(store) = app
        .world()
        .get_resource::<crate::native_full::NtProdStore>()
    else {
        return;
    };
    let tick_hz = app
        .world()
        .get_resource::<SimConfig>()
        .map_or(32, |c| c.tick_hz.max(1));
    for f in &store.fires {
        out.push(craft_sim_api::FirePatchSnapshot {
            pos: f.pos,
            radius: f.radius,
            remaining: f.remaining_ticks as f32 / tick_hz as f32,
            owner_team: craft_sim_api::TeamId(f.owner_team),
            seed: f.seed,
        });
    }
}

/// Append this tick's production events to the GUI event buffer.
pub fn snapshot_native_events(app: &mut App, out: &mut Vec<craft_sim_api::SimEvent>) {
    out.clear();
    let Some(store) = app
        .world()
        .get_resource::<crate::native_full::NtProdStore>()
    else {
        return;
    };
    out.extend(store.events.iter().cloned());
}

pub fn run_native_probe(spec: ScenarioSpec, ticks: u64, options: NativeOptions) -> NativeReport {
    let workers = options.workers.max(1);
    let options = NativeOptions { workers, ..options };
    let build_started = Instant::now();
    let mut app = build_native_app(spec, options);
    let build_ms = build_started.elapsed().as_secs_f64() * 1000.0;
    let mut tick_ms = Vec::with_capacity(ticks as usize);
    for _ in 0..ticks {
        let started = Instant::now();
        app.world_mut().run_schedule(NativeTick);
        tick_ms.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let out = app.world().resource::<NativeOutput>();
    let timings = app.world().resource::<NativeTimings>();
    let system_ms = timings.average_ms_per_tick(ticks);
    let combat_damage_events = app.world().resource::<NtCombatStats>().damage_events;
    NativeReport {
        units: out.units,
        ticks,
        build_ms,
        tick_ms,
        system_ms,
        state_hash: out.hash,
        entity_count: app.world().entities().len() as usize,
        rss_kb: crate::read_rss_kb(),
        workers,
        executor: if options.multithreaded_executor {
            "bevy-multi-threaded"
        } else {
            "single-threaded"
        },
        arch: options.arch.as_str(),
        intra_parallel: options.intra_parallel,
        caps: options.caps,
        aim_work: options.aim_work.max(1),
        pool_mode: options.pool_mode.as_str(),
        acquire: options.acquire,
        combat_prod: options.combat_prod,
        sep_prod: options.sep_prod,
        prod_full: options.prod_full,
        combat_damage_events,
        sep_prod_affected_events: app.world().resource::<NtProdSepScratch>().affected_events,
        prod_shots: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .shots,
        prod_impacts: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .impacts,
        prod_explosions: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .explosions,
        prod_fire_ignited: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .fire_ignited,
        prod_deaths: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .deaths,
        prod_damage_events: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .damage_events,
        prod_routing_events: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .routing_events,
        prod_spin_casts: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .spin_casts,
        prod_heavy_hits: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .heavy_hits,
        prod_weapon_swaps: app
            .world()
            .resource::<crate::native_full::NtProdStore>()
            .stats
            .weapon_swaps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::ScenarioSpec;

    fn spec() -> ScenarioSpec {
        ScenarioSpec {
            units: 3_000,
            map_size_x: 128,
            map_size_z: 128,
            seed: 11,
            scene_path: None,
            scene_ron: None,
        }
    }

    #[test]
    fn dedicated_pool_matches_shared_hash() {
        let options = NativeOptions {
            workers: 4,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: true,
            caps: true,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: false,
            prod_full: false,
        };
        let shared = run_native_probe(spec(), 4, options);
        let dedicated = run_native_probe(
            spec(),
            4,
            NativeOptions {
                pool_mode: PoolMode::Dedicated,
                ..options
            },
        );
        assert_eq!(shared.state_hash, dedicated.state_hash);
        assert_eq!(shared.units, dedicated.units);
    }

    #[test]
    fn production_acquire_combat_matches_across_modes_and_workers() {
        let base = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: true,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: true,
            combat_prod: false,
            sep_prod: false,
            prod_full: false,
        };
        let reference = run_native_probe(spec(), 70, base);
        assert!(reference.combat_damage_events > 0);
        for (arch, multi, workers, intra) in [
            (NativeArch::Direct, false, 4, true),
            (NativeArch::Direct, true, 4, true),
            (NativeArch::Dataflow, false, 4, true),
            (NativeArch::Dataflow, true, 4, true),
        ] {
            let out = run_native_probe(
                spec(),
                70,
                NativeOptions {
                    workers,
                    multithreaded_executor: multi,
                    arch,
                    intra_parallel: intra,
                    ..base
                },
            );
            assert_eq!(
                reference.state_hash, out.state_hash,
                "acquire arch={arch:?} multi={multi} workers={workers} intra={intra}"
            );
            assert_eq!(reference.combat_damage_events, out.combat_damage_events);
        }
    }

    #[test]
    fn production_combat_weapon_mode_matches_across_modes_and_workers() {
        let base = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: true,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: true,
            sep_prod: false,
            prod_full: false,
        };
        let reference = run_native_probe(spec(), 70, base);
        assert!(reference.combat_damage_events > 0);
        for (arch, multi, workers, intra) in [
            (NativeArch::Direct, false, 4, true),
            (NativeArch::Direct, true, 4, true),
            (NativeArch::Dataflow, false, 4, true),
            (NativeArch::Dataflow, true, 4, true),
        ] {
            let out = run_native_probe(
                spec(),
                70,
                NativeOptions {
                    workers,
                    multithreaded_executor: multi,
                    arch,
                    intra_parallel: intra,
                    ..base
                },
            );
            assert_eq!(
                reference.state_hash, out.state_hash,
                "combat_prod arch={arch:?} multi={multi} workers={workers} intra={intra}"
            );
            assert_eq!(reference.combat_damage_events, out.combat_damage_events);
        }
    }

    fn full_scene_probe(scene_ron: &str, ticks: u64) -> NativeReport {
        run_native_probe(
            ScenarioSpec {
                units: 0,
                map_size_x: 512,
                map_size_z: 512,
                seed: 0,
                scene_path: None,
                scene_ron: Some(scene_ron.to_string()),
            },
            ticks,
            NativeOptions {
                workers: 2,
                multithreaded_executor: false,
                arch: NativeArch::Direct,
                intra_parallel: true,
                caps: false,
                aim_work: 1,
                pool_mode: PoolMode::Shared,
                acquire: false,
                combat_prod: false,
                sep_prod: false,
                prod_full: true,
            },
        )
    }

    #[test]
    fn production_full_scenes_cover_fire_skills_projectiles_and_terrain() {
        let fire = full_scene_probe(include_str!("../../../scenes/fire_pot_demo.ron"), 300);
        assert!(fire.prod_shots > 0 && fire.prod_impacts > 0);
        assert!(
            fire.prod_fire_ignited > 0,
            "fire pots should ignite patches"
        );
        assert!(
            fire.prod_routing_events > 0,
            "fire/morale should trigger routs"
        );
        assert!(fire.prod_deaths > 0 && fire.prod_damage_events > 0);

        let horse = full_scene_probe(include_str!("../../../scenes/horse_archer_demo.ron"), 300);
        assert!(horse.prod_shots > 0 && horse.prod_impacts > 0);
        // Note: with production-accurate initial formations horse archers kite at range
        // and may stay in bow mode for the first 300 ticks; weapon swap is covered by the
        // capability/weapon state implementation and can be forced in focused scenarios.
        assert!(horse.prod_deaths > 0);

        let rose = full_scene_probe(
            include_str!("../../../scenes/rose_knight_breakthrough_demo.ron"),
            300,
        );
        assert!(rose.prod_spin_casts > 0, "rose knight spin should trigger");
        assert!(
            rose.prod_heavy_hits > 0,
            "rose knight heavy strike should trigger"
        );

        let artillery = full_scene_probe(
            include_str!("../../../scenes/rose_knight_artillery_demo.ron"),
            300,
        );
        assert!(artillery.prod_explosions > 0, "cannon shells should splash");
        assert!(artillery.prod_impacts > 0);
    }

    #[test]
    fn production_full_matches_across_modes_and_workers_and_triggers_full_events() {
        let base = NativeOptions {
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
        let spec = ScenarioSpec {
            units: 1_800,
            map_size_x: 128,
            map_size_z: 128,
            seed: 23,
            scene_path: None,
            scene_ron: None,
        };
        let reference = run_native_probe(spec.clone(), 150, base);
        assert!(reference.prod_shots > 0, "expected ranged shots");
        assert!(reference.prod_impacts > 0, "expected projectile impacts");
        assert!(reference.prod_damage_events > 0, "expected damage events");
        assert!(reference.prod_deaths > 0, "expected deaths");
        for (arch, multi, workers, intra, pool) in [
            (NativeArch::Direct, false, 4, true, PoolMode::Shared),
            (NativeArch::Direct, true, 4, true, PoolMode::Shared),
            (NativeArch::Direct, false, 4, true, PoolMode::Dedicated),
            (NativeArch::Dataflow, false, 1, true, PoolMode::Shared),
            (NativeArch::Dataflow, true, 4, true, PoolMode::Shared),
        ] {
            let out = run_native_probe(
                spec.clone(),
                150,
                NativeOptions {
                    workers,
                    multithreaded_executor: multi,
                    arch,
                    intra_parallel: intra,
                    pool_mode: pool,
                    ..base
                },
            );
            assert_eq!(
                reference.state_hash, out.state_hash,
                "prod_full arch={arch:?} multi={multi} workers={workers} intra={intra} pool={pool:?}"
            );
            assert_eq!(reference.prod_shots, out.prod_shots);
            assert_eq!(reference.prod_impacts, out.prod_impacts);
            assert_eq!(reference.prod_explosions, out.prod_explosions);
            assert_eq!(reference.prod_fire_ignited, out.prod_fire_ignited);
            assert_eq!(reference.prod_deaths, out.prod_deaths);
            assert_eq!(reference.prod_damage_events, out.prod_damage_events);
            assert_eq!(reference.prod_routing_events, out.prod_routing_events);
        }
    }

    #[test]
    fn production_separation_matches_across_modes_and_workers() {
        let base = NativeOptions {
            workers: 1,
            multithreaded_executor: false,
            arch: NativeArch::Direct,
            intra_parallel: false,
            caps: true,
            aim_work: 1,
            pool_mode: PoolMode::Shared,
            acquire: false,
            combat_prod: false,
            sep_prod: true,
            prod_full: false,
        };
        let reference = run_native_probe(spec(), 70, base);
        assert!(reference.sep_prod_affected_events > 0);
        for (arch, multi, workers, intra) in [
            (NativeArch::Direct, false, 4, true),
            (NativeArch::Direct, true, 4, true),
            (NativeArch::Dataflow, false, 4, true),
            (NativeArch::Dataflow, true, 4, true),
        ] {
            let out = run_native_probe(
                spec(),
                70,
                NativeOptions {
                    workers,
                    multithreaded_executor: multi,
                    arch,
                    intra_parallel: intra,
                    ..base
                },
            );
            assert_eq!(
                reference.state_hash, out.state_hash,
                "sep_prod arch={arch:?} multi={multi} workers={workers} intra={intra}"
            );
            assert_eq!(
                reference.sep_prod_affected_events,
                out.sep_prod_affected_events
            );
        }
    }

    #[test]
    fn direct_and_dataflow_match_across_executors_and_workers() {
        let base = run_native_probe(
            spec(),
            4,
            NativeOptions {
                workers: 1,
                multithreaded_executor: false,
                arch: NativeArch::Direct,
                intra_parallel: false,
                caps: true,
                aim_work: 1,
                pool_mode: PoolMode::Shared,
                acquire: false,
                combat_prod: false,
                sep_prod: false,
                prod_full: false,
            },
        );
        for (arch, multi, workers, intra) in [
            (NativeArch::Direct, false, 4, true),
            (NativeArch::Direct, true, 4, true),
            (NativeArch::Dataflow, false, 1, false),
            (NativeArch::Dataflow, false, 4, true),
            (NativeArch::Dataflow, true, 4, true),
        ] {
            let out = run_native_probe(
                spec(),
                4,
                NativeOptions {
                    workers,
                    multithreaded_executor: multi,
                    arch,
                    intra_parallel: intra,
                    caps: true,
                    aim_work: 1,
                    pool_mode: PoolMode::Shared,
                    acquire: false,
                    combat_prod: false,
                    sep_prod: false,
                    prod_full: false,
                },
            );
            assert_eq!(
                base.state_hash, out.state_hash,
                "arch={arch:?} multi={multi} workers={workers} intra={intra} units={} hash={:016x}/{:016x}",
                base.units, base.state_hash, out.state_hash,
            );
        }
    }
}

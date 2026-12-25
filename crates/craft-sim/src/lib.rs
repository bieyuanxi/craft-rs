//! 权威模拟：单位、小队、阵型、移动/群体碰撞、战斗、弹道、事件与快照。
//!
//! 契约要点：
//! - 固定步长 `tick`；渲染层只读快照，不反向修改状态。
//! - 仅使用内部确定性 RNG 与按 id 升序遍历，保证同种子同平台可复现。
//! - 禁止 O(n²) 全量遍历：邻域/索敌/命中通过 `craft-spatial::SpatialHash` 查询。
//! - 移动由 `craft-nav::{NavGrid, FlowField}` 引导，单位之间使用质量加权分离。
//! - 地形交互通过 `craft_core::TerrainQuery`（地表高度、体素射线），不直接依赖体素 crate。

mod acquire;
mod ai;
mod capability;
mod combat;
mod fire;
mod formation;
mod movement;
mod order;
mod parallel;
mod projectile;
mod separation;
mod snapshot;
mod stage_profile;
mod tuning;
mod unit;
mod util;
mod world;

pub use ai::{AiStats, BattleGroupId, CampaignOrders, default_group_role};
use ai::{BattleGroup, CampaignRuntime};
pub use craft_sim_kernel::{
    ActiveWeapon, AttackEnvelope, AttackPhase, CounterRule, GroupRole, HeavyStrikeDef,
    MeleeWeaponDef, ProjectileKind, ROSE_SPIN_DURATION, SkirmisherDef, SpecialAbilityDef,
    SpinAttackDef, UNIT_DEFS, UnitActionDef, UnitArchetype, UnitDef, UnitKind, UnitStats,
    UnitTraits, WeaponMode, effective_damage, typical_launch_pitch,
};
pub use order::{Formation, Order, Stance};
pub use craft_sim_api::{
    FirePatchSnapshot, ProjectileSnapshot, SimConfig, SimEvent, SimSlotCounts, SimSnapshot,
    TeamStats, TerrainPatch, UnitState,
};
pub use stage_profile::StageDurations;

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use acquire::AcquireGrid;
use craft_core::{Rng, TerrainQuery, Vec2, Vec3};
pub use craft_core::{SquadId, TeamId, UnitId};
use craft_nav::{FlowField, NavGrid};
use craft_spatial::SpatialHash;

use capability::{BurningState, HorseArcherState, RoseKnightState};
use craft_sim_kernel::{
    apply_spread, apply_spread_with_speed, launch_pitch, solve_high_arc_velocity,
    solve_launch_velocity,
};
use fire::FirePatch;
use formation::formation_offsets;
use movement::{FlowCacheMap, FlowPrefetch, MoveShardOut, NavReach};
use parallel::StagePool;
use projectile::Projectile;
use separation::{SepGrid, SepSparseAccum, SepUnit, SepUnitAccum};
use unit::{Squad, Unit, UnitHotColumns};

// ---------------------------------------------------------------------------
// 公开常量
// ---------------------------------------------------------------------------

/// 默认确定性种子（未显式提供 seed 的 `SimWorld::new` 与内置演示场景共用）。
pub const DEFAULT_SIM_SEED: u64 = 0x00C0_FFEE_5EED_1234;

/// 权威模拟世界。
pub struct SimWorld {
    nav_grid: NavGrid,
    reach: NavReach,
    config: SimConfig,
    units: Vec<Unit>,
    squads: Vec<Squad>,
    teams: BTreeMap<TeamId, TeamStats>,
    projectiles: Vec<Projectile>,
    /// 活跃地面火场（按创建顺序，最多 `config.max_fire_patches` 个）。
    fire_patches: Vec<FirePatch>,
    /// 火场视觉种子计数。
    fire_patch_seq: u32,
    /// 当前处于灼烧状态的单位下标（升序，仅遍历灼烧单位而不影响既有场景热路径）。
    burning_units: Vec<u32>,
    /// 灼烧状态稀疏表（仅灼烧单位有表项；遍历顺序由 burning_units 升序决定）。
    burning_states: HashMap<u32, BurningState>,
    /// 玫瑰骑士专属技能计时稀疏表（普通单位不占任何空间）。
    rose_states: HashMap<u32, RoseKnightState>,
    /// 弓骑兵双武器/骑射状态稀疏表（普通单位不占任何空间）。
    horse_archer_states: HashMap<u32, HorseArcherState>,
    /// 避让目标稀疏表（仅存在避让记录的单位有表项，普通单位热路径仅做布尔早退）。
    avoid_targets: HashMap<u32, Vec<(UnitId, u64)>>,
    events: Vec<SimEvent>,
    /// 按目标单元缓存流场；set_nav_grid 时清空。
    flow_cache: FlowCacheMap,
    /// 流场投机预取状态（独立 staging，不参与模拟状态/哈希）。
    flow_prefetch: FlowPrefetch,
    spatial: SpatialHash,
    /// 粗粒度索敌分区索引（与细粒度碰撞哈希分离）。
    acquire_grid: AcquireGrid,
    seed: u64,
    alive_unit_count: usize,
    tick_index: u64,
    /// 复用缓冲：分离/碰撞累积结果。
    sep_accum: Vec<SepUnitAccum>,
    /// 复用缓冲：分离阶段各逻辑分片的稀疏累积结果（与物理 worker 数无关）。
    sep_buffers: Vec<SepSparseAccum>,
    /// 复用缓冲：上一 tick 写入过 sep_accum 的稠密下标（下一 tick 仅重置这些槽位）。
    sep_accum_dirty: Vec<u32>,
    /// 本 tick 需要进入分离 apply 的活跃稠密下标位图（含累积槽位与击退非零单位）。
    sep_active_bits: Vec<u64>,
    /// 活跃稠密下标（升序）复用缓冲。
    sep_active_dense: Vec<u32>,
    /// 快照构建阶段记录击退非零的稠密下标（apply 活跃集合的一部分）。
    sep_knockback_dense: Vec<u32>,
    /// 阶段并行固定工作池（局部线程池 + 确定性分片原语，首次并行时惰性初始化）。
    stage_pool: StagePool,
    /// 复用缓冲：移动阶段各逻辑分片的输出与工作状态（与物理 worker 数无关）。
    move_shards: Vec<MoveShardOut>,
    /// 复用缓冲：移动阶段并行预提交的流场单元（异常回退时撤销）。
    move_inserted_cells: Vec<(i32, i32)>,
    /// 按 UnitId 连续的阵营分段（用于移动阶段按阵营块调度；数量变化时重建）。
    movement_team_blocks: Vec<(usize, usize)>,
    movement_team_blocks_len: usize,
    /// 复用缓冲：分离稠密网格。
    sep_grid: SepGrid,
    /// 复用缓冲：分离阶段紧凑单位快照（按存活单位升序）。
    sep_units: Vec<SepUnit>,
    /// 快照中的最大单位半径（网格重建复用）。
    sep_max_radius: f32,
    /// 本步分离网格是否与当前单位位置一致（供弹丸命中复用，避免重建空间哈希）。
    sep_grid_valid: bool,
    /// 弹丸/火场查询时分离网格的残余位移余量（0 表示网格与当前位置一致）。
    sep_query_slack: f32,
    /// 独立单位（不属于任何小队）下标列表，用于避免常规单位校验的全量扫描。
    solo_units: Vec<u32>,
    /// 复用缓冲：空间查询结果。
    scratch_ids: Vec<u32>,
    /// 本步剩余可同步计算的流场预算。
    flow_budget: u32,
    /// 最近一次流场目标点 → 可通行目标单元缓存（同部署/同小队连续单位命中）。
    goal_cell_cache: Option<(u64, (i32, i32))>,
    /// 战斗群列表（由分层 AI 管理；空表示未启用分层 AI）。
    battle_groups: Vec<BattleGroup>,
    /// 阵营战役目标运行时状态（按 TeamId 升序）。
    campaigns: BTreeMap<TeamId, CampaignRuntime>,
    /// 分层 AI 性能统计。
    ai_stats: AiStats,
    /// 是否记录单步分阶段耗时（默认关闭，避免影响正常模拟热路径）。
    stage_profiling: bool,
    /// 开启分阶段计时后累计的每步耗时样本。
    stage_samples: Vec<StageDurations>,
    /// 复用缓冲：战斗阶段并行扫描得到的活跃单位下标分片（按 UnitId 升序处理）。
    combat_active_shards: Vec<Vec<u32>>,
    /// 单位热列（SoA 迁移基础）：位置/阵营/存活/半径/击退紧凑列，与 `units` 同步维护。
    hot_units: UnitHotColumns,
    /// 单位独立随机流（稀疏移动出 Unit，降低 Unit 扫描步长）。
    unit_rng: Vec<Rng>,
    /// 单位独立指令（稀疏列；小队单位通常为 None，降低 Unit 扫描步长）。
    unit_orders: Vec<Option<Order>>,
    /// 单位阵型站位偏移（权威列，由阵型/指令更新）。
    unit_slot_offsets: Vec<Vec2>,
}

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
mod ballistic;
pub mod command_lab;
mod combat;
mod fire;
mod formation;
mod movement;
mod order;
mod projectile;
mod separation;
mod snapshot;
mod stage_profile;
mod unit;
mod unit_def;
mod util;
mod world;

use ai::{BattleGroup, CampaignRuntime};
pub use ai::{AiStats, BattleGroupId, CampaignOrders, GroupRole, default_group_role};
pub use order::{Formation, Order, Stance, UnitState};
pub use projectile::ProjectileKind;
pub use snapshot::{
    FirePatchSnapshot, ProjectileSnapshot, SimConfig, SimEvent, SimSlotCounts, SimSnapshot,
    TeamStats,
};
pub use stage_profile::StageDurations;
pub use unit::{
    ActiveWeapon, AttackPhase, UnitKind, UnitStats, WeaponMode, effective_damage,
    typical_launch_pitch,
};
pub use unit_def::{
    AttackEnvelope, CounterRule, HeavyStrikeDef, MeleeWeaponDef, SkirmisherDef, SpecialAbilityDef,
    SpinAttackDef, UNIT_DEFS, UnitActionDef, UnitArchetype, UnitDef, UnitTraits,
};

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use acquire::AcquireGrid;
use craft_core::{Rng, TerrainQuery, Vec2, Vec3};
pub use craft_core::{SquadId, TeamId, UnitId};
use craft_nav::{FlowField, NavGrid};
use craft_spatial::SpatialHash;

use ballistic::{
    apply_spread, apply_spread_with_speed, launch_pitch, solve_high_arc_velocity,
    solve_launch_velocity,
};
use formation::formation_offsets;
use movement::{FlowCacheMap, NavReach};
use fire::FirePatch;
use projectile::Projectile;
use separation::{SepGrid, SepUnit, SepUnitAccum};
use unit::{Squad, Unit};

// ---------------------------------------------------------------------------
// 内部常量
// ---------------------------------------------------------------------------

/// 眼位/弹丸发射高度（相对脚底，m）。
const EYE_HEIGHT: f32 = 1.2;
/// 单位受弹高度（脚底以上，m）。
const UNIT_HIT_HEIGHT: f32 = 2.0;
/// 朝向平滑转速（rad/s）。
const TURN_RATE: f32 = 10.0;
/// 默认确定性种子（未显式提供 seed 的 `SimWorld::new` 与内置演示场景共用）。
pub const DEFAULT_SIM_SEED: u64 = 0x00C0_FFEE_5EED_1234;
/// 火场与灼烧参数（秒口径，内部按 tick_hz 换算为整数 tick 保证确定性）。
const FIRE_PATCH_SECONDS: f32 = 4.0;
const FIRE_PATCH_REFRESH_SECONDS: f32 = 0.125;
const FIRE_BURN_LINGER_SECONDS: f32 = 1.5;
const FIRE_BURN_TICK_SECONDS: f32 = 0.5;
const FIRE_PATCH_RADIUS: f32 = 2.8;
const FIRE_IMPACT_RADIUS: f32 = 1.5;
const FIRE_IMPACT_DAMAGE: f32 = 6.0;
const FIRE_BURN_DAMAGE: f32 = 4.0;
const FIRE_BURN_MORALE: f32 = 0.008;
const FIRE_VERTICAL_TOLERANCE: f32 = 2.0;
/// 骑兵/弓骑兵灼烧士气伤害倍率（仅士气，不改伤害）。
const MOUNTED_FIRE_MORALE_MULT: f32 = 1.5;
/// 空间哈希单元格尺寸。
const HASH_CELL_SIZE: f32 = 4.0;
/// 流场缓存上限（超出时整体清空，保持确定性）。
const MAX_FLOW_CACHE: usize = 256;
/// 每步最多同步计算的流场数量（防止大量受阻单位同帧触发整图流场重算尖峰）。
const FLOW_COMPUTE_BUDGET_PER_TICK: u32 = 1;
/// 分离冲量系数（避免过冲/抖动）。
const SEPARATION_FACTOR: f32 = 0.5;
/// 每 tick 分离位移上限对应的速度（m/s，即 `SEP_MAX_SPEED * dt`）。
const SEP_MAX_SPEED: f32 = 4.0;
/// 冲锋速度倍率。
const CHARGE_SPEED_MULT: f32 = 1.4;
/// 冲锋指令抵达判定半径（m）：一旦进入即持久化，避免抵达后在追击/返回间来回切换。
const CHARGE_ARRIVE_RADIUS: f32 = 0.5;
/// 移动到达判定 epsilon。
const ARRIVE_EPS: f32 = 1e-3;
/// 距离目标点该范围内直接朝阵型槽位/终点收敛，不再采样流场。
const DIRECT_NEAR: f32 = 2.0;
/// 单兵自动索敌刷新间隔（tick，按单位 id 错峰；32Hz 下约 0.19s）。
const ACQUIRE_STRIDE: u64 = 6;
/// 小队共享目标刷新间隔（tick，按小队 id 错峰；32Hz 下约 0.41s）。
const SQUAD_ACQUIRE_STRIDE: u64 = 13;
/// 成员对共享目标的 LOS 周期抽查间隔（tick，按单位 id 错峰；32Hz 下约 1s）。
const MEMBER_LOS_CHECK_STRIDE: u64 = 32;
/// 弹丸单子步最大位移（m）。
const MAX_SUBSTEP_DIST: f32 = 0.5;
/// 弹丸单 tick 最大子步数。
const MAX_SUBSTEPS: usize = 32;
/// 弹丸命中查询包围盒扩展量（覆盖最大单位半径）。
const HIT_QUERY_MARGIN: f32 = 1.0;
/// 地形视线起点/终点容差。
const LOS_TOLERANCE: f32 = 1e-3;
/// 视线命中点距目标小于该值视为到达目标而非遮挡。
const LOS_TARGET_EPS: f32 = 0.05;
/// 近战阻挡检查高度（相对脚底，低于 1m 矮墙）。
const MELEE_SIGHT_HEIGHT: f32 = 0.6;
/// 连续被阻挡达到该 tick 数后触发重规划/放弃目标（32Hz 下约 1s）。
const STUCK_LIMIT: u32 = 32;
/// 骑射后撤连续受阻达到该 tick 数后停止后撤并原地迎战（32Hz 下 0.25s）。
const SKIRMISH_STUCK_LIMIT: u32 = 8;
/// 不可达目标的避免有效期（tick，32Hz 下约 10 秒，过期后可重试）。
const UNREACHABLE_AVOID_TICKS: u64 = 320;
/// LOS 受阻目标的避免有效期（tick，32Hz 下约 2 秒，过期后重新校验）。
const LOS_AVOID_TICKS: u64 = 64;
/// 溅射伤害允许的最大垂直落差（m）。
const SPLASH_VERTICAL_TOLERANCE: f32 = 2.0;
/// 每个单位最多记录的目标避免项。
const MAX_AVOID_TARGETS: usize = 16;
/// 只有达到该规模的小队才会因士气崩溃进入溃逃（避免小分队刚接战即溃散）。
const MIN_ROUT_SQUAD_SIZE: u32 = 8;
/// 士气崩溃进入溃逃的阈值。
const MORALE_ROUT_THRESHOLD: f32 = 0.30;
/// 重整后的士气值。
const MORALE_RALLY_VALUE: f32 = 0.55;
/// 溃逃后脱离伤害的冷静时间（tick，32Hz 下 3 秒）达到后重整。
const ROUT_CALM_TICKS: u32 = 96;
/// 溃逃移动速度倍率。
const ROUT_SPEED_MULT: f32 = 1.15;
/// 骑兵冲锋：连续移动积累到满冲锋值所需秒数。
const CAVALRY_CHARGE_BUILD_TIME: f32 = 1.2;
/// 骑兵冲锋：停止移动后冲锋值衰减到 0 的秒数。
const CAVALRY_CHARGE_DECAY_TIME: f32 = 0.7;
/// 骑兵冲锋：满冲锋时的移动速度加成（+35%）。
const CAVALRY_CHARGE_SPEED_BONUS: f32 = 0.35;
/// 骑兵冲锋：满冲锋时的近战伤害加成（+100%，即 2 倍伤害）。
const CAVALRY_CHARGE_DAMAGE_BONUS: f32 = 1.0;
/// 高抛长箭速度伤害系数下限（最低初速兜底，仍保留基础伤害的 70%）。
const LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN: f32 = 0.70;
/// 高抛长箭速度伤害系数上限（高处下射/速度散布上限封顶）。
const LONG_ARROW_SPEED_DAMAGE_FACTOR_MAX: f32 = 1.25;
/// 动量跟踪时间常数（秒）：动量随实际位移建立/衰减的平滑时间。
const MOMENTUM_TRACK_TIME: f32 = 0.2;
/// 动量碰撞：判定为撞击所需的最小法向接近速度（m/s），低于该值仅做几何分离。
const IMPACT_MIN_CLOSING: f32 = 0.8;
/// 动量碰撞：恢复系数（0 完全非弹性，1 完全弹性）。
const IMPACT_RESTITUTION: f32 = 0.15;
/// 动量碰撞：撞击伤害系数（按冲量 × 对方质量占比换算）。
const IMPACT_DAMAGE_COEF: f32 = 3.2;
/// 动量碰撞：撞击伤害折算的士气冲击系数（撞散阵型的士气震撼，控制在轻量级）。
const IMPACT_MORALE_COEF: f32 = 0.0006;
/// 动量碰撞：冲锋值/冲势消耗倍率（按撞击导致的速度损失比例放大）。
const IMPACT_DISRUPTION_GAIN: f32 = 4.0;
/// 动量碰撞：击退速度上限（m/s）。
const IMPACT_MAX_KNOCKBACK_SPEED: f32 = 6.0;
/// 动量碰撞：击退速度衰减摩擦（1/s）。
const IMPACT_KNOCKBACK_FRICTION: f32 = 6.0;
/// 动量碰撞：同一单位的再次撞击冷却（秒），避免持续接触时每 tick 重复结算。
const IMPACT_COOLDOWN: f32 = 0.45;
/// 失调恢复时间（秒，从满失调恢复到 0）。
const STAGGER_RECOVERY_TIME: f32 = 0.8;
/// 失调对移动速度的最大削减比例（满失调时保留 20% 移速）。
const STAGGER_SPEED_SLOW: f32 = 0.8;
/// 骑兵冲撞：压入身体接触所需的最低冲锋值。
const PRESS_CHARGE_MIN: f32 = 0.3;
/// 冲撞：失调高于该值时暂停压入接触（先停下交战或恢复）。
const PRESS_STAGGER_LIMIT: f32 = 0.3;
/// 溃逃远离最近敌人的距离（m）。
const ROUT_FLEE_DISTANCE: f32 = 80.0;
/// 溃逃中重新选择撤离方向的间隔（tick，32Hz 下 2 秒），避免在敌群中来回折返。
const ROUT_RETARGET_TICKS: u64 = 64;
/// 炮兵/爆炸对周围单位的士气冲击。
const ARTILLERY_MORALE_SHOCK: f32 = 0.03;
/// 侧翼/背后受击的额外士气伤害。
const FLANK_MORALE_DAMAGE: f32 = 0.01;
/// 到达目标后主动清剿的局部搜索半径（m）：范围内可达敌人直接追歼，否则前往集结点。
const CLEANUP_ENGAGE_RADIUS: f32 = 64.0;
/// 清剿目标保持上限（m）：目标逃离过远即放弃并重新搜索/集结，避免跨图无限追逐。
const CLEANUP_LEASH_RADIUS: f32 = CLEANUP_ENGAGE_RADIUS * 2.0;
/// 追击流场目标量化的单元块边长（格）：移动中的敌人共享同一块流场，
/// 避免目标每跨一格就触发整图流场重算。
const PURSUIT_FLOW_BLOCK_CELLS: i32 = 8;
/// 仅在距离超过该值时才使用量化流场目标（近距离直接转向/滑步足够）。
const PURSUIT_FLOW_QUANTIZE_DISTANCE: f32 = 12.0;
/// 模拟 LOD L1 简化更新步长（tick）：每 2 tick 更新一次，移动/冷却按 2×dt 补偿。
const LOD_L1_STRIDE: u8 = 2;
/// 模拟 LOD L2 低频更新步长（tick）：每 4 tick 更新一次，移动按 4×dt 补偿。
const LOD_L2_STRIDE: u8 = 4;
/// 模拟 LOD 配额随伤亡/增援周期重平衡间隔（tick，32Hz 下 5 秒）。
const LOD_REBALANCE_TICKS: u64 = 160;
/// 并行分离固定线程数（与机器核数无关，保证不同环境结果一致）。
const SEP_PARALLEL_WORKERS: usize = 4;
/// 并行分离触发的最小存活单位数（低于该值顺序计算更省）。
const SEP_PARALLEL_MIN_ALIVE: usize = 8192;
/// 玫瑰骑士「旋转大剑」技能持续时间（秒）。
pub const ROSE_SPIN_DURATION: f32 = 0.65;
/// 玫瑰骑士「旋转大剑」技能冷却（秒，自触发起算）。
pub const ROSE_SPIN_COOLDOWN: f32 = 6.0;
/// 玫瑰骑士「旋转大剑」触发与伤害半径（m）。
pub const ROSE_SPIN_RADIUS: f32 = 3.6;
/// 玫瑰骑士「旋转大剑」伤害倍率（相对普通攻击）。
pub const ROSE_SPIN_DAMAGE_MULT: f32 = 1.5;
/// 玫瑰骑士「旋转大剑」径向击退速度（m/s）。
pub const ROSE_SPIN_KNOCKBACK: f32 = 3.2;
/// 玫瑰骑士「旋转大剑」附加失调值。
pub const ROSE_SPIN_STAGGER: f32 = 0.35;
/// 玫瑰骑士「旋转大剑」每次命中造成的额外士气冲击。
pub const ROSE_SPIN_MORALE_SHOCK: f32 = 0.05;
/// 玫瑰骑士「玫瑰重斩」技能冷却（秒）。
pub const ROSE_HEAVY_COOLDOWN: f32 = 4.5;
/// 玫瑰骑士「玫瑰重斩」伤害倍率。
pub const ROSE_HEAVY_DAMAGE_MULT: f32 = 2.0;
/// 玫瑰骑士「玫瑰重斩」附加失调值。
pub const ROSE_HEAVY_STAGGER: f32 = 0.4;
/// 玫瑰骑士「玫瑰重斩」附加士气冲击。
pub const ROSE_HEAVY_MORALE_SHOCK: f32 = 0.08;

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
    events: Vec<SimEvent>,
    /// 按目标单元缓存流场；set_nav_grid 时清空。
    flow_cache: FlowCacheMap,
    spatial: SpatialHash,
    /// 粗粒度索敌分区索引（与细粒度碰撞哈希分离）。
    acquire_grid: AcquireGrid,
    seed: u64,
    alive_unit_count: usize,
    tick_index: u64,
    /// 复用缓冲：分离/碰撞累积结果。
    sep_accum: Vec<SepUnitAccum>,
    /// 复用缓冲：并行分离各 worker 的本地累积结果。
    sep_buffers: Vec<Vec<SepUnitAccum>>,
    /// 复用缓冲：分离稠密网格。
    sep_grid: SepGrid,
    /// 复用缓冲：分离阶段紧凑单位快照（按存活单位升序）。
    sep_units: Vec<SepUnit>,
    /// 快照中的最大单位半径（网格重建复用）。
    sep_max_radius: f32,
    /// 本步分离网格是否与当前单位位置一致（供弹丸命中复用，避免重建空间哈希）。
    sep_grid_valid: bool,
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
}

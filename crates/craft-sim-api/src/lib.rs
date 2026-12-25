//! Shared pure simulation API contract: render-facing snapshots, events, config and state enums.
//! Depends only on craft-core + craft-sim-kernel (no ECS/world/render/winit).

use craft_core::{IVec3, Vec3};
pub use craft_core::{SquadId, TeamId, UnitId};
use craft_sim_kernel::{AttackPhase, ProjectileKind, UnitKind, WeaponMode};

/// 单位模拟状态（表现层动画/测距语义使用）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnitState {
    Idle,
    Moving,
    Attacking,
    Routing,
    Dead,
}

impl UnitState {
    /// 稳定状态哈希 tag。
    #[inline]
    pub fn tag(self) -> u8 {
        match self {
            UnitState::Idle => 0,
            UnitState::Moving => 1,
            UnitState::Attacking => 2,
            UnitState::Routing => 3,
            UnitState::Dead => 4,
        }
    }
}

/// 权威模拟快照：仅包含模拟状态与必要的 LOD 元数据，不包含表现层平滑/动画计时。
///
/// 表现层（craft-app 的投影层）基于本快照历史做跨 tick 插值，并从投射物快照推导瞄准角等提示。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimSnapshot {
    pub id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    /// 脚底中心世界坐标（Y 为地表高度），权威模拟位置。
    pub pos: Vec3,
    /// 水平朝向弧度：前向 = (sin(yaw), 0, cos(yaw))。
    pub yaw: f32,
    pub hp_ratio: f32,
    /// 士气（0..=1，独立单位为 1）。
    pub morale: f32,
    pub state: UnitState,
    /// 攻击冷却剩余秒数（权威玩法计时，供投影层推导攻击动画进度）。
    pub attack_cooldown: f32,
    /// 普通攻击阶段（Idle / Windup / Recovery）。
    pub attack_phase: AttackPhase,
    /// 近战前摇进度（0..=1；仅 Windup 阶段有效，其他阶段为 0）。
    pub windup_progress: f32,
    /// 冲锋值（0..=1，权威玩法状态，同时供投影层生成表现提示）。
    pub charge: f32,
    /// 玫瑰骑士旋转大剑技能进度（0..=1；未在旋转时为 0），供表现层播放旋转大剑动作。
    pub spin_progress: f32,
    /// 当前武器模式（弓/短剑；单武器单位恒为默认 Bow）。
    pub weapon_mode: WeaponMode,
    /// 换武器过渡进度（0..=1；未换武器为 0）。
    pub weapon_swap_progress: f32,
    /// 灼烧剩余时间比例（0..=1；未灼烧为 0）。
    pub burn_ratio: f32,
    /// 模拟 LOD 更新步长（1/2/4）与错峰相位，供表现层投影平滑。
    pub lod_stride: u8,
    pub lod_phase: u8,
}

/// 渲染快照：投射物。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileSnapshot {
    pub kind: ProjectileKind,
    pub team: TeamId,
    /// 发射者单位 id 与兵种（供投影层关联瞄准角提示与调试）。
    pub owner: UnitId,
    pub attacker: UnitKind,
    pub pos: Vec3,
    pub velocity: Vec3,
    /// 发射瞬间的权威俯仰角（弧度，向上为正，向下为负；已包含散布扰动后的实际方向）。
    /// 投影层直接使用该值，避免从飞行中的速度反推时丢失下射符号。
    pub launch_pitch: f32,
}

/// 渲染快照：地面火场。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FirePatchSnapshot {
    pub pos: Vec3,
    pub radius: f32,
    /// 剩余燃烧时间（秒）。
    pub remaining: f32,
    pub owner_team: TeamId,
    /// 确定性视觉种子（不参与伤害结算）。
    pub seed: u32,
}

/// 一步模拟产生的权威地形变更补丁（主线程渲染副本只按补丁移除方块）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerrainPatch {
    /// 产生该补丁的模拟 tick。
    pub tick: u64,
    /// 应用后的地形版本号（严格递增）。
    pub version: u64,
    /// 本步被移除的方块坐标（按 `(x, y, z)` 升序）。
    pub removed_blocks: Vec<IVec3>,
    /// 应用补丁后权威世界的实心方块总数（用于检测渲染副本漂移）。
    pub solid_count: usize,
}

/// 模拟向玩法/表现层发出的事件。
#[derive(Clone, Debug, PartialEq)]
pub enum SimEvent {
    UnitDied {
        id: UnitId,
        team: TeamId,
        kind: UnitKind,
        pos: Vec3,
    },
    Impact {
        pos: Vec3,
        kind: ProjectileKind,
    },
    Explosion {
        pos: Vec3,
        radius: f32,
    },
    /// 火油罐落地生成火场事件（不伴随地形爆炸）。
    FireIgnited {
        pos: Vec3,
        radius: f32,
    },
    /// 单位开火事件：携带发射者与权威发射俯仰角（含符号）。
    /// 用于覆盖弹丸在发射同一 tick 即命中/销毁、未出现在投射物快照中的场景。
    Shot {
        owner: UnitId,
        launch_pitch: f32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TeamStats {
    pub initial: usize,
    pub alive: usize,
    pub casualties: usize,
}

/// 模拟内部实体容器规模快照（浸泡测试泄漏检测）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimSlotCounts {
    pub unit_slots: usize,
    pub squad_slots: usize,
    pub projectile_slots: usize,
    pub flow_cache_entries: usize,
}

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub tick_hz: u32,
    pub gravity: f32,
    /// 群体分离强度系数。
    pub separation_strength: f32,
    /// 投射物最大存活时间（秒）。
    pub max_projectile_time: f32,
    /// 模拟 LOD L0 精细更新单位配额（默认不限制，保持单测/小场景全量精细）。
    pub l0_quota: u32,
    /// 模拟 LOD L1 简化更新单位配额（在 L0 之外，按小队粒度分配）。
    pub l1_quota: u32,
    /// 火场是否伤害友军与释放者自身（默认 false，仅伤害敌方）。
    pub fire_friendly_fire: bool,
    /// 同时存在的火场上限（超限丢弃新火场，仍结算初始爆燃）。
    pub max_fire_patches: usize,
    /// 阶段并行物理 worker 数（`Some(1/2/4/8)` 显式配置；`None` 时读取环境变量
    /// `CRAFT_SIM_WORKERS`，未设置则按可用并行度自适应：大场景（≥128Ki 单位槽位）最多 8
    /// （GUI 窗口为渲染/主线程预留 CPU，默认最多 6），小场景保守上限 4，探测失败回退 4）。
    /// 仅影响物理线程调度，不影响模拟结果与 state_hash。
    pub parallel_workers: Option<usize>,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            tick_hz: craft_core::DEFAULT_TICK_HZ,
            gravity: 9.8,
            separation_strength: 1.0,
            max_projectile_time: 12.0,
            l0_quota: u32::MAX,
            l1_quota: u32::MAX,
            fire_friendly_fire: false,
            max_fire_patches: 256,
            parallel_workers: None,
        }
    }
}

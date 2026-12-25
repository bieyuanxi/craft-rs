//! ECS v3 模拟组件定义（Phase 0 骨架）。
//!
//! 组件按访问模式而非“状态名”拆分：
//! - 所有普通单位共享的稳定热组件进入默认 Table 存储，保持单一热 archetype；
//! - 稀有/能力状态使用 `SparseSet`，动态增删不破坏热 Table 布局；
//! - 高频状态（Idle/Moving/Attacking/Routing）使用组件字段，不做 marker 组件切换。

use bevy_ecs::prelude::*;
use craft_core::{SquadId, TeamId, UnitId, Vec2, Vec3};
use craft_sim_api::UnitState;
use craft_sim_kernel::{AttackPhase, UnitKind, WeaponMode};

use crate::orders::{OrderMode, Stance};

/// 稳定身份与只读基础属性；`kind` 仅作为数据/表现 tag，逻辑优先使用能力组件。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct SimIdentity {
    pub sim_id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    pub radius: f32,
    pub speed: f32,
}

/// 权威位置与朝向。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct SimPose {
    pub pos: Vec3,
    pub yaw: f32,
}

/// 运动/冲量/冲锋热状态。
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct SimMotion {
    pub momentum: Vec2,
    pub knockback: Vec2,
    pub stagger: f32,
    pub charge: f32,
    /// 连续受阻 tick 数（用于卡死检测/诊断，移动成功或到达后清零）。
    pub stuck_ticks: u32,
}

/// 指令/目标/状态机；状态使用枚举字段，避免每 tick 切换 marker archetype。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct SimOrderState {
    pub state: UnitState,
    pub order_target: Option<Vec2>,
    /// 预计算共享流场槽位（由场景目标格映射到 `SimNav::flows`）。
    pub flow_slot: u16,
    /// 单位在所属小队阵型中的局部槽位偏移（XZ，随小队共享目标平移）。
    pub slot_offset: Vec2,
    pub target: Option<UnitId>,
    pub squad: Option<SquadId>,
    pub manual_order: bool,
    /// 当前姿态（HoldFire 禁攻、Defensive 限索敌半径、Aggressive 全视野追击）。
    pub stance: Stance,
    /// 当前行为指令模式（与 order_target/charge 语义解耦）。
    pub order_mode: OrderMode,
}

impl Default for SimOrderState {
    fn default() -> Self {
        Self {
            state: UnitState::Idle,
            order_target: None,
            flow_slot: 0,
            slot_offset: Vec2::ZERO,
            target: None,
            squad: None,
            manual_order: false,
            stance: Stance::Aggressive,
            order_mode: OrderMode::Auto,
        }
    }
}

/// 生命值；最大生命/武器数值查静态目录，不复制到每单位组件。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct SimHealth {
    pub hp: f32,
}

/// 普通攻击前摇/冷却状态。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct SimCombat {
    pub attack_cooldown: f32,
    pub attack_phase: AttackPhase,
    pub windup_timer: f32,
    pub windup_total: f32,
    pub windup_target: Option<UnitId>,
    /// 射程内但视线被地形遮挡的连续 tick 数；达到阈值后登记临时避让。
    pub blocked_ticks: u32,
}

impl Default for SimCombat {
    fn default() -> Self {
        Self {
            attack_cooldown: 0.0,
            attack_phase: AttackPhase::Idle,
            windup_timer: 0.0,
            windup_total: 0.0,
            windup_target: None,
            blocked_ticks: 0,
        }
    }
}

/// 模拟 LOD 更新步长（1/2/4）与错峰相位。
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimLod {
    pub stride: u8,
    pub phase: u8,
}

impl Default for SimLod {
    fn default() -> Self {
        Self {
            stride: 1,
            phase: 0,
        }
    }
}

/// 火场灼烧状态（稀有组件，SparseSet）。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
#[component(storage = "SparseSet")]
pub struct Burning {
    /// 剩余燃烧时间（秒，便于表现/调试；内部判定使用整数 tick 计数）。
    pub remaining: f32,
    /// 剩余燃烧比例（0..=1，按余烬时长归一）。
    pub burn_ratio: f32,
    /// 距离下一次灼烧跳伤的 tick 数（0 表示本 tick 跳伤）。
    pub tick_timer: u32,
    /// 剩余燃烧 tick 数。
    pub ticks_remaining: u32,
    /// 施加灼烧的兵种（用于 effective_damage 克制/护甲结算）。
    pub attacker: UnitKind,
}

/// 玫瑰骑士旋转大剑/重斩技能状态（稀有组件，SparseSet）。
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
#[component(storage = "SparseSet")]
pub struct RoseKnightSkill {
    /// 旋转大剑进度（0..=1，仅旋转中非零；展示用）。
    pub spin_progress: f32,
    /// 玫瑰重斩是否就绪（heavy_cooldown <= 0）。
    pub heavy_strike_ready: bool,
    /// 旋转大剑剩余持续时间（秒；>0 时跳过普通攻击）。
    pub spin_timer: f32,
    /// 旋转大剑冷却剩余（秒）。
    pub spin_cooldown: f32,
    /// 玫瑰重斩冷却剩余（秒）。
    pub heavy_cooldown: f32,
}

/// 弓骑兵双武器/骑射状态（稀有组件，SparseSet）。
#[derive(Component, Clone, Copy, Debug, PartialEq)]
#[component(storage = "SparseSet")]
pub struct HorseArcherState {
    /// 当前武器模式（弓/短剑）。
    pub weapon_mode: WeaponMode,
    /// 换武器进度（0..=1，展示用）。
    pub weapon_swap_progress: f32,
    /// 换武器锁定剩余时间（秒；>0 时不能攻击）。
    pub weapon_swap_timer: f32,
    /// 本次换武器锁定总时长（秒）。
    pub weapon_swap_total: f32,
    /// 最近威胁缓存（骑射风筝用）。
    pub kite_target: Option<UnitId>,
    /// 下次刷新威胁缓存的 tick。
    pub next_threat_refresh: u64,
    /// 风筝后撤滞回状态：进入 kite_start 开启，退到 kite_stop 或受阻解除。
    pub kite_retreating: bool,
    /// 后撤受阻（贴边/无位移）标记。
    pub kite_blocked: bool,
    /// 风筝锚点（未后撤时随当前位置更新，限制最大后撤距离）。
    pub kite_anchor: Vec2,
}

impl Default for HorseArcherState {
    fn default() -> Self {
        Self {
            weapon_mode: WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            weapon_swap_timer: 0.0,
            weapon_swap_total: 0.0,
            kite_target: None,
            next_threat_refresh: 0,
            kite_retreating: false,
            kite_blocked: false,
            kite_anchor: Vec2::ZERO,
        }
    }
}

impl HorseArcherState {
    pub fn new(unit_id: UnitId, pos: Vec2) -> Self {
        Self {
            next_threat_refresh: u64::from(unit_id.0).wrapping_add(7) % 4,
            kite_anchor: pos,
            ..Self::default()
        }
    }
}

/// 部分选中/单兵 AttackTarget 显式目标标记（稀有组件，SparseSet）。
/// Acquire 后置校验系统据此锁定目标，目标失效时清除单兵覆盖并回到 Auto。
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
#[component(storage = "SparseSet")]
pub struct ManualAttackTarget {
    pub target: UnitId,
}

/// 避让/风筝等临时单兵覆盖（稀有组件，SparseSet）。
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
#[component(storage = "SparseSet")]
pub struct SkirmisherState {
    pub avoid_target: Option<UnitId>,
    pub avoid_until_tick: u64,
}

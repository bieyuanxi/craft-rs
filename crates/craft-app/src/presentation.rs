//! 表现层共享快照类型：由模拟权威快照投影生成，仅被窗口渲染/动作回归台/worker 消费。

use craft_core::{TeamId, UnitId, Vec3};
use craft_sim::{UnitKind, UnitState, WeaponMode};

/// 渲染快照：单位（由 `snapshot_projection` 根据权威 `SimSnapshot` 历史生成）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitSnapshot {
    pub id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    /// 脚底中心世界坐标（Y 为地表高度）；LOD 降频单位已由投影层跨 tick 平滑。
    pub pos: Vec3,
    /// 水平朝向弧度：前向 = (sin(yaw), 0, cos(yaw))。
    pub yaw: f32,
    pub hp_ratio: f32,
    /// 士气（0..=1，独立单位为 1）。
    pub morale: f32,
    pub state: UnitState,
    /// 距上次攻击经过的秒数（仅用于表现层攻击动作；冷却结束/未攻击时为 +∞）。
    pub attack_elapsed: f32,
    /// 骑兵/长矛兵冲锋值（0..=1；其他兵种恒为 0），用于表现层冲锋前倾/压枪姿态。
    pub charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正；未发射/近战为 0）。
    pub aim_pitch: f32,
    /// 玫瑰骑士旋转大剑技能进度（0..=1；未在旋转时为 0）。
    pub spin_progress: f32,
    /// 当前武器模式（双武器单位：弓/短剑；其余单位恒为默认 Bow）。
    pub weapon_mode: WeaponMode,
    /// 换武器过渡进度（0..=1；未换武器为 0）。
    pub weapon_swap_progress: f32,
    /// 灼烧剩余比例（0..=1；未灼烧为 0）。
    pub burn_ratio: f32,
}

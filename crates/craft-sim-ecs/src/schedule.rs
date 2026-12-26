//! 固定 tick 的显式模拟 Schedule 与阶段集合。

use bevy_ecs::schedule::{ScheduleLabel, SystemSet};

/// 权威模拟固定步长 Schedule；由调用方显式 `world.run_schedule(SimTick)` 推进。
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SimTick;

/// 与当前主线阶段对应的显式阶段链；插件只通过 SystemSet 挂载。
#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SimSet {
    TickBegin,
    AiDecision,
    ValidateTargets,
    Acquire,
    Movement,
    Separation,
    Combat,
    Projectile,
    Fire,
    Snapshot,
    TickEnd,
}

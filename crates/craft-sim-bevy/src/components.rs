//! PoC vertical-slice components (Phase 0/1).
//!
//! 稳定热组件保持固定 archetype；能力/稀有状态以独立组件表示，避免按 UnitKind
//! 枚举做逻辑分支（UnitKindTag 仅作为数据/表现 tag）。

use bevy_ecs::prelude::*;
use craft_core::Vec2;

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SimId(pub u32);

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimTeam(pub u8);

/// Stable blueprint/unit tag for snapshots, replay and rendering. Logic should use
/// capability components instead of branching on this tag.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlueprintTag(pub u16);

#[derive(Component, Clone, Copy, Debug)]
pub struct SimPose {
    pub pos: Vec2,
    pub yaw: f32,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct SimMoveStats {
    pub speed: f32,
    pub radius: f32,
    pub mass: f32,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct SimOrder {
    pub target: Vec2,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct SimHealth {
    pub hp: f32,
    pub max_hp: f32,
}

#[derive(Component, Clone, Copy, Debug, Default)]
pub struct SimMotion {
    pub knockback: Vec2,
    pub impact_cooldown: f32,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct SimLod {
    pub stride: u8,
    pub phase: u8,
}

/// Extension component skeleton for future flying units.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct Flying {
    pub altitude: f32,
}

/// Extension component skeleton for future musketeers.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct Firearm {
    pub ammo: u16,
    pub reload_timer: f32,
}

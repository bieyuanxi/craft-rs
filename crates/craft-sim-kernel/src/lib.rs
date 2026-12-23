//! Shared pure-Rust simulation kernel: unit catalog, combat stats, effective damage,
//! group roles, projectile kinds and ballistic math. No ECS/render/winit dependencies;
//! consumed by both v1 `craft-sim` and the clean-slate v2 backend.

mod ballistic;
mod unit;
mod unit_def;

pub use ballistic::*;
pub use unit::*;
pub use unit_def::*;

/// 玫瑰骑士「旋转大剑」技能持续时间（秒）；跨 crate 表现层动画共用。
pub const ROSE_SPIN_DURATION: f32 = 0.65;
/// 玫瑰骑士「旋转大剑」技能冷却（秒）。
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

/// 眼位高度（m）。
pub const EYE_HEIGHT: f32 = 1.2;

/// 战斗群角色（对应战役目标类别）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum GroupRole {
    Assault,
    Flank,
    RangedSupport,
    Reserve,
    Defend,
}

/// 抛射物类型。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProjectileKind {
    Arrow,
    Bullet,
    Cannonball,
    Shell,
    LongArrow,
    FirePot,
}

impl ProjectileKind {
    /// 稳定状态哈希/快照 tag。
    #[inline]
    pub fn tag(self) -> u8 {
        match self {
            ProjectileKind::Arrow => 0,
            ProjectileKind::Bullet => 1,
            ProjectileKind::Cannonball => 2,
            ProjectileKind::Shell => 3,
            ProjectileKind::LongArrow => 4,
            ProjectileKind::FirePot => 5,
        }
    }
}

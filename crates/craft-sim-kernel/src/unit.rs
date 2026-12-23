use craft_core::Vec3;
use serde::{Deserialize, Serialize};

use crate::EYE_HEIGHT;
use crate::ballistic::{launch_pitch, solve_high_arc_velocity, solve_launch_velocity};

/// 单位原型（同时作为兵种目录索引；`#[repr(u8)]` 顺序即场景/回放稳定 tag）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum UnitKind {
    /// 近战步兵（剑盾）。
    Swordsman,
    /// 远程步兵（低伸速射弓）。
    Archer,
    /// 骑兵（高机动近战）。
    Cavalry,
    /// 炮兵（抛射爆炸弹）。
    Cannon,
    /// 高抛弓手（高抛物线吊射，射程更远、初速较慢、飞行时间长）。
    HighArcArcher,
    /// 长矛兵（“叉”，反骑兵近战步兵：长矛克制骑兵、近战护甲高但远程护甲低）。
    Spearman,
    /// 玫瑰骑士（传说双手大剑单位：高生命重甲，拥有旋转大剑与玫瑰重斩技能）。
    RoseKnight,
    /// 弓骑兵（轻游骑：骑射风筝 + 近身短剑自卫的双武器骑兵）。
    HorseArcher,
    /// 火油投手（中近程区域压制：抛投火油罐生成持续灼烧火场）。
    FirePotThrower,
}

impl UnitKind {
    /// 兵种数量（定长数组与统计槽位的唯一长度来源）。
    pub const COUNT: usize = 9;

    /// 全部兵种（顺序与枚举判别值 / 场景与回放 tag 一致）。
    pub const ALL: [UnitKind; Self::COUNT] = [
        UnitKind::Swordsman,
        UnitKind::Archer,
        UnitKind::Cavalry,
        UnitKind::Cannon,
        UnitKind::HighArcArcher,
        UnitKind::Spearman,
        UnitKind::RoseKnight,
        UnitKind::HorseArcher,
        UnitKind::FirePotThrower,
    ];

    /// 稳定索引 / tag（与枚举判别值一致）。
    #[inline]
    pub fn index(self) -> usize {
        self as usize
    }

    /// 稳定回放/状态哈希 tag。
    #[inline]
    pub fn tag(self) -> u8 {
        self as u8
    }

    /// 由索引/tag 反查兵种。
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// 由目录 id 或别名解析兵种（不区分大小写）。
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| {
            let def = kind.def();
            def.id.eq_ignore_ascii_case(id)
                || def.aliases.iter().any(|a| a.eq_ignore_ascii_case(id))
        })
    }
}

/// 单位数值配置。默认值由 `UnitKind::default_stats` 提供。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitStats {
    pub max_hp: f32,
    /// 基础移动速度（m/s）。
    pub speed: f32,
    /// 碰撞半径（m）。
    pub radius: f32,
    /// 攻击距离（m）；远程单位指可开火距离。
    pub attack_range: f32,
    /// 单次命中伤害（近战直接伤害 / 弹丸基础伤害）。
    pub attack_damage: f32,
    /// 攻击间隔（秒）。
    pub attack_interval: f32,
    /// 0 表示近战；> 0 为弹丸初速（m/s）。
    /// 高抛单位（`high_arc`）下作为固定 45° 分段解算的最大初速 `v_max`。
    pub projectile_speed: f32,
    /// 高抛单位最低初速 `v_min`（m/s）：近距离固定该初速并退化为低弧；非高抛忽略。
    pub projectile_speed_min: f32,
    /// 高抛齐射速度相对散布半幅（0..=1）：纵向落点散布；非高抛忽略。
    pub speed_spread: f32,
    /// 弹丸重力系数（1.0 为正常重力）。
    pub projectile_gravity: f32,
    /// 发射散布角（弧度，半角）：水平瞄准方向偏航在 `[-spread, +spread]` 内均匀扰动。
    pub spread: f32,
    /// 溅射半径（m），0 表示单体伤害。
    pub splash_radius: f32,
    /// 索敌/交战视野（m）。
    pub vision_range: f32,
    /// 是否采用高抛物线索解（true 时取大仰角弹道，主打越顶吊射）。
    pub high_arc: bool,
    /// 近战护甲：受到近战/冲撞伤害时的减伤比例（0..=1）。
    pub melee_armor: f32,
    /// 远程护甲：受到箭矢/炮弹等远程伤害时的减伤比例（0..=1）。
    pub ranged_armor: f32,
}

impl UnitKind {
    pub fn default_stats(self) -> UnitStats {
        self.def().stats
    }

    pub fn display_name(self) -> &'static str {
        self.def().display_name
    }

    /// 兵种定位（用于回归台 UI 与克制说明）。
    pub fn role_label(self) -> &'static str {
        self.def().role_label
    }

    /// “马叉弓”克制关系说明。
    pub fn counter_summary(self) -> &'static str {
        self.def().counter_summary
    }

    /// 克制倍率：按目录中的特性规则顺序匹配，首条命中生效、不叠乘；未命中默认 1.0。
    pub fn counter_multiplier(self, target: UnitKind) -> f32 {
        let target_traits = target.def().traits;
        self.def()
            .counter_rules
            .iter()
            .find(|rule| target_traits.contains(rule.target_traits))
            .map(|rule| rule.multiplier)
            .unwrap_or(1.0)
    }

    /// 单位等效质量（用于动量换算与碰撞冲量分配）。
    /// 骑兵（人马）与火炮最重，弓手较轻；轻单位在碰撞中会被更明显地击退。
    #[inline]
    pub fn mass(self) -> f32 {
        self.def().mass
    }
}

/// 计算一次攻击的最终伤害：先应用“马叉弓”克制倍率，再按目标对应护甲减伤。
pub fn effective_damage(
    attacker: UnitKind,
    target: UnitKind,
    raw_damage: f32,
    ranged: bool,
) -> f32 {
    let stats = target.default_stats();
    let armor = if ranged {
        stats.ranged_armor
    } else {
        stats.melee_armor
    }
    .clamp(0.0, 0.95);
    raw_damage.max(0.0) * attacker.counter_multiplier(target) * (1.0 - armor)
}

/// 典型交战距离下的弹道发射俯仰角（弧度，向上为正），供表现层/动作回归台
/// 按真实弹道解（低伸/高抛）展示弓手仰俯动作。
pub fn typical_launch_pitch(kind: UnitKind, target_distance: f32, gravity: f32) -> f32 {
    let stats = kind.default_stats();
    if stats.projectile_speed <= 0.0
        || !target_distance.is_finite()
        || !gravity.is_finite()
        || target_distance <= 1e-3
    {
        return 0.0;
    }
    let origin = Vec3::new(0.0, EYE_HEIGHT, 0.0);
    let aim = Vec3::new(0.0, EYE_HEIGHT, target_distance);
    let g = gravity * stats.projectile_gravity;
    let velocity = if stats.high_arc {
        solve_high_arc_velocity(
            origin,
            aim,
            stats.projectile_speed_min,
            stats.projectile_speed,
            g,
        )
        .unwrap_or(Vec3::ZERO)
    } else {
        solve_launch_velocity(origin, aim, stats.projectile_speed, g)
    };
    launch_pitch(velocity)
}

/// 单位当前使用的武器模式（双武器单位：弓/短剑；单武器单位保持默认 `Bow`）。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum WeaponMode {
    /// 主武器（弓/火器/近战主武器）。
    #[default]
    Bow,
    /// 副武器近战自卫（目前仅弓骑兵短剑）。
    Sword,
}

impl WeaponMode {
    #[inline]
    pub fn tag(self) -> u8 {
        match self {
            WeaponMode::Bow => 0,
            WeaponMode::Sword => 1,
        }
    }
}

/// 当前武器档案：把主武器 `UnitStats` 与可选副武器统一成战斗/移动/表现层可直接消费的参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveWeapon {
    pub mode: WeaponMode,
    /// 当前武器是否远程发射弹丸。
    pub is_ranged: bool,
    pub range: f32,
    pub damage: f32,
    pub interval: f32,
    pub windup: f32,
    pub action: crate::UnitActionDef,
}

/// 普通攻击阶段（模拟层权威状态）。
///
/// `Release` 为命中帧瞬时事件：前摇计时归零的同一 tick 内完成校验与结算，
/// 因此快照中可观测状态为 `Idle / Windup / Recovery`。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttackPhase {
    #[default]
    Idle,
    /// 前摇蓄力中，命中帧尚未到来。
    Windup,
    /// 命中帧已结算（或挥空），处于收招/攻击冷却阶段。
    Recovery,
}

//! 兵种目录（单一事实源）：统一描述属性、克制、名称/定位、场景 id、回放 tag、
//! 随机流盐值、战斗群角色与表现层动作参数。新增兵种优先只改本文件。

use super::{ActiveWeapon, GroupRole, ProjectileKind, UnitKind, UnitStats, WeaponMode};

/// 表现层动作类型：决定部件动画策略（模型部件索引相关行为仍由表现层按类型实现）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnitArchetype {
    /// 剑盾步兵：挥剑下劈。
    InfantrySword,
    /// 长矛兵：竖持前倒戳刺/冲锋平端。
    InfantrySpear,
    /// 骑兵：骑枪前指突刺与冲锋压枪。
    Cavalry,
    /// 火炮：炮管后坐上抬。
    Artillery,
    /// 低伸弓手：速射拉弓循环。
    RangedBow,
    /// 高抛弓手：长弓吊射拉弓循环。
    RangedHighArc,
    /// 玫瑰骑士：双手大剑斜劈与旋转大剑技能。
    InfantryGreatsword,
    /// 弓骑兵：马匹步态 + 骑射拉弓 / 短剑自卫双武器动作。
    MountedArcher,
    /// 火油投手：后拉蓄力抛投火油罐动作。
    FirePotThrower,
}

/// 攻击动作包络形状。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AttackEnvelope {
    /// 正弦包络（近战/弓手/骑兵）。
    Sine,
    /// 开火瞬间最大后逐渐衰减（火炮后坐）。
    Decay,
}

/// 表现层动作参数（由兵种目录提供，表现层不再按兵种手写常量）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct UnitActionDef {
    /// 固定攻击动作周期（秒）；`None` 表示使用攻击间隔（弓手按完整拉弓循环播放）。
    pub fixed_attack_duration: Option<f32>,
    /// 近战攻击前摇时长（秒，命中帧发生在前摇结束时）；`None` 表示无前摇（远程/火炮开火即发射）。
    pub windup_time: Option<f32>,
    /// 攻击时躯干前冲系数（乘以动作包络）。
    pub body_lunge: f32,
    /// 攻击时躯干前倾系数（乘以动作包络）。
    pub body_lean: f32,
    /// 攻击动作包络形状。
    pub envelope: AttackEnvelope,
}

/// 副武器（近战自卫）配置：目前用于弓骑兵短剑。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MeleeWeaponDef {
    pub attack_range: f32,
    pub attack_damage: f32,
    pub attack_interval: f32,
    pub action: UnitActionDef,
}

/// 骑射/风筝与移动射击扩展配置。
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SkirmisherDef {
    /// 目标进入该距离切短剑。
    pub melee_enter_distance: f32,
    /// 目标拉开超过该距离切回弓。
    pub melee_exit_distance: f32,
    /// 换武器锁定时间（秒）。
    pub swap_time: f32,
    /// 最近威胁进入该距离开始后撤。
    pub kite_start: f32,
    /// 后撤到该距离停止后撤。
    pub kite_stop: f32,
    /// 相对风筝锚点的最大后撤距离。
    pub leash_radius: f32,
    /// 移动射击附加散布半角（按实际速度比例叠加）。
    pub move_spread: f32,
    /// 威胁缓存刷新间隔（活跃 tick）。
    pub threat_refresh_ticks: u64,
}

/// 兵种完整定义（静态目录条目）。
#[derive(Copy, Clone, Debug)]
pub struct UnitDef {
    pub kind: UnitKind,
    /// 稳定目录 id（场景 RON / CLI / 动作回归台共用，等同 serde 枚举变体名）。
    pub id: &'static str,
    /// 额外别名（CLI/回归台输入，不区分大小写）。
    pub aliases: &'static [&'static str],
    pub display_name: &'static str,
    pub role_label: &'static str,
    pub counter_summary: &'static str,
    pub archetype: UnitArchetype,
    pub stats: UnitStats,
    pub mass: f32,
    /// 克制表：`(目标兵种, 伤害倍率)`；未列出默认 1.0。
    pub counters: &'static [(UnitKind, f32)],
    /// 独立随机流盐值（保持既有确定性，不得随意变动）。
    pub rng_salt: u64,
    /// 是否可积累冲锋值并应用冲锋姿态/加成（骑兵、长矛兵）。
    pub can_charge: bool,
    /// 远程兵种的弹丸类型；近战为 `None`（保留按溅射半径回退逻辑）。
    pub projectile_kind: Option<ProjectileKind>,
    /// 战斗群默认角色（AI 编组）。
    pub group_role: GroupRole,
    /// 表现层动作参数（主武器）。
    pub action: UnitActionDef,
    /// 副武器（近战自卫）；无副武器为 `None`。
    pub secondary_weapon: Option<MeleeWeaponDef>,
    /// 骑射/风筝参数；非骑射单位为 `None`。
    pub skirmisher: Option<SkirmisherDef>,
}

impl UnitDef {
    /// 按目录 id 解析（不区分大小写，含别名）。
    pub fn from_id(id: &str) -> Option<UnitKind> {
        UnitKind::from_id(id)
    }
}

impl UnitKind {
    /// 查询本兵种的目录定义（唯一事实源）。
    #[inline]
    pub fn def(self) -> &'static UnitDef {
        &UNIT_DEFS[self.index()]
    }

    /// 主武器近战普通攻击前摇时长（秒）；0 表示无前摇（远程/火炮开火即发射）。
    #[inline]
    pub fn windup_time(self) -> f32 {
        self.def().action.windup_time.unwrap_or(0.0).max(0.0)
    }

    /// 按当前武器模式解析实际战斗档案（射程/伤害/间隔/前摇/视线高度/动作参数）。
    pub fn active_weapon(self, mode: WeaponMode) -> ActiveWeapon {
        let def = self.def();
        if mode == WeaponMode::Sword
            && let Some(sec) = def.secondary_weapon
        {
            return ActiveWeapon {
                mode: WeaponMode::Sword,
                is_ranged: false,
                range: sec.attack_range,
                damage: sec.attack_damage,
                interval: sec.attack_interval,
                windup: sec.action.windup_time.unwrap_or(0.0).max(0.0),
                action: sec.action,
            };
        }
        let is_ranged = def.stats.projectile_speed.is_finite() && def.stats.projectile_speed > 0.0;
        ActiveWeapon {
            mode: WeaponMode::Bow,
            is_ranged,
            range: def.stats.attack_range,
            damage: def.stats.attack_damage,
            interval: def.stats.attack_interval,
            windup: if is_ranged {
                0.0
            } else {
                def.action.windup_time.unwrap_or(0.0).max(0.0)
            },
            action: def.action,
        }
    }
}

/// 兵种目录（数组下标必须与 `UnitKind` 枚举判别值一致，由目录完整性测试校验）。
pub static UNIT_DEFS: [UnitDef; 9] = [
    UnitDef {
        kind: UnitKind::Swordsman,
        id: "Swordsman",
        aliases: &["sword"],
        display_name: "剑士",
        role_label: "前排（通用近战）",
        counter_summary: "无克制加成；持盾略抗远程",
        archetype: UnitArchetype::InfantrySword,
        stats: UnitStats {
            max_hp: 100.0,
            speed: 3.2,
            radius: 0.35,
            attack_range: 1.6,
            attack_damage: 14.0,
            attack_interval: 0.9,
            projectile_speed: 0.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 0.0,
            spread: 0.0,
            splash_radius: 0.0,
            vision_range: 18.0,
            high_arc: false,
            // 剑士近战基准伤害保持不变（既有冲锋/近战测试按 20 点首击校验），
            // 盾牌主要提供少量远程减伤。
            melee_armor: 0.0,
            ranged_armor: 0.15,
        },
        mass: 1.0,
        counters: &[],
        rng_salt: 0,
        can_charge: false,
        projectile_kind: None,
        group_role: GroupRole::Assault,
        action: UnitActionDef {
            fixed_attack_duration: Some(0.30),
            windup_time: Some(0.15),
            body_lunge: 0.10,
            body_lean: 0.10,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::Archer,
        id: "Archer",
        aliases: &["bow"],
        display_name: "弓手",
        role_label: "弓（远程）",
        counter_summary: "克长矛兵 ×1.35；被骑兵 ×1.6 克制",
        archetype: UnitArchetype::RangedBow,
        stats: UnitStats {
            max_hp: 60.0,
            speed: 2.8,
            radius: 0.35,
            attack_range: 28.0,
            attack_damage: 12.0,
            attack_interval: 2.2,
            projectile_speed: 32.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 1.0,
            spread: 0.03,
            splash_radius: 0.0,
            vision_range: 42.0,
            high_arc: false,
            // 轻装弓手：近战略减伤，远程对射不额外拖慢清场。
            melee_armor: 0.05,
            ranged_armor: 0.0,
        },
        mass: 0.75,
        counters: &[(UnitKind::Spearman, 1.35)],
        rng_salt: 1,
        can_charge: false,
        projectile_kind: Some(ProjectileKind::Arrow),
        group_role: GroupRole::RangedSupport,
        action: UnitActionDef {
            fixed_attack_duration: None,
            windup_time: None,
            body_lunge: 0.03,
            body_lean: 0.04,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::Cavalry,
        id: "Cavalry",
        aliases: &["cav", "horse"],
        display_name: "骑兵",
        role_label: "马（冲阵）",
        counter_summary: "克弓兵/弓骑兵 ×1.6、×1.4；被长矛兵 ×2.5 克制",
        archetype: UnitArchetype::Cavalry,
        stats: UnitStats {
            max_hp: 140.0,
            speed: 6.0,
            radius: 0.55,
            attack_range: 1.9,
            attack_damage: 20.0,
            attack_interval: 0.8,
            projectile_speed: 0.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 0.0,
            spread: 0.0,
            splash_radius: 0.0,
            vision_range: 26.0,
            high_arc: false,
            // 骑兵（马）：较高近战/远程护甲，冲锋克制弓兵但被长矛兵克制。
            melee_armor: 0.30,
            ranged_armor: 0.20,
        },
        mass: 4.5,
        counters: &[
            (UnitKind::Archer, 1.6),
            (UnitKind::HighArcArcher, 1.6),
            (UnitKind::HorseArcher, 1.4),
        ],
        rng_salt: 2,
        can_charge: true,
        projectile_kind: None,
        group_role: GroupRole::Flank,
        action: UnitActionDef {
            fixed_attack_duration: Some(0.32),
            windup_time: Some(0.16),
            body_lunge: 0.16,
            body_lean: 0.06,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::Cannon,
        id: "Cannon",
        aliases: &["artillery"],
        display_name: "火炮",
        role_label: "炮（范围溅射）",
        counter_summary: "范围溅射；无额外克制",
        archetype: UnitArchetype::Artillery,
        stats: UnitStats {
            max_hp: 80.0,
            speed: 1.5,
            radius: 0.6,
            attack_range: 55.0,
            attack_damage: 60.0,
            attack_interval: 5.0,
            projectile_speed: 35.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 1.0,
            spread: 0.02,
            splash_radius: 5.0,
            vision_range: 60.0,
            high_arc: false,
            melee_armor: 0.10,
            ranged_armor: 0.10,
        },
        mass: 4.0,
        counters: &[],
        rng_salt: 3,
        can_charge: false,
        projectile_kind: Some(ProjectileKind::Shell),
        group_role: GroupRole::RangedSupport,
        action: UnitActionDef {
            fixed_attack_duration: Some(0.38),
            windup_time: None,
            body_lunge: -0.05,
            body_lean: -0.03,
            envelope: AttackEnvelope::Decay,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::HighArcArcher,
        id: "HighArcArcher",
        aliases: &["higharc", "higharcher", "high_arc"],
        display_name: "抛射弓手",
        role_label: "弓（抛射齐射）",
        counter_summary: "克长矛兵 ×1.35；被骑兵 ×1.6 克制",
        archetype: UnitArchetype::RangedHighArc,
        stats: UnitStats {
            max_hp: 60.0,
            speed: 2.6,
            radius: 0.35,
            attack_range: 55.0,
            attack_damage: 15.0,
            attack_interval: 2.5,
            projectile_speed: 28.0,
            projectile_speed_min: 18.0,
            speed_spread: 0.06,
            projectile_gravity: 1.0,
            spread: 0.055,
            splash_radius: 0.0,
            vision_range: 64.0,
            high_arc: true,
            melee_armor: 0.05,
            ranged_armor: 0.0,
        },
        mass: 0.75,
        counters: &[(UnitKind::Spearman, 1.35)],
        rng_salt: 4,
        can_charge: false,
        projectile_kind: Some(ProjectileKind::LongArrow),
        group_role: GroupRole::RangedSupport,
        action: UnitActionDef {
            fixed_attack_duration: None,
            windup_time: None,
            body_lunge: 0.03,
            body_lean: 0.04,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::Spearman,
        id: "Spearman",
        aliases: &["spear"],
        display_name: "长矛兵",
        role_label: "叉（反骑兵）",
        counter_summary: "克骑兵 ×2.5、弓骑兵 ×1.5；被弓兵 ×1.35 克制",
        archetype: UnitArchetype::InfantrySpear,
        stats: UnitStats {
            max_hp: 95.0,
            speed: 3.0,
            radius: 0.35,
            attack_range: 2.3,
            attack_damage: 14.0,
            attack_interval: 0.9,
            projectile_speed: 0.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 0.0,
            spread: 0.0,
            splash_radius: 0.0,
            vision_range: 20.0,
            high_arc: false,
            // 长矛兵（叉）：高近战甲、低远程甲，近战克制骑兵。
            melee_armor: 0.45,
            ranged_armor: 0.10,
        },
        mass: 1.1,
        counters: &[(UnitKind::Cavalry, 2.5), (UnitKind::HorseArcher, 1.5)],
        rng_salt: 5,
        can_charge: true,
        projectile_kind: None,
        group_role: GroupRole::Assault,
        action: UnitActionDef {
            fixed_attack_duration: Some(0.34),
            windup_time: Some(0.17),
            body_lunge: 0.14,
            body_lean: 0.08,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::RoseKnight,
        id: "RoseKnight",
        aliases: &["rose", "greatsword", "legend"],
        display_name: "玫瑰骑士",
        role_label: "传说（双手大剑）",
        counter_summary: "无额外克制；旋转大剑范围伤害与玫瑰重斩",
        archetype: UnitArchetype::InfantryGreatsword,
        stats: UnitStats {
            // 传说单位：高生命、重甲、双手大剑高单次伤害但攻击间隔较长。
            max_hp: 1200.0,
            speed: 3.4,
            radius: 0.55,
            attack_range: 2.5,
            attack_damage: 52.0,
            attack_interval: 1.35,
            projectile_speed: 0.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 0.0,
            spread: 0.0,
            splash_radius: 0.0,
            vision_range: 28.0,
            high_arc: false,
            melee_armor: 0.45,
            ranged_armor: 0.30,
        },
        mass: 5.5,
        counters: &[],
        rng_salt: 6,
        can_charge: false,
        projectile_kind: None,
        group_role: GroupRole::Assault,
        action: UnitActionDef {
            fixed_attack_duration: Some(0.55),
            windup_time: Some(0.275),
            body_lunge: 0.14,
            body_lean: 0.16,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
    UnitDef {
        kind: UnitKind::HorseArcher,
        id: "HorseArcher",
        aliases: &["horse_archer", "mountedarcher", "ranger", "horsebow"],
        display_name: "弓骑兵",
        role_label: "游骑（骑射风筝 + 短剑）",
        counter_summary: "克弓手/抛射弓手 ×1.2、火炮 ×1.5；被长矛兵 ×1.5、骑兵 ×1.4 克制",
        archetype: UnitArchetype::MountedArcher,
        stats: UnitStats {
            max_hp: 100.0,
            speed: 5.6,
            radius: 0.55,
            attack_range: 24.0,
            attack_damage: 9.0,
            attack_interval: 1.5,
            projectile_speed: 30.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 1.0,
            spread: 0.04,
            splash_radius: 0.0,
            vision_range: 36.0,
            high_arc: false,
            melee_armor: 0.15,
            ranged_armor: 0.10,
        },
        mass: 4.0,
        counters: &[
            (UnitKind::Archer, 1.2),
            (UnitKind::HighArcArcher, 1.2),
            (UnitKind::Cannon, 1.5),
        ],
        rng_salt: 7,
        can_charge: false,
        projectile_kind: Some(ProjectileKind::Arrow),
        group_role: GroupRole::RangedSupport,
        action: UnitActionDef {
            fixed_attack_duration: None,
            windup_time: None,
            body_lunge: 0.03,
            body_lean: 0.04,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: Some(MeleeWeaponDef {
            attack_range: 2.0,
            attack_damage: 10.0,
            attack_interval: 0.8,
            action: UnitActionDef {
                fixed_attack_duration: Some(0.32),
                windup_time: Some(0.16),
                body_lunge: 0.14,
                body_lean: 0.06,
                envelope: AttackEnvelope::Sine,
            },
        }),
        skirmisher: Some(SkirmisherDef {
            melee_enter_distance: 2.2,
            melee_exit_distance: 3.0,
            swap_time: 0.30,
            kite_start: 9.0,
            kite_stop: 14.0,
            leash_radius: 18.0,
            move_spread: 0.04,
            threat_refresh_ticks: 4,
        }),
    },
    UnitDef {
        kind: UnitKind::FirePotThrower,
        id: "FirePotThrower",
        aliases: &["firepot", "thrower", "incendiary", "pyro"],
        display_name: "火油投手",
        role_label: "火油（区域封锁）",
        counter_summary: "火场持续灼烧与士气压制；无额外克制",
        archetype: UnitArchetype::FirePotThrower,
        stats: UnitStats {
            max_hp: 85.0,
            speed: 3.0,
            radius: 0.35,
            attack_range: 18.0,
            attack_damage: 6.0,
            attack_interval: 3.2,
            projectile_speed: 18.0,
            projectile_speed_min: 0.0,
            speed_spread: 0.0,
            projectile_gravity: 1.0,
            spread: 0.05,
            splash_radius: 0.0,
            vision_range: 24.0,
            high_arc: false,
            melee_armor: 0.15,
            ranged_armor: 0.10,
        },
        mass: 0.9,
        counters: &[],
        rng_salt: 8,
        can_charge: false,
        projectile_kind: Some(ProjectileKind::FirePot),
        group_role: GroupRole::RangedSupport,
        action: UnitActionDef {
            fixed_attack_duration: Some(0.60),
            windup_time: None,
            body_lunge: 0.08,
            body_lean: 0.10,
            envelope: AttackEnvelope::Sine,
        },
        secondary_weapon: None,
        skirmisher: None,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_covers_all_kinds_and_is_consistent() {
        assert_eq!(UNIT_DEFS.len(), UnitKind::ALL.len());
        for (index, kind) in UnitKind::ALL.into_iter().enumerate() {
            let def = kind.def();
            assert_eq!(kind.index(), index, "枚举顺序应与目录下标一致");
            assert_eq!(kind.tag() as usize, index, "回放 tag 应与索引一致");
            assert_eq!(def.kind, kind);
            assert_eq!(UnitKind::from_index(index), Some(kind));
            assert_eq!(UnitKind::from_id(def.id), Some(kind));
            for alias in def.aliases {
                assert_eq!(
                    UnitKind::from_id(alias),
                    Some(kind),
                    "别名 {alias} 应唯一解析到 {:?}",
                    kind
                );
            }
            assert!(!def.display_name.is_empty());
            assert!(!def.role_label.is_empty());
            assert!(!def.counter_summary.is_empty());
            assert!(def.stats.max_hp > 0.0);
            assert!(def.stats.speed > 0.0);
            // 双武器 + 骑射参数必须成对出现且数值自洽。
            assert_eq!(
                def.secondary_weapon.is_some(),
                def.skirmisher.is_some(),
                "{:?} 的副武器与骑射配置应成对出现",
                kind
            );
            if let Some(sec) = def.secondary_weapon {
                assert!(sec.attack_range > 0.0 && sec.attack_damage > 0.0);
                assert!(sec.attack_interval > 0.0);
                let fixed = sec
                    .action
                    .fixed_attack_duration
                    .expect("副武器应有固定动作时长");
                let windup = sec.action.windup_time.expect("副武器应有前摇");
                assert!((windup - fixed * 0.5).abs() < 1e-6, "副武器前摇应为动作时长一半");
                assert!(
                    fixed <= sec.attack_interval + 1e-6,
                    "副武器动作周期应不超过攻击间隔"
                );
                assert_eq!(kind.active_weapon(WeaponMode::Sword).windup, windup);
                assert!(!kind.active_weapon(WeaponMode::Sword).is_ranged);
                // 主武器近战动作保留原有约束；双武器主武器为远程，无近战前摇。
                if def.stats.projectile_speed > 0.0 {
                    assert_eq!(def.action.fixed_attack_duration, None);
                    assert_eq!(def.action.windup_time, None);
                }
            }
            if let Some(sk) = def.skirmisher {
                assert!(sk.melee_enter_distance > 0.0);
                assert!(sk.melee_enter_distance < sk.melee_exit_distance);
                assert!(sk.swap_time > 0.0);
                assert!(sk.kite_start < sk.kite_stop);
                assert!(sk.kite_stop <= sk.leash_radius);
                assert!(sk.move_spread >= 0.0);
                assert!(sk.threat_refresh_ticks > 0);
                assert!(def.stats.projectile_speed > 0.0, "骑射主武器应为远程");
                assert_eq!(kind.active_weapon(WeaponMode::Bow).mode, WeaponMode::Bow);
            }
            assert!(def.stats.radius > 0.0);
            assert!(def.stats.attack_range > 0.0);
            assert!(def.stats.attack_damage > 0.0);
            assert!(def.stats.attack_interval > 0.0);
            assert!(def.mass > 0.0);
            assert!(def.rng_salt < 64);
            if let Some(proj) = def.projectile_kind {
                assert!(def.stats.projectile_speed > 0.0, "远程兵种必须有弹丸初速");
                let _ = proj;
            }
            let is_ranged = def.stats.projectile_speed.is_finite() && def.stats.projectile_speed > 0.0;
            if is_ranged {
                assert!(
                    def.action.windup_time.is_none(),
                    "{:?} 为远程/火炮单位，不应配置近战前摇",
                    kind
                );
            } else {
                let windup = def
                    .action
                    .windup_time
                    .unwrap_or_else(|| panic!("{kind:?} 近战兵种应配置前摇时长"));
                let duration = def
                    .action
                    .fixed_attack_duration
                    .unwrap_or_else(|| panic!("{kind:?} 前摇需要固定攻击动作周期"));
                assert!(
                    (windup - duration * 0.5).abs() < 1e-6,
                    "{kind:?} 前摇应等于动作周期一半以对齐挥砍峰值: windup={windup}, duration={duration}"
                );
                assert!(
                    duration <= def.stats.attack_interval + 1e-6,
                    "{kind:?} 攻击动作周期不应超过攻击间隔"
                );
            }
            for &(target, mult) in def.counters {
                assert_ne!(target, kind, "兵种不应克制自身");
                assert!(mult > 0.0);
                assert_eq!(kind.counter_multiplier(target), mult);
            }
        }
        // 目录 id 与别名全局唯一。
        let mut seen: Vec<String> = Vec::new();
        for def in &UNIT_DEFS {
            for name in std::iter::once(def.id).chain(def.aliases.iter().copied()) {
                let lower = name.to_ascii_lowercase();
                assert!(!seen.contains(&lower), "目录 id/别名重复: {name}");
                seen.push(lower);
            }
        }
        // 克制关系按既有“马叉弓”规则生效。
        assert_eq!(
            UnitKind::Spearman.counter_multiplier(UnitKind::Cavalry),
            2.5
        );
        assert_eq!(UnitKind::Cavalry.counter_multiplier(UnitKind::Archer), 1.6);
        assert_eq!(
            UnitKind::Archer.counter_multiplier(UnitKind::Spearman),
            1.35
        );
        assert_eq!(
            UnitKind::Swordsman.counter_multiplier(UnitKind::Spearman),
            1.0
        );
        assert_eq!(UnitKind::Cannon.default_stats().splash_radius, 5.0);
        assert_eq!(UnitKind::Cavalry.default_stats().speed, 6.0);
        assert_eq!(UnitKind::Cavalry.mass(), 4.5);
        assert!(UnitKind::Cavalry.def().can_charge);
        assert!(UnitKind::Spearman.def().can_charge);
        assert!(!UnitKind::Archer.def().can_charge);
        // 传说单位玫瑰骑士：高生命、双手大剑动作类型。
        assert!(UnitKind::RoseKnight.default_stats().max_hp >= 1000.0);
        assert_eq!(
            UnitKind::RoseKnight.def().archetype,
            UnitArchetype::InfantryGreatsword
        );
        assert_eq!(UnitKind::RoseKnight.display_name(), "玫瑰骑士");
    }
}

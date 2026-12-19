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
mod formation;

use ai::{BattleGroup, CampaignRuntime};
pub use ai::{AiStats, BattleGroupId, CampaignOrders, GroupRole, default_group_role};

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use acquire::AcquireGrid;
use craft_core::{Rng, TerrainQuery, Vec2, Vec3};
pub use craft_core::{SquadId, TeamId, UnitId};
use craft_nav::{FlowField, NavGrid};
use craft_spatial::SpatialHash;

use ballistic::{apply_spread, launch_pitch, solve_launch_velocity, solve_launch_velocity_arc};
use formation::formation_offsets;

/// 确定性快速整数哈希器（流场缓存热路径查找）。
#[derive(Default)]
struct FastKeyHasher(u64);

impl Hasher for FastKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0 ^ u64::from(v))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(29);
    }

    fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }
}

type FlowCacheMap = HashMap<(i32, i32), FlowField, BuildHasherDefault<FastKeyHasher>>;

/// 单位原型。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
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
    pub projectile_speed: f32,
    /// 弹丸重力系数（1.0 为正常重力）。
    pub projectile_gravity: f32,
    /// 发射散布角（弧度，全角或半角由实现约定并测试）。
    /// 本实现约定为半角：水平瞄准方向偏航在 `[-spread, +spread]` 内均匀扰动。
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
        match self {
            UnitKind::Swordsman => UnitStats {
                max_hp: 100.0,
                speed: 3.2,
                radius: 0.35,
                attack_range: 1.6,
                attack_damage: 14.0,
                attack_interval: 0.9,
                projectile_speed: 0.0,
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
            UnitKind::Spearman => UnitStats {
                max_hp: 95.0,
                speed: 3.0,
                radius: 0.35,
                attack_range: 2.3,
                attack_damage: 14.0,
                attack_interval: 0.9,
                projectile_speed: 0.0,
                projectile_gravity: 0.0,
                spread: 0.0,
                splash_radius: 0.0,
                vision_range: 20.0,
                high_arc: false,
                // 长矛兵（叉）：高近战甲、低远程甲，近战克制骑兵。
                melee_armor: 0.45,
                ranged_armor: 0.10,
            },
            UnitKind::Archer => UnitStats {
                max_hp: 60.0,
                speed: 2.8,
                radius: 0.35,
                attack_range: 28.0,
                attack_damage: 12.0,
                attack_interval: 2.2,
                projectile_speed: 32.0,
                projectile_gravity: 1.0,
                spread: 0.03,
                splash_radius: 0.0,
                vision_range: 42.0,
                high_arc: false,
                // 轻装弓手：近战略减伤，远程对射不额外拖慢清场。
                melee_armor: 0.05,
                ranged_armor: 0.0,
            },
            UnitKind::Cavalry => UnitStats {
                max_hp: 140.0,
                speed: 6.0,
                radius: 0.55,
                attack_range: 1.9,
                attack_damage: 20.0,
                attack_interval: 0.8,
                projectile_speed: 0.0,
                projectile_gravity: 0.0,
                spread: 0.0,
                splash_radius: 0.0,
                vision_range: 26.0,
                high_arc: false,
                // 骑兵（马）：较高近战/远程护甲，冲锋克制弓兵但被长矛兵克制。
                melee_armor: 0.30,
                ranged_armor: 0.20,
            },
            UnitKind::Cannon => UnitStats {
                max_hp: 80.0,
                speed: 1.5,
                radius: 0.6,
                attack_range: 55.0,
                attack_damage: 60.0,
                attack_interval: 5.0,
                projectile_speed: 35.0,
                projectile_gravity: 1.0,
                spread: 0.02,
                splash_radius: 5.0,
                vision_range: 60.0,
                high_arc: false,
                melee_armor: 0.10,
                ranged_armor: 0.10,
            },
            UnitKind::HighArcArcher => UnitStats {
                max_hp: 60.0,
                speed: 2.6,
                radius: 0.35,
                attack_range: 34.0,
                attack_damage: 15.0,
                attack_interval: 2.5,
                projectile_speed: 28.0,
                projectile_gravity: 1.0,
                spread: 0.04,
                splash_radius: 0.0,
                vision_range: 46.0,
                high_arc: true,
                melee_armor: 0.05,
                ranged_armor: 0.0,
            },
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            UnitKind::Swordsman => "剑士",
            UnitKind::Spearman => "长矛兵",
            UnitKind::Archer => "弓手",
            UnitKind::Cavalry => "骑兵",
            UnitKind::Cannon => "火炮",
            UnitKind::HighArcArcher => "抛射弓手",
        }
    }

    /// 兵种定位（用于回归台 UI 与克制说明）。
    pub fn role_label(self) -> &'static str {
        match self {
            UnitKind::Swordsman => "前排（通用近战）",
            UnitKind::Spearman => "叉（反骑兵）",
            UnitKind::Archer | UnitKind::HighArcArcher => "弓（远程）",
            UnitKind::Cavalry => "马（冲阵）",
            UnitKind::Cannon => "炮（范围溅射）",
        }
    }

    /// “马叉弓”克制关系说明。
    pub fn counter_summary(self) -> &'static str {
        match self {
            UnitKind::Swordsman => "无克制加成；持盾略抗远程",
            UnitKind::Spearman => "克骑兵 ×2.5；被弓兵 ×1.35 克制",
            UnitKind::Archer | UnitKind::HighArcArcher => {
                "克长矛兵 ×1.35；被骑兵 ×1.6 克制"
            }
            UnitKind::Cavalry => "克弓兵 ×1.6；被长矛兵 ×2.5 克制",
            UnitKind::Cannon => "范围溅射；无额外克制",
        }
    }

    /// “马叉弓”克制倍率：长矛克骑兵、骑兵克弓兵、弓兵克长矛兵，其余 1.0。
    pub fn counter_multiplier(self, target: UnitKind) -> f32 {
        match (self, target) {
            (UnitKind::Spearman, UnitKind::Cavalry) => 2.5,
            (UnitKind::Cavalry, UnitKind::Archer | UnitKind::HighArcArcher) => 1.6,
            (UnitKind::Archer | UnitKind::HighArcArcher, UnitKind::Spearman) => 1.35,
            _ => 1.0,
        }
    }

    /// 单位等效质量（用于动量换算与碰撞冲量分配）。
    /// 骑兵（人马）与火炮最重，弓手较轻；轻单位在碰撞中会被更明显地击退。
    #[inline]
    pub fn mass(self) -> f32 {
        match self {
            UnitKind::Swordsman => 1.0,
            UnitKind::Spearman => 1.1,
            UnitKind::Archer | UnitKind::HighArcArcher => 0.75,
            UnitKind::Cavalry => 4.5,
            UnitKind::Cannon => 4.0,
        }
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
        solve_launch_velocity_arc(origin, aim, stats.projectile_speed, g, true)
    } else {
        solve_launch_velocity(origin, aim, stats.projectile_speed, g)
    };
    launch_pitch(velocity)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProjectileKind {
    Arrow,
    Bullet,
    Cannonball,
    Shell,
    /// 高抛长箭（抛射弓手）。
    LongArrow,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Formation {
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stance {
    Aggressive,
    Defensive,
    HoldFire,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnitState {
    Idle,
    Moving,
    Attacking,
    Routing,
    Dead,
}

/// 小队级指令。传给 `issue_order` 时按所选单位所属小队生效。
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    /// 保持阵型移动到目标点（默认忽略途中敌人，但被攻击时按姿态反应）。
    Move {
        target: Vec2,
    },
    /// 攻击移动：行军中遇敌则停下交战，击溃后继续向目标推进。
    AttackMove {
        target: Vec2,
    },
    /// 集中攻击指定单位；目标死亡后回到自动索敌。
    AttackTarget {
        target: UnitId,
    },
    /// 冲锋：忽略阵型向目标区域/最近敌人高速突击。
    Charge {
        target: Vec2,
    },
    /// 撤退：向目标点撤离，不主动接战。
    Retreat {
        target: Vec2,
    },
    /// 原地坚守，不移动。
    Hold,
    /// 停止当前动作并清空指令。
    Stop,
    SetFormation(Formation),
    SetStance(Stance),
}

/// 渲染快照：单位。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitSnapshot {
    pub id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    /// 脚底中心世界坐标（Y 为地表高度）。
    pub pos: Vec3,
    /// 水平朝向弧度：前向 = (sin(yaw), 0, cos(yaw))。
    pub yaw: f32,
    pub hp_ratio: f32,
    /// 士气（0..=1，独立单位为 1）。
    pub morale: f32,
    pub state: UnitState,
    /// 距上次攻击经过的秒数（仅用于表现层攻击动作；冷却结束/未攻击时为 +∞）。
    pub attack_elapsed: f32,
    /// 骑兵冲锋值（0..=1；非骑兵恒为 0），用于表现层冲锋前倾/压枪姿态。
    pub charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正；未发射/近战为 0）。
    pub aim_pitch: f32,
}

/// 渲染快照：投射物。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileSnapshot {
    pub kind: ProjectileKind,
    pub team: TeamId,
    pub pos: Vec3,
    pub velocity: Vec3,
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
        }
    }
}

// ---------------------------------------------------------------------------
// 内部常量
// ---------------------------------------------------------------------------

/// 眼位/弹丸发射高度（相对脚底，m）。
const EYE_HEIGHT: f32 = 1.2;
/// 单位受弹高度（脚底以上，m）。
const UNIT_HIT_HEIGHT: f32 = 2.0;
/// 朝向平滑转速（rad/s）。
const TURN_RATE: f32 = 10.0;
/// 默认确定性种子。
const DEFAULT_SEED: u64 = 0x00C0_FFEE_5EED_1234;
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

// ---------------------------------------------------------------------------
// 内部数据
// ---------------------------------------------------------------------------

struct Unit {
    team: TeamId,
    kind: UnitKind,
    stats: UnitStats,
    /// 脚底中心坐标；y 为地表高度。
    pos: Vec3,
    yaw: f32,
    hp: f32,
    state: UnitState,
    alive: bool,
    squad: Option<SquadId>,
    /// 相对小队锚点/阵型中心的站位偏移。
    slot_offset: Vec2,
    /// 独立单位（不属于小队）的当前指令；小队单位使用 Squad.order。
    order: Option<Order>,
    /// 独立单位的姿态；小队单位使用 Squad.stance。
    stance: Stance,
    target: Option<UnitId>,
    /// 攻击冷却剩余秒数。
    attack_cooldown: f32,
    /// 骑兵冲锋值（0..=1）：连续移动积累，提供移速与下次近战伤害加成。
    charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正），用于表现层弓手仰俯动作。
    aim_pitch: f32,
    /// 本单位的模拟 LOD 更新步长与错峰相位（由 `assign_simulation_lod` 同步维护）。
    lod_stride: u8,
    lod_phase: u8,
    /// 渲染快照平滑：上一条/当前 LOD 更新边界的位置与朝向（仅 stride > 1 使用）。
    lod_prev_pos: Vec3,
    lod_cur_pos: Vec3,
    lod_prev_yaw: f32,
    lod_cur_yaw: f32,
    /// 动量向量（质量 × 速度的等效值）：由实际移动持续跟踪，并在碰撞中按冲量守恒交换。
    momentum: Vec2,
    /// 撞击后的击退残余速度（m/s）：在分离阶段积分位移并随摩擦衰减。
    knockback: Vec2,
    /// 撞击失调值（0..=1）：降低移动速度，随时间恢复。
    stagger: f32,
    /// 撞击冷却剩余秒数：冷却期内不再触发新的撞击结算。
    impact_cooldown: f32,
    /// 本单位的独立随机流（用于武器散布）。
    rng: Rng,
    /// 暂时避开的目标及过期 tick（不可达 / LOS 受阻）。
    avoid_targets: Vec<(UnitId, u64)>,
    /// 连续移动受阻 tick 计数（卡死检测）。
    stuck_ticks: u32,
}

struct Squad {
    team: TeamId,
    members: Vec<UnitId>,
    order: Option<Order>,
    formation: Formation,
    stance: Stance,
    /// 当前阵型站位最大半径（用于判定进入目标区域后收敛槽位）。
    formation_radius: f32,
    /// 成员碰撞半径（用于变阵重算间距）。
    radius: f32,
    /// 移动指令的目标偏移：同组/同部署小队共享目标点（便于共享流场缓存）时，
    /// 各小队用该偏移保持相对阵型站位，避免所有小队堆向同一点。
    order_offset: Vec2,
    /// AttackMove 是否已抵达自身目标阵位：抵达后不再处于行军保阵阶段，
    /// 可按清剿逻辑追击剩余敌人。
    reached_dest: bool,
    /// 小队共享索敌目标缓存（成员复用，减少重复查询）。
    target: Option<UnitId>,
    /// 下次允许刷新共享目标的 tick（按小队 id 错峰）。
    next_target_refresh: u64,
    /// 小队初始人数（用于按伤亡比例扣减士气）。
    initial_members: u32,
    /// 小队士气（0..=1）；崩溃后进入溃逃。
    morale: f32,
    /// 是否处于溃逃状态。
    routing: bool,
    /// 溃逃时的撤离目标点。
    rout_target: Vec2,
    /// 下次允许在溃逃中重选撤离目标点的 tick。
    rout_next_retarget: u64,
    /// 最近一次受到伤害/士气打击的 tick（用于判定脱离交火后的重整窗口）。
    last_damage_tick: u64,
    /// 溃逃后附近持续无威胁的累计 tick。
    calm_ticks: u32,
    /// 到达行军目标后无视野内敌人时，局部搜索到的最邻近可达清剿目标。
    cleanup_target: Option<UnitId>,
    /// 附近无可达敌人时的集结点（地图中心），促成双方残兵重新接触。
    cleanup_sweep: Option<Vec2>,
    /// 模拟 LOD 更新步长（1=L0 每 tick，2=L1 隔 tick，4=L2 隔 3 tick，按小队统一错峰）。
    lod_stride: u8,
    /// 是否由玩家指令接管（true 时分层 AI 跳过该小队，避免覆盖玩家操作）。
    manual_control: bool,
}

/// 分离/碰撞阶段的紧凑单位快照：只保留配对结算所需字段，
/// 避免在稠密配对循环中随机访问大体积 `Unit` 造成缓存未命中。
#[derive(Clone, Copy)]
struct SepUnit {
    pos: Vec2,
    radius: f32,
    mass: f32,
    speed: f32,
    team: TeamId,
    kind: UnitKind,
    impact_cooldown: f32,
    momentum: Vec2,
    knockback: Vec2,
    /// 原始单位下标（用于重合单位推开方向的确定性哈希，保持与旧实现一致）。
    unit_idx: u32,
}

/// 分离/碰撞阶段对单个单位的累积结果（用于确定性并行归约）。
#[derive(Clone, Copy, Debug, Default)]
struct SepUnitAccum {
    /// 几何分离位移（m）。
    disp: Vec2,
    /// 碰撞交换后的动量变化 Δp（质量 × 速度）。
    impulse: Vec2,
    /// 撞击强度（按自身速度归一的冲量速度损失，用于失调与冲势消耗）。
    impact: f32,
    /// 撞击伤害（仅敌方单位之间结算）。
    damage: f32,
}

struct Projectile {
    kind: ProjectileKind,
    /// 发射者兵种（用于远程护甲与克制结算）。
    attacker: UnitKind,
    team: TeamId,
    pos: Vec3,
    velocity: Vec3,
    gravity_multiplier: f32,
    damage: f32,
    splash_radius: f32,
    age: f32,
    alive: bool,
}

/// 单位移动一步的结果。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SteerOutcome {
    Moved,
    Arrived,
    Blocked,
    Unreachable,
}

struct SteerResolution {
    moved: bool,
    abandoned: bool,
}

/// 动量更新步进预计算参数（按 LOD stride 预先算好，避免热路径逐单位求 exp/除法）。
#[derive(Clone, Copy)]
struct MomentumStep {
    inv_dt: f32,
    alpha: f32,
    stagger_decay: f32,
    cooldown_decay: f32,
}

impl MomentumStep {
    fn for_dt(dt: f32) -> Self {
        Self {
            inv_dt: 1.0 / dt,
            alpha: (dt / (dt + MOMENTUM_TRACK_TIME)).min(1.0),
            stagger_decay: dt / STAGGER_RECOVERY_TIME,
            cooldown_decay: dt,
        }
    }
}

/// 群体分离/弹丸命中共用的稠密网格（按单元顺序确定性遍历，避免逐单位哈希查询与排序）。
///
/// 单元边长 ≥ 2×最大单位半径，因此可能发生重叠的两个单位必位于同格或相邻（8 邻域）格；
/// 采用同格无序对 + 4 个正向邻格的组合，使每个无序对恰好计算一次。
/// 内部使用扁平 CSR 存储（计数 → 前缀和 → 按稠密顺序写入），避免逐格 `Vec` 小分配与缓存不友好。
struct SepGrid {
    cell_size: f32,
    origin: Vec2,
    cols: usize,
    rows: usize,
    /// 每格 bucket 结束下标（未占用格恒为 0）；构建阶段先作计数、再作写入游标。
    ends: Vec<u32>,
    /// 每格 bucket 起始下标（仅当前步占用格有效）。
    starts: Vec<u32>,
    /// 每个稠密单位所属单元下标（`u32::MAX` 表示位置非有限，不进入任何 bucket）。
    dense_cells: Vec<u32>,
    /// 扁平 bucket 数据：按单元顺序存放稠密单位下标。
    ids: Vec<u32>,
    /// 按插入顺序记录本步占用过的单元下标（确定性，受单位 id 升序驱动）。
    touched: Vec<u32>,
}

impl SepGrid {
    fn new() -> Self {
        Self {
            cell_size: 0.0,
            origin: Vec2::ZERO,
            cols: 0,
            rows: 0,
            ends: Vec::new(),
            starts: Vec::new(),
            dense_cells: Vec::new(),
            ids: Vec::new(),
            touched: Vec::new(),
        }
    }

    fn reset_geometry(&mut self, nav: &NavGrid, max_radius: f32) {
        let nav_cs = if nav.cell_size().is_finite() && nav.cell_size() > 0.0 {
            nav.cell_size()
        } else {
            1.0
        };
        let width_m = nav.width() as f32 * nav_cs;
        let depth_m = nav.depth() as f32 * nav_cs;
        let origin = if nav.origin().is_finite() {
            nav.origin()
        } else {
            Vec2::ZERO
        };
        // 分离网格边长取略大于最大单位半径：最大单位对间距 2*max_radius 仍在 2 格邻域内，
        // 相比原先 2*max_radius 的格宽可显著减少稠密战团中的候选对数量。
        let mut cs = (max_radius + 0.05).max(0.5);
        let max_cells = 1_048_576usize;
        let mut cols = 1usize;
        let mut rows = 1usize;
        if width_m.is_finite() && depth_m.is_finite() && width_m > 0.0 && depth_m > 0.0 {
            loop {
                cols = ((width_m / cs).ceil() as usize).max(1);
                rows = ((depth_m / cs).ceil() as usize).max(1);
                if cols.saturating_mul(rows) <= max_cells || cs > 1e9 {
                    break;
                }
                cs *= 2.0;
            }
        }
        if self.cols != cols
            || self.rows != rows
            || (self.cell_size - cs).abs() > 1e-6
            || self.origin != origin
        {
            self.cell_size = cs;
            self.origin = origin;
            self.cols = cols;
            self.rows = rows;
            let cell_count = cols.saturating_mul(rows);
            self.ends = vec![0; cell_count];
            self.starts = vec![0; cell_count];
            self.touched.clear();
        } else {
            for &idx in &self.touched {
                let i = idx as usize;
                self.ends[i] = 0;
                self.starts[i] = 0;
            }
            self.touched.clear();
        }
        self.dense_cells.clear();
        self.ids.clear();
    }

    /// 按 `sep_units` 顺序重建网格：同格 bucket 内保持稠密下标升序（与逐格 push 顺序一致）。
    fn build(&mut self, nav: &NavGrid, max_radius: f32, sep_units: &[SepUnit]) {
        self.reset_geometry(nav, max_radius);
        let dense = sep_units.len();
        self.dense_cells.reserve(dense);
        self.ids.resize(dense, 0);
        if self.cols == 0 || self.rows == 0 {
            self.dense_cells.resize(dense, u32::MAX);
            return;
        }
        let inv = 1.0 / self.cell_size;
        let ox = self.origin.x;
        let oz = self.origin.y;
        let max_cx = (self.cols - 1) as f32;
        let max_cz = (self.rows - 1) as f32;
        for su in sep_units.iter() {
            let pos = su.pos;
            if !pos.is_finite() {
                self.dense_cells.push(u32::MAX);
                continue;
            }
            let fx = ((pos.x - ox) * inv).floor();
            let fz = ((pos.y - oz) * inv).floor();
            if !fx.is_finite() || !fz.is_finite() {
                self.dense_cells.push(u32::MAX);
                continue;
            }
            let cx = fx.clamp(0.0, max_cx) as usize;
            let cz = fz.clamp(0.0, max_cz) as usize;
            let cell_idx = cz * self.cols + cx;
            if self.ends[cell_idx] == 0 {
                self.touched.push(cell_idx as u32);
            }
            self.ends[cell_idx] += 1;
            self.dense_cells.push(cell_idx as u32);
        }
        // 前缀和分配各占用单元的 bucket 起始位置；ends 转为写入游标。
        let mut offset = 0u32;
        for &cell in &self.touched {
            let cell = cell as usize;
            let count = self.ends[cell];
            self.starts[cell] = offset;
            offset += count;
            self.ends[cell] = self.starts[cell];
        }
        for (dense_idx, &cell) in self.dense_cells.iter().enumerate() {
            if cell == u32::MAX {
                continue;
            }
            let cell = cell as usize;
            let slot = self.ends[cell] as usize;
            self.ids[slot] = dense_idx as u32;
            self.ends[cell] = (slot + 1) as u32;
        }
    }

    #[inline]
    fn bucket(&self, cx: i32, cz: i32) -> Option<&[u32]> {
        if cx < 0 || cz < 0 || cx as usize >= self.cols || cz as usize >= self.rows {
            return None;
        }
        let idx = cz as usize * self.cols + cx as usize;
        let end = self.ends[idx];
        if end == 0 {
            return None;
        }
        let start = self.starts[idx];
        if start >= end {
            return None;
        }
        Some(&self.ids[start as usize..end as usize])
    }
}

struct AcquireCtx<'a> {
    terrain: &'a dyn TerrainQuery,
    idx: usize,
    cur_target: Option<UnitId>,
    refresh: bool,
    radius: f32,
    tick_index: u64,
    /// 该单位活跃更新序列号（LOD 降频时用于 LOS 刷新相位，stride=1 时等于 tick_index）。
    active_tick: u64,
}

/// 一次弹丸命中的结算参数。
#[derive(Copy, Clone)]
struct ImpactSpec {
    pos: Vec3,
    kind: ProjectileKind,
    /// 发射者兵种（用于远程护甲与克制结算）。
    attacker: UnitKind,
    team: TeamId,
    damage: f32,
    splash_radius: f32,
}

/// 导航网格连通分量标签（按当前 `NavGrid` 缓存的静态拓扑）。
///
/// 用于 O(1) 判断两点是否可达，避免为追逐移动目标反复计算整张流场。
struct NavReach {
    width: usize,
    depth: usize,
    labels: Vec<u32>,
}

impl NavReach {
    fn new(nav: &NavGrid) -> Self {
        let width = nav.width();
        let depth = nav.depth();
        let mut labels = vec![0u32; width.saturating_mul(depth)];
        if width == 0 || depth == 0 {
            return Self {
                width,
                depth,
                labels,
            };
        }
        const DIRS: [(i32, i32); 8] = [
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (1, -1),
            (-1, 1),
            (-1, -1),
        ];
        let mut stack: Vec<(i32, i32)> = Vec::new();
        let mut next_label = 1u32;
        for z in 0..depth {
            for x in 0..width {
                let idx = z * width + x;
                if labels[idx] != 0 || !nav.is_walkable(x as i32, z as i32) {
                    continue;
                }
                let label = next_label;
                next_label = next_label.wrapping_add(1).max(1);
                labels[idx] = label;
                stack.clear();
                stack.push((x as i32, z as i32));
                while let Some((cx, cz)) = stack.pop() {
                    for &(dx, dz) in &DIRS {
                        let nx = cx + dx;
                        let nz = cz + dz;
                        if nx < 0 || nz < 0 || nx >= width as i32 || nz >= depth as i32 {
                            continue;
                        }
                        let nidx = nz as usize * width + nx as usize;
                        if labels[nidx] != 0 {
                            continue;
                        }
                        // 双向均可通行才视为连通，保证判可达结果不依赖遍历方向。
                        if !nav.can_step((cx, cz), (nx, nz)) || !nav.can_step((nx, nz), (cx, cz)) {
                            continue;
                        }
                        labels[nidx] = label;
                        stack.push((nx, nz));
                    }
                }
            }
        }
        Self {
            width,
            depth,
            labels,
        }
    }

    fn label_of(&self, cell: (i32, i32)) -> u32 {
        if cell.0 < 0
            || cell.1 < 0
            || cell.0 as usize >= self.width
            || cell.1 as usize >= self.depth
        {
            return 0;
        }
        self.labels[cell.1 as usize * self.width + cell.0 as usize]
    }

    fn same_component(&self, a: (i32, i32), b: (i32, i32)) -> bool {
        let la = self.label_of(a);
        let lb = self.label_of(b);
        la != 0 && la == lb
    }
}

/// 权威模拟世界。
pub struct SimWorld {
    nav_grid: NavGrid,
    reach: NavReach,
    config: SimConfig,
    units: Vec<Unit>,
    squads: Vec<Squad>,
    teams: BTreeMap<TeamId, TeamStats>,
    projectiles: Vec<Projectile>,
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
}

impl SimWorld {
    pub fn new(nav_grid: NavGrid, config: SimConfig) -> Self {
        Self::with_seed(nav_grid, config, DEFAULT_SEED)
    }

    /// 以指定随机种子构造世界（内部仅用于弹丸散布等模拟随机）。
    pub fn with_seed(nav_grid: NavGrid, config: SimConfig, seed: u64) -> Self {
        let acquire_grid = AcquireGrid::from_nav_grid(&nav_grid);
        let reach = NavReach::new(&nav_grid);
        Self {
            nav_grid,
            reach,
            config,
            units: Vec::new(),
            squads: Vec::new(),
            teams: BTreeMap::new(),
            projectiles: Vec::new(),
            events: Vec::new(),
            flow_cache: FlowCacheMap::default(),
            spatial: SpatialHash::new(HASH_CELL_SIZE),
            acquire_grid,
            seed,
            alive_unit_count: 0,
            tick_index: 0,
            sep_accum: Vec::new(),
            sep_buffers: Vec::new(),
            sep_grid: SepGrid::new(),
            sep_units: Vec::new(),
            sep_max_radius: 0.0,
            sep_grid_valid: false,
            solo_units: Vec::new(),
            scratch_ids: Vec::new(),
            flow_budget: FLOW_COMPUTE_BUDGET_PER_TICK,
            goal_cell_cache: None,
            battle_groups: Vec::new(),
            campaigns: BTreeMap::new(),
            ai_stats: AiStats::default(),
        }
    }

    pub fn config(&self) -> &SimConfig {
        &self.config
    }

    pub fn nav_grid(&self) -> &NavGrid {
        &self.nav_grid
    }

    /// 替换导航网格（体素地形变化后由应用层重建传入）；各小队流场缓存需失效。
    pub fn set_nav_grid(&mut self, grid: NavGrid) {
        self.nav_grid = grid;
        self.flow_cache.clear();
        self.goal_cell_cache = None;
        self.spatial.clear();
        self.acquire_grid = AcquireGrid::from_nav_grid(&self.nav_grid);
        self.reach = NavReach::new(&self.nav_grid);
        let grid = &self.nav_grid;
        for unit in self.units.iter_mut() {
            if unit.alive {
                let p = Vec2::new(unit.pos.x, unit.pos.z);
                // 无地表高度（不可行走/界外）时保留原 y，避免静默埋到 0。
                if let Some(h) = grid.surface_height_at_world(p)
                    && h.is_finite()
                {
                    unit.pos.y = h;
                }
                unit.stuck_ticks = 0;
                unit.avoid_targets.clear();
                unit.momentum = Vec2::ZERO;
                unit.knockback = Vec2::ZERO;
                unit.stagger = 0.0;
            }
        }
    }

    /// 增量更新导航单元（体素破坏/搭建后的局部地形变化）。
    ///
    /// 仅当 `topology_changed` 为真（相邻单元可通行关系发生变化）时清空流场缓存并重算连通分量；
    /// 若只是浅坑等未改变通行关系的高度变化，既有流场路径仍可通过，可直接复用。
    pub fn patch_nav_cells(&mut self, updates: &[(i32, i32, Option<f32>)], topology_changed: bool) {
        if updates.is_empty() {
            return;
        }
        // 记录受影响区域（变化格 3×3 膨胀）内全部有向边的旧可通行性，用于精确判断
        // 哪些缓存流场依赖了失效边（包含变化格作为对角拐角参与的邻格对角边）。
        let mut old_edges: Vec<NavEdgeCheck> = Vec::new();
        if topology_changed {
            let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
            for &(cx, cz, _) in updates {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        region.push((cx + dx, cz + dz));
                    }
                }
            }
            region.sort_unstable();
            region.dedup();
            old_edges.reserve(region.len() * 8);
            for &(ax, az) in &region {
                for &(dx, dz) in &NAV_EDGE_NEIGHBORS {
                    let from = (ax, az);
                    let to = (ax + dx, az + dz);
                    old_edges.push((from, to, self.nav_grid.can_step(from, to)));
                }
            }
        }
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_z = i32::MAX;
        let mut max_z = i32::MIN;
        for &(cx, cz, height) in updates {
            self.nav_grid.set_surface(cx, cz, height);
            min_x = min_x.min(cx);
            max_x = max_x.max(cx);
            min_z = min_z.min(cz);
            max_z = max_z.max(cz);
        }
        if topology_changed {
            self.goal_cell_cache = None;
            let mut changed_edges: Vec<((i32, i32), (i32, i32))> = Vec::new();
            for &(a, b, old) in &old_edges {
                if old != self.nav_grid.can_step(a, b) {
                    changed_edges.push((a, b));
                }
            }
            self.reach = NavReach::new(&self.nav_grid);
            self.acquire_grid = AcquireGrid::from_nav_grid(&self.nav_grid);
            // 选择性失效：仅删除方向树使用了失效边的流场，未受影响的流场保持有效。
            // 新开通的边不会出现在旧方向树中：旧树路径仍然合法，只是可能非最优，
            // 需要按新拓扑产生最短路径时会在流场自然失效/重算后生效。
            self.flow_cache.retain(|_, field| {
                for &(a, b) in &changed_edges {
                    if flow_points_along_edge(field, a, b) || flow_points_along_edge(field, b, a) {
                        return false;
                    }
                }
                true
            });
        }
        self.spatial.clear();
        let cs = self.nav_grid.cell_size().max(1e-4);
        let origin = self.nav_grid.origin();
        let wx0 = origin.x + (min_x as f32 - 1.0) * cs;
        let wx1 = origin.x + (max_x as f32 + 2.0) * cs;
        let wz0 = origin.y + (min_z as f32 - 1.0) * cs;
        let wz1 = origin.y + (max_z as f32 + 2.0) * cs;
        let grid = &self.nav_grid;
        for unit in self.units.iter_mut() {
            if !unit.alive {
                continue;
            }
            if unit.pos.x < wx0 || unit.pos.x > wx1 || unit.pos.z < wz0 || unit.pos.z > wz1 {
                continue;
            }
            let p = Vec2::new(unit.pos.x, unit.pos.z);
            if let Some(h) = grid.surface_height_at_world(p)
                && h.is_finite()
            {
                unit.pos.y = h;
            }
            unit.stuck_ticks = 0;
            unit.avoid_targets.clear();
            unit.momentum = Vec2::ZERO;
            unit.knockback = Vec2::ZERO;
            unit.stagger = 0.0;
        }
    }

    /// 按配置配额为小队分配模拟 LOD 更新步长（L0=1 / L1=2 / L2=4）。
    /// 配额按阵营均分（各阵营独立累计 L0/L1 名额）并整队分配，保证双方配额公平且结果确定；
    /// 未设置配额（默认 u32::MAX）时全部保持 L0。部署完成后调用，并随伤亡周期重平衡。
    pub fn assign_simulation_lod(&mut self) {
        let old_strides: Vec<u8> = self.squads.iter().map(|sq| sq.lod_stride).collect();
        for sq in &mut self.squads {
            sq.lod_stride = 1;
        }
        let l0_quota = self.config.l0_quota as usize;
        let l1_quota = self.config.l1_quota as usize;
        if self.config.l0_quota == u32::MAX && self.config.l1_quota == u32::MAX {
            return;
        }
        let mut per_team: BTreeMap<TeamId, Vec<(usize, usize)>> = BTreeMap::new();
        for (sid, sq) in self.squads.iter().enumerate() {
            let alive = sq
                .members
                .iter()
                .filter(|id| {
                    self.units
                        .get(id.0 as usize)
                        .map(|u| u.alive)
                        .unwrap_or(false)
                })
                .count();
            if alive > 0 {
                per_team.entry(sq.team).or_default().push((sid, alive));
            }
        }
        let team_count = per_team.len().max(1);
        let team_l0 = l0_quota / team_count;
        let team_l1 = l1_quota / team_count;
        for list in per_team.values() {
            let mut used_l0 = 0usize;
            let mut used_l1 = 0usize;
            for &(sid, alive) in list {
                let stride = if used_l0.saturating_add(alive) <= team_l0 {
                    used_l0 += alive;
                    1
                } else if used_l1.saturating_add(alive) <= team_l1 {
                    used_l1 += alive;
                    LOD_L1_STRIDE
                } else {
                    LOD_L2_STRIDE
                };
                self.squads[sid].lod_stride = stride;
            }
        }
        let new_strides: Vec<u8> = self.squads.iter().map(|sq| sq.lod_stride.max(1)).collect();
        let new_phases: Vec<u8> = self
            .squads
            .iter()
            .enumerate()
            .map(|(sid, sq)| {
                squad_lod_phase(SquadId(sid as u32), sq.lod_stride.max(1) as u64) as u8
            })
            .collect();
        for u in &mut self.units {
            let Some(sid) = u.squad else {
                continue;
            };
            let idx = sid.0 as usize;
            let old = old_strides.get(idx).copied().unwrap_or(1).max(1);
            let new = new_strides.get(idx).copied().unwrap_or(1).max(1);
            u.lod_stride = new;
            u.lod_phase = new_phases.get(idx).copied().unwrap_or(0);
            if old != new {
                u.lod_prev_pos = u.pos;
                u.lod_cur_pos = u.pos;
                u.lod_prev_yaw = u.yaw;
                u.lod_cur_yaw = u.yaw;
            }
        }
    }

    /// 当前存活单位的模拟 LOD 分布：`[L0, L1, L2]`。
    pub fn sim_lod_counts(&self) -> [usize; 3] {
        let mut counts = [0usize; 3];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            let stride = u
                .squad
                .and_then(|sid| self.squads.get(sid.0 as usize))
                .map(|sq| sq.lod_stride)
                .unwrap_or(1);
            let idx = match stride {
                1 => 0,
                LOD_L1_STRIDE => 1,
                _ => 2,
            };
            counts[idx] += 1;
        }
        counts
    }

    /// 预计算目标点所在单元共享流场（场景加载后预热，避免首个模拟步集中计算尖峰）。
    pub fn precompute_flow_at(&mut self, point: Vec2) {
        if let Some(cell) = self.resolve_walkable_cell(point, 8)
            && !self.flow_cache.contains_key(&cell)
        {
            if self.flow_cache.len() >= MAX_FLOW_CACHE {
                self.flow_cache.clear();
            }
            let field = FlowField::compute(&self.nav_grid, cell);
            self.flow_cache.insert(cell, field);
        }
    }

    /// 推进一个固定模拟步；`dt = 1 / config.tick_hz`。
    pub fn tick(&mut self, terrain: &dyn TerrainQuery) {
        let hz = self.config.tick_hz.max(1);
        let dt = 1.0 / hz as f32;
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let tick_index = self.tick_index;
        self.tick_index = self.tick_index.wrapping_add(1);
        self.flow_budget = FLOW_COMPUTE_BUDGET_PER_TICK;
        // LOD 配额随伤亡/增援周期性重平衡：释放伤亡小队名额并纳入运行时新单位。
        if tick_index > 0 && tick_index.is_multiple_of(LOD_REBALANCE_TICKS) {
            self.assign_simulation_lod();
        }

        let mut scratch = std::mem::take(&mut self.scratch_ids);
        self.sep_grid_valid = false;
        // 0. 分层 AI：阵营指挥官 → 战斗群 → 小队指令（错峰分帧）。
        self.update_hierarchy_ai(tick_index);
        // 1. 校正小队集火目标（无效/死亡/友军目标回到自动索敌）。
        self.validate_targets();
        // 2. 重建粗粒度索敌索引并刷新到期的小队共享目标（O(N)）。
        self.rebuild_acquire_grid();
        self.refresh_squad_targets(terrain, tick_index, &mut scratch);
        // 3. AI 决策与移动（不再增量维护碰撞空间哈希）。
        self.update_ai_and_movement(terrain, dt, tick_index, &mut scratch);
        // 4. 群体分离：使用稠密网格按无序对计算，不再依赖空间哈希。
        let mut sep_moved = false;
        if self.separation_active() {
            sep_moved = self.apply_separation(dt);
        }
        // 5. 结算近战/远程攻击（生成弹丸）。
        self.update_combat(terrain, dt);
        // 6. 弹丸积分、碰撞与伤害结算：仅存在弹丸时按最新单位位置重建扁平查询网格
        //（分离阶段已构建时直接复用其紧凑快照；未启用分离时退回空间哈希）。
        if !self.projectiles.is_empty() {
            if self.sep_grid_valid && !self.sep_units.is_empty() {
                if sep_moved {
                    self.sep_grid
                        .build(&self.nav_grid, self.sep_max_radius, &self.sep_units);
                }
            } else {
                self.rebuild_spatial();
            }
            self.update_projectiles(terrain, dt, &mut scratch);
        }
        self.update_lod_snapshot_bounds();
        self.scratch_ids = scratch;
    }

    /// 在 LOD 活跃 tick 末尾记录单位本步的渲染平滑边界（供 `units_snapshot` 跨 stride 插值）。
    fn update_lod_snapshot_bounds(&mut self) {
        let elapsed = self.tick_index;
        if elapsed == 0 {
            return;
        }
        let processed_tick = elapsed - 1;
        for idx in 0..self.units.len() {
            let u = &self.units[idx];
            if !u.alive {
                continue;
            }
            let stride = u.lod_stride.max(1) as u64;
            // 模拟 LOD 步长恒为 2 的幂（1/2/4），用位掩码替代按单位取模。
            if stride <= 1 || (processed_tick & (stride - 1)) != u.lod_phase as u64 {
                continue;
            }
            let u = &mut self.units[idx];
            u.lod_prev_pos = u.lod_cur_pos;
            u.lod_prev_yaw = u.lod_cur_yaw;
            u.lod_cur_pos = u.pos;
            u.lod_cur_yaw = u.yaw;
        }
    }

    /// 在地面生成单个单位；`pos` 为世界 XZ。
    pub fn spawn_unit(&mut self, kind: UnitKind, team: TeamId, pos: Vec2) -> UnitId {
        self.spawn_unit_internal(kind, team, pos, None, Vec2::ZERO)
    }

    /// 按阵型生成一支小队；返回 SquadId。单位初始朝向 +Z。
    pub fn spawn_squad(
        &mut self,
        kind: UnitKind,
        team: TeamId,
        center: Vec2,
        count: usize,
        formation: Formation,
    ) -> SquadId {
        let stats = kind.default_stats();
        let spacing = stats.radius * 2.0 + 0.4;
        let (offsets, formation_radius) = formation_offsets(formation, count, spacing);
        let center = if center.is_finite() {
            center
        } else {
            Vec2::ZERO
        };
        let squad_id = SquadId(self.squads.len() as u32);
        self.squads.push(Squad {
            team,
            members: Vec::with_capacity(count),
            order: None,
            order_offset: Vec2::ZERO,
            reached_dest: false,
            formation,
            stance: Stance::Aggressive,
            formation_radius,
            radius: stats.radius,
            target: None,
            next_target_refresh: (squad_id.0 as u64) % SQUAD_ACQUIRE_STRIDE,
            initial_members: count as u32,
            morale: 1.0,
            routing: false,
            rout_target: center,
            rout_next_retarget: 0,
            last_damage_tick: 0,
            calm_ticks: 0,
            cleanup_target: None,
            cleanup_sweep: None,
            lod_stride: 1,
            manual_control: false,
        });
        for offset in offsets {
            let pos = center + offset;
            let id = self.spawn_unit_internal(kind, team, pos, Some(squad_id), offset);
            self.squads[squad_id.0 as usize].members.push(id);
        }
        squad_id
    }

    /// 对一组单位下达指令（按小队聚合应用）。
    pub fn issue_order(&mut self, units: &[UnitId], order: Order) {
        let mut squad_ids: Vec<SquadId> = Vec::new();
        let mut solo_ids: Vec<UnitId> = Vec::new();
        for &uid in units {
            let Some(unit) = self.units.get(uid.0 as usize) else {
                continue;
            };
            if !unit.alive {
                continue;
            }
            if let Some(sid) = unit.squad {
                squad_ids.push(sid);
            } else {
                solo_ids.push(uid);
            }
        }
        squad_ids.sort_unstable();
        squad_ids.dedup();
        solo_ids.sort_unstable();
        solo_ids.dedup();
        self.issue_squad_selection_orders(&squad_ids, &order, true);
        for uid in solo_ids {
            self.apply_solo_order(uid, &order);
        }
    }

    /// 直接对整支小队下达指令；玩家指令会接管该小队，分层 AI 不再覆盖。
    pub fn issue_squad_order(&mut self, squad: SquadId, order: Order) {
        self.issue_squad_selection_orders(&[squad], &order, true);
    }

    /// 对一组小队下达同一指令：保留各小队当前相对站位作为目标偏移，
    /// 目标点仍是同一共享点（各小队仍共享同一流场目标单元）。
    pub fn issue_squad_group_order(&mut self, squads: &[SquadId], order: Order, manual: bool) {
        let mut ids = squads.to_vec();
        ids.sort_unstable();
        ids.dedup();
        self.issue_squad_selection_orders(&ids, &order, manual);
    }

    fn issue_squad_selection_orders(&mut self, squads: &[SquadId], order: &Order, manual: bool) {
        if squads.is_empty() {
            return;
        }
        // 计算各小队存活成员重心，再以其组重心为基准生成目标偏移。
        let mut centers: Vec<(SquadId, Vec2)> = Vec::with_capacity(squads.len());
        let mut sum = Vec2::ZERO;
        for &sid in squads {
            let Some(sq) = self.squads.get(sid.0 as usize) else {
                continue;
            };
            let mut c = Vec2::ZERO;
            let mut n = 0u32;
            for &mid in &sq.members {
                if let Some(u) = self.units.get(mid.0 as usize)
                    && u.alive
                {
                    c += Vec2::new(u.pos.x, u.pos.z);
                    n += 1;
                }
            }
            if n == 0 {
                continue;
            }
            c /= n as f32;
            centers.push((sid, c));
            sum += c;
        }
        if centers.is_empty() {
            return;
        }
        let single = centers.len() == 1;
        let group_center = sum / centers.len() as f32;
        for (sid, center) in centers {
            let offset = if single {
                Vec2::ZERO
            } else {
                center - group_center
            };
            self.apply_squad_order_with_offset(sid, order, offset);
            if manual && let Some(sq) = self.squads.get_mut(sid.0 as usize) {
                sq.manual_control = true;
            }
        }
    }

    pub fn squad_of(&self, unit: UnitId) -> Option<SquadId> {
        let u = self.units.get(unit.0 as usize)?;
        if !u.alive {
            return None;
        }
        u.squad
    }

    /// 小队当前士气（0..=1）；无效小队返回 None。
    pub fn squad_morale(&self, squad: SquadId) -> Option<f32> {
        self.squads.get(squad.0 as usize).map(|sq| sq.morale)
    }

    /// 小队是否正在溃逃；无效小队返回 None。
    pub fn squad_is_routing(&self, squad: SquadId) -> Option<bool> {
        self.squads.get(squad.0 as usize).map(|sq| sq.routing)
    }

    /// 当前处于溃逃状态且仍有存活成员的小队数量（用于基准报告与 UI）。
    pub fn routing_squad_count(&self) -> usize {
        self.squads
            .iter()
            .filter(|sq| {
                sq.routing
                    && sq.members.iter().any(|id| {
                        self.units
                            .get(id.0 as usize)
                            .map(|u| u.alive)
                            .unwrap_or(false)
                    })
            })
            .count()
    }

    /// 存活单位按兵种统计：`[剑士, 弓手, 骑兵, 炮兵, 抛射弓手, 长矛兵]`。
    pub fn alive_kind_counts(&self) -> [usize; 6] {
        let mut counts = [0usize; 6];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            let idx = match u.kind {
                UnitKind::Swordsman => 0,
                UnitKind::Archer => 1,
                UnitKind::Cavalry => 2,
                UnitKind::Cannon => 3,
                UnitKind::HighArcArcher => 4,
                UnitKind::Spearman => 5,
            };
            counts[idx] += 1;
        }
        counts
    }

    /// 存活单位按状态统计：`[Idle, Moving, Attacking, Routing, Dead]`（仅存活单位，Dead 槽恒 0）。
    pub fn alive_state_counts(&self) -> [usize; 5] {
        let mut counts = [0usize; 5];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            let idx = match u.state {
                UnitState::Idle => 0,
                UnitState::Moving => 1,
                UnitState::Attacking => 2,
                UnitState::Routing => 3,
                UnitState::Dead => 4,
            };
            counts[idx] += 1;
        }
        counts
    }

    /// 当前处于溃逃状态且存活的单位数量。
    pub fn routing_unit_count(&self) -> usize {
        self.squads
            .iter()
            .filter(|sq| sq.routing)
            .flat_map(|sq| sq.members.iter())
            .filter(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive)
                    .unwrap_or(false)
            })
            .count()
    }

    /// 返回该小队当前存活成员（按 UnitId 升序）。
    pub fn squad_members(&self, squad: SquadId) -> Vec<UnitId> {
        let Some(sq) = self.squads.get(squad.0 as usize) else {
            return Vec::new();
        };
        sq.members
            .iter()
            .copied()
            .filter(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive)
                    .unwrap_or(false)
            })
            .collect()
    }

    pub fn squad_count(&self) -> usize {
        self.squads.len()
    }

    /// 当前存活单位数（死亡槽位保持稳定但不计入）。
    pub fn unit_count(&self) -> usize {
        self.alive_unit_count
    }

    /// 单位当前世界坐标（存活）；无效/已死亡返回 None。
    pub fn unit_position(&self, id: UnitId) -> Option<Vec3> {
        let u = self.units.get(id.0 as usize)?;
        if !u.alive {
            return None;
        }
        Some(u.pos)
    }

    /// 单位当前动量向量（质量 × 速度的等效值；无效/已死亡返回 None）。
    pub fn unit_momentum(&self, id: UnitId) -> Option<Vec2> {
        let u = self.units.get(id.0 as usize)?;
        u.alive.then_some(u.momentum)
    }

    /// 单位当前撞击失调值（0..=1；无效/已死亡返回 None）。
    pub fn unit_stagger(&self, id: UnitId) -> Option<f32> {
        let u = self.units.get(id.0 as usize)?;
        u.alive.then_some(u.stagger)
    }

    /// 指定阵营的全部存活单位 id（按 UnitId 升序），供后台模拟线程展开整队指令。
    pub fn alive_unit_ids_for_team(&self, team: TeamId) -> Vec<UnitId> {
        self.units
            .iter()
            .enumerate()
            .filter_map(|(idx, u)| {
                (u.alive && u.team == team).then_some(UnitId(idx as u32))
            })
            .collect()
    }

    /// 查询存活单位所属阵营（已阵亡/不存在返回 None）。
    pub fn unit_team(&self, id: UnitId) -> Option<TeamId> {
        let u = self.units.get(id.0 as usize)?;
        if u.alive { Some(u.team) } else { None }
    }

    pub fn team_stats(&self, team: TeamId) -> TeamStats {
        self.teams.get(&team).copied().unwrap_or_default()
    }

    /// 已知所有阵营的统计（按 TeamId 升序）。
    pub fn all_team_stats(&self) -> Vec<(TeamId, TeamStats)> {
        self.teams
            .iter()
            .map(|(team, stats)| (*team, *stats))
            .collect()
    }

    /// 覆盖写入所有存活单位快照（`out` 先 clear，按 UnitId 升序）。
    pub fn units_snapshot(&self, out: &mut Vec<UnitSnapshot>) {
        out.clear();
        out.reserve(self.alive_unit_count);
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive {
                continue;
            }
            let hp_ratio = if u.stats.max_hp > 0.0 && u.stats.max_hp.is_finite() {
                (u.hp / u.stats.max_hp).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let morale = match u.squad {
                Some(sid) => self
                    .squads
                    .get(sid.0 as usize)
                    .map(|sq| sq.morale)
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0),
                None => 1.0,
            };
            let interval = u.stats.attack_interval;
            let attack_elapsed = if u.attack_cooldown > 0.0 && interval.is_finite() && interval > 0.0
            {
                (interval - u.attack_cooldown).clamp(0.0, interval)
            } else {
                f32::INFINITY
            };
            // LOD 降频单位按 stride 周期的更新边界做线性插值，使渲染快照每 tick 平滑推进，
            // 避免移动在 L2 档每 4 tick 才更新一次导致画面阶梯式卡顿。
            let (pos, yaw) = if u.lod_stride > 1 {
                let stride = u.lod_stride as u64;
                let elapsed = self.tick_index;
                let first_update = u.lod_phase as u64 + 1;
                if elapsed < first_update {
                    (u.lod_cur_pos, u.lod_cur_yaw)
                } else {
                    let age = (elapsed - first_update) % stride;
                    let t = age as f32 / stride as f32;
                    (
                        u.lod_prev_pos.lerp(u.lod_cur_pos, t),
                        lerp_angle(u.lod_prev_yaw, u.lod_cur_yaw, t),
                    )
                }
            } else {
                (u.pos, u.yaw)
            };
            out.push(UnitSnapshot {
                id: UnitId(idx as u32),
                team: u.team,
                kind: u.kind,
                pos,
                yaw,
                hp_ratio,
                morale,
                state: u.state,
                attack_elapsed,
                charge: if matches!(u.kind, UnitKind::Cavalry | UnitKind::Spearman) {
                    u.charge.clamp(0.0, 1.0)
                } else {
                    0.0
                },
                aim_pitch: if u.aim_pitch.is_finite() {
                    u.aim_pitch
                } else {
                    0.0
                },
            });
        }
    }

    /// 覆盖写入所有活跃投射物快照。
    pub fn projectiles_snapshot(&self, out: &mut Vec<ProjectileSnapshot>) {
        out.clear();
        for p in &self.projectiles {
            if !p.alive {
                continue;
            }
            out.push(ProjectileSnapshot {
                kind: p.kind,
                team: p.team,
                pos: p.pos,
                velocity: p.velocity,
            });
        }
    }

    /// 取出自上次调用以来的事件并清空（`out` 先 clear）。
    pub fn drain_events(&mut self, out: &mut Vec<SimEvent>) {
        out.clear();
        out.append(&mut self.events);
    }

    /// 当前活跃投射物数量。
    pub fn projectile_count(&self) -> usize {
        self.projectiles.iter().filter(|p| p.alive).count()
    }

    /// 实体槽位/容器规模快照（浸泡泄漏检测用）。
    pub fn slot_counts(&self) -> SimSlotCounts {
        SimSlotCounts {
            unit_slots: self.units.len(),
            squad_slots: self.squads.len(),
            projectile_slots: self.projectiles.len(),
            flow_cache_entries: self.flow_cache.len(),
        }
    }

    /// 重建并核对空间索引（空间哈希与索敌网格）与当前单位状态一致。
    /// 返回不一致项；空表示通过。该检查会刷新索引到当前存活单位。
    pub fn verify_spatial_indices(&mut self) -> Vec<String> {
        self.rebuild_spatial();
        self.rebuild_acquire_grid();
        let mut errors = Vec::new();
        let alive = self.alive_unit_count;
        if self.spatial.len() != alive {
            errors.push(format!(
                "空间哈希条目 {} 与存活单位 {} 不一致",
                self.spatial.len(),
                alive
            ));
        }
        if self.acquire_grid.total() != alive {
            errors.push(format!(
                "索敌网格条目 {} 与存活单位 {} 不一致",
                self.acquire_grid.total(),
                alive
            ));
        }
        let mut out = std::mem::take(&mut self.scratch_ids);
        let radius = self.spatial.cell_size().max(0.5);
        let mut checked = 0usize;
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive || idx % 97 != 0 {
                continue;
            }
            if checked >= 32 {
                break;
            }
            checked += 1;
            out.clear();
            self.spatial
                .query_radius(Vec2::new(u.pos.x, u.pos.z), radius, &mut out);
            if !out.contains(&(idx as u32)) {
                errors.push(format!("空间哈希未命中存活单位 {idx}"));
            }
        }
        self.scratch_ids = out;
        errors
    }

    /// 索引与统计一致性自检（FR-TOOL-03 浸泡测试）：返回发现的问题列表，空表示通过。
    pub fn check_invariants(&self) -> Vec<String> {
        const MAX_ERRORS: usize = 64;
        let mut errors = Vec::new();
        let mut alive_units = 0usize;
        let mut team_alive: BTreeMap<TeamId, usize> = BTreeMap::new();
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive {
                continue;
            }
            alive_units += 1;
            *team_alive.entry(u.team).or_insert(0) += 1;
            if (!(u.pos.x.is_finite() && u.pos.y.is_finite() && u.pos.z.is_finite())
                || !u.yaw.is_finite())
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!("单位 {idx} 状态非有限值: pos={:?} yaw={}", u.pos, u.yaw));
            }
            if (!(u.momentum.x.is_finite() && u.momentum.y.is_finite())
                || !(u.knockback.x.is_finite() && u.knockback.y.is_finite())
                || !u.stagger.is_finite()
                || !u.impact_cooldown.is_finite())
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!(
                    "单位 {idx} 动量状态非有限值: p={:?} kb={:?} stagger={} cd={}",
                    u.momentum, u.knockback, u.stagger, u.impact_cooldown
                ));
            }
        }
        if alive_units != self.alive_unit_count && errors.len() < MAX_ERRORS {
            errors.push(format!(
                "alive_unit_count 不一致: 字段 {} vs 实际 {}",
                self.alive_unit_count, alive_units
            ));
        }
        for (&team, stats) in &self.teams {
            let actual = team_alive.get(&team).copied().unwrap_or(0);
            if stats.alive != actual && errors.len() < MAX_ERRORS {
                errors.push(format!(
                    "阵营 {:?} 存活统计不一致: 字段 {} vs 实际 {}",
                    team, stats.alive, actual
                ));
            }
            if stats.alive + stats.casualties != stats.initial && errors.len() < MAX_ERRORS {
                errors.push(format!(
                    "阵营 {:?} 初始/存活/伤亡不守恒: {} != {} + {}",
                    team, stats.initial, stats.alive, stats.casualties
                ));
            }
        }
        for (team, &actual) in &team_alive {
            if !self.teams.contains_key(team) && errors.len() < MAX_ERRORS {
                errors.push(format!("未知阵营 {:?} 仍有 {actual} 个存活单位", team));
            }
        }
        // 先按小队成员表建立归属映射，避免逐单位线性扫描成员表。
        let mut member_owner: Vec<Option<u32>> = vec![None; self.units.len()];
        let mut seen_members = vec![false; self.units.len()];
        for (si, sq) in self.squads.iter().enumerate() {
            for &mid in &sq.members {
                let idx = mid.0 as usize;
                if idx >= self.units.len() {
                    if errors.len() < MAX_ERRORS {
                        errors.push(format!("小队 {si} 引用越界单位 {mid:?}"));
                    }
                    continue;
                }
                if seen_members[idx] && errors.len() < MAX_ERRORS {
                    errors.push(format!("单位 {idx} 被多个小队重复引用"));
                }
                seen_members[idx] = true;
                member_owner[idx] = Some(si as u32);
                let unit = &self.units[idx];
                if unit.alive
                    && unit.squad != Some(SquadId(si as u32))
                    && errors.len() < MAX_ERRORS
                {
                    errors.push(format!("单位 {idx} 小队归属与小队 {si} 成员表不一致"));
                }
                if unit.alive && unit.team != sq.team && errors.len() < MAX_ERRORS {
                    errors.push(format!("小队 {si} 成员 {idx} 阵营不一致"));
                }
            }
        }
        for (idx, u) in self.units.iter().enumerate() {
            if u.alive && let Some(sid) = u.squad {
                let matches = member_owner[idx] == Some(sid.0)
                    && self
                        .squads
                        .get(sid.0 as usize)
                        .is_some_and(|sq| sq.team == u.team);
                if !matches && errors.len() < MAX_ERRORS {
                    errors.push(format!("单位 {idx} 小队引用 {sid:?} 与成员表不一致"));
                }
            }
        }
        for (pi, p) in self.projectiles.iter().enumerate() {
            if !p.alive {
                continue;
            }
            if (!(p.pos.x.is_finite() && p.pos.y.is_finite() && p.pos.z.is_finite())
                || !(p.velocity.x.is_finite()
                    && p.velocity.y.is_finite()
                    && p.velocity.z.is_finite()))
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!("投射物 {pi} 状态非有限值"));
            }
        }
        if errors.len() >= MAX_ERRORS {
            errors.push("…（更多不一致项已省略）".into());
        }
        for (gi, g) in self.battle_groups.iter().enumerate() {
            if !(g.objective.x.is_finite() && g.objective.y.is_finite())
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!("战斗群 {gi} 目标点非有限值"));
            }
            for &sid in &g.squads {
                match self.squads.get(sid.0 as usize) {
                    Some(sq) if sq.team == g.team => {}
                    Some(_) => {
                        if errors.len() < MAX_ERRORS {
                            errors.push(format!("战斗群 {gi} 引用阵营不一致的小队 {sid}"));
                        }
                    }
                    None => {
                        if errors.len() < MAX_ERRORS {
                            errors.push(format!("战斗群 {gi} 引用不存在的小队 {sid}"));
                        }
                    }
                }
            }
        }
        errors
    }

    // -----------------------------------------------------------------------
    // 生成与指令内部实现
    // -----------------------------------------------------------------------

    fn spawn_unit_internal(
        &mut self,
        kind: UnitKind,
        team: TeamId,
        pos: Vec2,
        squad: Option<SquadId>,
        slot_offset: Vec2,
    ) -> UnitId {
        let stats = kind.default_stats();
        let (pos, y) = self.resolve_spawn_position(pos);
        let id = UnitId(self.units.len() as u32);
        let rng = derive_unit_rng(self.seed, id.0, kind);
        let spawn_pos = Vec3::new(pos.x, y, pos.y);
        self.units.push(Unit {
            team,
            kind,
            stats,
            pos: spawn_pos,
            yaw: 0.0,
            hp: stats.max_hp,
            state: UnitState::Idle,
            alive: true,
            squad,
            slot_offset,
            order: None,
            stance: Stance::Aggressive,
            target: None,
            attack_cooldown: 0.0,
            charge: 0.0,
            aim_pitch: 0.0,
            lod_stride: 1,
            lod_phase: 0,
            lod_prev_pos: spawn_pos,
            lod_cur_pos: spawn_pos,
            lod_prev_yaw: 0.0,
            lod_cur_yaw: 0.0,
            momentum: Vec2::ZERO,
            knockback: Vec2::ZERO,
            stagger: 0.0,
            impact_cooldown: 0.0,
            rng,
            avoid_targets: Vec::new(),
            stuck_ticks: 0,
        });
        self.alive_unit_count += 1;
        if squad.is_none() {
            self.solo_units.push(id.0);
        }
        let entry = self.teams.entry(team).or_default();
        entry.initial += 1;
        entry.alive += 1;
        id
    }

    fn apply_squad_order_with_offset(&mut self, squad: SquadId, order: &Order, order_offset: Vec2) {
        let Some(idx) = self.squads.get(squad.0 as usize).map(|_| squad.0 as usize) else {
            return;
        };
        match order {
            Order::Move { .. } | Order::AttackMove { .. } | Order::Charge { .. } | Order::Retreat { .. } => {
                self.squads[idx].order_offset = if order_offset.is_finite() {
                    order_offset
                } else {
                    Vec2::ZERO
                };
                self.squads[idx].reached_dest = false;
            }
            Order::Hold | Order::Stop => {
                self.squads[idx].order_offset = Vec2::ZERO;
                self.squads[idx].reached_dest = false;
            }
            Order::AttackTarget { .. } | Order::SetFormation(_) | Order::SetStance(_) => {}
        }
        // 玩家/上级的行动类指令可接管正在溃逃的小队，并恢复基础士气避免立刻再度溃散；
        // 仅切换姿态/阵型不应廉价打断溃逃。
        let takes_control = !matches!(order, Order::SetStance(_) | Order::SetFormation(_));
        if takes_control
            && let Some(sq) = self.squads.get_mut(idx)
            && sq.routing
        {
            sq.routing = false;
            sq.calm_ticks = 0;
            if sq.morale < MORALE_RALLY_VALUE {
                sq.morale = MORALE_RALLY_VALUE;
            }
        }
        match order {
            Order::SetStance(stance) => {
                self.squads[idx].stance = *stance;
                self.reset_squad_target(idx);
            }
            Order::SetFormation(formation) => {
                self.squads[idx].formation = *formation;
                let radius = self.squads[idx].radius;
                let spacing = radius * 2.0 + 0.4;
                let alive_members: Vec<UnitId> = self.squads[idx]
                    .members
                    .iter()
                    .copied()
                    .filter(|id| {
                        self.units
                            .get(id.0 as usize)
                            .map(|u| u.alive)
                            .unwrap_or(false)
                    })
                    .collect();
                let (offsets, formation_radius) =
                    formation_offsets(*formation, alive_members.len(), spacing);
                for (uid, offset) in alive_members.into_iter().zip(offsets) {
                    if let Some(u) = self.units.get_mut(uid.0 as usize) {
                        u.slot_offset = offset;
                    }
                }
                self.squads[idx].formation_radius = formation_radius;
            }
            Order::Stop => {
                // 停止后原地待命（可原地反击），直到新指令；不自动追击。
                self.squads[idx].order = Some(Order::Stop);
                self.reset_squad_target(idx);
                let members = self.squads[idx].members.clone();
                for uid in members {
                    if let Some(u) = self.units.get_mut(uid.0 as usize)
                        && u.alive
                    {
                        u.target = None;
                        u.state = UnitState::Idle;
                        u.stuck_ticks = 0;
                        u.avoid_targets.clear();
                    }
                }
            }
            Order::Hold => {
                self.squads[idx].order = Some(Order::Hold);
                self.reset_squad_target(idx);
                let members = self.squads[idx].members.clone();
                for uid in members {
                    if let Some(u) = self.units.get_mut(uid.0 as usize)
                        && u.alive
                    {
                        u.target = None;
                        u.state = UnitState::Idle;
                        u.stuck_ticks = 0;
                        u.avoid_targets.clear();
                    }
                }
            }
            other => {
                self.squads[idx].order = Some(other.clone());
                self.reset_squad_target(idx);
                let members = self.squads[idx].members.clone();
                for uid in members {
                    if let Some(u) = self.units.get_mut(uid.0 as usize) {
                        u.target = None;
                        u.stuck_ticks = 0;
                        u.avoid_targets.clear();
                    }
                }
            }
        }
    }

    fn reset_squad_target(&mut self, idx: usize) {
        let Some(squad) = self.squads.get_mut(idx) else {
            return;
        };
        squad.target = None;
        squad.cleanup_target = None;
        squad.cleanup_sweep = None;
        squad.next_target_refresh = self.tick_index;
    }

    fn apply_solo_order(&mut self, uid: UnitId, order: &Order) {
        let Some(unit) = self.units.get_mut(uid.0 as usize) else {
            return;
        };
        if !unit.alive {
            return;
        }
        match order {
            Order::SetStance(stance) => unit.stance = *stance,
            Order::SetFormation(_) => {}
            Order::Stop => {
                unit.order = Some(Order::Stop);
                unit.target = None;
                unit.state = UnitState::Idle;
                unit.stuck_ticks = 0;
                unit.avoid_targets.clear();
            }
            Order::Hold => {
                unit.order = Some(Order::Hold);
                unit.target = None;
                unit.state = UnitState::Idle;
                unit.stuck_ticks = 0;
                unit.avoid_targets.clear();
            }
            other => {
                unit.order = Some(other.clone());
                unit.target = None;
                unit.stuck_ticks = 0;
                unit.avoid_targets.clear();
            }
        }
    }

    fn validate_targets(&mut self) {
        for idx in 0..self.squads.len() {
            let invalid = match &self.squads[idx].order {
                Some(Order::AttackTarget { target }) => {
                    !is_valid_enemy_target(&self.units, self.squads[idx].team, *target)
                }
                _ => false,
            };
            if invalid {
                self.squads[idx].order = None;
            }
        }
        for i in 0..self.solo_units.len() {
            let idx = self.solo_units[i] as usize;
            let Some(u) = self.units.get(idx) else {
                continue;
            };
            if !u.alive {
                continue;
            }
            let team = u.team;
            let invalid = match &u.order {
                Some(Order::AttackTarget { target }) => {
                    !is_valid_enemy_target(&self.units, team, *target)
                }
                _ => false,
            };
            if invalid {
                self.units[idx].order = None;
            }
        }
    }

    // -----------------------------------------------------------------------
    // 空间哈希、流场与地形约束移动
    // -----------------------------------------------------------------------

    fn rebuild_spatial(&mut self) {
        let Self {
            spatial, units, ..
        } = self;
        spatial.rebuild(units.iter().enumerate().filter_map(|(idx, u)| {
            if u.alive {
                Some((idx as u32, Vec2::new(u.pos.x, u.pos.z)))
            } else {
                None
            }
        }));
    }

    #[inline]
    fn sep_query_cell(&self, p: Vec2) -> (usize, usize) {
        let grid = &self.sep_grid;
        let inv = 1.0 / grid.cell_size;
        let fx = ((p.x - grid.origin.x) * inv).floor();
        let fz = ((p.y - grid.origin.y) * inv).floor();
        let max_x = (grid.cols - 1) as f32;
        let max_z = (grid.rows - 1) as f32;
        let cx = if fx.is_nan() || fx <= 0.0 {
            0
        } else if fx >= max_x {
            grid.cols - 1
        } else {
            fx as usize
        };
        let cz = if fz.is_nan() || fz <= 0.0 {
            0
        } else if fz >= max_z {
            grid.rows - 1
        } else {
            fz as usize
        };
        (cx, cz)
    }

    /// 查询 XZ 矩形内单位 id（升序去重）：优先复用分离阶段的扁平网格与紧凑快照。
    fn query_units_aabb(&self, min: Vec2, max: Vec2, out: &mut Vec<u32>) {
        if !self.sep_grid_valid || self.sep_units.is_empty() || self.sep_grid.cols == 0 {
            self.spatial.query_aabb(min, max, out);
            return;
        }
        out.clear();
        let lo = Vec2::new(min.x.min(max.x), min.y.min(max.y));
        let hi = Vec2::new(min.x.max(max.x), min.y.max(max.y));
        if !lo.is_finite() || !hi.is_finite() {
            return;
        }
        let (cx0, cz0) = self.sep_query_cell(lo);
        let (cx1, cz1) = self.sep_query_cell(hi);
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                let Some(bucket) = self.sep_grid.bucket(cx as i32, cz as i32) else {
                    continue;
                };
                for &dense_idx in bucket {
                    let su = &self.sep_units[dense_idx as usize];
                    if su.pos.x >= lo.x
                        && su.pos.x <= hi.x
                        && su.pos.y >= lo.y
                        && su.pos.y <= hi.y
                    {
                        out.push(su.unit_idx);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// 查询圆形范围内单位 id（升序去重）：优先复用分离阶段的扁平网格与紧凑快照。
    fn query_units_radius(&self, center: Vec2, radius: f32, out: &mut Vec<u32>) {
        if !self.sep_grid_valid || self.sep_units.is_empty() || self.sep_grid.cols == 0 {
            self.spatial.query_radius(center, radius, out);
            return;
        }
        out.clear();
        if !center.is_finite() || radius.is_nan() || radius < 0.0 {
            return;
        }
        let r2 = radius * radius;
        if radius.is_infinite() {
            for su in &self.sep_units {
                if (su.pos - center).length_squared() <= r2 {
                    out.push(su.unit_idx);
                }
            }
        } else {
            let lo = center - Vec2::splat(radius);
            let hi = center + Vec2::splat(radius);
            let (cx0, cz0) = self.sep_query_cell(lo);
            let (cx1, cz1) = self.sep_query_cell(hi);
            for cz in cz0..=cz1 {
                for cx in cx0..=cx1 {
                    let Some(bucket) = self.sep_grid.bucket(cx as i32, cz as i32) else {
                        continue;
                    };
                    for &dense_idx in bucket {
                        let su = &self.sep_units[dense_idx as usize];
                        if (su.pos - center).length_squared() <= r2 {
                            out.push(su.unit_idx);
                        }
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// O(N) 重建索敌粗网格（仅存活单位）。
    fn rebuild_acquire_grid(&mut self) {
        let Self {
            units,
            acquire_grid,
            ..
        } = self;
        acquire_grid.rebuild(units.iter().enumerate().filter_map(|(idx, u)| {
            if u.alive {
                Some((idx as u32, u.team, Vec2::new(u.pos.x, u.pos.z)))
            } else {
                None
            }
        }));
    }

    fn separation_active(&self) -> bool {
        let strength = self.config.separation_strength;
        strength.is_finite() && strength > 0.0 && self.alive_unit_count > 0
    }

    /// 将任意点映射到网格内单元（界外夹到边界单元）。
    fn clamped_cell(&self, point: Vec2) -> Option<(i32, i32)> {
        if !point.is_finite() {
            return None;
        }
        let cs = self.nav_grid.cell_size();
        if !cs.is_finite() || cs <= 0.0 {
            return None;
        }
        let w = self.nav_grid.width();
        let d = self.nav_grid.depth();
        if w == 0 || d == 0 {
            return None;
        }
        let origin = self.nav_grid.origin();
        let fx = ((point.x - origin.x) / cs).floor();
        let fz = ((point.y - origin.y) / cs).floor();
        if !fx.is_finite() || !fz.is_finite() {
            return None;
        }
        Some((
            fx.clamp(0.0, (w - 1) as f32) as i32,
            fz.clamp(0.0, (d - 1) as f32) as i32,
        ))
    }

    /// 从 `origin_cell` 出发按确定性环形扫描找最近的可行走单元。
    fn nearest_walkable_cell(&self, origin_cell: (i32, i32), max_ring: i32) -> Option<(i32, i32)> {
        if self.nav_grid.is_walkable(origin_cell.0, origin_cell.1) {
            return Some(origin_cell);
        }
        let w = self.nav_grid.width() as i32;
        let d = self.nav_grid.depth() as i32;
        if w <= 0 || d <= 0 {
            return None;
        }
        let cx = origin_cell.0.clamp(0, w - 1);
        let cz = origin_cell.1.clamp(0, d - 1);
        if self.nav_grid.is_walkable(cx, cz) {
            return Some((cx, cz));
        }
        for r in 1..=max_ring.max(0) {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs() != r && dz.abs() != r {
                        continue;
                    }
                    let (x, z) = (cx + dx, cz + dz);
                    if x >= 0 && z >= 0 && x < w && z < d && self.nav_grid.is_walkable(x, z) {
                        return Some((x, z));
                    }
                }
            }
        }
        None
    }

    fn resolve_walkable_cell(&self, point: Vec2, max_ring: i32) -> Option<(i32, i32)> {
        let cell = self.clamped_cell(point)?;
        self.nearest_walkable_cell(cell, max_ring)
    }

    fn is_walkable_at(&self, p: Vec2) -> bool {
        match self.nav_grid.world_to_cell(p) {
            Some(cell) => self.nav_grid.is_walkable(cell.0, cell.1),
            None => false,
        }
    }

    /// 生成落点解析：可行走则原样；否则移动到最近可行走单元中心并取其地表高度。
    fn resolve_spawn_position(&self, pos: Vec2) -> (Vec2, f32) {
        let pos = if pos.is_finite() { pos } else { Vec2::ZERO };
        if let Some(cell) = self.nav_grid.world_to_cell(pos)
            && let Some(h) = self.nav_grid.height(cell.0, cell.1)
            && h.is_finite()
        {
            return (pos, h);
        }
        if let Some(cell) = self.resolve_walkable_cell(pos, 64)
            && let Some(h) = self.nav_grid.height(cell.0, cell.1)
            && h.is_finite()
        {
            return (self.nav_grid.cell_center(cell.0, cell.1), h);
        }
        // 网格内完全无可行走单元时的安全兜底。
        (pos, 0.0)
    }

    /// 返回 (目标是否从当前位置可达, 流场方向单位向量)。
    /// 取得（必要时受预算约束计算）目标单元共享流场，并查询所在单元方向。
    /// 返回 `None` 表示本步预算耗尽、暂无法用流场（调用方退回直线/滑动）。
    fn flow_step_at(
        &mut self,
        cell: (i32, i32),
        cur_cell: (i32, i32),
    ) -> Option<(bool, Vec2)> {
        let Self {
            flow_cache,
            nav_grid,
            flow_budget,
            ..
        } = self;
        if let Some(field) = flow_cache.get(&cell) {
            return Some(flow_step_from_field(field, cur_cell));
        }
        if *flow_budget == 0 {
            return None;
        }
        *flow_budget -= 1;
        if flow_cache.len() >= MAX_FLOW_CACHE {
            flow_cache.clear();
        }
        let field = FlowField::compute(nav_grid, cell);
        let result = flow_step_from_field(&field, cur_cell);
        flow_cache.insert(cell, field);
        Some(result)
    }

    fn replan_flow_target(&mut self, point: Vec2) {
        if let Some(cell) = self.resolve_walkable_cell(point, 8) {
            self.flow_cache.remove(&cell);
        }
    }

    /// 将目标点量化到 `block` 格方块中心的规范坐标（用于共享流场目标单元）。
    fn quantized_flow_point(&self, p: Vec2, block: i32) -> Vec2 {
        let block = block.max(1);
        let Some((cx, cz)) = self.nav_grid.world_to_cell(p) else {
            return p;
        };
        let w = self.nav_grid.width() as i32;
        let d = self.nav_grid.depth() as i32;
        if w <= 0 || d <= 0 {
            return p;
        }
        let qx = (cx.div_euclid(block) * block + block / 2).clamp(0, w - 1);
        let qz = (cz.div_euclid(block) * block + block / 2).clamp(0, d - 1);
        let cell = self.nav_grid.cell_size();
        let o = self.nav_grid.origin();
        Vec2::new(o.x + (qx as f32 + 0.5) * cell, o.y + (qz as f32 + 0.5) * cell)
    }

    /// 解析流场目标点所在可通行单元；相同目标点（同队/同部署连续单位）走单条目缓存。
    fn resolve_flow_target_cell(&mut self, point: Vec2) -> Option<(i32, i32)> {
        let key = ((point.x.to_bits() as u64) << 32) | point.y.to_bits() as u64;
        if let Some((cached_key, cell)) = self.goal_cell_cache
            && cached_key == key
        {
            return Some(cell);
        }
        let cell = self.resolve_walkable_cell(point, 8)?;
        self.goal_cell_cache = Some((key, cell));
        Some(cell)
    }

    /// 地形合法移动：目标位置必须在可通行单元，且与当前单元可 `can_step`；
    /// 否则尝试仅 X / 仅 Z 滑动，仍不行则原地不动。
    fn try_move_xz(&self, cur: Vec2, desired: Vec2) -> Vec2 {
        self.try_move_xz_cached(cur, None, desired)
    }

    fn try_move_xz_cached(
        &self,
        cur: Vec2,
        cur_cell: Option<(i32, i32)>,
        desired: Vec2,
    ) -> Vec2 {
        if !cur.is_finite() || !desired.is_finite() {
            return cur;
        }
        let Some(mut cell) = cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)) else {
            return cur;
        };
        if !self.nav_grid.is_walkable(cell.0, cell.1) {
            return cur;
        }
        let delta = desired - cur;
        let dist = delta.length();
        if !dist.is_finite() || dist <= 1e-9 {
            return cur;
        }
        // 大步长（如 LOD 倍乘 dt 或高速骑兵）拆分为不超过半格的子步，
        // 避免终点跨两个导航格被 can_step 拒绝而侧滑/漂移。
        let max_seg = (self.nav_grid.cell_size() * 0.5).max(0.25);
        if dist <= max_seg {
            return self.try_move_xz_segment(cur, cell, desired);
        }
        let dir = delta / dist;
        let steps = ((dist / max_seg).ceil() as usize).clamp(2, 64);
        let seg_len = dist / steps as f32;
        let mut pos = cur;
        for step in 0..steps {
            let target = if step + 1 == steps {
                desired
            } else {
                pos + dir * seg_len
            };
            let next = self.try_move_xz_segment(pos, cell, target);
            if (next - pos).length() <= 1e-6 {
                break;
            }
            pos = next;
            let Some(next_cell) = self.nav_grid.world_to_cell(pos) else {
                break;
            };
            cell = next_cell;
        }
        pos
    }

    fn try_move_xz_segment(&self, cur: Vec2, cur_cell: (i32, i32), desired: Vec2) -> Vec2 {
        let legal = |cand: Vec2| -> bool {
            match self.nav_grid.world_to_cell(cand) {
                Some(cell) if cell == cur_cell => true,
                Some(cell) => {
                    self.nav_grid.is_walkable(cell.0, cell.1)
                        && self.nav_grid.can_step(cur_cell, cell)
                }
                None => false,
            }
        };
        if legal(desired) {
            return desired;
        }
        let slide_x = Vec2::new(desired.x, cur.y);
        if (slide_x.x - cur.x).abs() > 1e-6 && legal(slide_x) {
            return slide_x;
        }
        let slide_z = Vec2::new(cur.x, desired.y);
        if (slide_z.y - cur.y).abs() > 1e-6 && legal(slide_z) {
            return slide_z;
        }
        cur
    }

    fn bump_stuck(&mut self, idx: usize) -> u32 {
        let u = &mut self.units[idx];
        u.stuck_ticks = u.stuck_ticks.saturating_add(1);
        u.stuck_ticks
    }

    /// 位于不可行走/界外单元时，朝最近可行走单元中心脱离；返回是否移动。
    fn escape_unwalkable(&mut self, idx: usize, dt: f32) -> bool {
        let (alive, cur, yaw, speed, old_y) = {
            let u = &self.units[idx];
            (
                u.alive,
                Vec2::new(u.pos.x, u.pos.z),
                u.yaw,
                u.stats.speed,
                u.pos.y,
            )
        };
        if !alive || !cur.is_finite() {
            return false;
        }
        if self.is_walkable_at(cur) {
            return false;
        }
        let Some((_, target_cell)) = self
            .resolve_walkable_cell(cur, 8)
            .map(|c| (c, self.nav_grid.cell_center(c.0, c.1)))
        else {
            return false;
        };
        let delta = target_cell - cur;
        let dist = delta.length();
        if !dist.is_finite() || dist <= ARRIVE_EPS {
            return false;
        }
        let step_speed = if speed.is_finite() && speed > 0.0 {
            speed
        } else {
            0.1
        };
        let step = (step_speed * dt).min(dist);
        if !step.is_finite() || step <= 0.0 {
            return false;
        }
        let dir = delta / dist;
        let new_xz = cur + dir * step;
        if !new_xz.is_finite() {
            return false;
        }
        let new_y = match self.nav_grid.world_to_cell(new_xz) {
            Some(c) => match self.nav_grid.height(c.0, c.1) {
                Some(h) if h.is_finite() => h,
                _ => old_y,
            },
            None => old_y,
        };
        let target_yaw = delta.x.atan2(delta.y);
        let new_yaw = smooth_yaw(yaw, target_yaw, TURN_RATE * dt);
        {
            let u = &mut self.units[idx];
            u.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
            u.yaw = new_yaw;
            u.stuck_ticks = 0;
        }
        true
    }

    /// 朝 `dest` 移动一个 tick；`flow_target` 存在时远端沿缓存流场前进，
    /// 近端直接收敛到阵型槽位/目标；路径不可达时不回退直线（返回 Unreachable）。
    fn steer_unit(
        &mut self,
        idx: usize,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            idx,
            dest,
            flow_target,
            direct_radius,
            speed,
            dt,
            false,
            Vec2::ZERO,
        )
    }

    /// 阵型槽位移动：流场采样/可达性判定使用“小队阵型锚点 = 自身位置 - 槽位偏移”，
    /// 使全队沿同一流场方向平移，而不是各自朝目标格收敛导致行军途中阵型被压扁。
    #[allow(clippy::too_many_arguments)]
    fn steer_formation(
        &mut self,
        idx: usize,
        dest_slot: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        slot: Vec2,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            idx,
            dest_slot,
            flow_target,
            direct_radius,
            speed,
            dt,
            false,
            slot,
        )
    }

    /// 追逐移动目标时优先直线推进，仅在受阻时按需计算流场（避免目标跨格频繁重算）。
    fn steer_pursuit(
        &mut self,
        idx: usize,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
    ) -> SteerOutcome {
        self.steer_unit_internal(
            idx,
            dest,
            flow_target,
            direct_radius,
            speed,
            dt,
            true,
            Vec2::ZERO,
        )
    }

    /// 应用一次合法位移并更新贴地高度、朝向与卡死计数。
    fn apply_steer_move(
        &mut self,
        idx: usize,
        new_xz: Vec2,
        moved_vec: Vec2,
        old_y: f32,
        yaw: f32,
        dt: f32,
    ) -> SteerOutcome {
        let new_y = match self.nav_grid.surface_height_at_world(new_xz) {
            Some(h) if h.is_finite() => h,
            _ => old_y,
        };
        let target_yaw = moved_vec.x.atan2(moved_vec.y);
        let new_yaw = smooth_yaw(yaw, target_yaw, TURN_RATE * dt);
        let u = &mut self.units[idx];
        u.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
        u.yaw = new_yaw;
        u.stuck_ticks = 0;
        SteerOutcome::Moved
    }

    #[allow(clippy::too_many_arguments)]
    fn steer_unit_internal(
        &mut self,
        idx: usize,
        dest: Vec2,
        flow_target: Option<Vec2>,
        direct_radius: f32,
        speed: f32,
        dt: f32,
        direct_first: bool,
        formation_slot: Vec2,
    ) -> SteerOutcome {
        let (alive, cur, yaw, old_y) = {
            let u = &self.units[idx];
            (u.alive, Vec2::new(u.pos.x, u.pos.z), u.yaw, u.pos.y)
        };
        if !alive || !dest.is_finite() || !cur.is_finite() {
            return SteerOutcome::Blocked;
        }
        if !speed.is_finite() || speed <= 0.0 || !dt.is_finite() || dt <= 0.0 {
            return SteerOutcome::Blocked;
        }
        let delta = dest - cur;
        let dist = delta.length();
        if !dist.is_finite() {
            return SteerOutcome::Blocked;
        }
        if dist <= ARRIVE_EPS {
            self.units[idx].stuck_ticks = 0;
            return SteerOutcome::Arrived;
        }
        let direct_dir = delta / dist;
        let step = (speed * dt).min(dist);
        if !step.is_finite() || step <= 0.0 {
            return SteerOutcome::Blocked;
        }

        let mut flow_cell: Option<(i32, i32)> = None;
        let mut flow_probe_cell: Option<(i32, i32)> = None;
        let mut cur_cell: Option<(i32, i32)> = None;
        let mut near_target = true;
        let formation_anchor = cur - formation_slot;
        if let Some(ft) = flow_target {
            // 追击移动目标时把流场目标量化到块中心，减少流场反复整图重算。
            let flow_point = if direct_first
                && (ft - cur).length() > PURSUIT_FLOW_QUANTIZE_DISTANCE
            {
                self.quantized_flow_point(ft, PURSUIT_FLOW_BLOCK_CELLS)
            } else {
                ft
            };
            let Some(cell) = self.resolve_flow_target_cell(flow_point) else {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            };
            let Some(unit_cell) = self.nav_grid.world_to_cell(cur) else {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            };
            // 阵型移动以阵型锚点（全队同一位置）采样流场，保证各槽位沿同一方向平移；
            // 若锚点落入不可通行格，退回本单位所在格，避免整队误判不可达。
            let probe_point = if formation_slot.length_squared() > 1e-8 {
                formation_anchor
            } else {
                cur
            };
            let probe_cell = self
                .nav_grid
                .world_to_cell(probe_point)
                .filter(|c| self.nav_grid.is_walkable(c.0, c.1))
                .unwrap_or(unit_cell);
            if !self.reach.same_component(probe_cell, cell) {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            }
            cur_cell = Some(unit_cell);
            flow_probe_cell = Some(probe_cell);
            flow_cell = Some(cell);
            let d_ft = (ft - probe_point).length();
            near_target = d_ft <= direct_radius.max(0.5) || dist <= DIRECT_NEAR;
        }

        // 快路径：追逐目标且开阔地直达一步完全合法时直接前进，无需计算/查询流场。
        let mut direct_candidate: Option<Vec2> = None;
        if direct_first {
            let cand = self.try_move_xz_cached(cur, cur_cell, cur + direct_dir * step);
            if (cand - cur).length() >= step * 0.999 {
                return self.apply_steer_move(idx, cand, cand - cur, old_y, yaw, dt);
            }
            direct_candidate = Some(cand);
        }
        let mut flow_dir = Vec2::ZERO;
        if flow_target.is_some()
            && !near_target
            && let Some(cell) = flow_cell
        {
            let Some(step_cell) = flow_probe_cell
                .or_else(|| cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)))
            else {
                self.bump_stuck(idx);
                return SteerOutcome::Unreachable;
            };
            if let Some((reachable, fdir)) = self.flow_step_at(cell, step_cell) {
                if !reachable {
                    self.bump_stuck(idx);
                    return SteerOutcome::Unreachable;
                }
                flow_dir = fdir;
            }
        }
        let dir = if flow_target.is_some()
            && !near_target
            && flow_dir.length_squared() > 1e-8
        {
            flow_dir
        } else {
            direct_dir
        };
        let (mut new_xz, mut moved_vec) = if dir == direct_dir {
            let cand = match direct_candidate {
                Some(cand) => cand,
                None => self.try_move_xz_cached(cur, cur_cell, cur + direct_dir * step),
            };
            (cand, cand - cur)
        } else {
            let cand = self.try_move_xz_cached(cur, cur_cell, cur + dir * step);
            (cand, cand - cur)
        };
        if moved_vec.length() <= 1e-6 {
            // 直达/流场受阻时按需补算流场方向绕行。
            if flow_dir.length_squared() <= 1e-8
                && let Some(cell) = flow_cell
            {
                let Some(step_cell) = flow_probe_cell
                    .or_else(|| cur_cell.or_else(|| self.nav_grid.world_to_cell(cur)))
                else {
                    self.bump_stuck(idx);
                    return SteerOutcome::Unreachable;
                };
                if let Some((reachable, fdir)) = self.flow_step_at(cell, step_cell) {
                    if !reachable {
                        self.bump_stuck(idx);
                        return SteerOutcome::Unreachable;
                    }
                    flow_dir = fdir;
                }
            }
            if flow_dir.length_squared() > 1e-8 && (dir - flow_dir).length() > 1e-3 {
                let cand = self.try_move_xz_cached(cur, cur_cell, cur + flow_dir * step);
                let mv = cand - cur;
                if mv.length() > 1e-6 {
                    new_xz = cand;
                    moved_vec = mv;
                }
            }
        }
        if moved_vec.length() <= 1e-6 {
            // 沿垂直方向滑动，避免凸角锁死。
            let (s, c) = std::f32::consts::FRAC_PI_2.sin_cos();
            for sign in [1.0f32, -1.0f32] {
                let (ss, cc) = (s * sign, c);
                let perp = Vec2::new(dir.x * cc - dir.y * ss, dir.x * ss + dir.y * cc);
                let cand = self.try_move_xz_cached(cur, cur_cell, cur + perp * step);
                let mv = cand - cur;
                if mv.length() > 1e-6 {
                    new_xz = cand;
                    moved_vec = mv;
                    break;
                }
            }
        }
        let moved_len = moved_vec.length();
        if !moved_len.is_finite() || moved_len <= 1e-6 {
            self.bump_stuck(idx);
            return SteerOutcome::Blocked;
        }
        self.apply_steer_move(idx, new_xz, moved_vec, old_y, yaw, dt)
    }

    // -----------------------------------------------------------------------
    // AI / 指令行为与移动
    // -----------------------------------------------------------------------

    /// 清理小队成员的当前目标（进入溃逃/重整时调用）。
    fn clear_squad_member_targets(&mut self, sid: usize) {
        let Some(sq) = self.squads.get(sid) else {
            return;
        };
        let members = sq.members.clone();
        for uid in members {
            if let Some(u) = self.units.get_mut(uid.0 as usize) {
                u.target = None;
            }
        }
    }

    /// 小队从溃逃中重整：恢复士气并重新开始索敌。
    fn rally_squad(&mut self, sid: usize) {
        let members = {
            let Some(sq) = self.squads.get_mut(sid) else {
                return;
            };
            sq.routing = false;
            sq.calm_ticks = 0;
            sq.morale = sq.morale.max(MORALE_RALLY_VALUE);
            sq.target = None;
            sq.cleanup_target = None;
            sq.cleanup_sweep = None;
            sq.next_target_refresh = self.tick_index;
            sq.members.clone()
        };
        for uid in members {
            if let Some(u) = self.units.get_mut(uid.0 as usize)
                && u.alive
            {
                u.target = None;
                u.avoid_targets.clear();
                u.stuck_ticks = 0;
            }
        }
    }

    /// 将坐标夹到导航地图内部（留 2m 边距），用于溃逃目标。
    fn clamp_to_map(&self, p: Vec2) -> Vec2 {
        let cell = self.nav_grid.cell_size();
        let w = self.nav_grid.width() as f32 * cell;
        let d = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite() || cell <= 0.0 || !w.is_finite() || !d.is_finite() || w <= 0.0 || d <= 0.0
        {
            return p;
        }
        let o = self.nav_grid.origin();
        let mx = (w * 0.5).min(2.0);
        let mz = (d * 0.5).min(2.0);
        Vec2::new(
            p.x.clamp(o.x + mx, o.x + w - mx),
            p.y.clamp(o.y + mz, o.y + d - mz),
        )
    }

    /// 更新各小队的士气崩溃/溃逃/重整状态（每 tick 在共享索敌前执行）。
    fn update_squad_rout(&mut self, tick_index: u64, scratch: &mut Vec<u32>) {
        let squad_total = self.squads.len();
        for sid in 0..squad_total {
            let leader_idx = {
                let Some(sq) = self.squads.get(sid) else {
                    continue;
                };
                sq.members.iter().copied().find_map(|id| {
                    self.units
                        .get(id.0 as usize)
                        .filter(|u| u.alive)
                        .map(|_| id.0 as usize)
                })
            };
            let Some(leader_idx) = leader_idx else {
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.target = None;
                    sq.cleanup_target = None;
                    sq.cleanup_sweep = None;
                    sq.routing = false;
                    sq.calm_ticks = 0;
                }
                continue;
            };
            let (team, leader_pos, stats) = {
                let u = &self.units[leader_idx];
                (u.team, u.pos, u.stats)
            };
            let leader_pos2 = Vec2::new(leader_pos.x, leader_pos.z);
            let (routing, due, initial, morale) = {
                let sq = &self.squads[sid];
                (
                    sq.routing,
                    tick_index >= sq.next_target_refresh,
                    sq.initial_members,
                    sq.morale,
                )
            };

            if routing {
                if !due {
                    continue;
                }
                // 只在局部威胁范围内统计敌人：避免每支溃逃小队全局扫描 10 万级敌群。
                let scan_radius = stats.vision_range.max(24.0) * 1.5;
                self.acquire_grid
                    .collect_enemies(team, leader_pos2, scan_radius, scratch);
                let (nearest, repulse) = nearby_enemies_summary(
                    &self.units,
                    scratch,
                    team,
                    leader_pos2,
                );
                let (retarget_due, last_damage) = {
                    let sq = &self.squads[sid];
                    (tick_index >= sq.rout_next_retarget, sq.last_damage_tick)
                };
                let since_damage = tick_index.saturating_sub(last_damage);
                let next_calm = if since_damage >= u64::from(ROUT_CALM_TICKS) {
                    ROUT_CALM_TICKS
                } else {
                    0
                };
                if retarget_due {
                    if let Some(sq) = self.squads.get_mut(sid) {
                        sq.rout_next_retarget =
                            tick_index.saturating_add(ROUT_RETARGET_TICKS);
                    }
                    // 远离附近敌群的整体合力方向（被包围时退化为远离最近敌人）。
                    let flee_dir = if repulse.length_squared() > 0.04 {
                        Some(repulse.normalize())
                    } else {
                        nearest.and_then(|(enemy_id, _)| {
                            let epos = self.units[enemy_id.0 as usize].pos;
                            let d = leader_pos2 - Vec2::new(epos.x, epos.z);
                            let len = d.length();
                            (len.is_finite() && len > 1e-4).then(|| d / len)
                        })
                    };
                    if let Some(dir) = flee_dir {
                        let existing = self.squads[sid].rout_target;
                        let to_target = existing - leader_pos2;
                        let target_len = to_target.length();
                        // 滞回：新方向与当前撤离方向大角度冲突时保留原方向，避免敌群中折返；
                        // 但若原目标正朝向最近敌人（威胁换侧/被包围），立即改向。
                        let toward_nearest = nearest
                            .map(|(enemy_id, _)| {
                                let epos = self.units[enemy_id.0 as usize].pos;
                                let to_enemy =
                                    Vec2::new(epos.x, epos.z) - leader_pos2;
                                to_target.dot(to_enemy) > 0.0
                            })
                            .unwrap_or(false);
                        let keep_direction = target_len > 4.0
                            && to_target.dot(dir) < 0.2 * target_len
                            && !toward_nearest;
                        if !keep_direction {
                            let target =
                                self.clamp_to_map(leader_pos2 + dir * ROUT_FLEE_DISTANCE);
                            if let Some(sq) = self.squads.get_mut(sid) {
                                sq.rout_target = target;
                            }
                        }
                    }
                }
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.calm_ticks = next_calm;
                    sq.next_target_refresh =
                        tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
                if next_calm >= ROUT_CALM_TICKS {
                    self.rally_squad(sid);
                }
                continue;
            }

            if initial >= MIN_ROUT_SQUAD_SIZE && morale <= MORALE_ROUT_THRESHOLD {
                // 士气崩溃：向远离附近敌群的方向撤离，不再执行进攻指令。
                let scan_radius = stats.vision_range.max(24.0) * 1.5;
                self.acquire_grid
                    .collect_enemies(team, leader_pos2, scan_radius, scratch);
                let (nearest, repulse) =
                    nearby_enemies_summary(&self.units, scratch, team, leader_pos2);
                let flee_dir = if repulse.length_squared() > 0.04 {
                    Some(repulse.normalize())
                } else {
                    nearest.and_then(|(enemy_id, _)| {
                        let epos = self.units[enemy_id.0 as usize].pos;
                        let d = leader_pos2 - Vec2::new(epos.x, epos.z);
                        let len = d.length();
                        (len.is_finite() && len > 1e-4).then(|| d / len)
                    })
                };
                let rout_target = match flee_dir {
                    Some(dir) => self.clamp_to_map(leader_pos2 + dir * ROUT_FLEE_DISTANCE),
                    None => leader_pos2,
                };
                self.clear_squad_member_targets(sid);
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.routing = true;
                    sq.rout_target = rout_target;
                    sq.rout_next_retarget = tick_index.saturating_add(ROUT_RETARGET_TICKS);
                    sq.calm_ticks = 0;
                    sq.target = None;
                    sq.cleanup_target = None;
                    sq.cleanup_sweep = None;
                    sq.next_target_refresh =
                        tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
            }
        }
    }

    /// 刷新到期或失效的小队共享目标（每 tick 在单位决策前执行一次）。
    fn refresh_squad_targets(
        &mut self,
        terrain: &dyn TerrainQuery,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        self.update_squad_rout(tick_index, scratch);
        let squad_total = self.squads.len();
        for sid in 0..squad_total {
            let stance = self.squads[sid].stance;
            if stance == Stance::HoldFire {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            }
            if self.squads[sid].routing {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            }
            let leader = self.squads[sid].members.iter().copied().find(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive)
                    .unwrap_or(false)
            });
            let Some(leader_id) = leader else {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            };
            let leader_idx = leader_id.0 as usize;
            let stats = self.units[leader_idx].stats;
            let (leader_team, leader_pos2) = {
                let u = &self.units[leader_idx];
                (u.team, Vec2::new(u.pos.x, u.pos.z))
            };
            let order = self.squads[sid].order.clone();
            let order_offset = self.squads[sid].order_offset;
            let attack_move_dest = match &order {
                Some(Order::AttackMove { target }) => Some(*target),
                _ => None,
            };
            let is_charge = matches!(order, Some(Order::Charge { .. }));
            let radius = if is_charge {
                stats.vision_range
            } else {
                auto_acquire_radius(stats, stance)
            };
            let due = tick_index >= self.squads[sid].next_target_refresh;
            let cached = self.squads[sid].target;
            let cached_ok = match cached {
                Some(t) => self.quick_target_usable(leader_idx, t, radius, tick_index),
                None => false,
            };
            if !due {
                if cached.is_some() && !cached_ok {
                    // 目标失效/超视野/被避开：清空并尽快重索（最多 3 tick 错峰延迟）。
                    self.squads[sid].target = None;
                    let stagger = sid as u64 % 4;
                    self.squads[sid].next_target_refresh = tick_index.saturating_add(stagger);
                }
                continue;
            }
            let cur = if cached_ok { cached } else { None };
            let target =
                self.acquire_for_origin(leader_idx, cur, radius, terrain, tick_index, scratch);
            self.squads[sid].target = target;
            self.squads[sid].next_target_refresh = tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);

            // 到达攻击移动目标点后若常规视野内没有敌人，转为清剿：
            // 1) 附近存在导航可达敌人（忽略 LOS）时直接追近；
            // 2) 附近无可达敌人且视野内也没有被墙隔开的敌人时，向地图中心集结，
            //    让双方残兵重新接触，避免远距离追逐移动目标导致永久僵持；
            // 3) 视野内存在被墙/断崖隔开的敌人时保持原驻守语义。
            let leader_slot = self.units[leader_idx].slot_offset;
            let leader_anchor = leader_pos2 - order_offset - leader_slot;
            let near_dest = attack_move_dest
                .is_some_and(|dest| (leader_anchor - dest).length() <= DIRECT_NEAR + 1.0);
            if near_dest {
                self.squads[sid].reached_dest = true;
            }
            let prior_sweep = self.squads[sid].cleanup_sweep;
            let mut cleanup = None;
            // 一旦进入清剿集结状态就保留集结点，直到新指令/溃逃/姿态切换，
            // 避免击杀目标后因远离原 dest 又折返、到达后再往中心跑的往复。
            let mut sweep = prior_sweep;
            if attack_move_dest.is_none() || stance != Stance::Aggressive {
                sweep = None;
            }
            if target.is_none()
                && stance == Stance::Aggressive
                && attack_move_dest.is_some()
            {
                let prev_cleanup = self.squads[sid].cleanup_target;
                let existing = prev_cleanup.filter(|&t| {
                    is_valid_enemy_target(&self.units, leader_team, t)
                        && !avoid_unreachable(
                            &self.units[leader_idx].avoid_targets,
                            t,
                            tick_index,
                        )
                        && {
                            let u = &self.units[t.0 as usize];
                            let cpos = Vec2::new(u.pos.x, u.pos.z);
                            (cpos - leader_pos2).length() <= CLEANUP_LEASH_RADIUS
                        }
                });
                if existing.is_some() {
                    cleanup = existing;
                } else {
                    // 用小队目标中心判定到达（成员槽位可能因伤亡/位移偏离自身槽位）。
                    let was_sweeping = prior_sweep.is_some();
                    if near_dest || was_sweeping {
                        let avoid = &self.units[leader_idx].avoid_targets;
                        let exclude_until = tick_index.saturating_add(LOS_AVOID_TICKS);
                        if let Some(leader_cell) = self.nav_grid.world_to_cell(leader_pos2) {
                            let nav = &self.nav_grid;
                            let reach = &self.reach;
                            cleanup = self
                                .acquire_grid
                                .nearest_enemy(
                                    leader_team,
                                    leader_pos2,
                                    CLEANUP_ENGAGE_RADIUS,
                                    Some((avoid, exclude_until)),
                                    |_, p| {
                                        nav.world_to_cell(p)
                                            .map(|cell| reach.same_component(leader_cell, cell))
                                            .unwrap_or(false)
                                    },
                                )
                                .map(|(id, _)| UnitId(id));
                        }
                        if cleanup.is_none() {
                            let auto_radius = auto_acquire_radius(stats, stance);
                            self.acquire_grid.collect_enemies(
                                leader_team,
                                leader_pos2,
                                auto_radius,
                                scratch,
                            );
                            let has_close_blocked = scratch.iter().any(|&uid| {
                                self.units
                                    .get(uid as usize)
                                    .map(|u| u.alive && u.team != leader_team)
                                    .unwrap_or(false)
                            });
                            if !has_close_blocked {
                                sweep = Some(self.map_center());
                            }
                        }
                    }
                }
            }
            self.squads[sid].cleanup_target = cleanup;
            self.squads[sid].cleanup_sweep = sweep;
        }
    }

    /// 导航地图中心点（清剿集结点）。
    fn map_center(&self) -> Vec2 {
        let cell = self.nav_grid.cell_size();
        let w = self.nav_grid.width() as f32 * cell;
        let d = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite()
            || cell <= 0.0
            || !w.is_finite()
            || !d.is_finite()
            || w <= 0.0
            || d <= 0.0
        {
            return Vec2::ZERO;
        }
        let o = self.nav_grid.origin();
        self.clamp_to_map(Vec2::new(o.x + w * 0.5, o.y + d * 0.5))
    }

    /// 小队当前的清剿集结点（无则返回 None）。
    fn cleanup_sweep_for(&self, idx: usize) -> Option<Vec2> {
        let u = self.units.get(idx)?;
        if !u.alive {
            return None;
        }
        let sid = u.squad?;
        let sq = self.squads.get(sid.0 as usize)?;
        if !matches!(sq.order, Some(Order::AttackMove { .. }))
            || sq.stance != Stance::Aggressive
            || sq.routing
        {
            return None;
        }
        sq.cleanup_sweep
    }

    /// 成员是否可执行小队登记的清剿目标（已到达目标后由小队统一登记，成员直接执行）。
    fn cleanup_target_for(&self, idx: usize, tick_index: u64) -> Option<UnitId> {
        let u = self.units.get(idx)?;
        if !u.alive {
            return None;
        }
        let sid = u.squad?;
        let sq = self.squads.get(sid.0 as usize)?;
        if !matches!(sq.order, Some(Order::AttackMove { .. }))
            || sq.stance != Stance::Aggressive
            || sq.routing
        {
            return None;
        }
        let target = sq.cleanup_target?;
        if !is_valid_enemy_target(&self.units, u.team, target) {
            return None;
        }
        // 清剿目标允许忽略普通 LOS 避让继续靠近，但真正不可达时放弃该成员。
        if avoid_unreachable(&u.avoid_targets, target, tick_index) {
            return None;
        }
        Some(target)
    }

    fn update_ai_and_movement(
        &mut self,
        terrain: &dyn TerrainQuery,
        dt: f32,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        let unit_total = self.units.len();
        let momentum_steps = [
            MomentumStep::for_dt(dt),
            MomentumStep::for_dt(dt * 2.0),
            MomentumStep::for_dt(dt * 4.0),
        ];
        for idx in 0..unit_total {
            if !self.units[idx].alive {
                continue;
            }
            // 模拟 LOD：L1/L2 小队按 SquadId 哈希相位错峰降频更新，移动步长按 dt 倍乘补偿；
            // 攻击冷却在 update_combat 中每 tick 统一递减，避免 LOD 量化攻击间隔。
            let stride = self.units[idx].lod_stride.max(1) as u64;
            let phase = self.units[idx].lod_phase as u64;
            if stride > 1 && tick_index % stride != phase {
                continue;
            }
            let dt = dt * stride as f32;
            let momentum_step = momentum_steps[((stride as usize).saturating_sub(1)).min(2)];
            let start_pos = self.units[idx].pos;
            let start_xz = Vec2::new(start_pos.x, start_pos.z);
            if self.escape_unwalkable(idx, dt) {
                self.update_unit_momentum(idx, start_xz, momentum_step);
                self.units[idx].state = UnitState::Moving;
                self.units[idx].charge = 0.0;
                continue;
            }

            let (
                order,
                stance,
                formation_radius,
                routing,
                rout_target,
                order_offset,
                reached_dest,
                slot,
                team,
                mut stats,
                cur_target,
                charge,
                stagger,
                impact_cooldown,
                kind,
            ) = {
                let u = &self.units[idx];
                let (
                    order,
                    stance,
                    formation_radius,
                    routing,
                    rout_target,
                    order_offset,
                    reached_dest,
                ) = match u.squad {
                    Some(sid) => match self.squads.get(sid.0 as usize) {
                        Some(sq) => (
                            sq.order.clone(),
                            sq.stance,
                            sq.formation_radius,
                            sq.routing,
                            sq.rout_target,
                            sq.order_offset,
                            sq.reached_dest,
                        ),
                        None => (
                            u.order.clone(),
                            u.stance,
                            0.0,
                            false,
                            Vec2::ZERO,
                            Vec2::ZERO,
                            false,
                        ),
                    },
                    None => (
                        u.order.clone(),
                        u.stance,
                        0.0,
                        false,
                        Vec2::ZERO,
                        Vec2::ZERO,
                        false,
                    ),
                };
                (
                    order,
                    stance,
                    formation_radius,
                    routing,
                    rout_target,
                    order_offset,
                    reached_dest,
                    u.slot_offset,
                    u.team,
                    u.stats,
                    u.target,
                    u.charge,
                    u.stagger,
                    u.impact_cooldown,
                    u.kind,
                )
            };
            let cur_pos = start_pos;
            // 动量系统：碰撞失调降低移速（所有兵种通用）；骑兵冲锋再叠加移速加成。
            if stagger > 0.0 {
                stats.speed *= (1.0 - STAGGER_SPEED_SLOW * stagger.clamp(0.0, 1.0)).max(0.2);
            }
            if !routing && kind == UnitKind::Cavalry {
                stats.speed *= 1.0 + CAVALRY_CHARGE_SPEED_BONUS * charge.clamp(0.0, 1.0);
            }
            // 压入接触：高冲锋骑兵或冲锋指令下的近战单位不提前停在攻击距离外，
            // 而是保持冲势直到身体接触，由动量碰撞结算冲撞伤害、击退与减速。
            let pressing = stats.projectile_speed <= 0.0
                && stagger < PRESS_STAGGER_LIMIT
                && impact_cooldown <= 0.0
                && (order
                    .as_ref()
                    .is_some_and(|o| matches!(o, Order::Charge { .. }))
                    || (kind == UnitKind::Cavalry && charge >= PRESS_CHARGE_MIN));
            let pos2 = start_xz;
            // 单位相对共享指令目标的总偏移 = 小队编组偏移 + 小队内阵型槽位。
            let slot_total = order_offset + slot;
            if routing {
                // 溃逃：只向撤离点移动，不索敌、不执行原进攻指令。
                // 溃逃按撤离方向直线移动（受阻时滑步），不申请流场：
                // 每支溃逃小队撤离点不同，若逐个建流场会持续触发整图计算尖峰。
                let outcome = self.steer_unit(
                    idx,
                    rout_target,
                    None,
                    0.0,
                    stats.speed * ROUT_SPEED_MULT,
                    dt,
                );
                let _ = self.resolve_order_steer(idx, outcome, rout_target);
                self.update_unit_momentum(idx, start_xz, momentum_step);
                let u = &mut self.units[idx];
                u.target = None;
                u.state = UnitState::Routing;
                u.charge = 0.0;
                continue;
            }
            // 以该单位的“活跃更新序号”计算索敌/LOS 刷新相位：stride=1 时等价于原 tick_index 节奏，
            // stride>1 时按活跃 tick 轮转，避免与 tick 周期混叠导致部分单位永不刷新。
            let active_tick = tick_index / stride;
            let refresh = active_tick
                .wrapping_add(idx as u64)
                .is_multiple_of(ACQUIRE_STRIDE);
            let auto_radius = auto_acquire_radius(stats, stance);
            let mut new_target: Option<UnitId> = None;
            let mut moved = false;

            match &order {
                Some(Order::Hold) | Some(Order::Stop) => {
                    if stance != Stance::HoldFire {
                        new_target = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                    }
                }
                Some(Order::Move { target: dest }) => {
                    if stance != Stance::HoldFire {
                        new_target = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                    }
                    let dest_slot = *dest + slot_total;
                    let outcome = self.steer_formation(
                        idx,
                        dest_slot,
                        Some(*dest),
                        formation_radius,
                        slot_total,
                        stats.speed,
                        dt,
                    );
                    moved |= self.resolve_order_steer(idx, outcome, *dest);
                }
                Some(Order::AttackMove { target: dest }) => {
                    // 行军阶段（尚未抵达目标阵位、也不在清剿阶段）：
                    // 保持阵型槽位推进，仅攻击自身射程内的敌人；不能因为小队共享目标在视野内
                    // 就让全体成员脱离阵型追向同一个敌人坐标，否则整队会挤成一条长队/团块。
                    let dest_slot = *dest + slot_total;
                    let at_dest = (((pos2 - slot_total) - *dest).length()) <= DIRECT_NEAR;
                    let still_marching = if self.units[idx].squad.is_some() {
                        !reached_dest
                    } else {
                        !at_dest
                    };
                    let in_cleanup = self.cleanup_sweep_for(idx).is_some()
                        || self.cleanup_target_for(idx, tick_index).is_some();
                    if stance == Stance::Aggressive && still_marching && !in_cleanup {
                        let enemy = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: stats.attack_range,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                        let mut can_hit = false;
                        if let Some(enemy) = enemy {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            can_hit = !pressing
                                && dist <= stats.attack_range
                                && attack_line_clear(terrain, &stats, cur_pos, epos3);
                            new_target = Some(enemy);
                        }
                        if !can_hit {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                stats.speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    } else if stance == Stance::HoldFire {
                        let outcome = self.steer_formation(
                            idx,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            stats.speed,
                            dt,
                        );
                        moved |= self.resolve_order_steer(idx, outcome, *dest);
                    } else {
                        let (enemy, from_cleanup) = match self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        ) {
                            Some(enemy) => (Some(enemy), false),
                            None if stance == Stance::Aggressive => (
                                self.cleanup_target_for(idx, tick_index),
                                true,
                            ),
                            None => (None, false),
                        };
                        if let Some(enemy) = enemy {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            let can_hit = !(pressing && stance == Stance::Aggressive)
                                && dist <= stats.attack_range
                                && attack_line_clear(terrain, &stats, cur_pos, epos3);
                            if can_hit {
                                new_target = Some(enemy);
                            } else if stance == Stance::Aggressive {
                                // 清剿目标用纯直线追击（受阻滑步），不申请整图流场：
                                // 追移动目标若持续建流场会不断重算并挤占其他单位流场预算。
                                let outcome = if from_cleanup {
                                    self.steer_unit(idx, epos, None, 0.0, stats.speed, dt)
                                } else {
                                    self.steer_pursuit(
                                        idx,
                                        epos,
                                        Some(epos),
                                        0.0,
                                        stats.speed,
                                        dt,
                                    )
                                };
                                let res = self
                                    .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                moved |= res.moved;
                                if res.abandoned {
                                    new_target = None;
                                    // 敌人不可达/卡死：恢复向原行军目标推进。
                                    let dest_slot = *dest + slot_total;
                                    let o2 = self.steer_formation(
                                        idx,
                                        dest_slot,
                                        Some(*dest),
                                        formation_radius,
                                        slot_total,
                                        stats.speed,
                                        dt,
                                    );
                                    moved |= self.resolve_order_steer(idx, o2, *dest);
                                } else {
                                    new_target = Some(enemy);
                                }
                            } else {
                                // Defensive：射程外或无法攻击时继续朝目标行军。
                                new_target = Some(enemy);
                                let dest_slot = *dest + slot_total;
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    stats.speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        } else if let Some(point) = self.cleanup_sweep_for(idx) {
                            // 附近无可达敌人：向集结点（地图中心）靠拢，促成残兵再接触。
                            // 直线+滑步移动，不建流场（集结点固定且开阔，避免流场缓存抖动）。
                            let outcome =
                                self.steer_unit(idx, point, None, 0.0, stats.speed, dt);
                            moved |= self.resolve_order_steer(idx, outcome, point);
                        } else {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                stats.speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    }
                }
                Some(Order::AttackTarget { target: tid }) => {
                    if is_valid_enemy_target(&self.units, team, *tid) {
                        new_target = Some(*tid);
                        let tpos3 = self.units[tid.0 as usize].pos;
                        let tpos = Vec2::new(tpos3.x, tpos3.z);
                        let dist = (tpos - pos2).length();
                        let can_hit = !pressing
                            && dist <= stats.attack_range
                            && attack_line_clear(terrain, &stats, cur_pos, tpos3);
                        if !can_hit {
                            let outcome =
                                self.steer_pursuit(idx, tpos, Some(tpos), 0.0, stats.speed, dt);
                            match outcome {
                                SteerOutcome::Moved => moved = true,
                                SteerOutcome::Unreachable => {
                                    // 停止并记录状态，等待地形/目标变化后重试。
                                    self.units[idx].stuck_ticks = 0;
                                }
                                SteerOutcome::Blocked => {
                                    if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                                        self.replan_flow_target(tpos);
                                        self.units[idx].stuck_ticks = 0;
                                    }
                                }
                                SteerOutcome::Arrived => {}
                            }
                        }
                    } else if stance != Stance::HoldFire {
                        new_target = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                    }
                }
                Some(Order::Charge { target: dest }) => {
                    let charge_speed = stats.speed * CHARGE_SPEED_MULT;
                    let dest_slot = *dest + slot_total;
                    let at_dest = ((pos2 - slot_total) - *dest).length() <= 0.5;
                    if stance == Stance::HoldFire {
                        if !at_dest {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                charge_speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    } else {
                        let enemy = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: stats.vision_range,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                        if let Some(enemy) = enemy {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            let can_hit = !pressing
                                && dist <= stats.attack_range
                                && attack_line_clear(terrain, &stats, cur_pos, epos3);
                            if can_hit {
                                new_target = Some(enemy);
                            } else if at_dest {
                                // 抵达冲锋目标后继续追击附近敌人，清理残敌。
                                let outcome = self.steer_pursuit(
                                    idx,
                                    epos,
                                    Some(epos),
                                    0.0,
                                    charge_speed,
                                    dt,
                                );
                                let res = self
                                    .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                moved |= res.moved;
                                new_target = if res.abandoned { None } else { Some(enemy) };
                            } else {
                                // 冲锋途中按阵型/楔形整体推进，避免所有成员追向同一敌人坐标挤成细长队。
                                new_target = Some(enemy);
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    charge_speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        } else if !at_dest {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                charge_speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        }
                    }
                }
                Some(Order::Retreat { target: dest }) => {
                    new_target = None;
                    let dest_slot = *dest + slot_total;
                    let outcome = self.steer_formation(
                        idx,
                        dest_slot,
                        Some(*dest),
                        formation_radius,
                        slot_total,
                        stats.speed,
                        dt,
                    );
                    moved |= self.resolve_order_steer(idx, outcome, *dest);
                }
                // None 或防御性残留的 SetFormation/SetStance：待命/自动索敌。
                _ => {
                    if stance != Stance::HoldFire {
                        let enemy = self.acquire_auto(
                            AcquireCtx {
                                terrain,
                                idx,
                                cur_target,
                                refresh,
                                radius: auto_radius,
                                tick_index,
                                active_tick,
                            },
                            scratch,
                        );
                        new_target = enemy;
                        if let Some(enemy) = enemy
                            && stance == Stance::Aggressive
                        {
                            let epos3 = self.units[enemy.0 as usize].pos;
                            let epos = Vec2::new(epos3.x, epos3.z);
                            let dist = (epos - pos2).length();
                            let can_hit = !pressing
                                && dist <= stats.attack_range
                                && attack_line_clear(terrain, &stats, cur_pos, epos3);
                            if !can_hit {
                                let outcome =
                                    self.steer_pursuit(idx, epos, Some(epos), 0.0, stats.speed, dt);
                                let res = self
                                    .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                moved |= res.moved;
                                if res.abandoned {
                                    new_target = None;
                                }
                            }
                        }
                    }
                }
            }

            let u = &mut self.units[idx];
            u.target = new_target;
            u.state = if moved {
                UnitState::Moving
            } else {
                UnitState::Idle
            };
            // 骑兵冲锋值同时驱动冲锋移速/伤害加成；长矛兵只借用该值表现平端长矛冲锋姿态。
            if matches!(u.kind, UnitKind::Cavalry | UnitKind::Spearman) {
                if moved {
                    u.charge = (u.charge + dt / CAVALRY_CHARGE_BUILD_TIME).min(1.0);
                } else {
                    u.charge = (u.charge - dt / CAVALRY_CHARGE_DECAY_TIME).max(0.0);
                }
            } else {
                u.charge = 0.0;
            }
            self.update_unit_momentum(idx, start_xz, momentum_step);
        }
    }

    /// 根据本 tick 实际位移更新单位动量，并衰减撞击失调与撞击冷却。
    #[inline]
    fn update_unit_momentum(&mut self, idx: usize, start_xz: Vec2, step: MomentumStep) {
        let u = &mut self.units[idx];
        let cur = Vec2::new(u.pos.x, u.pos.z);
        let delta = cur - start_xz;
        if delta.length_squared() <= 1e-12
            && u.momentum.length_squared() <= 1e-6
            && u.stagger <= 0.0
            && u.impact_cooldown <= 0.0
        {
            return;
        }
        let mass = u.kind.mass();
        let target = if delta.is_finite() {
            delta * (mass * step.inv_dt)
        } else {
            Vec2::ZERO
        };
        let p = u.momentum + (target - u.momentum) * step.alpha;
        u.momentum = if p.is_finite() { p } else { Vec2::ZERO };
        u.stagger = (u.stagger - step.stagger_decay).max(0.0);
        u.impact_cooldown = (u.impact_cooldown - step.cooldown_decay).max(0.0);
    }

    fn mark_target_avoid(&mut self, idx: usize, target: UnitId, tick_index: u64, ttl: u64) {
        let u = &mut self.units[idx];
        let expires = tick_index.saturating_add(ttl);
        if let Some(entry) = u.avoid_targets.iter_mut().find(|(id, _)| *id == target) {
            entry.1 = expires;
        } else {
            if u.avoid_targets.len() >= MAX_AVOID_TARGETS {
                u.avoid_targets.remove(0);
            }
            u.avoid_targets.push((target, expires));
        }
    }

    fn resolve_target_steer(
        &mut self,
        idx: usize,
        outcome: SteerOutcome,
        flow_target: Vec2,
        target: UnitId,
        tick_index: u64,
    ) -> SteerResolution {
        match outcome {
            SteerOutcome::Moved => SteerResolution {
                moved: true,
                abandoned: false,
            },
            SteerOutcome::Arrived => SteerResolution {
                moved: false,
                abandoned: false,
            },
            SteerOutcome::Unreachable => {
                self.mark_target_avoid(idx, target, tick_index, UNREACHABLE_AVOID_TICKS);
                self.units[idx].stuck_ticks = 0;
                SteerResolution {
                    moved: false,
                    abandoned: true,
                }
            }
            SteerOutcome::Blocked => {
                if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                    self.replan_flow_target(flow_target);
                    self.units[idx].stuck_ticks = 0;
                    self.mark_target_avoid(idx, target, tick_index, UNREACHABLE_AVOID_TICKS);
                    SteerResolution {
                        moved: false,
                        abandoned: true,
                    }
                } else {
                    SteerResolution {
                        moved: false,
                        abandoned: false,
                    }
                }
            }
        }
    }

    fn resolve_order_steer(
        &mut self,
        idx: usize,
        outcome: SteerOutcome,
        flow_target: Vec2,
    ) -> bool {
        match outcome {
            SteerOutcome::Moved => true,
            SteerOutcome::Arrived => false,
            SteerOutcome::Unreachable => {
                self.units[idx].stuck_ticks = 0;
                false
            }
            SteerOutcome::Blocked => {
                if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                    self.replan_flow_target(flow_target);
                    self.units[idx].stuck_ticks = 0;
                }
                false
            }
        }
    }

    /// 单位是否可在当前 tick 直接复用目标（存活敌方、未被避开、自身有效）。
    fn shared_target_usable(&self, origin_idx: usize, target: UnitId, tick_index: u64) -> bool {
        let Some(origin) = self.units.get(origin_idx) else {
            return false;
        };
        if !origin.alive {
            return false;
        }
        let Some(t) = self.units.get(target.0 as usize) else {
            return false;
        };
        if !t.alive || t.team == origin.team || !t.pos.is_finite() {
            return false;
        }
        !avoid_active(&origin.avoid_targets, target, tick_index)
    }

    fn quick_target_usable(
        &self,
        origin_idx: usize,
        target: UnitId,
        radius: f32,
        tick_index: u64,
    ) -> bool {
        if !(radius > 0.0 && radius.is_finite()) {
            return false;
        }
        if !self.shared_target_usable(origin_idx, target, tick_index) {
            return false;
        }
        let origin = &self.units[origin_idx];
        let t = &self.units[target.0 as usize];
        let dx = t.pos.x - origin.pos.x;
        let dz = t.pos.z - origin.pos.z;
        let d2 = dx * dx + dz * dz;
        d2.is_finite() && d2 <= radius * radius
    }

    /// 从粗粒度索敌网格查询最近可见敌人；仅对必要候选做 LOS 检测。
    fn acquire_for_origin(
        &mut self,
        origin_idx: usize,
        cur_target: Option<UnitId>,
        radius: f32,
        terrain: &dyn TerrainQuery,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) -> Option<UnitId> {
        if !(radius > 0.0 && radius.is_finite()) {
            return None;
        }
        let (team, cur_pos, stats, alive) = {
            let u = self.units.get(origin_idx)?;
            (u.team, u.pos, u.stats, u.alive)
        };
        if !alive || !cur_pos.is_finite() {
            return None;
        }
        let pos2 = Vec2::new(cur_pos.x, cur_pos.z);
        self.units[origin_idx]
            .avoid_targets
            .retain(|&(_, expires)| expires > tick_index);

        // 1. 已有目标仍有效时只做一次 LOS 校验。
        if let Some(t) = cur_target
            && self.quick_target_usable(origin_idx, t, radius, tick_index)
        {
            let tp = self.units[t.0 as usize].pos;
            if attack_line_clear(terrain, &stats, cur_pos, tp) {
                return Some(t);
            }
            self.mark_target_avoid(origin_idx, t, tick_index, LOS_AVOID_TICKS);
        }

        // 2. 粗网格候选（已按阵营与精确半径过滤）。
        self.acquire_grid
            .collect_enemies(team, pos2, radius, scratch);
        if scratch.is_empty() {
            return None;
        }
        let radius2 = radius * radius;

        // 常见路径：不排序，直接单遍找最近候选，LOS 通过即返回。
        let nearest = {
            let units = &self.units;
            let avoid = &units[origin_idx].avoid_targets;
            let avoid_empty = avoid.is_empty();
            let mut best: Option<(f32, u32)> = None;
            for &uid in scratch.iter() {
                let Some(u) = units.get(uid as usize) else {
                    continue;
                };
                if !u.alive || u.team == team {
                    continue;
                }
                let dx = u.pos.x - pos2.x;
                let dz = u.pos.z - pos2.y;
                let d2 = dx * dx + dz * dz;
                if !d2.is_finite() || d2 > radius2 {
                    continue;
                }
                if !avoid_empty && avoid_active(avoid, UnitId(uid), tick_index) {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
                };
                if better {
                    best = Some((d2, uid));
                }
            }
            best.map(|(_, uid)| uid)
        };
        if let Some(uid) = nearest {
            let tp = self.units[uid as usize].pos;
            if attack_line_clear(terrain, &stats, cur_pos, tp) {
                return Some(UnitId(uid));
            }
        }

        // 3. 最近候选被遮挡（少见）：按距离+id 排序后线性扫描，最多记录 8 个遮挡目标。
        {
            let units = &self.units;
            let dist2_of = |uid: u32| -> f32 {
                match units.get(uid as usize) {
                    Some(u) => {
                        let dx = u.pos.x - pos2.x;
                        let dz = u.pos.z - pos2.y;
                        dx * dx + dz * dz
                    }
                    None => f32::INFINITY,
                }
            };
            scratch.sort_unstable_by(|&a, &b| {
                dist2_of(a).total_cmp(&dist2_of(b)).then_with(|| a.cmp(&b))
            });
        }
        let mut blocked = [UnitId(0); 8];
        let mut blocked_len = 0usize;
        let mut selected: Option<UnitId> = None;
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive || u.team == team {
                continue;
            }
            let dx = u.pos.x - pos2.x;
            let dz = u.pos.z - pos2.y;
            let d2 = dx * dx + dz * dz;
            if !d2.is_finite() || d2 > radius2 {
                continue;
            }
            let tid = UnitId(uid);
            if avoid_active(&self.units[origin_idx].avoid_targets, tid, tick_index) {
                continue;
            }
            if !attack_line_clear(terrain, &stats, cur_pos, u.pos) {
                if blocked_len < blocked.len() {
                    blocked[blocked_len] = tid;
                    blocked_len += 1;
                }
                continue;
            }
            selected = Some(tid);
            break;
        }
        for &tid in &blocked[..blocked_len] {
            self.mark_target_avoid(origin_idx, tid, tick_index, LOS_AVOID_TICKS);
        }
        selected
    }

    fn acquire_auto(&mut self, ctx: AcquireCtx<'_>, scratch: &mut Vec<u32>) -> Option<UnitId> {
        let AcquireCtx {
            terrain,
            idx,
            cur_target,
            refresh,
            radius,
            tick_index,
            active_tick,
        } = ctx;
        if !(radius > 0.0 && radius.is_finite()) {
            return None;
        }
        let (cur_pos, stats, squad) = {
            let u = &self.units[idx];
            (u.pos, u.stats, u.squad)
        };
        if !cur_pos.is_finite() {
            return None;
        }

        if let Some(sid) = squad
            && let Some(squad) = self.squads.get(sid.0 as usize)
        {
            // 小队成员优先复用共享目标，避免每单位重复索敌。
            if let Some(t) = squad.target {
                if self.quick_target_usable(idx, t, radius, tick_index) {
                    let los_due = active_tick
                        .wrapping_add((idx as u64).wrapping_mul(7))
                        .is_multiple_of(MEMBER_LOS_CHECK_STRIDE);
                    let tp = self.units[t.0 as usize].pos;
                    if !(los_due && !attack_line_clear(terrain, &stats, cur_pos, tp)) {
                        return Some(t);
                    }
                    self.mark_target_avoid(idx, t, tick_index, LOS_AVOID_TICKS);
                }
                // 共享目标不可用（成员 LOS 被挡/避开）：保留单位级缓存与兜底查询。
                if let Some(t) = cur_target
                    && self.quick_target_usable(idx, t, radius, tick_index)
                {
                    if !refresh {
                        return Some(t);
                    }
                    let tp = self.units[t.0 as usize].pos;
                    if attack_line_clear(terrain, &stats, cur_pos, tp) {
                        return Some(t);
                    }
                    self.mark_target_avoid(idx, t, tick_index, LOS_AVOID_TICKS);
                }
                if refresh {
                    return self
                        .acquire_for_origin(idx, None, radius, terrain, tick_index, scratch);
                }
                return None;
            }
            // 小队暂无共享目标：由小队级错峰刷新统一查询，成员不再各自扫图。
            return None;
        }

        // 单兵：沿用按单位 id 错峰的刷新节奏。
        if let Some(t) = cur_target
            && self.quick_target_usable(idx, t, radius, tick_index)
        {
            if !refresh {
                return Some(t);
            }
            let tp = self.units[t.0 as usize].pos;
            if attack_line_clear(terrain, &stats, cur_pos, tp) {
                return Some(t);
            }
            self.mark_target_avoid(idx, t, tick_index, LOS_AVOID_TICKS);
        }
        if !refresh {
            return None;
        }
        self.acquire_for_origin(idx, None, radius, terrain, tick_index, scratch)
    }

    // -----------------------------------------------------------------------
    // 群体分离
    // -----------------------------------------------------------------------

    /// 返回是否有单位位置发生变化（调用方据此判断空间哈希是否需重建）。
    fn apply_separation(&mut self, dt: f32) -> bool {
        let strength = if self.config.separation_strength.is_finite() {
            self.config.separation_strength.max(0.0)
        } else {
            0.0
        };
        if strength <= 0.0 || self.alive_unit_count == 0 {
            return false;
        }
        let mut sep_units = std::mem::take(&mut self.sep_units);
        sep_units.clear();
        sep_units.reserve(self.alive_unit_count);
        let mut max_radius = 0.0f32;
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive {
                continue;
            }
            let radius = u.stats.radius.max(0.0);
            max_radius = max_radius.max(radius);
            sep_units.push(SepUnit {
                pos: Vec2::new(u.pos.x, u.pos.z),
                radius,
                mass: u.kind.mass().max(1e-4),
                speed: u.stats.speed.max(0.5),
                team: u.team,
                kind: u.kind,
                impact_cooldown: u.impact_cooldown,
                momentum: u.momentum,
                knockback: u.knockback,
                unit_idx: idx as u32,
            });
        }
        self.sep_max_radius = max_radius;
        let dense = sep_units.len();
        if dense == 0 {
            self.sep_units = sep_units;
            self.sep_grid_valid = false;
            return false;
        }
        if self.sep_accum.len() != dense {
            self.sep_accum.clear();
            self.sep_accum.resize(dense, SepUnitAccum::default());
        } else {
            // 连续内存整块重置（顺序写比按单位存活分支跳写更缓存友好）。
            self.sep_accum.fill(SepUnitAccum::default());
        }
        let max_disp = SEP_MAX_SPEED * dt;

        // 稠密网格按单元顺序遍历：同格无序对 + 4 个正向邻格，每个无序对仅计算一次，
        // 既避免逐单位哈希查询/排序分配，又保持确定性（网格尺寸与插入顺序均由 id 决定）。
        self.sep_grid.build(&self.nav_grid, max_radius, &sep_units);
        self.sep_grid_valid = true;
        let cells_len = self.sep_grid.touched.len();
        let worker_count = if dense >= SEP_PARALLEL_MIN_ALIVE && cells_len >= 2 {
            SEP_PARALLEL_WORKERS.min(cells_len)
        } else {
            1
        };
        if worker_count <= 1 {
            accumulate_separation_chunk(
                &sep_units,
                &self.sep_grid,
                &self.sep_grid.touched,
                strength,
                &mut self.sep_accum,
            );
        } else {
            // 固定线程数并行：按 touched 单元列表的固定连续区间划分任务，每线程独立累积到
            // 复用本地缓冲，最后按固定 worker 顺序归约，结果与机器核数/线程调度无关。
            let sep_buffers = &mut self.sep_buffers;
            sep_buffers.resize_with(worker_count, Vec::new);
            for buf in sep_buffers.iter_mut().take(worker_count) {
                if buf.len() != dense {
                    buf.clear();
                    buf.resize(dense, SepUnitAccum::default());
                } else {
                    buf.fill(SepUnitAccum::default());
                }
            }
            let sep_grid_ref: &SepGrid = &self.sep_grid;
            let touched = &sep_grid_ref.touched;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(worker_count);
                for (w, local) in sep_buffers.iter_mut().take(worker_count).enumerate() {
                    let start = cells_len * w / worker_count;
                    let end = cells_len * (w + 1) / worker_count;
                    let cells = &touched[start..end];
                    let sep_units_ref = &sep_units;
                    handles.push(scope.spawn(move || {
                        accumulate_separation_chunk(
                            sep_units_ref,
                            sep_grid_ref,
                            cells,
                            strength,
                            local,
                        );
                    }));
                }
                for handle in handles {
                    handle.join().expect("separation worker panicked");
                }
            });
            for (idx, slot) in self.sep_accum.iter_mut().enumerate().take(dense) {
                let mut sum = SepUnitAccum::default();
                for buf in sep_buffers.iter().take(worker_count) {
                    let a = buf[idx];
                    sum.disp += a.disp;
                    sum.impulse += a.impulse;
                    sum.impact += a.impact;
                    sum.damage += a.damage;
                }
                *slot = sum;
            }
        }

        // 按 id 升序应用分离位移、击退位移、动量交换与撞击结算（确定性）。
        let mut changed = false;
        let knock_decay = (-IMPACT_KNOCKBACK_FRICTION * dt).exp();
        for dense_idx in 0..dense {
            let su = sep_units[dense_idx];
            let idx = su.unit_idx as usize;
            let acc = self.sep_accum[dense_idx];
            if acc.disp.length_squared() <= 1e-12
                && acc.impulse.length_squared() <= 1e-12
                && acc.impact <= 0.0
                && acc.damage <= 0.0
                && su.knockback.length_squared() <= 1e-12
            {
                continue;
            }
            if !self.units[idx].alive {
                continue;
            }
            let cur = su.pos;
            let mut disp = acc.disp;
            let len = disp.length();
            if len.is_finite() && len > max_disp && len > 0.0 {
                disp = disp / len * max_disp;
            }
            if !disp.is_finite() {
                disp = Vec2::ZERO;
            }
            let mass = su.mass;
            let base_speed = su.speed;
            let has_impact = acc.impact > 0.0 || acc.damage > 0.0;

            // 动量守恒：碰撞冲量分别改变双方动量与击退速度，并施加失调/冲锋消耗。
            {
                let u = &mut self.units[idx];
                if acc.impulse.is_finite() && acc.impulse.length_squared() > 0.0 {
                    let mut p = u.momentum + acc.impulse;
                    if !p.is_finite() {
                        p = Vec2::ZERO;
                    }
                    let max_p = mass * base_speed * 3.0;
                    let pl = p.length();
                    if pl > max_p && pl > 0.0 {
                        p = p / pl * max_p;
                    }
                    u.momentum = p;

                    let mut kb = u.knockback + acc.impulse / mass;
                    if !kb.is_finite() {
                        kb = Vec2::ZERO;
                    }
                    let kbl = kb.length();
                    if kbl > IMPACT_MAX_KNOCKBACK_SPEED {
                        kb = kb / kbl * IMPACT_MAX_KNOCKBACK_SPEED;
                    }
                    u.knockback = kb;
                }
                if has_impact {
                    u.stagger = (u.stagger + acc.impact.clamp(0.0, 1.0)).min(1.0);
                    if u.kind == UnitKind::Cavalry {
                        // 冲撞消耗冲势：骑兵必须在减速/停顿后重新加速才能再次获得满冲锋。
                        u.charge = (u.charge - acc.impact * IMPACT_DISRUPTION_GAIN).max(0.0);
                    }
                    u.impact_cooldown = IMPACT_COOLDOWN;
                }
            }

            // 击退残余速度积分（与几何分离叠加），受地形合法性约束。
            let knock_disp = self.units[idx].knockback * dt;
            let knock_len = knock_disp.length();
            let desired = cur + disp + knock_disp;
            let new_xz = self.try_move_xz(cur, desired);
            let moved = new_xz - cur;
            if !moved.is_finite() {
                self.units[idx].knockback = Vec2::ZERO;
            } else if moved.length_squared() > 1e-12 {
                let old_y = self.units[idx].pos.y;
                let new_y = match self.nav_grid.surface_height_at_world(new_xz) {
                    Some(h) if h.is_finite() => h,
                    _ => old_y,
                };
                let u = &mut self.units[idx];
                u.pos = Vec3::new(new_xz.x, new_y, new_xz.y);
                // 同步紧凑快照位置，供后续弹丸命中网格重建使用。
                sep_units[dense_idx].pos = new_xz;
                changed = true;
                // 击退被地形/墙体阻挡时快速衰减，避免持续顶墙。
                if knock_len > 1e-4 && moved.length() < knock_len * 0.25 {
                    u.knockback *= 0.3;
                }
            } else if knock_len > 1e-4 || disp.length_squared() > 1e-12 {
                let u = &mut self.units[idx];
                if knock_len > 0.01 {
                    u.knockback *= 0.3;
                }
            }
            // 击退摩擦衰减。
            {
                let u = &mut self.units[idx];
                let kb = u.knockback * knock_decay;
                u.knockback = if kb.is_finite() && kb.length_squared() > 1e-4 {
                    kb
                } else {
                    Vec2::ZERO
                };
            }

            // 撞击伤害与轻量士气冲击（仅敌方对之间累积；友军为 0）。
            if acc.damage.is_finite() && acc.damage > 0.0 && self.units[idx].alive {
                self.apply_damage_to_unit(idx as u32, acc.damage);
                self.apply_morale_damage_to_unit(idx as u32, acc.damage * IMPACT_MORALE_COEF);
            }
        }
        self.sep_units = sep_units;
        changed
    }

    // -----------------------------------------------------------------------
    // 战斗结算
    // -----------------------------------------------------------------------

    fn update_combat(&mut self, terrain: &dyn TerrainQuery, dt: f32) {
        let total = self.units.len();
        for idx in 0..total {
            if !self.units[idx].alive {
                continue;
            }
            // 攻击冷却对全部存活单位按真实 tick dt 递减（不随 LOD 降频），保证攻击频率准确。
            self.units[idx].attack_cooldown = (self.units[idx].attack_cooldown - dt).max(0.0);
            let (
                stance,
                routing,
                order_is_charge,
                team,
                kind,
                stats,
                pos,
                yaw,
                target,
                cooldown,
                charge,
                stagger,
                impact_cooldown,
            ) = {
                let u = &self.units[idx];
                let (stance, routing, order_is_charge) = match u.squad {
                    Some(sid) => self
                        .squads
                        .get(sid.0 as usize)
                        .map(|sq| {
                            (
                                sq.stance,
                                sq.routing,
                                matches!(sq.order, Some(Order::Charge { .. })),
                            )
                        })
                        .unwrap_or((
                            u.stance,
                            false,
                            matches!(u.order, Some(Order::Charge { .. })),
                        )),
                    None => (
                        u.stance,
                        false,
                        matches!(u.order, Some(Order::Charge { .. })),
                    ),
                };
                (
                    stance,
                    routing,
                    order_is_charge,
                    u.team,
                    u.kind,
                    u.stats,
                    u.pos,
                    u.yaw,
                    u.target,
                    u.attack_cooldown,
                    u.charge,
                    u.stagger,
                    u.impact_cooldown,
                )
            };
            if stance == Stance::HoldFire || routing {
                continue;
            }
            let Some(tid) = target else {
                continue;
            };
            if !is_valid_enemy_target(&self.units, team, tid) {
                continue;
            }
            let target_pos = self.units[tid.0 as usize].pos;
            let dx = target_pos.x - pos.x;
            let dz = target_pos.z - pos.z;
            let dist = (dx * dx + dz * dz).sqrt();
            if !dist.is_finite() || dist > stats.attack_range {
                continue;
            }
            // 面向目标（平滑转向）。
            let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
            self.units[idx].yaw = smooth_yaw(yaw, desired_yaw, TURN_RATE * dt);
            // 地形阻挡检查（近战用低视线高度，禁止隔 1m 实心墙对砍）；
            // 高抛弓手走抛物线越顶弹道，不做直线视线拦截。
            if !stats.high_arc && !attack_line_clear(terrain, &stats, pos, target_pos) {
                continue;
            }
            if cooldown > 0.0 {
                continue;
            }
            let interval = if stats.attack_interval.is_finite() {
                stats.attack_interval.max(0.0)
            } else {
                0.0
            };
            let is_ranged = stats.projectile_speed.is_finite() && stats.projectile_speed > 0.0;
            if !is_ranged {
                // 冲锋压入阶段：高冲锋骑兵或冲锋指令下的近战单位尚未接触目标身体时保持冲势，
                // 先由分离阶段的动量碰撞结算冲撞伤害/击退/减速，再进入常规近战挥砍。
                if stagger < PRESS_STAGGER_LIMIT
                    && impact_cooldown <= 0.0
                    && ((kind == UnitKind::Cavalry && charge.clamp(0.0, 1.0) >= PRESS_CHARGE_MIN)
                        || order_is_charge)
                    && dist > stats.radius + self.units[tid.0 as usize].stats.radius
                {
                    continue;
                }
                // 近战：直接扣血；从目标背后/侧后攻击附加士气打击。
                self.units[idx].attack_cooldown = interval;
                self.units[idx].state = UnitState::Attacking;
                let target_yaw = self.units[tid.0 as usize].yaw;
                let to_attacker = Vec2::new(-dx, -dz);
                let forward = Vec2::new(target_yaw.sin(), target_yaw.cos());
                let len = to_attacker.length();
                if len > 1e-6 && forward.dot(to_attacker / len) < -0.35 {
                    let initial = self.units[tid.0 as usize]
                        .squad
                        .and_then(|sid| self.squads.get(sid.0 as usize))
                        .map(|sq| sq.initial_members)
                        .unwrap_or(8);
                    let scale = 8.0 / initial.max(8) as f32;
                    self.apply_morale_damage_to_unit(tid.0, FLANK_MORALE_DAMAGE * scale);
                }
                let charge_mult = if kind == UnitKind::Cavalry {
                    1.0 + CAVALRY_CHARGE_DAMAGE_BONUS * charge.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let target_kind = self.units[tid.0 as usize].kind;
                let final_damage = effective_damage(
                    kind,
                    target_kind,
                    stats.attack_damage * charge_mult,
                    false,
                );
                self.apply_damage_to_unit(tid.0, final_damage);
                if kind == UnitKind::Cavalry {
                    // 冲锋撞击结算后消耗积累的冲锋值，需要重新加速才能再次获得加成。
                    self.units[idx].charge = 0.0;
                }
            } else {
                let origin = Vec3::new(pos.x, pos.y + EYE_HEIGHT, pos.z);
                let aim = Vec3::new(target_pos.x, target_pos.y + EYE_HEIGHT, target_pos.z);
                let gravity = self.config.gravity * stats.projectile_gravity;
                let velocity = if stats.high_arc {
                    solve_launch_velocity_arc(origin, aim, stats.projectile_speed, gravity, true)
                } else {
                    solve_launch_velocity(origin, aim, stats.projectile_speed, gravity)
                };
                let velocity = {
                    let u = &mut self.units[idx];
                    apply_spread(velocity, stats.spread, &mut u.rng)
                };
                let pitch = launch_pitch(velocity);
                let kind_proj = projectile_kind_for(kind, &stats);
                self.projectiles.push(Projectile {
                    kind: kind_proj,
                    attacker: kind,
                    team,
                    pos: origin,
                    velocity,
                    gravity_multiplier: stats.projectile_gravity,
                    damage: stats.attack_damage,
                    splash_radius: stats.splash_radius,
                    age: 0.0,
                    alive: true,
                });
                self.units[idx].attack_cooldown = interval;
                self.units[idx].state = UnitState::Attacking;
                self.units[idx].aim_pitch = if pitch.is_finite() { pitch } else { 0.0 };
            }
        }
    }

    /// 对单位所属小队施加士气伤害（无小队/已死亡则忽略）。
    fn apply_morale_damage_to_unit(&mut self, uid: u32, amount: f32) {
        if !amount.is_finite() || amount <= 0.0 {
            return;
        }
        let Some(u) = self.units.get(uid as usize) else {
            return;
        };
        if !u.alive {
            return;
        }
        let Some(sid) = u.squad else {
            return;
        };
        let tick = self.tick_index;
        if let Some(sq) = self.squads.get_mut(sid.0 as usize) {
            sq.morale = (sq.morale - amount).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
    }

    /// 仅对敌方单位结算伤害（M1 约定无友军伤害）。
    fn apply_damage_to_unit(&mut self, uid: u32, damage: f32) {
        let idx = uid as usize;
        let Some(u) = self.units.get(idx) else {
            return;
        };
        if !u.alive {
            return;
        }
        if !damage.is_finite() || damage <= 0.0 {
            return;
        }
        let (squad, max_hp) = (u.squad, u.stats.max_hp);
        let tick = self.tick_index;
        if let Some(sid) = squad
            && max_hp.is_finite()
            && max_hp > 0.0
            && let Some(sq) = self.squads.get_mut(sid.0 as usize)
        {
            let ratio = (damage / max_hp).clamp(0.0, 1.0);
            // 受击士气按小队规模归一，避免大队因承受更多次攻击而过早崩溃。
            let hit_loss = 0.08 * ratio / sq.initial_members.max(8) as f32;
            sq.morale = (sq.morale - hit_loss).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
        let died = {
            let u = &mut self.units[idx];
            u.hp -= damage;
            if u.hp > 0.0 {
                false
            } else {
                u.hp = 0.0;
                u.alive = false;
                u.state = UnitState::Dead;
                u.target = None;
                true
            }
        };
        if died {
            if let Some(sid) = squad
                && let Some(sq) = self.squads.get_mut(sid.0 as usize)
            {
                // 伤亡士气惩罚：按初始人数分摊（大规模小队按比例损失）。
                let share = 0.5 / sq.initial_members.max(1) as f32;
                sq.morale = (sq.morale - share).clamp(0.0, 1.0);
            }
            let (team, kind, pos) = {
                let u = &self.units[idx];
                (u.team, u.kind, u.pos)
            };
            self.alive_unit_count = self.alive_unit_count.saturating_sub(1);
            if let Some(stats) = self.teams.get_mut(&team) {
                stats.alive = stats.alive.saturating_sub(1);
                stats.casualties += 1;
            }
            self.events.push(SimEvent::UnitDied {
                id: UnitId(uid),
                team,
                kind,
                pos,
            });
        }
    }

    // -----------------------------------------------------------------------
    // 弹丸模拟
    // -----------------------------------------------------------------------

    fn update_projectiles(&mut self, terrain: &dyn TerrainQuery, dt: f32, scratch: &mut Vec<u32>) {
        if self.projectiles.is_empty() {
            return;
        }
        let mut projectiles = std::mem::take(&mut self.projectiles);
        let gravity = self.config.gravity;
        let max_time = self.config.max_projectile_time;
        for proj in projectiles.iter_mut() {
            if !proj.alive {
                continue;
            }
            proj.age += dt;
            if proj.age > max_time {
                proj.alive = false;
                continue;
            }
            let raw_g = gravity * proj.gravity_multiplier;
            let g = if raw_g.is_finite() { raw_g } else { 0.0 };
            let speed = proj.velocity.length();
            if !speed.is_finite() {
                proj.alive = false;
                continue;
            }
            let total_step = speed * dt;
            let sub_count = if total_step.is_finite() && total_step > 0.0 {
                ((total_step / MAX_SUBSTEP_DIST).ceil() as i64).clamp(1, MAX_SUBSTEPS as i64)
                    as usize
            } else {
                1
            };
            let sub_dt = dt / sub_count as f32;
            let mut resolved = false;
            for _ in 0..sub_count {
                let prev = proj.pos;
                let mut vel = proj.velocity;
                vel.y -= g * sub_dt;
                let next = prev + vel * sub_dt;
                proj.velocity = vel;
                if !prev.is_finite() || !next.is_finite() {
                    proj.alive = false;
                    resolved = true;
                    break;
                }
                let delta = next - prev;
                let len = delta.length();
                // 地形扫掠：对每个子步线段做 raycast，防高速穿透。
                if len > 1e-6 {
                    let dir = delta / len;
                    if let Some(hit) = terrain.raycast(prev, dir, len)
                        && hit.distance >= -1e-4
                        && hit.distance <= len + 1e-4
                        && hit.point.is_finite()
                    {
                        let impact = ImpactSpec {
                            pos: hit.point,
                            kind: proj.kind,
                            attacker: proj.attacker,
                            team: proj.team,
                            damage: proj.damage,
                            splash_radius: proj.splash_radius,
                        };
                        self.handle_impact(impact, None, scratch);
                        proj.alive = false;
                        resolved = true;
                        break;
                    }
                }
                // 单位命中：取线段上最近命中。
                if let Some((hit_uid, hit_pos)) =
                    self.find_projectile_unit_hit(prev, next, proj.team, scratch)
                {
                    let impact = ImpactSpec {
                        pos: hit_pos,
                        kind: proj.kind,
                        attacker: proj.attacker,
                        team: proj.team,
                        damage: proj.damage,
                        splash_radius: proj.splash_radius,
                    };
                    self.handle_impact(impact, Some(hit_uid), scratch);
                    proj.alive = false;
                    resolved = true;
                    break;
                }
                proj.pos = next;
            }
            if !resolved && proj.alive && self.projectile_out_of_bounds(proj.pos) {
                proj.alive = false;
            }
        }
        projectiles.retain(|p| p.alive);
        self.projectiles = projectiles;
    }

    /// 查询弹丸子步线段附近单位并返回最近命中 (UnitId.0, 命中点)。
    fn find_projectile_unit_hit(
        &self,
        prev: Vec3,
        next: Vec3,
        team: TeamId,
        scratch: &mut Vec<u32>,
    ) -> Option<(u32, Vec3)> {
        let p0 = Vec2::new(prev.x, prev.z);
        let p1 = Vec2::new(next.x, next.z);
        if !p0.is_finite() || !p1.is_finite() || !prev.y.is_finite() || !next.y.is_finite() {
            return None;
        }
        let min = Vec2::new(
            p0.x.min(p1.x) - HIT_QUERY_MARGIN,
            p0.y.min(p1.y) - HIT_QUERY_MARGIN,
        );
        let max = Vec2::new(
            p0.x.max(p1.x) + HIT_QUERY_MARGIN,
            p0.y.max(p1.y) + HIT_QUERY_MARGIN,
        );
        self.query_units_aabb(min, max, scratch);
        let seg = p1 - p0;
        let seg_len2 = seg.length_squared();
        let mut best: Option<(u32, f32)> = None;
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive || u.team == team {
                continue;
            }
            let center = Vec2::new(u.pos.x, u.pos.z);
            let r = u.stats.radius.max(0.0);
            let t = if seg_len2 > 1e-12 {
                let f = p0 - center;
                let b = 2.0 * f.dot(seg);
                let c = f.length_squared() - r * r;
                if c <= 0.0 {
                    0.0
                } else {
                    let disc = b * b - 4.0 * seg_len2 * c;
                    if disc < 0.0 {
                        continue;
                    }
                    let sq = disc.sqrt();
                    let t0 = (-b - sq) / (2.0 * seg_len2);
                    let t1 = (-b + sq) / (2.0 * seg_len2);
                    if (0.0..=1.0).contains(&t0) {
                        t0
                    } else if (0.0..=1.0).contains(&t1) {
                        t1
                    } else {
                        continue;
                    }
                }
            } else if (p0 - center).length_squared() <= r * r {
                0.0
            } else {
                continue;
            };
            let y = prev.y + (next.y - prev.y) * t;
            let base = u.pos.y;
            if !y.is_finite() || y < base - 0.05 || y > base + UNIT_HIT_HEIGHT {
                continue;
            }
            match best {
                Some((_, bt)) if bt <= t => {}
                _ => best = Some((uid, t)),
            }
        }
        best.map(|(uid, t)| (uid, prev.lerp(next, t)))
    }

    fn handle_impact(&mut self, impact: ImpactSpec, hit_unit: Option<u32>, scratch: &mut Vec<u32>) {
        self.events.push(SimEvent::Impact {
            pos: impact.pos,
            kind: impact.kind,
        });
        if impact.splash_radius.is_finite() && impact.splash_radius > 0.0 {
            self.events.push(SimEvent::Explosion {
                pos: impact.pos,
                radius: impact.splash_radius,
            });
            self.apply_splash_damage(impact, scratch);
        } else if let Some(uid) = hit_unit
            && let Some(target_kind) = self.units.get(uid as usize).map(|u| u.kind)
        {
            let final_damage =
                effective_damage(impact.attacker, target_kind, impact.damage, true);
            self.apply_damage_to_unit(uid, final_damage);
        }
    }

    fn apply_splash_damage(&mut self, impact: ImpactSpec, scratch: &mut Vec<u32>) {
        if !impact.pos.is_finite() || !impact.damage.is_finite() || impact.splash_radius < 0.0 {
            return;
        }
        let center = Vec2::new(impact.pos.x, impact.pos.z);
        let radius = impact.splash_radius;
        let shock_radius = (radius * 1.8).max(radius);
        self.query_units_radius(center, shock_radius, scratch);
        let radius2 = radius * radius;
        let shock2 = shock_radius * shock_radius;
        let tick = self.tick_index;
        let mut shocked_squads: Vec<SquadId> = Vec::new();
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive || u.team == impact.team {
                continue;
            }
            let dx = u.pos.x - center.x;
            let dz = u.pos.z - center.y;
            let d2 = dx * dx + dz * dz;
            if d2 > shock2 + 1e-4 {
                continue;
            }
            // 高度差约束同时作用于伤害与士气冲击，避免爆炸跨高台/深坑影响不同高度单位。
            let base = u.pos.y;
            let top = base + UNIT_HIT_HEIGHT;
            let vertical_gap = if impact.pos.y < base {
                base - impact.pos.y
            } else if impact.pos.y > top {
                impact.pos.y - top
            } else {
                0.0
            };
            if vertical_gap > SPLASH_VERTICAL_TOLERANCE {
                continue;
            }
            let squad = u.squad;
            let target_kind = u.kind;
            if d2 <= radius2 + 1e-4 {
                let final_damage =
                    effective_damage(impact.attacker, target_kind, impact.damage, true);
                self.apply_damage_to_unit(uid, final_damage);
            }
            if d2 <= shock2
                && let Some(sid) = squad
                && !shocked_squads.contains(&sid)
            {
                // 炮兵威慑按小队去重：同一小队多个成员处于冲击圈只扣一次士气。
                shocked_squads.push(sid);
            }
        }
        for sid in shocked_squads {
            if let Some(sq) = self.squads.get_mut(sid.0 as usize) {
                sq.morale = (sq.morale - ARTILLERY_MORALE_SHOCK).clamp(0.0, 1.0);
                sq.last_damage_tick = sq.last_damage_tick.max(tick);
            }
        }
    }

    fn projectile_out_of_bounds(&self, pos: Vec3) -> bool {
        if !pos.is_finite() {
            return true;
        }
        if pos.y < -64.0 {
            return true;
        }
        let w = self.nav_grid.width();
        let d = self.nav_grid.depth();
        let cell = self.nav_grid.cell_size();
        if w == 0 || d == 0 || !cell.is_finite() || cell <= 0.0 {
            return false;
        }
        let origin = self.nav_grid.origin();
        let margin = 32.0;
        let max_x = origin.x + w as f32 * cell + margin;
        let max_z = origin.y + d as f32 * cell + margin;
        pos.x < origin.x - margin || pos.x > max_x || pos.z < origin.y - margin || pos.z > max_z
    }
}

/// 在指定 touched 单元分片上累积单位分离位移与动量碰撞结果（同时服务于单线程与并行分片路径）。
/// `sep_units` 为按存活单位构造的紧凑快照，`cells` 中的 bucket 存放稠密下标。
fn accumulate_separation_chunk(
    sep_units: &[SepUnit],
    sep_grid: &SepGrid,
    cells: &[u32],
    strength: f32,
    out: &mut [SepUnitAccum],
) {
    let cols = sep_grid.cols as i32;
    let rows = sep_grid.rows as i32;
    if cols == 0 || rows == 0 {
        return;
    }
    let cols_usize = cols as usize;
    let starts = &sep_grid.starts;
    let ends = &sep_grid.ends;
    let ids = &sep_grid.ids;
    for &cell_idx in cells {
        let cell_usize = cell_idx as usize;
        let start = starts[cell_usize] as usize;
        let end = ends[cell_usize] as usize;
        if start >= end {
            continue;
        }
        let bucket = &ids[start..end];
        let cx = (cell_idx as i32) % cols;
        let cz = (cell_idx as i32) / cols;
        for a in 0..bucket.len() {
            let i = bucket[a] as usize;
            let ui = &sep_units[i];
            if !ui.pos.is_finite() {
                continue;
            }
            for &j_raw in &bucket[a + 1..] {
                let j = j_raw as usize;
                let uj = &sep_units[j];
                if !uj.pos.is_finite() {
                    continue;
                }
                accumulate_sep_pair(out, i, j, ui, uj, strength);
            }
        }
        for &(dx, dz) in &SEP_NEIGHBOR_DIRS {
            let nx = cx + dx;
            let nz = cz + dz;
            if nx < 0 || nz < 0 || nx >= cols || nz >= rows {
                continue;
            }
            let nidx = nz as usize * cols_usize + nx as usize;
            let ns = starts[nidx] as usize;
            let ne = ends[nidx] as usize;
            if ns >= ne {
                continue;
            }
            let other = &ids[ns..ne];
            for &i_raw in bucket {
                let i = i_raw as usize;
                let ui = &sep_units[i];
                if !ui.pos.is_finite() {
                    continue;
                }
                for &j_raw in other {
                    let j = j_raw as usize;
                    let uj = &sep_units[j];
                    if !uj.pos.is_finite() {
                        continue;
                    }
                    accumulate_sep_pair(out, i, j, ui, uj, strength);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 无状态辅助函数
// ---------------------------------------------------------------------------

/// 汇总附近敌人的最近距离与远离合力方向（用于溃逃选向）。
fn nearby_enemies_summary(
    units: &[Unit],
    candidates: &[u32],
    team: TeamId,
    pos: Vec2,
) -> (Option<(UnitId, f32)>, Vec2) {
    let mut best: Option<(f32, u32)> = None;
    let mut repulse = Vec2::ZERO;
    for &uid in candidates {
        let Some(u) = units.get(uid as usize) else {
            continue;
        };
        if !u.alive || u.team == team || !u.pos.is_finite() {
            continue;
        }
        let dx = pos.x - u.pos.x;
        let dz = pos.y - u.pos.z;
        let d2 = dx * dx + dz * dz;
        if !d2.is_finite() {
            continue;
        }
        let better = match best {
            None => true,
            Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
        };
        if better {
            best = Some((d2, uid));
        }
        let dist = d2.sqrt();
        if dist > 1e-4 {
            repulse += Vec2::new(dx / dist, dz / dist) / (dist + 1.0);
        }
    }
    let nearest = best.map(|(d2, uid)| (UnitId(uid), d2.sqrt()));
    (nearest, repulse)
}

/// 目标是否仍处于避让有效期内。
fn avoid_active(avoid: &[(UnitId, u64)], target: UnitId, tick_index: u64) -> bool {
    avoid
        .iter()
        .any(|&(id, expires)| id == target && expires > tick_index)
}

/// 目标是否因不可达/卡死被避让（避让期显著长于 LOS 临时避让）。
fn avoid_unreachable(avoid: &[(UnitId, u64)], target: UnitId, tick_index: u64) -> bool {
    let threshold = tick_index.saturating_add(LOS_AVOID_TICKS);
    avoid
        .iter()
        .any(|&(id, expires)| id == target && expires > threshold)
}

/// 按姿态计算自动索敌半径（Defensive 不追击视野外目标，HoldFire 不索敌）。
fn auto_acquire_radius(stats: UnitStats, stance: Stance) -> f32 {
    match stance {
        Stance::HoldFire => 0.0,
        Stance::Defensive => stats.attack_range.max(4.0).min(stats.vision_range),
        Stance::Aggressive => stats.vision_range,
    }
}

fn is_valid_enemy_target(units: &[Unit], team: TeamId, target: UnitId) -> bool {
    units
        .get(target.0 as usize)
        .map(|u| u.alive && u.team != team)
        .unwrap_or(false)
}

fn projectile_kind_for(kind: UnitKind, stats: &UnitStats) -> ProjectileKind {
    match kind {
        UnitKind::Archer => ProjectileKind::Arrow,
        UnitKind::HighArcArcher => ProjectileKind::LongArrow,
        UnitKind::Cannon => ProjectileKind::Shell,
        UnitKind::Swordsman | UnitKind::Cavalry | UnitKind::Spearman => {
            if stats.splash_radius > 0.0 {
                ProjectileKind::Cannonball
            } else {
                ProjectileKind::Bullet
            }
        }
    }
}

/// 按单位 id 与武器类型派生独立随机流（不受其他单位增删/遍历顺序影响）。
fn derive_unit_rng(seed: u64, unit_id: u32, kind: UnitKind) -> Rng {
    let kind_salt = match kind {
        UnitKind::Swordsman => 0u64,
        UnitKind::Archer => 1u64,
        UnitKind::Cavalry => 2u64,
        UnitKind::Cannon => 3u64,
        UnitKind::HighArcArcher => 4u64,
        UnitKind::Spearman => 5u64,
    };
    let base = Rng::from_seed(seed);
    let stream = ((unit_id as u64) << 8) ^ kind_salt.wrapping_mul(0xD1B5_4A32_D192_ED03);
    base.fork(stream)
}

/// 攻击视线检查：远程用 1.2m 眼位，近战用 0.6m 低位（1m 矮墙可阻挡）。
fn attack_line_clear(terrain: &dyn TerrainQuery, stats: &UnitStats, from: Vec3, to: Vec3) -> bool {
    let is_ranged = stats.projectile_speed.is_finite() && stats.projectile_speed > 0.0;
    let h = if is_ranged {
        EYE_HEIGHT
    } else {
        MELEE_SIGHT_HEIGHT
    };
    let from = Vec3::new(from.x, from.y + h, from.z);
    let to = Vec3::new(to.x, to.y + h, to.z);
    has_line_of_sight(terrain, from, to)
}

/// 视线检查：从 `from` 眼位到 `to` 眼位，地形起点/终点附近命中不视为遮挡。
fn has_line_of_sight(terrain: &dyn TerrainQuery, from: Vec3, to: Vec3) -> bool {
    let delta = to - from;
    let dist = delta.length();
    if !dist.is_finite() || dist <= 1e-4 {
        return true;
    }
    let dir = delta / dist;
    match terrain.raycast(from, dir, dist) {
        Some(hit) => {
            // 忽略自身起点的极近命中，以及到达目标处的命中。
            !(hit.distance > LOS_TOLERANCE && hit.distance < dist - LOS_TARGET_EPS)
        }
        None => true,
    }
}

fn smooth_yaw(current: f32, target: f32, max_delta: f32) -> f32 {
    let diff = wrap_angle(target - current);
    if diff.abs() <= max_delta {
        wrap_angle(target)
    } else {
        wrap_angle(current + diff.signum() * max_delta)
    }
}

fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    (angle + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI
}

fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    wrap_angle(a + wrap_angle(b - a) * t)
}

/// 小队模拟 LOD 错峰相位（按 SquadId 哈希，与 `update_ai_and_movement` 保持一致）。
#[inline]
fn squad_lod_phase(sid: SquadId, stride: u64) -> u64 {
    if stride <= 1 {
        0
    } else {
        ((sid.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) % stride
    }
}

/// 两个 id 重合时的确定性推开方向（单位向量）。
/// 分离网格格宽略大于最大单位半径，最大单位对间距 2*max_radius 需覆盖 ±2 格邻域；
/// 取规范半平面（dx>0 或 dx==0&&dz>0）的 12 个方向，保证每个无序对恰好配对一次。
const SEP_NEIGHBOR_DIRS: [(i32, i32); 12] = [
    (0, 1),
    (0, 2),
    (1, -2),
    (1, -1),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, -2),
    (2, -1),
    (2, 0),
    (2, 1),
    (2, 2),
];

/// 邻边通行性检查记录：(起点单元, 终点单元, 旧可通行性)。
type NavEdgeCheck = ((i32, i32), (i32, i32), bool);

/// 导航网格 8 邻域偏移（用于增量地形更新的通行关系检查）。
const NAV_EDGE_NEIGHBORS: [(i32, i32); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// 从已算出的流场读取当前单元步进方向；`(可通行, 方向)`。
fn flow_step_from_field(field: &FlowField, cur_cell: (i32, i32)) -> (bool, Vec2) {
    if !field.is_reachable() {
        return (false, Vec2::ZERO);
    }
    if !field.distance_at_cell(cur_cell.0, cur_cell.1).is_finite() {
        return (false, Vec2::ZERO);
    }
    let dir = field.dir_at_cell(cur_cell.0, cur_cell.1);
    if dir.is_finite() && dir.length_squared() > 1e-8 {
        (true, dir)
    } else {
        (true, Vec2::ZERO)
    }
}

/// 判断流场中 `from` 单元的方向是否恰好指向相邻单元 `to`（即路径树使用了该有向边）。
fn flow_points_along_edge(field: &FlowField, from: (i32, i32), to: (i32, i32)) -> bool {
    if !field.is_reachable() {
        return false;
    }
    let dir = field.dir_at_cell(from.0, from.1);
    if dir.length_squared() <= 1e-8 {
        return false;
    }
    let dx = (to.0 - from.0) as f32;
    let dz = (to.1 - from.1) as f32;
    let len = (dx * dx + dz * dz).sqrt();
    if !len.is_finite() || len <= 0.0 {
        return false;
    }
    let expect = Vec2::new(dx / len, dz / len);
    let dot = dir.normalize().dot(expect);
    dot > 0.999
}

/// 对一个无序单位对施加对称质量加权分离推力与动量碰撞结算（基于同一份位置/动量快照）。
#[inline]
fn accumulate_sep_pair(
    out: &mut [SepUnitAccum],
    i: usize,
    j: usize,
    ui: &SepUnit,
    uj: &SepUnit,
    strength: f32,
) {
    let min_dist = ui.radius + uj.radius;
    if min_dist <= 0.0 {
        return;
    }
    let offset = ui.pos - uj.pos;
    let d2 = offset.length_squared();
    if !d2.is_finite() || d2 >= min_dist * min_dist {
        return;
    }
    let (dir, dist) = if d2 > 1e-12 {
        let d = d2.sqrt();
        (offset / d, d)
    } else {
        (pair_push_dir(ui.unit_idx, uj.unit_idx), 0.0)
    };
    let overlap = min_dist - dist;
    // 质量按兵种等效质量；重单位被推开的比例更小。
    let m_i = ui.mass;
    let m_j = uj.mass;
    let inv = 1.0 / (m_i + m_j);
    let factor = overlap * SEPARATION_FACTOR * strength;
    out[i].disp += dir * (factor * m_j * inv);
    out[j].disp -= dir * (factor * m_i * inv);

    // 动量碰撞：仅在双方都未处于撞击冷却且沿法向接近时结算冲量/伤害。
    if ui.impact_cooldown > 0.0 || uj.impact_cooldown > 0.0 {
        return;
    }
    if ui.momentum.length_squared() <= 1e-8 && uj.momentum.length_squared() <= 1e-8 {
        return;
    }
    // 用动量直接比较法向接近速度，避免逐对除法：
    // closing = (v_j - v_i)·dir = ((p_j*m_i - p_i*m_j)·dir) / (m_i*m_j)。
    let rel_p = uj.momentum * m_i - ui.momentum * m_j;
    let closing_scaled = rel_p.dot(dir);
    if !closing_scaled.is_finite() || closing_scaled <= IMPACT_MIN_CLOSING * m_i * m_j {
        return;
    }
    // 冲量 J = (1+e) * closing * m_eff = (1+e) * closing_scaled / (m_i + m_j)。
    let impulse = (1.0 + IMPACT_RESTITUTION) * closing_scaled * inv;
    if !impulse.is_finite() || impulse <= 0.0 {
        return;
    }
    let dp = dir * impulse;
    out[i].impulse += dp;
    out[j].impulse -= dp;
    // 失调/冲势消耗：按各自基础移速归一的冲量速度损失（轻单位更高）。
    let ratio_i = (impulse / m_i) / ui.speed;
    let ratio_j = (impulse / m_j) / uj.speed;
    out[i].impact += ratio_i;
    out[j].impact += ratio_j;
    if ui.team != uj.team {
        // 撞击伤害：轻单位承受更大比例的冲量；再按受击方近战护甲与“马叉弓”克制结算。
        // 友军碰撞只传递动量不造成伤害。
        let raw_i = impulse * (m_j * inv) * IMPACT_DAMAGE_COEF;
        let raw_j = impulse * (m_i * inv) * IMPACT_DAMAGE_COEF;
        out[i].damage += effective_damage(uj.kind, ui.kind, raw_i, false);
        out[j].damage += effective_damage(ui.kind, uj.kind, raw_j, false);
    }
}

fn pair_push_dir(a: u32, b: u32) -> Vec2 {
    let mut h = (a as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (b as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    let angle = (h % 6283) as f32 / 1000.0;
    Vec2::new(angle.cos(), angle.sin())
}

use super::*;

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

pub(crate) struct Unit {
    pub(crate) team: TeamId,
    pub(crate) kind: UnitKind,
    pub(crate) stats: UnitStats,
    /// 脚底中心坐标；y 为地表高度。
    pub(crate) pos: Vec3,
    pub(crate) yaw: f32,
    pub(crate) hp: f32,
    pub(crate) state: UnitState,
    pub(crate) alive: bool,
    pub(crate) squad: Option<SquadId>,
    /// 相对小队锚点/阵型中心的站位偏移。
    pub(crate) slot_offset: Vec2,
    /// 独立单位（不属于小队）的当前指令；小队单位使用 Squad.order。
    pub(crate) order: Option<Order>,
    /// 独立单位的姿态；小队单位使用 Squad.stance。
    pub(crate) stance: Stance,
    pub(crate) target: Option<UnitId>,
    /// 攻击冷却剩余秒数。
    pub(crate) attack_cooldown: f32,
    /// 骑兵冲锋值（0..=1）：连续移动积累，提供移速与下次近战伤害加成。
    pub(crate) charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正），用于表现层弓手仰俯动作。
    pub(crate) aim_pitch: f32,
    /// 本单位的模拟 LOD 更新步长与错峰相位（由 `assign_simulation_lod` 同步维护）。
    pub(crate) lod_stride: u8,
    pub(crate) lod_phase: u8,
    /// 渲染快照平滑：上一条/当前 LOD 更新边界的位置与朝向（仅 stride > 1 使用）。
    pub(crate) lod_prev_pos: Vec3,
    pub(crate) lod_cur_pos: Vec3,
    pub(crate) lod_prev_yaw: f32,
    pub(crate) lod_cur_yaw: f32,
    /// 动量向量（质量 × 速度的等效值）：由实际移动持续跟踪，并在碰撞中按冲量守恒交换。
    pub(crate) momentum: Vec2,
    /// 撞击后的击退残余速度（m/s）：在分离阶段积分位移并随摩擦衰减。
    pub(crate) knockback: Vec2,
    /// 撞击失调值（0..=1）：降低移动速度，随时间恢复。
    pub(crate) stagger: f32,
    /// 撞击冷却剩余秒数：冷却期内不再触发新的撞击结算。
    pub(crate) impact_cooldown: f32,
    /// 本单位的独立随机流（用于武器散布）。
    pub(crate) rng: Rng,
    /// 暂时避开的目标及过期 tick（不可达 / LOS 受阻）。
    pub(crate) avoid_targets: Vec<(UnitId, u64)>,
    /// 连续移动受阻 tick 计数（卡死检测）。
    pub(crate) stuck_ticks: u32,
}

pub(crate) struct Squad {
    pub(crate) team: TeamId,
    pub(crate) members: Vec<UnitId>,
    pub(crate) order: Option<Order>,
    pub(crate) formation: Formation,
    pub(crate) stance: Stance,
    /// 当前阵型站位最大半径（用于判定进入目标区域后收敛槽位）。
    pub(crate) formation_radius: f32,
    /// 成员碰撞半径（用于变阵重算间距）。
    pub(crate) radius: f32,
    /// 移动指令的目标偏移：同组/同部署小队共享目标点（便于共享流场缓存）时，
    /// 各小队用该偏移保持相对阵型站位，避免所有小队堆向同一点。
    pub(crate) order_offset: Vec2,
    /// AttackMove 是否已抵达自身目标阵位：抵达后不再处于行军保阵阶段，
    /// 可按清剿逻辑追击剩余敌人。
    pub(crate) reached_dest: bool,
    /// 小队共享索敌目标缓存（成员复用，减少重复查询）。
    pub(crate) target: Option<UnitId>,
    /// 下次允许刷新共享目标的 tick（按小队 id 错峰）。
    pub(crate) next_target_refresh: u64,
    /// 小队初始人数（用于按伤亡比例扣减士气）。
    pub(crate) initial_members: u32,
    /// 小队士气（0..=1）；崩溃后进入溃逃。
    pub(crate) morale: f32,
    /// 是否处于溃逃状态。
    pub(crate) routing: bool,
    /// 溃逃时的撤离目标点。
    pub(crate) rout_target: Vec2,
    /// 下次允许在溃逃中重选撤离目标点的 tick。
    pub(crate) rout_next_retarget: u64,
    /// 最近一次受到伤害/士气打击的 tick（用于判定脱离交火后的重整窗口）。
    pub(crate) last_damage_tick: u64,
    /// 溃逃后附近持续无威胁的累计 tick。
    pub(crate) calm_ticks: u32,
    /// 到达行军目标后无视野内敌人时，局部搜索到的最邻近可达清剿目标。
    pub(crate) cleanup_target: Option<UnitId>,
    /// 附近无可达敌人时的集结点（地图中心），促成双方残兵重新接触。
    pub(crate) cleanup_sweep: Option<Vec2>,
    /// 模拟 LOD 更新步长（1=L0 每 tick，2=L1 隔 tick，4=L2 隔 3 tick，按小队统一错峰）。
    pub(crate) lod_stride: u8,
    /// 是否由玩家指令接管（true 时分层 AI 跳过该小队，避免覆盖玩家操作）。
    pub(crate) manual_control: bool,
}

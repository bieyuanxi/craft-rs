use super::*;
use crate::tuning::*;
use serde::{Deserialize, Serialize};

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
    /// 普通攻击当前阶段。
    pub(crate) attack_phase: AttackPhase,
    /// 前摇剩余秒数（仅 `Windup` 期间 > 0）。
    pub(crate) windup_timer: f32,
    /// 本次前摇总时长（用于快照进度，非前摇阶段为 0）。
    pub(crate) windup_total: f32,
    /// 前摇锁定的目标：目标切换/指令变更时取消前摇。
    pub(crate) windup_target: Option<UnitId>,
    /// 前摇开始时的冲撞事件序号：前摇期间发生新的撞击失稳时打断。
    pub(crate) windup_impact_seq: u32,
    /// 冲撞事件序号：分离阶段每次对该单位结算撞击时递增。
    pub(crate) impact_seq: u32,
    /// 骑兵/长矛兵冲锋值（0..=1）：连续移动积累，提供移速与下次近战伤害加成。
    pub(crate) charge: f32,
    /// 本单位的模拟 LOD 更新步长与错峰相位（由 `assign_simulation_lod` 同步维护）。
    pub(crate) lod_stride: u8,
    pub(crate) lod_phase: u8,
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
    /// 连续移动受阻 tick 计数（卡死检测）。
    pub(crate) stuck_ticks: u32,
    /// 是否存在单兵独立指令覆盖：启用后忽略小队指令/阵型槽位/溃逃，按自身 `order` 行动，
    /// 小队其余成员仍执行小队指令。整队指令或交还 AI 时清除。
    pub(crate) manual_order: bool,
    /// 单兵独立姿态覆盖；None 时沿用所属小队姿态（独立单位为自身 `stance`）。
    pub(crate) manual_stance: Option<Stance>,
    /// 单兵独立状态是否已加入 `solo_units` 校验列表（避免重复注册）。
    pub(crate) manual_tracked: bool,
    /// Charge 指令是否已抵达冲锋目标：持久化后不再在“追击敌人/返回目标点”之间逐 tick 切换。
    pub(crate) charge_arrived: bool,
    /// 兵种专属状态（玫瑰骑士技能计时、弓骑兵双武器/骑射风筝、避让目标列表）。
    /// 稀疏装箱：仅需要这些能力的单位分配，避免所有兵种常驻 71B 冷字段。
    pub(crate) special_state: Option<Box<SpecialState>>,
}

/// 兵种专属/稀疏状态集合。
pub(crate) struct SpecialState {
    /// 玫瑰骑士旋转大剑剩余持续时间（秒；0 表示未在旋转）。
    pub(crate) spin_timer: f32,
    /// 玫瑰骑士旋转大剑冷却剩余秒数。
    pub(crate) spin_cooldown: f32,
    /// 玫瑰骑士玫瑰重斩冷却剩余秒数。
    pub(crate) heavy_cooldown: f32,
    /// 当前武器模式（弓/短剑）。
    pub(crate) weapon_mode: WeaponMode,
    /// 换武器剩余锁定秒数；> 0 时不能攻击。
    pub(crate) weapon_swap_timer: f32,
    /// 换武器锁定总时长（用于快照换武器进度）。
    pub(crate) weapon_swap_total: f32,
    /// 骑射威胁缓存（最近 9m 内威胁；脱战/目标死亡后清空）。
    pub(crate) skirmish_threat: Option<UnitId>,
    /// 下次刷新骑射威胁缓存的活跃 tick。
    pub(crate) next_threat_refresh: u64,
    /// 风筝后撤滞回状态（进入 9m 开启，退到 14m 或受阻解除）。
    pub(crate) kite_retreating: bool,
    /// 后撤受阻标记：贴墙/地形阻挡后停止后撤，待脱险或切短剑。
    pub(crate) kite_blocked: bool,
    /// 风筝锚点：未后撤时随当前位置更新，后撤距离不超过 leash_radius。
    pub(crate) kite_anchor: Vec2,
    /// 暂时避开的目标及过期 tick（不可达 / LOS 受阻）。
    pub(crate) avoid_targets: Vec<(UnitId, u64)>,
    /// 灼烧剩余持续时间（整数 tick；0 表示未灼烧）。
    pub(crate) burn_ticks_remaining: u32,
    /// 距下一次灼烧跳伤的剩余 tick（0 表示本 tick 立即跳伤）。
    pub(crate) burn_tick_timer: u32,
    /// 灼烧来源发射者兵种（用于伤害结算与克制口径）。
    pub(crate) burn_attacker: UnitKind,
}

impl SpecialState {
    pub(crate) fn new(kind: UnitKind, id: UnitId, pos: Vec2) -> Self {
        Self {
            spin_timer: 0.0,
            spin_cooldown: 0.0,
            heavy_cooldown: 0.0,
            weapon_mode: WeaponMode::Bow,
            weapon_swap_timer: 0.0,
            weapon_swap_total: 0.0,
            skirmish_threat: None,
            next_threat_refresh: (id.0 as u64).wrapping_add(kind.index() as u64) % 4,
            kite_retreating: false,
            kite_blocked: false,
            kite_anchor: pos,
            avoid_targets: Vec::new(),
            burn_ticks_remaining: 0,
            burn_tick_timer: 0,
            burn_attacker: UnitKind::FirePotThrower,
        }
    }

    fn new_at_pos(pos: Vec2) -> Self {
        Self {
            spin_timer: 0.0,
            spin_cooldown: 0.0,
            heavy_cooldown: 0.0,
            weapon_mode: WeaponMode::Bow,
            weapon_swap_timer: 0.0,
            weapon_swap_total: 0.0,
            skirmish_threat: None,
            next_threat_refresh: 0,
            kite_retreating: false,
            kite_blocked: false,
            kite_anchor: pos,
            avoid_targets: Vec::new(),
            burn_ticks_remaining: 0,
            burn_tick_timer: 0,
            burn_attacker: UnitKind::FirePotThrower,
        }
    }
}

impl Unit {
    /// 该兵种是否需要保留专属状态（特殊能力或骑射双武器能力）。
    pub(crate) fn needs_special_state(kind: UnitKind) -> bool {
        kind.def().special.is_some() || kind.def().skirmisher.is_some()
    }

    pub(crate) fn special(&self) -> Option<&SpecialState> {
        self.special_state.as_deref()
    }

    pub(crate) fn special_mut(&mut self) -> Option<&mut SpecialState> {
        self.special_state.as_deref_mut()
    }

    /// 取得专属状态；若此前未分配（如首次需要避让目标）则按当前坐标惰性创建。
    pub(crate) fn ensure_special(&mut self) -> &mut SpecialState {
        if self.special_state.is_none() {
            let pos = Vec2::new(self.pos.x, self.pos.z);
            self.special_state = Some(Box::new(SpecialState::new_at_pos(pos)));
        }
        self.special_state.as_deref_mut().expect("special_state 已创建")
    }

    #[inline]
    pub(crate) fn weapon_mode(&self) -> WeaponMode {
        self.special().map_or(WeaponMode::Bow, |s| s.weapon_mode)
    }

    #[inline]
    pub(crate) fn spin_timer(&self) -> f32 {
        self.special().map_or(0.0, |s| s.spin_timer)
    }

    #[inline]
    pub(crate) fn weapon_swap_progress(&self) -> f32 {
        self.special().map_or(0.0, |s| {
            if s.weapon_swap_timer > 0.0 && s.weapon_swap_total > 0.0 {
                (1.0 - s.weapon_swap_timer / s.weapon_swap_total).clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
    }

    #[inline]
    pub(crate) fn avoid_targets(&self) -> &[(UnitId, u64)] {
        self.special()
            .map_or(&[], |s| s.avoid_targets.as_slice())
    }

    /// 灼烧剩余 tick（0 表示未灼烧）。
    #[inline]
    pub(crate) fn burn_ticks_remaining(&self) -> u32 {
        self.special().map_or(0, |s| s.burn_ticks_remaining)
    }

    /// 重置灼烧状态（灼烧结束/阵亡时调用，避免残留计时）。
    pub(crate) fn clear_burn_state(&mut self) {
        if let Some(special) = self.special_mut() {
            special.burn_ticks_remaining = 0;
            special.burn_tick_timer = 0;
        }
    }

    pub(crate) fn clear_avoid_targets(&mut self) {
        if let Some(special) = self.special_mut() {
            special.avoid_targets.clear();
        }
    }

    /// 清理骑射风筝状态（新指令/重置时调用）。
    pub(crate) fn reset_skirmish_state(&mut self) {
        let pos = Vec2::new(self.pos.x, self.pos.z);
        if let Some(special) = self.special_mut() {
            special.skirmish_threat = None;
            special.kite_retreating = false;
            special.kite_blocked = false;
            special.kite_anchor = pos;
            special.next_threat_refresh = 0;
        }
    }
}

impl Unit {
    /// 单位是否按独立指令移动（不属于小队，或存在单兵独立指令覆盖）。
    #[inline]
    pub(crate) fn uses_solo_order(&self) -> bool {
        self.squad.is_none() || self.manual_order
    }

    /// 当前有效姿态：单兵姿态覆盖优先，其次小队姿态，最后自身姿态。
    #[inline]
    pub(crate) fn effective_stance(&self, squads: &[Squad]) -> Stance {
        if let Some(stance) = self.manual_stance {
            return stance;
        }
        if let Some(sid) = self.squad
            && let Some(sq) = squads.get(sid.0 as usize)
        {
            return sq.stance;
        }
        self.stance
    }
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

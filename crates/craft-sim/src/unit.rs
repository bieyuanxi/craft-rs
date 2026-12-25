use super::*;

pub(crate) struct Unit {
    pub(crate) team: TeamId,
    pub(crate) kind: UnitKind,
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
    /// 是否存在避让目标表项：普通单位热路径仅做 1 字节早退，避免访问稀疏侧表。
    pub(crate) has_avoid_targets: bool,
}

impl Unit {
    /// 兵种目录数值配置（热/冷拆分：不再在 Unit 内复制一份 64B 只读目录数据）。
    #[inline]
    pub(crate) fn stats(&self) -> UnitStats {
        self.kind.default_stats()
    }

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

/// 单位热列（SoA 迁移第一步）：仅保存高频空间索引/索敌所需的紧凑字段。
///
/// 当前作为 `Unit` 的镜像维护，用于让 acquire 重建等热路径按连续数组扫描，
/// 避免逐单位加载大结构体缓存行；后续可逐步把更多热字段迁入并按列直接供各阶段使用。
#[derive(Default, Debug)]
pub(crate) struct UnitHotColumns {
    /// 单位脚底世界坐标 XZ（与 `Unit::pos.x/z` 同步）。
    pub(crate) pos: Vec<Vec2>,
    /// 阵营原始 tag（与 `Unit::team.0` 同步；阵营创建后不变）。
    pub(crate) team: Vec<u8>,
    /// 存活标记（1=alive，0=dead；与 `Unit::alive` 同步）。
    pub(crate) alive: Vec<u8>,
    /// 碰撞半径（与 `kind.def().stats.radius.max(0.0)` 同步；兵种不变时静态）。
    pub(crate) radius: Vec<f32>,
    /// 击退残余速度（与 `Unit::knockback` 同步；仅 separation/combat 写入）。
    pub(crate) knockback: Vec<Vec2>,
}

impl UnitHotColumns {
    #[inline]
    pub(crate) fn push(&mut self, pos: Vec2, team: TeamId, alive: bool, radius: f32) {
        self.pos.push(pos);
        self.team.push(team.0);
        self.alive.push(u8::from(alive));
        self.radius.push(radius);
        self.knockback.push(Vec2::ZERO);
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.pos.len()
    }

    #[inline]
    pub(crate) fn set_pos(&mut self, idx: usize, pos: Vec2) {
        self.pos[idx] = pos;
    }

    #[inline]
    pub(crate) fn set_pos_from_vec3(&mut self, idx: usize, pos: Vec3) {
        self.pos[idx] = Vec2::new(pos.x, pos.z);
    }

    #[inline]
    pub(crate) fn set_alive(&mut self, idx: usize, alive: bool) {
        self.alive[idx] = u8::from(alive);
    }

    #[inline]
    pub(crate) fn set_knockback(&mut self, idx: usize, knockback: Vec2) {
        self.knockback[idx] = knockback;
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

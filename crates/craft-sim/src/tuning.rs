//! 子系统调参常量：按归属分组维护；跨 crate 真正需要的常量由 `lib.rs` 公开。

pub(crate) mod fire {
    /// 火场与灼烧参数（秒口径，内部按 tick_hz 换算为整数 tick 保证确定性）。
    pub(crate) const FIRE_PATCH_SECONDS: f32 = 4.0;
    pub(crate) const FIRE_PATCH_REFRESH_SECONDS: f32 = 0.125;
    pub(crate) const FIRE_BURN_LINGER_SECONDS: f32 = 1.5;
    pub(crate) const FIRE_BURN_TICK_SECONDS: f32 = 0.5;
    pub(crate) const FIRE_PATCH_RADIUS: f32 = 2.8;
    pub(crate) const FIRE_IMPACT_RADIUS: f32 = 1.5;
    pub(crate) const FIRE_IMPACT_DAMAGE: f32 = 6.0;
    pub(crate) const FIRE_BURN_DAMAGE: f32 = 4.0;
    pub(crate) const FIRE_BURN_MORALE: f32 = 0.008;
    pub(crate) const FIRE_VERTICAL_TOLERANCE: f32 = 2.0;
    /// 骑兵/弓骑兵灼烧士气伤害倍率（仅士气，不改伤害）。
    pub(crate) const MOUNTED_FIRE_MORALE_MULT: f32 = 1.5;
}

pub(crate) mod projectile {
    /// 弹丸单子步最大位移（m）。
    pub(crate) const MAX_SUBSTEP_DIST: f32 = 0.5;
    /// 弹丸单 tick 最大子步数。
    pub(crate) const MAX_SUBSTEPS: usize = 32;
    /// 弹丸命中查询包围盒扩展量（覆盖最大单位半径）。
    pub(crate) const HIT_QUERY_MARGIN: f32 = 1.0;
    /// 高抛长箭速度伤害系数下限（最低初速兜底，仍保留基础伤害的 70%）。
    pub(crate) const LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN: f32 = 0.70;
    /// 高抛长箭速度伤害系数上限（高处下射/速度散布上限封顶）。
    pub(crate) const LONG_ARROW_SPEED_DAMAGE_FACTOR_MAX: f32 = 1.25;
    /// 炮兵/爆炸对周围单位的士气冲击。
    pub(crate) const ARTILLERY_MORALE_SHOCK: f32 = 0.03;
}

pub(crate) mod combat {
    /// 眼位/弹丸发射高度（相对脚底，m）。
    pub(crate) const EYE_HEIGHT: f32 = 1.2;
    /// 单位受弹高度（脚底以上，m）。
    pub(crate) const UNIT_HIT_HEIGHT: f32 = 2.0;
    /// 地形视线起点/终点容差。
    pub(crate) const LOS_TOLERANCE: f32 = 1e-3;
    /// 视线命中点距目标小于该值视为到达目标而非遮挡。
    pub(crate) const LOS_TARGET_EPS: f32 = 0.05;
    /// 近战阻挡检查高度（相对脚底，低于 1m 矮墙）。
    pub(crate) const MELEE_SIGHT_HEIGHT: f32 = 0.6;
    /// 溅射伤害允许的最大垂直落差（m）。
    pub(crate) const SPLASH_VERTICAL_TOLERANCE: f32 = 2.0;
    /// 骑兵冲锋：满冲锋时的近战伤害加成（+100%，即 2 倍伤害）。
    pub(crate) const CAVALRY_CHARGE_DAMAGE_BONUS: f32 = 1.0;
    /// 侧翼/背后受击的额外士气伤害。
    pub(crate) const FLANK_MORALE_DAMAGE: f32 = 0.01;
}

pub(crate) mod movement {
    /// 朝向平滑转速（rad/s）。
    pub(crate) const TURN_RATE: f32 = 10.0;
    /// 近战攻击冷却期间的“保持交战”容差：目标仅因击退/漂移短暂超出攻击距离时原地等待，
    /// 避免每个 tick 在“进入射程停步/被击退出射程再追一步”之间高频往返抽搐。
    pub(crate) const ATTACK_HOLD_MARGIN: f32 = 0.75;
    /// 冲锋速度倍率。
    pub(crate) const CHARGE_SPEED_MULT: f32 = 1.4;
    /// 冲锋指令抵达判定半径（m）：一旦进入即持久化，避免抵达后在追击/返回间来回切换。
    pub(crate) const CHARGE_ARRIVE_RADIUS: f32 = 0.5;
    /// 移动到达判定 epsilon。
    pub(crate) const ARRIVE_EPS: f32 = 1e-3;
    /// 距离目标点该范围内直接朝阵型槽位/终点收敛，不再采样流场。
    pub(crate) const DIRECT_NEAR: f32 = 2.0;
    /// 连续被阻挡达到该 tick 数后触发重规划/放弃目标（32Hz 下约 1s）。
    pub(crate) const STUCK_LIMIT: u32 = 32;
    /// 骑兵冲锋：连续移动积累到满冲锋值所需秒数。
    pub(crate) const CAVALRY_CHARGE_BUILD_TIME: f32 = 1.2;
    /// 骑兵冲锋：停止移动后冲锋值衰减到 0 的秒数。
    pub(crate) const CAVALRY_CHARGE_DECAY_TIME: f32 = 0.7;
    /// 骑兵冲锋：满冲锋时的移动速度加成（+35%）。
    pub(crate) const CAVALRY_CHARGE_SPEED_BONUS: f32 = 0.35;
    /// 动量跟踪时间常数（秒）：动量随实际位移建立/衰减的平滑时间。
    pub(crate) const MOMENTUM_TRACK_TIME: f32 = 0.2;
    /// 失调恢复时间（秒，从满失调恢复到 0）。
    pub(crate) const STAGGER_RECOVERY_TIME: f32 = 0.8;
    /// 失调对移动速度的最大削减比例（满失调时保留 20% 移速）。
    pub(crate) const STAGGER_SPEED_SLOW: f32 = 0.8;
    /// 骑兵冲撞：压入身体接触所需的最低冲锋值。
    pub(crate) const PRESS_CHARGE_MIN: f32 = 0.3;
    /// 冲撞：失调高于该值时暂停压入接触（先停下交战或恢复）。
    pub(crate) const PRESS_STAGGER_LIMIT: f32 = 0.3;
    /// 追击流场目标量化的单元块边长（格）：移动中的敌人共享同一块流场，
    /// 避免目标每跨一格就触发整图流场重算。
    pub(crate) const PURSUIT_FLOW_BLOCK_CELLS: i32 = 8;
    /// 仅在距离超过该值时才使用量化流场目标（近距离直接转向/滑步足够）。
    pub(crate) const PURSUIT_FLOW_QUANTIZE_DISTANCE: f32 = 12.0;
    /// 移动阶段逻辑并行分片数（固定值，仅依赖块长度与分片编号，与物理 worker 数无关）。
    pub(crate) const MOVEMENT_DETERMINISTIC_SHARDS: usize = 64;
    /// 连续同阵营单位块达到该规模才启用并行移动路径（小块回退原串行实现）。
    pub(crate) const MOVEMENT_PARALLEL_MIN_UNITS: usize = 8192;
}

pub(crate) mod flow {
    /// 流场缓存上限（超出时整体清空，保持确定性）。
    pub(crate) const MAX_FLOW_CACHE: usize = 256;
    /// 每步最多同步计算的流场数量（防止大量受阻单位同帧触发整图流场重算尖峰）。
    pub(crate) const FLOW_COMPUTE_BUDGET_PER_TICK: u32 = 1;
}

pub(crate) mod acquire {
    /// 单兵自动索敌刷新间隔（tick，按单位 id 错峰；32Hz 下约 0.19s）。
    pub(crate) const ACQUIRE_STRIDE: u64 = 6;
    /// 小队共享目标刷新间隔（tick，按小队 id 错峰；32Hz 下约 0.41s）。
    pub(crate) const SQUAD_ACQUIRE_STRIDE: u64 = 13;
    /// 成员对共享目标的 LOS 周期抽查间隔（tick，按单位 id 错峰；32Hz 下约 1s）。
    pub(crate) const MEMBER_LOS_CHECK_STRIDE: u64 = 32;
    /// 不可达目标的避免有效期（tick，32Hz 下约 10 秒，过期后可重试）。
    pub(crate) const UNREACHABLE_AVOID_TICKS: u64 = 320;
    /// LOS 受阻目标的避免有效期（tick，32Hz 下约 2 秒，过期后重新校验）。
    pub(crate) const LOS_AVOID_TICKS: u64 = 64;
    /// 每个单位最多记录的目标避免项。
    pub(crate) const MAX_AVOID_TARGETS: usize = 16;
    /// 到达目标后主动清剿的局部搜索半径（m）：范围内可达敌人直接追歼，否则前往集结点。
    pub(crate) const CLEANUP_ENGAGE_RADIUS: f32 = 64.0;
    /// 清剿目标保持上限（m）：目标逃离过远即放弃并重新搜索/集结，避免跨图无限追逐。
    pub(crate) const CLEANUP_LEASH_RADIUS: f32 = CLEANUP_ENGAGE_RADIUS * 2.0;
}

pub(crate) mod squad {
    /// 只有达到该规模的小队才会因士气崩溃进入溃逃（避免小分队刚接战即溃散）。
    pub(crate) const MIN_ROUT_SQUAD_SIZE: u32 = 8;
    /// 士气崩溃进入溃逃的阈值。
    pub(crate) const MORALE_ROUT_THRESHOLD: f32 = 0.30;
    /// 重整后的士气值。
    pub(crate) const MORALE_RALLY_VALUE: f32 = 0.55;
    /// 溃逃后脱离伤害的冷静时间（tick，32Hz 下 3 秒）达到后重整。
    pub(crate) const ROUT_CALM_TICKS: u32 = 96;
    /// 溃逃移动速度倍率。
    pub(crate) const ROUT_SPEED_MULT: f32 = 1.15;
    /// 溃逃远离最近敌人的距离（m）。
    pub(crate) const ROUT_FLEE_DISTANCE: f32 = 80.0;
    /// 溃逃中重新选择撤离方向的间隔（tick，32Hz 下 2 秒），避免在敌群中来回折返。
    pub(crate) const ROUT_RETARGET_TICKS: u64 = 64;
}

pub(crate) mod skirmish {
    /// 骑射后撤连续受阻达到该 tick 数后停止后撤并原地迎战（32Hz 下 0.25s）。
    pub(crate) const SKIRMISH_STUCK_LIMIT: u32 = 8;
}

pub(crate) mod separation {
    /// 分离冲量系数（避免过冲/抖动）。
    pub(crate) const SEPARATION_FACTOR: f32 = 0.5;
    /// 每 tick 分离位移上限对应的速度（m/s，即 `SEP_MAX_SPEED * dt`）。
    pub(crate) const SEP_MAX_SPEED: f32 = 4.0;
    /// 动量碰撞：判定为撞击所需的最小法向接近速度（m/s），低于该值仅做几何分离。
    pub(crate) const IMPACT_MIN_CLOSING: f32 = 0.8;
    /// 动量碰撞：恢复系数（0 完全非弹性，1 完全弹性）。
    pub(crate) const IMPACT_RESTITUTION: f32 = 0.15;
    /// 动量碰撞：撞击伤害系数（按冲量 × 对方质量占比换算）。
    pub(crate) const IMPACT_DAMAGE_COEF: f32 = 3.2;
    /// 动量碰撞：撞击伤害折算的士气冲击系数（撞散阵型的士气震撼，控制在轻量级）。
    pub(crate) const IMPACT_MORALE_COEF: f32 = 0.0006;
    /// 动量碰撞：冲锋值/冲势消耗倍率（按撞击导致的速度损失比例放大）。
    pub(crate) const IMPACT_DISRUPTION_GAIN: f32 = 4.0;
    /// 动量碰撞：击退速度上限（m/s）。
    pub(crate) const IMPACT_MAX_KNOCKBACK_SPEED: f32 = 6.0;
    /// 动量碰撞：击退速度衰减摩擦（1/s）。
    pub(crate) const IMPACT_KNOCKBACK_FRICTION: f32 = 6.0;
    /// 动量碰撞：同一单位的再次撞击冷却（秒），避免持续接触时每 tick 重复结算。
    pub(crate) const IMPACT_COOLDOWN: f32 = 0.45;
    /// 分离阶段固定逻辑分片数（与历史 4 worker 分片/归约顺序一致；物理 worker 数由 StagePool 配置，
    /// 只影响调度不影响分片划分与归约结果）。
    pub(crate) const SEP_DETERMINISTIC_SHARDS: usize = 4;
    /// 分片并行分离触发的最小存活单位数（低于该值顺序计算更省）。
    pub(crate) const SEP_PARALLEL_MIN_ALIVE: usize = 8192;
}

pub(crate) mod lod {
    /// 模拟 LOD L1 简化更新步长（tick）：每 2 tick 更新一次，移动/冷却按 2×dt 补偿。
    pub(crate) const LOD_L1_STRIDE: u8 = 2;
    /// 模拟 LOD L2 低频更新步长（tick）：每 4 tick 更新一次，移动按 4×dt 补偿。
    pub(crate) const LOD_L2_STRIDE: u8 = 4;
    /// 模拟 LOD 配额随伤亡/增援周期重平衡间隔（tick，32Hz 下 5 秒）。
    pub(crate) const LOD_REBALANCE_TICKS: u64 = 160;
}

pub(crate) mod world {
    /// 空间哈希单元格尺寸。
    pub(crate) const HASH_CELL_SIZE: f32 = 4.0;
}

pub(crate) mod rose {
    /// 玫瑰骑士「旋转大剑」技能冷却（秒，自触发起算）。
    pub(crate) const ROSE_SPIN_COOLDOWN: f32 = 6.0;
    /// 玫瑰骑士「旋转大剑」触发与伤害半径（m）。
    pub(crate) const ROSE_SPIN_RADIUS: f32 = 3.6;
    /// 玫瑰骑士「旋转大剑」伤害倍率（相对普通攻击）。
    pub(crate) const ROSE_SPIN_DAMAGE_MULT: f32 = 1.5;
    /// 玫瑰骑士「旋转大剑」径向击退速度（m/s）。
    pub(crate) const ROSE_SPIN_KNOCKBACK: f32 = 3.2;
    /// 玫瑰骑士「旋转大剑」附加失调值。
    pub(crate) const ROSE_SPIN_STAGGER: f32 = 0.35;
    /// 玫瑰骑士「旋转大剑」每次命中造成的额外士气冲击。
    pub(crate) const ROSE_SPIN_MORALE_SHOCK: f32 = 0.05;
    /// 玫瑰骑士「玫瑰重斩」技能冷却（秒）。
    pub(crate) const ROSE_HEAVY_COOLDOWN: f32 = 4.5;
    /// 玫瑰骑士「玫瑰重斩」伤害倍率。
    pub(crate) const ROSE_HEAVY_DAMAGE_MULT: f32 = 2.0;
    /// 玫瑰骑士「玫瑰重斩」附加失调值。
    pub(crate) const ROSE_HEAVY_STAGGER: f32 = 0.4;
    /// 玫瑰骑士「玫瑰重斩」附加士气冲击。
    pub(crate) const ROSE_HEAVY_MORALE_SHOCK: f32 = 0.08;
}

pub(crate) use acquire::*;
pub(crate) use combat::*;
pub(crate) use fire::*;
pub(crate) use flow::*;
pub(crate) use lod::*;
pub(crate) use movement::*;
pub(crate) use projectile::*;
pub(crate) use rose::*;
pub(crate) use separation::*;
pub(crate) use skirmish::*;
pub(crate) use squad::*;
pub(crate) use world::*;

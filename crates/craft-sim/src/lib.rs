//! 权威模拟：单位、小队、阵型、移动/群体碰撞、战斗、弹道、事件与快照。
//!
//! 契约要点：
//! - 固定步长 `tick`；渲染层只读快照，不反向修改状态。
//! - 仅使用内部确定性 RNG 与按 id 升序遍历，保证同种子同平台可复现。
//! - 禁止 O(n²) 全量遍历：邻域/索敌/命中通过 `craft-spatial::SpatialHash` 查询。
//! - 移动由 `craft-nav::{NavGrid, FlowField}` 引导，单位之间使用质量加权分离。
//! - 地形交互通过 `craft_core::TerrainQuery`（地表高度、体素射线），不直接依赖体素 crate。

pub use craft_core::{SquadId, TeamId, UnitId};
use craft_core::{Rng, TerrainQuery, Vec2, Vec3};
use craft_nav::{FlowField, NavGrid};
use craft_spatial::SpatialHash;

/// 单位原型。M1 提供四类。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnitKind {
    /// 近战步兵（剑盾）。
    Swordsman,
    /// 远程步兵（弓）。
    Archer,
    /// 骑兵（高机动近战）。
    Cavalry,
    /// 炮兵（抛射爆炸弹）。
    Cannon,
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
    pub spread: f32,
    /// 溅射半径（m），0 表示单体伤害。
    pub splash_radius: f32,
    /// 索敌/交战视野（m）。
    pub vision_range: f32,
}

impl UnitKind {
    pub fn default_stats(self) -> UnitStats {
        todo!("implement UnitKind::default_stats")
    }

    pub fn display_name(self) -> &'static str {
        match self {
            UnitKind::Swordsman => "剑士",
            UnitKind::Archer => "弓手",
            UnitKind::Cavalry => "骑兵",
            UnitKind::Cannon => "火炮",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProjectileKind {
    Arrow,
    Bullet,
    Cannonball,
    Shell,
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
    Move { target: Vec2 },
    /// 攻击移动：行军中遇敌则停下交战，击溃后继续向目标推进。
    AttackMove { target: Vec2 },
    /// 集中攻击指定单位；目标死亡后回到自动索敌。
    AttackTarget { target: UnitId },
    /// 冲锋：忽略阵型向目标区域/最近敌人高速突击。
    Charge { target: Vec2 },
    /// 撤退：向目标点撤离，不主动接战。
    Retreat { target: Vec2 },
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
    pub state: UnitState,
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

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub tick_hz: u32,
    pub gravity: f32,
    /// 群体分离强度系数。
    pub separation_strength: f32,
    /// 投射物最大存活时间（秒）。
    pub max_projectile_time: f32,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            tick_hz: craft_core::DEFAULT_TICK_HZ,
            gravity: 9.8,
            separation_strength: 1.0,
            max_projectile_time: 12.0,
        }
    }
}

/// 权威模拟世界。
pub struct SimWorld {
    _placeholder: (),
}

impl SimWorld {
    pub fn new(_nav_grid: NavGrid, _config: SimConfig) -> Self {
        todo!("implement SimWorld::new")
    }

    pub fn config(&self) -> &SimConfig {
        todo!("implement SimWorld::config")
    }

    pub fn nav_grid(&self) -> &NavGrid {
        todo!("implement SimWorld::nav_grid")
    }

    /// 替换导航网格（体素地形变化后由应用层重建传入）；各小队流场缓存需失效。
    pub fn set_nav_grid(&mut self, _grid: NavGrid) {
        todo!("implement SimWorld::set_nav_grid")
    }

    /// 推进一个固定模拟步；`dt = 1 / config.tick_hz`。
    pub fn tick(&mut self, _terrain: &dyn TerrainQuery) {
        todo!("implement SimWorld::tick")
    }

    /// 在地面生成单个单位；`pos` 为世界 XZ。
    pub fn spawn_unit(&mut self, _kind: UnitKind, _team: TeamId, _pos: Vec2) -> UnitId {
        todo!("implement SimWorld::spawn_unit")
    }

    /// 按阵型生成一支小队；返回 SquadId。单位初始朝向 +Z。
    pub fn spawn_squad(
        &mut self,
        _kind: UnitKind,
        _team: TeamId,
        _center: Vec2,
        _count: usize,
        _formation: Formation,
    ) -> SquadId {
        todo!("implement SimWorld::spawn_squad")
    }

    /// 对一组单位下达指令（按小队聚合应用）。
    pub fn issue_order(&mut self, _units: &[UnitId], _order: Order) {
        todo!("implement SimWorld::issue_order")
    }

    /// 直接对整支小队下达指令。
    pub fn issue_squad_order(&mut self, _squad: SquadId, _order: Order) {
        todo!("implement SimWorld::issue_squad_order")
    }

    pub fn squad_of(&self, _unit: UnitId) -> Option<SquadId> {
        todo!("implement SimWorld::squad_of")
    }

    /// 返回该小队当前存活成员（按 UnitId 升序）。
    pub fn squad_members(&self, _squad: SquadId) -> Vec<UnitId> {
        todo!("implement SimWorld::squad_members")
    }

    pub fn squad_count(&self) -> usize {
        todo!("implement SimWorld::squad_count")
    }

    pub fn unit_count(&self) -> usize {
        todo!("implement SimWorld::unit_count")
    }

    /// 单位当前世界坐标（存活）；无效/已死亡返回 None。
    pub fn unit_position(&self, _id: UnitId) -> Option<Vec3> {
        todo!("implement SimWorld::unit_position")
    }

    pub fn team_stats(&self, _team: TeamId) -> TeamStats {
        todo!("implement SimWorld::team_stats")
    }

    /// 已知所有阵营的统计（按 TeamId 升序）。
    pub fn all_team_stats(&self) -> Vec<(TeamId, TeamStats)> {
        todo!("implement SimWorld::all_team_stats")
    }

    /// 覆盖写入所有存活单位快照（`out` 先 clear，按 UnitId 升序）。
    pub fn units_snapshot(&self, _out: &mut Vec<UnitSnapshot>) {
        todo!("implement SimWorld::units_snapshot")
    }

    /// 覆盖写入所有活跃投射物快照。
    pub fn projectiles_snapshot(&self, _out: &mut Vec<ProjectileSnapshot>) {
        todo!("implement SimWorld::projectiles_snapshot")
    }

    /// 取出自上次调用以来的事件并清空（`out` 先 clear）。
    pub fn drain_events(&mut self, _out: &mut Vec<SimEvent>) {
        todo!("implement SimWorld::drain_events")
    }

    pub fn projectile_count(&self) -> usize {
        todo!("implement SimWorld::projectile_count")
    }
}

//! ECS v3 模拟资源、`SimId` 索引与快照/哈希占位实现。

use bevy_ecs::entity::Entity;
use bevy_ecs::prelude::*;
use bevy_tasks::{TaskPool, TaskPoolBuilder};
use craft_core::{TeamId, UnitId, Vec2, Vec3};
use craft_nav::{FlowField, NavGrid};
use craft_sim_api::UnitState;
use craft_sim_kernel::UnitKind;

/// v3 状态哈希 schema 版本；旧 v1 hash 不作为兼容目标。
pub const ECS_STATE_HASH_VERSION: u32 = 3;

/// 模拟时钟：固定 tick 手动推进，不依赖 Bevy `FixedUpdate` 或系统墙钟。
#[derive(Resource, Clone, Copy, Debug)]
pub struct SimClock {
    pub tick: u64,
    pub dt: f32,
}

impl Default for SimClock {
    fn default() -> Self {
        Self {
            tick: 0,
            dt: 1.0 / craft_core::DEFAULT_TICK_HZ as f32,
        }
    }
}

/// 固定 tick 的私有任务池（不占用全局 `ComputeTaskPool`，避免与 GUI 渲染竞争）。
#[derive(Resource)]
pub struct SimPool {
    pool: TaskPool,
    pub workers: usize,
}

impl SimPool {
    pub fn new(workers: usize) -> Self {
        let workers = workers.max(1);
        let pool = TaskPoolBuilder::new()
            .num_threads(workers)
            .thread_name("craft-ecs-sim".to_string())
            .build();
        Self { pool, workers }
    }

    pub fn pool(&self) -> &TaskPool {
        &self.pool
    }
}

impl Default for SimPool {
    fn default() -> Self {
        Self::new(4)
    }
}

/// 导航/共享流场资源；每个场景目标格对应一个预计算流场槽位。
#[derive(Resource)]
pub struct SimNav {
    pub grid: NavGrid,
    pub flows: Vec<FlowField>,
}

/// 场景级模拟参数（种子/重力/弹丸寿命）。
#[derive(Resource, Clone, Copy, Debug)]
pub struct SimParams {
    pub seed: u64,
    pub gravity: f32,
    pub max_projectile_time: f32,
    pub tick_hz: u32,
}

impl Default for SimParams {
    fn default() -> Self {
        Self {
            seed: 0,
            gravity: 9.8,
            max_projectile_time: 12.0,
            tick_hz: craft_core::DEFAULT_TICK_HZ,
        }
    }
}

/// 阶段计时（仅诊断；每 tick 覆盖，不参与状态哈希）。
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct StageTimings {
    pub acquire_ms: f64,
    pub acquire_grid_ms: f64,
    pub acquire_refresh_ms: f64,
    pub acquire_assign_ms: f64,
    pub skirmish_ms: f64,
    pub movement_ms: f64,
    pub separation_ms: f64,
    pub combat_ms: f64,
    pub combat_decide_ms: f64,
    pub combat_apply_ms: f64,
    pub combat_special_ms: f64,
    pub projectile_ms: f64,
    pub fire_ms: f64,
    pub snapshot_ms: f64,
}

/// 稳定 `UnitId` → `Entity` 稠密索引；`Entity` 不进入排序/哈希/回放。
#[derive(Resource, Default, Debug)]
pub struct SimIndex {
    slots: Vec<Option<Entity>>,
}

impl SimIndex {
    pub fn insert(&mut self, id: UnitId, entity: Entity) {
        let idx = id.0 as usize;
        if self.slots.len() <= idx {
            self.slots.resize(idx + 1, None);
        }
        self.slots[idx] = Some(entity);
    }

    pub fn get(&self, id: UnitId) -> Option<Entity> {
        self.slots.get(id.0 as usize).copied().flatten()
    }

    pub fn remove(&mut self, id: UnitId) -> Option<Entity> {
        self.slots
            .get_mut(id.0 as usize)
            .and_then(|slot| slot.take())
    }

    pub fn len(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn slot_len(&self) -> usize {
        self.slots.len()
    }

    pub fn clear_for_setup(&mut self) {
        self.slots.clear();
    }
}

/// 稳定 `UnitId` → 热 Table 稠密行号（供 Acquire/Combat/Projectile 列切片交叉查表）。
pub const INVALID_DENSE: u32 = u32::MAX;

#[derive(Resource, Default, Debug)]
pub struct SimDenseIndex {
    map: Vec<u32>,
}

impl SimDenseIndex {
    pub fn set(&mut self, id: UnitId, dense: u32) {
        let idx = id.0 as usize;
        if self.map.len() <= idx {
            self.map.resize(idx + 1, INVALID_DENSE);
        }
        self.map[idx] = dense;
    }

    #[inline]
    pub fn get(&self, id: UnitId) -> Option<usize> {
        let dense = *self.map.get(id.0 as usize)?;
        (dense != INVALID_DENSE).then_some(dense as usize)
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn map_len(&self) -> usize {
        self.map.len()
    }
}

/// 小队级索敌共享状态（Phase 2.0：小队共享目标 + 错峰刷新）。
#[derive(Clone, Copy, Debug)]
pub struct SquadEcsState {
    pub team: TeamId,
    pub target: Option<UnitId>,
    pub next_refresh: u64,
    /// 当前队长稠密行号（死亡后从本小队成员稠密区间重选）。
    pub leader_dense: u32,
    /// 本小队成员在稳定热 Table 中的稠密区间（Phase 2.0 无动态增删/重排）。
    pub first_dense: u32,
    pub member_count: u32,
    /// 小队士气（0..=1）。
    pub morale: f32,
    /// 是否处于溃逃状态。
    pub routing: bool,
    /// 溃逃撤离目标点。
    pub rout_target: Vec2,
    /// 下次允许重选撤离点的 tick。
    pub rout_next_retarget: u64,
    /// 最近一次受击/士气打击的 tick（用于脱离交火后的重整）。
    pub last_damage_tick: u64,
    /// 溃逃后无威胁累计 tick（诊断/状态用）。
    pub calm_ticks: u32,
    /// 部署时的原始移动目标与流场槽位（溃逃结束后恢复）。
    pub order_target: Option<Vec2>,
    pub flow_slot: u16,
}

#[derive(Resource, Default, Debug)]
pub struct SimSquads {
    pub states: Vec<SquadEcsState>,
}

/// 具备 SparseSet 特殊能力组件的单位 id 列表（Phase 2.3 场景静态部署；避免无特殊单位时全表查询）。
#[derive(Resource, Default, Debug)]
pub struct SimSpecialUnits {
    pub rose_knights: Vec<UnitId>,
    pub horse_archers: Vec<UnitId>,
}

/// 地面火场补丁（火油罐命中生成）。
#[derive(Clone, Copy, Debug)]
pub struct SimFirePatch {
    pub pos: Vec3,
    pub radius: f32,
    pub remaining_ticks: u32,
    pub refresh_countdown: u32,
    pub owner_team: TeamId,
    pub attacker: UnitKind,
    pub seed: u32,
}

#[derive(Resource, Default, Debug)]
pub struct SimFireState {
    pub patches: Vec<SimFirePatch>,
    pub next_seed: u32,
}

/// 按稳定 `UnitId` 排序的单单位快照（Phase 0 占位契约，不包含 SparseSet 能力字段）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EcsUnitSnapshot {
    pub id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    pub pos: Vec3,
    pub yaw: f32,
    pub hp: f32,
    pub state: UnitState,
    pub lod_stride: u8,
    pub lod_phase: u8,
}

/// 快照输出与新 v3 状态哈希。
#[derive(Resource, Default, Debug)]
pub struct EcsSnapshotBuffer {
    pub units: Vec<EcsUnitSnapshot>,
    pub state_hash: u64,
}

/// 新 v3 哈希：FNV-1a 64，固定 schema 版本 + 按 `UnitId` 升序的组件列记录。
pub fn hash_snapshots(units: &[EcsUnitSnapshot]) -> u64 {
    const OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01B3;

    #[inline]
    fn write_u32(h: &mut u64, value: u32) {
        *h ^= u64::from(value);
        *h = h.wrapping_mul(PRIME);
    }

    let mut h = OFFSET;
    write_u32(&mut h, ECS_STATE_HASH_VERSION);
    for s in units {
        write_u32(&mut h, s.id.0);
        write_u32(&mut h, u32::from(s.team.0));
        write_u32(&mut h, u32::from(s.kind.tag()));
        write_u32(&mut h, s.pos.x.to_bits());
        write_u32(&mut h, s.pos.y.to_bits());
        write_u32(&mut h, s.pos.z.to_bits());
        write_u32(&mut h, s.yaw.to_bits());
        write_u32(&mut h, s.hp.to_bits());
        write_u32(&mut h, u32::from(s.state.tag()));
        write_u32(&mut h, u32::from(s.lod_stride));
        write_u32(&mut h, u32::from(s.lod_phase));
    }
    h
}

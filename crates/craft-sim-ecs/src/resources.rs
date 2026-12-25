//! ECS v3 模拟资源、`SimId` 索引与快照/哈希占位实现。

use crate::combat::SimProjectile;
use bevy_ecs::entity::Entity;
use bevy_ecs::prelude::*;
use bevy_tasks::{TaskPool, TaskPoolBuilder};
use craft_core::{TeamId, UnitId, Vec2, Vec3};
use craft_nav::{FlowField, NavGrid};
use craft_sim_api::UnitState;
use craft_sim_kernel::{AttackPhase, UnitKind, WeaponMode};
use craft_voxel::{BlockRegistry, VoxelWorld};
use std::sync::Arc;

/// v3 状态哈希 schema 版本；旧 v1 hash 不作为兼容目标。
pub const ECS_STATE_HASH_VERSION: u32 = 5;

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

/// 权威体素地形（纯数据 + TerrainQuery 实现；供单位高度、视线、弹丸 raycast）。
#[derive(Resource, Clone)]
pub struct SimTerrain(pub Arc<VoxelWorld>);

impl SimTerrain {
    pub fn empty() -> Self {
        Self(Arc::new(VoxelWorld::new(BlockRegistry::default_blocks())))
    }
}

impl Default for SimTerrain {
    fn default() -> Self {
        Self::empty()
    }
}

/// 导航/共享流场资源；每个场景目标格对应一个预计算流场槽位。
#[derive(Resource)]
pub struct SimNav {
    pub grid: NavGrid,
    pub flows: Vec<FlowField>,
    pub max_height: usize,
}

/// 待处理的地形爆炸开坑请求（Projectile 写入，Terrain 系统消费）。
#[derive(Resource, Default, Debug)]
pub struct SimTerrainEvents {
    pub explosions: Vec<(Vec3, f32)>,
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
    pub ai_ms: f64,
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
    pub terrain_ms: f64,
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
    /// 小队相对部署块中心的初始站位偏移（保持群内阵列车道）。
    pub order_offset: Vec2,
    /// AttackMove 是否已抵达目标阵位（进入清剿/追击阶段）。
    pub reached_dest: bool,
    /// 抵达目标且附近无可达敌人时的集结点（地图中心）。
    pub cleanup_sweep: Option<Vec2>,
    /// 是否为 AttackMove 指令（启用抵达后的清剿/集结）。
    pub attack_move: bool,
    /// 玩家手动接管标记：为 true 时跳过 AI 清剿/集结重规划，保留显式指令。
    pub manual_control: bool,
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
    pub morale: f32,
    pub burn_ratio: f32,
    pub attack_cooldown: f32,
    pub attack_phase: AttackPhase,
    pub windup_progress: f32,
    pub spin_progress: f32,
    pub weapon_mode: WeaponMode,
    pub weapon_swap_progress: f32,
}

/// 快照辅助稀疏字段缓存（Burning/能力组件按稠密行号打点，未打点取默认值）。
#[derive(Resource, Default)]
pub struct SnapshotExtras {
    epoch: u32,
    stamps: Vec<u32>,
    burn_ratio: Vec<f32>,
    spin_progress: Vec<f32>,
    weapon_mode: Vec<u8>,
    weapon_swap_progress: Vec<f32>,
}

impl SnapshotExtras {
    pub fn begin_tick(&mut self, dense: usize) {
        if self.stamps.len() != dense {
            self.stamps.clear();
            self.stamps.resize(dense, 0);
            self.burn_ratio.clear();
            self.burn_ratio.resize(dense, 0.0);
            self.spin_progress.clear();
            self.spin_progress.resize(dense, 0.0);
            self.weapon_mode.clear();
            self.weapon_mode.resize(dense, 0);
            self.weapon_swap_progress.clear();
            self.weapon_swap_progress.resize(dense, 0.0);
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
    }

    #[inline]
    pub fn touch(&mut self, dense: usize) {
        if dense >= self.stamps.len() || self.stamps[dense] == self.epoch {
            return;
        }
        self.stamps[dense] = self.epoch;
        self.burn_ratio[dense] = 0.0;
        self.spin_progress[dense] = 0.0;
        self.weapon_mode[dense] = 0;
        self.weapon_swap_progress[dense] = 0.0;
    }

    #[inline]
    pub fn set_burn_ratio(&mut self, dense: usize, value: f32) {
        self.touch(dense);
        if dense < self.burn_ratio.len() {
            self.burn_ratio[dense] = value;
        }
    }

    #[inline]
    pub fn set_spin_progress(&mut self, dense: usize, value: f32) {
        self.touch(dense);
        if dense < self.spin_progress.len() {
            self.spin_progress[dense] = value;
        }
    }

    #[inline]
    pub fn set_weapon(&mut self, dense: usize, mode: u8, progress: f32) {
        self.touch(dense);
        if dense < self.weapon_mode.len() {
            self.weapon_mode[dense] = mode;
            self.weapon_swap_progress[dense] = progress;
        }
    }

    #[inline]
    fn has(&self, dense: usize) -> bool {
        self.stamps.get(dense).copied().unwrap_or(0) == self.epoch
    }

    /// 返回 (burn_ratio, spin_progress, weapon_mode_tag, weapon_swap_progress)。
    #[inline]
    pub fn values(&self, dense: usize) -> (f32, f32, u8, f32) {
        if self.has(dense) {
            (
                self.burn_ratio[dense],
                self.spin_progress[dense],
                self.weapon_mode[dense],
                self.weapon_swap_progress[dense],
            )
        } else {
            (0.0, 0.0, 0, 0.0)
        }
    }
}

/// 快照输出与新 v3 状态哈希。
#[derive(Resource, Default, Debug)]
pub struct EcsSnapshotBuffer {
    pub units: Vec<EcsUnitSnapshot>,
    pub state_hash: u64,
}

/// 新 v3 世界状态哈希：FNV-1a 64，覆盖单位快照（按 UnitId 升序）、活跃弹丸与地面火场。
pub fn hash_world_state(
    units: &[EcsUnitSnapshot],
    projectiles: &[SimProjectile],
    fire_patches: &[SimFirePatch],
) -> u64 {
    const OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01B3;

    #[inline]
    fn write_u32(h: &mut u64, value: u32) {
        *h ^= u64::from(value);
        *h = h.wrapping_mul(PRIME);
    }

    let mut h = OFFSET;
    write_u32(&mut h, ECS_STATE_HASH_VERSION);
    write_u32(&mut h, units.len() as u32);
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
        write_u32(&mut h, s.morale.to_bits());
        write_u32(&mut h, s.burn_ratio.to_bits());
        write_u32(&mut h, s.attack_cooldown.to_bits());
        write_u32(
            &mut h,
            match s.attack_phase {
                AttackPhase::Idle => 0,
                AttackPhase::Windup => 1,
                AttackPhase::Recovery => 2,
            },
        );
        write_u32(&mut h, s.windup_progress.to_bits());
        write_u32(&mut h, s.spin_progress.to_bits());
        write_u32(&mut h, u32::from(s.weapon_mode.tag()));
        write_u32(&mut h, s.weapon_swap_progress.to_bits());
    }
    write_u32(&mut h, projectiles.len() as u32);
    for p in projectiles {
        write_u32(&mut h, u32::from(p.kind.tag()));
        write_u32(&mut h, u32::from(p.attacker.tag()));
        write_u32(&mut h, u32::from(p.team.0));
        write_u32(&mut h, p.owner.0);
        write_u32(&mut h, p.pos.x.to_bits());
        write_u32(&mut h, p.pos.y.to_bits());
        write_u32(&mut h, p.pos.z.to_bits());
        write_u32(&mut h, p.velocity.x.to_bits());
        write_u32(&mut h, p.velocity.y.to_bits());
        write_u32(&mut h, p.velocity.z.to_bits());
        write_u32(&mut h, p.launch_pitch.to_bits());
    }
    write_u32(&mut h, fire_patches.len() as u32);
    for f in fire_patches {
        write_u32(&mut h, f.pos.x.to_bits());
        write_u32(&mut h, f.pos.y.to_bits());
        write_u32(&mut h, f.pos.z.to_bits());
        write_u32(&mut h, f.radius.to_bits());
        write_u32(&mut h, f.remaining_ticks);
        write_u32(&mut h, u32::from(f.owner_team.0));
        write_u32(&mut h, u32::from(f.attacker.tag()));
        write_u32(&mut h, f.seed);
    }
    h
}

/// 仅单位快照的兼容哈希入口。
pub fn hash_snapshots(units: &[EcsUnitSnapshot]) -> u64 {
    hash_world_state(units, &[], &[])
}

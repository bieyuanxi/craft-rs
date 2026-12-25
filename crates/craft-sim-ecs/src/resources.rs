//! ECS v3 模拟资源、`SimId` 索引与快照/哈希占位实现。

use crate::combat::SimProjectile;
use bevy_ecs::entity::Entity;
use bevy_ecs::prelude::*;
use bevy_tasks::{TaskPool, TaskPoolBuilder};
use craft_core::{IVec3, TeamId, UnitId, Vec2, Vec3};
use craft_nav::{FlowField, NavGrid};
use craft_sim_api::UnitState;
use craft_sim_kernel::{AttackPhase, UnitKind, WeaponMode};
use craft_voxel::{BlockRegistry, VoxelWorld};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::orders::{Formation, OrderMode, Stance};

/// v3 状态哈希 schema 版本；旧 v1 hash 不作为兼容目标。
pub const ECS_STATE_HASH_VERSION: u32 = 6;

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

/// 导航/共享流场资源。
///
/// Phase 2.8：场景目标流场在加载时预计算（`Some`），AI/手动接管的新目标格通过
/// `reserve_flow_slot` 预留槽位并由 `prepare_flow_fields` 按每 tick 固定预算（1 张）
/// 在私有确定顺序下填充；未就绪槽位读取为空并回退直线+NavGrid 滑动转向。
#[derive(Resource)]
pub struct SimNav {
    pub grid: NavGrid,
    pub flows: Vec<Option<FlowField>>,
    pub flow_cells: BTreeMap<(i32, i32), u16>,
    pub flow_requests: Vec<(u16, (i32, i32))>,
    pub flow_computed_total: u64,
    pub flow_reserved_total: u64,
    pub max_height: usize,
}

impl SimNav {
    /// 动态流场槽位上限（预计算槽位也计数；地形失效后旧槽位保留为 None 墓碑，
    /// 不复用槽位号，避免旧单位引用到新目标流场）；满后新目标直接回退直线转向。
    pub const MAX_FLOW_SLOTS: usize = 128;
    /// 每 tick 最多同步计算 1 张新流场（与主线预算一致，避免 AI 改单尖峰）。
    pub const FLOW_COMPUTE_BUDGET_PER_TICK: usize = 1;

    #[inline]
    pub fn flow_for_slot(&self, slot: u16) -> Option<&FlowField> {
        self.flows.get(slot as usize).and_then(Option::as_ref)
    }

    #[inline]
    pub fn clamped_cell(&self, point: Vec2) -> Option<(i32, i32)> {
        if !point.is_finite() {
            return None;
        }
        let cs = self.grid.cell_size();
        if !cs.is_finite() || cs <= 0.0 {
            return None;
        }
        let w = self.grid.width();
        let d = self.grid.depth();
        if w == 0 || d == 0 {
            return None;
        }
        let origin = self.grid.origin();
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

    /// 确定性环形扫描最近可行走单元（避免动态目标落入坑/障碍格）。
    pub fn resolve_walkable_cell(&self, point: Vec2, max_ring: i32) -> Option<(i32, i32)> {
        let (cx, cz) = self.clamped_cell(point)?;
        if self.grid.is_walkable(cx, cz) {
            return Some((cx, cz));
        }
        let w = self.grid.width() as i32;
        let d = self.grid.depth() as i32;
        for r in 1..=max_ring.max(0) {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs() != r && dz.abs() != r {
                        continue;
                    }
                    let (x, z) = (cx + dx, cz + dz);
                    if x >= 0 && z >= 0 && x < w && z < d && self.grid.is_walkable(x, z) {
                        return Some((x, z));
                    }
                }
            }
        }
        None
    }

    fn nearest_walkable_cell(&self, cell: (i32, i32), max_ring: i32) -> Option<(i32, i32)> {
        if self.grid.is_walkable(cell.0, cell.1) {
            return Some(cell);
        }
        let w = self.grid.width() as i32;
        let d = self.grid.depth() as i32;
        if w <= 0 || d <= 0 {
            return None;
        }
        let cx = cell.0.clamp(0, w - 1);
        let cz = cell.1.clamp(0, d - 1);
        for r in 1..=max_ring.max(0) {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs() != r && dz.abs() != r {
                        continue;
                    }
                    let (x, z) = (cx + dx, cz + dz);
                    if x >= 0 && z >= 0 && x < w && z < d && self.grid.is_walkable(x, z) {
                        return Some((x, z));
                    }
                }
            }
        }
        None
    }

    fn reserve_flow_cell(&mut self, cell: (i32, i32)) -> u16 {
        if let Some(&slot) = self.flow_cells.get(&cell) {
            return slot;
        }
        if self.flows.len() >= Self::MAX_FLOW_SLOTS || self.flows.len() >= u16::MAX as usize {
            return u16::MAX;
        }
        let slot = self.flows.len() as u16;
        self.flows.push(None);
        self.flow_cells.insert(cell, slot);
        self.flow_requests.push((slot, cell));
        self.flow_reserved_total = self.flow_reserved_total.saturating_add(1);
        slot
    }

    /// 为目标点预留/复用精确流场槽位；返回 `u16::MAX` 表示缓存已满或无可行走格。
    /// 新预留在下一次（或后续）Movement 前置阶段按固定预算计算。
    pub fn reserve_flow_slot(&mut self, point: Vec2) -> u16 {
        let Some(cell) = self.resolve_walkable_cell(point, 8) else {
            return u16::MAX;
        };
        self.reserve_flow_cell(cell)
    }

    /// AI 动态目标使用较粗的流场目标量化（默认 16m 块中心），避免目标小幅移动时
    /// 频繁重算整张流场；接近实际目标（<12m）时 Movement 回退直线转向。
    pub fn reserve_flow_slot_quantized(&mut self, point: Vec2, block_cells: i32) -> u16 {
        let Some((cx, cz)) = self.clamped_cell(point) else {
            return u16::MAX;
        };
        let block = block_cells.max(1);
        let w = self.grid.width() as i32;
        let d = self.grid.depth() as i32;
        let snap = |c: i32, size: i32| -> i32 {
            let snapped = (c / block) * block + block / 2;
            snapped.clamp(0, size - 1)
        };
        let snapped = (snap(cx, w), snap(cz, d));
        let cell = self
            .nearest_walkable_cell(snapped, 16)
            .or_else(|| self.nearest_walkable_cell((cx, cz), 8));
        match cell {
            Some(cell) => self.reserve_flow_cell(cell),
            None => u16::MAX,
        }
    }

    /// 计算队列头部的流场；返回是否实际执行了一次计算。
    pub fn process_one_flow_request(&mut self) -> bool {
        if self.flow_requests.is_empty() {
            return false;
        }
        let (slot, cell) = self.flow_requests.remove(0);
        let field = FlowField::compute(&self.grid, cell);
        if let Some(target) = self.flows.get_mut(slot as usize) {
            *target = Some(field);
            self.flow_computed_total = self.flow_computed_total.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// 地形拓扑变化后失效所有共享流场。
    /// 旧槽位保留为 None 墓碑，单位无需全表扫描重置 flow_slot；新流场追加到新槽位。
    pub fn invalidate_flows(&mut self) {
        self.flows.fill(None);
        self.flow_cells.clear();
        self.flow_requests.clear();
    }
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
    pub flow_ms: f64,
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
    /// 小队当前姿态（HoldFire/Defensive/Aggressive）。
    pub stance: Stance,
    /// 小队当前行为指令模式。
    pub order_mode: OrderMode,
    /// 当前阵型（SetFormation 更新槽位偏移）。
    pub formation: Formation,
    /// AttackTarget 指令的显式目标；死亡/失效后清空并回到自动索敌。
    pub attack_target: Option<UnitId>,
    /// 小队成员兵种半径（SetFormation 重新计算槽位间距）。
    pub radius: f32,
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
    /// 是否存在仍带 `Burning` 的单位（快照跳过稀疏查询的快速标记）。
    pub burning_active: bool,
}

/// Snapshots 并行分片输出缓冲（跨 tick 复用容量，避免每 tick 分配）。
#[derive(Resource, Default)]
pub struct SnapshotScratch {
    pub shards: Vec<Vec<EcsUnitSnapshot>>,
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

/// 地形状态摘要：初始导航高度 + 爆炸移除方块事件链，供状态哈希 v6 覆盖地形变化。
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct SimTerrainDigest {
    pub hash: u64,
    pub version: u64,
    pub removed_blocks: u64,
}

impl SimTerrainDigest {
    pub fn from_nav_heights(heights: &[Option<f32>], solid_count: usize) -> Self {
        let mut h = StateHasher::new();
        h.write_u64(solid_count as u64);
        h.write_u64(heights.len() as u64);
        for height in heights {
            match height {
                Some(value) => {
                    h.write_u8(1);
                    h.write_f32(*value);
                }
                None => h.write_u8(0),
            }
        }
        Self {
            hash: h.finish(),
            version: 0,
            removed_blocks: 0,
        }
    }

    /// 记录一个 tick 内按 (x,y,z) 排序后的被移除方块，增量推进地形摘要。
    pub fn record_removed(&mut self, blocks: &[IVec3]) {
        if blocks.is_empty() {
            return;
        }
        let mut h = StateHasher::from_hash(self.hash);
        h.write_u64(self.version);
        h.write_u64(self.removed_blocks);
        h.write_u64(blocks.len() as u64);
        for block in blocks {
            h.write_i32(block.x);
            h.write_i32(block.y);
            h.write_i32(block.z);
        }
        self.hash = h.finish();
        self.version = self.version.saturating_add(1);
        self.removed_blocks = self.removed_blocks.saturating_add(blocks.len() as u64);
    }
}

/// FNV-1a 64 状态哈希器：逐 u32 写入，保持热路径低开销与同平台确定性。
#[derive(Clone, Copy, Debug)]
pub struct StateHasher {
    state: u64,
}

impl Default for StateHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl StateHasher {
    const OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01B3;

    pub fn new() -> Self {
        Self {
            state: Self::OFFSET,
        }
    }

    pub fn from_hash(state: u64) -> Self {
        Self { state }
    }

    #[inline]
    pub fn write_u32(&mut self, value: u32) {
        self.state ^= u64::from(value);
        self.state = self.state.wrapping_mul(Self::PRIME);
    }

    #[inline]
    pub fn write_u8(&mut self, value: u8) {
        self.write_u32(u32::from(value));
    }

    #[inline]
    pub fn write_u16(&mut self, value: u16) {
        self.write_u32(u32::from(value));
    }

    #[inline]
    pub fn write_bool(&mut self, value: bool) {
        self.write_u8(u8::from(value));
    }

    #[inline]
    pub fn write_u64(&mut self, value: u64) {
        self.write_u32(value as u32);
        self.write_u32((value >> 32) as u32);
    }

    #[inline]
    pub fn write_i32(&mut self, value: i32) {
        self.write_u32(value as u32);
    }

    #[inline]
    pub fn write_f32(&mut self, value: f32) {
        let bits = if value == 0.0 {
            0
        } else if value.is_nan() {
            f32::NAN.to_bits()
        } else {
            value.to_bits()
        };
        self.write_u32(bits);
    }

    #[inline]
    pub fn write_vec2(&mut self, value: Vec2) {
        self.write_f32(value.x);
        self.write_f32(value.y);
    }

    #[inline]
    pub fn write_vec3(&mut self, value: Vec3) {
        self.write_f32(value.x);
        self.write_f32(value.y);
        self.write_f32(value.z);
    }

    #[inline]
    pub fn write_option_u32(&mut self, value: Option<u32>) {
        match value {
            Some(v) => {
                self.write_u8(1);
                self.write_u32(v);
            }
            None => {
                self.write_u8(0);
                self.write_u32(0);
            }
        }
    }

    #[inline]
    pub fn write_option_vec2(&mut self, value: Option<Vec2>) {
        match value {
            Some(v) => {
                self.write_u8(1);
                self.write_vec2(v);
            }
            None => {
                self.write_u8(0);
                self.write_vec2(Vec2::ZERO);
            }
        }
    }

    #[inline]
    pub fn finish(self) -> u64 {
        self.state
    }
}

/// 基础世界状态哈希（单位快照 + 弹丸 + 火场），schema v6。
pub(crate) fn write_world_base(
    h: &mut StateHasher,
    units: &[EcsUnitSnapshot],
    projectiles: &[SimProjectile],
    fire_patches: &[SimFirePatch],
) {
    h.write_u32(ECS_STATE_HASH_VERSION);
    h.write_u32(units.len() as u32);
    for s in units {
        h.write_u32(s.id.0);
        h.write_u8(s.team.0);
        h.write_u8(s.kind.tag());
        h.write_vec3(s.pos);
        h.write_f32(s.yaw);
        h.write_f32(s.hp);
        h.write_u8(s.state.tag());
        h.write_u8(s.lod_stride);
        h.write_u8(s.lod_phase);
        h.write_f32(s.morale);
        h.write_f32(s.burn_ratio);
        h.write_f32(s.attack_cooldown);
        h.write_u8(match s.attack_phase {
            AttackPhase::Idle => 0,
            AttackPhase::Windup => 1,
            AttackPhase::Recovery => 2,
        });
        h.write_f32(s.windup_progress);
        h.write_f32(s.spin_progress);
        h.write_u8(s.weapon_mode.tag());
        h.write_f32(s.weapon_swap_progress);
    }
    h.write_u32(projectiles.len() as u32);
    for p in projectiles {
        h.write_u8(p.kind.tag());
        h.write_u8(p.attacker.tag());
        h.write_u8(p.team.0);
        h.write_u32(p.owner.0);
        h.write_vec3(p.pos);
        h.write_vec3(p.velocity);
        h.write_f32(p.launch_pitch);
        h.write_f32(p.gravity_multiplier);
        h.write_f32(p.damage);
        h.write_f32(p.splash_radius);
        h.write_f32(p.age);
        h.write_bool(p.alive);
    }
    h.write_u32(fire_patches.len() as u32);
    for f in fire_patches {
        h.write_vec3(f.pos);
        h.write_f32(f.radius);
        h.write_u32(f.remaining_ticks);
        h.write_u32(f.refresh_countdown);
        h.write_u8(f.owner_team.0);
        h.write_u8(f.attacker.tag());
        h.write_u32(f.seed);
    }
}

pub fn hash_world_state(
    units: &[EcsUnitSnapshot],
    projectiles: &[SimProjectile],
    fire_patches: &[SimFirePatch],
) -> u64 {
    let mut h = StateHasher::new();
    write_world_base(&mut h, units, projectiles, fire_patches);
    h.finish()
}

/// 仅单位快照的兼容哈希入口。
pub fn hash_snapshots(units: &[EcsUnitSnapshot]) -> u64 {
    hash_world_state(units, &[], &[])
}

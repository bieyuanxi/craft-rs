//! 移动阶段确定性并行计算。
//!
//! 设计要点：
//! - 串行语义中，单位只读取**敌方**单位本 tick 的位置；同阵营单位之间不存在位置依赖。
//!   因此按 `UnitId` 顺序把连续同阵营单位划分为逻辑块，逐块处理：
//!   块内单位并行计算（读取的敌方位置已由更早块更新或仍为块前值，与串行一致），
//!   块间保持串行可见性。
//! - 移动阶段对共享状态的可变副作用仅有：
//!   1. 流场缓存命中/缺失与 `flow_budget` 消耗；
//!   2. 极少数卡死单位的 `replan_flow_target` 移除缓存条目。
//!
//!   并行计算阶段使用只读流场快照：命中直接返回。若存在缺失且仍可消耗流场预算，
//!   按串行顺序找到**最早请求缺失流场的单位**，主线程按原语义为该目标单元计算并插入流场
//!   （消耗预算），随后重跑本块并行计算；预算耗尽后的缺失与串行一致返回 `None`（不重算）。
//!   因此最终结果与串行逐位一致。若块内有任何单位请求重规划流场，撤销本轮预插入
//!   （若已发生）并整块回退串行路径。
//! - 每分片复用 `MoveState`/scratch/结果缓冲；物理 worker 数只决定执行线程，不影响分片与结果。

use std::collections::HashMap;

use super::super::*;
use super::flow::flow_step_from_field;
use super::steer::MomentumStep;
use crate::capability::{HorseArcherState, RoseKnightState};
use crate::tuning::*;

mod acquire;
mod steer;
mod unit;
use unit::compute_shard;

/// 移动阶段并行计算的只读世界视图（不含任何可变共享状态）。
pub(super) struct MoveView<'a> {
    pub(super) units: &'a [Unit],
    pub(super) hot_pos: &'a [Vec3],
    pub(super) squads: &'a [Squad],
    pub(super) nav_grid: &'a NavGrid,
    pub(super) reach: &'a NavReach,
    pub(super) acquire_grid: &'a AcquireGrid,
    pub(super) flow_cache: &'a FlowCacheMap,
    pub(super) rose_states: &'a HashMap<u32, RoseKnightState>,
    pub(super) horse_archer_states: &'a HashMap<u32, HorseArcherState>,
    pub(super) avoid_targets: &'a HashMap<u32, Vec<(UnitId, u64)>>,
    pub(super) terrain: &'a dyn TerrainQuery,
    pub(super) orders: &'a [Option<Order>],
    pub(super) slot_offsets: &'a [Vec2],
}

/// 并行计算阶段的流场访问器：只读缓存快照。
///
/// - `budget_available = false`（本步流场预算已耗尽）时缺失直接返回 `None`，与串行一致；
/// - `budget_available = true` 时记录本分片最早缺失的目标单元，由主线程按串行顺序补算后重跑本块。
pub(super) struct OptFlow<'a> {
    cache: &'a FlowCacheMap,
    budget_available: bool,
    /// 分片内连续单位（通常同小队同目标）复用的最近一次流场查询。
    last_field: Option<((i32, i32), &'a FlowField)>,
    /// 最近一次 (流场目标格, 采样格) -> 方向查询结果复用（同小队阵型锚点常落同格）。
    last_step: FlowStepCache,
    pub(super) first_miss: Option<(i32, i32)>,
    pub(super) replanned: bool,
}

impl<'a> OptFlow<'a> {
    #[inline]
    pub(super) fn new(cache: &'a FlowCacheMap, budget_available: bool) -> Self {
        Self {
            cache,
            budget_available,
            last_field: None,
            last_step: None,
            first_miss: None,
            replanned: false,
        }
    }

    #[inline]
    pub(super) fn begin_unit(&mut self) {
        self.first_miss = None;
        self.replanned = false;
    }

    #[inline]
    pub(super) fn step_at(
        &mut self,
        cell: (i32, i32),
        cur_cell: (i32, i32),
    ) -> Option<(bool, Vec2)> {
        let key = (cell, cur_cell);
        if let Some((cached_key, result)) = self.last_step
            && cached_key == key
        {
            if result.is_none() && self.budget_available && self.first_miss.is_none() {
                self.first_miss = Some(cell);
            }
            return result;
        }
        let field = if let Some((last_cell, field)) = self.last_field
            && last_cell == cell
        {
            Some(field)
        } else {
            let cache = self.cache;
            match cache.get(&cell) {
                Some(field) => {
                    self.last_field = Some((cell, field));
                    Some(field)
                }
                None => None,
            }
        };
        let result = match field {
            Some(field) => Some(flow_step_from_field(field, cur_cell)),
            None => {
                if self.budget_available && self.first_miss.is_none() {
                    self.first_miss = Some(cell);
                }
                None
            }
        };
        self.last_step = Some((key, result));
        result
    }

    #[inline]
    pub(super) fn replan(&mut self) {
        self.replanned = true;
    }
}

/// 流场目标解析缓存：(目标点 x/y bits, 解析结果)。
pub(super) type FlowTargetCache = Option<((u64, u64), Option<(i32, i32)>)>;
/// 目标单元 NavReach 标签缓存：(目标单元, 连通标签)。
pub(super) type TargetLabelCache = Option<((i32, i32), u32)>;
/// 流场 `(目标格, 采样格)` 步进方向结果缓存。
type FlowStepKey = ((i32, i32), (i32, i32));
type FlowStepResult = Option<(bool, Vec2)>;
type FlowStepCache = Option<(FlowStepKey, FlowStepResult)>;

/// 单个单位并行计算期间的可变状态（与权威 `Unit` 解耦，便于按分片复用）。
pub(super) struct MoveState {
    pub(super) idx: usize,
    pub(super) pos: Vec3,
    pub(super) yaw: f32,
    pub(super) target: Option<UnitId>,
    pub(super) state: UnitState,
    pub(super) stuck_ticks: u32,
    pub(super) charge: f32,
    pub(super) charge_arrived: bool,
    pub(super) momentum: Vec2,
    pub(super) stagger: f32,
    pub(super) impact_cooldown: f32,
    pub(super) has_avoid_targets: bool,
    /// 复用缓冲：该单位的避让目标列表（仅存在避让记录时从稀疏表拷贝）。
    pub(super) avoid: Vec<(UnitId, u64)>,
    pub(super) avoid_dirty: bool,
    /// 弓骑兵能力状态本地副本（仅弓骑兵加载；其余兵种为 None）。
    pub(super) horse: Option<HorseArcherState>,
    pub(super) horse_dirty: bool,
    pub(super) first_miss_cell: Option<(i32, i32)>,
    pub(super) replan_requested: bool,
    /// 分片内复用：最近一次流场目标点 bits -> 解析出的目标单元。
    pub(super) flow_target_cache: FlowTargetCache,
    /// 分片内复用：最近一次目标流场单元的 NavReach 标签。
    pub(super) target_label_cache: TargetLabelCache,
    /// 当前单位位置的导航格与高度缓存（load 时清空，移动后更新）。
    pub(super) nav_cell: Option<(i32, i32)>,
    pub(super) nav_height: Option<f32>,
}

impl Default for MoveState {
    fn default() -> Self {
        Self {
            idx: 0,
            pos: Vec3::ZERO,
            yaw: 0.0,
            target: None,
            state: UnitState::Idle,
            stuck_ticks: 0,
            charge: 0.0,
            charge_arrived: false,
            momentum: Vec2::ZERO,
            stagger: 0.0,
            impact_cooldown: 0.0,
            has_avoid_targets: false,
            avoid: Vec::new(),
            avoid_dirty: false,
            horse: None,
            horse_dirty: false,
            first_miss_cell: None,
            replan_requested: false,
            flow_target_cache: None,
            target_label_cache: None,
            nav_cell: None,
            nav_height: None,
        }
    }
}

impl MoveState {
    #[inline]
    pub(super) fn load(&mut self, view: &MoveView<'_>, idx: usize) {
        let u = &view.units[idx];
        self.idx = idx;
        self.pos = view.hot_pos[idx];
        self.yaw = u.yaw;
        self.target = u.target;
        self.state = u.state;
        self.stuck_ticks = u.stuck_ticks;
        self.charge = u.charge;
        self.charge_arrived = u.charge_arrived;
        self.momentum = u.momentum;
        self.stagger = u.stagger;
        self.impact_cooldown = u.impact_cooldown;
        self.has_avoid_targets = u.has_avoid_targets;
        self.avoid.clear();
        if u.has_avoid_targets
            && let Some(entries) = view.avoid_targets.get(&(idx as u32))
        {
            self.avoid.extend_from_slice(entries);
        }
        self.avoid_dirty = false;
        self.horse = if u.kind == UnitKind::HorseArcher {
            view.horse_archer_states.get(&(idx as u32)).cloned()
        } else {
            None
        };
        self.horse_dirty = false;
        self.first_miss_cell = None;
        self.replan_requested = false;
        self.nav_cell = None;
        self.nav_height = None;
    }

    /// 每次逻辑分片计算前清空仅依赖当前阶段只读视图的缓存。
    #[inline]
    pub(super) fn clear_steer_caches(&mut self) {
        self.flow_target_cache = None;
        self.target_label_cache = None;
    }
}

/// 单个已处理单位的移动结果（按 `UnitId` 升序写回）。
#[derive(Clone, Copy)]
pub(crate) struct MoveOut {
    pub(super) idx: u32,
    pub(super) pos: Vec3,
    pub(super) yaw: f32,
    pub(super) target: Option<UnitId>,
    pub(super) state: UnitState,
    pub(super) stuck_ticks: u32,
    pub(super) charge: f32,
    pub(super) charge_arrived: bool,
    pub(super) momentum: Vec2,
    pub(super) stagger: f32,
    pub(super) impact_cooldown: f32,
    pub(super) has_avoid_targets: bool,
}

/// 避让目标列表稀疏更新（仅 `avoid_dirty` 单位产生）。
pub(super) struct AvoidUpdate {
    pub(super) len: u8,
    pub(super) entries: [(UnitId, u64); MAX_AVOID_TARGETS],
}

/// 每单位稀疏侧表更新（普通单位不产生）。
pub(super) struct MoveSide {
    idx: u32,
    pub(super) horse: Option<HorseArcherState>,
    pub(super) avoid: Option<AvoidUpdate>,
}

/// 单个逻辑分片的复用输出缓冲（绑定分片编号，不绑定物理线程）。
#[derive(Default)]
pub(crate) struct MoveShardOut {
    pub(super) state: MoveState,
    pub(super) scratch: Vec<u32>,
    pub(super) units: Vec<MoveOut>,
    pub(super) sides: Vec<MoveSide>,
    /// 本分片是否出现流场重规划请求（需整块回退串行）。
    pub(super) any_replan: bool,
    /// 本分片最早请求缺失流场的单位与目标单元（分片内按 UnitId 升序遍历）。
    pub(super) first_miss: Option<(u32, (i32, i32))>,
}

impl SimWorld {
    pub(crate) fn update_ai_and_movement_parallel(
        &mut self,
        range: std::ops::Range<usize>,
        terrain: &dyn TerrainQuery,
        dt: f32,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        let len = range.end - range.start;
        let shards = MOVEMENT_DETERMINISTIC_SHARDS.min(len.max(1));
        if self.move_shards.len() < shards {
            self.move_shards.resize_with(shards, MoveShardOut::default);
        }
        let momentum_steps = [
            MomentumStep::for_dt(dt),
            MomentumStep::for_dt(dt * 2.0),
            MomentumStep::for_dt(dt * 4.0),
        ];
        self.move_inserted_cells.clear();

        loop {
            let budget_available = self.flow_budget > 0;
            {
                let Self {
                    units,
                    hot_units,
                    squads,
                    nav_grid,
                    reach,
                    acquire_grid,
                    flow_cache,
                    rose_states,
                    horse_archer_states,
                    avoid_targets,
                    unit_orders,
                    unit_slot_offsets,
                    move_shards,
                    stage_pool,
                    ..
                } = self;
                let view = MoveView {
                    units,
                    hot_pos: &hot_units.pos,
                    squads,
                    nav_grid,
                    reach,
                    acquire_grid,
                    flow_cache,
                    rose_states,
                    horse_archer_states,
                    avoid_targets,
                    terrain,
                    orders: unit_orders,
                    slot_offsets: unit_slot_offsets,
                };
                let outputs = &mut move_shards[..shards];
                stage_pool.run_shards(outputs, |shard, out| {
                    compute_shard(
                        &view,
                        range.start,
                        range.end,
                        shards,
                        shard,
                        out,
                        budget_available,
                        momentum_steps,
                        dt,
                        tick_index,
                    );
                });
            }

            let any_replan = self.move_shards[..shards].iter().any(|s| s.any_replan);
            if any_replan {
                self.undo_move_inserted_flow();
                self.update_ai_and_movement_serial(range, terrain, dt, tick_index, scratch);
                return;
            }
            let first_miss = self.move_shards[..shards].iter().find_map(|s| s.first_miss);
            let Some((_, cell)) = first_miss else {
                // 本块所有单位使用的流场缓存/预算状态与串行一致：按 id 升序写回结果。
                let Self {
                    move_shards,
                    units,
                    avoid_targets,
                    horse_archer_states,
                    hot_units,
                    ..
                } = self;
                apply_outputs(
                    move_shards,
                    shards,
                    units,
                    hot_units,
                    avoid_targets,
                    horse_archer_states,
                );
                return;
            };
            if self.flow_budget == 0 || self.flow_cache.len() >= MAX_FLOW_CACHE {
                // 预算异常或流场缓存将触发整表清空（会使本块已算结果失效）：回退串行最稳。
                self.undo_move_inserted_flow();
                self.update_ai_and_movement_serial(range, terrain, dt, tick_index, scratch);
                return;
            }
            // 串行语义中最早请求该缺失单元的单位会消耗 1 点预算并计算整图流场；
            // 提前提交同一确定性变更后重跑本块，使后续单位直接命中缓存。
            self.flow_budget -= 1;
            let field = match self.flow_prefetch.take_staged(cell) {
                Some(field) => field,
                None => {
                    self.flow_prefetch.note_sync_fallback();
                    FlowField::compute(&self.nav_grid, cell)
                }
            };
            self.flow_cache.insert(cell, field);
            self.move_inserted_cells.push(cell);
        }
    }

    /// 撤销本块并行阶段预提交的流场计算（回退串行前恢复缓存/预算初始状态）。
    fn undo_move_inserted_flow(&mut self) {
        for cell in self.move_inserted_cells.drain(..) {
            self.flow_cache.remove(&cell);
            self.flow_budget = self.flow_budget.saturating_add(1);
        }
    }
}

/// 应用本块并行计算结果与稀疏侧表更新（按分片/分片内 UnitId 升序，确定性）。
fn apply_outputs(
    move_shards: &[MoveShardOut],
    shards: usize,
    units: &mut [Unit],
    hot_units: &mut crate::unit::UnitHotColumns,
    avoid_targets: &mut HashMap<u32, Vec<(UnitId, u64)>>,
    horse_archer_states: &mut HashMap<u32, HorseArcherState>,
) {
    for shard in &move_shards[..shards] {
        for out in &shard.units {
            let u = &mut units[out.idx as usize];
            hot_units.set_pos(out.idx as usize, out.pos);
            u.yaw = out.yaw;
            u.target = out.target;
            u.state = out.state;
            u.stuck_ticks = out.stuck_ticks;
            u.charge = out.charge;
            u.charge_arrived = out.charge_arrived;
            u.momentum = out.momentum;
            u.stagger = out.stagger;
            u.impact_cooldown = out.impact_cooldown;
            u.has_avoid_targets = out.has_avoid_targets;
        }
        for side in &shard.sides {
            if let Some(avoid) = &side.avoid {
                let len = (avoid.len as usize).min(MAX_AVOID_TARGETS);
                if len == 0 {
                    avoid_targets.remove(&side.idx);
                } else {
                    let entry = avoid_targets.entry(side.idx).or_default();
                    entry.clear();
                    entry.extend_from_slice(&avoid.entries[..len]);
                }
            }
            if let Some(horse) = &side.horse {
                horse_archer_states.insert(side.idx, horse.clone());
            }
        }
    }
}

impl MoveState {
    #[inline]
    pub(super) fn to_out(&self) -> MoveOut {
        MoveOut {
            idx: self.idx as u32,
            pos: self.pos,
            yaw: self.yaw,
            target: self.target,
            state: self.state,
            stuck_ticks: self.stuck_ticks,
            charge: self.charge,
            charge_arrived: self.charge_arrived,
            momentum: self.momentum,
            stagger: self.stagger,
            impact_cooldown: self.impact_cooldown,
            has_avoid_targets: self.has_avoid_targets,
        }
    }
}

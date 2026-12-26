//! Phase 2.0 索敌阶段：阵营粗粒度网格 + 小队共享目标（错峰刷新）+ 大场景私有分片并行重建。
//!
//! 保留主线索敌网格的核心口径：
//! - 约 32m 粗格、按阵营分桶、超大地图自动放大格宽并限制总格数；
//! - 从中心格按环向外查找最近敌人，平距取更小 `UnitId`，结果与遍历/worker 顺序无关；
//! - 小队共享目标按固定 stride 错峰刷新，避免 500k 单位每 tick 全量查询；
//! - 大场景使用私有 `bevy_tasks::TaskPool` + 4 固定逻辑分片重建桶，按分片顺序合并保持
//!   每格内 `UnitId` 升序与串行路径逐位一致；不使用全局 `ComputeTaskPool`；
//! - 单位热 Table 不因索敌发生 archetype 变化（目标只写 `SimOrderState.target` 字段）。

use std::time::Instant;

use bevy_ecs::prelude::*;
use bevy_tasks::TaskPool;
use craft_core::{TeamId, UnitId, Vec2};
use craft_sim_api::UnitState;
use craft_sim_kernel::UnitKind;

use crate::components::{
    ManualAttackTarget, SimHealth, SimIdentity, SimOrderState, SimPose, SkirmisherState,
};
use crate::orders::{OrderMode, Stance};
use crate::resources::{
    INVALID_DENSE, SimClock, SimDenseIndex, SimNav, SimPool, SimSquads, StageTimings,
};

const COARSE_CELL_SIZE: f32 = 32.0;
const MAX_COARSE_CELLS: usize = 16 * 1024;
const SQUAD_ACQUIRE_STRIDE: u64 = 13;
const ACQUIRE_PARALLEL_SHARDS: usize = 8;
const ACQUIRE_PARALLEL_MIN_UNITS: usize = 32_768;

pub(crate) const MIN_ROUT_SQUAD_SIZE: u32 = 8;
pub(crate) const MORALE_ROUT_THRESHOLD: f32 = 0.30;
pub(crate) const MORALE_RALLY_VALUE: f32 = 0.55;
pub(crate) const ROUT_CALM_TICKS: u64 = 96;
pub(crate) const ROUT_SPEED_MULT: f32 = 1.15;
pub(crate) const ROUT_FLEE_DISTANCE: f32 = 80.0;
pub(crate) const ROUT_RETARGET_TICKS: u64 = 64;
const CLEANUP_ENGAGE_RADIUS: f32 = 64.0;
const ATTACK_MOVE_ARRIVE_RADIUS: f32 = 3.0;

struct TeamCells {
    team: TeamId,
    cells: Vec<Vec<(u32, Vec2)>>,
}

/// ECS v3 索敌网格与决策临时状态。
#[derive(Resource)]
pub struct EcsAcquireGrid {
    origin: Vec2,
    cell_size: f32,
    cols: usize,
    rows: usize,
    teams: Vec<TeamCells>,
    total: usize,
    /// 每 tick 由热列提取的稠密存活/阵营/位置/兵种镜像。
    pub(crate) dense_alive: Vec<u8>,
    pub(crate) dense_team: Vec<u8>,
    pub(crate) dense_pos: Vec<Vec2>,
    /// 并行重建分片桶：每分片展平为 `team_idx * cell_count + cell_idx`。
    shard_buckets: Vec<Vec<Vec<(u32, Vec2)>>>,
    /// 小队阵营集合已初始化（场景部署后固定，避免每 tick 扫描全部小队）。
    teams_initialized: bool,
}

impl Default for EcsAcquireGrid {
    fn default() -> Self {
        Self {
            origin: Vec2::ZERO,
            cell_size: COARSE_CELL_SIZE,
            cols: 1,
            rows: 1,
            teams: Vec::new(),
            total: 0,
            dense_alive: Vec::new(),
            dense_team: Vec::new(),
            dense_pos: Vec::new(),
            shard_buckets: Vec::new(),
            teams_initialized: false,
        }
    }
}

impl EcsAcquireGrid {
    fn configure(&mut self, origin: Vec2, nav_cell: f32, width_m: f32, depth_m: f32) {
        let origin = if origin.is_finite() {
            origin
        } else {
            Vec2::ZERO
        };
        let nav_cell = if nav_cell.is_finite() && nav_cell > 0.0 {
            nav_cell
        } else {
            1.0
        };
        let width_m = if width_m.is_finite() && width_m > 0.0 {
            width_m
        } else {
            nav_cell
        };
        let depth_m = if depth_m.is_finite() && depth_m > 0.0 {
            depth_m
        } else {
            nav_cell
        };
        let mut cs = COARSE_CELL_SIZE;
        let mut cols;
        let mut rows;
        loop {
            cols = ((width_m / cs).ceil() as usize).max(1);
            rows = ((depth_m / cs).ceil() as usize).max(1);
            if cols.saturating_mul(rows) <= MAX_COARSE_CELLS || cs > 1e9 {
                break;
            }
            cs *= 2.0;
        }
        if (self.cell_size - cs).abs() > 1e-6
            || self.cols != cols
            || self.rows != rows
            || self.origin != origin
        {
            self.origin = origin;
            self.cell_size = cs;
            self.cols = cols;
            self.rows = rows;
            let cell_count = cols.saturating_mul(rows);
            for team in &mut self.teams {
                team.cells.clear();
                team.cells.resize_with(cell_count, Vec::new);
            }
        }
    }

    fn begin_rebuild(&mut self) {
        for team in &mut self.teams {
            for cell in &mut team.cells {
                cell.clear();
            }
        }
        self.total = 0;
        self.dense_alive.clear();
        self.dense_team.clear();
        self.dense_pos.clear();
    }

    fn ensure_team(&mut self, team: TeamId) {
        if self.teams.iter().any(|t| t.team == team) {
            return;
        }
        let cells_len = self.cols.max(1).saturating_mul(self.rows.max(1));
        self.teams.push(TeamCells {
            team,
            cells: vec![Vec::new(); cells_len],
        });
    }

    fn ensure_teams_from_squads(&mut self, squads: &SimSquads) {
        for state in &squads.states {
            self.ensure_team(state.team);
        }
    }

    fn append_tables(
        &mut self,
        identities: &[SimIdentity],
        poses: &[SimPose],
        healths: &[SimHealth],
        base_dense: u32,
    ) {
        let len = identities.len();
        let dense_end = base_dense as usize + len;
        if self.dense_alive.len() < dense_end {
            self.dense_alive.resize(dense_end, 0);
            self.dense_team.resize(dense_end, 0);
            self.dense_pos.resize(dense_end, Vec2::ZERO);
        }
        let inv = 1.0 / self.cell_size;
        let ox = self.origin.x;
        let oz = self.origin.y;
        let cols = self.cols.max(1);
        let rows = self.rows.max(1);
        let max_cx = (cols - 1) as f32;
        let max_cz = (rows - 1) as f32;
        let mut last_team: Option<(TeamId, usize)> = None;
        for i in 0..len {
            let dense = base_dense as usize + i;
            let alive = healths[i].hp > 0.0;
            let identity = identities[i];
            let pos = Vec2::new(poses[i].pos.x, poses[i].pos.z);
            self.dense_team[dense] = identity.team.0;
            self.dense_alive[dense] = u8::from(alive);
            self.dense_pos[dense] = pos;
            if !alive || !pos.is_finite() {
                continue;
            }
            let team_idx = match last_team {
                Some((t, idx)) if t == identity.team => idx,
                _ => {
                    let idx = self
                        .teams
                        .iter()
                        .position(|t| t.team == identity.team)
                        .unwrap_or(0);
                    last_team = Some((identity.team, idx));
                    idx
                }
            };
            let fx = ((pos.x - ox) * inv).floor();
            let fz = ((pos.y - oz) * inv).floor();
            let cx = if fx.is_nan() || fx <= 0.0 {
                0
            } else if fx >= max_cx {
                cols - 1
            } else {
                fx as usize
            };
            let cz = if fz.is_nan() || fz <= 0.0 {
                0
            } else if fz >= max_cz {
                rows - 1
            } else {
                fz as usize
            };
            self.teams[team_idx].cells[cz * cols + cx].push((identity.sim_id.0, pos));
            self.total += 1;
        }
    }

    /// 大场景并行重建：单热 Table 输入，按 4 固定逻辑分片写独立桶，再按分片顺序合并。
    fn rebuild_parallel(
        &mut self,
        identities: &[SimIdentity],
        poses: &[SimPose],
        healths: &[SimHealth],
        pool: &TaskPool,
    ) {
        let total = identities.len();
        if total == 0 || self.teams.is_empty() {
            return;
        }
        // 并行任务覆盖全部稠密行，无需先清空并零填充 4 个镜像数组；
        // 仅清空桶并确保数组长度匹配（避免额外数 MB/tick 的零写带宽）。
        for team in &mut self.teams {
            for cell in &mut team.cells {
                cell.clear();
            }
        }
        self.total = 0;
        if self.dense_alive.len() != total {
            self.dense_alive.resize(total, 0);
            self.dense_team.resize(total, 0);
            self.dense_pos.resize(total, Vec2::ZERO);
        }

        let team_count = self.teams.len();
        let cols = self.cols.max(1);
        let rows = self.rows.max(1);
        let cell_count = cols.saturating_mul(rows);
        let flat_len = team_count.saturating_mul(cell_count);
        let shards = ACQUIRE_PARALLEL_SHARDS.min(total).max(1);
        self.shard_buckets
            .resize_with(shards, || vec![Vec::new(); flat_len]);
        for buckets in &mut self.shard_buckets[..shards] {
            if buckets.len() != flat_len {
                buckets.clear();
                buckets.resize_with(flat_len, Vec::new);
            }
            for cell in buckets.iter_mut() {
                cell.clear();
            }
        }
        let mut team_map = [u16::MAX; 256];
        for (idx, team) in self.teams.iter().enumerate() {
            if idx <= u16::MAX as usize && (team.team.0 as usize) < team_map.len() {
                team_map[team.team.0 as usize] = idx as u16;
            }
        }
        let inv = 1.0 / self.cell_size;
        let ox = self.origin.x;
        let oz = self.origin.y;
        let max_cx = (cols - 1) as f32;
        let max_cz = (rows - 1) as f32;

        let Self {
            dense_alive,
            dense_team,
            dense_pos,
            shard_buckets,
            ..
        } = self;
        let mut works = Vec::with_capacity(shards);
        let mut da_rest = dense_alive.as_mut_slice();
        let mut dt_rest = dense_team.as_mut_slice();
        let mut dp_rest = dense_pos.as_mut_slice();
        let mut sb_rest = shard_buckets.as_mut_slice();
        let mut start = 0usize;
        for shard in 0..shards {
            let end = total * (shard + 1) / shards;
            let len = end - start;
            let (da, da_tail) = da_rest.split_at_mut(len);
            da_rest = da_tail;
            let (dt, dt_tail) = dt_rest.split_at_mut(len);
            dt_rest = dt_tail;
            let (dp, dp_tail) = dp_rest.split_at_mut(len);
            dp_rest = dp_tail;
            let (sb, sb_tail) = sb_rest.split_at_mut(1);
            sb_rest = sb_tail;
            works.push((start, len, da, dt, dp, &mut sb[0]));
            start = end;
        }
        pool.scope(|scope| {
            for (start, len, da, dt, dp, buckets) in works {
                let ids = &identities[start..start + len];
                let ps = &poses[start..start + len];
                let hs = &healths[start..start + len];
                scope.spawn(async move {
                    for i in 0..len {
                        let dense = start + i;
                        let alive = hs[i].hp > 0.0;
                        let identity = ids[i];
                        let pos = Vec2::new(ps[i].pos.x, ps[i].pos.z);
                        da[i] = u8::from(alive);
                        dt[i] = identity.team.0;
                        dp[i] = pos;
                        if !alive || !pos.is_finite() {
                            continue;
                        }
                        let raw_team = identity.team.0 as usize;
                        if raw_team >= team_map.len() {
                            continue;
                        }
                        let team_idx = team_map[raw_team];
                        if team_idx == u16::MAX {
                            continue;
                        }
                        let fx = ((pos.x - ox) * inv).floor();
                        let fz = ((pos.y - oz) * inv).floor();
                        let cx = if fx.is_nan() || fx <= 0.0 {
                            0
                        } else if fx >= max_cx {
                            cols - 1
                        } else {
                            fx as usize
                        };
                        let cz = if fz.is_nan() || fz <= 0.0 {
                            0
                        } else if fz >= max_cz {
                            rows - 1
                        } else {
                            fz as usize
                        };
                        let cell = cz * cols + cx;
                        buckets[team_idx as usize * cell_count + cell]
                            .push((identity.sim_id.0, pos));
                        let _ = dense;
                    }
                });
            }
        });

        // 按分片顺序合并，保证每格条目仍是 UnitId 升序（与串行路径等价）。
        let Self {
            teams,
            shard_buckets,
            total: grid_total,
            ..
        } = self;
        for team in teams.iter_mut() {
            for cell in &mut team.cells {
                cell.clear();
            }
        }
        let mut total_entries = 0usize;
        for buckets in &shard_buckets[..shards] {
            for (team_idx, team) in teams.iter_mut().enumerate() {
                let base = team_idx * cell_count;
                for (cell_idx, target) in team.cells.iter_mut().enumerate() {
                    let src = &buckets[base + cell_idx];
                    if !src.is_empty() {
                        target.extend_from_slice(src);
                        total_entries += src.len();
                    }
                }
            }
        }
        *grid_total = total_entries;
    }

    /// 为每个小队更新存活队长：队长阵亡后从固定成员稠密区间找下一个存活者。
    fn refresh_leaders(&self, squads: &mut SimSquads) {
        for state in &mut squads.states {
            let current = state.leader_dense as usize;
            if current < self.dense_alive.len() && self.dense_alive[current] != 0 {
                continue;
            }
            let start = state.first_dense as usize;
            let end = start.saturating_add(state.member_count as usize);
            let mut found = INVALID_DENSE;
            if end <= self.dense_alive.len() {
                for (offset, &alive) in self.dense_alive[start..end].iter().enumerate() {
                    if alive != 0 {
                        found = (start + offset) as u32;
                        break;
                    }
                }
            }
            state.leader_dense = found;
            if found == INVALID_DENSE {
                state.target = None;
                state.routing = false;
                state.calm_ticks = 0;
            }
        }
    }

    /// 计算溃逃撤离目标：远离最近敌人 80m，并夹到地图 2m 安全边距内。
    #[allow(clippy::too_many_arguments)]
    fn flee_target(
        &self,
        dense_index: &SimDenseIndex,
        origin: Vec2,
        width_m: f32,
        depth_m: f32,
        leader_dense: usize,
        team: TeamId,
        kind: UnitKind,
    ) -> Vec2 {
        let pos = self.dense_pos[leader_dense];
        let vision = kind.default_stats().vision_range;
        let scan_radius = vision.max(24.0) * 1.5;
        let dir = self
            .nearest_enemy(team, pos, scan_radius)
            .and_then(|(enemy_sim, _)| {
                let td = dense_index.get(UnitId(enemy_sim))?;
                let epos = *self.dense_pos.get(td)?;
                let d = pos - epos;
                let len = d.length();
                (len.is_finite() && len > 1e-4).then(|| d / len)
            });
        let target = match dir {
            Some(dir) => pos + dir * ROUT_FLEE_DISTANCE,
            None => pos,
        };
        if !target.is_finite() || width_m <= 0.0 || depth_m <= 0.0 {
            return target;
        }
        let margin = 2.0_f32;
        let mx = (width_m * 0.5).min(margin);
        let mz = (depth_m * 0.5).min(margin);
        Vec2::new(
            target.x.clamp(origin.x + mx, origin.x + width_m - mx),
            target.y.clamp(origin.y + mz, origin.y + depth_m - mz),
        )
    }

    #[inline]
    fn target_valid(&self, own_team: TeamId, target: UnitId, dense_index: &SimDenseIndex) -> bool {
        let Some(d) = dense_index.get(target) else {
            return false;
        };
        self.dense_alive.get(d).copied().unwrap_or(0) != 0
            && self.dense_team.get(d).copied().unwrap_or(u8::MAX) != own_team.0
    }

    /// 从中心粗格按环向外查找最近敌方单位；平距取更小 UnitId。
    pub(crate) fn nearest_enemy(
        &self,
        own_team: TeamId,
        center: Vec2,
        max_radius: f32,
    ) -> Option<(u32, f32)> {
        self.nearest_enemy_excluding(own_team, center, max_radius, None)
    }

    /// 与 `nearest_enemy` 相同，但跳过被临时避让的敌方 `UnitId`（供 SkirmisherState 侧表使用）。
    pub(crate) fn nearest_enemy_excluding(
        &self,
        own_team: TeamId,
        center: Vec2,
        max_radius: f32,
        excluded: Option<UnitId>,
    ) -> Option<(u32, f32)> {
        if self.total == 0
            || self.cols == 0
            || self.rows == 0
            || !center.is_finite()
            || !max_radius.is_finite()
            || max_radius < 0.0
            || self.cell_size <= 0.0
            || self.teams.is_empty()
        {
            return None;
        }
        let inv = 1.0 / self.cell_size;
        let ccx = (((center.x - self.origin.x) * inv).floor()).clamp(0.0, (self.cols - 1) as f32)
            as usize;
        let ccz = (((center.y - self.origin.y) * inv).floor()).clamp(0.0, (self.rows - 1) as f32)
            as usize;
        let edge_ring = (ccx.max(self.cols - 1 - ccx)).max(ccz.max(self.rows - 1 - ccz)) as i32;
        let radius_ring = (max_radius / self.cell_size).ceil() as i32 + 1;
        let max_ring = edge_ring.min(radius_ring);
        let cols_i = self.cols as i32;
        let rows_i = self.rows as i32;
        let max_r2 = max_radius * max_radius;
        let mut best: Option<(f32, u32)> = None;
        for ring in 0..=max_ring {
            if let Some((bd, _)) = best {
                let min_d = ((ring as f32) - 1.0).max(0.0) * self.cell_size;
                if min_d * min_d > bd + 1e-3 {
                    break;
                }
            }
            let rx0 = ccx as i32 - ring;
            let rx1 = ccx as i32 + ring;
            let rz0 = ccz as i32 - ring;
            let rz1 = ccz as i32 + ring;
            let x0 = rx0.max(0);
            let x1 = rx1.min(cols_i - 1);
            let z0 = rz0.max(0);
            let z1 = rz1.min(rows_i - 1);
            if x0 > x1 || z0 > z1 {
                continue;
            }
            for team in &self.teams {
                if team.team == own_team {
                    continue;
                }
                for cz in z0..=z1 {
                    let row = cz as usize * self.cols;
                    for cx in x0..=x1 {
                        if cx != rx0 && cx != rx1 && cz != rz0 && cz != rz1 {
                            continue;
                        }
                        for &(id, p) in &team.cells[row + cx as usize] {
                            if excluded.is_some_and(|ex| ex.0 == id) {
                                continue;
                            }
                            let dx = p.x - center.x;
                            let dz = p.y - center.y;
                            let d2 = dx * dx + dz * dz;
                            if !d2.is_finite() || d2 > max_r2 {
                                continue;
                            }
                            let better = match best {
                                None => true,
                                Some((bd, bid)) => d2 < bd || (d2 == bd && id < bid),
                            };
                            if better {
                                best = Some((d2, id));
                            }
                        }
                    }
                }
            }
        }
        best.map(|(d2, id)| (id, d2.sqrt()))
    }
}

/// Acquire 阶段：重建索敌网格、刷新到期小队共享目标，并写回单位 `SimOrderState.target`。
pub fn acquire_targets(world: &mut World) {
    let started = Instant::now();
    if world.get_resource::<SimNav>().is_none()
        || world.get_resource::<SimSquads>().is_none()
        || world.get_resource::<SimDenseIndex>().is_none()
    {
        world.resource_mut::<StageTimings>().acquire_ms = 0.0;
        return;
    }
    let tick = world.resource::<SimClock>().tick;
    let (origin, nav_cell, width_m, depth_m) = {
        let nav = world.resource::<SimNav>();
        (
            nav.grid.origin(),
            nav.grid.cell_size(),
            nav.grid.width() as f32 * nav.grid.cell_size(),
            nav.grid.depth() as f32 * nav.grid.cell_size(),
        )
    };
    let mut grid_ms = 0.0f64;
    let mut refresh_ms = 0.0f64;
    let mut assign_ms = 0.0f64;

    world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
        world.resource_scope(|world, mut grid: Mut<EcsAcquireGrid>| {
            world.resource_scope(|world, mut squads: Mut<SimSquads>| {
                world.resource_scope(|world, pool: Mut<SimPool>| {
                    let t0 = Instant::now();
                    grid.configure(origin, nav_cell, width_m, depth_m);
                    if !grid.teams_initialized {
                        grid.ensure_teams_from_squads(&squads);
                        grid.teams_initialized = true;
                    }
                    {
                        let mut query =
                            world.query_filtered::<(&SimIdentity, &SimPose, &SimHealth), ()>();
                        if let Ok(iter) = query.contiguous_iter(world) {
                            let tables: Vec<(&[SimIdentity], &[SimPose], &[SimHealth])> =
                                iter.collect();
                            let total_units: usize =
                                tables.iter().map(|(ids, _, _)| ids.len()).sum();
                            if pool.workers > 1
                                && total_units >= ACQUIRE_PARALLEL_MIN_UNITS
                                && tables.len() == 1
                                && !grid.teams.is_empty()
                            {
                                let (ids, poses, healths) = tables[0];
                                grid.rebuild_parallel(ids, poses, healths, pool.pool());
                            } else {
                                grid.begin_rebuild();
                                let mut base = 0u32;
                                for (ids, poses, healths) in &tables {
                                    grid.append_tables(ids, poses, healths, base);
                                    base += ids.len() as u32;
                                }
                            }
                        }
                    }
                    grid_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let t1 = Instant::now();
                    grid.refresh_leaders(&mut squads);

                    // 更新小队士气/溃逃状态并刷新到期或失效的小队共享目标。
                    let mut changed_ranges: Vec<(u32, u32, Option<UnitId>, Option<OrderMode>)> =
                        Vec::new();
                    // (first_dense, member_count, order_target, flow_slot, routing)
                    let mut routing_updates: Vec<(u32, u32, Option<Vec2>, u16, bool)> = Vec::new();
                    for sid in 0..squads.states.len() {
                        let old = squads.states[sid];
                        let old_target = old.target;
                        let mut attack_target_cleared = false;
                        let ld = old.leader_dense as usize;
                        if ld >= grid.dense_alive.len() || grid.dense_alive[ld] == 0 {
                            squads.states[sid].target = None;
                            if old_target.is_some() {
                                changed_ranges.push((
                                    old.first_dense,
                                    old.member_count,
                                    None,
                                    None,
                                ));
                            }
                            continue;
                        }
                        let leader_team = TeamId(grid.dense_team[ld]);
                        let state = &mut squads.states[sid];

                        if state.routing {
                            if tick >= state.last_damage_tick.saturating_add(ROUT_CALM_TICKS) {
                                // 脱离交火足够久：重整并恢复原指令目标。
                                state.routing = false;
                                state.morale = state.morale.max(MORALE_RALLY_VALUE);
                                state.calm_ticks = 0;
                                state.target = None;
                                state.cleanup_sweep = None;
                                state.next_refresh = tick;
                                routing_updates.push((
                                    state.first_dense,
                                    state.member_count,
                                    state.order_target,
                                    state.flow_slot,
                                    false,
                                ));
                                // 落入下方常规索敌，重整当 tick 即可重新获取目标。
                            } else {
                                if tick >= state.rout_next_retarget {
                                    state.rout_target = grid.flee_target(
                                        &dense_index,
                                        origin,
                                        width_m,
                                        depth_m,
                                        ld,
                                        leader_team,
                                        state.kind,
                                    );
                                    state.rout_next_retarget =
                                        tick.saturating_add(ROUT_RETARGET_TICKS);
                                }
                                state.target = None;
                                state.next_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                                if !old.routing || state.rout_target != old.rout_target {
                                    routing_updates.push((
                                        state.first_dense,
                                        state.member_count,
                                        Some(state.rout_target),
                                        u16::MAX,
                                        true,
                                    ));
                                }
                                if state.target != old_target {
                                    changed_ranges.push((
                                        state.first_dense,
                                        state.member_count,
                                        state.target,
                                        None,
                                    ));
                                }
                                continue;
                            }
                        }

                        if !state.routing
                            && state.member_count >= MIN_ROUT_SQUAD_SIZE
                            && state.morale <= MORALE_ROUT_THRESHOLD
                        {
                            let rout_target = grid.flee_target(
                                &dense_index,
                                origin,
                                width_m,
                                depth_m,
                                ld,
                                leader_team,
                                state.kind,
                            );
                            state.routing = true;
                            state.cleanup_sweep = None;
                            state.rout_target = rout_target;
                            state.rout_next_retarget = tick.saturating_add(ROUT_RETARGET_TICKS);
                            state.calm_ticks = 0;
                            state.target = None;
                            state.next_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                            routing_updates.push((
                                state.first_dense,
                                state.member_count,
                                Some(rout_target),
                                u16::MAX,
                                true,
                            ));
                            if state.target != old_target {
                                changed_ranges.push((
                                    state.first_dense,
                                    state.member_count,
                                    state.target,
                                    None,
                                ));
                            }
                            continue;
                        }

                        let leader_kind = state.kind;
                        let stance = state.stance;
                        if stance == Stance::HoldFire {
                            state.target = None;
                            state.cleanup_sweep = None;
                            state.next_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                            if state.target != old_target {
                                changed_ranges.push((
                                    state.first_dense,
                                    state.member_count,
                                    state.target,
                                    None,
                                ));
                            }
                            continue;
                        }
                        if state.order_mode == OrderMode::AttackTarget {
                            if let Some(target_id) = state.attack_target {
                                if grid.target_valid(leader_team, target_id, &dense_index) {
                                    state.target = Some(target_id);
                                    state.next_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                                    if state.target != old_target {
                                        changed_ranges.push((
                                            state.first_dense,
                                            state.member_count,
                                            state.target,
                                            None,
                                        ));
                                    }
                                    continue;
                                }
                                state.attack_target = None;
                            }
                            // AttackTarget 目标失效后回到无行动指令（Auto）：
                            // Aggressive 继续自动追击，Defensive 原地/射程内反击。
                            state.order_mode = OrderMode::Auto;
                            state.attack_move = false;
                            attack_target_cleared = true;
                            state.target = None;
                            state.cleanup_sweep = None;
                            state.next_refresh = tick;
                            changed_ranges.push((
                                state.first_dense,
                                state.member_count,
                                None,
                                Some(OrderMode::Auto),
                            ));
                        }
                        if state.order_mode == OrderMode::Retreat {
                            let target = if leader_kind == UnitKind::HorseArcher {
                                let radius = stance.auto_acquire_radius(leader_kind);
                                (radius > 0.0)
                                    .then(|| {
                                        grid.nearest_enemy(leader_team, grid.dense_pos[ld], radius)
                                    })
                                    .flatten()
                                    .map(|(id, _)| UnitId(id))
                            } else {
                                None
                            };
                            state.target = target;
                            state.cleanup_sweep = None;
                            state.next_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                            if state.target != old_target {
                                changed_ranges.push((
                                    state.first_dense,
                                    state.member_count,
                                    state.target,
                                    None,
                                ));
                            }
                            continue;
                        }

                        if state.order_mode.is_attack_move()
                            && !state.manual_control
                            && !state.reached_dest
                            && let Some(dest) = state.order_target
                        {
                            let leader_pos = grid.dense_pos[ld];
                            let anchor = leader_pos - state.order_offset;
                            if (anchor - dest).length() <= ATTACK_MOVE_ARRIVE_RADIUS {
                                state.reached_dest = true;
                            }
                        }
                        if let Some(target) = state.target
                            && !grid.target_valid(leader_team, target, &dense_index)
                        {
                            state.target = None;
                            state.next_refresh = tick;
                        }
                        if tick >= state.next_refresh {
                            let pos = grid.dense_pos[ld];
                            let stats = leader_kind.default_stats();
                            let radius = if state.order_mode.is_charge() {
                                stats.vision_range
                            } else {
                                stance.auto_acquire_radius(leader_kind)
                            };
                            let mut target = if radius > 0.0 {
                                grid.nearest_enemy(leader_team, pos, radius)
                                    .map(|(id, _)| UnitId(id))
                            } else {
                                None
                            };
                            if target.is_none()
                                && stance == Stance::Aggressive
                                && state.order_mode.is_attack_move()
                                && state.reached_dest
                                && !state.manual_control
                            {
                                target = grid
                                    .nearest_enemy(leader_team, pos, CLEANUP_ENGAGE_RADIUS)
                                    .map(|(id, _)| UnitId(id));
                                if target.is_some() {
                                    state.cleanup_sweep = None;
                                } else {
                                    state.cleanup_sweep = Some(Vec2::new(
                                        origin.x + width_m * 0.5,
                                        origin.y + depth_m * 0.5,
                                    ));
                                }
                            } else {
                                state.cleanup_sweep = None;
                            }
                            state.target = target;
                            state.next_refresh = tick.saturating_add(SQUAD_ACQUIRE_STRIDE);
                        }
                        let state = squads.states[sid];
                        if state.target != old_target || attack_target_cleared {
                            changed_ranges.push((
                                state.first_dense,
                                state.member_count,
                                state.target,
                                None,
                            ));
                        }
                    }
                    refresh_ms = t1.elapsed().as_secs_f64() * 1000.0;
                    let t2 = Instant::now();

                    // 仅向变化的小队成员稠密区间写回目标/溃逃状态（避免每 tick 全量写回）。
                    if !changed_ranges.is_empty() || !routing_updates.is_empty() {
                        let mut query =
                            world.query_filtered::<(&SimHealth, &mut SimOrderState), ()>();
                        let Ok(iter) = query.contiguous_iter_mut(world) else {
                            return;
                        };
                        let mut base = 0usize;
                        for (healths, mut orders) in iter {
                            let orders = orders.bypass_change_detection();
                            let len = orders.len();
                            if len == 0 {
                                continue;
                            }
                            let table_end = base + len;
                            for &(first_dense, member_count, order_target, flow_slot, routing) in
                                &routing_updates
                            {
                                let start = first_dense as usize;
                                let end = start.saturating_add(member_count as usize);
                                if end <= base || start >= table_end {
                                    continue;
                                }
                                let lo = start.max(base) - base;
                                let hi = end.min(table_end) - base;
                                for idx in lo..hi {
                                    if healths[idx].hp <= 0.0 {
                                        continue;
                                    }
                                    if orders[idx].manual_order {
                                        continue;
                                    }
                                    orders[idx].order_target = order_target;
                                    orders[idx].flow_slot = flow_slot;
                                    if routing {
                                        orders[idx].state = UnitState::Routing;
                                        orders[idx].target = None;
                                    } else if orders[idx].state == UnitState::Routing {
                                        orders[idx].state = UnitState::Idle;
                                    }
                                }
                            }
                            for &(first_dense, member_count, target, mode_update) in &changed_ranges
                            {
                                let start = first_dense as usize;
                                let end = start.saturating_add(member_count as usize);
                                if end <= base || start >= table_end {
                                    continue;
                                }
                                let lo = start.max(base) - base;
                                let hi = end.min(table_end) - base;
                                for idx in lo..hi {
                                    if healths[idx].hp <= 0.0 {
                                        orders[idx].target = None;
                                        orders[idx].state = UnitState::Dead;
                                    } else if orders[idx].manual_order {
                                        // 部分选中/单兵指令覆盖：保留玩家目标，不被小队共享目标覆盖。
                                    } else if orders[idx].state != UnitState::Routing {
                                        orders[idx].target = target;
                                        if let Some(mode) = mode_update {
                                            orders[idx].order_mode = mode;
                                        }
                                    }
                                }
                            }
                            base = table_end;
                        }
                    }
                    assign_ms = t2.elapsed().as_secs_f64() * 1000.0;
                });
            });
        });
    });
    {
        let mut timings = world.resource_mut::<StageTimings>();
        timings.acquire_ms = started.elapsed().as_secs_f64() * 1000.0;
        timings.acquire_grid_ms = grid_ms;
        timings.acquire_refresh_ms = refresh_ms;
        timings.acquire_assign_ms = assign_ms;
    }
}

/// Phase 2.10：校验部分选中/单兵 `AttackTarget` 的显式目标。
/// 目标有效时锁定单位 `target`；目标死亡/失效时清除单兵覆盖并回落 `OrderMode::Auto`，
/// 同时恢复所属小队共享目标（若有）。
pub fn validate_manual_attack_targets(world: &mut World) {
    let has_any = {
        let mut query = world.query_filtered::<Entity, With<ManualAttackTarget>>();
        query.iter(world).next().is_some()
    };
    if !has_any {
        return;
    }
    let mut entries: Vec<(u32, Entity, UnitId)> = {
        let mut query = world.query_filtered::<(Entity, &SimIdentity, &ManualAttackTarget), ()>();
        query
            .iter(world)
            .map(|(entity, identity, manual)| (identity.sim_id.0, entity, manual.target))
            .collect()
    };
    entries.sort_unstable_by_key(|entry| entry.0);

    let mut lock_targets: Vec<(u32, Entity, UnitId)> = Vec::new();
    let mut fallbacks: Vec<(u32, Entity)> = Vec::new();
    let mut removals: Vec<(u32, Entity)> = Vec::new();
    for (sim, entity, target) in entries {
        let alive = world
            .get::<SimHealth>(entity)
            .is_some_and(|health| health.hp > 0.0);
        let Some(order) = world.get::<SimOrderState>(entity).copied() else {
            removals.push((sim, entity));
            continue;
        };
        if !alive || !order.manual_order || order.order_mode != OrderMode::AttackTarget {
            removals.push((sim, entity));
            continue;
        }
        let Some(identity) = world.get::<SimIdentity>(entity).copied() else {
            removals.push((sim, entity));
            continue;
        };
        let valid = {
            let grid = world.resource::<EcsAcquireGrid>();
            let dense = world.resource::<SimDenseIndex>();
            grid.target_valid(identity.team, target, dense)
        };
        if valid {
            if order.target != Some(target) {
                lock_targets.push((sim, entity, target));
            }
        } else {
            fallbacks.push((sim, entity));
        }
    }
    lock_targets.sort_unstable_by_key(|entry| entry.0);
    for (_sim, entity, target) in lock_targets {
        if let Some(mut order) = world.get_mut::<SimOrderState>(entity) {
            order.target = Some(target);
        }
    }
    fallbacks.sort_unstable_by_key(|entry| entry.0);
    for (sim, entity) in fallbacks {
        let restored = world
            .get::<SimOrderState>(entity)
            .copied()
            .and_then(|order| order.squad)
            .and_then(|sid| {
                world
                    .resource::<SimSquads>()
                    .states
                    .get(sid.0 as usize)
                    .and_then(|sq| sq.target)
            });
        if let Some(mut order) = world.get_mut::<SimOrderState>(entity) {
            order.manual_order = false;
            order.order_mode = OrderMode::Auto;
            order.target = restored;
        }
        removals.push((sim, entity));
    }
    removals.sort_unstable_by_key(|entry| entry.0);
    for (_sim, entity) in removals {
        world.entity_mut(entity).remove::<ManualAttackTarget>();
    }
}

/// Phase 2.8：消费 `SkirmisherState` 临时避让侧表。
///
/// - Combat 对“射程内但 LOS 连续受阻”的单位登记避让目标（SparseSet，仅少数单位）；
/// - 小队目标刷新后，若该单位目标仍是避让目标，则从粗网格选择一个最近替代目标；
/// - 避让到期后移除组件并把目标恢复为小队共享目标。
pub fn apply_skirmisher_avoidance(world: &mut World) {
    let has_any = {
        let mut query = world.query_filtered::<Entity, With<SkirmisherState>>();
        query.iter(world).next().is_some()
    };
    if !has_any {
        return;
    }
    let tick = world.resource::<SimClock>().tick;
    let mut entries: Vec<(u32, Entity, SkirmisherState)> = {
        let mut query = world.query_filtered::<(Entity, &SimIdentity, &SkirmisherState), ()>();
        query
            .iter(world)
            .map(|(entity, identity, state)| (identity.sim_id.0, entity, *state))
            .collect()
    };
    entries.sort_unstable_by_key(|entry| entry.0);

    let mut updates: Vec<(u32, Entity, Option<UnitId>)> = Vec::new();
    let mut removals: Vec<(u32, Entity, bool)> = Vec::new();
    for (sim_id, entity, state) in entries {
        let alive = world
            .get::<SimHealth>(entity)
            .is_some_and(|health| health.hp > 0.0);
        if !alive || tick >= state.avoid_until_tick {
            removals.push((sim_id, entity, alive));
            continue;
        }
        let Some(order) = world.get::<SimOrderState>(entity).copied() else {
            removals.push((sim_id, entity, false));
            continue;
        };
        let Some(avoid_target) = state.avoid_target else {
            removals.push((sim_id, entity, alive));
            continue;
        };
        if order.target != Some(avoid_target)
            || order.state == UnitState::Routing
            || order.order_mode == OrderMode::AttackTarget
        {
            continue;
        }
        let (Some(identity), Some(pose)) = (
            world.get::<SimIdentity>(entity).copied(),
            world.get::<SimPose>(entity).copied(),
        ) else {
            removals.push((sim_id, entity, false));
            continue;
        };
        let vision = identity.kind.default_stats().vision_range.max(24.0);
        let alt = {
            let grid = world.resource::<EcsAcquireGrid>();
            grid.nearest_enemy_excluding(
                identity.team,
                Vec2::new(pose.pos.x, pose.pos.z),
                vision,
                Some(avoid_target),
            )
            .map(|(id, _)| UnitId(id))
        };
        updates.push((sim_id, entity, alt));
    }
    updates.sort_unstable_by_key(|entry| entry.0);
    for (_sim_id, entity, alt) in updates {
        if let Some(mut order) = world.get_mut::<SimOrderState>(entity) {
            order.target = alt;
        }
    }
    removals.sort_unstable_by_key(|entry| entry.0);
    for (_sim_id, entity, alive) in removals {
        if alive {
            let restored = {
                let order = world.get::<SimOrderState>(entity).copied();
                match order {
                    Some(order) if order.state != UnitState::Routing => order
                        .squad
                        .and_then(|sid| {
                            world
                                .resource::<SimSquads>()
                                .states
                                .get(sid.0 as usize)
                                .and_then(|sq| (!sq.routing).then_some(sq.target))
                        })
                        .flatten(),
                    _ => None,
                }
            };
            if let Some(mut order) = world.get_mut::<SimOrderState>(entity)
                && order.state != UnitState::Routing
            {
                order.target = restored;
            }
        }
        world.entity_mut(entity).remove::<SkirmisherState>();
    }
}

//! Phase 1 Separation 垂直切片：连续热 Table 列切片 + 紧凑几何数组 + 确定性 4 分片私有 TaskPool。
//!
//! 移植主线 SepGrid 的核心热路径优化：
//! - 每 tick 从 ECS 的 `SimIdentity/SimPose` 连续列切片抽取紧凑 `SepUnit { pos, radius }`；
//! - 链式桶网格按稠密索引升序单遍构建，位置坐标使用乘倒数 + 边界钳制；
//! - 当格宽 >= 2*max_radius 时只扫描 4 个正向邻格（否则 12 个），并按 `const N` 单态化；
//! - 内部格使用线性邻格偏移，跳过逐邻格边界判断；单单位格走快速路径；
//! - 非重叠对筛选强制内联，重叠结算拆分为 out-of-line 函数，减少热循环代码体积；
//! - 4 个固定逻辑分片各自稀疏累积，再按固定分片顺序归约，结果与物理 worker 数无关；
//! - 活跃单位用位图按稠密索引升序写回 `SimPose`，保持缓存局部性与确定性。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::Vec2;
use craft_nav::NavGrid;

use crate::components::{SimHealth, SimIdentity, SimPose};
use crate::resources::{SimClock, SimNav, SimPool, StageTimings};

const SEP_CELL_EMPTY: u32 = u32::MAX;
const SEPARATION_FACTOR: f32 = 0.5;
pub(crate) const SEP_MAX_SPEED: f32 = 4.0;
const SEPARATION_SHARDS: usize = 4;
const MAX_GRID_CELLS: usize = 1_048_576;

/// 紧凑分离几何：候选对随机遍历时只触碰 12B/单位，不读取大组件。
#[derive(Clone, Copy, Default)]
struct SepUnit {
    pos: Vec2,
    radius: f32,
}

/// 两个 id 重合时的确定性推开方向（单位向量）。
/// 取规范半平面（dx>0 或 dx==0&&dz>0）的 12 个方向，保证每个无序对恰好配对一次。
const SEP_NEIGHBOR_DIRS: [(i32, i32); 12] = [
    (0, 1),
    (0, 2),
    (1, -2),
    (1, -1),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, -2),
    (2, -1),
    (2, 0),
    (2, 1),
    (2, 2),
];

/// 当格宽至少 `2 * max_radius` 时，距离 >= 2R 不可能重叠；
/// 只需扫描 4 个正向相邻格（大图受 MAX_GRID_CELLS 限制放大格宽时常见）。
const SEP_NEIGHBOR_DIRS_COMPACT: [(i32, i32); 4] = [(0, 1), (1, -1), (1, 0), (1, 1)];

#[derive(Default)]
struct SparseDisp {
    values: Vec<Vec2>,
    stamps: Vec<u32>,
    touched: Vec<u32>,
    epoch: u32,
}

impl SparseDisp {
    fn begin_tick(&mut self, dense: usize) {
        if self.values.len() != dense {
            self.values.clear();
            self.values.resize(dense, Vec2::ZERO);
            self.stamps.clear();
            self.stamps.resize(dense, 0);
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
        self.touched.clear();
    }

    #[inline(always)]
    fn add(&mut self, idx: usize, delta: Vec2) {
        if self.stamps[idx] != self.epoch {
            self.stamps[idx] = self.epoch;
            self.values[idx] = delta;
            self.touched.push(idx as u32);
        } else {
            self.values[idx] += delta;
        }
    }

    /// 归约总缓冲只需要按稠密索引累加，不需要维护 touched 列表（活跃集合由位图给出）。
    #[inline(always)]
    fn add_no_track(&mut self, idx: usize, delta: Vec2) {
        if self.stamps[idx] != self.epoch {
            self.stamps[idx] = self.epoch;
            self.values[idx] = delta;
        } else {
            self.values[idx] += delta;
        }
    }
}

#[derive(Resource)]
pub struct SepScratch {
    pub max_radius: f32,
    grid_max_radius: f32,
    pub(crate) cell_size: f32,
    pub(crate) origin: Vec2,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) heads: Vec<u32>,
    tails: Vec<u32>,
    pub(crate) next: Vec<u32>,
    touched: Vec<u32>,
    pub(crate) grid_tick: u64,
    /// 紧凑几何数组（每 tick 从 ECS 连续列一次性填充）。
    units: Vec<SepUnit>,
    active_bits: Vec<u64>,
    shards: [SparseDisp; SEPARATION_SHARDS],
    total: SparseDisp,
}

impl Default for SepScratch {
    fn default() -> Self {
        Self {
            max_radius: 0.65,
            grid_max_radius: 0.0,
            cell_size: 0.0,
            origin: Vec2::ZERO,
            cols: 0,
            rows: 0,
            heads: Vec::new(),
            tails: Vec::new(),
            next: Vec::new(),
            touched: Vec::new(),
            grid_tick: 0,
            units: Vec::new(),
            active_bits: Vec::new(),
            shards: std::array::from_fn(|_| SparseDisp::default()),
            total: SparseDisp::default(),
        }
    }
}

impl SepScratch {
    /// 场景加载时预分配网格/分片/活动位图缓冲，避免首个模拟 tick 的分配尖峰。
    pub fn prewarm(&mut self, nav: &NavGrid, dense: usize) {
        self.configure(nav, self.max_radius);
        if self.units.len() != dense {
            self.units.resize(dense, SepUnit::default());
        }
        if self.next.len() != dense {
            self.next.resize(dense, SEP_CELL_EMPTY);
        }
        let words = dense.div_ceil(64);
        if self.active_bits.len() != words {
            self.active_bits.resize(words, 0);
        }
        for shard in &mut self.shards {
            shard.begin_tick(dense);
        }
        self.total.begin_tick(dense);
        self.touched.clear();
    }

    fn configure(&mut self, nav: &NavGrid, max_radius: f32) {
        self.grid_max_radius = max_radius.max(0.0);
        let nav_cs = if nav.cell_size().is_finite() && nav.cell_size() > 0.0 {
            nav.cell_size()
        } else {
            1.0
        };
        let width_m = nav.width() as f32 * nav_cs;
        let depth_m = nav.depth() as f32 * nav_cs;
        let origin = if nav.origin().is_finite() {
            nav.origin()
        } else {
            Vec2::ZERO
        };
        let mut cs = (max_radius + 0.05).max(0.5);
        let mut cols = 1usize;
        let mut rows = 1usize;
        if width_m.is_finite() && depth_m.is_finite() && width_m > 0.0 && depth_m > 0.0 {
            loop {
                cols = ((width_m / cs).ceil() as usize).max(1);
                rows = ((depth_m / cs).ceil() as usize).max(1);
                if cols.saturating_mul(rows) <= MAX_GRID_CELLS || cs > 1e9 {
                    break;
                }
                cs *= 2.0;
            }
        }
        if self.cols != cols
            || self.rows != rows
            || (self.cell_size - cs).abs() > 1e-6
            || self.origin != origin
        {
            self.cell_size = cs;
            self.origin = origin;
            self.cols = cols;
            self.rows = rows;
            self.heads = vec![SEP_CELL_EMPTY; cols.saturating_mul(rows)];
            self.tails = vec![SEP_CELL_EMPTY; cols.saturating_mul(rows)];
            self.touched.clear();
        } else {
            for &idx in &self.touched {
                self.heads[idx as usize] = SEP_CELL_EMPTY;
            }
            self.touched.clear();
        }
    }
}

#[inline]
pub(crate) fn sep_cell_span(
    scratch: &SepScratch,
    lo_x: f32,
    hi_x: f32,
    lo_z: f32,
    hi_z: f32,
) -> Option<(usize, usize, usize, usize)> {
    if scratch.cols == 0 || scratch.rows == 0 || scratch.cell_size <= 0.0 {
        return None;
    }
    let inv = 1.0 / scratch.cell_size;
    let max_cx = (scratch.cols - 1) as f32;
    let max_cz = (scratch.rows - 1) as f32;
    let fx0 = ((lo_x - scratch.origin.x) * inv).floor();
    let fx1 = ((hi_x - scratch.origin.x) * inv).floor();
    let fz0 = ((lo_z - scratch.origin.y) * inv).floor();
    let fz1 = ((hi_z - scratch.origin.y) * inv).floor();
    if !fx0.is_finite() || !fx1.is_finite() || !fz0.is_finite() || !fz1.is_finite() {
        return None;
    }
    Some((
        fx0.clamp(0.0, max_cx) as usize,
        fx1.clamp(0.0, max_cx) as usize,
        fz0.clamp(0.0, max_cz) as usize,
        fz1.clamp(0.0, max_cz) as usize,
    ))
}

/// 复用分离网格查询圆形范围内存活单位稠密下标（按稠密下标升序去重）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn sep_query_radius_indices(
    scratch: &SepScratch,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    center: Vec2,
    radius: f32,
    slack: f32,
    out: &mut Vec<usize>,
) {
    out.clear();
    if radius <= 0.0 || !radius.is_finite() || scratch.cols == 0 || scratch.rows == 0 {
        return;
    }
    let margin = radius + slack + 0.05;
    let Some((x0, x1, z0, z1)) = sep_cell_span(
        scratch,
        center.x - margin,
        center.x + margin,
        center.y - margin,
        center.y + margin,
    ) else {
        return;
    };
    let r2 = radius * radius;
    let cols = scratch.cols;
    for cz in z0..=z1 {
        for cx in x0..=x1 {
            let mut raw = scratch.heads[cz * cols + cx];
            while raw != u32::MAX {
                let dense = raw as usize;
                raw = scratch.next[dense];
                let Some(id) = identities.get(dense) else {
                    continue;
                };
                let _ = id;
                if healths.get(dense).is_none_or(|h| h.hp <= 0.0) {
                    continue;
                }
                let pose = &poses[dense];
                let p = Vec2::new(pose.pos.x, pose.pos.z);
                if (p - center).length_squared() <= r2 + 1e-4 {
                    out.push(dense);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
}

/// 对一个无序单位对施加对称质量加权分离推力。
/// 绝大多数候选对不重叠：筛选强制内联，重叠后的质量/除法结算拆到 out-of-line。
#[inline(always)]
fn accumulate_pair(
    out: &mut SparseDisp,
    i: usize,
    j: usize,
    ui: &SepUnit,
    uj: &SepUnit,
    strength: f32,
) {
    let min_dist = ui.radius + uj.radius;
    if min_dist <= 0.0 {
        return;
    }
    let offset = ui.pos - uj.pos;
    let d2 = offset.length_squared();
    if !d2.is_finite() || d2 >= min_dist * min_dist {
        return;
    }
    accumulate_pair_overlap(out, i, j, ui, uj, min_dist, offset, d2, strength);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn accumulate_pair_overlap(
    out: &mut SparseDisp,
    i: usize,
    j: usize,
    ui: &SepUnit,
    uj: &SepUnit,
    min_dist: f32,
    offset: Vec2,
    d2: f32,
    strength: f32,
) {
    let (dir, dist) = if d2 > 1e-12 {
        let d = d2.sqrt();
        (offset / d, d)
    } else {
        (Vec2::new(1.0, 0.0), 0.0)
    };
    let overlap = min_dist - dist;
    // 与主线等效质量口径的简化版：质量由半径平方导出（单位化后仅比例有意义）。
    let ri = ui.radius.max(0.1);
    let rj = uj.radius.max(0.1);
    let mi = ri * ri;
    let mj = rj * rj;
    let inv = 1.0 / (mi + mj);
    let factor = overlap * SEPARATION_FACTOR * strength;
    out.add(i, dir * (factor * mj * inv));
    out.add(j, -dir * (factor * mi * inv));
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn accumulate_separation_chunk_n<const N: usize>(
    units: &[SepUnit],
    heads: &[u32],
    next: &[u32],
    cols: usize,
    rows: usize,
    cells: &[u32],
    strength: f32,
    dirs: &'static [(i32, i32); N],
    out: &mut SparseDisp,
) {
    let cols_i = cols as i32;
    let rows_i = rows as i32;
    let neighbor_offsets: [isize; N] = std::array::from_fn(|i| {
        let (dx, dz) = dirs[i];
        dz as isize * cols as isize + dx as isize
    });
    let border = if N == 4 { 1 } else { 2 };
    for &cell_idx in cells {
        let cell_usize = cell_idx as usize;
        let head = heads[cell_usize];
        if head == SEP_CELL_EMPTY {
            continue;
        }
        let cx = (cell_idx as i32) % cols_i;
        let cz = (cell_idx as i32) / cols_i;
        let interior = cx >= border && cx + border < cols_i && cz >= border && cz + border < rows_i;
        // 大多数占用格仅 1 个单位：预取 i/ui，避免每个邻格重复解引用/循环。
        if next[head as usize] == SEP_CELL_EMPTY {
            let i = head as usize;
            let ui = &units[i];
            if interior {
                for &off in &neighbor_offsets {
                    let nidx = (cell_idx as isize + off) as usize;
                    let mut j_raw = heads[nidx];
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_pair(out, i, j, ui, &units[j], strength);
                        j_raw = next[j];
                    }
                }
            } else {
                for &(dx, dz) in dirs {
                    let nx = cx + dx;
                    let nz = cz + dz;
                    if nx < 0 || nz < 0 || nx >= cols_i || nz >= rows_i {
                        continue;
                    }
                    let nidx = nz as usize * cols + nx as usize;
                    let mut j_raw = heads[nidx];
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_pair(out, i, j, ui, &units[j], strength);
                        j_raw = next[j];
                    }
                }
            }
            continue;
        }
        // 同格无序对。
        let mut i_raw = head;
        while i_raw != SEP_CELL_EMPTY {
            let i = i_raw as usize;
            let ui = &units[i];
            let mut j_raw = next[i];
            while j_raw != SEP_CELL_EMPTY {
                let j = j_raw as usize;
                accumulate_pair(out, i, j, ui, &units[j], strength);
                j_raw = next[j];
            }
            i_raw = next[i];
        }
        if interior {
            for &off in &neighbor_offsets {
                let nidx = (cell_idx as isize + off) as usize;
                let nhead = heads[nidx];
                if nhead == SEP_CELL_EMPTY {
                    continue;
                }
                let mut i_raw = head;
                while i_raw != SEP_CELL_EMPTY {
                    let i = i_raw as usize;
                    let ui = &units[i];
                    let mut j_raw = nhead;
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_pair(out, i, j, ui, &units[j], strength);
                        j_raw = next[j];
                    }
                    i_raw = next[i];
                }
            }
        } else {
            for &(dx, dz) in dirs {
                let nx = cx + dx;
                let nz = cz + dz;
                if nx < 0 || nz < 0 || nx >= cols_i || nz >= rows_i {
                    continue;
                }
                let nidx = nz as usize * cols + nx as usize;
                let nhead = heads[nidx];
                if nhead == SEP_CELL_EMPTY {
                    continue;
                }
                let mut i_raw = head;
                while i_raw != SEP_CELL_EMPTY {
                    let i = i_raw as usize;
                    let ui = &units[i];
                    let mut j_raw = nhead;
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_pair(out, i, j, ui, &units[j], strength);
                        j_raw = next[j];
                    }
                    i_raw = next[i];
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_shard(
    cells: &[u32],
    heads: &[u32],
    next: &[u32],
    cols: usize,
    rows: usize,
    cell_size: f32,
    grid_max_radius: f32,
    units: &[SepUnit],
    disp: &mut SparseDisp,
    strength: f32,
) {
    if cols == 0 || rows == 0 {
        return;
    }
    if cell_size >= 2.0 * grid_max_radius {
        accumulate_separation_chunk_n::<4>(
            units,
            heads,
            next,
            cols,
            rows,
            cells,
            strength,
            &SEP_NEIGHBOR_DIRS_COMPACT,
            disp,
        );
    } else {
        accumulate_separation_chunk_n::<12>(
            units,
            heads,
            next,
            cols,
            rows,
            cells,
            strength,
            &SEP_NEIGHBOR_DIRS,
            disp,
        );
    }
}

/// Separation 阶段：独占系统读取连续 `SimIdentity`/`SimPose` 列切片，
/// 抽取紧凑几何数组后按 4 个固定逻辑分片并行计算，再按固定分片顺序归约并原位写回 `SimPose`。
pub fn separate_units(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    if tick == 0 || world.get_resource::<SimNav>().is_none() {
        world.resource_mut::<StageTimings>().separation_ms = 0.0;
        return;
    }
    let max_radius = world.resource::<SepScratch>().max_radius;
    world.resource_scope(|world, nav: Mut<SimNav>| {
        world.resource_scope(|world, pool: Mut<SimPool>| {
            world.resource_scope(|world, mut scratch: Mut<SepScratch>| {
                scratch.configure(&nav.grid, max_radius);
                let mut read_query =
                    world.query_filtered::<(&SimIdentity, &SimPose, &SimHealth), ()>();
                let Ok(read_iter) = read_query.contiguous_iter(world) else {
                    return;
                };
                let tables: Vec<(&[SimIdentity], &[SimPose], &[SimHealth])> = read_iter.collect();
                if tables.len() != 1 {
                    // Phase 1 垂直切片只支持单一稳定热 Table。
                    return;
                }
                let dense: usize = tables.iter().map(|(ids, _, _)| ids.len()).sum();
                if dense == 0 {
                    scratch.grid_tick = tick;
                    return;
                }
                let (identities, poses, healths) = tables[0];

                // 1) 抽取紧凑几何数组并构建链式桶网格（按稠密索引升序单遍追加）。
                if scratch.units.len() != dense {
                    scratch.units.resize(dense, SepUnit::default());
                }
                if scratch.next.len() != dense {
                    scratch.next.resize(dense, SEP_CELL_EMPTY);
                }
                let inv = 1.0 / scratch.cell_size;
                let ox = scratch.origin.x;
                let oz = scratch.origin.y;
                let cols_val = scratch.cols;
                let max_cx = (cols_val.saturating_sub(1)) as f32;
                let max_cz = (scratch.rows.saturating_sub(1)) as f32;
                let SepScratch {
                    heads,
                    tails,
                    next,
                    touched,
                    units,
                    ..
                } = &mut *scratch;
                for i in 0..dense {
                    let pos = Vec2::new(poses[i].pos.x, poses[i].pos.z);
                    let radius = identities[i].radius.max(0.0);
                    units[i] = SepUnit { pos, radius };
                    next[i] = SEP_CELL_EMPTY;
                    if healths[i].hp <= 0.0 || !pos.is_finite() {
                        continue;
                    }
                    let fx = ((pos.x - ox) * inv).floor();
                    let fz = ((pos.y - oz) * inv).floor();
                    if !fx.is_finite() || !fz.is_finite() {
                        continue;
                    }
                    let cx = fx.clamp(0.0, max_cx) as usize;
                    let cz = fz.clamp(0.0, max_cz) as usize;
                    let cell_idx = cz * cols_val + cx;
                    let idx = i as u32;
                    let head = heads[cell_idx];
                    if head == SEP_CELL_EMPTY {
                        heads[cell_idx] = idx;
                        tails[cell_idx] = idx;
                        touched.push(cell_idx as u32);
                    } else {
                        let tail = tails[cell_idx];
                        next[tail as usize] = idx;
                        tails[cell_idx] = idx;
                    }
                }

                scratch.grid_tick = tick;
                for shard in &mut scratch.shards {
                    shard.begin_tick(dense);
                }
                scratch.total.begin_tick(dense);
                let active_words = dense.div_ceil(64);
                scratch.active_bits.clear();
                scratch.active_bits.resize(active_words, 0);
                let strength = 1.0_f32;
                let workers = pool.workers;
                let SepScratch {
                    heads,
                    next,
                    touched,
                    cols,
                    rows,
                    cell_size,
                    grid_max_radius,
                    units,
                    shards,
                    total,
                    active_bits,
                    ..
                } = &mut *scratch;
                let touched_len = touched.len();
                let mut works: Vec<(&[u32], &mut SparseDisp)> =
                    Vec::with_capacity(SEPARATION_SHARDS);
                let mut start = 0usize;
                for (shard_idx, shard) in shards.iter_mut().enumerate() {
                    let end = touched_len * (shard_idx + 1) / SEPARATION_SHARDS;
                    works.push((&touched[start..end], shard));
                    start = end;
                }
                if workers <= 1 || touched_len < 64 {
                    for (cells, shard) in works {
                        process_shard(
                            cells,
                            heads,
                            next,
                            *cols,
                            *rows,
                            *cell_size,
                            *grid_max_radius,
                            units,
                            shard,
                            strength,
                        );
                    }
                } else {
                    let heads_ref: &[u32] = heads;
                    let next_ref: &[u32] = next;
                    let units_ref: &[SepUnit] = units;
                    let cols = *cols;
                    let rows = *rows;
                    let cell_size = *cell_size;
                    let grid_max_radius = *grid_max_radius;
                    pool.pool().scope(|scope| {
                        for (cells, shard) in works {
                            scope.spawn(async move {
                                process_shard(
                                    cells,
                                    heads_ref,
                                    next_ref,
                                    cols,
                                    rows,
                                    cell_size,
                                    grid_max_radius,
                                    units_ref,
                                    shard,
                                    strength,
                                );
                            });
                        }
                    });
                }

                // 2) 固定分片 0..4 顺序归约，浮点累加顺序与 worker 数无关；同时登记活跃位图。
                for shard in shards.iter() {
                    for &idx in &shard.touched {
                        let dense_idx = idx as usize;
                        total.add_no_track(dense_idx, shard.values[dense_idx]);
                        active_bits[dense_idx >> 6] |= 1u64 << (dense_idx & 63);
                    }
                }
                let max_disp = SEP_MAX_SPEED * dt;
                let active_values = &total.values;
                let active_bits_ref: &[u64] = active_bits;
                drop(tables);

                // 3) 单热 Table 原地写回；位图按稠密索引升序扫描，保持缓存局部性与确定性。
                let mut write_query = world.query_filtered::<&mut SimPose, ()>();
                let Ok(mut write_iter) = write_query.contiguous_iter_mut(world) else {
                    return;
                };
                let Some(mut first_table) = write_iter.next() else {
                    return;
                };
                let slice = first_table.bypass_change_detection();
                for (word_idx, &word) in active_bits_ref.iter().enumerate() {
                    let mut bits = word;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        let dense_idx = (word_idx << 6) + bit;
                        if dense_idx >= dense {
                            break;
                        }
                        let mut disp = active_values[dense_idx];
                        let dist2 = disp.length_squared();
                        if dist2 > max_disp * max_disp && dist2 > 0.0 {
                            disp *= max_disp / dist2.sqrt();
                        }
                        let pose = &mut slice[dense_idx];
                        pose.pos.x += disp.x;
                        pose.pos.z += disp.y;
                        if let Some(h) = nav
                            .grid
                            .surface_height_at_world(Vec2::new(pose.pos.x, pose.pos.z))
                        {
                            pose.pos.y = h;
                        }
                        bits &= bits - 1;
                    }
                }
            });
        });
    });
    world.resource_mut::<StageTimings>().separation_ms = started.elapsed().as_secs_f64() * 1000.0;
}

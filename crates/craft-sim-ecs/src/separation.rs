//! Phase 1 Separation 垂直切片：连续热 Table 列切片 + 确定性 4 分片私有 TaskPool。
//!
//! 保留主线 SepGrid 的核心几何与候选对遍历口径：
//! - 每格链式桶（heads/tails/next）按稠密索引升序建立；
//! - 同格无序对 + 固定正向邻格偏移，每个无序对只计算一次；
//! - 4 个固定逻辑分片各自稀疏累积，再按分片 0..4 顺序归约，结果与物理 worker 数无关。

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::Vec2;
use craft_nav::NavGrid;

use crate::components::{SimIdentity, SimPose};
use crate::resources::{SimClock, SimNav, SimPool, StageTimings};

const SEP_CELL_EMPTY: u32 = u32::MAX;
const SEPARATION_FACTOR: f32 = 0.5;
const SEP_MAX_SPEED: f32 = 4.0;
const SEPARATION_SHARDS: usize = 4;
const MAX_GRID_CELLS: usize = 1_048_576;

const NEIGHBOR_DIRS: [(i32, i32); 12] = [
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

    #[inline]
    fn add(&mut self, idx: usize, delta: Vec2) {
        if self.stamps[idx] != self.epoch {
            self.stamps[idx] = self.epoch;
            self.values[idx] = delta;
            self.touched.push(idx as u32);
        } else {
            self.values[idx] += delta;
        }
    }
}

#[derive(Resource)]
pub struct SepScratch {
    pub max_radius: f32,
    cell_size: f32,
    origin: Vec2,
    cols: usize,
    rows: usize,
    heads: Vec<u32>,
    tails: Vec<u32>,
    next: Vec<u32>,
    touched: Vec<u32>,
    shards: [SparseDisp; SEPARATION_SHARDS],
    total: SparseDisp,
}

impl Default for SepScratch {
    fn default() -> Self {
        Self {
            max_radius: 0.65,
            cell_size: 0.0,
            origin: Vec2::ZERO,
            cols: 0,
            rows: 0,
            heads: Vec::new(),
            tails: Vec::new(),
            next: Vec::new(),
            touched: Vec::new(),
            shards: std::array::from_fn(|_| SparseDisp::default()),
            total: SparseDisp::default(),
        }
    }
}

impl SepScratch {
    fn configure(&mut self, nav: &NavGrid, max_radius: f32) {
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
            self.next.clear();
        }
    }

    fn reset_buckets(&mut self) {
        for &cell in &self.touched {
            self.heads[cell as usize] = SEP_CELL_EMPTY;
            self.tails[cell as usize] = SEP_CELL_EMPTY;
        }
        self.touched.clear();
    }

    #[inline]
    fn cell_of(&self, pos: Vec2) -> Option<u32> {
        if !pos.is_finite() || self.cols == 0 || self.rows == 0 {
            return None;
        }
        let fx = ((pos.x - self.origin.x) / self.cell_size).floor();
        let fz = ((pos.y - self.origin.y) / self.cell_size).floor();
        if !fx.is_finite() || !fz.is_finite() || fx < 0.0 || fz < 0.0 {
            return None;
        }
        let cx = fx as usize;
        let cz = fz as usize;
        if cx >= self.cols || cz >= self.rows {
            return None;
        }
        Some((cz * self.cols + cx) as u32)
    }
}

#[inline]
fn accumulate_pair(
    disp: &mut SparseDisp,
    identities: &[SimIdentity],
    poses: &[SimPose],
    i: usize,
    j: usize,
    strength: f32,
) {
    let ui = &identities[i];
    let uj = &identities[j];
    let min_dist = ui.radius.max(0.0) + uj.radius.max(0.0);
    if min_dist <= 0.0 {
        return;
    }
    let pi = Vec2::new(poses[i].pos.x, poses[i].pos.z);
    let pj = Vec2::new(poses[j].pos.x, poses[j].pos.z);
    let offset = pi - pj;
    let d2 = offset.length_squared();
    if !d2.is_finite() || d2 >= min_dist * min_dist {
        return;
    }
    let (dir, dist) = if d2 > 1e-12 {
        let d = d2.sqrt();
        (offset / d, d)
    } else {
        (Vec2::new(1.0, 0.0), 0.0)
    };
    let overlap = min_dist - dist;
    let mi = ui.radius.max(0.1).powi(2);
    let mj = uj.radius.max(0.1).powi(2);
    let inv = 1.0 / (mi + mj);
    let factor = overlap * SEPARATION_FACTOR * strength;
    disp.add(i, dir * (factor * mj * inv));
    disp.add(j, -dir * (factor * mi * inv));
}

#[allow(clippy::too_many_arguments)]
fn process_shard(
    cells: &[u32],
    heads: &[u32],
    next: &[u32],
    cols: usize,
    rows: usize,
    identities: &[SimIdentity],
    poses: &[SimPose],
    disp: &mut SparseDisp,
    strength: f32,
) {
    let cols_i = cols as i32;
    let rows_i = rows as i32;
    for &cell_raw in cells {
        let cell = cell_raw as usize;
        let head = heads[cell];
        if head == SEP_CELL_EMPTY {
            continue;
        }
        let cx = (cell_raw as i32) % cols_i;
        let cz = (cell_raw as i32) / cols_i;
        // 同格无序对。
        let mut i_raw = head;
        while i_raw != SEP_CELL_EMPTY {
            let i = i_raw as usize;
            let mut j_raw = next[i];
            while j_raw != SEP_CELL_EMPTY {
                let j = j_raw as usize;
                accumulate_pair(disp, identities, poses, i, j, strength);
                j_raw = next[j];
            }
            i_raw = next[i];
        }
        // 正向邻格：每个跨格无序对只从字典序较小格计算一次。
        for &(dx, dz) in &NEIGHBOR_DIRS {
            let nx = cx + dx;
            let nz = cz + dz;
            if nx < 0 || nz < 0 || nx >= cols_i || nz >= rows_i {
                continue;
            }
            let nhead = heads[(nz as usize) * cols + nx as usize];
            if nhead == SEP_CELL_EMPTY {
                continue;
            }
            let mut i_raw = head;
            while i_raw != SEP_CELL_EMPTY {
                let i = i_raw as usize;
                let mut j_raw = nhead;
                while j_raw != SEP_CELL_EMPTY {
                    let j = j_raw as usize;
                    accumulate_pair(disp, identities, poses, i, j, strength);
                    j_raw = next[j];
                }
                i_raw = next[i];
            }
        }
    }
}

/// Separation 阶段：独占系统读取连续 `SimIdentity`/`SimPose` 列切片，
/// 4 个固定逻辑分片在私有 TaskPool 并行计算，再按固定分片顺序归约并原位写回 `SimPose`。
pub fn separate_units(world: &mut World) {
    let started = Instant::now();
    let (dt, tick) = {
        let clock = world.resource::<SimClock>();
        (clock.dt, clock.tick)
    };
    if tick == 0 {
        world.resource_mut::<StageTimings>().separation_ms = 0.0;
        return;
    }
    if world.get_resource::<SimNav>().is_none() {
        world.resource_mut::<StageTimings>().separation_ms = 0.0;
        return;
    }
    let max_radius = world.resource::<SepScratch>().max_radius;
    world.resource_scope(|world, nav: Mut<SimNav>| {
        world.resource_scope(|world, pool: Mut<SimPool>| {
            world.resource_scope(|world, mut scratch: Mut<SepScratch>| {
                scratch.configure(&nav.grid, max_radius);
                scratch.reset_buckets();
                let mut read_query = world.query_filtered::<(&SimIdentity, &SimPose), ()>();
                let Ok(read_iter) = read_query.contiguous_iter(world) else {
                    return;
                };
                let tables: Vec<(&[SimIdentity], &[SimPose])> = read_iter.collect();
                let dense: usize = tables.iter().map(|(ids, _)| ids.len()).sum();
                if dense == 0 {
                    return;
                }
                debug_assert!(
                    tables.len() <= 1,
                    "Phase 1 separation expects a single hot table"
                );
                if scratch.next.len() < dense {
                    scratch.next.resize(dense, SEP_CELL_EMPTY);
                }
                let mut dense_base = 0usize;
                for (identities, poses) in &tables {
                    for i in 0..identities.len() {
                        let dense_idx = dense_base + i;
                        scratch.next[dense_idx] = SEP_CELL_EMPTY;
                        let p = Vec2::new(poses[i].pos.x, poses[i].pos.z);
                        let Some(cell) = scratch.cell_of(p) else {
                            continue;
                        };
                        let cell_idx = cell as usize;
                        let head = scratch.heads[cell_idx];
                        if head == SEP_CELL_EMPTY {
                            scratch.heads[cell_idx] = dense_idx as u32;
                            scratch.tails[cell_idx] = dense_idx as u32;
                            scratch.touched.push(cell);
                        } else {
                            let tail = scratch.tails[cell_idx] as usize;
                            scratch.next[tail] = dense_idx as u32;
                            scratch.tails[cell_idx] = dense_idx as u32;
                        }
                    }
                    dense_base += identities.len();
                }
                for shard in &mut scratch.shards {
                    shard.begin_tick(dense);
                }
                scratch.total.begin_tick(dense);
                let strength = 1.0_f32;
                let workers = pool.workers;
                let tbl_count = tables.len();
                let ids = if tbl_count == 1 { tables[0].0 } else { &[] };
                let poses = if tbl_count == 1 { tables[0].1 } else { &[] };
                let SepScratch {
                    heads,
                    next,
                    touched,
                    cols,
                    rows,
                    shards,
                    total,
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
                if tbl_count > 1 {
                    // 多热 Table 场景留待 Phase 2：当前骨架仅支持单热 Table。
                    return;
                }
                if workers <= 1 || touched_len < 64 {
                    for (cells, shard) in works {
                        process_shard(
                            cells, heads, next, *cols, *rows, ids, poses, shard, strength,
                        );
                    }
                } else {
                    pool.pool().scope(|scope| {
                        for (cells, shard) in works {
                            let heads = &*heads;
                            let next = &*next;
                            let cols = *cols;
                            let rows = *rows;
                            scope.spawn(async move {
                                process_shard(
                                    cells, heads, next, cols, rows, ids, poses, shard, strength,
                                );
                            });
                        }
                    });
                }
                // 固定分片 0..4 顺序归约，浮点累加顺序与 worker 数无关。
                for shard in shards.iter() {
                    for &idx in &shard.touched {
                        total.add(idx as usize, shard.values[idx as usize]);
                    }
                }
                total.touched.sort_unstable();
                let max_disp = SEP_MAX_SPEED * dt;
                let active_touched = &total.touched;
                let active_values = &total.values;
                drop(tables);
                let mut write_query = world.query_filtered::<&mut SimPose, ()>();
                let Ok(write_iter) = write_query.contiguous_iter_mut(world) else {
                    return;
                };
                let mut base = 0usize;
                for mut poses in write_iter {
                    let slice = poses.bypass_change_detection();
                    let len = slice.len();
                    if len == 0 {
                        continue;
                    }
                    let lo = active_touched.partition_point(|&i| (i as usize) < base);
                    let hi = active_touched.partition_point(|&i| (i as usize) < base + len);
                    for &raw in &active_touched[lo..hi] {
                        let dense_idx = raw as usize;
                        let i = dense_idx - base;
                        let mut disp = active_values[dense_idx];
                        let dist2 = disp.length_squared();
                        if dist2 > max_disp * max_disp && dist2 > 0.0 {
                            disp *= max_disp / dist2.sqrt();
                        }
                        slice[i].pos.x += disp.x;
                        slice[i].pos.z += disp.y;
                    }
                    base += len;
                }
            });
        });
    });
    world.resource_mut::<StageTimings>().separation_ms = started.elapsed().as_secs_f64() * 1000.0;
}

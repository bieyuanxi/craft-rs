//! Minimal deterministic separation kernel boundary for the PoC vertical slice.
//! It intentionally keeps the pure grid kernel separate from ECS components, matching
//! the hybrid architecture; Phase 1 will swap in the full production SepGrid kernel.

use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::Vec2;

use crate::components::{SimId, SimMoveStats, SimPose};
use crate::resources::{ParallelOptions, SimConfig, SimNav, StageDurations};

const SEP_CELL_EMPTY: u32 = u32::MAX;
const SEP_CELL_SEEN: u32 = u32::MAX - 1;
const SEPARATION_FACTOR: f32 = 0.5;
const SEP_MAX_SPEED: f32 = 4.0;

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

#[derive(Clone, Copy)]
pub(crate) struct SepUnitLite {
    pub entity: Entity,
    pub id: u32,
    pub pos: Vec2,
    pub radius: f32,
    pub mass: f32,
}

#[derive(Resource, Default)]
pub struct SepScratch {
    cell_size: f32,
    cols: usize,
    rows: usize,
    heads: Vec<u32>,
    next: Vec<u32>,
    touched: Vec<u32>,
    units: Vec<SepUnitLite>,
}

impl SepScratch {
    fn reset_geometry(&mut self, cols: usize, rows: usize, cell_size: f32) {
        if self.cols != cols || self.rows != rows || (self.cell_size - cell_size).abs() > 1e-6 {
            self.cols = cols;
            self.rows = rows;
            self.cell_size = cell_size;
            self.heads = vec![SEP_CELL_EMPTY; cols.saturating_mul(rows)];
            self.touched.clear();
        } else {
            for &cell in &self.touched {
                self.heads[cell as usize] = SEP_CELL_EMPTY;
            }
            self.touched.clear();
        }
    }
}

#[inline]
fn accumulate_pair(disp: &mut [Vec2], units: &[SepUnitLite], i: usize, j: usize, strength: f32) {
    let ui = &units[i];
    let uj = &units[j];
    let min_dist = ui.radius + uj.radius;
    if min_dist <= 0.0 {
        return;
    }
    let offset = ui.pos - uj.pos;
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
    let inv = 1.0 / (ui.mass + uj.mass);
    let factor = overlap * SEPARATION_FACTOR * strength;
    disp[i] += dir * (factor * uj.mass * inv);
    disp[j] -= dir * (factor * ui.mass * inv);
}

/// 固定逻辑分片数，与 v1 `SEP_DETERMINISTIC_SHARDS` 对齐；物理 worker 数只决定
/// 执行位置，不改变分片归属与归约顺序（因此 1/2/4/8 worker 逐位一致）。
const SEPARATION_SHARDS: usize = 4;

fn accumulate_shard(
    cells: &[u32],
    units: &[SepUnitLite],
    heads: &[u32],
    next: &[u32],
    cols: usize,
    rows: usize,
    strength: f32,
) -> Vec<Vec2> {
    let dense = units.len();
    let mut disp = vec![Vec2::ZERO; dense];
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
        let mut i_raw = head;
        while i_raw != SEP_CELL_EMPTY {
            let i = i_raw as usize;
            let mut j_raw = next[i];
            while j_raw != SEP_CELL_EMPTY {
                let j = j_raw as usize;
                accumulate_pair(&mut disp, units, i, j, strength);
                j_raw = next[j];
            }
            i_raw = next[i];
        }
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
                    accumulate_pair(&mut disp, units, i, j, strength);
                    j_raw = next[j];
                }
                i_raw = next[i];
            }
        }
    }
    disp
}

pub fn separate_units(
    mut units_query: Query<(Entity, &SimId, &mut SimPose, &SimMoveStats)>,
    mut scratch: ResMut<SepScratch>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<ParallelOptions>,
    mut stages: ResMut<StageDurations>,
) {
    let started = Instant::now();
    let scratch = &mut *scratch;
    scratch.units.clear();
    scratch.units.reserve(units_query.iter().len());
    for (entity, id, pose, stats) in units_query.iter_mut() {
        scratch.units.push(SepUnitLite {
            entity,
            id: id.0,
            pos: pose.pos,
            radius: stats.radius.max(0.0),
            mass: stats.mass.max(1e-4),
        });
    }
    let dense = scratch.units.len();
    if dense == 0 {
        stages.separation_ms = started.elapsed().as_secs_f32() * 1000.0;
        return;
    }
    scratch.units.sort_unstable_by_key(|u| u.id);

    let mut max_radius = 0.0f32;
    for u in &scratch.units {
        max_radius = max_radius.max(u.radius);
    }
    let cell_size = (max_radius + 0.05).max(0.5);
    let cols = ((nav.grid.width() as f32) / cell_size).ceil().max(1.0) as usize;
    let rows = ((nav.grid.depth() as f32) / cell_size).ceil().max(1.0) as usize;
    scratch.reset_geometry(cols, rows, cell_size);
    scratch.next.clear();
    scratch.next.resize(dense, SEP_CELL_EMPTY);

    let inv = 1.0 / cell_size;
    let max_cx = (cols - 1) as f32;
    let max_cz = (rows - 1) as f32;
    for (dense_idx, u) in scratch.units.iter().enumerate() {
        let fx = (u.pos.x * inv).floor();
        let fz = (u.pos.y * inv).floor();
        let cx = fx.clamp(0.0, max_cx) as usize;
        let cz = fz.clamp(0.0, max_cz) as usize;
        let cell = cz * cols + cx;
        if scratch.heads[cell] == SEP_CELL_EMPTY {
            scratch.heads[cell] = SEP_CELL_SEEN;
            scratch.touched.push(cell as u32);
        }
        scratch.next[dense_idx] = cell as u32;
    }
    for dense_idx in (0..dense).rev() {
        let cell = scratch.next[dense_idx] as usize;
        let old = scratch.heads[cell];
        scratch.next[dense_idx] = if old == SEP_CELL_SEEN {
            SEP_CELL_EMPTY
        } else {
            old
        };
        scratch.heads[cell] = dense_idx as u32;
    }

    let strength = 1.0;
    let touched_len = scratch.touched.len();
    let units_ref = &scratch.units;
    let heads_ref = &scratch.heads;
    let next_ref = &scratch.next;
    let touched_ref = &scratch.touched;
    let shard_bounds = |shard: usize| -> (usize, usize) {
        let start = touched_len * shard / SEPARATION_SHARDS;
        let end = touched_len * (shard + 1) / SEPARATION_SHARDS;
        (start, end)
    };
    let local_disps: Vec<(usize, Vec<Vec2>)> = if options.workers > 1 {
        bevy_tasks::ComputeTaskPool::get().scope(|scope| {
            for shard in 0..SEPARATION_SHARDS {
                let (start, end) = shard_bounds(shard);
                let cells = &touched_ref[start..end];
                scope.spawn(async move {
                    (
                        shard,
                        accumulate_shard(
                            cells, units_ref, heads_ref, next_ref, cols, rows, strength,
                        ),
                    )
                });
            }
        })
    } else {
        let mut out = Vec::with_capacity(SEPARATION_SHARDS);
        for shard in 0..SEPARATION_SHARDS {
            let (start, end) = shard_bounds(shard);
            out.push((
                shard,
                accumulate_shard(
                    &touched_ref[start..end],
                    units_ref,
                    heads_ref,
                    next_ref,
                    cols,
                    rows,
                    strength,
                ),
            ));
        }
        out
    };
    let mut disp = vec![Vec2::ZERO; dense];
    for (_, local) in local_disps {
        for (dst, src) in disp.iter_mut().zip(local) {
            *dst += src;
        }
    }

    let max_disp = SEP_MAX_SPEED / cfg.tick_hz.max(1) as f32;
    for (dense_idx, u) in scratch.units.iter().enumerate() {
        let mut d = disp[dense_idx];
        let len = d.length();
        if len.is_finite() && len > max_disp && len > 0.0 {
            d = d / len * max_disp;
        }
        if d.length_squared() <= 1e-12 {
            continue;
        }
        if let Ok((_, _, mut pose, _)) = units_query.get_mut(u.entity) {
            pose.pos = u.pos + d;
        }
    }
    stages.separation_ms = started.elapsed().as_secs_f32() * 1000.0;
}

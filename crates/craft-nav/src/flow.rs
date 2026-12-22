use std::cmp::Ordering;
use std::collections::BinaryHeap;

use craft_core::Vec2;

use crate::NavGrid;
use crate::grid::NEIGHBORS;

/// 流场代价定点缩放（正交步 1.0、对角步 √2，量化到 1/1000）。
const FLOW_COST_SCALE: f32 = 1000.0;
/// Dial 环桶上限；超出（极大 cell_size / 极小 cell_size / 超大网格）时回退浮点堆 Dijkstra。
const FLOW_DIAL_MAX_RING: f32 = 8192.0;
/// Dial 路径最大格数上限，避免 u64 代价溢出与超大内存分配。
const FLOW_DIAL_MAX_CELLS: usize = 4_000_000;

#[derive(Clone, Copy, Debug)]
struct HeapState {
    cost: f32,
    idx: usize,
}

impl PartialEq for HeapState {
    fn eq(&self, other: &Self) -> bool {
        self.cost.total_cmp(&other.cost) == Ordering::Equal && self.idx == other.idx
    }
}

impl Eq for HeapState {}

impl PartialOrd for HeapState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapState {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.idx.cmp(&self.idx))
    }
}

/// 以目标单元为源、基于 Dijkstra 波前的共享流场。
///
/// 语义：
/// - 8 邻域，移动代价为单元中心欧氏距离；对角移动同样禁止穿角。
/// - `dirs` 每单元为指向代价更低邻格的世界 XZ 单位方向；不可达/目标格为 `Vec2::ZERO`。
/// - `sample_world` 取所在单元方向；目标格/不可达/界外返回 `Vec2::ZERO`。
/// - 常用尺度使用 Dial 桶队列替代二叉堆（边权仅正交/对角两档），降低整图流场计算耗时；
///   极端 cell_size/超大网格回退浮点二叉堆 Dijkstra，保证距离精度与内存安全。
#[derive(Clone, Debug)]
pub struct FlowField {
    target_cell: (i32, i32),
    reachable: bool,
    width: usize,
    depth: usize,
    cell_size: f32,
    origin: Vec2,
    dirs: Vec<Vec2>,
    dists: Vec<f32>,
}

impl FlowField {
    pub fn compute(grid: &NavGrid, target: (i32, i32)) -> Self {
        let width = grid.width();
        let depth = grid.depth();
        let total = width.saturating_mul(depth);
        let mut dirs = vec![Vec2::ZERO; total];
        let mut dists = vec![f32::INFINITY; total];
        let cs = grid.cell_size();
        let origin = grid.origin();
        let reachable = grid.is_walkable(target.0, target.1);
        if !reachable {
            return Self {
                target_cell: target,
                reachable: false,
                width,
                depth,
                cell_size: cs,
                origin,
                dirs,
                dists,
            };
        }
        let Some(tidx) = grid.index_of(target.0, target.1) else {
            return Self {
                target_cell: target,
                reachable: false,
                width,
                depth,
                cell_size: cs,
                origin,
                dirs,
                dists,
            };
        };
        dists[tidx] = 0.0;
        let orth_f = cs * FLOW_COST_SCALE;
        let diag_f = cs * std::f32::consts::SQRT_2 * FLOW_COST_SCALE;
        if total > FLOW_DIAL_MAX_CELLS
            || total > u32::MAX as usize
            || orth_f < 1.0
            || diag_f > FLOW_DIAL_MAX_RING
        {
            compute_dijkstra(grid, width, depth, tidx, &mut dirs, &mut dists);
        } else {
            let step_orth = orth_f.round().max(1.0) as u32;
            let step_diag = diag_f.round().max(1.0) as u32;
            let cost_bound = (total as u64).saturating_mul(u64::from(step_diag));
            if cost_bound < u64::from(u32::MAX) {
                compute_dial_fast(
                    grid,
                    width,
                    depth,
                    tidx,
                    step_orth,
                    step_diag,
                    &mut dirs,
                    &mut dists,
                );
            } else {
                compute_dial(
                    grid,
                    width,
                    depth,
                    tidx,
                    step_orth,
                    step_diag,
                    &mut dirs,
                    &mut dists,
                );
            }
        }
        Self {
            target_cell: target,
            reachable: true,
            width,
            depth,
            cell_size: cs,
            origin,
            dirs,
            dists,
        }
    }

    pub fn target_cell(&self) -> (i32, i32) {
        self.target_cell
    }

    pub fn is_reachable(&self) -> bool {
        self.reachable
    }

    pub fn dir_at_cell(&self, cx: i32, cz: i32) -> Vec2 {
        if !self.reachable || self.width == 0 || self.depth == 0 {
            return Vec2::ZERO;
        }
        if cx < 0 || cz < 0 || cx as usize >= self.width || cz as usize >= self.depth {
            return Vec2::ZERO;
        }
        self.dirs[cz as usize * self.width + cx as usize]
    }

    pub fn distance_at_cell(&self, cx: i32, cz: i32) -> f32 {
        if cx < 0 || cz < 0 || self.width == 0 || self.depth == 0 {
            return f32::INFINITY;
        }
        let x = cx as usize;
        let z = cz as usize;
        if x >= self.width || z >= self.depth {
            return f32::INFINITY;
        }
        self.dists[z * self.width + x]
    }

    pub fn sample_world(&self, pos: Vec2) -> Vec2 {
        if !self.reachable || !pos.is_finite() || self.width == 0 || self.depth == 0 {
            return Vec2::ZERO;
        }
        let fx = ((pos.x - self.origin.x) / self.cell_size).floor();
        let fz = ((pos.y - self.origin.y) / self.cell_size).floor();
        if !fx.is_finite() || !fz.is_finite() || fx < 0.0 || fz < 0.0 {
            return Vec2::ZERO;
        }
        if fx as f64 >= self.width as f64 || fz as f64 >= self.depth as f64 {
            return Vec2::ZERO;
        }
        let idx = fz as usize * self.width + fx as usize;
        let d = self.dirs[idx];
        if d.is_finite() { d } else { Vec2::ZERO }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn distances(&self) -> &[f32] {
        &self.dists
    }
}

/// 常用尺度的快速 Dial 环桶 Dijkstra：与 `compute_dial` 逐位一致。
///
/// 优化点（不改变松弛顺序/结果）：
/// - 常规地图最大路径代价可装入 u32，使用 `u32` 距离数组减半内存访问；
/// - 高度表转为紧凑 `f32`（不可通行用 NaN），避免 `Option<f32>` 判别与填充；
/// - 内部格直接使用预计算线性偏移/方向常量，跳过逐邻格边界判断与坐标乘法。
#[allow(clippy::too_many_arguments)]
fn compute_dial_fast(
    grid: &NavGrid,
    width: usize,
    depth: usize,
    tidx: usize,
    step_orth: u32,
    step_diag: u32,
    dirs: &mut [Vec2],
    dists: &mut [f32],
) {
    let total = width.saturating_mul(depth);
    let raw_heights = grid.heights_raw();
    let mut heights = Vec::with_capacity(total);
    heights.extend(raw_heights.iter().map(|h| h.unwrap_or(f32::NAN)));
    let w_i = width as i32;
    let d_i = depth as i32;
    let w = width as isize;
    let max_step = grid.max_step() + 1e-5;
    let diag_dir = std::f32::consts::FRAC_1_SQRT_2;
    let steps = [
        step_diag, step_orth, step_diag, step_orth, step_orth, step_diag, step_orth, step_diag,
    ];
    let neighbor_offsets: [isize; 8] = [
        -w - 1,
        -w,
        -w + 1,
        -1,
        1,
        w - 1,
        w,
        w + 1,
    ];
    let dxs: [isize; 8] = [-1, 0, 1, -1, 1, -1, 0, 1];
    let dz_offsets: [isize; 8] = [-w, -w, -w, 0, 0, w, w, w];
    let diagonals: [bool; 8] = [true, false, true, false, false, true, false, true];
    let dir_values: [Vec2; 8] = [
        Vec2::new(diag_dir, diag_dir),
        Vec2::new(0.0, 1.0),
        Vec2::new(-diag_dir, diag_dir),
        Vec2::new(1.0, 0.0),
        Vec2::new(-1.0, 0.0),
        Vec2::new(diag_dir, -diag_dir),
        Vec2::new(0.0, -1.0),
        Vec2::new(-diag_dir, -diag_dir),
    ];
    let ring_size = step_diag as usize + 1;
    let mut buckets: Vec<Vec<u32>> = (0..ring_size).map(|_| Vec::new()).collect();
    let mut dist_int = vec![u32::MAX; total];
    dist_int[tidx] = 0;
    buckets[0].push(tidx as u32);
    let mut pending = 1usize;
    let mut cur: u32 = 0;
    while pending > 0 {
        let mut bucket_idx = (cur as usize) % ring_size;
        while buckets[bucket_idx].is_empty() {
            cur = cur.wrapping_add(1);
            bucket_idx = (cur as usize) % ring_size;
        }
        let Some(raw_idx) = buckets[bucket_idx].pop() else {
            continue;
        };
        pending -= 1;
        let idx = raw_idx as usize;
        if idx >= total || dist_int[idx] != cur {
            continue;
        }
        let cx = (idx % width) as i32;
        let cz = (idx / width) as i32;
        let from_h = heights[idx];
        if from_h.is_nan() {
            continue;
        }
        if cx > 0 && cx + 1 < w_i && cz > 0 && cz + 1 < d_i {
            let idx_i = idx as isize;
            for k in 0..8 {
                let nidx = (idx_i + neighbor_offsets[k]) as usize;
                let to_h = heights[nidx];
                if to_h.is_nan() || (to_h - from_h).abs() > max_step {
                    continue;
                }
                if diagonals[k] {
                    let h_x = heights[(idx_i + dxs[k]) as usize];
                    if h_x.is_nan() || (h_x - from_h).abs() > max_step {
                        continue;
                    }
                    let h_z = heights[(idx_i + dz_offsets[k]) as usize];
                    if h_z.is_nan() || (h_z - from_h).abs() > max_step {
                        continue;
                    }
                }
                let nd = cur + steps[k];
                if nd < dist_int[nidx] {
                    dist_int[nidx] = nd;
                    dirs[nidx] = dir_values[k];
                    buckets[(nd as usize) % ring_size].push(nidx as u32);
                    pending += 1;
                }
            }
        } else {
            for k in 0..8 {
                let nx = cx + dxs[k] as i32;
                let nz = cz + (dz_offsets[k] / w) as i32;
                if nx < 0 || nz < 0 || nx >= w_i || nz >= d_i {
                    continue;
                }
                let nidx = nz as usize * width + nx as usize;
                let to_h = heights[nidx];
                if to_h.is_nan() || (to_h - from_h).abs() > max_step {
                    continue;
                }
                if diagonals[k] {
                    let h_x = heights[cz as usize * width + nx as usize];
                    if h_x.is_nan() || (h_x - from_h).abs() > max_step {
                        continue;
                    }
                    let h_z = heights[nz as usize * width + cx as usize];
                    if h_z.is_nan() || (h_z - from_h).abs() > max_step {
                        continue;
                    }
                }
                let nd = cur + steps[k];
                if nd < dist_int[nidx] {
                    dist_int[nidx] = nd;
                    dirs[nidx] = dir_values[k];
                    buckets[(nd as usize) % ring_size].push(nidx as u32);
                    pending += 1;
                }
            }
        }
    }
    for (out, &cost) in dists.iter_mut().zip(dist_int.iter()) {
        if cost != u32::MAX {
            *out = cost as f32 / FLOW_COST_SCALE;
        }
    }
}

/// 常用尺度：Dial 环桶 Dijkstra（代价定点量化，u64 距离避免溢出）。
#[allow(clippy::too_many_arguments)]
fn compute_dial(
    grid: &NavGrid,
    width: usize,
    depth: usize,
    tidx: usize,
    step_orth: u32,
    step_diag: u32,
    dirs: &mut [Vec2],
    dists: &mut [f32],
) {
    let total = width.saturating_mul(depth);
    let heights = grid.heights_raw();
    let w_i = width as i32;
    let d_i = depth as i32;
    let max_step = grid.max_step() + 1e-5;
    let diag_dir = std::f32::consts::FRAC_1_SQRT_2;
    // 边权只有两档且满足三角不等式，Dial 环桶大小取最大边权 + 1 即可避免覆盖未处理槽位。
    let ring_size = step_diag as usize + 1;
    let mut buckets: Vec<Vec<u32>> = (0..ring_size).map(|_| Vec::new()).collect();
    let mut dist_int = vec![u64::MAX; total];
    dist_int[tidx] = 0;
    buckets[0].push(tidx as u32);
    let mut pending = 1usize;
    let mut cur: u64 = 0;
    while pending > 0 {
        let mut bucket_idx = (cur as usize) % ring_size;
        while buckets[bucket_idx].is_empty() {
            cur = cur.saturating_add(1);
            bucket_idx = (cur as usize) % ring_size;
        }
        let Some(raw_idx) = buckets[bucket_idx].pop() else {
            continue;
        };
        pending -= 1;
        let idx = raw_idx as usize;
        if idx >= total || dist_int[idx] != cur {
            continue;
        }
        let cx = (idx % width) as i32;
        let cz = (idx / width) as i32;
        let Some(from_h) = heights[idx] else {
            continue;
        };
        for &(dx, dz) in &NEIGHBORS {
            let nx = cx + dx;
            let nz = cz + dz;
            if nx < 0 || nz < 0 || nx >= w_i || nz >= d_i {
                continue;
            }
            let nidx = nz as usize * width + nx as usize;
            let Some(to_h) = heights[nidx] else {
                continue;
            };
            if (to_h - from_h).abs() > max_step {
                continue;
            }
            let diagonal = dx != 0 && dz != 0;
            if diagonal {
                // 对角移动禁止穿角：两条正交邻格也必须与当前格可通行。
                let h_x = match heights[cz as usize * width + nx as usize] {
                    Some(h) => h,
                    None => continue,
                };
                if (h_x - from_h).abs() > max_step {
                    continue;
                }
                let h_z = match heights[nz as usize * width + cx as usize] {
                    Some(h) => h,
                    None => continue,
                };
                if (h_z - from_h).abs() > max_step {
                    continue;
                }
            }
            let step = if diagonal { step_diag } else { step_orth } as u64;
            let nd = cur.saturating_add(step);
            if nd < dist_int[nidx] {
                dist_int[nidx] = nd;
                dirs[nidx] = if diagonal {
                    Vec2::new(-diag_dir * dx as f32, -diag_dir * dz as f32)
                } else if dx != 0 {
                    Vec2::new(-dx as f32, 0.0)
                } else {
                    Vec2::new(0.0, -dz as f32)
                };
                buckets[(nd as usize) % ring_size].push(nidx as u32);
                pending += 1;
            }
        }
    }
    for (out, &cost) in dists.iter_mut().zip(dist_int.iter()) {
        if cost != u64::MAX {
            *out = cost as f32 / FLOW_COST_SCALE;
        }
    }
}

/// 极端尺度回退：浮点二叉堆 Dijkstra（与 M1 原始实现一致，保证距离精度）。
fn compute_dijkstra(
    grid: &NavGrid,
    width: usize,
    depth: usize,
    tidx: usize,
    dirs: &mut [Vec2],
    dists: &mut [f32],
) {
    let heights = grid.heights_raw();
    let w_i = width as i32;
    let d_i = depth as i32;
    let cs = grid.cell_size();
    let max_step = grid.max_step() + 1e-5;
    let step_orth = cs;
    let step_diag = cs * std::f32::consts::SQRT_2;
    let diag_dir = std::f32::consts::FRAC_1_SQRT_2;
    let mut heap = BinaryHeap::new();
    heap.push(HeapState {
        cost: 0.0,
        idx: tidx,
    });
    while let Some(state) = heap.pop() {
        if state.cost > dists[state.idx] {
            continue;
        }
        let cx = (state.idx % width) as i32;
        let cz = (state.idx / width) as i32;
        let Some(from_h) = heights[state.idx] else {
            continue;
        };
        for &(dx, dz) in &NEIGHBORS {
            let nx = cx + dx;
            let nz = cz + dz;
            if nx < 0 || nz < 0 || nx >= w_i || nz >= d_i {
                continue;
            }
            let nidx = nz as usize * width + nx as usize;
            let Some(to_h) = heights[nidx] else {
                continue;
            };
            if (to_h - from_h).abs() > max_step {
                continue;
            }
            let diagonal = dx != 0 && dz != 0;
            if diagonal {
                let h_x = match heights[cz as usize * width + nx as usize] {
                    Some(h) => h,
                    None => continue,
                };
                if (h_x - from_h).abs() > max_step {
                    continue;
                }
                let h_z = match heights[nz as usize * width + cx as usize] {
                    Some(h) => h,
                    None => continue,
                };
                if (h_z - from_h).abs() > max_step {
                    continue;
                }
            }
            let step = if diagonal { step_diag } else { step_orth };
            let nd = state.cost + step;
            if nd < dists[nidx] {
                dists[nidx] = nd;
                dirs[nidx] = if diagonal {
                    Vec2::new(-diag_dir * dx as f32, -diag_dir * dz as f32)
                } else if dx != 0 {
                    Vec2::new(-dx as f32, 0.0)
                } else {
                    Vec2::new(0.0, -dz as f32)
                };
                heap.push(HeapState {
                    cost: nd,
                    idx: nidx,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_grid(size: usize, cell_size: f32) -> NavGrid {
        NavGrid::from_surface_heights(
            size,
            size,
            cell_size,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); size * size],
        )
    }

    #[test]
    fn dial_flow_field_computes_expected_distance_and_direction() {
        let grid = flat_grid(6, 1.0);
        let field = FlowField::compute(&grid, (5, 5));
        assert!(field.is_reachable());
        let dir = field.dir_at_cell(0, 0);
        assert!(dir.x > 0.6 && dir.y > 0.6, "diagonal direction: {dir:?}");
        let dist = field.distance_at_cell(0, 0);
        let expected = 5.0 * std::f32::consts::SQRT_2;
        assert!(
            (dist - expected).abs() < 0.02,
            "dist={dist}, expected={expected}"
        );
        // 目标格方向为零，界外安全返回零/无穷。
        assert_eq!(field.dir_at_cell(5, 5), Vec2::ZERO);
        assert_eq!(field.dir_at_cell(-1, 0), Vec2::ZERO);
        assert!(field.distance_at_cell(-1, 0).is_infinite());
    }

    #[test]
    fn extreme_cell_size_falls_back_without_huge_bucket_allocation() {
        // cell_size 过大导致 Dial 环桶超限，必须走浮点二叉堆回退且距离正确。
        let grid = flat_grid(4, 10_000.0);
        let field = FlowField::compute(&grid, (3, 3));
        assert!(field.is_reachable());
        let dist = field.distance_at_cell(0, 0);
        let expected = 3.0 * 10_000.0 * std::f32::consts::SQRT_2;
        assert!(
            (dist - expected).abs() < expected * 1e-3,
            "fallback dist={dist}, expected={expected}"
        );
    }

    #[test]
    fn fast_and_legacy_dial_flow_fields_are_bitwise_identical() {
        let width = 17usize;
        let depth = 11usize;
        let mut heights = Vec::with_capacity(width * depth);
        for z in 0..depth {
            for x in 0..width {
                let blocked = (x * 7 + z * 11) % 23 == 0 || (x == 8 && z != 3 && z != 4);
                let h = 1.0 + ((x * 3 + z * 5) % 4) as f32 * 0.5;
                heights.push(if blocked { None } else { Some(h) });
            }
        }
        let grid = NavGrid::from_surface_heights(width, depth, 1.0, Vec2::ZERO, 1.0, heights);
        for target in [(0, 0), (8, 2), (16, 10), (5, 7)] {
            let tidx = grid.index_of(target.0, target.1).expect("target index");
            let total = width * depth;
            let mut dirs_fast = vec![Vec2::ZERO; total];
            let mut dists_fast = vec![f32::INFINITY; total];
            compute_dial_fast(
                &grid,
                width,
                depth,
                tidx,
                1000,
                1414,
                &mut dirs_fast,
                &mut dists_fast,
            );
            let mut dirs_legacy = vec![Vec2::ZERO; total];
            let mut dists_legacy = vec![f32::INFINITY; total];
            compute_dial(
                &grid,
                width,
                depth,
                tidx,
                1000,
                1414,
                &mut dirs_legacy,
                &mut dists_legacy,
            );
            for i in 0..total {
                assert_eq!(
                    dirs_fast[i].to_array().map(f32::to_bits),
                    dirs_legacy[i].to_array().map(f32::to_bits),
                    "dir mismatch target={target:?} idx={i}"
                );
                assert_eq!(
                    dists_fast[i].to_bits(),
                    dists_legacy[i].to_bits(),
                    "dist mismatch target={target:?} idx={i}"
                );
            }
        }
    }
}

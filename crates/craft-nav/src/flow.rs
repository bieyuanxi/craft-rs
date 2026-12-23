use std::cell::RefCell;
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
#[derive(Default)]
struct DialScratch {
    edge_masks: Vec<u8>,
    dist_int: Vec<u32>,
    dir_codes: Vec<u8>,
    buckets: Vec<Vec<u32>>,
}

std::thread_local! {
    static DIAL_SCRATCH: RefCell<DialScratch> = RefCell::new(DialScratch::default());
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn write_flow_outputs(
    width: usize,
    depth: usize,
    p_width: usize,
    dist_int: &[u32],
    dir_codes: &[u8],
    dir_values: &[Vec2; 8],
    dirs: &mut [Vec2],
    dists: &mut [f32],
) {
    for z in 0..depth {
        let p_row = (z + 1) * p_width + 1;
        let out_row = z * width;
        for x in 0..width {
            let pid = p_row + x;
            let cost = dist_int[pid];
            if cost != u32::MAX {
                dists[out_row + x] = cost as f32 / FLOW_COST_SCALE;
                let code = dir_codes[pid];
                if code != 0 {
                    dirs[out_row + x] = dir_values[(code - 1) as usize];
                }
            }
        }
    }
}

#[inline]
fn dir_values() -> [Vec2; 8] {
    let diag_dir = std::f32::consts::FRAC_1_SQRT_2;
    [
        Vec2::new(diag_dir, diag_dir),
        Vec2::new(0.0, 1.0),
        Vec2::new(-diag_dir, diag_dir),
        Vec2::new(1.0, 0.0),
        Vec2::new(-1.0, 0.0),
        Vec2::new(diag_dir, -diag_dir),
        Vec2::new(0.0, -1.0),
        Vec2::new(-diag_dir, -diag_dir),
    ]
}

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
    DIAL_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            compute_dial_fast_with(
                grid,
                width,
                depth,
                tidx,
                step_orth,
                step_diag,
                dirs,
                dists,
                &mut scratch,
            );
        } else {
            let mut scratch = DialScratch::default();
            compute_dial_fast_with(
                grid,
                width,
                depth,
                tidx,
                step_orth,
                step_diag,
                dirs,
                dists,
                &mut scratch,
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn compute_dial_fast_with(
    grid: &NavGrid,
    width: usize,
    depth: usize,
    tidx: usize,
    step_orth: u32,
    step_diag: u32,
    dirs: &mut [Vec2],
    dists: &mut [f32],
    scratch: &mut DialScratch,
) {
    if grid.all_edges_walkable() {
        compute_dial_fast_flat(scratch, width, depth, tidx, step_orth, step_diag, dirs, dists);
    } else {
        compute_dial_fast_masked(
            scratch,
            grid.edge_masks_raw(),
            width,
            depth,
            tidx,
            step_orth,
            step_diag,
            dirs,
            dists,
        );
    }
}

/// 全 8 邻域均可通行地图专用 Dial：无高度表读取、无坡度/拐角检查与高度打包。
/// 不可通行边界通过 `dist_int` 边界哨兵 0 阻止进入。
#[allow(clippy::too_many_arguments)]
fn compute_dial_fast_flat(
    scratch: &mut DialScratch,
    width: usize,
    depth: usize,
    tidx: usize,
    step_orth: u32,
    step_diag: u32,
    dirs: &mut [Vec2],
    dists: &mut [f32],
) {
    let p_width = width + 2;
    let p_depth = depth + 2;
    let ptotal = p_width * p_depth;
    let DialScratch {
        dist_int,
        dir_codes,
        buckets,
        ..
    } = scratch;
    let steps = [
        step_diag, step_orth, step_diag, step_orth, step_orth, step_diag, step_orth, step_diag,
    ];
    let ps = p_width as isize;
    let neighbor_offsets: [isize; 8] = [
        -ps - 1,
        -ps,
        -ps + 1,
        -1,
        1,
        ps - 1,
        ps,
        ps + 1,
    ];
    let dir_values = dir_values();
    let ring_size = step_diag as usize + 1;
    if buckets.len() < ring_size {
        buckets.resize_with(ring_size, Vec::new);
    }
    for bucket in buckets.iter_mut().take(ring_size) {
        bucket.clear();
    }
    dist_int.clear();
    dist_int.resize(ptotal, u32::MAX);
    // 边界哨兵距离 0：任意松弛代价均不小于 1，无法写入边界格。
    let last_row = (p_depth - 1) * p_width;
    for x in 0..p_width {
        dist_int[x] = 0;
        dist_int[last_row + x] = 0;
    }
    for z in 0..p_depth {
        dist_int[z * p_width] = 0;
        dist_int[z * p_width + p_width - 1] = 0;
    }
    if dir_codes.len() < ptotal {
        dir_codes.resize(ptotal, 0);
    }
    let tz = tidx / width;
    let tx = tidx % width;
    let p_tidx = (tz + 1) * p_width + tx + 1;
    dist_int[p_tidx] = 0;
    dir_codes[p_tidx] = 0;
    buckets[0].push(p_tidx as u32);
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
        if idx >= ptotal || dist_int[idx] != cur {
            continue;
        }
        let idx_i = idx as isize;
        for k in 0..8 {
            let nidx = (idx_i + neighbor_offsets[k]) as usize;
            let nd = cur + steps[k];
            if nd < dist_int[nidx] {
                dist_int[nidx] = nd;
                dir_codes[nidx] = (k as u8) + 1;
                buckets[(nd as usize) % ring_size].push(nidx as u32);
                pending += 1;
            }
        }
    }
    write_flow_outputs(
        width, depth, p_width, dist_int, dir_codes, &dir_values, dirs, dists,
    );
}

/// 通用高度/障碍地图 Dial：使用 NavGrid 缓存的 8 邻域可通行位图，避免每格重复读高度与拐角检查。
#[allow(clippy::too_many_arguments)]
fn compute_dial_fast_masked(
    scratch: &mut DialScratch,
    raw_masks: &[u8],
    width: usize,
    depth: usize,
    tidx: usize,
    step_orth: u32,
    step_diag: u32,
    dirs: &mut [Vec2],
    dists: &mut [f32],
) {
    let p_width = width + 2;
    let p_depth = depth + 2;
    let ptotal = p_width * p_depth;
    let DialScratch {
        edge_masks,
        dist_int,
        dir_codes,
        buckets,
    } = scratch;
    // 1 格不可通行边界（mask=0）包裹地图：所有格邻域均可用固定线性偏移访问，
    // 越界方向由边界 0 位图自然拒绝。
    edge_masks.clear();
    edge_masks.resize(ptotal, 0);
    for z in 0..depth {
        let src = &raw_masks[z * width..(z + 1) * width];
        let dst_start = (z + 1) * p_width + 1;
        edge_masks[dst_start..dst_start + width].copy_from_slice(src);
    }
    let steps = [
        step_diag, step_orth, step_diag, step_orth, step_orth, step_diag, step_orth, step_diag,
    ];
    let ps = p_width as isize;
    let neighbor_offsets: [isize; 8] = [
        -ps - 1,
        -ps,
        -ps + 1,
        -1,
        1,
        ps - 1,
        ps,
        ps + 1,
    ];
    let dir_values = dir_values();
    let ring_size = step_diag as usize + 1;
    if buckets.len() < ring_size {
        buckets.resize_with(ring_size, Vec::new);
    }
    for bucket in buckets.iter_mut().take(ring_size) {
        bucket.clear();
    }
    dist_int.clear();
    dist_int.resize(ptotal, u32::MAX);
    if dir_codes.len() < ptotal {
        dir_codes.resize(ptotal, 0);
    }
    let tz = tidx / width;
    let tx = tidx % width;
    let p_tidx = (tz + 1) * p_width + tx + 1;
    dist_int[p_tidx] = 0;
    dir_codes[p_tidx] = 0;
    buckets[0].push(p_tidx as u32);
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
        if idx >= ptotal || dist_int[idx] != cur {
            continue;
        }
        let mask = edge_masks[idx];
        if mask == 0 {
            continue;
        }
        let idx_i = idx as isize;
        for k in 0..8 {
            if mask & (1u8 << k) == 0 {
                continue;
            }
            let nidx = (idx_i + neighbor_offsets[k]) as usize;
            let nd = cur + steps[k];
            if nd < dist_int[nidx] {
                dist_int[nidx] = nd;
                dir_codes[nidx] = (k as u8) + 1;
                buckets[(nd as usize) % ring_size].push(nidx as u32);
                pending += 1;
            }
        }
    }
    write_flow_outputs(
        width, depth, p_width, dist_int, dir_codes, &dir_values, dirs, dists,
    );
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

    #[test]
    fn fast_flat_dial_matches_legacy_and_becomes_general_after_edit() {
        let width = 19usize;
        let depth = 13usize;
        let heights = vec![Some(2.5); width * depth];
        let mut grid = NavGrid::from_surface_heights(width, depth, 1.0, Vec2::ZERO, 1.0, heights);
        assert!(grid.all_edges_walkable());
        for target in [(0, 0), (9, 6), (18, 12)] {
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
                    "flat dir mismatch target={target:?} idx={i}"
                );
                assert_eq!(
                    dists_fast[i].to_bits(),
                    dists_legacy[i].to_bits(),
                    "flat dist mismatch target={target:?} idx={i}"
                );
            }
        }
        // 修改任一单元高度后应保守退出 flat 快路径并保持结果一致。
        grid.set_surface(3, 4, Some(4.0));
        assert!(!grid.all_edges_walkable());
        let tidx = grid.index_of(5, 5).unwrap();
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
                dirs_legacy[i].to_array().map(f32::to_bits)
            );
            assert_eq!(dists_fast[i].to_bits(), dists_legacy[i].to_bits());
        }
    }

    #[test]
    fn masked_dial_matches_legacy_after_incremental_nav_edits() {
        let width = 13usize;
        let depth = 9usize;
        let mut heights = Vec::with_capacity(width * depth);
        for z in 0..depth {
            for x in 0..width {
                let h = 1.0 + ((x * 3 + z * 2) % 4) as f32 * 0.75;
                heights.push(if (x + z) % 11 == 0 { None } else { Some(h) });
            }
        }
        let mut grid = NavGrid::from_surface_heights(width, depth, 1.0, Vec2::ZERO, 1.5, heights);
        let edits: [(i32, i32, Option<f32>); 8] = [
            (3, 4, None),
            (4, 4, Some(3.5)),
            (2, 3, Some(-2.0)),
            (0, 0, None),
            (12, 8, Some(1.0)),
            (6, 5, Some(7.0)),
            (10, 2, Some(1.25)),
            (5, 7, None),
        ];
        for (cx, cz, height) in edits {
            grid.set_surface(cx, cz, height);
            for target in [(0, 0), (6, 4), (12, 8), (9, 1)] {
                let Some(tidx) = grid.index_of(target.0, target.1) else { continue; };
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
                        "edit=({cx},{cz},{height:?}) target={target:?} idx={i}"
                    );
                    assert_eq!(
                        dists_fast[i].to_bits(),
                        dists_legacy[i].to_bits(),
                        "edit=({cx},{cz},{height:?}) target={target:?} idx={i}"
                    );
                }
            }
        }
    }
}

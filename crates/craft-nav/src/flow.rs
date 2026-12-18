use std::cmp::Ordering;
use std::collections::BinaryHeap;

use craft_core::Vec2;

use crate::NavGrid;
use crate::grid::NEIGHBORS;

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
        let mut heap = BinaryHeap::new();
        heap.push(HeapState {
            cost: 0.0,
            idx: tidx,
        });
        let heights = grid.heights_raw();
        let w_i = width as i32;
        let d_i = depth as i32;
        let max_step = grid.max_step() + 1e-5;
        let step_orth = cs;
        let step_diag = cs * std::f32::consts::SQRT_2;
        let diag_dir = std::f32::consts::FRAC_1_SQRT_2;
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
                let step = if diagonal { step_diag } else { step_orth };
                let nd = state.cost + step;
                if nd < dists[nidx] {
                    dists[nidx] = nd;
                    dirs[nidx] = if diagonal {
                        Vec2::new(
                            -diag_dir * dx as f32,
                            -diag_dir * dz as f32,
                        )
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

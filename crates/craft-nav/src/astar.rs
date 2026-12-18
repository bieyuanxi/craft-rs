use std::cmp::Ordering;
use std::collections::BinaryHeap;

use craft_core::Vec2;

use crate::NavGrid;
use crate::grid::{NEIGHBORS, step_len};

/// 世界空间路径点（单元中心，含起点与终点单元中心）。
#[derive(Clone, Debug, PartialEq)]
pub struct NavPath {
    pub waypoints: Vec<Vec2>,
}

#[derive(Clone, Copy, Debug)]
struct AStarState {
    f: f32,
    g: f32,
    idx: usize,
}

impl PartialEq for AStarState {
    fn eq(&self, other: &Self) -> bool {
        self.f.total_cmp(&other.f) == Ordering::Equal
            && self.g.total_cmp(&other.g) == Ordering::Equal
            && self.idx == other.idx
    }
}

impl Eq for AStarState {}

impl PartialOrd for AStarState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AStarState {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f
            .total_cmp(&self.f)
            .then_with(|| other.g.total_cmp(&self.g))
            .then_with(|| other.idx.cmp(&self.idx))
    }
}

#[inline]
pub(crate) fn octile_heuristic(a: (i32, i32), b: (i32, i32), cell_size: f32) -> f32 {
    let dx = (a.0 - b.0).abs() as f32;
    let dz = (a.1 - b.1).abs() as f32;
    let (hi, lo) = if dx > dz { (dx, dz) } else { (dz, dx) };
    (hi + (std::f32::consts::SQRT_2 - 1.0) * lo) * cell_size
}

/// 确定性 8 邻域 A*。`rect` 为可选限制区域 `(min_x, min_z, max_x_excl, max_z_excl)`。
/// 返回从 start 到 goal 的单元序列（含两端）。
pub(crate) fn astar_cells_in_rect(
    grid: &NavGrid,
    start: (i32, i32),
    goal: (i32, i32),
    rect: Option<(i32, i32, i32, i32)>,
) -> Option<Vec<(i32, i32)>> {
    let (min_x, min_z, max_x, max_z) =
        rect.unwrap_or((0, 0, grid.width() as i32, grid.depth() as i32));
    if max_x <= min_x || max_z <= min_z {
        return None;
    }
    let lw = (max_x - min_x) as usize;
    let lh = (max_z - min_z) as usize;
    let total = lw * lh;
    let in_rect = |c: (i32, i32)| c.0 >= min_x && c.0 < max_x && c.1 >= min_z && c.1 < max_z;
    if !in_rect(start) || !in_rect(goal) {
        return None;
    }
    if !grid.is_walkable(start.0, start.1) || !grid.is_walkable(goal.0, goal.1) {
        return None;
    }
    if start == goal {
        return Some(vec![start]);
    }
    let to_local = |c: (i32, i32)| ((c.1 - min_z) as usize) * lw + (c.0 - min_x) as usize;
    let from_local = |idx: usize| -> (i32, i32) {
        let x = idx % lw;
        let z = idx / lw;
        (min_x + x as i32, min_z + z as i32)
    };
    let cs = grid.cell_size();
    let mut g = vec![f32::INFINITY; total];
    let mut came = vec![usize::MAX; total];
    let s_idx = to_local(start);
    let g_idx = to_local(goal);
    g[s_idx] = 0.0;
    let mut heap = BinaryHeap::new();
    heap.push(AStarState {
        f: octile_heuristic(start, goal, cs),
        g: 0.0,
        idx: s_idx,
    });
    while let Some(state) = heap.pop() {
        if state.g > g[state.idx] {
            continue;
        }
        if state.idx == g_idx {
            let mut cells = Vec::new();
            let mut cur = g_idx;
            loop {
                cells.push(from_local(cur));
                if cur == s_idx {
                    break;
                }
                let prev = came[cur];
                if prev == usize::MAX {
                    return None;
                }
                cur = prev;
            }
            cells.reverse();
            return Some(cells);
        }
        let cur = from_local(state.idx);
        for &(dx, dz) in &NEIGHBORS {
            let nb = (cur.0 + dx, cur.1 + dz);
            if !in_rect(nb) || !grid.can_step(cur, nb) {
                continue;
            }
            let nidx = to_local(nb);
            let ng = state.g + cs * step_len(dx, dz);
            if ng < g[nidx] {
                g[nidx] = ng;
                came[nidx] = state.idx;
                let f = ng + octile_heuristic(nb, goal, cs);
                heap.push(AStarState {
                    f,
                    g: ng,
                    idx: nidx,
                });
            }
        }
    }
    None
}

/// 基础网格 A*（8 邻域），便于测试与精确目标路径请求。
/// 起点或终点不可通行、不可达时返回 None。
pub fn find_path(grid: &NavGrid, start: Vec2, goal: Vec2) -> Option<NavPath> {
    let s = grid.world_to_cell(start)?;
    let g = grid.world_to_cell(goal)?;
    if !grid.is_walkable(s.0, s.1) || !grid.is_walkable(g.0, g.1) {
        return None;
    }
    if s == g {
        return Some(NavPath {
            waypoints: vec![grid.cell_center(s.0, s.1)],
        });
    }
    let cells = astar_cells_in_rect(grid, s, g, None)?;
    Some(NavPath {
        waypoints: cells
            .into_iter()
            .map(|(x, z)| grid.cell_center(x, z))
            .collect(),
    })
}

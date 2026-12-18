use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, Mutex};

use craft_core::Vec2;

use crate::NavGrid;
use crate::astar::{NavPath, astar_cells_in_rect, octile_heuristic};
use crate::flow::FlowField;
use crate::grid::{NEIGHBORS, step_len};

const REGION_SIZE: i32 = 16;
const LOCAL_CACHE_LIMIT: usize = 16_384;
const GRID_FALLBACK_LIMIT: usize = 65_536;

#[inline]
fn region_of_cell(cell: (i32, i32)) -> (i32, i32) {
    (
        cell.0.div_euclid(REGION_SIZE),
        cell.1.div_euclid(REGION_SIZE),
    )
}

fn region_id(cell: (i32, i32), region_cols: usize) -> usize {
    let (rx, rz) = region_of_cell(cell);
    rz as usize * region_cols + rx as usize
}

struct LocalField {
    min_x: i32,
    min_z: i32,
    lw: usize,
    dist: Vec<f32>,
}

/// 单个区域内预计算的可通行邻接位图（仅依赖区域内单元，可随区域失效重建）。
struct RegionGraph {
    min_x: i32,
    min_z: i32,
    lw: usize,
    lh: usize,
    /// 每单元 8 位掩码，位 i 对应 `NEIGHBORS[i]` 在区域内可合法移动。
    mask: Vec<u16>,
}

fn build_region_graph(grid: &NavGrid, region_cell: (i32, i32)) -> RegionGraph {
    let (rx, rz) = region_of_cell(region_cell);
    let min_x = rx * REGION_SIZE;
    let min_z = rz * REGION_SIZE;
    let max_x = (min_x + REGION_SIZE).min(grid.width() as i32);
    let max_z = (min_z + REGION_SIZE).min(grid.depth() as i32);
    let lw = (max_x - min_x).max(0) as usize;
    let lh = (max_z - min_z).max(0) as usize;
    let mut mask = vec![0u16; lw * lh];
    for lz in 0..lh {
        for lx in 0..lw {
            let cell = (min_x + lx as i32, min_z + lz as i32);
            if !grid.is_walkable(cell.0, cell.1) {
                continue;
            }
            let mut m = 0u16;
            for (i, &(dx, dz)) in NEIGHBORS.iter().enumerate() {
                let nb = (cell.0 + dx, cell.1 + dz);
                if nb.0 < min_x || nb.0 >= max_x || nb.1 < min_z || nb.1 >= max_z {
                    continue;
                }
                if grid.can_step(cell, nb) {
                    m |= 1 << i;
                }
            }
            mask[lz * lw + lx] = m;
        }
    }
    RegionGraph {
        min_x,
        min_z,
        lw,
        lh,
        mask,
    }
}

#[inline]
fn heap_less(a: u32, b: u32, dist: &[f32]) -> bool {
    let da = dist[a as usize];
    let db = dist[b as usize];
    da < db || (da == db && a < b)
}

#[inline]
fn heap_push(heap: &mut Vec<u32>, dist: &[f32], item: u32) {
    let mut i = heap.len();
    heap.push(item);
    while i > 0 {
        let p = (i - 1) >> 1;
        let pv = heap[p];
        if !heap_less(item, pv, dist) {
            break;
        }
        heap[i] = pv;
        i = p;
    }
    heap[i] = item;
}

#[inline]
fn heap_pop(heap: &mut Vec<u32>, dist: &[f32]) -> Option<u32> {
    let top = *heap.first()?;
    let last = heap.pop()?;
    if heap.is_empty() {
        return Some(top);
    }
    let len = heap.len();
    let mut i = 0usize;
    loop {
        let l = 2 * i + 1;
        if l >= len {
            break;
        }
        let r = l + 1;
        let mut c = l;
        if r < len && heap_less(heap[r], heap[l], dist) {
            c = r;
        }
        if heap_less(heap[c], last, dist) {
            heap[i] = heap[c];
            i = c;
        } else {
            break;
        }
    }
    heap[i] = last;
    Some(top)
}

impl LocalField {
    #[inline]
    fn dist_at(&self, cell: (i32, i32)) -> f32 {
        let x = cell.0 - self.min_x;
        let z = cell.1 - self.min_z;
        if x < 0 || z < 0 || x as usize >= self.lw {
            return f32::INFINITY;
        }
        let idx = z as usize * self.lw + x as usize;
        self.dist.get(idx).copied().unwrap_or(f32::INFINITY)
    }
}

#[derive(Clone, Copy, Debug)]
struct HpaState {
    f: f32,
    g: f32,
    h: f32,
    idx: usize,
}

impl PartialEq for HpaState {
    fn eq(&self, other: &Self) -> bool {
        self.f.total_cmp(&other.f) == Ordering::Equal
            && self.g.total_cmp(&other.g) == Ordering::Equal
            && self.h.total_cmp(&other.h) == Ordering::Equal
            && self.idx == other.idx
    }
}
impl Eq for HpaState {}
impl PartialOrd for HpaState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HpaState {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f
            .total_cmp(&self.f)
            .then_with(|| other.h.total_cmp(&self.h))
            .then_with(|| other.idx.cmp(&self.idx))
    }
}

fn compute_local_field(graph: &RegionGraph, origin: (i32, i32), cs: f32) -> LocalField {
    let lw = graph.lw;
    let lh = graph.lh;
    let n = lw * lh;
    let mut dist = vec![f32::INFINITY; n];
    let lx0 = origin.0 - graph.min_x;
    let lz0 = origin.1 - graph.min_z;
    if lx0 < 0 || lz0 < 0 || lx0 as usize >= lw || lz0 as usize >= lh {
        return LocalField {
            min_x: graph.min_x,
            min_z: graph.min_z,
            lw,
            dist,
        };
    }
    let s_idx = lz0 as usize * lw + lx0 as usize;
    dist[s_idx] = 0.0;
    let mut done = vec![0u8; n];
    let mut heap: Vec<u32> = Vec::with_capacity(256);
    heap_push(&mut heap, &dist, s_idx as u32);
    let diag_cost = cs * std::f32::consts::SQRT_2;
    while let Some(idx_u) = heap_pop(&mut heap, &dist) {
        let idx = idx_u as usize;
        if done[idx] != 0 {
            continue;
        }
        done[idx] = 1;
        let cur_dist = dist[idx];
        let lx = idx % lw;
        let lz = idx / lw;
        let mut mask = graph.mask[idx];
        while mask != 0 {
            let k = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let (dx, dz) = NEIGHBORS[k];
            let nx = (lx as i32 + dx) as usize;
            let nz = (lz as i32 + dz) as usize;
            let nidx = nz * lw + nx;
            let step = if dx != 0 && dz != 0 { diag_cost } else { cs };
            let nd = cur_dist + step;
            if nd < dist[nidx] {
                dist[nidx] = nd;
                heap_push(&mut heap, &dist, nidx as u32);
            }
        }
    }
    LocalField {
        min_x: graph.min_x,
        min_z: graph.min_z,
        lw,
        dist,
    }
}

/// 分层路径规划器（HPA* 风格）：缓存区域图，支持体素更新后的局部失效。
///
/// 实现：16×16 单元区域聚类、区域边界端口、区域内 Dijkstra 连接缓存、
/// 高层端口图 A*，跨区域路径在区域内用受限 A* 细化。
pub struct NavPlanner {
    grid: NavGrid,
    region_cols: usize,
    portals: Vec<Vec<usize>>,
    is_portal: Vec<bool>,
    local_cache: Mutex<HashMap<usize, Arc<LocalField>>>,
    region_graphs: Mutex<HashMap<usize, Arc<RegionGraph>>>,
}

impl NavPlanner {
    pub fn new(grid: NavGrid) -> Self {
        let width = grid.width();
        let depth = grid.depth();
        let region_cols = width.div_ceil(REGION_SIZE as usize);
        let region_rows = depth.div_ceil(REGION_SIZE as usize);
        let total = width.saturating_mul(depth);
        let mut portals = vec![Vec::new(); region_cols * region_rows];
        let mut is_portal = vec![false; total];
        for (idx, is_p) in is_portal.iter_mut().enumerate() {
            let cell = grid.cell_from_index(idx);
            if cell_is_portal(&grid, cell) {
                *is_p = true;
                let rid = region_id(cell, region_cols);
                portals[rid].push(idx);
            }
        }
        Self {
            grid,
            region_cols,
            portals,
            is_portal,
            local_cache: Mutex::new(HashMap::new()),
            region_graphs: Mutex::new(HashMap::new()),
        }
    }

    pub fn grid(&self) -> &NavGrid {
        &self.grid
    }

    fn region_rect(&self, cell: (i32, i32)) -> (i32, i32, i32, i32) {
        let (rx, rz) = region_of_cell(cell);
        let min_x = rx * REGION_SIZE;
        let min_z = rz * REGION_SIZE;
        let max_x = (min_x + REGION_SIZE).min(self.grid.width() as i32);
        let max_z = (min_z + REGION_SIZE).min(self.grid.depth() as i32);
        (min_x, min_z, max_x, max_z)
    }

    fn update_portal_cell(&mut self, idx: usize) {
        let cell = self.grid.cell_from_index(idx);
        let new_status = cell_is_portal(&self.grid, cell);
        if new_status == self.is_portal[idx] {
            return;
        }
        self.is_portal[idx] = new_status;
        if self.region_cols == 0 {
            return;
        }
        let rid = region_id(cell, self.region_cols);
        let list = &mut self.portals[rid];
        if new_status {
            if let Err(pos) = list.binary_search(&idx) {
                list.insert(pos, idx);
            }
        } else if let Ok(pos) = list.binary_search(&idx) {
            list.remove(pos);
        }
    }

    fn region_graph_for(&self, cell: (i32, i32)) -> Arc<RegionGraph> {
        let rid = region_id(cell, self.region_cols);
        {
            let graphs = self.region_graphs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(g) = graphs.get(&rid) {
                return Arc::clone(g);
            }
        }
        let graph = Arc::new(build_region_graph(&self.grid, cell));
        let mut graphs = self.region_graphs.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(graphs.entry(rid).or_insert(graph))
    }

    fn field_for(&self, cell: (i32, i32)) -> Arc<LocalField> {
        let cs = self.grid.cell_size();
        let Some(idx) = self.grid.index_of(cell.0, cell.1) else {
            let graph = self.region_graph_for(cell);
            return Arc::new(compute_local_field(&graph, cell, cs));
        };
        let graph = self.region_graph_for(cell);
        if self.is_portal.get(idx).copied().unwrap_or(false) {
            if let Some(field) = self
                .local_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&idx)
            {
                return Arc::clone(field);
            }
            let new_field = Arc::new(compute_local_field(&graph, cell, cs));
            let mut cache = self.local_cache.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= LOCAL_CACHE_LIMIT && !cache.contains_key(&idx) {
                cache.clear();
            }
            return Arc::clone(cache.entry(idx).or_insert(new_field));
        }
        Arc::new(compute_local_field(&graph, cell, cs))
    }

    fn hpa_cells(&self, start: (i32, i32), goal: (i32, i32)) -> Option<Vec<(i32, i32)>> {
        let s_idx = self.grid.index_of(start.0, start.1)?;
        let g_idx = self.grid.index_of(goal.0, goal.1)?;
        if s_idx == g_idx {
            return Some(vec![start]);
        }
        let cs = self.grid.cell_size();
        let mut dist: HashMap<usize, f32> = HashMap::new();
        let mut parent: HashMap<usize, usize> = HashMap::new();
        let mut heap = BinaryHeap::new();
        let h0 = octile_heuristic(start, goal, cs);
        dist.insert(s_idx, 0.0);
        heap.push(HpaState {
            f: h0,
            g: 0.0,
            h: h0,
            idx: s_idx,
        });
        let mut node_chain: Option<Vec<usize>> = None;
        while let Some(state) = heap.pop() {
            let Some(&cur_g) = dist.get(&state.idx) else {
                continue;
            };
            if state.g > cur_g {
                continue;
            }
            if state.idx == g_idx {
                let mut chain = Vec::new();
                let mut cur = g_idx;
                let mut guard = 0usize;
                loop {
                    chain.push(cur);
                    if cur == s_idx {
                        break;
                    }
                    cur = *parent.get(&cur)?;
                    guard += 1;
                    if guard > self.grid.width() * self.grid.depth() + 1 {
                        return None;
                    }
                }
                chain.reverse();
                node_chain = Some(chain);
                break;
            }
            let cell = self.grid.cell_from_index(state.idx);
            let cell_region = region_id(cell, self.region_cols);
            let mut relax = |nidx: usize, ng: f32| {
                let old = dist.get(&nidx).copied().unwrap_or(f32::INFINITY);
                if ng < old {
                    dist.insert(nidx, ng);
                    parent.insert(nidx, state.idx);
                    let ncell = self.grid.cell_from_index(nidx);
                    let h = octile_heuristic(ncell, goal, cs);
                    heap.push(HpaState {
                        f: ng + h,
                        g: ng,
                        h,
                        idx: nidx,
                    });
                }
            };
            for &(dx, dz) in &NEIGHBORS {
                let nb = (cell.0 + dx, cell.1 + dz);
                let Some(nidx) = self.grid.index_of(nb.0, nb.1) else {
                    continue;
                };
                let nb_region = region_id(nb, self.region_cols);
                if nb_region != cell_region && self.grid.can_step(cell, nb) {
                    relax(nidx, state.g + cs * step_len(dx, dz));
                }
            }
            let goal_region = region_id(goal, self.region_cols);
            let has_portals =
                cell_region < self.portals.len() && !self.portals[cell_region].is_empty();
            let need_goal_transition = goal_region == cell_region;
            if has_portals || need_goal_transition {
                let field = self.field_for(cell);
                if has_portals {
                    for &q_idx in &self.portals[cell_region] {
                        if q_idx == state.idx {
                            continue;
                        }
                        let q_cell = self.grid.cell_from_index(q_idx);
                        let cost = field.dist_at(q_cell);
                        if cost.is_finite() {
                            relax(q_idx, state.g + cost);
                        }
                    }
                }
                if need_goal_transition {
                    let cost = field.dist_at(goal);
                    if cost.is_finite() {
                        relax(g_idx, state.g + cost);
                    }
                }
            }
        }
        let chain = node_chain?;
        self.refine_chain(&chain)
    }

    fn refine_chain(&self, chain: &[usize]) -> Option<Vec<(i32, i32)>> {
        if chain.is_empty() {
            return None;
        }
        let mut cells: Vec<(i32, i32)> = Vec::new();
        for pair in chain.windows(2) {
            let a = self.grid.cell_from_index(pair[0]);
            let b = self.grid.cell_from_index(pair[1]);
            let seg = if region_id(a, self.region_cols) != region_id(b, self.region_cols) {
                if !self.grid.can_step(a, b) {
                    return None;
                }
                vec![a, b]
            } else {
                let rect = self.region_rect(a);
                astar_cells_in_rect(&self.grid, a, b, Some(rect))?
            };
            if cells.is_empty() {
                cells.extend_from_slice(&seg);
            } else {
                if seg.is_empty() {
                    return None;
                }
                if cells.last() != Some(&seg[0]) {
                    return None;
                }
                cells.extend_from_slice(&seg[1..]);
            }
        }
        if cells.is_empty() {
            cells.push(self.grid.cell_from_index(chain[0]));
        }
        Some(cells)
    }

    pub fn find_path(&self, start: Vec2, goal: Vec2) -> Option<NavPath> {
        let s = self.grid.world_to_cell(start)?;
        let g = self.grid.world_to_cell(goal)?;
        if !self.grid.is_walkable(s.0, s.1) || !self.grid.is_walkable(g.0, g.1) {
            return None;
        }
        if s == g {
            return Some(NavPath {
                waypoints: vec![self.grid.cell_center(s.0, s.1)],
            });
        }
        let cells = match self.hpa_cells(s, g) {
            Some(c) => c,
            None => {
                let total = self.grid.width().saturating_mul(self.grid.depth());
                if total <= GRID_FALLBACK_LIMIT {
                    astar_cells_in_rect(&self.grid, s, g, None)?
                } else {
                    return None;
                }
            }
        };
        Some(NavPath {
            waypoints: cells
                .into_iter()
                .map(|(x, z)| self.grid.cell_center(x, z))
                .collect(),
        })
    }

    pub fn set_surface(&mut self, cx: i32, cz: i32, height: Option<f32>) {
        self.grid.set_surface(cx, cz, height);
        let Some(changed_idx) = self.grid.index_of(cx, cz) else {
            return;
        };
        let mut affected = Vec::with_capacity(9);
        affected.push(changed_idx);
        for &(dx, dz) in &NEIGHBORS {
            if let Some(idx) = self.grid.index_of(cx + dx, cz + dz) {
                affected.push(idx);
            }
        }
        for idx in affected {
            self.update_portal_cell(idx);
        }
        if self.region_cols == 0 {
            return;
        }
        let changed_region = region_id((cx, cz), self.region_cols);
        {
            let mut graphs = self.region_graphs.lock().unwrap_or_else(|e| e.into_inner());
            graphs.remove(&changed_region);
        }
        let grid = &self.grid;
        let region_cols = self.region_cols;
        let mut cache = self.local_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|&origin_idx, _| {
            let cell = grid.cell_from_index(origin_idx);
            region_id(cell, region_cols) != changed_region
        });
    }

    pub fn flow_field(&self, target: (i32, i32)) -> FlowField {
        FlowField::compute(&self.grid, target)
    }
}

fn cell_is_portal(grid: &NavGrid, cell: (i32, i32)) -> bool {
    if !grid.is_walkable(cell.0, cell.1) {
        return false;
    }
    let my_region = region_of_cell(cell);
    for &(dx, dz) in &NEIGHBORS {
        let nb = (cell.0 + dx, cell.1 + dz);
        if grid.index_of(nb.0, nb.1).is_none() {
            continue;
        }
        if region_of_cell(nb) != my_region && grid.can_step(cell, nb) {
            return true;
        }
    }
    false
}

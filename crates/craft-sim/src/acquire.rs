//! 索敌用粗粒度分区网格。
//!
//! 与细粒度 `SpatialHash`（碰撞/分离用）分离：索敌视野可达 18–60m，
//! 若用 4m 网格会遍历大量空桶。本结构以 ~32m 为单元、按阵营存放单位，
//! 并为每个阵营维护占用二维前缀和，用于视野 AABB 内无敌人时的 O(1) 早退。
//! 每 tick 由调用方 O(N) 重建并复用已有容量。

use craft_core::Vec2;
use craft_nav::NavGrid;

use crate::parallel::{StagePool, shard_range};
use crate::unit::UnitHotColumns;
use crate::{TeamId, UnitId};

type AcquireEntry = (u32, Vec2);
type AcquireBuckets = Vec<Vec<AcquireEntry>>;
const ACQUIRE_PARALLEL_SHARDS: usize = 4;

/// 粗粒度索敌单元边长（m）。
const COARSE_CELL_SIZE: f32 = 32.0;
/// 最大单元总数；超大世界自动放大单元边长，避免分配巨量空单元。
const MAX_COARSE_CELLS: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq)]
struct TeamCells {
    team: TeamId,
    cells: Vec<Vec<(u32, Vec2)>>,
    /// 二维前缀和，尺寸 `(cols + 1) * (rows + 1)`。
    prefix: Vec<u32>,
}

/// 阵营分桶的粗粒度索敌网格。语义仅服务模拟内部最近敌人查询。
#[derive(Clone, Debug)]
pub(crate) struct AcquireGrid {
    origin: Vec2,
    cell_size: f32,
    cols: usize,
    rows: usize,
    teams: Vec<TeamCells>,
    total: usize,
    /// 并行重建分片缓冲：每分片按 `team_idx * cell_count + cell_idx` 展平存放桶。
    shard_buckets: Vec<AcquireBuckets>,
    /// 当前是否直接以 shard_buckets 作为查询存储（跳过归并拷贝）。
    sharded: bool,
}

impl AcquireGrid {
    pub(crate) fn from_nav_grid(nav: &NavGrid) -> Self {
        let cell_m = nav.cell_size();
        let cell_m = if cell_m.is_finite() && cell_m > 0.0 {
            cell_m
        } else {
            1.0
        };
        let width = nav.width() as f32 * cell_m;
        let depth = nav.depth() as f32 * cell_m;
        let origin = nav.origin();
        let origin = if origin.is_finite() {
            origin
        } else {
            Vec2::ZERO
        };
        let (cell_size, cols, rows) =
            if width.is_finite() && depth.is_finite() && width > 0.0 && depth > 0.0 {
                let mut cs = COARSE_CELL_SIZE;
                loop {
                    let cols = ((width / cs).ceil() as usize).max(1);
                    let rows = ((depth / cs).ceil() as usize).max(1);
                    if cols.saturating_mul(rows) <= MAX_COARSE_CELLS || cs > 1e9 {
                        break (cs, cols, rows);
                    }
                    cs *= 2.0;
                }
            } else {
                (COARSE_CELL_SIZE, 1, 1)
            };
        Self {
            origin,
            cell_size,
            cols,
            rows,
            teams: Vec::new(),
            total: 0,
            shard_buckets: Vec::new(),
            sharded: false,
        }
    }

    /// 网格中已索引的单位条目数（一致性校验用）。
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    fn cell_of(&self, p: Vec2) -> (usize, usize) {
        let inv = 1.0 / self.cell_size;
        let cx = ((p.x - self.origin.x) * inv).floor();
        let cz = ((p.y - self.origin.y) * inv).floor();
        (
            clamp_cell_index(cx, self.cols),
            clamp_cell_index(cz, self.rows),
        )
    }

    fn cell_span(&self, center: Vec2, radius: f32) -> ((usize, usize), (usize, usize)) {
        let inv = 1.0 / self.cell_size;
        let min_x = ((center.x - radius - self.origin.x) * inv).floor();
        let max_x = ((center.x + radius - self.origin.x) * inv).floor();
        let min_z = ((center.y - radius - self.origin.y) * inv).floor();
        let max_z = ((center.y + radius - self.origin.y) * inv).floor();
        (
            (
                clamp_cell_index(min_x, self.cols),
                clamp_cell_index(min_z, self.rows),
            ),
            (
                clamp_cell_index(max_x, self.cols),
                clamp_cell_index(max_z, self.rows),
            ),
        )
    }

    pub(crate) fn team_count(&self) -> usize {
        self.teams.len()
    }

    pub(crate) fn team_ids(&self) -> impl Iterator<Item = TeamId> + '_ {
        self.teams.iter().map(|team| team.team)
    }

    fn team_index(&mut self, team: TeamId) -> usize {
        if let Some(idx) = self.teams.iter().position(|t| t.team == team) {
            return idx;
        }
        let cells_len = self.cols * self.rows;
        self.teams.push(TeamCells {
            team,
            cells: vec![Vec::new(); cells_len],
            prefix: Vec::new(),
        });
        self.teams.len() - 1
    }

    /// O(N) 重建：清空各阵营单元并重新按位置分桶，同时刷新前缀和。
    pub(crate) fn rebuild(&mut self, items: impl IntoIterator<Item = (u32, TeamId, Vec2)>) {
        for team in &mut self.teams {
            for cell in &mut team.cells {
                cell.clear();
            }
        }
        let cols = self.cols.max(1);
        let rows = self.rows.max(1);
        let inv = 1.0 / self.cell_size;
        let ox = self.origin.x;
        let oz = self.origin.y;
        let max_cx = (cols - 1) as f32;
        let max_cz = (rows - 1) as f32;
        // 单位通常按阵营集中排列，缓存上一个阵营下标避免逐单位线性查表。
        let mut last_team: Option<(TeamId, usize)> = None;
        let mut total = 0usize;
        for (id, team, pos) in items {
            if !pos.is_finite() {
                continue;
            }
            let team_idx = match last_team {
                Some((t, idx)) if t == team => idx,
                _ => {
                    let idx = self.team_index(team);
                    last_team = Some((team, idx));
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
            self.teams[team_idx].cells[cz * cols + cx].push((id, pos));
            total += 1;
        }
        self.total = total;
        self.sharded = false;

        let stride = cols + 1;
        for team in &mut self.teams {
            team.prefix.clear();
            team.prefix.resize(stride * (rows + 1), 0);
            for z in 0..rows {
                let mut row_sum = 0u32;
                for x in 0..cols {
                    row_sum += team.cells[z * cols + x].len() as u32;
                    let up = team.prefix[z * stride + (x + 1)];
                    team.prefix[(z + 1) * stride + (x + 1)] = up + row_sum;
                }
            }
        }
    }

    /// 并行重建索敌网格（分片延迟合并）。要求 `self.teams` 与当前存活单位的阵营集合一致
    /// （常规稳态由首次串行 build 建立）；分片按连续 UnitId 区间产生桶，归并后每格条目顺序
    /// 仍是 UnitId 升序，与串行 `rebuild` 完全相同。
    ///
    /// 保持 out-of-line，避免把此大函数内联进 `rebuild_acquire_grid` 后挤占寄存器/指令缓存，
    /// 导致 10k 与单 worker 串行路径的桶扫描 codegen 回退。
    #[inline(never)]
    pub(crate) fn rebuild_from_hot_parallel(&mut self, hot: &UnitHotColumns, pool: &StagePool) {
        if self.teams.is_empty() || hot.len() == 0 {
            return;
        }
        let team_count = self.teams.len();
        let cell_count = self.cols.max(1).saturating_mul(self.rows.max(1));
        let flat_len = team_count.saturating_mul(cell_count);
        let shards = ACQUIRE_PARALLEL_SHARDS.min(hot.len().max(1));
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
            if idx <= u16::MAX as usize {
                team_map[team.team.0 as usize] = idx as u16;
            }
        }
        let cols = self.cols.max(1);
        let rows = self.rows.max(1);
        let cols_i = cols;
        let inv = 1.0 / self.cell_size;
        let ox = self.origin.x;
        let oz = self.origin.y;
        let max_cx = (cols_i - 1) as f32;
        let max_cz = (rows - 1) as f32;
        let shard_buckets = &mut self.shard_buckets[..shards];
        let hot_alive = &hot.alive;
        let hot_pos = &hot.pos;
        let hot_team = &hot.team;
        pool.run_shards(shard_buckets, |shard, buckets| {
            let range = shard_range(hot_alive.len(), shards, shard);
            let start = range.start;
            let mut last_team: Option<(u8, usize)> = None;
            for (offset, ((&alive, &pos), &team_raw)) in hot_alive[range.clone()]
                .iter()
                .zip(&hot_pos[range.clone()])
                .zip(&hot_team[range])
                .enumerate()
            {
                if alive == 0 || !pos.is_finite() {
                    continue;
                }
                let team_idx = match last_team {
                    Some((t, idx)) if t == team_raw => idx,
                    _ => {
                        let raw = team_map[team_raw as usize];
                        if raw == u16::MAX {
                            continue;
                        }
                        let idx = raw as usize;
                        last_team = Some((team_raw, idx));
                        idx
                    }
                };
                let fx = ((pos.x - ox) * inv).floor();
                let fz = ((pos.y - oz) * inv).floor();
                let cx = if fx.is_nan() || fx <= 0.0 {
                    0
                } else if fx >= max_cx {
                    cols_i - 1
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
                buckets[team_idx * cell_count + cz * cols_i + cx]
                    .push(((start + offset) as u32, pos));
            }
        });

        let Self {
            teams,
            shard_buckets,
            sharded,
            ..
        } = self;
        if !*sharded {
            // 切换到分片直查后释放旧归并目标桶容量，避免同时保留两份条目内存。
            for team in teams.iter_mut() {
                team.cells = vec![Vec::new(); cell_count];
            }
        }
        *sharded = true;
        let stride = cols + 1;
        let mut total = 0usize;
        for (team_idx, team) in teams.iter_mut().enumerate() {
            let base = team_idx * cell_count;
            team.prefix.clear();
            team.prefix.resize(stride * (rows + 1), 0);
            for z in 0..rows {
                let mut row_sum = 0u32;
                for x in 0..cols {
                    let cell = z * cols + x;
                    let mut len = 0usize;
                    for buckets in &shard_buckets[..shards] {
                        len += buckets[base + cell].len();
                    }
                    row_sum += len as u32;
                    total += len;
                    let up = team.prefix[z * stride + (x + 1)];
                    team.prefix[(z + 1) * stride + (x + 1)] = up + row_sum;
                }
            }
        }
        self.total = total;
    }

    /// 矩形单元范围内是否存在非 `own_team` 的单位（O(1)/阵营）。
    fn rect_has_enemy(&self, own_team: TeamId, cmin: (usize, usize), cmax: (usize, usize)) -> bool {
        let stride = self.cols + 1;
        let x0 = cmin.0;
        let z0 = cmin.1;
        let x1 = cmax.0 + 1;
        let z1 = cmax.1 + 1;
        for team in &self.teams {
            if team.team == own_team || team.prefix.is_empty() {
                continue;
            }
            let p = &team.prefix;
            let sum = p[z1 * stride + x1] as i64
                - p[z0 * stride + x1] as i64
                - p[z1 * stride + x0] as i64
                + p[z0 * stride + x0] as i64;
            if sum > 0 {
                return true;
            }
        }
        false
    }

    /// 收集圆形范围内所有敌方单位 id（未排序；调用方按确定规则挑选最近）。
    pub(crate) fn collect_enemies(
        &self,
        own_team: TeamId,
        center: Vec2,
        radius: f32,
        out: &mut Vec<u32>,
    ) {
        if self.sharded {
            self.collect_enemies_sharded(own_team, center, radius, out);
            return;
        }
        out.clear();
        if self.total == 0
            || !center.is_finite()
            || !radius.is_finite()
            || radius < 0.0
            || self.teams.is_empty()
        {
            return;
        }
        let (cmin, cmax) = self.cell_span(center, radius);
        if !self.rect_has_enemy(own_team, cmin, cmax) {
            return;
        }
        let radius2 = radius * radius;
        let cols = self.cols;
        for team in &self.teams {
            if team.team == own_team {
                continue;
            }
            for cz in cmin.1..=cmax.1 {
                let row = cz * cols;
                for cx in cmin.0..=cmax.0 {
                    let cell = &team.cells[row + cx];
                    if cell.is_empty() {
                        continue;
                    }
                    for &(id, p) in cell {
                        let dx = p.x - center.x;
                        let dz = p.y - center.y;
                        if dx * dx + dz * dz <= radius2 {
                            out.push(id);
                        }
                    }
                }
            }
        }
    }

    fn collect_enemies_sharded(
        &self,
        own_team: TeamId,
        center: Vec2,
        radius: f32,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        if self.total == 0
            || !center.is_finite()
            || !radius.is_finite()
            || radius < 0.0
            || self.teams.is_empty()
        {
            return;
        }
        let (cmin, cmax) = self.cell_span(center, radius);
        if !self.rect_has_enemy(own_team, cmin, cmax) {
            return;
        }
        let radius2 = radius * radius;
        let cols = self.cols;
        let cell_count = self.cols.max(1) * self.rows.max(1);
        for (team_idx, team) in self.teams.iter().enumerate() {
            if team.team == own_team {
                continue;
            }
            let base = team_idx * cell_count;
            for cz in cmin.1..=cmax.1 {
                let row = cz * cols;
                for cx in cmin.0..=cmax.0 {
                    let cell_idx = row + cx;
                    for buckets in &self.shard_buckets {
                        for &(id, p) in &buckets[base + cell_idx] {
                            let dx = p.x - center.x;
                            let dz = p.y - center.y;
                            if dx * dx + dz * dz <= radius2 {
                                out.push(id);
                            }
                        }
                    }
                }
            }
        }
    }

    /// 从中心单元向外按环查找最近敌方单位；找到足够近的目标后提前终止。
    /// `exclude = (避让列表, 到期阈值)`：仅跳过 `expires > 阈值` 的长期避让（不可达），
    /// 允许调用方忽略短暂 LOS 避让。`accept` 用于过滤不可达/不合条件的候选。
    /// 返回 `(最近敌人 id, 距离)`，平距取更小 id。
    pub(crate) fn nearest_enemy(
        &self,
        own_team: TeamId,
        center: Vec2,
        max_radius: f32,
        exclude: Option<(&[(UnitId, u64)], u64)>,
        accept: impl FnMut(u32, Vec2) -> bool,
    ) -> Option<(u32, f32)> {
        if self.sharded {
            return self.nearest_enemy_sharded(own_team, center, max_radius, exclude, accept);
        }
        self.nearest_enemy_serial(own_team, center, max_radius, exclude, accept)
    }

    fn nearest_enemy_serial(
        &self,
        own_team: TeamId,
        center: Vec2,
        max_radius: f32,
        exclude: Option<(&[(UnitId, u64)], u64)>,
        mut accept: impl FnMut(u32, Vec2) -> bool,
    ) -> Option<(u32, f32)> {
        if self.total == 0
            || self.cols == 0
            || self.rows == 0
            || !center.is_finite()
            || !max_radius.is_finite()
            || max_radius < 0.0
            || !self.cell_size.is_finite()
            || self.cell_size <= 0.0
            || self.teams.is_empty()
        {
            return None;
        }
        let max_r2 = max_radius * max_radius;
        let (ccx, ccz) = self.cell_of(center);
        let edge_ring = (ccx.max(self.cols - 1 - ccx))
            .max(ccz.max(self.rows - 1 - ccz)) as i32;
        let radius_ring = (max_radius / self.cell_size).ceil() as i32 + 1;
        let max_ring = edge_ring.min(radius_ring);
        let cols_i = self.cols as i32;
        let rows_i = self.rows as i32;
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
                            if let Some((list, threshold)) = exclude
                                && list
                                    .iter()
                                    .any(|&(uid, expires)| uid.0 == id && expires > threshold)
                            {
                                continue;
                            }
                            let dx = p.x - center.x;
                            let dz = p.y - center.y;
                            let d2 = dx * dx + dz * dz;
                            if !d2.is_finite() || d2 > max_r2 {
                                continue;
                            }
                            if !accept(id, p) {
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

    fn nearest_enemy_sharded(
        &self,
        own_team: TeamId,
        center: Vec2,
        max_radius: f32,
        exclude: Option<(&[(UnitId, u64)], u64)>,
        mut accept: impl FnMut(u32, Vec2) -> bool,
    ) -> Option<(u32, f32)> {
        if self.total == 0
            || self.cols == 0
            || self.rows == 0
            || !center.is_finite()
            || !max_radius.is_finite()
            || max_radius < 0.0
            || !self.cell_size.is_finite()
            || self.cell_size <= 0.0
            || self.teams.is_empty()
        {
            return None;
        }
        let max_r2 = max_radius * max_radius;
        let (ccx, ccz) = self.cell_of(center);
        let edge_ring = (ccx.max(self.cols - 1 - ccx))
            .max(ccz.max(self.rows - 1 - ccz)) as i32;
        let radius_ring = (max_radius / self.cell_size).ceil() as i32 + 1;
        let max_ring = edge_ring.min(radius_ring);
        let cols_i = self.cols as i32;
        let rows_i = self.rows as i32;
        let cell_count = self.cols.max(1) * self.rows.max(1);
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
            for (team_idx, team) in self.teams.iter().enumerate() {
                if team.team == own_team {
                    continue;
                }
                let base = team_idx * cell_count;
                for cz in z0..=z1 {
                    let row = cz as usize * self.cols;
                    for cx in x0..=x1 {
                        if cx != rx0 && cx != rx1 && cz != rz0 && cz != rz1 {
                            continue;
                        }
                        let cell_idx = row + cx as usize;
                        for buckets in &self.shard_buckets {
                            for &(id, p) in &buckets[base + cell_idx] {
                                if let Some((list, threshold)) = exclude
                                    && list
                                        .iter()
                                        .any(|&(uid, expires)| uid.0 == id && expires > threshold)
                                {
                                    continue;
                                }
                                let dx = p.x - center.x;
                                let dz = p.y - center.y;
                                let d2 = dx * dx + dz * dz;
                                if !d2.is_finite() || d2 > max_r2 {
                                    continue;
                                }
                                if !accept(id, p) {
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
        }
        best.map(|(d2, id)| (id, d2.sqrt()))
    }

    #[cfg(test)]
    pub(crate) fn cell_count(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }
}

fn clamp_cell_index(v: f32, len: usize) -> usize {
    let len = len.max(1);
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let max = (len - 1) as f32;
    if v >= max { len - 1 } else { v as usize }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn f32(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (hi - lo) * ((self.next() >> 40) as f32 / (1u32 << 24) as f32)
        }
    }

    #[test]
    fn collect_enemies_matches_bruteforce_and_prefilter() {
        let nav = NavGrid::from_surface_heights(
            200,
            160,
            1.0,
            Vec2::new(-10.0, 5.0),
            1.0,
            vec![Some(0.0); 200 * 160],
        );
        let mut grid = AcquireGrid::from_nav_grid(&nav);
        let (cols, rows) = grid.cell_count();
        assert!(cols > 1 && rows > 1);
        let mut rng = Rng(12345);
        let mut items: Vec<(u32, TeamId, Vec2)> = Vec::new();
        for i in 0..1200u32 {
            let team = TeamId((i % 3) as u8);
            let p = if i % 17 == 0 {
                // 界外位置应被夹到边缘单元且仍可查询。
                Vec2::new(rng.f32(-400.0, 400.0), rng.f32(-400.0, 400.0))
            } else {
                Vec2::new(rng.f32(-10.0, 190.0), rng.f32(5.0, 165.0))
            };
            items.push((i, team, p));
        }
        grid.rebuild(items.iter().copied());
        let mut out = Vec::new();
        for _ in 0..200 {
            let center = Vec2::new(rng.f32(-50.0, 230.0), rng.f32(-35.0, 205.0));
            let radius = rng.f32(0.0, 120.0);
            let own = TeamId((rng.next() % 3) as u8);
            grid.collect_enemies(own, center, radius, &mut out);
            let mut expect: Vec<u32> = items
                .iter()
                .filter(|(_, t, p)| {
                    *t != own
                        && ((p.x - center.x).powi(2) + (p.y - center.y).powi(2)) <= radius * radius
                })
                .map(|(id, _, _)| *id)
                .collect();
            let mut got = out.clone();
            got.sort_unstable();
            expect.sort_unstable();
            assert_eq!(got, expect);
        }
    }

    #[test]
    fn empty_region_early_exits() {
        let nav = NavGrid::from_surface_heights(
            400,
            400,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 400 * 400],
        );
        let mut grid = AcquireGrid::from_nav_grid(&nav);
        grid.rebuild([(1u32, TeamId(0), Vec2::new(20.0, 20.0))]);
        let mut out = vec![999];
        grid.collect_enemies(TeamId(1), Vec2::new(200.0, 200.0), 60.0, &mut out);
        assert!(out.is_empty());
        grid.collect_enemies(TeamId(0), Vec2::new(20.0, 20.0), 10.0, &mut out);
        assert!(out.is_empty(), "own team is never an enemy candidate");
        grid.collect_enemies(TeamId(1), Vec2::new(20.0, 20.0), 10.0, &mut out);
        assert_eq!(out, vec![1]);
        // NaN / 非有限安全返回空。
        grid.collect_enemies(TeamId(1), Vec2::new(f32::NAN, 0.0), 10.0, &mut out);
        assert!(out.is_empty());
        grid.collect_enemies(TeamId(1), Vec2::ZERO, f32::NAN, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn nearest_enemy_returns_closest_reachable_candidate_across_cells() {
        let nav = NavGrid::from_surface_heights(
            160,
            160,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 160 * 160],
        );
        let mut grid = AcquireGrid::from_nav_grid(&nav);
        // 粗格尺寸约数十米；把更近目标放到相邻粗格，验证环形扫描不会按错误量纲提前终止。
        let items = [
            (10u32, TeamId(1), Vec2::new(12.0, 12.0)),
            (4u32, TeamId(1), Vec2::new(70.0, 12.0)),
            (7u32, TeamId(0), Vec2::new(20.0, 20.0)),
        ];
        grid.rebuild(items.iter().copied());
        let all = |_: u32, _: Vec2| true;
        let (id, dist) = grid
            .nearest_enemy(TeamId(0), Vec2::new(18.0, 12.0), 80.0, None, all)
            .expect("nearest enemy");
        assert_eq!(id, 10);
        assert!((dist - 6.0).abs() < 1e-3);
        // 半径过滤：查询半径 5 应排除 6m 处候选。
        assert!(
            grid.nearest_enemy(TeamId(0), Vec2::new(18.0, 12.0), 5.0, None, all)
                .is_none()
        );
        // accept 过滤：拒绝 id=10 后改选更远的 id=4。
        let (id2, _) = grid
            .nearest_enemy(TeamId(0), Vec2::new(18.0, 12.0), 100.0, None, |uid, _| {
                uid != 10
            })
            .expect("fallback candidate");
        assert_eq!(id2, 4);
        // 长期避让排除：id=10 被排除后同样回退到 id=4；短暂避让（expires <= 阈值）不排除。
        let exclude = [(UnitId(10), 500u64)];
        let (id3, _) = grid
            .nearest_enemy(
                TeamId(0),
                Vec2::new(18.0, 12.0),
                100.0,
                Some((&exclude, 100)),
                all,
            )
            .expect("excluded long avoid");
        assert_eq!(id3, 4);
        let (id4, _) = grid
            .nearest_enemy(
                TeamId(0),
                Vec2::new(18.0, 12.0),
                100.0,
                Some((&exclude, 600)),
                all,
            )
            .expect("short avoid ignored");
        assert_eq!(id4, 10);
    }

    #[test]
    fn nearest_enemy_tie_breaks_on_smaller_id() {
        let nav = NavGrid::from_surface_heights(
            120,
            120,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 120 * 120],
        );
        let mut grid = AcquireGrid::from_nav_grid(&nav);
        grid.rebuild([
            (9u32, TeamId(1), Vec2::new(30.0, 20.0)),
            (3u32, TeamId(1), Vec2::new(10.0, 20.0)),
        ]);
        let (id, dist) = grid
            .nearest_enemy(TeamId(0), Vec2::new(20.0, 20.0), 50.0, None, |_, _| true)
            .expect("tie candidate");
        assert_eq!(id, 3);
        assert!((dist - 10.0).abs() < 1e-3);
    }
    #[test]
    fn parallel_rebuild_matches_serial_bit_for_bit() {
        let nav = NavGrid::from_surface_heights(
            200,
            160,
            1.0,
            Vec2::new(-10.0, 5.0),
            1.0,
            vec![Some(0.0); 200 * 160],
        );
        let mut world = crate::SimWorld::new(nav.clone(), crate::SimConfig::default());
        let mut rng = Rng(987654);
        for i in 0..9000u32 {
            let team = TeamId((i % 3) as u8);
            let pos = if i % 997 == 0 {
                Vec2::new(f32::NAN, 4.0)
            } else if i % 17 == 0 {
                Vec2::new(rng.f32(-400.0, 400.0), rng.f32(-400.0, 400.0))
            } else {
                Vec2::new(rng.f32(-10.0, 190.0), rng.f32(5.0, 165.0))
            };
            world.spawn_unit(crate::UnitKind::Swordsman, team, pos);
            if i % 23 == 0 {
                world.units[i as usize].alive = false;
                world.sync_hot_unit(i as usize);
            }
        }
        let mut serial = AcquireGrid::from_nav_grid(&nav);
        let mut serial_shadow = AcquireGrid::from_nav_grid(&nav);
        // 先用一小批单位建立与串行首次构建相同的 teams 顺序。
        let seed_items: Vec<_> = world
            .units
            .iter()
            .enumerate()
            .take(64)
            .filter(|(_, u)| u.alive)
            .map(|(idx, u)| (idx as u32, u.team, Vec2::new(u.pos.x, u.pos.z)))
            .collect();
        serial.rebuild(seed_items.iter().copied());
        serial_shadow.rebuild(seed_items.iter().copied());
        let items: Vec<_> = world
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| u.alive)
            .map(|(idx, u)| (idx as u32, u.team, Vec2::new(u.pos.x, u.pos.z)))
            .collect();
        serial.rebuild(items.iter().copied());
        serial_shadow.rebuild(items.iter().copied());
        for workers in [1usize, 2, 4, 8] {
            let pool = StagePool::new(Some(workers));
            serial_shadow.rebuild_from_hot_parallel(&world.hot_units, &pool);
            assert_eq!(serial_shadow.teams.len(), serial.teams.len());
            for (parallel_team, serial_team) in
                serial_shadow.teams.iter().zip(serial.teams.iter())
            {
                assert_eq!(parallel_team.team, serial_team.team);
                assert_eq!(
                    parallel_team.prefix, serial_team.prefix,
                    "parallel rebuild prefix must equal serial for workers={workers}"
                );
            }
            assert_eq!(serial_shadow.total, serial.total);
            assert_eq!(serial_shadow.cols, serial.cols);
            assert_eq!(serial_shadow.rows, serial.rows);
            let mut serial_out = Vec::new();
            let mut parallel_out = Vec::new();
            for (center, radius) in [
                (Vec2::new(20.0, 20.0), 35.0),
                (Vec2::new(90.0, 80.0), 45.0),
                (Vec2::new(-30.0, 180.0), 70.0),
            ] {
                serial.collect_enemies(TeamId(0), center, radius, &mut serial_out);
                serial_shadow.collect_enemies(TeamId(0), center, radius, &mut parallel_out);
                assert_eq!(
                    parallel_out, serial_out,
                    "parallel collect_enemies must equal serial for workers={workers} center={center:?}"
                );
                let serial_nearest =
                    serial.nearest_enemy(TeamId(0), center, radius, None, |_, _| true);
                let parallel_nearest = serial_shadow.nearest_enemy(
                    TeamId(0),
                    center,
                    radius,
                    None,
                    |_, _| true,
                );
                assert_eq!(
                    parallel_nearest, serial_nearest,
                    "parallel nearest_enemy must equal serial for workers={workers} center={center:?}"
                );
            }
        }
    }

}

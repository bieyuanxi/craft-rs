//! 索敌用粗粒度分区网格。
//!
//! 与细粒度 `SpatialHash`（碰撞/分离用）分离：索敌视野可达 18–60m，
//! 若用 4m 网格会遍历大量空桶。本结构以 ~32m 为单元、按阵营存放单位，
//! 并为每个阵营维护占用二维前缀和，用于视野 AABB 内无敌人时的 O(1) 早退。
//! 每 tick 由调用方 O(N) 重建并复用已有容量。

use craft_core::Vec2;
use craft_nav::NavGrid;

use crate::TeamId;

/// 粗粒度索敌单元边长（m）。
const COARSE_CELL_SIZE: f32 = 32.0;
/// 最大单元总数；超大世界自动放大单元边长，避免分配巨量空单元。
const MAX_COARSE_CELLS: usize = 16 * 1024;

#[derive(Clone, Debug)]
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
        }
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
        self.total = 0;
        for (id, team, pos) in items {
            if !pos.is_finite() {
                continue;
            }
            let team_idx = self.team_index(team);
            let (cx, cz) = self.cell_of(pos);
            let cell_idx = cz * self.cols + cx;
            self.teams[team_idx].cells[cell_idx].push((id, pos));
            self.total += 1;
        }

        let cols = self.cols;
        let rows = self.rows;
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
}

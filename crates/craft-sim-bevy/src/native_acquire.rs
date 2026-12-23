//! Production `craft-sim/src/acquire.rs` coarse acquisition grid, ported into the v2
//! clean-slate probe with primitive team/id types so both stacks can share the exact
//! deterministic cell layout/nearest-enemy algorithm during migration validation.
//!
//! Algorithm/semantics are kept identical to the v1 production kernel:
//! - 32m coarse cells (auto-enlarged above 16384 cells), per-team buckets + 2D prefix sums;
//! - deterministic ring search nearest enemy with exact distance/tie-break rules;
//! - O(1) empty-region early exit.

use craft_core::Vec2;
use craft_nav::NavGrid;

const COARSE_CELL_SIZE: f32 = 32.0;
const MAX_COARSE_CELLS: usize = 16 * 1024;

#[derive(Clone, Debug)]
struct TeamCells {
    team: u8,
    cells: Vec<Vec<(u32, Vec2)>>,
    prefix: Vec<u32>,
}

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

    fn team_index(&mut self, team: u8) -> usize {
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

    pub(crate) fn rebuild(&mut self, items: impl IntoIterator<Item = (u32, u8, Vec2)>) {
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
        let mut last_team: Option<(u8, usize)> = None;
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

    #[allow(dead_code)]
    fn rect_has_enemy(&self, own_team: u8, cmin: (usize, usize), cmax: (usize, usize)) -> bool {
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

    #[allow(dead_code)]
    pub(crate) fn collect_enemies(
        &self,
        own_team: u8,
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

    /// Return `(target_id, target_pos)` of the nearest enemy within `max_radius`.
    /// Same ring-scan/tie-break semantics as production `nearest_enemy`.
    pub(crate) fn nearest_enemy_target(
        &self,
        own_team: u8,
        center: Vec2,
        max_radius: f32,
    ) -> Option<(u32, Vec2, f32)> {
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
        let edge_ring = (ccx.max(self.cols - 1 - ccx)).max(ccz.max(self.rows - 1 - ccz)) as i32;
        let radius_ring = (max_radius / self.cell_size).ceil() as i32 + 1;
        let max_ring = edge_ring.min(radius_ring);
        let cols_i = self.cols as i32;
        let rows_i = self.rows as i32;
        let mut best: Option<(f32, u32, Vec2)> = None;
        for ring in 0..=max_ring {
            if let Some((bd, _, _)) = best {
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
                            let dx = p.x - center.x;
                            let dz = p.y - center.y;
                            let d2 = dx * dx + dz * dz;
                            if !d2.is_finite() || d2 > max_r2 {
                                continue;
                            }
                            let better = match best {
                                None => true,
                                Some((bd, bid, _)) => d2 < bd || (d2 == bd && id < bid),
                            };
                            if better {
                                best = Some((d2, id, p));
                            }
                        }
                    }
                }
            }
        }
        best.map(|(d2, id, p)| (id, p, d2.sqrt()))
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

    #[test]
    fn nearest_enemy_returns_closest_with_tie_break_and_early_exit() {
        let nav = NavGrid::from_surface_heights(
            160,
            160,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 160 * 160],
        );
        let mut grid = AcquireGrid::from_nav_grid(&nav);
        let items = [
            (10u32, 1u8, Vec2::new(12.0, 12.0)),
            (4u32, 1u8, Vec2::new(70.0, 12.0)),
            (7u32, 0u8, Vec2::new(20.0, 20.0)),
        ];
        grid.rebuild(items.iter().copied());
        let (id, _, dist) = grid
            .nearest_enemy_target(0, Vec2::new(18.0, 12.0), 80.0)
            .expect("nearest enemy");
        assert_eq!(id, 10);
        assert!((dist - 6.0).abs() < 1e-3);
        assert!(
            grid.nearest_enemy_target(0, Vec2::new(18.0, 12.0), 5.0)
                .is_none()
        );
        // Tie distance: smaller id wins.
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
            (9u32, 1u8, Vec2::new(30.0, 20.0)),
            (3u32, 1u8, Vec2::new(10.0, 20.0)),
        ]);
        let (id, _, dist) = grid
            .nearest_enemy_target(0, Vec2::new(20.0, 20.0), 50.0)
            .expect("tie candidate");
        assert_eq!(id, 3);
        assert!((dist - 10.0).abs() < 1e-3);
    }
}

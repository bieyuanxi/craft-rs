//! Production `craft-sim/src/separation.rs` grid/pair/accumulation kernel, ported to the
//! clean-slate v2 probe (same constants, cell layout, neighbor order, pair impulse/damage math).
//!
//! Only the pure spatial/collision kernel is here; the ECS apply path in `native.rs` adapts
//! production apply semantics but currently skips death removal/squad morale/terrain height.

#![allow(dead_code)]

use craft_core::Vec2;
use craft_nav::NavGrid;
use craft_sim_kernel::{UnitKind, effective_damage};

pub(crate) const SEPARATION_FACTOR: f32 = 0.5;
pub(crate) const SEP_MAX_SPEED: f32 = 4.0;
pub(crate) const IMPACT_MIN_CLOSING: f32 = 0.8;
pub(crate) const IMPACT_RESTITUTION: f32 = 0.15;
pub(crate) const IMPACT_DAMAGE_COEF: f32 = 3.2;
pub(crate) const IMPACT_MORALE_COEF: f32 = 0.0006;
pub(crate) const IMPACT_DISRUPTION_GAIN: f32 = 4.0;
pub(crate) const IMPACT_MAX_KNOCKBACK_SPEED: f32 = 6.0;
pub(crate) const IMPACT_KNOCKBACK_FRICTION: f32 = 6.0;
pub(crate) const IMPACT_COOLDOWN: f32 = 0.45;

pub(crate) const MOMENTUM_TRACK_TIME: f32 = 0.2;
pub(crate) const STAGGER_RECOVERY_TIME: f32 = 0.8;
pub(crate) const STAGGER_SPEED_SLOW: f32 = 0.8;
pub(crate) const IMPACT_COOLDOWN_PUB: f32 = IMPACT_COOLDOWN;

#[derive(Clone, Copy)]
pub(crate) struct SepUnit {
    pub(crate) pos: Vec2,
    pub(crate) radius: f32,
    pub(crate) mass: f32,
    pub(crate) speed: f32,
    pub(crate) team: u8,
    pub(crate) kind: UnitKind,
    pub(crate) impact_cooldown: f32,
    pub(crate) momentum: Vec2,
    pub(crate) knockback: Vec2,
    /// 原始单位下标（用于重合单位推开方向的确定性哈希，保持与旧实现一致）。
    pub(crate) unit_idx: u32,
}

impl SepUnit {
    pub(crate) fn placeholder() -> Self {
        Self {
            pos: Vec2::new(f32::NAN, f32::NAN),
            radius: 0.0,
            mass: 1e-4,
            speed: 0.5,
            team: 0,
            kind: UnitKind::Swordsman,
            impact_cooldown: 0.0,
            momentum: Vec2::ZERO,
            knockback: Vec2::ZERO,
            unit_idx: u32::MAX,
        }
    }
}

/// 分离/碰撞阶段对单个单位的累积结果（用于确定性并行归约）。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SepUnitAccum {
    /// 几何分离位移（m）。
    pub(crate) disp: Vec2,
    /// 碰撞交换后的动量变化 Δp（质量 × 速度）。
    pub(crate) impulse: Vec2,
    /// 撞击强度（按自身速度归一的冲量速度损失，用于失调与冲势消耗）。
    pub(crate) impact: f32,
    /// 撞击伤害（仅敌方单位之间结算）。
    pub(crate) damage: f32,
}

/// 分离累积写入目标：串行路径写稠密缓冲，并行分片路径写带世代戳的稀疏缓冲。
pub(crate) trait SepAccumSink {
    fn accum_mut(&mut self, idx: usize) -> &mut SepUnitAccum;
}

struct DenseSink<'a> {
    data: &'a mut [SepUnitAccum],
}

impl SepAccumSink for DenseSink<'_> {
    #[inline]
    fn accum_mut(&mut self, idx: usize) -> &mut SepUnitAccum {
        &mut self.data[idx]
    }
}

/// 并行分片累积缓冲：仅记录本 tick 实际发生重叠/碰撞的单位，避免每 tick 清零并归约整块稠密数组。
#[derive(Default)]
pub(crate) struct SepSparseAccum {
    pub(crate) values: Vec<SepUnitAccum>,
    pub(crate) stamps: Vec<u32>,
    pub(crate) touched: Vec<u32>,
    pub(crate) epoch: u32,
}

impl SepSparseAccum {
    pub(crate) fn begin_tick(&mut self, dense: usize) {
        if self.values.len() != dense {
            self.values.clear();
            self.values.resize(dense, SepUnitAccum::default());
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
}

impl SepAccumSink for SepSparseAccum {
    #[inline]
    fn accum_mut(&mut self, idx: usize) -> &mut SepUnitAccum {
        if self.stamps[idx] != self.epoch {
            self.stamps[idx] = self.epoch;
            self.values[idx] = SepUnitAccum::default();
            self.touched.push(idx as u32);
        }
        &mut self.values[idx]
    }
}

/// 群体分离/弹丸命中共用的稠密网格（按单元顺序确定性遍历，避免逐单位哈希查询与排序）。
///
/// 单元边长 ≥ 2×最大单位半径，因此可能发生重叠的两个单位必位于同格或相邻（8 邻域）格；
/// 采用同格无序对 + 4 个正向邻格的组合，使每个无序对恰好计算一次。
/// 存储采用每格链表头 + 每稠密单位 next 下标（逆序插入保持 bucket 内稠密下标升序），
/// 相比 CSR 省掉计数前缀/回填两趟与 start/end 双数组，内存和随机写更少。
pub(crate) const SEP_CELL_EMPTY: u32 = u32::MAX;
const SEP_CELL_SEEN: u32 = u32::MAX - 1;

pub(crate) struct SepGrid {
    pub(crate) cell_size: f32,
    pub(crate) origin: Vec2,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    /// 每格 bucket 链表头（`SEP_CELL_EMPTY` 为空；构建中间态用 `SEP_CELL_SEEN` 标记占用）。
    heads: Vec<u32>,
    /// 每稠密单位在同格 bucket 链表中的下一个稠密下标（升序链）。
    next: Vec<u32>,
    /// 每个稠密单位所属单元下标（`SEP_CELL_EMPTY` 表示位置非有限，不进入任何 bucket）。
    pub(crate) dense_cells: Vec<u32>,
    /// 按首次出现（单位 id 升序）记录本步占用过的单元下标（确定性）。
    pub(crate) touched: Vec<u32>,
}

impl SepGrid {
    pub(crate) fn new() -> Self {
        Self {
            cell_size: 0.0,
            origin: Vec2::ZERO,
            cols: 0,
            rows: 0,
            heads: Vec::new(),
            next: Vec::new(),
            dense_cells: Vec::new(),
            touched: Vec::new(),
        }
    }

    pub(crate) fn reset_geometry(&mut self, nav: &NavGrid, max_radius: f32) {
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
        // 分离网格边长取略大于最大单位半径：最大单位对间距 2*max_radius 仍在 2 格邻域内，
        // 相比原先 2*max_radius 的格宽可显著减少稠密战团中的候选对数量。
        let mut cs = (max_radius + 0.05).max(0.5);
        let max_cells = 1_048_576usize;
        let mut cols = 1usize;
        let mut rows = 1usize;
        if width_m.is_finite() && depth_m.is_finite() && width_m > 0.0 && depth_m > 0.0 {
            loop {
                cols = ((width_m / cs).ceil() as usize).max(1);
                rows = ((depth_m / cs).ceil() as usize).max(1);
                if cols.saturating_mul(rows) <= max_cells || cs > 1e9 {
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
            let cell_count = cols.saturating_mul(rows);
            self.heads = vec![SEP_CELL_EMPTY; cell_count];
            self.touched.clear();
        } else {
            for &idx in &self.touched {
                self.heads[idx as usize] = SEP_CELL_EMPTY;
            }
            self.touched.clear();
        }
    }

    /// 按 `sep_units` 顺序重建网格：同格 bucket 内保持稠密下标升序（与逐格 push 顺序一致）。
    pub(crate) fn build(&mut self, nav: &NavGrid, max_radius: f32, sep_units: &[SepUnit]) {
        self.reset_geometry(nav, max_radius);
        let dense = sep_units.len();
        let Self {
            cols,
            rows,
            cell_size,
            origin,
            heads,
            next,
            dense_cells,
            touched,
        } = self;
        if dense_cells.len() != dense {
            dense_cells.resize(dense, SEP_CELL_EMPTY);
        }
        if next.len() != dense {
            next.resize(dense, SEP_CELL_EMPTY);
        }
        if *cols == 0 || *rows == 0 {
            return;
        }
        let inv = 1.0 / *cell_size;
        let ox = origin.x;
        let oz = origin.y;
        let cols_val = *cols;
        let max_cx = (cols_val - 1) as f32;
        let max_cz = (*rows - 1) as f32;
        // 第一遍按稠密顺序计算 cell，并保持 touched 的首次出现顺序。
        for (dense_idx, su) in sep_units.iter().enumerate() {
            let pos = su.pos;
            dense_cells[dense_idx] = SEP_CELL_EMPTY;
            if !pos.is_finite() {
                continue;
            }
            let fx = ((pos.x - ox) * inv).floor();
            let fz = ((pos.y - oz) * inv).floor();
            if !fx.is_finite() || !fz.is_finite() {
                continue;
            }
            let cx = fx.clamp(0.0, max_cx) as usize;
            let cz = fz.clamp(0.0, max_cz) as usize;
            let cell_idx = cz * cols_val + cx;
            dense_cells[dense_idx] = cell_idx as u32;
            if heads[cell_idx] == SEP_CELL_EMPTY {
                heads[cell_idx] = SEP_CELL_SEEN;
                touched.push(cell_idx as u32);
            }
        }
        // 第二遍逆序插入链表头：最终链表从最小稠密下标开始按升序链接。
        for dense_idx in (0..dense).rev() {
            let cell = dense_cells[dense_idx];
            if cell == SEP_CELL_EMPTY {
                continue;
            }
            let cell_usize = cell as usize;
            let old = heads[cell_usize];
            next[dense_idx] = if old == SEP_CELL_SEEN {
                SEP_CELL_EMPTY
            } else {
                old
            };
            heads[cell_usize] = dense_idx as u32;
        }
    }

    #[inline]
    pub(crate) fn bucket_head(&self, cx: i32, cz: i32) -> Option<u32> {
        if cx < 0 || cz < 0 || cx as usize >= self.cols || cz as usize >= self.rows {
            return None;
        }
        let idx = cz as usize * self.cols + cx as usize;
        let head = self.heads[idx];
        if head == SEP_CELL_EMPTY {
            None
        } else {
            Some(head)
        }
    }

    #[inline]
    pub(crate) fn next_in_bucket(&self, dense_idx: u32) -> u32 {
        self.next[dense_idx as usize]
    }
}

/// 两个 id 重合时的确定性推开方向（单位向量）。
/// 分离网格格宽略大于最大单位半径，最大单位对间距 2*max_radius 需覆盖 ±2 格邻域；
/// 取规范半平面（dx>0 或 dx==0&&dz>0）的 12 个方向，保证每个无序对恰好配对一次。
const SEP_NEIGHBOR_DIRS: [(i32, i32); 12] = [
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

/// 在指定 touched 单元分片上累积单位分离位移与动量碰撞结果（同时服务于单线程与并行分片路径）。
/// `sep_units` 为按存活单位构造的紧凑快照，`cells` 中的 bucket 为稠密下标升序链表。
pub(crate) fn accumulate_separation_chunk<S: SepAccumSink>(
    sep_units: &[SepUnit],
    sep_grid: &SepGrid,
    cells: &[u32],
    strength: f32,
    out: &mut S,
) {
    let cols = sep_grid.cols as i32;
    let rows = sep_grid.rows as i32;
    if cols == 0 || rows == 0 {
        return;
    }
    let cols_usize = cols as usize;
    let heads = &sep_grid.heads;
    let next = &sep_grid.next;
    // 与 SEP_NEIGHBOR_DIRS 顺序一一对应的线性下标偏移 (dz * cols + dx)。
    let neighbor_offsets = [
        cols as isize,
        2 * cols as isize,
        -2 * cols as isize + 1,
        -cols as isize + 1,
        1,
        cols as isize + 1,
        2 * cols as isize + 1,
        -2 * cols as isize + 2,
        -cols as isize + 2,
        2,
        cols as isize + 2,
        2 * cols as isize + 2,
    ];
    for &cell_idx in cells {
        let cell_usize = cell_idx as usize;
        let head = heads[cell_usize];
        if head == SEP_CELL_EMPTY {
            continue;
        }
        let cx = (cell_idx as i32) % cols;
        let cz = (cell_idx as i32) / cols;
        // 内部单元（距边界 ≥2 格）直接使用线性偏移，跳过逐邻格边界判断。
        let interior = cx >= 2 && cx + 2 < cols && cz >= 2 && cz + 2 < rows;
        // 大多数占用格仅 1 个单位：单格快路径预取 i/ui，避免每个邻格重复解引用/循环。
        if next[head as usize] == SEP_CELL_EMPTY {
            let i = head as usize;
            let ui = &sep_units[i];
            if interior {
                for &off in &neighbor_offsets {
                    let nidx = (cell_idx as isize + off) as usize;
                    let mut j_raw = heads[nidx];
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_sep_pair(out, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                }
            } else {
                for &(dx, dz) in &SEP_NEIGHBOR_DIRS {
                    let nx = cx + dx;
                    let nz = cz + dz;
                    if nx < 0 || nz < 0 || nx >= cols || nz >= rows {
                        continue;
                    }
                    let nidx = nz as usize * cols_usize + nx as usize;
                    let mut j_raw = heads[nidx];
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_sep_pair(out, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                }
            }
            continue;
        }
        // 同格无序对：i 升序、j 为后续升序链，保持与扁平 bucket[a+1..] 完全一致。
        let mut i_raw = head;
        while i_raw != SEP_CELL_EMPTY {
            let i = i_raw as usize;
            let ui = &sep_units[i];
            let mut j_raw = next[i];
            while j_raw != SEP_CELL_EMPTY {
                let j = j_raw as usize;
                accumulate_sep_pair(out, i, j, ui, &sep_units[j], strength);
                j_raw = next[j];
            }
            i_raw = next[i];
        }
        if interior {
            for &off in &neighbor_offsets {
                let nidx = (cell_idx as isize + off) as usize;
                let nhead = heads[nidx];
                if nhead == SEP_CELL_EMPTY {
                    continue;
                }
                let mut i_raw = head;
                while i_raw != SEP_CELL_EMPTY {
                    let i = i_raw as usize;
                    let ui = &sep_units[i];
                    let mut j_raw = nhead;
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_sep_pair(out, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                    i_raw = next[i];
                }
            }
        } else {
            for &(dx, dz) in &SEP_NEIGHBOR_DIRS {
                let nx = cx + dx;
                let nz = cz + dz;
                if nx < 0 || nz < 0 || nx >= cols || nz >= rows {
                    continue;
                }
                let nidx = nz as usize * cols_usize + nx as usize;
                let nhead = heads[nidx];
                if nhead == SEP_CELL_EMPTY {
                    continue;
                }
                let mut i_raw = head;
                while i_raw != SEP_CELL_EMPTY {
                    let i = i_raw as usize;
                    let ui = &sep_units[i];
                    let mut j_raw = nhead;
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_sep_pair(out, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                    i_raw = next[i];
                }
            }
        }
    }
}

/// 对一个无序单位对施加对称质量加权分离推力与动量碰撞结算（基于同一份位置/动量快照）。
#[inline]
pub(crate) fn accumulate_sep_pair<S: SepAccumSink>(
    out: &mut S,
    i: usize,
    j: usize,
    ui: &SepUnit,
    uj: &SepUnit,
    strength: f32,
) {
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
        (pair_push_dir(ui.unit_idx, uj.unit_idx), 0.0)
    };
    let overlap = min_dist - dist;
    // 质量按兵种等效质量；重单位被推开的比例更小。
    let m_i = ui.mass;
    let m_j = uj.mass;
    let inv = 1.0 / (m_i + m_j);
    let factor = overlap * SEPARATION_FACTOR * strength;
    let disp_i = dir * (factor * m_j * inv);
    let disp_j = dir * (factor * m_i * inv);
    out.accum_mut(i).disp += disp_i;
    out.accum_mut(j).disp -= disp_j;

    // 动量碰撞：仅在双方都未处于撞击冷却且沿法向接近时结算冲量/伤害。
    if ui.impact_cooldown > 0.0 || uj.impact_cooldown > 0.0 {
        return;
    }
    if ui.momentum.length_squared() <= 1e-8 && uj.momentum.length_squared() <= 1e-8 {
        return;
    }
    // 用动量直接比较法向接近速度，避免逐对除法：
    // closing = (v_j - v_i)·dir = ((p_j*m_i - p_i*m_j)·dir) / (m_i*m_j)。
    let rel_p = uj.momentum * m_i - ui.momentum * m_j;
    let closing_scaled = rel_p.dot(dir);
    if !closing_scaled.is_finite() || closing_scaled <= IMPACT_MIN_CLOSING * m_i * m_j {
        return;
    }
    // 冲量 J = (1+e) * closing * m_eff = (1+e) * closing_scaled / (m_i + m_j)。
    let impulse = (1.0 + IMPACT_RESTITUTION) * closing_scaled * inv;
    if !impulse.is_finite() || impulse <= 0.0 {
        return;
    }
    let dp = dir * impulse;
    // 失调/冲势消耗：按各自基础移速归一的冲量速度损失（轻单位更高）。
    let ratio_i = (impulse / m_i) / ui.speed;
    let ratio_j = (impulse / m_j) / uj.speed;
    let (damage_i, damage_j) = if ui.team != uj.team {
        let raw_i = impulse * (m_j * inv) * IMPACT_DAMAGE_COEF;
        let raw_j = impulse * (m_i * inv) * IMPACT_DAMAGE_COEF;
        (
            effective_damage(uj.kind, ui.kind, raw_i, false),
            effective_damage(ui.kind, uj.kind, raw_j, false),
        )
    } else {
        (0.0, 0.0)
    };
    {
        let acc_i = out.accum_mut(i);
        acc_i.impulse += dp;
        acc_i.impact += ratio_i;
        if ui.team != uj.team {
            acc_i.damage += damage_i;
        }
    }
    {
        let acc_j = out.accum_mut(j);
        acc_j.impulse -= dp;
        acc_j.impact += ratio_j;
        if ui.team != uj.team {
            acc_j.damage += damage_j;
        }
    }
}

pub(crate) fn pair_push_dir(a: u32, b: u32) -> Vec2 {
    let mut h = (a as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (b as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    let angle = (h % 6283) as f32 / 1000.0;
    Vec2::new(angle.cos(), angle.sin())
}

/// Terrain-legal planar movement ported from production `steer.rs::try_move_xz`.
pub(crate) fn try_move_xz(nav: &NavGrid, cur: Vec2, desired: Vec2) -> Vec2 {
    if !cur.is_finite() || !desired.is_finite() {
        return cur;
    }
    let Some(mut cell) = nav.world_to_cell(cur) else {
        return cur;
    };
    if !nav.is_walkable(cell.0, cell.1) {
        return cur;
    }
    let delta = desired - cur;
    let dist = delta.length();
    if !dist.is_finite() || dist <= 1e-9 {
        return cur;
    }
    let max_seg = (nav.cell_size() * 0.5).max(0.25);
    if dist <= max_seg {
        return try_move_xz_segment(nav, cur, cell, desired);
    }
    let dir = delta / dist;
    let steps = ((dist / max_seg).ceil() as usize).clamp(2, 64);
    let seg_len = dist / steps as f32;
    let mut pos = cur;
    for step in 0..steps {
        let target = if step + 1 == steps {
            desired
        } else {
            pos + dir * seg_len
        };
        let next = try_move_xz_segment(nav, pos, cell, target);
        if (next - pos).length() <= 1e-6 {
            break;
        }
        pos = next;
        let Some(next_cell) = nav.world_to_cell(pos) else {
            break;
        };
        cell = next_cell;
    }
    pos
}

fn try_move_xz_segment(nav: &NavGrid, cur: Vec2, cur_cell: (i32, i32), desired: Vec2) -> Vec2 {
    let legal = |cand: Vec2| -> bool {
        match nav.world_to_cell(cand) {
            Some(cell) if cell == cur_cell => true,
            Some(cell) => nav.is_walkable(cell.0, cell.1) && nav.can_step(cur_cell, cell),
            None => false,
        }
    };
    if legal(desired) {
        return desired;
    }
    let slide_x = Vec2::new(desired.x, cur.y);
    if (slide_x.x - cur.x).abs() > 1e-6 && legal(slide_x) {
        return slide_x;
    }
    let slide_z = Vec2::new(cur.x, desired.y);
    if (slide_z.y - cur.y).abs() > 1e-6 && legal(slide_z) {
        return slide_z;
    }
    cur
}

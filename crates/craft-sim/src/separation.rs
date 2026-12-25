use super::*;
use crate::parallel::shard_range;
use crate::tuning::*;

/// 分离/碰撞阶段的紧凑几何快照：只保留候选对筛选热路径需要的字段。
/// 质量/速度/阵营/动量等仅在真实重叠/碰撞时才从原始 `Unit` 读取，避免每 tick
/// 为全部存活单位拷贝约 40B 冷字段，同时让相邻格随机访问的工作集缩小到 16B/单位。
#[derive(Clone, Copy)]
pub(crate) struct SepUnit {
    pub(crate) pos: Vec2,
    pub(crate) radius: f32,
    /// 原始单位下标（用于碰撞属性查询与重合单位推开方向的确定性哈希）。
    pub(crate) unit_idx: u32,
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
    values: Vec<SepUnitAccum>,
    stamps: Vec<u32>,
    touched: Vec<u32>,
    epoch: u32,
}

impl SepSparseAccum {
    fn begin_tick(&mut self, dense: usize) {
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
/// 存储采用每格头/尾双数组 + 每稠密单位 next 下标，按稠密下标升序单遍正向追加，
/// 同时保持 bucket 内升序与 touched 首次出现顺序；不再需要临时 dense_cells 数组或第二遍重建。
pub(crate) const SEP_CELL_EMPTY: u32 = u32::MAX;

pub(crate) struct SepGrid {
    pub(crate) cell_size: f32,
    pub(crate) origin: Vec2,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    /// Global max radius used to size this grid build (for compact neighbor selection).
    pub(crate) grid_max_radius: f32,
    /// 每格 bucket 链表头（`SEP_CELL_EMPTY` 为空）。
    heads: Vec<u32>,
    /// 每格 bucket 链表尾（仅用于单遍正向追加，首次触碰时覆盖旧值）。
    tails: Vec<u32>,
    /// 每稠密单位在同格 bucket 链表中的下一个稠密下标（升序链）。
    next: Vec<u32>,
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
            grid_max_radius: 0.0,
            heads: Vec::new(),
            tails: Vec::new(),
            next: Vec::new(),
            touched: Vec::new(),
        }
    }

    pub(crate) fn reset_geometry(&mut self, nav: &NavGrid, max_radius: f32) {
        self.grid_max_radius = max_radius.max(0.0);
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
            self.tails = vec![SEP_CELL_EMPTY; cell_count];
            self.touched.clear();
        } else {
            for &idx in &self.touched {
                self.heads[idx as usize] = SEP_CELL_EMPTY;
            }
            self.touched.clear();
        }
        self.next.clear();
    }

    /// 按 `sep_units` 顺序单遍重建网格：同格 bucket 内保持稠密下标升序（与逐格 push 顺序一致）。
    pub(crate) fn build(&mut self, nav: &NavGrid, max_radius: f32, sep_units: &[SepUnit]) {
        self.reset_geometry(nav, max_radius);
        let dense = sep_units.len();
        let Self {
            cols,
            rows,
            cell_size,
            origin,
            heads,
            tails,
            next,
            touched,
            ..
        } = self;
        next.clear();
        next.resize(dense, SEP_CELL_EMPTY);
        if *cols == 0 || *rows == 0 {
            return;
        }
        let inv = 1.0 / *cell_size;
        let ox = origin.x;
        let oz = origin.y;
        let cols_val = *cols;
        let max_cx = (cols_val - 1) as f32;
        let max_cz = (*rows - 1) as f32;
        for (dense_idx, su) in sep_units.iter().enumerate() {
            let pos = su.pos;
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
            let idx = dense_idx as u32;
            let head = heads[cell_idx];
            if head == SEP_CELL_EMPTY {
                heads[cell_idx] = idx;
                tails[cell_idx] = idx;
                touched.push(cell_idx as u32);
            } else {
                let tail = tails[cell_idx];
                next[tail as usize] = idx;
                tails[cell_idx] = idx;
            }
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

/// When the grid cell size is at least `2 * max_radius`, only the four positive
/// half-plane adjacent cells can contain an overlapping pair; `distance >= 2R`
/// cannot overlap. This avoids scanning the eight `|delta| == 2` neighbor cells
/// (common on large maps where `MAX_SEP_CELLS` forces cell size up).
const SEP_NEIGHBOR_DIRS_COMPACT: [(i32, i32); 4] = [(0, 1), (1, -1), (1, 0), (1, 1)];

/// Dispatch compact (4-neighbor) vs wide (12-neighbor) at the whole-chunk level, and
/// monomorphize each loop body with a compile-time neighbor count so the wide path keeps
/// the original fixed-array code generation on all platforms.
#[inline(always)]
fn accumulate_separation_chunk_n<const N: usize, S: SepAccumSink>(
    sep_units: &[SepUnit],
    units: &[Unit],
    sep_grid: &SepGrid,
    cells: &[u32],
    strength: f32,
    dirs: &'static [(i32, i32); N],
    out: &mut S,
) {
    let cols = sep_grid.cols as i32;
    let rows = sep_grid.rows as i32;
    let cols_usize = cols as usize;
    let heads = &sep_grid.heads;
    let next = &sep_grid.next;
    let neighbor_offsets: [isize; N] = std::array::from_fn(|i| {
        let (dx, dz) = dirs[i];
        dz as isize * cols as isize + dx as isize
    });
    let border = if N == 4 { 1 } else { 2 };
    for &cell_idx in cells {
        let cell_usize = cell_idx as usize;
        let head = heads[cell_usize];
        if head == SEP_CELL_EMPTY {
            continue;
        }
        let cx = (cell_idx as i32) % cols;
        let cz = (cell_idx as i32) / cols;
        // 内部单元（距边界 ≥border 格）直接使用线性偏移，跳过逐邻格边界判断。
        let interior = cx >= border && cx + border < cols && cz >= border && cz + border < rows;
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
                        accumulate_sep_pair(out, units, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                }
            } else {
                for &(dx, dz) in dirs {
                    let nx = cx + dx;
                    let nz = cz + dz;
                    if nx < 0 || nz < 0 || nx >= cols || nz >= rows {
                        continue;
                    }
                    let nidx = nz as usize * cols_usize + nx as usize;
                    let mut j_raw = heads[nidx];
                    while j_raw != SEP_CELL_EMPTY {
                        let j = j_raw as usize;
                        accumulate_sep_pair(out, units, i, j, ui, &sep_units[j], strength);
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
                accumulate_sep_pair(out, units, i, j, ui, &sep_units[j], strength);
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
                        accumulate_sep_pair(out, units, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                    i_raw = next[i];
                }
            }
        } else {
            for &(dx, dz) in dirs {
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
                        accumulate_sep_pair(out, units, i, j, ui, &sep_units[j], strength);
                        j_raw = next[j];
                    }
                    i_raw = next[i];
                }
            }
        }
    }
}

/// 在指定 touched 单元分片上累积单位分离位移与动量碰撞结果（同时服务于单线程与并行分片路径）。
/// `sep_units` 为按存活单位构造的紧凑快照，`cells` 中的 bucket 为稠密下标升序链表。
pub(crate) fn accumulate_separation_chunk<S: SepAccumSink>(
    sep_units: &[SepUnit],
    units: &[Unit],
    sep_grid: &SepGrid,
    cells: &[u32],
    strength: f32,
    out: &mut S,
) {
    if sep_grid.cols == 0 || sep_grid.rows == 0 {
        return;
    }
    if sep_grid.cell_size >= 2.0 * sep_grid.grid_max_radius {
        accumulate_separation_chunk_n::<4, S>(
            sep_units,
            units,
            sep_grid,
            cells,
            strength,
            &SEP_NEIGHBOR_DIRS_COMPACT,
            out,
        );
    } else {
        accumulate_separation_chunk_n::<12, S>(
            sep_units,
            units,
            sep_grid,
            cells,
            strength,
            &SEP_NEIGHBOR_DIRS,
            out,
        );
    }
}

/// 对一个无序单位对施加对称质量加权分离推力与动量碰撞结算（基于同一份位置/动量快照）。
///
/// 绝大多数候选对（>99.6%）不重叠：这里只保留半径/距离筛选并强制内联，
/// 重叠后的质量/动量碰撞结算拆到独立 out-of-line 函数，避免热循环巨大的代码体积。
#[inline(always)]
pub(crate) fn accumulate_sep_pair<S: SepAccumSink>(
    out: &mut S,
    units: &[Unit],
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
    accumulate_sep_pair_overlap(out, units, i, j, ui, uj, min_dist, offset, d2, strength);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn accumulate_sep_pair_overlap<S: SepAccumSink>(
    out: &mut S,
    units: &[Unit],
    i: usize,
    j: usize,
    ui: &SepUnit,
    uj: &SepUnit,
    min_dist: f32,
    offset: Vec2,
    d2: f32,
    strength: f32,
) {
    let (dir, dist) = if d2 > 1e-12 {
        let d = d2.sqrt();
        (offset / d, d)
    } else {
        (pair_push_dir(ui.unit_idx, uj.unit_idx), 0.0)
    };
    let overlap = min_dist - dist;
    let unit_i = &units[ui.unit_idx as usize];
    let unit_j = &units[uj.unit_idx as usize];
    let kind_i = unit_i.kind;
    let kind_j = unit_j.kind;
    // 质量按兵种等效质量；重单位被推开的比例更小。
    let m_i = kind_i.def().mass.max(1e-4);
    let m_j = kind_j.def().mass.max(1e-4);
    let inv = 1.0 / (m_i + m_j);
    let factor = overlap * SEPARATION_FACTOR * strength;
    let disp_i = dir * (factor * m_j * inv);
    let disp_j = dir * (factor * m_i * inv);
    out.accum_mut(i).disp += disp_i;
    out.accum_mut(j).disp -= disp_j;

    // 动量碰撞：仅在双方都未处于撞击冷却且沿法向接近时结算冲量/伤害。
    if unit_i.impact_cooldown > 0.0 || unit_j.impact_cooldown > 0.0 {
        return;
    }
    if unit_i.momentum.length_squared() <= 1e-8 && unit_j.momentum.length_squared() <= 1e-8 {
        return;
    }
    // 用动量直接比较法向接近速度，避免逐对除法：
    // closing = (v_j - v_i)·dir = ((p_j*m_i - p_i*m_j)·dir) / (m_i*m_j)。
    let rel_p = unit_j.momentum * m_i - unit_i.momentum * m_j;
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
    let ratio_i = (impulse / m_i) / kind_i.def().stats.speed.max(0.5);
    let ratio_j = (impulse / m_j) / kind_j.def().stats.speed.max(0.5);
    let enemy = unit_i.team != unit_j.team;
    let (damage_i, damage_j) = if enemy {
        let raw_i = impulse * (m_j * inv) * IMPACT_DAMAGE_COEF;
        let raw_j = impulse * (m_i * inv) * IMPACT_DAMAGE_COEF;
        (
            effective_damage(kind_j, kind_i, raw_i, false),
            effective_damage(kind_i, kind_j, raw_j, false),
        )
    } else {
        (0.0, 0.0)
    };
    {
        let acc_i = out.accum_mut(i);
        acc_i.impulse += dp;
        acc_i.impact += ratio_i;
        if enemy {
            acc_i.damage += damage_i;
        }
    }
    {
        let acc_j = out.accum_mut(j);
        acc_j.impulse -= dp;
        acc_j.impact += ratio_j;
        if enemy {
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

impl SimWorld {
    pub(crate) fn separation_active(&self) -> bool {
        let strength = self.config.separation_strength;
        strength.is_finite() && strength > 0.0 && self.alive_unit_count > 0
    }

    #[inline]
    pub(crate) fn sep_query_cell(&self, p: Vec2) -> (usize, usize) {
        let grid = &self.sep_grid;
        let inv = 1.0 / grid.cell_size;
        let fx = ((p.x - grid.origin.x) * inv).floor();
        let fz = ((p.y - grid.origin.y) * inv).floor();
        let max_x = (grid.cols - 1) as f32;
        let max_z = (grid.rows - 1) as f32;
        let cx = if fx.is_nan() || fx <= 0.0 {
            0
        } else if fx >= max_x {
            grid.cols - 1
        } else {
            fx as usize
        };
        let cz = if fz.is_nan() || fz <= 0.0 {
            0
        } else if fz >= max_z {
            grid.rows - 1
        } else {
            fz as usize
        };
        (cx, cz)
    }

    /// 查询 XZ 矩形内单位 id（升序去重）：优先复用分离阶段的扁平网格与紧凑快照。
    pub(crate) fn query_units_aabb(&self, min: Vec2, max: Vec2, out: &mut Vec<u32>) {
        if !self.sep_grid_valid || self.sep_units.is_empty() || self.sep_grid.cols == 0 {
            self.spatial.query_aabb(min, max, out);
            return;
        }
        out.clear();
        let lo = Vec2::new(min.x.min(max.x), min.y.min(max.y));
        let hi = Vec2::new(min.x.max(max.x), min.y.max(max.y));
        if !lo.is_finite() || !hi.is_finite() {
            return;
        }
        let slack = self.sep_query_slack.max(0.0);
        let query_lo = lo - Vec2::splat(slack);
        let query_hi = hi + Vec2::splat(slack);
        let (cx0, cz0) = self.sep_query_cell(query_lo);
        let (cx1, cz1) = self.sep_query_cell(query_hi);
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                let Some(mut dense_idx) = self.sep_grid.bucket_head(cx as i32, cz as i32) else {
                    continue;
                };
                while dense_idx != SEP_CELL_EMPTY {
                    let su = &self.sep_units[dense_idx as usize];
                    if su.pos.x >= lo.x && su.pos.x <= hi.x && su.pos.y >= lo.y && su.pos.y <= hi.y
                    {
                        out.push(su.unit_idx);
                    }
                    dense_idx = self.sep_grid.next_in_bucket(dense_idx);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// 查询圆形范围内单位 id（升序去重）：优先复用分离阶段的扁平网格与紧凑快照。
    pub(crate) fn query_units_radius(&self, center: Vec2, radius: f32, out: &mut Vec<u32>) {
        if !self.sep_grid_valid || self.sep_units.is_empty() || self.sep_grid.cols == 0 {
            self.spatial.query_radius(center, radius, out);
            return;
        }
        out.clear();
        if !center.is_finite() || radius.is_nan() || radius < 0.0 {
            return;
        }
        let r2 = radius * radius;
        if radius.is_infinite() {
            for su in &self.sep_units {
                if (su.pos - center).length_squared() <= r2 {
                    out.push(su.unit_idx);
                }
            }
        } else {
            let slack = self.sep_query_slack.max(0.0);
            let lo = center - Vec2::splat(radius + slack);
            let hi = center + Vec2::splat(radius + slack);
            let (cx0, cz0) = self.sep_query_cell(lo);
            let (cx1, cz1) = self.sep_query_cell(hi);
            for cz in cz0..=cz1 {
                for cx in cx0..=cx1 {
                    let Some(mut dense_idx) = self.sep_grid.bucket_head(cx as i32, cz as i32)
                    else {
                        continue;
                    };
                    while dense_idx != SEP_CELL_EMPTY {
                        let su = &self.sep_units[dense_idx as usize];
                        if (su.pos - center).length_squared() <= r2 {
                            out.push(su.unit_idx);
                        }
                        dense_idx = self.sep_grid.next_in_bucket(dense_idx);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// 返回是否有单位位置发生变化（调用方据此判断空间哈希是否需重建）。
    pub(crate) fn apply_separation(&mut self, dt: f32) -> bool {
        let strength = if self.config.separation_strength.is_finite() {
            self.config.separation_strength.max(0.0)
        } else {
            0.0
        };
        if strength <= 0.0 || self.alive_unit_count == 0 {
            return false;
        }
        let mut sep_units = std::mem::take(&mut self.sep_units);
        sep_units.clear();
        sep_units.reserve(self.alive_unit_count);
        let mut max_radius = 0.0f32;
        self.sep_knockback_dense.clear();
        let hot = &self.hot_units;
        for (idx, (((&alive, &pos), &knockback), &radius)) in hot
            .alive
            .iter()
            .zip(&hot.pos)
            .zip(&hot.knockback)
            .zip(&hot.radius)
            .enumerate()
        {
            if alive == 0 {
                continue;
            }
            if knockback.length_squared() > 1e-12 {
                self.sep_knockback_dense.push(sep_units.len() as u32);
            }
            max_radius = max_radius.max(radius);
            sep_units.push(SepUnit {
                pos: Vec2::new(pos.x, pos.z),
                radius,
                unit_idx: idx as u32,
            });
        }
        self.sep_max_radius = max_radius;
        let dense = sep_units.len();
        if dense == 0 {
            self.sep_units = sep_units;
            self.sep_grid_valid = false;
            return false;
        }
        if self.sep_accum.len() != dense {
            self.sep_accum.clear();
            self.sep_accum.resize(dense, SepUnitAccum::default());
            self.sep_accum_dirty.clear();
        } else {
            // 仅重置上一 tick 实际写入过的累积槽位，避免每 tick 整块清零。
            for &dirty_idx in &self.sep_accum_dirty {
                self.sep_accum[dirty_idx as usize] = SepUnitAccum::default();
            }
            self.sep_accum_dirty.clear();
        }
        let max_disp = SEP_MAX_SPEED * dt;

        // 稠密网格按单元顺序遍历：同格无序对 + 4 个正向邻格，每个无序对仅计算一次，
        // 既避免逐单位哈希查询/排序分配，又保持确定性（网格尺寸与插入顺序均由 id 决定）。
        self.sep_grid.build(&self.nav_grid, max_radius, &sep_units);
        self.sep_grid_valid = true;
        let cells_len = self.sep_grid.touched.len();
        let parallel_path = dense >= SEP_PARALLEL_MIN_ALIVE && cells_len >= 2;
        if parallel_path {
            let words = (dense + 63) >> 6;
            self.sep_active_bits.clear();
            self.sep_active_bits.resize(words, 0);
            for &idx in &self.sep_knockback_dense {
                let idx = idx as usize;
                self.sep_active_bits[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
        if !parallel_path {
            let mut sink = DenseSink {
                data: self.sep_accum.as_mut_slice(),
            };
            accumulate_separation_chunk(
                &sep_units,
                &self.units,
                &self.sep_grid,
                &self.sep_grid.touched,
                strength,
                &mut sink,
            );
            // 稠密路径写入全部槽位，下一 tick 按脏列表整体重置。
            self.sep_accum_dirty.clear();
            self.sep_accum_dirty.extend(0..dense as u32);
        } else {
            // 固定逻辑分片（`min(4, touched 单元数)`，与历史 4 worker 分块/归约顺序完全一致）：
            // 物理 worker 数只决定哪个线程执行哪个分片；每分片写入独立复用缓冲，
            // 最后按固定分片顺序归约，保证 1/2/4/8 worker 与重复运行结果逐位一致。
            let shards = SEP_DETERMINISTIC_SHARDS.min(cells_len);
            let stage_pool = &self.stage_pool;
            let sep_grid_ref: &SepGrid = &self.sep_grid;
            let touched = &sep_grid_ref.touched;
            let sep_units_ref: &[SepUnit] = &sep_units;
            let units_ref: &[Unit] = &self.units;
            let sep_buffers = &mut self.sep_buffers;
            sep_buffers.resize_with(shards, SepSparseAccum::default);
            for buf in sep_buffers.iter_mut() {
                buf.begin_tick(dense);
            }
            stage_pool.run_shards(sep_buffers, |shard, local| {
                let cells = &touched[shard_range(cells_len, shards, shard)];
                accumulate_separation_chunk(
                    sep_units_ref,
                    units_ref,
                    sep_grid_ref,
                    cells,
                    strength,
                    local,
                );
            });
            // 按分片顺序归约每个单位实际被写入的贡献；未触碰分片等价于加零，保持浮点累加顺序一致。
            let Self {
                sep_buffers,
                sep_accum,
                sep_accum_dirty,
                sep_active_bits,
                ..
            } = self;
            for buf in sep_buffers.iter() {
                for &idx in &buf.touched {
                    let src = buf.values[idx as usize];
                    let dst = &mut sep_accum[idx as usize];
                    dst.disp += src.disp;
                    dst.impulse += src.impulse;
                    dst.impact += src.impact;
                    dst.damage += src.damage;
                    sep_accum_dirty.push(idx);
                    sep_active_bits[(idx as usize) >> 6] |= 1u64 << (idx & 63);
                }
            }
        }

        // 按 id 升序应用分离位移、击退位移、动量交换与撞击结算（确定性）。
        // 并行路径只处理活跃集合（稀疏累积 touched + 击退非零），位图扫描保证稠密下标升序。
        let mut active_dense = std::mem::take(&mut self.sep_active_dense);
        active_dense.clear();
        if parallel_path {
            for (word_idx, &word) in self.sep_active_bits.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    let idx = (word_idx << 6) + bit;
                    if idx < dense {
                        active_dense.push(idx as u32);
                    }
                    bits &= bits - 1;
                }
            }
        } else {
            active_dense.extend(0..dense as u32);
        }
        let mut changed = false;
        let knock_decay = (-IMPACT_KNOCKBACK_FRICTION * dt).exp();
        for &dense_idx_raw in &active_dense {
            let dense_idx = dense_idx_raw as usize;
            let su = sep_units[dense_idx];
            let idx = su.unit_idx as usize;
            let acc = self.sep_accum[dense_idx];
            if acc.disp.length_squared() <= 1e-12
                && acc.impulse.length_squared() <= 1e-12
                && acc.impact <= 0.0
                && acc.damage <= 0.0
                && self.hot_units.knockback[idx].length_squared() <= 1e-12
            {
                continue;
            }
            if !self.units[idx].alive {
                continue;
            }
            let cur = su.pos;
            let mut disp = acc.disp;
            let len = disp.length();
            if len.is_finite() && len > max_disp && len > 0.0 {
                disp = disp / len * max_disp;
            }
            if !disp.is_finite() {
                disp = Vec2::ZERO;
            }
            let unit_kind = self.units[idx].kind;
            let unit_def = unit_kind.def();
            let mass = unit_def.mass.max(1e-4);
            let base_speed = unit_def.stats.speed.max(0.5);
            let has_impact = acc.impact > 0.0 || acc.damage > 0.0;

            // 动量守恒：碰撞冲量分别改变双方动量与击退速度，并施加失调/冲锋消耗。
            {
                let u = &mut self.units[idx];
                if acc.impulse.is_finite() && acc.impulse.length_squared() > 0.0 {
                    let mut p = u.momentum + acc.impulse;
                    if !p.is_finite() {
                        p = Vec2::ZERO;
                    }
                    let max_p = mass * base_speed * 3.0;
                    let pl = p.length();
                    if pl > max_p && pl > 0.0 {
                        p = p / pl * max_p;
                    }
                    u.momentum = p;

                    let mut kb = self.hot_units.knockback[idx] + acc.impulse / mass;
                    if !kb.is_finite() {
                        kb = Vec2::ZERO;
                    }
                    let kbl = kb.length();
                    if kbl > IMPACT_MAX_KNOCKBACK_SPEED {
                        kb = kb / kbl * IMPACT_MAX_KNOCKBACK_SPEED;
                    }
                    self.hot_units.knockback[idx] = kb;
                }
                if has_impact {
                    u.impact_seq = u.impact_seq.wrapping_add(1);
                    u.stagger = (u.stagger + acc.impact.clamp(0.0, 1.0)).min(1.0);
                    if u.kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) {
                        // 冲撞消耗冲势：骑兵必须在减速/停顿后重新加速才能再次获得满冲锋。
                        u.charge = (u.charge - acc.impact * IMPACT_DISRUPTION_GAIN).max(0.0);
                    }
                    u.impact_cooldown = IMPACT_COOLDOWN;
                }
            }

            // 击退残余速度积分（与几何分离叠加），受地形合法性约束。
            let knock_disp = self.hot_units.knockback[idx] * dt;
            let knock_len = knock_disp.length();
            let desired = cur + disp + knock_disp;
            let new_xz = self.try_move_xz(cur, desired);
            let moved = new_xz - cur;
            if !moved.is_finite() {
                self.hot_units.knockback[idx] = Vec2::ZERO;
            } else if moved.length_squared() > 1e-12 {
                let old_y = self.hot_units.pos[idx].y;
                let new_y = match self.nav_grid.surface_height_at_world(new_xz) {
                    Some(h) if h.is_finite() => h,
                    _ => old_y,
                };
                self.hot_units
                    .set_pos(idx, Vec3::new(new_xz.x, new_y, new_xz.y));
                // 同步紧凑快照位置，供后续弹丸命中网格重建使用。
                sep_units[dense_idx].pos = new_xz;
                changed = true;
                // 击退被地形/墙体阻挡时快速衰减，避免持续顶墙。
                if knock_len > 1e-4 && moved.length() < knock_len * 0.25 {
                    self.hot_units.knockback[idx] *= 0.3;
                }
            } else if knock_len > 1e-4 || disp.length_squared() > 1e-12 {
                if knock_len > 0.01 {
                    self.hot_units.knockback[idx] *= 0.3;
                }
            }
            // 击退摩擦衰减。
            {
                let kb = self.hot_units.knockback[idx] * knock_decay;
                self.hot_units.knockback[idx] =
                    if kb.is_finite() && kb.length_squared() > 1e-4 {
                        kb
                    } else {
                        Vec2::ZERO
                    };
            }

            // 撞击伤害与轻量士气冲击（仅敌方对之间累积；友军为 0）。
            if acc.damage.is_finite() && acc.damage > 0.0 && self.units[idx].alive {
                self.apply_damage_to_unit(idx as u32, acc.damage);
                self.apply_morale_damage_to_unit(idx as u32, acc.damage * IMPACT_MORALE_COEF);
            }
        }
        self.sep_active_dense = active_dense;
        self.sep_units = sep_units;
        changed
    }

    // -----------------------------------------------------------------------
    // 战斗结算
    // -----------------------------------------------------------------------
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_nav::NavGrid;

    fn flat_nav() -> NavGrid {
        NavGrid::from_surface_heights(128, 128, 1.0, Vec2::ZERO, 1.0, vec![Some(0.0); 128 * 128])
    }

    fn mix(hash: &mut u64, value: u64) {
        *hash ^= value;
        *hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }

    fn separation_world_digest(world: &SimWorld) -> u64 {
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        for (idx, u) in world.units.iter().enumerate() {
            mix(&mut hash, idx as u64);
            mix(&mut hash, u.alive as u64);
            for value in [
                world.hot_units.pos[idx].x,
                world.hot_units.pos[idx].y,
                world.hot_units.pos[idx].z,
                u.yaw,
                u.hp,
                u.momentum.x,
                u.momentum.y,
                world.hot_units.knockback[idx].x,
                world.hot_units.knockback[idx].y,
                u.stagger,
                u.charge,
                u.impact_cooldown,
            ] {
                mix(&mut hash, value.to_bits() as u64);
            }
            mix(&mut hash, u.impact_seq as u64);
            mix(&mut hash, u.stuck_ticks as u64);
        }
        for acc in &world.sep_accum {
            for value in [
                acc.disp.x,
                acc.disp.y,
                acc.impulse.x,
                acc.impulse.y,
                acc.impact,
                acc.damage,
            ] {
                mix(&mut hash, value.to_bits() as u64);
            }
        }
        for su in &world.sep_units {
            mix(&mut hash, su.pos.x.to_bits() as u64);
            mix(&mut hash, su.pos.y.to_bits() as u64);
        }
        hash
    }

    fn run_dense_separation(workers: usize) -> (u64, usize, usize) {
        let config = SimConfig {
            separation_strength: 1.0,
            parallel_workers: Some(workers),
            ..SimConfig::default()
        };
        let mut world = SimWorld::with_seed(flat_nav(), config, 0x6767_5EED_C0DE);
        // 9000 个高度重叠的双阵营单位，确保触发分片并行阈值并产生几何分离与动量碰撞。
        for idx in 0..9000usize {
            let col = idx % 100;
            let row = idx / 100;
            let pos = Vec2::new(6.0 + col as f32 * 0.5, 6.0 + row as f32 * 0.5);
            world.spawn_unit(UnitKind::Swordsman, TeamId((col % 2) as u8), pos);
        }
        for (idx, u) in world.units.iter_mut().enumerate() {
            let dir = if idx % 3 == 0 { -1.0 } else { 1.0 };
            u.momentum = Vec2::new(dir * (0.6 + (idx % 5) as f32 * 0.2), 0.35);
        }
        for _ in 0..2 {
            let _ = world.apply_separation(1.0 / 32.0);
        }
        (
            separation_world_digest(&world),
            world.sep_units.len(),
            world.parallel_workers(),
        )
    }

    #[test]
    fn separation_result_is_identical_across_worker_counts() {
        let baseline = run_dense_separation(4);
        assert!(
            baseline.1 >= SEP_PARALLEL_MIN_ALIVE,
            "测试场景必须触发分片并行路径，实际 dense={}",
            baseline.1
        );
        assert_eq!(baseline.2, 4);
        for workers in [1usize, 2, 4, 8] {
            let result = run_dense_separation(workers);
            assert_eq!(result.2, workers, "应使用配置的物理 worker 数");
            assert_eq!(
                result.0, baseline.0,
                "separation 结果必须与物理 worker 数无关（workers={workers}）"
            );
            assert_eq!(result.1, baseline.1);
        }
        // 同 worker 数重复运行也必须逐位一致。
        assert_eq!(run_dense_separation(4).0, baseline.0);
    }

    #[test]
    fn compact_neighbor_scan_matches_wide_scan_and_skips_only_non_overlap_cells() {
        // 2048x512 grid forces the cell-size cap to double to >= 2*max_radius, taking the
        // four-neighbor compact path. Verify it produces bit-identical accumulation to the
        // full twelve-neighbor scan on the same buckets.
        let nav = NavGrid::from_surface_heights(
            2048,
            512,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 2048 * 512],
        );
        let mut world = SimWorld::with_seed(nav.clone(), SimConfig::default(), 0x5EED_1234);
        let mut units = Vec::with_capacity(600);
        for idx in 0..600usize {
            let col = idx % 30;
            let row = idx / 30;
            let x = 8.0 + col as f32 * 0.62 + (idx % 3) as f32 * 0.11;
            let z = 8.0 + row as f32 * 0.62 + (idx % 5) as f32 * 0.07;
            let kind = if idx % 29 == 0 {
                UnitKind::Cannon
            } else {
                UnitKind::Swordsman
            };
            let pos = Vec2::new(x, z);
            world.spawn_unit(kind, TeamId((idx % 2) as u8), pos);
            world.units[idx].momentum =
                Vec2::new((idx % 7) as f32 * 0.1, -((idx % 5) as f32) * 0.08);
            units.push(SepUnit {
                pos,
                radius: kind.default_stats().radius,
                unit_idx: idx as u32,
            });
        }
        let max_radius = units.iter().map(|u| u.radius).fold(0.0f32, f32::max);
        let mut grid = SepGrid::new();
        grid.build(&nav, max_radius, &units);
        assert!(
            grid.cell_size >= 2.0 * grid.grid_max_radius,
            "test must exercise compact neighbor path: cell={} max_radius={}",
            grid.cell_size,
            grid.grid_max_radius
        );

        let mut compact = vec![SepUnitAccum::default(); units.len()];
        {
            let mut sink = DenseSink { data: &mut compact };
            accumulate_separation_chunk(&units, &world.units, &grid, &grid.touched, 1.0, &mut sink);
        }

        // Force the wide twelve-neighbor traversal on the same grid/buckets for comparison.
        grid.grid_max_radius = grid.cell_size;
        let mut wide = vec![SepUnitAccum::default(); units.len()];
        {
            let mut sink = DenseSink { data: &mut wide };
            accumulate_separation_chunk(&units, &world.units, &grid, &grid.touched, 1.0, &mut sink);
        }

        for (idx, (a, b)) in compact.iter().zip(wide.iter()).enumerate() {
            assert_eq!(
                a.disp.to_array().map(f32::to_bits),
                b.disp.to_array().map(f32::to_bits),
                "disp #{idx}"
            );
            assert_eq!(
                a.impulse.to_array().map(f32::to_bits),
                b.impulse.to_array().map(f32::to_bits),
                "impulse #{idx}"
            );
            assert_eq!(a.impact.to_bits(), b.impact.to_bits(), "impact #{idx}");
            assert_eq!(a.damage.to_bits(), b.damage.to_bits(), "damage #{idx}");
        }
    }

    #[test]
    fn sparse_accum_matches_dense_for_overlapping_units() {
        let nav = flat_nav();
        let mut world = SimWorld::with_seed(nav.clone(), SimConfig::default(), 0x5EED_5678);
        let specs = [
            (
                Vec2::new(5.0, 5.0),
                TeamId(0),
                UnitKind::Swordsman,
                Vec2::new(1.0, 0.5),
                0.0,
                Vec2::new(0.3, -0.2),
            ),
            (
                Vec2::new(5.2, 5.1),
                TeamId(1),
                UnitKind::Cavalry,
                Vec2::new(-0.5, 0.75),
                0.0,
                Vec2::new(0.3, -0.2),
            ),
            (
                Vec2::new(5.4, 5.0),
                TeamId(1),
                UnitKind::Archer,
                Vec2::new(0.2, -0.3),
                0.0,
                Vec2::new(0.3, -0.2),
            ),
            (
                Vec2::new(5.15, 4.95),
                TeamId(0),
                UnitKind::RoseKnight,
                Vec2::new(-0.1, 0.1),
                0.0,
                Vec2::new(0.3, -0.2),
            ),
            (
                Vec2::new(5.1, 5.15),
                TeamId(1),
                UnitKind::Swordsman,
                Vec2::new(0.4, 0.4),
                0.1,
                Vec2::new(0.3, -0.2),
            ),
        ];
        let mut units = Vec::with_capacity(specs.len());
        for (idx, &(pos, team, kind, momentum, cooldown, knockback)) in specs.iter().enumerate() {
            world.spawn_unit(kind, team, pos);
            world.units[idx].momentum = momentum;
            world.units[idx].impact_cooldown = cooldown;
            world.hot_units.knockback[idx] = knockback;
            world.sync_hot_unit(idx);
            units.push(SepUnit {
                pos,
                radius: 0.5,
                unit_idx: idx as u32,
            });
        }
        let mut grid = SepGrid::new();
        grid.build(&nav, 0.5, &units);
        let mut dense = vec![SepUnitAccum::default(); units.len()];
        let mut dense_sink = DenseSink { data: &mut dense };
        accumulate_separation_chunk(
            &units,
            &world.units,
            &grid,
            &grid.touched,
            1.0,
            &mut dense_sink,
        );
        let mut sparse = SepSparseAccum::default();
        sparse.begin_tick(units.len());
        accumulate_separation_chunk(&units, &world.units, &grid, &grid.touched, 1.0, &mut sparse);
        for (i, dense_acc) in dense.iter().enumerate() {
            let sparse_acc = if sparse.stamps[i] == sparse.epoch {
                sparse.values[i]
            } else {
                SepUnitAccum::default()
            };
            assert_eq!(
                dense_acc.disp.to_array().map(f32::to_bits),
                sparse_acc.disp.to_array().map(f32::to_bits)
            );
            assert_eq!(
                dense_acc.impulse.to_array().map(f32::to_bits),
                sparse_acc.impulse.to_array().map(f32::to_bits)
            );
            assert_eq!(dense_acc.impact.to_bits(), sparse_acc.impact.to_bits());
            assert_eq!(dense_acc.damage.to_bits(), sparse_acc.damage.to_bits());
        }
    }
}

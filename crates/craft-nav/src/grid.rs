use craft_core::Vec2;

const MIN_CELL_SIZE: f32 = 1e-4;
const DEFAULT_CELL_SIZE: f32 = 1.0;
const STEP_EPS: f32 = 1e-5;

pub(crate) const NEIGHBORS: [(i32, i32); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

#[inline]
pub(crate) fn step_len(dx: i32, dz: i32) -> f32 {
    if dx != 0 && dz != 0 {
        std::f32::consts::SQRT_2
    } else {
        1.0
    }
}

#[derive(Clone, Debug)]
pub struct NavGrid {
    width: usize,
    depth: usize,
    cell_size: f32,
    /// `cell_size` 的倒数仅当其为精确 2 的幂（乘/除逐位等价）时启用，
    /// 用于热路径 world_to_cell 避免每次做浮点除法。
    exact_inv_cell_size: Option<f32>,
    origin: Vec2,
    max_step: f32,
    heights: Vec<Option<f32>>,
    /// 全部单元可行走且任意相邻（含对角）高度差均在 `max_step` 内：
    /// 流场可走无高度/坡度检查的快速路径（保守缓存，任何实质地形修改后失效）。
    all_edges_walkable: bool,
    /// 每格 8 邻域可通行位图（位序与 `NEIGHBORS` 一致），供流场计算一次读取。
    edge_masks: Vec<u8>,
}

fn can_step_impl(
    heights: &[Option<f32>],
    width: usize,
    depth: usize,
    from: (i32, i32),
    to: (i32, i32),
    max_step: f32,
) -> bool {
    let dx = to.0 - from.0;
    let dz = to.1 - from.1;
    if dx == 0 && dz == 0 {
        return false;
    }
    if dx.abs() > 1 || dz.abs() > 1 {
        return false;
    }
    let tx = to.0;
    let tz = to.1;
    if from.0 < 0
        || from.1 < 0
        || tx < 0
        || tz < 0
        || from.0 as usize >= width
        || from.1 as usize >= depth
        || tx as usize >= width
        || tz as usize >= depth
    {
        return false;
    }
    let idx = from.1 as usize * width + from.0 as usize;
    let tidx = tz as usize * width + tx as usize;
    let (Some(hf), Some(ht)) = (heights[idx], heights[tidx]) else {
        return false;
    };
    let limit = max_step + STEP_EPS;
    if (ht - hf).abs() > limit {
        return false;
    }
    if dx != 0 && dz != 0 {
        let hx = heights[from.1 as usize * width + tx as usize];
        let Some(hx) = hx else { return false; };
        if (hx - hf).abs() > limit {
            return false;
        }
        let hz = heights[tz as usize * width + from.0 as usize];
        let Some(hz) = hz else { return false; };
        if (hz - hf).abs() > limit {
            return false;
        }
    }
    true
}

fn cell_edge_mask(
    heights: &[Option<f32>],
    width: usize,
    depth: usize,
    x: usize,
    z: usize,
    max_step: f32,
) -> u8 {
    let from = (x as i32, z as i32);
    let mut mask = 0u8;
    for (k, &(dx, dz)) in NEIGHBORS.iter().enumerate() {
        let to = (from.0 + dx, from.1 + dz);
        if to.0 < 0
            || to.1 < 0
            || to.0 as usize >= width
            || to.1 as usize >= depth
        {
            continue;
        }
        if can_step_impl(heights, width, depth, from, to, max_step) {
            mask |= 1u8 << k;
        }
    }
    mask
}

fn sanitize_height(h: Option<f32>) -> Option<f32> {
    h.filter(|v| v.is_finite())
}

impl NavGrid {
    pub fn from_surface_heights(
        width: usize,
        depth: usize,
        cell_size: f32,
        origin: Vec2,
        max_step: f32,
        mut heights: Vec<Option<f32>>,
    ) -> Self {
        let cell_size = if cell_size.is_finite() {
            cell_size.max(MIN_CELL_SIZE)
        } else {
            DEFAULT_CELL_SIZE
        };
        let origin = if origin.is_finite() {
            origin
        } else {
            Vec2::ZERO
        };
        let inv = 1.0 / cell_size;
        let inv_bits = inv.to_bits();
        let inv_is_exact_pow2 = inv.is_finite()
            && inv > 0.0
            && (inv_bits & 0x007f_ffff) == 0
            && (inv_bits >> 23) & 0xff != 0
            && (inv_bits >> 23) & 0xff != 0xff;
        let exact_inv_cell_size = (inv_is_exact_pow2 && inv * cell_size == 1.0).then_some(inv);
        let max_step = if max_step.is_nan() || max_step < 0.0 {
            0.0
        } else {
            max_step
        };
        let total = width.saturating_mul(depth);
        if heights.len() < total {
            heights.resize(total, None);
        } else {
            heights.truncate(total);
        }
        for h in &mut heights {
            *h = sanitize_height(*h);
        }
        let mut edge_masks = vec![0u8; total];
        let mut all_edges_walkable = total > 0;
        if total > 0 {
            for z in 0..depth {
                for x in 0..width {
                    let idx = z * width + x;
                    if heights[idx].is_none() {
                        all_edges_walkable = false;
                    }
                    let mask = cell_edge_mask(&heights, width, depth, x, z, max_step);
                    edge_masks[idx] = mask;
                    if all_edges_walkable {
                        for (k, &(dx, dz)) in NEIGHBORS.iter().enumerate() {
                            let nx = x as i32 + dx;
                            let nz = z as i32 + dz;
                            if nx >= 0
                                && nz >= 0
                                && nx < width as i32
                                && nz < depth as i32
                                && (mask & (1u8 << k)) == 0
                            {
                                all_edges_walkable = false;
                                break;
                            }
                        }
                    }
                }
            }
        }
        Self {
            width,
            depth,
            cell_size,
            exact_inv_cell_size,
            origin,
            max_step,
            heights,
            all_edges_walkable,
            edge_masks,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    #[inline]
    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    #[inline]
    pub fn origin(&self) -> Vec2 {
        self.origin
    }

    pub fn max_step(&self) -> f32 {
        self.max_step
    }

    /// 供同 crate 流场计算直接访问高度表，避免热循环反复边界检查。
    #[inline]
    pub(crate) fn heights_raw(&self) -> &[Option<f32>] {
        &self.heights
    }

    /// 全图所有 8 邻域转移都可通行（无阻挡/坡度限制）时返回 true。
    /// 保守缓存：一旦发生实质地形修改即保持 false。
    #[inline]
    pub(crate) fn all_edges_walkable(&self) -> bool {
        self.all_edges_walkable
    }

    #[inline]
    pub(crate) fn index_of(&self, cx: i32, cz: i32) -> Option<usize> {
        if cx < 0 || cz < 0 {
            return None;
        }
        let x = cx as usize;
        let z = cz as usize;
        if x >= self.width || z >= self.depth {
            return None;
        }
        Some(z * self.width + x)
    }

    #[inline]
    pub(crate) fn cell_from_index(&self, idx: usize) -> (i32, i32) {
        let z = idx / self.width;
        let x = idx % self.width;
        (x as i32, z as i32)
    }

    #[inline]
    pub fn height(&self, cx: i32, cz: i32) -> Option<f32> {
        let idx = self.index_of(cx, cz)?;
        self.heights[idx]
    }

    #[inline]
    pub fn is_walkable(&self, cx: i32, cz: i32) -> bool {
        self.height(cx, cz).is_some()
    }

    #[inline]
    pub fn world_to_cell(&self, pos: Vec2) -> Option<(i32, i32)> {
        if !pos.is_finite() {
            return None;
        }
        let (fx, fz) = if let Some(inv) = self.exact_inv_cell_size {
            (
                ((pos.x - self.origin.x) * inv).floor(),
                ((pos.y - self.origin.y) * inv).floor(),
            )
        } else {
            (
                ((pos.x - self.origin.x) / self.cell_size).floor(),
                ((pos.y - self.origin.y) / self.cell_size).floor(),
            )
        };
        if !fx.is_finite() || !fz.is_finite() {
            return None;
        }
        if fx < 0.0 || fz < 0.0 {
            return None;
        }
        if fx as f64 >= self.width as f64 || fz as f64 >= self.depth as f64 {
            return None;
        }
        Some((fx as i32, fz as i32))
    }

    pub fn cell_center(&self, cx: i32, cz: i32) -> Vec2 {
        let half = self.cell_size * 0.5;
        Vec2::new(
            self.origin.x + cx as f32 * self.cell_size + half,
            self.origin.y + cz as f32 * self.cell_size + half,
        )
    }

    #[inline]
    pub fn surface_height_at_world(&self, pos: Vec2) -> Option<f32> {
        let (cx, cz) = self.world_to_cell(pos)?;
        // `world_to_cell` 已保证非负且在网格范围内，直接索引避免重复边界检查。
        self.heights[cz as usize * self.width + cx as usize]
    }

    /// 世界坐标所在且可行走的单元（一次映射 + 高度存在性检查）。
    #[inline]
    pub fn walkable_cell_at_world(&self, pos: Vec2) -> Option<(i32, i32)> {
        let (cx, cz) = self.world_to_cell(pos)?;
        self.heights[cz as usize * self.width + cx as usize].map(|_| (cx, cz))
    }

    #[inline]
    pub fn can_step(&self, from: (i32, i32), to: (i32, i32)) -> bool {
        can_step_impl(&self.heights, self.width, self.depth, from, to, self.max_step)
    }

    #[inline]
    pub(crate) fn edge_masks_raw(&self) -> &[u8] {
        &self.edge_masks
    }

    pub fn set_surface(&mut self, cx: i32, cz: i32, height: Option<f32>) {
        if let Some(idx) = self.index_of(cx, cz) {
            let sanitized = sanitize_height(height);
            if self.heights[idx] == sanitized {
                return;
            }
            self.heights[idx] = sanitized;
            self.all_edges_walkable = false;
            // 高度变化会影响以 (cx,cz) 为起点、终点或对角拐点的相邻边：
            // 只需重算切比雪夫距离 ≤1 的起点的 8 邻域位图。
            let x0 = (cx - 1).max(0);
            let x1 = (cx + 1).min(self.width as i32 - 1);
            let z0 = (cz - 1).max(0);
            let z1 = (cz + 1).min(self.depth as i32 - 1);
            for z in z0..=z1 {
                for x in x0..=x1 {
                    let mask = cell_edge_mask(
                        &self.heights,
                        self.width,
                        self.depth,
                        x as usize,
                        z as usize,
                        self.max_step,
                    );
                    self.edge_masks[z as usize * self.width + x as usize] = mask;
                }
            }
        }
    }
}

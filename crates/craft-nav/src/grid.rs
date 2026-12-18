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
    origin: Vec2,
    max_step: f32,
    heights: Vec<Option<f32>>,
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
        Self {
            width,
            depth,
            cell_size,
            origin,
            max_step,
            heights,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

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

    pub fn height(&self, cx: i32, cz: i32) -> Option<f32> {
        let idx = self.index_of(cx, cz)?;
        self.heights[idx]
    }

    pub fn is_walkable(&self, cx: i32, cz: i32) -> bool {
        self.height(cx, cz).is_some()
    }

    pub fn world_to_cell(&self, pos: Vec2) -> Option<(i32, i32)> {
        if !pos.is_finite() {
            return None;
        }
        let fx = ((pos.x - self.origin.x) / self.cell_size).floor();
        let fz = ((pos.y - self.origin.y) / self.cell_size).floor();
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

    pub fn surface_height_at_world(&self, pos: Vec2) -> Option<f32> {
        let (cx, cz) = self.world_to_cell(pos)?;
        self.height(cx, cz)
    }

    #[inline]
    pub(crate) fn height_step_ok(&self, from_h: f32, to_h: f32) -> bool {
        (to_h - from_h).abs() <= self.max_step + STEP_EPS
    }

    #[inline]
    pub(crate) fn orth_step_ok(&self, from: (i32, i32), to: (i32, i32)) -> bool {
        match (self.height(from.0, from.1), self.height(to.0, to.1)) {
            (Some(hf), Some(ht)) => self.height_step_ok(hf, ht),
            _ => false,
        }
    }

    pub fn can_step(&self, from: (i32, i32), to: (i32, i32)) -> bool {
        let dx = to.0 - from.0;
        let dz = to.1 - from.1;
        if dx == 0 && dz == 0 {
            return false;
        }
        if dx.abs() > 1 || dz.abs() > 1 {
            return false;
        }
        let (Some(hf), Some(ht)) = (self.height(from.0, from.1), self.height(to.0, to.1)) else {
            return false;
        };
        if !self.height_step_ok(hf, ht) {
            return false;
        }
        if dx != 0 && dz != 0 {
            if !self.orth_step_ok(from, (to.0, from.1)) {
                return false;
            }
            if !self.orth_step_ok(from, (from.0, to.1)) {
                return false;
            }
        }
        true
    }

    pub fn set_surface(&mut self, cx: i32, cz: i32, height: Option<f32>) {
        if let Some(idx) = self.index_of(cx, cz) {
            self.heights[idx] = sanitize_height(height);
        }
    }
}

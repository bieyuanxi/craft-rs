use std::collections::HashMap;

use craft_core::Vec2;

use crate::SpatialStats;

const MIN_CELL_SIZE: f32 = 1e-3;
const DEFAULT_CELL_SIZE: f32 = 1.0;

#[derive(Clone, Copy, Debug)]
struct Entry {
    pos: Vec2,
    cell: (i32, i32),
}

/// 动态点集的空间哈希网格。
///
/// 语义：
/// - `insert` 将实体加入网格；同一 tick 内多次插入同 id 视为替换（用于移动更新）。
/// - `query_radius` 返回中心 `radius` 内（含边界）的 id，按 id 升序去重。
/// - `query_aabb` 返回位置落在 [min, max] 内的 id，按 id 升序去重。
/// - 单位查询用于群体分离、索敌与爆炸范围伤害。
#[derive(Clone, Debug)]
pub struct SpatialHash {
    cell_size: f32,
    buckets: HashMap<(i32, i32), Vec<u32>>,
    entries: HashMap<u32, Entry>,
}

impl SpatialHash {
    fn cell_of(&self, pos: Vec2) -> (i32, i32) {
        let inv = 1.0 / self.cell_size;
        let cx = (pos.x * inv).floor();
        let cz = (pos.y * inv).floor();
        (
            cx.clamp(i32::MIN as f32, i32::MAX as f32) as i32,
            cz.clamp(i32::MIN as f32, i32::MAX as f32) as i32,
        )
    }

    fn normalize_bounds(min: Vec2, max: Vec2) -> (Vec2, Vec2) {
        (
            Vec2::new(min.x.min(max.x), min.y.min(max.y)),
            Vec2::new(min.x.max(max.x), min.y.max(max.y)),
        )
    }
}

impl SpatialHash {
    pub fn new(cell_size: f32) -> Self {
        let cs = if cell_size.is_finite() {
            cell_size.max(MIN_CELL_SIZE)
        } else {
            DEFAULT_CELL_SIZE
        };
        Self {
            cell_size: cs,
            buckets: HashMap::new(),
            entries: HashMap::new(),
        }
    }

    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    pub fn clear(&mut self) {
        for bucket in self.buckets.values_mut() {
            bucket.clear();
        }
        self.entries.clear();
    }

    pub fn insert(&mut self, id: u32, pos: Vec2) {
        if !pos.is_finite() {
            return;
        }
        let cell = self.cell_of(pos);
        if let Some(old) = self.entries.get_mut(&id) {
            if old.cell != cell {
                if let Some(bucket) = self.buckets.get_mut(&old.cell)
                    && let Some(idx) = bucket.iter().position(|&v| v == id)
                {
                    bucket.swap_remove(idx);
                }
                self.buckets.entry(cell).or_default().push(id);
                old.cell = cell;
            }
            old.pos = pos;
        } else {
            self.entries.insert(id, Entry { pos, cell });
            self.buckets.entry(cell).or_default().push(id);
        }
    }

    pub fn rebuild(&mut self, items: impl IntoIterator<Item = (u32, Vec2)>) {
        self.clear();
        for (id, pos) in items {
            self.insert(id, pos);
        }
    }

    pub fn query_radius(&self, center: Vec2, radius: f32, out: &mut Vec<u32>) {
        out.clear();
        if !center.is_finite() || radius.is_nan() || radius < 0.0 {
            return;
        }
        if radius.is_infinite() {
            for (&id, e) in &self.entries {
                let d = e.pos - center;
                if d.length_squared() <= radius * radius {
                    out.push(id);
                }
            }
            out.sort_unstable();
            out.dedup();
            return;
        }
        let r2 = radius * radius;
        let lo = center - Vec2::splat(radius);
        let hi = center + Vec2::splat(radius);
        self.collect_cells(lo, hi, out);
        out.retain(|&id| {
            self.entries
                .get(&id)
                .is_some_and(|e| (e.pos - center).length_squared() <= r2)
        });
        out.sort_unstable();
        out.dedup();
    }

    pub fn query_aabb(&self, min: Vec2, max: Vec2, out: &mut Vec<u32>) {
        out.clear();
        if !min.is_finite() || !max.is_finite() {
            return;
        }
        let (lo, hi) = Self::normalize_bounds(min, max);
        self.collect_cells(lo, hi, out);
        out.retain(|&id| {
            self.entries.get(&id).is_some_and(|e| {
                e.pos.x >= lo.x && e.pos.x <= hi.x && e.pos.y >= lo.y && e.pos.y <= hi.y
            })
        });
        out.sort_unstable();
        out.dedup();
    }

    fn collect_cells(&self, lo: Vec2, hi: Vec2, out: &mut Vec<u32>) {
        let cmin = self.cell_of(lo);
        let cmax = self.cell_of(hi);
        for cz in cmin.1..=cmax.1 {
            for cx in cmin.0..=cmax.0 {
                if let Some(bucket) = self.buckets.get(&(cx, cz)) {
                    for &id in bucket {
                        out.push(id);
                    }
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats(&self) -> SpatialStats {
        let mut occupied_cells = 0usize;
        let mut max_bucket = 0usize;
        let mut entries = 0usize;
        for bucket in self.buckets.values() {
            if !bucket.is_empty() {
                occupied_cells += 1;
                entries += bucket.len();
                max_bucket = max_bucket.max(bucket.len());
            }
        }
        SpatialStats {
            occupied_cells,
            entries,
            max_bucket,
        }
    }
}

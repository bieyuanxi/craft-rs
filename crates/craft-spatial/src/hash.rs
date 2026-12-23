use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use craft_core::Vec2;

use crate::SpatialStats;

const MIN_CELL_SIZE: f32 = 1e-3;
const DEFAULT_CELL_SIZE: f32 = 1.0;
/// 候选 cell 扫描预算相对条目数的倍数；超过时退化为全条目扫描。
const SCAN_CELL_FACTOR: usize = 4;
/// 桶数量超过该阈值且空桶比例过高时回收空桶，避免长期移动导致表膨胀。
const PRUNE_BUCKET_THRESHOLD: usize = 128;

/// 确定性快速整数哈希器（FNV-1a 混合乘法），替代 SipHash 降低每步重建开销。
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0 ^ u64::from(v))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(29);
    }

    fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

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
    buckets: FastMap<(i32, i32), Vec<(u32, Vec2)>>,
    entries: FastMap<u32, Entry>,
    count: usize,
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

    /// 计算候选 cell 范围；覆盖 cell 数超过预算时返回 None，调用方走全条目扫描，
    /// 避免大半径/大 AABB 遍历巨量空 cell。
    fn cell_range_capped(&self, lo: Vec2, hi: Vec2) -> Option<((i32, i32), (i32, i32))> {
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let cmin = self.cell_of(lo);
        let cmax = self.cell_of(hi);
        let sx = (cmax.0 as i64 - cmin.0 as i64 + 1).max(0) as f64;
        let sz = (cmax.1 as i64 - cmin.1 as i64 + 1).max(0) as f64;
        let est_cells = sx * sz;
        let budget = self.entries.len().saturating_mul(SCAN_CELL_FACTOR).max(16) as f64;
        if est_cells > budget {
            None
        } else {
            Some((cmin, cmax))
        }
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
            buckets: FastMap::default(),
            entries: FastMap::default(),
            count: 0,
        }
    }

    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
        self.entries.clear();
        self.count = 0;
    }

    pub fn insert(&mut self, id: u32, pos: Vec2) {
        if !pos.is_finite() {
            return;
        }
        let cell = self.cell_of(pos);
        if let Some(old) = self.entries.get_mut(&id) {
            if old.cell != cell {
                let old_cell = old.cell;
                let remove_empty = if let Some(bucket) = self.buckets.get_mut(&old_cell) {
                    if let Some(idx) = bucket.iter().position(|&(v, _)| v == id) {
                        bucket.swap_remove(idx);
                    }
                    bucket.is_empty()
                } else {
                    false
                };
                if remove_empty {
                    self.buckets.remove(&old_cell);
                }
                self.buckets.entry(cell).or_default().push((id, pos));
                old.cell = cell;
            } else if let Some(bucket) = self.buckets.get_mut(&cell) {
                if let Some(entry) = bucket.iter_mut().find(|(v, _)| *v == id) {
                    entry.1 = pos;
                } else {
                    bucket.push((id, pos));
                }
            }
            old.pos = pos;
        } else {
            self.entries.insert(id, Entry { pos, cell });
            self.buckets.entry(cell).or_default().push((id, pos));
            self.count += 1;
        }
    }

    /// 批量重建（每步由调用方复用）：保留桶容量以减少热路径分配；
    /// 重复 id 仍保持“后者覆盖前者”的 `insert` 语义。
    pub fn rebuild(&mut self, items: impl IntoIterator<Item = (u32, Vec2)>) {
        for bucket in self.buckets.values_mut() {
            bucket.clear();
        }
        self.entries.clear();
        self.count = 0;
        for (id, pos) in items {
            if !pos.is_finite() {
                continue;
            }
            let cell = self.cell_of(pos);
            if let Some(old) = self.entries.insert(id, Entry { pos, cell }) {
                // 重复 id：移除旧桶中的条目，保持与 insert 一致。
                if let Some(bucket) = self.buckets.get_mut(&old.cell)
                    && let Some(idx) = bucket.iter().position(|&(v, _)| v == id)
                {
                    bucket.swap_remove(idx);
                }
            }
            self.buckets.entry(cell).or_default().push((id, pos));
            self.count += 1;
        }
        if self.buckets.len() > PRUNE_BUCKET_THRESHOLD {
            let occupied = self.buckets.values().filter(|b| !b.is_empty()).count();
            if occupied * 2 < self.buckets.len() {
                self.buckets.retain(|_, bucket| !bucket.is_empty());
                self.buckets.shrink_to(occupied.max(16));
            }
        }
    }

    /// 批量重建唯一 id 点集：跳过每个条目的 id→Entry 哈希表维护，
    /// 仅保留查询所需的 cell 桶；调用方保证 items 中 id 唯一。
    pub fn rebuild_unique(&mut self, items: impl IntoIterator<Item = (u32, Vec2)>) {
        for bucket in self.buckets.values_mut() {
            bucket.clear();
        }
        self.entries.clear();
        self.count = 0;
        for (id, pos) in items {
            if !pos.is_finite() {
                continue;
            }
            let cell = self.cell_of(pos);
            self.buckets.entry(cell).or_default().push((id, pos));
            self.count += 1;
        }
        if self.buckets.len() > PRUNE_BUCKET_THRESHOLD {
            let occupied = self.buckets.values().filter(|b| !b.is_empty()).count();
            if occupied * 2 < self.buckets.len() {
                self.buckets.retain(|_, bucket| !bucket.is_empty());
                self.buckets.shrink_to(occupied.max(16));
            }
        }
    }

    pub fn query_radius(&self, center: Vec2, radius: f32, out: &mut Vec<u32>) {
        out.clear();
        if !center.is_finite() || radius.is_nan() || radius < 0.0 || self.count == 0 {
            return;
        }
        let r2 = radius * radius;
        let lo = center - Vec2::splat(radius);
        let hi = center + Vec2::splat(radius);
        let range = if radius.is_infinite() {
            None
        } else {
            self.cell_range_capped(lo, hi)
        };
        if let Some((cmin, cmax)) = range {
            for cz in cmin.1 as i64..=cmax.1 as i64 {
                for cx in cmin.0 as i64..=cmax.0 as i64 {
                    if let Some(bucket) = self.buckets.get(&(cx as i32, cz as i32)) {
                        for &(id, pos) in bucket {
                            if (pos - center).length_squared() <= r2 {
                                out.push(id);
                            }
                        }
                    }
                }
            }
        } else {
            for bucket in self.buckets.values() {
                for &(id, pos) in bucket {
                    if (pos - center).length_squared() <= r2 {
                        out.push(id);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    pub fn query_aabb(&self, min: Vec2, max: Vec2, out: &mut Vec<u32>) {
        out.clear();
        if !min.is_finite() || !max.is_finite() || self.count == 0 {
            return;
        }
        let (lo, hi) = Self::normalize_bounds(min, max);
        if let Some((cmin, cmax)) = self.cell_range_capped(lo, hi) {
            for cz in cmin.1 as i64..=cmax.1 as i64 {
                for cx in cmin.0 as i64..=cmax.0 as i64 {
                    if let Some(bucket) = self.buckets.get(&(cx as i32, cz as i32)) {
                        for &(id, pos) in bucket {
                            if pos.x >= lo.x && pos.x <= hi.x && pos.y >= lo.y && pos.y <= hi.y {
                                out.push(id);
                            }
                        }
                    }
                }
            }
        } else {
            for bucket in self.buckets.values() {
                for &(id, pos) in bucket {
                    if pos.x >= lo.x && pos.x <= hi.x && pos.y >= lo.y && pos.y <= hi.y {
                        out.push(id);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    pub fn len(&self) -> usize {
        self.count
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

#[cfg(test)]
mod internal_tests {
    use super::*;

    #[test]
    fn bucket_map_does_not_accumulate_empty_cells() {
        let mut s = SpatialHash::new(1.0);
        for round in 0..1000u32 {
            let id = round % 10;
            s.insert(
                id,
                Vec2::new((round % 37) as f32 * 3.0, (round % 23) as f32 * 5.0),
            );
            assert_eq!(s.buckets.len(), s.stats().occupied_cells);
            assert!(s.buckets.len() <= s.len());
            assert!(s.buckets.values().all(|b| !b.is_empty()));
        }
        let st = s.stats();
        assert_eq!(st.entries, 10);
        assert_eq!(st.occupied_cells, s.buckets.len());
        assert!(st.entries <= 10);
        s.clear();
        assert_eq!(s.buckets.len(), 0);
        assert_eq!(s.entries.len(), 0);
        assert_eq!(s.stats(), SpatialStats::default());
    }
}

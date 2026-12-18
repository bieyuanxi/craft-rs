use craft_core::Vec3;

use crate::{Aabb, OctreeStats};

const NO_CHILD: usize = usize::MAX;

#[derive(Clone, Copy)]
struct OctItem<T> {
    seq: u64,
    bounds: Aabb,
    value: T,
}

struct OctNode<T> {
    bounds: Aabb,
    depth: u32,
    children: [usize; 8],
    items: Vec<OctItem<T>>,
}

/// 三维八叉树：面向静态/粗粒度对象与大对象广相查询。
///
/// 语义：
/// - 插入对象携带 AABB 与可复制的值 `T`（测试可用 u32 序号）。
/// - `query_aabb` 返回所有包围盒与查询 AABB 相交的对象值。
/// - `raycast` 接受单位方向 `dir`，返回最近命中的 `(T, distance)`。
/// - 所有查询返回顺序与插入顺序/序号一致且稳定（不得依赖哈希随机性）。
/// - 节点使用池化存储，避免频繁堆分配。
pub struct Octree<T> {
    capacity: usize,
    max_depth: u32,
    nodes: Vec<OctNode<T>>,
    next_seq: u64,
}

fn finite_aabb(b: Aabb) -> bool {
    b.min.is_finite() && b.max.is_finite()
}

fn aabb_contains(outer: &Aabb, inner: &Aabb) -> bool {
    outer.min.x <= inner.min.x
        && outer.min.y <= inner.min.y
        && outer.min.z <= inner.min.z
        && outer.max.x >= inner.max.x
        && outer.max.y >= inner.max.y
        && outer.max.z >= inner.max.z
}

fn child_bounds(parent: &Aabb, idx: usize) -> Aabb {
    let mid = (parent.min + parent.max) * 0.5;
    let lo = Vec3::new(
        if idx & 1 != 0 { mid.x } else { parent.min.x },
        if idx & 2 != 0 { mid.y } else { parent.min.y },
        if idx & 4 != 0 { mid.z } else { parent.min.z },
    );
    let hi = Vec3::new(
        if idx & 1 != 0 { parent.max.x } else { mid.x },
        if idx & 2 != 0 { parent.max.y } else { mid.y },
        if idx & 4 != 0 { parent.max.z } else { mid.z },
    );
    Aabb { min: lo, max: hi }
}

fn octant_of(parent: &Aabb, b: &Aabb) -> usize {
    let mid = (parent.min + parent.max) * 0.5;
    let center = (b.min + b.max) * 0.5;
    let mut idx = 0;
    if center.x >= mid.x {
        idx |= 1;
    }
    if center.y >= mid.y {
        idx |= 2;
    }
    if center.z >= mid.z {
        idx |= 4;
    }
    idx
}

/// 射线与 AABB 的 slab 相交，返回进入距离（原点在盒内为 0）。
fn ray_aabb(origin: Vec3, dir: Vec3, bounds: &Aabb, max_distance: f32) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = max_distance;
    for axis in 0..3 {
        let o = match axis {
            0 => origin.x,
            1 => origin.y,
            _ => origin.z,
        };
        let d = match axis {
            0 => dir.x,
            1 => dir.y,
            _ => dir.z,
        };
        let lo = match axis {
            0 => bounds.min.x,
            1 => bounds.min.y,
            _ => bounds.min.z,
        };
        let hi = match axis {
            0 => bounds.max.x,
            1 => bounds.max.y,
            _ => bounds.max.z,
        };
        if d.abs() <= 1e-12 {
            if o < lo || o > hi {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (lo - o) * inv;
            let mut t2 = (hi - o) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            if t1 > tmin {
                tmin = t1;
            }
            if t2 < tmax {
                tmax = t2;
            }
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(tmin)
}

impl<T: Copy> Octree<T> {
    pub fn new(bounds: Aabb, capacity: usize, max_depth: u32) -> Self {
        let root_bounds = if finite_aabb(bounds) {
            bounds
        } else {
            Aabb::from_center_half(Vec3::ZERO, Vec3::splat(1.0))
        };
        let root = OctNode {
            bounds: root_bounds,
            depth: 0,
            children: [NO_CHILD; 8],
            items: Vec::new(),
        };
        Self {
            capacity: capacity.max(1),
            max_depth,
            nodes: vec![root],
            next_seq: 0,
        }
    }

    pub fn insert(&mut self, bounds: Aabb, value: T) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.insert_rec(0, OctItem { seq, bounds, value });
    }

    fn insert_rec(&mut self, node_idx: usize, item: OctItem<T>) {
        let is_leaf = self.nodes[node_idx].children[0] == NO_CHILD;
        if !is_leaf && finite_aabb(item.bounds) {
            let parent_bounds = self.nodes[node_idx].bounds;
            let oct = octant_of(&parent_bounds, &item.bounds);
            let cb = child_bounds(&parent_bounds, oct);
            if aabb_contains(&cb, &item.bounds) {
                let child_idx = self.nodes[node_idx].children[oct];
                self.insert_rec(child_idx, item);
                return;
            }
        }
        self.nodes[node_idx].items.push(item);
        let depth = self.nodes[node_idx].depth;
        let len = self.nodes[node_idx].items.len();
        if len > self.capacity && depth < self.max_depth && is_leaf {
            self.split(node_idx);
        }
    }

    fn split(&mut self, node_idx: usize) {
        let parent_bounds = self.nodes[node_idx].bounds;
        let depth = self.nodes[node_idx].depth;
        let mut children = [NO_CHILD; 8];
        for (i, slot) in children.iter_mut().enumerate() {
            let cb = child_bounds(&parent_bounds, i);
            let idx = self.nodes.len();
            self.nodes.push(OctNode {
                bounds: cb,
                depth: depth + 1,
                children: [NO_CHILD; 8],
                items: Vec::new(),
            });
            *slot = idx;
        }
        self.nodes[node_idx].children = children;
        let items = std::mem::take(&mut self.nodes[node_idx].items);
        let mut stay = Vec::new();
        for item in items {
            if !finite_aabb(item.bounds) {
                stay.push(item);
                continue;
            }
            let oct = octant_of(&parent_bounds, &item.bounds);
            let child_idx = children[oct];
            let cb = child_bounds(&parent_bounds, oct);
            if aabb_contains(&cb, &item.bounds) {
                self.insert_rec(child_idx, item);
            } else {
                stay.push(item);
            }
        }
        self.nodes[node_idx].items = stay;
    }

    pub fn query_aabb(&self, bounds: &Aabb, out: &mut Vec<T>) {
        out.clear();
        if !finite_aabb(*bounds) || self.nodes.is_empty() {
            return;
        }
        let mut found: Vec<(u64, T)> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        stack.push(0);
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx];
            for item in &node.items {
                if finite_aabb(item.bounds) && bounds.intersects(&item.bounds) {
                    found.push((item.seq, item.value));
                }
            }
            if node.children[0] != NO_CHILD {
                for &child in &node.children {
                    if child != NO_CHILD && bounds.intersects(&self.nodes[child].bounds) {
                        stack.push(child);
                    }
                }
            }
        }
        found.sort_by_key(|(seq, _)| *seq);
        out.extend(found.into_iter().map(|(_, value)| value));
    }

    pub fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<(T, f32)> {
        if !origin.is_finite()
            || !dir.is_finite()
            || dir.length_squared() <= 1e-24
            || max_distance.is_nan()
            || max_distance < 0.0
        {
            return None;
        }
        let len = dir.length();
        let dir = if (len - 1.0).abs() > 1e-6 {
            dir / len
        } else {
            dir
        };
        let mut best: Option<(f32, u64, T)> = None;
        let mut stack: Vec<usize> = Vec::new();
        stack.push(0);
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx];
            let node_hit = ray_aabb(origin, dir, &node.bounds, max_distance).is_some();
            if !node_hit && idx != 0 {
                continue;
            }
            for item in &node.items {
                if !finite_aabb(item.bounds) {
                    continue;
                }
                if let Some(dist) = ray_aabb(origin, dir, &item.bounds, max_distance) {
                    let better = match best {
                        None => true,
                        Some((bd, bs, _)) => dist < bd || (dist == bd && item.seq < bs),
                    };
                    if better {
                        best = Some((dist, item.seq, item.value));
                    }
                }
            }
            if node_hit && node.children[0] != NO_CHILD {
                for &child in &node.children {
                    if child != NO_CHILD {
                        let cb = self.nodes[child].bounds;
                        if ray_aabb(origin, dir, &cb, max_distance).is_some() {
                            stack.push(child);
                        }
                    }
                }
            }
        }
        best.map(|(dist, _, value)| (value, dist))
    }

    pub fn len(&self) -> usize {
        self.next_seq as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats(&self) -> OctreeStats {
        let max_depth_reached = self.nodes.iter().map(|n| n.depth).max().unwrap_or(0);
        OctreeStats {
            nodes: self.nodes.len(),
            items: self.len(),
            max_depth_reached,
        }
    }
}

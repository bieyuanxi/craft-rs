//! 空间索引：动态单位的空间哈希网格，以及静态/粗粒度/广相查询的八叉树。
//!
//! 契约要点：
//! - 所有查询结果必须**按 id / 插入序号升序且去重**，保证模拟确定性。
//! - 查询 API 不暴露内部容器细节。
//! - 热路径不得每帧产生大量堆分配（复用内部桶/节点池）。

use craft_core::Vec3;

mod hash;
mod octree;

pub use hash::SpatialHash;
pub use octree::Octree;

/// 轴对齐包围盒（世界坐标）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub fn new(min: Vec3, max: Vec3) -> Self {
        Self {
            min: min.min(max),
            max: min.max(max),
        }
    }

    pub fn from_center_half(center: Vec3, half_extents: Vec3) -> Self {
        let h = half_extents.abs();
        Self {
            min: center - h,
            max: center + h,
        }
    }

    pub fn intersects(&self, other: &Aabb) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }

    pub fn contains_point(&self, p: Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }
}

/// 空间哈希运行统计（调试面板使用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpatialStats {
    pub occupied_cells: usize,
    pub entries: usize,
    pub max_bucket: usize,
}

/// 八叉树统计信息（调试面板使用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OctreeStats {
    pub nodes: usize,
    pub items: usize,
    pub max_depth_reached: u32,
}

#[cfg(test)]
mod tests;

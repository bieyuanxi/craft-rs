//! 空间索引：动态单位的空间哈希网格，以及静态/粗粒度/广相查询的八叉树。
//!
//! 契约要点：
//! - 所有查询结果必须**按 id / 插入序号升序且去重**，保证模拟确定性。
//! - 查询 API 不暴露内部容器细节。
//! - 热路径不得每帧产生大量堆分配（复用内部桶/节点池）。

use craft_core::{Vec2, Vec3};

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

/// 动态点集的空间哈希网格。
///
/// 语义：
/// - `insert` 将实体加入网格；同一 tick 内多次插入同 id 视为替换（用于移动更新）。
/// - `query_radius` 返回中心 `radius` 内（含边界）的 id，按 id 升序去重。
/// - `query_aabb` 返回位置落在 [min, max] 内的 id，按 id 升序去重。
/// - 单位查询用于群体分离、索敌与爆炸范围伤害。
pub struct SpatialHash {
    _placeholder: (),
}

impl SpatialHash {
    /// 构造空间哈希；`cell_size` 必须 > 0（非正数会被夹到最小正值）。
    pub fn new(_cell_size: f32) -> Self {
        todo!("implement SpatialHash::new")
    }

    pub fn cell_size(&self) -> f32 {
        todo!("implement SpatialHash::cell_size")
    }

    pub fn clear(&mut self) {
        todo!("implement SpatialHash::clear")
    }

    /// 插入或替换一个实体位置。
    pub fn insert(&mut self, _id: u32, _pos: Vec2) {
        todo!("implement SpatialHash::insert")
    }

    /// 清空后用一批 `(id, pos)` 重建（每步批量重建的常用入口）。
    pub fn rebuild(&mut self, _items: impl IntoIterator<Item = (u32, Vec2)>) {
        todo!("implement SpatialHash::rebuild")
    }

    /// 查询半径内实体，结果按 id 升序去重。使用 `out` 复用缓冲（实现可先 clear）。
    pub fn query_radius(&self, _center: Vec2, _radius: f32, _out: &mut Vec<u32>) {
        todo!("implement SpatialHash::query_radius")
    }

    /// 查询轴对齐矩形内实体，结果按 id 升序去重。
    pub fn query_aabb(&self, _min: Vec2, _max: Vec2, _out: &mut Vec<u32>) {
        todo!("implement SpatialHash::query_aabb")
    }

    pub fn len(&self) -> usize {
        todo!("implement SpatialHash::len")
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats(&self) -> SpatialStats {
        todo!("implement SpatialHash::stats")
    }
}

/// 八叉树统计信息（调试面板使用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OctreeStats {
    pub nodes: usize,
    pub items: usize,
    pub max_depth_reached: u32,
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
    _placeholder: std::marker::PhantomData<T>,
}

impl<T: Copy> Octree<T> {
    /// `bounds` 为八叉树世界范围；单节点容量 `capacity`；`max_depth` 限制递归深度。
    pub fn new(_bounds: Aabb, _capacity: usize, _max_depth: u32) -> Self {
        todo!("implement Octree::new")
    }

    pub fn insert(&mut self, _bounds: Aabb, _value: T) {
        todo!("implement Octree::insert")
    }

    pub fn query_aabb(&self, _bounds: &Aabb, _out: &mut Vec<T>) {
        todo!("implement Octree::query_aabb")
    }

    /// 射线查询；`dir` 需为单位向量，返回距离 `<= max_distance` 的最近命中。
    pub fn raycast(&self, _origin: Vec3, _dir: Vec3, _max_distance: f32) -> Option<(T, f32)> {
        todo!("implement Octree::raycast")
    }

    pub fn len(&self) -> usize {
        todo!("implement Octree::len")
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats(&self) -> OctreeStats {
        todo!("implement Octree::stats")
    }
}

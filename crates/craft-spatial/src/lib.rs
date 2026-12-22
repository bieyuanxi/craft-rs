//! 空间索引：动态单位的空间哈希网格。
//!
//! 契约要点：
//! - 所有查询结果必须**按 id / 插入序号升序且去重**，保证模拟确定性。
//! - 查询 API 不暴露内部容器细节。
//! - 热路径不得每帧产生大量堆分配（复用内部桶/节点池）。

mod hash;

pub use hash::SpatialHash;

/// 空间哈希运行统计（调试面板使用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpatialStats {
    pub occupied_cells: usize,
    pub entries: usize,
    pub max_bucket: usize,
}

#[cfg(test)]
mod tests;

//! 导航与寻路：网格导航数据、流场寻路、A* / 分层区域寻路。
//!
//! 坐标系约定：世界 XZ 平面为地面；导航网格由 `origin`（网格左下角世界坐标）、
//! `cell_size`（单元边长，世界单位）组成；单元 `(cx, cz)` 覆盖
//! `[origin.x + cx*cell_size, origin.x + (cx+1)*cell_size)`，Z 方向同理。
//! 单元高度为该列地表世界 Y 坐标（`None` 表示不可通行/空洞）。
//! 相邻移动支持 8 邻域；对角移动要求两个正交邻格均可通行（禁止穿角）。
//! 允许跨越的高度差不超过 `max_step`。

mod astar;
mod flow;
mod grid;
mod planner;
#[cfg(test)]
mod tests;

pub use astar::{NavPath, find_path};
pub use flow::FlowField;
pub use grid::NavGrid;
pub use planner::NavPlanner;

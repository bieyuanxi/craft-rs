//! craft-sim 集成测试入口：按关注点拆分到子模块，公共辅助位于 `sim_tests/common.rs`。
//!
//! 模块划分：
//! - `core`：基础属性/布阵/移动/近战/远程/分离/姿态/阵型
//! - `determinism`：确定性与边界安全
//! - `combat`：导航绕路、LOS/隔墙、溅射与士气、RNG 独立流、溃逃与交战推进
//! - `snapshot_lod`：模拟 LOD 配额与权威快照步进
//! - `ai_momentum`：分层 AI、动量与碰撞冲量
//! - `rose_knight`：传说单位玫瑰骑士的旋转大剑、玫瑰重斩与确定性
//! - `commands`：指令回归台与单兵/整队指令隔离、骑兵冲锋稳定性
//! - `melee_windup`：近战前摇/命中帧、取消与挥空、LOD 时序、玫瑰骑士技能
//! - `high_arc`：高抛齐射 45°/最低初速、箭雨散布、越墙非直射视线
//! - `horse_archer`：弓骑兵双武器切换、骑射风筝与移动散布、指令优先级与受阻
//! - `fire_pot`：火油投手弹丸/火场灼烧、友军穿越与直线 LOS

#[path = "sim_tests/ai_momentum.rs"]
mod ai_momentum;
#[path = "sim_tests/combat.rs"]
mod combat;
#[path = "sim_tests/commands.rs"]
mod commands;
#[path = "sim_tests/common.rs"]
mod common;
#[path = "sim_tests/core.rs"]
mod core;
#[path = "sim_tests/determinism.rs"]
mod determinism;
#[path = "sim_tests/melee_windup.rs"]
mod melee_windup;
#[path = "sim_tests/high_arc.rs"]
mod high_arc;
#[path = "sim_tests/horse_archer.rs"]
mod horse_archer;
#[path = "sim_tests/fire_pot.rs"]
mod fire_pot;
#[path = "sim_tests/rose_knight.rs"]
mod rose_knight;
#[path = "sim_tests/snapshot_lod.rs"]
mod snapshot_lod;
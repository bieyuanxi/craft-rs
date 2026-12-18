//! 核心基础类型：ID、数学重导出、确定性随机数、固定步长与地形查询接口。
//!
//! 本 crate 不依赖 Bevy 或任何渲染/物理库，供所有子系统共享。

pub use glam::{IVec2, IVec3, UVec2, UVec3, Vec2, Vec3, Vec4};
use std::fmt;

/// 单位（士兵/器械）的唯一编号，在整个模拟生命周期内稳定。
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitId(pub u32);

/// 小队编号，一个或多个单位组成一个小队。
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SquadId(pub u32);

/// 阵营编号（0、1、2...）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TeamId(pub u8);

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "U{}", self.0)
    }
}

impl fmt::Display for SquadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "S{}", self.0)
    }
}

impl fmt::Display for TeamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "T{}", self.0)
    }
}

/// 默认固定模拟频率（Hz）：32 Hz（2 的幂，`1/32` 可在浮点中精确表示）。
pub const DEFAULT_TICK_HZ: u32 = 32;

/// 固定步长转秒。
#[inline]
pub fn tick_seconds(tick_hz: u32) -> f32 {
    debug_assert!(tick_hz > 0);
    1.0 / tick_hz.max(1) as f32
}

/// 确定性、可复现的随机数发生器（SplitMix64）。
///
/// 模拟中禁止使用系统随机源；每个子系统通过 `fork` 派生独立流，避免相互影响。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn from_seed(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// 均匀分布于 [0, 1) 的 f32。
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32
    }

    /// 均匀分布于 [min, max) 的 f32。
    #[inline]
    pub fn range_f32(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }

    /// 均匀分布于 [0, bound) 的 usize；bound 为 0 时返回 0。
    #[inline]
    pub fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() % bound as u64) as usize
    }

    /// 派生一条与当前状态相关的独立随机流。
    pub fn fork(&self, stream: u64) -> Self {
        Self::from_seed(
            self.state
                ^ stream.wrapping_mul(0xD1B5_4A32_D192_ED03)
                ^ 0xA076_1D64_78BD_642F,
        )
    }
}

/// 一次地形射线命中结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// 沿射线方向的距离（世界单位）。
    pub distance: f32,
    /// 命中点世界坐标。
    pub point: Vec3,
    /// 命中面的世界法线（归一化）。
    pub normal: Vec3,
    /// 命中方块的原始编号（`BlockId.0`；不可为 0）。
    pub block: u16,
}

/// 模拟层与体素世界之间的只读地形查询接口。
///
/// 由 `craft-voxel::VoxelWorld` 实现，也便于测试使用轻量 mock。
pub trait TerrainQuery: Send + Sync {
    /// 世界块坐标 (x, y, z) 是否为实心碰撞块。
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool;

    /// 返回列 (x, z) 上最高实心方块顶面的世界 Y 坐标；该列无实心方块返回 `None`。
    fn surface_height(&self, x: i32, z: i32) -> Option<f32>;

    /// 从 `origin` 沿单位方向 `dir` 投射射线，返回 `[0, max_distance]` 内最近的命中。
    fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_deterministic_and_in_range() {
        let mut a = Rng::from_seed(42);
        let mut b = Rng::from_seed(42);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
            let f = a.next_f32();
            assert_eq!(f, b.next_f32());
            assert!((0.0..1.0).contains(&f));
            let r = a.range_f32(-2.0, 3.0);
            assert_eq!(r, b.range_f32(-2.0, 3.0));
            assert!((-2.0..3.0).contains(&r));
        }
        let x = Rng::from_seed(7);
        assert_ne!(x, Rng::from_seed(8));
    }

    #[test]
    fn fork_streams_are_independent_but_reproducible() {
        let root = Rng::from_seed(123);
        let mut a = root.fork(1);
        let mut b = root.fork(2);
        let mut a2 = root.fork(1);
        let mut b2 = root.fork(2);
        assert_ne!(a.clone().next_u64(), b.clone().next_u64());
        assert_eq!(a.next_u64(), a2.next_u64());
        assert_eq!(b.next_u64(), b2.next_u64());
        assert_eq!(a.fork(0), a2.fork(0));
        assert_eq!(b.fork(0), b2.fork(0));
    }

    #[test]
    fn tick_seconds_matches_hz() {
        assert!((tick_seconds(20) - 0.05).abs() < 1e-6);
        assert!((tick_seconds(10) - 0.1).abs() < 1e-6);
    }
}

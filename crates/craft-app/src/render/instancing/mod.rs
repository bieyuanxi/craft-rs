//! GPU 实例化渲染：单位/投射物紧凑实例打包 + 单批次 Storage Buffer 实例绘制。
//!
//! 架构：
//! - 主世界：`pack_instances` 每帧把存活单位与活跃投射物打包为 64 字节实例
//!   （位置/旋转四元数/线性配色/形状尺寸），复用同一 `Vec<u8>` 缓冲避免分配抖动；
//! - 渲染世界：提取实例数据 → 持久化 storage buffer（容量不足才重建）→ 每视图
//!   写入相机矩阵与光照参数 → 在 Core3d 主通道后以 `draw(0..36, 0..count)` 一次绘制。
//! - 环境变量 `CRAFT_RENDER=cpu`（或 `CRAFT_CPU_RENDER=1`）可切换回逐实体 CPU 回退路径。

use std::sync::{Arc, OnceLock};

use bevy::prelude::*;
use bevy::shader::Shader;

pub(crate) mod gpu;
mod pack;

pub use gpu::InstancedRenderPlugin;
pub(crate) use gpu::draw_instanced_units;
pub use pack::{RenderCamera, pack_instances, pack_scene_into_lod};
use pack::PackScratch;

/// 单实例字节数：4 × vec4<f32>（位置、四元数、颜色、尺寸）。
pub const INSTANCE_STRIDE: usize = 64;
/// 每实例顶点数（立方体 6 面 × 2 三角形）。
pub const CUBE_VERTEX_COUNT: u32 = 36;
/// 视图 uniform 字节数：mat4 + 3 × vec4。
pub const VIEW_UNIFORM_SIZE: u64 = 112;

/// 渲染后端选择（默认 GPU 实例化；CPU 回退用于小规模/兼容排查）。
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderBackend {
    GpuInstanced,
    CpuFallback,
}

impl Default for RenderBackend {
    fn default() -> Self {
        Self::from_env()
    }
}

impl RenderBackend {
    pub fn from_env() -> Self {
        static CACHE: OnceLock<RenderBackend> = OnceLock::new();
        *CACHE.get_or_init(|| {
            let mode = std::env::var("CRAFT_RENDER").unwrap_or_default();
            let cpu_env = std::env::var("CRAFT_CPU_RENDER").unwrap_or_default();
            if mode.eq_ignore_ascii_case("cpu")
                || mode.eq_ignore_ascii_case("fallback")
                || matches!(cpu_env.as_str(), "1" | "true" | "TRUE")
            {
                RenderBackend::CpuFallback
            } else {
                RenderBackend::GpuInstanced
            }
        })
    }
}

/// 主世界实例缓冲（双缓冲 Arc：`spare` 每帧原地复用填充，`bytes` 供 Extract 零拷贝交接）。
#[derive(Resource, Default)]
pub struct InstancedRenderData {
    /// 本帧打包完成的实例字节；Extract 阶段直接克隆 Arc，不再逐帧拷贝整块数据。
    pub bytes: Arc<Vec<u8>>,
    /// 下一帧写入的备用缓冲，与 `bytes` 交替使用。
    spare: Arc<Vec<u8>>,
    pub count: u32,
    /// 本帧渲染 LOD 统计 `[近景完整模型, 中景简化模型, 远景代理盒]`。
    pub lod_counts: [usize; 3],
    /// 本帧实例打包耗时（毫秒）。
    pub pack_ms: f32,
    /// 跨帧复用的可见单位/LOD 排名临时缓冲。
    pub(crate) scratch: PackScratch,
}

impl InstancedRenderData {
    /// 取得下一帧可写缓冲（与当前 `bytes` 交替）；若旧缓冲仍被渲染世界持有则自动回退克隆。
    pub(crate) fn writable_spare(&mut self) -> &mut Vec<u8> {
        Arc::make_mut(&mut self.spare)
    }

    /// 同时取得下一帧可写缓冲与复用打包临时缓冲（两个字段互不重叠）。
    pub(crate) fn writable_spare_with_scratch(&mut self) -> (&mut Vec<u8>, &mut PackScratch) {
        (Arc::make_mut(&mut self.spare), &mut self.scratch)
    }

    /// 打包完成后交换前后缓冲，使 `bytes` 指向最新实例数据。
    pub(crate) fn swap_buffers(&mut self) {
        std::mem::swap(&mut self.bytes, &mut self.spare);
    }
}

/// 主世界持有的实例化着色器资源。
#[derive(Resource)]
pub struct InstancedAssets {
    pub shader: Handle<Shader>,
}

impl FromWorld for InstancedAssets {
    fn from_world(world: &mut World) -> Self {
        let asset_server = world.resource::<AssetServer>();
        let shader = asset_server.add(Shader::from_wesl(
            include_str!("../instanced_units.wesl"),
            "instanced_units.wesl",
        ));
        Self { shader }
    }
}


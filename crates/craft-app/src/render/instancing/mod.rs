//! GPU 实例化渲染。
//!
//! - 默认路径 `GpuCompute`：主世界只做可见性/LOD 与 80B 单位状态打包，GPU Compute
//!   展开静态模型部件；渲染世界每帧在同一命令编码器内 dispatch compute 后直接绘制
//!   （不再需要间接绘制）；
//! - 回退路径 `GpuInstanced`（`CRAFT_RENDER=gpu`）：旧 CPU 64B 实例打包 + 单批次
//!   Storage Buffer 实例绘制；
//! - 回退路径 `CpuFallback`（`CRAFT_RENDER=cpu` 或 `CRAFT_CPU_RENDER=1`）：逐实体 CPU 渲染。
//! - `CRAFT_RENDER=compute` 可显式指定 GPU Compute（等价默认）；未识别的值保守回退旧 GPU 路径。

use std::sync::{Arc, OnceLock};

use bevy::prelude::*;
use bevy::shader::Shader;

pub(crate) mod expand;
pub(crate) mod gpu;
mod pack;
use pack::PackGpuScratch;

pub use gpu::InstancedRenderPlugin;
pub(crate) use expand::draw_gpu_expanded_units;
pub(crate) use gpu::draw_instanced_units;
pub use pack::{RenderCamera, pack_instances, pack_scene_into_lod};

/// 单实例字节数：4 × vec4<f32>（位置、四元数、颜色、尺寸）。
pub const INSTANCE_STRIDE: usize = 64;
/// 每实例顶点数（立方体 6 面 × 2 三角形）。
pub const CUBE_VERTEX_COUNT: u32 = 36;
/// 视图 uniform 字节数：mat4 + 3 × vec4。
pub const VIEW_UNIFORM_SIZE: u64 = 112;
/// GPU 计算展开输入：紧凑单位状态（5 × vec4<f32/u32>）。
pub(crate) const GPU_UNIT_STRIDE: usize = 80;
/// GPU 普通箭矢视觉描述字节数（3 × vec4<f32/u32>：位置、旋转、kind/lod/输出槽位）。
pub(crate) const GPU_ARROW_STRIDE: usize = 48;
/// GPU 静态模型部件模板字节数（3 × vec4<f32>）。
pub(crate) const GPU_PART_STRIDE: usize = 48;
/// GPU 模型模板范围表项字节数（start/count 两个 u32）。
pub(crate) const GPU_RANGE_STRIDE: usize = 8;
/// GPU 调色板条目字节数（vec4<f32>）。
pub(crate) const GPU_PALETTE_STRIDE: usize = 16;

/// 渲染后端选择（默认 GPU Compute；显式环境变量可回退）。
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderBackend {
    /// 旧 GPU 实例化打包路径（`CRAFT_RENDER=gpu` 回退）。
    GpuInstanced,
    /// GPU Compute 展开部件实例（默认路径）。
    GpuCompute,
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
            Self::from_values(&mode, &cpu_env)
        })
    }

    /// 解析显式回退/指定值；未设置或 `compute` 时默认走 GPU Compute。
    fn from_values(mode: &str, cpu_env: &str) -> Self {
        let mode = mode.trim();
        let cpu_env = cpu_env.trim();
        if mode.eq_ignore_ascii_case("cpu")
            || mode.eq_ignore_ascii_case("fallback")
            || cpu_env == "1"
            || cpu_env.eq_ignore_ascii_case("true")
        {
            RenderBackend::CpuFallback
        } else if mode.eq_ignore_ascii_case("gpu")
            || mode.eq_ignore_ascii_case("gpu_instanced")
            || mode.eq_ignore_ascii_case("gpu-instanced")
            || mode.eq_ignore_ascii_case("instanced")
        {
            RenderBackend::GpuInstanced
        } else if mode.is_empty()
            || mode.eq_ignore_ascii_case("compute")
            || mode.eq_ignore_ascii_case("gpu_compute")
            || mode.eq_ignore_ascii_case("gpu-compute")
        {
            RenderBackend::GpuCompute
        } else {
            // 环境变量拼写错误等未知值保守回退旧路径。
            RenderBackend::GpuInstanced
        }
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
}

impl InstancedRenderData {
    /// 取得下一帧可写缓冲（与当前 `bytes` 交替）；若旧缓冲仍被渲染世界持有则自动回退克隆。
    pub(crate) fn writable_spare(&mut self) -> &mut Vec<u8> {
        Arc::make_mut(&mut self.spare)
    }

    /// 打包完成后交换前后缓冲，使 `bytes` 指向最新实例数据。
    pub(crate) fn swap_buffers(&mut self) {
        std::mem::swap(&mut self.bytes, &mut self.spare);
    }
}

/// GPU Compute 展开路径的主世界紧凑单位状态缓冲（双缓冲 Arc 交接渲染世界）。
#[derive(Resource, Default)]
pub struct GpuUnitRenderData {
    /// 本帧紧凑 `GpuUnit` 记录字节。
    pub bytes: Arc<Vec<u8>>,
    spare: Arc<Vec<u8>>,
    /// 可见单位数量（每条 80 字节）。
    pub unit_count: u32,
    /// 这些单位展开后的部件实例总数（用于 GPU 输出缓冲容量/绘制实例数）。
    pub unit_part_count: u32,
    /// 本帧快照插值 alpha 与动画时钟（供 GPU 计算单位姿态）。
    pub alpha: f32,
    pub elapsed: f32,
    /// CPU 可见性/LOD 分级临时缓冲。
    pub(crate) scratch: PackGpuScratch,
}

impl GpuUnitRenderData {
    pub(crate) fn writable_spare_with_scratch(&mut self) -> (&mut Vec<u8>, &mut PackGpuScratch) {
        (Arc::make_mut(&mut self.spare), &mut self.scratch)
    }

    pub(crate) fn swap_buffers(&mut self) {
        std::mem::swap(&mut self.bytes, &mut self.spare);
    }
}

/// GPU Compute 箭矢展开路径的主世界紧凑箭矢描述缓冲（双缓冲 Arc 交接渲染世界）。
#[derive(Resource, Default)]
pub struct GpuArrowRenderData {
    /// 本帧可见箭矢描述字节（`GPU_ARROW_STRIDE`/条）。
    pub bytes: Arc<Vec<u8>>,
    spare: Arc<Vec<u8>>,
    /// 可见普通箭矢数量。
    pub arrow_count: u32,
    /// 这些箭矢展开后的部件实例总数（用于输出缓冲容量/绘制实例数）。
    pub arrow_part_count: u32,
    /// 本帧箭矢打包耗时（毫秒，仅诊断）。
    pub pack_ms: f32,
}

impl GpuArrowRenderData {
    pub(crate) fn writable_spare(&mut self) -> &mut Vec<u8> {
        Arc::make_mut(&mut self.spare)
    }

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

#[cfg(test)]
mod tests {
    use super::RenderBackend;

    #[test]
    fn render_backend_defaults_to_gpu_compute() {
        assert_eq!(
            RenderBackend::from_values("", ""),
            RenderBackend::GpuCompute
        );
        for mode in [
            "compute",
            "gpu_compute",
            "gpu-compute",
            "Compute",
            " COMPUTE ",
        ] {
            assert_eq!(
                RenderBackend::from_values(mode, ""),
                RenderBackend::GpuCompute,
                "mode={mode:?}"
            );
        }
    }

    #[test]
    fn render_backend_keeps_explicit_fallbacks() {
        for mode in [
            "gpu",
            "gpu_instanced",
            "gpu-instanced",
            "instanced",
            "GPU",
            "unknown",
            "typo",
        ] {
            assert_eq!(
                RenderBackend::from_values(mode, ""),
                RenderBackend::GpuInstanced,
                "mode={mode:?}"
            );
        }
        for mode in ["cpu", "fallback", "CPU", " fallback "] {
            assert_eq!(
                RenderBackend::from_values(mode, ""),
                RenderBackend::CpuFallback,
                "mode={mode:?}"
            );
        }
        for cpu_env in ["1", "true", "TRUE", " True "] {
            assert_eq!(
                RenderBackend::from_values("compute", cpu_env),
                RenderBackend::CpuFallback,
                "cpu_env={cpu_env:?}"
            );
        }
        assert_eq!(
            RenderBackend::from_values("gpu", "0"),
            RenderBackend::GpuInstanced
        );
        assert_eq!(
            RenderBackend::from_values("", "false"),
            RenderBackend::GpuCompute
        );
    }
}


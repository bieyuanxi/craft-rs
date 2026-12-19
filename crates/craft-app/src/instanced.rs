//! GPU 实例化渲染：单位/投射物紧凑实例打包 + 单批次 Storage Buffer 实例绘制。
//!
//! 架构：
//! - 主世界：`pack_instances` 每帧把存活单位与活跃投射物打包为 64 字节实例
//!   （位置/旋转四元数/线性配色/形状尺寸），复用同一 `Vec<u8>` 缓冲避免分配抖动；
//! - 渲染世界：提取实例数据 → 持久化 storage buffer（容量不足才重建）→ 每视图
//!   写入相机矩阵与光照参数 → 在 Core3d 主通道后以 `draw(0..36, 0..count)` 一次绘制。
//! - 环境变量 `CRAFT_RENDER=cpu`（或 `CRAFT_CPU_RENDER=1`）可切换回逐实体 CPU 回退路径。

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, OnceLock};

use bevy::camera::{MainPassResolutionOverride, Viewport};
use bevy::core_pipeline::core_3d::{
    CORE_3D_DEPTH_FORMAT, main_opaque_pass_3d, main_transparent_pass_3d,
};
use bevy::core_pipeline::{Core3d, Core3dSystems};
use bevy::prelude::*;
use bevy::render::camera::ExtractedCamera;
use bevy::render::render_resource::{
    BindGroup, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor, BindGroupLayoutEntries,
    binding_types::{storage_buffer_read_only_sized, uniform_buffer_sized},
    Buffer, BufferDescriptor, BufferUsages, CachedRenderPipelineId, ColorTargetState, ColorWrites,
    CompareFunction, DepthBiasState, DepthStencilState, Face, FragmentState, MultisampleState,
    PipelineCache, PrimitiveState, PrimitiveTopology, RenderPassDescriptor, RenderPipelineDescriptor,
    ShaderStages, StencilFaceState, StencilState, StoreOp, TextureFormat, VertexState,
};
use bevy::render::renderer::{RenderContext, RenderDevice, RenderQueue, ViewQuery};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget,
};
use bevy::render::{Extract, ExtractSchedule, Render, RenderApp, RenderSystems};
use bevy::shader::Shader;
use bevy::window::PrimaryWindow;

use craft_sim::{ProjectileKind, ProjectileSnapshot, UnitKind, UnitSnapshot, UnitState};

use crate::game::{ExplosionFx, GameState};
use crate::render::{projectile_index, team_linear_color};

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

/// 主世界持有的实例化着色器资源。
#[derive(Resource)]
pub struct InstancedAssets {
    pub shader: Handle<Shader>,
}

impl FromWorld for InstancedAssets {
    fn from_world(world: &mut World) -> Self {
        let asset_server = world.resource::<AssetServer>();
        let shader = asset_server.add(Shader::from_wgsl(
            include_str!("instanced_units.wgsl"),
            "instanced_units.wgsl",
        ));
        Self { shader }
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_rgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
    ]
}

/// 模型部件配色类别（按阵营套用调色板，保证敌我识别与兵种细节区分）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PartColor {
    Team,
    TeamDark,
    TeamLight,
    Skin,
    Metal,
    MetalDark,
    Wood,
    Leather,
    Horse,
    Gold,
}

/// 单位模型部件：偏移/尺寸均为局部空间（原点在脚底、+Z 朝向正面），
/// `rot` 为 XYZ 欧拉角（弧度），可组合出倾斜武器、炮管等细节。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ModelPart {
    pub offset: Vec3,
    pub size: Vec3,
    pub rot: Vec3,
    pub color: PartColor,
}

const ZERO_ROT: Vec3 = Vec3::ZERO;

const SWORDSMAN_PARTS: [ModelPart; 11] = [
    // 左腿（右腿/双臂追加在末尾，避免影响既有武器部件索引）。
    ModelPart {
        offset: Vec3::new(-0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.0),
        size: Vec3::new(0.52, 0.50, 0.36),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.08, 0.01),
        size: Vec3::new(0.26, 0.26, 0.26),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.0),
        size: Vec3::new(0.32, 0.14, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(-0.34, 0.76, 0.08),
        size: Vec3::new(0.10, 0.52, 0.42),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(-0.40, 0.76, 0.08),
        size: Vec3::new(0.06, 0.18, 0.18),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.34, 0.88, 0.20),
        size: Vec3::new(0.06, 0.66, 0.09),
        rot: Vec3::new(0.35, 0.0, 0.10),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.34, 0.57, 0.09),
        size: Vec3::new(0.07, 0.12, 0.16),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 右腿、左臂、右臂（行走摆动）。
    ModelPart {
        offset: Vec3::new(0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.27, 0.78, 0.0),
        size: Vec3::new(0.12, 0.38, 0.15),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.27, 0.78, 0.0),
        size: Vec3::new(0.12, 0.38, 0.15),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

/// 长矛兵待机/移动竖持长矛基准：矛身中心、旋转枢轴（双手握持高度）与前后握点高度。
const SPEAR_REST_CENTER: Vec3 = Vec3::new(0.0, 1.30, 0.50);
const SPEAR_REST_PIVOT: Vec3 = Vec3::new(0.0, 0.98, 0.50);
const SPEAR_GRIP_FRONT_Y: f32 = 1.12;
const SPEAR_GRIP_REAR_Y: f32 = 0.82;
/// 双臂前伸握矛时的肩部锚点（位于躯干前表面之外，避免手臂穿入躯干）。
const SPEAR_SHOULDER_LEFT: Vec3 = Vec3::new(-0.24, 0.94, 0.22);
const SPEAR_SHOULDER_RIGHT: Vec3 = Vec3::new(0.24, 0.94, 0.22);
/// 戳刺倾角（距竖直方向，接近水平略向上）与冲锋倾角（高于戳刺角度）。
const SPEAR_THRUST_TILT: f32 = 1.45;
const SPEAR_CHARGE_TILT: f32 = 1.12;

/// 长矛兵（“叉”）：待机/移动竖持长矛，双手在身前握持（左臂前伸避免穿入躯干），无盾牌。
/// 部件索引：0 左腿、1 躯干、2 头、3 头盔、4 矛杆、5 矛尖、6 右腿、7 左臂、8 右臂、9 羽饰。
const SPEARMAN_PARTS: [ModelPart; 10] = [
    ModelPart {
        offset: Vec3::new(-0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.0),
        size: Vec3::new(0.46, 0.50, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.08, 0.01),
        size: Vec3::new(0.25, 0.25, 0.25),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.0),
        size: Vec3::new(0.30, 0.14, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 长矛竖直持握于身前（z=0.46，位于躯干前表面之外）；攻击时才前倒戳刺。
    ModelPart {
        offset: SPEAR_REST_CENTER,
        size: Vec3::new(0.055, 2.30, 0.055),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.0, 2.50, 0.50),
        size: Vec3::new(0.10, 0.28, 0.07),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 右腿。
    ModelPart {
        offset: Vec3::new(0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 左臂前伸握矛（左肩前侧 → 前握点，整条手臂位于躯干前方）。
    ModelPart {
        offset: Vec3::new(-0.12, 1.03, 0.36),
        size: Vec3::new(0.11, 0.4104, 0.11),
        rot: Vec3::new(0.7898, -0.2811, -0.6545),
        color: PartColor::TeamDark,
    },
    // 右臂前伸握矛（右肩前侧 → 后握点）。
    ModelPart {
        offset: Vec3::new(0.12, 0.88, 0.36),
        size: Vec3::new(0.11, 0.3878, 0.11),
        rot: Vec3::new(1.2435, 0.7037, 0.9469),
        color: PartColor::TeamDark,
    },
    // 头盔羽饰。
    ModelPart {
        offset: Vec3::new(0.0, 1.33, 0.0),
        size: Vec3::new(0.10, 0.12, 0.34),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
];

const ARCHER_PARTS: [ModelPart; 18] = [
    ModelPart {
        offset: Vec3::new(-0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.66, 0.0),
        size: Vec3::new(0.38, 0.46, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.00, 0.01),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.14, -0.01),
        size: Vec3::new(0.34, 0.12, 0.34),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 短弓：握把 + 上下各两段折线弓臂 + 弓弦 + 搭箭，组成可辨识的弧线轮廓。
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.26),
        size: Vec3::new(0.06, 0.16, 0.08),
        rot: ZERO_ROT,
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.085, 0.12),
        size: Vec3::new(0.016, 0.49, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.595, 0.12),
        size: Vec3::new(0.016, 0.49, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.035, 0.225),
        size: Vec3::new(0.045, 0.22, 0.06),
        rot: Vec3::new(-0.234, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.235, 0.16),
        size: Vec3::new(0.04, 0.21, 0.055),
        rot: Vec3::new(-0.398, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.645, 0.225),
        size: Vec3::new(0.045, 0.22, 0.06),
        rot: Vec3::new(0.234, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.445, 0.16),
        size: Vec3::new(0.04, 0.21, 0.055),
        rot: Vec3::new(0.398, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.48),
        size: Vec3::new(0.028, 0.028, 0.64),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.83),
        size: Vec3::new(0.06, 0.06, 0.14),
        rot: Vec3::new(0.0, 0.0, std::f32::consts::FRAC_PI_4),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.84, -0.15),
        size: Vec3::new(0.13, 0.44, 0.13),
        rot: Vec3::new(0.22, 0.0, 0.22),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.22, 1.07, -0.10),
        size: Vec3::new(0.10, 0.08, 0.10),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 右腿、左臂、右臂（行走摆动）。
    ModelPart {
        offset: Vec3::new(0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

/// 抛射弓手：宽檐软帽 + 长弓（更长弓臂/弓弦/搭箭）+ 高箭袋，轮廓明显区别于普通弓手。
const HIGH_ARC_ARCHER_PARTS: [ModelPart; 19] = [
    ModelPart {
        offset: Vec3::new(-0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.66, 0.0),
        size: Vec3::new(0.38, 0.46, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.00, 0.01),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.125, 0.0),
        size: Vec3::new(0.46, 0.06, 0.46),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.20, 0.0),
        size: Vec3::new(0.26, 0.14, 0.26),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 长弓：金色握把 + 四段弓臂 + 长弓弦 + 搭箭。
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.28),
        size: Vec3::new(0.065, 0.18, 0.08),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.16, 0.10),
        size: Vec3::new(0.016, 0.64, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.52, 0.10),
        size: Vec3::new(0.016, 0.64, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.075, 0.23),
        size: Vec3::new(0.045, 0.30, 0.058),
        rot: Vec3::new(-0.332, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.35, 0.14),
        size: Vec3::new(0.04, 0.27, 0.052),
        rot: Vec3::new(-0.298, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.605, 0.23),
        size: Vec3::new(0.045, 0.30, 0.058),
        rot: Vec3::new(0.332, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.33, 0.14),
        size: Vec3::new(0.04, 0.27, 0.052),
        rot: Vec3::new(0.298, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.50),
        size: Vec3::new(0.028, 0.028, 0.78),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.93),
        size: Vec3::new(0.065, 0.065, 0.15),
        rot: Vec3::new(0.0, 0.0, std::f32::consts::FRAC_PI_4),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.86, -0.16),
        size: Vec3::new(0.14, 0.56, 0.14),
        rot: Vec3::new(0.22, 0.0, 0.22),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.23, 1.14, -0.09),
        size: Vec3::new(0.12, 0.10, 0.12),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 右腿、左臂、右臂（行走摆动）。
    ModelPart {
        offset: Vec3::new(0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

// ---- 渲染 LOD：中景 2 盒简化体、远景 1 盒代理 ----
const SWORDSMAN_LOD1: [ModelPart; 2] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.55, 1.05, 0.45),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.05, 0.0),
        size: Vec3::new(0.30, 0.28, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
];

const SPEARMAN_LOD1: [ModelPart; 3] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.50, 1.05, 0.38),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.05, 0.0),
        size: Vec3::new(0.26, 0.26, 0.26),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.25, 0.40),
        size: Vec3::new(0.055, 2.10, 0.055),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

const ARCHER_LOD1: [ModelPart; 3] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.60, 0.0),
        size: Vec3::new(0.45, 1.05, 0.40),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.0),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.14),
        size: Vec3::new(0.05, 0.95, 0.06),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

const HIGH_ARC_LOD1: [ModelPart; 4] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.38, 1.10, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.0),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.12, 0.0),
        size: Vec3::new(0.42, 0.10, 0.42),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.12),
        size: Vec3::new(0.05, 1.24, 0.06),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

const CAVALRY_LOD1: [ModelPart; 2] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.65, 0.0),
        size: Vec3::new(0.80, 0.90, 1.30),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.25, 0.0),
        size: Vec3::new(0.44, 0.55, 0.44),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
];

const CANNON_LOD1: [ModelPart; 2] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.40, 0.0),
        size: Vec3::new(0.80, 0.60, 1.25),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.75, 0.10),
        size: Vec3::new(0.35, 0.30, 0.90),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
];

fn unit_lod1_parts(kind: UnitKind) -> &'static [ModelPart] {
    match kind {
        UnitKind::Swordsman => &SWORDSMAN_LOD1,
        UnitKind::Archer => &ARCHER_LOD1,
        UnitKind::Cavalry => &CAVALRY_LOD1,
        UnitKind::Cannon => &CANNON_LOD1,
        UnitKind::HighArcArcher => &HIGH_ARC_LOD1,
        UnitKind::Spearman => &SPEARMAN_LOD1,
    }
}

/// 远景单盒代形的 (尺寸, 局部中心偏移)。
fn unit_lod2_shape(kind: UnitKind) -> (Vec3, Vec3) {
    match kind {
        UnitKind::Swordsman => (
            Vec3::new(0.60, 1.30, 0.50),
            Vec3::new(0.0, 0.65, 0.0),
        ),
        UnitKind::Archer => (
            Vec3::new(0.48, 1.20, 0.42),
            Vec3::new(0.0, 0.60, 0.0),
        ),
        UnitKind::Cavalry => (
            Vec3::new(0.85, 1.55, 1.40),
            Vec3::new(0.0, 0.78, 0.0),
        ),
        UnitKind::Cannon => (
            Vec3::new(0.85, 0.90, 1.35),
            Vec3::new(0.0, 0.45, 0.0),
        ),
        UnitKind::HighArcArcher => (
            Vec3::new(0.50, 1.25, 0.46),
            Vec3::new(0.0, 0.63, 0.0),
        ),
        UnitKind::Spearman => (
            Vec3::new(0.55, 1.35, 0.46),
            Vec3::new(0.0, 0.68, 0.0),
        ),
    }
}

const CAVALRY_PARTS: [ModelPart; 18] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.78, 0.0),
        size: Vec3::new(0.48, 0.44, 0.98),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.46),
        size: Vec3::new(0.24, 0.46, 0.30),
        rot: Vec3::new(0.35, 0.0, 0.0),
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.68),
        size: Vec3::new(0.22, 0.24, 0.38),
        rot: Vec3::new(0.10, 0.0, 0.0),
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.86, -0.53),
        size: Vec3::new(0.10, 0.34, 0.12),
        rot: Vec3::new(-0.45, 0.0, 0.0),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.30, 0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.17, 0.30, 0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.30, -0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.17, 0.30, -0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.99, 0.0),
        size: Vec3::new(0.58, 0.14, 0.52),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.22, -0.02),
        size: Vec3::new(0.38, 0.42, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.55, -0.02),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.68, -0.02),
        size: Vec3::new(0.30, 0.12, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.20, 0.06),
        size: Vec3::new(0.05, 1.45, 0.05),
        rot: Vec3::new(0.30, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.94, 0.29),
        size: Vec3::new(0.07, 0.18, 0.07),
        rot: Vec3::new(0.30, 0.0, 0.0),
        color: PartColor::Gold,
    },
    // 骑手双腿、双臂（追加在末尾，不影响骑枪索引）。
    ModelPart {
        offset: Vec3::new(-0.28, 1.04, 0.04),
        size: Vec3::new(0.12, 0.42, 0.18),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.28, 1.04, 0.04),
        size: Vec3::new(0.12, 0.42, 0.18),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.24, 1.29, 0.0),
        size: Vec3::new(0.11, 0.34, 0.13),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.24, 1.29, 0.0),
        size: Vec3::new(0.11, 0.34, 0.13),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

const CANNON_PARTS: [ModelPart; 8] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.40, 0.0),
        size: Vec3::new(0.62, 0.26, 1.00),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(-0.39, 0.26, -0.10),
        size: Vec3::new(0.12, 0.46, 0.46),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.39, 0.26, -0.10),
        size: Vec3::new(0.12, 0.46, 0.46),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.16),
        size: Vec3::new(0.24, 0.24, 1.08),
        rot: Vec3::new(-0.20, 0.0, 0.0),
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.83, 0.69),
        size: Vec3::new(0.30, 0.30, 0.14),
        rot: Vec3::new(-0.20, 0.0, 0.0),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.63, -0.31),
        size: Vec3::new(0.28, 0.28, 0.22),
        rot: Vec3::new(-0.20, 0.0, 0.0),
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.48, 0.43),
        size: Vec3::new(0.66, 0.24, 0.10),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.30, -0.62),
        size: Vec3::new(0.10, 0.10, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

/// 按兵种返回模型部件表（GPU 实例化与 CPU 回退共用同一数据源）。
pub(crate) fn unit_parts(kind: UnitKind) -> &'static [ModelPart] {
    match kind {
        UnitKind::Swordsman => &SWORDSMAN_PARTS,
        UnitKind::Archer => &ARCHER_PARTS,
        UnitKind::Cavalry => &CAVALRY_PARTS,
        UnitKind::Cannon => &CANNON_PARTS,
        UnitKind::HighArcArcher => &HIGH_ARC_ARCHER_PARTS,
        UnitKind::Spearman => &SPEARMAN_PARTS,
    }
}

fn part_color_index(color: PartColor) -> usize {
    match color {
        PartColor::Team => 0,
        PartColor::TeamDark => 1,
        PartColor::TeamLight => 2,
        PartColor::Skin => 3,
        PartColor::Metal => 4,
        PartColor::MetalDark => 5,
        PartColor::Wood => 6,
        PartColor::Leather => 7,
        PartColor::Horse => 8,
        PartColor::Gold => 9,
    }
}

/// 预计算的线性颜色调色板：`[阵营][PartColor]`。
/// 避免每帧为数十万实例重复做 sRGB→linear 的 `powf` 转换。
fn color_palette() -> &'static [[[f32; 3]; 10]; 2] {
    static PALETTE: OnceLock<[[[f32; 3]; 10]; 2]> = OnceLock::new();
    PALETTE.get_or_init(|| {
        std::array::from_fn(|team| {
            let base = linear_rgb(team_linear_color(team));
            [
                base,
                [base[0] * 0.55, base[1] * 0.55, base[2] * 0.62],
                [
                    (base[0] * 1.25 + 0.04).min(1.0),
                    (base[1] * 1.25 + 0.04).min(1.0),
                    (base[2] * 1.25 + 0.04).min(1.0),
                ],
                linear_rgb([0.93, 0.76, 0.60]),
                linear_rgb([0.82, 0.84, 0.88]),
                linear_rgb([0.28, 0.30, 0.34]),
                linear_rgb([0.48, 0.32, 0.18]),
                linear_rgb([0.30, 0.21, 0.13]),
                linear_rgb([0.38, 0.26, 0.17]),
                linear_rgb([0.88, 0.70, 0.28]),
            ]
        })
    })
}

/// 解析部件线性颜色：阵营色由场景蓝/红基色派生深浅，其余为材质固定色。
pub(crate) fn part_color_linear(team: usize, color: PartColor) -> [f32; 3] {
    color_palette()[team.min(1)][part_color_index(color)]
}

/// 部件局部欧拉角转四元数。
pub(crate) fn part_rotation(euler: Vec3) -> Quat {
    if euler == Vec3::ZERO {
        Quat::IDENTITY
    } else if euler.y == 0.0 && euler.z == 0.0 {
        Quat::from_rotation_x(euler.x)
    } else if euler.x == 0.0 && euler.z == 0.0 {
        Quat::from_rotation_y(euler.y)
    } else if euler.x == 0.0 && euler.y == 0.0 {
        Quat::from_rotation_z(euler.z)
    } else {
        Quat::from_euler(EulerRot::XYZ, euler.x, euler.y, euler.z)
    }
}

/// 预计算的部件静态模板：避免每帧对每个部件重复做欧拉角转四元数与颜色索引映射。
#[derive(Clone, Copy)]
struct PartTemplate {
    offset: Vec3,
    size: Vec3,
    rot: Quat,
    color: usize,
}

fn kind_slot(kind: UnitKind) -> usize {
    match kind {
        UnitKind::Swordsman => 0,
        UnitKind::Archer => 1,
        UnitKind::Cavalry => 2,
        UnitKind::Cannon => 3,
        UnitKind::HighArcArcher => 4,
        UnitKind::Spearman => 5,
    }
}

fn build_part_templates(parts: &[ModelPart]) -> Vec<PartTemplate> {
    parts
        .iter()
        .map(|part| PartTemplate {
            offset: part.offset,
            size: part.size,
            rot: part_rotation(part.rot),
            color: part_color_index(part.color),
        })
        .collect()
}

/// 按兵种返回 LOD0 完整模型的预计算模板。
fn unit_part_templates(kind: UnitKind) -> &'static [PartTemplate] {
    static TEMPLATES: OnceLock<[Vec<PartTemplate>; 6]> = OnceLock::new();
    let all = TEMPLATES.get_or_init(|| {
        std::array::from_fn(|slot| {
            let kind = match slot {
                0 => UnitKind::Swordsman,
                1 => UnitKind::Archer,
                2 => UnitKind::Cavalry,
                3 => UnitKind::Cannon,
                4 => UnitKind::HighArcArcher,
                _ => UnitKind::Spearman,
            };
            build_part_templates(unit_parts(kind))
        })
    });
    &all[kind_slot(kind)]
}

/// 按兵种返回 LOD1 简化模型的预计算模板。
fn unit_lod1_templates(kind: UnitKind) -> &'static [PartTemplate] {
    static TEMPLATES: OnceLock<[Vec<PartTemplate>; 6]> = OnceLock::new();
    let all = TEMPLATES.get_or_init(|| {
        std::array::from_fn(|slot| {
            let kind = match slot {
                0 => UnitKind::Swordsman,
                1 => UnitKind::Archer,
                2 => UnitKind::Cavalry,
                3 => UnitKind::Cannon,
                4 => UnitKind::HighArcArcher,
                _ => UnitKind::Spearman,
            };
            build_part_templates(unit_lod1_parts(kind))
        })
    });
    &all[kind_slot(kind)]
}

fn unit_instance_count(s: &UnitSnapshot, lod: usize) -> usize {
    match lod {
        0 => unit_part_templates(s.kind).len(),
        1 => unit_lod1_templates(s.kind).len(),
        _ => 1,
    }
}

fn projectile_color(kind: ProjectileKind) -> [f32; 4] {
    let srgb = match kind {
        ProjectileKind::Arrow => [0.98, 0.82, 0.32],
        ProjectileKind::Bullet => [1.0, 0.95, 0.7],
        ProjectileKind::Cannonball => [0.12, 0.12, 0.14],
        ProjectileKind::Shell => [1.0, 0.42, 0.1],
        ProjectileKind::LongArrow => [0.72, 0.95, 0.42],
    };
    let c = linear_rgb(srgb);
    [c[0], c[1], c[2], 1.0]
}

/// 精细箭矢模型的实例部件数：木箭杆 + 阶梯金属箭头（2 段）+ 三片尾羽。
const ARROW_MODEL_PARTS: usize = 6;
/// 箭矢模型整体缩放：箭矢本体缩小，提升高速箭雨的视觉密度与清晰度。
const ARROW_MODEL_SCALE: f32 = 0.62;
const ARROW_LONG_MODEL_SCALE: f32 = 0.72;
/// 箭杆与箭头线性空间配色（自发光，保证战场远距离仍可辨认轮廓）。
const ARROW_SHAFT_COLOR: [f32; 4] = [0.42, 0.18, 0.045, 1.0];
const ARROW_HEAD_COLOR: [f32; 4] = [0.67, 0.75, 0.86, 1.0];

/// 打包单支箭矢的精细多部件模型（局部 +Z 为飞行方向）：
/// 细木箭杆、菱形截面阶梯收尖的金属箭头、绕箭杆 120° 分布的三片尾羽。
fn pack_arrow_instances(
    bytes: &mut Vec<u8>,
    pos: Vec3,
    rot: Quat,
    kind: ProjectileKind,
) -> u32 {
    // 高抛箭仍略长于普通箭矢，但两者整体都比旧版缩小。
    let scale = if matches!(kind, ProjectileKind::LongArrow) {
        ARROW_LONG_MODEL_SCALE
    } else {
        ARROW_MODEL_SCALE
    };
    let fletch_color = projectile_color(kind);
    // 木箭杆：尾端约 -0.43s，前端插入箭头内部。
    push_instance(
        bytes,
        pos + rot * Vec3::new(0.0, 0.0, -0.04 * scale),
        rot,
        ARROW_SHAFT_COLOR,
        Vec3::new(0.055, 0.055, 0.78 * scale),
    );
    // 金属箭头：45° 滚转形成菱形截面，前接更窄一段形成收尖轮廓。
    let head_rot = rot * Quat::from_rotation_z(std::f32::consts::FRAC_PI_4);
    push_instance(
        bytes,
        pos + rot * Vec3::new(0.0, 0.0, 0.355 * scale),
        head_rot,
        ARROW_HEAD_COLOR,
        Vec3::new(0.095, 0.095, 0.17 * scale),
    );
    push_instance(
        bytes,
        pos + rot * Vec3::new(0.0, 0.0, 0.455 * scale),
        head_rot,
        ARROW_HEAD_COLOR,
        Vec3::new(0.052, 0.052, 0.14 * scale),
    );
    // 三片尾羽：绕箭杆 120° 分布，薄片厚度方向为切向、宽度方向为径向。
    for i in 0..3 {
        let angle = std::f32::consts::TAU * i as f32 / 3.0;
        let radial = Vec3::new(angle.cos(), angle.sin(), 0.0);
        let vane_rot = rot * Quat::from_rotation_z(angle);
        let offset = rot * (radial * (0.080 * scale) + Vec3::new(0.0, 0.0, -0.315 * scale));
        push_instance(
            bytes,
            pos + offset,
            vane_rot,
            fletch_color,
            Vec3::new(0.115 * scale, 0.016, 0.22 * scale),
        );
    }
    ARROW_MODEL_PARTS as u32
}

/// 把单个实例编码为 64 字节（16 个 LE f32），供 Vec 追加与并行分块切片直写共用。
#[inline]
fn encode_instance(
    dst: &mut [u8],
    pos: Vec3,
    rot: Quat,
    color: [f32; 4],
    shape: Vec3,
) {
    debug_assert_eq!(dst.len(), INSTANCE_STRIDE);
    let values = [
        pos.x,
        pos.y,
        pos.z,
        0.0,
        rot.x,
        rot.y,
        rot.z,
        rot.w,
        color[0],
        color[1],
        color[2],
        color[3],
        shape.x,
        shape.y,
        shape.z,
        0.0,
    ];
    for (chunk, v) in dst.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        chunk.copy_from_slice(&v.to_le_bytes());
    }
}

fn push_instance(
    bytes: &mut Vec<u8>,
    pos: Vec3,
    rot: Quat,
    color: [f32; 4],
    shape: Vec3,
) {
    let mut raw = [0u8; INSTANCE_STRIDE];
    encode_instance(&mut raw, pos, rot, color, shape);
    bytes.extend_from_slice(&raw);
}

/// 实例写入目标：串行路径直接追加到 Vec，避免整块输出缓冲预先零初始化；
/// 并行路径写入预先切分好的字节切片。
trait InstanceWriter {
    fn write_instance(&mut self, pos: Vec3, rot: Quat, color: [f32; 4], shape: Vec3);
}

/// 直接向预分配的字节切片写入实例，避免并行打包时每个实例做 Vec 扩容检查与拷贝。
struct SliceWriter<'a> {
    buf: &'a mut [u8],
    offset: usize,
}

impl<'a> SliceWriter<'a> {
    #[inline]
    fn write_instance(
        &mut self,
        pos: Vec3,
        rot: Quat,
        color: [f32; 4],
        shape: Vec3,
    ) {
        let end = self.offset + INSTANCE_STRIDE;
        debug_assert!(end <= self.buf.len(), "实例写入超出预估字节范围");
        encode_instance(&mut self.buf[self.offset..end], pos, rot, color, shape);
        self.offset = end;
    }
}

impl InstanceWriter for SliceWriter<'_> {
    #[inline]
    fn write_instance(&mut self, pos: Vec3, rot: Quat, color: [f32; 4], shape: Vec3) {
        SliceWriter::write_instance(self, pos, rot, color, shape);
    }
}

/// 串行打包使用：在已有的 `Vec<u8>` 容量上直接追加，无需先将目标长度整体清零。
struct VecWriter<'a> {
    bytes: &'a mut Vec<u8>,
}

impl InstanceWriter for VecWriter<'_> {
    #[inline]
    fn write_instance(&mut self, pos: Vec3, rot: Quat, color: [f32; 4], shape: Vec3) {
        push_instance(self.bytes, pos, rot, color, shape);
    }
}

fn hash01(seed: u32, index: u32) -> f32 {
    let mut x = seed ^ index.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    (x & 0x00FF_FFFF) as f32 / 16_777_215.0
}

fn mix_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// 单次爆炸最多输出的实例数（闪光核心 + 火焰团 + 火花 + 烟团）。
pub const MAX_FX_INSTANCES_PER_EXPLOSION: usize = 20;

/// 把爆炸特效展开为少量自发光立方体实例（与单位共用单批次 GPU 实例化管线）。
/// 全过程在 CPU 只做 O(活跃特效 × 16) 的确定性计算，GPU 端不增加 draw call。
pub fn pack_explosion_instances(fx: &ExplosionFx, bytes: &mut Vec<u8>) -> u32 {
    let life = fx.life.max(0.05);
    let t = (fx.age / life).clamp(0.0, 1.0);
    if t >= 1.0 {
        return 0;
    }
    let base = (fx.radius * 0.62).clamp(0.9, 4.5);
    let age = fx.age.max(0.0);
    let mut pushed = 0u32;

    // 1) 闪光核心：前段迅速膨胀再收缩，白热 → 橙红。
    let core_t = (t * 2.6).clamp(0.0, 1.0);
    let core = base * 1.55 * (1.0 - core_t).powi(2);
    if core > 0.04 {
        let c = mix_rgb([2.3, 1.85, 0.75], [1.45, 0.46, 0.06], core_t);
        let pos = Vec3::new(
            fx.pos.x,
            fx.pos.y + base * 0.45 + age * base * 0.35,
            fx.pos.z,
        );
        push_instance(
            bytes,
            pos,
            Quat::from_rotation_y(hash01(fx.seed, 1) * std::f32::consts::TAU),
            [c[0], c[1], c[2], 1.0],
            Vec3::splat(core),
        );
        pushed += 1;
    }

    // 2) 火焰团：向外扩散并上升，逐渐缩小变暗。
    for i in 0..6u32 {
        let k = 10 + i * 4;
        let angle = hash01(fx.seed, k) * std::f32::consts::TAU;
        let r = 0.25 + 0.55 * hash01(fx.seed, k + 1);
        let rise_k = 0.5 + 0.5 * hash01(fx.seed, k + 2);
        let size = base
            * (0.44 + 0.28 * hash01(fx.seed, k + 3))
            * (0.30 + 0.70 * (t * 7.0).min(1.0))
            * (1.0 - t).powf(0.65);
        if size <= 0.025 {
            continue;
        }
        let dist = base * r * t.sqrt();
        let pos = Vec3::new(
            fx.pos.x + angle.cos() * dist,
            fx.pos.y + base * 0.40 + base * (0.2 + 0.7 * t) * rise_k,
            fx.pos.z + angle.sin() * dist,
        );
        let c = mix_rgb([1.85, 0.88, 0.22], [0.72, 0.14, 0.02], (t * 1.35).min(1.0));
        push_instance(
            bytes,
            pos,
            Quat::from_rotation_y(angle + hash01(fx.seed, k + 1) * std::f32::consts::TAU),
            [c[0], c[1], c[2], 1.0],
            Vec3::splat(size),
        );
        pushed += 1;
    }

    // 3) 火花碎片：真实秒数抛物线飞行，快速缩小熄灭。
    const SPARK_LIFE: f32 = 0.48;
    if age < SPARK_LIFE {
        let st = (age / SPARK_LIFE).clamp(0.0, 1.0);
        for i in 0..7u32 {
            let k = 60 + i * 5;
            let angle = hash01(fx.seed, k) * std::f32::consts::TAU;
            let speed = base * (1.5 + 1.9 * hash01(fx.seed, k + 1));
            let up = base * (1.15 + 1.55 * hash01(fx.seed, k + 2));
            let size = base
                * (0.085 + 0.075 * hash01(fx.seed, k + 3))
                * (1.0 - st).powf(0.5);
            if size <= 0.015 {
                continue;
            }
            let pos = Vec3::new(
                fx.pos.x + angle.cos() * speed * age,
                fx.pos.y + base * 0.35 + up * age - 4.9 * age * age,
                fx.pos.z + angle.sin() * speed * age,
            );
            if pos.y < fx.pos.y {
                continue;
            }
            let c = mix_rgb([2.0, 1.15, 0.30], [1.05, 0.24, 0.03], st);
            push_instance(
                bytes,
                pos,
                Quat::from_euler(EulerRot::XYZ, angle, angle * 0.7, st * 3.0),
                [c[0], c[1], c[2], 1.0],
                Vec3::splat(size),
            );
            pushed += 1;
        }
    }

    // 4) 烟团：后半程升腾扩散，暗红烟过渡为灰色并收尾消散。
    let smoke_t = ((t - 0.16) / 0.84).clamp(0.0, 1.0);
    if smoke_t > 0.0 {
        for i in 0..5u32 {
            let k = 120 + i * 4;
            let angle = hash01(fx.seed, k) * std::f32::consts::TAU;
            let r = 0.18 + 0.55 * hash01(fx.seed, k + 1);
            let rise_k = 0.5 + 0.6 * hash01(fx.seed, k + 2);
            let size = base
                * (0.46 + 0.26 * hash01(fx.seed, k + 3))
                * (0.35 + 0.65 * smoke_t.sqrt())
                * (1.0 - smoke_t).powf(0.55);
            if size <= 0.025 {
                continue;
            }
            let dist = base * r * smoke_t.sqrt();
            let pos = Vec3::new(
                fx.pos.x + angle.cos() * dist,
                fx.pos.y + base * 0.45 + base * (0.35 + 1.05 * smoke_t) * rise_k,
                fx.pos.z + angle.sin() * dist,
            );
            let c = mix_rgb([0.42, 0.14, 0.04], [0.25, 0.23, 0.22], (smoke_t * 1.7).min(1.0));
            push_instance(
                bytes,
                pos,
                Quat::from_rotation_y(angle + smoke_t * 1.5),
                [c[0], c[1], c[2], 1.0],
                Vec3::splat(size),
            );
            pushed += 1;
        }
    }
    pushed
}

/// 最短路径角度插值（处理 -π/π 跨界）。
pub(crate) fn lerp_yaw(a: f32, b: f32, t: f32) -> f32 {
    let mut delta = b - a;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta < -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    a + delta * t
}

/// 一次攻击动作的进度与包络（弓手按完整攻击间隔播放“拉弓→放箭”循环）。
#[derive(Clone, Copy)]
struct AttackAnim {
    /// 0..=1 的动作进度。
    progress: f32,
    /// 0..=1 的躯干动作强度。
    envelope: f32,
}

/// 各兵种攻击动作周期（秒）：弓手与真实攻击间隔对齐，放箭时刻正好在周期回绕处。
fn attack_duration(kind: UnitKind) -> f32 {
    match kind {
        UnitKind::Swordsman => 0.30,
        UnitKind::Spearman => 0.34,
        UnitKind::Cavalry => 0.32,
        UnitKind::Cannon => 0.38,
        UnitKind::Archer | UnitKind::HighArcArcher => {
            let interval = kind.default_stats().attack_interval;
            if interval.is_finite() && interval > 0.0 {
                interval
            } else {
                2.2
            }
        }
    }
}

/// 攻击动作：不在攻击动作时间内返回 None。
fn attack_anim(kind: UnitKind, attack_elapsed: f32) -> Option<AttackAnim> {
    let duration = attack_duration(kind);
    if !attack_elapsed.is_finite() || attack_elapsed < 0.0 || attack_elapsed >= duration {
        return None;
    }
    let progress = (attack_elapsed / duration).clamp(0.0, 1.0);
    let envelope = if matches!(kind, UnitKind::Cannon) {
        (1.0 - progress).powi(2)
    } else {
        (std::f32::consts::PI * progress).sin()
    };
    Some(AttackAnim {
        progress,
        envelope,
    })
}

fn smooth01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 弓手一次射击循环：`aim` 抬弓瞄准、`draw` 拉弦程度、`recoil` 放箭瞬间回弹。
/// 周期回绕（p≈0）对应放箭时刻，随后收弓；中段重新抬弓并逐渐拉满弦。
fn archer_pose(p: f32) -> (f32, f32, f32) {
    let aim = if p < 0.12 {
        1.0
    } else if p < 0.38 {
        1.0 - smooth01((p - 0.12) / 0.26)
    } else if p < 0.45 {
        0.0
    } else {
        smooth01((p - 0.45) / 0.35)
    };
    let draw = if p < 0.45 {
        0.0
    } else {
        smooth01((p - 0.45) / 0.45)
    };
    let recoil = if p < 0.10 {
        1.0 - p / 0.10
    } else {
        0.0
    };
    (aim, draw, recoil)
}

/// 由已求得的攻击动作包络计算躯干前冲/前倾，避免同一单位重复求值。
fn attack_body_pose_from_anim(kind: UnitKind, anim: Option<AttackAnim>) -> (f32, f32) {
    let Some(anim) = anim else {
        return (0.0, 0.0);
    };
    let env = anim.envelope;
    match kind {
        UnitKind::Swordsman => (0.10 * env, 0.10 * env),
        UnitKind::Spearman => (0.14 * env, 0.08 * env),
        UnitKind::Archer | UnitKind::HighArcArcher => (0.03 * env, 0.04 * env),
        UnitKind::Cavalry => (0.16 * env, 0.06 * env),
        UnitKind::Cannon => (-0.05 * env, -0.03 * env),
    }
}

/// 攻击时躯干整体前冲/后坐距离与前倾弧度 `(forward_lunge, pitch_lean)`，同时供 GPU 与 CPU 渲染使用。
pub(crate) fn attack_body_pose(kind: UnitKind, attack_elapsed: f32) -> (f32, f32) {
    attack_body_pose_from_anim(kind, attack_anim(kind, attack_elapsed))
}

/// 绕枢轴旋转部件：同时更新局部偏移与朝向。
fn rotate_part_about(offset: &mut Vec3, rot: &mut Quat, pivot: Vec3, delta: Quat) {
    *offset = pivot + delta * (*offset - pivot);
    *rot = delta * *rot;
}

/// 长矛兵竖持时沿矛轴（+Y）的握点位置（x/z 取枢轴平面）。
fn spear_grip_point(y: f32) -> Vec3 {
    Vec3::new(SPEAR_REST_PIVOT.x, y, SPEAR_REST_PIVOT.z)
}

/// 弓手肩部俯仰枢轴（局部空间）：弓与持弓/拉弦手臂绕此点随实际发射俯仰角转动。
const ARCHER_AIM_PIVOT: Vec3 = Vec3::new(0.0, 0.93, 0.0);
/// 弓手表现层仰俯角下限/上限（弧度）：高抛弓手实际弹道可接近垂直，
/// 表现层限制在 60° 内，避免弓与手臂绕肩翻转过度导致穿模/姿势失真。
const AIM_PITCH_MIN: f32 = -0.6;
const AIM_PITCH_MAX: f32 = 1.05;

/// 把长条盒体摆放到 from ↔ to 之间（长度随两点距离伸缩），用于弓弦与手臂。
fn place_segment_between(
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    from: Vec3,
    to: Vec3,
) {
    let diff = to - from;
    let len = diff.length().max(0.001);
    *offset = (from + to) * 0.5;
    *rot = Quat::from_rotation_arc(Vec3::Y, diff / len);
    size.y = len;
}

/// 按兵种对武器/弓弦/炮管等部件叠加攻击动作（弓手为拉弓放箭，骑兵为平端骑枪突刺）。
fn apply_part_attack(
    kind: UnitKind,
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    anim: AttackAnim,
    aim_pitch: f32,
) {
    let env = anim.envelope;
    let p = anim.progress;
    let pitch = if aim_pitch.is_finite() {
        aim_pitch.clamp(AIM_PITCH_MIN, AIM_PITCH_MAX)
    } else {
        0.0
    };
    match kind {
        UnitKind::Swordsman => {
            // 仅剑刃（6）与剑柄（7）绕右肩前挥下劈；腿/臂由步态逻辑控制，
            // 不能随剑一起旋转，否则会出现腿向后甩、双臂乱摆。
            if (index == 6 || index == 7) && env > 0.0 {
                let delta = Quat::from_rotation_x(env * 1.35);
                rotate_part_about(offset, rot, Vec3::new(0.30, 0.72, 0.05), delta);
            }
        }
        UnitKind::Spearman => {
            // 竖持长矛（4/5）快速前倒至接近水平并向前戳刺，末段收回竖持；
            // 双臂（7/8）以肩为支点随握点前伸，保持双手贴矛且不穿入躯干。
            let level = {
                let lower = smooth01((p / 0.22).min(1.0));
                let recover = if p > 0.72 {
                    1.0 - smooth01((p - 0.72) / 0.28)
                } else {
                    1.0
                };
                lower * recover
            };
            let rot_delta = Quat::from_rotation_x(SPEAR_THRUST_TILT * level);
            let thrust = Vec3::new(0.0, 0.02, 0.52) * env;
            let point = |pt: Vec3| SPEAR_REST_PIVOT + thrust + rot_delta * (pt - SPEAR_REST_PIVOT);
            match index {
                4 | 5 => {
                    *offset = point(*offset);
                    *rot = rot_delta * *rot;
                }
                7 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_LEFT,
                    point(spear_grip_point(SPEAR_GRIP_FRONT_Y)),
                ),
                8 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_RIGHT,
                    point(spear_grip_point(SPEAR_GRIP_REAR_Y)),
                ),
                _ => {}
            }
        }
        UnitKind::Archer => {
            // 握把 4、上/下弓弦 5/6、弓臂 7..=10、搭箭 11/12；手臂 16/17。
            let (aim, draw, recoil) = archer_pose(p);
            if (4..=12).contains(&index) {
                let nock = Vec3::new(0.30, 0.84, 0.12 - 0.15 * draw);
                match index {
                    5 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 1.33, 0.12),
                        nock,
                    ),
                    6 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 0.35, 0.12),
                        nock,
                    ),
                    11 | 12 => {
                        if p < 0.10 {
                            // 放箭瞬间搭箭已离弦（实际飞行由弹丸渲染表现）。
                            *size = Vec3::splat(0.001);
                        } else {
                            offset.z -= 0.15 * draw;
                        }
                    }
                    _ => {}
                }
                // 弓移到身前略偏右（左手持弓），并前伸瞄准 + 放箭后坐回弹。
                offset.x -= 0.16 * aim;
                offset.y += 0.09 * aim;
                offset.z += 0.20 * aim - 0.035 * recoil;
            }
            // 按实际发射俯仰角（高抛大仰角 / 低伸小仰角/俯射）旋转弓与搭箭。
            let bow_offset = Vec3::new(-0.16 * aim, 0.09 * aim, 0.20 * aim - 0.035 * recoil);
            let pitch_delta = Quat::from_rotation_x(-pitch * aim);
            let bow_point = |point: Vec3| {
                ARCHER_AIM_PIVOT + pitch_delta * (point + bow_offset - ARCHER_AIM_PIVOT)
            };
            if (4..=12).contains(&index) {
                rotate_part_about(offset, rot, ARCHER_AIM_PIVOT, pitch_delta);
            }
            // 左臂（16）持弓：左肩向前略偏右连到握把；右臂（17）拉弦：右肩连到搭箭点（随 draw 后拉）。
            match index {
                16 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(-0.25, 0.93, 0.0),
                    bow_point(Vec3::new(0.30, 0.84, 0.26)),
                ),
                17 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(0.24, 0.93, -0.10),
                    bow_point(Vec3::new(0.30, 0.84, 0.12 - 0.15 * draw)),
                ),
                _ => {}
            }
        }
        UnitKind::HighArcArcher => {
            // 握把 5、上/下弓弦 6/7、弓臂 8..=11、搭箭 12/13；手臂 17/18。
            let (aim, draw, recoil) = archer_pose(p);
            if (5..=13).contains(&index) {
                let nock = Vec3::new(0.30, 0.84, 0.10 - 0.14 * draw);
                match index {
                    6 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 1.48, 0.10),
                        nock,
                    ),
                    7 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 0.20, 0.10),
                        nock,
                    ),
                    12 | 13 => {
                        if p < 0.10 {
                            *size = Vec3::splat(0.001);
                        } else {
                            offset.z -= 0.14 * draw;
                        }
                    }
                    _ => {}
                }
                // 长弓同样移到身前略偏右（左手持弓），并前伸瞄准 + 放箭后坐回弹。
                offset.x -= 0.16 * aim;
                offset.y += 0.09 * aim;
                offset.z += 0.20 * aim - 0.035 * recoil;
            }
            // 高抛弓手按表现层仰角抬弓搭箭（角度已由 AIM_PITCH_MAX 限制）。
            let bow_offset = Vec3::new(-0.16 * aim, 0.09 * aim, 0.20 * aim - 0.035 * recoil);
            let pitch_delta = Quat::from_rotation_x(-pitch * aim);
            let bow_point = |point: Vec3| {
                ARCHER_AIM_PIVOT + pitch_delta * (point + bow_offset - ARCHER_AIM_PIVOT)
            };
            if (5..=13).contains(&index) {
                rotate_part_about(offset, rot, ARCHER_AIM_PIVOT, pitch_delta);
            }
            // 左臂（17）持长弓：左肩向前略偏右连到握把；右臂（18）拉弦：右肩连到搭箭点。
            match index {
                17 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(-0.25, 0.93, 0.0),
                    bow_point(Vec3::new(0.30, 0.84, 0.28)),
                ),
                18 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(0.24, 0.93, -0.10),
                    bow_point(Vec3::new(0.30, 0.84, 0.10 - 0.14 * draw)),
                ),
                _ => {}
            }
        }
        UnitKind::Cavalry => {
            // 骑枪与枪尖：先由竖直持枪转为接近水平前指，再向前突刺。
            if (index == 12 || index == 13) && env > 0.0 {
                let c0 = Vec3::new(0.30, 1.20, 0.06);
                let c1 = Vec3::new(0.30, 1.22, 0.26);
                let delta = Quat::from_rotation_x(1.15 * env);
                *offset = c0
                    + (c1 - c0) * env
                    + Vec3::new(0.0, -0.04 * env, 0.34 * env)
                    + delta * (*offset - c0);
                *rot = delta * *rot;
            }
        }
        UnitKind::Cannon => {
            // 炮管、炮口与炮尾整体后坐并轻微上抬。
            if (3..=5).contains(&index) && env > 0.0 {
                offset.z -= 0.24 * env;
                offset.y += 0.015 * env;
                *rot = Quat::from_rotation_x(-0.06 * env) * *rot;
            }
        }
    }
}

/// 冲锋姿态：随冲锋值增加，骑兵把骑枪/枪尖从竖直持握转到水平前指；
/// 长矛兵把前置长矛进一步压低至接近水平，双臂随握点前移，形成平端长矛冲锋姿态。
fn apply_charge_pose(
    kind: UnitKind,
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    charge: f32,
) {
    if charge <= 0.0 {
        return;
    }
    let c = charge.clamp(0.0, 1.0);
    match kind {
        UnitKind::Cavalry => {
            if index == 12 || index == 13 {
                let c0 = Vec3::new(0.30, 1.20, 0.06);
                // 冲锋时压低并前移枪身，长枪几乎水平略向下压，形成平端冲锋姿态。
                let c1 = Vec3::new(0.30, 1.16, 0.34);
                let delta = Quat::from_rotation_x(1.30 * c);
                *offset = c0 + (c1 - c0) * c + delta * (*offset - c0);
                *rot = delta * *rot;
            }
        }
        UnitKind::Spearman => {
            // 冲锋时把竖持长矛前倒至高于戳刺角度的前指姿态（叠加身体前倾后仍高于水平），
            // 同时略向前送矛；双臂随握点前伸贴矛。
            let delta = Quat::from_rotation_x(SPEAR_CHARGE_TILT * c);
            let shift = Vec3::new(0.0, 0.0, 0.15) * c;
            let point = |pt: Vec3| SPEAR_REST_PIVOT + shift + delta * (pt - SPEAR_REST_PIVOT);
            match index {
                4 | 5 => {
                    *offset = point(*offset);
                    *rot = delta * *rot;
                }
                7 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_LEFT,
                    point(spear_grip_point(SPEAR_GRIP_FRONT_Y)),
                ),
                8 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_RIGHT,
                    point(spear_grip_point(SPEAR_GRIP_REAR_Y)),
                ),
                _ => {}
            }
        }
        _ => {}
    }
}

/// 移动时的四肢摆动：双腿交替迈步、双臂反向摆动；盾牌/武器随持握手臂联动，
/// 骑兵同时摆动马腿与骑手四肢（冲锋时马腿摆幅更大、骑手压稳双臂）。
fn apply_walk_limbs(
    kind: UnitKind,
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    swing: f32,
    charge: f32,
    attacking: bool,
) {
    if swing.abs() < 1e-5 {
        return;
    }
    match kind {
        UnitKind::Swordsman => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.09, 0.46, 0.0),
                Quat::from_rotation_x(swing * 0.55),
            ),
            8 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.09, 0.46, 0.0),
                Quat::from_rotation_x(-swing * 0.55),
            ),
            9 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.27, 0.94, 0.0),
                Quat::from_rotation_x(-swing * 0.42),
            ),
            10 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.27, 0.94, 0.0),
                Quat::from_rotation_x(swing * 0.42),
            ),
            4 | 5 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.27, 0.94, 0.0),
                Quat::from_rotation_x(-swing * 0.42),
            ),
            6 | 7 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.27, 0.94, 0.0),
                Quat::from_rotation_x(swing * 0.42),
            ),
            _ => {}
        },
        UnitKind::Spearman => match index {
            // 仅双腿交替迈步；长矛与双臂保持前置持握，不随步态摆动。
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.09, 0.46, 0.0),
                Quat::from_rotation_x(swing * 0.52),
            ),
            6 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.09, 0.46, 0.0),
                Quat::from_rotation_x(-swing * 0.52),
            ),
            _ => {}
        },
        UnitKind::Archer => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.08, 0.44, 0.0),
                Quat::from_rotation_x(swing * 0.52),
            ),
            15 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.08, 0.44, 0.0),
                Quat::from_rotation_x(-swing * 0.52),
            ),
            16 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.25, 0.93, 0.0),
                Quat::from_rotation_x(-swing * 0.40),
            ),
            17 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.40),
            ),
            4..=12 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.32),
            ),
            _ => {}
        },
        UnitKind::HighArcArcher => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.08, 0.44, 0.0),
                Quat::from_rotation_x(swing * 0.52),
            ),
            16 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.08, 0.44, 0.0),
                Quat::from_rotation_x(-swing * 0.52),
            ),
            17 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.25, 0.93, 0.0),
                Quat::from_rotation_x(-swing * 0.40),
            ),
            18 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.40),
            ),
            5..=13 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.32),
            ),
            _ => {}
        },
        UnitKind::Cavalry => {
            let horse_amp = 0.72 * (1.0 + 0.35 * charge);
            let steady = (1.0 - 0.7 * charge).max(0.15);
            match index {
                // 马腿对角步态：左前+右后 与 右前+左后 反相摆动。
                4 | 7 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(offset.x, 0.60, offset.z),
                    Quat::from_rotation_x(swing * horse_amp),
                ),
                5 | 6 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(offset.x, 0.60, offset.z),
                    Quat::from_rotation_x(-swing * horse_amp),
                ),
                // 骑手双腿夹紧微动、双臂小幅摆动。
                14 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(-0.28, 1.25, 0.04),
                    Quat::from_rotation_x(swing * 0.10),
                ),
                15 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(0.28, 1.25, 0.04),
                    Quat::from_rotation_x(-swing * 0.10),
                ),
                16 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(-0.24, 1.46, 0.0),
                    Quat::from_rotation_x(-swing * 0.18 * steady),
                ),
                17 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(0.24, 1.46, 0.0),
                    Quat::from_rotation_x(swing * 0.18 * steady),
                ),
                _ => {}
            }
        }
        UnitKind::Cannon => {}
    }
}

/// 渲染 LOD 的投影像素目标：单位屏幕高度与 `视口高度 / 前向深度` 成正比。
/// 以约 1.4m 参考模型高度换算：完整模型目标 ≥9px，2 盒简化模型目标 ≥5px，更远为单盒代理。
/// 在 1440×900 窗口下约对应 169m / 304m，与原固定阈值基本一致；窗口分辨率变化时自动伸缩。
const RENDER_LOD0_TARGET_PX: f32 = 9.0;
const RENDER_LOD1_TARGET_PX: f32 = 5.0;
const RENDER_MODEL_REF_HEIGHT: f32 = 1.4;
/// 渲染 LOD 安全上限（与模拟 LOD 配额无关）：仅在极端密集时按前向深度截断，
/// 防止完整模型实例数失控；默认值远高于近景一屏可见单位数，不会切出可见接缝。
const RENDER_L0_MAX_UNITS: usize = 20_000;
const RENDER_L1_MAX_UNITS: usize = 60_000;
/// 屏幕边缘剔除余量（米）：避免单位中心刚出视锥但模型仍在画面内时突然消失。
const FRUSTUM_MARGIN: f32 = 3.5;
const NEAR_DEPTH: f32 = 0.15;

/// 渲染相机视图参数：用透视视锥剔除屏幕外单位，并按前向深度做屏幕空间 LOD。
///
/// 相比此前按“到焦点的水平距离排名”或“到高空眼睛的 3D 距离”：
/// - 等深度平面在屏幕上投影为水平线，不会出现围绕焦点的同心圆环穿帮；
/// - 视锥外/相机后方的单位不会白白占用实例与 LOD 配额。
#[derive(Clone, Copy)]
pub struct RenderCamera {
    pub eye: Vec3,
    pub forward: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub tan_half_v: f32,
    pub tan_half_h: f32,
    /// 完整模型 / 简化模型的前向深度阈值（由视口高度与目标投影像素动态求得）。
    pub lod0_depth: f32,
    pub lod1_depth: f32,
}

impl RenderCamera {
    /// 由相机变换、视口宽高比与视口像素高度构造视图参数（默认垂直 FOV 45°）。
    pub fn from_transform(transform: &Transform, aspect: f32, viewport_height: f32) -> Self {
        let rot = transform.rotation;
        let aspect = if aspect.is_finite() && aspect > 0.1 {
            aspect
        } else {
            1.6
        };
        let viewport_height = if viewport_height.is_finite() && viewport_height > 0.0 {
            viewport_height
        } else {
            900.0
        };
        let tan_half_v = (std::f32::consts::FRAC_PI_4 * 0.5).tan();
        // 投影像素高度 = 模型高度 * 视口高度 / (2 * 深度 * tan_half_v)。
        let lod0_depth = (RENDER_MODEL_REF_HEIGHT * viewport_height
            / (2.0 * RENDER_LOD0_TARGET_PX * tan_half_v))
            .clamp(60.0, 600.0);
        let lod1_depth = (RENDER_MODEL_REF_HEIGHT * viewport_height
            / (2.0 * RENDER_LOD1_TARGET_PX * tan_half_v))
            .clamp(lod0_depth, 1000.0);
        Self {
            eye: transform.translation,
            forward: rot * Vec3::NEG_Z,
            right: rot * Vec3::X,
            up: rot * Vec3::Y,
            tan_half_v,
            tan_half_h: tan_half_v * aspect,
            lod0_depth,
            lod1_depth,
        }
    }

    /// 返回单位在视锥内的相机空间前向深度；位于屏幕外或相机后方时返回 `None`。
    fn visible_depth(&self, pos: Vec3) -> Option<f32> {
        let rel = pos - self.eye;
        let depth = rel.dot(self.forward);
        if depth <= NEAR_DEPTH {
            return None;
        }
        let x = rel.dot(self.right).abs();
        let y = rel.dot(self.up).abs();
        if x > depth * self.tan_half_h + FRUSTUM_MARGIN
            || y > depth * self.tan_half_v + FRUSTUM_MARGIN
        {
            return None;
        }
        Some(depth)
    }
}

/// 渲染 LOD 排名键：相机空间前向深度 + 单位 id（并列时保持确定性）。
#[derive(Clone, Copy)]
struct LodKey {
    depth: f32,
    id: u32,
}

impl LodKey {
    fn cmp(self, other: Self) -> std::cmp::Ordering {
        self.depth
            .total_cmp(&other.depth)
            .then_with(|| self.id.cmp(&other.id))
    }

    fn le(self, other: Self) -> bool {
        self.cmp(other) != std::cmp::Ordering::Greater
    }
}

/// 按深度排名切出的 LOD 入选阈值。
#[derive(Clone, Copy)]
enum LodCut {
    /// 没有单位进入该等级（配额为 0）。
    None,
    /// 全部可见单位都进入该等级。
    All,
    /// 排名键不大于阈值（含 id 并列裁决）的单位进入该等级。
    Key(LodKey),
}

impl LodCut {
    fn allows(self, key: LodKey) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Key(cut) => key.le(cut),
        }
    }
}

/// 取两个入选阈值的交集（同时满足距离阈值与数量配额）。
fn min_cut(a: LodCut, b: LodCut) -> LodCut {
    match (a, b) {
        (LodCut::None, _) | (_, LodCut::None) => LodCut::None,
        (LodCut::All, x) | (x, LodCut::All) => x,
        (LodCut::Key(x), LodCut::Key(y)) => {
            if x.cmp(y) != std::cmp::Ordering::Greater {
                LodCut::Key(x)
            } else {
                LodCut::Key(y)
            }
        }
    }
}

/// 可见单位条目：保留原始单位下标以维持确定性输出顺序。
#[derive(Clone, Copy)]
struct VisibleUnit {
    depth: f32,
    id: u32,
    idx: u32,
    lod: u8,
}

impl VisibleUnit {
    #[inline]
    fn key(self) -> LodKey {
        LodKey {
            depth: self.depth,
            id: self.id,
        }
    }

    #[inline]
    fn cmp_key(self, other: Self) -> std::cmp::Ordering {
        self.depth
            .total_cmp(&other.depth)
            .then_with(|| self.id.cmp(&other.id))
    }
}

/// 用快速选择求出前 `k` 个最近（深度最小）单位对应的阈值，避免每帧完整排序。
/// `order` 是可见单位下标的临时排列，不改变 `visible` 的原始顺序。
fn lod_cut_for_rank_indices(order: &mut [u32], k: usize, visible: &[VisibleUnit]) -> LodCut {
    let n = order.len();
    if k == 0 {
        return LodCut::None;
    }
    if k >= n {
        return LodCut::All;
    }
    let idx = k - 1;
    order.select_nth_unstable_by(idx, |a, b| {
        visible[*a as usize].cmp_key(visible[*b as usize])
    });
    LodCut::Key(visible[order[idx] as usize].key())
}

/// 打包上下文：各分块共享的只读数据。
struct UnitPackContext<'a> {
    units: &'a [UnitSnapshot],
    prev_units: &'a [UnitSnapshot],
    alpha: f32,
    elapsed: f32,
    palette: &'a [[[f32; 3]; 10]; 2],
}

/// 渲染线程/主线程共享的并行打包线程数（上限 8，避免过多线程在 10 万单位下反而增加调度开销）。
fn pack_thread_count() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8)
    })
}

/// 仅当单位实例总数达到该阈值才启用并行分块打包：
/// 远景 10 万实例左右时线程创建/零初始化/锁开销会抵消并行收益，保持串行更快；
/// 近景 20 万+ 实例时并行收益显著。
const PARALLEL_PACK_MIN_INSTANCES: usize = 120_000;

/// 打包 `visible[start..end]` 区间的单位实例，通过 `writer` 输出。
/// 与单线程版本使用同一套姿态/部件逻辑，仅输出目标不同，保证并行与串行字节完全一致。
fn pack_visible_range<W: InstanceWriter>(
    ctx: &UnitPackContext<'_>,
    visible: &[VisibleUnit],
    start: usize,
    end: usize,
    writer: &mut W,
) -> u32 {
    if start >= end {
        return 0;
    }
    let mut written = 0u32;
    let first_id = ctx.units[visible[start].idx as usize].id.0;
    let mut prev_ptr = ctx.prev_units.partition_point(|p| p.id.0 < first_id);
    for v in &visible[start..end] {
        let s = &ctx.units[v.idx as usize];
        // 快照按 id 升序，双指针匹配上一 tick 的同一单位；分块起点用二分定位。
        while prev_ptr < ctx.prev_units.len() && ctx.prev_units[prev_ptr].id.0 < s.id.0 {
            prev_ptr += 1;
        }
        let prev = ctx
            .prev_units
            .get(prev_ptr)
            .filter(|p| p.id == s.id && p.state != UnitState::Dead);
        let (pos, yaw) = match prev {
            Some(p) => (
                p.pos.lerp(s.pos, ctx.alpha),
                lerp_yaw(p.yaw, s.yaw, ctx.alpha),
            ),
            None => (s.pos, s.yaw),
        };
        // 溃逃单位同样在持续移动，应继续播放行走/奔跑摆动动画。
        let moving = matches!(s.state, UnitState::Moving | UnitState::Routing);
        // 骑兵/长矛兵移动时按冲锋值额外前倾/前冲，形成“提速冲锋”的视觉姿态。
        let charge = if matches!(s.kind, UnitKind::Cavalry | UnitKind::Spearman) && moving {
            s.charge.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // 冲锋时步频加快、起伏加大，表现战马加速奔跑；静止单位无需计算三角摆动。
        let (walk_sin, walk_swing, bob) = if moving {
            let phase = ctx.elapsed * (9.0 + 2.5 * charge) + s.id.0 as f32 * 0.37;
            let sin = phase.sin();
            (sin, sin, sin * (0.06 + 0.05 * charge))
        } else {
            (0.0, 0.0, 0.0)
        };
        let attack_env = attack_anim(s.kind, s.attack_elapsed);
        let (mut lunge, mut lean) = attack_body_pose_from_anim(s.kind, attack_env);
        if charge > 0.0 {
            lunge += 0.14 * charge;
            lean += 0.18 * charge + walk_sin * 0.035 * charge;
        }
        let yaw_q = Quat::from_rotation_y(yaw);
        let base = pos + Vec3::new(0.0, bob, 0.0) + yaw_q * Vec3::new(0.0, 0.0, lunge);
        let body_q = if lean == 0.0 {
            yaw_q
        } else {
            yaw_q * Quat::from_rotation_x(lean)
        };
        let team = s.team.0.min(1) as usize;
        let palette = &ctx.palette[team];
        match v.lod {
            0 => {
                for (index, part) in unit_part_templates(s.kind).iter().enumerate() {
                    let mut local_offset = part.offset;
                    let mut local_rot = part.rot;
                    let mut local_size = part.size;
                    if let Some(anim) = attack_env {
                        apply_part_attack(
                            s.kind,
                            index,
                            &mut local_offset,
                            &mut local_rot,
                            &mut local_size,
                            anim,
                            s.aim_pitch,
                        );
                    } else {
                        apply_charge_pose(
                            s.kind,
                            index,
                            &mut local_offset,
                            &mut local_rot,
                            &mut local_size,
                            charge,
                        );
                    }
                    apply_walk_limbs(
                        s.kind,
                        index,
                        &mut local_offset,
                        &mut local_rot,
                        walk_swing,
                        charge,
                        attack_env.is_some(),
                    );
                    let p = base + body_q * local_offset;
                    let rot = body_q * local_rot;
                    let c = palette[part.color];
                    writer.write_instance(p, rot, [c[0], c[1], c[2], 0.0], local_size);
                    written += 1;
                }
            }
            1 => {
                for part in unit_lod1_templates(s.kind) {
                    let p = base + body_q * part.offset;
                    let rot = body_q * part.rot;
                    let c = palette[part.color];
                    writer.write_instance(p, rot, [c[0], c[1], c[2], 0.0], part.size);
                    written += 1;
                }
            }
            _ => {
                let (shape, offset) = unit_lod2_shape(s.kind);
                let c = palette[0];
                let p = base + yaw_q * offset;
                writer.write_instance(p, yaw_q, [c[0], c[1], c[2], 0.0], shape);
                written += 1;
            }
        }
    }
    written
}

/// 分块并行打包单位实例：固定块顺序写入同一输出切片，结果顺序与串行完全一致。
fn pack_visible_parallel(
    ctx: &UnitPackContext<'_>,
    visible: &[VisibleUnit],
    out: &mut [u8],
    threads: usize,
) -> u32 {
    let target_chunks = (threads * 4).max(1);
    // 块过小会增加调度与锁开销；512 单位/块可让 10 万场景获得足够负载均衡。
    let chunk_size = visible.len().div_ceil(target_chunks).max(512);
    let chunk_count = visible.len().div_ceil(chunk_size);
    let mut metas: Vec<(usize, usize, usize)> = Vec::with_capacity(chunk_count);
    let mut byte_cursor = 0usize;
    for ci in 0..chunk_count {
        let start = ci * chunk_size;
        let end = ((ci + 1) * chunk_size).min(visible.len());
        let mut instances = 0usize;
        for v in &visible[start..end] {
            instances += unit_instance_count(&ctx.units[v.idx as usize], v.lod as usize);
        }
        let len = instances * INSTANCE_STRIDE;
        metas.push((start, end, len));
        byte_cursor += len;
    }
    debug_assert_eq!(byte_cursor, out.len(), "并行分块字节总数与预估不一致");
    let mut slices: Vec<std::sync::Mutex<&mut [u8]>> = Vec::with_capacity(chunk_count);
    let mut rest = out;
    for &(_, _, len) in &metas {
        let (head, tail) = rest.split_at_mut(len);
        slices.push(std::sync::Mutex::new(head));
        rest = tail;
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::atomic::AtomicU32> = (0..chunk_count)
        .map(|_| std::sync::atomic::AtomicU32::new(0))
        .collect();
    std::thread::scope(|scope| {
        for _ in 0..threads.min(chunk_count) {
            let next = &next;
            let metas = &metas;
            let slices = &slices;
            let results = &results;
            scope.spawn(move || {
                loop {
                    let ci = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if ci >= chunk_count {
                        break;
                    }
                    let (start, end, expected_len) = metas[ci];
                    let mut guard = slices[ci].lock().unwrap_or_else(|p| p.into_inner());
                    let mut writer = SliceWriter {
                        buf: &mut **guard,
                        offset: 0,
                    };
                    let instances = pack_visible_range(ctx, visible, start, end, &mut writer);
                    debug_assert_eq!(
                        writer.offset, expected_len,
                        "实例分块写入字节数与预估不一致"
                    );
                    results[ci].store(instances, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });
    results
        .iter()
        .map(|r| r.load(std::sync::atomic::Ordering::Relaxed))
        .sum()
}

/// 渲染插值打包核心：
/// - 单位：在上一 tick 与当前 tick 快照间按 `alpha` 线性插值位置/朝向（固定步长到渲染帧平滑）；
/// - 投射物：按当前速度向 `proj_advance` 秒外推，消除高速弹道固定步进阶跃；
/// - 爆炸特效：沿用真实时间年龄动画。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn pack_scene_into(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    alpha: f32,
    projectiles: &[ProjectileSnapshot],
    proj_advance: f32,
    explosions: &[ExplosionFx],
    elapsed: f32,
    bytes: &mut Vec<u8>,
) -> u32 {
    let mut counts = [0usize; 3];
    pack_scene_into_lod(
        units,
        prev_units,
        alpha,
        projectiles,
        proj_advance,
        explosions,
        elapsed,
        None,
        &mut counts,
        bytes,
    )
}

/// 带视锥剔除与动态投影像素 LOD 的实例打包：
/// - 视锥外单位直接剔除，不生成实例、不占配额；
/// - 可见单位按视口高度换算的像素目标深度：`≤lod0_depth` 完整模型，`≤lod1_depth` 2 盒简化模型，其余单盒代理；
/// - 极端密集时再按 `RENDER_L0_MAX_UNITS` / `RENDER_L1_MAX_UNITS` 从远到近截断，
///   截断边界是等深度平面而非圆形，且默认上限高于近景一屏单位数，避免可见接缝；
/// - 单位实例按固定块顺序并行打包到同一字节缓冲，结果与串行逐字节一致。
#[allow(clippy::too_many_arguments)]
pub fn pack_scene_into_lod(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    alpha: f32,
    projectiles: &[ProjectileSnapshot],
    proj_advance: f32,
    explosions: &[ExplosionFx],
    elapsed: f32,
    camera: Option<RenderCamera>,
    lod_counts: &mut [usize; 3],
    bytes: &mut Vec<u8>,
) -> u32 {
    pack_scene_into_lod_inner(
        units,
        prev_units,
        alpha,
        projectiles,
        proj_advance,
        explosions,
        elapsed,
        camera,
        lod_counts,
        bytes,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn pack_scene_into_lod_inner(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    alpha: f32,
    projectiles: &[ProjectileSnapshot],
    proj_advance: f32,
    explosions: &[ExplosionFx],
    elapsed: f32,
    camera: Option<RenderCamera>,
    lod_counts: &mut [usize; 3],
    bytes: &mut Vec<u8>,
    threads_override: Option<usize>,
) -> u32 {
    let alpha = alpha.clamp(0.0, 1.0);
    lod_counts[0] = 0;
    lod_counts[1] = 0;
    lod_counts[2] = 0;
    bytes.clear();
    let alive_units = units
        .iter()
        .filter(|s| s.state != UnitState::Dead)
        .count();
    let mut visible: Vec<VisibleUnit> = Vec::with_capacity(alive_units);
    for (idx, s) in units.iter().enumerate() {
        if s.state == UnitState::Dead {
            continue;
        }
        let depth = match camera {
            None => 0.0,
            Some(cam) => match cam.visible_depth(s.pos) {
                Some(depth) => depth,
                None => continue,
            },
        };
        visible.push(VisibleUnit {
            depth,
            id: s.id.0,
            idx: idx as u32,
            lod: 0,
        });
    }
    let (full_cut, mid_cut) = match camera {
        None => (LodCut::All, LodCut::All),
        Some(cam) => {
            let visible_count = visible.len();
            let l0 = RENDER_L0_MAX_UNITS.min(visible_count);
            let l1 = RENDER_L1_MAX_UNITS.min(visible_count - l0);
            let mut order: Vec<u32> = (0..visible_count as u32).collect();
            let full_depth_cut = LodCut::Key(LodKey {
                depth: cam.lod0_depth,
                id: u32::MAX,
            });
            let mid_depth_cut = LodCut::Key(LodKey {
                depth: cam.lod1_depth,
                id: u32::MAX,
            });
            let full_quota_cut = lod_cut_for_rank_indices(&mut order, l0, &visible);
            let mid_quota_cut = lod_cut_for_rank_indices(&mut order, l0 + l1, &visible);
            (
                min_cut(full_depth_cut, full_quota_cut),
                min_cut(mid_depth_cut, mid_quota_cut),
            )
        }
    };
    let mut total_unit_instances = 0usize;
    for v in &mut visible {
        let key = v.key();
        v.lod = if full_cut.allows(key) {
            0
        } else if mid_cut.allows(key) {
            1
        } else {
            2
        };
        lod_counts[v.lod as usize] += 1;
        total_unit_instances += unit_instance_count(&units[v.idx as usize], v.lod as usize);
    }
    let unit_bytes = total_unit_instances * INSTANCE_STRIDE;
    let projectile_instances = projectiles
        .iter()
        .map(|p| match p.kind {
            ProjectileKind::Arrow | ProjectileKind::LongArrow => ARROW_MODEL_PARTS,
            _ => 1,
        })
        .sum::<usize>();
    let reserve_instances = total_unit_instances
        + projectile_instances
        + explosions.len() * MAX_FX_INSTANCES_PER_EXPLOSION;
    bytes.reserve(reserve_instances * INSTANCE_STRIDE);
    let ctx = UnitPackContext {
        units,
        prev_units,
        alpha,
        elapsed,
        palette: color_palette(),
    };
    let threads = if visible.len() >= 4096 && total_unit_instances >= PARALLEL_PACK_MIN_INSTANCES {
        threads_override.unwrap_or_else(pack_thread_count)
    } else {
        1
    };
    let mut count = if threads <= 1 {
        // 串行路径直接追加实例，避免对整块缓冲执行一次无意义的零初始化。
        let mut writer = VecWriter { bytes: &mut *bytes };
        pack_visible_range(&ctx, &visible, 0, visible.len(), &mut writer)
    } else {
        bytes.resize(unit_bytes, 0);
        pack_visible_parallel(&ctx, &visible, &mut bytes[..unit_bytes], threads)
    };
    debug_assert_eq!(bytes.len(), unit_bytes, "单位实例写入字节数与预估不一致");
    for p in projectiles {
        let dir = p.velocity.normalize_or_zero();
        let rot = if dir.length_squared() > 0.0 {
            Quat::from_rotation_arc(Vec3::Z, dir)
        } else {
            Quat::IDENTITY
        };
        let pos = p.pos + p.velocity * proj_advance.max(0.0);
        match p.kind {
            ProjectileKind::Arrow | ProjectileKind::LongArrow => {
                count += pack_arrow_instances(bytes, pos, rot, p.kind);
            }
            _ => {
                let shape = projectile_shape(projectile_index(p.kind));
                push_instance(bytes, pos, rot, projectile_color(p.kind), shape);
                count += 1;
            }
        }
    }
    for fx in explosions {
        count += pack_explosion_instances(fx, bytes);
    }
    count
}

/// 纯函数实例打包（无插值版本，保留给单元测试与静态快照工具）。
#[cfg(test)]
pub fn pack_instances_into(
    units: &[UnitSnapshot],
    projectiles: &[ProjectileSnapshot],
    explosions: &[ExplosionFx],
    elapsed: f32,
    bytes: &mut Vec<u8>,
) -> u32 {
    pack_scene_into(
        units,
        &[],
        0.0,
        projectiles,
        0.0,
        explosions,
        elapsed,
        bytes,
    )
}

fn projectile_shape(idx: usize) -> Vec3 {
    match idx {
        0 => Vec3::new(0.08, 0.08, 0.9),
        1 => Vec3::new(0.05, 0.05, 0.55),
        2 => Vec3::new(0.30, 0.30, 0.30),
        3 => Vec3::new(0.42, 0.42, 0.42),
        _ => Vec3::new(0.07, 0.07, 1.05),
    }
}

/// 主世界系统：按当前模拟快照、透视视锥与屏幕空间深度 LOD 打包实例（默认每帧执行）。
pub fn pack_instances(
    backend: Res<RenderBackend>,
    game: Res<GameState>,
    camera: Res<crate::camera::RtsCamera>,
    windows: Query<&Window, With<PrimaryWindow>>,
    time: Res<Time>,
    mut data: ResMut<InstancedRenderData>,
) {
    if *backend != RenderBackend::GpuInstanced {
        data.count = 0;
        return;
    }
    let start = std::time::Instant::now();
    let elapsed = time.elapsed_secs();
    let tick_dt = 1.0 / game.tick_hz().max(1) as f32;
    // 使用快照到达后独立推进的插值时钟，并按实际单步耗时自适应插值时长。
    let alpha = game.interp_alpha();
    // 投射物用当前速度外推到下一个模拟 tick，避免高速弹道在固定步长下跳动。
    let proj_advance = game.interp_time.clamp(0.0, tick_dt);
    let transform = camera.transform();
    let (aspect, viewport_height) = windows
        .iter()
        .next()
        .map(|w| {
            let h = w.height();
            if h > 0.0 {
                (w.width() / h, h)
            } else {
                (1.6, 900.0)
            }
        })
        .filter(|(a, _)| a.is_finite() && *a > 0.1)
        .unwrap_or((1.6, 900.0));
    let render_camera = RenderCamera::from_transform(&transform, aspect, viewport_height);
    let mut counts = [0usize; 3];
    let count = {
        let target = data.writable_spare();
        pack_scene_into_lod(
            &game.units,
            &game.prev_units,
            alpha,
            &game.projectiles,
            proj_advance,
            &game.explosion_fx,
            elapsed,
            Some(render_camera),
            &mut counts,
            target,
        )
    };
    data.swap_buffers();
    data.count = count;
    data.lod_counts = counts;
    data.pack_ms = start.elapsed().as_secs_f32() * 1000.0;
}

// ---------------------------------------------------------------------------
// 渲染世界
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
struct RenderInstances {
    bytes: Arc<Vec<u8>>,
    count: u32,
}

#[derive(Resource, Default)]
struct ExtractedInstancedShader {
    shader: Option<Handle<Shader>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    format: TextureFormat,
    samples: u32,
}

#[derive(Resource, Default)]
struct InstancedPipelines {
    cache: HashMap<PipelineKey, CachedRenderPipelineId>,
}

struct PreparedView {
    uniform_buffer: Buffer,
    bind_group: BindGroup,
    pipeline: CachedRenderPipelineId,
    count: u32,
    buffer_generation: u64,
}

#[derive(Resource, Default)]
struct InstancedGpu {
    buffer: Option<Buffer>,
    capacity: u32,
    buffer_generation: u64,
    layout: Option<BindGroupLayout>,
    views: HashMap<Entity, PreparedView>,
}

fn layout_descriptor() -> BindGroupLayoutDescriptor {
    let entries = BindGroupLayoutEntries::<2>::sequential(
        ShaderStages::VERTEX_FRAGMENT,
        (
            uniform_buffer_sized(false, NonZeroU64::new(VIEW_UNIFORM_SIZE)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(INSTANCE_STRIDE as u64)),
        ),
    );
    BindGroupLayoutDescriptor::new("instanced_units_layout", &entries)
}

fn pipeline_descriptor(
    shader: Handle<Shader>,
    key: PipelineKey,
) -> RenderPipelineDescriptor {
    let layout = layout_descriptor();
    RenderPipelineDescriptor {
        label: Some("instanced_units_pipeline".into()),
        layout: vec![layout],
        immediate_size: 0,
        vertex: VertexState {
            shader: shader.clone(),
            shader_defs: Vec::new(),
            entry_point: Some("vs_main".into()),
            buffers: Vec::new(),
            constants: Vec::new(),
        },
        primitive: PrimitiveState {
            topology: PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: bevy::render::render_resource::FrontFace::Ccw,
            cull_mode: Some(Face::Back),
            unclipped_depth: false,
            polygon_mode: bevy::render::render_resource::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(DepthStencilState {
            format: CORE_3D_DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(CompareFunction::GreaterEqual),
            stencil: StencilState {
                front: StencilFaceState::IGNORE,
                back: StencilFaceState::IGNORE,
                read_mask: 0,
                write_mask: 0,
            },
            bias: DepthBiasState {
                constant: 0,
                slope_scale: 0.0,
                clamp: 0.0,
            },
        }),
        multisample: MultisampleState {
            count: key.samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        fragment: Some(FragmentState {
            shader,
            shader_defs: Vec::new(),
            entry_point: Some("fs_main".into()),
            targets: vec![Some(ColorTargetState {
                format: key.format,
                blend: None,
                write_mask: ColorWrites::ALL,
            })],
            constants: Vec::new(),
        }),
        zero_initialize_workgroup_memory: false,
    }
}

fn extract_instanced(
    mut render_data: ResMut<RenderInstances>,
    mut shader_res: ResMut<ExtractedInstancedShader>,
    data: Extract<Res<InstancedRenderData>>,
    assets: Extract<Option<Res<InstancedAssets>>>,
) {
    // 主世界使用双缓冲 Arc：这里只克隆引用，避免每帧复制十几 MB 实例字节。
    render_data.bytes = data.bytes.clone();
    render_data.count = data.count;
    shader_res.shader = assets.as_ref().map(|a| a.shader.clone());
}

fn view_uniform_bytes(clip_from_world: &Mat4) -> [u8; VIEW_UNIFORM_SIZE as usize] {
    // 与主场景 DirectionalLight 方向一致（指向太阳）+ 近似环境/太阳光强度。
    let sun_dir = Vec3::new(-56.0, 90.0, -76.0).normalize();
    let mut values = [0.0f32; 28];
    values[..16].copy_from_slice(&clip_from_world.to_cols_array());
    values[16] = sun_dir.x;
    values[17] = sun_dir.y;
    values[18] = sun_dir.z;
    values[19] = 0.85; // 环境强度（线性近似）
    values[20] = 0.95;
    values[21] = 0.88;
    values[22] = 0.75; // 太阳光颜色/强度
    values[23] = 1.0;
    values[24] = 0.30;
    values[25] = 0.34;
    values[26] = 0.44; // 环境光颜色
    values[27] = 1.0;
    let mut bytes = [0u8; VIEW_UNIFORM_SIZE as usize];
    for (i, v) in values.iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    bytes
}

#[allow(clippy::too_many_arguments)]
fn prepare_instanced(
    mut gpu: ResMut<InstancedGpu>,
    mut pipelines: ResMut<InstancedPipelines>,
    data: Res<RenderInstances>,
    shader_res: Res<ExtractedInstancedShader>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
    pipeline_cache: Res<PipelineCache>,
    views: Query<(Entity, &ExtractedView, &ExtractedCamera, Option<&Msaa>, &ViewTarget)>,
) {
    let Some(shader) = shader_res.shader.clone() else {
        return;
    };
    let valid_count = data
        .count
        .min((data.bytes.len() / INSTANCE_STRIDE) as u32);
    debug_assert_eq!(data.count, valid_count, "实例缓冲字节数与实例数不匹配");

    if gpu.layout.is_none() {
        gpu.layout = Some(pipeline_cache.get_bind_group_layout(&layout_descriptor()));
    }
    let layout = gpu.layout.as_ref().expect("layout initialized").clone();

    // 实例 storage buffer：按 2 的幂扩容并复用，避免每帧重建。
    let needed = valid_count.max(1);
    if gpu.buffer.is_none() || gpu.capacity < needed {
        let capacity = needed.next_power_of_two().max(256);
        let size = capacity as u64 * INSTANCE_STRIDE as u64;
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("instanced_units_buffer"),
            size,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.buffer = Some(buffer);
        gpu.capacity = capacity;
        gpu.buffer_generation = gpu.buffer_generation.wrapping_add(1);
    }
    let instance_buffer = gpu.buffer.as_ref().expect("buffer initialized").clone();
    if valid_count > 0 {
        let used = valid_count as usize * INSTANCE_STRIDE;
        queue.write_buffer(&instance_buffer, 0, &data.bytes[..used]);
    }

    let mut seen: Vec<Entity> = Vec::with_capacity(views.iter().len());
    for (entity, view, _camera, msaa, _target) in views.iter() {
        seen.push(entity);
        let key = PipelineKey {
            format: view.target_format,
            samples: msaa.map(|m| m.samples()).unwrap_or(4),
        };
        let pipeline_id = match pipelines.cache.get(&key) {
            Some(id) => *id,
            None => {
                let id = pipeline_cache.queue_render_pipeline(pipeline_descriptor(
                    shader.clone(),
                    key,
                ));
                pipelines.cache.insert(key, id);
                id
            }
        };

        let clip_from_world = view.clip_from_world.unwrap_or_else(|| {
            view.clip_from_view * view.world_from_view.to_matrix().inverse()
        });
        let uniform = view_uniform_bytes(&clip_from_world);

        let uniform_buffer = match gpu.views.get(&entity) {
            Some(prev) => prev.uniform_buffer.clone(),
            None => device.create_buffer(&BufferDescriptor {
                label: Some("instanced_units_view_uniform"),
                size: VIEW_UNIFORM_SIZE,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        };
        queue.write_buffer(&uniform_buffer, 0, &uniform);

        // 仅当实例缓冲扩容（generation 变化）或视图首次出现时重建 bind group。
        let bind_group = match gpu.views.get(&entity) {
            Some(prev) if prev.buffer_generation == gpu.buffer_generation => prev.bind_group.clone(),
            _ => {
                let entries = [
                    BindGroupEntry {
                        binding: 0,
                        resource: uniform_buffer.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: instance_buffer.as_entire_binding(),
                    },
                ];
                device.create_bind_group("instanced_units_bind_group", &layout, &entries)
            }
        };
        let buffer_generation = gpu.buffer_generation;
        gpu.views.insert(
            entity,
            PreparedView {
                uniform_buffer,
                bind_group,
                pipeline: pipeline_id,
                count: valid_count,
                buffer_generation,
            },
        );
    }
    gpu.views.retain(|entity, _| seen.contains(entity));
}

fn draw_instanced_units(
    view: ViewQuery<(
        &ExtractedCamera,
        &ExtractedView,
        &ViewTarget,
        &ViewDepthStencilTexture,
        Option<&MainPassResolutionOverride>,
    )>,
    gpu: Res<InstancedGpu>,
    pipeline_cache: Res<PipelineCache>,
    mut ctx: RenderContext,
) {
    let Some(prepared) = gpu.views.get(&view.entity()) else {
        return;
    };
    if prepared.count == 0 {
        return;
    }
    let Some(pipeline) = pipeline_cache.get_render_pipeline(prepared.pipeline) else {
        return;
    };
    let (camera, _extracted_view, target, depth, resolution_override) = view.into_inner();
    let color_attachments = [Some(target.get_color_attachment())];
    let depth_stencil_attachment = Some(depth.get_attachment(StoreOp::Store));
    let mut pass = ctx.begin_tracked_render_pass(RenderPassDescriptor {
        label: Some("instanced_units_pass"),
        color_attachments: &color_attachments,
        depth_stencil_attachment,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    if let Some(viewport) =
        Viewport::from_viewport_and_override(camera.viewport.as_ref(), resolution_override)
    {
        pass.set_camera_viewport(&viewport);
    }
    pass.set_render_pipeline(pipeline);
    pass.set_bind_group(0, &prepared.bind_group, &[]);
    pass.draw(0..CUBE_VERTEX_COUNT, 0..prepared.count);
}

/// 注册 GPU 实例化渲染插件（窗口模式使用；无头模式不依赖）。
pub struct InstancedRenderPlugin;

impl Plugin for InstancedRenderPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RenderBackend>();
        app.init_resource::<InstancedRenderData>();
        if !app.world().contains_resource::<InstancedAssets>() {
            let assets = InstancedAssets::from_world(app.world_mut());
            app.insert_resource(assets);
        }
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .init_resource::<RenderInstances>()
                .init_resource::<ExtractedInstancedShader>()
                .init_resource::<InstancedPipelines>()
                .init_resource::<InstancedGpu>()
                .add_systems(ExtractSchedule, extract_instanced)
                .add_systems(
                    Render,
                    prepare_instanced.in_set(RenderSystems::PrepareBindGroups),
                )
                .add_systems(
                    Core3d,
                    draw_instanced_units
                        .in_set(Core3dSystems::MainPass)
                        .after(main_opaque_pass_3d)
                        .before(main_transparent_pass_3d),
                );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::{TeamId, UnitId, Vec3};
    use craft_sim::{ProjectileKind, ProjectileSnapshot, UnitKind, UnitSnapshot, UnitState};

    fn f32_at(bytes: &[u8], index: usize, lane: usize) -> f32 {
        let base = index * INSTANCE_STRIDE + lane * 4;
        f32::from_le_bytes(bytes[base..base + 4].try_into().unwrap())
    }

    #[test]
    fn packs_units_and_projectiles_into_compact_instances() {
        let units = [
            UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind: UnitKind::Swordsman,
                pos: Vec3::new(1.0, 2.0, 3.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Moving,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
            },
            UnitSnapshot {
                id: UnitId(1),
                team: TeamId(1),
                kind: UnitKind::Archer,
                pos: Vec3::new(4.0, 5.0, 6.0),
                yaw: std::f32::consts::FRAC_PI_2,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Idle,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
            },
            UnitSnapshot {
                id: UnitId(2),
                team: TeamId(0),
                kind: UnitKind::Swordsman,
                pos: Vec3::ZERO,
                yaw: 0.0,
                hp_ratio: 0.0,
                morale: 0.0,
                state: UnitState::Dead,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
            },
        ];
        let projectiles = [ProjectileSnapshot {
            kind: ProjectileKind::Arrow,
            team: TeamId(0),
            owner: UnitId(0),
            attacker: UnitKind::Archer,
            pos: Vec3::new(10.0, 12.0, 14.0),
            velocity: Vec3::new(5.0, 0.0, 0.0),
            launch_pitch: 0.0,
        }];
        let mut bytes = Vec::new();
        let elapsed = 0.5;
        let count = pack_instances_into(&units, &projectiles, &[], elapsed, &mut bytes);
        let sword_parts = unit_parts(UnitKind::Swordsman).len();
        let archer_parts = unit_parts(UnitKind::Archer).len();
        assert_eq!(
            count as usize,
            sword_parts + archer_parts + ARROW_MODEL_PARTS,
            "一支箭矢应展开为箭杆 + 两段箭头 + 三片尾羽"
        );
        assert_eq!(bytes.len(), count as usize * INSTANCE_STRIDE);

        // 剑士：取躯干部件（部件 1，不受四肢摆动影响）验证整体位置、朝向与行走浮动。
        let bob = (elapsed * 9.0).sin() * 0.06;
        let torso = unit_parts(UnitKind::Swordsman)[1];
        assert!((f32_at(&bytes, 1, 0) - (1.0 + torso.offset.x)).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 1) - (2.0 + bob + torso.offset.y)).abs() < 1e-5);
        assert!((f32_at(&bytes, 1, 2) - (3.0 + torso.offset.z)).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 7) - 1.0).abs() < 1e-6, "yaw=0 四元数 w 应为 1");
        let team_c = part_color_linear(0, PartColor::Team);
        assert!((f32_at(&bytes, 1, 8) - team_c[0]).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 11)).abs() < 1e-6, "单位应为受光照材质");
        assert!((f32_at(&bytes, 1, 12) - torso.size.x).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 13) - torso.size.y).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 14) - torso.size.z).abs() < 1e-6);
        // 剑士模型由多部件组成且配色不单一（盾/盔/皮肤等可区分）。
        let mut sword_colors: Vec<[u8; 12]> = Vec::new();
        for i in 0..sword_parts {
            assert!(f32_at(&bytes, i, 11).abs() < 1e-6);
            let mut key = [0u8; 12];
            for lane in 0..3 {
                key[lane * 4..lane * 4 + 4]
                    .copy_from_slice(&f32_at(&bytes, i, 8 + lane).to_le_bytes());
            }
            if !sword_colors.contains(&key) {
                sword_colors.push(key);
            }
        }
        assert!(sword_colors.len() >= 4, "剑士应包含多种部件配色");

        // 弓手：红方、yaw=90°，头部部件局部 +Z 偏移旋转到世界 +X。
        let a0 = sword_parts;
        let archer_head = unit_parts(UnitKind::Archer)[2];
        let head_idx = a0 + 2;
        assert!((f32_at(&bytes, a0, 1) - (5.0 + unit_parts(UnitKind::Archer)[0].offset.y)).abs() < 1e-6);
        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        assert!((f32_at(&bytes, head_idx, 0) - (4.0 + archer_head.offset.z)).abs() < 1e-5);
        assert!((f32_at(&bytes, head_idx, 1) - (5.0 + archer_head.offset.y)).abs() < 1e-5);
        assert!((f32_at(&bytes, head_idx, 2) - 6.0).abs() < 1e-5);
        assert!((f32_at(&bytes, a0, 5) - inv_sqrt2).abs() < 1e-6);
        assert!((f32_at(&bytes, a0, 7) - inv_sqrt2).abs() < 1e-6);
        let red_dark = part_color_linear(1, PartColor::TeamDark);
        assert!((f32_at(&bytes, a0, 8) - red_dark[0]).abs() < 1e-6);

        // 箭矢精细模型（沿 +X 飞行）：箭杆、金属箭头两段、三片尾羽。
        let arrow = count as usize - ARROW_MODEL_PARTS;
        assert_eq!(arrow, sword_parts + archer_parts);
        // 箭杆中心位于箭体中心后方 0.04*scale，长度 0.78*scale，木色自发光。
        let arrow_scale = ARROW_MODEL_SCALE;
        assert!(
            (f32_at(&bytes, arrow, 0) - (10.0 - 0.04 * arrow_scale)).abs() < 1e-5
        );
        assert!((f32_at(&bytes, arrow, 11) - 1.0).abs() < 1e-6, "投射物应自发光");
        assert!((f32_at(&bytes, arrow, 14) - 0.78 * arrow_scale).abs() < 1e-6);
        assert!((f32_at(&bytes, arrow, 5) - inv_sqrt2).abs() < 1e-6);
        assert!((f32_at(&bytes, arrow, 8) - ARROW_SHAFT_COLOR[0]).abs() < 1e-6);
        // 箭头部件使用金属色，且两段箭头沿飞行方向逐级收窄。
        let head_base = arrow + 1;
        let head_tip = arrow + 2;
        assert!((f32_at(&bytes, head_base, 8) - ARROW_HEAD_COLOR[0]).abs() < 1e-6);
        assert!(f32_at(&bytes, head_tip, 12) < f32_at(&bytes, head_base, 12));
        // 三片尾羽带箭矢种类色（与箭杆/箭头不同），并绕箭杆错开分布。
        let fletch = projectile_color(ProjectileKind::Arrow);
        for i in 0..3 {
            let vane = arrow + 3 + i;
            assert!((f32_at(&bytes, vane, 8) - fletch[0]).abs() < 1e-6);
            assert!((f32_at(&bytes, vane, 11) - 1.0).abs() < 1e-6);
        }
        assert!(
            f32_at(&bytes, arrow + 3, 4) != f32_at(&bytes, arrow + 4, 4),
            "尾羽应绕箭杆呈 120° 分布"
        );

        // 同输入重复打包字节完全一致（确定性），并复用缓冲容量。
        let cap = bytes.capacity();
        let mut again = Vec::new();
        let count2 = pack_instances_into(&units, &projectiles, &[], elapsed, &mut again);
        assert_eq!(count2, count);
        assert_eq!(again, bytes);
        let count3 = pack_instances_into(&units, &projectiles, &[], elapsed, &mut bytes);
        assert_eq!(count3, count);
        assert!(bytes.capacity() >= cap);
        assert_eq!(bytes.len(), count as usize * INSTANCE_STRIDE);
    }

    #[test]
    fn unit_models_are_distinct_and_complete() {
        let kinds = [
            UnitKind::Swordsman,
            UnitKind::Archer,
            UnitKind::Cavalry,
            UnitKind::Cannon,
            UnitKind::HighArcArcher,
            UnitKind::Spearman,
        ];
        let mut signatures = Vec::new();
        for kind in kinds {
            let parts = unit_parts(kind);
            assert!(parts.len() >= 7, "{kind:?} 模型部件过少");
            for part in parts {
                assert!(part.size.x > 0.0 && part.size.y > 0.0 && part.size.z > 0.0);
                // 模型整体应位于合理尺寸范围（脚底原点向上；长矛兵长矛允许更高）。
                assert!(part.offset.y + part.size.y * 0.5 <= 2.8);
            }
            let height = parts
                .iter()
                .map(|p| p.offset.y + p.size.y * 0.5)
                .fold(0.0f32, f32::max);
            let length = parts
                .iter()
                .map(|p| p.offset.z.abs() + p.size.z * 0.5)
                .fold(0.0f32, f32::max);
            signatures.push((parts.len(), (height * 10.0) as i32, (length * 10.0) as i32));
        }
        signatures.sort_unstable();
        signatures.dedup();
        assert_eq!(signatures.len(), 6, "各兵种模型轮廓应互不相同: {signatures:?}");
        // 部件配色解析对两个阵营均有效且不产生非法值。
        for team in 0..2 {
            for kind in kinds {
                for part in unit_parts(kind) {
                    let c = part_color_linear(team, part.color);
                    assert!(c.iter().all(|v| v.is_finite() && *v >= 0.0));
                }
            }
        }
    }

    #[test]
    fn explosion_fx_packs_bounded_emissive_instances() {
        let fx = ExplosionFx {
            pos: Vec3::new(10.0, 8.0, 20.0),
            radius: 5.0,
            age: 0.0,
            life: 0.62,
            seed: 0x1234_5678,
        };
        let mut bytes = Vec::new();
        let count0 = pack_explosion_instances(&fx, &mut bytes);
        assert!(count0 >= 10, "爆炸初始应包含闪光/火焰/火花/烟团实例: {count0}");
        assert!(count0 as usize <= MAX_FX_INSTANCES_PER_EXPLOSION);
        assert_eq!(bytes.len(), count0 as usize * INSTANCE_STRIDE);
        // 所有特效实例均为自发光材质（alpha 通道作为 unlit 标记 = 1）。
        for i in 0..count0 as usize {
            assert!((f32_at(&bytes, i, 11) - 1.0).abs() < 1e-6);
            assert!(f32_at(&bytes, i, 12) > 0.0 && f32_at(&bytes, i, 13) > 0.0);
        }
        // 确定性：同输入重复打包字节一致。
        let mut again = Vec::new();
        assert_eq!(pack_explosion_instances(&fx, &mut again), count0);
        assert_eq!(again, bytes);

        // 中段仍在播放，末段应结束输出；不同年龄形状/配色随时间变化。
        let mut mid = fx;
        mid.age = 0.3;
        let mut mid_bytes = Vec::new();
        let count_mid = pack_explosion_instances(&mid, &mut mid_bytes);
        assert!(count_mid > 0);
        assert_ne!(mid_bytes, bytes);
        let mut done = fx;
        done.age = fx.life + 0.01;
        let mut done_bytes = Vec::new();
        assert_eq!(pack_explosion_instances(&done, &mut done_bytes), 0);
        assert!(done_bytes.is_empty());

        // 满上限 256 个并发爆炸仍保持线性有界实例数（<= 256 × 16）。
        let many: Vec<ExplosionFx> = (0..256u32)
            .map(|i| ExplosionFx {
                pos: Vec3::new(i as f32, 8.0, 0.0),
                radius: 5.0,
                age: 0.12,
                life: 0.62,
                seed: i.wrapping_mul(0x9E37_79B9),
            })
            .collect();
        let mut many_bytes = Vec::new();
        let many_count = pack_instances_into(&[], &[], &many, 0.0, &mut many_bytes);
        assert!(many_count as usize <= many.len() * MAX_FX_INSTANCES_PER_EXPLOSION);
        assert_eq!(many_bytes.len(), many_count as usize * INSTANCE_STRIDE);
    }

    #[test]
    fn interpolation_smooths_unit_motion_between_ticks() {
        let prev = [UnitSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(0.0, 10.0, 0.0),
            yaw: std::f32::consts::PI - 0.1,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Moving,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
        }];
        let cur = [UnitSnapshot {
            pos: Vec3::new(4.0, 10.0, 0.0),
            yaw: -std::f32::consts::PI + 0.1,
            ..prev[0]
        }];
        let mut bytes = Vec::new();
        let count = pack_scene_into(&cur, &prev, 0.25, &[], 0.0, &[], 1.234, &mut bytes);
        assert_eq!(count as usize, unit_parts(UnitKind::Swordsman).len());
        // 位置线性插值（取躯干部件 1）：x = 0 + 4 * 0.25 = 1；y 为基准高度 + 躯干偏移 + 行走起伏。
        let bob = (1.234_f32 * 9.0).sin() * 0.06;
        let torso_y = unit_parts(UnitKind::Swordsman)[1].offset.y;
        assert!((f32_at(&bytes, 1, 0) - 1.0).abs() < 1e-5);
        assert!((f32_at(&bytes, 1, 1) - (10.0 + torso_y + bob)).abs() < 1e-5);
        // 朝向跨 ±π 走短弧：中点应为 ±π（绕 Y 旋转四元数 y≈±1, w≈0）。
        let mut half = Vec::new();
        pack_scene_into(&cur, &prev, 0.5, &[], 0.0, &[], 1.234, &mut half);
        assert!((f32_at(&half, 1, 5).abs() - 1.0).abs() < 1e-4);
        assert!(f32_at(&half, 1, 7).abs() < 1e-4);
        assert!((lerp_yaw(std::f32::consts::PI - 0.1, -std::f32::consts::PI + 0.1, 0.5).abs()
            - std::f32::consts::PI)
            .abs()
            < 1e-4);
    }

    #[test]
    fn projectile_extrapolation_advances_position() {
        let proj = [ProjectileSnapshot {
            kind: ProjectileKind::Arrow,
            team: TeamId(0),
            owner: UnitId(0),
            attacker: UnitKind::Archer,
            pos: Vec3::new(2.0, 10.0, 0.0),
            velocity: Vec3::new(5.0, 0.0, 0.0),
            launch_pitch: 0.0,
        }];
        let mut bytes = Vec::new();
        let count = pack_scene_into(&[], &[], 0.0, &proj, 0.025, &[], 0.0, &mut bytes);
        assert_eq!(count, ARROW_MODEL_PARTS as u32);
        // 箭杆中心位于弹丸中心后方 0.04*scale，x 应外推 5*0.025 后再减该偏移。
        let expected_x = 2.0 + 5.0 * 0.025 - 0.04 * ARROW_MODEL_SCALE;
        assert!(
            (f32_at(&bytes, 0, 0) - expected_x).abs() < 1e-5,
            "x 应外推 5*0.025 并叠加箭杆局部偏移"
        );
    }

    #[test]
    fn attack_animations_move_weapons_per_kind() {
        let pack_one = |kind: UnitKind, attack_elapsed: f32| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Attacking,
                attack_elapsed,
                charge: 0.0,
                aim_pitch: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &[], 0.0, &mut bytes);
            bytes
        };
        let z_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 2);
        // 挥剑：剑刃（部件 6）绕肩向前下方挥出。
        let rest = pack_one(UnitKind::Swordsman, f32::INFINITY);
        let hit = pack_one(UnitKind::Swordsman, 0.12);
        assert!(
            z_of(&hit, 6) > z_of(&rest, 6) + 0.08,
            "挥剑应把剑刃向前挥出"
        );
        // 挥剑只带动剑刃/剑柄，不能把右腿（8）和双臂（9/10）绕肩甩动；
        // 整体前倾/前冲是刚体变换，肢体到躯干（部件 1）的距离应保持不变。
        let dist_to_torso = |bytes: &[u8], part: usize| -> f32 {
            Vec3::new(
                f32_at(bytes, part, 0) - f32_at(bytes, 1, 0),
                f32_at(bytes, part, 1) - f32_at(bytes, 1, 1),
                f32_at(bytes, part, 2) - f32_at(bytes, 1, 2),
            )
            .length()
        };
        for part in [8usize, 9, 10] {
            assert!(
                (dist_to_torso(&hit, part) - dist_to_torso(&rest, part)).abs() < 1e-4,
                "挥剑不应带动腿/臂部件 {part}"
            );
        }
        let y_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 1);
        // 弓手：抬弓并从拉满弓弦（搭箭部件 11 明显后拉）到放箭时刻搭箭离弦。
        let rest = pack_one(UnitKind::Archer, f32::INFINITY);
        let drawn = pack_one(UnitKind::Archer, 2.0);
        assert!(
            y_of(&drawn, 4) > y_of(&rest, 4) + 0.05,
            "拉弓瞄准应抬起弓"
        );
        assert!(
            z_of(&drawn, 11) - z_of(&drawn, 4) < z_of(&rest, 11) - z_of(&rest, 4) - 0.12,
            "拉弓应把搭箭相对弓握把沿 -Z 拉回弦上"
        );
        let fired = pack_one(UnitKind::Archer, 0.01);
        assert!(
            f32_at(&fired, 11, 12) < 0.01,
            "放箭瞬间搭在弓上的箭应离弦隐藏"
        );
        // 弓手：左臂（16）持弓前伸并略向右偏，右臂（17）向弓弦搭箭点拉弦。
        let x_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 0);
        assert!(
            z_of(&drawn, 16) > z_of(&rest, 16) + 0.15,
            "弓手左手应向前伸向弓握把"
        );
        assert!(
            x_of(&drawn, 16) > x_of(&rest, 16) + 0.15,
            "弓手左手持弓应略向右偏"
        );
        assert!(
            x_of(&drawn, 17) < x_of(&rest, 17) - 0.03,
            "弓手右手应向弓弦搭箭点收拢拉弦"
        );
        // 高抛弓手：长弓同样抬弓拉弦，搭箭部件 12 后拉幅度更大。
        let rest = pack_one(UnitKind::HighArcArcher, f32::INFINITY);
        let drawn = pack_one(UnitKind::HighArcArcher, 2.25);
        assert!(
            y_of(&drawn, 5) > y_of(&rest, 5) + 0.05,
            "高抛弓手拉弓应抬起长弓"
        );
        assert!(
            z_of(&drawn, 12) - z_of(&drawn, 5) < z_of(&rest, 12) - z_of(&rest, 5) - 0.10,
            "高抛弓手拉弓应把搭箭相对长弓握把拉回弦上"
        );
        // 高抛弓手：左臂（17）持长弓前伸并略向右偏，右臂（18）向弓弦搭箭点拉弦，
        // 不再随 81° 仰角整体水平前伸。
        assert!(
            z_of(&drawn, 17) > z_of(&rest, 17) + 0.08,
            "高抛弓手左手应向前伸向长弓握把"
        );
        assert!(
            x_of(&drawn, 17) > x_of(&rest, 17) + 0.15,
            "高抛弓手左手持长弓应略向右偏"
        );
        assert!(
            x_of(&drawn, 18) < x_of(&rest, 18) - 0.03,
            "高抛弓手右手应向长弓弦搭箭点收拢拉弦"
        );
        // 骑兵：骑枪（部件 12）向前突刺。
        let rest = pack_one(UnitKind::Cavalry, f32::INFINITY);
        let hit = pack_one(UnitKind::Cavalry, 0.12);
        assert!(
            z_of(&hit, 12) > z_of(&rest, 12) + 0.25,
            "骑兵攻击应将骑枪前刺"
        );
        // 长矛兵：待机竖持长矛；攻击时前倒并向前戳刺，双臂（7/8）随握点前伸。
        let rest = pack_one(UnitKind::Spearman, f32::INFINITY);
        let hit = pack_one(UnitKind::Spearman, 0.12);
        assert!(
            y_of(&rest, 5) > y_of(&rest, 2) + 1.0,
            "长矛兵待机应竖持长矛"
        );
        assert!(
            z_of(&hit, 4) > z_of(&rest, 4) + 0.25,
            "长矛兵攻击应将长矛向前戳出"
        );
        assert!(
            z_of(&hit, 5) > z_of(&rest, 5) + 0.35,
            "长矛兵攻击时矛尖应明显前刺"
        );
        for part in [7usize, 8] {
            assert!(
                z_of(&hit, part) > z_of(&rest, part) + 0.25,
                "长矛兵戳刺时双臂部件 {part} 应随握点前伸"
            );
        }
        // 火炮：炮管（部件 3）向后后坐。
        let rest = pack_one(UnitKind::Cannon, f32::INFINITY);
        let hit = pack_one(UnitKind::Cannon, 0.12);
        assert!(
            z_of(&hit, 3) < z_of(&rest, 3) - 0.05,
            "火炮开火应出现炮管后坐"
        );
    }

    #[test]
    fn archer_aim_pitch_tilts_bow_and_arrow_upward() {
        let pack_aim = |kind: UnitKind, attack_elapsed: f32, aim_pitch: f32| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Attacking,
                attack_elapsed,
                charge: 0.0,
                aim_pitch,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &[], 0.0, &mut bytes);
            bytes
        };
        let y_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 1);
        // 低伸弓手：小仰角拉弓时搭箭（部件 12）略上抬。
        let flat = pack_aim(UnitKind::Archer, 2.0, 0.0);
        let low = pack_aim(UnitKind::Archer, 2.0, 0.35);
        assert!(
            y_of(&low, 12) > y_of(&flat, 12) + 0.15,
            "低伸弓手搭箭应随实际小仰角上抬"
        );
        // 高抛弓手：大仰角应把长弓与搭箭明显抬起，且箭矢朝上。
        let flat = pack_aim(UnitKind::HighArcArcher, 2.25, 0.0);
        let high = pack_aim(UnitKind::HighArcArcher, 2.25, 1.35);
        assert!(
            y_of(&high, 5) > y_of(&flat, 5) + 0.25,
            "高抛弓手长弓应随大仰角抬高"
        );
        assert!(
            y_of(&high, 13) > y_of(&flat, 13) + 0.35,
            "高抛弓手搭箭应随大仰角明显抬升"
        );
        assert!(
            y_of(&high, 13) > y_of(&high, 5) + 0.15,
            "高抛弓手搭箭应指向长弓上方"
        );
        assert!(
            f32_at(&high, 13, 4) < -0.4,
            "大仰角下箭矢旋转应明显上仰（绕 X 负向旋转）"
        );
        // 非攻击阶段（无攻击动作）不受仰角影响。
        let rest_flat = pack_aim(UnitKind::HighArcArcher, f32::INFINITY, 0.0);
        let rest_high = pack_aim(UnitKind::HighArcArcher, f32::INFINITY, 1.35);
        assert_eq!(rest_flat, rest_high);
    }

    #[test]
    fn walking_swings_legs_and_arms() {
        let pack = |kind: UnitKind, state: UnitState, elapsed: f32| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &[], elapsed, &mut bytes);
            bytes
        };
        // 取行走相位 sin 接近 1 的时刻，对比静止与行走姿态的腿/手臂位置。
        let phase_elapsed = (std::f32::consts::FRAC_PI_2) / 9.0;
        // 剑士：左腿 0、左臂 9、右臂 10 在行走时相对静止应发生 z 偏移。
        let rest = pack(UnitKind::Swordsman, UnitState::Idle, phase_elapsed);
        let walk = pack(UnitKind::Swordsman, UnitState::Moving, phase_elapsed);
        for part in [0usize, 9, 10] {
            assert!(
                (f32_at(&walk, part, 2) - f32_at(&rest, part, 2)).abs() > 0.05,
                "剑士部件 {part} 应在行走时摆动"
            );
        }
        // 溃逃也是持续移动状态，应保留同样的行走摆动动画。
        let rout = pack(UnitKind::Swordsman, UnitState::Routing, phase_elapsed);
        assert_eq!(rout, walk, "溃逃单位应播放移动动画而不是静止姿态");
        // 弓手：左腿 0、左臂 16 摆动，弓（部件 4）随右臂轻微联动。
        let rest = pack(UnitKind::Archer, UnitState::Idle, phase_elapsed);
        let walk = pack(UnitKind::Archer, UnitState::Moving, phase_elapsed);
        for part in [0usize, 16] {
            assert!(
                (f32_at(&walk, part, 2) - f32_at(&rest, part, 2)).abs() > 0.05,
                "弓手部件 {part} 应在行走时摆动"
            );
        }
        // 骑兵：马腿 4..=7 与骑手手臂 16/17 在移动时摆动。
        let rest = pack(UnitKind::Cavalry, UnitState::Idle, phase_elapsed);
        let walk = pack(UnitKind::Cavalry, UnitState::Moving, phase_elapsed);
        for part in [4usize, 5, 6, 7, 16, 17] {
            assert!(
                (f32_at(&walk, part, 2) - f32_at(&rest, part, 2)).abs() > 0.03,
                "骑兵部件 {part} 应在移动时摆动"
            );
        }
    }

    #[test]
    fn cavalry_charge_levels_lance_forward() {
        let pack_cav = |charge: f32, state: UnitState| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind: UnitKind::Cavalry,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state,
                attack_elapsed: f32::INFINITY,
                charge,
                aim_pitch: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &[], 0.0, &mut bytes);
            bytes
        };
        let rest = pack_cav(0.0, UnitState::Idle);
        let charge = pack_cav(1.0, UnitState::Moving);
        // 骑枪中心（部件 12）在冲锋时应明显前移并压低为水平前指（枪尖更靠前）。
        assert!(
            f32_at(&charge, 12, 2) > f32_at(&rest, 12, 2) + 0.30,
            "骑兵冲锋应将骑枪前移至身前"
        );
        assert!(
            f32_at(&charge, 13, 2) > f32_at(&rest, 13, 2) + 0.55,
            "骑兵冲锋时枪尖应大幅向前"
        );
    }

    #[test]
    fn spearman_charge_levels_spear_forward() {
        let pack_spear =
            |charge: f32, state: UnitState, attack_elapsed: f32| -> Vec<u8> {
                let unit = [UnitSnapshot {
                    id: UnitId(0),
                    team: TeamId(0),
                    kind: UnitKind::Spearman,
                    pos: Vec3::new(0.0, 10.0, 0.0),
                    yaw: 0.0,
                    hp_ratio: 1.0,
                    morale: 1.0,
                    state,
                    attack_elapsed,
                    charge,
                    aim_pitch: 0.0,
                }];
                let mut bytes = Vec::new();
                pack_scene_into(&unit, &[], 0.0, &[], 0.0, &[], 0.0, &mut bytes);
                bytes
            };
        let rest = pack_spear(0.0, UnitState::Idle, f32::INFINITY);
        let thrust = pack_spear(0.0, UnitState::Attacking, 0.17);
        let charge = pack_spear(1.0, UnitState::Moving, f32::INFINITY);
        // 待机竖持：矛尖（部件 5）明显高于头部（部件 2）。
        assert!(
            f32_at(&rest, 5, 1) > f32_at(&rest, 2, 1) + 1.0,
            "长矛兵待机应竖持长矛"
        );
        // 冲锋：长矛前指；戳刺：矛尖更靠前且角度更低（更接近水平）。
        assert!(
            f32_at(&charge, 5, 2) > f32_at(&rest, 5, 2) + 0.30,
            "长矛兵冲锋应将长矛前指"
        );
        assert!(
            f32_at(&charge, 5, 1) > f32_at(&thrust, 5, 1) + 0.15,
            "长矛兵冲锋矛尖应高于戳刺角度（戳刺更接近水平）"
        );
        assert!(
            f32_at(&thrust, 5, 2) > f32_at(&rest, 5, 2) + 1.0,
            "长矛兵戳刺应把矛尖大幅前送"
        );
    }

    #[test]
    fn render_lod_uses_view_depth_quotas_and_frustum_culling() {
        let unit_at = |id: u32, x: f32, z: f32| UnitSnapshot {
            id: UnitId(id),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(x, 10.0, z),
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Idle,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
        };
        // 相机位于 z=-50 沿 +Z 观察，单位 z=0/10/20/30 对应前向深度 50/60/70/80。
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -50.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.0,
            lod0_depth: 170.0,
            lod1_depth: 300.0,
        };
        let units = [
            unit_at(0, 0.0, 0.0),   // 深度 50m：完整
            unit_at(1, 0.0, 150.0), // 深度 200m：2 盒简化
            unit_at(2, 0.0, 350.0), // 深度 400m：单盒代理
        ];
        let mut bytes = Vec::new();
        let mut counts = [0usize; 3];
        let n = pack_scene_into_lod(
            &units,
            &[],
            0.0,
            &[],
            0.0,
            &[],
            0.0,
            Some(camera),
            &mut counts,
            &mut bytes,
        );
        assert_eq!(counts, [1, 1, 1]);
        assert_eq!(
            n as usize,
            unit_parts(UnitKind::Swordsman).len() + 2 + 1
        );
        // 密集近景：一屏内数千单位仍在 170m 深度内，应全部保持完整模型，
        // 不再因旧渲染配额（5000）在画面中间切出精细/简化接缝。
        let near_cluster: Vec<UnitSnapshot> = (0..6000)
            .map(|i| unit_at(i, 0.0, (i as f32 % 40.0) * 2.5))
            .collect();
        let n = pack_scene_into_lod(
            &near_cluster,
            &[],
            0.0,
            &[],
            0.0,
            &[],
            0.0,
            Some(camera),
            &mut counts,
            &mut bytes,
        );
        assert_eq!(counts, [6000, 0, 0]);
        assert_eq!(
            n as usize,
            6000 * unit_parts(UnitKind::Swordsman).len()
        );
        // 视锥外或相机后方单位被直接剔除。
        let offscreen = [unit_at(9, 500.0, 0.0), unit_at(10, 0.0, -60.0)];
        let n = pack_scene_into_lod(
            &offscreen,
            &[],
            0.0,
            &[],
            0.0,
            &[],
            0.0,
            Some(camera),
            &mut counts,
            &mut bytes,
        );
        assert_eq!(counts, [0, 0, 0]);
        assert_eq!(n, 0);
    }

    #[test]
    fn parallel_pack_matches_sequential_output() {
        let kinds = [
            UnitKind::Swordsman,
            UnitKind::Archer,
            UnitKind::Cavalry,
            UnitKind::Cannon,
            UnitKind::HighArcArcher,
            UnitKind::Spearman,
        ];
        let make_unit = |i: u32, prev: bool| UnitSnapshot {
            id: UnitId(i),
            team: TeamId((i % 2) as u8),
            kind: kinds[(i as usize) % kinds.len()],
            pos: Vec3::new(
                (i % 50) as f32 * 1.6 - 40.0 + if prev { 0.1 } else { 0.0 },
                10.0,
                (i % 100) as f32 * 1.8 + if prev { 0.05 } else { 0.0 },
            ),
            yaw: (i as f32) * 0.01 + if prev { 0.02 } else { 0.0 },
            hp_ratio: 1.0,
            morale: 1.0,
            state: match i % 17 {
                0 => UnitState::Dead,
                1..=5 => UnitState::Moving,
                6..=8 => UnitState::Attacking,
                9 => UnitState::Routing,
                _ => UnitState::Idle,
            },
            attack_elapsed: if i % 17 >= 6 && i % 17 <= 8 {
                (i as f32 * 0.013) % 0.34
            } else {
                f32::INFINITY
            },
            charge: if matches!(kinds[(i as usize) % kinds.len()], UnitKind::Cavalry | UnitKind::Spearman) {
                (i % 10) as f32 / 10.0
            } else {
                0.0
            },
            aim_pitch: 0.0,
        };
        // 单位实例总数需超过 PARALLEL_PACK_MIN_INSTANCES，确保 Some(4) 真正走并行路径。
        let units: Vec<UnitSnapshot> = (0..20_000).map(|i| make_unit(i, false)).collect();
        let prev_units: Vec<UnitSnapshot> = (0..20_000).map(|i| make_unit(i, true)).collect();
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -50.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.6,
            lod0_depth: 170.0,
            lod1_depth: 300.0,
        };
        let mut seq_bytes = Vec::new();
        let mut seq_counts = [0usize; 3];
        let seq = pack_scene_into_lod_inner(
            &units,
            &prev_units,
            0.35,
            &[],
            0.0,
            &[],
            1.25,
            Some(camera),
            &mut seq_counts,
            &mut seq_bytes,
            Some(1),
        );
        let mut par_bytes = Vec::new();
        let mut par_counts = [0usize; 3];
        let par = pack_scene_into_lod_inner(
            &units,
            &prev_units,
            0.35,
            &[],
            0.0,
            &[],
            1.25,
            Some(camera),
            &mut par_counts,
            &mut par_bytes,
            Some(4),
        );
        assert!(
            seq_counts.iter().sum::<usize>() >= 4096,
            "测试需覆盖并行阈值"
        );
        assert_eq!(par, seq);
        assert_eq!(par_counts, seq_counts);
        assert_eq!(par_bytes, seq_bytes, "并行打包必须与串行逐字节一致");
        assert_eq!(par_bytes.len(), par as usize * INSTANCE_STRIDE);
    }

    #[test]
    fn render_lod_thresholds_scale_with_viewport_height() {
        let transform = Transform::from_xyz(0.0, 0.0, -50.0).looking_at(Vec3::ZERO, Vec3::Y);
        let cam900 = RenderCamera::from_transform(&transform, 1.6, 900.0);
        let cam1800 = RenderCamera::from_transform(&transform, 1.6, 1800.0);
        assert!(
            (cam900.lod0_depth - 169.0).abs() < 2.0,
            "900p 下完整模型阈值应接近原 170m，实际 {}",
            cam900.lod0_depth
        );
        assert!(
            (cam900.lod1_depth - 304.0).abs() < 3.0,
            "900p 下简化模型阈值应接近原 300m，实际 {}",
            cam900.lod1_depth
        );
        assert!((cam1800.lod0_depth - 2.0 * cam900.lod0_depth).abs() < 0.1);
        assert!((cam1800.lod1_depth - 2.0 * cam900.lod1_depth).abs() < 0.2);
    }

    #[test]
    fn instanced_render_data_double_buffers_without_reallocation() {
        let mut data = InstancedRenderData::default();
        data.writable_spare().extend_from_slice(&[1u8; 128]);
        data.swap_buffers();
        assert_eq!(data.bytes.len(), 128);
        let first_front_ptr = data.bytes.as_ptr();
        data.writable_spare().extend_from_slice(&[2u8; 64]);
        data.swap_buffers();
        assert_eq!(data.bytes.as_slice(), &[2u8; 64]);
        assert_ne!(data.bytes.as_ptr(), first_front_ptr);
        assert!(
            data.writable_spare().capacity() >= 128,
            "切回备用缓冲时应复用原有 Vec 容量"
        );
    }

    #[test]
    fn matching_lighting_uniform_layout() {
        let clip = Mat4::IDENTITY;
        let bytes = view_uniform_bytes(&clip);
        assert_eq!(bytes.len() as u64, VIEW_UNIFORM_SIZE);
        let first = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
        assert_eq!(first, 1.0);
        let sun_y = f32::from_le_bytes(bytes[17 * 4..17 * 4 + 4].try_into().unwrap());
        assert!(sun_y > 0.0, "太阳方向应朝上照亮顶面");
    }
}

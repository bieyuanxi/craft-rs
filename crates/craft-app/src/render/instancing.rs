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

use craft_sim::{FirePatchSnapshot, ProjectileKind, ProjectileSnapshot, UnitState};

use crate::game::{DeathFx, ExplosionFx, GameState};
use crate::presentation::UnitSnapshot;
use super::animation::*;
use super::models::*;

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
    let fletch_color = projectile_color_linear(kind);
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
    palette: &'a [[[f32; 3]; 12]; 2],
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
        // 共享姿态计算：与 CPU 回退路径使用同一份插值/步态/攻击/冲锋公式。
        let pose = compute_unit_pose(s, prev, ctx.alpha, ctx.elapsed);
        let attack_env = pose.attack;
        let charge = pose.charge;
        let walk_swing = pose.walk_swing;
        let yaw_q = Quat::from_rotation_y(pose.yaw);
        let base = pose.pos
            + Vec3::new(0.0, pose.bob, 0.0)
            + yaw_q * Vec3::new(0.0, 0.0, pose.lunge);
        let body_q = if pose.lean == 0.0 {
            yaw_q
        } else {
            yaw_q * Quat::from_rotation_x(pose.lean)
        };
        let team = s.team.0.min(1) as usize;
        let palette = &ctx.palette[team];
        let burn = if s.burn_ratio.is_finite() {
            s.burn_ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let tint_burn = |c: [f32; 3]| -> [f32; 4] {
            if burn > 0.0 {
                let b = (burn * 0.65).clamp(0.0, 1.0);
                [
                    c[0] + (1.45 - c[0]) * b,
                    c[1] + (0.42 - c[1]) * b,
                    c[2] + (0.06 - c[2]) * b,
                    0.0,
                ]
            } else {
                [c[0], c[1], c[2], 0.0]
            }
        };
        match v.lod {
            0 => {
                for (index, part) in unit_part_templates(s.kind).iter().enumerate() {
                    let mut local_offset = part.offset;
                    let mut local_rot = part.rot;
                    let mut local_size = part.size;
                    let spinning = pose.spin_progress > 0.0;
                    if attack_env.is_some() || spinning || s.weapon_swap_progress > 0.0 {
                        apply_part_attack(
                            s.kind,
                            index,
                            &mut local_offset,
                            &mut local_rot,
                            &mut local_size,
                            AttackMotion {
                                anim: attack_env.or(Some(crate::render::animation::AttackAnim {
                                    progress: 0.0,
                                    envelope: 0.0,
                                })),
                                aim_pitch: s.aim_pitch,
                                spin_progress: pose.spin_progress,
                                weapon_mode: s.weapon_mode,
                                weapon_swap_progress: s.weapon_swap_progress,
                            },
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
                        attack_env.is_some() || spinning || s.weapon_swap_progress > 0.0,
                    );
                    let p = base + body_q * local_offset;
                    let rot = body_q * local_rot;
                    let c = palette[part.color];
                    writer.write_instance(p, rot, tint_burn(c), local_size);
                    written += 1;
                }
            }
            1 => {
                for part in unit_lod1_templates(s.kind) {
                    let p = base + body_q * part.offset;
                    let rot = body_q * part.rot;
                    let c = palette[part.color];
                    writer.write_instance(p, rot, tint_burn(c), part.size);
                    written += 1;
                }
            }
            _ => {
                let (shape, offset) = unit_lod2_shape(s.kind);
                let c = palette[0];
                let p = base + yaw_q * offset;
                writer.write_instance(p, yaw_q, tint_burn(c), shape);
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
                        buf: &mut guard,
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
        &[],
        elapsed,
        camera,
        lod_counts,
        bytes,
        &[],
        None,
    )
}

/// 带阵亡尸体动画的完整场景打包（游戏主循环使用）。
#[allow(clippy::too_many_arguments)]
pub fn pack_scene_into_lod_with_deaths(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    alpha: f32,
    projectiles: &[ProjectileSnapshot],
    proj_advance: f32,
    explosions: &[ExplosionFx],
    fire_patches: &[FirePatchSnapshot],
    elapsed: f32,
    deaths: &[DeathFx],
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
        fire_patches,
        elapsed,
        camera,
        lod_counts,
        bytes,
        deaths,
        None,
    )
}

/// 阵亡尸体在当前相机下的可见性与渲染 LOD（复用存活单位的深度阈值与视锥剔除）。
fn death_visible_lod(fx: &DeathFx, camera: Option<RenderCamera>) -> Option<u8> {
    if !fx.age.is_finite()
        || !fx.life.is_finite()
        || fx.life <= 0.0
        || fx.age < 0.0
        || fx.age >= fx.life
    {
        return None;
    }
    let Some(cam) = camera else {
        return Some(0);
    };
    let depth = cam.visible_depth(fx.pos)?;
    if depth <= cam.lod0_depth {
        Some(0)
    } else if depth <= cam.lod1_depth {
        Some(1)
    } else {
        Some(2)
    }
}

fn death_instance_count(deaths: &[DeathFx], camera: Option<RenderCamera>) -> usize {
    let mut total = 0usize;
    for fx in deaths {
        if let Some(lod) = death_visible_lod(fx, camera) {
            total += unit_instance_count_for_kind(fx.kind, lod as usize);
        }
    }
    total
}

/// 把阵亡尸体动画展开为与存活单位同源的模型实例（受击后仰/倒地/回弹/沉入）。
fn pack_death_fx_instances(
    bytes: &mut Vec<u8>,
    deaths: &[DeathFx],
    camera: Option<RenderCamera>,
) -> u32 {
    let palette = color_palette();
    let mut count = 0u32;
    for fx in deaths {
        let Some(lod) = death_visible_lod(fx, camera) else {
            continue;
        };
        let pose = death_pose(fx);
        let team_palette = &palette[fx.team.0.min(1) as usize];
        match lod {
            0 => {
                for part in unit_part_templates(fx.kind) {
                    let p = pose.base + pose.rotation * (part.offset * pose.scale);
                    let rot = pose.rotation * part.rot;
                    let c = team_palette[part.color];
                    push_instance(
                        bytes,
                        p,
                        rot,
                        [c[0], c[1], c[2], 0.0],
                        part.size * pose.scale,
                    );
                    count += 1;
                }
            }
            1 => {
                for part in unit_lod1_templates(fx.kind) {
                    let p = pose.base + pose.rotation * (part.offset * pose.scale);
                    let rot = pose.rotation * part.rot;
                    let c = team_palette[part.color];
                    push_instance(
                        bytes,
                        p,
                        rot,
                        [c[0], c[1], c[2], 0.0],
                        part.size * pose.scale,
                    );
                    count += 1;
                }
            }
            _ => {
                let (shape, offset) = unit_lod2_shape(fx.kind);
                let c = team_palette[0];
                let p = pose.base + pose.rotation * (offset * pose.scale);
                push_instance(
                    bytes,
                    p,
                    pose.rotation,
                    [c[0], c[1], c[2], 0.0],
                    shape * pose.scale,
                );
                count += 1;
            }
        }
    }
    count
}

/// 每个火场实例数：焦痕 1 + 火焰 4 + 烟柱 1。
const FIRE_PATCH_INSTANCES: usize = 6;

/// 把活跃火场展开为自发光火焰/焦痕/烟柱实例（与单位共用单批次 GPU 管线）。
fn pack_fire_patch_instances(
    bytes: &mut Vec<u8>,
    patches: &[FirePatchSnapshot],
    elapsed: f32,
) -> u32 {
    let mut written = 0u32;
    for p in patches {
        let r = p.radius.max(0.1);
        let rem = if p.remaining.is_finite() {
            (p.remaining / 4.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let fade = (rem * 6.0).min(1.0);
        // 焦痕：贴地深色薄片。
        push_instance(
            bytes,
            Vec3::new(p.pos.x, p.pos.y + 0.03, p.pos.z),
            Quat::from_rotation_y(hash01(p.seed, 0) * std::f32::consts::TAU),
            [0.23, 0.16, 0.10, 0.0],
            Vec3::new(r * 1.55, 0.035, r * 1.55),
        );
        written += 1;
        // 4 团火焰：外圈 3 团橙红 + 中心 1 团亮黄，随真实时间跳动。
        for i in 0..4u32 {
            let k = 10 + i * 5;
            let outer = i < 3;
            let angle = if outer {
                (i as f32) * std::f32::consts::TAU / 3.0 + hash01(p.seed, k) * 0.7
            } else {
                hash01(p.seed, k) * std::f32::consts::TAU
            };
            let dist = if outer {
                r * (0.45 + 0.20 * hash01(p.seed, k + 1))
            } else {
                r * (0.08 + 0.10 * hash01(p.seed, k + 1))
            };
            let flicker = 0.5
                + 0.5
                    * (elapsed * (7.0 + 3.0 * hash01(p.seed, k + 2))
                        + hash01(p.seed, k + 3) * std::f32::consts::TAU)
                        .sin();
            let height = (0.30 + 0.26 * flicker) * fade * (if outer { 1.0 } else { 1.15 });
            let width =
                (0.28 + 0.16 * hash01(p.seed, k + 4)) * fade * (if outer { 1.0 } else { 0.65 });
            let pos = Vec3::new(
                p.pos.x + angle.cos() * dist,
                p.pos.y + 0.20 + height * 0.55,
                p.pos.z + angle.sin() * dist,
            );
            let c = if outer {
                mix_rgb([1.75, 0.78, 0.16], [0.85, 0.16, 0.02], 1.0 - flicker)
            } else {
                mix_rgb([2.2, 1.45, 0.45], [1.5, 0.62, 0.10], 1.0 - flicker)
            };
            push_instance(
                bytes,
                pos,
                Quat::from_rotation_y(angle + hash01(p.seed, k) * std::f32::consts::TAU),
                [c[0], c[1], c[2], 1.0],
                Vec3::new(width, height, width),
            );
            written += 1;
        }
        // 烟柱：暗色半透明感方块（受光照暗色），缓慢上升。
        let smoke_h = (0.55 + 0.25 * (elapsed * 2.0 + hash01(p.seed, 90)).sin()) * fade;
        push_instance(
            bytes,
            Vec3::new(p.pos.x, p.pos.y + 0.75 + smoke_h * 0.4, p.pos.z),
            Quat::from_rotation_y(elapsed * 0.4 + hash01(p.seed, 91) * std::f32::consts::TAU),
            [0.10, 0.095, 0.09, 0.0],
            Vec3::new(0.38 * fade, smoke_h, 0.38 * fade),
        );
        written += 1;
    }
    written
}

#[allow(clippy::too_many_arguments)]
fn pack_scene_into_lod_inner(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    alpha: f32,
    projectiles: &[ProjectileSnapshot],
    proj_advance: f32,
    explosions: &[ExplosionFx],
    fire_patches: &[FirePatchSnapshot],
    elapsed: f32,
    camera: Option<RenderCamera>,
    lod_counts: &mut [usize; 3],
    bytes: &mut Vec<u8>,
    deaths: &[DeathFx],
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
    let death_instances = death_instance_count(deaths, camera);
    let projectile_instances = projectiles
        .iter()
        .map(|p| match p.kind {
            ProjectileKind::Arrow | ProjectileKind::LongArrow => ARROW_MODEL_PARTS,
            _ => 1,
        })
        .sum::<usize>();
    let reserve_instances = total_unit_instances
        + death_instances
        + projectile_instances
        + explosions.len() * MAX_FX_INSTANCES_PER_EXPLOSION
        + fire_patches.len() * FIRE_PATCH_INSTANCES;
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
    count += pack_death_fx_instances(bytes, deaths, camera);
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
                push_instance(bytes, pos, rot, projectile_color_linear(p.kind), shape);
                count += 1;
            }
        }
    }
    for fx in explosions {
        count += pack_explosion_instances(fx, bytes);
    }
    count += pack_fire_patch_instances(bytes, fire_patches, elapsed);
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
        5 => Vec3::new(0.28, 0.34, 0.28),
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
        pack_scene_into_lod_with_deaths(
            &game.units,
            &game.prev_units,
            alpha,
            &game.projectiles,
            proj_advance,
            &game.explosion_fx,
            &game.fire_patches,
            elapsed,
            &game.death_fx,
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
#[path = "instancing_tests.rs"]
mod tests;

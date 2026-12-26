//! CPU 实例打包、LOD 选择与爆炸/阵亡特效实例生成。

use std::collections::VecDeque;
use std::sync::OnceLock;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use craft_sim::{ProjectileKind, ProjectileSnapshot, UnitArchetype, UnitState};

use crate::game::{DeathFx, ExplosionFx, GameState};
use crate::presentation::UnitSnapshot;
use crate::render::animation::*;
use crate::render::models::*;
use crate::render::profile::{GpuPackTimings, RenderProfile};
use crate::visual_arrows::{VisualArrowStore, arrow_pose_at};

use super::{
    GPU_ARROW_STRIDE, GPU_UNIT_STRIDE, GpuArrowRenderData, GpuUnitRenderData, INSTANCE_STRIDE,
    InstancedRenderData, RenderBackend,
};

/// 箭矢精细/中距/远距 LOD 的实例部件数：
/// 精细 = 木箭杆 + 阶梯金属箭头(2) + 3 片尾羽；中距 = 箭杆 + 合并箭头；远距 = 单盒。
const ARROW_MODEL_PARTS: usize = 6;
const ARROW_MID_MODEL_PARTS: usize = 2;
const ARROW_FAR_MODEL_PARTS: usize = 1;
/// 箭矢 LOD 深度阈值：以单位 LOD 基准深度换算（箭矢本体远小于 1.4m 人物模型）。
const ARROW_LOD0_DEPTH_FACTOR: f32 = 0.45;
const ARROW_LOD1_DEPTH_FACTOR: f32 = 0.67;
/// 箭矢模型整体缩放：箭矢本体缩小，提升高速箭雨的视觉密度与清晰度。
const ARROW_MODEL_SCALE: f32 = 0.62;
const ARROW_LONG_MODEL_SCALE: f32 = 0.72;
/// 箭杆与箭头线性空间配色（自发光，保证战场远距离仍可辨认轮廓）。
const ARROW_SHAFT_COLOR: [f32; 4] = [0.42, 0.18, 0.045, 1.0];
const ARROW_HEAD_COLOR: [f32; 4] = [0.67, 0.75, 0.86, 1.0];

#[derive(Clone, Copy)]
struct ArrowVane {
    unit_offset: Vec3,
    rot: Quat,
}

struct ArrowStatics {
    vanes: [ArrowVane; 3],
    head_rot: Quat,
    /// 与 `projectile_index` 顺序一致的线性自发光颜色表，避免每支箭重复做 sRGB→线性转换。
    colors: [[f32; 4]; 6],
}

fn arrow_statics() -> &'static ArrowStatics {
    static STATICS: OnceLock<ArrowStatics> = OnceLock::new();
    STATICS.get_or_init(|| {
        let vanes = std::array::from_fn(|i| {
            let angle = std::f32::consts::TAU * i as f32 / 3.0;
            let radial = Vec3::new(angle.cos(), angle.sin(), 0.0);
            ArrowVane {
                unit_offset: radial * 0.080 + Vec3::new(0.0, 0.0, -0.315),
                rot: Quat::from_rotation_z(angle),
            }
        });
        let colors = [
            ProjectileKind::Arrow,
            ProjectileKind::Bullet,
            ProjectileKind::Cannonball,
            ProjectileKind::Shell,
            ProjectileKind::LongArrow,
            ProjectileKind::FirePot,
        ]
        .map(projectile_color_linear);
        ArrowStatics {
            vanes,
            head_rot: Quat::from_rotation_z(std::f32::consts::FRAC_PI_4),
            colors,
        }
    })
}

fn arrow_part_count(lod: u8) -> usize {
    match lod {
        0 => ARROW_MODEL_PARTS,
        1 => ARROW_MID_MODEL_PARTS,
        _ => ARROW_FAR_MODEL_PARTS,
    }
}

fn projectile_instance_count(kind: ProjectileKind, lod: u8) -> usize {
    if matches!(kind, ProjectileKind::Arrow | ProjectileKind::LongArrow) {
        arrow_part_count(lod)
    } else {
        1
    }
}

fn arrow_lod_for_depth(depth: f32, cam: RenderCamera) -> u8 {
    if depth <= cam.lod0_depth * ARROW_LOD0_DEPTH_FACTOR {
        0
    } else if depth <= cam.lod1_depth * ARROW_LOD1_DEPTH_FACTOR {
        1
    } else {
        2
    }
}

/// 打包单支箭矢的精细多部件模型（局部 +Z 为飞行方向）：
/// 细木箭杆、菱形截面阶梯收尖的金属箭头、绕箭杆 120° 分布的三片尾羽。
fn pack_arrow_instances<W: InstanceWriter>(
    writer: &mut W,
    pos: Vec3,
    rot: Quat,
    kind: ProjectileKind,
    lod: u8,
    statics: &ArrowStatics,
) -> u32 {
    // 高抛箭仍略长于普通箭矢，但两者整体都比旧版缩小。
    let scale = if matches!(kind, ProjectileKind::LongArrow) {
        ARROW_LONG_MODEL_SCALE
    } else {
        ARROW_MODEL_SCALE
    };
    let fletch_color = statics.colors[projectile_index(kind)];
    if lod == 1 {
        // 中距 LOD：保留箭杆与合并后的箭头，减少 4 个尾羽/箭头分段实例。
        writer.write_instance(
            pos + rot * Vec3::new(0.0, 0.0, -0.04 * scale),
            rot,
            ARROW_SHAFT_COLOR,
            Vec3::new(0.055, 0.055, 0.78 * scale),
        );
        writer.write_instance(
            pos + rot * Vec3::new(0.0, 0.0, 0.36 * scale),
            rot * statics.head_rot,
            ARROW_HEAD_COLOR,
            Vec3::new(0.095, 0.095, 0.28 * scale),
        );
        return ARROW_MID_MODEL_PARTS as u32;
    }
    if lod >= 2 {
        // 远距 LOD：单盒代理，保留兵种色以区分普通箭与高抛箭。
        writer.write_instance(
            pos + rot * Vec3::new(0.0, 0.0, 0.02 * scale),
            rot,
            fletch_color,
            Vec3::new(0.10, 0.10, 0.95 * scale),
        );
        return ARROW_FAR_MODEL_PARTS as u32;
    }
    // 近距精细模型：木箭杆、两段收尖金属箭头、三片尾羽。
    writer.write_instance(
        pos + rot * Vec3::new(0.0, 0.0, -0.04 * scale),
        rot,
        ARROW_SHAFT_COLOR,
        Vec3::new(0.055, 0.055, 0.78 * scale),
    );
    let head_rot = rot * statics.head_rot;
    writer.write_instance(
        pos + rot * Vec3::new(0.0, 0.0, 0.355 * scale),
        head_rot,
        ARROW_HEAD_COLOR,
        Vec3::new(0.095, 0.095, 0.17 * scale),
    );
    writer.write_instance(
        pos + rot * Vec3::new(0.0, 0.0, 0.455 * scale),
        head_rot,
        ARROW_HEAD_COLOR,
        Vec3::new(0.052, 0.052, 0.14 * scale),
    );
    for vane in &statics.vanes {
        writer.write_instance(
            pos + rot * (vane.unit_offset * scale),
            rot * vane.rot,
            fletch_color,
            Vec3::new(0.115 * scale, 0.016, 0.22 * scale),
        );
    }
    ARROW_MODEL_PARTS as u32
}

/// GPU Compute 箭矢展开输入编码：位置/朝向/kind+LOD+输出起始槽位（48 字节）。
#[inline]
fn encode_gpu_arrow(
    dst: &mut [u8],
    pos: Vec3,
    rot: Quat,
    kind: ProjectileKind,
    lod: u8,
    part_offset: u32,
) {
    debug_assert_eq!(dst.len(), GPU_ARROW_STRIDE);
    let kind_tag = u32::from(matches!(kind, ProjectileKind::LongArrow));
    #[repr(C)]
    struct GpuArrowRaw {
        pos_kind: [f32; 4],
        rot: [f32; 4],
        meta: [u32; 4],
    }
    let raw = GpuArrowRaw {
        pos_kind: [pos.x, pos.y, pos.z, 0.0],
        rot: [rot.x, rot.y, rot.z, rot.w],
        meta: [kind_tag, u32::from(lod), part_offset, 0],
    };
    #[cfg(target_endian = "little")]
    {
        debug_assert_eq!(std::mem::size_of::<GpuArrowRaw>(), GPU_ARROW_STRIDE);
        // SAFETY: `GpuArrowRaw` 为 #[repr(C)] 且全部字段已初始化、无填充；
        // 小端平台 f32/u32 原生字节序即 WGSL storage buffer 的小端布局。
        let bytes = unsafe {
            std::slice::from_raw_parts((&raw as *const GpuArrowRaw).cast::<u8>(), GPU_ARROW_STRIDE)
        };
        dst.copy_from_slice(bytes);
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut offset = 0usize;
        for value in raw.pos_kind.into_iter().chain(raw.rot) {
            dst[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            offset += 4;
        }
        for value in raw.meta {
            dst[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            offset += 4;
        }
    }
}

/// 主线程只做视锥剔除与 LOD 分级，输出紧凑箭矢描述交由 GPU compute 展开部件实例。
#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_gpu_arrows_into(
    arrows: &VisualArrowStore,
    tick_count: u64,
    tick_dt: f32,
    interp_time: f32,
    camera: Option<RenderCamera>,
    base_output_slot: u32,
    out: &mut Vec<u8>,
) -> (u32, u32) {
    out.clear();
    if arrows.is_empty() {
        return (0, 0);
    }
    out.reserve(arrows.len().min(65_536) * GPU_ARROW_STRIDE);
    let mut arrow_count = 0u32;
    let mut arrow_parts = 0u32;
    let mut cursor = base_output_slot;
    for arrow in arrows.iter() {
        let Some((pos, velocity)) = arrow_pose_at(arrow, tick_count, tick_dt, interp_time) else {
            continue;
        };
        let lod = match camera {
            Some(cam) => {
                let Some(depth) = cam.visible_depth(pos) else {
                    continue;
                };
                arrow_lod_for_depth(depth, cam)
            }
            None => 0,
        };
        let dir = velocity.normalize_or_zero();
        let rot = if dir.length_squared() > 0.0 {
            Quat::from_rotation_arc(Vec3::Z, dir)
        } else {
            Quat::IDENTITY
        };
        let part_count = arrow_part_count(lod) as u32;
        let mut raw = [0u8; GPU_ARROW_STRIDE];
        encode_gpu_arrow(&mut raw, pos, rot, arrow.kind, lod, cursor);
        out.extend_from_slice(&raw);
        arrow_count += 1;
        arrow_parts += part_count;
        cursor = cursor.saturating_add(part_count);
    }
    (arrow_count, arrow_parts)
}

/// 回退实例化路径（`CRAFT_RENDER=gpu`）的视觉箭矢 CPU 打包，直接追加到现有实例字节后。
fn pack_visual_arrow_instances_cpu(
    arrows: &VisualArrowStore,
    tick_count: u64,
    tick_dt: f32,
    interp_time: f32,
    camera: Option<RenderCamera>,
    bytes: &mut Vec<u8>,
) -> u32 {
    if arrows.is_empty() {
        return 0;
    }
    let statics = arrow_statics();
    let mut count = 0u32;
    for arrow in arrows.iter() {
        let Some((pos, velocity)) = arrow_pose_at(arrow, tick_count, tick_dt, interp_time) else {
            continue;
        };
        let lod = match camera {
            Some(cam) => {
                let Some(depth) = cam.visible_depth(pos) else {
                    continue;
                };
                arrow_lod_for_depth(depth, cam)
            }
            None => 0,
        };
        let dir = velocity.normalize_or_zero();
        let rot = if dir.length_squared() > 0.0 {
            Quat::from_rotation_arc(Vec3::Z, dir)
        } else {
            Quat::IDENTITY
        };
        let mut writer = VecWriter { bytes };
        count += pack_arrow_instances(&mut writer, pos, rot, arrow.kind, lod, statics);
    }
    count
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
    #[inline]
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
pub(crate) struct VisibleUnit {
    depth: f32,
    id: u32,
    idx: u32,
    lod: u8,
}

#[derive(Default)]
pub(crate) struct PackGpuScratch {
    visible: Vec<VisibleUnit>,
    order: Vec<u32>,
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
    explosions: &VecDeque<ExplosionFx>,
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
    explosions: &VecDeque<ExplosionFx>,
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
        &VecDeque::new(),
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
    explosions: &VecDeque<ExplosionFx>,
    elapsed: f32,
    deaths: &VecDeque<DeathFx>,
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

fn death_instance_count(deaths: &VecDeque<DeathFx>, camera: Option<RenderCamera>) -> usize {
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
    deaths: &VecDeque<DeathFx>,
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

#[derive(Clone, Copy)]
struct ProjectilePackJob {
    index: u32,
    lod: u8,
}

/// 可见投射物筛选 + 箭矢 LOD 分级。单位已按相机视锥剔除；投射物此前未剔除，
/// 宽地图/近景时会把大量屏幕外箭矢重复打包上传。
fn build_projectile_jobs(
    projectiles: &[ProjectileSnapshot],
    advance: f32,
    camera: Option<RenderCamera>,
) -> Vec<ProjectilePackJob> {
    let mut jobs = Vec::new();
    for (index, p) in projectiles.iter().enumerate() {
        let pos = p.pos + p.velocity * advance;
        let is_arrow = matches!(p.kind, ProjectileKind::Arrow | ProjectileKind::LongArrow);
        let lod = match camera {
            Some(cam) => {
                let Some(depth) = cam.visible_depth(pos) else {
                    continue;
                };
                if is_arrow {
                    arrow_lod_for_depth(depth, cam)
                } else {
                    0
                }
            }
            None => 0,
        };
        jobs.push(ProjectilePackJob {
            index: index as u32,
            lod,
        });
    }
    jobs
}

fn pack_projectile_job<W: InstanceWriter>(
    writer: &mut W,
    p: &ProjectileSnapshot,
    advance: f32,
    lod: u8,
    statics: &ArrowStatics,
) -> u32 {
    let dir = p.velocity.normalize_or_zero();
    let rot = if dir.length_squared() > 0.0 {
        Quat::from_rotation_arc(Vec3::Z, dir)
    } else {
        Quat::IDENTITY
    };
    let pos = p.pos + p.velocity * advance;
    match p.kind {
        ProjectileKind::Arrow | ProjectileKind::LongArrow => {
            pack_arrow_instances(writer, pos, rot, p.kind, lod, statics)
        }
        _ => {
            let idx = projectile_index(p.kind);
            writer.write_instance(pos, rot, statics.colors[idx], projectile_shape(idx));
            1
        }
    }
}

fn pack_projectile_jobs_serial(
    jobs: &[ProjectilePackJob],
    projectiles: &[ProjectileSnapshot],
    advance: f32,
    statics: &ArrowStatics,
    out: &mut [u8],
) -> u32 {
    let expected_bytes = out.len();
    let mut writer = SliceWriter {
        buf: out,
        offset: 0,
    };
    for job in jobs {
        let p = &projectiles[job.index as usize];
        let _ = pack_projectile_job(&mut writer, p, advance, job.lod, statics);
    }
    debug_assert_eq!(writer.offset, expected_bytes, "投射物实例写入超出预估范围");
    (writer.offset / INSTANCE_STRIDE) as u32
}

/// 可见箭矢实例数达到阈值后按固定块并行写入切片，字节顺序与串行完全一致。
const PARALLEL_PROJECTILE_PACK_MIN_INSTANCES: usize = 32_000;

fn pack_projectile_jobs_parallel(
    jobs: &[ProjectilePackJob],
    projectiles: &[ProjectileSnapshot],
    advance: f32,
    statics: &ArrowStatics,
    out: &mut [u8],
    threads: usize,
) -> u32 {
    if jobs.is_empty() {
        return 0;
    }
    let target_chunks = (threads * 4).max(1);
    let chunk_size = jobs.len().div_ceil(target_chunks).max(256);
    let chunk_count = jobs.len().div_ceil(chunk_size);
    let mut metas: Vec<(usize, usize, usize)> = Vec::with_capacity(chunk_count);
    let mut byte_cursor = 0usize;
    for ci in 0..chunk_count {
        let start = ci * chunk_size;
        let end = ((ci + 1) * chunk_size).min(jobs.len());
        let mut instances = 0usize;
        for job in &jobs[start..end] {
            instances += projectile_instance_count(projectiles[job.index as usize].kind, job.lod);
        }
        let len = instances * INSTANCE_STRIDE;
        metas.push((start, end, len));
        byte_cursor += len;
    }
    let total_bytes = out.len();
    debug_assert_eq!(byte_cursor, total_bytes, "并行投射物分块字节总数与预估不一致");
    let mut slices: Vec<std::sync::Mutex<&mut [u8]>> = Vec::with_capacity(chunk_count);
    let mut rest = out;
    for &(_, _, len) in &metas {
        let (head, tail) = rest.split_at_mut(len);
        slices.push(std::sync::Mutex::new(head));
        rest = tail;
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(chunk_count) {
            let next = &next;
            let metas = &metas;
            let slices = &slices;
            scope.spawn(move || {
                loop {
                    let ci = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if ci >= chunk_count {
                        break;
                    }
                    let (start, end, expected_len) = metas[ci];
                    let mut guard = slices[ci].lock().unwrap_or_else(|p| p.into_inner());
                    let mut writer = SliceWriter {
                        buf: &mut guard[..],
                        offset: 0,
                    };
                    for job in &jobs[start..end] {
                        let p = &projectiles[job.index as usize];
                        let _ = pack_projectile_job(&mut writer, p, advance, job.lod, statics);
                    }
                    debug_assert_eq!(writer.offset, expected_len, "并行投射物分块字节数不一致");
                }
            });
        }
    });
    (total_bytes / INSTANCE_STRIDE) as u32
}

#[allow(clippy::too_many_arguments)]
fn pack_scene_into_lod_inner(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    alpha: f32,
    projectiles: &[ProjectileSnapshot],
    proj_advance: f32,
    explosions: &VecDeque<ExplosionFx>,
    elapsed: f32,
    camera: Option<RenderCamera>,
    lod_counts: &mut [usize; 3],
    bytes: &mut Vec<u8>,
    deaths: &VecDeque<DeathFx>,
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
            let mut order: Vec<u32> = Vec::new();
            let full_depth_cut = LodCut::Key(LodKey {
                depth: cam.lod0_depth,
                id: u32::MAX,
            });
            let mid_depth_cut = LodCut::Key(LodKey {
                depth: cam.lod1_depth,
                id: u32::MAX,
            });
            let mut full_quota_cut = LodCut::All;
            let mut mid_quota_cut = LodCut::All;
            let mid_k = l0 + l1;
            if l0 < visible_count || mid_k < visible_count {
                order.extend(0..visible_count as u32);
                if l0 < visible_count {
                    full_quota_cut = lod_cut_for_rank_indices(&mut order, l0, &visible);
                }
                if mid_k < visible_count {
                    mid_quota_cut = lod_cut_for_rank_indices(&mut order, mid_k, &visible);
                }
            }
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
    let advance = proj_advance.max(0.0);
    let projectile_jobs = build_projectile_jobs(projectiles, advance, camera);
    let projectile_instances = projectile_jobs
        .iter()
        .map(|job| projectile_instance_count(projectiles[job.index as usize].kind, job.lod))
        .sum::<usize>();
    let unit_bytes = total_unit_instances * INSTANCE_STRIDE;
    let death_instances = death_instance_count(deaths, camera);
    let reserve_instances = total_unit_instances
        + death_instances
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
    count += pack_death_fx_instances(bytes, deaths, camera);
    if !projectile_jobs.is_empty() {
        let projectile_start = bytes.len();
        let projectile_bytes = projectile_instances * INSTANCE_STRIDE;
        bytes.resize(projectile_start + projectile_bytes, 0);
        let statics = arrow_statics();
        let proj_threads = threads_override.unwrap_or_else(pack_thread_count);
        let packed =
            if proj_threads > 1 && projectile_instances >= PARALLEL_PROJECTILE_PACK_MIN_INSTANCES {
                pack_projectile_jobs_parallel(
                    &projectile_jobs,
                    projectiles,
                    advance,
                    statics,
                    &mut bytes[projectile_start..],
                    proj_threads,
                )
            } else {
                pack_projectile_jobs_serial(
                    &projectile_jobs,
                    projectiles,
                    advance,
                    statics,
                    &mut bytes[projectile_start..],
                )
            };
        debug_assert_eq!(packed as usize, projectile_instances);
        count += packed;
    }
    for fx in explosions {
        count += pack_explosion_instances(fx, bytes);
    }
    count
}

/// 把枚举 archetype 映射为 GPU compute shader 使用的稳定编号（顺序与 kernel 声明一致）。
fn archetype_tag(archetype: UnitArchetype) -> u32 {
    match archetype {
        UnitArchetype::InfantrySword => 0,
        UnitArchetype::InfantrySpear => 1,
        UnitArchetype::Cavalry => 2,
        UnitArchetype::Artillery => 3,
        UnitArchetype::RangedBow => 4,
        UnitArchetype::RangedHighArc => 5,
        UnitArchetype::InfantryGreatsword => 6,
        UnitArchetype::MountedArcher => 7,
        UnitArchetype::FirePotThrower => 8,
    }
}

#[cfg(not(target_endian = "little"))]
#[inline]
fn push_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(not(target_endian = "little"))]
#[inline]
fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// GPU Compute 展开路径的 CPU 侧紧凑打包：
/// 仅做视锥剔除/LOD 分级与每单位姿态计算，输出 80B/单位的 `GpuUnit` 记录，
/// 部件展开与最终 64B 实例生成交给 GPU compute shader。
#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_gpu_units_into(
    units: &[UnitSnapshot],
    prev_units: &[UnitSnapshot],
    camera: Option<RenderCamera>,
    out: &mut Vec<u8>,
    lod_counts: &mut [usize; 3],
    scratch: &mut PackGpuScratch,
    timings: Option<&mut GpuPackTimings>,
) -> (u32, u32) {
    let profiling = timings.is_some();
    let t0 = profiling.then(std::time::Instant::now);
    lod_counts[0] = 0;
    lod_counts[1] = 0;
    lod_counts[2] = 0;
    let visible = &mut scratch.visible;
    visible.clear();
    let mut near0_count = 0usize;
    let mut near1_count = 0usize;
    match camera {
        Some(cam) => {
            for (idx, s) in units.iter().enumerate() {
                if s.state == UnitState::Dead {
                    continue;
                }
                let Some(depth) = cam.visible_depth(s.pos) else {
                    continue;
                };
                if depth <= cam.lod0_depth {
                    near0_count += 1;
                }
                if depth <= cam.lod1_depth {
                    near1_count += 1;
                }
                visible.push(VisibleUnit {
                    depth,
                    id: s.id.0,
                    idx: idx as u32,
                    lod: 0,
                });
            }
        }
        None => {
            for (idx, s) in units.iter().enumerate() {
                if s.state == UnitState::Dead {
                    continue;
                }
                visible.push(VisibleUnit {
                    depth: 0.0,
                    id: s.id.0,
                    idx: idx as u32,
                    lod: 0,
                });
            }
        }
    }
    let t1 = profiling.then(std::time::Instant::now);
    let (full_cut, mid_cut) = match camera {
        None => (LodCut::All, LodCut::All),
        Some(cam) => {
            let visible_count = visible.len();
            let l0 = RENDER_L0_MAX_UNITS.min(visible_count);
            let l1 = RENDER_L1_MAX_UNITS.min(visible_count - l0);
            let order = &mut scratch.order;
            let full_depth_cut = LodCut::Key(LodKey {
                depth: cam.lod0_depth,
                id: u32::MAX,
            });
            let mid_depth_cut = LodCut::Key(LodKey {
                depth: cam.lod1_depth,
                id: u32::MAX,
            });
            let mut full_quota_cut = LodCut::All;
            let mut mid_quota_cut = LodCut::All;
            let mid_k = l0 + l1;
            // 深度阈值已比数量配额更严格时（阈值内单位数不超过配额），配额切点不影响结果，
            // 跳过临时 order 填充与 quickselect。
            let need_full_quota = near0_count > l0;
            let need_mid_quota = near1_count > mid_k;
            if need_full_quota || need_mid_quota {
                order.clear();
                order.extend(0..visible_count as u32);
                if need_full_quota {
                    full_quota_cut = lod_cut_for_rank_indices(order, l0, visible.as_slice());
                }
                if need_mid_quota {
                    mid_quota_cut = lod_cut_for_rank_indices(order, mid_k, visible.as_slice());
                }
            }
            (
                min_cut(full_depth_cut, full_quota_cut),
                min_cut(mid_depth_cut, mid_quota_cut),
            )
        }
    };
    let t2 = profiling.then(std::time::Instant::now);
    out.clear();
    out.reserve(visible.len() * GPU_UNIT_STRIDE);
    let mut unit_parts = 0u32;
    let mut prev_ptr = 0usize;
    for v in visible.iter() {
        let key = v.key();
        let lod = if full_cut.allows(key) {
            0u8
        } else if mid_cut.allows(key) {
            1
        } else {
            2
        };
        lod_counts[lod as usize] += 1;
        let s = &units[v.idx as usize];
        let part_offset = unit_parts;
        unit_parts += unit_instance_count_for_kind(s.kind, lod as usize) as u32;
        while prev_ptr < prev_units.len() && prev_units[prev_ptr].id.0 < s.id.0 {
            prev_ptr += 1;
        }
        let prev = prev_units
            .get(prev_ptr)
            .filter(|p| p.id == s.id && p.state != UnitState::Dead);
        let prev = prev.unwrap_or(s);
        let aim_pitch = if s.aim_pitch.is_finite() {
            s.aim_pitch.clamp(-0.6, 1.05)
        } else {
            0.0
        };
        let moving = matches!(s.state, UnitState::Moving | UnitState::Routing);
        let attack_valid = s.attack_elapsed.is_finite() && s.attack_elapsed >= 0.0;
        let def = s.kind.def();
        let flags = archetype_tag(def.archetype)
            | ((s.weapon_mode.tag() as u32) << 4)
            | ((attack_valid as u32) << 5)
            | ((moving as u32) << 6)
            | ((def.can_charge as u32) << 7);
        // 5 × vec4 布局，见 unit_expand.wesl 的 GpuUnit；姿态/动画由 GPU 计算。
        #[repr(C)]
        struct GpuUnitRaw {
            floats: [f32; 16],
            ints: [u32; 4],
        }
        let raw = GpuUnitRaw {
            floats: [
                s.pos.x,
                s.pos.y,
                s.pos.z,
                s.yaw,
                prev.pos.x,
                prev.pos.y,
                prev.pos.z,
                prev.yaw,
                s.attack_elapsed,
                s.charge,
                s.spin_progress,
                aim_pitch,
                s.weapon_swap_progress,
                part_offset as f32,
                0.0,
                0.0,
            ],
            ints: [
                s.kind.index() as u32,
                s.id.0,
                s.team.0.min(1) as u32 | ((lod as u32) << 8),
                flags,
            ],
        };
        #[cfg(target_endian = "little")]
        {
            debug_assert_eq!(std::mem::size_of::<GpuUnitRaw>(), GPU_UNIT_STRIDE);
            // SAFETY: `GpuUnitRaw` 为 #[repr(C)] 且全部字段已初始化、无填充；
            // 小端平台 f32/u32 原生字节序即 WGSL storage buffer 的小端布局。
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&raw as *const GpuUnitRaw).cast::<u8>(),
                    GPU_UNIT_STRIDE,
                )
            };
            out.extend_from_slice(bytes);
        }
        #[cfg(not(target_endian = "little"))]
        {
            for value in raw.floats {
                push_f32(out, value);
            }
            for value in raw.ints {
                push_u32(out, value);
            }
        }
    }
    if let Some(out_timings) = timings {
        let t3 = std::time::Instant::now();
        if let (Some(t0), Some(t1), Some(t2)) = (t0, t1, t2) {
            out_timings.visibility_ms = (t1 - t0).as_secs_f64() * 1000.0;
            out_timings.lod_ms = (t2 - t1).as_secs_f64() * 1000.0;
            out_timings.encode_ms = (t3 - t2).as_secs_f64() * 1000.0;
        }
    }
    (visible.len() as u32, unit_parts)
}

/// 纯函数实例打包（无插值版本，保留给单元测试与静态快照工具）。
#[cfg(test)]
pub fn pack_instances_into(
    units: &[UnitSnapshot],
    projectiles: &[ProjectileSnapshot],
    explosions: &VecDeque<ExplosionFx>,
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
#[allow(clippy::too_many_arguments)]
pub fn pack_instances(
    backend: Res<RenderBackend>,
    game: Res<GameState>,
    camera: Res<crate::camera::RtsCamera>,
    windows: Query<&Window, With<PrimaryWindow>>,
    time: Res<Time>,
    profile: Res<RenderProfile>,
    mut data: ResMut<InstancedRenderData>,
    mut gpu_units: ResMut<GpuUnitRenderData>,
    mut gpu_arrows: ResMut<GpuArrowRenderData>,
    mut fire: ResMut<crate::render::fire_fx::FireFxRenderData>,
) {
    if *backend == RenderBackend::CpuFallback {
        data.count = 0;
        gpu_units.unit_count = 0;
        gpu_units.unit_part_count = 0;
        gpu_arrows.arrow_count = 0;
        gpu_arrows.arrow_part_count = 0;
        fire.count = 0;
        return;
    }
    let profile_enabled = profile.enabled();
    let mut pack_timings = GpuPackTimings::default();
    let mut extras_ms = 0.0_f64;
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
    if *backend == RenderBackend::GpuCompute {
        let mut counts = [0usize; 3];
        let (unit_count, unit_part_count) = {
            let (target, scratch) = gpu_units.writable_spare_with_scratch();
            pack_gpu_units_into(
                &game.units,
                &game.prev_units,
                Some(render_camera),
                target,
                &mut counts,
                scratch,
                profile_enabled.then_some(&mut pack_timings),
            )
        };
        gpu_units.swap_buffers();
        gpu_units.unit_count = unit_count;
        gpu_units.unit_part_count = unit_part_count;
        gpu_units.alpha = alpha.clamp(0.0, 1.0);
        gpu_units.elapsed = elapsed;
        let extras_start = profile_enabled.then(std::time::Instant::now);
        let mut extra_counts = [0usize; 3];
        let extra_count = {
            let target = data.writable_spare();
            pack_scene_into_lod_with_deaths(
                &[],
                &[],
                alpha,
                &game.projectiles,
                proj_advance,
                &game.explosion_fx,
                elapsed,
                &game.death_fx,
                Some(render_camera),
                &mut extra_counts,
                target,
            )
        };
        extras_ms = extras_start
            .map(|t| t.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let arrow_start = profile_enabled.then(std::time::Instant::now);
        let (arrow_count, arrow_part_count) = {
            let target = gpu_arrows.writable_spare();
            pack_gpu_arrows_into(
                &game.visual_arrows,
                game.tick_count,
                tick_dt,
                proj_advance,
                Some(render_camera),
                extra_count + unit_part_count,
                target,
            )
        };
        gpu_arrows.swap_buffers();
        gpu_arrows.arrow_count = arrow_count;
        gpu_arrows.arrow_part_count = arrow_part_count;
        gpu_arrows.pack_ms = arrow_start
            .map(|t| t.elapsed().as_secs_f32() * 1000.0)
            .unwrap_or(0.0);
        extras_ms += arrow_start
            .map(|t| t.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        data.swap_buffers();
        data.count = extra_count + unit_part_count + arrow_part_count;
        data.lod_counts = counts;
    } else {
        let mut counts = [0usize; 3];
        let count = {
            let target = data.writable_spare();
            let count = pack_scene_into_lod_with_deaths(
                &game.units,
                &game.prev_units,
                alpha,
                &game.projectiles,
                proj_advance,
                &game.explosion_fx,
                elapsed,
                &game.death_fx,
                Some(render_camera),
                &mut counts,
                target,
            );
            count
                + pack_visual_arrow_instances_cpu(
                    &game.visual_arrows,
                    game.tick_count,
                    tick_dt,
                    proj_advance,
                    Some(render_camera),
                    target,
                )
        };
        data.swap_buffers();
        data.count = count;
        data.lod_counts = counts;
    }
    data.pack_ms = start.elapsed().as_secs_f32() * 1000.0;
    // 火场/灼烧只打包轻量元数据，卡片展开、噪声与摆动全部交给 GPU。
    let rotation = transform.rotation;
    let camera_right = rotation * Vec3::X;
    let camera_up = rotation * Vec3::Y;
    let fire_start = profile_enabled.then(std::time::Instant::now);
    crate::render::fire_fx::pack_fire_fx(
        &game.fire_patches,
        &game.burning_units,
        elapsed,
        camera_right,
        camera_up,
        &mut fire,
    );
    if profile_enabled {
        let fire_ms = fire_start
            .map(|t| t.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        profile.record_main(pack_timings, extras_ms, fire_ms);
    }
}

#[cfg(test)]
#[path = "../instancing_tests.rs"]
mod tests;

//! 火场与灼烧 GPU 特效管线（#43 视觉升级）：
//! - 主世界每帧只打包轻量元数据：每个火场集群 2 条 32 字节（焦痕/地面火焰群），
//!   每个灼烧单位 1 条；不再按每团火焰/每块焦痕打包立方体实例。
//! - 顶点着色器在 GPU 端把火场展开为 24 团随机位置/大小/分时明灭的小像素火舌 + 2 颗余烬
//!   （灼烧单位 5 小火焰 + 1 余烬），片元采用像素网格硬边色带与 12fps 阶梯时间量化；
//!   焦痕按世界尺寸像素化、抬高 0.18m 并配合深度偏移避免地面深度条纹；不渲染烟柱。
//! - 独立透明渲染通道（预乘 alpha、深度测试不写深度），单次 instanced draw。

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use bevy::camera::{MainPassResolutionOverride, Viewport};
use bevy::core_pipeline::core_3d::{CORE_3D_DEPTH_FORMAT, main_opaque_pass_3d, main_transparent_pass_3d};
use bevy::core_pipeline::{Core3d, Core3dSystems};
use bevy::prelude::*;
use bevy::render::camera::ExtractedCamera;
use bevy::render::render_resource::{
    BindGroup, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor, BindGroupLayoutEntries,
    binding_types::{storage_buffer_read_only_sized, uniform_buffer_sized},
    BlendComponent, BlendFactor, BlendOperation, BlendState, Buffer, BufferDescriptor, BufferUsages,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, CompareFunction, DepthBiasState,
    DepthStencilState, FragmentState, MultisampleState, PipelineCache, PrimitiveState,
    PrimitiveTopology, RenderPassDescriptor, RenderPipelineDescriptor, ShaderStages,
    StencilFaceState, StencilState, StoreOp, TextureFormat, VertexState,
};
use bevy::render::renderer::{RenderContext, RenderDevice, RenderQueue, ViewQuery};
use bevy::render::view::{ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget};
use bevy::render::{Extract, ExtractSchedule, Render, RenderApp, RenderSystems};
use bevy::shader::Shader;

use craft_core::Vec3;
use craft_sim::{FirePatchSnapshot, UnitKind};

use crate::presentation::UnitSnapshot;

use super::instancing::{draw_gpu_expanded_units, draw_instanced_units};

/// 单条火场/灼烧元数据实例字节数：2 × vec4<f32>（位置+半径、种子/寿命/类型）。
pub const FIRE_FX_STRIDE: usize = 32;
/// 每实例最大卡片数：地面火场 24 小火焰 + 2 余烬（焦痕 decal 仅用第 1 张，单位灼烧用前 6 张）。
pub const FIRE_FX_MAX_CARDS: u32 = 26;
/// 每卡片 2 个三角形 = 6 顶点。
pub const FIRE_FX_VERTEX_COUNT: u32 = FIRE_FX_MAX_CARDS * 6;
/// 同时渲染的灼烧单位上限（火焰动画在 GPU 展开，元数据上限保护极端场景）。
pub(crate) const MAX_BURN_SPRITES: usize = 4096;
/// 视图 uniform：mat4 + 3 × vec4。
const FIRE_VIEW_UNIFORM_SIZE: u64 = 112;

#[derive(Resource)]
pub struct FireFxRenderData {
    /// 本帧打包完成的实例元数据（Extract 直接克隆 Arc）。
    pub bytes: Arc<Vec<u8>>,
    spare: Arc<Vec<u8>>,
    pub count: u32,
    pub time: f32,
    pub camera_right: Vec3,
    pub camera_up: Vec3,
}

impl Default for FireFxRenderData {
    fn default() -> Self {
        Self {
            bytes: Arc::new(Vec::new()),
            spare: Arc::new(Vec::new()),
            count: 0,
            time: 0.0,
            camera_right: Vec3::X,
            camera_up: Vec3::Y,
        }
    }
}

impl FireFxRenderData {
    fn writable_spare(&mut self) -> &mut Vec<u8> {
        Arc::make_mut(&mut self.spare)
    }

    fn swap_buffers(&mut self) {
        std::mem::swap(&mut self.bytes, &mut self.spare);
    }
}

fn encode_fire_instance(
    dst: &mut Vec<u8>,
    pos: Vec3,
    radius: f32,
    seed: f32,
    life: f32,
    kind: f32,
) {
    let values = [
        pos.x,
        pos.y,
        pos.z,
        radius,
        seed,
        life.clamp(0.0, 1.0),
        kind,
        0.0,
    ];
    for v in values {
        dst.extend_from_slice(&v.to_le_bytes());
    }
}

/// 把活跃火场与灼烧单位打包为轻量元数据实例；具体像素火舌与余烬动画由 GPU 展开与驱动。
/// `burning_units` 由 `GameState` 在模拟快照更新时预过滤，避免渲染帧扫描全部单位。
pub fn pack_fire_fx(
    patches: &[FirePatchSnapshot],
    burning_units: &[UnitSnapshot],
    elapsed: f32,
    camera_right: Vec3,
    camera_up: Vec3,
    data: &mut FireFxRenderData,
) {
    data.time = elapsed;
    data.camera_right = camera_right;
    data.camera_up = camera_up;
    let dst = data.writable_spare();
    dst.clear();
    dst.reserve(
        patches.len() * 2 * FIRE_FX_STRIDE
            + burning_units
                .iter()
                .take(MAX_BURN_SPRITES)
                .count()
                * FIRE_FX_STRIDE,
    );
    // 视觉合并：同一点被多枚火油罐重叠覆盖时，合并为一个更完整的火场集群，
    // 避免多份焦痕/火焰/烟柱在同一位置叠加成一团过曝的色块（模拟层语义不变）。
    struct VisualCluster {
        x: f32,
        y: f32,
        z: f32,
        radius: f32,
        remaining: f32,
        seed: u32,
        count: u32,
    }
    let mut clusters: Vec<VisualCluster> = Vec::new();
    for p in patches {
        let remaining = if p.remaining.is_finite() {
            p.remaining
        } else {
            0.0
        };
        let radius = p.radius.max(0.1);
        let mut merged = false;
        for c in clusters.iter_mut() {
            let dx = c.x - p.pos.x;
            let dz = c.z - p.pos.z;
            let merge_radius = c.radius * 0.72;
            if dx * dx + dz * dz <= merge_radius * merge_radius {
                let n = c.count as f32;
                c.x = (c.x * n + p.pos.x) / (n + 1.0);
                c.y = (c.y * n + p.pos.y) / (n + 1.0);
                c.z = (c.z * n + p.pos.z) / (n + 1.0);
                c.radius = (c.radius.max(radius) + 0.14).min(4.4);
                c.remaining = c.remaining.max(remaining);
                c.count += 1;
                merged = true;
                break;
            }
        }
        if !merged {
            clusters.push(VisualCluster {
                x: p.pos.x,
                y: p.pos.y,
                z: p.pos.z,
                radius,
                remaining,
                seed: p.seed,
                count: 1,
            });
        }
    }
    let mut count = 0u32;
    for c in &clusters {
        let life = (c.remaining / 4.0).clamp(0.0, 1.0);
        let seed = c.seed as f32 + 1.0;
        let pos = Vec3::new(c.x, c.y, c.z);
        // 焦痕 decal + 地面火焰群：每火场集群 2 条元数据；
        // 焦痕在 GPU 端按世界尺寸像素化并抬高避让地面，不生成烟柱。
        encode_fire_instance(dst, pos, c.radius, seed, life, 0.0);
        encode_fire_instance(dst, pos, c.radius, seed, life, 1.0);
        count += 2;
    }
    let mut burning = 0usize;
    for s in burning_units {
        if s.burn_ratio <= 0.0 || burning >= MAX_BURN_SPRITES {
            continue;
        }
        let radius = match s.kind {
            UnitKind::Cavalry | UnitKind::HorseArcher => 0.52,
            UnitKind::RoseKnight => 0.46,
            _ => 0.34,
        };
        let seed = s.id.0 as f32 * 0.37 + 1.0;
        let base = Vec3::new(s.pos.x, s.pos.y + 0.02, s.pos.z);
        encode_fire_instance(dst, base, radius, seed, s.burn_ratio, 3.0);
        count += 1;
        burning += 1;
    }
    data.count = count;
    data.swap_buffers();
}

// ---------------------------------------------------------------------------
// 渲染世界
// ---------------------------------------------------------------------------

#[derive(Resource)]
pub(crate) struct FireFxAssets {
    shader: Option<Handle<Shader>>,
}

impl FromWorld for FireFxAssets {
    fn from_world(world: &mut World) -> Self {
        let asset_server = world.resource::<AssetServer>();
        let shader = asset_server.add(Shader::from_wesl(
            include_str!("fire_fx.wesl"),
            "fire_fx.wesl",
        ));
        Self {
            shader: Some(shader),
        }
    }
}

#[derive(Resource, Default)]
struct ExtractedFireFx {
    bytes: Arc<Vec<u8>>,
    count: u32,
    time: f32,
    camera_right: Vec3,
    camera_up: Vec3,
    shader: Option<Handle<Shader>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FirePipelineKey {
    format: TextureFormat,
    samples: u32,
}

#[derive(Resource, Default)]
struct FireFxPipelines {
    cache: HashMap<FirePipelineKey, CachedRenderPipelineId>,
}

struct PreparedFireView {
    uniform_buffer: Buffer,
    bind_group: BindGroup,
    pipeline: CachedRenderPipelineId,
    count: u32,
    buffer_generation: u64,
}

#[derive(Resource, Default)]
struct FireFxGpu {
    buffer: Option<Buffer>,
    capacity: u32,
    buffer_generation: u64,
    layout: Option<BindGroupLayout>,
    views: HashMap<Entity, PreparedFireView>,
}

fn layout_descriptor() -> BindGroupLayoutDescriptor {
    let entries = BindGroupLayoutEntries::<2>::sequential(
        ShaderStages::VERTEX_FRAGMENT,
        (
            uniform_buffer_sized(false, NonZeroU64::new(FIRE_VIEW_UNIFORM_SIZE)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(FIRE_FX_STRIDE as u64)),
        ),
    );
    BindGroupLayoutDescriptor::new("fire_fx_layout", &entries)
}

fn pipeline_descriptor(shader: Handle<Shader>, key: FirePipelineKey) -> RenderPipelineDescriptor {
    let layout = layout_descriptor();
    let blend = Some(BlendState {
        color: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
        alpha: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
    });
    RenderPipelineDescriptor {
        label: Some("fire_fx_pipeline".into()),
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
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: bevy::render::render_resource::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(DepthStencilState {
            format: CORE_3D_DEPTH_FORMAT,
            depth_write_enabled: Some(false),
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
                blend,
                write_mask: ColorWrites::ALL,
            })],
            constants: Vec::new(),
        }),
        zero_initialize_workgroup_memory: false,
    }
}

fn extract_fire_fx(
    mut extracted: ResMut<ExtractedFireFx>,
    data: Extract<Res<FireFxRenderData>>,
    assets: Extract<Option<Res<FireFxAssets>>>,
) {
    extracted.bytes = data.bytes.clone();
    extracted.count = data.count;
    extracted.time = data.time;
    extracted.camera_right = data.camera_right;
    extracted.camera_up = data.camera_up;
    extracted.shader = assets.as_ref().and_then(|a| a.shader.clone());
}

fn fire_view_uniform_bytes(
    clip_from_world: &Mat4,
    right: Vec3,
    up: Vec3,
    time: f32,
) -> [u8; FIRE_VIEW_UNIFORM_SIZE as usize] {
    let mut values = [0.0f32; 28];
    values[..16].copy_from_slice(&clip_from_world.to_cols_array());
    values[16] = right.x;
    values[17] = right.y;
    values[18] = right.z;
    values[19] = 0.0;
    values[20] = up.x;
    values[21] = up.y;
    values[22] = up.z;
    values[23] = 0.0;
    values[24] = time;
    // values[25..28] 预留
    let mut bytes = [0u8; FIRE_VIEW_UNIFORM_SIZE as usize];
    for (i, v) in values.iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    bytes
}

#[allow(clippy::too_many_arguments)]
fn prepare_fire_fx(
    mut gpu: ResMut<FireFxGpu>,
    mut pipelines: ResMut<FireFxPipelines>,
    data: Res<ExtractedFireFx>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
    pipeline_cache: Res<PipelineCache>,
    views: Query<(Entity, &ExtractedView, &ExtractedCamera, Option<&Msaa>)>,
) {
    let Some(shader) = data.shader.clone() else {
        return;
    };
    let valid_count = data
        .count
        .min((data.bytes.len() / FIRE_FX_STRIDE) as u32);
    if gpu.layout.is_none() {
        gpu.layout = Some(pipeline_cache.get_bind_group_layout(&layout_descriptor()));
    }
    let layout = gpu.layout.as_ref().expect("layout initialized").clone();

    let needed = valid_count.max(1);
    if gpu.buffer.is_none() || gpu.capacity < needed {
        let capacity = needed.next_power_of_two().max(256);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("fire_fx_instances"),
            size: capacity as u64 * FIRE_FX_STRIDE as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.buffer = Some(buffer);
        gpu.capacity = capacity;
        gpu.buffer_generation = gpu.buffer_generation.wrapping_add(1);
    }
    let instance_buffer = gpu.buffer.as_ref().expect("buffer initialized").clone();
    if valid_count > 0 {
        let used = valid_count as usize * FIRE_FX_STRIDE;
        queue.write_buffer(&instance_buffer, 0, &data.bytes[..used]);
    }

    let mut seen: Vec<Entity> = Vec::with_capacity(views.iter().len());
    for (entity, view, _camera, msaa) in views.iter() {
        seen.push(entity);
        let key = FirePipelineKey {
            format: view.target_format,
            samples: msaa.map(|m| m.samples()).unwrap_or(4),
        };
        let pipeline_id = match pipelines.cache.get(&key) {
            Some(id) => *id,
            None => {
                let id = pipeline_cache
                    .queue_render_pipeline(pipeline_descriptor(shader.clone(), key));
                pipelines.cache.insert(key, id);
                id
            }
        };
        let clip_from_world = view.clip_from_world.unwrap_or_else(|| {
            view.clip_from_view * view.world_from_view.to_matrix().inverse()
        });
        let uniform = fire_view_uniform_bytes(
            &clip_from_world,
            data.camera_right,
            data.camera_up,
            data.time,
        );
        let uniform_buffer = match gpu.views.get(&entity) {
            Some(prev) => prev.uniform_buffer.clone(),
            None => device.create_buffer(&BufferDescriptor {
                label: Some("fire_fx_view_uniform"),
                size: FIRE_VIEW_UNIFORM_SIZE,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        };
        queue.write_buffer(&uniform_buffer, 0, &uniform);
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
                device.create_bind_group("fire_fx_bind_group", &layout, &entries)
            }
        };
        let buffer_generation = gpu.buffer_generation;
        gpu.views.insert(
            entity,
            PreparedFireView {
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

fn draw_fire_fx(
    view: ViewQuery<(
        &ExtractedCamera,
        &ExtractedView,
        &ViewTarget,
        &ViewDepthStencilTexture,
        Option<&MainPassResolutionOverride>,
    )>,
    gpu: Res<FireFxGpu>,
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
        label: Some("fire_fx_pass"),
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
    pass.draw(0..FIRE_FX_VERTEX_COUNT, 0..prepared.count);
}

/// 由 `InstancedRenderPlugin` 调用，注册主世界资源与渲染子系统。
pub(crate) fn register_fire_fx(app: &mut App) {
    app.init_resource::<FireFxRenderData>();
    if !app.world().contains_resource::<FireFxAssets>() {
        let assets = FireFxAssets::from_world(app.world_mut());
        app.insert_resource(assets);
    }
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        render_app
            .init_resource::<ExtractedFireFx>()
            .init_resource::<FireFxPipelines>()
            .init_resource::<FireFxGpu>()
            .add_systems(ExtractSchedule, extract_fire_fx)
            .add_systems(
                Render,
                prepare_fire_fx.in_set(RenderSystems::PrepareBindGroups),
            )
            .add_systems(
                Core3d,
                draw_fire_fx
                    .in_set(Core3dSystems::MainPass)
                    .after(main_opaque_pass_3d)
                    .after(draw_instanced_units)
                    .after(draw_gpu_expanded_units)
                    .before(main_transparent_pass_3d),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::{TeamId, UnitId};
    use craft_sim::{UnitState, WeaponMode};

    fn unit(id: u32, x: f32, z: f32, burn_ratio: f32) -> UnitSnapshot {
        UnitSnapshot {
            id: UnitId(id),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(x, 0.0, z),
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Moving,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio,
        }
    }

    #[test]
    fn fire_fx_metadata_is_deterministic_and_counts_cards_on_gpu() {
        let patch = FirePatchSnapshot {
            pos: Vec3::new(4.0, 0.0, 6.0),
            radius: 2.8,
            remaining: 2.5,
            owner_team: TeamId(0),
            seed: 3,
        };
        let units = [unit(1, 2.0, 2.0, 0.8), unit(2, 3.0, 2.0, 0.0)];
        let mut a = FireFxRenderData::default();
        let mut b = FireFxRenderData::default();
        pack_fire_fx(&[patch], &units, 1.25, Vec3::X, Vec3::Y, &mut a);
        pack_fire_fx(&[patch], &units, 1.25, Vec3::X, Vec3::Y, &mut b);
        assert_eq!(a.count, 3, "1 个火场 = 2 条元数据 + 1 个灼烧单位 = 1 条");
        assert_eq!(a.bytes, b.bytes);
        assert_eq!(a.bytes.len(), 3 * FIRE_FX_STRIDE);
        // 每个火场在 GPU 端展开 24 团小火焰 + 2 颗余烬，单位灼烧展开 5 小火焰 + 1 颗余烬。
        assert!(FIRE_FX_VERTEX_COUNT >= 6 * 24);
    }

    #[test]
    fn fire_fx_skips_empty_state_and_caps_burning_sprites() {
        let mut data = FireFxRenderData::default();
        pack_fire_fx(&[], &[unit(1, 0.0, 0.0, 0.0)], 0.0, Vec3::X, Vec3::Y, &mut data);
        assert_eq!(data.count, 0);
        assert!(data.bytes.is_empty());
        let patches: Vec<FirePatchSnapshot> = (0..256)
            .map(|i| FirePatchSnapshot {
                pos: Vec3::new(i as f32 * 10.0, 0.0, 0.0),
                radius: 2.8,
                remaining: 4.0,
                owner_team: TeamId(0),
                seed: i,
            })
            .collect();
        pack_fire_fx(&patches, &[], 0.0, Vec3::X, Vec3::Y, &mut data);
        assert_eq!(data.count, 256 * 2);
        assert_eq!(data.bytes.len(), 256 * 2 * FIRE_FX_STRIDE);
    }
    #[test]
    fn overlapping_patches_merge_into_single_visual_cluster() {
        let patch = |i: u32, x: f32| FirePatchSnapshot {
            pos: Vec3::new(x, 0.0, 0.0),
            radius: 2.8,
            remaining: 4.0,
            owner_team: TeamId(0),
            seed: i,
        };
        let patches = [patch(0, 0.0), patch(1, 0.8), patch(2, -0.8), patch(3, 22.0)];
        let mut data = FireFxRenderData::default();
        pack_fire_fx(&patches, &[], 0.0, Vec3::X, Vec3::Y, &mut data);
        assert_eq!(data.count, 4, "前三个重叠火场合并为 1 个集群，第四个独立 => 2×2 条");
    }

}

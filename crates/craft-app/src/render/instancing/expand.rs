//! GPU Compute 部件展开渲染路径（实验性）。
//!
//! 主线程只打包紧凑单位状态（80B/单位）与少量非单位实例（投射物/阵亡/爆炸）；
//! GPU compute 根据静态模型模板把单位展开为 64B 部件实例，主通道用间接绘制读取。

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use bevy::camera::{MainPassResolutionOverride, Viewport};
use bevy::core_pipeline::core_3d::{
    CORE_3D_DEPTH_FORMAT, main_opaque_pass_3d, main_transparent_pass_3d,
};
use bevy::core_pipeline::{Core3d, Core3dSystems};
use bevy::prelude::*;
use bevy::render::camera::ExtractedCamera;
use bevy::render::render_resource::{
    BindGroup, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor, BindGroupLayoutEntries,
    Buffer, BufferDescriptor, BufferInitDescriptor, BufferUsages, CachedComputePipelineId,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, CompareFunction, ComputePassDescriptor,
    ComputePipelineDescriptor, DepthBiasState, DepthStencilState, Face, FragmentState,
    MultisampleState, PipelineCache, PrimitiveState, PrimitiveTopology, RenderPassDescriptor,
    RenderPipelineDescriptor, ShaderStages, StencilFaceState, StencilState, StoreOp, TextureFormat,
    VertexState,
    binding_types::{
        storage_buffer_read_only_sized, storage_buffer_sized, uniform_buffer_sized,
    },
};
use bevy::render::renderer::{
    RenderContext, RenderDevice, RenderGraph, RenderGraphSystems, RenderQueue, ViewQuery,
};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget,
};
use bevy::render::{Extract, ExtractSchedule, Render, RenderApp, RenderSystems};
use bevy::shader::Shader;

use craft_sim::{UnitKind, WeaponMode};

use crate::render::models::{
    color_palette, unit_lod1_templates, unit_lod2_shape, unit_part_templates,
};

use super::gpu::{layout_descriptor as render_layout_descriptor, view_uniform_bytes};
use super::{
    CUBE_VERTEX_COUNT, GPU_PALETTE_STRIDE, GPU_PART_STRIDE, GPU_RANGE_STRIDE, GPU_UNIT_STRIDE,
    GpuUnitRenderData, INSTANCE_STRIDE, InstancedAssets, InstancedRenderData, RenderBackend,
    VIEW_UNIFORM_SIZE,
};

const UNIT_EXPAND_WORKGROUP: u32 = 64;
const MODEL_KIND_COUNT: u32 = 9;
const MODEL_LOD_COUNT: u32 = 3;
const PARAMS_STRIDE: usize = 32;
const INDIRECT_STRIDE: usize = 16;

#[derive(Resource)]
pub(crate) struct GpuExpandAssets {
    pub compute_shader: Handle<Shader>,
}

impl FromWorld for GpuExpandAssets {
    fn from_world(world: &mut World) -> Self {
        let asset_server = world.resource::<AssetServer>();
        let compute_shader = asset_server.add(Shader::from_wesl(
            include_str!("../unit_expand.wesl"),
            "unit_expand.wesl",
        ));
        Self { compute_shader }
    }
}

#[derive(Resource, Default)]
pub(crate) struct ExtractedGpuExpand {
    backend: RenderBackend,
    unit_bytes: Arc<Vec<u8>>,
    unit_count: u32,
    unit_part_count: u32,
    alpha: f32,
    elapsed: f32,
    extra_bytes: Arc<Vec<u8>>,
    render_shader: Option<Handle<Shader>>,
    compute_shader: Option<Handle<Shader>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ExpandPipelineKey {
    format: TextureFormat,
    samples: u32,
}

struct ExpandPreparedView {
    uniform_buffer: Buffer,
    bind_group: BindGroup,
    pipeline: CachedRenderPipelineId,
    output_generation: u64,
}

struct ExpandStaticBuffers {
    parts: Buffer,
    ranges: Buffer,
    palette: Buffer,
    actions: Buffer,
    indirect: Buffer,
    params: Buffer,
}

#[derive(Resource, Default)]
pub(crate) struct GpuExpandGpu {
    static_buffers: Option<ExpandStaticBuffers>,
    unit_buffer: Option<Buffer>,
    unit_capacity: u32,
    unit_generation: u64,
    output_buffer: Option<Buffer>,
    output_capacity: u32,
    output_generation: u64,
    compute_layout: Option<BindGroupLayout>,
    render_bind_layout: Option<BindGroupLayout>,
    compute_pipeline: Option<CachedComputePipelineId>,
    compute_bind_group: Option<BindGroup>,
    compute_bind_group_key: (u64, u64),
    render_pipelines: HashMap<ExpandPipelineKey, CachedRenderPipelineId>,
    views: HashMap<Entity, ExpandPreparedView>,
    has_work: bool,
}

fn write_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_part_template(
    out: &mut Vec<u8>,
    offset: Vec3,
    size: Vec3,
    rot: Quat,
    color_index: usize,
) {
    write_f32(out, offset.x);
    write_f32(out, offset.y);
    write_f32(out, offset.z);
    write_f32(out, color_index as f32);
    write_f32(out, size.x);
    write_f32(out, size.y);
    write_f32(out, size.z);
    write_f32(out, 0.0);
    write_f32(out, rot.x);
    write_f32(out, rot.y);
    write_f32(out, rot.z);
    write_f32(out, rot.w);
}

fn build_model_buffers() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut parts = Vec::new();
    let mut ranges = Vec::new();
    for slot in 0..UnitKind::COUNT {
        let kind = UnitKind::ALL[slot];
        for lod in 0..3usize {
            let start = (parts.len() / GPU_PART_STRIDE) as u32;
            match lod {
                0 => {
                    for part in unit_part_templates(kind) {
                        push_part_template(
                            &mut parts,
                            part.offset,
                            part.size,
                            part.rot,
                            part.color,
                        );
                    }
                }
                1 => {
                    for part in unit_lod1_templates(kind) {
                        push_part_template(
                            &mut parts,
                            part.offset,
                            part.size,
                            part.rot,
                            part.color,
                        );
                    }
                }
                _ => {
                    let (shape, offset) = unit_lod2_shape(kind);
                    push_part_template(
                        &mut parts,
                        offset,
                        shape,
                        Quat::IDENTITY,
                        0,
                    );
                }
            }
            let count = (parts.len() / GPU_PART_STRIDE) as u32 - start;
            write_u32(&mut ranges, start);
            write_u32(&mut ranges, count);
        }
    }
    debug_assert_eq!(ranges.len(), (MODEL_KIND_COUNT * MODEL_LOD_COUNT) as usize * GPU_RANGE_STRIDE);
    let palette = color_palette();
    let mut palette_bytes = Vec::with_capacity(2 * 12 * GPU_PALETTE_STRIDE);
    for team in palette {
        for color in team {
            write_f32(&mut palette_bytes, color[0]);
            write_f32(&mut palette_bytes, color[1]);
            write_f32(&mut palette_bytes, color[2]);
            write_f32(&mut palette_bytes, 0.0);
        }
    }
    let mut action_bytes = Vec::with_capacity(UnitKind::COUNT * 2 * 16);
    for slot in 0..UnitKind::COUNT {
        let kind = UnitKind::ALL[slot];
        for mode in [WeaponMode::Bow, WeaponMode::Sword] {
            let weapon = kind.active_weapon(mode);
            let action = weapon.action;
            let duration = if let Some(duration) = action.fixed_attack_duration {
                duration
            } else if weapon.interval.is_finite() && weapon.interval > 0.0 {
                weapon.interval
            } else {
                2.2
            };
            let decay = matches!(
                action.envelope,
                craft_sim::AttackEnvelope::Decay
            ) as u32;
            write_f32(&mut action_bytes, duration);
            write_f32(&mut action_bytes, action.body_lunge);
            write_f32(&mut action_bytes, action.body_lean);
            write_u32(&mut action_bytes, decay);
        }
    }
    (parts, ranges, palette_bytes, action_bytes)
}

fn compute_layout_descriptor() -> BindGroupLayoutDescriptor {
    let entries = BindGroupLayoutEntries::<7>::sequential(
        ShaderStages::COMPUTE,
        (
            uniform_buffer_sized(false, NonZeroU64::new(PARAMS_STRIDE as u64)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(GPU_UNIT_STRIDE as u64)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(GPU_PART_STRIDE as u64)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(GPU_RANGE_STRIDE as u64)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(GPU_PALETTE_STRIDE as u64)),
            storage_buffer_sized(false, NonZeroU64::new(INSTANCE_STRIDE as u64)),
            storage_buffer_read_only_sized(false, NonZeroU64::new(16)),
        ),
    );
    BindGroupLayoutDescriptor::new("gpu_unit_expand_compute_layout", &entries)
}

fn expand_render_pipeline_descriptor(
    shader: Handle<Shader>,
    key: ExpandPipelineKey,
) -> RenderPipelineDescriptor {
    RenderPipelineDescriptor {
        label: Some("gpu_unit_expand_render_pipeline".into()),
        layout: vec![render_layout_descriptor()],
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

fn extract_gpu_expand(
    mut out: ResMut<ExtractedGpuExpand>,
    units: Extract<Res<GpuUnitRenderData>>,
    instanced: Extract<Res<InstancedRenderData>>,
    assets: Extract<Option<Res<InstancedAssets>>>,
    expand_assets: Extract<Option<Res<GpuExpandAssets>>>,
    backend: Extract<Res<RenderBackend>>,
) {
    out.backend = **backend;
    out.unit_bytes = units.bytes.clone();
    out.unit_count = units.unit_count;
    out.unit_part_count = units.unit_part_count;
    out.alpha = units.alpha;
    out.elapsed = units.elapsed;
    out.extra_bytes = instanced.bytes.clone();
    out.render_shader = assets.as_ref().map(|a| a.shader.clone());
    out.compute_shader = expand_assets.as_ref().map(|a| a.compute_shader.clone());
}

#[allow(clippy::too_many_arguments)]
fn prepare_gpu_expand(
    mut gpu: ResMut<GpuExpandGpu>,
    data: Res<ExtractedGpuExpand>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
    pipeline_cache: Res<PipelineCache>,
    views: Query<(Entity, &ExtractedView, &ExtractedCamera, Option<&Msaa>)>,
) {
    if data.backend != RenderBackend::GpuCompute {
        gpu.has_work = false;
        gpu.views.clear();
        return;
    }
    let (Some(render_shader), Some(compute_shader)) =
        (data.render_shader.clone(), data.compute_shader.clone())
    else {
        gpu.has_work = false;
        return;
    };

    if gpu.static_buffers.is_none() {
        let (parts_bytes, ranges_bytes, palette_bytes, action_bytes) = build_model_buffers();
        let parts = device.create_buffer_with_data(&BufferInitDescriptor {
            label: Some("gpu_expand_parts"),
            contents: &parts_bytes,
            usage: BufferUsages::STORAGE,
        });
        let ranges = device.create_buffer_with_data(&BufferInitDescriptor {
            label: Some("gpu_expand_ranges"),
            contents: &ranges_bytes,
            usage: BufferUsages::STORAGE,
        });
        let palette = device.create_buffer_with_data(&BufferInitDescriptor {
            label: Some("gpu_expand_palette"),
            contents: &palette_bytes,
            usage: BufferUsages::STORAGE,
        });
        let actions = device.create_buffer_with_data(&BufferInitDescriptor {
            label: Some("gpu_expand_actions"),
            contents: &action_bytes,
            usage: BufferUsages::STORAGE,
        });
        let indirect = device.create_buffer(&BufferDescriptor {
            label: Some("gpu_expand_indirect"),
            size: INDIRECT_STRIDE as u64,
            usage: BufferUsages::INDIRECT | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let params = device.create_buffer(&BufferDescriptor {
            label: Some("gpu_expand_params"),
            size: PARAMS_STRIDE as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.static_buffers = Some(ExpandStaticBuffers {
            parts,
            ranges,
            palette,
            actions,
            indirect,
            params,
        });
    }

    if gpu.compute_layout.is_none() {
        gpu.compute_layout = Some(pipeline_cache.get_bind_group_layout(&compute_layout_descriptor()));
    }
    if gpu.render_pipelines.is_empty() {
        gpu.render_bind_layout = Some(pipeline_cache.get_bind_group_layout(&render_layout_descriptor()));
    }
    if gpu.compute_pipeline.is_none() {
        gpu.compute_pipeline = Some(pipeline_cache.queue_compute_pipeline(ComputePipelineDescriptor {
            label: Some("gpu_unit_expand_compute_pipeline".into()),
            layout: vec![compute_layout_descriptor()],
            shader: compute_shader,
            entry_point: Some("cs_main".into()),
            ..default()
        }));
    }

    let unit_needed = data.unit_count.max(1);
    if gpu.unit_buffer.is_none() || gpu.unit_capacity < unit_needed {
        let capacity = unit_needed.next_power_of_two().max(256);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("gpu_expand_units"),
            size: capacity as u64 * GPU_UNIT_STRIDE as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.unit_buffer = Some(buffer);
        gpu.unit_capacity = capacity;
        gpu.unit_generation = gpu.unit_generation.wrapping_add(1);
    }
    let unit_buffer = gpu.unit_buffer.as_ref().expect("unit buffer").clone();
    let unit_bytes_len = (data.unit_count as usize * GPU_UNIT_STRIDE).min(data.unit_bytes.len());
    if unit_bytes_len > 0 {
        queue.write_buffer(&unit_buffer, 0, &data.unit_bytes[..unit_bytes_len]);
    }

    let extra_count = (data.extra_bytes.len() / INSTANCE_STRIDE) as u32;
    let total_needed = extra_count + data.unit_part_count;
    if gpu.output_buffer.is_none() || gpu.output_capacity < total_needed.max(1) {
        let capacity = total_needed.max(1).next_power_of_two().max(256);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("gpu_expand_output"),
            size: capacity as u64 * INSTANCE_STRIDE as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.output_buffer = Some(buffer);
        gpu.output_capacity = capacity;
        gpu.output_generation = gpu.output_generation.wrapping_add(1);
    }
    let output_buffer = gpu.output_buffer.as_ref().expect("output buffer").clone();
    if extra_count > 0 {
        let extra_len = extra_count as usize * INSTANCE_STRIDE;
        queue.write_buffer(&output_buffer, 0, &data.extra_bytes[..extra_len]);
    }
    let (parts_buffer, ranges_buffer, palette_buffer, actions_buffer, indirect_buffer, params_buffer) = {
        let sb = gpu.static_buffers.as_ref().expect("static buffers");
        (
            sb.parts.clone(),
            sb.ranges.clone(),
            sb.palette.clone(),
            sb.actions.clone(),
            sb.indirect.clone(),
            sb.params.clone(),
        )
    };
    queue.write_buffer(
        &indirect_buffer,
        0,
        &{
            let mut bytes = Vec::with_capacity(INDIRECT_STRIDE);
            write_u32(&mut bytes, CUBE_VERTEX_COUNT);
            write_u32(&mut bytes, extra_count + data.unit_part_count);
            write_u32(&mut bytes, 0);
            write_u32(&mut bytes, 0);
            bytes
        },
    );
    queue.write_buffer(
        &params_buffer,
        0,
        &{
            let mut bytes = Vec::with_capacity(PARAMS_STRIDE);
            write_u32(&mut bytes, data.unit_count);
            write_u32(&mut bytes, extra_count);
            write_u32(&mut bytes, gpu.output_capacity);
            write_u32(&mut bytes, 0);
            write_f32(&mut bytes, data.alpha);
            write_f32(&mut bytes, data.elapsed);
            write_f32(&mut bytes, 0.0);
            write_f32(&mut bytes, 0.0);
            bytes
        },
    );
    let output_generation = gpu.output_generation;
    gpu.has_work = total_needed > 0;

    let bind_key = (gpu.unit_generation, output_generation);
    if gpu.compute_bind_group.is_none() || gpu.compute_bind_group_key != bind_key {
        let layout = gpu.compute_layout.as_ref().expect("compute layout");
        let entries = [
            BindGroupEntry {
                binding: 0,
                resource: params_buffer.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: unit_buffer.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: parts_buffer.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 3,
                resource: ranges_buffer.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 4,
                resource: palette_buffer.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 5,
                resource: output_buffer.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 6,
                resource: actions_buffer.as_entire_binding(),
            },
        ];
        gpu.compute_bind_group = Some(device.create_bind_group(
            "gpu_unit_expand_compute_bind_group",
            layout,
            &entries,
        ));
        gpu.compute_bind_group_key = bind_key;
    }

    let mut seen: Vec<Entity> = Vec::with_capacity(views.iter().len());
    for (entity, view, _camera, msaa) in views.iter() {
        seen.push(entity);
        let key = ExpandPipelineKey {
            format: view.target_format,
            samples: msaa.map(|m| m.samples()).unwrap_or(4),
        };
        let pipeline_id = match gpu.render_pipelines.get(&key) {
            Some(id) => *id,
            None => {
                let id = pipeline_cache.queue_render_pipeline(expand_render_pipeline_descriptor(
                    render_shader.clone(),
                    key,
                ));
                gpu.render_pipelines.insert(key, id);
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
                label: Some("gpu_expand_view_uniform"),
                size: VIEW_UNIFORM_SIZE,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        };
        queue.write_buffer(&uniform_buffer, 0, &uniform);
        let layout = gpu.render_bind_layout.as_ref().expect("render bind layout");
        let bind_group = match gpu.views.get(&entity) {
            Some(prev) if prev.output_generation == output_generation => prev.bind_group.clone(),
            _ => {
                let entries = [
                    BindGroupEntry {
                        binding: 0,
                        resource: uniform_buffer.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: output_buffer.as_entire_binding(),
                    },
                ];
                device.create_bind_group("gpu_expand_render_bind_group", layout, &entries)
            }
        };
        gpu.views.insert(
            entity,
            ExpandPreparedView {
                uniform_buffer,
                bind_group,
                pipeline: pipeline_id,
                output_generation,
            },
        );
    }
    gpu.views.retain(|entity, _| seen.contains(entity));
}

fn dispatch_gpu_expand(
    data: Res<ExtractedGpuExpand>,
    gpu: Res<GpuExpandGpu>,
    pipeline_cache: Res<PipelineCache>,
    mut ctx: RenderContext,
) {
    if data.backend != RenderBackend::GpuCompute || data.unit_count == 0 || !gpu.has_work {
        return;
    }
    let Some(pipeline_id) = gpu.compute_pipeline else {
        return;
    };
    let Some(pipeline) = pipeline_cache.get_compute_pipeline(pipeline_id) else {
        return;
    };
    let Some(bind_group) = gpu.compute_bind_group.as_ref() else {
        return;
    };
    let encoder = ctx.command_encoder();
    let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
        label: Some("gpu_unit_expand_compute_pass"),
        timestamp_writes: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.dispatch_workgroups(data.unit_count.div_ceil(UNIT_EXPAND_WORKGROUP), 1, 1);
}

pub(crate) fn draw_gpu_expanded_units(
    view: ViewQuery<(
        &ExtractedCamera,
        &ExtractedView,
        &ViewTarget,
        &ViewDepthStencilTexture,
        Option<&MainPassResolutionOverride>,
    )>,
    data: Res<ExtractedGpuExpand>,
    gpu: Res<GpuExpandGpu>,
    pipeline_cache: Res<PipelineCache>,
    mut ctx: RenderContext,
) {
    if data.backend != RenderBackend::GpuCompute || !gpu.has_work {
        return;
    }
    let Some(prepared) = gpu.views.get(&view.entity()) else {
        return;
    };
    if data.unit_count > 0 {
        let Some(compute_id) = gpu.compute_pipeline else {
            return;
        };
        if pipeline_cache.get_compute_pipeline(compute_id).is_none() {
            return;
        }
    }
    let Some(pipeline) = pipeline_cache.get_render_pipeline(prepared.pipeline) else {
        return;
    };
    let Some(static_buffers) = gpu.static_buffers.as_ref() else {
        return;
    };
    let (camera, _extracted_view, target, depth, resolution_override) = view.into_inner();
    let color_attachments = [Some(target.get_color_attachment())];
    let depth_stencil_attachment = Some(depth.get_attachment(StoreOp::Store));
    let mut pass = ctx.begin_tracked_render_pass(RenderPassDescriptor {
        label: Some("gpu_expand_units_pass"),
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
    pass.draw_indirect(&static_buffers.indirect, 0);
}

pub(crate) fn register_gpu_expand(app: &mut App) {
    if !app.world().contains_resource::<GpuExpandAssets>() {
        let assets = GpuExpandAssets::from_world(app.world_mut());
        app.insert_resource(assets);
    }
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        render_app
            .init_resource::<ExtractedGpuExpand>()
            .init_resource::<GpuExpandGpu>()
            .add_systems(ExtractSchedule, extract_gpu_expand)
            .add_systems(
                Render,
                prepare_gpu_expand.in_set(RenderSystems::PrepareBindGroups),
            )
            .add_systems(
                RenderGraph,
                dispatch_gpu_expand.in_set(RenderGraphSystems::Begin),
            )
            .add_systems(
                Core3d,
                draw_gpu_expanded_units
                    .in_set(Core3dSystems::MainPass)
                    .after(main_opaque_pass_3d)
                    .before(main_transparent_pass_3d),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::UnitSnapshot;
    use crate::render::instancing::pack::{pack_gpu_units_into, pack_scene_into_lod};
    use craft_core::{TeamId, UnitId};
    use craft_sim::{UnitKind, UnitState, WeaponMode};
    use super::super::RenderCamera;

    fn encode_units() -> (Vec<UnitSnapshot>, Vec<UnitSnapshot>) {
        let kinds = [
            UnitKind::Swordsman,
            UnitKind::Archer,
            UnitKind::Cavalry,
            UnitKind::Cannon,
            UnitKind::HighArcArcher,
            UnitKind::Spearman,
            UnitKind::RoseKnight,
            UnitKind::HorseArcher,
            UnitKind::FirePotThrower,
        ];
        let states = [
            UnitState::Idle,
            UnitState::Moving,
            UnitState::Attacking,
            UnitState::Routing,
        ];
        let mut units = Vec::new();
        for (kind_idx, kind) in kinds.into_iter().enumerate() {
            for (state_idx, state) in states.into_iter().enumerate() {
                let id = (kind_idx * states.len() + state_idx) as u32;
                let attacking = state == UnitState::Attacking;
                let moving = matches!(state, UnitState::Moving | UnitState::Routing);
                let is_horse_archer = kind == UnitKind::HorseArcher;
                let spin = if kind == UnitKind::RoseKnight && state_idx == 2 {
                    0.4
                } else {
                    0.0
                };
                units.push(UnitSnapshot {
                    id: UnitId(id),
                    team: TeamId((state_idx % 2) as u8),
                    kind,
                    pos: Vec3::new(
                        (kind_idx as f32 - 4.0) * 0.8 + state_idx as f32 * 0.15,
                        1.5,
                        state_idx as f32 * 1.7 + kind_idx as f32 * 0.1,
                    ),
                    yaw: kind_idx as f32 * 0.4 - 1.2 + state_idx as f32 * 0.3,
                    hp_ratio: 1.0,
                    morale: 1.0,
                    state,
                    attack_elapsed: if attacking {
                        0.07 + kind_idx as f32 * 0.013 + state_idx as f32 * 0.041
                    } else {
                        f32::INFINITY
                    },
                    charge: if kind.def().can_charge && moving {
                        0.35 + kind_idx as f32 * 0.05
                    } else {
                        0.8
                    },
                    aim_pitch: if kind_idx % 2 == 0 { 0.35 } else { -0.25 },
                    spin_progress: spin,
                    weapon_mode: if is_horse_archer && state_idx >= 2 {
                        WeaponMode::Sword
                    } else {
                        WeaponMode::Bow
                    },
                    weapon_swap_progress: if is_horse_archer {
                        if state_idx == 1 { 0.5 } else if state_idx == 2 { 0.25 } else { 0.0 }
                    } else {
                        0.0
                    },
                    burn_ratio: 0.0,
                });
            }
        }
        let prev: Vec<UnitSnapshot> = units
            .iter()
            .map(|u| UnitSnapshot {
                pos: u.pos + Vec3::new(-0.3, 0.0, -0.2),
                yaw: u.yaw - 0.15,
                state: UnitState::Moving,
                attack_elapsed: 0.05,
                ..*u
            })
            .collect();
        (units, prev)
    }

    fn run_parity(camera: Option<RenderCamera>) {
        use bevy::tasks::block_on;
        let (units, prev) = encode_units();
        let mut unit_bytes = Vec::new();
        let mut gpu_counts = [0usize; 3];
        let mut scratch = crate::render::instancing::pack::PackGpuScratch::default();
        let (unit_count, unit_parts) = pack_gpu_units_into(
            &units,
            &prev,
            camera,
            &mut unit_bytes,
            &mut gpu_counts,
            &mut scratch,
        );
        assert_eq!(unit_count as usize, units.len());
        let mut cpu_counts = [0usize; 3];
        let mut cpu_bytes = Vec::new();
        let cpu_count = pack_scene_into_lod(
            &units,
            &prev,
            0.35,
            &[],
            0.0,
            &std::collections::VecDeque::new(),
            1.25,
            camera,
            &mut cpu_counts,
            &mut cpu_bytes,
        );
        assert_eq!(cpu_count, unit_parts);
        assert_eq!(cpu_counts, gpu_counts);

        let (parts_bytes, ranges_bytes, palette_bytes, action_bytes) = build_model_buffers();
        let instance = wgpu::Instance::default();
        let Ok(adapter) = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        else {
            eprintln!("跳过 GPU compute 校验：当前环境无可用 GPU adapter");
            return;
        };
        let Ok((device, queue)) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("gpu_expand_parity"),
            ..Default::default()
        })) else {
            eprintln!("跳过 GPU compute 校验：请求 GPU 设备失败");
            return;
        };
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("unit_expand"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../unit_expand.wesl").into()),
        });
        let entries = [
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(PARAMS_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(GPU_UNIT_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(GPU_PART_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(GPU_RANGE_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(GPU_PALETTE_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(INSTANCE_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(16),
                },
                count: None,
            },
        ];
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_expand_test_layout"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_expand_test_pipeline_layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_expand_test_pipeline"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let make_buffer = |label: &str, contents: &[u8], usage: wgpu::BufferUsages| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: contents.len() as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buffer, 0, contents);
            buffer
        };
        let params_bytes = {
            let mut b = Vec::with_capacity(PARAMS_STRIDE);
            write_u32(&mut b, unit_count);
            write_u32(&mut b, 0);
            write_u32(&mut b, unit_parts);
            write_u32(&mut b, 0);
            write_f32(&mut b, 0.35);
            write_f32(&mut b, 1.25);
            write_f32(&mut b, 0.0);
            write_f32(&mut b, 0.0);
            b
        };
        let indirect_bytes = {
            let mut b = Vec::with_capacity(INDIRECT_STRIDE);
            write_u32(&mut b, CUBE_VERTEX_COUNT);
            write_u32(&mut b, unit_parts);
            write_u32(&mut b, 0);
            write_u32(&mut b, 0);
            b
        };
        let params = make_buffer("params", &params_bytes, wgpu::BufferUsages::UNIFORM);
        let unit_buffer = make_buffer("units", &unit_bytes, wgpu::BufferUsages::STORAGE);
        let parts = make_buffer("parts", &parts_bytes, wgpu::BufferUsages::STORAGE);
        let ranges = make_buffer("ranges", &ranges_bytes, wgpu::BufferUsages::STORAGE);
        let palette = make_buffer("palette", &palette_bytes, wgpu::BufferUsages::STORAGE);
        let actions = make_buffer("actions", &action_bytes, wgpu::BufferUsages::STORAGE);
        let output = make_buffer(
            "output",
            &vec![0u8; unit_parts as usize * INSTANCE_STRIDE],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let indirect = make_buffer(
            "indirect",
            &indirect_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_expand_test_bind_group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: unit_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: parts.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: ranges.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: palette.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: output.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: actions.as_entire_binding() },
            ],
        });
        let output_readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("output_readback"),
            size: unit_parts as u64 * INSTANCE_STRIDE as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let indirect_readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("indirect_readback"),
            size: INDIRECT_STRIDE as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_expand_test_encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gpu_expand_test_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(unit_count.div_ceil(UNIT_EXPAND_WORKGROUP), 1, 1);
        }
        encoder.copy_buffer_to_buffer(
            &output,
            0,
            &output_readback,
            0,
            unit_parts as u64 * INSTANCE_STRIDE as u64,
        );
        encoder.copy_buffer_to_buffer(&indirect, 0, &indirect_readback, 0, INDIRECT_STRIDE as u64);
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        output_readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                tx.send(r).unwrap();
            });
        let (tx_i, rx_i) = std::sync::mpsc::channel();
        indirect_readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                tx_i.send(r).unwrap();
            });
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rx.recv().unwrap().unwrap();
        rx_i.recv().unwrap().unwrap();
        let gpu_bytes = output_readback.slice(..).get_mapped_range().unwrap().to_vec();
        let indirect_bytes = indirect_readback.slice(..).get_mapped_range().unwrap().to_vec();
        let gpu_count = u32::from_le_bytes(indirect_bytes[4..8].try_into().unwrap());
        assert_eq!(gpu_count, unit_parts, "GPU 写入的实例总数应与 CPU 预估一致");

        // GPU 用 atomicAdd 追加，顺序不固定；按实例内容做集合匹配并允许浮点微小差异。
        let parse = |bytes: &[u8], index: usize| -> [f32; 16] {
            let base = index * INSTANCE_STRIDE;
            let mut out = [0.0f32; 16];
            for (i, slot) in out.iter_mut().enumerate() {
                let off = base + i * 4;
                *slot = f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
            }
            out
        };
        let n = unit_parts as usize;
        let mut used = vec![false; n];
        for g in 0..n {
            let got = parse(&gpu_bytes, g);
            let mut best = None;
            let mut best_err = f32::INFINITY;
            for (c, &already_used) in used.iter().enumerate() {
                if already_used {
                    continue;
                }
                let exp = parse(&cpu_bytes, c);
                let mut err = 0.0f32;
                // pos(0..3), rot(4..8), color(8..11), shape(12..15)
                for k in 0..3 {
                    err = err.max((got[k] - exp[k]).abs());
                    err = err.max((got[12 + k] - exp[12 + k]).abs());
                    err = err.max((got[8 + k] - exp[8 + k]).abs());
                }
                let rot_dot: f32 = (4..8).map(|k| got[k] * exp[k]).sum();
                err = err.max((rot_dot.abs() - 1.0).abs());
                if err < best_err {
                    best_err = err;
                    best = Some(c);
                }
            }
            assert!(
                best_err < 2e-4,
                "GPU 实例 #{g} 未找到匹配的 CPU 实例: best_err={best_err}, got={got:?}"
            );
            used[best.unwrap()] = true;
        }
    }
    #[test]
    fn gpu_compute_matches_cpu_packed_units() {
        run_parity(None);
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -20.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.6,
            lod0_depth: 21.5,
            lod1_depth: 24.5,
        };
        run_parity(Some(camera));
    }

}

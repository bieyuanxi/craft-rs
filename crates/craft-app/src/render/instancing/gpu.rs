//! 自定义 wgpu 实例化渲染管线：资源提取、缓冲/管线准备与绘制。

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

use super::{
    CUBE_VERTEX_COUNT, GpuArrowRenderData, GpuUnitRenderData, INSTANCE_STRIDE, InstancedAssets,
    InstancedRenderData, RenderBackend, VIEW_UNIFORM_SIZE,
};

// ---------------------------------------------------------------------------
// 渲染世界
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
pub(crate) struct RenderInstances {
    bytes: Arc<Vec<u8>>,
    count: u32,
    backend: RenderBackend,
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
pub(crate) struct InstancedGpu {
    buffer: Option<Buffer>,
    capacity: u32,
    buffer_generation: u64,
    layout: Option<BindGroupLayout>,
    views: HashMap<Entity, PreparedView>,
}

pub(crate) fn layout_descriptor() -> BindGroupLayoutDescriptor {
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
    backend: Extract<Res<RenderBackend>>,
) {
    // 主世界使用双缓冲 Arc：这里只克隆引用，避免每帧复制十几 MB 实例字节。
    render_data.bytes = data.bytes.clone();
    render_data.count = data.count;
    render_data.backend = **backend;
    shader_res.shader = assets.as_ref().map(|a| a.shader.clone());
}

pub(crate) fn view_uniform_bytes(clip_from_world: &Mat4) -> [u8; VIEW_UNIFORM_SIZE as usize] {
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
    if data.backend == RenderBackend::GpuCompute {
        return;
    }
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

pub(crate) fn draw_instanced_units(
    view: ViewQuery<(
        &ExtractedCamera,
        &ExtractedView,
        &ViewTarget,
        &ViewDepthStencilTexture,
        Option<&MainPassResolutionOverride>,
    )>,
    data: Res<RenderInstances>,
    gpu: Res<InstancedGpu>,
    pipeline_cache: Res<PipelineCache>,
    mut ctx: RenderContext,
) {
    if data.backend == RenderBackend::GpuCompute {
        return;
    }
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
        app.init_resource::<GpuUnitRenderData>();
        app.init_resource::<GpuArrowRenderData>();
        app.init_resource::<crate::render::profile::RenderProfile>();
        if !app.world().contains_resource::<InstancedAssets>() {
            let assets = InstancedAssets::from_world(app.world_mut());
            app.insert_resource(assets);
        }
        super::expand::register_gpu_expand(app);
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
        crate::render::fire_fx::register_fire_fx(app);
    }
}


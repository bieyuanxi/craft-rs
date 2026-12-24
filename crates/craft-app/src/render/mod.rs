//! 渲染同步：体素区块网格、单位实例同步、投射物同步与选择/指令标记。

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::Indices;
use bevy::prelude::*;
use bevy::render::render_resource::PrimitiveTopology;

use craft_core::IVec3;
use craft_sim::{ProjectileKind, UnitKind};
use craft_voxel::{MeshData, mesh_chunk};

use crate::game::GameState;

#[derive(Resource)]
pub struct VisualAssets {
    pub voxel_material: Handle<StandardMaterial>,
    /// CPU 回退路径的单位网格：`[阵营][兵种]`，顶点色已烘焙阵营配色。
    pub unit_meshes: [[Handle<Mesh>; UnitKind::COUNT]; 2],
    pub unit_material: Handle<StandardMaterial>,
    pub projectile_meshes: [Handle<Mesh>; 6],
    pub projectile_materials: [Handle<StandardMaterial>; 6],
}

#[derive(Resource, Default)]
pub struct VoxelRenderState {
    pub generation: u32,
    pub chunks: HashMap<IVec3, Entity>,
}

#[derive(Resource, Default)]
pub struct UnitRenderState {
    pub generation: u32,
    pub by_id: Vec<Option<Entity>>,
}

#[derive(Resource, Default)]
pub struct ProjectileRenderState {
    pub generation: u32,
    pub entities: Vec<Entity>,
    pub kinds: Vec<ProjectileKind>,
}

/// CPU 回退路径的阵亡尸体实体（按 `DeathFx.key` 升序复用）。
#[derive(Resource, Default)]
pub struct DeathRenderState {
    pub generation: u32,
    pub entities: Vec<(u64, Entity)>,
}

#[derive(Component)]
struct UnitVisual;

pub fn setup_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let voxel_material = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.95,
        metallic: 0.0,
        ..default()
    });

    let kinds = UnitKind::ALL;
    let unit_meshes = [
        kinds.map(|kind| meshes.add(fallback::build_unit_mesh(0, kind))),
        kinds.map(|kind| meshes.add(fallback::build_unit_mesh(1, kind))),
    ];
    let unit_material = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.82,
        metallic: 0.0,
        ..default()
    });

    let projectile_meshes = [
        meshes.add(Cuboid::new(0.08, 0.08, 0.9)),
        meshes.add(Cuboid::new(0.05, 0.05, 0.55)),
        meshes.add(Cuboid::new(0.30, 0.30, 0.30)),
        meshes.add(Cuboid::new(0.42, 0.42, 0.42)),
        meshes.add(Cuboid::new(0.07, 0.07, 1.05)),
        meshes.add(Cuboid::new(0.28, 0.34, 0.28)),
    ];
    // 投射物配色与 GPU 实例化共用 models 中的唯一色表。
    let projectile_materials = [
        ProjectileKind::Arrow,
        ProjectileKind::Bullet,
        ProjectileKind::Cannonball,
        ProjectileKind::Shell,
        ProjectileKind::LongArrow,
        ProjectileKind::FirePot,
    ]
    .map(|kind| {
        let c = models::projectile_srgb(kind);
        materials.add(StandardMaterial {
            base_color: Color::srgb(c[0], c[1], c[2]),
            unlit: true,
            ..default()
        })
    });

    commands.insert_resource(VisualAssets {
        voxel_material,
        unit_meshes,
        unit_material,
        projectile_meshes,
        projectile_materials,
    });
    commands.insert_resource(VoxelRenderState::default());
    commands.insert_resource(UnitRenderState::default());
    commands.insert_resource(ProjectileRenderState::default());
    commands.insert_resource(DeathRenderState::default());
}

pub(crate) mod animation;
pub(crate) mod fallback;
pub(crate) mod fire_fx;
pub(crate) mod instancing;
pub(crate) mod models;

pub(crate) use fallback::{sync_projectiles, sync_units};
pub(crate) use instancing::{
    InstancedRenderData, InstancedRenderPlugin, RenderBackend, RenderCamera, pack_instances,
    pack_scene_into_lod,
};

fn build_mesh(data: MeshData) -> Mesh {
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, data.positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, data.normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, data.colors)
    .with_inserted_indices(Indices::U32(data.indices))
}

pub fn sync_voxel(
    mut commands: Commands,
    mut game: ResMut<GameState>,
    mut meshes: ResMut<Assets<Mesh>>,
    assets: Res<VisualAssets>,
    mut state: ResMut<VoxelRenderState>,
) {
    if state.generation != game.generation {
        for (_, entity) in state.chunks.drain() {
            commands.entity(entity).despawn();
        }
        state.generation = game.generation;
    }

    let dirty = game.world.take_dirty_chunks();
    if dirty.is_empty() {
        return;
    }
    for chunk_pos in dirty {
        let data = mesh_chunk(&game.world, chunk_pos);
        if data.is_empty() {
            if let Some(entity) = state.chunks.remove(&chunk_pos) {
                commands.entity(entity).despawn();
            }
            continue;
        }
        if let Some(entity) = state.chunks.remove(&chunk_pos) {
            commands.entity(entity).despawn();
        }
        let mesh = meshes.add(build_mesh(data));
        let entity = commands
            .spawn((
                Mesh3d(mesh),
                MeshMaterial3d(assets.voxel_material.clone()),
                Transform::IDENTITY,
            ))
            .id();
        state.chunks.insert(chunk_pos, entity);
    }
}

pub fn draw_markers(
    game: Res<GameState>,
    mut gizmos: Gizmos,
) {
    if let Some(marker) = &game.marker {
        let alpha = marker.ttl.clamp(0.0, 1.0);
        let color = match marker.kind {
            crate::game::MarkerKind::Move => Color::srgba(0.3, 1.0, 0.45, alpha),
            crate::game::MarkerKind::Attack => Color::srgba(1.0, 0.35, 0.25, alpha),
            crate::game::MarkerKind::Charge => Color::srgba(1.0, 0.8, 0.2, alpha),
            crate::game::MarkerKind::Retreat => Color::srgba(0.45, 0.75, 1.0, alpha),
        };
        let gx = marker.pos.x.floor() as i32;
        let gz = marker.pos.y.floor() as i32;
        let ground = game
            .world
            .surface_top(gx, gz, game.world_height as i32)
            .unwrap_or(10.0);
        let radius = 1.2 + (1.0 - alpha) * 2.5;
        let iso = Isometry3d::new(
            Vec3::new(marker.pos.x, ground + 0.12, marker.pos.y),
            Quat::from_rotation_x(-FRAC_PI_2),
        );
        gizmos.circle(iso, radius, color).resolution(40);
    }

    if game.selection.is_empty() {
        return;
    }
    let mut drawn = 0usize;
    // 选区与快照均按 UnitId 升序：双指针合并，避免对每个单位查 BTreeSet。
    let mut selected = game.selection.iter().copied().peekable();
    for s in &game.units {
        while let Some(&id) = selected.peek() {
            if id < s.id {
                selected.next();
            } else {
                break;
            }
        }
        if selected.peek().copied() == Some(s.id) {
            selected.next();
            if drawn >= 1500 {
                break;
            }
            let iso = Isometry3d::new(
                s.pos + Vec3::new(0.0, 0.08, 0.0),
                Quat::from_rotation_x(-FRAC_PI_2),
            );
            gizmos
                .circle(iso, 0.58, Color::srgb(1.0, 0.92, 0.3))
                .resolution(10);
            drawn += 1;
        }
    }
}

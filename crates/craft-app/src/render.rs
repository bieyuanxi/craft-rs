//! 渲染同步：体素区块网格、单位实例同步、投射物同步与选择/指令标记。

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::Indices;
use bevy::prelude::*;
use bevy::render::render_resource::PrimitiveTopology;

use craft_core::IVec3;
use craft_sim::{ProjectileKind, UnitKind, UnitState};
use craft_voxel::{MeshData, mesh_chunk};

use crate::game::{GameState, WORLD_HEIGHT};

#[derive(Resource)]
pub struct VisualAssets {
    pub voxel_material: Handle<StandardMaterial>,
    pub unit_meshes: [Handle<Mesh>; 4],
    pub unit_materials: [Handle<StandardMaterial>; 2],
    pub projectile_meshes: [Handle<Mesh>; 4],
    pub projectile_materials: [Handle<StandardMaterial>; 4],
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

    let unit_meshes = [
        meshes.add(Cuboid::new(0.55, 1.25, 0.45)),
        meshes.add(Cuboid::new(0.45, 1.15, 0.40)),
        meshes.add(Cuboid::new(0.85, 1.55, 1.25)),
        meshes.add(Cuboid::new(0.75, 0.85, 1.35)),
    ];
    let unit_materials = [
        materials.add(StandardMaterial {
            base_color: Color::srgb(0.20, 0.42, 0.92),
            perceptual_roughness: 0.82,
            ..default()
        }),
        materials.add(StandardMaterial {
            base_color: Color::srgb(0.90, 0.22, 0.18),
            perceptual_roughness: 0.82,
            ..default()
        }),
    ];

    let projectile_meshes = [
        meshes.add(Cuboid::new(0.08, 0.08, 0.9)),
        meshes.add(Cuboid::new(0.05, 0.05, 0.55)),
        meshes.add(Cuboid::new(0.30, 0.30, 0.30)),
        meshes.add(Cuboid::new(0.42, 0.42, 0.42)),
    ];
    let proj_colors = [
        Color::srgb(0.98, 0.82, 0.32),
        Color::srgb(1.0, 0.95, 0.7),
        Color::srgb(0.12, 0.12, 0.14),
        Color::srgb(1.0, 0.42, 0.1),
    ];
    let projectile_materials = proj_colors.map(|c| {
        materials.add(StandardMaterial {
            base_color: c,
            unlit: true,
            ..default()
        })
    });

    commands.insert_resource(VisualAssets {
        voxel_material,
        unit_meshes,
        unit_materials,
        projectile_meshes,
        projectile_materials,
    });
    commands.insert_resource(VoxelRenderState::default());
    commands.insert_resource(UnitRenderState::default());
    commands.insert_resource(ProjectileRenderState::default());
}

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

pub(crate) fn kind_index(kind: UnitKind) -> usize {
    match kind {
        UnitKind::Swordsman => 0,
        UnitKind::Archer => 1,
        UnitKind::Cavalry => 2,
        UnitKind::Cannon => 3,
    }
}

pub(crate) fn kind_half_height(kind: UnitKind) -> f32 {
    match kind {
        UnitKind::Swordsman => 0.625,
        UnitKind::Archer => 0.575,
        UnitKind::Cavalry => 0.775,
        UnitKind::Cannon => 0.425,
    }
}

/// 单位/投射物实例尺寸（宽、高、深），与逐实体网格尺寸一致。
pub(crate) fn unit_shape(index: usize) -> Vec3 {
    match index {
        0 => Vec3::new(0.55, 1.25, 0.45),
        1 => Vec3::new(0.45, 1.15, 0.40),
        2 => Vec3::new(0.85, 1.55, 1.25),
        _ => Vec3::new(0.75, 0.85, 1.35),
    }
}

/// 阵营 sRGB 基础配色（与 `unit_materials` 保持一致，GPU 实例化路径做线性转换）。
pub(crate) fn team_linear_color(team: usize) -> [f32; 3] {
    match team {
        0 => [0.20, 0.42, 0.92],
        _ => [0.90, 0.22, 0.18],
    }
}

pub(crate) fn projectile_index(kind: ProjectileKind) -> usize {
    match kind {
        ProjectileKind::Arrow => 0,
        ProjectileKind::Bullet => 1,
        ProjectileKind::Cannonball => 2,
        ProjectileKind::Shell => 3,
    }
}

pub fn sync_units(
    mut commands: Commands,
    backend: Res<crate::instanced::RenderBackend>,
    game: Res<GameState>,
    assets: Res<VisualAssets>,
    mut state: ResMut<UnitRenderState>,
    time: Res<Time>,
) {
    // GPU 实例化路径接管单位绘制时跳过逐实体同步（CPU 回退路径保持原行为）。
    if *backend != crate::instanced::RenderBackend::CpuFallback {
        return;
    }
    if state.generation != game.generation {
        for slot in state.by_id.drain(..) {
            if let Some(entity) = slot {
                commands.entity(entity).despawn();
            }
        }
        state.generation = game.generation;
    }

    let snaps = &game.units;
    let max_index = snaps.last().map(|s| s.id.0 as usize + 1).unwrap_or(0);
    if state.by_id.len() < max_index {
        state.by_id.resize(max_index, None);
    }

    let mut ptr = 0usize;
    let elapsed = time.elapsed_secs();
    for i in 0..state.by_id.len() {
        let active = ptr < snaps.len() && snaps[ptr].id.0 as usize == i;
        if active {
            let s = &snaps[ptr];
            ptr += 1;
            let half_h = kind_half_height(s.kind);
            let bob = if s.state == UnitState::Moving {
                (elapsed * 9.0 + s.id.0 as f32 * 0.37).sin() * 0.06
            } else {
                0.0
            };
            let transform = Transform::from_translation(
                s.pos + Vec3::new(0.0, half_h + bob, 0.0),
            )
            .with_rotation(Quat::from_rotation_y(s.yaw));

            if let Some(entity) = state.by_id[i] {
                commands.entity(entity).insert(transform);
            } else {
                let mat = assets.unit_materials
                    [(s.team.0 as usize).min(assets.unit_materials.len() - 1)]
                .clone();
                let mesh = assets.unit_meshes[kind_index(s.kind)].clone();
                let entity = commands
                    .spawn((
                        Mesh3d(mesh),
                        MeshMaterial3d(mat),
                        transform,
                        UnitVisual,
                    ))
                    .id();
                state.by_id[i] = Some(entity);
            }
        } else if let Some(entity) = state.by_id[i].take() {
            commands.entity(entity).despawn();
        }
    }
}

pub fn sync_projectiles(
    mut commands: Commands,
    backend: Res<crate::instanced::RenderBackend>,
    game: Res<GameState>,
    assets: Res<VisualAssets>,
    mut state: ResMut<ProjectileRenderState>,
) {
    if *backend != crate::instanced::RenderBackend::CpuFallback {
        return;
    }
    if state.generation != game.generation {
        for entity in state.entities.drain(..) {
            commands.entity(entity).despawn();
        }
        state.kinds.clear();
        state.generation = game.generation;
    }
    let snaps = &game.projectiles;
    while state.entities.len() > snaps.len() {
        if let Some(entity) = state.entities.pop() {
            commands.entity(entity).despawn();
        }
        state.kinds.pop();
    }
    for (i, p) in snaps.iter().enumerate() {
        let dir = p.velocity.normalize_or_zero();
        let rotation = if dir.length_squared() > 0.0 {
            Quat::from_rotation_arc(Vec3::Z, dir)
        } else {
            Quat::IDENTITY
        };
        let transform = Transform::from_translation(p.pos).with_rotation(rotation);
        if let Some(&entity) = state.entities.get(i) {
            if state.kinds.get(i).copied() == Some(p.kind) {
                commands.entity(entity).insert(transform);
            } else {
                commands.entity(entity).despawn();
                let idx = projectile_index(p.kind);
                let new_entity = commands
                    .spawn((
                        Mesh3d(assets.projectile_meshes[idx].clone()),
                        MeshMaterial3d(assets.projectile_materials[idx].clone()),
                        transform,
                    ))
                    .id();
                state.entities[i] = new_entity;
                state.kinds[i] = p.kind;
            }
        } else {
            let idx = projectile_index(p.kind);
            let entity = commands
                .spawn((
                    Mesh3d(assets.projectile_meshes[idx].clone()),
                    MeshMaterial3d(assets.projectile_materials[idx].clone()),
                    transform,
                ))
                .id();
            state.entities.push(entity);
            state.kinds.push(p.kind);
        }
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
            .surface_top(gx, gz, WORLD_HEIGHT as i32)
            .unwrap_or(10.0);
        let radius = 1.2 + (1.0 - alpha) * 2.5;
        let iso = Isometry3d::new(
            Vec3::new(marker.pos.x, ground + 0.12, marker.pos.y),
            Quat::from_rotation_x(-FRAC_PI_2),
        );
        gizmos.circle(iso, radius, color).resolution(40);
    }

    let mut drawn = 0usize;
    for s in &game.units {
        if game.selection.contains(&s.id) {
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

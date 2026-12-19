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

use crate::game::GameState;

#[derive(Resource)]
pub struct VisualAssets {
    pub voxel_material: Handle<StandardMaterial>,
    /// CPU 回退路径的单位网格：`[阵营][兵种]`，顶点色已烘焙阵营配色。
    pub unit_meshes: [[Handle<Mesh>; 6]; 2],
    pub unit_material: Handle<StandardMaterial>,
    pub projectile_meshes: [Handle<Mesh>; 5],
    pub projectile_materials: [Handle<StandardMaterial>; 5],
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

    let kinds = [
        UnitKind::Swordsman,
        UnitKind::Archer,
        UnitKind::Cavalry,
        UnitKind::Cannon,
        UnitKind::HighArcArcher,
        UnitKind::Spearman,
    ];
    let unit_meshes = [
        kinds.map(|kind| meshes.add(build_unit_mesh(0, kind))),
        kinds.map(|kind| meshes.add(build_unit_mesh(1, kind))),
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
    ];
    let proj_colors = [
        Color::srgb(0.98, 0.82, 0.32),
        Color::srgb(1.0, 0.95, 0.7),
        Color::srgb(0.12, 0.12, 0.14),
        Color::srgb(1.0, 0.42, 0.1),
        Color::srgb(0.72, 0.95, 0.42),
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
        unit_material,
        projectile_meshes,
        projectile_materials,
    });
    commands.insert_resource(VoxelRenderState::default());
    commands.insert_resource(UnitRenderState::default());
    commands.insert_resource(ProjectileRenderState::default());
}

/// 单位立方体六个面（外法线 + 逆时针 4 顶点，单位立方体 [-0.5, 0.5]^3）。
const BOX_FACES: [([f32; 3], [[f32; 3]; 4]); 6] = [
    ([0.0, 0.0, 1.0], [[-0.5, -0.5, 0.5], [0.5, -0.5, 0.5], [0.5, 0.5, 0.5], [-0.5, 0.5, 0.5]]),
    ([0.0, 0.0, -1.0], [[0.5, -0.5, -0.5], [-0.5, -0.5, -0.5], [-0.5, 0.5, -0.5], [0.5, 0.5, -0.5]]),
    ([1.0, 0.0, 0.0], [[0.5, -0.5, 0.5], [0.5, -0.5, -0.5], [0.5, 0.5, -0.5], [0.5, 0.5, 0.5]]),
    ([-1.0, 0.0, 0.0], [[-0.5, -0.5, -0.5], [-0.5, -0.5, 0.5], [-0.5, 0.5, 0.5], [-0.5, 0.5, -0.5]]),
    ([0.0, 1.0, 0.0], [[-0.5, 0.5, 0.5], [0.5, 0.5, 0.5], [0.5, 0.5, -0.5], [-0.5, 0.5, -0.5]]),
    ([0.0, -1.0, 0.0], [[-0.5, -0.5, -0.5], [0.5, -0.5, -0.5], [0.5, -0.5, 0.5], [-0.5, -0.5, 0.5]]),
];

/// 由模型部件合并生成 CPU 回退路径的带顶点色单位网格（与 GPU 实例化同源）。
fn build_unit_mesh(team: usize, kind: UnitKind) -> Mesh {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut colors: Vec<[f32; 4]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for part in crate::instanced::unit_parts(kind) {
        let rot = crate::instanced::part_rotation(part.rot);
        let color = crate::instanced::part_color_linear(team, part.color);
        let part_base = positions.len() as u32;
        for (face_index, (normal, corners)) in BOX_FACES.iter().enumerate() {
            let face_base = part_base + face_index as u32 * 4;
            let n = rot * Vec3::from_array(*normal);
            for corner in *corners {
                let local = Vec3::from_array(corner) * part.size;
                let p = part.offset + rot * local;
                positions.push(p.to_array());
                normals.push(n.to_array());
                colors.push([color[0], color[1], color[2], 1.0]);
            }
            indices.extend_from_slice(&[
                face_base,
                face_base + 1,
                face_base + 2,
                face_base,
                face_base + 2,
                face_base + 3,
            ]);
        }
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(indices))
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
        UnitKind::HighArcArcher => 4,
        UnitKind::Spearman => 5,
    }
}

/// 阵营 sRGB 基础配色（GPU 实例化与 CPU 顶点色网格共用，按线性空间参与光照）。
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
        ProjectileKind::LongArrow => 4,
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
        for entity in state.by_id.drain(..).flatten() {
            commands.entity(entity).despawn();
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
    // 与 GPU 实例化路径一致的 tick 间插值，CPU 回退路径同样平滑。
    let alpha = game.interp_alpha();
    let mut prev_ptr = 0usize;
    for i in 0..state.by_id.len() {
        let active = ptr < snaps.len() && snaps[ptr].id.0 as usize == i;
        if active {
            let s = &snaps[ptr];
            ptr += 1;
            while prev_ptr < game.prev_units.len()
                && game.prev_units[prev_ptr].id.0 < s.id.0
            {
                prev_ptr += 1;
            }
            let prev = game
                .prev_units
                .get(prev_ptr)
                .filter(|p| p.id == s.id && p.state != UnitState::Dead);
            let (pos, yaw) = match prev {
                Some(p) => (
                    p.pos.lerp(s.pos, alpha),
                    crate::instanced::lerp_yaw(p.yaw, s.yaw, alpha),
                ),
                None => (s.pos, s.yaw),
            };
            let moving = matches!(s.state, UnitState::Moving | UnitState::Routing);
            let bob = if moving {
                (elapsed * 9.0 + s.id.0 as f32 * 0.37).sin() * 0.06
            } else {
                0.0
            };
            let (lunge, lean) = crate::instanced::attack_body_pose(s.kind, s.attack_elapsed);
            let forward = Vec3::new(yaw.sin(), 0.0, yaw.cos());
            // 模型以脚底为局部原点（与 GPU 实例化部件坐标一致）。
            let transform = Transform::from_translation(
                pos + Vec3::new(0.0, bob, 0.0) + forward * lunge,
            )
            .with_rotation(Quat::from_rotation_y(yaw) * Quat::from_rotation_x(lean));

            if let Some(entity) = state.by_id[i] {
                commands.entity(entity).insert(transform);
            } else {
                let mat = assets.unit_material.clone();
                let team = (s.team.0 as usize).min(assets.unit_meshes.len() - 1);
                let mesh = assets.unit_meshes[team][kind_index(s.kind)].clone();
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
            .surface_top(gx, gz, game.world_height as i32)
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

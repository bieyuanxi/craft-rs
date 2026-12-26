//! CPU 回退渲染路径：共享模型部件与姿态计算，构建带顶点色单位网格并同步逐实体单位/投射物。

use bevy::asset::RenderAssetUsages;
use bevy::mesh::Indices;
use bevy::prelude::*;
use bevy::render::render_resource::PrimitiveTopology;

use craft_core::{TeamId, UnitId};
use craft_sim::{ProjectileSnapshot, UnitKind, UnitState};

use crate::game::GameState;
use crate::visual_arrows::arrow_pose_at;

use super::animation::{compute_unit_pose, death_pose};
use super::instancing::RenderBackend;
use super::models::{
    kind_index, part_color_linear, part_rotation, projectile_index, unit_parts,
};
use super::{
    DeathRenderState, ProjectileRenderState, UnitRenderState, UnitVisual, VisualAssets,
};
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
pub(super) fn build_unit_mesh(team: usize, kind: UnitKind) -> Mesh {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut colors: Vec<[f32; 4]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for part in unit_parts(kind) {
        let rot = part_rotation(part.rot);
        let color = part_color_linear(team, part.color);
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

pub fn sync_units(
    mut commands: Commands,
    backend: Res<RenderBackend>,
    game: Res<GameState>,
    assets: Res<VisualAssets>,
    mut state: ResMut<UnitRenderState>,
    mut death_state: ResMut<DeathRenderState>,
    time: Res<Time>,
) {
    // GPU 实例化路径接管单位绘制时跳过逐实体同步（CPU 回退路径保持原行为）。
    if *backend != RenderBackend::CpuFallback {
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
            // 与 GPU 实例化路径共用同一套插值、步态起伏、攻击与冲锋姿态公式。
            let pose = compute_unit_pose(s, prev, alpha, elapsed);
            let forward = Vec3::new(pose.yaw.sin(), 0.0, pose.yaw.cos());
            // 模型以脚底为局部原点（与 GPU 实例化部件坐标一致）。
            let transform = Transform::from_translation(
                pose.pos + Vec3::new(0.0, pose.bob, 0.0) + forward * pose.lunge,
            )
            .with_rotation(Quat::from_rotation_y(pose.yaw) * Quat::from_rotation_x(pose.lean));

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
    sync_death_fx(
        &mut commands,
        &game,
        &assets,
        &mut death_state,
    );
}

/// CPU 回退路径的阵亡尸体：复用同一兵种网格并整体倒地/下沉，退出生命期后销毁。
fn sync_death_fx(
    commands: &mut Commands,
    game: &GameState,
    assets: &VisualAssets,
    state: &mut DeathRenderState,
) {
    if state.generation != game.generation {
        for (_, entity) in state.entities.drain(..) {
            commands.entity(entity).despawn();
        }
        state.generation = game.generation;
    }
    let mut old = std::mem::take(&mut state.entities).into_iter().peekable();
    let mut kept = Vec::with_capacity(game.death_fx.len());
    for fx in &game.death_fx {
        let mut reuse = None;
        while let Some(&(key, entity)) = old.peek() {
            if key < fx.key {
                old.next();
                commands.entity(entity).despawn();
            } else if key == fx.key {
                old.next();
                reuse = Some(entity);
                break;
            } else {
                break;
            }
        }
        let pose = death_pose(fx);
        let transform = Transform::from_translation(pose.base)
            .with_rotation(pose.rotation)
            .with_scale(Vec3::splat(pose.scale));
        if let Some(entity) = reuse {
            commands.entity(entity).insert(transform);
            kept.push((fx.key, entity));
        } else {
            let team = (fx.team.0 as usize).min(assets.unit_meshes.len() - 1);
            let mesh = assets.unit_meshes[team][kind_index(fx.kind)].clone();
            let material = assets.unit_material.clone();
            let entity = commands
                .spawn((Mesh3d(mesh), MeshMaterial3d(material), transform, UnitVisual))
                .id();
            kept.push((fx.key, entity));
        }
    }
    for (_, entity) in old {
        commands.entity(entity).despawn();
    }
    state.entities = kept;
}

pub fn sync_projectiles(
    mut commands: Commands,
    backend: Res<RenderBackend>,
    game: Res<GameState>,
    assets: Res<VisualAssets>,
    mut state: ResMut<ProjectileRenderState>,
) {
    if *backend != RenderBackend::CpuFallback {
        return;
    }
    if state.generation != game.generation {
        for entity in state.entities.drain(..) {
            commands.entity(entity).despawn();
        }
        state.kinds.clear();
        state.generation = game.generation;
    }
    // CPU 回退路径允许按需把解析弹道视觉箭矢转成临时快照（性能不敏感，仅回退调试使用）。
    let mut visual_snaps: Vec<ProjectileSnapshot> = Vec::new();
    let snaps: &[ProjectileSnapshot] = if game.visual_arrows.is_empty() {
        &game.projectiles
    } else {
        visual_snaps.reserve(game.projectiles.len() + game.visual_arrows.len());
        visual_snaps.extend_from_slice(&game.projectiles);
        let tick_dt = 1.0 / game.tick_hz().max(1) as f32;
        for arrow in game.visual_arrows.iter() {
            let Some((pos, velocity)) = arrow_pose_at(
                arrow,
                game.tick_count,
                tick_dt,
                game.interp_time.clamp(0.0, tick_dt),
            ) else {
                continue;
            };
            visual_snaps.push(ProjectileSnapshot {
                kind: arrow.kind,
                team: TeamId(0),
                owner: UnitId(0),
                attacker: UnitKind::Archer,
                pos,
                velocity,
                launch_pitch: 0.0,
            });
        }
        &visual_snaps
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_fallback_mesh_uses_shared_model_parts() {
        for kind in UnitKind::ALL {
            let mesh = build_unit_mesh(0, kind);
            assert_eq!(
                mesh.count_vertices(),
                unit_parts(kind).len() * 24,
                "CPU 回退网格应严格由共享模型部件生成"
            );
        }
    }
}

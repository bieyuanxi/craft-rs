//! 鼠标/键盘指挥：框选、点选、移动/攻击/阵型/姿态指令与对局控制。

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use craft_core::TerrainQuery;
use craft_sim::{Formation, Order, Stance, UnitId};

use crate::camera::{RtsCamera, RtsCameraTag};
use crate::game::{GameState, MarkerKind, PLAYER_TEAM, restart_battle};

#[derive(Resource, Default)]
pub struct InputState {
    pub drag_start: Option<Vec2>,
    pub drag_current: Vec2,
}

const SELECT_CLICK_RADIUS: f32 = 18.0;
const ENEMY_CLICK_RADIUS: f32 = 18.0;
const DRAG_THRESHOLD: f32 = 6.0;

fn cursor_over_hud(cursor: Vec2) -> bool {
    cursor.x <= 800.0 && cursor.y <= 250.0
}

pub fn handle_battle_input(
    windows: Query<&Window, With<PrimaryWindow>>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    camera_q: Query<(&Camera, &GlobalTransform), With<RtsCameraTag>>,
    mut game: ResMut<GameState>,
    mut input: ResMut<InputState>,
    mut rts_camera: ResMut<RtsCamera>,
) {
    let Some(window) = windows.iter().next() else {
        return;
    };
    let Some((camera, cam_gt)) = camera_q.iter().next() else {
        return;
    };
    let cursor = window.cursor_position();
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let ui_blocked = cursor.is_some_and(cursor_over_hud);

    // 左键拖拽框选 / 点选。
    if mouse.just_pressed(MouseButton::Left) && !ui_blocked {
        if let Some(c) = cursor {
            input.drag_start = Some(c);
            input.drag_current = c;
        }
    }
    if mouse.pressed(MouseButton::Left) {
        if let Some(c) = cursor {
            input.drag_current = c;
        }
    }
    if mouse.just_released(MouseButton::Left) {
        if let (Some(start), Some(end)) = (input.drag_start.take(), cursor) {
            if start.distance(end) <= DRAG_THRESHOLD {
                select_click(&mut game, camera, cam_gt, end, shift);
            } else {
                select_box(&mut game, camera, cam_gt, start, end, shift);
            }
        }
    }

    // 右键：攻击移动 / 移动 / 集火敌方单位。
    if mouse.just_pressed(MouseButton::Right) && !ui_blocked && cursor.is_some() {
        let c = cursor.unwrap();
        let enemy = enemy_at_screen(&game, camera, cam_gt, c);
        if let Some(enemy_id) = enemy {
            let target_pos = game
                .units
                .iter()
                .find(|u| u.id == enemy_id)
                .map(|u| Vec2::new(u.pos.x, u.pos.z));
            let marker_pos = target_pos;
            game.issue_to_selected(
                Order::AttackTarget { target: enemy_id },
                Some(MarkerKind::Attack),
                marker_pos,
            );
        } else if let Some(ground) = cursor_ground(&game, camera, cam_gt, c) {
            let target = clamp_to_map(ground, game.map_size);
            let (order, kind) = if shift {
                (Order::Move { target }, MarkerKind::Move)
            } else {
                (Order::AttackMove { target }, MarkerKind::Attack)
            };
            game.issue_to_selected(order, Some(kind), Some(target));
        }
    }

    // 键盘指令。
    if keys.just_pressed(KeyCode::Space) {
        game.paused = !game.paused;
    }
    if keys.just_pressed(KeyCode::BracketLeft) {
        game.speed = (game.speed * 0.5).max(0.25);
    }
    if keys.just_pressed(KeyCode::BracketRight) {
        game.speed = (game.speed * 2.0).min(4.0);
    }
    if keys.just_pressed(KeyCode::KeyF) {
        let next = next_formation(game.current_formation);
        game.current_formation = next;
        game.issue_to_selected(Order::SetFormation(next), None, None);
    }
    if keys.just_pressed(KeyCode::KeyG) {
        let next = next_stance(game.current_stance);
        game.current_stance = next;
        game.issue_to_selected(Order::SetStance(next), None, None);
    }
    if keys.just_pressed(KeyCode::KeyX) {
        game.issue_to_selected(Order::Stop, None, None);
    }
    if keys.just_pressed(KeyCode::KeyH) {
        game.issue_to_selected(Order::Hold, None, None);
    }
    if keys.just_pressed(KeyCode::KeyC) || keys.just_pressed(KeyCode::KeyV) {
        if let Some(c) = cursor {
            if let Some(ground) = cursor_ground(&game, camera, cam_gt, c) {
                let target = clamp_to_map(ground, game.map_size);
                if keys.just_pressed(KeyCode::KeyC) {
                    game.issue_to_selected(
                        Order::Charge { target },
                        Some(MarkerKind::Charge),
                        Some(target),
                    );
                } else {
                    game.issue_to_selected(
                        Order::Retreat { target },
                        Some(MarkerKind::Retreat),
                        Some(target),
                    );
                }
            }
        }
    }
    if keys.just_pressed(KeyCode::KeyR) && game.winner.is_some() {
        restart_battle(&mut game);
        *rts_camera = RtsCamera::default();
        rts_camera.fit_to_map(game.map_size);
        input.drag_start = None;
    }
}

fn next_formation(cur: Formation) -> Formation {
    match cur {
        Formation::Line => Formation::Column,
        Formation::Column => Formation::Square,
        Formation::Square => Formation::Wedge,
        Formation::Wedge => Formation::Loose,
        Formation::Loose => Formation::Line,
    }
}

fn next_stance(cur: Stance) -> Stance {
    match cur {
        Stance::Aggressive => Stance::Defensive,
        Stance::Defensive => Stance::HoldFire,
        Stance::HoldFire => Stance::Aggressive,
    }
}

fn clamp_to_map(p: Vec3, map_size: usize) -> Vec2 {
    let m = map_size as f32 - 1.0;
    Vec2::new(p.x.clamp(1.0, m), p.z.clamp(1.0, m))
}

fn cursor_ground(
    game: &GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    cursor: Vec2,
) -> Option<Vec3> {
    let ray = camera.viewport_to_world(cam_gt, cursor).ok()?;
    let dir = ray.direction.as_vec3();
    if let Some(hit) = game.world.raycast(ray.origin, dir, 5000.0) {
        return Some(hit.point);
    }
    ray.plane_intersection_point(Vec3::ZERO, InfinitePlane3d::new(Vec3::Y))
}

fn screen_pos(
    camera: &Camera,
    cam_gt: &GlobalTransform,
    world_pos: Vec3,
) -> Option<Vec2> {
    camera.world_to_viewport(cam_gt, world_pos).ok()
}

fn enemy_at_screen(
    game: &GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    cursor: Vec2,
) -> Option<UnitId> {
    let mut best: Option<(f32, UnitId)> = None;
    for s in &game.units {
        if s.team == PLAYER_TEAM {
            continue;
        }
        let Some(sp) = screen_pos(camera, cam_gt, s.pos + Vec3::Y * 0.9) else {
            continue;
        };
        let d = sp.distance(cursor);
        if d <= ENEMY_CLICK_RADIUS && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, s.id));
        }
    }
    best.map(|(_, id)| id)
}

fn select_click(
    game: &mut GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    cursor: Vec2,
    add: bool,
) {
    let mut best: Option<(f32, UnitId)> = None;
    for s in &game.units {
        if s.team != PLAYER_TEAM {
            continue;
        }
        let Some(sp) = screen_pos(camera, cam_gt, s.pos + Vec3::Y * 0.8) else {
            continue;
        };
        let d = sp.distance(cursor);
        if d <= SELECT_CLICK_RADIUS && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, s.id));
        }
    }
    if !add {
        game.selection.clear();
    }
    if let Some((_, id)) = best {
        if add && game.selection.contains(&id) {
            game.selection.remove(&id);
        } else {
            game.selection.insert(id);
        }
    }
}

fn select_box(
    game: &mut GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    a: Vec2,
    b: Vec2,
    add: bool,
) {
    let min = a.min(b);
    let max = a.max(b);
    if !add {
        game.selection.clear();
    }
    for s in &game.units {
        if s.team != PLAYER_TEAM {
            continue;
        }
        let Some(sp) = screen_pos(camera, cam_gt, s.pos + Vec3::Y * 0.8) else {
            continue;
        };
        if sp.x >= min.x && sp.x <= max.x && sp.y >= min.y && sp.y <= max.y {
            game.selection.insert(s.id);
        }
    }
}

//! 鼠标/键盘指挥：框选、点选、移动/攻击/阵型/姿态指令与对局控制。

use bevy::prelude::*;
use bevy::ui::{ComputedNode, UiGlobalTransform};
use bevy::window::PrimaryWindow;

use craft_core::TerrainQuery;
use craft_sim::{Formation, Order, Stance, UnitId, UnitState};

use crate::camera::{RtsCamera, RtsCameraTag};
use crate::game::{GameState, MarkerKind, PLAYER_TEAM, restart_battle};
use crate::presentation::UnitSnapshot;
use crate::render::animation::compute_unit_pose;
use crate::render::models::unit_visual_def;
use crate::ui::HudText;

#[derive(Resource, Default)]
pub struct InputState {
    pub drag_start: Option<Vec2>,
    pub drag_current: Vec2,
}

/// 点选的最小屏幕命中半径（逻辑像素）：远景时仍保留足够的点击容错。
const SELECT_MIN_RADIUS: f32 = 14.0;
const DRAG_THRESHOLD: f32 = 6.0;

#[allow(clippy::too_many_arguments)]
pub fn handle_battle_input(
    windows: Query<&Window, With<PrimaryWindow>>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time>,
    camera_q: Query<(&Camera, &GlobalTransform), With<RtsCameraTag>>,
    hud_q: Query<(&ComputedNode, &UiGlobalTransform), With<HudText>>,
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
    // HUD 面板按实际布局尺寸拦截，避免硬编码大矩形把可见战场区域也一并屏蔽。
    let scale = window.scale_factor();
    let ui_blocked = cursor.is_some_and(|c| {
        let physical = c * scale;
        hud_q
            .iter()
            .any(|(node, transform)| node.contains_point(*transform, physical))
    });
    let clock = PoseClock {
        alpha: game.interp_alpha(),
        elapsed: time.elapsed_secs(),
    };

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
                select_click(&mut game, camera, cam_gt, end, shift, clock);
            } else {
                select_box(&mut game, camera, cam_gt, start, end, shift, clock);
            }
        }
    }

    // 右键：攻击移动 / 移动 / 集火敌方单位。
    if mouse.just_pressed(MouseButton::Right) && !ui_blocked && cursor.is_some() {
        let c = cursor.unwrap();
        let enemy = enemy_at_screen(&game, camera, cam_gt, c, clock);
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
            let target = clamp_to_map(ground, game.map_size_x, game.map_size_z);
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
                let target = clamp_to_map(ground, game.map_size_x, game.map_size_z);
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
        rts_camera.fit_to_game(&game);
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

fn clamp_to_map(p: Vec3, map_size_x: usize, map_size_z: usize) -> Vec2 {
    let mx = (map_size_x as f32 - 1.0).max(1.0);
    let mz = (map_size_z as f32 - 1.0).max(1.0);
    Vec2::new(p.x.clamp(1.0, mx), p.z.clamp(1.0, mz))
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

/// 当前帧渲染插值参数：命中判定与画面使用同一套插值位置。
#[derive(Clone, Copy)]
struct PoseClock {
    alpha: f32,
    elapsed: f32,
}

/// 单位在屏幕空间中的命中胶囊：脚底到头顶的投影线段，加上模型半宽对应的像素半径。
#[derive(Clone, Copy, Debug)]
struct UnitScreenShape {
    bottom: Vec2,
    top: Vec2,
    radius: f32,
}

impl UnitScreenShape {
    /// 返回光标到胶囊的相对距离（1.0 恰好在边缘），未命中返回 `None`。
    /// 点选使用最小屏幕半径容错；框选则使用模型真实轮廓半径，避免轻微拖动误选周围单位。
    fn point_hit_ratio(&self, cursor: Vec2) -> Option<f32> {
        let radius = self.radius.max(SELECT_MIN_RADIUS);
        let ratio = distance_point_to_segment(cursor, self.bottom, self.top) / radius;
        (ratio <= 1.0).then_some(ratio)
    }

    fn intersects_box(&self, min: Vec2, max: Vec2) -> bool {
        let expand = Vec2::splat(self.radius);
        segment_intersects_rect(self.bottom, self.top, min - expand, max + expand)
    }
}

fn distance_point_to_segment(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq <= 1e-8 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// 线段与轴对齐矩形是否相交（Liang–Barsky 裁剪）。
fn segment_intersects_rect(a: Vec2, b: Vec2, min: Vec2, max: Vec2) -> bool {
    let delta = b - a;
    let mut enter = 0.0_f32;
    let mut exit = 1.0_f32;
    for (origin, dir, lo, hi) in [(a.x, delta.x, min.x, max.x), (a.y, delta.y, min.y, max.y)] {
        if dir.abs() < 1e-6 {
            if origin < lo || origin > hi {
                return false;
            }
            continue;
        }
        let inv = 1.0 / dir;
        let mut t0 = (lo - origin) * inv;
        let mut t1 = (hi - origin) * inv;
        if t0 > t1 {
            std::mem::swap(&mut t0, &mut t1);
        }
        enter = enter.max(t0);
        exit = exit.min(t1);
        if enter > exit {
            return false;
        }
    }
    true
}

/// 在按 `UnitId` 升序排列的上一 tick 快照中，线性匹配当前单位。
struct PrevUnitCursor<'a> {
    units: &'a [UnitSnapshot],
    idx: usize,
}

impl<'a> PrevUnitCursor<'a> {
    fn new(units: &'a [UnitSnapshot]) -> Self {
        Self { units, idx: 0 }
    }

    fn prev_for(&mut self, s: &UnitSnapshot) -> Option<&'a UnitSnapshot> {
        while self.idx < self.units.len() && self.units[self.idx].id < s.id {
            self.idx += 1;
        }
        self.units
            .get(self.idx)
            .filter(|p| p.id == s.id && p.state != UnitState::Dead)
    }
}

/// 与渲染层一致的单位脚底基准位置：相邻快照插值 + 步态起伏/攻击前冲。
fn rendered_unit_base(s: &UnitSnapshot, prev: Option<&UnitSnapshot>, clock: PoseClock) -> Vec3 {
    let pose = compute_unit_pose(s, prev, clock.alpha, clock.elapsed);
    let yaw_q = Quat::from_rotation_y(pose.yaw);
    pose.pos + Vec3::new(0.0, pose.bob, 0.0) + yaw_q * Vec3::new(0.0, 0.0, pose.lunge)
}

fn unit_screen_shape(
    camera: &Camera,
    cam_gt: &GlobalTransform,
    s: &UnitSnapshot,
    base: Vec3,
) -> Option<UnitScreenShape> {
    let size = unit_visual_def(s.kind).lod2_size;
    let bottom = screen_pos(camera, cam_gt, base)?;
    let top = screen_pos(camera, cam_gt, base + Vec3::Y * size.y.max(0.4)).unwrap_or(bottom);
    // 将模型水平半宽沿相机右轴投影为屏幕像素半径，随缩放与透视自动适配体型。
    let right = cam_gt.rotation() * Vec3::X;
    let half_width = size.x.max(size.z) * 0.5;
    let radius = screen_pos(camera, cam_gt, base + right * half_width)
        .map(|edge| edge.distance(bottom))
        .unwrap_or(SELECT_MIN_RADIUS)
        .max(0.5);
    Some(UnitScreenShape {
        bottom,
        top,
        radius,
    })
}

fn pick_unit_at_screen(
    game: &GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    cursor: Vec2,
    want_player: bool,
    clock: PoseClock,
) -> Option<UnitId> {
    let mut prev_cursor = PrevUnitCursor::new(&game.prev_units);
    let mut best: Option<(f32, UnitId)> = None;
    for s in &game.units {
        if s.state == UnitState::Dead || (s.team == PLAYER_TEAM) != want_player {
            continue;
        }
        let prev = prev_cursor.prev_for(s);
        let base = rendered_unit_base(s, prev, clock);
        let Some(shape) = unit_screen_shape(camera, cam_gt, s, base) else {
            continue;
        };
        if let Some(ratio) = shape.point_hit_ratio(cursor)
            && best.is_none_or(|(best_ratio, _)| ratio < best_ratio)
        {
            best = Some((ratio, s.id));
        }
    }
    best.map(|(_, id)| id)
}

fn enemy_at_screen(
    game: &GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    cursor: Vec2,
    clock: PoseClock,
) -> Option<UnitId> {
    pick_unit_at_screen(game, camera, cam_gt, cursor, false, clock)
}

fn select_click(
    game: &mut GameState,
    camera: &Camera,
    cam_gt: &GlobalTransform,
    cursor: Vec2,
    add: bool,
    clock: PoseClock,
) {
    let hit = pick_unit_at_screen(game, camera, cam_gt, cursor, true, clock);
    if !add {
        game.selection.clear();
    }
    if let Some(id) = hit {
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
    clock: PoseClock,
) {
    let min = a.min(b);
    let max = a.max(b);
    if !add {
        game.selection.clear();
    }
    let mut prev_cursor = PrevUnitCursor::new(&game.prev_units);
    for s in &game.units {
        if s.team != PLAYER_TEAM || s.state == UnitState::Dead {
            continue;
        }
        let prev = prev_cursor.prev_for(s);
        let base = rendered_unit_base(s, prev, clock);
        let Some(shape) = unit_screen_shape(camera, cam_gt, s, base) else {
            continue;
        };
        if shape.intersects_box(min, max) {
            game.selection.insert(s.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(bottom: Vec2, top: Vec2, radius: f32) -> UnitScreenShape {
        UnitScreenShape {
            bottom,
            top,
            radius,
        }
    }

    #[test]
    fn clamp_to_map_uses_axis_specific_extents() {
        let high = clamp_to_map(Vec3::new(200.0, 0.0, 300.0), 128, 64);
        assert_eq!(high, Vec2::new(127.0, 63.0));
        let low = clamp_to_map(Vec3::new(-5.0, 0.0, -5.0), 128, 64);
        assert_eq!(low, Vec2::new(1.0, 1.0));
    }

    #[test]
    fn capsule_covers_tall_model_parts_away_from_anchor() {
        // 模拟近景高单位：脚底在屏幕下方，头顶在屏幕上方，半径 20px 大于最小容错半径。
        let s = shape(Vec2::new(100.0, 200.0), Vec2::new(100.0, 80.0), 20.0);
        // 命中躯干上部（距旧锚点 pos+0.8Y 较远，但落在模型轮廓内）。
        let ratio = s
            .point_hit_ratio(Vec2::new(106.0, 100.0))
            .expect("躯干应命中");
        assert!((ratio - 0.3).abs() < 1e-4);
        // 落在胶囊边缘视为命中，超出半径则不命中。
        assert!(s.point_hit_ratio(Vec2::new(120.0, 140.0)).is_some());
        assert!(s.point_hit_ratio(Vec2::new(120.5, 140.0)).is_none());
        // 脚底/头顶延长线上也按半径容错。
        assert!(s.point_hit_ratio(Vec2::new(100.0, 220.0)).is_some());
        assert!(s.point_hit_ratio(Vec2::new(100.0, 221.0)).is_none());
        // 模型很小时仍保留最小屏幕点击半径（14px）。
        let tiny = shape(Vec2::new(50.0, 50.0), Vec2::new(50.0, 46.0), 2.0);
        assert!(tiny.point_hit_ratio(Vec2::new(50.0, 64.0)).is_some());
        assert!(tiny.point_hit_ratio(Vec2::new(50.0, 65.0)).is_none());
    }

    #[test]
    fn box_select_intersects_model_silhouette_not_only_anchor() {
        let s = shape(Vec2::new(50.0, 260.0), Vec2::new(50.0, 120.0), 12.0);
        // 框只覆盖上半身，也应选中。
        assert!(s.intersects_box(Vec2::new(30.0, 100.0), Vec2::new(70.0, 160.0)));
        // 框在单位下方且远离半径范围，不应选中。
        assert!(!s.intersects_box(Vec2::new(30.0, 290.0), Vec2::new(70.0, 320.0)));
    }

    #[test]
    fn segment_rect_clipping_handles_inside_crossing_and_miss() {
        let min = Vec2::new(0.0, 0.0);
        let max = Vec2::new(10.0, 10.0);
        assert!(segment_intersects_rect(
            Vec2::new(2.0, 2.0),
            Vec2::new(8.0, 8.0),
            min,
            max
        ));
        assert!(segment_intersects_rect(
            Vec2::new(-5.0, 5.0),
            Vec2::new(15.0, 5.0),
            min,
            max
        ));
        assert!(!segment_intersects_rect(
            Vec2::new(11.0, 1.0),
            Vec2::new(20.0, 9.0),
            min,
            max
        ));
        assert!(!segment_intersects_rect(
            Vec2::new(2.0, -3.0),
            Vec2::new(8.0, -1.0),
            min,
            max
        ));
    }

    #[test]
    fn prev_cursor_matches_sorted_units_and_skips_dead_previous() {
        let snapshot = |id: u32, state: UnitState| UnitSnapshot {
            id: UnitId(id),
            team: PLAYER_TEAM,
            kind: craft_sim::UnitKind::Swordsman,
            pos: Vec3::ZERO,
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        };
        let prev = [
            snapshot(0, UnitState::Moving),
            snapshot(2, UnitState::Dead),
            snapshot(4, UnitState::Moving),
        ];
        let mut cursor = PrevUnitCursor::new(&prev);
        let current = [
            snapshot(1, UnitState::Moving),
            snapshot(2, UnitState::Moving),
            snapshot(4, UnitState::Moving),
            snapshot(5, UnitState::Moving),
        ];
        assert!(cursor.prev_for(&current[0]).is_none(), "新单位没有旧快照");
        assert!(
            cursor.prev_for(&current[1]).is_none(),
            "上一 tick 已阵亡的快照不参与插值"
        );
        let matched = cursor
            .prev_for(&current[2])
            .expect("应匹配到同一单位上一 tick");
        assert_eq!(matched.id, UnitId(4));
        assert!(cursor.prev_for(&current[3]).is_none());
    }
}

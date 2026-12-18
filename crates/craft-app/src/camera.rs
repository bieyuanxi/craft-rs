//! RTS 相机：平移、旋转、缩放，焦点贴合地形高度。

use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::prelude::*;

use crate::game::{GameState, MAP_SIZE};

#[derive(Component)]
pub struct RtsCameraTag;

#[derive(Resource)]
pub struct RtsCamera {
    pub focus: Vec3,
    pub yaw: f32,
    /// 俯仰角（相机相对水平面的仰角，弧度）。
    pub pitch: f32,
    pub distance: f32,
}

impl Default for RtsCamera {
    fn default() -> Self {
        Self {
            focus: Vec3::new(MAP_SIZE as f32 * 0.5, 12.0, MAP_SIZE as f32 * 0.5),
            yaw: std::f32::consts::PI,
            pitch: 0.95,
            distance: 108.0,
        }
    }
}

impl RtsCamera {
    pub const MIN_DISTANCE: f32 = 8.0;
    pub const MAX_DISTANCE: f32 = 420.0;
    pub const MIN_PITCH: f32 = 0.35;
    pub const MAX_PITCH: f32 = 1.45;

    pub fn eye(&self) -> Vec3 {
        let cp = self.pitch.cos();
        let offset = Vec3::new(self.yaw.sin() * cp, self.pitch.sin(), self.yaw.cos() * cp);
        self.focus + offset * self.distance
    }

    pub fn transform(&self) -> Transform {
        Transform::from_translation(self.eye()).looking_at(self.focus, Vec3::Y)
    }

    pub fn forward_ground(&self) -> Vec3 {
        let (s, c) = self.yaw.sin_cos();
        Vec3::new(-s, 0.0, -c)
    }

    pub fn right_ground(&self) -> Vec3 {
        let (s, c) = self.yaw.sin_cos();
        Vec3::new(c, 0.0, -s)
    }

    /// 按地图尺寸设置初始焦点与视距（192 内陆演示保持原构图，大场景拉远看全阵线）。
    pub fn fit_to_map(&mut self, map_size: usize) {
        let map = map_size as f32;
        self.focus = Vec3::new(map * 0.5, 12.0, map * 0.5);
        self.distance = if map_size > MAP_SIZE + 32 {
            (map * 0.62).min(Self::MAX_DISTANCE)
        } else {
            108.0
        };
    }
}

pub fn setup_camera_and_light(mut commands: Commands, camera: Res<RtsCamera>) {
    commands.spawn((
        Camera3d::default(),
        RtsCameraTag,
        camera.transform(),
    ));
    commands.insert_resource(GlobalAmbientLight {
        color: Color::srgb(0.72, 0.78, 0.9),
        brightness: 420.0,
        ..default()
    });
    commands.spawn((
        DirectionalLight {
            illuminance: 11_000.0,
            ..default()
        },
        Transform::from_xyz(40.0, 90.0, 20.0).looking_at(Vec3::new(96.0, 0.0, 96.0), Vec3::Y),
    ));
}

/// 启动时按场景地图尺寸调整相机焦点与初始视距（大场景拉远看全阵线）。
pub fn fit_camera_to_scene(game: Res<GameState>, mut cam: ResMut<RtsCamera>) {
    cam.fit_to_map(game.map_size);
}

#[allow(clippy::too_many_arguments)]
pub fn camera_controls(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mut wheel: MessageReader<MouseWheel>,
    game: Res<GameState>,
    mut cam: ResMut<RtsCamera>,
    mut cameras: Query<&mut Transform, With<RtsCameraTag>>,
) {
    let dt = time.delta_secs().min(0.1);
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let pan_speed = (cam.distance * 0.9).clamp(18.0, 150.0) * if shift { 2.0 } else { 1.0 };

    let mut pan = Vec3::ZERO;
    if keys.pressed(KeyCode::KeyW) || keys.pressed(KeyCode::ArrowUp) {
        pan += cam.forward_ground();
    }
    if keys.pressed(KeyCode::KeyS) || keys.pressed(KeyCode::ArrowDown) {
        pan -= cam.forward_ground();
    }
    if keys.pressed(KeyCode::KeyD) || keys.pressed(KeyCode::ArrowRight) {
        pan += cam.right_ground();
    }
    if keys.pressed(KeyCode::KeyA) || keys.pressed(KeyCode::ArrowLeft) {
        pan -= cam.right_ground();
    }
    if pan.length_squared() > 0.0 {
        cam.focus += pan.normalize() * pan_speed * dt;
    }

    let rotate_speed = 1.6;
    if keys.pressed(KeyCode::KeyQ) {
        cam.yaw += rotate_speed * dt;
    }
    if keys.pressed(KeyCode::KeyE) {
        cam.yaw -= rotate_speed * dt;
    }
    if keys.pressed(KeyCode::Comma) {
        cam.pitch = (cam.pitch + 0.9 * dt).clamp(RtsCamera::MIN_PITCH, RtsCamera::MAX_PITCH);
    }
    if keys.pressed(KeyCode::Period) {
        cam.pitch = (cam.pitch - 0.9 * dt).clamp(RtsCamera::MIN_PITCH, RtsCamera::MAX_PITCH);
    }

    for ev in wheel.read() {
        let dy = match ev.unit {
            MouseScrollUnit::Line => ev.y,
            MouseScrollUnit::Pixel => ev.y / 40.0,
        };
        cam.distance = (cam.distance * (1.0 - dy * 0.1))
            .clamp(RtsCamera::MIN_DISTANCE, RtsCamera::MAX_DISTANCE);
    }

    let map = game.map_size as f32;
    cam.focus.x = cam.focus.x.clamp(2.0, map - 2.0);
    cam.focus.z = cam.focus.z.clamp(2.0, map - 2.0);
    let gx = cam.focus.x.floor() as i32;
    let gz = cam.focus.z.floor() as i32;
    let ground = game
        .world
        .surface_top(gx, gz, game.world_height as i32)
        .unwrap_or(10.0);
    cam.focus.y = ground + 1.5;

    for mut transform in &mut cameras {
        let mut eye = cam.eye();
        let ex = eye.x.floor() as i32;
        let ez = eye.z.floor() as i32;
        let eye_ground = game
            .world
            .surface_top(ex, ez, game.world_height as i32)
            .unwrap_or(10.0);
        if eye.y < eye_ground + 1.4 {
            eye.y = eye_ground + 1.4;
        }
        *transform = Transform::from_translation(eye).looking_at(cam.focus, Vec3::Y);
    }
}

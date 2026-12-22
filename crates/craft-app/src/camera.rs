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
    /// 滚轮缩放的目标视距；`distance` 每帧向该值平滑过渡，避免滚轮逐格跳变。
    pub target_distance: f32,
}

impl Default for RtsCamera {
    fn default() -> Self {
        Self {
            focus: Vec3::new(MAP_SIZE as f32 * 0.5, 12.0, MAP_SIZE as f32 * 0.5),
            yaw: std::f32::consts::PI,
            pitch: 0.95,
            distance: 108.0,
            target_distance: 108.0,
        }
    }
}

/// 相机缩放平滑速率（1/s）：指数逼近目标视距。
const ZOOM_SMOOTH_RATE: f32 = 12.0;

/// 将当前视距以指数缓动逼近目标视距，消除滚轮逐格缩放造成的阶梯感。
pub(crate) fn smooth_zoom_distance(current: &mut f32, target: f32, dt: f32) {
    let t = 1.0 - (-ZOOM_SMOOTH_RATE * dt.max(0.0)).exp();
    *current += (target - *current) * t;
    if (*current - target).abs() < 0.005 {
        *current = target;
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

    /// 按当前对局地图重置初始焦点、视距与固定水平面：
    /// 焦点 y 取地图中心地表高度 + 1.5，平移期间保持不变，避免镜头随体素地形起伏上下颠簸。
    pub fn fit_to_game(&mut self, game: &GameState) {
        let map_x = game.map_size_x;
        let map_z = game.map_size_z;
        let gx = (map_x / 2) as i32;
        let gz = (map_z / 2) as i32;
        let ground = game
            .world
            .surface_top(gx, gz, game.world_height as i32)
            .unwrap_or(10.0);
        self.focus = Vec3::new(map_x as f32 * 0.5, ground + 1.5, map_z as f32 * 0.5);
        let extent = map_x.max(map_z);
        self.distance = if extent > MAP_SIZE + 32 {
            (extent as f32 * 0.62).min(Self::MAX_DISTANCE)
        } else {
            108.0
        };
        self.target_distance = self.distance;
    }

    /// 将相机焦点水平夹到当前地图内部（X/Z 按实际边长分别夹紧）。
    #[inline]
    pub fn clamp_focus_to_map(&mut self, map_size_x: usize, map_size_z: usize) {
        let max_x = (map_size_x as f32 - 2.0).max(2.0);
        let max_z = (map_size_z as f32 - 2.0).max(2.0);
        self.focus.x = self.focus.x.clamp(2.0, max_x);
        self.focus.z = self.focus.z.clamp(2.0, max_z);
    }

    /// 用环境变量覆盖初始相机机位，便于性能基准固定近景/远景视角：
    /// `CRAFT_CAM_FOCUS_X` / `CRAFT_CAM_FOCUS_Y` / `CRAFT_CAM_FOCUS_Z`、
    /// `CRAFT_CAM_YAW`、`CRAFT_CAM_PITCH`、`CRAFT_CAM_DIST`。
    /// 只覆盖显式设置的项；未设置 `CRAFT_CAM_FOCUS_Y` 时按新焦点的地表高度自动取 y。
    pub fn apply_env_override(&mut self, game: &GameState) {
        fn parse(name: &str) -> Option<f32> {
            std::env::var(name)
                .ok()?
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
        }
        let fx = parse("CRAFT_CAM_FOCUS_X");
        let fz = parse("CRAFT_CAM_FOCUS_Z");
        let fy = parse("CRAFT_CAM_FOCUS_Y");
        if let Some(x) = fx {
            self.focus.x = x;
        }
        if let Some(z) = fz {
            self.focus.z = z;
        }
        if let Some(y) = fy {
            self.focus.y = y;
        } else if fx.is_some() || fz.is_some() {
            let gx = (self.focus.x.floor() as i32)
                .clamp(0, game.map_size_x.saturating_sub(1) as i32);
            let gz = (self.focus.z.floor() as i32)
                .clamp(0, game.map_size_z.saturating_sub(1) as i32);
            let ground = game
                .world
                .surface_top(gx, gz, game.world_height as i32)
                .unwrap_or(10.0);
            self.focus.y = ground + 1.5;
        }
        if let Some(yaw) = parse("CRAFT_CAM_YAW") {
            self.yaw = yaw;
        }
        if let Some(pitch) = parse("CRAFT_CAM_PITCH") {
            self.pitch = pitch.clamp(Self::MIN_PITCH, Self::MAX_PITCH);
        }
        if let Some(dist) = parse("CRAFT_CAM_DIST") {
            self.distance = dist.clamp(Self::MIN_DISTANCE, Self::MAX_DISTANCE);
            self.target_distance = self.distance;
        }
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

/// 启动时按场景地图尺寸与中心地表调整相机焦点与初始视距（大场景拉远看全阵线）。
pub fn fit_camera_to_scene(game: Res<GameState>, mut cam: ResMut<RtsCamera>) {
    cam.fit_to_game(&game);
    cam.apply_env_override(&game);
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
        cam.target_distance = (cam.target_distance * (1.0 - dy * 0.1))
            .clamp(RtsCamera::MIN_DISTANCE, RtsCamera::MAX_DISTANCE);
    }
    let zoom_target = cam.target_distance;
    smooth_zoom_distance(&mut cam.distance, zoom_target, dt);

    cam.clamp_focus_to_map(game.map_size_x, game.map_size_z);
    // 注意：平移时不能按焦点所在地形实时改写 focus.y。体素地形高度是整数台阶，
    // 且相机 eye() 以 focus 为基准等量平移，会导致整个画面随地形上下跳动。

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

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_scene() -> craft_game::SceneConfig {
        craft_game::parse_scene(
            r#"SceneConfig(
                name: "相机测试",
                seed: 11,
                tick_hz: 32,
                map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 2.0),
                teams: [
                    TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                    TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
                ],
                deployments: [
                    DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 1, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (1.0, 1.0), order: Hold),
                    DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 1, squads_x: 1, squads_z: 1, origin: (40.0, 40.0), stride: (1.0, 1.0), order: Hold),
                ],
            )"#,
        )
        .expect("测试场景应可解析")
    }

    #[test]
    fn fit_to_game_freezes_focus_height_from_center_ground() {
        let game = GameState::from_scene(&tiny_scene()).expect("测试对局应可构建");
        let mut cam = RtsCamera::default();
        cam.fit_to_game(&game);
        let ground = game
            .world
            .surface_top(32, 32, game.world_height as i32)
            .expect("地图中心应有地表");
        assert!((cam.focus.y - (ground + 1.5)).abs() < 1e-5);
        // 水平平移只改变焦点 x/z，eye 高度与朝向保持不变（不随地形上下颠簸）。
        let eye_before = cam.eye();
        let rot_before = cam.transform().rotation;
        cam.focus.x += 12.0;
        cam.focus.z -= 7.0;
        let eye_after = cam.eye();
        assert!((eye_after.y - eye_before.y).abs() < 1e-5);
        assert!(
            rot_before.dot(cam.transform().rotation).abs() > 0.999_999,
            "水平平移不应改变相机朝向"
        );
        assert!(
            (cam.target_distance - cam.distance).abs() < 1e-5,
            "重置镜头后目标视距应与当前视距同步"
        );
    }

    #[test]
    fn smooth_zoom_eases_toward_target_without_steps() {
        let dt = 1.0 / 60.0;
        let mut distance = 100.0;
        let target = 50.0;
        smooth_zoom_distance(&mut distance, target, dt);
        // 单帧只逼近一部分，不应直接跳到目标值。
        assert!(
            distance < 100.0 && distance > 80.0,
            "单帧缩放应平滑过渡: {distance}"
        );
        for _ in 0..120 {
            smooth_zoom_distance(&mut distance, target, dt);
        }
        assert!(
            (distance - target).abs() < 0.01,
            "持续若干帧后应收敛到目标视距: {distance}"
        );
    }

    fn non_square_scene() -> craft_game::SceneConfig {
        craft_game::parse_scene(
            r#"SceneConfig(
                name: "非正方形相机测试",
                seed: 11,
                tick_hz: 32,
                map: MapConfig(seed: 7, size_x: 128, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 2.0),
                teams: [
                    TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                    TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
                ],
                deployments: [
                    DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 1, squads_x: 1, squads_z: 1, origin: (20.0, 12.0), stride: (1.0, 1.0), order: Hold),
                    DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 1, squads_x: 1, squads_z: 1, origin: (100.0, 48.0), stride: (1.0, 1.0), order: Hold),
                ],
            )"#,
        )
        .expect("非正方形相机测试场景应可解析")
    }

    #[test]
    fn fit_to_game_centers_non_square_map_and_faces_into_battlefield() {
        let game = GameState::from_scene(&non_square_scene()).expect("测试对局应可构建");
        assert_eq!(game.map_size_x, 128);
        assert_eq!(game.map_size_z, 64);
        let mut cam = RtsCamera::default();
        cam.fit_to_game(&game);
        assert!((cam.focus.x - 64.0).abs() < 1e-4, "焦点应在 X 中心");
        assert!((cam.focus.z - 32.0).abs() < 1e-4, "焦点应在 Z 中心而非 64");
        let ground = game
            .world
            .surface_top(64, 32, game.world_height as i32)
            .expect("地图中心应有地表");
        assert!((cam.focus.y - (ground + 1.5)).abs() < 1e-5);
        // 默认 yaw=π：相机位于焦点南侧（z 更小）并朝 +Z 看向战场中心。
        let eye = cam.eye();
        assert!(
            (eye.x - cam.focus.x).abs() < 1e-3 && eye.z < cam.focus.z,
            "eye={eye:?} focus={:?}",
            cam.focus
        );
        let forward = cam.transform().rotation * Vec3::new(0.0, 0.0, -1.0);
        assert!(
            forward.z > 0.5 && forward.x.abs() < 1e-3,
            "相机应朝 +Z: {forward:?}"
        );
    }

    #[test]
    fn clamp_focus_to_map_uses_independent_x_and_z_extents() {
        let mut cam = RtsCamera {
            focus: Vec3::new(-50.0, 10.0, 999.0),
            ..Default::default()
        };
        cam.clamp_focus_to_map(1536, 512);
        assert_eq!(cam.focus.x, 2.0);
        assert_eq!(cam.focus.z, 510.0);
        let mut cam = RtsCamera {
            focus: Vec3::new(9999.0, 10.0, -50.0),
            ..Default::default()
        };
        cam.clamp_focus_to_map(1536, 512);
        assert_eq!(cam.focus.x, 1534.0);
        assert_eq!(cam.focus.z, 2.0);
    }
}

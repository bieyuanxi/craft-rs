//! 兵种动作回归台（`craft-app --anim-lab`）：
//! 独立于战斗模拟，切换兵种并单独播放待机/移动/转向/攻击动作，用于动作调试与视觉回归。

use std::collections::VecDeque;
use std::f32::consts::TAU;

use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::prelude::*;
use bevy::text::{FontSize, FontSource};
use bevy::window::PrimaryWindow;

use craft_core::{TeamId, UnitId};
use craft_sim::{
    ROSE_SPIN_DURATION, UnitArchetype, UnitKind, UnitState, WeaponMode, typical_launch_pitch,
};

use crate::presentation::UnitSnapshot;

use crate::render::{InstancedRenderData, RenderBackend, RenderCamera};
use crate::ui::UiFont;

/// 近战/火炮动作循环周期（秒）：攻击动作结束后间隔一段时间再次出手。
const ATTACK_CYCLE: f32 = 1.6;

/// 各兵种攻击展示周期：弓手与真实攻击间隔一致，回车动作正好在放箭时刻回绕。
fn attack_cycle_for(kind: UnitKind, weapon_mode: WeaponMode) -> f32 {
    let weapon = kind.active_weapon(weapon_mode);
    if weapon.action.fixed_attack_duration.is_none() {
        let interval = weapon.interval;
        if interval.is_finite() && interval > 0.0 {
            return interval;
        }
    }
    ATTACK_CYCLE
}
/// 移动动作步态展示周期（秒）：回归台原地播放，不产生实际位移。
const MOVE_CYCLE: f32 = 0.70;
/// 玫瑰骑士技能演示循环（旋转大剑 0.65s + 收势 1.55s）。
const SKILL_CYCLE: f32 = 2.20;
/// 转向动作角速度（弧度/秒）。
const TURN_RATE: f32 = 1.5;

/// 回归台可切换的兵种顺序（直接复用兵种目录）。
pub const LAB_KINDS: [UnitKind; UnitKind::COUNT] = UnitKind::ALL;

/// 回归台可播放的独立动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabAction {
    Idle,
    Move,
    Turn,
    Attack,
    /// 骑兵/长矛兵冲锋演示：以提速后的步频原地播放并保持冲锋值 1.0。
    Charge,
    /// 技能演示：玫瑰骑士播放「旋转大剑」完整旋转动作。
    Skill,
}

impl LabAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "待机",
            Self::Move => "移动",
            Self::Turn => "转向",
            Self::Attack => "攻击",
            Self::Charge => "冲锋",
            Self::Skill => "技能",
        }
    }
}

pub fn kind_label(kind: UnitKind) -> &'static str {
    kind.display_name()
}

fn state_label(state: UnitState) -> &'static str {
    match state {
        UnitState::Idle => "待机",
        UnitState::Moving => "移动",
        UnitState::Attacking => "攻击",
        UnitState::Routing => "溃逃",
        UnitState::Dead => "阵亡",
    }
}

/// 回归台状态：当前兵种、动作与连续动作时间。
#[derive(Resource)]
pub struct AnimLab {
    pub kind: UnitKind,
    pub action: LabAction,
    /// 当前动作已经播放的时间（秒，受速度倍率影响）。
    pub time: f32,
    pub paused: bool,
    pub speed: f32,
    /// 由动作推导出的姿态（写入渲染快照）。
    pub pos: Vec3,
    pub yaw: f32,
    pub state: UnitState,
    pub attack_elapsed: f32,
    /// 冲锋值（0..=1，骑兵/长矛兵），由冲锋动作或正常动作设为 0。
    pub charge: f32,
    /// 弓手攻击演示时的实际发射俯仰角（弧度，向上为正），由兵种默认弹道在典型交战距离求得。
    pub aim_pitch: f32,
    /// 玫瑰骑士旋转大剑进度（0..=1），仅在「技能」动作的旋转阶段非零。
    pub spin_progress: f32,
    /// 当前武器模式（弓骑兵可切换弓/短剑）。
    pub weapon_mode: WeaponMode,
    /// 换武器过渡进度（0..=1）。
    pub weapon_swap_progress: f32,
    /// 换武器过渡剩余时间（秒）。
    pub swap_timer: f32,
}

impl Default for AnimLab {
    fn default() -> Self {
        Self {
            kind: UnitKind::Swordsman,
            action: LabAction::Idle,
            time: 0.0,
            paused: false,
            speed: 1.0,
            pos: Vec3::ZERO,
            yaw: 0.0,
            state: UnitState::Idle,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            swap_timer: 0.0,
        }
    }
}

/// 从环境变量构造初始回归台状态，便于脚本化截图回归：
/// `CRAFT_LAB_KIND=1..9`（或 swordsman/archer/cavalry/cannon/higharc/spearman/roseknight/horsearcher/firepot），
/// 双武器兵种可用 `CRAFT_LAB_WEAPON=bow|sword` 与 `CRAFT_LAB_SWAP=0..1` 预览换武器、
/// `CRAFT_LAB_ACTION=1..6`（或 idle/move/turn/attack/charge/skill）、`CRAFT_LAB_TIME=<秒>`（暂停在该时刻）。
/// 相机角度可用 `CRAFT_LAB_CAM_YAW` / `CRAFT_LAB_CAM_PITCH` / `CRAFT_LAB_CAM_DIST` 覆盖（等价于 A/D/W/S/滚轮）。
pub fn lab_from_env() -> AnimLab {
    let mut lab = AnimLab::default();
    if let Ok(raw) = std::env::var("CRAFT_LAB_KIND") {
        let key = raw.trim().to_ascii_lowercase();
        lab.kind = match key.parse::<usize>() {
            Ok(index) if (1..=UnitKind::ALL.len()).contains(&index) => UnitKind::ALL[index - 1],
            _ => UnitKind::from_id(&key).unwrap_or(lab.kind),
        };
    }
    if let Ok(raw) = std::env::var("CRAFT_LAB_ACTION") {
        let key = raw.trim().to_ascii_lowercase();
        let action = match key.as_str() {
            "1" | "idle" => Some(LabAction::Idle),
            "2" | "move" => Some(LabAction::Move),
            "3" | "turn" => Some(LabAction::Turn),
            "4" | "attack" => Some(LabAction::Attack),
            "5" | "charge" => Some(LabAction::Charge),
            "6" | "skill" => Some(LabAction::Skill),
            _ => None,
        };
        if let Some(action) = action {
            lab.set_action(action);
        }
    }
    if let Ok(raw) = std::env::var("CRAFT_LAB_WEAPON") {
        if raw.trim().eq_ignore_ascii_case("sword") {
            lab.weapon_mode = WeaponMode::Sword;
        } else if raw.trim().eq_ignore_ascii_case("bow") {
            lab.weapon_mode = WeaponMode::Bow;
        }
    }
    if let Ok(raw) = std::env::var("CRAFT_LAB_SWAP")
        && let Ok(v) = raw.trim().parse::<f32>()
        && v.is_finite()
    {
        lab.weapon_swap_progress = v.clamp(0.0, 1.0);
    }
    if let Ok(raw) = std::env::var("CRAFT_LAB_TIME")
        && let Ok(t) = raw.trim().parse::<f32>()
        && t.is_finite()
        && t >= 0.0
    {
        lab.time = t;
        lab.paused = true;
        lab.update_pose();
    }
    lab
}

impl AnimLab {
    /// 切换动作并从动作起始帧重新播放。
    pub fn set_action(&mut self, action: LabAction) {
        self.action = action;
        self.reset_action();
    }

    /// 重置当前动作时间与姿态。
    pub fn reset_action(&mut self) {
        self.time = 0.0;
        self.update_pose();
    }

    /// 切换到相邻兵种并重置当前动作，便于对比不同兵种同一动作。
    pub fn cycle_kind(&mut self, delta: i32) {
        let cur = LAB_KINDS
            .iter()
            .position(|k| *k == self.kind)
            .unwrap_or(0) as i32;
        let n = LAB_KINDS.len() as i32;
        let next = (cur + delta).rem_euclid(n) as usize;
        self.kind = LAB_KINDS[next];
        self.reset_action();
    }

    /// 切换双武器兵种的当前武器模式并播放换武器过渡。
    pub fn toggle_weapon(&mut self) {
        if self.kind.def().secondary_weapon.is_none() {
            return;
        }
        self.weapon_mode = match self.weapon_mode {
            WeaponMode::Bow => WeaponMode::Sword,
            WeaponMode::Sword => WeaponMode::Bow,
        };
        let swap_time = self
            .kind
            .def()
            .skirmisher
            .map(|sk| sk.swap_time)
            .unwrap_or(0.30)
            .max(0.05);
        self.swap_timer = swap_time;
        self.weapon_swap_progress = 0.0;
    }

    /// 推进动作时间（暂停时不推进）。
    pub fn advance(&mut self, dt: f32) {
        if self.paused {
            return;
        }
        let step = dt.max(0.0) * self.speed;
        self.time += step;
        if self.swap_timer > 0.0 {
            let swap_time = self
                .kind
                .def()
                .skirmisher
                .map(|sk| sk.swap_time)
                .unwrap_or(0.30)
                .max(0.05);
            self.swap_timer = (self.swap_timer - step).max(0.0);
            self.weapon_swap_progress = if self.swap_timer > 0.0 {
                (1.0 - self.swap_timer / swap_time).clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        self.update_pose();
    }

    /// 根据当前动作与时间计算单位姿态。
    pub fn update_pose(&mut self) {
        self.charge = 0.0;
        self.aim_pitch = 0.0;
        self.spin_progress = 0.0;
        match self.action {
            LabAction::Idle => {
                self.pos = Vec3::ZERO;
                self.yaw = 0.0;
                self.state = UnitState::Idle;
                self.attack_elapsed = f32::INFINITY;
            }
            LabAction::Move => {
                // 原地踏步/行走动画，不实际移动位置。
                self.pos = Vec3::ZERO;
                self.yaw = 0.0;
                self.state = UnitState::Moving;
                self.attack_elapsed = f32::INFINITY;
            }
            LabAction::Turn => {
                self.pos = Vec3::ZERO;
                self.yaw = self.time * TURN_RATE;
                self.state = UnitState::Idle;
                self.attack_elapsed = f32::INFINITY;
            }
            LabAction::Attack => {
                self.pos = Vec3::ZERO;
                self.yaw = 0.0;
                let cycle_time = attack_cycle_for(self.kind, self.weapon_mode);
                let cycle = self.time.rem_euclid(cycle_time);
                self.attack_elapsed = cycle;
                self.state = if cycle < 0.5 {
                    UnitState::Attacking
                } else {
                    UnitState::Idle
                };
                self.aim_pitch = if matches!(
                    self.kind.def().archetype,
                    UnitArchetype::RangedBow | UnitArchetype::RangedHighArc
                ) || (self.kind.def().archetype == UnitArchetype::MountedArcher
                    && self.weapon_mode == WeaponMode::Bow)
                {
                    let distance = self.kind.default_stats().attack_range * 0.7;
                    typical_launch_pitch(self.kind, distance, 9.8)
                } else {
                    0.0
                };
            }
            LabAction::Charge => {
                // 原地播放冲锋姿态（骑兵前倾压枪、长矛兵平端长矛前指），不实际移动位置。
                self.pos = Vec3::ZERO;
                self.yaw = 0.0;
                self.state = UnitState::Moving;
                self.attack_elapsed = f32::INFINITY;
                self.charge = if self.kind.def().can_charge { 1.0 } else { 0.0 };
            }
            LabAction::Skill => {
                // 原地演示旋转大剑：前 0.65s 为旋转阶段，其余时间收势待机。
                self.pos = Vec3::ZERO;
                self.yaw = 0.0;
                self.attack_elapsed = f32::INFINITY;
                let cycle = self.time.rem_euclid(SKILL_CYCLE);
                if cycle < ROSE_SPIN_DURATION {
                    self.spin_progress = (cycle / ROSE_SPIN_DURATION).clamp(0.0, 1.0);
                    self.state = UnitState::Attacking;
                } else {
                    self.state = UnitState::Idle;
                }
            }
        }
    }

    /// 构造当前单帧渲染快照（固定蓝方、满血）。
    pub fn snapshot(&self) -> UnitSnapshot {
        UnitSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: self.kind,
            pos: self.pos,
            yaw: self.yaw,
            hp_ratio: 1.0,
            morale: 1.0,
            state: self.state,
            attack_elapsed: self.attack_elapsed,
            charge: self.charge,
            aim_pitch: self.aim_pitch,
            spin_progress: self.spin_progress,
            weapon_mode: self.weapon_mode,
            weapon_swap_progress: self.weapon_swap_progress,
            burn_ratio: 0.0,
        }
    }

    /// 当前动作进度（0..=1），用于 HUD 显示。
    pub fn action_progress(&self) -> f32 {
        match self.action {
            LabAction::Attack => {
                let cycle_time = attack_cycle_for(self.kind, self.weapon_mode);
                self.time.rem_euclid(cycle_time) / cycle_time
            }
            LabAction::Turn => (self.time * TURN_RATE).rem_euclid(TAU) / TAU,
            LabAction::Move => self.time.rem_euclid(MOVE_CYCLE) / MOVE_CYCLE,
            LabAction::Charge => (self.time * 1.35).rem_euclid(MOVE_CYCLE) / MOVE_CYCLE,
            LabAction::Skill => self.time.rem_euclid(SKILL_CYCLE) / SKILL_CYCLE,
            LabAction::Idle => 0.0,
        }
    }
}

/// 回归台相机（独立于主对局 RTS 相机，固定围绕原点观察动作）。
#[derive(Resource)]
pub struct LabCamera {
    pub focus: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    /// 滚轮缩放的目标视距；`distance` 平滑逼近该值。
    pub target_distance: f32,
}

impl Default for LabCamera {
    fn default() -> Self {
        Self {
            focus: Vec3::new(0.0, 0.85, 0.0),
            // 从前方偏右观察，可同时看清 +X 侧武器（剑/弓/骑枪）与正面轮廓。
            yaw: 0.55,
            pitch: 0.40,
            distance: 5.2,
            target_distance: 5.2,
        }
    }
}

/// 从环境变量覆盖回归台相机角度/距离，便于脚本化多角度截图回归。
pub fn lab_camera_from_env() -> LabCamera {
    let mut cam = LabCamera::default();
    if let Ok(raw) = std::env::var("CRAFT_LAB_CAM_YAW")
        && let Ok(v) = raw.trim().parse::<f32>()
        && v.is_finite()
    {
        cam.yaw = v;
    }
    if let Ok(raw) = std::env::var("CRAFT_LAB_CAM_PITCH")
        && let Ok(v) = raw.trim().parse::<f32>()
        && v.is_finite()
    {
        cam.pitch = v.clamp(0.10, 1.35);
    }
    if let Ok(raw) = std::env::var("CRAFT_LAB_CAM_DIST")
        && let Ok(v) = raw.trim().parse::<f32>()
        && v.is_finite()
    {
        cam.distance = v.clamp(2.0, 12.0);
        cam.target_distance = cam.distance;
    }
    cam
}

impl LabCamera {
    pub fn eye(&self) -> Vec3 {
        let cp = self.pitch.cos();
        let offset = Vec3::new(self.yaw.sin() * cp, self.pitch.sin(), self.yaw.cos() * cp);
        self.focus + offset * self.distance
    }

    pub fn transform(&self) -> Transform {
        Transform::from_translation(self.eye()).looking_at(self.focus, Vec3::Y)
    }
}

#[derive(Component)]
pub(crate) struct LabCameraTag;

#[derive(Component)]
pub(crate) struct LabHudText;

/// 回归台场景：地面、中央台座、前向（+Z）参考箭头、相机与光照。
pub fn setup_lab_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    camera: Res<LabCamera>,
) {
    let ground_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.40, 0.58, 0.34),
        perceptual_roughness: 0.95,
        metallic: 0.0,
        ..default()
    });
    let pad_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.30, 0.36, 0.32),
        perceptual_roughness: 0.90,
        metallic: 0.0,
        ..default()
    });
    let marker_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.95, 0.78, 0.25),
        perceptual_roughness: 0.80,
        metallic: 0.0,
        ..default()
    });

    commands.spawn((
        Mesh3d(meshes.add(Cuboid::new(40.0, 0.2, 40.0))),
        MeshMaterial3d(ground_mat),
        Transform::from_xyz(0.0, -0.15, 0.0),
    ));
    commands.spawn((
        Mesh3d(meshes.add(Cuboid::new(6.6, 0.06, 6.6))),
        MeshMaterial3d(pad_mat),
        Transform::from_xyz(0.0, -0.03, 0.0),
    ));
    // 前向参考箭头（世界 +Z）：移动/转向动作时用于对照单位朝向。
    commands.spawn((
        Mesh3d(meshes.add(Cuboid::new(0.10, 0.02, 1.10))),
        MeshMaterial3d(marker_mat.clone()),
        Transform::from_xyz(0.0, 0.02, 1.45),
    ));
    for side in [-1.0_f32, 1.0] {
        commands.spawn((
            Mesh3d(meshes.add(Cuboid::new(0.10, 0.02, 0.42))),
            MeshMaterial3d(marker_mat.clone()),
            Transform::from_xyz(side * 0.15, 0.02, 0.98)
                .with_rotation(Quat::from_rotation_y(side * 0.65)),
        ));
    }

    commands.spawn((
        Camera3d::default(),
        LabCameraTag,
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
        Transform::from_xyz(-56.0, 90.0, -76.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

pub fn setup_lab_hud(mut commands: Commands, ui_font: Res<UiFont>) {
    commands.spawn((
        Text::new("动作回归台加载中..."),
        TextFont {
            font: FontSource::Handle(ui_font.0.clone()),
            font_size: FontSize::Px(14.0),
            ..default()
        },
        TextColor(Color::srgb(0.93, 0.96, 0.92)),
        Node {
            position_type: PositionType::Absolute,
            top: px(8),
            left: px(8),
            padding: px(10).all(),
            max_width: px(900),
            ..default()
        },
        BackgroundColor(Color::srgba(0.02, 0.03, 0.05, 0.72)),
        LabHudText,
    ));
}

/// 键盘/滚轮输入：Q/E 切换兵种、A/D 旋转镜头，数字键切换动作，W/S 俯仰、滚轮缩放。
pub fn lab_controls(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mut wheel: MessageReader<MouseWheel>,
    mut lab: ResMut<AnimLab>,
    mut cam: ResMut<LabCamera>,
) {
    if keys.just_pressed(KeyCode::Digit1) {
        lab.set_action(LabAction::Idle);
    }
    if keys.just_pressed(KeyCode::Digit2) {
        lab.set_action(LabAction::Move);
    }
    if keys.just_pressed(KeyCode::Digit3) {
        lab.set_action(LabAction::Turn);
    }
    if keys.just_pressed(KeyCode::Digit4) {
        lab.set_action(LabAction::Attack);
    }
    if keys.just_pressed(KeyCode::Digit5) {
        lab.set_action(LabAction::Charge);
    }
    if keys.just_pressed(KeyCode::Digit6) {
        lab.set_action(LabAction::Skill);
    }
    if keys.just_pressed(KeyCode::KeyQ) || keys.just_pressed(KeyCode::ArrowLeft) {
        lab.cycle_kind(-1);
    }
    if keys.just_pressed(KeyCode::KeyE) || keys.just_pressed(KeyCode::ArrowRight) {
        lab.cycle_kind(1);
    }
    if keys.just_pressed(KeyCode::Space) {
        lab.paused = !lab.paused;
    }
    if keys.just_pressed(KeyCode::KeyR) {
        lab.reset_action();
    }
    if keys.just_pressed(KeyCode::KeyX) {
        lab.toggle_weapon();
    }
    if keys.just_pressed(KeyCode::BracketLeft) {
        lab.speed = (lab.speed * 0.5).max(0.25);
    }
    if keys.just_pressed(KeyCode::BracketRight) {
        lab.speed = (lab.speed * 2.0).min(4.0);
    }

    let dt = time.delta_secs().min(0.1);
    if keys.pressed(KeyCode::KeyA) {
        cam.yaw += 1.6 * dt;
    }
    if keys.pressed(KeyCode::KeyD) {
        cam.yaw -= 1.6 * dt;
    }
    if keys.pressed(KeyCode::KeyW) {
        cam.pitch = (cam.pitch + 0.8 * dt).clamp(0.10, 1.35);
    }
    if keys.pressed(KeyCode::KeyS) {
        cam.pitch = (cam.pitch - 0.8 * dt).clamp(0.10, 1.35);
    }
    for ev in wheel.read() {
        let dy = match ev.unit {
            MouseScrollUnit::Line => ev.y,
            MouseScrollUnit::Pixel => ev.y / 40.0,
        };
        cam.target_distance = (cam.target_distance * (1.0 - dy * 0.1)).clamp(2.8, 14.0);
    }
    let zoom_target = cam.target_distance;
    crate::camera::smooth_zoom_distance(&mut cam.distance, zoom_target, dt);

    lab.advance(dt);
}

pub(crate) fn update_lab_camera(
    cam: Res<LabCamera>,
    mut cameras: Query<&mut Transform, With<LabCameraTag>>,
) {
    for mut transform in &mut cameras {
        *transform = cam.transform();
    }
}

/// 将当前动作快照打包为 GPU 实例（复用主渲染管线的 LOD 与着色器）。
pub fn pack_lab_instances(
    backend: Res<RenderBackend>,
    lab: Res<AnimLab>,
    cam: Res<LabCamera>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut data: ResMut<InstancedRenderData>,
) {
    if *backend != RenderBackend::GpuInstanced {
        data.count = 0;
        return;
    }
    let start = std::time::Instant::now();
    let (aspect, viewport_height) = windows
        .iter()
        .next()
        .map(|w| {
            let h = w.height();
            if h > 0.0 {
                (w.width() / h, h)
            } else {
                (1.6, 900.0)
            }
        })
        .filter(|(a, _)| a.is_finite() && *a > 0.1)
        .unwrap_or((1.6, 900.0));
    let transform = cam.transform();
    let render_camera = RenderCamera::from_transform(&transform, aspect, viewport_height);
    let unit = lab.snapshot();
    let units = [unit];
    let mut counts = [0usize; 3];
    let count = {
        let target = data.writable_spare();
        crate::render::pack_scene_into_lod(
            &units,
            &units,
            1.0,
            &[],
            0.0,
            &VecDeque::new(),
            // 使用回归台动作时钟，暂停时可冻结步态/肢体摆动。
            lab.time,
            Some(render_camera),
            &mut counts,
            target,
        )
    };
    data.swap_buffers();
    data.count = count;
    data.lod_counts = counts;
    data.pack_ms = start.elapsed().as_secs_f32() * 1000.0;
}

pub(crate) fn update_lab_hud(
    lab: Res<AnimLab>,
    render: Res<InstancedRenderData>,
    time: Res<Time>,
    mut fps_state: Local<f32>,
    mut hud_q: Query<&mut Text, With<LabHudText>>,
) {
    let dt = time.delta_secs().max(1e-4);
    let inst_fps = 1.0 / dt;
    *fps_state = if *fps_state <= 0.0 {
        inst_fps
    } else {
        *fps_state * 0.92 + inst_fps * 0.08
    };
    let kind_idx = LAB_KINDS
        .iter()
        .position(|k| *k == lab.kind)
        .map(|i| i + 1)
        .unwrap_or(1);
    let yaw_deg = lab.yaw.to_degrees().rem_euclid(360.0);
    let pause = if lab.paused { " [已暂停]" } else { "" };
    let attack_text = if lab.attack_elapsed.is_finite() {
        format!("{:.2}s", lab.attack_elapsed)
    } else {
        "—".to_string()
    };
    let stats = lab.kind.default_stats();
    let stats_line = format!(
        "数值：生命 {hp:.0}   速度 {speed:.1}   攻距 {range:.1}   伤害 {dmg:.0}   间隔 {interval:.2}s   近战甲 {melee:.0}%   远程甲 {ranged:.0}%\n\
         定位：{role}   克制：{counter}",
        hp = stats.max_hp,
        speed = stats.speed,
        range = stats.attack_range,
        dmg = stats.attack_damage,
        interval = stats.attack_interval,
        melee = stats.melee_armor * 100.0,
        ranged = stats.ranged_armor * 100.0,
        role = lab.kind.role_label(),
        counter = lab.kind.counter_summary(),
    );
    let text = format!(
        "CRAFT-RS  |  兵种动作回归台\n\
         兵种：{kind}（{kind_idx}/{kind_total}，Q/E 切换）    动作：{action}{pause}\n\
         {stats_line}\n\
         动作时间：{time:.2}s   进度：{progress:.0}%   速度：{speed:.2}x（[ ] 调速）\n\
         朝向：{yaw:.0}°   位置：({x:.2}, {z:.2})   状态：{state}   攻击计时：{attack}   冲锋：{charge:.0}%   仰角：{pitch:.0}°   旋转：{spin:.0}%\n\
         渲染：实例 {inst}   LOD [{l0}/{l1}/{l2}]   打包 {pack:.2} ms   FPS {fps:.0}\n\
         \n\
         1 待机   2 移动   3 转向   4 攻击   5 冲锋   6 技能（当前：{action}）\n\
         武器：{weapon}   换武器：{swap:.0}%（X 切换弓/短剑）\n\
         Q / E：切换兵种    A / D：旋转镜头    W / S：俯仰   滚轮：缩放\n\
         Space：暂停/继续    R：重置动作    [ / ]：调速    X：切换武器\n\
         地面黄色箭头指向世界 +Z（单位默认正面朝向）",
        kind = kind_label(lab.kind),
        kind_idx = kind_idx,
        kind_total = LAB_KINDS.len(),
        action = lab.action.label(),
        weapon = match lab.weapon_mode {
            WeaponMode::Bow => "弓",
            WeaponMode::Sword => "短剑",
        },
        swap = lab.weapon_swap_progress * 100.0,
        pause = pause,
        stats_line = stats_line,
        time = lab.time,
        progress = lab.action_progress() * 100.0,
        speed = lab.speed,
        yaw = yaw_deg,
        x = lab.pos.x,
        z = lab.pos.z,
        state = state_label(lab.state),
        attack = attack_text,
        charge = lab.charge * 100.0,
        pitch = lab.aim_pitch.to_degrees(),
        spin = lab.spin_progress * 100.0,
        inst = render.count,
        l0 = render.lod_counts[0],
        l1 = render.lod_counts[1],
        l2 = render.lod_counts[2],
        pack = render.pack_ms,
        fps = *fps_state,
    );
    for mut t in &mut hud_q {
        t.0 = text.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_cycling_wraps_all_kinds() {
        let mut lab = AnimLab::default();
        assert_eq!(lab.kind, UnitKind::Swordsman);
        lab.cycle_kind(-1);
        assert_eq!(lab.kind, UnitKind::FirePotThrower);
        lab.cycle_kind(1);
        assert_eq!(lab.kind, UnitKind::Swordsman);
        for _ in 0..LAB_KINDS.len() {
            lab.cycle_kind(1);
        }
        assert_eq!(lab.kind, UnitKind::Swordsman);
    }

    #[test]
    fn move_action_plays_walk_animation_in_place() {
        let mut lab = AnimLab::default();
        lab.set_action(LabAction::Move);
        lab.advance(0.5);
        let snap = lab.snapshot();
        assert_eq!(snap.state, UnitState::Moving);
        assert_eq!(snap.pos, Vec3::ZERO, "回归台移动动作应原地播放");
        assert_eq!(snap.yaw, 0.0);
        assert!(snap.attack_elapsed.is_infinite());
        assert!(lab.action_progress() > 0.0);
    }

    #[test]
    fn turn_action_rotates_in_place() {
        let mut lab = AnimLab::default();
        lab.set_action(LabAction::Turn);
        lab.advance(0.5);
        let snap = lab.snapshot();
        assert_eq!(snap.state, UnitState::Idle);
        assert_eq!(snap.pos, Vec3::ZERO);
        assert!((snap.yaw - TURN_RATE * 0.5).abs() < 1e-4);
    }

    #[test]
    fn attack_action_loops_and_exposes_attack_timer() {
        let mut lab = AnimLab::default();
        lab.set_action(LabAction::Attack);
        lab.advance(0.12);
        let snap = lab.snapshot();
        assert_eq!(snap.state, UnitState::Attacking);
        assert!((snap.attack_elapsed - 0.12).abs() < 1e-4);
        // 超过攻击展示阶段进入待机，随后周期循环重新开始攻击。
        lab.advance(0.8);
        assert_eq!(lab.snapshot().state, UnitState::Idle);
        // 时间 0.92 → 1.82，跨过 1.6 周期后回到攻击阶段（周期内 0.22s）。
        lab.advance(0.9);
        let snap = lab.snapshot();
        assert_eq!(snap.state, UnitState::Attacking);
        assert!(snap.attack_elapsed < 0.5);
    }

    #[test]
    fn attack_action_aims_bow_at_representative_launch_pitch() {
        let mut lab = AnimLab::default();
        lab.kind = UnitKind::Archer;
        lab.set_action(LabAction::Attack);
        let low = lab.snapshot().aim_pitch;
        assert!(low > 0.0 && low < 0.5, "低伸弓手演示仰角应较小: {low}");
        lab.kind = UnitKind::HighArcArcher;
        lab.set_action(LabAction::Attack);
        let high = lab.snapshot().aim_pitch;
        assert!(
            (high - std::f32::consts::FRAC_PI_4).abs() < 0.05,
            "高抛弓手演示仰角应稳定在 45° 齐射角: {high}"
        );
        assert!(high > low + 0.3, "高抛弓手演示仰角应明显大于低伸弓: {high} vs {low}");
        // 非弓手与待机动作不设置仰角。
        lab.kind = UnitKind::Cavalry;
        lab.set_action(LabAction::Attack);
        assert_eq!(lab.snapshot().aim_pitch, 0.0);
        lab.kind = UnitKind::HighArcArcher;
        lab.set_action(LabAction::Idle);
        assert_eq!(lab.snapshot().aim_pitch, 0.0);
    }

    #[test]
    fn charge_action_sets_cavalry_charge_in_place() {
        let mut lab = AnimLab::default();
        lab.kind = UnitKind::Cavalry;
        lab.set_action(LabAction::Move);
        lab.advance(1.0);
        assert_eq!(lab.snapshot().charge, 0.0);
        let move_progress = lab.action_progress();

        lab.set_action(LabAction::Charge);
        lab.advance(1.0);
        let snap = lab.snapshot();
        assert_eq!(snap.state, UnitState::Moving);
        assert_eq!(snap.charge, 1.0);
        assert_eq!(snap.pos, Vec3::ZERO, "冲锋动作应原地播放");
        assert_eq!(snap.yaw, 0.0);
        assert!(
            lab.action_progress() > move_progress,
            "冲锋步态周期应快于普通移动"
        );
        // 长矛兵冲锋动作同样获得冲锋值并原地播放。
        lab.kind = UnitKind::Spearman;
        lab.set_action(LabAction::Charge);
        lab.advance(1.0);
        let snap = lab.snapshot();
        assert_eq!(snap.state, UnitState::Moving);
        assert_eq!(snap.charge, 1.0);
        assert_eq!(snap.pos, Vec3::ZERO);
        // 非骑兵/长矛兵播放冲锋动作时不会获得冲锋值。
        lab.kind = UnitKind::Archer;
        lab.set_action(LabAction::Charge);
        assert_eq!(lab.snapshot().charge, 0.0);
    }

    #[test]
    fn idle_action_resets_pose_and_pause_freezes_time() {
        let mut lab = AnimLab::default();
        lab.set_action(LabAction::Turn);
        lab.advance(0.4);
        lab.set_action(LabAction::Idle);
        let snap = lab.snapshot();
        assert_eq!(snap.pos, Vec3::ZERO);
        assert_eq!(snap.yaw, 0.0);
        assert_eq!(snap.state, UnitState::Idle);
        lab.set_action(LabAction::Move);
        lab.paused = true;
        lab.advance(1.0);
        assert_eq!(lab.time, 0.0);
        assert_eq!(lab.snapshot().pos, Vec3::ZERO);
        assert_eq!(lab.snapshot().state, UnitState::Moving);
    }
}

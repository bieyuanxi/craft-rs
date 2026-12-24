//! Bevy 应用装配：主战斗 GUI 与兵种动作回归台。

use std::path::PathBuf;

use bevy::prelude::*;
use bevy::render::view::screenshot::{Capturing, Screenshot, save_to_disk};
use bevy::window::{PresentMode, WindowResolution};

use crate::anim_lab;
use crate::camera::{RtsCamera, camera_controls, fit_camera_to_scene, setup_camera_and_light};
use crate::game::{GameState, StartupScene, advance_simulation, setup_battle};
use crate::input::{InputState, handle_battle_input};
use crate::render::{
    InstancedRenderData, InstancedRenderPlugin, RenderProfile, draw_markers, pack_instances,
    setup_visuals, sync_projectiles, sync_units, sync_voxel,
};
use crate::ui::{UiFps, setup_hud, setup_ui_font, update_hud};

/// 主战斗循环的更新阶段：输入/相机 → 模拟推进 → 渲染打包与同步。
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BattleUpdateSet {
    Input,
    Sim,
    Render,
}

fn window_present_mode() -> PresentMode {
    match std::env::var("CRAFT_NO_VSYNC").as_deref() {
        Ok("1") | Ok("true") | Ok("TRUE") => PresentMode::AutoNoVsync,
        _ => PresentMode::default(),
    }
}

pub fn run_gui(scene: Option<PathBuf>, replay: Option<PathBuf>, record_replay: Option<PathBuf>) {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Craft-rs | 体素战争模拟器（M2 Alpha）".into(),
                resolution: WindowResolution::new(1440, 900),
                present_mode: window_present_mode(),
                ..default()
            }),
            ..default()
        }))
        .add_plugins(InstancedRenderPlugin)
        .insert_resource(ClearColor(Color::srgb(0.56, 0.72, 0.88)))
        .insert_resource(StartupScene {
            scene,
            replay,
            record_replay,
        })
        .init_resource::<RtsCamera>()
        .init_resource::<InputState>()
        .init_resource::<UiFps>()
        .add_systems(
            Startup,
            (
                setup_battle,
                fit_camera_to_scene,
                setup_camera_and_light,
                setup_visuals,
                setup_ui_font,
                setup_hud,
            )
                .chain(),
        )
        .configure_sets(
            Update,
            (
                BattleUpdateSet::Input,
                BattleUpdateSet::Sim,
                BattleUpdateSet::Render,
            )
                .chain(),
        )
        .add_systems(Update, camera_controls.in_set(BattleUpdateSet::Input))
        .add_systems(
            Update,
            handle_battle_input
                .after(camera_controls)
                .in_set(BattleUpdateSet::Input),
        )
        .add_systems(Update, advance_simulation.in_set(BattleUpdateSet::Sim))
        .add_systems(
            Update,
            (
                pack_instances,
                sync_voxel,
                sync_units,
                sync_projectiles,
                draw_markers,
                update_hud.after(pack_instances),
                perf_log.after(pack_instances),
                profile_log.after(pack_instances),
                dev_screenshot,
            )
                .in_set(BattleUpdateSet::Render),
        )
        .run();
}

/// 独立兵种动作回归台：不启动战斗模拟，仅渲染单个选中兵种的当前动作。
pub fn run_anim_lab() {
    use anim_lab::{
        lab_camera_from_env, lab_controls, lab_from_env, pack_lab_instances, setup_lab_hud,
        setup_lab_scene, update_lab_camera, update_lab_hud,
    };
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Craft-rs | 兵种动作回归台".into(),
                resolution: WindowResolution::new(1280, 800),
                present_mode: window_present_mode(),
                ..default()
            }),
            ..default()
        }))
        .add_plugins(InstancedRenderPlugin)
        .insert_resource(ClearColor(Color::srgb(0.56, 0.72, 0.88)))
        .insert_resource(lab_from_env())
        .insert_resource(lab_camera_from_env())
        .add_systems(
            Startup,
            (setup_lab_scene, setup_ui_font, setup_lab_hud).chain(),
        )
        .add_systems(
            Update,
            (
                lab_controls,
                update_lab_camera,
                pack_lab_instances,
                update_lab_hud,
                dev_screenshot,
            )
                .chain(),
        )
        .run();
}

/// 设置环境变量 `CRAFT_PERF_LOG=1` 时每 2 秒输出一行性能统计（用于 10 万单位 GUI 验收）。
fn perf_log(
    time: Res<Time>,
    game: Res<GameState>,
    render: Res<InstancedRenderData>,
    mut elapsed: Local<f32>,
    mut frames: Local<u32>,
) {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("CRAFT_PERF_LOG").is_some()) {
        return;
    }
    *elapsed += time.delta_secs();
    *frames += 1;
    if *elapsed >= 2.0 {
        let fps = *frames as f32 / *elapsed;
        eprintln!(
            "[perf] fps={fps:.1} units={} inst={} lod={:?} sim_ms={:.2} pack_ms={:.2} tick={}",
            game.units.len(),
            render.count,
            render.lod_counts,
            game.last_sim_ms,
            render.pack_ms,
            game.tick_count
        );
        *elapsed = 0.0;
        *frames = 0;
    }
}

/// 设置 `CRAFT_PROFILE=1` 时每 2 秒输出一行 `[profile]` 细粒度剖析（不改变 `[perf]` 格式）。
fn profile_log(time: Res<Time>, profile: Res<RenderProfile>, mut elapsed: Local<f32>) {
    if !profile.enabled() {
        return;
    }
    *elapsed += time.delta_secs();
    if *elapsed < 2.0 {
        return;
    }
    let secs = *elapsed;
    *elapsed = 0.0;
    let report = profile.take_report();
    if report.main_frames == 0 && report.render_frames == 0 {
        return;
    }
    eprintln!(
        "[profile] secs={:.2} ablate={} main_n={} vis_ms={:.3} lod_ms={:.3} encode_ms={:.3} extras_ms={:.3} fire_ms={:.3} render_n={} prepare_ms={:.3} upload_kb={:.1} writes={:.2} vec_allocs={:.2} buf_rebuilds={} bg_rebuilds={} gpu_ts={} gpu_n={} gpu_compute_ms={:.3} gpu_draw_ms={:.3}",
        secs,
        profile.ablate().label(),
        report.main_frames,
        report.visibility_ms,
        report.lod_ms,
        report.encode_ms,
        report.extras_ms,
        report.fire_fx_ms,
        report.render_frames,
        report.prepare_ms,
        report.upload_kb,
        report.writes_per_frame,
        report.vec_allocs_per_frame,
        report.buffer_rebuilds,
        report.bind_group_rebuilds,
        u8::from(report.gpu_timestamps),
        report.gpu_samples,
        report.gpu_compute_ms,
        report.gpu_draw_ms,
    );
}

/// F12 手动截图；设置环境变量 `CRAFT_SCREENSHOT=<path>` 可在指定帧自动截图并退出（用于验收）。
fn dev_screenshot(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time>,
    mut frame: Local<u32>,
    mut requested: Local<bool>,
    mut started: Local<Option<f32>>,
    capturing: Query<(), With<Capturing>>,
) {
    *frame += 1;
    if keys.just_pressed(KeyCode::F12) {
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(format!("screenshot-{}.png", *frame)));
    }
    let Ok(path) = std::env::var("CRAFT_SCREENSHOT") else {
        return;
    };
    let target_frame: u32 = std::env::var("CRAFT_SCREENSHOT_FRAME")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(45);
    if *frame >= target_frame && !*requested {
        *requested = true;
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(path.clone()));
    }
    // 可选最短运行时长（秒）：高帧率环境下避免仅按帧数过早退出，保证性能日志有采样。
    let min_seconds: f32 = std::env::var("CRAFT_SCREENSHOT_MIN_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    let start = *started.get_or_insert(time.elapsed_secs());
    if *requested
        && *frame > target_frame + 8
        && time.elapsed_secs() - start >= min_seconds
        && capturing.is_empty()
        && std::path::Path::new(&path).exists()
    {
        std::process::exit(0);
    }
}

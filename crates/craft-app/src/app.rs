//! Bevy 应用装配：主战斗 GUI 与兵种动作回归台。

use std::path::PathBuf;

use bevy::prelude::*;
use bevy::render::view::screenshot::{Capturing, Screenshot, save_to_disk};
use bevy::window::WindowResolution;

use crate::anim_lab;
use crate::camera::{RtsCamera, camera_controls, fit_camera_to_scene, setup_camera_and_light};
use crate::game::{GameState, StartupScene, advance_simulation, setup_battle};
use crate::input::{InputState, handle_battle_input};
use crate::render::{
    InstancedRenderData, InstancedRenderPlugin, draw_markers, pack_instances, setup_visuals,
    sync_projectiles, sync_units, sync_voxel,
};
use crate::ui::{UiFps, setup_hud, setup_ui_font, update_hud};

/// 主战斗循环的更新阶段：输入/相机 → 模拟推进 → 渲染打包与同步。
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BattleUpdateSet {
    Input,
    Sim,
    Render,
}

pub fn run_gui(scene: Option<PathBuf>, replay: Option<PathBuf>, record_replay: Option<PathBuf>) {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Craft-rs | 体素战争模拟器（M2 Alpha）".into(),
                resolution: WindowResolution::new(1440, 900),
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
fn perf_percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f32 * p / 100.0).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn perf_log(
    time: Res<Time>,
    game: Res<GameState>,
    render: Res<InstancedRenderData>,
    mut elapsed: Local<f32>,
    mut frames: Local<u32>,
    mut frame_samples: Local<Vec<f32>>,
) {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("CRAFT_PERF_LOG").is_some()) {
        return;
    }
    let dt = time.delta_secs();
    *elapsed += dt;
    *frames += 1;
    frame_samples.push(dt * 1000.0);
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
        frame_samples.sort_by(|a, b| a.total_cmp(b));
        let mut sim_samples = crate::game::take_live_sim_ms();
        sim_samples.sort_by(|a, b| a.total_cmp(b));
        let sim_avg = if sim_samples.is_empty() {
            0.0
        } else {
            sim_samples.iter().sum::<f32>() / sim_samples.len() as f32
        };
        eprintln!(
            "[perf-detail] frames={} frame_p50={:.2} frame_p95={:.2} frame_p99={:.2} sim_n={} sim_avg={:.2} sim_p50={:.2} sim_p95={:.2} sim_p99={:.2} sim_max={:.2}",
            *frames,
            perf_percentile(&frame_samples, 50.0),
            perf_percentile(&frame_samples, 95.0),
            perf_percentile(&frame_samples, 99.0),
            sim_samples.len(),
            sim_avg,
            perf_percentile(&sim_samples, 50.0),
            perf_percentile(&sim_samples, 95.0),
            perf_percentile(&sim_samples, 99.0),
            sim_samples.last().copied().unwrap_or(0.0),
        );
        *elapsed = 0.0;
        *frames = 0;
        frame_samples.clear();
    }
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

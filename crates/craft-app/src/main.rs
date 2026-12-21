//! Craft-rs：基于 Bevy 的体素风格大规模战争模拟沙盒（M2 Alpha）。

mod anim_lab;
mod camera;
mod cli;
mod game;
mod input;
mod presentation;
mod render;
mod sim_worker;
mod snapshot_projection;
mod ui;

use bevy::prelude::*;
use bevy::render::view::screenshot::{Capturing, Screenshot, save_to_disk};
use bevy::window::WindowResolution;

use camera::{RtsCamera, camera_controls, fit_camera_to_scene, setup_camera_and_light};
use cli::Command;
use game::{GameState, StartupScene, advance_simulation, setup_battle};
use input::{InputState, handle_battle_input};
use render::{
    InstancedRenderData, InstancedRenderPlugin, draw_markers, pack_instances, setup_visuals,
    sync_projectiles, sync_units, sync_voxel,
};
use ui::{UiFps, setup_hud, setup_ui_font, update_hud};

/// 主战斗循环的更新阶段：输入/相机 → 模拟推进 → 渲染打包与同步。
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BattleUpdateSet {
    Input,
    Sim,
    Render,
}

fn main() {
    match cli::parse_args(std::env::args().skip(1)) {
        Ok(Command::Gui {
            scene,
            replay,
            record_replay,
        }) => run_gui(scene, replay, record_replay),
        Ok(Command::AnimLab) => run_anim_lab(),
        Ok(Command::Lab { report }) => {
            let results = craft_sim::command_lab::run_command_lab();
            let failed = results.iter().filter(|r| !r.passed).count();
            let passed = results.len() - failed;
            println!("CRAFT-RS | 单位指令回归台（确定性微场景）");
            for result in &results {
                let status = if result.passed { "PASS" } else { "FAIL" };
                let m = &result.metrics;
                println!(
                    "[{status}] {}：ticks={} 方向反转={} 抖动窗口={} 窗口最多反转={} 朝向抖动={} 选中位移={:.2}m 未选中最大位移={:.2}m 距目标={:.2}m 敌方HP={:.2}",
                    result.scenario,
                    m.ticks,
                    m.direction_flips,
                    m.rapid_oscillation_windows,
                    m.max_window_flips,
                    m.yaw_flips,
                    m.selected_disp_m,
                    m.untouched_max_disp_m,
                    m.selected_target_dist_m,
                    m.enemy_hp_ratio,
                );
                for failure in &result.failures {
                    println!("       失败: {failure}");
                }
            }
            println!("指令回归台: {passed}/{} 通过", results.len());
            if let Some(path) = &report {
                match serde_json::to_string_pretty(&results) {
                    Ok(json) => {
                        if let Err(e) = std::fs::write(path, format!("{json}\n")) {
                            eprintln!("错误: 无法写入报告 `{}`: {e}", path.display());
                            std::process::exit(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("错误: 指令回归台报告序列化失败: {e}");
                        std::process::exit(1);
                    }
                }
            }
            if failed > 0 {
                std::process::exit(1);
            }
        }
        Ok(Command::Help) => print!("{}", cli::USAGE),
        Ok(Command::Headless(args)) => {
            match cli::run_headless(&args) {
                Ok(report) => {
                    let soak_failed = report.soak.as_ref().is_some_and(|s| !s.passed);
                    match serde_json::to_string_pretty(&report) {
                        Ok(json) => {
                            if let Some(path) = &args.report {
                                if let Err(e) = std::fs::write(path, format!("{json}\n")) {
                                    eprintln!("错误: 无法写入报告 `{}`: {e}", path.display());
                                    std::process::exit(1);
                                }
                            }
                            println!("{json}");
                        }
                        Err(e) => {
                            eprintln!("错误: 报告序列化失败: {e}");
                            std::process::exit(1);
                        }
                    }
                    if soak_failed {
                        eprintln!(
                            "错误: 浸泡测试未通过（详见 JSON 报告 invariant_errors/entity_leak/memory_*）"
                        );
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("错误: {e}");
                    std::process::exit(1);
                }
            }
        }
        Err(e) => {
            eprintln!("参数错误: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    }
}

fn run_gui(
    scene: Option<std::path::PathBuf>,
    replay: Option<std::path::PathBuf>,
    record_replay: Option<std::path::PathBuf>,
) {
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
        .add_systems(
            Update,
            camera_controls.in_set(BattleUpdateSet::Input),
        )
        .add_systems(
            Update,
            handle_battle_input
                .after(camera_controls)
                .in_set(BattleUpdateSet::Input),
        )
        .add_systems(
            Update,
            advance_simulation.in_set(BattleUpdateSet::Sim),
        )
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
fn run_anim_lab() {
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

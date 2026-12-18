//! Craft-rs：基于 Bevy 的体素风格大规模战争模拟沙盒（M2 Alpha）。

mod camera;
mod cli;
mod game;
mod input;
mod instanced;
mod render;
mod ui;

use bevy::prelude::*;
use bevy::render::view::screenshot::{Capturing, Screenshot, save_to_disk};
use bevy::window::WindowResolution;

use camera::{RtsCamera, camera_controls, setup_camera_and_light};
use cli::Command;
use game::{advance_simulation, setup_battle};
use input::{InputState, handle_battle_input};
use instanced::{InstancedRenderPlugin, pack_instances};
use render::{
    draw_markers, setup_visuals, sync_projectiles, sync_units, sync_voxel,
};
use ui::{UiFps, setup_hud, update_hud};

fn main() {
    match cli::parse_args(std::env::args().skip(1)) {
        Ok(Command::Gui) => run_gui(),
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

fn run_gui() {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Craft-rs | Voxel War Simulator (M1)".into(),
                resolution: WindowResolution::new(1440, 900),
                ..default()
            }),
            ..default()
        }))
        .add_plugins(InstancedRenderPlugin)
        .insert_resource(ClearColor(Color::srgb(0.56, 0.72, 0.88)))
        .init_resource::<RtsCamera>()
        .init_resource::<InputState>()
        .init_resource::<UiFps>()
        .add_systems(
            Startup,
            (setup_battle, setup_camera_and_light, setup_visuals, setup_hud),
        )
        .add_systems(
            Update,
            (
                camera_controls,
                handle_battle_input,
                advance_simulation,
                pack_instances,
                sync_voxel,
                sync_units,
                sync_projectiles,
                draw_markers,
                update_hud,
                dev_screenshot,
            )
                .chain(),
        )
        .run();
}

/// F12 手动截图；设置环境变量 `CRAFT_SCREENSHOT=<path>` 可在指定帧自动截图并退出（用于验收）。
fn dev_screenshot(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mut frame: Local<u32>,
    mut requested: Local<bool>,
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
    if *requested && *frame > target_frame + 8 && capturing.is_empty() {
        if std::path::Path::new(&path).exists() {
            std::process::exit(0);
        }
    }
}

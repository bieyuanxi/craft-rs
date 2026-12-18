//! Craft-rs：基于 Bevy 的体素风格大规模战争模拟沙盒（M1 垂直切片）。

mod camera;
mod game;
mod input;
mod render;
mod ui;

use bevy::prelude::*;
use bevy::window::WindowResolution;

use camera::{RtsCamera, camera_controls, setup_camera_and_light};
use game::{advance_simulation, setup_battle};
use input::{InputState, handle_battle_input};
use render::{
    draw_markers, setup_visuals, sync_projectiles, sync_units, sync_voxel,
};
use ui::{UiFps, setup_hud, update_hud};

fn main() {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Craft-rs | Voxel War Simulator (M1)".into(),
                resolution: WindowResolution::new(1440, 900),
                ..default()
            }),
            ..default()
        }))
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
                sync_voxel,
                sync_units,
                sync_projectiles,
                draw_markers,
                update_hud,
            )
                .chain(),
        )
        .run();
}

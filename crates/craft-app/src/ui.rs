//! HUD：战况、性能与操作提示。

use bevy::prelude::*;
use bevy::text::FontSize;

use craft_core::TeamId;

use crate::game::{GameState, PLAYER_TEAM, ENEMY_TEAM};
use crate::instanced::InstancedRenderData;

#[derive(Component)]
pub struct HudText;

#[derive(Resource, Default)]
pub struct UiFps {
    smooth: f32,
}

pub fn setup_hud(mut commands: Commands) {
    commands.spawn((
        Text::new("Loading..."),
        TextFont {
            font_size: FontSize::Px(13.0),
            ..default()
        },
        TextColor(Color::srgb(0.93, 0.96, 0.92)),
        Node {
            position_type: PositionType::Absolute,
            top: px(8),
            left: px(8),
            padding: px(10).all(),
            max_width: px(780),
            ..default()
        },
        BackgroundColor(Color::srgba(0.02, 0.03, 0.05, 0.72)),
        HudText,
    ));
}

pub fn update_hud(
    game: Res<GameState>,
    render: Res<InstancedRenderData>,
    time: Res<Time>,
    mut fps: ResMut<UiFps>,
    mut hud_q: Query<&mut Text, With<HudText>>,
) {
    let dt = time.delta_secs().max(1e-4);
    let inst = 1.0 / dt;
    fps.smooth = if fps.smooth <= 0.0 {
        inst
    } else {
        fps.smooth * 0.92 + inst * 0.08
    };

    let blue = game.sim.team_stats(PLAYER_TEAM);
    let red = game.sim.team_stats(ENEMY_TEAM);
    let formation = match game.current_formation {
        craft_sim::Formation::Line => "Line",
        craft_sim::Formation::Column => "Column",
        craft_sim::Formation::Square => "Square",
        craft_sim::Formation::Wedge => "Wedge",
        craft_sim::Formation::Loose => "Loose",
    };
    let stance = match game.current_stance {
        craft_sim::Stance::Aggressive => "Aggressive",
        craft_sim::Stance::Defensive => "Defensive",
        craft_sim::Stance::HoldFire => "HoldFire",
    };
    let winner_line = match game.winner {
        Some(t) if t == TeamId(0) => "*** BLUE VICTORY *** (R: restart)",
        Some(_) => "*** RED VICTORY *** (R: restart)",
        None => "",
    };
    let pause_line = if game.paused { " [PAUSED]" } else { "" };
    let ai = game.sim.ai_stats();
    let text = format!(
        "CRAFT-RS  |  Voxel War Simulator  |  M2 Alpha  |  {scene}\n\
         {winner_line}\n\
         Blue: {blue_alive:>5} / {blue_init:<5} (casualties {blue_dead})    Red: {red_alive:>5} / {red_init:<5} (casualties {red_dead})\n\
         Tick: {tick}   Speed: {speed:.2}x{pause_line}   FPS: {fps:.0}   Sim step: {sim_ms:.2} ms\n\
         Units: {units}   Projectiles: {proj}   Selected: {sel}   Formation: {formation}   Stance: {stance}\n\
         Render LOD: full {l0} / mid {l1} / far {l2}   Instances: {inst}   Pack: {pack_ms:.2} ms\n\
         AI: {ai_ms:.2} ms (max {ai_max:.2})   Decisions: {ai_dec}   AI Orders: {ai_ord}   Groups: {groups}\n\
         Explosions: {expl}   Deaths: {deaths}\n\
         \n\
         LEFT click / drag : select blue units (Shift add / box add)\n\
         RIGHT click       : attack-move | on enemy: focus fire | Shift+RIGHT: move\n\
         C / V             : charge / retreat to cursor      X: stop   H: hold\n\
         F / G             : cycle formation / stance\n\
         WASD pan   Q/E rotate   ,/. pitch   Wheel zoom   SPACE pause   [ ] speed",
        scene = game.scene_name,
        blue_alive = blue.alive,
        blue_init = blue.initial,
        blue_dead = blue.casualties,
        red_alive = red.alive,
        red_init = red.initial,
        red_dead = red.casualties,
        tick = game.tick_count,
        speed = game.speed,
        fps = fps.smooth,
        sim_ms = game.last_sim_ms,
        units = game.units.len(),
        proj = game.projectiles.len(),
        sel = game.selection.len(),
        expl = game.explosion_count,
        deaths = game.death_count,
        l0 = render.lod_counts[0],
        l1 = render.lod_counts[1],
        l2 = render.lod_counts[2],
        inst = render.count,
        pack_ms = render.pack_ms,
        ai_ms = f64::from(ai.last_us) / 1000.0,
        ai_max = f64::from(ai.max_us) / 1000.0,
        ai_dec = ai.decisions,
        ai_ord = ai.orders_issued,
        groups = game.sim.battle_groups().len(),
    );
    for mut t in &mut hud_q {
        t.0 = text.clone();
    }
}

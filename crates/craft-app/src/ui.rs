//! HUD：战况、性能与操作提示。

use std::path::PathBuf;

use bevy::prelude::*;
use bevy::text::{FontSize, FontSource};

use craft_core::TeamId;

use crate::game::{GameState, PLAYER_TEAM, ENEMY_TEAM};
use crate::render::InstancedRenderData;

#[derive(Component)]
pub struct HudText;

#[derive(Resource, Default)]
pub struct UiFps {
    smooth: f32,
}

/// 界面字体：优先使用系统中文字体，缺失时退回引擎默认字体。
#[derive(Resource)]
pub struct UiFont(pub Handle<Font>);

/// 中文字体候选路径：环境变量 `CRAFT_UI_FONT` 优先，其次各平台常见系统中文字体。
fn cjk_font_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("CRAFT_UI_FONT") {
        candidates.push(PathBuf::from(path));
    }
    #[cfg(target_os = "macos")]
    {
        for path in [
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/System/Library/Fonts/Supplemental/Songti.ttc",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/Library/Fonts/Arial Unicode.ttf",
        ] {
            candidates.push(PathBuf::from(path));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let root = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        for name in ["msyh.ttc", "msyh.ttf", "simhei.ttf", "simsun.ttc", "Deng.ttf"] {
            candidates.push(root.join("Fonts").join(name));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for path in [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/arphic/uming.ttc",
        ] {
            candidates.push(PathBuf::from(path));
        }
    }
    candidates
}

/// 读取系统中文字体并注册到字体资源；找不到时退回默认字体并提示。
pub fn setup_ui_font(mut commands: Commands, mut fonts: ResMut<Assets<Font>>) {
    let mut loaded = None;
    for path in cjk_font_candidates() {
        if !path.is_file() {
            continue;
        }
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => {
                loaded = Some(bytes);
                break;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("警告: 读取界面字体 `{}` 失败: {e}", path.display());
            }
        }
    }
    let handle = match loaded {
        Some(bytes) => fonts.add(Font::from_bytes(bytes)),
        None => {
            eprintln!(
                "警告: 未找到可用的系统中文字体，界面中文可能无法显示（可设置 CRAFT_UI_FONT 指定字体文件）"
            );
            Handle::default()
        }
    };
    commands.insert_resource(UiFont(handle));
}

pub fn setup_hud(mut commands: Commands, ui_font: Res<UiFont>) {
    commands.spawn((
        Text::new("加载中..."),
        TextFont {
            font: FontSource::Handle(ui_font.0.clone()),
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
    mut refresh: Local<f32>,
    mut hud_q: Query<&mut Text, With<HudText>>,
) {
    let dt = time.delta_secs().max(1e-4);
    let inst = 1.0 / dt;
    fps.smooth = if fps.smooth <= 0.0 {
        inst
    } else {
        fps.smooth * 0.92 + inst * 0.08
    };
    // HUD 文本无需每帧重建/重排；限制到约 10Hz，降低每帧 UI/文字布局成本。
    *refresh += dt;
    if *refresh < 0.1 {
        return;
    }
    *refresh = 0.0;

    let blue = game.team_stats(PLAYER_TEAM);
    let red = game.team_stats(ENEMY_TEAM);
    let formation = match game.current_formation {
        craft_sim::Formation::Line => "横线",
        craft_sim::Formation::Column => "纵队",
        craft_sim::Formation::Square => "方阵",
        craft_sim::Formation::Wedge => "楔形",
        craft_sim::Formation::Loose => "散兵",
    };
    let stance = match game.current_stance {
        craft_sim::Stance::Aggressive => "进攻",
        craft_sim::Stance::Defensive => "防守",
        craft_sim::Stance::HoldFire => "停火",
    };
    let winner_line = match game.winner {
        Some(t) if t == TeamId(0) => "*** 蓝方胜利 ***（按 R 重开）",
        Some(_) => "*** 红方胜利 ***（按 R 重开）",
        None => "",
    };
    let pause_line = if game.paused { " [已暂停]" } else { "" };
    let ai = game.ai_stats();
    let text = format!(
        "CRAFT-RS  |  体素战争模拟器  |  M2 Alpha  |  {scene}\n\
         {winner_line}\n\
         蓝方：{blue_alive:>5} / {blue_init:<5}（伤亡 {blue_dead}）    红方：{red_alive:>5} / {red_init:<5}（伤亡 {red_dead}）\n\
         步数：{tick}   速度：{speed:.2}x{pause_line}   FPS：{fps:.0}   模拟步耗时：{sim_ms:.2} ms\n\
         单位：{units}   投射物：{proj}   已选：{sel}   阵型：{formation}   姿态：{stance}\n\
         渲染 LOD：精细 {l0} / 简化 {l1} / 远景 {l2}   实例：{inst}   打包：{pack_ms:.2} ms\n\
         AI：{ai_ms:.2} ms（最大 {ai_max:.2}）   决策：{ai_dec}   指令：{ai_ord}   战斗群：{groups}\n\
         爆炸：{expl}   阵亡：{deaths}\n\
         \n\
         左键点击 / 拖拽：选择蓝方单位（Shift 加选 / 框选加选）\n\
         右键：攻击移动 | 点击敌军：集火 | Shift+右键：移动\n\
         C / V：冲锋 / 撤退到光标位置      X：停止   H：坚守\n\
         F / G：切换阵型 / 姿态\n\
         WASD 平移   Q/E 旋转   ,/. 俯仰   滚轮缩放   SPACE 暂停   [ ] 速度",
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
        groups = game.battle_group_count(),
    );
    for mut t in &mut hud_q {
        t.0 = text.clone();
    }
}

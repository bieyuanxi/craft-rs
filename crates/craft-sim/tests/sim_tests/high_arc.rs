//! 高抛弓兵（#34）：45° 分段齐射、箭雨散布、统一非直射视线与速度伤害。

use super::common::*;

#[test]
fn high_arc_long_range_salvo_is_45deg_with_speed_spread() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let archer = w.spawn_unit(UnitKind::HighArcArcher, TeamId(0), Vec2::new(10.0, 6.0));
    let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 56.0));
    w.issue_order(&[archer], Order::Hold);
    w.issue_order(&[target], Order::Hold);

    let g = 9.8 * UnitKind::HighArcArcher.default_stats().projectile_gravity;
    let expected_speed = (g * 50.0_f32).sqrt();
    let mut projectiles = Vec::new();
    let mut events = Vec::new();
    let mut shot_speeds = Vec::new();
    let mut max_y = 0.0_f32;
    let mut last_shot_tick = None;
    for tick in 1..=700u32 {
        w.tick(&terrain);
        w.drain_events(&mut events);
        w.projectiles_snapshot(&mut projectiles);
        if events
            .iter()
            .any(|e| matches!(e, SimEvent::Shot { owner, .. } if *owner == archer))
        {
            last_shot_tick = Some(tick);
        }
        let mut newest: Option<&ProjectileSnapshot> = None;
        for p in &projectiles {
            if p.owner != archer {
                continue;
            }
            max_y = max_y.max(p.pos.y);
            let near_launch = (p.pos.x - 10.0).powi(2) + (p.pos.z - 6.0).powi(2);
            let is_newer = newest.is_none_or(|cur| {
                near_launch < (cur.pos.x - 10.0).powi(2) + (cur.pos.z - 6.0).powi(2)
            });
            if is_newer {
                newest = Some(p);
            }
        }
        if last_shot_tick == Some(tick)
            && shot_speeds.len() < 5
            && let Some(p) = newest
        {
            // 同 tick 可能仍有上一发箭在飞行；取最接近发射点的弹丸，避免采到飞行中的旧箭。
            // 快照弹丸已受一 tick 重力：还原发射瞬间竖直分量后检查初速与 45° 仰角。
            let h = (p.velocity.x * p.velocity.x + p.velocity.z * p.velocity.z).sqrt();
            let v0 = (h * h + (p.velocity.y + g / 32.0).powi(2)).sqrt();
            shot_speeds.push(v0);
            assert!(
                (p.launch_pitch - std::f32::consts::FRAC_PI_4).abs() < 0.02,
                "50m 平射目标应使用 45° 齐射角: pitch={}",
                p.launch_pitch
            );
            assert!(
                v0 >= expected_speed * 0.93 && v0 <= expected_speed * 1.07,
                "初速应由距离解算并叠加 ±6% 散布: v0={v0}, expected={expected_speed}"
            );
        }
        if shot_speeds.len() >= 5 {
            break;
        }
    }
    assert_eq!(shot_speeds.len(), 5, "应累计采集 5 发齐射样本");
    let min_v = shot_speeds.iter().copied().fold(f32::INFINITY, f32::min);
    let max_v = shot_speeds.iter().copied().fold(0.0_f32, f32::max);
    assert!(
        max_v - min_v > expected_speed * 0.03,
        "速度散布应形成纵向箭雨覆盖: samples={shot_speeds:?}"
    );
    // 45°/50m 抛物线顶点约 1.2 + (v·sin45)²/(2g) ≈ 13.7m；散布后应落在 10–17m。
    assert!(
        max_y > 10.0 && max_y < 17.0,
        "45°/50m 高抛抛物线高度应合理（不再 39m 超高）: max_y={max_y}"
    );
}

#[test]
fn high_arc_fires_over_wall_while_direct_archer_still_respects_los() {
    // 1.2m 高矮墙横贯弹道：直线箭被遮挡，高抛箭应越过墙体命中。
    let terrain = MockTerrain::with_wall(0.0, 64.0, 22.0, 23.0, 1.2);

    let mut high_world = flat_world();
    let high_archers = high_world.spawn_squad(
        UnitKind::HighArcArcher,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    let high_target = high_world.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 38.0),
        32,
        Formation::Square,
    );
    high_world.issue_squad_order(high_archers, Order::Hold);
    high_world.issue_squad_order(high_target, Order::Hold);

    let mut saw_long_arrow = false;
    let mut projectiles = Vec::new();
    for _ in 0..900 {
        high_world.tick(&terrain);
        high_world.projectiles_snapshot(&mut projectiles);
        if projectiles
            .iter()
            .any(|p| p.kind == ProjectileKind::LongArrow)
        {
            saw_long_arrow = true;
        }
    }
    assert!(
        saw_long_arrow,
        "高抛弓手不应被直线 LOS 阻止开火，应发射越过墙体的 LongArrow"
    );
    assert!(
        high_world.team_stats(TeamId(1)).casualties > 0,
        "越过矮墙的高抛箭应能命中墙后目标方阵"
    );

    let mut direct_world = flat_world();
    let direct_archers = direct_world.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    let direct_target = direct_world.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 38.0),
        32,
        Formation::Square,
    );
    direct_world.issue_squad_order(direct_archers, Order::Hold);
    direct_world.issue_squad_order(direct_target, Order::Hold);
    for _ in 0..400 {
        direct_world.tick(&terrain);
        direct_world.projectiles_snapshot(&mut projectiles);
        assert!(
            projectiles.is_empty(),
            "直射弓手应遵守直线 LOS，隔墙不得开火"
        );
    }
    assert_eq!(
        direct_world.team_stats(TeamId(1)).casualties,
        0,
        "直射弓手隔墙不应造成伤害"
    );
}

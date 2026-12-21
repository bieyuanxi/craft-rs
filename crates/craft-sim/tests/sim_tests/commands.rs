use craft_core::{Vec2, Vec3};
use craft_sim::command_lab::{MotionOscillationTracker, run_command_lab};
use craft_sim::{Formation, Order, Stance, TeamId, UnitKind};

use super::common::{MockTerrain, flat_world, run_ticks};

#[test]
fn command_lab_builtin_scenarios_all_pass() {
    let results = run_command_lab();
    assert!(results.len() >= 4, "应包含至少 4 个指令回归场景");
    for result in &results {
        assert!(
            result.passed,
            "指令回归场景 `{}` 失败: {:?}, metrics={:?}",
            result.scenario, result.failures, result.metrics
        );
        assert!(result.metrics.ticks > 0, "场景 `{}` 未采集样本", result.scenario);
    }
}

#[test]
fn manual_stance_override_does_not_detach_squad_movement_or_change_others() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        6,
        Formation::Line,
    );
    let members = w.squad_members(sq);
    let selected = members[0];
    let baseline_other_stance = w.unit_stance(members[1]).unwrap();
    w.issue_squad_order(
        sq,
        Order::Move {
            target: Vec2::new(25.0, 10.0),
        },
    );
    w.issue_order(&[selected], Order::SetStance(Stance::HoldFire));
    assert_eq!(w.unit_stance(selected), Some(Stance::HoldFire));
    assert_eq!(w.unit_stance(members[1]), Some(baseline_other_stance));
    assert_eq!(w.unit_is_individually_controlled(selected), Some(true));
    assert_eq!(w.unit_is_individually_controlled(members[1]), Some(false));
    assert!(matches!(w.unit_order(selected), Some(Order::Move { .. })));

    let start = w.unit_position(selected).unwrap();
    run_ticks(&mut w, &terrain, 160);
    let end = w.unit_position(selected).unwrap();
    assert!(
        xz_dist(start, end) > 3.0,
        "独立姿态覆盖不应阻断小队移动指令"
    );
}

#[test]
fn full_squad_order_clears_individual_order_override() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        6,
        Formation::Line,
    );
    let members = w.squad_members(sq);
    let selected = members[0];
    w.issue_order(
        &[selected],
        Order::Move {
            target: Vec2::new(10.0, 25.0),
        },
    );
    run_ticks(&mut w, &terrain, 20);
    assert_eq!(w.unit_is_individually_controlled(selected), Some(true));

    let all = w.squad_members(sq);
    w.issue_order(&all, Order::Stop);
    for id in all {
        assert_eq!(
            w.unit_is_individually_controlled(id),
            Some(false),
            "整队指令应清理单兵独立控制"
        );
        assert!(matches!(w.unit_order(id), Some(Order::Stop)));
    }
}

#[test]
fn motion_tracker_detects_alternating_jitter() {
    let mut tracker = MotionOscillationTracker::default();
    for i in 0..20 {
        let x = if i % 2 == 0 { 0.0 } else { 0.2 };
        let yaw = if i % 2 == 0 { 0.0 } else { 0.3 };
        tracker.observe(Vec3::new(x, 0.0, 1.0), yaw);
    }
    assert!(
        tracker.direction_flips >= 10,
        "往复位移应被识别为方向反转: {}",
        tracker.direction_flips
    );
    assert!(
        tracker.yaw_flips >= 10,
        "朝向反复摆动应被识别为抖动: {}",
        tracker.yaw_flips
    );
    assert!(
        tracker.rapid_oscillation_windows > 0,
        "往复位移应触发原地高频抖动窗口"
    );
}

fn xz_dist(a: Vec3, b: Vec3) -> f32 {
    let dx = a.x - b.x;
    let dz = a.z - b.z;
    (dx * dx + dz * dz).sqrt()
}

fn squad_centroid(w: &craft_sim::SimWorld, sq: craft_sim::SquadId) -> Vec2 {
    let members = w.squad_members(sq);
    let mut c = Vec2::ZERO;
    let mut n = 0.0_f32;
    for id in members {
        if let Some(p) = w.unit_position(id) {
            c += Vec2::new(p.x, p.z);
            n += 1.0;
        }
    }
    if n > 0.0 { c / n } else { c }
}

#[test]
fn player_attack_move_keeps_formations_near_clicked_area() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let cav = w.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        6,
        Formation::Line,
    );
    let sw = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(12.0, 12.0),
        8,
        Formation::Line,
    );
    let arch = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(11.0, 14.0),
        8,
        Formation::Line,
    );
    let mut all = Vec::new();
    for sq in [cav, sw, arch] {
        all.extend(w.squad_members(sq));
    }
    let click = Vec2::new(50.0, 12.0);
    w.issue_order(&all, Order::AttackMove { target: click });
    run_ticks(&mut w, &terrain, 700);

    // 各小队按编组偏移落在点击区域附近（组重心=点击点），不能自行跑去地图中心。
    let map_center = Vec2::new(32.0, 32.0);
    for (sq, offset) in [
        (cav, Vec2::new(-1.0, -2.0)),
        (sw, Vec2::new(1.0, 0.0)),
        (arch, Vec2::new(0.0, 2.0)),
    ] {
        let expected = click + offset;
        let got = squad_centroid(&w, sq);
        assert!(
            (got - expected).length() < 1.5,
            "小队 {sq:?} 应停在点击区域预期阵位 {expected:?}，实际 {got:?}"
        );
        assert!(
            (got - map_center).length() > 10.0,
            "玩家攻击移动编队不应被 AI 清剿集结拉向地图中心，实际 {got:?}"
        );
    }
}

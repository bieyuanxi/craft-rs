//! craft-sim 集成测试子模块：火油投手（#43）。

use super::common::*;

#[test]
fn fire_pot_ignites_patch_burns_target_without_explosion() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let thrower = w.spawn_unit(UnitKind::FirePotThrower, TeamId(0), Vec2::new(10.0, 10.0));
    let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 25.0));
    w.issue_order(&[thrower], Order::Hold);
    w.issue_order(&[target], Order::Hold);

    let mut events = Vec::new();
    let mut projectiles = Vec::new();
    let mut snaps = Vec::new();
    let mut saw_fire_pot_projectile = false;
    let mut saw_ignited = false;
    let mut saw_burn_ratio = false;
    let mut saw_explosion = false;
    for _ in 0..260 {
        w.tick(&terrain);
        w.drain_events(&mut events);
        w.projectiles_snapshot(&mut projectiles);
        if projectiles
            .iter()
            .any(|p| p.kind == ProjectileKind::FirePot)
        {
            saw_fire_pot_projectile = true;
        }
        for e in events.drain(..) {
            match e {
                SimEvent::Impact {
                    kind: ProjectileKind::FirePot,
                    ..
                } => {}
                SimEvent::FireIgnited { radius, .. } => {
                    saw_ignited = true;
                    assert!((radius - 2.8).abs() < 1e-4, "火场半径应为 2.8m: {radius}");
                }
                SimEvent::Explosion { .. } => saw_explosion = true,
                _ => {}
            }
        }
        let mut fire_snaps = Vec::new();
        w.fire_patches_snapshot(&mut fire_snaps);
        if let Some(p) = fire_snaps.first() {
            assert!((p.radius - 2.8).abs() < 1e-4);
            assert!(p.remaining > 0.0 && p.remaining <= 4.0 + 1e-3);
            assert_eq!(p.owner_team, TeamId(0));
        }
        w.units_snapshot(&mut snaps);
        if snaps.iter().any(|s| s.id == target && s.burn_ratio > 0.0) {
            saw_burn_ratio = true;
        }
    }
    assert!(saw_fire_pot_projectile, "应发射火油罐弹丸");
    assert!(saw_ignited, "落地应触发 FireIgnited 事件");
    assert!(!saw_explosion, "火油罐不得走炮兵爆炸/开坑分支");
    assert!(saw_burn_ratio, "快照应输出灼烧进度 burn_ratio");
    let target_snap = snaps.iter().find(|s| s.id == target).unwrap();
    assert!(
        target_snap.hp_ratio < 0.95,
        "初始爆燃与持续灼烧应造成明显伤害: hp={}",
        target_snap.hp_ratio
    );
}

#[test]
fn fire_pot_ignores_friendly_screen_and_respects_direct_los() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let thrower = w.spawn_unit(UnitKind::FirePotThrower, TeamId(0), Vec2::new(10.0, 10.0));
    // 友军直接挡在弹道上：火油罐只检测敌方单位，不拦截、不受伤。
    let friend = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(10.0, 17.0));
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 25.0));
    w.issue_order(&[thrower], Order::Hold);
    w.issue_order(&[friend], Order::Hold);
    w.issue_order(&[enemy], Order::Hold);
    let mut snaps = Vec::new();
    let mut saw_patch = false;
    for _ in 0..260 {
        w.tick(&terrain);
        w.fire_patches_snapshot(&mut Vec::new());
        if w.fire_patch_count() > 0 {
            saw_patch = true;
        }
    }
    assert!(saw_patch, "火油罐应越过友军命中敌方并生成火场");
    w.units_snapshot(&mut snaps);
    let f = snaps.iter().find(|s| s.id == friend).unwrap();
    let e = snaps.iter().find(|s| s.id == enemy).unwrap();
    assert_eq!(f.hp_ratio, 1.0, "默认友伤关闭时挡在前排的友军不应受伤");
    assert!(e.hp_ratio < 1.0, "火场应灼烧敌方目标");

    // 1.2m 矮墙阻断直线 LOS：中度直射投掷不得隔墙开火。
    let walled = MockTerrain::with_wall(0.0, 64.0, 20.0, 21.0, 1.2);
    let mut w2 = flat_world();
    let thrower2 = w2.spawn_unit(UnitKind::FirePotThrower, TeamId(0), Vec2::new(10.0, 10.0));
    let enemy2 = w2.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 26.0));
    w2.issue_order(&[thrower2], Order::Hold);
    w2.issue_order(&[enemy2], Order::Hold);
    let mut proj = Vec::new();
    let mut events = Vec::new();
    let mut ignited = false;
    for _ in 0..260 {
        w2.tick(&walled);
        w2.drain_events(&mut events);
        w2.projectiles_snapshot(&mut proj);
        assert!(
            proj.iter().all(|p| p.kind != ProjectileKind::FirePot),
            "直射火油投手不应隔墙发射火油罐"
        );
        if events
            .iter()
            .any(|e| matches!(e, SimEvent::FireIgnited { .. }))
        {
            ignited = true;
        }
    }
    assert!(!ignited, "隔墙不应产生火场");
    w2.units_snapshot(&mut snaps);
    let e2 = snaps.iter().find(|s| s.id == enemy2).unwrap();
    assert_eq!(e2.hp_ratio, 1.0, "隔墙目标不应受到火场伤害");
}

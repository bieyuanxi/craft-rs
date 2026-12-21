//! #37 弓骑兵：双武器切换、骑射风筝/移动射击、指令优先级与地形受阻。

use super::common::*;
use craft_sim::WeaponMode;

fn find_snapshot<'a>(units: &'a [SimSnapshot], id: UnitId) -> &'a SimSnapshot {
    units
        .iter()
        .find(|u| u.id == id)
        .expect("测试单位应存活并出现在快照中")
}

fn tick_with_events(
    world: &mut SimWorld,
    terrain: &MockTerrain,
    units: &mut Vec<SimSnapshot>,
    events: &mut Vec<SimEvent>,
) {
    world.tick(terrain);
    world.drain_events(events);
    world.units_snapshot(units);
}

#[test]
fn horse_archer_catalog_weapon_profile_and_counters() {
    let kind = UnitKind::HorseArcher;
    let def = kind.def();
    assert_eq!(def.display_name, "弓骑兵");
    assert_eq!(UnitKind::from_id("horsearcher"), Some(kind));
    assert_eq!(UnitKind::from_id("ranger"), Some(kind));
    assert_eq!(def.stats.attack_range, 24.0);
    assert_eq!(def.stats.projectile_speed, 30.0);

    let bow = kind.active_weapon(WeaponMode::Bow);
    assert!(bow.is_ranged);
    assert_eq!(bow.range, 24.0);
    assert_eq!(bow.damage, 9.0);
    assert_eq!(bow.interval, 1.5);
    assert_eq!(bow.windup, 0.0);

    let sword = kind.active_weapon(WeaponMode::Sword);
    assert!(!sword.is_ranged);
    assert_eq!(sword.range, 2.0);
    assert_eq!(sword.damage, 10.0);
    assert_eq!(sword.interval, 0.8);
    assert!((sword.windup - 0.16).abs() < 1e-6);

    // 克制：弓骑兵克制弓手/高抛弓手/火炮；被长矛兵与骑兵克制。
    assert!((kind.counter_multiplier(UnitKind::Archer) - 1.2).abs() < 1e-6);
    assert!((kind.counter_multiplier(UnitKind::HighArcArcher) - 1.2).abs() < 1e-6);
    assert!((kind.counter_multiplier(UnitKind::Cannon) - 1.5).abs() < 1e-6);
    assert!((UnitKind::Spearman.counter_multiplier(kind) - 1.5).abs() < 1e-6);
    assert!((UnitKind::Cavalry.counter_multiplier(kind) - 1.4).abs() < 1e-6);
}

#[test]
fn horse_archer_switches_weapons_with_swap_lock_and_hysteresis() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let ha = w.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(20.0, 20.0));
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 22.0));
    w.issue_order(&[ha], Order::Hold);
    w.issue_order(&[enemy], Order::Hold);

    let mut units = Vec::new();
    let mut events = Vec::new();
    let mut shots = 0usize;
    let mut first_sword: Option<u32> = None;
    let mut first_damage: Option<u32> = None;
    let mut saw_swap = false;
    for tick in 1..=60u32 {
        tick_with_events(&mut w, &terrain, &mut units, &mut events);
        shots += events
            .iter()
            .filter(|e| matches!(e, SimEvent::Shot { owner, .. } if *owner == ha))
            .count();
        let hu = find_snapshot(&units, ha);
        let eu = find_snapshot(&units, enemy);
        if hu.weapon_mode == WeaponMode::Sword && first_sword.is_none() {
            first_sword = Some(tick);
        }
        if hu.weapon_swap_progress > 0.0 && hu.weapon_swap_progress < 1.0 {
            saw_swap = true;
        }
        if eu.hp_ratio < 1.0 && first_damage.is_none() {
            first_damage = Some(tick);
        }
    }
    assert_eq!(shots, 0, "2.2m 内应直接切短剑，而不是先射箭");
    assert!(saw_swap, "换武器期间快照应给出 0..1 的换武器进度");
    let sword_tick = first_sword.expect("目标进入 2.2m 应切换短剑");
    assert_eq!(
        find_snapshot(&units, ha).weapon_mode,
        WeaponMode::Sword,
        "短剑状态应保持（目标在 2.0–3.0m 滞回区间内不抖动切回弓）"
    );
    let damage_tick = first_damage.expect("短剑命中应造成伤害");
    // 换武器锁定 0.30s ≈ 9.6 tick，再加短剑前摇 0.16s ≈ 5.12 tick。
    assert!(
        damage_tick >= sword_tick + 8,
        "换武器锁定期间不应造成伤害: sword_tick={sword_tick}, damage_tick={damage_tick}"
    );

    // 目标撤离到 3.0m 以外：切回弓并再经历一次换武器锁定。
    w.issue_order(
        &[enemy],
        Order::Move {
            target: Vec2::new(20.0, 40.0),
        },
    );
    let mut saw_bow_back = false;
    let mut saw_bow_swap = false;
    for _ in 0..100u32 {
        tick_with_events(&mut w, &terrain, &mut units, &mut events);
        let hu = find_snapshot(&units, ha);
        if hu.weapon_mode == WeaponMode::Bow {
            if hu.weapon_swap_progress > 0.0 && hu.weapon_swap_progress < 1.0 {
                saw_bow_swap = true;
            }
            if saw_bow_swap {
                saw_bow_back = true;
                break;
            }
        }
    }
    assert!(
        saw_bow_back,
        "目标拉开到 3.0m 以外应带过渡切回弓"
    );
}

#[test]
fn horse_archer_kites_closing_melee_and_shoots_while_moving() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let ha = w.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(32.0, 30.0));
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(32.0, 38.0));
    let start = w.unit_position(ha).unwrap();
    let speed = UnitKind::HorseArcher.default_stats().speed;

    let mut units = Vec::new();
    let mut events = Vec::new();
    let mut prev = start;
    let mut moving_shots = 0usize;
    let mut always_bow = true;
    for _ in 0..200u32 {
        tick_with_events(&mut w, &terrain, &mut units, &mut events);
        let hu = find_snapshot(&units, ha);
        let eu = find_snapshot(&units, enemy);
        let moved = ((hu.pos.x - prev.x).powi(2) + (hu.pos.z - prev.z).powi(2)).sqrt();
        let shot_this_tick = events
            .iter()
            .any(|e| matches!(e, SimEvent::Shot { owner, .. } if *owner == ha));
        if shot_this_tick {
            let speed_now = w.unit_momentum(ha).map_or(0.0, |m| m.length() / 4.0);
            if moved > 0.02 && speed_now > speed * 0.3 {
                moving_shots += 1;
            }
        }
        if hu.weapon_mode != WeaponMode::Bow {
            always_bow = false;
        }
        prev = hu.pos;
        let _ = eu;
        if find_snapshot(&units, enemy).hp_ratio <= 0.0 {
            break;
        }
    }
    let end = w.unit_position(ha).unwrap();
    let enemy_pos = w.unit_position(enemy).unwrap();
    let moved_away = ((end.x - start.x).powi(2) + (end.z - start.z).powi(2)).sqrt();
    let separation = ((end.x - enemy_pos.x).powi(2) + (end.z - enemy_pos.z).powi(2)).sqrt();
    assert!(
        moved_away > 4.0,
        "最近威胁进入 9m 后应持续后撤拉开: moved_away={moved_away}"
    );
    assert!(
        separation > 6.0,
        "后撤应保持与追击步兵的安全距离: separation={separation}"
    );
    assert!(always_bow, "未被贴身时保持弓模式风筝");
    assert!(
        moving_shots > 0,
        "后撤过程中应能边移动边回头射击（回马箭）"
    );
}

#[test]
fn horse_archer_hold_does_not_kite_and_charge_has_no_bonus() {
    // Hold：敌人在 6m 外逼近时原地射击、不后撤，贴身切短剑。
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let ha = w.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(32.0, 20.0));
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(32.0, 26.0));
    w.issue_order(&[ha], Order::Hold);
    let start = w.unit_position(ha).unwrap();
    let mut units = Vec::new();
    let mut events = Vec::new();
    let mut shots = 0usize;
    let mut saw_sword = false;
    for _ in 0..180u32 {
        tick_with_events(&mut w, &terrain, &mut units, &mut events);
        shots += events
            .iter()
            .filter(|e| matches!(e, SimEvent::Shot { owner, .. } if *owner == ha))
            .count();
        if find_snapshot(&units, ha).weapon_mode == WeaponMode::Sword {
            saw_sword = true;
        }
        if find_snapshot(&units, enemy).hp_ratio <= 0.0 {
            break;
        }
    }
    let end = w.unit_position(ha).unwrap();
    assert!(
        ((end.x - start.x).powi(2) + (end.z - start.z).powi(2)).sqrt() < 0.05,
        "Hold 指令下弓骑兵不应自动后撤: start={start:?}, end={end:?}"
    );
    assert!(shots > 0, "Hold 下应对逼近敌人原地射击");
    assert!(saw_sword, "敌人贴身后应切短剑反击");

    // Charge：放弃自动风筝向目标压上，且不享受骑兵 1.4× 冲锋加速。
    let mut cw = flat_world();
    let charger = cw.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(20.0, 20.0));
    let near_enemy = cw.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 26.0));
    cw.issue_order(&[near_enemy], Order::Hold);
    cw.issue_order(
        &[charger],
        Order::Charge {
            target: Vec2::new(20.0, 50.0),
        },
    );
    let base_speed = UnitKind::HorseArcher.default_stats().speed;
    let mut max_speed = 0.0_f32;
    let mut units = Vec::new();
    let mut events = Vec::new();
    for _ in 0..20u32 {
        tick_with_events(&mut cw, &terrain, &mut units, &mut events);
        if let Some(m) = cw.unit_momentum(charger) {
            max_speed = max_speed.max(m.length() / 4.0);
        }
    }
    let end = cw.unit_position(charger).unwrap();
    assert!(
        end.z > 20.4,
        "Charge 应放弃风筝向目标前进而非后撤: end={end:?}"
    );
    assert!(
        max_speed <= base_speed * 1.08,
        "弓骑兵 Charge 不享受骑兵冲锋加速: max_speed={max_speed}, base={base_speed}"
    );
}

#[test]
fn horse_archer_kiting_works_under_l2_lod_stride() {
    let cfg = SimConfig {
        l0_quota: 0,
        l1_quota: 0,
        ..SimConfig::default()
    };
    let mut w = SimWorld::new(flat_grid(), cfg);
    let terrain = MockTerrain::flat();
    let squad = w.spawn_squad(
        UnitKind::HorseArcher,
        TeamId(0),
        Vec2::new(32.0, 34.0),
        1,
        Formation::Line,
    );
    w.issue_squad_order(
        squad,
        Order::AttackMove {
            target: Vec2::new(32.0, 34.0),
        },
    );
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(32.0, 40.0));
    w.issue_order(
        &[enemy],
        Order::AttackMove {
            target: Vec2::new(32.0, 34.0),
        },
    );
    w.assign_simulation_lod();
    let counts = w.sim_lod_counts();
    assert!(counts[2] > 0, "测试应覆盖 L2 降频单位: {counts:?}");
    let start = w.unit_position(UnitId(0)).unwrap();
    for _ in 0..200u32 {
        w.tick(&terrain);
    }
    let end = w.unit_position(UnitId(0)).unwrap();
    let moved = ((end.x - start.x).powi(2) + (end.z - start.z).powi(2)).sqrt();
    assert!(
        moved > 2.5,
        "L2 降频下骑射风筝仍应驱动后撤: moved={moved}"
    );
}

#[test]
fn horse_archer_blocked_retreat_stops_and_draws_sword() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    // 贴近地图左边界，后撤方向 -X 会被边界挡住。
    let ha = w.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(2.0, 20.0));
    let enemy = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(8.0, 20.0));
    let start = w.unit_position(ha).unwrap();
    let mut units = Vec::new();
    let mut events = Vec::new();
    let mut saw_sword = false;
    let mut max_x = start.x;
    for _ in 0..260u32 {
        tick_with_events(&mut w, &terrain, &mut units, &mut events);
        let hu = find_snapshot(&units, ha);
        max_x = max_x.max(hu.pos.x);
        if hu.weapon_mode == WeaponMode::Sword {
            saw_sword = true;
        }
        if find_snapshot(&units, enemy).hp_ratio <= 0.0 {
            break;
        }
    }
    assert!(
        max_x <= start.x + 0.25,
        "后撤受阻后不应反向冲锋: start_x={}, max_x={max_x}",
        start.x
    );
    assert!(
        saw_sword,
        "后撤受阻停止后，敌人追到 2.2m 应切短剑迎战"
    );
}

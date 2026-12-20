//! 玫瑰骑士（传说双手大剑单位）技能与确定性测试。

use super::common::*;

/// 生成一个原地待命（不索敌、不攻击、不移动）的敌方小队，返回其小队与单位 id。
fn spawn_dummy(world: &mut SimWorld, kind: UnitKind, center: Vec2) -> (SquadId, UnitId) {
    let sq = world.spawn_squad(kind, TeamId(1), center, 1, Formation::Line);
    world.issue_squad_order(sq, Order::SetStance(Stance::HoldFire));
    let id = world.squad_members(sq)[0];
    (sq, id)
}

fn hp_ratio_of(units: &[SimSnapshot], id: UnitId) -> f32 {
    units
        .iter()
        .find(|u| u.id == id)
        .map(|u| u.hp_ratio)
        .expect("快照中应包含目标单位")
}

#[test]
fn rose_knight_spin_hits_all_nearby_enemies_once_and_ignores_far_targets() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let knight_sq = w.spawn_squad(
        UnitKind::RoseKnight,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        1,
        Formation::Line,
    );
    // 三个近处敌人均位于旋转大剑半径（3.6m）内，远处敌人位于半径外。
    let near_centers = [
        Vec2::new(21.2, 20.0),
        Vec2::new(20.0, 21.8),
        Vec2::new(21.6, 21.8),
    ];
    let mut near_ids = Vec::new();
    for center in near_centers {
        let (_, id) = spawn_dummy(&mut w, UnitKind::Swordsman, center);
        near_ids.push(id);
    }
    let (_, far_id) = spawn_dummy(&mut w, UnitKind::Swordsman, Vec2::new(26.0, 20.0));
    w.issue_squad_order(
        knight_sq,
        Order::AttackMove {
            target: Vec2::new(22.0, 20.0),
        },
    );

    let mut spin_triggered = false;
    for _ in 0..10 {
        w.tick(&terrain);
        let mut units = Vec::new();
        w.units_snapshot(&mut units);
        if near_ids.iter().any(|id| hp_ratio_of(&units, *id) < 0.99) {
            // 旋转大剑应同时命中半径内全部敌人（单次 1.5x 攻击伤害 78 点，剑士无近战甲）。
            for id in &near_ids {
                let ratio = hp_ratio_of(&units, *id);
                assert!(
                    (0.20..0.25).contains(&ratio),
                    "旋转大剑应对范围内敌人造成约 78 点伤害，实际 hp_ratio={ratio}"
                );
            }
            assert!(
                (hp_ratio_of(&units, far_id) - 1.0).abs() < 1e-6,
                "半径外敌人不应被旋转大剑命中"
            );
            let knight = units
                .iter()
                .find(|u| u.kind == UnitKind::RoseKnight)
                .expect("快照应包含玫瑰骑士");
            assert_eq!(knight.state, UnitState::Attacking);
            spin_triggered = true;
            break;
        }
    }
    assert!(spin_triggered, "玫瑰骑士接近敌人后应触发旋转大剑");

    // 旋转期间快照应持续输出 0..=1 的进度，且单位原地保持攻击姿态。
    let mut active_ticks = 0;
    for _ in 0..8 {
        w.tick(&terrain);
        let mut units = Vec::new();
        w.units_snapshot(&mut units);
        let knight = units
            .iter()
            .find(|u| u.kind == UnitKind::RoseKnight)
            .expect("快照应包含玫瑰骑士");
        if knight.spin_progress > 0.0 {
            active_ticks += 1;
            assert!(knight.spin_progress <= 1.0);
            assert_eq!(knight.state, UnitState::Attacking);
        }
    }
    assert!(active_ticks > 0, "旋转大剑期间应输出旋转进度");
}

#[test]
fn rose_knight_heavy_strike_and_spin_cooldown_follow_design() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let knight_sq = w.spawn_squad(
        UnitKind::RoseKnight,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        1,
        Formation::Line,
    );
    // 用高生命的敌方玫瑰骑士作为木桩，便于观察每次攻击的伤害差与技能间隔。
    let (_, dummy_id) = spawn_dummy(&mut w, UnitKind::RoseKnight, Vec2::new(22.0, 20.0));
    w.issue_squad_order(
        knight_sq,
        Order::AttackMove {
            target: Vec2::new(22.0, 20.0),
        },
    );

    let mut last_hp = 1.0_f32;
    let mut damage_drops = Vec::new();
    let mut spin_windows: Vec<(usize, usize)> = Vec::new();
    let mut in_spin = false;
    let mut spin_start = 0usize;
    for tick in 0..220 {
        w.tick(&terrain);
        let mut units = Vec::new();
        w.units_snapshot(&mut units);
        let hp = hp_ratio_of(&units, dummy_id);
        if hp < last_hp - 1e-5 {
            damage_drops.push(last_hp - hp);
            last_hp = hp;
        }
        let knight = units
            .iter()
            .find(|u| u.kind == UnitKind::RoseKnight && u.team == TeamId(0))
            .expect("快照应包含己方玫瑰骑士");
        let spinning = knight.spin_progress > 0.0;
        if spinning && !in_spin {
            spin_start = tick;
            in_spin = true;
        } else if !spinning && in_spin {
            spin_windows.push((spin_start, tick));
            in_spin = false;
        }
    }

    assert!(
        damage_drops.len() >= 3,
        "220 tick 内应至少结算旋转大剑、玫瑰重斩与一次普通攻击: {damage_drops:?}"
    );
    // 旋转大剑 1.5x（42.9），玫瑰重斩 2.0x（57.2），普通攻击 1.0x（28.6）。
    assert!(
        damage_drops[1] > damage_drops[0] * 1.15,
        "旋转大剑后首次普攻应为玫瑰重斩且伤害更高: {damage_drops:?}"
    );
    assert!(
        damage_drops[2] < damage_drops[1] * 0.75,
        "玫瑰重斩进入冷却后应恢复普通攻击伤害: {damage_drops:?}"
    );

    assert!(
        spin_windows.len() >= 2,
        "6 秒冷却内应观察到两次旋转大剑: {spin_windows:?}"
    );
    let first_len = spin_windows[0].1 - spin_windows[0].0;
    assert!(
        (18..=23).contains(&first_len),
        "旋转大剑应持续约 0.65s（约 21 tick），实际 {first_len}"
    );
    let gap = spin_windows[1].0 - spin_windows[0].0;
    assert!(
        (188..=196).contains(&gap),
        "旋转大剑冷却应约 6s（192 tick），实际 {gap}"
    );
}

#[test]
fn rose_knight_combat_is_deterministic() {
    let run = || {
        let terrain = MockTerrain::flat();
        let mut w = flat_world();
        let a = w.spawn_squad(
            UnitKind::RoseKnight,
            TeamId(0),
            Vec2::new(20.0, 20.0),
            1,
            Formation::Line,
        );
        let b = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(23.0, 20.0),
            4,
            Formation::Line,
        );
        let c = w.spawn_squad(
            UnitKind::Cavalry,
            TeamId(1),
            Vec2::new(17.0, 20.0),
            2,
            Formation::Line,
        );
        w.issue_squad_order(
            a,
            Order::AttackMove {
                target: Vec2::new(21.0, 20.0),
            },
        );
        w.issue_squad_order(
            b,
            Order::AttackMove {
                target: Vec2::new(20.0, 20.0),
            },
        );
        w.issue_squad_order(
            c,
            Order::AttackMove {
                target: Vec2::new(20.0, 20.0),
            },
        );
        for _ in 0..180 {
            w.tick(&terrain);
        }
        let mut units = Vec::new();
        let mut projectiles = Vec::new();
        w.units_snapshot(&mut units);
        w.projectiles_snapshot(&mut projectiles);
        (units, projectiles)
    };
    assert_eq!(run(), run(), "玫瑰骑士技能与战斗流程必须保持确定性");
}

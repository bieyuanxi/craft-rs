//! craft-sim 集成测试子模块：ai_momentum。

use super::common::*;

#[test]
fn stance_change_does_not_interrupt_rout() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq0 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        10,
        Formation::Line,
    );
    let sq1 = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(24.0, 20.0),
        16,
        Formation::Line,
    );
    w.issue_squad_order(sq0, Order::AttackMove { target: Vec2::new(26.0, 20.0) });
    w.issue_squad_order(sq1, Order::AttackMove { target: Vec2::new(18.0, 20.0) });
    let routed = {
        let mut routed = None;
        for _ in 0..4000 {
            w.tick(&terrain);
            if w.squad_is_routing(sq0) == Some(true) {
                routed = Some(sq0);
                break;
            }
            if w.squad_is_routing(sq1) == Some(true) {
                routed = Some(sq1);
                break;
            }
        }
        routed.expect("heavy casualties should trigger a rout before annihilation")
    };
    w.issue_squad_order(routed, Order::SetStance(Stance::HoldFire));
    assert_eq!(
        w.squad_is_routing(routed),
        Some(true),
        "non-movement order must not cancel rout"
    );
}

#[test]
fn hierarchy_group_orders_preserve_relative_squad_layout() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let left = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(12.0, 10.0),
        8,
        Formation::Square,
    );
    let right = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(28.0, 10.0),
        8,
        Formation::Square,
    );
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 45.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![left, right]);
    let centroid = |w: &SimWorld, sq: SquadId| -> Vec2 {
        let mut sum = Vec2::ZERO;
        let mut n = 0u32;
        for id in w.squad_members(sq) {
            if let Some(p) = w.unit_position(id) {
                sum += Vec2::new(p.x, p.z);
                n += 1;
            }
        }
        if n > 0 { sum / n as f32 } else { Vec2::ZERO }
    };
    run_ticks(&mut w, &terrain, 150);
    let cl = centroid(&w, left);
    let cr = centroid(&w, right);
    assert!(
        (cl.x - 12.0).abs() < 1.0 && (cr.x - 28.0).abs() < 1.0,
        "同群小队共享目标点时应保持初始横向站位: left={cl:?}, right={cr:?}"
    );
    assert!(
        (cr.x - cl.x - 16.0).abs() < 1.5,
        "同群小队间距不应向同一点收敛: left={cl:?}, right={cr:?}"
    );
    assert!(cl.y > 20.0 && cr.y > 20.0, "两队应共同推进: {cl:?} {cr:?}");
}

#[test]
fn hierarchy_assault_group_follows_advance_then_focus_area() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    let enemy = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 46.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(enemy, Order::Hold);
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 42.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![sq]);
    w.tick(&terrain);
    let target = match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected AI AttackMove, got {other:?}"),
    };
    assert!((target - Vec2::new(20.0, 42.0)).length() < 1.0, "target={target:?}");

    // 设置集火区域覆盖敌军位置：主攻目标应切换到集火区域。
    let orders = CampaignOrders {
        focus_area: Some(Vec2::new(20.0, 46.0)),
        ..CampaignOrders::advance(Vec2::new(20.0, 42.0))
    };
    w.set_campaign_orders(TeamId(0), orders);
    for _ in 0..70 {
        w.tick(&terrain);
    }
    let (_, _, _, _, focus_active) = w.campaign_objectives(TeamId(0)).unwrap();
    assert!(focus_active, "focus area with enemy nearby should activate");
    let target = match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected AI AttackMove after focus, got {other:?}"),
    };
    assert!(
        (target - Vec2::new(20.0, 46.0)).length() < 1.5,
        "assault objective should switch to focus area: {target:?}"
    );
    assert!(w.ai_stats().orders_issued > 0);
    assert!(w.ai_stats().max_us > 0 || w.ai_stats().decisions > 0);
}

#[test]
fn hierarchy_roles_reserve_support_and_defend_behavior() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let reserve = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(10.0, 10.0),
        8,
        Formation::Line,
    );
    let assault = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(30.0, 20.0),
        8,
        Formation::Line,
    );
    let archer = w.spawn_squad(
        UnitKind::Archer,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        8,
        Formation::Line,
    );
    let defender = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(45.0, 45.0),
        8,
        Formation::Line,
    );
    let enemy = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(20.0, 55.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(enemy, Order::Hold);
    let mut orders = CampaignOrders::advance(Vec2::new(20.0, 50.0));
    orders.reserve_point = Some(Vec2::new(10.0, 10.0));
    orders.defend_point = Some(Vec2::new(45.0, 45.0));
    w.set_campaign_orders(TeamId(0), orders);
    w.create_battle_group(TeamId(0), GroupRole::Reserve, vec![reserve]);
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![assault]);
    w.create_battle_group(TeamId(0), GroupRole::RangedSupport, vec![archer]);
    w.create_battle_group(TeamId(0), GroupRole::Defend, vec![defender]);
    for _ in 0..4 {
        w.tick(&terrain);
    }
    assert!(matches!(w.squad_order(reserve), Some(Order::Hold)), "reserve must hold");
    assert!(matches!(w.squad_order(defender), Some(Order::Hold)), "defender at point must hold");
    let assault_target = match w.squad_order(assault) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected assault AttackMove, got {other:?}"),
    };
    let support_target = match w.squad_order(archer) {
        Some(Order::AttackMove { target }) => *target,
        other => panic!("expected support AttackMove, got {other:?}"),
    };
    assert!(
        support_target.y < assault_target.y - 10.0,
        "ranged support should trail assault: support={support_target:?}, assault={assault_target:?}"
    );

    // 预备队在保持期内继续待命，超过保持时间后投入主攻。
    for _ in 0..100 {
        w.tick(&terrain);
    }
    assert!(matches!(w.squad_order(reserve), Some(Order::Hold)), "reserve should still hold early");
    for _ in 0..420 {
        w.tick(&terrain);
    }
    match w.squad_order(reserve) {
        Some(Order::AttackMove { target }) => {
            assert!(target.y > 40.0, "committed reserve should advance: {target:?}");
        }
        other => panic!("reserve should commit after hold window, got {other:?}"),
    }
}

#[test]
fn hierarchy_flank_targets_weaker_enemy_wing() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(30.0, 10.0),
        8,
        Formation::Wedge,
    );
    // 左侧（x=12）重兵，右侧（x=48）薄弱。
    for _ in 0..4 {
        let e = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(12.0, 45.0),
            8,
            Formation::Line,
        );
        w.issue_squad_order(e, Order::Hold);
    }
    let right = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(48.0, 45.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(right, Order::Hold);
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(30.0, 40.0)));
    let (_, _, flank_obj, side, _) = w.campaign_objectives(TeamId(0)).unwrap();
    assert_eq!(side, -1.0, "weaker wing is at +X (perp negative side)");
    assert!(flank_obj.x > 50.0, "flank objective should aim at weaker wing: {flank_obj:?}");
    w.create_battle_group(TeamId(0), GroupRole::Flank, vec![sq]);
    w.tick(&terrain);
    match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => {
            assert!((*target - flank_obj).length() < 1.5, "flank group targets {target:?}");
        }
        other => panic!("expected flank AttackMove, got {other:?}"),
    }
}

#[test]
fn flank_group_objective_is_clamped_inside_map_and_cavalry_leaves_boundary() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    // 蓝方主力居中、骑兵位于地图左边界附近；战役推进轴近似沿 +Z，
    // 使侧翼目标叠加 FLANK_OFFSET 后越过 x<0 边界（修复前会把骑兵压到 x=0 贴边滞留）。
    let main = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(40.0, 10.0),
        16,
        Formation::Square,
    );
    let flank = w.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(2.0, 10.0),
        24,
        Formation::Wedge,
    );
    let enemy = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(17.2, 50.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(enemy, Order::Hold);
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(17.2, 50.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![main]);
    w.create_battle_group(TeamId(0), GroupRole::Flank, vec![flank]);
    run_ticks(&mut w, &terrain, 2);

    let flank_group = w
        .battle_groups()
        .iter()
        .find(|g| g.role == GroupRole::Flank)
        .expect("flank group exists");
    let objective = flank_group.objective;
    assert!(
        (4.0..=60.0).contains(&objective.x) && (9.0..=55.0).contains(&objective.y),
        "侧翼目标应被夹到地图内并预留阵型边距: {objective:?}"
    );
    match w.squad_order(flank) {
        Some(Order::AttackMove { target }) => {
            assert!(
                (2.0..=62.0).contains(&target.x) && (2.0..=62.0).contains(&target.y),
                "下发给小队的目标必须在可活动地图内: {target:?}"
            );
        }
        other => panic!("expected flank AttackMove, got {other:?}"),
    }

    run_ticks(&mut w, &terrain, 120);
    let mut min_x = f32::INFINITY;
    let mut sum_z = 0.0;
    let mut count = 0;
    for id in w.squad_members(flank) {
        if let Some(p) = w.unit_position(id) {
            min_x = min_x.min(p.x);
            sum_z += p.z;
            count += 1;
        }
    }
    assert!(count > 0, "flank cavalry should still be alive");
    assert!(
        min_x > 1.0,
        "骑兵不应再贴在地图边界 x=0 上滞留: min_x={min_x}"
    );
    assert!(
        sum_z / count as f32 > 15.0,
        "侧翼骑兵应正常沿车道推进: avg_z={}",
        sum_z / count as f32
    );
}

#[test]
fn out_of_bounds_order_target_is_clamped_to_map() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(30.0, 30.0),
        8,
        Formation::Line,
    );
    w.issue_squad_order(
        sq,
        Order::AttackMove {
            target: Vec2::new(-50.0, 30.0),
        },
    );
    match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => {
            assert!(
                target.x >= 2.0 && target.x <= 62.0 && target.y >= 2.0 && target.y <= 62.0,
                "界外指令目标应在下发时夹到地图内部: {target:?}"
            );
        }
        other => panic!("expected clamped AttackMove, got {other:?}"),
    }
    run_ticks(&mut w, &terrain, 160);
    for id in w.squad_members(sq) {
        if let Some(p) = w.unit_position(id) {
            assert!(
                p.x >= 0.0 && p.x <= 64.0 && p.z >= 0.0 && p.z <= 64.0,
                "单位不应被界外目标拖出地图或卡在边界外: {p:?}"
            );
        }
    }
}

#[test]
fn player_order_interrupts_hierarchy_ai_until_resumed() {
    let mut w = flat_world();
    let terrain = MockTerrain::flat();
    let sq = w.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    w.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 44.0)));
    w.create_battle_group(TeamId(0), GroupRole::Assault, vec![sq]);
    w.tick(&terrain);
    assert!(matches!(w.squad_order(sq), Some(Order::AttackMove { .. })));
    assert_eq!(w.squad_is_ai_controlled(sq), Some(true));

    w.issue_squad_order(sq, Order::Move { target: Vec2::new(5.0, 5.0) });
    assert_eq!(w.squad_is_ai_controlled(sq), Some(false));
    for _ in 0..80 {
        w.tick(&terrain);
    }
    match w.squad_order(sq) {
        Some(Order::Move { target }) => assert!((*target - Vec2::new(5.0, 5.0)).length() < 0.1),
        other => panic!("manual order must not be overwritten by AI, got {other:?}"),
    }

    w.resume_squad_ai(sq);
    assert_eq!(w.squad_is_ai_controlled(sq), Some(true));
    for _ in 0..40 {
        w.tick(&terrain);
    }
    match w.squad_order(sq) {
        Some(Order::AttackMove { target }) => {
            assert!((*target - Vec2::new(20.0, 44.0)).length() < 1.5, "target={target:?}");
        }
        other => panic!("AI should resume after resume_squad_ai, got {other:?}"),
    }
}

#[test]
fn momentum_tracks_movement_and_decays_for_all_unit_kinds() {
    let terrain = MockTerrain::flat();
    for kind in [
        UnitKind::Swordsman,
        UnitKind::Archer,
        UnitKind::Cavalry,
        UnitKind::Cannon,
        UnitKind::HighArcArcher,
    ] {
        let mut w = flat_world();
        let id = w.spawn_unit(kind, TeamId(0), Vec2::new(20.0, 5.0));
        w.issue_order(
            &[id],
            Order::Move {
                target: Vec2::new(20.0, 55.0),
            },
        );
        run_ticks(&mut w, &terrain, 64);
        let p = w.unit_momentum(id).expect("unit alive");
        let base = kind.default_stats().speed * kind.mass();
        assert!(
            p.y > base * 0.6 && p.x.abs() < p.y * 0.1,
            "{kind:?} 动量应跟随 +Z 移动建立: p={p:?} base={base}"
        );
        w.issue_order(&[id], Order::Hold);
        run_ticks(&mut w, &terrain, 64);
        let idle = w.unit_momentum(id).unwrap();
        assert!(
            idle.length() < base * 0.05,
            "{kind:?} 停止后动量应衰减: {idle:?}"
        );
    }
}

#[test]
fn cavalry_charge_scatters_formation_and_is_slowed_by_impact() {
    let terrain = MockTerrain::flat();
    let build = || {
        let mut w = flat_world();
        let cav = w.spawn_unit(UnitKind::Cavalry, TeamId(0), Vec2::new(20.0, 8.0));
        let enemies: Vec<UnitId> = (0..5)
            .map(|i| {
                w.spawn_unit(
                    UnitKind::Swordsman,
                    TeamId(1),
                    Vec2::new(18.0 + i as f32, 24.0),
                )
            })
            .collect();
        for &e in &enemies {
            w.issue_order(&[e], Order::SetStance(Stance::HoldFire));
            w.issue_order(&[e], Order::Hold);
        }
        w.issue_order(
            &[cav],
            Order::AttackMove {
                target: Vec2::new(20.0, 24.0),
            },
        );
        let starts: Vec<Vec3> = enemies
            .iter()
            .map(|&e| w.unit_position(e).unwrap())
            .collect();
        (w, cav, enemies, starts)
    };
    let (mut w, cav, enemies, starts) = build();
    let mut max_momentum = 0.0f32;
    let mut max_cav_z = f32::MIN;
    let mut impact_momentum: Option<f32> = None;
    let mut impact_charge: Option<f32> = None;
    let mut impact_stagger = 0.0f32;
    let mut snap = Vec::new();
    for _ in 0..160 {
        w.tick(&terrain);
        if let Some(p) = w.unit_momentum(cav) {
            max_momentum = max_momentum.max(p.length());
        }
        if let Some(pos) = w.unit_position(cav) {
            max_cav_z = max_cav_z.max(pos.z);
        }
        w.units_snapshot(&mut snap);
        let damaged = snap
            .iter()
            .any(|s| s.team == TeamId(1) && s.hp_ratio < 1.0);
        if damaged && impact_momentum.is_none() {
            impact_momentum = Some(w.unit_momentum(cav).unwrap_or(Vec2::ZERO).length());
            impact_charge = snap.iter().find(|s| s.id == cav).map(|s| s.charge);
            impact_stagger = w.unit_stagger(cav).unwrap_or(0.0);
        }
    }
    let impact_momentum = impact_momentum.expect("骑兵冲锋应撞击并伤害敌方阵型");
    let impact_charge = impact_charge.unwrap();
    assert!(
        max_momentum > 4.5 * 6.0,
        "满冲锋动量应显著大于基础速度动量: {max_momentum}"
    );
    assert!(
        impact_momentum < max_momentum * 0.92,
        "撞击应抵消部分动量: max={max_momentum} after={impact_momentum}"
    );
    assert!(
        impact_charge < 0.25,
        "撞击应消耗骑兵冲锋值: {impact_charge}"
    );
    assert!(
        impact_stagger > 0.05,
        "撞击失调应让骑兵减速: stagger={impact_stagger}"
    );
    assert!(
        max_cav_z < 25.6,
        "骑兵不应无减速穿过阵型: max_z={max_cav_z}"
    );
    let displaced = enemies
        .iter()
        .zip(&starts)
        .filter_map(|(&e, &s)| w.unit_position(e).map(|p| xz_distance(p, s)))
        .fold(0.0f32, f32::max);
    assert!(
        displaced > 0.35,
        "冲撞应把阵型成员击退出原位: max_displacement={displaced}"
    );

    // 确定性：同构造重复运行，位置与动量完全一致。
    let (mut w2, cav2, enemies2, _) = build();
    run_ticks(&mut w2, &terrain, 160);
    for (id, id2) in std::iter::once((cav, cav2)).chain(
        enemies
            .iter()
            .copied()
            .zip(enemies2.iter().copied()),
    ) {
        assert_eq!(
            w.unit_position(id),
            w2.unit_position(id2),
            "位置确定性失败: {id:?}"
        );
        if let (Some(p1), Some(p2)) = (w.unit_momentum(id), w2.unit_momentum(id2)) {
            assert_eq!(p1, p2, "动量确定性失败: {id:?}");
        }
    }
}

#[test]
fn friendly_collision_transfers_momentum_without_damage() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let runner = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 10.0));
    let friend = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 16.0));
    w.issue_order(&[friend], Order::Hold);
    w.issue_order(
        &[runner],
        Order::Charge {
            target: Vec2::new(20.0, 16.0),
        },
    );
    let friend_start = w.unit_position(friend).unwrap();
    let mut snap = Vec::new();
    let mut pushed = 0.0f32;
    let mut saw_stagger = false;
    for _ in 0..100 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        assert!(
            snap.iter().all(|s| s.hp_ratio == 1.0),
            "友军碰撞只传递动量，不应造成伤害"
        );
        pushed = pushed.max(xz_distance(
            w.unit_position(friend).unwrap(),
            friend_start,
        ));
        if w.unit_stagger(runner).unwrap_or(0.0) > 0.2 {
            saw_stagger = true;
        }
    }
    assert!(saw_stagger, "撞上友军后动量被抵消，应产生失调减速");
    assert!(
        pushed > 0.15,
        "友军碰撞应把动量传给对方并推开: pushed={pushed}"
    );
}

#[test]
fn momentum_impact_applies_to_non_cavalry_and_is_mass_weighted() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let attacker = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 10.0));
    let target = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(20.0, 18.0));
    w.issue_order(&[target], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[target], Order::Hold);
    w.issue_order(
        &[attacker],
        Order::Charge {
            target: Vec2::new(20.0, 18.0),
        },
    );
    let start = w.unit_position(target).unwrap();
    let mut snap = Vec::new();
    let mut hit = false;
    let mut attacker_stagger_at_hit = 0.0f32;
    let mut target_stagger_at_hit = 0.0f32;
    for _ in 0..120 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        if snap.iter().any(|s| s.id == target && s.hp_ratio < 1.0) {
            hit = true;
            attacker_stagger_at_hit = w.unit_stagger(attacker).unwrap_or(0.0);
            target_stagger_at_hit = w.unit_stagger(target).unwrap_or(0.0);
            break;
        }
    }
    assert!(hit, "非骑兵冲锋指令也应按动量撞击造成伤害");
    assert!(
        attacker_stagger_at_hit > 0.0,
        "撞击应让攻击方产生失调"
    );
    assert!(
        target_stagger_at_hit > attacker_stagger_at_hit,
        "轻单位承受更大失调: attacker={attacker_stagger_at_hit} target={target_stagger_at_hit}"
    );
    run_ticks(&mut w, &terrain, 12);
    let pushed = xz_distance(w.unit_position(target).unwrap(), start);
    assert!(
        pushed > 0.25,
        "弓手应被动量冲击明显击退: pushed={pushed}"
    );
}

//! 近战攻击前摇（方案 A）：阶段状态机、命中帧校验、打断/取消、射程脱离与 LOD 一致性。

use super::common::*;
use craft_sim::AttackPhase;

fn snap_of(snap: &[SimSnapshot], id: UnitId) -> SimSnapshot {
    snap.iter()
        .find(|s| s.id == id)
        .copied()
        .unwrap_or_else(|| panic!("缺少单位快照 {id:?}"))
}

#[test]
fn melee_windup_resolves_on_hit_frame_and_keeps_attack_period() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let attacker = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 20.0));
    let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.6));
    w.issue_order(
        &[attacker],
        Order::AttackMove {
            target: Vec2::new(20.0, 21.6),
        },
    );
    w.issue_order(&[target], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[target], Order::Hold);

    let windup = UnitKind::Swordsman.windup_time();
    let interval = UnitKind::Swordsman.default_stats().attack_interval;
    let mut snap = Vec::new();
    let mut first_windup = None;
    let mut windup_progress = Vec::new();
    let mut hit_ticks = Vec::new();
    let mut last_hp = 1.0_f32;
    for tick in 1..=240u32 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        let a = snap_of(&snap, attacker);
        let e = snap_of(&snap, target);
        if a.attack_phase == AttackPhase::Windup && hit_ticks.is_empty() {
            first_windup.get_or_insert(tick);
            windup_progress.push((tick, a.windup_progress));
            assert!(
                e.hp_ratio >= 1.0 - 1e-6,
                "首次前摇期间不应提前扣血: tick={tick} hp={}",
                e.hp_ratio
            );
        }
        if e.hp_ratio < last_hp - 1e-6 {
            if hit_ticks.is_empty() {
                assert_eq!(
                    a.attack_phase,
                    AttackPhase::Recovery,
                    "命中帧当 tick 应转入 Recovery"
                );
                assert!(
                    (a.attack_cooldown - (interval - windup)).abs() < 0.05,
                    "命中帧后冷却应为攻击间隔-前摇: cd={} expected={}",
                    a.attack_cooldown,
                    interval - windup
                );
            }
            hit_ticks.push(tick);
            last_hp = e.hp_ratio;
            if hit_ticks.len() >= 4 {
                break;
            }
        }
    }

    let start = first_windup.expect("近战攻击应进入前摇阶段");
    let first_hit = hit_ticks[0];
    // 0.15s @ 32Hz = 4.8 tick → 前摇持续 5 tick 后在命中帧结算。
    assert_eq!(
        first_hit - start,
        5,
        "前摇命中帧时序不符: start={start}, hit={first_hit}"
    );
    assert!(
        windup_progress.len() >= 4,
        "应有多个 tick 的前摇进度快照: {windup_progress:?}"
    );
    assert!(
        windup_progress.windows(2).all(|w| w[1].1 > w[0].1),
        "前摇进度应单调递增: {windup_progress:?}"
    );
    assert!(
        windup_progress.iter().all(|(_, p)| *p >= 0.0 && *p < 1.0),
        "快照前摇进度应位于 [0,1): {windup_progress:?}"
    );

    // 攻击间隔包含前摇：连续命中间隔应约等于 attack_interval（0.9s×32≈28.8 tick），
    // 而不是 interval + windup。
    for pair in hit_ticks.windows(2) {
        let delta = pair[1] - pair[0];
        assert!(
            (27..=31).contains(&delta),
            "近战命中周期应保持约一个 attack_interval: deltas={hit_ticks:?}"
        );
    }
}

#[test]
fn melee_windup_cancel_by_order_or_hold_fire_produces_no_damage() {
    for cancel_with_hold_fire in [false, true] {
        let terrain = MockTerrain::flat();
        let mut w = flat_world();
        let attacker = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 20.0));
        let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.6));
        w.issue_order(
            &[attacker],
            Order::AttackMove {
                target: Vec2::new(20.0, 21.6),
            },
        );
        w.issue_order(&[target], Order::SetStance(Stance::HoldFire));
        w.issue_order(&[target], Order::Hold);

        let mut snap = Vec::new();
        let mut started = false;
        for _ in 0..20 {
            w.tick(&terrain);
            w.units_snapshot(&mut snap);
            if snap_of(&snap, attacker).attack_phase == AttackPhase::Windup {
                started = true;
                break;
            }
        }
        assert!(started, "应进入前摇用于取消测试");

        if cancel_with_hold_fire {
            // 收火并停止移动，避免 AttackMove 继续走到目标点发生碰撞伤害干扰断言。
            w.issue_order(&[attacker], Order::SetStance(Stance::HoldFire));
            w.issue_order(&[attacker], Order::Stop);
        } else {
            w.issue_order(&[attacker], Order::Stop);
        }
        // 取消生效当 tick 即应清空前摇且不造成伤害。
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        let a = snap_of(&snap, attacker);
        let e = snap_of(&snap, target);
        assert_eq!(
            a.attack_phase,
            AttackPhase::Idle,
            "取消前摇后应回到 Idle（hold_fire={cancel_with_hold_fire}）"
        );
        assert_eq!(a.windup_progress, 0.0, "取消后前摇进度应清零");
        assert!(
            (1.0 - e.hp_ratio).abs() < 1e-6,
            "取消前摇不应产生延迟伤害（hold_fire={cancel_with_hold_fire}）"
        );
        assert!(
            a.attack_cooldown <= 0.05,
            "前摇取消不应扣除完整攻击冷却（hold_fire={cancel_with_hold_fire}）: cd={}",
            a.attack_cooldown
        );
        if cancel_with_hold_fire {
            // 收火期间继续观察，确认不会在命中帧延迟补伤害。
            run_ticks(&mut w, &terrain, 12);
            w.units_snapshot(&mut snap);
            let e = snap_of(&snap, target);
            assert!(
                (1.0 - e.hp_ratio).abs() < 1e-6,
                "收火取消后不应延迟补伤害: hp={}",
                e.hp_ratio
            );
        }
    }
}

#[test]
fn melee_windup_timing_is_independent_of_lod_stride() {
    fn run(force_l2: bool) -> (u32, u32, Vec<usize>) {
        let terrain = MockTerrain::flat();
        let cfg = if force_l2 {
            SimConfig {
                l0_quota: 0,
                l1_quota: 0,
                ..SimConfig::default()
            }
        } else {
            SimConfig::default()
        };
        let mut w = SimWorld::with_seed(flat_grid(), cfg, 0xC0FF_EE12_3456_789A);
        // 模拟 LOD 按小队分配，使用单成员小队强制落到 L2。
        let atk_sq = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(20.0, 20.0),
            1,
            Formation::Line,
        );
        let tgt_sq = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(20.0, 21.6),
            1,
            Formation::Line,
        );
        let attacker = w.squad_members(atk_sq)[0];
        let target = w.squad_members(tgt_sq)[0];
        w.issue_order(
            &[attacker],
            Order::AttackMove {
                target: Vec2::new(20.0, 21.6),
            },
        );
        w.issue_order(&[target], Order::SetStance(Stance::HoldFire));
        w.issue_order(&[target], Order::Hold);
        w.assign_simulation_lod();
        let mut snap = Vec::new();
        let mut windup_start = None;
        let mut hit_tick = None;
        for tick in 1..=80u32 {
            w.tick(&terrain);
            if tick == 1 {
                assert!(
                    !force_l2 || w.sim_lod_counts() == [0, 0, 2],
                    "强制 LOD 场景应全部降为 L2: {:?}",
                    w.sim_lod_counts()
                );
            }
            w.units_snapshot(&mut snap);
            let a = snap_of(&snap, attacker);
            let e = snap_of(&snap, target);
            if a.attack_phase == AttackPhase::Windup {
                windup_start.get_or_insert(tick);
            }
            if e.hp_ratio < 1.0 - 1e-6 {
                hit_tick = Some(tick);
                break;
            }
        }
        (
            windup_start.expect("应进入前摇"),
            hit_tick.expect("命中帧应造成伤害"),
            w.sim_lod_counts().to_vec(),
        )
    }

    let (start_l0, hit_l0, _) = run(false);
    let (start_l2, hit_l2, counts_l2) = run(true);
    assert_eq!(
        hit_l0 - start_l0,
        5,
        "L0 前摇命中帧应跨 5 tick: start={start_l0}, hit={hit_l0}"
    );
    assert_eq!(
        hit_l2 - start_l2,
        5,
        "L2 降频单位前摇仍按真实 tick 推进，不应被 stride 拉长: counts={counts_l2:?}, start={start_l2}, hit={hit_l2}"
    );
}

#[test]
fn rose_knight_spin_still_resolves_instantly_under_windup_system() {
    let terrain = MockTerrain::flat();
    let mut w = flat_world();
    let knight = w.spawn_unit(UnitKind::RoseKnight, TeamId(0), Vec2::new(20.0, 20.0));
    let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.2));
    w.issue_order(
        &[knight],
        Order::AttackMove {
            target: Vec2::new(20.0, 21.2),
        },
    );
    w.issue_order(&[target], Order::SetStance(Stance::HoldFire));
    w.issue_order(&[target], Order::Hold);

    let mut snap = Vec::new();
    let mut triggered = false;
    for _ in 0..10 {
        w.tick(&terrain);
        w.units_snapshot(&mut snap);
        let k = snap_of(&snap, knight);
        let e = snap_of(&snap, target);
        if k.spin_progress > 0.0 || e.hp_ratio < 1.0 - 1e-6 {
            triggered = true;
            assert!(
                e.hp_ratio < 1.0 - 1e-6,
                "旋转大剑应在触发 tick 立即结算范围伤害，不等待前摇"
            );
            assert_ne!(
                k.attack_phase,
                AttackPhase::Windup,
                "技能触发不应处于普通近战前摇阶段"
            );
            break;
        }
    }
    assert!(triggered, "玫瑰骑士应触发旋转大剑技能");
}

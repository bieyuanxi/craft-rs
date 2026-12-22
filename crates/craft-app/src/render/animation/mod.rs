//! 单位姿态与动作计算：GPU 实例化与 CPU 回退路径共用同一套公式。
//!
//! 按姿态/攻击动作/死亡动画拆分为子模块，公共入口在此统一重导出。

pub(crate) mod attack;
pub(crate) mod death;
pub(crate) mod pose;

pub(crate) use attack::{AttackMotion, apply_charge_pose, apply_part_attack, apply_walk_limbs};
pub(crate) use death::death_pose;
pub(crate) use pose::{AttackAnim, compute_unit_pose};

#[cfg(test)]
mod tests {
    use super::*;
    use super::attack::{GREATSWORD_LEFT_ARM, GREATSWORD_RIGHT_ARM, GREATSWORD_REST_PIVOT};
    use super::pose::{attack_anim, attack_body_pose_from_anim};
    use bevy::prelude::*;
    use craft_sim::{UnitKind, UnitState, WeaponMode};
    use craft_core::{TeamId, UnitId};
    use crate::game::{DEATH_FX_LIFE, DeathFx};
    use crate::presentation::UnitSnapshot;

    fn snapshot(kind: UnitKind, x: f32, state: UnitState, charge: f32, attack_elapsed: f32) -> UnitSnapshot {
        UnitSnapshot {
            id: UnitId(1),
            team: TeamId(0),
            kind,
            pos: Vec3::new(x, 0.0, 0.0),
            yaw: 0.5,
            hp_ratio: 1.0,
            morale: 1.0,
            state,
            attack_elapsed,
            charge,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        }
    }

    #[test]
    fn shared_pose_interpolates_and_applies_charge() {
        let prev = snapshot(UnitKind::Cavalry, 0.0, UnitState::Moving, 0.5, f32::INFINITY);
        let cur = snapshot(UnitKind::Cavalry, 2.0, UnitState::Moving, 0.5, f32::INFINITY);
        let pose = compute_unit_pose(&cur, Some(&prev), 0.5, 1.0);
        assert!((pose.pos.x - 1.0).abs() < 1e-6, "位置应按 alpha 线性插值");
        assert!((pose.charge - 0.5).abs() < 1e-6);
        assert!(pose.walk_swing.abs() <= 1.0);
        assert!(
            (pose.lunge - 0.14 * 0.5).abs() < 1e-6,
            "冲锋应叠加前冲"
        );
        let expected_lean = 0.18 * 0.5 + pose.walk_swing * 0.035 * 0.5;
        assert!(
            (pose.lean - expected_lean).abs() < 1e-6,
            "冲锋应叠加前倾与步态摆动"
        );
        assert!(pose.attack.is_none());

        let idle = snapshot(UnitKind::Cavalry, 2.0, UnitState::Idle, 0.5, f32::INFINITY);
        let idle_pose = compute_unit_pose(&idle, None, 0.5, 1.0);
        assert_eq!(idle_pose.charge, 0.0, "静止单位不应应用冲锋姿态");
        assert_eq!(idle_pose.bob, 0.0);
    }

    #[test]
    fn pose_and_attack_cover_all_catalog_kinds() {
        for kind in UnitKind::ALL {
            let attacking = snapshot(kind, 0.0, UnitState::Attacking, 0.5, 0.05);
            let pose = compute_unit_pose(&attacking, None, 0.0, 0.0);
            assert!(
                pose.attack.is_some(),
                "{kind:?} 攻击计时应产生攻击动作包络"
            );
            let idle = snapshot(kind, 0.0, UnitState::Idle, 0.0, f32::INFINITY);
            let idle_pose = compute_unit_pose(&idle, None, 0.0, 0.0);
            assert!(
                idle_pose.attack.is_none(),
                "{kind:?} 未攻击时不应产生攻击动作包络"
            );
        }
    }

    #[test]
    fn shared_pose_exposes_attack_anim() {
        let s = snapshot(UnitKind::Swordsman, 0.0, UnitState::Attacking, 0.0, 0.08);
        let pose = compute_unit_pose(&s, None, 0.0, 0.0);
        assert!(pose.attack.is_some(), "攻击计时应产生攻击动作包络");
        let (lunge, lean) = attack_body_pose_from_anim(s.kind, s.weapon_mode, pose.attack);
        assert!((pose.lunge - lunge).abs() < 1e-6);
        assert!((pose.lean - lean).abs() < 1e-6);
    }

    #[test]
    fn rose_knight_spin_rotates_whole_body_with_sword_held_out() {
        use crate::render::models::{part_rotation, unit_visual_def};
        let def = unit_visual_def(UnitKind::RoseKnight);
        // 剑身（13）在技能姿态下转为水平外展（+X），双手重定位到剑柄/护手握点。
        let part = &def.parts[13];
        let mut sword_offset = part.offset;
        let mut sword_rot = part_rotation(part.rot);
        let mut sword_size = part.size;
        apply_part_attack(
            UnitKind::RoseKnight,
            13,
            &mut sword_offset,
            &mut sword_rot,
            &mut sword_size,
            AttackMotion {
                anim: None,
                aim_pitch: 0.0,
                spin_progress: 0.25,
                weapon_mode: WeaponMode::Bow,
                weapon_swap_progress: 0.0,
            },
        );
        assert!(
            (sword_offset.y - GREATSWORD_REST_PIVOT.y).abs() < 1e-4
                && sword_offset.x > GREATSWORD_REST_PIVOT.x + 0.5,
            "旋转大剑应水平外展到角色右侧: {sword_offset:?}"
        );
        let blade_dir = sword_rot * Vec3::Y;
        assert!(
            blade_dir.x > 0.95,
            "剑身朝向应从竖直转为指向 +X: {blade_dir:?}"
        );
        for index in [GREATSWORD_LEFT_ARM, GREATSWORD_RIGHT_ARM] {
            let arm = &def.parts[index];
            let mut o = arm.offset;
            let mut r = part_rotation(arm.rot);
            let mut s = arm.size;
            apply_part_attack(
                UnitKind::RoseKnight,
                index,
                &mut o,
                &mut r,
                &mut s,
                AttackMotion {
                    anim: None,
                    aim_pitch: 0.0,
                    spin_progress: 0.25,
                    weapon_mode: WeaponMode::Bow,
                    weapon_swap_progress: 0.0,
                },
            );
            assert!(
                (o - arm.offset).length() > 0.1,
                "旋转大剑时手臂 {index} 应随握点移动"
            );
        }
        // 姿态计算应把旋转角度叠加到角色 yaw 上，使整个角色一起旋转。
        let mut snap = snapshot(
            UnitKind::RoseKnight,
            0.0,
            UnitState::Attacking,
            0.0,
            f32::INFINITY,
        );
        snap.yaw = 0.5;
        snap.spin_progress = 0.25;
        let pose = compute_unit_pose(&snap, None, 0.0, 0.0);
        assert!((pose.spin_progress - 0.25).abs() < 1e-6);
        let expected_yaw = 0.5 + 0.25 * std::f32::consts::TAU * 2.0;
        assert!(
            (pose.yaw - expected_yaw).abs() < 1e-5,
            "旋转大剑应驱动整个角色旋转: yaw={} expected={expected_yaw}",
            pose.yaw
        );
        assert!(pose.attack.is_none(), "旋转大剑期间不应叠加普通攻击包络");
        assert_eq!(pose.walk_swing, 0.0, "旋转大剑期间应原地不动");
        // 进度从 0 到 1 恰好转两周，首尾朝向一致（循环无缝）。
        snap.spin_progress = 1.0;
        let end_pose = compute_unit_pose(&snap, None, 0.0, 0.0);
        let end_q = Quat::from_rotation_y(end_pose.yaw);
        let base_q = Quat::from_rotation_y(0.5);
        assert!(
            (end_q.dot(base_q).abs() - 1.0).abs() < 1e-4,
            "旋转结束应回到起始朝向"
        );
    }

    fn death_fx(kind: UnitKind, age: f32, seed: u32, yaw: f32) -> DeathFx {
        DeathFx {
            key: 1,
            team: TeamId(0),
            kind,
            pos: Vec3::new(2.0, 10.0, 3.0),
            yaw,
            age,
            life: DEATH_FX_LIFE,
            seed,
        }
    }

    #[test]
    fn death_pose_topples_settles_and_sinks_deterministically() {
        let start_fx = death_fx(UnitKind::Swordsman, 0.0, 42, 0.6);
        let start = death_pose(&start_fx);
        assert!((start.base - start_fx.pos).length() < 1e-6, "0 时刻应保持原位直立");
        assert!((start.scale - 1.0).abs() < 1e-6);
        let start_q = Quat::from_rotation_y(start_fx.yaw);
        assert!(
            (start.rotation.dot(start_q).abs() - 1.0).abs() < 1e-5,
            "起始旋转应只包含单位朝向"
        );

        let mid_fx = death_fx(UnitKind::Swordsman, 0.45, 42, 0.6);
        let mid = death_pose(&mid_fx);
        let mid_up = mid.rotation * Vec3::Y;
        assert!(mid_up.y < 0.9, "0.45s 时应明显向一侧倾倒: {mid_up:?}");

        let settle_fx = death_fx(UnitKind::Swordsman, 0.80, 42, 0.6);
        let settle = death_pose(&settle_fx);
        let settle_up = settle.rotation * Vec3::Y;
        assert!(settle_up.y < 0.2, "0.80s 时应基本躺平: {settle_up:?}");

        let sink_fx = death_fx(UnitKind::Swordsman, DEATH_FX_LIFE - 0.05, 42, 0.6);
        let sink = death_pose(&sink_fx);
        assert!(
            sink.base.y < settle.base.y - 0.2,
            "末段应明显沉入地面: settle={} sink={}",
            settle.base.y,
            sink.base.y
        );
        assert!(sink.scale < 1.0, "沉入阶段应轻微收缩");
        let sink_up = sink.rotation * Vec3::Y;
        assert!(sink_up.y < 0.3, "末段仍应保持躺平姿态");

        // 相同输入产生逐位一致的姿态，保证回放画面稳定。
        let repeat = death_pose(&mid_fx);
        assert_eq!(repeat.base.to_array(), mid.base.to_array());
        assert_eq!(repeat.rotation.to_array(), mid.rotation.to_array());
        assert_eq!(repeat.scale.to_bits(), mid.scale.to_bits());

        // 不同种子产生不同倒地方向，同时所有兵种姿态均为有限值。
        let mut distinct = Vec::new();
        for seed in 0..8u32 {
            let fx = death_fx(UnitKind::RoseKnight, 0.5, seed, -0.4);
            let pose = death_pose(&fx);
            assert!(pose.base.is_finite() && pose.scale.is_finite());
            let dir = (pose.rotation * Vec3::Y).to_array();
            if !distinct.iter().any(|d: &[f32; 3]| {
                d.iter().zip(dir).all(|(a, b)| (a - b).abs() < 1e-3)
            }) {
                distinct.push(dir);
            }
        }
        assert!(distinct.len() >= 2, "死亡种子应带来可见的倒地方向差异");
        for kind in UnitKind::ALL {
            let fx = death_fx(kind, 0.5, 7, 1.0);
            let pose = death_pose(&fx);
            assert!(pose.base.is_finite(), "{kind:?} 死亡姿态平移应为有限值");
            assert!(pose.rotation.is_finite(), "{kind:?} 死亡姿态旋转应为有限值");
            assert!(pose.scale > 0.0 && pose.scale <= 1.0);
        }
    }

    #[test]
    fn horse_archer_bow_and_sword_use_distinct_attack_actions_and_cycles() {
        let kind = UnitKind::HorseArcher;
        // 弓模式 1.5s 周期（拉弓循环），短剑 0.32s 固定动作（0.16s 前摇）。
        assert!(attack_anim(kind, WeaponMode::Bow, 0.5).is_some());
        assert!(attack_anim(kind, WeaponMode::Sword, 0.2).is_some());
        assert!(
            attack_anim(kind, WeaponMode::Sword, 0.5).is_none(),
            "短剑动作应在 0.32s 结束，不应沿用弓的 1.5s 周期"
        );
        let bow = attack_anim(kind, WeaponMode::Bow, 0.5).unwrap();
        let sword = attack_anim(kind, WeaponMode::Sword, 0.16).unwrap();
        let (bow_lunge, _) = attack_body_pose_from_anim(kind, WeaponMode::Bow, Some(bow));
        let (sword_lunge, _) = attack_body_pose_from_anim(kind, WeaponMode::Sword, Some(sword));
        assert!(
            sword.envelope > 0.95 && sword_lunge > bow_lunge,
            "短剑命中帧前冲应大于拉弓动作: sword={sword_lunge}, bow={bow_lunge}"
        );
        // 弓/短剑部件应分别被动画驱动。
        let mut bow_offset = Vec3::new(0.0, 1.18, -0.30);
        let mut rot = Quat::IDENTITY;
        let mut size = Vec3::new(0.06, 0.86, 0.06);
        apply_part_attack(
            kind,
            16,
            &mut bow_offset,
            &mut rot,
            &mut size,
            AttackMotion {
                anim: Some(bow),
                aim_pitch: 0.2,
                spin_progress: 0.0,
                weapon_mode: WeaponMode::Bow,
                weapon_swap_progress: 0.0,
            },
        );
        assert!(
            bow_offset.z > 0.0,
            "弓模式应把弓从背负抬到身前: offset={bow_offset:?}"
        );
        let mut sword_offset = Vec3::new(0.34, 0.96, -0.04);
        let mut rot = Quat::IDENTITY;
        let mut size = Vec3::new(0.055, 0.74, 0.085);
        apply_part_attack(
            kind,
            18,
            &mut sword_offset,
            &mut rot,
            &mut size,
            AttackMotion {
                anim: Some(sword),
                aim_pitch: 0.0,
                spin_progress: 0.0,
                weapon_mode: WeaponMode::Sword,
                weapon_swap_progress: 0.0,
            },
        );
        assert_ne!(
            sword_offset,
            Vec3::new(0.34, 0.96, -0.04),
            "短剑模式应驱动剑身挥砍"
        );
    }

    #[test]
    fn melee_attack_animation_peaks_at_windup_hit_frame() {
        for kind in [
            UnitKind::Swordsman,
            UnitKind::Cavalry,
            UnitKind::Spearman,
            UnitKind::RoseKnight,
        ] {
            let windup = kind.windup_time();
            let duration = kind
                .def()
                .action
                .fixed_attack_duration
                .expect("近战兵种应有固定攻击动作周期");
            assert!(windup > 0.0);
            let at_hit = attack_anim(kind, WeaponMode::Bow, windup).expect("命中帧应仍在动作周期内");
            assert!(
                (at_hit.envelope - 1.0).abs() < 1e-4,
                "{kind:?} 命中帧应对应挥砍包络峰值: envelope={}",
                at_hit.envelope
            );
            assert!(
                (at_hit.progress - 0.5).abs() < 1e-4,
                "{kind:?} 命中帧应位于动作中点: progress={}",
                at_hit.progress
            );
            // 前摇开始（elapsed=0）与动作收尾（elapsed=duration）包络应回到 0。
            assert!(attack_anim(kind, WeaponMode::Bow, 0.0).unwrap().envelope.abs() < 1e-4);
            assert!(attack_anim(kind, WeaponMode::Bow, duration).is_none());
        }
    }
}
//! 实例打包与 LOD 单元测试（由 instancing/pack.rs 的 mod tests 引入）。

    use super::*;
    use super::super::VIEW_UNIFORM_SIZE;
    use super::super::gpu::view_uniform_bytes;
    use crate::render::animation::pose::lerp_yaw;
    use std::collections::VecDeque;
    use craft_core::{TeamId, UnitId, Vec3};
    use craft_sim::{ProjectileKind, ProjectileSnapshot, UnitKind, UnitState};

    fn f32_at(bytes: &[u8], index: usize, lane: usize) -> f32 {
        let base = index * INSTANCE_STRIDE + lane * 4;
        f32::from_le_bytes(bytes[base..base + 4].try_into().unwrap())
    }

    #[test]
    fn packs_units_and_projectiles_into_compact_instances() {
        let units = [
            UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind: UnitKind::Swordsman,
                pos: Vec3::new(1.0, 2.0, 3.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Moving,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            },
            UnitSnapshot {
                id: UnitId(1),
                team: TeamId(1),
                kind: UnitKind::Archer,
                pos: Vec3::new(4.0, 5.0, 6.0),
                yaw: std::f32::consts::FRAC_PI_2,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Idle,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            },
            UnitSnapshot {
                id: UnitId(2),
                team: TeamId(0),
                kind: UnitKind::Swordsman,
                pos: Vec3::ZERO,
                yaw: 0.0,
                hp_ratio: 0.0,
                morale: 0.0,
                state: UnitState::Dead,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            },
        ];
        let projectiles = [ProjectileSnapshot {
            kind: ProjectileKind::Arrow,
            team: TeamId(0),
            owner: UnitId(0),
            attacker: UnitKind::Archer,
            pos: Vec3::new(10.0, 12.0, 14.0),
            velocity: Vec3::new(5.0, 0.0, 0.0),
            launch_pitch: 0.0,
        }];
        let mut bytes = Vec::new();
        let elapsed = 0.5;
        let count = pack_instances_into(&units, &projectiles, &VecDeque::new(), elapsed, &mut bytes);
        let sword_parts = unit_parts(UnitKind::Swordsman).len();
        let archer_parts = unit_parts(UnitKind::Archer).len();
        assert_eq!(
            count as usize,
            sword_parts + archer_parts + ARROW_MODEL_PARTS,
            "一支箭矢应展开为箭杆 + 两段箭头 + 三片尾羽"
        );
        assert_eq!(bytes.len(), count as usize * INSTANCE_STRIDE);

        // 剑士：取躯干部件（部件 1，不受四肢摆动影响）验证整体位置、朝向与行走浮动。
        let bob = (elapsed * 9.0).sin() * 0.06;
        let torso = unit_parts(UnitKind::Swordsman)[1];
        assert!((f32_at(&bytes, 1, 0) - (1.0 + torso.offset.x)).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 1) - (2.0 + bob + torso.offset.y)).abs() < 1e-5);
        assert!((f32_at(&bytes, 1, 2) - (3.0 + torso.offset.z)).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 7) - 1.0).abs() < 1e-6, "yaw=0 四元数 w 应为 1");
        let team_c = part_color_linear(0, PartColor::Team);
        assert!((f32_at(&bytes, 1, 8) - team_c[0]).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 11)).abs() < 1e-6, "单位应为受光照材质");
        assert!((f32_at(&bytes, 1, 12) - torso.size.x).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 13) - torso.size.y).abs() < 1e-6);
        assert!((f32_at(&bytes, 1, 14) - torso.size.z).abs() < 1e-6);
        // 剑士模型由多部件组成且配色不单一（盾/盔/皮肤等可区分）。
        let mut sword_colors: Vec<[u8; 12]> = Vec::new();
        for i in 0..sword_parts {
            assert!(f32_at(&bytes, i, 11).abs() < 1e-6);
            let mut key = [0u8; 12];
            for lane in 0..3 {
                key[lane * 4..lane * 4 + 4]
                    .copy_from_slice(&f32_at(&bytes, i, 8 + lane).to_le_bytes());
            }
            if !sword_colors.contains(&key) {
                sword_colors.push(key);
            }
        }
        assert!(sword_colors.len() >= 4, "剑士应包含多种部件配色");

        // 弓手：红方、yaw=90°，头部部件局部 +Z 偏移旋转到世界 +X。
        let a0 = sword_parts;
        let archer_head = unit_parts(UnitKind::Archer)[2];
        let head_idx = a0 + 2;
        assert!((f32_at(&bytes, a0, 1) - (5.0 + unit_parts(UnitKind::Archer)[0].offset.y)).abs() < 1e-6);
        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        assert!((f32_at(&bytes, head_idx, 0) - (4.0 + archer_head.offset.z)).abs() < 1e-5);
        assert!((f32_at(&bytes, head_idx, 1) - (5.0 + archer_head.offset.y)).abs() < 1e-5);
        assert!((f32_at(&bytes, head_idx, 2) - 6.0).abs() < 1e-5);
        assert!((f32_at(&bytes, a0, 5) - inv_sqrt2).abs() < 1e-6);
        assert!((f32_at(&bytes, a0, 7) - inv_sqrt2).abs() < 1e-6);
        let red_dark = part_color_linear(1, PartColor::TeamDark);
        assert!((f32_at(&bytes, a0, 8) - red_dark[0]).abs() < 1e-6);

        // 箭矢精细模型（沿 +X 飞行）：箭杆、金属箭头两段、三片尾羽。
        let arrow = count as usize - ARROW_MODEL_PARTS;
        assert_eq!(arrow, sword_parts + archer_parts);
        // 箭杆中心位于箭体中心后方 0.04*scale，长度 0.78*scale，木色自发光。
        let arrow_scale = ARROW_MODEL_SCALE;
        assert!(
            (f32_at(&bytes, arrow, 0) - (10.0 - 0.04 * arrow_scale)).abs() < 1e-5
        );
        assert!((f32_at(&bytes, arrow, 11) - 1.0).abs() < 1e-6, "投射物应自发光");
        assert!((f32_at(&bytes, arrow, 14) - 0.78 * arrow_scale).abs() < 1e-6);
        assert!((f32_at(&bytes, arrow, 5) - inv_sqrt2).abs() < 1e-6);
        assert!((f32_at(&bytes, arrow, 8) - ARROW_SHAFT_COLOR[0]).abs() < 1e-6);
        // 箭头部件使用金属色，且两段箭头沿飞行方向逐级收窄。
        let head_base = arrow + 1;
        let head_tip = arrow + 2;
        assert!((f32_at(&bytes, head_base, 8) - ARROW_HEAD_COLOR[0]).abs() < 1e-6);
        assert!(f32_at(&bytes, head_tip, 12) < f32_at(&bytes, head_base, 12));
        // 三片尾羽带箭矢种类色（与箭杆/箭头不同），并绕箭杆错开分布。
        let fletch = projectile_color_linear(ProjectileKind::Arrow);
        for i in 0..3 {
            let vane = arrow + 3 + i;
            assert!((f32_at(&bytes, vane, 8) - fletch[0]).abs() < 1e-6);
            assert!((f32_at(&bytes, vane, 11) - 1.0).abs() < 1e-6);
        }
        assert!(
            f32_at(&bytes, arrow + 3, 4) != f32_at(&bytes, arrow + 4, 4),
            "尾羽应绕箭杆呈 120° 分布"
        );

        // 同输入重复打包字节完全一致（确定性），并复用缓冲容量。
        let cap = bytes.capacity();
        let mut again = Vec::new();
        let count2 = pack_instances_into(&units, &projectiles, &VecDeque::new(), elapsed, &mut again);
        assert_eq!(count2, count);
        assert_eq!(again, bytes);
        let count3 = pack_instances_into(&units, &projectiles, &VecDeque::new(), elapsed, &mut bytes);
        assert_eq!(count3, count);
        assert!(bytes.capacity() >= cap);
        assert_eq!(bytes.len(), count as usize * INSTANCE_STRIDE);
    }

    #[test]
    fn unit_models_are_distinct_and_complete() {
        let kinds = [
            UnitKind::Swordsman,
            UnitKind::Archer,
            UnitKind::Cavalry,
            UnitKind::Cannon,
            UnitKind::HighArcArcher,
            UnitKind::Spearman,
            UnitKind::RoseKnight,
        ];
        let mut signatures = Vec::new();
        for kind in kinds {
            let parts = unit_parts(kind);
            assert!(parts.len() >= 7, "{kind:?} 模型部件过少");
            for part in parts {
                assert!(part.size.x > 0.0 && part.size.y > 0.0 && part.size.z > 0.0);
                // 模型整体应位于合理尺寸范围（脚底原点向上；长矛兵长矛允许更高）。
                assert!(part.offset.y + part.size.y * 0.5 <= 2.8);
            }
            let height = parts
                .iter()
                .map(|p| p.offset.y + p.size.y * 0.5)
                .fold(0.0f32, f32::max);
            let length = parts
                .iter()
                .map(|p| p.offset.z.abs() + p.size.z * 0.5)
                .fold(0.0f32, f32::max);
            signatures.push((parts.len(), (height * 10.0) as i32, (length * 10.0) as i32));
        }
        signatures.sort_unstable();
        signatures.dedup();
        assert_eq!(signatures.len(), 7, "各兵种模型轮廓应互不相同: {signatures:?}");
        // 部件配色解析对两个阵营均有效且不产生非法值。
        for team in 0..2 {
            for kind in kinds {
                for part in unit_parts(kind) {
                    let c = part_color_linear(team, part.color);
                    assert!(c.iter().all(|v| v.is_finite() && *v >= 0.0));
                }
            }
        }
    }

    #[test]
    fn explosion_fx_packs_bounded_emissive_instances() {
        let fx = ExplosionFx {
            pos: Vec3::new(10.0, 8.0, 20.0),
            radius: 5.0,
            age: 0.0,
            life: 0.62,
            seed: 0x1234_5678,
        };
        let mut bytes = Vec::new();
        let count0 = pack_explosion_instances(&fx, &mut bytes);
        assert!(count0 >= 10, "爆炸初始应包含闪光/火焰/火花/烟团实例: {count0}");
        assert!(count0 as usize <= MAX_FX_INSTANCES_PER_EXPLOSION);
        assert_eq!(bytes.len(), count0 as usize * INSTANCE_STRIDE);
        // 所有特效实例均为自发光材质（alpha 通道作为 unlit 标记 = 1）。
        for i in 0..count0 as usize {
            assert!((f32_at(&bytes, i, 11) - 1.0).abs() < 1e-6);
            assert!(f32_at(&bytes, i, 12) > 0.0 && f32_at(&bytes, i, 13) > 0.0);
        }
        // 确定性：同输入重复打包字节一致。
        let mut again = Vec::new();
        assert_eq!(pack_explosion_instances(&fx, &mut again), count0);
        assert_eq!(again, bytes);

        // 中段仍在播放，末段应结束输出；不同年龄形状/配色随时间变化。
        let mut mid = fx;
        mid.age = 0.3;
        let mut mid_bytes = Vec::new();
        let count_mid = pack_explosion_instances(&mid, &mut mid_bytes);
        assert!(count_mid > 0);
        assert_ne!(mid_bytes, bytes);
        let mut done = fx;
        done.age = fx.life + 0.01;
        let mut done_bytes = Vec::new();
        assert_eq!(pack_explosion_instances(&done, &mut done_bytes), 0);
        assert!(done_bytes.is_empty());

        // 满上限 256 个并发爆炸仍保持线性有界实例数（<= 256 × 16）。
        let many: VecDeque<ExplosionFx> = (0..256u32)
            .map(|i| ExplosionFx {
                pos: Vec3::new(i as f32, 8.0, 0.0),
                radius: 5.0,
                age: 0.12,
                life: 0.62,
                seed: i.wrapping_mul(0x9E37_79B9),
            })
            .collect();
        let mut many_bytes = Vec::new();
        let many_count = pack_instances_into(&[], &[], &many, 0.0, &mut many_bytes);
        assert!(many_count as usize <= many.len() * MAX_FX_INSTANCES_PER_EXPLOSION);
        assert_eq!(many_bytes.len(), many_count as usize * INSTANCE_STRIDE);
    }

    #[test]
    fn interpolation_smooths_unit_motion_between_ticks() {
        let prev = [UnitSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(0.0, 10.0, 0.0),
            yaw: std::f32::consts::PI - 0.1,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Moving,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        }];
        let cur = [UnitSnapshot {
            pos: Vec3::new(4.0, 10.0, 0.0),
            yaw: -std::f32::consts::PI + 0.1,
            ..prev[0]
        }];
        let mut bytes = Vec::new();
        let count = pack_scene_into(&cur, &prev, 0.25, &[], 0.0, &VecDeque::new(), 1.234, &mut bytes);
        assert_eq!(count as usize, unit_parts(UnitKind::Swordsman).len());
        // 位置线性插值（取躯干部件 1）：x = 0 + 4 * 0.25 = 1；y 为基准高度 + 躯干偏移 + 行走起伏。
        let bob = (1.234_f32 * 9.0).sin() * 0.06;
        let torso_y = unit_parts(UnitKind::Swordsman)[1].offset.y;
        assert!((f32_at(&bytes, 1, 0) - 1.0).abs() < 1e-5);
        assert!((f32_at(&bytes, 1, 1) - (10.0 + torso_y + bob)).abs() < 1e-5);
        // 朝向跨 ±π 走短弧：中点应为 ±π（绕 Y 旋转四元数 y≈±1, w≈0）。
        let mut half = Vec::new();
        pack_scene_into(&cur, &prev, 0.5, &[], 0.0, &VecDeque::new(), 1.234, &mut half);
        assert!((f32_at(&half, 1, 5).abs() - 1.0).abs() < 1e-4);
        assert!(f32_at(&half, 1, 7).abs() < 1e-4);
        assert!((lerp_yaw(std::f32::consts::PI - 0.1, -std::f32::consts::PI + 0.1, 0.5).abs()
            - std::f32::consts::PI)
            .abs()
            < 1e-4);
    }

    #[test]
    fn projectile_extrapolation_advances_position() {
        let proj = [ProjectileSnapshot {
            kind: ProjectileKind::Arrow,
            team: TeamId(0),
            owner: UnitId(0),
            attacker: UnitKind::Archer,
            pos: Vec3::new(2.0, 10.0, 0.0),
            velocity: Vec3::new(5.0, 0.0, 0.0),
            launch_pitch: 0.0,
        }];
        let mut bytes = Vec::new();
        let count = pack_scene_into(&[], &[], 0.0, &proj, 0.025, &VecDeque::new(), 0.0, &mut bytes);
        assert_eq!(count, ARROW_MODEL_PARTS as u32);
        // 箭杆中心位于弹丸中心后方 0.04*scale，x 应外推 5*0.025 后再减该偏移。
        let expected_x = 2.0 + 5.0 * 0.025 - 0.04 * ARROW_MODEL_SCALE;
        assert!(
            (f32_at(&bytes, 0, 0) - expected_x).abs() < 1e-5,
            "x 应外推 5*0.025 并叠加箭杆局部偏移"
        );
    }

    #[test]
    fn attack_animations_move_weapons_per_kind() {
        let pack_one = |kind: UnitKind, attack_elapsed: f32| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Attacking,
                attack_elapsed,
                charge: 0.0,
                aim_pitch: 0.0,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &VecDeque::new(), 0.0, &mut bytes);
            bytes
        };
        let z_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 2);
        // 挥剑：剑刃（部件 6）绕肩向前下方挥出。
        let rest = pack_one(UnitKind::Swordsman, f32::INFINITY);
        let hit = pack_one(UnitKind::Swordsman, 0.12);
        assert!(
            z_of(&hit, 6) > z_of(&rest, 6) + 0.08,
            "挥剑应把剑刃向前挥出"
        );
        // 挥剑只带动剑刃/剑柄，不能把右腿（8）和双臂（9/10）绕肩甩动；
        // 整体前倾/前冲是刚体变换，肢体到躯干（部件 1）的距离应保持不变。
        let dist_to_torso = |bytes: &[u8], part: usize| -> f32 {
            Vec3::new(
                f32_at(bytes, part, 0) - f32_at(bytes, 1, 0),
                f32_at(bytes, part, 1) - f32_at(bytes, 1, 1),
                f32_at(bytes, part, 2) - f32_at(bytes, 1, 2),
            )
            .length()
        };
        for part in [8usize, 9, 10] {
            assert!(
                (dist_to_torso(&hit, part) - dist_to_torso(&rest, part)).abs() < 1e-4,
                "挥剑不应带动腿/臂部件 {part}"
            );
        }
        let y_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 1);
        // 弓手：抬弓并从拉满弓弦（搭箭部件 11 明显后拉）到放箭时刻搭箭离弦。
        let rest = pack_one(UnitKind::Archer, f32::INFINITY);
        let drawn = pack_one(UnitKind::Archer, 2.0);
        assert!(
            y_of(&drawn, 4) > y_of(&rest, 4) + 0.05,
            "拉弓瞄准应抬起弓"
        );
        assert!(
            z_of(&drawn, 11) - z_of(&drawn, 4) < z_of(&rest, 11) - z_of(&rest, 4) - 0.12,
            "拉弓应把搭箭相对弓握把沿 -Z 拉回弦上"
        );
        let fired = pack_one(UnitKind::Archer, 0.01);
        assert!(
            f32_at(&fired, 11, 12) < 0.01,
            "放箭瞬间搭在弓上的箭应离弦隐藏"
        );
        // 弓手：左臂（16）持弓前伸并略向右偏，右臂（17）向弓弦搭箭点拉弦。
        let x_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 0);
        assert!(
            z_of(&drawn, 16) > z_of(&rest, 16) + 0.15,
            "弓手左手应向前伸向弓握把"
        );
        assert!(
            x_of(&drawn, 16) > x_of(&rest, 16) + 0.15,
            "弓手左手持弓应略向右偏"
        );
        assert!(
            x_of(&drawn, 17) < x_of(&rest, 17) - 0.03,
            "弓手右手应向弓弦搭箭点收拢拉弦"
        );
        // 高抛弓手：长弓同样抬弓拉弦，搭箭部件 12 后拉幅度更大。
        let rest = pack_one(UnitKind::HighArcArcher, f32::INFINITY);
        let drawn = pack_one(UnitKind::HighArcArcher, 2.25);
        assert!(
            y_of(&drawn, 5) > y_of(&rest, 5) + 0.05,
            "高抛弓手拉弓应抬起长弓"
        );
        assert!(
            z_of(&drawn, 12) - z_of(&drawn, 5) < z_of(&rest, 12) - z_of(&rest, 5) - 0.10,
            "高抛弓手拉弓应把搭箭相对长弓握把拉回弦上"
        );
        // 高抛弓手：左臂（17）持长弓前伸并略向右偏，右臂（18）向弓弦搭箭点拉弦，
        // 不再随 81° 仰角整体水平前伸。
        assert!(
            z_of(&drawn, 17) > z_of(&rest, 17) + 0.08,
            "高抛弓手左手应向前伸向长弓握把"
        );
        assert!(
            x_of(&drawn, 17) > x_of(&rest, 17) + 0.15,
            "高抛弓手左手持长弓应略向右偏"
        );
        assert!(
            x_of(&drawn, 18) < x_of(&rest, 18) - 0.03,
            "高抛弓手右手应向长弓弦搭箭点收拢拉弦"
        );
        // 骑兵：骑枪（部件 12）向前突刺。
        let rest = pack_one(UnitKind::Cavalry, f32::INFINITY);
        let hit = pack_one(UnitKind::Cavalry, 0.12);
        assert!(
            z_of(&hit, 12) > z_of(&rest, 12) + 0.25,
            "骑兵攻击应将骑枪前刺"
        );
        // 长矛兵：待机竖持长矛；攻击时前倒并向前戳刺，双臂（7/8）随握点前伸。
        let rest = pack_one(UnitKind::Spearman, f32::INFINITY);
        let hit = pack_one(UnitKind::Spearman, 0.12);
        assert!(
            y_of(&rest, 5) > y_of(&rest, 2) + 1.0,
            "长矛兵待机应竖持长矛"
        );
        assert!(
            z_of(&hit, 4) > z_of(&rest, 4) + 0.25,
            "长矛兵攻击应将长矛向前戳出"
        );
        assert!(
            z_of(&hit, 5) > z_of(&rest, 5) + 0.35,
            "长矛兵攻击时矛尖应明显前刺"
        );
        for part in [7usize, 8] {
            assert!(
                z_of(&hit, part) > z_of(&rest, part) + 0.25,
                "长矛兵戳刺时双臂部件 {part} 应随握点前伸"
            );
        }
        // 火炮：炮管（部件 3）向后后坐。
        let rest = pack_one(UnitKind::Cannon, f32::INFINITY);
        let hit = pack_one(UnitKind::Cannon, 0.12);
        assert!(
            z_of(&hit, 3) < z_of(&rest, 3) - 0.05,
            "火炮开火应出现炮管后坐"
        );
    }

    #[test]
    fn archer_aim_pitch_tilts_bow_and_arrow_upward() {
        let pack_aim = |kind: UnitKind, attack_elapsed: f32, aim_pitch: f32| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state: UnitState::Attacking,
                attack_elapsed,
                charge: 0.0,
                aim_pitch,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &VecDeque::new(), 0.0, &mut bytes);
            bytes
        };
        let y_of = |bytes: &[u8], part: usize| f32_at(bytes, part, 1);
        // 低伸弓手：小仰角拉弓时搭箭（部件 12）略上抬。
        let flat = pack_aim(UnitKind::Archer, 2.0, 0.0);
        let low = pack_aim(UnitKind::Archer, 2.0, 0.35);
        assert!(
            y_of(&low, 12) > y_of(&flat, 12) + 0.15,
            "低伸弓手搭箭应随实际小仰角上抬"
        );
        // 高抛弓手：大仰角应把长弓与搭箭明显抬起，且箭矢朝上。
        let flat = pack_aim(UnitKind::HighArcArcher, 2.25, 0.0);
        let high = pack_aim(UnitKind::HighArcArcher, 2.25, 1.35);
        assert!(
            y_of(&high, 5) > y_of(&flat, 5) + 0.25,
            "高抛弓手长弓应随大仰角抬高"
        );
        assert!(
            y_of(&high, 13) > y_of(&flat, 13) + 0.35,
            "高抛弓手搭箭应随大仰角明显抬升"
        );
        assert!(
            y_of(&high, 13) > y_of(&high, 5) + 0.15,
            "高抛弓手搭箭应指向长弓上方"
        );
        assert!(
            f32_at(&high, 13, 4) < -0.4,
            "大仰角下箭矢旋转应明显上仰（绕 X 负向旋转）"
        );
        // 非攻击阶段（无攻击动作）不受仰角影响。
        let rest_flat = pack_aim(UnitKind::HighArcArcher, f32::INFINITY, 0.0);
        let rest_high = pack_aim(UnitKind::HighArcArcher, f32::INFINITY, 1.35);
        assert_eq!(rest_flat, rest_high);
    }

    #[test]
    fn walking_swings_legs_and_arms() {
        let pack = |kind: UnitKind, state: UnitState, elapsed: f32| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state,
                attack_elapsed: f32::INFINITY,
                charge: 0.0,
                aim_pitch: 0.0,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &VecDeque::new(), elapsed, &mut bytes);
            bytes
        };
        // 取行走相位 sin 接近 1 的时刻，对比静止与行走姿态的腿/手臂位置。
        let phase_elapsed = (std::f32::consts::FRAC_PI_2) / 9.0;
        // 剑士：左腿 0、左臂 9、右臂 10 在行走时相对静止应发生 z 偏移。
        let rest = pack(UnitKind::Swordsman, UnitState::Idle, phase_elapsed);
        let walk = pack(UnitKind::Swordsman, UnitState::Moving, phase_elapsed);
        for part in [0usize, 9, 10] {
            assert!(
                (f32_at(&walk, part, 2) - f32_at(&rest, part, 2)).abs() > 0.05,
                "剑士部件 {part} 应在行走时摆动"
            );
        }
        // 溃逃也是持续移动状态，应保留同样的行走摆动动画。
        let rout = pack(UnitKind::Swordsman, UnitState::Routing, phase_elapsed);
        assert_eq!(rout, walk, "溃逃单位应播放移动动画而不是静止姿态");
        // 弓手：左腿 0、左臂 16 摆动，弓（部件 4）随右臂轻微联动。
        let rest = pack(UnitKind::Archer, UnitState::Idle, phase_elapsed);
        let walk = pack(UnitKind::Archer, UnitState::Moving, phase_elapsed);
        for part in [0usize, 16] {
            assert!(
                (f32_at(&walk, part, 2) - f32_at(&rest, part, 2)).abs() > 0.05,
                "弓手部件 {part} 应在行走时摆动"
            );
        }
        // 骑兵：马腿 4..=7 与骑手手臂 16/17 在移动时摆动。
        let rest = pack(UnitKind::Cavalry, UnitState::Idle, phase_elapsed);
        let walk = pack(UnitKind::Cavalry, UnitState::Moving, phase_elapsed);
        for part in [4usize, 5, 6, 7, 16, 17] {
            assert!(
                (f32_at(&walk, part, 2) - f32_at(&rest, part, 2)).abs() > 0.03,
                "骑兵部件 {part} 应在移动时摆动"
            );
        }
    }

    #[test]
    fn cavalry_charge_levels_lance_forward() {
        let pack_cav = |charge: f32, state: UnitState| -> Vec<u8> {
            let unit = [UnitSnapshot {
                id: UnitId(0),
                team: TeamId(0),
                kind: UnitKind::Cavalry,
                pos: Vec3::new(0.0, 10.0, 0.0),
                yaw: 0.0,
                hp_ratio: 1.0,
                morale: 1.0,
                state,
                attack_elapsed: f32::INFINITY,
                charge,
                aim_pitch: 0.0,
                spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            }];
            let mut bytes = Vec::new();
            pack_scene_into(&unit, &[], 0.0, &[], 0.0, &VecDeque::new(), 0.0, &mut bytes);
            bytes
        };
        let rest = pack_cav(0.0, UnitState::Idle);
        let charge = pack_cav(1.0, UnitState::Moving);
        // 骑枪中心（部件 12）在冲锋时应明显前移并压低为水平前指（枪尖更靠前）。
        assert!(
            f32_at(&charge, 12, 2) > f32_at(&rest, 12, 2) + 0.30,
            "骑兵冲锋应将骑枪前移至身前"
        );
        assert!(
            f32_at(&charge, 13, 2) > f32_at(&rest, 13, 2) + 0.55,
            "骑兵冲锋时枪尖应大幅向前"
        );
    }

    #[test]
    fn spearman_charge_levels_spear_forward() {
        let pack_spear =
            |charge: f32, state: UnitState, attack_elapsed: f32| -> Vec<u8> {
                let unit = [UnitSnapshot {
                    id: UnitId(0),
                    team: TeamId(0),
                    kind: UnitKind::Spearman,
                    pos: Vec3::new(0.0, 10.0, 0.0),
                    yaw: 0.0,
                    hp_ratio: 1.0,
                    morale: 1.0,
                    state,
                    attack_elapsed,
                    charge,
                    aim_pitch: 0.0,
                    spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
                }];
                let mut bytes = Vec::new();
                pack_scene_into(&unit, &[], 0.0, &[], 0.0, &VecDeque::new(), 0.0, &mut bytes);
                bytes
            };
        let rest = pack_spear(0.0, UnitState::Idle, f32::INFINITY);
        let thrust = pack_spear(0.0, UnitState::Attacking, 0.17);
        let charge = pack_spear(1.0, UnitState::Moving, f32::INFINITY);
        // 待机竖持：矛尖（部件 5）明显高于头部（部件 2）。
        assert!(
            f32_at(&rest, 5, 1) > f32_at(&rest, 2, 1) + 1.0,
            "长矛兵待机应竖持长矛"
        );
        // 冲锋：长矛前指；戳刺：矛尖更靠前且角度更低（更接近水平）。
        assert!(
            f32_at(&charge, 5, 2) > f32_at(&rest, 5, 2) + 0.30,
            "长矛兵冲锋应将长矛前指"
        );
        assert!(
            f32_at(&charge, 5, 1) > f32_at(&thrust, 5, 1) + 0.15,
            "长矛兵冲锋矛尖应高于戳刺角度（戳刺更接近水平）"
        );
        assert!(
            f32_at(&thrust, 5, 2) > f32_at(&rest, 5, 2) + 1.0,
            "长矛兵戳刺应把矛尖大幅前送"
        );
    }

    #[test]
    fn render_lod_uses_view_depth_quotas_and_frustum_culling() {
        let unit_at = |id: u32, x: f32, z: f32| UnitSnapshot {
            id: UnitId(id),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(x, 10.0, z),
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Idle,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        };
        // 相机位于 z=-50 沿 +Z 观察，单位 z=0/10/20/30 对应前向深度 50/60/70/80。
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -50.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.0,
            lod0_depth: 170.0,
            lod1_depth: 300.0,
        };
        let units = [
            unit_at(0, 0.0, 0.0),   // 深度 50m：完整
            unit_at(1, 0.0, 150.0), // 深度 200m：2 盒简化
            unit_at(2, 0.0, 350.0), // 深度 400m：单盒代理
        ];
        let mut bytes = Vec::new();
        let mut counts = [0usize; 3];
        let n = pack_scene_into_lod(
            &units,
            &[],
            0.0,
            &[],
            0.0,
            &VecDeque::new(),
            0.0,
            Some(camera),
            &mut counts,
            &mut bytes,
        );
        assert_eq!(counts, [1, 1, 1]);
        assert_eq!(
            n as usize,
            unit_parts(UnitKind::Swordsman).len() + 2 + 1
        );
        // 密集近景：一屏内数千单位仍在 170m 深度内，应全部保持完整模型，
        // 不再因旧渲染配额（5000）在画面中间切出精细/简化接缝。
        let near_cluster: Vec<UnitSnapshot> = (0..6000)
            .map(|i| unit_at(i, 0.0, (i as f32 % 40.0) * 2.5))
            .collect();
        let n = pack_scene_into_lod(
            &near_cluster,
            &[],
            0.0,
            &[],
            0.0,
            &VecDeque::new(),
            0.0,
            Some(camera),
            &mut counts,
            &mut bytes,
        );
        assert_eq!(counts, [6000, 0, 0]);
        assert_eq!(
            n as usize,
            6000 * unit_parts(UnitKind::Swordsman).len()
        );
        // 视锥外或相机后方单位被直接剔除。
        let offscreen = [unit_at(9, 500.0, 0.0), unit_at(10, 0.0, -60.0)];
        let n = pack_scene_into_lod(
            &offscreen,
            &[],
            0.0,
            &[],
            0.0,
            &VecDeque::new(),
            0.0,
            Some(camera),
            &mut counts,
            &mut bytes,
        );
        assert_eq!(counts, [0, 0, 0]);
        assert_eq!(n, 0);
    }

    #[test]
    fn parallel_pack_matches_sequential_output() {
        let kinds = [
            UnitKind::Swordsman,
            UnitKind::Archer,
            UnitKind::Cavalry,
            UnitKind::Cannon,
            UnitKind::HighArcArcher,
            UnitKind::Spearman,
            UnitKind::RoseKnight,
        ];
        let make_unit = |i: u32, prev: bool| UnitSnapshot {
            id: UnitId(i),
            team: TeamId((i % 2) as u8),
            kind: kinds[(i as usize) % kinds.len()],
            pos: Vec3::new(
                (i % 50) as f32 * 1.6 - 40.0 + if prev { 0.1 } else { 0.0 },
                10.0,
                (i % 100) as f32 * 1.8 + if prev { 0.05 } else { 0.0 },
            ),
            yaw: (i as f32) * 0.01 + if prev { 0.02 } else { 0.0 },
            hp_ratio: 1.0,
            morale: 1.0,
            state: match i % 17 {
                0 => UnitState::Dead,
                1..=5 => UnitState::Moving,
                6..=8 => UnitState::Attacking,
                9 => UnitState::Routing,
                _ => UnitState::Idle,
            },
            attack_elapsed: if i % 17 >= 6 && i % 17 <= 8 {
                (i as f32 * 0.013) % 0.34
            } else {
                f32::INFINITY
            },
            charge: if kinds[(i as usize) % kinds.len()].def().can_charge {
                (i % 10) as f32 / 10.0
            } else {
                0.0
            },
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        };
        // 单位实例总数需超过 PARALLEL_PACK_MIN_INSTANCES，确保 Some(4) 真正走并行路径。
        let units: Vec<UnitSnapshot> = (0..20_000).map(|i| make_unit(i, false)).collect();
        let prev_units: Vec<UnitSnapshot> = (0..20_000).map(|i| make_unit(i, true)).collect();
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -50.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.6,
            lod0_depth: 170.0,
            lod1_depth: 300.0,
        };
        let mut seq_bytes = Vec::new();
        let mut seq_counts = [0usize; 3];
        let seq = pack_scene_into_lod_inner(
            &units,
            &prev_units,
            0.35,
            &[],
            0.0,
            &VecDeque::new(),
            1.25,
            Some(camera),
            &mut seq_counts,
            &mut seq_bytes,
            &VecDeque::new(),
            Some(1),
        );
        let mut par_bytes = Vec::new();
        let mut par_counts = [0usize; 3];
        let par = pack_scene_into_lod_inner(
            &units,
            &prev_units,
            0.35,
            &[],
            0.0,
            &VecDeque::new(),
            1.25,
            Some(camera),
            &mut par_counts,
            &mut par_bytes,
            &VecDeque::new(),
            Some(4),
        );
        assert!(
            seq_counts.iter().sum::<usize>() >= 4096,
            "测试需覆盖并行阈值"
        );
        assert_eq!(par, seq);
        assert_eq!(par_counts, seq_counts);
        assert_eq!(par_bytes, seq_bytes, "并行打包必须与串行逐字节一致");
        assert_eq!(par_bytes.len(), par as usize * INSTANCE_STRIDE);
    }

    #[test]
    fn death_fx_animates_and_respects_age_and_lod() {
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -50.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.0,
            lod0_depth: 170.0,
            lod1_depth: 300.0,
        };
        let death = DeathFx {
            key: 1,
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(0.0, 0.0, 0.0),
            yaw: 0.0,
            age: 0.0,
            life: crate::game::DEATH_FX_LIFE,
            seed: 42,
        };
        let parts = unit_part_templates(UnitKind::Swordsman).len();
        let render = |fx: &DeathFx| {
            let mut bytes = Vec::new();
            let mut counts = [0usize; 3];
            let mut deaths = VecDeque::new();
            deaths.push_back(*fx);
            let n = pack_scene_into_lod_inner(
                &[],
                &[],
                0.0,
                &[],
                0.0,
                &VecDeque::new(),
                0.0,
                Some(camera),
                &mut counts,
                &mut bytes,
                &deaths,
                None,
            );
            (n, bytes, counts)
        };

        let (n0, upright_bytes, _) = render(&death);
        assert_eq!(n0 as usize, parts, "死亡初始帧应输出完整 LOD0 模型");
        assert_eq!(upright_bytes.len(), n0 as usize * INSTANCE_STRIDE);
        let max_y = |bytes: &[u8], count: usize| {
            (0..count)
                .map(|i| f32_at(bytes, i, 1))
                .fold(f32::NEG_INFINITY, f32::max)
        };
        let upright_top = max_y(&upright_bytes, n0 as usize);
        assert!(upright_top > 1.0, "直立时模型顶部应高于 1m: {upright_top}");
        // 所有部位均为受光照材质（alpha=0）。
        for i in 0..n0 as usize {
            assert!(f32_at(&upright_bytes, i, 11).abs() < 1e-6);
        }

        let mut fallen = death;
        fallen.age = 0.80;
        let (n1, fallen_bytes, _) = render(&fallen);
        assert_eq!(n1, n0);
        assert_ne!(fallen_bytes, upright_bytes, "倒地过程中实例姿态应随时间变化");
        let fallen_top = max_y(&fallen_bytes, n1 as usize);
        assert!(
            fallen_top < upright_top - 0.25,
            "倒地后模型顶部应明显降低: upright={upright_top} fallen={fallen_top}"
        );

        // 同输入重复打包结果逐字节一致。
        let (_, repeat_bytes, _) = render(&fallen);
        assert_eq!(repeat_bytes, fallen_bytes);

        // 超过生命期的尸体不再输出实例。
        let mut expired = death;
        expired.age = expired.life;
        let (n_expired, expired_bytes, _) = render(&expired);
        assert_eq!(n_expired, 0);
        assert!(expired_bytes.is_empty());

        // 远景走 LOD2 单盒代理；视锥外直接剔除。
        let mut far = death;
        far.pos = Vec3::new(0.0, 0.0, 350.0);
        let (n_far, far_bytes, _) = render(&far);
        assert_eq!(n_far, 1, "超出 LOD1 深度后应使用 LOD2 单盒代理");
        assert_eq!(far_bytes.len(), INSTANCE_STRIDE);
        let mut offscreen = death;
        offscreen.pos = Vec3::new(500.0, 0.0, 0.0);
        let (n_off, off_bytes, _) = render(&offscreen);
        assert_eq!(n_off, 0);
        assert!(off_bytes.is_empty());
    }

    #[test]
    fn render_lod_thresholds_scale_with_viewport_height() {
        let transform = Transform::from_xyz(0.0, 0.0, -50.0).looking_at(Vec3::ZERO, Vec3::Y);
        let cam900 = RenderCamera::from_transform(&transform, 1.6, 900.0);
        let cam1800 = RenderCamera::from_transform(&transform, 1.6, 1800.0);
        assert!(
            (cam900.lod0_depth - 169.0).abs() < 2.0,
            "900p 下完整模型阈值应接近原 170m，实际 {}",
            cam900.lod0_depth
        );
        assert!(
            (cam900.lod1_depth - 304.0).abs() < 3.0,
            "900p 下简化模型阈值应接近原 300m，实际 {}",
            cam900.lod1_depth
        );
        assert!((cam1800.lod0_depth - 2.0 * cam900.lod0_depth).abs() < 0.1);
        assert!((cam1800.lod1_depth - 2.0 * cam900.lod1_depth).abs() < 0.2);
    }

    #[test]
    fn instanced_render_data_double_buffers_without_reallocation() {
        let mut data = InstancedRenderData::default();
        data.writable_spare().extend_from_slice(&[1u8; 128]);
        data.swap_buffers();
        assert_eq!(data.bytes.len(), 128);
        let first_front_ptr = data.bytes.as_ptr();
        data.writable_spare().extend_from_slice(&[2u8; 64]);
        data.swap_buffers();
        assert_eq!(data.bytes.as_slice(), &[2u8; 64]);
        assert_ne!(data.bytes.as_ptr(), first_front_ptr);
        assert!(
            data.writable_spare().capacity() >= 128,
            "切回备用缓冲时应复用原有 Vec 容量"
        );
    }

    #[test]
    fn matching_lighting_uniform_layout() {
        let clip = Mat4::IDENTITY;
        let bytes = view_uniform_bytes(&clip);
        assert_eq!(bytes.len() as u64, VIEW_UNIFORM_SIZE);
        let first = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
        assert_eq!(first, 1.0);
        let sun_y = f32::from_le_bytes(bytes[17 * 4..17 * 4 + 4].try_into().unwrap());
        assert!(sun_y > 0.0, "太阳方向应朝上照亮顶面");
    }

    #[test]
    fn shared_pack_scratch_matches_fresh_pack_across_camera_changes() {
        let make_unit = |i: u32, prev: bool| UnitSnapshot {
            id: UnitId(i),
            team: TeamId((i % 2) as u8),
            kind: [UnitKind::Swordsman, UnitKind::Archer, UnitKind::Cavalry]
                [(i as usize) % 3],
            pos: Vec3::new(
                (i % 200) as f32 * 0.4 - 40.0 + if prev { 0.2 } else { 0.0 },
                10.0,
                (i / 200) as f32 * 0.4 + if prev { 0.1 } else { 0.0 },
            ),
            yaw: (i as f32) * 0.03 + if prev { 0.05 } else { 0.0 },
            hp_ratio: 1.0,
            morale: 1.0,
            state: match i % 5 {
                0 => UnitState::Idle,
                1 | 2 => UnitState::Moving,
                3 => UnitState::Attacking,
                _ => UnitState::Routing,
            },
            attack_elapsed: if i % 5 == 3 { 0.12 } else { f32::INFINITY },
            charge: if i % 3 == 2 { 0.4 } else { 0.0 },
            aim_pitch: 0.2,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        };
        let units: Vec<UnitSnapshot> = (0..25000).map(|i| make_unit(i, false)).collect();
        let prev: Vec<UnitSnapshot> = (0..25000).map(|i| make_unit(i, true)).collect();
        let cameras = [
            RenderCamera {
                eye: Vec3::new(0.0, 10.0, -40.0),
                forward: Vec3::Z,
                right: Vec3::X,
                up: Vec3::Y,
                tan_half_v: 1.0,
                tan_half_h: 1.6,
                lod0_depth: 120.0,
                lod1_depth: 240.0,
            },
            RenderCamera {
                eye: Vec3::new(0.0, 20.0, -40.0),
                forward: Vec3::Z,
                right: Vec3::X,
                up: Vec3::Y,
                tan_half_v: 1.2,
                tan_half_h: 0.2,
                lod0_depth: 60.0,
                lod1_depth: 180.0,
            },
        ];
        let mut scratch = PackScratch::default();
        let mut shared_bytes = Vec::new();
        for (round, camera) in cameras.iter().enumerate() {
            let mut shared_counts = [0usize; 3];
            let shared = pack_scene_into_lod_inner_with_scratch(
                &units,
                &prev,
                0.4,
                &[],
                0.0,
                &VecDeque::new(),
                1.5 + round as f32,
                Some(*camera),
                &mut shared_counts,
                &mut shared_bytes,
                &VecDeque::new(),
                Some(4),
                &mut scratch,
            );
            let mut fresh_counts = [0usize; 3];
            let mut fresh_bytes = Vec::new();
            let fresh = pack_scene_into_lod_inner_with_scratch(
                &units,
                &prev,
                0.4,
                &[],
                0.0,
                &VecDeque::new(),
                1.5 + round as f32,
                Some(*camera),
                &mut fresh_counts,
                &mut fresh_bytes,
                &VecDeque::new(),
                Some(4),
                &mut PackScratch::default(),
            );
            assert_eq!(shared, fresh);
            assert_eq!(shared_counts, fresh_counts);
            assert_eq!(shared_bytes, fresh_bytes, "复用临时缓冲必须与新建缓冲逐字节一致");
        }
    }

    #[test]
    fn lod2_fast_pose_matches_full_pose_rendering() {
        let camera = RenderCamera {
            eye: Vec3::new(0.0, 10.0, -50.0),
            forward: Vec3::Z,
            right: Vec3::X,
            up: Vec3::Y,
            tan_half_v: 1.0,
            tan_half_h: 1.6,
            lod0_depth: 100.0,
            lod1_depth: 200.0,
        };
        let base = UnitSnapshot {
            id: UnitId(7),
            team: TeamId(1),
            kind: UnitKind::Cavalry,
            pos: Vec3::new(3.0, 4.0, 300.0),
            yaw: 0.8,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Moving,
            attack_elapsed: f32::INFINITY,
            charge: 0.9,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        };
        let mut prev = base;
        prev.pos = Vec3::new(2.4, 4.0, 299.2);
        prev.yaw = 0.5;
        let cases = [
            base,
            UnitSnapshot {
                state: UnitState::Attacking,
                attack_elapsed: 0.12,
                ..base
            },
            UnitSnapshot {
                state: UnitState::Routing,
                charge: 0.35,
                ..base
            },
            UnitSnapshot {
                kind: UnitKind::Archer,
                state: UnitState::Attacking,
                attack_elapsed: 0.22,
                aim_pitch: 0.4,
                ..base
            },
            UnitSnapshot {
                kind: UnitKind::RoseKnight,
                spin_progress: 0.4,
                ..base
            },
        ];
        let alpha = 0.35;
        let elapsed = 1.7;
        let palette = color_palette();
        for unit in cases {
            let mut counts = [0usize; 3];
            let mut bytes = Vec::new();
            let n = pack_scene_into_lod(
                &[unit],
                &[prev],
                alpha,
                &[],
                0.0,
                &VecDeque::new(),
                elapsed,
                Some(camera),
                &mut counts,
                &mut bytes,
            );
            assert_eq!(n, 1);
            assert_eq!(counts, [0, 0, 1], "应走 LOD2 单盒代理路径");
            // 旧完整姿态公式的参考结果。
            let pose = crate::render::animation::pose::compute_unit_pose(
                &unit,
                Some(&prev),
                alpha,
                elapsed,
            );
            let yaw_q = Quat::from_rotation_y(pose.yaw);
            let origin = pose.pos
                + Vec3::new(0.0, pose.bob, 0.0)
                + yaw_q * Vec3::new(0.0, 0.0, pose.lunge);
            let (shape, offset) = unit_lod2_shape(unit.kind);
            let c = palette[unit.team.0.min(1) as usize][0];
            let mut expected = [0u8; INSTANCE_STRIDE];
            encode_instance(
                &mut expected,
                origin + yaw_q * offset,
                yaw_q,
                [c[0], c[1], c[2], 0.0],
                shape,
            );
            assert_eq!(bytes, expected, "LOD2 快姿态必须与完整姿态逐字节一致");
        }
    }

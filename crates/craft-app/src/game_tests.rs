//! 应用状态与场景初始化单元测试（由 game.rs 的 mod tests 引入）。

    use super::*;
    use craft_sim::{SimConfig, SimWorld, UnitKind};

    /// 无头集成测试：真实体素 + 导航 + 模拟，验证演示对局能自行交战并分出胜负。
    #[test]
    fn headless_battle_engages_and_resolves() {
        let mut game = GameState::build();
        let mut max_projectiles = 0usize;
        let mut max_deaths = 0usize;
        let limit = 12_000u64;
        while game.tick_count < limit && game.winner.is_none() {
            game.step_tick();
            max_projectiles = max_projectiles.max(game.projectiles.len());
            max_deaths = max_deaths.max(game.death_count as usize);
        }
        let blue = game.team_stats(PLAYER_TEAM);
        let red = game.team_stats(ENEMY_TEAM);
        let tick_hz = game.tick_hz().max(1) as u64;
        eprintln!(
            "battle resolved at tick {} ({}s): winner={:?}, blue={}/{} red={}/{}, deaths={}, max_projectiles={}, explosions={}",
            game.tick_count,
            game.tick_count / tick_hz,
            game.winner,
            blue.alive,
            blue.initial,
            red.alive,
            red.initial,
            game.death_count,
            max_projectiles,
            game.explosion_count
        );
        assert!(max_projectiles > 0, "no projectiles were ever fired");
        assert!(
            game.winner.is_some(),
            "battle did not resolve within {limit} ticks ({}s): blue={} red={}",
            limit / 20,
            blue.alive,
            red.alive
        );
        assert!(max_deaths > 50, "too few casualties: {max_deaths}");
    }

    #[test]
    fn loads_scene_with_dynamic_map_size_and_restarts_same_scene() {
        let ron = r#"SceneConfig(
            name: "小场景测试",
            seed: 11,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Loose, count: 4, squads_x: 1, squads_z: 1, origin: (42.0, 42.0), stride: (6.0, 6.0), order: AttackMove(20.0, 20.0)),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        assert_eq!(game.map_size_x, 64);
        assert_eq!(game.map_size_z, 64);
        assert_eq!(game.world_height, 24);
        assert_eq!(game.scene_name, "小场景测试");
        assert_eq!(game.units.len(), 8);
        game.step_tick();
        assert_eq!(game.tick_count, 1);
        assert_eq!(game.units.len(), 8);
        restart_battle(&mut game);
        assert_eq!(game.map_size_x, 64);
        assert_eq!(game.map_size_z, 64);
        assert_eq!(game.tick_count, 0);
        assert_eq!(game.units.len(), 8);
        assert_eq!(game.generation, 1);
        assert!(GameState::from_scene_path(std::path::Path::new("/nonexistent.ron")).is_err());
    }

    #[test]
    fn loads_non_square_scene_with_separate_map_extents_and_restarts() {
        let ron = r#"SceneConfig(
            name: "非正方形地图测试",
            seed: 11,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 128, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (4.0, 4.0), order: AttackMove(100.0, 40.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Loose, count: 4, squads_x: 1, squads_z: 1, origin: (100.0, 44.0), stride: (4.0, 4.0), order: AttackMove(30.0, 20.0)),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("非正方形场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("非正方形场景应可构建");
        assert_eq!(game.map_size_x, 128);
        assert_eq!(game.map_size_z, 64);
        game.step_tick();
        assert_eq!(game.tick_count, 1);
        restart_battle(&mut game);
        assert_eq!(game.map_size_x, 128);
        assert_eq!(game.map_size_z, 64);
        assert_eq!(game.tick_count, 0);
    }

    #[test]
    fn records_selection_orders_and_replays_identically() {
        let ron = r#"SceneConfig(
            name: "选区回放测试",
            seed: 11,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Loose, count: 4, squads_x: 1, squads_z: 1, origin: (42.0, 42.0), stride: (6.0, 6.0), order: AttackMove(20.0, 20.0)),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut live = GameState::from_scene(&scene).expect("测试场景应可构建");
        let record_path = std::env::temp_dir().join(format!(
            "craft-rs-selection-replay-{}.ron",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&record_path);
        live.start_recording(record_path.clone()).expect("开始录制");
        let selected: Vec<UnitId> = live
            .units
            .iter()
            .filter(|u| u.team == PLAYER_TEAM)
            .take(2)
            .map(|u| u.id)
            .collect();
        live.selection = selected.iter().copied().collect();
        live.issue_to_selected(Order::Hold, None, None);
        for _ in 0..40 {
            live.step_tick();
        }
        let text = std::fs::read_to_string(&record_path).expect("录制文件已落盘");
        let log = ReplayLog::from_ron(&text).expect("录制日志可解析");
        log.validate(&scene).expect("录制日志与场景匹配");
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].tick, 0);
        assert_eq!(log.entries[0].order, OrderConfig::Hold);
        let mut expected_ids: Vec<u32> = selected.iter().map(|id| id.0).collect();
        expected_ids.sort_unstable();
        assert_eq!(log.entries[0].unit_ids, expected_ids);

        let mut replay = GameState::from_scene(&scene).expect("回放场景应可构建");
        replay.load_replay(&record_path).expect("加载回放");
        for _ in 0..40 {
            replay.step_tick();
        }
        assert_eq!(replay.tick_count, live.tick_count);
        assert_eq!(replay.death_count, live.death_count);
        assert_eq!(replay.units, live.units, "选区回放应与实时运行一致");

        let _ = std::fs::remove_file(&record_path);
    }

    #[test]
    fn async_snapshot_application_resets_render_interpolation_clock() {
        let ron = r#"SceneConfig(
            name: "异步插值测试",
            seed: 12,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        game.interp_time = 0.02;
        assert!(game.dispatch_step());
        // 模拟 worker 计算期间主线程继续推进渲染插值时钟。
        game.interp_time += 0.025;
        assert!(game.interp_time > 0.04);
        // 结果到达并应用新快照后，插值时钟从 0 重新计时，等待下一帧推进。
        game.wait_worker_step();
        assert_eq!(game.tick_count, 1);
        assert!(
            game.interp_time.abs() < 1e-6,
            "新快照应用后 interp_time 应归零，避免沿用派发累加器导致相位倒退"
        );
    }

    #[test]
    fn slow_worker_extends_interp_span_for_smooth_motion() {
        let ron = r#"SceneConfig(
            name: "慢速模拟插值测试",
            seed: 13,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        let tick_dt = 1.0 / game.tick_hz() as f32;
        assert!(game.dispatch_step());
        let mut out = game.worker.recv().expect("worker 应返回一步结果");
        // 模拟单步耗时大于一个 tick 周期（如低配 Windows 运行 10 万单位）。
        out.elapsed_ms = tick_dt * 2000.0;
        game.apply_step_output(out);
        assert!(
            (game.interp_span - tick_dt * 2.0).abs() < 1e-4,
            "慢速模拟应将插值时长延长到实际单步耗时: {}",
            game.interp_span
        );
        // 经过一个 tick 的插值时钟后只应走到一半，而非提前打满并冻结。
        game.interp_time = tick_dt;
        let alpha = game.interp_alpha();
        assert!(
            (alpha - 0.5).abs() < 1e-3,
            "慢速模拟下插值进度应保持匀速: alpha={alpha}"
        );
    }

    #[test]
    fn interp_span_tracks_measured_snapshot_arrival_interval() {
        let ron = r#"SceneConfig(
            name: "到达间隔插值测试",
            seed: 14,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        let tick_dt = 1.0 / game.tick_hz() as f32;
        // 单步耗时很短，但实际到达间隔 45ms 大于 32Hz 周期：应按到达间隔插值。
        game.update_interp_span(5.0, Some(0.045));
        assert!(
            (game.interp_span - 0.045).abs() < 1e-4,
            "应按实测到达间隔设置插值时长: {}",
            game.interp_span
        );
        // 单步耗时变长（如后台负载升高）时取较大值，不缩短插值时长。
        game.update_interp_span(tick_dt * 3000.0, Some(0.030));
        assert!(
            (game.interp_span - tick_dt * 3.0).abs() < 1e-4,
            "单步耗时更长时应采用单步耗时: {}",
            game.interp_span
        );
        // 暂停/切后台后的超长间隔不纳入估计，避免恢复时插值时长突增。
        let before = game.arrival_interval;
        game.update_interp_span(5.0, Some(5.0));
        assert!(
            (game.arrival_interval - before).abs() < 1e-6,
            "超长暂停间隔应被忽略: {}",
            game.arrival_interval
        );
        // 窗口拖动/系统卡顿（明显超过预期间隔）也不应污染 EMA。
        game.arrival_interval = 0.045;
        game.update_interp_span(5.0, Some(0.20));
        assert!(
            (game.arrival_interval - 0.045).abs() < 1e-6,
            "长卡顿间隔应被过滤: {}",
            game.arrival_interval
        );
        // 到达间隔突增时应快速上调，减少后续快照在 EMA 追赶期间冻结。
        game.arrival_interval = 0.040;
        game.update_interp_span(5.0, Some(0.052));
        assert!(
            game.arrival_interval > 0.045,
            "间隔突增应快速上调 EMA: {}",
            game.arrival_interval
        );
        game.interp_time = 0.045;
        assert!(
            game.interp_alpha() < 1.0,
            "快速上调后不应立即打满冻结: alpha={}",
            game.interp_alpha()
        );
        // 单步与到达间隔都低于一个 tick 时，插值时长至少为一个 tick。
        game.arrival_interval = 0.005;
        game.update_interp_span(5.0, None);
        assert!((game.interp_span - tick_dt).abs() < 1e-5);
    }

    #[test]
    fn burning_units_index_filters_preserves_order_and_caps() {
        let snapshot = |id: u32, burn_ratio: f32| UnitSnapshot {
            id: UnitId(id),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::ZERO,
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: craft_sim::UnitState::Idle,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio,
        };
        let units: Vec<UnitSnapshot> = (0..15_000u32)
            .map(|id| snapshot(id, if id % 3 == 0 { 0.5 } else { 0.0 }))
            .collect();
        let burning = collect_burning_units(&units);
        assert_eq!(burning.len(), crate::render::fire_fx::MAX_BURN_SPRITES);
        assert!(burning.iter().all(|u| u.burn_ratio > 0.0));
        assert!(burning.windows(2).all(|w| w[0].id < w[1].id));
        assert_eq!(burning[0].id, UnitId(0));
        assert_eq!(burning[1].id, UnitId(3));

        let mut reused = vec![snapshot(9999, 1.0)];
        refresh_burning_units(&mut reused, &units[..10]);
        assert_eq!(reused.len(), 4);
        assert_eq!(reused[0].id, UnitId(0));
        assert_eq!(reused[3].id, UnitId(9));
    }

    #[test]
    fn large_selection_filter_keeps_only_alive_units() {
        let snapshot = |id: u32| UnitSnapshot {
            id: UnitId(id),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::ZERO,
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: craft_sim::UnitState::Idle,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        };
        let units: Vec<UnitSnapshot> = (0..100_000u32).map(snapshot).collect();
        let mut selection: BTreeSet<UnitId> = (0..100_000u32).map(UnitId).collect();
        selection.insert(UnitId(200_000));
        retain_alive_selection(&mut selection, &units);
        assert_eq!(selection.len(), 100_000);
        assert!(selection.contains(&UnitId(0)));
        assert!(selection.contains(&UnitId(99_999)));
        assert!(!selection.contains(&UnitId(200_000)));

        let odd_units: Vec<UnitSnapshot> = units
            .iter()
            .copied()
            .filter(|u| u.id.0 % 2 == 1)
            .collect();
        retain_alive_selection(&mut selection, &odd_units);
        assert_eq!(selection.len(), 50_000);
        assert!(selection.iter().all(|id| id.0 % 2 == 1));
    }

    #[test]
    fn step_snapshots_recycle_previous_buffers_and_filter_selection() {
        let ron = r#"SceneConfig(
            name: "缓冲复用测试",
            seed: 16,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        let initial_units_ptr = game.units.as_ptr();
        let initial_prev_ptr = game.prev_units.as_ptr();

        assert!(game.dispatch_step());
        let out1 = game.worker.recv().expect("worker 应返回第 1 步");
        game.apply_step_output(out1);
        game.selection = game.units.iter().map(|u| u.id).collect();
        game.selection.insert(UnitId(999_999));

        assert!(game.dispatch_step());
        let out2 = game.worker.recv().expect("worker 应返回第 2 步");
        assert_eq!(
            out2.units.as_ptr(),
            initial_prev_ptr,
            "第 2 步应复用主线程归还的 prev_units 缓冲"
        );
        game.apply_step_output(out2);
        assert_eq!(game.selection.len(), game.units.len());
        assert!(game.units.iter().all(|u| game.selection.contains(&u.id)));
        assert!(!game.selection.contains(&UnitId(999_999)));

        assert!(game.dispatch_step());
        let out3 = game.worker.recv().expect("worker 应返回第 3 步");
        assert_eq!(
            out3.units.as_ptr(),
            initial_units_ptr,
            "第 3 步应复用第 2 步归还的旧 units 缓冲"
        );
    }

    #[test]
    fn interp_span_uses_unified_render_clock_and_ignores_hitches() {
        let ron = r#"SceneConfig(
            name: "统一时钟测试",
            seed: 15,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        let step_at = |game: &mut GameState, clock: f32| {
            game.render_clock = clock;
            assert!(game.dispatch_step());
            let mut out = game.worker.recv().expect("worker 应返回一步结果");
            out.elapsed_ms = 5.0;
            game.apply_step_output(out);
        };
        step_at(&mut game, 0.0);
        step_at(&mut game, 0.040);
        assert!(
            (game.arrival_interval - 0.040).abs() < 1e-4,
            "应按统一渲染时钟测量到达间隔: {}",
            game.arrival_interval
        );
        // 200ms 的卡顿间隔超过预期间隔 2 倍，应被过滤，不拉长后续插值。
        step_at(&mut game, 0.240);
        assert!(
            (game.arrival_interval - 0.040).abs() < 1e-4,
            "长卡顿间隔不应污染到达间隔估计: {}",
            game.arrival_interval
        );
        assert!((game.interp_span - 0.040).abs() < 1e-4);
    }

    #[test]
    fn window_and_headless_scene_setup_agree() {
        let ron = r#"SceneConfig(
            name: "初始化一致性测试",
            seed: 23,
            tick_hz: 32,
            map: MapConfig(seed: 9, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 0, kind: Archer, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (16.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Spearman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let game = GameState::from_scene(&scene).expect("窗口场景应可构建");
        let session = craft_game::GameSession::from_scene(&scene).expect("无头场景应可构建");

        assert_eq!(game.tick_hz, session.tick_hz());
        let game_teams: Vec<_> = game.cached_team_stats.iter().map(|(t, _)| *t).collect();
        assert_eq!(game_teams, session.teams());
        assert_eq!(game.world_height, scene.map.max_height);
        assert_eq!(game.world.solid_count(), session.world().solid_count());
        assert_eq!(
            game.world.content_hash(),
            session.world().content_hash(),
            "窗口与无头会话的初始体素世界应一致"
        );
        assert_eq!(game.cached_team_stats, session.sim().all_team_stats());
        assert_eq!(
            game.cached_battle_groups,
            session.sim().battle_groups().len()
        );

        let mut auth = Vec::new();
        session.sim().units_snapshot(&mut auth);
        assert_eq!(game.units.len(), auth.len(), "初始单位数量应一致");
        for (render_unit, sim_unit) in game.units.iter().zip(auth.iter()) {
            assert_eq!(render_unit.id, sim_unit.id);
            assert_eq!(render_unit.kind, sim_unit.kind);
            assert_eq!(render_unit.team, sim_unit.team);
            assert_eq!(render_unit.pos, sim_unit.pos);
            assert_eq!(render_unit.yaw, sim_unit.yaw);
        }
    }

    #[test]
    fn default_demo_matches_headless_demo_session() {
        let game = GameState::build();
        let session = craft_game::GameSession::from_demo();
        assert_eq!(game.scene_name, craft_game::DEMO_SCENE_NAME);
        assert_eq!(game.map_size_x, craft_game::DEMO_MAP_SIZE);
        assert_eq!(game.map_size_z, craft_game::DEMO_MAP_SIZE);
        assert_eq!(game.world_height, craft_game::DEMO_WORLD_HEIGHT);
        assert_eq!(game.tick_hz(), session.tick_hz());
        let game_teams: Vec<_> = game.cached_team_stats.iter().map(|(t, _)| *t).collect();
        assert_eq!(game_teams, session.teams());
        assert_eq!(game.world.content_hash(), session.world().content_hash());
        assert_eq!(game.cached_team_stats, session.sim().all_team_stats());
        assert_eq!(
            game.cached_battle_groups,
            session.sim().battle_groups().len()
        );
        assert!(
            session.sim().slot_counts().flow_cache_entries > 0,
            "默认演示应预热初始指令目标的共享流场"
        );
        let [l0, l1, _] = session.sim().sim_lod_counts();
        assert!(l0 > 0 && l1 > 0, "默认演示应执行 LOD 分配: {l0}/{l1}");

        let mut auth = Vec::new();
        session.sim().units_snapshot(&mut auth);
        assert_eq!(game.units.len(), auth.len(), "默认演示初始单位数量应一致");
        for (render_unit, sim_unit) in game.units.iter().zip(auth.iter()) {
            assert_eq!(render_unit.id, sim_unit.id);
            assert_eq!(render_unit.kind, sim_unit.kind);
            assert_eq!(render_unit.team, sim_unit.team);
            assert_eq!(render_unit.pos, sim_unit.pos);
            assert_eq!(render_unit.yaw, sim_unit.yaw);
        }
    }

    #[test]
    fn main_world_only_mutates_from_worker_terrain_patch() {
        use craft_game::terrain::apply_explosion_events;
        let ron = r#"SceneConfig(
            name: "地形补丁测试",
            seed: 17,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (50.0, 50.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        assert_eq!(game.terrain_version, INITIAL_TERRAIN_VERSION);
        let initial_hash = game.world.content_hash();

        // 无地形补丁的步骤不得改变主线程世界。
        assert!(game.dispatch_step());
        let mut out = game.worker.recv().expect("worker 应返回一步结果");
        out.events.clear();
        out.terrain_patch = None;
        out.terrain_version = INITIAL_TERRAIN_VERSION;
        game.apply_step_output(out);
        assert_eq!(game.world.content_hash(), initial_hash);

        // 用共享规则在独立权威世界上生成爆炸补丁，主线程只按补丁更新副本。
        let mut authoritative = game.world.clone();
        let mut sim = SimWorld::new(
            craft_game::session::build_nav(&authoritative, 64, 64, 24),
            SimConfig::default(),
        );
        let mut version = game.terrain_version;
        let top = authoritative.surface_top(20, 20, 24).unwrap_or(8.0);
        let events = vec![SimEvent::Explosion {
            pos: Vec3::new(20.5, top - 0.5, 20.5),
            radius: 8.0,
        }];
        let outcome =
            apply_explosion_events(&mut sim, &mut authoritative, &events, 24, 2, &mut version);
        let patch = outcome.patch.expect("爆炸应产生地形补丁");
        assert!(!patch.removed_blocks.is_empty());
        assert_eq!(patch.version, game.terrain_version + 1);

        assert!(game.dispatch_step());
        let mut out = game.worker.recv().expect("worker 应返回一步结果");
        out.events = events;
        out.terrain_patch = Some(patch);
        out.terrain_version = version;
        game.apply_step_output(out);
        assert_eq!(game.terrain_version, version);
        assert_eq!(game.explosion_count, 1);
        assert_eq!(game.world.solid_count(), authoritative.solid_count());
        assert_eq!(
            game.world.content_hash(),
            authoritative.content_hash(),
            "主线程副本应用补丁后应与权威世界一致"
        );
    }

    #[test]
    fn unit_died_event_spawns_and_expires_death_animation() {
        let ron = r#"SceneConfig(
            name: "死亡动画事件测试",
            seed: 18,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (40.0, 20.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        let previous = game.units[0];
        let death_pos = previous.pos + Vec3::new(0.5, 0.0, -0.25);
        assert!(game.dispatch_step());
        let mut out = game.worker.recv().expect("worker 应返回一步结果");
        out.events = vec![SimEvent::UnitDied {
            id: previous.id,
            team: previous.team,
            kind: previous.kind,
            pos: death_pos,
        }];
        game.apply_step_output(out);

        assert_eq!(game.death_count, 1);
        assert_eq!(game.death_fx.len(), 1, "UnitDied 事件应生成一条尸体动画");
        let fx = game.death_fx[0];
        assert_eq!(fx.team, previous.team);
        assert_eq!(fx.kind, previous.kind);
        assert_eq!(fx.pos, death_pos);
        assert!((fx.yaw - previous.yaw).abs() < 1e-6, "朝向应承接上一步存活快照");
        assert_eq!(fx.age, 0.0);
        assert_eq!(fx.life, DEATH_FX_LIFE);

        game.advance_visual_fx(0.25);
        assert_eq!(game.death_fx.len(), 1);
        assert!((game.death_fx[0].age - 0.25).abs() < 1e-6);
        game.advance_visual_fx(DEATH_FX_LIFE + 0.01);
        assert!(game.death_fx.is_empty(), "超过生命期后尸体动画应被回收");
    }

    #[test]
    fn death_animation_cap_keeps_latest_events() {
        let ron = r#"SceneConfig(
            name: "死亡动画上限测试",
            seed: 19,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (40.0, 20.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        assert!(game.dispatch_step());
        let mut out = game.worker.recv().expect("worker 应返回一步结果");
        let extra = 50usize;
        out.events = (0..MAX_DEATH_FX + extra)
            .map(|i| SimEvent::UnitDied {
                id: UnitId(900_000 + i as u32),
                team: TeamId((i % 2) as u8),
                kind: UnitKind::Swordsman,
                pos: Vec3::ZERO,
            })
            .collect();
        game.apply_step_output(out);

        assert_eq!(game.death_fx.len(), MAX_DEATH_FX);
        assert_eq!(game.death_fx[0].key, (extra + 1) as u64);
        assert_eq!(
            game.death_fx.back().map(|fx| fx.key),
            Some((MAX_DEATH_FX + extra) as u64)
        );
    }
    #[test]
    fn ecs_backend_steps_orders_and_emits_death_events() {
        let ron = r#"SceneConfig(
            name: "ECS v3 接入烟测",
            seed: 17,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Archer, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (30.0, 20.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene_with_backend(&scene, SimBackend::EcsV3)
            .expect("ECS v3 场景应可构建");
        assert_eq!(game.backend, SimBackend::EcsV3);
        assert_eq!(game.units.len(), 8);
        assert!(game.dispatch_step());
        assert!(game.worker.recv().is_some());
        let mut game = GameState::from_scene_with_backend(&scene, SimBackend::EcsV3)
            .expect("ECS v3 场景应可构建");
        game.step_tick();
        assert_eq!(game.tick_count, 1);
        let start_z = game
            .units
            .iter()
            .find(|u| u.id == UnitId(0))
            .expect("初始单位应存在")
            .pos
            .z;
        game.selection.insert(UnitId(0));
        game.issue_to_selected(
            Order::Move {
                target: Vec2::new(20.0, 34.0),
            },
            None,
            None,
        );
        for _ in 0..12 {
            game.step_tick();
        }
        let moved_z = game
            .units
            .iter()
            .find(|u| u.id == UnitId(0))
            .expect("移动后单位应存活")
            .pos
            .z;
        assert!(moved_z > start_z + 0.2, "ECS v3 指令应驱动单位移动: {start_z}->{moved_z}");

        for _ in 0..280 {
            game.step_tick();
        }
        assert!(game.death_count > 0, "箭矢命中应通过事件产生阵亡动画计数");
    }

    #[test]
    fn ecs_backend_emits_visual_arrow_stream_without_active_projectile_entities() {
        let ron = r#"SceneConfig(
            name: "ECS v3 视觉箭矢事件流烟测",
            seed: 17,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Archer, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (30.0, 20.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene_with_backend(&scene, SimBackend::EcsV3)
            .expect("ECS v3 场景应可构建");
        assert!(game.visual_arrows.is_empty());
        let mut max_visual_arrows = 0usize;
        for _ in 0..220 {
            game.step_tick();
            max_visual_arrows = max_visual_arrows.max(game.visual_arrows.len());
        }
        assert!(
            max_visual_arrows > 0,
            "ECS v3 应通过开火事件流产生视觉箭矢"
        );
        assert!(
            game.projectiles.is_empty(),
            "普通箭矢不应再进入逐 tick 物理弹丸列表"
        );
        assert!(game.death_count > 0, "延迟命中箭矢应产生阵亡事件");
    }

    #[test]
    fn ecs_backend_applies_terrain_patch_and_explosion_events() {
        let ron = r#"SceneConfig(
            name: "ECS v3 爆炸地形烟测",
            seed: 23,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            deployments: [
                DeploymentConfig(team: 0, kind: Cannon, formation: Column, count: 1, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 1, squads_x: 1, squads_z: 1, origin: (28.0, 20.0), stride: (6.0, 6.0), order: Move(28.0, 52.0)),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene_with_backend(&scene, SimBackend::EcsV3)
            .expect("ECS v3 场景应可构建");
        let initial_solid = game.world.solid_count();
        for _ in 0..120 {
            game.step_tick();
            if game.explosion_count > 0 && game.world.solid_count() < initial_solid {
                break;
            }
        }
        assert!(game.explosion_count > 0, "炮击命中应产生爆炸事件");
        assert!(game.terrain_version > 0, "爆炸应生成并应用地形补丁");
        assert!(
            game.world.solid_count() < initial_solid,
            "渲染侧地形副本应移除被炸方块"
        );
    }

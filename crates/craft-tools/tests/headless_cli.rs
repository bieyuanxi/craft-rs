//! 无头 CLI 回归测试：真实启动二进制，校验 JSON 报告、确定性与错误提示。

use std::path::PathBuf;
use std::process::Command;

use craft_sim::UnitKind;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "craft_rs_cli_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const TINY_SCENE: &str = r#"
SceneConfig(
    name: "CLI 小场景",
    seed: 321,
    tick_hz: 32,
    map: MapConfig(
        seed: 7,
        size_x: 64,
        size_z: 64,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 2.0,
    ),
    teams: [
        TeamConfig(id: 0, name: "蓝方", color: (0.2, 0.4, 0.9)),
        TeamConfig(id: 1, name: "红方", color: (0.9, 0.2, 0.2)),
    ],
    deployments: [
        DeploymentConfig(
            team: 0,
            kind: Swordsman,
            formation: Square,
            count: 4,
            squads_x: 1,
            squads_z: 1,
            origin: (28.0, 28.0),
            stride: (8.0, 8.0),
            order: AttackMove(28.0, 40.0),
        ),
        DeploymentConfig(
            team: 1,
            kind: Swordsman,
            formation: Square,
            count: 2,
            squads_x: 1,
            squads_z: 1,
            origin: (28.0, 40.0),
            stride: (8.0, 8.0),
            order: Hold,
        ),
    ],
)
"#;

#[test]
fn headless_cli_emits_json_report_and_is_deterministic() {
    let dir = temp_dir("ok");
    let scene_path = dir.join("tiny.ron");
    std::fs::write(&scene_path, TINY_SCENE).unwrap();
    let report_path = dir.join("report.json");

    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_craft-tools"))
            .arg("--headless")
            .arg("--scene")
            .arg(&scene_path)
            .args(extra)
            .output()
            .expect("run craft-tools headless")
    };

    let out = run(&["--ticks", "10", "--report", report_path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is valid JSON");
    assert_eq!(report["scene"], "CLI 小场景");
    assert_eq!(report["seed"], 321);
    assert_eq!(report["tick_hz"], 32);
    assert_eq!(report["ticks_requested"], 10);
    assert_eq!(report["ticks_run"], 10);
    assert_eq!(report["teams"].as_array().unwrap().len(), 2);
    assert_eq!(report["teams"][0]["initial"], 4);
    assert_eq!(report["teams"][1]["initial"], 2);
    // alive_by_kind 保持纯 JSON 数组结构（槽位数量与 UnitKind::COUNT 一致，当前 9 槽），
    // 兼容既有外部解析脚本。
    let alive_by_kind = report["alive_by_kind"].as_array().expect("alive_by_kind 应为数组");
    assert_eq!(alive_by_kind.len(), UnitKind::COUNT);
    assert!(alive_by_kind.iter().all(|count| count.as_u64().is_some()));
    assert!(report["tick_ms"]["avg"].as_f64().unwrap() >= 0.0);
    for stage in [
        "ai",
        "acquire",
        "movement",
        "separation",
        "combat",
        "projectile",
        "snapshot",
    ] {
        for stat in ["avg", "min", "p50", "p95", "p99", "max"] {
            let value = report["stage_ms"][stage][stat]
                .as_f64()
                .unwrap_or_else(|| panic!("stage_ms.{stage}.{stat} missing"));
            assert!(value >= 0.0, "stage_ms.{stage}.{stat}={value}");
        }
    }
    let hash_a = report["state_hash"].as_str().unwrap().to_string();
    assert!(hash_a.starts_with("0x"), "{hash_a}");

    // 报告文件与标准输出内容一致。
    let file_text = std::fs::read_to_string(&report_path).unwrap();
    assert_eq!(file_text.trim(), stdout.trim());

    // 固定种子重复运行：哈希完全一致。
    let out2 = run(&["--ticks", "10"]);
    assert!(out2.status.success());
    let report2: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out2.stdout)).unwrap();
    assert_eq!(report2["state_hash"].as_str().unwrap(), hash_a);

    // --seed 覆盖：哈希随之变化。
    let out3 = run(&["--ticks", "10", "--seed", "999"]);
    assert!(out3.status.success());
    let report3: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out3.stdout)).unwrap();
    assert_eq!(report3["seed"], 999);
    assert_ne!(report3["state_hash"].as_str().unwrap(), hash_a);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn headless_cli_replay_and_hash_verification() {
    let dir = temp_dir("replay");
    let scene_path = dir.join("tiny.ron");
    std::fs::write(&scene_path, TINY_SCENE).unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_craft-tools"))
            .arg("--headless")
            .arg("--scene")
            .arg(&scene_path)
            .args(extra)
            .output()
            .expect("run craft-tools headless")
    };

    // 基准运行并记录状态哈希。
    let base = run(&["--ticks", "20"]);
    assert!(
        base.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&base.stderr)
    );
    let base_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&base.stdout)).unwrap();
    let base_hash = base_report["state_hash"].as_str().unwrap().to_string();

    // 回放日志：tick 2 对蓝方下达 Hold，改变后续走向。
    let replay_path = dir.join("orders.ron");
    let scene_cfg = craft_game::load_scene(&scene_path).expect("load scene");
    let mut log = craft_game::ReplayLog::new(&scene_cfg);
    log.record(2, 0, craft_game::OrderConfig::Hold);
    log.record(6, 1, craft_game::OrderConfig::Move(28.0, 34.0));
    std::fs::write(&replay_path, log.to_ron().unwrap()).unwrap();
    let recorded_path = dir.join("recorded.ron");
    let rec = run(&[
        "--ticks",
        "20",
        "--replay",
        replay_path.to_str().unwrap(),
        "--record-replay",
        recorded_path.to_str().unwrap(),
    ]);
    assert!(rec.status.success(), "stderr={}", String::from_utf8_lossy(&rec.stderr));
    let rec_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&rec.stdout)).unwrap();
    assert_eq!(rec_report["replay_applied"], 2);
    let rec_hash = rec_report["state_hash"].as_str().unwrap().to_string();
    assert_ne!(rec_hash, base_hash, "replay orders should change the simulation");

    // 固定种子回放两次哈希一致；用录制出的回放日志再次回放也一致。
    let again = run(&["--ticks", "20", "--replay", replay_path.to_str().unwrap()]);
    assert!(again.status.success());
    let again_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&again.stdout)).unwrap();
    assert_eq!(again_report["state_hash"].as_str().unwrap(), rec_hash);
    let rec2 = run(&["--ticks", "20", "--replay", recorded_path.to_str().unwrap()]);
    assert!(rec2.status.success(), "stderr={}", String::from_utf8_lossy(&rec2.stderr));
    let rec2_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&rec2.stdout)).unwrap();
    assert_eq!(rec2_report["state_hash"].as_str().unwrap(), rec_hash);

    // --expect-hash 校验通过/失败。
    let ok = run(&["--ticks", "20", "--replay", replay_path.to_str().unwrap(), "--expect-hash", &rec_hash]);
    assert!(ok.status.success(), "stderr={}", String::from_utf8_lossy(&ok.stderr));
    let bad = run(&["--ticks", "20", "--replay", replay_path.to_str().unwrap(), "--expect-hash", &base_hash]);
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("状态哈希不匹配"),
        "stderr={}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // 场景/种子不匹配的回放日志给出可读错误。
    let bad_replay = dir.join("bad.ron");
    let mut bad_log = craft_game::ReplayLog::new(&scene_cfg);
    bad_log.scene_seed = 999;
    std::fs::write(&bad_replay, bad_log.to_ron().unwrap()).unwrap();
    let mismatch = run(&["--ticks", "5", "--replay", bad_replay.to_str().unwrap()]);
    assert!(!mismatch.status.success());
    let stderr = String::from_utf8_lossy(&mismatch.stderr);
    assert!(stderr.contains("bad.ron"), "stderr={stderr}");
    assert!(stderr.contains("种子"), "stderr={stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn headless_cli_selection_replay_preserves_unit_ids() {
    let dir = temp_dir("selection_replay");
    let scene_path = dir.join("tiny.ron");
    // 蓝方两个独立小队（id 0,1 与 2,3），用于验证仅选中单位所属小队受影响。
    const SELECTION_SCENE: &str = r#"
SceneConfig(
    name: "CLI 选区回放场景",
    seed: 321,
    tick_hz: 32,
    map: MapConfig(
        seed: 7,
        size_x: 64,
        size_z: 64,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 2.0,
    ),
    teams: [
        TeamConfig(id: 0, name: "蓝方", color: (0.2, 0.4, 0.9)),
        TeamConfig(id: 1, name: "红方", color: (0.9, 0.2, 0.2)),
    ],
    deployments: [
        DeploymentConfig(
            team: 0,
            kind: Swordsman,
            formation: Square,
            count: 2,
            squads_x: 1,
            squads_z: 1,
            origin: (20.0, 20.0),
            stride: (8.0, 8.0),
            order: AttackMove(28.0, 40.0),
        ),
        DeploymentConfig(
            team: 0,
            kind: Swordsman,
            formation: Square,
            count: 2,
            squads_x: 1,
            squads_z: 1,
            origin: (20.0, 36.0),
            stride: (8.0, 8.0),
            order: AttackMove(28.0, 40.0),
        ),
        DeploymentConfig(
            team: 1,
            kind: Swordsman,
            formation: Square,
            count: 2,
            squads_x: 1,
            squads_z: 1,
            origin: (50.0, 50.0),
            stride: (8.0, 8.0),
            order: Hold,
        ),
    ],
)
"#;
    std::fs::write(&scene_path, SELECTION_SCENE).unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_craft-tools"))
            .arg("--headless")
            .arg("--scene")
            .arg(&scene_path)
            .args(extra)
            .output()
            .expect("run craft-tools headless")
    };
    let scene_cfg = craft_game::load_scene(&scene_path).expect("load scene");

    // 选区回放：tick 2 仅让蓝方单位 [0, 1] 移动到 (8, 8)。
    let replay_path = dir.join("selection.ron");
    let mut log = craft_game::ReplayLog::new(&scene_cfg);
    log.record_units(2, 0, craft_game::OrderConfig::Move(8.0, 8.0), vec![0, 1]);
    std::fs::write(&replay_path, log.to_ron().unwrap()).unwrap();
    let recorded_path = dir.join("selection_recorded.ron");
    let out = run(&[
        "--ticks",
        "20",
        "--replay",
        replay_path.to_str().unwrap(),
        "--record-replay",
        recorded_path.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(report["replay_applied"], 1);
    let selection_hash = report["state_hash"].as_str().unwrap().to_string();

    // 录制出的日志必须保留选区单位 id，并可再次回放得到相同哈希。
    let recorded = craft_game::ReplayLog::from_ron(
        &std::fs::read_to_string(&recorded_path).unwrap(),
    )
    .expect("parse recorded selection log");
    assert_eq!(recorded.entries[0].unit_ids, vec![0, 1]);
    let again = run(&["--ticks", "20", "--replay", recorded_path.to_str().unwrap()]);
    assert!(again.status.success(), "stderr={}", String::from_utf8_lossy(&again.stderr));
    let again_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&again.stdout)).unwrap();
    assert_eq!(again_report["state_hash"].as_str().unwrap(), selection_hash);

    // 整队指令与选区指令语义不同：同一 Move 作用于全阵营应产生不同哈希。
    let whole_path = dir.join("whole.ron");
    let mut whole = craft_game::ReplayLog::new(&scene_cfg);
    whole.record(2, 0, craft_game::OrderConfig::Move(8.0, 8.0));
    std::fs::write(&whole_path, whole.to_ron().unwrap()).unwrap();
    let whole_out = run(&["--ticks", "20", "--replay", whole_path.to_str().unwrap()]);
    assert!(whole_out.status.success(), "stderr={}", String::from_utf8_lossy(&whole_out.stderr));
    let whole_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&whole_out.stdout)).unwrap();
    assert_ne!(whole_report["state_hash"].as_str().unwrap(), selection_hash);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn headless_cli_soak_mode_samples_memory_and_invariants() {
    let dir = temp_dir("soak");
    let scene_path = dir.join("tiny.ron");
    std::fs::write(&scene_path, TINY_SCENE).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_craft-tools"))
        .arg("--headless")
        .arg("--scene")
        .arg(&scene_path)
        .args(["--ticks", "40", "--soak", "--sample-interval", "10"])
        .output()
        .expect("run craft-tools soak");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(report["ticks_run"], 40);
    let soak = &report["soak"];
    assert!(soak.is_object(), "soak report missing");
    assert_eq!(soak["sample_interval"], 10);
    assert_eq!(soak["passed"], true, "soak={soak}");
    assert_eq!(soak["entity_leak"], false);
    let samples = soak["samples"].as_array().expect("samples array");
    assert!(samples.len() >= 5, "expected start + 4 periodic samples, got {}", samples.len());
    assert_eq!(samples[0]["tick"], 0);
    assert_eq!(samples.last().unwrap()["tick"], 40);
    for s in samples {
        assert!(s["invariant_errors"].as_u64().unwrap() == 0, "sample={s}");
        assert!(s["alive_units"].as_u64().unwrap() <= 6);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn headless_cli_reports_readable_config_error() {
    let dir = temp_dir("bad");
    let scene_path = dir.join("bad.ron");
    std::fs::write(
        &scene_path,
        r#"SceneConfig(
    name: "非法",
    seed: 1,
    tick_hz: 5,
    map: MapConfig(seed: 1, size_x: 32, size_z: 32, max_height: 24, base_height: 6.0, hill_amplitude: 1.0),
    teams: [TeamConfig(id: 0, name: "A", color: (0.0, 0.0, 1.0))],
    deployments: [
        DeploymentConfig(
            team: 0, kind: Swordsman, formation: Line, count: 4,
            squads_x: 1, squads_z: 1, origin: (8.0, 8.0), stride: (1.0, 1.0), order: Hold,
        ),
    ],
)"#,
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_craft-tools"))
        .args(["--headless", "--scene"])
        .arg(&scene_path)
        .args(["--ticks", "1"])
        .output()
        .expect("run craft-tools");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("bad.ron"), "stderr={stderr}");
    assert!(stderr.contains("tick_hz"), "stderr={stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn headless_cli_cross_process_worker_matrix_is_deterministic() {
    let scene_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scenes/alpha_10k.ron");
    let run = |workers: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_craft-tools"))
            .arg("--headless")
            .arg("--scene")
            .arg(&scene_path)
            .args(["--ticks", "8"])
            .env("CRAFT_SIM_WORKERS", workers)
            .output()
            .expect("run craft-tools headless");
        assert!(
            out.status.success(),
            "workers={workers} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(&out.stdout))
            .expect("headless output is valid JSON")
    };

    // 10k units exceed movement/separation parallel thresholds; each invocation is an
    // independent process. Timing fields (tick_ms/stage_ms/wall_ms) may differ per run,
    // while the authoritative state hash and logical counters must match bit-for-bit.
    let w1_a = run("1");
    let w1_b = run("1");
    let w4_a = run("4");
    let w4_b = run("4");
    let reports = [&w1_a, &w1_b, &w4_a, &w4_b];
    let baseline_hash = w1_a["state_hash"].as_str().expect("state_hash");
    assert_eq!(w1_a["ticks_run"], 8);
    for report in reports {
        assert_eq!(report["state_hash"].as_str(), Some(baseline_hash));
        for field in ["deaths", "explosions", "alive_units"] {
            assert_eq!(report[field], w1_a[field], "field {field} must match");
        }
        assert!(report["tick_ms"]["avg"].as_f64().unwrap() >= 0.0);
        assert!(report["stage_ms"]["separation"]["avg"].as_f64().unwrap() >= 0.0);
    }
}

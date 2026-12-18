//! 无头 CLI 回归测试：真实启动二进制，校验 JSON 报告、确定性与错误提示。

use std::path::PathBuf;
use std::process::Command;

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
    tick_hz: 20,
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
        Command::new(env!("CARGO_BIN_EXE_craft-app"))
            .arg("--headless")
            .arg("--scene")
            .arg(&scene_path)
            .args(extra)
            .output()
            .expect("run craft-app headless")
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
    assert_eq!(report["tick_hz"], 20);
    assert_eq!(report["ticks_requested"], 10);
    assert_eq!(report["ticks_run"], 10);
    assert_eq!(report["teams"].as_array().unwrap().len(), 2);
    assert_eq!(report["teams"][0]["initial"], 4);
    assert_eq!(report["teams"][1]["initial"], 2);
    assert!(report["tick_ms"]["avg"].as_f64().unwrap() >= 0.0);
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

    let out = Command::new(env!("CARGO_BIN_EXE_craft-app"))
        .args(["--headless", "--scene"])
        .arg(&scene_path)
        .args(["--ticks", "1"])
        .output()
        .expect("run craft-app");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("bad.ron"), "stderr={stderr}");
    assert!(stderr.contains("tick_hz"), "stderr={stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

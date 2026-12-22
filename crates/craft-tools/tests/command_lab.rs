use std::process::Command;

use craft_core::Vec3;
use craft_tools::command_lab::{MotionOscillationTracker, run_command_lab};

#[test]
fn command_lab_builtin_scenarios_all_pass() {
    let results = run_command_lab();
    assert!(results.len() >= 4, "应包含至少 4 个指令回归场景");
    for result in &results {
        assert!(
            result.passed,
            "指令回归场景 `{}` 失败: {:?}, metrics={:?}",
            result.scenario, result.failures, result.metrics
        );
        assert!(
            result.metrics.ticks > 0,
            "场景 `{}` 未采集样本",
            result.scenario
        );
    }
}

#[test]
fn command_lab_cli_writes_report_and_exits_zero() {
    let dir = std::env::temp_dir().join(format!(
        "craft_rs_command_lab_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let report_path = dir.join("lab.json");
    let out = Command::new(env!("CARGO_BIN_EXE_craft-tools"))
        .args(["--command-lab", "--report"])
        .arg(&report_path)
        .output()
        .expect("run craft-tools command-lab");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("指令回归台: 4/4 通过"), "stdout={stdout}");
    let report_text = std::fs::read_to_string(&report_path).unwrap();
    let report: serde_json::Value = serde_json::from_str(&report_text).unwrap();
    let scenarios = report.as_array().expect("command lab report array");
    assert!(scenarios.len() >= 4);
    assert!(scenarios.iter().all(|s| s["passed"] == true));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn motion_tracker_detects_alternating_jitter() {
    let mut tracker = MotionOscillationTracker::default();
    for i in 0..20 {
        let x = if i % 2 == 0 { 0.0 } else { 0.2 };
        let yaw = if i % 2 == 0 { 0.0 } else { 0.3 };
        tracker.observe(Vec3::new(x, 0.0, 1.0), yaw);
    }
    assert!(
        tracker.direction_flips >= 10,
        "往复位移应被识别为方向反转: {}",
        tracker.direction_flips
    );
    assert!(
        tracker.yaw_flips >= 10,
        "朝向反复摆动应被识别为抖动: {}",
        tracker.yaw_flips
    );
    assert!(
        tracker.rapid_oscillation_windows > 0,
        "往复位移应触发原地高频抖动窗口"
    );
}

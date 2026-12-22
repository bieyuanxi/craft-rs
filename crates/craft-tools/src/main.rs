//! Craft-rs 无头命令行工具入口：无头模拟与指令回归台（不依赖 Bevy）。

use craft_tools::cli::{self, Command};
use craft_tools::command_lab;

fn main() {
    match cli::parse_args(std::env::args().skip(1)) {
        Ok(Command::Lab { report }) => {
            let results = command_lab::run_command_lab();
            let failed = results.iter().filter(|r| !r.passed).count();
            let passed = results.len() - failed;
            println!("CRAFT-RS | 单位指令回归台（确定性微场景）");
            for result in &results {
                let status = if result.passed { "PASS" } else { "FAIL" };
                let m = &result.metrics;
                println!(
                    "[{status}] {}：ticks={} 方向反转={} 抖动窗口={} 窗口最多反转={} 朝向抖动={} 选中位移={:.2}m 未选中最大位移={:.2}m 距目标={:.2}m 敌方HP={:.2}",
                    result.scenario,
                    m.ticks,
                    m.direction_flips,
                    m.rapid_oscillation_windows,
                    m.max_window_flips,
                    m.yaw_flips,
                    m.selected_disp_m,
                    m.untouched_max_disp_m,
                    m.selected_target_dist_m,
                    m.enemy_hp_ratio,
                );
                for failure in &result.failures {
                    println!("       失败: {failure}");
                }
            }
            println!("指令回归台: {passed}/{} 通过", results.len());
            if let Some(path) = &report {
                match serde_json::to_string_pretty(&results) {
                    Ok(json) => {
                        if let Err(e) = std::fs::write(path, format!("{json}\n")) {
                            eprintln!("错误: 无法写入报告 `{}`: {e}", path.display());
                            std::process::exit(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("错误: 指令回归台报告序列化失败: {e}");
                        std::process::exit(1);
                    }
                }
            }
            if failed > 0 {
                std::process::exit(1);
            }
        }
        Ok(Command::Help) => print!("{}", cli::USAGE),
        Ok(Command::Headless(args)) => match cli::run_headless(&args) {
            Ok(report) => {
                let soak_failed = report.soak.as_ref().is_some_and(|s| !s.passed);
                match serde_json::to_string_pretty(&report) {
                    Ok(json) => {
                        if let Some(path) = &args.report
                            && let Err(e) = std::fs::write(path, format!("{json}\n"))
                        {
                            eprintln!("错误: 无法写入报告 `{}`: {e}", path.display());
                            std::process::exit(1);
                        }
                        println!("{json}");
                    }
                    Err(e) => {
                        eprintln!("错误: 报告序列化失败: {e}");
                        std::process::exit(1);
                    }
                }
                if soak_failed {
                    eprintln!(
                        "错误: 浸泡测试未通过（详见 JSON 报告 invariant_errors/entity_leak/memory_*）"
                    );
                    std::process::exit(1);
                }
            }
            Err(e) => {
                eprintln!("错误: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("参数错误: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    }
}

//! 命令行入口与无头模拟（FR-SCEN-04 / FR-TOOL-02）。
//!
//! 无头模式不启动 Bevy 窗口：加载场景、固定步长运行指定 tick 数，并输出机器可读 JSON 报告。

use std::path::PathBuf;
use std::time::Instant;

use craft_game::GameSession;
use serde::Serialize;

pub const USAGE: &str = "\
Craft-rs 命令行用法：
  craft-app                                    启动图形界面（窗口模式）
  craft-app --headless --scene <FILE> [选项]   无头运行场景并输出 JSON 报告

无头模式选项：
  --scene <FILE>     场景配置文件（RON，必填）
  --ticks <N>        最多推进的模拟步数（默认 1000）
  --seed <S>         覆盖场景模拟随机种子（十进制或 0x 十六进制）
  --report <FILE>    将 JSON 报告写入指定文件（同时打印到标准输出）
  -h, --help         显示本帮助
";

/// 解析后的命令行动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Gui,
    Headless(HeadlessArgs),
    Help,
}

/// 无头模式参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadlessArgs {
    pub scene: PathBuf,
    pub ticks: u64,
    pub seed: Option<u64>,
    pub report: Option<PathBuf>,
}

/// 解析参数序列（不含程序名）。
pub fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    if args.is_empty() {
        return Ok(Command::Gui);
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Command::Help);
    }

    let mut headless = false;
    let mut scene: Option<PathBuf> = None;
    let mut ticks: u64 = 1000;
    let mut seed: Option<u64> = None;
    let mut report: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let mut take_value = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("参数 {name} 缺少取值"))
        };
        match arg.as_str() {
            "--headless" => headless = true,
            "--scene" => scene = Some(PathBuf::from(take_value("--scene")?)),
            "--ticks" => {
                let raw = take_value("--ticks")?;
                ticks = raw
                    .parse::<u64>()
                    .map_err(|_| format!("--ticks 取值非法: `{raw}`（需要非负整数）"))?;
            }
            "--seed" => {
                let raw = take_value("--seed")?;
                seed = Some(parse_u64(&raw).ok_or_else(|| {
                    format!("--seed 取值非法: `{raw}`（支持十进制或 0x 十六进制）")
                })?);
            }
            "--report" => report = Some(PathBuf::from(take_value("--report")?)),
            other => return Err(format!("未知参数 `{other}`")),
        }
        i += 1;
    }

    if !headless {
        return Err("检测到无头模式参数但缺少 --headless".into());
    }
    let scene = scene.ok_or_else(|| "无头模式必须指定 --scene <FILE>".to_string())?;
    if ticks == 0 {
        return Err("--ticks 必须 ≥ 1".into());
    }
    Ok(Command::Headless(HeadlessArgs {
        scene,
        ticks,
        seed,
        report,
    }))
}

fn parse_u64(raw: &str) -> Option<u64> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        raw.parse::<u64>().ok()
    }
}

/// 单步耗时统计（毫秒）。
#[derive(Clone, Debug, Serialize)]
pub struct TickStats {
    pub avg: f64,
    pub min: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// 阵营统计报告。
#[derive(Clone, Debug, Serialize)]
pub struct TeamReport {
    pub team: u8,
    pub initial: usize,
    pub alive: usize,
    pub casualties: usize,
}

/// 无头运行报告（FR-TOOL-02 机器可读 JSON）。
#[derive(Clone, Debug, Serialize)]
pub struct HeadlessReport {
    pub scene: String,
    pub seed: u64,
    pub tick_hz: u32,
    pub ticks_requested: u64,
    pub ticks_run: u64,
    pub build_ms: f64,
    pub wall_ms: f64,
    pub tick_ms: TickStats,
    pub state_hash: String,
    pub winner: Option<u8>,
    pub teams: Vec<TeamReport>,
    pub deaths: u32,
    pub explosions: u32,
    pub nav_updates: u32,
    pub nav_topology_changes: u32,
    pub alive_units: usize,
    pub active_projectiles: usize,
    pub routing_squads: usize,
    pub routing_units: usize,
    /// 存活兵种统计 `[剑士, 弓手, 骑兵, 炮兵]`。
    pub alive_by_kind: [usize; 4],
    /// 存活单位状态统计 `[Idle, Moving, Attacking, Routing, Dead]`（仅统计存活单位，Dead 槽恒 0）。
    pub alive_by_state: [usize; 5],
    /// 存活单位模拟 LOD 分布 `[L0 精细, L1 简化, L2 低频简化]`。
    pub lod_counts: [usize; 3],
}

/// 运行无头模拟并生成报告。
pub fn run_headless(args: &HeadlessArgs) -> Result<HeadlessReport, String> {
    let mut scene = craft_game::load_scene(&args.scene)
        .map_err(|e| e.to_string())?;
    if let Some(seed) = args.seed {
        scene.seed = seed;
    }
    let build_start = Instant::now();
    let mut session = GameSession::from_scene(&scene).map_err(|e| e.to_string())?;
    let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;

    // 限制预分配，避免超大 --ticks 直接占满内存；实际采样仍按 args.ticks 执行。
    let mut durations_ms: Vec<f64> =
        Vec::with_capacity(args.ticks.min(100_000) as usize);
    let run_start = Instant::now();
    while (durations_ms.len() as u64) < args.ticks && session.winner().is_none() {
        let tick_start = Instant::now();
        session.step();
        durations_ms.push(tick_start.elapsed().as_secs_f64() * 1000.0);
    }
    let wall_ms = run_start.elapsed().as_secs_f64() * 1000.0;

    let teams = session
        .teams()
        .iter()
        .map(|team| {
            let stats = session.team_stats(*team);
            TeamReport {
                team: team.0,
                initial: stats.initial,
                alive: stats.alive,
                casualties: stats.casualties,
            }
        })
        .collect();

    let report = HeadlessReport {
        scene: scene.name.clone(),
        seed: session.seed(),
        tick_hz: session.tick_hz(),
        ticks_requested: args.ticks,
        ticks_run: durations_ms.len() as u64,
        build_ms,
        wall_ms,
        tick_ms: summarize_ticks(&mut durations_ms),
        state_hash: format!("0x{:016x}", session.state_hash()),
        winner: session.winner().map(|t| t.0),
        teams,
        deaths: session.deaths(),
        explosions: session.explosions(),
        nav_updates: session.nav_updates(),
        nav_topology_changes: session.nav_topology_changes(),
        alive_units: session.sim().unit_count(),
        active_projectiles: session.sim().projectile_count(),
        routing_squads: session.sim().routing_squad_count(),
        routing_units: session.sim().routing_unit_count(),
        alive_by_kind: session.sim().alive_kind_counts(),
        alive_by_state: session.sim().alive_state_counts(),
        lod_counts: session.sim().sim_lod_counts(),
    };
    Ok(report)
}

fn summarize_ticks(durations: &mut [f64]) -> TickStats {
    if durations.is_empty() {
        return TickStats {
            avg: 0.0,
            min: 0.0,
            p50: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
        };
    }
    let sum: f64 = durations.iter().sum();
    let avg = sum / durations.len() as f64;
    durations.sort_by(|a, b| a.total_cmp(b));
    let n = durations.len();
    let percentile = |q: f64| -> f64 {
        let idx = ((n as f64 * q).ceil() as usize).saturating_sub(1).min(n - 1);
        durations[idx]
    };
    TickStats {
        avg,
        min: durations[0],
        p50: percentile(0.50),
        p95: percentile(0.95),
        p99: percentile(0.99),
        max: durations[n - 1],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parses_gui_by_default_and_help() {
        assert_eq!(parse_args(s(&[])), Ok(Command::Gui));
        assert_eq!(parse_args(s(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(s(&["-h"])), Ok(Command::Help));
    }

    #[test]
    fn parses_headless_arguments() {
        let cmd = parse_args(s(&[
            "--headless",
            "--scene",
            "scenes/alpha_100k.ron",
            "--ticks",
            "50",
            "--seed",
            "0x2A",
            "--report",
            "out.json",
        ]))
        .unwrap();
        assert_eq!(
            cmd,
            Command::Headless(HeadlessArgs {
                scene: PathBuf::from("scenes/alpha_100k.ron"),
                ticks: 50,
                seed: Some(42),
                report: Some(PathBuf::from("out.json")),
            })
        );
    }

    #[test]
    fn rejects_invalid_arguments() {
        assert!(parse_args(s(&["--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--headless"])).is_err());
        assert!(parse_args(s(&["--headless", "--scene", "a.ron", "--ticks", "0"])).is_err());
        assert!(
            parse_args(s(&["--headless", "--scene", "a.ron", "--ticks", "abc"])).is_err()
        );
        assert!(parse_args(s(&["--headless", "--scene"])).is_err());
        assert!(parse_args(s(&["--headless", "--scene", "a.ron", "--bogus"])).is_err());
    }
}

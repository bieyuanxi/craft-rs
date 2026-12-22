//! 命令行入口、无头模拟、回放校验与浸泡基准（FR-SCEN-04 / FR-SAVE-02 / FR-TOOL-02 / FR-TOOL-03）。
//!
//! 无头模式不启动 Bevy 窗口：加载场景、固定步长运行指定 tick 数，并输出机器可读 JSON 报告。

use std::path::PathBuf;
use std::time::Instant;

use craft_game::{GameSession, ReplayLog};
use craft_sim::UnitKind;
use serde::Serialize;

pub const USAGE: &str = "\
Craft-rs 命令行用法：
  craft-app [图形界面选项]                     启动图形界面（默认内嵌演示会战）
  craft-app --anim-lab                         启动兵种动作回归台（单兵动作查看/回归）
  craft-app --command-lab [选项]               运行无头指令回归台（确定性场景 + 抖动/服从性检测）
  craft-app --headless --scene <FILE> [选项]   无头运行场景并输出 JSON 报告

指令回归台选项：
  --command-lab             运行单位指令微场景：单兵/整队选择隔离、AI 下指令保持、骑兵冲锋抖动检测
  --report <FILE>           可选：将逐场景指标写入 JSON 报告

图形界面选项：
  --anim-lab                启动兵种动作回归台：Q/E 切兵种，A/D 旋转镜头，1-6 播放待机/移动/转向/攻击/冲锋/技能
  --scene <FILE>            加载 RON 场景（缺省使用内嵌演示会战）
  --replay <FILE>           加载 RON 回放日志，在对应 tick 应用指令
  --record-replay <FILE>    将选区指令录制为 RON 回放日志（含选中单位 id）

无头模式选项：
  --scene <FILE>            场景配置文件（RON，必填）
  --ticks <N>               最多推进的模拟步数（默认 1000）
  --seed <S>                覆盖场景模拟随机种子（十进制或 0x 十六进制）
  --report <FILE>           将 JSON 报告写入指定文件（同时打印到标准输出）
  --replay <FILE>           加载 RON 回放日志，在对应 tick 应用指令
  --record-replay <FILE>    将本次实际应用的（回放）指令写成 RON 回放日志
  --expect-hash <HEX>       校验运行结束后的状态哈希，不一致则返回非零退出码
  --soak                    浸泡模式：胜负后继续推进、周期采样内存与一致性校验
  --sample-interval <N>     浸泡模式采样间隔（tick，默认 100，需配合 --soak）
  -h, --help                显示本帮助
";

/// 解析后的命令行动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Gui {
        scene: Option<PathBuf>,
        replay: Option<PathBuf>,
        record_replay: Option<PathBuf>,
    },
    /// 独立兵种动作回归台（不启动战斗模拟）。
    AnimLab,
    /// 无头指令回归台：确定性微场景验证指令服从性、隔离性与冲锋稳定性。
    Lab { report: Option<PathBuf> },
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
    pub replay: Option<PathBuf>,
    pub record_replay: Option<PathBuf>,
    pub expect_hash: Option<u64>,
    pub soak: bool,
    pub sample_interval: u64,
}

impl Default for HeadlessArgs {
    fn default() -> Self {
        Self {
            scene: PathBuf::new(),
            ticks: 1000,
            seed: None,
            report: None,
            replay: None,
            record_replay: None,
            expect_hash: None,
            soak: false,
            sample_interval: 100,
        }
    }
}

/// 解析参数序列（不含程序名）。
pub fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    if args.is_empty() {
        return Ok(Command::Gui {
            scene: None,
            replay: None,
            record_replay: None,
        });
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Command::Help);
    }

    let mut headless = false;
    let mut anim_lab = false;
    let mut command_lab = false;
    let mut command_lab_extra_opt = false;
    let mut scene: Option<PathBuf> = None;
    let mut ticks: u64 = 1000;
    let mut seed: Option<u64> = None;
    let mut report: Option<PathBuf> = None;
    let mut replay: Option<PathBuf> = None;
    let mut record_replay: Option<PathBuf> = None;
    let mut expect_hash: Option<u64> = None;
    let mut soak = false;
    let mut sample_interval: u64 = 100;
    let mut sample_interval_set = false;
    let mut headless_opt_used = false;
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
            "--anim-lab" => anim_lab = true,
            "--command-lab" => command_lab = true,
            "--scene" => scene = Some(PathBuf::from(take_value("--scene")?)),
            "--ticks" => {
                headless_opt_used = true;
                command_lab_extra_opt = true;
                let raw = take_value("--ticks")?;
                ticks = raw
                    .parse::<u64>()
                    .map_err(|_| format!("--ticks 取值非法: `{raw}`（需要非负整数）"))?;
            }
            "--seed" => {
                headless_opt_used = true;
                command_lab_extra_opt = true;
                let raw = take_value("--seed")?;
                seed = Some(parse_u64(&raw).ok_or_else(|| {
                    format!("--seed 取值非法: `{raw}`（支持十进制或 0x 十六进制）")
                })?);
            }
            "--report" => {
                headless_opt_used = true;
                report = Some(PathBuf::from(take_value("--report")?));
            }
            "--replay" => replay = Some(PathBuf::from(take_value("--replay")?)),
            "--record-replay" => {
                record_replay = Some(PathBuf::from(take_value("--record-replay")?));
            }
            "--expect-hash" => {
                headless_opt_used = true;
                command_lab_extra_opt = true;
                let raw = take_value("--expect-hash")?;
                expect_hash = Some(parse_u64(&raw).ok_or_else(|| {
                    format!("--expect-hash 取值非法: `{raw}`（支持十进制或 0x 十六进制）")
                })?);
            }
            "--soak" => {
                headless_opt_used = true;
                command_lab_extra_opt = true;
                soak = true;
            }
            "--sample-interval" => {
                headless_opt_used = true;
                command_lab_extra_opt = true;
                let raw = take_value("--sample-interval")?;
                sample_interval = raw
                    .parse::<u64>()
                    .map_err(|_| format!("--sample-interval 取值非法: `{raw}`（需要正整数）"))?;
                if sample_interval == 0 {
                    return Err("--sample-interval 必须 ≥ 1".into());
                }
                sample_interval_set = true;
            }
            other => return Err(format!("未知参数 `{other}`")),
        }
        i += 1;
    }

    if command_lab {
        if headless || anim_lab {
            return Err("--command-lab 不能与 --headless / --anim-lab 同时使用".into());
        }
        if scene.is_some() || replay.is_some() || record_replay.is_some() {
            return Err("--command-lab 不能与 --scene / --replay / --record-replay 同时使用".into());
        }
        if command_lab_extra_opt {
            return Err("--command-lab 仅支持可选的 --report <FILE> 参数".into());
        }
        return Ok(Command::Lab { report });
    }

    if !headless {
        if anim_lab {
            if scene.is_some() || replay.is_some() || record_replay.is_some() {
                return Err("--anim-lab 不能与 --scene / --replay / --record-replay 同时使用".into());
            }
            return Ok(Command::AnimLab);
        }
        if headless_opt_used {
            return Err("检测到无头模式参数但缺少 --headless".into());
        }
        return Ok(Command::Gui {
            scene,
            replay,
            record_replay,
        });
    }
    if anim_lab {
        return Err("--anim-lab 仅用于图形界面，不能与 --headless 同时使用".into());
    }
    let scene = scene.ok_or_else(|| "无头模式必须指定 --scene <FILE>".to_string())?;
    if ticks == 0 {
        return Err("--ticks 必须 ≥ 1".into());
    }
    if sample_interval_set && !soak {
        return Err("--sample-interval 需要配合 --soak 使用".into());
    }
    Ok(Command::Headless(HeadlessArgs {
        scene,
        ticks,
        seed,
        report,
        replay,
        record_replay,
        expect_hash,
        soak,
        sample_interval,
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

/// 无头基准分阶段耗时统计（毫秒）。
///
/// 模拟阶段来自 `SimWorld::tick` 内部计时；`snapshot` 为主线程每步提取权威单位/弹丸快照的耗时。
/// 实例打包（`pack_ms`）属于渲染路径，由 GUI `[perf]` 日志与 `summary.json.gui` 记录。
#[derive(Clone, Debug, Serialize)]
pub struct StageReport {
    pub ai: TickStats,
    pub acquire: TickStats,
    pub movement: TickStats,
    pub separation: TickStats,
    pub combat: TickStats,
    pub projectile: TickStats,
    pub snapshot: TickStats,
}

/// 阵营统计报告。
#[derive(Clone, Debug, Serialize)]
pub struct TeamReport {
    pub team: u8,
    pub initial: usize,
    pub alive: usize,
    pub casualties: usize,
}

/// 浸泡采样点：内存、实体计数与一致性校验快照。
#[derive(Clone, Debug, Serialize)]
pub struct SoakSample {
    pub tick: u64,
    pub rss_kb: Option<u64>,
    pub rss_delta_kb: Option<i64>,
    pub alive_units: usize,
    pub active_projectiles: usize,
    pub deaths: u32,
    pub explosions: u32,
    pub nav_updates: u32,
    pub state_hash: String,
    pub invariant_errors: usize,
}

/// 模拟内部容器规模快照（JSON 报告）。
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SlotCountReport {
    pub unit_slots: usize,
    pub squad_slots: usize,
    pub projectile_slots: usize,
    pub flow_cache_entries: usize,
}

impl From<craft_sim::SimSlotCounts> for SlotCountReport {
    fn from(v: craft_sim::SimSlotCounts) -> Self {
        Self {
            unit_slots: v.unit_slots,
            squad_slots: v.squad_slots,
            projectile_slots: v.projectile_slots,
            flow_cache_entries: v.flow_cache_entries,
        }
    }
}

/// 浸泡测试报告（FR-TOOL-03 / AS-07）。
#[derive(Clone, Debug, Serialize)]
pub struct SoakReport {
    pub sample_interval: u64,
    /// 内存基线前预热步数（避开首次分配与流场缓存预热对 RSS 的扰动）。
    pub warmup_ticks: u64,
    pub memory_checked: bool,
    pub memory_start_kb: Option<u64>,
    pub memory_end_kb: Option<u64>,
    pub memory_peak_kb: Option<u64>,
    pub memory_growth_kb: Option<i64>,
    pub memory_growth_ratio: Option<f64>,
    pub memory_growth_limit_kb: u64,
    pub initial_units: usize,
    pub alive_end: usize,
    pub slots_start: SlotCountReport,
    pub slots_end: SlotCountReport,
    pub entity_leak: bool,
    pub passed: bool,
    pub invariant_errors: Vec<String>,
    pub samples: Vec<SoakSample>,
}

/// 浸泡内存增长限值：相对基线 5%（NFR-REL），并保留 16 MiB 短程噪声容差。
pub const SOAK_MEMORY_GROWTH_RATIO: f64 = 0.05;
pub const SOAK_MEMORY_MIN_SLACK_KB: u64 = 16 * 1024;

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
    /// 运行结束时进程常驻内存（RSS，KB）；平台不支持时为 null。
    pub rss_kb: Option<u64>,
    pub tick_ms: TickStats,
    /// 分阶段耗时统计（AI/索敌/移动/分离/战斗/弹道/快照）。
    pub stage_ms: StageReport,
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
    /// 存活兵种统计 `[剑士, 弓手, 骑兵, 炮兵, 抛射弓手, 长矛兵, 玫瑰骑士, 弓骑兵, 火油投手]`。
    pub alive_by_kind: [usize; UnitKind::COUNT],
    /// 存活单位状态统计 `[Idle, Moving, Attacking, Routing, Dead]`（仅统计存活单位，Dead 槽恒 0）。
    pub alive_by_state: [usize; 5],
    /// 存活单位模拟 LOD 分布 `[L0 精细, L1 简化, L2 低频简化]`。
    pub lod_counts: [usize; 3],
    /// 分层 AI 决策次数。
    pub ai_decisions: u32,
    /// 分层 AI 累计下发小队指令数。
    pub ai_orders_issued: u32,
    /// 分层 AI 最近决策批次耗时（毫秒）。
    pub ai_last_ms: f64,
    /// 分层 AI 最大决策批次耗时（毫秒，性能验收用）。
    pub ai_max_ms: f64,
    /// 本次运行实际应用的回放指令条数。
    pub replay_applied: usize,
    /// 回放日志中未执行（tick 超出运行范围或已提前结束）的指令条数。
    pub replay_skipped: usize,
    /// 浸泡模式报告（未启用 `--soak` 时为 null）。
    pub soak: Option<SoakReport>,
}

/// 运行无头模拟并生成报告。
pub fn run_headless(args: &HeadlessArgs) -> Result<HeadlessReport, String> {
    let mut scene = craft_game::load_scene(&args.scene).map_err(|e| e.to_string())?;
    if let Some(seed) = args.seed {
        scene.seed = seed;
    }

    let replay_log = match &args.replay {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("无法读取回放日志 `{}`: {e}", path.display()))?;
            let log = ReplayLog::from_ron(&text)
                .map_err(|e| format!("回放日志 `{}` 无效: {e}", path.display()))?;
            log.validate(&scene)
                .map_err(|e| format!("回放日志 `{}` 与场景不匹配: {e}", path.display()))?;
            Some(log)
        }
        None => None,
    };
    let mut record_log = ReplayLog::new(&scene);

    let build_start = Instant::now();
    let mut session = GameSession::from_scene(&scene).map_err(|e| e.to_string())?;
    let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;
    if args.soak {
        session.set_continue_after_winner(true);
    }
    // 无头基准始终开启分阶段计时：仅增加轻量计时分支，不影响模拟状态与确定性。
    session.set_stage_profiling(true);

    // 限制预分配，避免超大 --ticks 直接占满内存；实际采样仍按 args.ticks 执行。
    let mut durations_ms: Vec<f64> = Vec::with_capacity(args.ticks.min(100_000) as usize);
    let mut snapshot_ms: Vec<f64> = Vec::with_capacity(args.ticks.min(100_000) as usize);
    let mut snapshot_units = Vec::new();
    let mut snapshot_projectiles = Vec::new();
    let mut replay_applied = 0usize;
    // 战斗前期会一次性填充共享流场缓存/导航/AI 工作集，内存基线取稳态起点（20%，最多 5000 步），
    // 以检测后续持续增长而非一次性缓存扩容。
    let warmup_ticks = (args.ticks / 5).clamp(1, 5_000);
    let mut soak_tracker = SoakTracker::new(args.sample_interval, warmup_ticks);
    if args.soak {
        soak_tracker.sample(&mut session);
    }
    let run_start = Instant::now();
    while (durations_ms.len() as u64) < args.ticks
        && (args.soak || session.winner().is_none())
    {
        let tick = session.tick_count();
        if let Some(log) = &replay_log {
            for entry in log.entries.iter().filter(|e| e.tick == tick) {
                session
                    .apply_order_to_units(entry.team, &entry.order, &entry.unit_ids)
                    .map_err(|e| e.to_string())?;
                replay_applied += 1;
                if args.record_replay.is_some() {
                    record_log.record_units(
                        tick,
                        entry.team,
                        entry.order.clone(),
                        entry.unit_ids.clone(),
                    );
                }
            }
        }
        let tick_start = Instant::now();
        session.step();
        durations_ms.push(tick_start.elapsed().as_secs_f64() * 1000.0);
        // 快照提取耗时独立统计（不计入 tick_ms，避免改变既有模拟单步基线）。
        let snapshot_start = Instant::now();
        session.sim().units_snapshot(&mut snapshot_units);
        session
            .sim()
            .projectiles_snapshot(&mut snapshot_projectiles);
        snapshot_ms.push(snapshot_start.elapsed().as_secs_f64() * 1000.0);
        if args.soak && session.tick_count() % soak_tracker.interval == 0 {
            soak_tracker.sample(&mut session);
        }
    }
    let wall_ms = run_start.elapsed().as_secs_f64() * 1000.0;
    if args.soak && soak_tracker.last_tick() != Some(session.tick_count()) {
        soak_tracker.sample(&mut session);
    }

    let final_hash = session.state_hash();
    if let Some(expected) = args.expect_hash
        && expected != final_hash
    {
        return Err(format!(
            "状态哈希不匹配: 期望 0x{expected:016x}，实际 0x{final_hash:016x}"
        ));
    }
    if let Some(path) = &args.record_replay {
        let text = record_log
            .to_ron()
            .map_err(|e| format!("回放日志序列化失败: {e}"))?;
        std::fs::write(path, text)
            .map_err(|e| format!("无法写入回放日志 `{}`: {e}", path.display()))?;
    }

    let teams: Vec<TeamReport> = session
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
    let initial_units: usize = teams.iter().map(|t| t.initial).sum();
    let alive_units = session.sim().unit_count();
    let soak = if args.soak {
        let slots_end: SlotCountReport = session.sim().slot_counts().into();
        Some(soak_tracker.finish(initial_units, alive_units, slots_end))
    } else {
        None
    };
    let replay_skipped = replay_log
        .as_ref()
        .map(|log| log.entries.len().saturating_sub(replay_applied))
        .unwrap_or(0);

    let ai_stats = session.sim().ai_stats();
    let stage_ms = {
        let samples = session.sim().stage_samples();
        let mut ai: Vec<f64> = samples.iter().map(|s| f64::from(s.ai_ms)).collect();
        let mut acquire: Vec<f64> = samples.iter().map(|s| f64::from(s.acquire_ms)).collect();
        let mut movement: Vec<f64> = samples.iter().map(|s| f64::from(s.movement_ms)).collect();
        let mut separation: Vec<f64> = samples
            .iter()
            .map(|s| f64::from(s.separation_ms))
            .collect();
        let mut combat: Vec<f64> = samples.iter().map(|s| f64::from(s.combat_ms)).collect();
        let mut projectile: Vec<f64> = samples
            .iter()
            .map(|s| f64::from(s.projectile_ms))
            .collect();
        StageReport {
            ai: summarize_ticks(&mut ai),
            acquire: summarize_ticks(&mut acquire),
            movement: summarize_ticks(&mut movement),
            separation: summarize_ticks(&mut separation),
            combat: summarize_ticks(&mut combat),
            projectile: summarize_ticks(&mut projectile),
            snapshot: summarize_ticks(&mut snapshot_ms),
        }
    };
    let report = HeadlessReport {
        scene: scene.name.clone(),
        seed: session.seed(),
        tick_hz: session.tick_hz(),
        ticks_requested: args.ticks,
        ticks_run: durations_ms.len() as u64,
        build_ms,
        wall_ms,
        rss_kb: read_rss_kb(),
        tick_ms: summarize_ticks(&mut durations_ms),
        stage_ms,
        state_hash: format!("0x{final_hash:016x}"),
        winner: session.winner().map(|t| t.0),
        teams,
        deaths: session.deaths(),
        explosions: session.explosions(),
        nav_updates: session.nav_updates(),
        nav_topology_changes: session.nav_topology_changes(),
        alive_units,
        active_projectiles: session.sim().projectile_count(),
        routing_squads: session.sim().routing_squad_count(),
        routing_units: session.sim().routing_unit_count(),
        alive_by_kind: session.sim().alive_kind_counts(),
        alive_by_state: session.sim().alive_state_counts(),
        lod_counts: session.sim().sim_lod_counts(),
        ai_decisions: ai_stats.decisions,
        ai_orders_issued: ai_stats.orders_issued,
        ai_last_ms: f64::from(ai_stats.last_us) / 1000.0,
        ai_max_ms: f64::from(ai_stats.max_us) / 1000.0,
        replay_applied,
        replay_skipped,
        soak,
    };
    Ok(report)
}

/// 浸泡采样累积器。
struct SoakTracker {
    interval: u64,
    warmup_ticks: u64,
    samples: Vec<SoakSample>,
    invariant_errors: Vec<String>,
    total_invariant_errors: usize,
    baseline_rss_kb: Option<u64>,
    slots_start: Option<SlotCountReport>,
}

impl SoakTracker {
    fn new(interval: u64, warmup_ticks: u64) -> Self {
        Self {
            interval: interval.max(1),
            warmup_ticks,
            samples: Vec::new(),
            invariant_errors: Vec::new(),
            total_invariant_errors: 0,
            baseline_rss_kb: None,
            slots_start: None,
        }
    }

    fn last_tick(&self) -> Option<u64> {
        self.samples.last().map(|s| s.tick)
    }

    fn sample(&mut self, session: &mut GameSession) {
        let tick = session.tick_count();
        let errors = session.check_invariants();
        let error_count = errors.len();
        if !errors.is_empty() {
            self.total_invariant_errors += errors.len();
            for err in errors {
                if self.invariant_errors.len() < 32 {
                    self.invariant_errors.push(format!("tick {tick}: {err}"));
                }
            }
        }
        let hash = session.state_hash();
        // 完成临时快照分配后再读取 RSS，避免采样自身扰动内存基线。
        let rss_kb = read_rss_kb();
        if self.baseline_rss_kb.is_none() && tick >= self.warmup_ticks {
            self.baseline_rss_kb = rss_kb;
        }
        let slots: SlotCountReport = session.sim().slot_counts().into();
        if self.slots_start.is_none() {
            self.slots_start = Some(slots);
        }
        self.samples.push(SoakSample {
            tick,
            rss_kb,
            rss_delta_kb: match (rss_kb, self.baseline_rss_kb) {
                (Some(now), Some(start)) => Some(now as i64 - start as i64),
                _ => None,
            },
            alive_units: session.sim().unit_count(),
            active_projectiles: session.sim().projectile_count(),
            deaths: session.deaths(),
            explosions: session.explosions(),
            nav_updates: session.nav_updates(),
            state_hash: format!("0x{hash:016x}"),
            invariant_errors: error_count,
        });
    }

    fn finish(
        self,
        initial_units: usize,
        alive_end: usize,
        slots_end: SlotCountReport,
    ) -> SoakReport {
        let rss_values: Vec<u64> = self.samples.iter().filter_map(|s| s.rss_kb).collect();
        let baseline = self
            .baseline_rss_kb
            .or_else(|| rss_values.first().copied());
        let memory_start_kb = baseline;
        let memory_peak_kb = rss_values.iter().copied().max();
        // 结束 RSS 取最后一次采样值；缺失时退化为峰值。
        let memory_end_kb = self
            .samples
            .iter()
            .rev()
            .find_map(|s| s.rss_kb)
            .or(memory_peak_kb);
        let memory_growth_kb = match (memory_start_kb, memory_end_kb) {
            (Some(start), Some(end)) => Some(end as i64 - start as i64),
            _ => None,
        };
        let memory_growth_ratio = match (memory_start_kb, memory_growth_kb) {
            (Some(start), Some(growth)) if start > 0 => Some(growth as f64 / start as f64),
            _ => None,
        };
        let memory_growth_limit_kb = match memory_start_kb {
            Some(start) => ((start as f64 * SOAK_MEMORY_GROWTH_RATIO) as u64)
                .max(SOAK_MEMORY_MIN_SLACK_KB),
            None => SOAK_MEMORY_MIN_SLACK_KB,
        };
        let slots_start = self.slots_start.unwrap_or_default();
        let entity_leak = alive_end > initial_units
            || slots_end.unit_slots > slots_start.unit_slots
            || slots_end.squad_slots > slots_start.squad_slots;
        let memory_checked = memory_growth_kb.is_some();
        let memory_ok = memory_growth_kb
            .map(|growth| growth <= memory_growth_limit_kb as i64)
            .unwrap_or(false);
        let passed = self.total_invariant_errors == 0
            && !entity_leak
            && memory_checked
            && memory_ok;
        SoakReport {
            sample_interval: self.interval,
            warmup_ticks: self.warmup_ticks,
            memory_checked,
            memory_start_kb,
            memory_end_kb,
            memory_peak_kb,
            memory_growth_kb,
            memory_growth_ratio,
            memory_growth_limit_kb,
            initial_units,
            alive_end,
            slots_start,
            slots_end,
            entity_leak,
            passed,
            invariant_errors: self.invariant_errors,
            samples: self.samples,
        }
    }
}

/// 读取当前进程常驻内存（KB）：Linux 读 `/proc/self/status`；macOS 用 `proc_pidinfo`；
/// Windows 用 `K32GetProcessMemoryInfo` 读取工作集；其余 Unix 回退 `getrusage`（峰值 RSS）；
/// 不支持平台返回 None。
fn read_rss_kb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/self/status") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:")
                    && let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse().ok())
                {
                    return Some(kb);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: proc_pidinfo 仅写入调用方提供的 proc_taskinfo 缓冲区，尺寸参数与类型一致。
        let rss = unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
            let ret = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&raw mut info).cast(),
                size,
            );
            if ret == size {
                Some(info.pti_resident_size / 1024)
            } else {
                None
            }
        };
        if rss.is_some() {
            return rss;
        }
    }
    #[cfg(target_os = "windows")]
    {
        // SAFETY: PROCESS_MEMORY_COUNTERS 与 Win32 定义布局一致，cb 填写结构体字节数。
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut counters: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok != 0 {
            return Some((counters.working_set_size / 1024) as u64);
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: getrusage 写入调用方提供的 rusage 结构，RUSAGE_SELF 恒定有效。
        unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) == 0 {
                let raw = usage.ru_maxrss.max(0) as u64;
                // macOS 的 ru_maxrss 单位为字节，Linux 为 KB。
                return Some(if cfg!(target_os = "macos") { raw / 1024 } else { raw });
            }
        }
    }
    None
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
        assert_eq!(
            parse_args(s(&[])),
            Ok(Command::Gui {
                scene: None,
                replay: None,
                record_replay: None,
            })
        );
        assert_eq!(
            parse_args(s(&["--scene", "scenes/alpha_100k.ron"])),
            Ok(Command::Gui {
                scene: Some(PathBuf::from("scenes/alpha_100k.ron")),
                replay: None,
                record_replay: None,
            })
        );
        assert_eq!(
            parse_args(s(&[
                "--scene",
                "scenes/alpha_100k.ron",
                "--replay",
                "in.ron",
                "--record-replay",
                "out.ron",
            ])),
            Ok(Command::Gui {
                scene: Some(PathBuf::from("scenes/alpha_100k.ron")),
                replay: Some(PathBuf::from("in.ron")),
                record_replay: Some(PathBuf::from("out.ron")),
            })
        );
        assert_eq!(parse_args(s(&["--anim-lab"])), Ok(Command::AnimLab));
        assert_eq!(
            parse_args(s(&["--command-lab"])),
            Ok(Command::Lab { report: None })
        );
        assert_eq!(
            parse_args(s(&["--command-lab", "--report", "lab.json"])),
            Ok(Command::Lab {
                report: Some(PathBuf::from("lab.json"))
            })
        );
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
                ..HeadlessArgs::default()
            })
        );
    }

    #[test]
    fn parses_replay_and_soak_arguments() {
        let cmd = parse_args(s(&[
            "--headless",
            "--scene",
            "s.ron",
            "--ticks",
            "20",
            "--replay",
            "in.ron",
            "--record-replay",
            "out.ron",
            "--expect-hash",
            "0xDEADBEEF",
            "--soak",
            "--sample-interval",
            "5",
        ]))
        .unwrap();
        assert_eq!(
            cmd,
            Command::Headless(HeadlessArgs {
                scene: PathBuf::from("s.ron"),
                ticks: 20,
                seed: None,
                report: None,
                replay: Some(PathBuf::from("in.ron")),
                record_replay: Some(PathBuf::from("out.ron")),
                expect_hash: Some(0xDEADBEEF),
                soak: true,
                sample_interval: 5,
            })
        );
    }

    #[test]
    fn reads_current_process_rss() {
        let rss = read_rss_kb();
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            assert!(rss.is_some_and(|kb| kb > 0), "rss={rss:?}");
        }
    }

    #[test]
    fn rejects_invalid_arguments() {
        assert!(parse_args(s(&["--ticks", "10"])).is_err());
        assert!(parse_args(s(&["--headless"])).is_err());
        assert!(parse_args(s(&["--headless", "--scene", "a.ron", "--ticks", "0"])).is_err());
        assert!(
            parse_args(s(&["--headless", "--scene", "a.ron", "--ticks", "abc"])).is_err()
        );
        assert!(parse_args(s(&["--headless", "--scene"])).is_err());
        assert!(parse_args(s(&["--headless", "--scene", "a.ron", "--bogus"])).is_err());
        assert!(parse_args(s(&["--headless", "--scene", "a.ron", "--expect-hash", "xyz"])).is_err());
        assert!(
            parse_args(s(&["--headless", "--scene", "a.ron", "--soak", "--sample-interval", "0"]))
                .is_err()
        );
        assert!(
            parse_args(s(&["--headless", "--scene", "a.ron", "--sample-interval", "5"])).is_err()
        );
        assert!(parse_args(s(&["--anim-lab", "--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--anim-lab", "--headless", "--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--command-lab", "--headless", "--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--command-lab", "--scene", "a.ron"])).is_err());
        assert!(parse_args(s(&["--command-lab", "--ticks", "10"])).is_err());
    }
}

//! 对局状态、场景初始化与模拟推进。

use std::collections::BTreeSet;

use bevy::prelude::*;

use craft_core::{TeamId, UnitId, Vec2};
use craft_game::scene::MORALE_COLLAPSE_ALIVE_RATIO;
use craft_game::terrain::{INITIAL_TERRAIN_VERSION, apply_terrain_patch};
use craft_game::{
    FormationConfig, OrderConfig, ReplayLog, SceneConfig, StanceConfig, VictoryConfig,
    load_scene, validate_scene,
};
use craft_nav::NavGrid;
use craft_sim::{
    AiStats, CampaignOrders, Formation, GroupRole, Order, ProjectileSnapshot, SimConfig, SimEvent,
    SimWorld, SquadId, Stance, TeamStats, UnitKind, UnitSnapshot, default_group_role,
};
use craft_voxel::{BlockRegistry, VoxelWorld, WorldGenConfig};

use crate::sim_worker::{SimWorker, StepOutput, WorkerOrder};

/// 仅保留仍存活的选区单位。
///
/// 前提：`units_snapshot` 按 `UnitId` 严格升序输出（按单位槽位遍历），且 `BTreeSet::retain`
/// 按 key 升序遍历选区。满足这两个前提时可用双指针线性合并完成过滤，
/// 避免对每个选中单位线性扫描全部单位（O(N×S)）。
fn retain_alive_selection(
    selection: &mut BTreeSet<UnitId>,
    units: &[UnitSnapshot],
) {
    debug_assert!(
        units.windows(2).all(|w| w[0].id < w[1].id),
        "retain_alive_selection 依赖 units 按 UnitId 严格升序"
    );
    let mut alive = units.iter().peekable();
    selection.retain(|id| {
        while let Some(u) = alive.peek() {
            match u.id.cmp(id) {
                std::cmp::Ordering::Less => {
                    alive.next();
                }
                std::cmp::Ordering::Equal => {
                    alive.next();
                    return true;
                }
                std::cmp::Ordering::Greater => return false,
            }
        }
        false
    });
}

pub const MAP_SIZE: usize = 192;
pub const WORLD_HEIGHT: usize = 48;
pub const PLAYER_TEAM: TeamId = TeamId(0);
pub const ENEMY_TEAM: TeamId = TeamId(1);

/// 允许同时在后台线程排队/计算的最大模拟步数：限制高速率 + 大场景时结果积压。
const MAX_IN_FLIGHT_STEPS: u32 = 4;

/// 快照到达间隔指数滑动平均：间隔变大时快速上调（减少后续冻结），
/// 变小时缓慢下调（避免单次抖动导致插值时长骤降）。
const ARRIVAL_INTERVAL_ATTACK: f32 = 0.65;
const ARRIVAL_INTERVAL_RELEASE: f32 = 0.2;
/// 到达间隔超过预期间隔该倍数时视为窗口拖动/系统卡顿，不纳入 EMA 估计。
const MAX_ARRIVAL_GAP_FACTOR: f32 = 2.0;
/// 同一帧内连续应用的多个结果到达间隔过小，不纳入估计。
const MIN_ARRIVAL_INTERVAL_FACTOR: f32 = 0.25;

/// 主线程缓冲的玩家选区指令：在下一个模拟步派发时提交 worker 并同步录制回放。
struct PendingOrder {
    team: u8,
    ids: Vec<UnitId>,
    order: Order,
    record_cfg: Option<OrderConfig>,
}

/// 启动时加载的 RON 场景与回放选项（缺省使用内嵌演示会战）。
#[derive(Resource, Default)]
pub struct StartupScene {
    pub scene: Option<std::path::PathBuf>,
    /// 启动时加载的回放日志路径。
    pub replay: Option<std::path::PathBuf>,
    /// 选区指令录制输出路径。
    pub record_replay: Option<std::path::PathBuf>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    Move,
    Attack,
    Charge,
    Retreat,
}

#[derive(Clone, Copy, Debug)]
pub struct CommandMarker {
    pub pos: Vec2,
    pub kind: MarkerKind,
    pub ttl: f32,
}

/// 爆炸视觉特效实例（视觉层，不参与模拟确定性哈希）。
#[derive(Clone, Copy, Debug)]
pub struct ExplosionFx {
    pub pos: Vec3,
    pub radius: f32,
    pub age: f32,
    pub life: f32,
    pub seed: u32,
}

/// 同时活跃的爆炸特效上限：超限丢弃最旧效果，保证极端规模下开销有界。
pub const MAX_EXPLOSION_FX: usize = 256;

/// 爆炸特效持续时间（秒）。
pub const EXPLOSION_FX_LIFE: f32 = 0.8;

#[derive(Resource)]
pub struct GameState {
    /// 渲染侧地形副本：只按 worker 回传的 `TerrainPatch` 更新，不自行计算开坑规则。
    pub world: VoxelWorld,
    /// 已应用的权威地形版本号（用于检测渲染副本与 worker 漂移）。
    pub terrain_version: u64,
    /// 后台模拟线程（持有 `SimWorld` 与权威地形/导航状态）。
    worker: SimWorker,
    pub units: Vec<UnitSnapshot>,
    /// 上一模拟 tick 的单位快照，用于相邻 tick 间渲染插值（消除固定步进卡顿）。
    pub prev_units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub selection: BTreeSet<UnitId>,
    /// 固定步长派发累加器（只负责决定何时派发下一模拟步）。
    pub accumulator: f32,
    /// 渲染插值时钟：距最近一次应用新快照的模拟时间（秒）。
    /// 与派发累加器解耦，避免后台模拟结果异步到达时插值相位前后跳动。
    pub interp_time: f32,
    /// 当前快照对的插值时长（秒，与 `interp_time` 同一时钟尺度）：
    /// 正常情况下为一个模拟 tick；后台模拟慢于实时（如低配 Windows 运行 10 万单位）时
    /// 按实际快照到达间隔延长，避免插值提前打满后冻结再跳变。
    pub interp_span: f32,
    /// 连续渲染时钟（秒，实时×倍速，暂停/对局结束停止推进）：
    /// 与 `interp_time` 使用同一时间基准测量快照到达间隔，避免帧卡顿截断时尺度不一致。
    render_clock: f32,
    /// 上一次应用后台快照时的 `render_clock` 值。
    last_snapshot_clock: Option<f32>,
    /// 最近快照到达间隔的指数滑动平均（秒，已换算到渲染插值时钟尺度）。
    arrival_interval: f32,
    pub paused: bool,
    pub speed: f32,
    pub winner: Option<TeamId>,
    /// 已确认完成的模拟步数。
    pub tick_count: u64,
    /// 下一个待派发模拟步的 tick 序号（含已派发未回收的步）。
    next_dispatch_tick: u64,
    /// 已派发但尚未回收结果的模拟步数。
    in_flight_steps: u32,
    /// 下一个模拟步派发时随步提交的玩家指令。
    pending_orders: Vec<PendingOrder>,
    /// 模拟步频（Hz，供 UI / 渲染插值使用）。
    tick_hz: u32,
    /// 随模拟步结果更新的缓存统计（避免主线程访问 worker）。
    cached_ai_stats: AiStats,
    cached_battle_groups: usize,
    cached_team_stats: Vec<(TeamId, TeamStats)>,
    pub last_sim_ms: f32,
    pub current_formation: Formation,
    pub current_stance: Stance,
    pub marker: Option<CommandMarker>,
    pub explosion_count: u32,
    pub death_count: u32,
    pub generation: u32,
    /// 活跃爆炸特效（仅渲染使用，按真实时间衰减）。
    pub explosion_fx: Vec<ExplosionFx>,
    /// 当前地图边长（格，支持不同尺寸场景）。
    pub map_size: usize,
    /// 当前地图最大高度（格）。
    pub world_height: usize,
    /// 场景显示名（HUD 展示）。
    pub scene_name: String,
    /// 当前对局阵营列表（胜负判定用）。
    teams: Vec<TeamId>,
    /// 胜负规则（歼灭或士气崩溃）。
    victory: VictoryConfig,
    /// 由 RON 场景构建时保留配置，用于按 R 重开同一场景。
    scene_cfg: Option<SceneConfig>,
    /// 回放源：按 tick 在模拟步开始前应用指令。
    replay_log: Option<ReplayLog>,
    /// 回放游标：已处理的日志条目下标。
    replay_cursor: usize,
    /// 录制中的回放日志与输出路径。
    record_log: Option<ReplayLog>,
    record_path: Option<std::path::PathBuf>,
}

impl GameState {
    fn build() -> Self {
        let cfg = WorldGenConfig {
            seed: 0xC0FFEE,
            size_x: MAP_SIZE,
            size_z: MAP_SIZE,
            max_height: WORLD_HEIGHT,
            base_height: 10.0,
            hill_amplitude: 3.0,
        };
        let mut world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        world.mark_all_dirty();
        let nav = build_nav_sized(&world, MAP_SIZE, MAP_SIZE, WORLD_HEIGHT);
        let mut sim = SimWorld::new(nav, SimConfig::default());
        spawn_armies(&mut sim);
        let mut units = Vec::new();
        crate::snapshot_projection::project_initial_snapshot(&sim, &mut units);
        let prev_units = units.clone();
        let tick_hz = sim.config().tick_hz.max(1);
        let cached_ai_stats = sim.ai_stats();
        let cached_battle_groups = sim.battle_groups().len();
        let cached_team_stats = sim.all_team_stats();
        let worker = SimWorker::spawn(sim, world.clone(), WORLD_HEIGHT);
        Self {
            world,
            terrain_version: INITIAL_TERRAIN_VERSION,
            worker,
            units,
            prev_units,
            projectiles: Vec::new(),
            selection: BTreeSet::new(),
            accumulator: 0.0,
            interp_time: 0.0,
            interp_span: 1.0 / tick_hz as f32,
            render_clock: 0.0,
            last_snapshot_clock: None,
            arrival_interval: 0.0,
            paused: false,
            speed: 1.0,
            winner: None,
            tick_count: 0,
            next_dispatch_tick: 0,
            in_flight_steps: 0,
            pending_orders: Vec::new(),
            tick_hz,
            cached_ai_stats,
            cached_battle_groups,
            cached_team_stats,
            last_sim_ms: 0.0,
            current_formation: Formation::Line,
            current_stance: Stance::Aggressive,
            marker: None,
            explosion_count: 0,
            death_count: 0,
            generation: 0,
            explosion_fx: Vec::new(),
            map_size: MAP_SIZE,
            world_height: WORLD_HEIGHT,
            scene_name: "内置演示会战".into(),
            teams: vec![PLAYER_TEAM, ENEMY_TEAM],
            victory: VictoryConfig::Annihilation,
            scene_cfg: None,
            replay_log: None,
            replay_cursor: 0,
            record_log: None,
            record_path: None,
        }
    }

    /// 由 RON 场景配置构建窗口对局（与无头 GameSession 共用同一套场景初始化语义）。
    pub fn from_scene_path(path: &std::path::Path) -> Result<Self, String> {
        let scene = load_scene(path).map_err(|e| e.to_string())?;
        validate_scene(&scene).map_err(|e| e.to_string())?;
        Self::from_scene(&scene)
    }

    pub fn from_scene(scene: &SceneConfig) -> Result<Self, String> {
        validate_scene(scene).map_err(|e| e.to_string())?;
        let map = &scene.map;
        let cfg = WorldGenConfig {
            seed: map.seed,
            size_x: map.size_x,
            size_z: map.size_z,
            max_height: map.max_height,
            base_height: map.base_height,
            hill_amplitude: map.hill_amplitude,
        };
        let mut world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        world.mark_all_dirty();
        let nav = build_nav_sized(&world, map.size_x, map.size_z, map.max_height);
        let sim_cfg = SimConfig {
            tick_hz: scene.tick_hz,
            l0_quota: scene.lod.l0_quota,
            l1_quota: scene.lod.l1_quota,
            ..SimConfig::default()
        };
        let mut sim = SimWorld::with_seed(nav, sim_cfg, scene.seed);
        let mut pending_groups: Vec<(TeamId, GroupRole, Vec<SquadId>)> = Vec::new();
        let mut order_weight: std::collections::BTreeMap<u8, (Vec2, f32)> =
            std::collections::BTreeMap::new();
        for dep in &scene.deployments {
            let team = TeamId(dep.team);
            let kind = dep.kind.to_sim();
            let formation = dep.formation.to_sim();
            let order = dep.order.to_sim();
            let mut squads = Vec::new();
            for iz in 0..dep.squads_z {
                for ix in 0..dep.squads_x {
                    let center = Vec2::new(
                        dep.origin.0 + ix as f32 * dep.stride.0,
                        dep.origin.1 + iz as f32 * dep.stride.1,
                    );
                    let squad =
                        sim.spawn_squad(kind, team, center, dep.count as usize, formation);
                    if dep.stance != craft_game::StanceConfig::default() {
                        sim.issue_squad_order(
                            squad,
                            Order::SetStance(dep.stance.to_sim()),
                        );
                    }
                    sim.issue_squad_order(squad, order.clone());
                    squads.push(squad);
                }
            }
            let ai_managed = matches!(
                dep.order,
                OrderConfig::AttackMove(..) | OrderConfig::Charge(..) | OrderConfig::Move(..)
            );
            if ai_managed {
                if let Some(target) = order_target(&dep.order) {
                    let weight = squads.len() as f32;
                    let entry = order_weight.entry(dep.team).or_insert((Vec2::ZERO, 0.0));
                    entry.0 += target * weight;
                    entry.1 += weight;
                }
                pending_groups.push((team, default_group_role(kind), squads));
            }
        }
        for team_cfg in &scene.teams {
            let team = TeamId(team_cfg.id);
            let advance = order_weight
                .get(&team_cfg.id)
                .filter(|(_, w)| *w > 0.0)
                .map(|(sum, w)| *sum / *w)
                .unwrap_or(Vec2::ZERO);
            sim.set_campaign_orders(team, CampaignOrders::advance(advance));
        }
        for (team, role, squads) in pending_groups {
            sim.create_battle_group(team, role, squads);
        }
        sim.assign_simulation_lod();
        // 预热共享流场，避免首帧出现计算尖峰。
        for dep in &scene.deployments {
            if let Some(target) = order_target(&dep.order) {
                sim.precompute_flow_at(target);
            }
        }
        let mut units = Vec::new();
        crate::snapshot_projection::project_initial_snapshot(&sim, &mut units);
        let prev_units = units.clone();
        let tick_hz = sim.config().tick_hz.max(1);
        let cached_ai_stats = sim.ai_stats();
        let cached_battle_groups = sim.battle_groups().len();
        let cached_team_stats = sim.all_team_stats();
        let worker = SimWorker::spawn(sim, world.clone(), map.max_height);
        let teams: Vec<TeamId> = scene.teams.iter().map(|t| TeamId(t.id)).collect();
        Ok(Self {
            world,
            terrain_version: INITIAL_TERRAIN_VERSION,
            worker,
            units,
            prev_units,
            projectiles: Vec::new(),
            selection: BTreeSet::new(),
            accumulator: 0.0,
            interp_time: 0.0,
            interp_span: 1.0 / tick_hz as f32,
            render_clock: 0.0,
            last_snapshot_clock: None,
            arrival_interval: 0.0,
            paused: false,
            speed: 1.0,
            winner: None,
            tick_count: 0,
            next_dispatch_tick: 0,
            in_flight_steps: 0,
            pending_orders: Vec::new(),
            tick_hz,
            cached_ai_stats,
            cached_battle_groups,
            cached_team_stats,
            last_sim_ms: 0.0,
            current_formation: Formation::Line,
            current_stance: Stance::Aggressive,
            marker: None,
            explosion_count: 0,
            death_count: 0,
            generation: 0,
            explosion_fx: Vec::new(),
            map_size: map.size_x.max(map.size_z),
            world_height: map.max_height,
            scene_name: scene.name.clone(),
            teams,
            victory: scene.victory.clone(),
            scene_cfg: Some(scene.clone()),
            replay_log: None,
            replay_cursor: 0,
            record_log: None,
            record_path: None,
        })
    }

    /// 生成一次爆炸特效；超上限时丢弃最旧效果。
    fn spawn_explosion_fx(&mut self, pos: Vec3, radius: f32) {
        if self.explosion_fx.len() >= MAX_EXPLOSION_FX {
            self.explosion_fx.swap_remove(0);
        }
        let seed = self
            .explosion_count
            .wrapping_mul(0x9E37_79B9)
            ^ pos.x.to_bits().rotate_left(7)
            ^ pos.z.to_bits().rotate_left(13)
            ^ pos.y.to_bits().rotate_left(19);
        self.explosion_fx.push(ExplosionFx {
            pos,
            radius,
            age: 0.0,
            life: EXPLOSION_FX_LIFE,
            seed,
        });
    }

    pub fn issue_to_selected(&mut self, order: Order, marker_kind: Option<MarkerKind>, pos: Option<Vec2>) {
        if self.selection.is_empty() {
            return;
        }
        let ids: Vec<UnitId> = self.selection.iter().copied().collect();
        let record_cfg = self.record_log.is_some().then(|| order_to_config(&order));
        self.pending_orders.push(PendingOrder {
            team: PLAYER_TEAM.0,
            ids,
            order,
            record_cfg,
        });
        if let (Some(kind), Some(pos)) = (marker_kind, pos) {
            self.marker = Some(CommandMarker {
                pos,
                kind,
                ttl: 1.2,
            });
        }
    }

    /// 加载回放日志：绑定场景时校验场景名/种子/摘要与指令范围；演示模式仅校验步频。
    pub fn load_replay(&mut self, path: &std::path::Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("无法读取回放日志 `{}`: {e}", path.display()))?;
        let log = ReplayLog::from_ron(&text)
            .map_err(|e| format!("回放日志 `{}` 无效: {e}", path.display()))?;
        match &self.scene_cfg {
            Some(scene) => log
                .validate(scene)
                .map_err(|e| format!("回放日志 `{}` 与场景不匹配: {e}", path.display()))?,
            None => {
                let hz = self.tick_hz;
                if log.tick_hz != hz {
                    return Err(format!(
                        "回放日志 `{}` 步频 {}Hz 与当前演示 {}Hz 不一致",
                        path.display(),
                        log.tick_hz,
                        hz
                    ));
                }
            }
        }
        self.replay_log = Some(log);
        self.replay_cursor = 0;
        Ok(())
    }

    /// 开始将选区指令录制为 RON 回放日志并写入指定路径。
    pub fn start_recording(&mut self, path: std::path::PathBuf) -> Result<(), String> {
        let log = match &self.scene_cfg {
            Some(scene) => ReplayLog::new(scene),
            None => ReplayLog::new_basic(self.scene_name.clone(), 0, self.tick_hz),
        };
        self.record_log = Some(log);
        self.record_path = Some(path);
        self.flush_recording()
    }

    /// 将录制中的回放日志写入文件（未录制时为空操作）。
    fn flush_recording(&mut self) -> Result<(), String> {
        let (Some(log), Some(path)) = (&self.record_log, &self.record_path) else {
            return Ok(());
        };
        let text = log
            .to_ron()
            .map_err(|e| format!("回放日志序列化失败: {e}"))?;
        std::fs::write(path, text)
            .map_err(|e| format!("无法写入回放日志 `{}`: {e}", path.display()))
    }

    pub fn tick_hz(&self) -> u32 {
        self.tick_hz
    }

    /// 渲染插值进度（0..=1）：基于当前快照对与插值时长归一化。
    pub fn interp_alpha(&self) -> f32 {
        let span = if self.interp_span.is_finite() && self.interp_span > 0.0 {
            self.interp_span
        } else {
            1.0 / self.tick_hz.max(1) as f32
        };
        (self.interp_time / span).clamp(0.0, 1.0)
    }

    /// 估计当前快照对的插值时长：取后台单步耗时与实测快照到达间隔（非对称 EMA）
    /// 的较大值（均按模拟倍速换算到插值时钟），并至少为一个模拟 tick。
    /// 到达间隔 `clock_dt` 与 `interp_time` 使用同一渲染时钟尺度，避免帧卡顿截断导致失配。
    fn update_interp_span(&mut self, elapsed_ms: f32, clock_dt: Option<f32>) {
        let tick_dt = 1.0 / self.tick_hz.max(1) as f32;
        let speed_scale = self.speed.max(0.0);
        let worker_span = (elapsed_ms.max(0.0) / 1000.0) * speed_scale;
        let expected = tick_dt.max(worker_span).max(self.arrival_interval);
        if let Some(dt) = clock_dt
            && dt.is_finite()
            && dt >= tick_dt * MIN_ARRIVAL_INTERVAL_FACTOR
            && dt <= expected * MAX_ARRIVAL_GAP_FACTOR
        {
            if self.arrival_interval > 0.0 {
                // 变慢时快速上调，减少后续快照在 EMA 追赶期间冻结；
                // 变快时缓慢下调，避免单次抖动导致插值时长骤降并产生跳变。
                let alpha = if dt > self.arrival_interval {
                    ARRIVAL_INTERVAL_ATTACK
                } else {
                    ARRIVAL_INTERVAL_RELEASE
                };
                self.arrival_interval += (dt - self.arrival_interval) * alpha;
            } else {
                self.arrival_interval = dt;
            }
        }
        let span = worker_span.max(self.arrival_interval);
        self.interp_span = if span.is_finite() {
            span.max(tick_dt)
        } else {
            tick_dt
        };
    }

    pub fn ai_stats(&self) -> AiStats {
        self.cached_ai_stats
    }

    pub fn battle_group_count(&self) -> usize {
        self.cached_battle_groups
    }

    pub fn team_stats(&self, team: TeamId) -> TeamStats {
        self.cached_team_stats
            .iter()
            .find(|(t, _)| *t == team)
            .map(|(_, stats)| *stats)
            .unwrap_or_default()
    }

    /// 是否还能向后台模拟线程派发新的一步。
    pub(crate) fn can_dispatch_step(&self) -> bool {
        self.in_flight_steps < MAX_IN_FLIGHT_STEPS
    }

    /// 将当前待派发 tick 的回放指令与玩家缓冲指令提交后台模拟线程（非阻塞）。
    pub(crate) fn dispatch_step(&mut self) -> bool {
        if !self.can_dispatch_step() {
            return false;
        }
        let tick = self.next_dispatch_tick;
        let mut orders: Vec<WorkerOrder> = Vec::new();
        let mut recorded = false;

        // 回放日志：收集落在当前 tick 的条目；整队指令交给 worker 在该 tick 执行前按存活单位展开。
        if self.replay_log.is_some() {
            loop {
                let entry = {
                    let Some(log) = &self.replay_log else {
                        break;
                    };
                    match log.entries.get(self.replay_cursor) {
                        Some(e) if e.tick <= tick => e.clone(),
                        _ => break,
                    }
                };
                self.replay_cursor += 1;
                if entry.tick != tick {
                    continue;
                }
                orders.push(WorkerOrder {
                    team: entry.team,
                    whole_team: entry.unit_ids.is_empty(),
                    unit_ids: entry.unit_ids.clone(),
                    order: entry.order.to_sim(),
                });
                if let Some(log) = &mut self.record_log {
                    log.record_units(entry.tick, entry.team, entry.order, entry.unit_ids);
                    recorded = true;
                }
            }
        }

        // 玩家缓冲区指令：随下一个模拟步提交，并按该步 tick 写入录制日志。
        for pending in std::mem::take(&mut self.pending_orders) {
            if let Some(cfg) = pending.record_cfg
                && let Some(log) = &mut self.record_log
            {
                let unit_ids: Vec<u32> = pending.ids.iter().map(|id| id.0).collect();
                log.record_units(tick, pending.team, cfg, unit_ids);
                recorded = true;
            }
            let unit_ids: Vec<u32> = pending.ids.iter().map(|id| id.0).collect();
            orders.push(WorkerOrder {
                team: pending.team,
                whole_team: false,
                unit_ids,
                order: pending.order,
            });
        }
        if recorded
            && let Err(e) = self.flush_recording()
        {
            eprintln!("错误: {e}");
        }

        if !self.worker.send_step(orders) {
            return false;
        }
        self.next_dispatch_tick += 1;
        self.in_flight_steps += 1;
        true
    }

    fn apply_step_output(&mut self, out: StepOutput) {
        let StepOutput {
            tick_count,
            units: new_units,
            projectiles: new_projectiles,
            events,
            terrain_patch,
            terrain_version,
            team_stats,
            ai_stats,
            battle_groups,
            elapsed_ms,
        } = out;
        self.in_flight_steps = self.in_flight_steps.saturating_sub(1);
        self.last_sim_ms = elapsed_ms;
        self.tick_count = tick_count;
        self.cached_ai_stats = ai_stats;
        self.cached_battle_groups = battle_groups;
        self.cached_team_stats = team_stats;
        for ev in &events {
            match ev {
                SimEvent::Explosion { pos, radius } => {
                    self.explosion_count += 1;
                    self.spawn_explosion_fx(*pos, *radius);
                }
                SimEvent::UnitDied { .. } => {
                    self.death_count += 1;
                }
                SimEvent::Impact { .. } | SimEvent::Shot { .. } => {}
            }
        }
        // 地形唯一权威在 worker：主线程只按补丁移除方块并校验版本/内容一致。
        if let Some(patch) = terrain_patch {
            if patch.version != self.terrain_version + 1 {
                eprintln!(
                    "警告: 地形补丁版本不连续（期望 {}，收到 {}）",
                    self.terrain_version + 1,
                    patch.version
                );
            }
            let applied = apply_terrain_patch(&mut self.world, &patch);
            if applied != patch.removed_blocks.len() {
                eprintln!(
                    "警告: 主线程地形副本与权威补丁不一致（补丁 {} 块，实际移除 {} 块）",
                    patch.removed_blocks.len(),
                    applied
                );
            }
            if self.world.solid_count() != patch.solid_count {
                eprintln!(
                    "警告: 主线程地形实心块数 {} 与权威 {} 不一致",
                    self.world.solid_count(),
                    patch.solid_count
                );
            }
            self.terrain_version = patch.version;
        }
        if terrain_version != self.terrain_version {
            eprintln!(
                "警告: 地形版本漂移（权威 {}，主线程 {}）",
                terrain_version, self.terrain_version
            );
        }
        if self.winner.is_none() {
            self.update_victory();
        }
        // 旧快照转为 prev_units，供渲染插值使用；最旧的一份 prev_units 与旧投射物/事件
        // 缓冲归还后台线程复用，避免每 tick 重新分配整块 Vec。
        let old_units = std::mem::replace(&mut self.units, new_units);
        let recycled_units = std::mem::replace(&mut self.prev_units, old_units);
        let recycled_projectiles = std::mem::replace(&mut self.projectiles, new_projectiles);
        let tick_dt = 1.0 / self.tick_hz.max(1) as f32;
        let clock_dt = self.last_snapshot_clock.map(|t| self.render_clock - t);
        self.last_snapshot_clock = Some(self.render_clock);
        // 同时参考单步耗时与实测到达间隔：后台慢于 32Hz 或存在调度抖动时
        // 将插值拉长到真实间隔，保证画面匀速推进而非冻结后跳变。
        self.update_interp_span(elapsed_ms, clock_dt);
        self.interp_time = if self.winner.is_some() {
            // 对局结束后不再推进插值，直接展示最终快照。
            self.interp_span = tick_dt;
            tick_dt
        } else {
            0.0
        };
        retain_alive_selection(&mut self.selection, &self.units);
        self.worker
            .recycle(recycled_units, recycled_projectiles, events);
    }

    /// 回收所有已完成的模拟步结果（非阻塞）。
    pub(crate) fn poll_worker_results(&mut self) {
        while let Some(out) = self.worker.try_recv() {
            self.apply_step_output(out);
        }
    }

    /// 阻塞等待并应用一个模拟步结果（同步测试路径使用）。
    #[allow(dead_code)]
    fn wait_worker_step(&mut self) {
        if let Some(out) = self.worker.recv() {
            self.apply_step_output(out);
        }
    }

    /// 推进一个固定模拟步（测试/同步调用路径）；GUI 主循环使用异步派发 + 轮询。
    #[allow(dead_code)]
    pub fn step_tick(&mut self) {
        self.poll_worker_results();
        if !self.dispatch_step() {
            return;
        }
        self.wait_worker_step();
    }

    /// 按当前胜负规则更新 winner（歼灭 / 士气崩溃）。
    fn update_victory(&mut self) {
        match self.victory {
            VictoryConfig::Annihilation => {
                let alive_teams: Vec<TeamId> = self
                    .teams
                    .iter()
                    .copied()
                    .filter(|t| self.team_stats(*t).alive > 0)
                    .collect();
                if alive_teams.is_empty() {
                    self.winner = self.teams.first().copied();
                } else if alive_teams.len() == 1 {
                    self.winner = Some(alive_teams[0]);
                }
            }
            VictoryConfig::MoraleCollapse => {
                let mut standing: Vec<TeamId> = Vec::new();
                let mut surviving: Vec<TeamId> = Vec::new();
                let mut best: Option<(TeamId, f32)> = None;
                for &team in &self.teams {
                    let stats = self.team_stats(team);
                    if stats.alive == 0 {
                        continue;
                    }
                    surviving.push(team);
                    let ratio = if stats.initial == 0 {
                        0.0
                    } else {
                        stats.alive as f32 / stats.initial as f32
                    };
                    if ratio > MORALE_COLLAPSE_ALIVE_RATIO {
                        standing.push(team);
                    }
                    if best.is_none_or(|(_, r)| ratio > r) {
                        best = Some((team, ratio));
                    }
                }
                if standing.len() == 1 {
                    self.winner = Some(standing[0]);
                } else if standing.is_empty() {
                    self.winner = match surviving.as_slice() {
                        [] => self.teams.first().copied(),
                        [only] => Some(*only),
                        _ => best.map(|(team, _)| team),
                    };
                }
            }
        }
    }
}

fn order_target(order: &OrderConfig) -> Option<Vec2> {
    match order {
        OrderConfig::Move(x, z)
        | OrderConfig::AttackMove(x, z)
        | OrderConfig::Charge(x, z)
        | OrderConfig::Retreat(x, z) => Some(Vec2::new(*x, *z)),
        _ => None,
    }
}

/// 模拟指令 → 可序列化回放指令（GUI 选区录制用）。
fn order_to_config(order: &Order) -> OrderConfig {
    match order {
        Order::Move { target } => OrderConfig::Move(target.x, target.y),
        Order::AttackMove { target } => OrderConfig::AttackMove(target.x, target.y),
        Order::AttackTarget { target } => OrderConfig::AttackTarget(target.0),
        Order::Charge { target } => OrderConfig::Charge(target.x, target.y),
        Order::Retreat { target } => OrderConfig::Retreat(target.x, target.y),
        Order::Hold => OrderConfig::Hold,
        Order::Stop => OrderConfig::Stop,
        Order::SetFormation(formation) => OrderConfig::SetFormation(match formation {
            Formation::Line => FormationConfig::Line,
            Formation::Column => FormationConfig::Column,
            Formation::Square => FormationConfig::Square,
            Formation::Wedge => FormationConfig::Wedge,
            Formation::Loose => FormationConfig::Loose,
        }),
        Order::SetStance(stance) => OrderConfig::SetStance(match stance {
            Stance::Aggressive => StanceConfig::Aggressive,
            Stance::Defensive => StanceConfig::Defensive,
            Stance::HoldFire => StanceConfig::HoldFire,
        }),
    }
}

fn build_nav_sized(
    world: &VoxelWorld,
    size_x: usize,
    size_z: usize,
    max_height: usize,
) -> NavGrid {
    let heights = world.nav_heights(0, 0, size_x, size_z, 1, max_height as i32);
    // 与 craft-game 场景导航保持一致：允许跨越 ≤ 3 格高差，弹坑不割裂为孤立区域。
    NavGrid::from_surface_heights(size_x, size_z, 1.0, Vec2::ZERO, 3.0, heights)
}

/// 在战场两侧生成蓝方（玩家）与红方（AI）军队，并下达分路进攻指令使演示对局自动进行。
fn spawn_armies(sim: &mut SimWorld) {
    struct SquadSpec {
        kind: UnitKind,
        team: TeamId,
        center: Vec2,
        count: usize,
        formation: Formation,
        goal: Vec2,
    }

    let mut specs = Vec::new();
    // 以战场中线 z=96 镜像布阵：每方约 2368 人（双方合计约 4700 单位），
    // 保留剑士主力方阵、弓手/抛射弓手散兵线、两翼骑兵与后方炮兵的标准会战结构。
    let mirror_z = |z: f32| MAP_SIZE as f32 - z;

    // 剑士：10 列 × 4 排近战方阵，每队 48 人（每方 1920）。
    for col in 0..10 {
        let x = 24.0 + col as f32 * 16.0;
        for row in 0..4 {
            let z = 58.0 + row as f32 * 8.0;
            specs.push(SquadSpec {
                kind: UnitKind::Swordsman,
                team: PLAYER_TEAM,
                center: Vec2::new(x, z),
                count: 48,
                formation: Formation::Square,
                goal: Vec2::new(x, mirror_z(z)),
            });
            specs.push(SquadSpec {
                kind: UnitKind::Swordsman,
                team: ENEMY_TEAM,
                center: Vec2::new(x, mirror_z(z)),
                count: 48,
                formation: Formation::Square,
                goal: Vec2::new(x, z),
            });
        }
    }

    // 长矛兵（叉）：前排反骑兵屏障，每方 4 队 × 32 人，挡在剑士方阵前方。
    for x in [32.0, 64.0, 128.0, 160.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Spearman,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 54.0),
            count: 32,
            formation: Formation::Square,
            goal: Vec2::new(x, mirror_z(54.0)),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Spearman,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(54.0)),
            count: 32,
            formation: Formation::Square,
            goal: Vec2::new(x, 54.0),
        });
    }

    // 弓手：5 个纵深散兵队，每队 48 人（每方 240），位于步兵线后方提供火力。
    for x in [32.0, 64.0, 96.0, 128.0, 160.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Archer,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 47.0),
            count: 48,
            formation: Formation::Loose,
            goal: Vec2::new(x, 108.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Archer,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(47.0)),
            count: 48,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(108.0)),
        });
    }

    // 抛射弓手：4 个高抛吊射队，每队 32 人（每方 128），部署在弓手后方越顶支援。
    for x in [44.0, 78.0, 114.0, 148.0] {
        specs.push(SquadSpec {
            kind: UnitKind::HighArcArcher,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 40.0),
            count: 32,
            formation: Formation::Loose,
            goal: Vec2::new(x, 104.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::HighArcArcher,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(40.0)),
            count: 32,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(104.0)),
        });
    }

    // 骑兵：两翼各 32 骑（每方 64），负责侧翼包抄。
    for (x, gx) in [(18.0, 26.0), (174.0, 166.0)] {
        specs.push(SquadSpec {
            kind: UnitKind::Cavalry,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 84.0),
            count: 32,
            formation: Formation::Wedge,
            goal: Vec2::new(gx, 114.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Cavalry,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(84.0)),
            count: 32,
            formation: Formation::Wedge,
            goal: Vec2::new(gx, mirror_z(114.0)),
        });
    }

    // 炮兵：4 个炮兵队，每队 4 门（每方 16），布置在最后方。
    for x in [48.0, 80.0, 112.0, 144.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Cannon,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 32.0),
            count: 4,
            formation: Formation::Column,
            goal: Vec2::new(x, 94.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Cannon,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(32.0)),
            count: 4,
            formation: Formation::Column,
            goal: Vec2::new(x, mirror_z(94.0)),
        });
    }

    // 按兵种/列与后排划分战斗群，保留各列推进车道并演示预备队：
    // 剑士第 0 排（最后方）为预备队，其余按列为主攻群；弓手/抛射弓手/炮兵按列编为火力支援群；
    // 骑兵按翼编为包抄群。
    struct DemoUnit {
        squad: SquadId,
        kind: UnitKind,
        team: TeamId,
        x: f32,
        reserve: bool,
        goal: Vec2,
    }
    let mut spawned = Vec::with_capacity(specs.len());
    for spec in specs {
        let squad = sim.spawn_squad(spec.kind, spec.team, spec.center, spec.count, spec.formation);
        // 保留既有初始目标；随后编组时由战斗群接管。
        sim.issue_squad_order(
            squad,
            Order::AttackMove {
                target: spec.goal,
            },
        );
        let back_row_z = if spec.team == PLAYER_TEAM { 58.0 } else { mirror_z(58.0) };
        let reserve = spec.kind == UnitKind::Swordsman
            && (spec.center.y - back_row_z).abs() < 0.5;
        spawned.push(DemoUnit {
            squad,
            kind: spec.kind,
            team: spec.team,
            x: spec.center.x,
            reserve,
            goal: spec.goal,
        });
    }
    // 阵营推进目标：各小队初始目标加权平均。
    for (team_id, fallback) in [(0u8, Vec2::new(96.0, 108.0)), (1u8, Vec2::new(96.0, 84.0))] {
        let team = TeamId(team_id);
        let mut sum = Vec2::ZERO;
        let mut count = 0.0f32;
        for u in &spawned {
            if u.team == team && !u.reserve {
                sum += u.goal;
                count += 1.0;
            }
        }
        let advance = if count > 0.0 { sum / count } else { fallback };
        sim.set_campaign_orders(team, CampaignOrders::advance(advance));
    }
    // 分组键：(阵营, 角色编号, 列坐标, 是否预备队)。
    let kind_tag = |k: UnitKind| -> u8 {
        match k {
            UnitKind::Swordsman => 0,
            UnitKind::Archer => 1,
            UnitKind::Cavalry => 2,
            UnitKind::Cannon => 3,
            UnitKind::HighArcArcher => 4,
            UnitKind::Spearman => 5,
        }
    };
    let mut groups: std::collections::BTreeMap<(u8, u8, i32, bool), (TeamId, GroupRole, Vec<SquadId>)> =
        std::collections::BTreeMap::new();
    for u in spawned {
        let (role, x_key) = if u.reserve {
            (GroupRole::Reserve, 0i32)
        } else {
            (default_group_role(u.kind), (u.x * 10.0).round() as i32)
        };
        let key = (u.team.0, kind_tag(u.kind), x_key, u.reserve);
        groups
            .entry(key)
            .or_insert((u.team, role, Vec::new()))
            .2
            .push(u.squad);
    }
    for (_, (team, role, squads)) in groups {
        sim.create_battle_group(team, role, squads);
    }
}

pub fn setup_battle(mut commands: Commands, startup: Res<StartupScene>) {
    let mut state = match &startup.scene {
        Some(path) => match GameState::from_scene_path(path) {
            Ok(state) => state,
            Err(e) => {
                eprintln!("错误: 加载场景 `{}` 失败: {e}", path.display());
                std::process::exit(1);
            }
        },
        None => GameState::build(),
    };
    if let Some(path) = &startup.replay
        && let Err(e) = state.load_replay(path)
    {
        eprintln!("错误: {e}");
        std::process::exit(1);
    }
    if let Some(path) = &startup.record_replay
        && let Err(e) = state.start_recording(path.clone())
    {
        eprintln!("错误: {e}");
        std::process::exit(1);
    }
    commands.insert_resource(state);
}

pub fn advance_simulation(time: Res<Time>, mut game: ResMut<GameState>) {
    let real_dt = time.delta_secs().min(0.1);
    // 爆炸特效按真实时间推进（不依赖固定模拟步），暂停/结束后仍自然消散。
    for fx in &mut game.explosion_fx {
        fx.age += real_dt;
    }
    game.explosion_fx
        .retain(|fx| fx.age < fx.life && fx.life > 0.0);
    if let Some(marker) = &mut game.marker {
        marker.ttl -= real_dt;
        if marker.ttl <= 0.0 {
            game.marker = None;
        }
    }
    if game.paused {
        // 暂停期间不估计快照到达间隔，避免恢复后首步插值时长被暂停时长拉长。
        game.last_snapshot_clock = None;
    }

    // 先按真实时间推进“最近快照”的插值进度，再回收后台已完成模拟步的结果；
    // 新结果应用时会把 interp_time 重置为 0，从本帧开始重新插值，不产生相位跳动。
    // 连续渲染时钟与 interp_time 使用同一截断后的时间步长，保证到达间隔测量尺度一致。
    if !game.paused && game.winner.is_none() {
        let advance = real_dt * game.speed;
        game.interp_time += advance;
        game.render_clock += advance;
    }
    game.poll_worker_results();
    if !game.paused && game.winner.is_none() {
        let state = &mut *game;
        let tick_dt = 1.0 / state.tick_hz().max(1) as f32;
        state.accumulator += real_dt * state.speed;
        let max_steps = 12;
        let mut steps = 0u32;
        while state.accumulator >= tick_dt
            && steps < max_steps
            && state.winner.is_none()
            && state.can_dispatch_step()
        {
            if !state.dispatch_step() {
                break;
            }
            state.accumulator -= tick_dt;
            steps += 1;
        }
        if state.accumulator > tick_dt * 4.0 {
            state.accumulator = tick_dt * 4.0;
        }
        state.poll_worker_results();
    }
}

pub fn restart_battle(game: &mut GameState) {
    let generation = game.generation.wrapping_add(1);
    let mut fresh = match &game.scene_cfg {
        Some(scene) => match GameState::from_scene(scene) {
            Ok(state) => state,
            Err(_) => GameState::build(),
        },
        None => GameState::build(),
    };
    fresh.generation = generation;
    // 重开时保留回放源从头应用；录制日志按同一输出路径重置，避免 tick 回退后序列非法。
    fresh.replay_log = game.replay_log.take();
    fresh.replay_cursor = 0;
    if let Some(path) = game.record_path.take() {
        fresh.record_log = Some(match &fresh.scene_cfg {
            Some(scene) => ReplayLog::new(scene),
            None => ReplayLog::new_basic(fresh.scene_name.clone(), 0, fresh.tick_hz()),
        });
        fresh.record_path = Some(path);
        if let Err(e) = fresh.flush_recording() {
            eprintln!("错误: {e}");
        }
    }
    *game = fresh;
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(game.map_size, 64);
        assert_eq!(game.world_height, 24);
        assert_eq!(game.scene_name, "小场景测试");
        assert_eq!(game.units.len(), 8);
        game.step_tick();
        assert_eq!(game.tick_count, 1);
        assert_eq!(game.units.len(), 8);
        restart_battle(&mut game);
        assert_eq!(game.map_size, 64);
        assert_eq!(game.tick_count, 0);
        assert_eq!(game.units.len(), 8);
        assert_eq!(game.generation, 1);
        assert!(GameState::from_scene_path(std::path::Path::new("/nonexistent.ron")).is_err());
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
            build_nav_sized(&authoritative, 64, 64, 24),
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
}

//! 对局状态、场景初始化与模拟推进。

use std::collections::{BTreeSet, VecDeque};

use bevy::prelude::*;

use craft_core::{TeamId, UnitId, Vec2, Vec3};
use craft_game::session::build_scene;
use craft_game::step::{SessionEventCounts, classify_event};
use craft_game::terrain::{INITIAL_TERRAIN_VERSION, apply_terrain_patch};
use craft_game::{
    DEMO_SCENE_NAME, OrderConfig, ReplayLog, SceneConfig, SceneSetup, VictoryConfig,
    build_demo_scene, load_scene, order_to_config,
};
use craft_sim::{
    AiStats, Formation, Order, ProjectileSnapshot, SimEvent, Stance, TeamStats, UnitKind,
};
use craft_voxel::VoxelWorld;

use crate::presentation::UnitSnapshot;
use crate::sim_worker::{SimWorker, StepOutput, WorkerOrder};
use crate::visual_arrows::{VisualArrow, VisualArrowStore};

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

/// GUI 模拟后端选择：默认 v1 主线；通过 `CRAFT_SIM_BACKEND=ecs-v3` 启用 ECS v3。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimBackend {
    V1,
    EcsV3,
}

impl SimBackend {
    pub fn from_env() -> Self {
        match std::env::var("CRAFT_SIM_BACKEND")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "ecs" | "ecs-v3" | "ecs_v3" | "v3" => Self::EcsV3,
            _ => Self::V1,
        }
    }
}

pub const MAP_SIZE: usize = craft_game::DEMO_MAP_SIZE;
pub const PLAYER_TEAM: TeamId = craft_game::DEMO_PLAYER_TEAM;
pub const ENEMY_TEAM: TeamId = craft_game::DEMO_ENEMY_TEAM;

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

/// 阵亡单位尸体动画实例（纯表现层，不参与模拟确定性）。
#[derive(Clone, Copy, Debug)]
pub struct DeathFx {
    /// 单调递增序号，用于 CPU 回退路径稳定复用实体。
    pub key: u64,
    pub team: TeamId,
    pub kind: UnitKind,
    /// 阵亡位置（脚底世界坐标，来自权威事件）。
    pub pos: Vec3,
    /// 阵亡前最后朝向弧度。
    pub yaw: f32,
    /// 已播放时间（秒，按真实时间推进）。
    pub age: f32,
    pub life: f32,
    /// 确定性种子：决定倒地朝向与轻微差异，不影响模拟。
    pub seed: u32,
}

/// 死亡动画总时长（秒）：受击后仰 → 失力倒地 → 落地回弹 → 沉入地面。
pub const DEATH_FX_LIFE: f32 = 1.15;
/// 同时播放的死亡动画上限：超限丢弃最早触发者，保证极端伤亡下开销有界。
pub const MAX_DEATH_FX: usize = 1024;

/// 收集当前快照中灼烧单位（保持 UnitId 顺序；上限与 `fire_fx` GPU 元数据上限一致）。
pub(crate) fn collect_burning_units(units: &[UnitSnapshot]) -> Vec<UnitSnapshot> {
    let mut dst = Vec::new();
    refresh_burning_units(&mut dst, units);
    dst
}

fn refresh_burning_units(dst: &mut Vec<UnitSnapshot>, units: &[UnitSnapshot]) {
    dst.clear();
    for unit in units {
        if unit.burn_ratio > 0.0 {
            dst.push(*unit);
            if dst.len() >= crate::render::fire_fx::MAX_BURN_SPRITES {
                break;
            }
        }
    }
}

fn death_seed(id: UnitId, team: TeamId, pos: Vec3) -> u32 {
    let mut h = id.0.wrapping_mul(0x9E37_79B9);
    h ^= u32::from(team.0).wrapping_mul(0x85EB_CA6B);
    h ^= pos.x.to_bits().rotate_left(7) ^ pos.z.to_bits().rotate_left(17);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^ (h >> 16)
}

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
    /// 当前快照中的灼烧单位子集（仅在应用新模拟快照时更新，避免每帧扫描全部单位）。
    pub burning_units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    /// ECS v3 普通箭矢视觉描述（解析弹道由渲染层/GPU 展开；v1 为空）。
    pub visual_arrows: VisualArrowStore,
    /// 当前活跃地面火场（来自权威快照，仅渲染表现使用）。
    pub fire_patches: Vec<craft_sim::FirePatchSnapshot>,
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
    /// 活跃爆炸特效（仅渲染使用，按真实时间衰减；VecDeque 保持时间顺序并 O(1) 淘汰最旧项）。
    pub explosion_fx: VecDeque<ExplosionFx>,
    /// 活跃阵亡动画（仅渲染使用，按真实时间推进，最多 `MAX_DEATH_FX` 个；VecDeque 避免批量平移）。
    pub death_fx: VecDeque<DeathFx>,
    /// 下一条阵亡动画的稳定序号。
    next_death_fx_key: u64,
    /// 当前地图 X 边长（格，支持不同尺寸/非正方形场景）。
    pub map_size_x: usize,
    /// 当前地图 Z 边长（格）。
    pub map_size_z: usize,
    /// 当前地图最大高度（格）。
    pub world_height: usize,
    /// 场景显示名（HUD 展示）。
    pub scene_name: String,
    /// 当前 GUI 模拟后端（v1 主线或 ECS v3 opt-in）。
    pub backend: SimBackend,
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
        if SimBackend::from_env() == SimBackend::EcsV3 {
            eprintln!("[sim] CRAFT_SIM_BACKEND=ecs-v3 当前需通过 --scene 指定 RON 场景；内置演示回退 v1");
        }
        Self::build_demo_v1()
    }

    fn build_demo_v1() -> Self {
        Self::from_setup(
            build_demo_scene(),
            MAP_SIZE,
            MAP_SIZE,
            DEMO_SCENE_NAME.to_string(),
            VictoryConfig::Annihilation,
            None,
        )
    }

    /// 由 RON 场景配置构建窗口对局（与无头 GameSession 共用同一套场景初始化语义）。
    pub fn from_scene_path(path: &std::path::Path) -> Result<Self, String> {
        let scene = load_scene(path).map_err(|e| e.to_string())?;
        Self::from_scene(&scene)
    }

    pub fn from_scene(scene: &SceneConfig) -> Result<Self, String> {
        Self::from_scene_with_backend(scene, SimBackend::from_env())
    }

    pub(crate) fn from_scene_with_backend(
        scene: &SceneConfig,
        backend: SimBackend,
    ) -> Result<Self, String> {
        match backend {
            SimBackend::V1 => Self::from_scene_v1(scene),
            SimBackend::EcsV3 => Self::from_scene_ecs(scene),
        }
    }

    fn from_scene_v1(scene: &SceneConfig) -> Result<Self, String> {
        let setup = build_scene(scene).map_err(|e| e.to_string())?;
        Ok(Self::from_setup(
            setup,
            scene.map.size_x,
            scene.map.size_z,
            scene.name.clone(),
            scene.victory.clone(),
            Some(scene.clone()),
        ))
    }

    fn from_scene_ecs(scene: &SceneConfig) -> Result<Self, String> {
        let ecs_scene = crate::ecs_sim::scene_to_ecs(scene);
        let teams: Vec<TeamId> = scene.teams.iter().map(|t| TeamId(t.id)).collect();
        let (worker, init) = SimWorker::spawn_ecs(ecs_scene, scene.victory.clone(), teams);
        let crate::ecs_sim::EcsInitData {
            world,
            units,
            tick_hz,
            team_stats,
            ai_stats,
            battle_groups,
        } = init;
        let prev_units = units.clone();
        let burning_units = collect_burning_units(&units);
        Ok(Self {
            world,
            terrain_version: INITIAL_TERRAIN_VERSION,
            worker,
            units,
            prev_units,
            burning_units,
            projectiles: Vec::new(),
            visual_arrows: VisualArrowStore::default(),
            fire_patches: Vec::new(),
            selection: BTreeSet::new(),
            accumulator: 0.0,
            interp_time: 0.0,
            interp_span: 1.0 / tick_hz.max(1) as f32,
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
            cached_ai_stats: ai_stats,
            cached_battle_groups: battle_groups,
            cached_team_stats: team_stats,
            last_sim_ms: 0.0,
            current_formation: Formation::Line,
            current_stance: Stance::Aggressive,
            marker: None,
            explosion_count: 0,
            death_count: 0,
            generation: 0,
            explosion_fx: VecDeque::new(),
            death_fx: VecDeque::new(),
            next_death_fx_key: 0,
            map_size_x: scene.map.size_x,
            map_size_z: scene.map.size_z,
            world_height: scene.map.max_height,
            scene_name: scene.name.clone(),
            backend: SimBackend::EcsV3,
            scene_cfg: Some(scene.clone()),
            replay_log: None,
            replay_cursor: 0,
            record_log: None,
            record_path: None,
        })
    }

    /// 由场景构建产物创建窗口对局（内置演示与 RON 场景共用）。
    fn from_setup(
        setup: SceneSetup,
        map_size_x: usize,
        map_size_z: usize,
        scene_name: String,
        victory: VictoryConfig,
        scene_cfg: Option<SceneConfig>,
    ) -> Self {
        let SceneSetup {
            world,
            sim,
            world_height,
            teams,
        } = setup;
        let mut units = Vec::new();
        crate::snapshot_projection::project_initial_snapshot(&sim, &mut units);
        let prev_units = units.clone();
        let burning_units = collect_burning_units(&units);
        let tick_hz = sim.config().tick_hz.max(1);
        let cached_ai_stats = sim.ai_stats();
        let cached_battle_groups = sim.battle_groups().len();
        let cached_team_stats = sim.all_team_stats();
        let worker = SimWorker::spawn(
            sim,
            world.clone(),
            world_height,
            victory.clone(),
            teams.clone(),
        );
        Self {
            world,
            terrain_version: INITIAL_TERRAIN_VERSION,
            worker,
            units,
            prev_units,
            burning_units,
            projectiles: Vec::new(),
            visual_arrows: VisualArrowStore::default(),
            fire_patches: Vec::new(),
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
            explosion_fx: VecDeque::new(),
            death_fx: VecDeque::new(),
            next_death_fx_key: 0,
            map_size_x,
            map_size_z,
            world_height,
            scene_name,
            backend: SimBackend::V1,
            scene_cfg,
            replay_log: None,
            replay_cursor: 0,
            record_log: None,
            record_path: None,
        }
    }

    /// 生成一次爆炸特效；超上限时丢弃最旧效果。
    fn spawn_explosion_fx(&mut self, pos: Vec3, radius: f32) {
        if self.explosion_fx.len() >= MAX_EXPLOSION_FX {
            self.explosion_fx.pop_front();
        }
        let seed = self
            .explosion_count
            .wrapping_mul(0x9E37_79B9)
            ^ pos.x.to_bits().rotate_left(7)
            ^ pos.z.to_bits().rotate_left(13)
            ^ pos.y.to_bits().rotate_left(19);
        self.explosion_fx.push_back(ExplosionFx {
            pos,
            radius,
            age: 0.0,
            life: EXPLOSION_FX_LIFE,
            seed,
        });
    }

    /// 在权威 `UnitDied` 事件到达时生成尸体动画；朝向取自上一步仍存活的快照，
    /// 位置使用事件携带的最终权威坐标，保证与上一步画面连续衔接。
    fn spawn_death_fx(&mut self, id: UnitId, team: TeamId, kind: UnitKind, pos: Vec3) {
        let yaw = self
            .units
            .binary_search_by_key(&id.0, |u| u.id.0)
            .ok()
            .and_then(|idx| self.units.get(idx))
            .map(|u| u.yaw)
            .filter(|yaw| yaw.is_finite())
            .unwrap_or(0.0);
        self.next_death_fx_key = self.next_death_fx_key.wrapping_add(1);
        self.death_fx.push_back(DeathFx {
            key: self.next_death_fx_key,
            team,
            kind,
            pos,
            yaw,
            age: 0.0,
            life: DEATH_FX_LIFE,
            seed: death_seed(id, team, pos),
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
            arrow_fx: new_arrow_fx,
            fire_patches: new_fire_patches,
            events,
            terrain_patch,
            terrain_version,
            team_stats,
            ai_stats,
            battle_groups,
            winner,
            elapsed_ms,
        } = out;
        self.in_flight_steps = self.in_flight_steps.saturating_sub(1);
        self.last_sim_ms = elapsed_ms;
        self.tick_count = tick_count;
        self.visual_arrows.expire_through(tick_count);
        for fx in &new_arrow_fx {
            if fx.flight_ticks > 0
                && fx.flight_time.is_finite()
                && fx.flight_time > 0.0
                && fx.origin.is_finite()
                && fx.velocity.is_finite()
            {
                self.visual_arrows.insert(
                    tick_count.saturating_add(u64::from(fx.flight_ticks)),
                    VisualArrow {
                        kind: fx.kind,
                        origin: fx.origin,
                        velocity: fx.velocity,
                        gravity: fx.gravity,
                        launch_tick: tick_count,
                        flight_time: fx.flight_time,
                    },
                );
            }
        }
        self.cached_ai_stats = ai_stats;
        self.cached_battle_groups = battle_groups;
        let recycled_team_stats = std::mem::replace(&mut self.cached_team_stats, team_stats);
        let mut counts = SessionEventCounts::default();
        for ev in &events {
            classify_event(ev, &mut counts);
            // 表现层仅做视觉转换：爆炸/阵亡特效生成。
            match ev {
                SimEvent::Explosion { pos, radius } => {
                    self.spawn_explosion_fx(*pos, *radius);
                }
                SimEvent::UnitDied {
                    id,
                    team,
                    kind,
                    pos,
                } => {
                    self.spawn_death_fx(*id, *team, *kind, *pos);
                }
                _ => {}
            }
        }
        self.explosion_count += counts.explosions;
        self.death_count += counts.deaths;
        // 极端伤亡时丢弃最旧动画，保留最新触发的尸体动画；VecDeque 头部淘汰 O(1) 避免平移。
        while self.death_fx.len() > MAX_DEATH_FX {
            self.death_fx.pop_front();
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
            self.winner = winner;
        }
        // 旧快照转为 prev_units，供渲染插值使用；最旧的一份 prev_units 与旧投射物/事件
        // 缓冲归还后台线程复用，避免每 tick 重新分配整块 Vec。
        self.fire_patches = new_fire_patches;
        refresh_burning_units(&mut self.burning_units, &new_units);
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
        self.worker.recycle(
            recycled_units,
            recycled_projectiles,
            new_arrow_fx,
            events,
            recycled_team_stats,
        );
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

    /// 按真实时间推进纯视觉特效（爆炸/阵亡动画），与固定模拟步及暂停状态解耦。
    pub(crate) fn advance_visual_fx(&mut self, real_dt: f32) {
        let dt = if real_dt.is_finite() {
            real_dt.max(0.0)
        } else {
            0.0
        };
        for fx in &mut self.explosion_fx {
            fx.age += dt;
        }
        self.explosion_fx
            .retain(|fx| fx.age < fx.life && fx.life > 0.0);
        for fx in &mut self.death_fx {
            fx.age += dt;
        }
        self.death_fx
            .retain(|fx| fx.age < fx.life && fx.life > 0.0);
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
    // 爆炸特效与阵亡动画按真实时间推进（不依赖固定模拟步），暂停/结束后仍自然消散。
    game.advance_visual_fx(real_dt);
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
    let mut fresh = match (&game.scene_cfg, game.backend) {
        (Some(scene), SimBackend::EcsV3) => match GameState::from_scene_ecs(scene) {
            Ok(state) => state,
            Err(_) => GameState::build(),
        },
        (Some(scene), SimBackend::V1) => match GameState::from_scene_v1(scene) {
            Ok(state) => state,
            Err(_) => GameState::build(),
        },
        (None, _) => GameState::build(),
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
#[path = "game_tests.rs"]
mod tests;

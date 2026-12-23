//! GUI 后台模拟线程：把 `SimWorld` 与独立地形副本放到工作线程，
//! 避免 10 万单位模拟步（平均 15–25 ms）阻塞 Bevy 渲染主线程。

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::presentation::UnitSnapshot;
use crate::snapshot_projection::SnapshotProjector;
use craft_core::{TeamId, UnitId};
use craft_game::VictoryConfig;
use craft_game::resolve_winner;
use craft_game::step::step_world;
use craft_game::terrain::{INITIAL_TERRAIN_VERSION, TerrainPatch};
use craft_sim::{
    AiStats, FirePatchSnapshot, Formation, Order, ProjectileSnapshot, SimEvent, SimSnapshot,
    SimWorld, Stance, TeamStats,
};
use craft_sim_bevy::ScenarioSpec;
use craft_sim_bevy::native::{
    NativeArch, NativeFormation, NativeOptions, NativeOrder, NativeStance, PoolMode,
    apply_native_order, build_native_app, native_ai_stats, native_battle_groups,
    native_terrain_patch, native_terrain_version, snapshot_native_events,
    snapshot_native_fire_patches, snapshot_native_projectiles, snapshot_native_sim,
    step_native_app,
};
use craft_voxel::VoxelWorld;
use std::sync::Arc;

/// 在模拟步开始前应用的指令。
pub struct WorkerOrder {
    pub team: u8,
    /// `true` 表示整队指令（在该 tick 执行前展开为阵营全部存活单位）；
    /// `false` 表示选区指令，仅作用于 `unit_ids` 中仍存活且属于该阵营的单位。
    pub whole_team: bool,
    pub unit_ids: Vec<u32>,
    pub order: Order,
}

enum WorkerCommand {
    Step { orders: Vec<WorkerOrder> },
    Shutdown,
}

/// 主线程处理完一步后归还给模拟线程复用的缓冲集合。
#[derive(Default)]
pub(crate) struct RecycledBuffers {
    pub units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub events: Vec<SimEvent>,
    pub team_stats: Vec<(TeamId, TeamStats)>,
}

/// 模拟线程侧最多保留的空闲缓冲数（与主线程 `MAX_IN_FLIGHT_STEPS = 4` 匹配），
/// 避免极端情况下无限囤积快照 Vec 抬高常驻内存。
const MAX_POOL_BUFFERS: usize = 4;

/// 模拟线程侧的缓冲池：优先消费主线程归还的 Vec 容量，避免每 tick 重新分配整块快照。
#[derive(Default)]
struct BufferPool {
    free: Vec<RecycledBuffers>,
}

impl BufferPool {
    fn take(&mut self, recycle_rx: &Receiver<RecycledBuffers>) -> RecycledBuffers {
        for buffers in recycle_rx.try_iter() {
            if self.free.len() < MAX_POOL_BUFFERS {
                self.free.push(buffers);
            }
        }
        self.free.pop().unwrap_or_default()
    }

    fn put(&mut self, buffers: RecycledBuffers) {
        if self.free.len() < MAX_POOL_BUFFERS {
            self.free.push(buffers);
        }
    }
}

/// 一步模拟完成后回传主线程的快照与统计。
pub struct StepOutput {
    pub tick_count: u64,
    pub units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub fire_patches: Vec<FirePatchSnapshot>,
    pub events: Vec<SimEvent>,
    /// 本步权威地形变更补丁；主线程只按补丁更新渲染副本。
    pub terrain_patch: Option<TerrainPatch>,
    /// 本步结束后的权威地形版本号（用于检测副本漂移）。
    pub terrain_version: u64,
    pub team_stats: Vec<(TeamId, TeamStats)>,
    pub ai_stats: AiStats,
    pub battle_groups: usize,
    /// 按当前胜负规则计算的胜者（与无头会话共用 `step_world` 判定）。
    pub winner: Option<TeamId>,
    pub elapsed_ms: f32,
}

struct WorkerInner {
    tx: Sender<WorkerCommand>,
    rx: Receiver<StepOutput>,
    recycle_tx: Sender<RecycledBuffers>,
    handle: Option<JoinHandle<()>>,
}

/// 后台模拟线程句柄（内部用 `Mutex` 包装通道，保证 `GameState` 满足 Bevy `Resource` 的 `Sync`）。
pub struct SimWorker {
    inner: Mutex<WorkerInner>,
}

impl SimWorker {
    pub fn spawn(
        sim: SimWorld,
        world: VoxelWorld,
        world_height: usize,
        victory: VictoryConfig,
        teams: Vec<TeamId>,
    ) -> Self {
        let (tx, cmd_rx) = channel::<WorkerCommand>();
        let (res_tx, rx) = channel::<StepOutput>();
        let (recycle_tx, recycle_rx) = channel::<RecycledBuffers>();
        let handle = thread::Builder::new()
            .name("craft-sim".into())
            .spawn(move || {
                worker_main(
                    sim,
                    world,
                    world_height,
                    victory,
                    teams,
                    cmd_rx,
                    res_tx,
                    recycle_rx,
                )
            })
            .expect("启动模拟工作线程失败");
        Self {
            inner: Mutex::new(WorkerInner {
                tx,
                rx,
                recycle_tx,
                handle: Some(handle),
            }),
        }
    }

    /// Spawn an isolated v2 clean-slate ECS backend worker (validation branch only).
    /// The host keeps v1 terrain/setup for rendering; this worker owns the v2 world and emits
    /// SimSnapshot -> existing SnapshotProjector -> UnitSnapshot, so GUI perf/screenshot flows
    /// are directly comparable via `CRAFT_PERF_LOG`.
    pub fn spawn_v2(
        scene_ron: String,
        heightfield: Arc<Vec<f32>>,
        map_size_x: usize,
        map_size_z: usize,
        victory: VictoryConfig,
        teams: Vec<TeamId>,
    ) -> Self {
        let (tx, cmd_rx) = channel::<WorkerCommand>();
        let (res_tx, rx) = channel::<StepOutput>();
        let (recycle_tx, recycle_rx) = channel::<RecycledBuffers>();
        let handle = thread::Builder::new()
            .name("craft-sim-v2".into())
            .spawn(move || {
                worker_main_v2(
                    scene_ron,
                    heightfield,
                    map_size_x,
                    map_size_z,
                    victory,
                    teams,
                    cmd_rx,
                    res_tx,
                    recycle_rx,
                )
            })
            .expect("启动 v2 模拟工作线程失败");
        Self {
            inner: Mutex::new(WorkerInner {
                tx,
                rx,
                recycle_tx,
                handle: Some(handle),
            }),
        }
    }

    /// 归还主线程不再使用的快照/事件缓冲，供后台下一步复用。
    pub(crate) fn recycle(
        &self,
        units: Vec<UnitSnapshot>,
        projectiles: Vec<ProjectileSnapshot>,
        events: Vec<SimEvent>,
        team_stats: Vec<(TeamId, TeamStats)>,
    ) {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _ = inner.recycle_tx.send(RecycledBuffers {
            units,
            projectiles,
            events,
            team_stats,
        });
    }

    /// 提交一个模拟步（非阻塞）；工作线程已退出时返回 false。
    pub fn send_step(&self, orders: Vec<WorkerOrder>) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.tx.send(WorkerCommand::Step { orders }).is_ok()
    }

    /// 非阻塞回收已完成的一步结果。
    pub fn try_recv(&self) -> Option<StepOutput> {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.rx.try_recv().ok()
    }

    /// 阻塞等待下一步结果（仅用于同步 `step_tick` / 测试路径）。
    #[allow(dead_code)]
    pub fn recv(&self) -> Option<StepOutput> {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.rx.recv().ok()
    }
}

impl Drop for SimWorker {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _ = inner.tx.send(WorkerCommand::Shutdown);
        if let Some(handle) = inner.handle.take() {
            let _ = handle.join();
        }
    }
}

fn worker_main(
    mut sim: SimWorld,
    mut world: VoxelWorld,
    world_height: usize,
    victory: VictoryConfig,
    teams: Vec<TeamId>,
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<StepOutput>,
    recycle_rx: Receiver<RecycledBuffers>,
) {
    let mut tick_count = 0u64;
    let mut terrain_version = INITIAL_TERRAIN_VERSION;
    let mut pool = BufferPool::default();
    // 权威模拟快照仅在 worker 内复用；渲染快照由投影层输出后走既有缓冲池。
    let mut sim_snapshots: Vec<SimSnapshot> = Vec::new();
    let mut projector = SnapshotProjector::new();
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::Shutdown => break,
            WorkerCommand::Step { orders } => {
                let start = Instant::now();
                for o in orders {
                    let team = TeamId(o.team);
                    let ids: Vec<UnitId> = if o.whole_team {
                        sim.alive_unit_ids_for_team(team)
                    } else {
                        o.unit_ids
                            .iter()
                            .filter_map(|raw| {
                                let id = UnitId(*raw);
                                (sim.unit_team(id) == Some(team)).then_some(id)
                            })
                            .collect()
                    };
                    if !ids.is_empty() {
                        sim.issue_order(&ids, o.order);
                    }
                }
                let RecycledBuffers {
                    mut units,
                    mut projectiles,
                    mut events,
                    mut team_stats,
                } = pool.take(&recycle_rx);
                // 模拟步进、事件分类计数、爆炸地形/导航同步与胜负判定统一走 craft-game 内核；
                // 主线程只按本步地形补丁更新渲染副本。
                let outcome = step_world(
                    &mut sim,
                    &mut world,
                    &mut events,
                    world_height,
                    &mut tick_count,
                    &mut terrain_version,
                    &victory,
                    &teams,
                );
                sim.units_snapshot(&mut sim_snapshots);
                sim.projectiles_snapshot(&mut projectiles);
                let mut fire_patches = Vec::new();
                sim.fire_patches_snapshot(&mut fire_patches);
                projector.project(
                    tick_count,
                    &sim_snapshots,
                    &projectiles,
                    &events,
                    &mut units,
                );
                sim.all_team_stats_into(&mut team_stats);
                let out = StepOutput {
                    tick_count,
                    units,
                    projectiles,
                    fire_patches,
                    events,
                    terrain_patch: outcome.terrain.patch,
                    terrain_version,
                    team_stats,
                    ai_stats: sim.ai_stats(),
                    battle_groups: sim.battle_groups().len(),
                    winner: outcome.winner,
                    elapsed_ms: start.elapsed().as_secs_f32() * 1000.0,
                };
                if let Err(err) = res_tx.send(out) {
                    // 主线程已退出时回收缓冲并结束线程，避免无意义分配。
                    let out = err.0;
                    pool.put(RecycledBuffers {
                        units: out.units,
                        projectiles: out.projectiles,
                        events: out.events,
                        team_stats: out.team_stats,
                    });
                    break;
                }
            }
        }
    }
}

fn v2_env_bool(name: &str, default: bool) -> bool {
    match std::env::var(name).ok().as_deref() {
        Some("on" | "true" | "1" | "yes") => true,
        Some("off" | "false" | "0" | "no") => false,
        _ => default,
    }
}

#[allow(clippy::too_many_arguments)]
fn map_order_to_native(order: &Order) -> NativeOrder {
    match *order {
        Order::Move { target } => NativeOrder::Move { target },
        Order::AttackMove { target } => NativeOrder::AttackMove { target },
        Order::AttackTarget { target } => NativeOrder::AttackTarget { target: target.0 },
        Order::Charge { target } => NativeOrder::Charge { target },
        Order::Retreat { target } => NativeOrder::Retreat { target },
        Order::Hold => NativeOrder::Hold,
        Order::Stop => NativeOrder::Stop,
        Order::SetFormation(formation) => NativeOrder::SetFormation(match formation {
            Formation::Line => NativeFormation::Line,
            Formation::Column => NativeFormation::Column,
            Formation::Square => NativeFormation::Square,
            Formation::Wedge => NativeFormation::Wedge,
            Formation::Loose => NativeFormation::Loose,
        }),
        Order::SetStance(stance) => NativeOrder::SetStance(match stance {
            Stance::Aggressive => NativeStance::Aggressive,
            Stance::Defensive => NativeStance::Defensive,
            Stance::HoldFire => NativeStance::HoldFire,
        }),
    }
}

/// Resolve the configured victory rule from the worker's per-team counts using the
/// same shared `craft_game::resolve_winner` implementation as the v1 GUI worker/session.
fn resolve_v2_winner(
    victory: &VictoryConfig,
    teams: &[TeamId],
    team_stats: &[(TeamId, TeamStats)],
) -> Option<TeamId> {
    resolve_winner(victory, teams, |team| {
        team_stats
            .iter()
            .find_map(|(t, stats)| (*t == team).then_some(*stats))
            .unwrap_or_default()
    })
}

#[allow(clippy::too_many_arguments)]
fn worker_main_v2(
    scene_ron: String,
    heightfield: Arc<Vec<f32>>,
    map_size_x: usize,
    map_size_z: usize,
    victory: VictoryConfig,
    teams: Vec<TeamId>,
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<StepOutput>,
    recycle_rx: Receiver<RecycledBuffers>,
) {
    let workers = std::env::var("CRAFT_V2_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(2)
        .max(1);
    let arch = match std::env::var("CRAFT_V2_ARCH").ok().as_deref() {
        Some("dataflow") => NativeArch::Dataflow,
        _ => NativeArch::Direct,
    };
    let pool_mode = match std::env::var("CRAFT_V2_POOL").ok().as_deref() {
        Some("shared") => PoolMode::Shared,
        _ => PoolMode::Dedicated,
    };
    let options = NativeOptions {
        workers,
        multithreaded_executor: v2_env_bool("CRAFT_V2_MULTI_EXECUTOR", false),
        arch,
        intra_parallel: v2_env_bool("CRAFT_V2_INTRA", true),
        caps: true,
        aim_work: std::env::var("CRAFT_V2_AIM_WORK")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1),
        pool_mode,
        acquire: v2_env_bool("CRAFT_V2_ACQUIRE", true),
        combat_prod: v2_env_bool("CRAFT_V2_COMBAT_PROD", true),
        sep_prod: v2_env_bool("CRAFT_V2_SEP_PROD", true),
        prod_full: v2_env_bool("CRAFT_V2_PROD_FULL", true),
    };
    let prod_full = options.prod_full;
    let spec = ScenarioSpec {
        units: 10_000,
        map_size_x,
        map_size_z,
        seed: 0,
        scene_path: None,
        scene_ron: Some(scene_ron),
    };
    let mut app = build_native_app(spec, options);
    craft_sim_bevy::native::set_native_state_hash_enabled(&mut app, false);
    let mut sim_snapshots: Vec<SimSnapshot> = Vec::new();
    let mut projector = SnapshotProjector::new();
    let mut pool = BufferPool::default();
    let mut tick_count = 0u64;
    let mut initial_team_counts: Vec<(TeamId, usize)> = Vec::new();

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::Shutdown => break,
            WorkerCommand::Step { orders } => {
                let start = Instant::now();
                for o in orders {
                    let native = map_order_to_native(&o.order);
                    apply_native_order(&mut app, o.team, o.whole_team, &o.unit_ids, native);
                }
                step_native_app(&mut app);
                tick_count += 1;
                snapshot_native_sim(&mut app, &mut sim_snapshots);
                if !prod_full {
                    for s in &mut sim_snapshots {
                        let gx = s.pos.x.floor() as i32;
                        let gz = s.pos.z.floor() as i32;
                        if gx >= 0
                            && gz >= 0
                            && (gx as usize) < map_size_x
                            && (gz as usize) < map_size_z
                        {
                            let h = heightfield[gz as usize * map_size_x + gx as usize];
                            if h.is_finite() {
                                s.pos.y = h;
                            }
                        }
                    }
                }
                if initial_team_counts.is_empty() {
                    for team in &teams {
                        let count = sim_snapshots.iter().filter(|s| s.team == *team).count();
                        initial_team_counts.push((*team, count));
                    }
                }
                let RecycledBuffers {
                    mut units,
                    mut projectiles,
                    mut events,
                    mut team_stats,
                } = pool.take(&recycle_rx);
                snapshot_native_projectiles(&mut app, &mut projectiles);
                snapshot_native_events(&mut app, &mut events);
                let mut fire_patches = Vec::new();
                snapshot_native_fire_patches(&mut app, &mut fire_patches);
                team_stats.clear();
                for (team, initial) in &initial_team_counts {
                    let alive = sim_snapshots
                        .iter()
                        .filter(|s| s.team == *team && s.state != craft_sim::UnitState::Dead)
                        .count();
                    team_stats.push((
                        *team,
                        TeamStats {
                            initial: *initial,
                            alive,
                            casualties: initial.saturating_sub(alive),
                        },
                    ));
                }
                let winner = resolve_v2_winner(&victory, &teams, &team_stats);
                let ai = native_ai_stats(&app);
                let battle_groups = native_battle_groups(&app);
                projector.project(
                    tick_count,
                    &sim_snapshots,
                    &projectiles,
                    &events,
                    &mut units,
                );
                let out = StepOutput {
                    tick_count,
                    units,
                    projectiles,
                    fire_patches,
                    events,
                    terrain_patch: native_terrain_patch(&app),
                    terrain_version: native_terrain_version(&app),
                    team_stats,
                    ai_stats: AiStats {
                        decisions: ai.decisions,
                        orders_issued: ai.orders_issued,
                        last_us: ai.last_us,
                        max_us: ai.max_us,
                    },
                    battle_groups,
                    winner,
                    elapsed_ms: start.elapsed().as_secs_f32() * 1000.0,
                };
                if let Err(err) = res_tx.send(out) {
                    let out = err.0;
                    pool.put(RecycledBuffers {
                        units: out.units,
                        projectiles: out.projectiles,
                        events: out.events,
                        team_stats: out.team_stats,
                    });
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::Vec3;
    use craft_sim::{UnitKind, UnitState};

    #[test]
    fn v2_worker_applies_formation_and_stance_orders() {
        let ron = r#"SceneConfig(
            name: "v2姿态指令回归",
            seed: 52,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Archer, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (30.0, 32.0), stride: (6.0, 6.0), order: Hold),
                DeploymentConfig(team: 1, kind: Swordsman, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (36.0, 32.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let worker = SimWorker::spawn_v2(
            ron.to_string(),
            Arc::new(vec![8.0; 64 * 64]),
            64,
            64,
            VictoryConfig::Annihilation,
            vec![TeamId(0), TeamId(1)],
        );
        let mut shots = |worker: &SimWorker, tick_count: u64| -> u64 {
            let mut total = 0u64;
            for _ in 0..tick_count {
                assert!(worker.send_step(Vec::new()));
                let out = worker.recv().expect("v2 step output");
                total += out
                    .events
                    .iter()
                    .filter(|ev| matches!(ev, SimEvent::Shot { .. }))
                    .count() as u64;
            }
            total
        };
        let _baseline = shots(&worker, 1);
        assert!(worker.send_step(vec![
            WorkerOrder {
                team: 0,
                whole_team: true,
                unit_ids: Vec::new(),
                order: Order::SetFormation(Formation::Loose),
            },
            WorkerOrder {
                team: 0,
                whole_team: true,
                unit_ids: Vec::new(),
                order: Order::SetStance(Stance::HoldFire),
            },
        ]));
        let _ = worker.recv().expect("v2 order step output");
        assert_eq!(shots(&worker, 40), 0, "HoldFire order must suppress shots");
        assert!(worker.send_step(vec![WorkerOrder {
            team: 0,
            whole_team: true,
            unit_ids: Vec::new(),
            order: Order::SetStance(Stance::Aggressive),
        }]));
        let _ = worker.recv().expect("v2 aggressive step output");
        assert!(
            shots(&worker, 90) > 0,
            "Aggressive order must resume shooting"
        );
    }

    #[test]
    fn order_mapping_covers_formation_and_stance() {
        assert_eq!(
            map_order_to_native(&Order::SetFormation(Formation::Wedge)),
            NativeOrder::SetFormation(NativeFormation::Wedge)
        );
        assert_eq!(
            map_order_to_native(&Order::SetStance(Stance::HoldFire)),
            NativeOrder::SetStance(NativeStance::HoldFire)
        );
        assert_eq!(
            map_order_to_native(&Order::Move {
                target: craft_core::Vec2::new(1.0, 2.0)
            }),
            NativeOrder::Move {
                target: craft_core::Vec2::new(1.0, 2.0)
            }
        );
    }

    #[test]
    fn resolve_v2_winner_uses_shared_victory_rules() {
        let teams = [TeamId(0), TeamId(1)];
        let stats = vec![
            (
                TeamId(0),
                TeamStats {
                    initial: 100,
                    alive: 80,
                    casualties: 20,
                },
            ),
            (
                TeamId(1),
                TeamStats {
                    initial: 100,
                    alive: 5,
                    casualties: 95,
                },
            ),
        ];
        assert_eq!(
            resolve_v2_winner(&VictoryConfig::Annihilation, &teams, &stats),
            None
        );
        assert_eq!(
            resolve_v2_winner(&VictoryConfig::MoraleCollapse, &teams, &stats),
            Some(TeamId(0))
        );
    }

    #[test]
    fn v2_worker_reports_ai_stats_and_battle_groups() {
        let ron = r#"SceneConfig(
            name: "v2战斗群统计回归",
            seed: 62,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 2, squads_z: 1, origin: (24.0, 28.0), stride: (6.0, 6.0), order: AttackMove(30.0, 40.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (40.0, 40.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let worker = SimWorker::spawn_v2(
            ron.to_string(),
            Arc::new(vec![8.0; 64 * 64]),
            64,
            64,
            VictoryConfig::Annihilation,
            vec![TeamId(0), TeamId(1)],
        );
        let mut last = None;
        for _ in 0..48 {
            assert!(worker.send_step(Vec::new()));
            last = Some(worker.recv().expect("v2 step output"));
        }
        let out = last.expect("steps ran");
        assert_eq!(out.battle_groups, 1);
        assert!(out.ai_stats.decisions > 0);
        assert!(out.ai_stats.orders_issued > 0);
    }

    #[test]
    fn v2_worker_resolves_same_winner_as_v1_session() {
        use craft_game::{GameSession, parse_scene};

        let ron = r#"SceneConfig(
            name: "v2胜负回归",
            seed: 31,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 0.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 6, squads_x: 1, squads_z: 1, origin: (28.0, 32.0), stride: (6.0, 6.0), order: AttackMove(36.0, 32.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Line, count: 2, squads_x: 1, squads_z: 1, origin: (36.0, 32.0), stride: (6.0, 6.0), order: Hold),
            ],
        )"#;
        let scene = parse_scene(ron).expect("scene parse");
        let teams: Vec<TeamId> = scene.teams.iter().map(|t| TeamId(t.id)).collect();
        let max_ticks = 1_500u64;
        let mut v1 = GameSession::from_scene(&scene).expect("v1 session");
        let mut v1_winner = None;
        let mut v1_tick = 0u64;
        for tick in 1..=max_ticks {
            v1.step();
            if let Some(winner) = v1.winner() {
                v1_winner = Some(winner);
                v1_tick = tick;
                break;
            }
        }
        let scene_ron = ron.to_string();
        let worker = SimWorker::spawn_v2(
            scene_ron,
            Arc::new(vec![8.0; 64 * 64]),
            64,
            64,
            scene.victory.clone(),
            teams,
        );
        let mut v2_winner = None;
        let mut v2_tick = 0u64;
        for tick in 1..=max_ticks {
            assert!(worker.send_step(Vec::new()));
            let out = worker.recv().expect("v2 step output");
            if let Some(winner) = out.winner {
                v2_winner = Some(winner);
                v2_tick = tick;
                break;
            }
        }
        eprintln!(
            "victory compare: v1 winner={v1_winner:?} tick={v1_tick}, v2 winner={v2_winner:?} tick={v2_tick}"
        );
        assert!(v1_winner.is_some(), "v1 did not resolve");
        assert_eq!(v2_winner, v1_winner, "v2 winner must match v1");
        let tick_diff = v1_tick.abs_diff(v2_tick);
        assert!(
            tick_diff <= 96,
            "v1/v2 victory tick diverged by {tick_diff} ticks (v1={v1_tick}, v2={v2_tick})"
        );
    }

    #[test]
    fn buffer_pool_reuses_recycled_snapshot_capacities() {
        let (tx, rx) = std::sync::mpsc::channel::<RecycledBuffers>();
        let mut pool = BufferPool::default();
        let mut first = pool.take(&rx);
        first.units.reserve(256);
        first.units.push(UnitSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::ZERO,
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
        });
        first.projectiles.reserve(64);
        first.events.reserve(32);
        first.team_stats.reserve(4);
        let units_ptr = first.units.as_ptr();
        let units_cap = first.units.capacity();
        let projectiles_cap = first.projectiles.capacity();
        let events_cap = first.events.capacity();
        let team_stats_cap = first.team_stats.capacity();

        tx.send(first).unwrap();
        let mut second = pool.take(&rx);
        assert_eq!(second.units.as_ptr(), units_ptr);
        assert_eq!(second.units.capacity(), units_cap);
        assert_eq!(second.projectiles.capacity(), projectiles_cap);
        assert_eq!(second.events.capacity(), events_cap);
        assert_eq!(second.team_stats.capacity(), team_stats_cap);

        second.units.clear();
        pool.put(second);
        let third = pool.take(&rx);
        assert_eq!(third.units.as_ptr(), units_ptr);
        assert!(third.units.is_empty());
    }

    #[test]
    fn buffer_pool_caps_retained_buffers() {
        let mut pool = BufferPool::default();
        for _ in 0..MAX_POOL_BUFFERS + 8 {
            pool.put(RecycledBuffers::default());
        }
        assert_eq!(pool.free.len(), MAX_POOL_BUFFERS);
    }
}

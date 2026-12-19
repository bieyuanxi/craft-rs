//! GUI 后台模拟线程：把 `SimWorld` 与独立地形副本放到工作线程，
//! 避免 10 万单位模拟步（平均 15–25 ms）阻塞 Bevy 渲染主线程。

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use craft_core::{TeamId, UnitId, Vec2};
use craft_sim::{
    AiStats, Order, ProjectileSnapshot, SimEvent, SimWorld, TeamStats, UnitSnapshot,
};
use craft_voxel::VoxelWorld;

/// 8 邻域偏移（与 craft-game 场景导航增量同步一致）。
const NAV_NEIGHBORS: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];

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

/// 一步模拟完成后回传主线程的快照与统计。
pub struct StepOutput {
    pub tick_count: u64,
    pub units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub events: Vec<SimEvent>,
    pub team_stats: Vec<(TeamId, TeamStats)>,
    pub ai_stats: AiStats,
    pub battle_groups: usize,
    pub elapsed_ms: f32,
}

struct WorkerInner {
    tx: Sender<WorkerCommand>,
    rx: Receiver<StepOutput>,
    handle: Option<JoinHandle<()>>,
}

/// 后台模拟线程句柄（内部用 `Mutex` 包装通道，保证 `GameState` 满足 Bevy `Resource` 的 `Sync`）。
pub struct SimWorker {
    inner: Mutex<WorkerInner>,
}

impl SimWorker {
    pub fn spawn(sim: SimWorld, world: VoxelWorld, world_height: usize) -> Self {
        let (tx, cmd_rx) = channel::<WorkerCommand>();
        let (res_tx, rx) = channel::<StepOutput>();
        let handle = thread::Builder::new()
            .name("craft-sim".into())
            .spawn(move || worker_main(sim, world, world_height, cmd_rx, res_tx))
            .expect("启动模拟工作线程失败");
        Self {
            inner: Mutex::new(WorkerInner {
                tx,
                rx,
                handle: Some(handle),
            }),
        }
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
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<StepOutput>,
) {
    let mut tick_count = 0u64;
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
                sim.tick(&world);
                tick_count += 1;
                let mut events = Vec::new();
                sim.drain_events(&mut events);
                let mut removed_columns: Vec<(i32, i32)> = Vec::new();
                for ev in &events {
                    if let SimEvent::Explosion { pos, radius } = ev {
                        // 与主线程渲染世界保持同一地形开坑规则，保证两副本一致。
                        let carve_radius = (radius * 0.25).clamp(0.6, 1.2);
                        for p in world.explode(*pos, carve_radius) {
                            removed_columns.push((p.x, p.z));
                        }
                    }
                }
                if !removed_columns.is_empty() {
                    apply_terrain_nav_updates(
                        &mut sim,
                        &world,
                        &mut removed_columns,
                        world_height,
                    );
                }
                let mut units = Vec::new();
                sim.units_snapshot(&mut units);
                let mut projectiles = Vec::new();
                sim.projectiles_snapshot(&mut projectiles);
                let out = StepOutput {
                    tick_count,
                    units,
                    projectiles,
                    events,
                    team_stats: sim.all_team_stats(),
                    ai_stats: sim.ai_stats(),
                    battle_groups: sim.battle_groups().len(),
                    elapsed_ms: start.elapsed().as_secs_f32() * 1000.0,
                };
                if res_tx.send(out).is_err() {
                    break;
                }
            }
        }
    }
}

fn apply_terrain_nav_updates(
    sim: &mut SimWorld,
    world: &VoxelWorld,
    removed_columns: &mut Vec<(i32, i32)>,
    world_height: usize,
) {
    removed_columns.sort_unstable();
    removed_columns.dedup();
    let mut updates: Vec<(i32, i32, Option<f32>)> = Vec::with_capacity(removed_columns.len());
    let mut topology_changed = false;
    {
        let old_nav = sim.nav_grid();
        let mut new_nav = old_nav.clone();
        let max_y = world_height as i32;
        for &(x, z) in removed_columns.iter() {
            let Some((cx, cz)) =
                old_nav.world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
            else {
                continue;
            };
            let new_h = world.surface_top(x, z, max_y);
            if old_nav.height(cx, cz) != new_h {
                new_nav.set_surface(cx, cz, new_h);
                updates.push((cx, cz, new_h));
            }
        }
        if !updates.is_empty() {
            let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
            for &(cx, cz, _) in &updates {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        region.push((cx + dx, cz + dz));
                    }
                }
            }
            region.sort_unstable();
            region.dedup();
            'outer: for &(ax, az) in &region {
                for &(dx, dz) in &NAV_NEIGHBORS {
                    let bx = ax + dx;
                    let bz = az + dz;
                    if old_nav.can_step((ax, az), (bx, bz)) != new_nav.can_step((ax, az), (bx, bz))
                    {
                        topology_changed = true;
                        break 'outer;
                    }
                }
            }
        }
    }
    if updates.is_empty() {
        return;
    }
    sim.patch_nav_cells(&updates, topology_changed);
}

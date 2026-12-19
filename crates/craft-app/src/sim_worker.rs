//! GUI 后台模拟线程：把 `SimWorld` 与独立地形副本放到工作线程，
//! 避免 10 万单位模拟步（平均 15–25 ms）阻塞 Bevy 渲染主线程。

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use craft_core::{TeamId, UnitId, Vec2};
use craft_sim::{
    AiStats, Order, ProjectileSnapshot, SimEvent, SimSnapshot, SimWorld, TeamStats, UnitSnapshot,
};
use crate::snapshot_projection::SnapshotProjector;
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

/// 主线程处理完一步后归还给模拟线程复用的缓冲集合。
#[derive(Default)]
pub(crate) struct RecycledBuffers {
    pub units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub events: Vec<SimEvent>,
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
    pub events: Vec<SimEvent>,
    pub team_stats: Vec<(TeamId, TeamStats)>,
    pub ai_stats: AiStats,
    pub battle_groups: usize,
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
    pub fn spawn(sim: SimWorld, world: VoxelWorld, world_height: usize) -> Self {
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

    /// 归还主线程不再使用的快照/事件缓冲，供后台下一步复用。
    pub(crate) fn recycle(
        &self,
        units: Vec<UnitSnapshot>,
        projectiles: Vec<ProjectileSnapshot>,
        events: Vec<SimEvent>,
    ) {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _ = inner.recycle_tx.send(RecycledBuffers {
            units,
            projectiles,
            events,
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
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<StepOutput>,
    recycle_rx: Receiver<RecycledBuffers>,
) {
    let mut tick_count = 0u64;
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
                sim.tick(&world);
                tick_count += 1;
                let RecycledBuffers {
                    mut units,
                    mut projectiles,
                    mut events,
                } = pool.take(&recycle_rx);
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
                sim.units_snapshot(&mut sim_snapshots);
                sim.projectiles_snapshot(&mut projectiles);
                projector.project(tick_count, &sim_snapshots, &projectiles, &events, &mut units);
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
                if let Err(err) = res_tx.send(out) {
                    // 主线程已退出时回收缓冲并结束线程，避免无意义分配。
                    let out = err.0;
                    pool.put(RecycledBuffers {
                        units: out.units,
                        projectiles: out.projectiles,
                        events: out.events,
                    });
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

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::Vec3;
    use craft_sim::{UnitKind, UnitState};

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
        });
        first.projectiles.reserve(64);
        first.events.reserve(32);
        let units_ptr = first.units.as_ptr();
        let units_cap = first.units.capacity();
        let projectiles_cap = first.projectiles.capacity();
        let events_cap = first.events.capacity();

        tx.send(first).unwrap();
        let mut second = pool.take(&rx);
        assert_eq!(second.units.as_ptr(), units_ptr);
        assert_eq!(second.units.capacity(), units_cap);
        assert_eq!(second.projectiles.capacity(), projectiles_cap);
        assert_eq!(second.events.capacity(), events_cap);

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

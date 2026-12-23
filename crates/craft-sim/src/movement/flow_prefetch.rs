//! 流场确定性投机预取（路线 B）。
//!
//! 预取只把结果写入独立的 `staged` 暂存区：
//! - 不计入 `flow_cache`、不消耗 `flow_budget`、不对单位查询可见；
//! - 仍只在原本的缓存 miss 点（串行 `flow_step_at` / 并行 `first_miss` 提交）消耗预算并
//!   插入 `flow_cache`，若 staging 已就绪则直接消费，否则同步计算；
//! - 后台线程完成时序不影响模拟结果与 `state_hash`。

use super::super::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;

// 就绪 staging 由 `Option<StagedFlow>` 限制为 1 张（与后台在途/握手结果合计最多 2 张流场）。
/// 候选任务队列上限，避免长时间运行积累大量低价值候选。
const MAX_QUEUED_CANDIDATES: usize = 64;
/// staging 中过期未被消费的字段最多保留 tick 数，避免错误预测长期阻塞队列。
const MAX_STAGED_AGE_TICKS: u64 = 16;
/// 小规模世界不启用后台预取，避免线程与扫描开销。
const PREFETCH_MIN_UNITS: usize = 2048;
/// 前瞻预测即将到期战斗群目标点的 tick 窗口。
const PREFETCH_PREDICT_HORIZON_TICKS: u64 = 4;

struct PrefetchTask {
    epoch: u64,
    cell: (i32, i32),
    nav: Arc<NavGrid>,
}

struct FlowPrefetchResult {
    epoch: u64,
    cell: (i32, i32),
    field: FlowField,
}

struct StagedFlow {
    cell: (i32, i32),
    field: FlowField,
    staged_tick: u64,
}

pub(crate) struct FlowPrefetch {
    epoch: u64,
    epoch_shared: Arc<AtomicU64>,
    nav_snapshot: Option<Arc<NavGrid>>,
    task_tx: Option<Sender<PrefetchTask>>,
    result_rx: Option<Receiver<FlowPrefetchResult>>,
    /// 已入队/在途/已 staging 的 cell，避免重复候选与重复计算。
    reserved: HashSet<(i32, i32)>,
    seen_points: HashSet<(u32, u32)>,
    predicted_group_due: Vec<u64>,
    /// 当前 epoch 已投递但尚未被主线程消费结果的任务数。
    pending_tasks: usize,
    staged: Option<StagedFlow>,
    /// 诊断计数：staging 命中 / 同步回退。
    staged_hits: u64,
    sync_fallbacks: u64,
}

impl Default for FlowPrefetch {
    fn default() -> Self {
        Self {
            epoch: 0,
            epoch_shared: Arc::new(AtomicU64::new(0)),
            nav_snapshot: None,
            task_tx: None,
            result_rx: None,
            reserved: HashSet::new(),
            seen_points: HashSet::new(),
            predicted_group_due: Vec::new(),
            pending_tasks: 0,
            staged: None,
            staged_hits: 0,
            sync_fallbacks: 0,
        }
    }
}

impl FlowPrefetch {
    /// 导航版本变化时使所有预取状态失效；在途旧任务在后台按 epoch 跳过或结果被丢弃。
    pub(crate) fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.epoch_shared.store(self.epoch, Ordering::Relaxed);
        self.nav_snapshot = None;
        self.reserved.clear();
        self.predicted_group_due.clear();
        self.pending_tasks = 0;
        self.staged = None;
    }

    /// 在原 miss 点、预算与缓存上限判定完成后消费 staging；不命中返回 None 由调用方同步计算。
    #[inline]
    pub(crate) fn take_staged(&mut self, cell: (i32, i32)) -> Option<FlowField> {
        let staged = self.staged.as_ref()?;
        if staged.cell != cell {
            return None;
        }
        let staged = self.staged.take().expect("staged checked");
        self.reserved.remove(&staged.cell);
        self.staged_hits = self.staged_hits.saturating_add(1);
        Some(staged.field)
    }

    #[inline]
    pub(crate) fn note_sync_fallback(&mut self) {
        self.sync_fallbacks = self.sync_fallbacks.saturating_add(1);
    }

    /// 创建后台预取线程（懒启动：首次有候选任务时）。
    fn ensure_worker(&mut self) {
        if self.task_tx.is_some() {
            return;
        }
        let (task_tx, task_rx) = mpsc::channel::<PrefetchTask>();
        let (result_tx, result_rx) = mpsc::sync_channel::<FlowPrefetchResult>(0);
        let epoch_shared = Arc::clone(&self.epoch_shared);
        let spawn = std::thread::Builder::new()
            .name("flow-prefetch".to_string())
            .spawn(move || prefetch_worker_loop(task_rx, result_tx, epoch_shared));
        if spawn.is_ok() {
            self.task_tx = Some(task_tx);
            self.result_rx = Some(result_rx);
        }
    }

    /// 丢弃过期或已进入主动缓存的 staging，回收后台握手让下一任务继续推进。
    fn expire_staged(&mut self, tick_index: u64, flow_cache: &FlowCacheMap) {
        let should_drop = self.staged.as_ref().is_some_and(|staged| {
            flow_cache.contains_key(&staged.cell)
                || tick_index.saturating_sub(staged.staged_tick) > MAX_STAGED_AGE_TICKS
        });
        if should_drop && let Some(staged) = self.staged.take() {
            self.reserved.remove(&staged.cell);
        }
    }

    /// 将后台完成结果搬到 staging（受容量限制）；过期 epoch 或主动缓存已占用的结果直接丢弃。
    fn drain_results(&mut self, flow_cache: &FlowCacheMap, tick_index: u64) {
        loop {
            self.expire_staged(tick_index, flow_cache);
            if self.staged.is_some() {
                break;
            }
            let Some(rx) = &self.result_rx else {
                break;
            };
            match rx.try_recv() {
                Ok(result) => {
                    if result.epoch != self.epoch {
                        continue;
                    }
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    if flow_cache.contains_key(&result.cell) {
                        self.reserved.remove(&result.cell);
                        continue;
                    }
                    self.staged = Some(StagedFlow {
                        cell: result.cell,
                        field: result.field,
                        staged_tick: tick_index,
                    });
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn enqueue_candidate(
        &mut self,
        cell: (i32, i32),
        nav_grid: &NavGrid,
        flow_cache: &FlowCacheMap,
    ) {
        if self.pending_tasks >= MAX_QUEUED_CANDIDATES {
            return;
        }
        if flow_cache.contains_key(&cell) || self.reserved.contains(&cell) {
            return;
        }
        self.ensure_worker();
        let Some(tx) = &self.task_tx else {
            return;
        };
        let snapshot = self
            .nav_snapshot
            .get_or_insert_with(|| Arc::new(nav_grid.clone()))
            .clone();
        let task = PrefetchTask {
            epoch: self.epoch,
            cell,
            nav: snapshot,
        };
        if tx.send(task).is_ok() {
            self.reserved.insert(cell);
            self.pending_tasks += 1;
        }
    }
}

fn prefetch_worker_loop(
    task_rx: Receiver<PrefetchTask>,
    result_tx: SyncSender<FlowPrefetchResult>,
    epoch_shared: Arc<AtomicU64>,
) {
    while let Ok(task) = task_rx.recv() {
        if task.epoch != epoch_shared.load(Ordering::Relaxed) {
            continue;
        }
        let field = FlowField::compute(&task.nav, task.cell);
        if result_tx
            .send(FlowPrefetchResult {
                epoch: task.epoch,
                cell: task.cell,
                field,
            })
            .is_err()
        {
            break;
        }
    }
}

/// 提取指令目标点（仅需要流场引导的移动类指令）。
#[inline]
fn order_flow_point(order: &Order) -> Option<Vec2> {
    match order {
        Order::Move { target }
        | Order::AttackMove { target }
        | Order::Charge { target }
        | Order::Retreat { target } => Some(*target),
        _ => None,
    }
}

impl SimWorld {
    /// 在 AI 更新指令后（移动阶段前）扫描候选、搬运结果并投递后台预取任务。
    pub(crate) fn flow_prefetch_after_ai(&mut self, tick_index: u64) {
        if self.units.len() < PREFETCH_MIN_UNITS {
            return;
        }
        self.flow_prefetch
            .drain_results(&self.flow_cache, tick_index);

        // 确定性候选：小队当前移动类指令目标点；独立单位指令补充。
        // 同部署/同集团小队通常共享目标点，先按目标点 bit 去重再解析 cell，
        // 避免每 tick 对上万单位的小队重复执行 nearest_walkable 扫描。
        let mut seen = std::mem::take(&mut self.flow_prefetch.seen_points);
        seen.clear();
        let mut points: Vec<Vec2> = Vec::new();
        let mut push_unique = |p: Vec2| {
            if seen.insert((p.x.to_bits(), p.y.to_bits())) {
                points.push(p);
            }
        };
        for sq in &self.squads {
            if let Some(order) = &sq.order
                && let Some(p) = order_flow_point(order)
            {
                push_unique(p);
            }
        }
        for &uid in &self.solo_units {
            if let Some(u) = self.units.get(uid as usize)
                && let Some(order) = &u.order
                && let Some(p) = order_flow_point(order)
            {
                push_unique(p);
            }
        }
        // 前瞻预测即将到期战斗群的指令目标点，提前 1～4 tick 投递后台预取。
        let mut predicted_due = std::mem::take(&mut self.flow_prefetch.predicted_group_due);
        let predicted_points = self.predict_battle_group_order_points(
            tick_index,
            PREFETCH_PREDICT_HORIZON_TICKS,
            &mut predicted_due,
        );
        self.flow_prefetch.predicted_group_due = predicted_due;
        for p in predicted_points {
            push_unique(p);
        }
        self.flow_prefetch.seen_points = seen;
        for p in points {
            if let Some(cell) = self.resolve_walkable_cell(p, 8) {
                self.flow_prefetch
                    .enqueue_candidate(cell, &self.nav_grid, &self.flow_cache);
            }
        }
    }

    /// 移动阶段结束后尝试回收已就绪结果/推进后台流水线，
    /// 让下一张流场计算与后续 separation/combat 等阶段重叠。
    pub(crate) fn flow_prefetch_after_movement(&mut self, tick_index: u64) {
        if self.units.len() < PREFETCH_MIN_UNITS {
            return;
        }
        self.flow_prefetch
            .drain_results(&self.flow_cache, tick_index);
    }

    /// 导航变更时调用：使 staging/队列/后台快照全部失效。
    pub(crate) fn invalidate_flow_prefetch(&mut self) {
        self.flow_prefetch.invalidate();
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::Vec2;

    fn small_nav() -> NavGrid {
        NavGrid::from_surface_heights(
            8,
            8,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 64],
        )
    }

    #[test]
    fn staged_flow_is_consumed_once_and_cleared_on_invalidate() {
        let nav = small_nav();
        let cell = (4, 4);
        let field = FlowField::compute(&nav, cell);
        let mut prefetch = FlowPrefetch {
            staged: Some(StagedFlow {
                cell,
                field,
                staged_tick: 1,
            }),
            ..Default::default()
        };
        prefetch.reserved.insert(cell);
        assert!(prefetch.take_staged((3, 3)).is_none());
        assert!(prefetch.staged.is_some());
        let field = prefetch.take_staged(cell).expect("staged hit");
        assert_eq!(field.target_cell(), cell);
        assert!(field.is_reachable());
        assert!(prefetch.staged.is_none());
        assert!(!prefetch.reserved.contains(&cell));
        assert!(prefetch.take_staged(cell).is_none());

        let field = FlowField::compute(&nav, cell);
        prefetch.staged = Some(StagedFlow {
            cell,
            field,
            staged_tick: 1,
        });
        prefetch.reserved.insert(cell);
        prefetch.invalidate();
        assert!(prefetch.staged.is_none());
        assert!(prefetch.reserved.is_empty());
        assert_eq!(prefetch.staged_hits, 1);
    }

    #[test]
    fn drain_results_stages_matching_epoch_and_expires_stale_or_cached() {
        let nav = small_nav();
        let cell = (2, 2);
        let (tx, rx) = mpsc::sync_channel::<FlowPrefetchResult>(1);
        let mut prefetch = FlowPrefetch {
            epoch: 3,
            pending_tasks: 1,
            result_rx: Some(rx),
            ..Default::default()
        };
        prefetch.reserved.insert(cell);
        tx.send(FlowPrefetchResult {
            epoch: 3,
            cell,
            field: FlowField::compute(&nav, cell),
        })
        .unwrap();
        prefetch.drain_results(&FlowCacheMap::default(), 10);
        assert_eq!(prefetch.pending_tasks, 0);
        assert_eq!(prefetch.staged.as_ref().map(|s| s.cell), Some(cell));
        assert_eq!(prefetch.staged.as_ref().map(|s| s.staged_tick), Some(10));

        // 超过 TTL 后丢弃并释放 reserved。
        prefetch.expire_staged(10 + MAX_STAGED_AGE_TICKS + 1, &FlowCacheMap::default());
        assert!(prefetch.staged.is_none());
        assert!(prefetch.reserved.is_empty());

        // 结果对应的 cell 已进入主动缓存时直接丢弃，不占 staging。
        let mut cache = FlowCacheMap::default();
        cache.insert(cell, FlowField::compute(&nav, cell));
        let (tx, rx) = mpsc::sync_channel::<FlowPrefetchResult>(1);
        prefetch.result_rx = Some(rx);
        prefetch.pending_tasks = 1;
        prefetch.reserved.insert(cell);
        tx.send(FlowPrefetchResult {
            epoch: 3,
            cell,
            field: FlowField::compute(&nav, cell),
        })
        .unwrap();
        prefetch.drain_results(&cache, 20);
        assert!(prefetch.staged.is_none());
        assert!(!prefetch.reserved.contains(&cell));
        assert_eq!(prefetch.pending_tasks, 0);

        // 旧 epoch 的结果直接丢弃，不污染当前 staging。
        prefetch.pending_tasks = 0;
        let (tx, rx) = mpsc::sync_channel::<FlowPrefetchResult>(1);
        prefetch.result_rx = Some(rx);
        tx.send(FlowPrefetchResult {
            epoch: 2,
            cell,
            field: FlowField::compute(&nav, cell),
        })
        .unwrap();
        prefetch.drain_results(&FlowCacheMap::default(), 20);
        assert!(prefetch.staged.is_none());
    }
}

//! 确定性阶段并行基础设施（不依赖 Bevy）。
//!
//! # 确定性契约
//!
//! - **物理 worker 数**只影响调度（哪条线程执行哪个逻辑分片），不参与分片划分、归约顺序或结果写入。
//!   同一输入在 1/2/4/8 worker 与重复运行下必须产生逐位一致的结果。
//! - **逻辑分片数**由调用方按阶段固定（即 `outputs.len()`），每个逻辑分片拥有独立的 `&mut` 输出槽；
//!   分片区间统一使用 [`shard_range`] 的稳定整数划分（`len * shard / shards`），只依赖输入长度与分片编号。
//!   复用缓冲按逻辑分片持有（通常保存在 `SimWorld` 内跨 tick 复用），不绑定物理线程，
//!   因此物理 worker 数变化不影响缓冲归属与合并顺序。
//! - 并行闭包只允许：读取共享只读输入、写入自己的 `&mut` 输出槽；
//!   禁止在闭包内写共享可变状态、全局/共享 RNG、事件队列或依赖线程完成顺序的命令；
//!   每单位随机流须独立派生并在预定顺序中消费（不得依赖线程完成顺序）。
//! - 归约/应用必须由调用方按固定顺序完成：通常按逻辑分片 `0..shards` 归约，再按稳定 `UnitId` 升序应用。
//!   浮点累加顺序因此与物理线程数无关；每单位 RNG 独立流顺序不变。
//! - 线程池是 `craft-sim` 私有局部池（固定线程数、线程名 `craft-sim-*`），不使用 Rayon 全局池，
//!   避免 GUI/工具/其他阶段互相抢占。
//!
//! # 最小使用示例（后续 movement 并行化）
//!
//! ```ignore
//! const MOVEMENT_SHARDS: usize = 8; // 阶段固定逻辑分片数，与物理 worker 数无关
//! let mut results = vec![MovementOut::default(); MOVEMENT_SHARDS];
//! pool.run_shards(&mut results, |shard, out| {
//!     let range = shard_range(units.len(), MOVEMENT_SHARDS, shard);
//!     for idx in range {
//!         // 只读输入（units/地形/网格/流场快照）写入 out
//!         compute_movement_result(&inputs, idx, out);
//!     }
//! });
//! // 固定分片顺序归约，再按 UnitId 升序应用到权威状态
//! for out in &results {
//!     apply_results_in_unit_id_order(out);
//! }
//! ```

use std::ops::Range;
use std::sync::OnceLock;

/// 无法探测可用并行度时回退的默认物理 worker 数。
pub(crate) const FALLBACK_PARALLEL_WORKERS: usize = 4;
/// 自适应默认物理 worker 数上限（避免在超大核数机器上默认线程过多/与其他线程争抢）。
pub(crate) const ADAPTIVE_PARALLEL_WORKERS_CAP: usize = 8;
/// 小规模场景的默认并行物理 worker 上限。
///
/// 小场景真实工作量低，超过 4 worker 时 rayon 调度/空转固定开销会抵消收益（10k/100k 实测），
/// 因此未显式配置时仅在单位槽位达到 [`ADAPTIVE_LARGE_SCENE_MIN_UNITS`] 的大场景才放开到最多 8。
pub(crate) const ADAPTIVE_SMALL_SCENE_WORKERS_CAP: usize = 4;
/// 自适应默认放开到 8 worker 的大场景单位槽位阈值（128Ki）。
pub(crate) const ADAPTIVE_LARGE_SCENE_MIN_UNITS: usize = 131_072;
/// 允许配置的最大物理 worker 数（防止误配置造成线程爆炸）。
pub(crate) const MAX_PARALLEL_WORKERS: usize = 16;
/// 物理 worker 数环境变量（未显式配置 `SimConfig::parallel_workers` 时读取；支持 1/2/4/8 等）。
pub(crate) const PARALLEL_WORKERS_ENV: &str = "CRAFT_SIM_WORKERS";

/// 将可用并行度映射为默认物理 worker 数：至少 1，最多 8。
#[inline]
pub(crate) fn adaptive_default_workers(available_threads: usize) -> usize {
    available_threads.clamp(1, ADAPTIVE_PARALLEL_WORKERS_CAP)
}

/// 按场景规模映射自适应默认 worker 数：小场景最多 4，大场景（>=128Ki 单位槽位）最多 8。
///
/// 物理 worker 数只影响调度，不改变逻辑分片/归约顺序，因此不会影响 state_hash。
#[inline]
pub(crate) fn adaptive_default_workers_for_scene(
    available_threads: usize,
    unit_slots: usize,
) -> usize {
    let workers = adaptive_default_workers(available_threads);
    if unit_slots >= ADAPTIVE_LARGE_SCENE_MIN_UNITS {
        workers
    } else {
        workers.min(ADAPTIVE_SMALL_SCENE_WORKERS_CAP)
    }
}

/// 在场景规模映射之上再应用调用方自适应上限（显式配置/环境变量不受此上限影响）。
#[inline]
pub(crate) fn adaptive_default_workers_for_scene_capped(
    available_threads: usize,
    unit_slots: usize,
    adaptive_cap: usize,
) -> usize {
    adaptive_default_workers_for_scene(available_threads, unit_slots)
        .min(adaptive_cap.clamp(1, ADAPTIVE_PARALLEL_WORKERS_CAP))
        .clamp(1, MAX_PARALLEL_WORKERS)
}

fn available_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(FALLBACK_PARALLEL_WORKERS)
}

/// 场景规模未知（构造时）的保守默认值：按可用并行度但不超过小场景上限 4。
fn initial_default_parallel_workers() -> usize {
    adaptive_default_workers_for_scene(available_threads(), 0)
}

fn explicit_parallel_workers(configured: Option<usize>) -> Option<usize> {
    configured.filter(|&workers| workers > 0).or_else(|| {
        std::env::var(PARALLEL_WORKERS_ENV)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|&workers| workers > 0)
    })
}

/// 将 `len` 个元素划分为 `shards` 个稳定连续区间中的第 `shard` 个。
///
/// 公式 `[len * shard / shards, len * (shard + 1) / shards)` 与既有 separation 分块公式一致：
/// 划分只依赖 `len`、`shards`、`shard`，与物理线程数/调度顺序无关；允许空区间。
#[inline]
pub(crate) fn shard_range(len: usize, shards: usize, shard: usize) -> Range<usize> {
    debug_assert!(shards > 0, "shards 必须大于 0");
    debug_assert!(shard < shards, "shard 下标越界");
    let start = len * shard / shards;
    let end = len * (shard + 1) / shards;
    start..end
}

/// 阶段固定工作池：固定物理 worker 数的 Rayon 局部线程池 + 确定性分片执行原语。
pub(crate) struct StagePool {
    workers: usize,
    /// 未显式配置 `SimConfig::parallel_workers` / `CRAFT_SIM_WORKERS` 时允许按场景规模调整默认值。
    adaptive_default: bool,
    /// 自适应默认的大场景上限（默认 8；GUI 窗口可下调以预留主线程/渲染余量）。
    adaptive_cap: usize,
    pool: OnceLock<rayon::ThreadPool>,
}

impl StagePool {
    /// 按 `SimConfig::parallel_workers` / 环境变量构造（线程池首次并行执行时惰性初始化）。
    pub(crate) fn new(configured: Option<usize>) -> Self {
        let explicit = explicit_parallel_workers(configured);
        let adaptive_default = explicit.is_none();
        let workers = explicit
            .unwrap_or_else(initial_default_parallel_workers)
            .clamp(1, MAX_PARALLEL_WORKERS);
        Self {
            workers,
            adaptive_default,
            adaptive_cap: ADAPTIVE_PARALLEL_WORKERS_CAP,
            pool: OnceLock::new(),
        }
    }

    /// 设置未显式配置时的自适应大场景上限；显式 `SimConfig::parallel_workers`/环境变量不受影响。
    /// 线程池已初始化后调用无效。
    pub(crate) fn set_adaptive_worker_cap(&mut self, cap: usize) {
        if self.pool.get().is_some() {
            return;
        }
        self.adaptive_cap = cap.clamp(1, ADAPTIVE_PARALLEL_WORKERS_CAP);
        if self.adaptive_default {
            self.workers = self.workers.min(self.adaptive_cap);
        }
    }

    /// 首次 tick 时按场景单位槽位数收敛未显式配置的默认 worker 数；线程池已初始化后不再改动。
    pub(crate) fn apply_adaptive_scene_size(&mut self, unit_slots: usize) {
        if !self.adaptive_default || self.pool.get().is_some() {
            return;
        }
        self.workers = adaptive_default_workers_for_scene_capped(
            available_threads(),
            unit_slots,
            self.adaptive_cap,
        );
    }

    /// 当前解析后的物理 worker 数（仅用于诊断/测试）。
    #[inline]
    pub(crate) fn workers(&self) -> usize {
        self.workers
    }

    fn thread_pool(&self) -> &rayon::ThreadPool {
        self.pool.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(self.workers)
                .thread_name(|idx| format!("craft-sim-{idx}"))
                .build()
                .expect("failed to build craft-sim stage thread pool")
        })
    }

    /// 执行 `outputs.len()` 个逻辑分片：每个分片恰好执行一次，并把结果写入对应的独立输出槽。
    ///
    /// - `run(shard, out)` 只能读取共享只读输入并写自己的 `out`；不得修改共享可变状态；
    /// - 物理 worker 数 <= 1 时按 `0..shards` 顺序直接执行（不初始化线程池，结果与并行路径一致）；
    /// - 调用方负责在返回后按固定分片顺序归约/应用，保证浮点累加顺序与线程数无关。
    pub(crate) fn run_shards<T, F>(&self, outputs: &mut [T], run: F)
    where
        T: Send,
        F: Fn(usize, &mut T) + Sync,
    {
        if outputs.is_empty() {
            return;
        }
        if self.workers <= 1 || outputs.len() == 1 {
            for (shard, out) in outputs.iter_mut().enumerate() {
                run(shard, out);
            }
            return;
        }
        self.thread_pool().scope(|scope| {
            let run = &run;
            for (shard, out) in outputs.iter_mut().enumerate() {
                scope.spawn(move |_| run(shard, out));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_default_workers_tracks_cpus_and_scene_size() {
        assert_eq!(adaptive_default_workers(0), 1);
        assert_eq!(adaptive_default_workers(1), 1);
        assert_eq!(adaptive_default_workers(2), 2);
        assert_eq!(adaptive_default_workers(4), 4);
        assert_eq!(adaptive_default_workers(6), 6);
        assert_eq!(adaptive_default_workers(8), 8);
        assert_eq!(adaptive_default_workers(10), 8);
        assert_eq!(adaptive_default_workers(16), 8);
        assert_eq!(adaptive_default_workers(128), 8);

        let threshold = ADAPTIVE_LARGE_SCENE_MIN_UNITS;
        for available in [2usize, 4, 10, 16] {
            let small = adaptive_default_workers_for_scene(available, threshold - 1);
            assert_eq!(small, adaptive_default_workers(available).min(4));
            assert_eq!(
                adaptive_default_workers_for_scene(available, threshold),
                adaptive_default_workers(available)
            );
            assert_eq!(
                adaptive_default_workers_for_scene(available, 500_000),
                adaptive_default_workers(available)
            );
        }
        assert_eq!(adaptive_default_workers_for_scene(10, 100_000), 4);
        assert_eq!(adaptive_default_workers_for_scene(10, 300_000), 8);
        assert_eq!(adaptive_default_workers_for_scene(10, 500_000), 8);

        // GUI 大场景 cap=6：小场景仍为 4，大场景收敛到 6；低核数仍按可用并行度。
        assert_eq!(
            adaptive_default_workers_for_scene_capped(16, 500_000, 6),
            6
        );
        assert_eq!(
            adaptive_default_workers_for_scene_capped(10, 300_000, 6),
            6
        );
        assert_eq!(
            adaptive_default_workers_for_scene_capped(16, 100_000, 6),
            4
        );
        assert_eq!(adaptive_default_workers_for_scene_capped(4, 500_000, 6), 4);
        assert_eq!(adaptive_default_workers_for_scene_capped(16, 500_000, 0), 1);
    }

    #[test]
    fn explicit_worker_config_ignores_adaptive_cap() {
        let mut pool = StagePool::new(Some(8));
        pool.set_adaptive_worker_cap(2);
        pool.apply_adaptive_scene_size(500_000);
        assert_eq!(pool.workers(), 8);
    }

    #[test]
    fn shard_ranges_cover_input_without_overlap() {
        for len in [0usize, 1, 2, 3, 5, 17, 100] {
            for shards in [1usize, 2, 3, 4, 8] {
                let mut next = 0;
                for shard in 0..shards {
                    let range = shard_range(len, shards, shard);
                    assert_eq!(
                        range.start, next,
                        "分片区间必须首尾相接 len={len} shards={shards}"
                    );
                    assert!(range.start <= range.end);
                    next = range.end;
                }
                assert_eq!(
                    next, len,
                    "分片区间必须完整覆盖输入 len={len} shards={shards}"
                );
            }
        }
    }

    #[test]
    fn stage_pool_result_is_independent_of_worker_count() {
        // 输入故意使用非结合浮点加法：每个单位按分片顺序累加贡献，验证归约顺序不被线程数改变。
        let input: Vec<f32> = (0..257).map(|i| (i as f32) * 0.125 + 0.1).collect();
        let shards = 8usize;
        let run_with = |workers: usize| {
            let pool = StagePool::new(Some(workers));
            assert_eq!(pool.workers(), workers);
            let mut outputs = vec![vec![0.0f32; 3]; shards];
            pool.run_shards(&mut outputs, |shard, out| {
                let range = shard_range(input.len(), shards, shard);
                let mut acc = 0.0f32;
                for &value in &input[range] {
                    // 每个分片内先做固定顺序的累加，并写入独立输出槽。
                    acc += value * (shard as f32 + 1.0);
                }
                out[0] = acc;
                out[1] = shard as f32;
                out[2] = acc * 0.5 + 0.25;
            });
            let mut merged = 0.0f32;
            for out in &outputs {
                merged += out[0] + out[2];
            }
            (outputs, merged.to_bits())
        };

        let baseline = run_with(4);
        for workers in [1usize, 2, 4, 8] {
            assert_eq!(
                run_with(workers),
                baseline,
                "workers={workers} 结果必须一致"
            );
        }
    }
}

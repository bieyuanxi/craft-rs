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

/// 默认阶段并行物理 worker 数（与机器核数无关，保证不同环境调优口径一致）。
pub(crate) const DEFAULT_PARALLEL_WORKERS: usize = 4;
/// 允许配置的最大物理 worker 数（防止误配置造成线程爆炸）。
pub(crate) const MAX_PARALLEL_WORKERS: usize = 16;
/// 物理 worker 数环境变量（未显式配置 `SimConfig::parallel_workers` 时读取；支持 1/2/4/8 等）。
pub(crate) const PARALLEL_WORKERS_ENV: &str = "CRAFT_SIM_WORKERS";

/// 解析物理 worker 数：显式配置优先；否则读取环境变量；最后回退默认 4。
pub(crate) fn resolve_parallel_workers(configured: Option<usize>) -> usize {
    let configured = configured.filter(|&workers| workers > 0);
    let from_env = || {
        std::env::var(PARALLEL_WORKERS_ENV)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|&workers| workers > 0)
    };
    configured
        .or_else(from_env)
        .unwrap_or(DEFAULT_PARALLEL_WORKERS)
        .min(MAX_PARALLEL_WORKERS)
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
    pool: OnceLock<rayon::ThreadPool>,
}

impl StagePool {
    /// 按 `SimConfig::parallel_workers` / 环境变量构造（线程池首次并行执行时惰性初始化）。
    pub(crate) fn new(configured: Option<usize>) -> Self {
        Self::from_workers(resolve_parallel_workers(configured))
    }

    fn from_workers(workers: usize) -> Self {
        Self {
            workers: workers.clamp(1, MAX_PARALLEL_WORKERS),
            pool: OnceLock::new(),
        }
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

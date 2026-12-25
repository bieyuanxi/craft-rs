# Movement 第二轮热路径缓存与冷路径拆分（#112 / PR #113）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-112-movement-hot-cache-cold-split` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | #112 / PR #113 / commit `3e910a2` / `main@64a91c6`（PR #111 合并后） |
| 平台 | macOS 27.0.1 / Apple M4（10 核，4P+6E）/ 16 GB / release（`lto="thin"` + `codegen-units=1`，200 tick） |
| 基线 | `main@64a91c6`；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[分离候选对热冷拆分（#110）](2026-12-24-110-separation-pair-hot-cold.md) |
| 结论 | 100k/300k/500k movement avg **-4.6% / -6.1% / -6.0%**、movement p95 **-4.4% / -6.6% / -4.6%**、movement p99 **-4.6% / -8.2% / -5.6%**、tick avg **-0.9% / -2.4% / -3.0%**、tick p95 **-1.9% / -4.1% / -2.6%**；10k 无实质变化（噪声内）；四档 `state_hash` 不变，RSS/其他阶段基本不变 |

## 背景与发现

PR #111 合并后，macOS 300k/500k 中 movement 成为最大单一阶段（约 38%～39% tick），100k 约 37.5%。在 `main@64a91c6` 上重新 `sample` alpha_500k release 进程，movement 样本自热点约为：

- 并行移动闭包内联主循环 ~35.5%；
- `steer_unit_internal` ~18.2%、`try_move_xz_segment` ~6.9%；
- `FlowOpt::step_at`（流场方向查询）~5.3%、`try_move_xz_cached` ~4.5%；
- `walkable_cell_at_world` ~4.5%、`apply_steer_move` ~4.4%、`acquire_auto` ~3.9%；
- `clamp_to_map_with_margin` ~3.3%、`atan2f`/`smooth_yaw` ~6.4%。

结合代码分析：无目标小队 `acquire_auto` 快路径仍为 out-of-line 调用；同小队连续单位通常共享流场采样格但每次仍重复 `flow.step_at` 方向查询；`try_move_xz_cached/try_move_xz_segment/steer_unit_internal` 包含大步长、滑动、垂直回退等冷分支，增大热路径代码体积。

## 改动

- `acquire_auto` 标记 `#[inline(always)]`（仅无目标小队快速返回路径进入调用点；`acquire_auto_slow` 保持独立 out-of-line）；
- `OptFlow::step_at` 增加分片内 `(流场目标格, 采样格) -> (可达, 方向)` 结果缓存；缓存 miss 仍按原语义记录 `first_miss`；
- `try_move_xz_cached` 的大步长多段推进移入 `#[inline(never)] try_move_xz_long`；
- `try_move_xz_segment` 的直接目标通过快路径保留，阻挡时的 X/Z 滑动移入 `#[inline(never)] try_move_xz_segment_slide`；
- `steer_unit_internal` 初始位移受阻后的流场重试与垂直滑动整段移入 `#[inline(never)] steer_blocked_fallback`；
- 所有几何/流场判断与浮点运算顺序保持不变，无新持久缓冲（RSS 不变）。

### 负向试验（未保留）

- 探针点缓存（包围盒/标签）使移动阶段约 +2%～3% 回退（steer 内联/寄存器压力）；
- `d_ft` 平方距离带余量快速判定同样回退；
- `clamp_to_map` / `walkable_cell_at_world` 强制内联、MoveView 预计算地图边界均回退；
- `UnitStats` 引用化收益 <1% 且扩大跨文件 diff，未保留。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；200 tick；
- 基线：`main@64a91c6` release `craft-tools`；优化：PR #113 commit `3e910a2` release `craft-tools`；
- A/B 口径：同机交替运行（10k/100k/300k 各 5 次、500k 3 次取中位数）；配置冷却/无其他构建抢占用例；
- 官方烟测：`SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1`，四档独立进程校验 `--expect-hash`；
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/300k.json

TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 \
  OUT_DIR=target/perf-bench/move-r2 bash scripts/perf_bench.sh
```

## 结果

### A/B 中位数（同机交替，200 tick）

| 场景 | 指标 | 基线 `main@64a91c6` | 优化 `3e910a2` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | movement avg / p95 / p99 | 0.398 / 0.411 / 0.425 ms | 0.400 / 0.420 / 0.429 ms | +0.6% / +2.2% / +0.9%（噪声内） |
| 10k | tick avg / p95 / p99 | 0.589 / 0.663 / 0.700 ms | 0.592 / 0.660 / 0.693 ms | +0.6% / -0.3% / -1.0%（噪声内） |
| 100k | movement avg / p95 / p99 | 0.986 / 1.468 / 1.755 ms | 0.940 / 1.403 / 1.673 ms | **-4.6% / -4.4% / -4.6%** |
| 100k | tick avg / p95 / p99 | 2.599 / 3.255 / 3.495 ms | 2.576 / 3.194 / 3.532 ms | **-0.9% / -1.9% / +1.0%*** |
| 300k | movement avg / p95 / p99 / max | 3.187 / 4.508 / 5.038 / 12.174 ms | 2.993 / 4.212 / 4.623 / 11.927 ms | **-6.1% / -6.6% / -8.2% / -2.0%** |
| 300k | tick avg / p95 / p99 / max | 8.155 / 9.990 / 10.579 / 21.929 ms | 7.958 / 9.582 / 9.965 / 21.477 ms | **-2.4% / -4.1% / -5.8% / -2.1%** |
| 500k | movement avg / p95 / p99 / max | 5.314 / 7.488 / 7.940 / 20.005 ms | 4.994 / 7.141 / 7.495 / 19.398 ms | **-6.0% / -4.6% / -5.6% / -3.0%** |
| 500k | tick avg / p95 / p99 / max | 13.868 / 16.304 / 17.344 / 35.868 ms | 13.457 / 15.880 / 16.605 / 34.846 ms | **-3.0% / -2.6% / -4.3% / -2.8%** |

\* 100k tick p99 单样本尾部差异（movement p99 实际 -4.6%）；RSS 基本不变（例：100k `197,760→197,824 KB`、300k `564,464→564,336 KB`、500k `922,432→922,592 KB`）；separation/acquire/combat 均在噪声内（例 300k separation `2.739→2.726ms`、acquire `1.049→1.042ms`、combat `0.883→0.906ms`）；10k 为小基数噪声波动。

### 官方 `perf_bench.sh` 单次复测（`SKIP_GUI=1`，headless 四档）

| 场景 | tick avg / p95 / p99 / max | movement avg / p95 / p99 / max | separation avg | acquire avg | combat avg | RSS | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k | 0.633 / 0.752 / 0.859 / 2.601 ms | 0.428 / 0.512 / 0.586 / 1.592 ms | 0.135 ms | 0.032 ms | 0.032 ms | 32,304 KB | `0x30e917f82dc33578` |
| 100k | 2.450 / 3.032 / 3.279 / 7.295 ms | 0.890 / 1.381 / 1.467 / 3.736 ms | 0.967 ms | 0.283 ms | 0.238 ms | 197,728 KB | `0x4dafb9161cf16962` |
| 300k | 8.026 / 9.543 / 11.585 / 20.933 ms | 3.035 / 4.325 / 4.804 / 11.682 ms | 2.747 ms | 1.047 ms | 0.890 ms | 563,952 KB | `0x21b1c221c5283507` |
| 500k | 13.375 / 15.693 / 16.779 / 35.511 ms | 4.942 / 7.089 / 7.356 / 19.536 ms | 4.520 ms | 1.838 ms | 1.505 ms | 922,272 KB | `0x34f5a66f9d2facc3` |

- `VERIFY_HASH=1` 四档独立进程校验通过；`summary.json`：`passed=true`、`failures=[]`。
- 本轮官方单次运行环境略慢于此前基线，绝对数值受环境波动；以同机交替 A/B 为准。

## 对比与结论

- 达到 movement 第二阶段收益：100k/300k/500k movement avg `-4.6% / -6.1% / -6.0%`、p95 `-4.4% / -6.6% / -4.6%`、p99 `-4.6% / -8.2% / -5.6%`；tick avg `-0.9% / -2.4% / -3.0%`、tick p95 `-1.9% / -4.1% / -2.6%`；
- 10k 不走并行分片（沿用原串行路径），结果在噪声内无实质变化；
- 后续可继续评估 8-worker 配置（同机 4→8 worker：300k tick 约 -5.6%、500k 约 -6.5%，需配合 GUI 与 Windows 复测）以及 separation 快照/网格构建并行化。

## 确定性与注意事项

- 四档 macOS `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外确定性通过：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`、`fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x8a96262553b5d3b4`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`；`CRAFT_SIM_WORKERS=1/4/8` alpha_300k 200t 哈希一致（`0x21b1c221c5283507`）；
- 校验通过：`cargo test --offline --workspace`（`craft-sim` 34 lib + 81 integration 等）、`cargo clippy --offline -p craft-sim --lib -- -D warnings`、`python3 scripts/perf_records.py check`、`git diff --check`；
- Windows 复测待 PR 评论补充；跨平台数值/哈希仅作平台内比较。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [分离候选对热冷拆分（#110）](2026-12-24-110-separation-pair-hot-cold.md)
- [战斗无目标快路径与索敌网格并行重建（#108）](2026-12-24-108-acquire-combat-fastpath.md)
- [并行移动分片缓存与导航/索敌热路径优化（#98）](2026-12-24-98-movement-parallel-cache.md)
- [性能记录规范](../README.md)

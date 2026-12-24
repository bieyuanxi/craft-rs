# 分离候选对热冷路径拆分与强制内联快速拒绝（#110 / PR #111）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-110-separation-pair-hot-cold` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | #110 / PR #111 / commit `8ac87f7` / `main@60d3984`（PR #109 合并后） |
| 平台 | macOS 27.0.1 / Apple M4（10 核，4P+6E）/ 16 GB / release（`lto="thin"` + `codegen-units=1`，200 tick） |
| 基线 | `main@60d3984`；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[分离快照优化（#100）](2026-12-24-100-separation-geometry-snapshot.md) |
| 结论 | 100k/300k/500k separation avg **-19.8% / -19.7% / -19.0%**、separation p95 **-19.0% / -18.7% / -16.1%**、tick avg **-8.7% / -7.5% / -7.1%**、tick p95 **-7.8% / -7.6% / -9.3%**；10k separation -16.3%、tick -5.3%；四档 `state_hash` 不变，RSS/movement/acquire/combat 基本不变 |

## 背景与发现

PR #109 合并后，separation 仍是 100k～500k 最大阶段（约 38%～44% tick）。重新做临时子阶段计时（`CRAFT_SEP_SUB`，已移除）：

| 场景 | separation 总耗时 | 快照构建 | 网格构建 | 邻格累积 | apply |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100k | 1.09 ms | 0.21 ms | 0.26 ms | 0.55 ms | 0.06 ms |
| 300k | 3.17 ms | 0.69 ms | 0.83 ms | 1.39 ms | 0.22 ms |
| 500k | 5.39 ms | 1.20 ms | 1.39 ms | 2.39 ms | 0.36 ms |

同时临时计数（已移除）显示候选对与真实重叠比例很低：

- 100k：~342k 候选/tick，~1.4k 重叠（0.41%）；
- 300k：~1.51M 候选/tick，~5.0k 重叠（0.33%）；
- 500k：~2.52M 候选/tick，~8.0k 重叠（0.32%）。

`accumulate_sep_pair` 原先包含完整重叠位移与动量碰撞慢路径（`sqrt`、`Unit` 查询、质量/伤害/士气等），整个函数未在热点循环中内联；每 tick 数百万候选对（99.6% 以上仅做半径/距离拒绝）承担函数调用与代码体积成本。

## 改动

- 将 `accumulate_sep_pair` 拆为热/冷两层（`crates/craft-sim/src/separation.rs`）：
  - `accumulate_sep_pair` 标记 `#[inline(always)]`，仅计算 `min_dist`、位置差与平方距离并快速拒绝；
  - `accumulate_sep_pair_overlap` 标记 `#[inline(never)]`，承载罕见重叠分支的位移/动量碰撞/伤害计算，并复用已计算的 `min_dist / offset / d2`；
- 候选对筛选表达式、重叠与碰撞浮点表达式、写入顺序、网格遍历/分片归约顺序完全不变；
- 无 API/数据布局变更、无新缓冲/RSS 变化。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；200 tick；
- 基线：`main@60d3984` release `craft-tools`；优化：PR #111 commit `8ac87f7` release `craft-tools`；
- A/B 口径：同机交替运行（10k/100k/300k 各 5 次、500k 3 次取中位数）；
- 官方烟测：`SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1`，四档独立进程校验 `--expect-hash`；
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/300k.json

TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 \
  OUT_DIR=target/perf-bench/sep-hotloop bash scripts/perf_bench.sh
```

## 结果

### A/B 中位数（同机交替，200 tick）

| 场景 | 指标 | 基线 `main@60d3984` | 优化 `8ac87f7` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | separation avg / p95 / p99 / max | 0.149 / 0.190 / 0.208 / 0.367 ms | 0.125 / 0.167 / 0.192 / 0.369 ms | **-16.3% / -11.7% / -7.8% / +0.5%*** |
| 10k | tick avg / p95 / p99 / max | 0.645 / 0.716 / 0.741 / 1.559 ms | 0.611 / 0.680 / 0.698 / 1.582 ms | **-5.3% / -5.0% / -5.9% / +1.5%*** |
| 100k | separation avg / p95 / p99 / max | 1.168 / 1.322 / 1.452 / 2.321 ms | 0.937 / 1.071 / 1.166 / 2.121 ms | **-19.8% / -19.0% / -19.7% / -8.6%** |
| 100k | tick avg / p95 / p99 / max | 2.609 / 3.288 / 3.480 / 7.496 ms | 2.382 / 3.031 / 3.265 / 7.316 ms | **-8.7% / -7.8% / -6.2% / -2.4%** |
| 300k | separation avg / p95 / p99 / max | 3.208 / 3.601 / 3.828 / 5.959 ms | 2.576 / 2.926 / 3.158 / 5.006 ms | **-19.7% / -18.7% / -17.5% / -16.0%** |
| 300k | tick avg / p95 / p99 / max | 8.277 / 10.117 / 10.494 / 21.912 ms | 7.656 / 9.349 / 9.678 / 20.979 ms | **-7.5% / -7.6% / -7.8% / -4.3%** |
| 500k | separation avg / p95 / p99 / max | 5.431 / 5.999 / 6.702 / 10.008 ms | 4.397 / 5.034 / 5.559 / 8.455 ms | **-19.0% / -16.1% / -17.0% / -15.5%** |
| 500k | tick avg / p95 / p99 / max | 14.204 / 17.196 / 17.806 / 37.052 ms | 13.190 / 15.596 / 16.444 / 35.130 ms | **-7.1% / -9.3% / -7.6% / -5.2%** |

\* 10k max 为小基数单样本抖动，avg/p95/p99 与 separation 各分位均改善；movement/acquire/combat 在噪声内（例：300k movement `2.969→3.002ms`、acquire `0.973→0.973ms`、combat `0.823→0.817ms`）；RSS 不变（例：100k `197,696→197,776KB`、300k `564,544→564,528KB`、500k `922,368→922,384KB`）。

### 官方 `perf_bench.sh` 单次复测（`SKIP_GUI=1`，headless 四档）

| 场景 | tick avg / p95 / p99 / max | separation avg / p95 / p99 / max | movement avg | acquire avg | combat avg | RSS | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k | 0.589 / 0.662 / 0.686 / 1.720 ms | 0.127 / 0.174 / 0.190 / 0.439 ms | 0.398 ms | 0.028 ms | 0.030 ms | 31,472 KB | `0x30e917f82dc33578` |
| 100k | 2.366 / 2.990 / 3.219 / 7.384 ms | 0.923 / 1.036 / 1.109 / 2.150 ms | 0.888 ms | 0.266 ms | 0.219 ms | 197,744 KB | `0x4dafb9161cf16962` |
| 300k | 7.624 / 9.253 / 9.603 / 21.059 ms | 2.575 / 2.885 / 3.100 / 5.144 ms | 2.971 ms | 0.969 ms | 0.814 ms | 564,608 KB | `0x21b1c221c5283507` |
| 500k | 13.059 / 15.530 / 16.103 / 35.147 ms | 4.361 / 4.947 / 5.325 / 8.736 ms | 4.986 ms | 1.751 ms | 1.415 ms | 922,400 KB | `0x34f5a66f9d2facc3` |

- `VERIFY_HASH=1` 四档独立进程校验通过；`summary.json`：`passed=true`、`failures=[]`。

## 对比与结论

- 达到目标：100k/300k/500k separation avg -19%～-20%、p95 -16%～-19%、tick avg -7.1%～-8.7%、tick p95 -7.6%～-9.3%；10k 同步改善 -5.3%；
- 收益来自候选对热路径代码生成/调用开销消除：99.6%+ 候选对只走内联半径/平方距离拒绝，罕见重叠慢路径保持 out-of-line，代码体积不再进入每个邻格内层循环；
- 后续可继续针对 remaining snapshot（500k ~1.2ms）与单遍网格构建（~1.4ms）做并行化/布局优化，或继续 movement 深度优化。

## 确定性与注意事项

- 四档 macOS `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外确定性通过：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`、`fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x8a96262553b5d3b4`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`；`CRAFT_SIM_WORKERS=1/4/8` alpha_300k 200t 哈希一致（`0x21b1c221c5283507`）；
- 校验通过：`cargo test --offline --workspace`、`cargo clippy --offline -p craft-sim --lib -- -D warnings`、`python3 scripts/perf_records.py check`、`git diff --check`；
- `accumulate_sep_pair_overlap` 显式 `#[inline(never)]`，避免不同平台 LTO 再次把慢路径内联进热点循环导致 codegen 回退；
- Windows 复测待 PR 评论补充；跨平台数值/哈希仅作平台内比较。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [战斗无目标快路径与索敌网格并行重建（#108）](2026-12-24-108-acquire-combat-fastpath.md)
- [分离阶段几何快照压缩与单遍网格构建（#100）](2026-12-24-100-separation-geometry-snapshot.md)
- [性能记录规范](../README.md)

# 分离阶段几何快照压缩与单遍网格构建（#100 / PR #101）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-100-separation-geometry-snapshot` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | #100 / PR #101 / commit `550bb23` / `main@994ca84`（PR #99 合并后） |
| 平台 | macOS 27.0.1 / Apple M4（10 核，4P+6E）/ 16 GB / release；Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）/ release（均为 `lto="thin"` + `codegen-units=1`，200 tick） |
| 基线 | `main@994ca84`；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[移动热路径优化（#98）](2026-12-24-98-movement-parallel-cache.md) |
| 结论 | macOS：100k/300k/500k separation avg **-13.6% / -13.0% / -11.5%**、separation p95 **-13.2% / -12.0% / -10.8%**、tick avg **-5.3% / -4.2% / -2.8%**、tick p95 **-4.8% / -2.1% / -1.9%**；10k separation -9.4%、tick -2.1%。Windows 复测（`4f568c6`）：100k/300k/500k separation avg **-10.3% / -11.4% / -9.6%**、separation p95 **-8.3% / -8.0% / -9.9%**、tick avg **-6.4% / -4.7% / -3.8%**、tick p95 **-6.8% / -7.2% / -3.3%**，300k tick p99 **-22.0%**；双平台各档 `state_hash` 逐位不变、RSS 下降（Windows 500k -14.5 MB）、movement 不变 |

## 背景与发现

#98 合并后，对 alpha_300k/500k 的 separation 做临时子阶段计时（`CRAFT_SEP_SUB`，200 tick，已移除），发现串行部分占大头：

| 场景 | 总 separation | 单位快照 | 网格构建 | 邻格累积（并行） | apply |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100k | 1.22 ms | 0.28 ms | 0.38 ms | 0.49 ms | 0.07 ms |
| 300k | 3.62 ms | 0.91 ms | 1.15 ms | 1.31 ms | 0.23 ms |
| 500k | 6.08 ms | 1.57 ms | 1.88 ms | 2.22 ms | 0.38 ms |

- `SepUnit` 原先每 tick 为全部存活单位拷贝半径/质量/速度/阵营/兵种/冷却/动量/击退等约 40B 冷字段（500k 约 28MB 快照），但热路径候选对筛选只需要位置/半径；冷字段仅在真实重叠/碰撞时才会用到；
- `SepGrid::build` 先写临时 `dense_cells` 再逆序重建链表：需要两遍扫描（500k 两遍）并额外读写 2MB 临时数组。

同时做了 macOS 逐 tick 阶段联合采样（临时 `CRAFT_TAIL_DUMP`，200 tick，已移除）：

- mac 上 tick p95 的尾部与 movement 高度相关（100k corr 0.94、300k 0.92、500k 0.90）；300k tick p95 时段 movement 4.48ms + separation 3.70ms；500k movement 7.59ms + separation 6.13ms；
- 因此 compression 目标优先降低 separation 串行快照/构建成本，兼顾均值与尾部分位。

## 改动

- **SepUnit 56B → 16B**（`pos: Vec2`、`radius: f32`、`unit_idx: u32`）：
  - 快照构建循环不再读取/拷贝 quality/speed/team/kind/impact_cooldown/momentum/knockback；
  - `accumulate_sep_pair` 仅在半径判定确认重叠后，才按 `unit_idx` 读取原始 `Unit` 的 mass/team/kind/cooldown/momentum/speed；`apply_separation` 从仍存活的原始单位读取 kind/mass/speed/knockback（`active_dense` 每个单位只处理一次，读取时刻与原快照一致）；
  - 所有算式与求值顺序保持不变，避免浮点结果变化；
- **SepGrid 单遍桶链表构建**：
  - 移除 `dense_cells` 数组与第二遍逆序扫描；新增每格 `tails: Vec<u32>`；按稠密下标升序单遍将单位追加到所在格尾部：`heads[cell]` 记录首项、`tails[cell]` 记录尾项、`next[tail]=idx`；
  - 保持 bucket 内稠密下标升序、`touched` 首次出现顺序与后续邻格遍历/浮点累加顺序逐位一致；每个 tick 仍只重置上一 tick `touched` 的 heads，geometry 变化时才重建 heads/tails；
- 更新 `compact_neighbor_scan_matches_wide_scan_and_skips_only_non_overlap_cells` 与 `sparse_accum_matches_dense_for_overlapping_units` 单测，通过真实 `SimWorld` 单位提供碰撞字段，继续验证 compact/wide、dense/sparse 累积逐位一致。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；`rustc 1.100.1 (20ddd0171)`、`cargo 1.100.1 (3acc79c0c)`；release `lto="thin"` + `codegen-units=1`；200 tick；
- A/B 口径：同机交替运行基线 `main@994ca84` release `craft-tools` 与 PR `550bb23`（10k/100k/300k 各 5 次、500k 3 次取中位数）；
- 官方烟测：`SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1`，四档独立进程校验 `--expect-hash`；
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/300k.json

TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 \
  OUT_DIR=target/perf-bench/sep-snapshot bash scripts/perf_bench.sh
```

## 结果

### A/B 中位数（同机交替，200 tick）

| 场景 | 指标 | 基线 `main@994ca84` | 优化 `550bb23` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | separation avg / p95 / p99 / max | 0.155 / 0.196 / 0.217 / 0.376 ms | 0.141 / 0.184 / 0.209 / 0.400 ms | **-9.4%** / -6.3% / -3.4% / +6.3%* |
| 10k | tick avg / p95 / p99 / max | 0.683 / 0.753 / 0.783 / 1.629 ms | 0.669 / 0.746 / 0.772 / 1.659 ms | -2.1% / -1.0% / -1.4% / +1.8%* |
| 100k | separation avg / p95 / p99 / max | 1.237 / 1.423 / 1.486 / 2.495 ms | 1.068 / 1.236 / 1.339 / 2.353 ms | **-13.6% / -13.2% / -9.9% / -5.7%** |
| 100k | tick avg / p95 / p99 / max | 3.141 / 3.734 / 3.914 / 8.198 ms | 2.973 / 3.554 / 3.703 / 8.098 ms | **-5.3% / -4.8% / -5.4% / -1.2%** |
| 300k | separation avg / p95 / p99 / max | 3.714 / 4.220 / 4.417 / 6.754 ms | 3.230 / 3.715 / 4.133 / 5.977 ms | **-13.0% / -12.0% / -6.4% / -11.5%** |
| 300k | tick avg / p95 / p99 / max | 9.938 / 11.487 / 12.042 / 23.387 ms | 9.523 / 11.247 / 11.667 / 22.618 ms | **-4.2% / -2.1% / -3.1% / -3.3%** |
| 500k | separation avg / p95 / p99 / max | 6.147 / 6.789 / 7.123 / 11.477 ms | 5.437 / 6.058 / 6.427 / 9.951 ms | **-11.5% / -10.8% / -9.8% / -13.3%** |
| 500k | tick avg / p95 / p99 / max | 16.603 / 19.049 / 19.830 / 38.866 ms | 16.133 / 18.691 / 19.250 / 37.496 ms | **-2.8% / -1.9% / -2.9% / -3.5%** |

\* 10k max 为小基数单样本长尾抖动（p95/p99 与均值均改善）；RSS 下降：100k `196,672→195,264 KB`、300k `564,784→557,344 KB`、500k `923,184→911,040 KB`；movement avg 噪声内不变（0.932→0.929 / 3.119→3.128 / 5.120→5.180 ms）。

### 官方 `perf_bench.sh` 单次复测（`SKIP_GUI=1`，headless 四档）

| 场景 | tick avg / p95 / p99 / max | separation avg / p95 / p99 / max | movement avg | RSS | state_hash |
| --- | ---: | ---: | ---: | ---: | --- |
| 10k | 0.641 / 0.714 / 0.759 / 1.730 ms | 0.148 / 0.188 / 0.213 / 0.434 ms | 0.403 ms | 31,488 KB | `0x30e917f82dc33578` |
| 100k | 3.097 / 3.647 / 4.618 / 7.712 ms | 1.133 / 1.355 / 1.537 / 2.258 ms | 0.978 ms | 195,296 KB | `0x4dafb9161cf16962` |
| 300k | 9.501 / 11.079 / 11.358 / 22.644 ms | 3.225 / 3.657 / 4.058 / 6.091 ms | 3.102 ms | 556,992 KB | `0x21b1c221c5283507` |
| 500k | 16.048 / 18.542 / 19.128 / 37.966 ms | 5.402 / 5.937 / 6.413 / 10.065 ms | 5.170 ms | 911,024 KB | `0x34f5a66f9d2facc3` |

- `VERIFY_HASH=1` 四档独立进程校验通过；`summary.json`：`passed=true`、`failures=[]`。

## 对比与结论

- 达到目标：100k/300k/500k separation avg `-13.6% / -13.0% / -11.5%`、separation p95 `-13.2% / -12.0% / -10.8%`，tick avg `-5.3% / -4.2% / -2.8%`；10k separation -9.4%、tick -2.1%；
- 复测观察到与 movement 优化相同的尾部分数传导差异：#99 之后 300k/500k 的 sep p95 下降 10%～12%，但 tick p95 只下降约 2%；mac 逐 tick 联合采样显示 300k/500k tick p95 仍同时受 movement（该时段约 4.5～7.6ms）与 separation（约 3.7～6.1ms）共同影响，尾部不是单一阶段边际 p95 的简单相加。后续压低 tick p95 需要同时降低 movement/separation 尾部的同步性，并用逐 tick 阶段联合数据验证（Windows 侧待补充完整 stage_ms p95/p99 或逐 tick 样本）。

## Windows 复测（PR #101 评论，最终提交 `4f568c6`）

- 环境：Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；基线 `main@994ca84`，PR `4f568c6`（代码 `550bb23`）；200 tick；
- 基础检查：
  - `cargo check --offline --workspace --all-targets` 通过；
  - `cargo test --offline --workspace`：**287 passed / 0 failed / 1 ignored doc-test**（`craft-sim` 33 lib + 81 integration、`craft-nav` 19 等）；
  - `cargo clippy --offline -p craft-sim --lib -- -D warnings` 通过；
  - `cargo build --release --offline --bin craft-tools` 成功；
  - `scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales -VerifyHash`：**PASS**（`passed=true`、`failures=[]`，四档 `--expect-hash` 通过）。
- A/B 口径：基线与 PR release 二进制同机交替 5 次取中位数（200 tick）。

| 场景 | sep avg 基线→PR | sep p95 | sep p99 | sep max | tick avg | tick p95 | tick p99 | tick max | RSS 基线→PR |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.378 → **0.361 ms（-4.6%）** | 0.524 → 0.540 ms（+3.1%） | 0.639 → 0.632 ms（-1.1%） | 2.343 → 2.196 ms（-6.3%） | 1.877 → **1.849 ms（-1.5%）** | 2.481 → 2.404 ms（-3.1%） | 2.822 → 2.832 ms（+0.3%） | 5.996 → 5.596 ms（-6.7%） | 33,656 → 33,912 KB（+0.8%） |
| 100k | 4.181 → **3.750 ms（-10.3%）** | 5.294 → **4.857 ms（-8.3%）** | 6.286 → 5.383 ms（-14.4%） | 7.753 → 7.732 ms（-0.3%） | 9.837 → **9.205 ms（-6.4%）** | 12.301 → **11.470 ms（-6.8%）** | 13.732 → 13.533 ms（-1.5%） | 23.485 → 23.279 ms（-0.9%） | 195,964 → 194,900 KB（-1.1 MB） |
| 300k | 11.493 → **10.184 ms（-11.4%）** | 14.204 → **13.066 ms（-8.0%）** | 17.933 → 13.994 ms（-22.0%） | 20.736 → 18.241 ms（-12.0%） | 27.721 → **26.418 ms（-4.7%）** | 34.476 → **31.998 ms（-7.2%）** | 47.295 → 36.897 ms（-22.0%） | 62.232 → 60.127 ms（-3.4%） | 561,196 → 552,300 KB（-8.9 MB） |
| 500k | 18.342 → **16.589 ms（-9.6%）** | 23.508 → **21.175 ms（-9.9%）** | 25.464 → 23.907 ms（-6.1%） | 33.124 → 30.344 ms（-8.4%） | 45.949 → **44.188 ms（-3.8%）** | 55.036 → **53.240 ms（-3.3%）** | 63.067 → 69.629 ms（+10.4%*） | 101.684 → 101.597 ms（-0.1%） | 904,396 → 889,908 KB（-14.5 MB） |

- movement 噪声内不变：10k `1.200→1.203`、100k `2.665→2.612`、300k `7.554→7.491`、500k `12.641→12.587 ms`，无阶段串扰；
- \* 500k tick p99 中位数 +10.4% 为长尾采样波动（5 次样本：基线 58.73～75.45ms、PR 58.36～72.89ms，区间重叠；p95 与 separation 全分位均改善）；10k separation p95 +3.1%、tick p99 +0.3% 属小基数波动，均值/p95/其他分位均无回退；
- Windows 确定性：四档 `state_hash` 与基线一致（10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`）；`CRAFT_SIM_WORKERS=1/4/8` 下 100k/300k `--expect-hash` 全部通过；额外场景一致：`alpha_100k_all_kinds` 400t `0x226c28e0aa335923`、`fire_pot_demo` 400t `0x43bf4d999a228651`、`horse_archer_demo` 400t `0x905408cdf93ea07d`、`rose_knight_spin_demo` 400t `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x6514761da1cf8c84`；
- 结论：Windows 侧复测通过，无系统回退；300k tick p95 -7.2%、p99 -22.0% 验证 separation 尾部优化在 Windows 上也明显压低 tick 尾部。

## 确定性与注意事项

- 四档 macOS `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- `SepUnit` 压缩只移除快照冗余字段，碰撞/apply 读取原单位字段与旧快照同值、同顺序；`SepGrid` 单遍追加保持每个 bucket 的稠密下标升序与 touched 首次出现顺序；
- 额外场景与长跑哈希一致：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`（tick avg 3.640→3.466 ms、sep 1.614→1.446 ms）、`fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x8a96262553b5d3b4`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`（tick avg 4.112→3.960 ms、sep 1.853→1.706 ms）；
- `CRAFT_SIM_WORKERS=1/4/8` alpha_300k 200t 哈希一致，separation avg 基线→优化：`6.232→5.908` / `3.690→3.220` / `3.749→3.265 ms`；
- 校验通过：`cargo test --offline --workspace`、`cargo clippy --offline -p craft-sim --lib -- -D warnings`、`python3 scripts/perf_records.py check`、`git diff --check`；Windows 已在 `4f568c6` 完成复测并通过（见上）；跨平台数值/哈希仅作平台内比较。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [并行移动分片缓存与导航/索敌热路径优化（#98）](2026-12-24-98-movement-parallel-cache.md)
- [分离阶段大网格紧凑四邻域扫描（#96）](2026-12-24-96-separation-compact-neighbors.md)
- [性能记录规范](../README.md)

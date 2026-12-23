# 移动阶段确定性并行化（#68）基线复测

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-22-68-movement-parallel` |
| 类型 | 性能优化 |
| 日期 | 2026-12-22 ~ 2026-12-23 |
| 关联 | #68 / PR #75；回退修复 commit `1e9f0ce` |
| 平台 | macOS / Apple M4；Windows 10 / Ryzen 7 6800H / RTX 3060 Laptop |
| 基线 | `main@afbdea8`（[相机修复回归复测](2026-12-22-camera-nonsquare-regression.md)） |
| 结论 | 100k/300k/500k movement avg 降至基线约 53%～58%，四档 `state_hash` 不变；10k 串行回退经 `1e9f0ce` 修复后消除 |

`#68`（`perf/issue-68-movement-parallel`，基于相机修复后的 `main@afbdea8`）将 `update_ai_and_movement` 按连续同阵营块并行计算并保持 `state_hash` 不变；同机复测结果如下（macOS / Apple M4，10 核，16 GB，rustc 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick，2026-12-22，3 次运行中位数，`--expect-hash` 重复校验通过）。

采集命令：

```bash
TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

## Headless 四档复测（3 次运行中位数）

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 0.849 | 0.769 | 0.885 | 2.586 | 2.794 | 30,016 | 25.7 | 177.3 | 9,904 | `[5000, 4904, 0]` | `0x30e917f82dc33578` |
| 100k (`alpha_100k.ron`) | 5.259 | 4.501 | 12.305 | 12.988 | 13.891 | 193,408 | 148.0 | 1128.7 | 99,905 | `[5000, 49971, 44934]` | `0x4dafb9161cf16962` |
| 300k (`alpha_300k.ron`) | 19.213 | 16.493 | 43.483 | 45.260 | 46.120 | 551,424 | 500.8 | 4080.4 | 299,411 | `[14988, 149759, 134664]` | `0x21b1c221c5283507` |
| 500k (`alpha_500k.ron`) | 31.848 | 27.646 | 72.832 | 76.180 | 77.870 | 890,352 | 867.5 | 6769.4 | 499,317 | `[24997, 249846, 224474]` | `0x34f5a66f9d2facc3` |

> `state_hash`、`alive_units`、`alive_by_kind` 与 [高量级首轮基线](2026-12-22-highscale-300k-500k-baseline.md) / [相机修复回归](2026-12-22-camera-nonsquare-regression.md) 完全一致；1/2/4/8 worker 下 100k/300k 哈希均一致（1/2/4/8 worker movement avg：100k `3.884/2.399/1.740/1.663 ms`，300k `12.271/7.999/6.283/5.495 ms`，单次参考）。

与[相机修复回归复测](2026-12-22-camera-nonsquare-regression.md)基线（同机单次运行）对比：

| 场景 | movement avg 基线 → #68 后 | 比例 | movement p95 基线 → #68 后 | tick avg 基线 → #68 后 | tick p95 基线 → #68 后 |
| --- | --- | ---: | --- | --- | --- |
| 10k | 0.505 → 0.512 ms | 101.4% | 0.505 → 0.469 ms | 0.874 → 0.849 ms（-2.9%） | 0.960 → 0.885 ms |
| 100k | 3.245 → 1.779 ms | **54.8%**（≤60%） | 9.685 → 8.573 ms | 6.874 → 5.259 ms（-23.5%） | 13.492 → 12.305 ms |
| 300k | 10.301 → 5.987 ms | **58.1%** | 33.174 → 29.936 ms | 23.895 → 19.213 ms（-19.6%） | 46.978 → 43.483 ms |
| 500k | 16.527 → 9.603 ms | **58.1%** | 54.698 → 50.268 ms | 39.509 → 31.848 ms（-19.4%） | 77.927 → 72.832 ms |

300k / 500k 分阶段耗时（#68 后 3 次运行中位数，单位 ms，`snapshot` 不计入 `tick_ms`）：

| 场景 | 阶段 | avg | p50 | p95 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 300k | AI | 0.076 | 0.012 | 0.355 | 0.479 | 0.533 |
| 300k | 索敌 acquire | 1.271 | 1.242 | 1.458 | 1.627 | 2.292 |
| 300k | 移动 movement | 5.987 | 3.293 | 29.936 | 32.079 | 32.429 |
| 300k | 分离 separation | 8.534 | 8.495 | 8.903 | 9.238 | 11.710 |
| 300k | 战斗 combat | 1.620 | 1.595 | 1.771 | 1.801 | 1.815 |
| 300k | 弹道 projectile | 1.522 | 1.606 | 1.721 | 1.777 | 1.788 |
| 300k | 快照 snapshot | 1.214 | 1.159 | 1.418 | 1.491 | 1.937 |
| 500k | AI | 0.136 | 0.021 | 0.665 | 0.857 | 1.033 |
| 500k | 索敌 acquire | 2.186 | 2.136 | 2.542 | 2.733 | 3.529 |
| 500k | 移动 movement | 9.603 | 5.491 | 50.268 | 53.680 | 55.514 |
| 500k | 分离 separation | 14.342 | 14.284 | 14.865 | 15.305 | 19.573 |
| 500k | 战斗 combat | 2.701 | 2.672 | 2.851 | 2.931 | 2.979 |
| 500k | 弹道 projectile | 2.585 | 2.689 | 2.839 | 2.896 | 2.930 |
| 500k | 快照 snapshot | 1.999 | 1.934 | 2.235 | 2.313 | 3.322 |

> 300k 均值 19.213 ms 处于 32Hz 单步预算 31.25 ms 内（60.6% 预算），但 p95 43.483 ms 仍受 movement 长尾影响；500k 作为压力基线主要开销仍是 separation 14.342 ms 与 movement 9.603 ms。

## Windows 平台复测（补充，2026-12-23）

环境：Windows 10 Home 10.0.19045（Build 19045），AMD Ryzen 7 6800H（8 核 16 线程），15.2 GiB RAM，NVIDIA GeForce RTX 3060 Laptop GPU（驱动 617.42，Vulkan），rustc/cargo 1.100.1（`20ddd0171` / `3acc79c0c`），release `lto="thin"` + `codegen-units=1`，PR commit `0fb8be2`，基线 `main@afbdea8`，200 tick；基线/PR 两个 release `craft-tools` 交替各运行 3 次取中位数。

基础检查：`cargo check --offline --workspace --all-targets` 通过；`cargo test --offline --workspace` **274 passed / 0 failed / 1 ignored doc-test**（新增 `parallel_movement_is_deterministic_across_worker_counts` 通过）；`cargo clippy --offline -p craft-sim -p craft-app -p craft-game --all-targets` 完成，新增移动并行代码无告警（既有告警未改动）；基线/PR release `craft-tools` 构建通过。

采集命令（默认 4 worker；worker 曲线通过 `CRAFT_SIM_WORKERS=1/2/4/8`）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales -VerifyHash
```

`summary.json`：`passed=true`、`failures=[]`，四档 `--expect-hash` 均通过。

Windows Headless 四档（#68 后，3 次交替运行中位数）：

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 2.588 | 2.330 | 3.620 | 6.682 | 8.097 | 32,692 | 74.4 | 539.7 | 9,904 | `[5000, 4904, 0]` | `0xda20d345ebd98766` |
| 100k (`alpha_100k.ron`) | 18.077 | 15.686 | 33.354 | 35.976 | 37.412 | 190,868 | 419.8 | 3946.5 | 99,905 | `[5000, 49971, 44934]` | `0x2e45cc977bdcfc98` |
| 300k (`alpha_300k.ron`) | 57.735 | 51.495 | 102.385 | 108.770 | 118.224 | 541,920 | 1340.7 | 12513.1 | 299,411 | `[14988, 149759, 134664]` | `0x0c46b16abd0d11eb` |
| 500k (`alpha_500k.ron`) | 96.000 | 86.998 | 171.187 | 184.024 | 201.269 | 872,644 | 2466.9 | 20833.0 | 499,317 | `[24997, 249846, 224474]` | `0xdbd22f3293bfd4f6` |

> Windows 四档 `state_hash`、`alive_units`、`alive_by_kind` 与基线 `main@afbdea8` 逐位一致（Windows 平台 hash 本身与 macOS 不同，见[相机修复回归复测](2026-12-22-camera-nonsquare-regression.md)说明）；四档 `--expect-hash` 重复校验通过。

与 Windows 基线 `main@afbdea8` 对比（同机交替 3 次运行中位数）：

| 场景 | movement avg 基线 → #68 后 | 比例 | movement p95 基线 → #68 后 | tick avg 基线 → #68 后 | tick p95 基线 → #68 后 |
| --- | --- | ---: | --- | --- | --- |
| 10k | 1.535 → 1.652 ms | 107.6% | 2.172 → 2.219 ms | 2.439 → 2.588 ms（+6.1%） | 3.377 → 3.620 ms（+7.2%） |
| 100k | 9.480 → 5.134 ms | **54.2%**（≤60%，1.85x） | 22.663 → 20.802 ms | 22.230 → 18.077 ms（-18.7%） | 35.771 → 33.354 ms（-6.8%） |
| 300k | 28.673 → 15.648 ms | **54.6%**（1.83x） | 73.274 → 63.863 ms | 71.042 → 57.735 ms（-18.7%） | 113.697 → 102.385 ms（-9.9%） |
| 500k | 46.309 → 24.772 ms | **53.5%**（1.87x） | 119.719 → 105.468 ms | 116.357 → 96.000 ms（-17.5%） | 188.432 → 171.187 ms（-9.2%） |

> 100k 4-worker movement avg 为基线的 54.2%，满足 ≤60% 验收；300k/500k movement avg 分别降至 54.6%/53.5%，整体 tick avg 下降 17%～19%。
>
> **10k 需关注**：标准 200 tick 口径下 tick avg 回退 +6.1%（2.439 → 2.588 ms），略超 #68「10k 整体 tick 不回退超过 5%」验收线；追加 17 组交替复测中位数 2.411 → 2.548 ms（+5.7%），回退稳定复现，集中在串行回退路径的 movement 阶段（1.535 → 1.652 ms，+7.6%）。1000 tick 长跑则为 3.162 → 3.282 ms（+3.8%，未超 5%）。建议合入前定位该小场景回退。

Windows 1/2/4/8 worker 扩展曲线（`CRAFT_SIM_WORKERS`，200 tick 单次参考；8 组 `--expect-hash` 重复校验全部通过，hash 均与基线一致）：

| workers | 100k movement avg | 100k movement p95 | 300k movement avg | 300k movement p95 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 11.262 | 30.560 | 45.665 | 88.857 |
| 2 | 7.526 | 24.610 | 22.202 | 73.076 |
| 4 | 5.165 | 20.887 | 15.491 | 65.516 |
| 8 | 3.996 | 18.914 | 12.586 | 62.100 |

额外确定性校验（基线/PR 一致）：`alpha_100k_all_kinds.ron` 200 tick → `0x61262ac3c06d3581`；`alpha_100k.ron` 1000 tick → `0x6514761da1cf8c84`（tick avg 22.905 → 18.251 ms，movement avg 8.580 → 3.811 ms）；`alpha_10k.ron` 1000 tick → `0x097f9dc25518d2f2`。

Windows 300k / 500k 分阶段耗时（#68 后 3 次交替运行中位数，单位 ms，`snapshot` 不计入 `tick_ms`）：

| 场景 | 阶段 | avg | p50 | p95 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 300k | AI | 0.322 | 0.052 | 1.346 | 2.218 | 2.716 |
| 300k | 索敌 acquire | 5.150 | 4.943 | 7.130 | 8.573 | 8.797 |
| 300k | 移动 movement | 15.648 | 9.846 | 63.863 | 66.314 | 68.610 |
| 300k | 分离 separation | 26.398 | 25.791 | 31.514 | 33.799 | 37.976 |
| 300k | 战斗 combat | 4.950 | 4.821 | 6.264 | 7.547 | 8.106 |
| 300k | 弹道 projectile | 4.625 | 4.747 | 5.938 | 6.671 | 7.422 |
| 300k | 快照 snapshot | 4.829 | 4.650 | 6.410 | 7.646 | 7.725 |
| 500k | AI | 0.512 | 0.082 | 2.208 | 3.043 | 3.665 |
| 500k | 索敌 acquire | 8.864 | 8.631 | 12.541 | 13.614 | 14.635 |
| 500k | 移动 movement | 24.772 | 16.592 | 105.468 | 112.023 | 118.209 |
| 500k | 分离 separation | 44.184 | 43.069 | 54.705 | 57.483 | 67.700 |
| 500k | 战斗 combat | 8.291 | 8.162 | 10.381 | 12.028 | 12.836 |
| 500k | 弹道 projectile | 7.983 | 8.100 | 9.900 | 10.669 | 11.667 |
| 500k | 快照 snapshot | 8.230 | 8.038 | 10.941 | 11.991 | 12.748 |

> Windows 本机整体耗时约为 macOS M4 的 3 倍左右（硬件/平台差异），但移动阶段并行收益比例与 macOS 一致（约 1.8x）；500k 主要开销为 separation（44.184 ms）与 movement（24.772 ms）。

## Windows 10k 串行路径回退修复复测（commit `1e9f0ce`，2026-12-23）

`1e9f0ce` 恢复小块场景串行移动内联循环后，Windows 同机复测（基线仍为 `main@afbdea8`，release `lto="thin"` + `codegen-units=1`，200 tick）：`cargo check --offline --workspace --all-targets` 通过；`cargo test --offline --workspace` **274 passed / 0 failed / 1 ignored doc-test**；移动并行代码无新增 clippy 告警；release `craft-tools` 构建成功。

10k 200 tick 交替 10 次（基线 vs `1e9f0ce`）：

| 指标 | 基线 `main@afbdea8` | `1e9f0ce` | 变化 |
| --- | --- | --- | ---: |
| tick avg（中位数 / mean / range） | 2.433 / 2.474 / 2.393–2.669 ms | 2.421 / 2.429 / 2.392–2.488 ms | **-0.52%**（mean -1.84%） |
| tick p95（中位数） | 3.206 ms | 3.216 ms | +0.32% |
| movement avg（中位数 / mean） | 1.525 / 1.535 ms | 1.530 / 1.530 ms | +0.35%（mean -0.33%） |
| movement p95（中位数） | 2.068 ms | 2.130 ms | +3.0% |
| state_hash | `0xda20d345ebd98766` | `0xda20d345ebd98766` | 一致 |

> 10k 200 tick `tick avg` 回退由修复前的 +6.1%（追加复测 +5.7%）降至 **-0.52%**，已回到 #68 的 ≤5% 验收线内。`alpha_10k` 1000 tick 交替 3 次：tick avg 中位数 3.201 → 3.215 ms（+0.44%，mean 3.189 → 3.206 ms，+0.54%），movement avg 中位数 1.483 → 1.499 ms（+1.08%），hash `0x097f9dc25518d2f2` 一致。

`1e9f0ce` 四档回归（`perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales -VerifyHash`，`passed=true`、`failures=[]`，四档 `--expect-hash` 重复运行通过）：

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | movement avg / p95 | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |
| 10k | 2.450 | 2.206 | 3.267 | 6.864 | 8.907 | 33,136 | 73.6 | 511.9 | 9,904 | `[5000, 4904, 0]` | 1.534 / 2.087 | `0xda20d345ebd98766` |
| 100k | 18.189 | 16.512 | 33.444 | 36.579 | 38.590 | 190,820 | 425.9 | 3965.9 | 99,905 | `[5000, 49971, 44934]` | 5.153 / 20.852 | `0x2e45cc977bdcfc98` |
| 300k | 57.981 | 51.883 | 104.715 | 113.043 | 135.013 | 541,668 | 1389.0 | 12568.4 | 299,411 | `[14988, 149759, 134664]` | 15.624 / 65.050 | `0x0c46b16abd0d11eb` |
| 500k | 95.852 | 86.178 | 178.935 | 198.279 | 210.654 | 872,512 | 2450.5 | 20810.9 | 499,317 | `[24997, 249846, 224474]` | 24.938 / 108.324 | `0xdbd22f3293bfd4f6` |

> 对比本机 Windows 基线 movement avg：100k `5.153 / 9.480 = 54.4%`、300k `15.624 / 28.673 = 54.5%`、500k `24.938 / 46.309 = 53.8%`，仍满足 ≤60% 验收且与修复前并行收益一致；四档 hash 与 Windows 基线逐位一致。
>
> 1/2/4/8 worker 复核（100k / 300k movement avg）：100k `11.678 / 7.426 / 5.076 / 4.043 ms`，300k `34.756 / 22.260 / 15.267 / 12.318 ms`；8 组 `--expect-hash` 重复校验全部通过，hash 一致。

# 非正方形地图相机修复回归复测

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-22-camera-nonsquare-regression` |
| 类型 | 回归复测 |
| 日期 | 2026-12-22 |
| 关联 | #76 / PR #76；commit `74d74bc` |
| 平台 | macOS 27.0.1 / Apple M4；Windows 10 / Ryzen 7 6800H / RTX 3060 Laptop |
| 基线 | [高量级首轮基线](2026-12-22-highscale-300k-500k-baseline.md) |
| 结论 | 修复非正方形地图相机焦点/边界后 300k/500k 正常入画，四档 `state_hash` 与基线一致；仅涉及 `craft-app` |

`scenes/alpha_300k.ron`（1536×512）与 `scenes/alpha_500k.ron`（2560×512）为非正方形地图。此前 `GameState.map_size` 只保存 `max(size_x, size_z)`，相机/输入按正方形地图处理，导致 300k/500k 初始焦点落在 `(768, y, 768)` / `(1280, y, 1280)`（Z 超出实际 512 地图），相机朝地图外，且平移/指令落点 Z 边界错误。修复将地图尺寸拆为 `map_size_x` / `map_size_z`，相机焦点取 `(size_x/2, ground+1.5, size_z/2)`，平移夹紧与输入落点按 X/Z 分别使用实际边长；视距保持按较大边计算，10k/100k 现有相机参数不变。

下列为本次修复后同机复测结果（macOS / Apple M4，10 核，16 GB，rustc 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick，2026-12-22）：

采集命令：

```bash
TICKS=200 SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

## Headless 四档复测（`--headless --report`，四档 `--expect-hash` 重复运行均通过）

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 0.874 | 0.779 | 0.960 | 2.985 | 3.476 | 29,984 | 49.4 | 182.3 | 9,904 | `[5000, 4904, 0]` | `0x30e917f82dc33578` |
| 100k (`alpha_100k.ron`) | 6.874 | 6.142 | 13.492 | 13.918 | 14.661 | 191,808 | 148.7 | 1453.2 | 99,905 | `[5000, 49971, 44934]` | `0x4dafb9161cf16962` |
| 300k (`alpha_300k.ron`) | 23.895 | 21.394 | 46.978 | 48.687 | 49.755 | 545,536 | 510.0 | 5019.8 | 299,411 | `[14988, 149759, 134664]` | `0x21b1c221c5283507` |
| 500k (`alpha_500k.ron`) | 39.509 | 35.693 | 77.927 | 81.378 | 82.464 | 883,712 | 865.9 | 8300.6 | 499,317 | `[24997, 249846, 224474]` | `0x34f5a66f9d2facc3` |

> 四档 `state_hash`、`alive_units`、`alive_by_kind`（9 槽）与 [高量级首轮基线](2026-12-22-highscale-300k-500k-baseline.md)及修复前一致；修复仅涉及 `craft-app` 相机/输入，不影响 `craft-tools` 无头模拟。耗时差异处于同机运行波动范围（与 [高量级首轮基线](2026-12-22-highscale-300k-500k-baseline.md)同机同口径对比）。

300k / 500k 分阶段耗时（单位 ms，`snapshot` 不计入 `tick_ms`）：

| 场景 | 阶段 | avg | p50 | p95 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 300k | AI | 0.079 | 0.013 | 0.357 | 0.512 | 0.751 |
| 300k | 索敌 acquire | 1.314 | 1.287 | 1.564 | 1.695 | 2.152 |
| 300k | 移动 movement | 10.301 | 7.784 | 33.174 | 35.212 | 35.497 |
| 300k | 分离 separation | 8.893 | 8.794 | 9.688 | 9.880 | 11.985 |
| 300k | 战斗 combat | 1.623 | 1.604 | 1.750 | 1.825 | 1.858 |
| 300k | 弹道 projectile | 1.531 | 1.617 | 1.714 | 1.784 | 1.812 |
| 300k | 快照 snapshot | 1.204 | 1.159 | 1.423 | 1.565 | 1.902 |
| 500k | AI | 0.147 | 0.023 | 0.805 | 0.956 | 1.137 |
| 500k | 索敌 acquire | 2.236 | 2.176 | 2.554 | 2.840 | 3.652 |
| 500k | 移动 movement | 16.527 | 12.749 | 54.698 | 58.625 | 59.459 |
| 500k | 分离 separation | 14.959 | 14.929 | 15.646 | 16.134 | 19.899 |
| 500k | 战斗 combat | 2.709 | 2.685 | 2.856 | 2.927 | 3.083 |
| 500k | 弹道 projectile | 2.623 | 2.730 | 2.853 | 2.920 | 2.978 |
| 500k | 快照 snapshot | 1.994 | 1.938 | 2.220 | 2.296 | 3.306 |

## GUI 100k 回归与阈值（macOS / M4）

`scripts/perf_bench.sh`（360 帧且至少 2.5 秒）默认远景与固定近景均通过全部阈值（`passed=True`，`failures=[]`）：

| 视角 | fps | sim_ms | pack_ms | instances | LOD [L0,L1,L2] | 阈值结果 |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| 默认远景 (`alpha_100k.ron`) | 110.3 | 9.94 | 1.71 | 78,937 | `[0, 0, 78128]` | pack ≤ 50、fps ≥ 20 通过 |
| 固定近景 (`CRAFT_CAM_*` x=256,z=110,yaw=π,pitch=0.45,dist=70) | 116.5 | 11.61 | 2.03 | 167,467 | `[8964, 9485, 49093]` | pack ≤ 30、fps ≥ 20 通过 |

## 300k / 500k GUI 默认相机视觉验证

- `alpha_300k.ron`：默认相机焦点 `(768, ground+1.5, 256)`，视距 420；截图 `target/perf-bench/camera-fix/alpha_300k_default.png` 确认蓝方（z 小）位于画面下方、红方（z 大）位于上方，镜头从南侧朝 +Z 看向阵线中心，整条 1536 宽阵线正常入画；`[perf] fps=102.9 units=299888 inst=151281 lod=[0,0,149127] sim_ms=39.67 pack_ms=4.50`（首条 2 秒采样参考，非门限）。
- `alpha_500k.ron`：默认相机焦点 `(1280, ground+1.5, 256)`，视距 420；截图 `target/perf-bench/camera-fix/alpha_500k_default.png` 确认蓝方在下、红方在上、方向与构图正确；`[perf] fps=92.0 units=500000 inst=149576 lod=[0,0,149113] sim_ms=112.09 pack_ms=4.33`（首条 2 秒采样参考，非门限）。

## Windows 平台复测（补充，2026-12-22）

环境：Windows 10 Home 10.0.19045（Build 19045），AMD Ryzen 7 6800H（8 核 16 线程），15.2 GiB RAM，NVIDIA GeForce RTX 3060 Laptop GPU（驱动 617.42，Vulkan），rustc 1.100.1（`20ddd0171`）/ cargo 1.100.1（`3acc79c0c`），release `lto="thin"` + `codegen-units=1`，commit `74d74bc`，200 tick。

基础检查：`cargo check --offline --workspace --all-targets` 通过；`cargo test --offline --workspace` 273 passed / 0 failed / 1 ignored doc-test（其中 `craft-app` 72 项，4 个新增非正方形地图测试全部通过）；`cargo clippy --offline -p craft-app -p craft-game --all-targets` 完成（仓库既有告警未改动；新增测试 `camera.rs:371-372` 有 1 条 `clippy::field_reassign_with_default` 告警）；`cargo build --release --offline --bin craft-tools --bin craft-app` 成功（3m31s）。

采集命令：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash
```

Windows 四档 headless（`summary.json`：`passed=true`、`failures=[]`；四档 `--expect-hash` 重复运行均通过）：

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 2.519 | 2.266 | 3.294 | 6.947 | 7.547 | 33,332 | 77.8 | 524.6 | 9,904 | `[5000, 4904, 0]` | `0xda20d345ebd98766` |
| 100k (`alpha_100k.ron`) | 25.698 | 23.252 | 43.544 | 56.042 | 58.570 | 189,264 | 423.7 | 5507.8 | 99,905 | `[5000, 49971, 44934]` | `0x2e45cc977bdcfc98` |
| 300k (`alpha_300k.ron`) | 76.119 | 69.848 | 117.194 | 124.419 | 128.867 | 536,904 | 1436.2 | 16286.8 | 299,411 | `[14988, 149759, 134664]` | `0x0c46b16abd0d11eb` |
| 500k (`alpha_500k.ron`) | 128.148 | 117.803 | 201.819 | 219.341 | 268.697 | 866,476 | 2506.0 | 27410.5 | 499,317 | `[24997, 249846, 224474]` | `0xdbd22f3293bfd4f6` |

> Windows 四档 `state_hash` 与[高量级首轮基线](2026-12-22-highscale-300k-500k-baseline.md) / 本记录 macOS 部分（10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`）不同；但 Windows 同平台重复运行 `--expect-hash` 全部通过，`alive_units`、`lod_counts`、`alive_by_kind` 与 macOS 一致。按 PRD「仅承诺同平台确定性」，这属于跨平台浮点差异；本次修复仅涉及 `craft-app` 相机/输入，不影响 `craft-tools` 无头模拟路径。

Windows 300k / 500k 分阶段耗时（单位 ms，`snapshot` 不计入 `tick_ms`）：

| 场景 | 阶段 | avg | p50 | p95 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 300k | AI | 0.388 | 0.058 | 1.712 | 3.174 | 3.539 |
| 300k | 索敌 acquire | 5.978 | 5.785 | 8.430 | 9.902 | 11.217 |
| 300k | 移动 movement | 30.328 | 24.850 | 75.367 | 80.082 | 81.498 |
| 300k | 分离 separation | 28.321 | 27.290 | 36.672 | 40.332 | 43.564 |
| 300k | 战斗 combat | 5.474 | 5.351 | 7.259 | 9.491 | 9.740 |
| 300k | 弹道 projectile | 4.880 | 4.938 | 6.736 | 7.556 | 8.345 |
| 300k | 快照 snapshot | 5.314 | 5.188 | 7.456 | 8.566 | 9.113 |
| 500k | AI | 0.628 | 0.100 | 2.575 | 4.514 | 5.616 |
| 500k | 索敌 acquire | 10.241 | 9.797 | 14.322 | 16.611 | 19.668 |
| 500k | 移动 movement | 49.719 | 40.944 | 128.589 | 137.117 | 164.574 |
| 500k | 分离 separation | 48.235 | 46.653 | 61.390 | 66.742 | 68.708 |
| 500k | 战斗 combat | 9.350 | 9.003 | 12.695 | 15.247 | 17.921 |
| 500k | 弹道 projectile | 8.312 | 8.306 | 11.092 | 13.034 | 13.376 |
| 500k | 快照 snapshot | 8.903 | 8.558 | 12.257 | 13.657 | 14.725 |

Windows GUI 100k 回归（360 帧且至少 2.5 秒，阈值全部通过）：

| 视角 | fps | sim_ms | pack_ms | instances | LOD [L0,L1,L2] | 阈值结果 |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| 默认远景 (`alpha_100k.ron`) | 70.2 | 82.22 | 15.93 | 100,985 | `[0, 25504, 49948]` | pack ≤ 50、fps ≥ 20 通过（2 采样） |
| 固定近景 (`CRAFT_CAM_*` x=256,z=110,yaw=π,pitch=0.45,dist=70) | 66.3 | 38.07 | 9.67 | 233,955 | `[14718, 24141, 23775]` | pack ≤ 30、fps ≥ 20 通过（3 采样） |

Windows GUI 阈值汇总：10k avg 2.519 ≤ 8、100k avg 25.698 ≤ 40、100k p95 43.544 ≤ 55、默认/近景 pack/fps 全部通过，`passed=true`、`failures=[]`。

Windows 300k / 500k GUI 默认相机视觉验证（仅作视觉/冒烟参考，非性能门限）：

- `alpha_300k.ron`：截图 `target/perf-bench/camera-fix/alpha_300k_default_win.png` 确认蓝方（z 小）在画面下方、红方（z 大）在画面上方，镜头从南侧朝 +Z 看向阵线中心，1536 宽阵线完整入画；`[perf]` 首条采样 `fps=35.8 units=300000 inst=127500 lod=[0,0,127222] sim_ms=226.73 pack_ms=16.78 tick=9`。
- `alpha_500k.ron`：截图 `target/perf-bench/camera-fix/alpha_500k_default_win.png` 确认蓝方在下、红方在上、方向与构图正确；`[perf]` 首条采样 `fps=33.4 units=500000 inst=127640 lod=[0,0,127178] sim_ms=303.17 pack_ms=11.71 tick=7`。

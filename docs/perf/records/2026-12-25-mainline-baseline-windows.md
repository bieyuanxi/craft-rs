# 主线合并 #117～#128 后的 Windows 基准基线（2026-12-25）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-mainline-baseline-windows` |
| 类型 | 基准基线 |
| 日期 | 2026-12-25 |
| 关联 | `main@42146c4`（PR #128 合并后，包含 #117/#120/#121/#122 等 GPU 渲染与打包优化）；无代码改动 |
| 平台 | Windows 10 Home 10.0.19045（Build 19045）/ AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / NVIDIA GeForce RTX 3060 Laptop GPU（Vulkan `617.42`）/ rustc 1.100.1（`20ddd0171`）/ cargo 1.100.1（`3acc79c0c`）/ release（`lto="thin"` + `codegen-units=1`） |
| 基线 | 同机前基线 [2026-12-24 主线基线](2026-12-24-mainline-baseline.md)（Windows 部分，`main@c272d37`）；本记录为最新主线 Windows 平台基线 |
| 结论 | 四档 headless 200 tick avg 为 **1.852 / 9.458 / 27.868 / 46.115 ms**；默认/固定近景 GUI 约 **79.3 / 78.7 fps**、`pack_ms` **2.05 / 3.28 ms**、`sim_ms` **12.33 / 12.73 ms**；相较 12-24 Windows 基线 300k/500k headless 约 **-25.9% / -29.2%**、近景 `pack_ms` 约 **-53%～-55%**、FPS 约 **+23%**；四档 `state_hash` 与 `-VerifyHash` 全部通过，`perf_bench` 烟测 PASS。 |

## 背景与改动

- 本轮不改动源码，仅对已合并 GPU Compute 路径、双槽缓冲、灼烧索引与 LOD/记录编码快路径后的最新 `main@42146c4` 在 Windows 本机执行一次完整基准（headless 四档 + GUI 默认/固定近景 + 哈希校验），作为后续 Windows 性能回归的同平台对照基线。
- 机器可读原始报告：[JSON 快照](../baselines/2026-12-25-mainline-baseline-windows.json)。

## 测量环境与命令

- 环境：Windows 10 Home 10.0.19045；AMD Ryzen 7 6800H（8 核 16 线程）；15.2 GiB RAM；NVIDIA GeForce RTX 3060 Laptop GPU（驱动 617.42，Vulkan，默认后端）；桌面会话可用。
- 构建（release，`lto="thin"` + `codegen-units=1`，约 3m12s）：
  - `craft-tools.exe` SHA256：`4ED72C1BEA1B9D018E87B7FEDBBBC706FC018807B4A2CCBF66F8FBDF409B8A7D`
  - `craft-app.exe` SHA256：`4B65622A9AAC8B7C6B69D726B326613456D1FD4F226E57A0C1FD73B1950CAE3B`
- 命令：

```powershell
cargo build --release --offline --bin craft-tools --bin craft-app
powershell -ExecutionPolicy Bypass -File scripts\perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash -OutDir target\perf-bench\mainline-baseline-2026-12-25-win
```

- 口径：每档 200 tick；`-VerifyHash` 对四档分别以独立进程复跑校验；GUI 使用 `alpha_100k`、`CRAFT_PERF_LOG=1`、frame 360 且至少 2.5s，取最后一条稳态采样，原始样本保存在 JSON 快照中。

## 结果

### Headless（Windows / Ryzen 7 6800H，200 tick，单位 ms）

| 场景 | avg | p50 | p95 | p99 | max | RSS | build_ms | wall_ms | alive_units | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k（`alpha_10k.ron`） | **1.852** | 1.764 | 2.518 | 3.046 | 6.021 | 33,948 KB | 50.2 | 389.0 | 9,904 | `0xda20d345ebd98766` |
| 100k（`alpha_100k.ron`） | **9.458** | 9.204 | 11.438 | 14.450 | 25.173 | 197,336 KB | 254.6 | 2,189.3 | 99,905 | `0x2e45cc977bdcfc98` |
| 300k（`alpha_300k.ron`） | **27.868** | 26.218 | 34.817 | 38.782 | 70.273 | 559,012 KB | 848.2 | 6,503.9 | 299,411 | `0x0c46b16abd0d11eb` |
| 500k（`alpha_500k.ron`） | **46.115** | 43.908 | 57.945 | 62.245 | 108.542 | 899,712 KB | 1,539.6 | 10,783.7 | 499,317 | `0xdbd22f3293bfd4f6` |

### 分阶段平均（Windows，avg / p95，单位 ms；`snapshot` 不计入 `tick_ms`）

| 场景 | AI | 索敌 acquire | 移动 movement | 分离 separation | 战斗 combat | 弹道 projectile | 快照 snapshot |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.014 / 0.027 | 0.135 / 0.196 | 1.288 / 1.858 | 0.340 / 0.489 | 0.073 / 0.165 | 0.000 / 0.000 | 0.093 / 0.125 |
| 100k | 0.172 / 0.498 | 1.046 / 1.512 | 2.822 / 3.604 | 4.007 / 5.210 | 1.240 / 1.851 | 0.021 / 0.075 | 1.488 / 1.970 |
| 300k | 0.563 / 1.646 | 3.340 / 4.282 | 8.760 / 11.337 | 10.506 / 14.226 | 3.974 / 5.069 | 0.045 / 0.143 | 4.651 / 5.851 |
| 500k | 0.885 / 3.021 | 5.573 / 7.413 | 14.671 / 19.436 | 16.897 / 22.871 | 6.572 / 8.165 | 0.069 / 0.226 | 7.803 / 9.649 |

### GUI（Windows，`alpha_100k`，`CRAFT_PERF_LOG=1`，稳态末条采样）

| 视角 | fps | sim_ms | pack_ms | instances | units | LOD [L0, L1, L2] | 采样条数 |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 默认远景 | 79.3 | 12.33 | 2.05 | 103,848 | 99,933 | `[0, 26941, 49966]` | 2 |
| 固定近景 | 78.7 | 12.73 | 3.28 | 233,869 | 99,933 | `[14685, 24356, 23622]` | 2 |

- 原始采样：默认远景首条为启动瞬态（`fps=61.5, sim=22.08, pack=3.03, tick=53`），稳态为 `fps=79.3, sim=12.33, pack=2.05, tick=117`；固定近景首条 `fps=59.8, sim=17.01, pack=1.62, tick=53`，稳态 `fps=78.7, sim=12.73, pack=3.28, tick=118`。
- 截图 `gui_default.png`（8.99MB）与 `gui_closeup.png`（6.79MB）均 2880×1800、正常生成；GUI 日志无 `ERROR/WARN/Validation`；官方烟测 `passed=true`、`failures=[]`。

## 对比与结论

- 与同机 [2026-12-24 Windows 基线](2026-12-24-mainline-baseline.md)（`main@c272d37`，单次同口径）对比：
  - headless tick avg：10k 2.312 → 1.852 ms（**-19.9%**）、100k 9.659 → 9.458 ms（-2.1%）、300k 37.610 → 27.868 ms（**-25.9%**）、500k 65.089 → 46.115 ms（**-29.2%**）；
  - GUI 默认远景：pack_ms 4.39 → **2.05 ms（-53.3%）**、fps 64.2 → **79.3（+23.5%）**、sim_ms 12.47 → 12.33；
  - GUI 固定近景：pack_ms 7.27 → **3.28 ms（-54.9%）**、fps 64.1 → **78.7（+22.8%）**、sim_ms 13.92 → 12.73。
- 以上差异反映 12-24 之后主线合入的 GPU Compute 展开、双槽缓冲、灼烧索引、LOD/记录编码快路径等累计收益；两次均为单次完整烟测，受后台负载/桌面环境与采样瞬态影响，数值用于同平台基线对照，不作为严格 A/B 归因。
- 100k/300k/500k 单次 tick avg 仍用于 Windows 平台回归基线（300k/500k 单次值仍高于 31.25ms 预算，与既有记录一致）；平台内后续对比请使用相同 release、场景、tick 与采样口径。

## 确定性与注意事项

- 四档 200 tick `state_hash` 与既有 Windows 基线一致，并通过 `-VerifyHash` 独立进程复核：
  - 10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`（跨平台哈希不可直接比较）。
- 本轮不修改源码/模拟语义，不改变已有优化记录与 `docs/performance.md` 阈值；机器可读完整结果见 [JSON 快照](../baselines/2026-12-25-mainline-baseline-windows.json)。
- 单次完整基准受系统后台负载与瞬态采样影响，后续回归应使用多次交替中位数或同机 A/B 核实。

## 相关记录

- [2026-12-24 主线基线（macOS / Windows）](2026-12-24-mainline-baseline.md)
- [GPU Compute 路径细粒度剖析与基准（#119）](2026-12-25-gpu-compute-profile.md)
- [GPU 展开动态缓冲双槽化（#120）](2026-12-25-gpu-buffer-ring.md)
- [灼烧单位索引预过滤（#121）](2026-12-25-fire-burning-index.md)
- [GPU 单位记录分类编码融合与 LOD 配额跳过（#122）](2026-12-25-gpu-unit-pack-fast.md)

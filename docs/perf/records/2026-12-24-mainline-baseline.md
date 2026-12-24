# 主线合并 #92/#93/#94 后在 macOS M4 / Windows 的复测基线（2026-12-24）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-mainline-baseline` |
| 类型 | 基准基线 |
| 日期 | 2026-12-24 |
| 关联 | `main@c272d37`（合并 PR #92 / #93 / #94，对应 #89 / #90 / #91） |
| 平台 | macOS 27.0.1（Build 26A434）/ Apple M4（10 核，4P+6E）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 10.0.19045（Build 19045）/ AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）/ release（`lto="thin"` + `codegen-units=1`） |
| 基线 | 本记录为合并后主线双平台基线（macOS 与 Windows 各自独立对照，跨平台数值不可直接比较）；同机历史对比见 [高量级首轮基线](2026-12-22-highscale-300k-500k-baseline.md)、[Windows 初始基线](2026-12-20-windows-initial-baseline.md) |
| 结论 | macOS 四档 headless 200 tick：10k **0.714 ms**、100k **3.241 ms**、300k **12.468 ms**、500k **20.918 ms**；GUI 100k 默认/近景稳定 60fps、`pack_ms` 2.44/2.10 ms；Windows 四档：10k **2.312 ms**、100k **9.659 ms**、300k **37.610 ms**、500k **65.089 ms**；GUI 100k 默认/近景 64.2/64.1 fps、`pack_ms` 4.39/7.27 ms；双平台重复哈希校验与 `perf_bench` 烟测 PASS |

## 背景与改动

- 将已合并的共享内核/API crate、跨进程确定性回归、事件/快照缓冲契约与 `SnapshotProjector` 快路径的主线（`c272d37`）在 macOS M4 与 Windows（AMD Ryzen 7 6800H）上做统一基线复测；
- 不改动任何模拟/渲染语义，不引入新的性能优化，仅记录当前 `main` 的两平台 headless 四档阶段耗时、GUI 远景/固定近景采样和 `state_hash`，作为后续主线性能回归的平台内对照基线。

## 测量环境与命令

- macOS 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB RAM；`rustc 1.100.1 (20ddd0171 2026-11-25)`、`cargo 1.100.1 (3acc79c0c 2026-11-05)`；
- Windows 环境：Windows 10 Home 10.0.19045（Build 19045），AMD Ryzen 7 6800H（8 核 16 线程），15.2 GiB RAM，NVIDIA GeForce RTX 3060 Laptop GPU（驱动 617.42，Vulkan）；`rustc 1.100.1 (20ddd0171 2026-11-25)`、`cargo 1.100.1 (3acc79c0c 2026-11-05)`；
- 构建：release profile，`lto = "thin"`、`codegen-units = 1`（两平台一致）；
- 场景与参数：`alpha_10k` / `alpha_100k` / `alpha_300k` / `alpha_500k`，每档 200 tick；`VERIFY_HASH=1`（Windows `-VerifyHash`）对每档再运行一次独立进程校验 `state_hash`；
- GUI：`alpha_100k`，`CRAFT_PERF_LOG=1`，360 帧且至少 2.5 秒；默认远景 + 固定近景（`FOCUS=(256,110)`、yaw=π、pitch=0.45、dist=70）；取脚本日志最后一条稳态 `[perf]` 采样，同时保留 JSON 原始采样；
- 采集命令：

```bash
# macOS
TICKS=200 HIGH_SCALES=1 VERIFY_HASH=1 bash scripts/perf_bench.sh
```

```powershell
# Windows（release 二进制已由 cargo build --release --offline --bin craft-tools --bin craft-app 构建）
powershell -ExecutionPolicy Bypass -File scripts\perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash -OutDir target\perf-bench\mainline-baseline-win
```

- 机器可读原始报告：
  - macOS：[JSON 快照](../baselines/2026-12-24-mainline-baseline.json)
  - Windows：[JSON 快照](../baselines/2026-12-24-mainline-baseline-windows.json)

## 结果

### Headless（macOS M4，200 tick，avg/p50/p95/p99/max，单位 ms）

| 场景 | avg | p50 | p95 | p99 | max | RSS | build_ms | wall_ms | alive_units | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k（`alpha_10k.ron`） | **0.714** | 0.704 | 0.831 | 1.007 | 2.055 | 32,272 KB | 33.8 | 150.4 | 9,904 | `0x30e917f82dc33578` |
| 100k（`alpha_100k.ron`） | **3.241** | 3.117 | 3.899 | 3.995 | 7.814 | 196,464 KB | 77.3 | 724.9 | 99,905 | `0x4dafb9161cf16962` |
| 300k（`alpha_300k.ron`） | **12.468** | 11.936 | 14.470 | 15.083 | 28.573 | 564,560 KB | 236.3 | 2,735.4 | 299,411 | `0x21b1c221c5283507` |
| 500k（`alpha_500k.ron`） | **20.918** | 20.144 | 23.572 | 25.212 | 43.946 | 923,200 KB | 415.4 | 4,593.8 | 499,317 | `0x34f5a66f9d2facc3` |

- 四档 tick avg 均在 32 Hz（31.25 ms）预算内；100k/300k/500k 均值分别约为预算的 10.4% / 39.9% / 66.9%。

### 分阶段平均（macOS M4，avg / p95，单位 ms；`snapshot` 不计入 tick_ms）

| 场景 | AI | 索敌 acquire | 移动 movement | 分离 separation | 战斗 combat | 弹道 projectile | 快照 snapshot |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.005 / 0.011 | 0.031 / 0.043 | 0.444 / 0.573 | 0.175 / 0.231 | 0.059 / 0.080 | 0.000 / 0.000 | 0.038 / 0.048 |
| 100k | 0.039 / 0.129 | 0.389 / 0.423 | 1.052 / 1.636 | 1.233 / 1.372 | 0.495 / 0.513 | 0.007 / 0.026 | 0.383 / 0.390 |
| 300k | 0.137 / 0.421 | 1.318 / 1.414 | 3.518 / 4.531 | 5.768 / 6.921 | 1.566 / 1.599 | 0.018 / 0.056 | 1.209 / 1.276 |
| 500k | 0.229 / 0.723 | 2.273 / 2.549 | 5.949 / 8.764 | 9.534 / 10.416 | 2.603 / 2.708 | 0.027 / 0.092 | 2.051 / 2.238 |

### Headless（Windows / AMD Ryzen 7 6800H，200 tick，avg/p50/p95/p99/max，单位 ms）

| 场景 | avg | p50 | p95 | p99 | max | RSS | build_ms | wall_ms | alive_units | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k（`alpha_10k.ron`） | **2.312** | 2.185 | 2.960 | 3.745 | 6.779 | 33,636 KB | 46.8 | 482.3 | 9,904 | `0xda20d345ebd98766` |
| 100k（`alpha_100k.ron`） | **9.659** | 9.347 | 11.325 | 12.510 | 23.838 | 196,048 KB | 220.6 | 2,156.5 | 99,905 | `0x2e45cc977bdcfc98` |
| 300k（`alpha_300k.ron`） | **37.610** | 37.662 | 41.481 | 43.087 | 66.784 | 561,144 KB | 704.9 | 8,236.1 | 299,411 | `0x0c46b16abd0d11eb` |
| 500k（`alpha_500k.ron`） | **65.089** | 63.736 | 74.134 | 77.085 | 118.153 | 904,436 KB | 1,289.0 | 14,227.2 | 499,317 | `0xdbd22f3293bfd4f6` |

- Windows 本机 10k/100k tick avg 约为 32Hz 预算的 7.4% / 30.9%；300k/500k 分别约 120.4% / 208.3%，超出 31.25 ms 预算（Ryzen 7 6800H 笔记本 vs macOS M4，平台差异明显，仅作 Windows 平台基线记录，不与 macOS 数值直接比较）。

### 分阶段平均（Windows，avg / p95，单位 ms；`snapshot` 不计入 tick_ms）

| 场景 | AI | 索敌 acquire | 移动 movement | 分离 separation | 战斗 combat | 弹道 projectile | 快照 snapshot |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.013 / 0.027 | 0.138 / 0.211 | 1.621 / 2.320 | 0.397 / 0.576 | 0.141 / 0.250 | 0.000 / 0.000 | 0.099 / 0.140 |
| 100k | 0.111 / 0.313 | 1.254 / 1.631 | 3.146 / 4.468 | 3.854 / 4.678 | 1.172 / 1.482 | 0.017 / 0.061 | 1.123 / 1.373 |
| 300k | 0.353 / 1.015 | 4.023 / 4.902 | 11.523 / 13.710 | 17.484 / 20.514 | 3.699 / 4.475 | 0.040 / 0.127 | 3.570 / 4.324 |
| 500k | 0.580 / 1.811 | 6.883 / 8.137 | 20.143 / 22.799 | 30.115 / 35.535 | 6.203 / 7.513 | 0.064 / 0.213 | 6.047 / 7.204 |

### GUI（macOS，`alpha_100k`，`CRAFT_PERF_LOG=1`，稳态采样）

| 视角 | fps | sim_ms | pack_ms | instances | units | LOD [L0, L1, L2] | 采样条数 |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 默认远景 | 60.1 | 6.62 | 2.44 | 82,035 | 99,933 | `[0, 0, 82006]` | 3 |
| 固定近景 | 60.0 | 7.21 | 2.10 | 165,149 | 99,933 | `[8320, 13118, 47364]` | 3 |

- 首条采样中 52.3 / 52.7 fps、sim 7.36 / 7.42 ms 为运行起始瞬态，后两条稳定在 60.0～60.1 fps（具体采样见 JSON 快照）；
- 阈值烟测全部通过：`passed=true, failures=[]`（10k avg ≤ 8 ms、100k avg ≤ 40 ms、100k p95 ≤ 55 ms、GUI pack ≤ 50/30 ms、fps ≥ 20）。

### GUI（Windows，`alpha_100k`，`CRAFT_PERF_LOG=1`，稳态采样）

| 视角 | fps | sim_ms | pack_ms | instances | units | LOD [L0, L1, L2] | 采样条数 |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 默认远景 | 64.2 | 12.47 | 4.39 | 105,809 | 99,933 | `[0, 27064, 51652]` | 3 |
| 固定近景 | 64.1 | 13.92 | 7.27 | 232,808 | 99,933 | `[14275, 27047, 21660]` | 3 |

- Windows 首条采样 49.5 / 49.6 fps（tick 53/54）为运行起始瞬态，后两条稳定 64.0～64.4 fps；`CRAFT_SCREENSHOT` 截图（2880×1800）正常保存；
- `scripts/perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash` 阈值烟测全部通过：`passed=true, failures=[]`（10k avg ≤ 8 ms、100k avg ≤ 40 ms、100k p95 ≤ 55 ms、GUI pack ≤ 50/30 ms、fps ≥ 20）。

## 对比与结论

- macOS 同机历史对照（仅作趋势参考，历史数据来自旧 commit，不是逐项配置回放）：
  - 2026-12-22 高量级首轮基线（`0b09022`）：100k avg 7.024 ms、300k 24.541 ms、500k 40.594 ms；
  - 本轮 `c272d37`：100k 3.241 ms（约 **-53.9%**）、300k 12.468 ms（约 **-49.2%**）、500k 20.918 ms（约 **-48.5%**）、10k 0.714 ms（0.860→约 -16.9%，不同基线记录）；反映期间主线性能优化（含分离链式桶/流场/阶段优化等）的累计收益；
- Windows 本次为 `c272d37` 在 Ryzen 7 6800H 笔记本上的首份同步主线对照基线（历史 `2026-12-20-windows-initial-baseline` 为 i5-12490F + 旧 commit，不直接可比）：四档 headless 2.312 / 9.659 / 37.610 / 65.089 ms，GUI 100k 默认/近景 64.2/64.1 fps、`pack_ms` 4.39/7.27 ms；100k 在预算内，300k/500k 超出 32Hz 预算，作为后续 Windows 性能排查与优化的同机基线；
- 由于历史记录与本轮环境、采样时长/构建缓存可能不同，跨平台数值（macOS vs Windows）不可直接比较；后续同机对比应分别以本记录及对应 JSON 快照为基线。

## 确定性与注意事项

- macOS `VERIFY_HASH=1` 对四档分别以独立进程复跑并校验 `state_hash`，全部一致：
  - 10k `0x30e917f82dc33578`
  - 100k `0x4dafb9161cf16962`
  - 300k `0x21b1c221c5283507`
  - 500k `0x34f5a66f9d2facc3`
- Windows `-VerifyHash` 对四档分别以独立进程复跑并校验 `state_hash`，全部一致：
  - 10k `0xda20d345ebd98766`
  - 100k `0x2e45cc977bdcfc98`
  - 300k `0x0c46b16abd0d11eb`
  - 500k `0xdbd22f3293bfd4f6`
- 跨平台 `state_hash` 数值不同属既有平台内确定性口径（同平台可复现，跨平台不承诺逐位一致）；
- 本轮为基线记录，不修改已有优化记录或共享 `docs/performance.md` 阈值表；机器可读原始输出分别保存在 [macOS JSON 快照](../baselines/2026-12-24-mainline-baseline.json) 与 [Windows JSON 快照](../baselines/2026-12-24-mainline-baseline-windows.json)；
- 性能数值受各平台调度、温升与后台负载影响，长尾（p99/max）和 GUI 启动首条采样应结合原始 samples 解读；平台内对比保持 release 构建、相同场景 tick 与采样口径。

## 相关记录

- [高量级基准场景（300k / 500k）首轮基线](2026-12-22-highscale-300k-500k-baseline.md)
- [分离阶段二阶稳态优化（#87）](2026-12-23-87-separation-opt2.md)
- [Windows 初始性能基线](2026-12-20-windows-initial-baseline.md)
- [性能记录规范](../README.md)

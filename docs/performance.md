# Craft-rs 性能验证与发布构建说明

本文档说明如何用 release 构建做性能验证、如何运行统一基准脚本、release profile 的评估结论，以及 Windows 上的性能排查步骤。

> 重要：日常开发使用 `cargo run -p craft-app`（dev profile，`opt-level = 1`）只适合功能调试，**不能用于性能判断**。性能验收和发布必须使用 `--release`。

---

## 1. 发布/性能验证构建命令

```bash
# 只构建无头工具（不依赖 Bevy，推荐用于性能/回归测试）
cargo build --release --offline -p craft-tools
# 构建 GUI（含 Bevy/渲染依赖）
cargo build --release --offline -p craft-app

# 直接以 release 运行 10 万规模 GUI 场景
cargo run --release --offline -p craft-app -- --scene scenes/alpha_100k.ron

# 无头模拟（不启动窗口/渲染，用于测模拟单步耗时）
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/100k.json

# 高量级基准（300k / 500k 档位，同样使用 --headless --report）
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/300k.json
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report target/perf-bench/500k.json
```

Windows 下 GUI 可执行文件为 `target\release\craft-app.exe`，无头工具为 `target\release\craft-tools.exe`：

```powershell
target\release\craft-app.exe --scene scenes\alpha_100k.ron
target\release\craft-tools.exe --headless --scene scenes\alpha_100k.ron --ticks 200 --report target\perf-bench\100k.json
target\release\craft-tools.exe --headless --scene scenes\alpha_300k.ron --ticks 200 --report target\perf-bench\300k.json
target\release\craft-tools.exe --headless --scene scenes\alpha_500k.ron --ticks 200 --report target\perf-bench\500k.json
```

`--headless --report` 输出的 JSON 包含：`tick_ms`（avg/p50/p95/p99/max）、`stage_ms`（AI/索敌/移动/分离/战斗/弹道/快照各阶段的 avg/min/p50/p95/p99/max）、`wall_ms`、`build_ms`、`rss_kb`、`state_hash`、`alive_units`、`alive_by_kind`、`ai_max_ms` 等字段。`alive_by_kind` / `alive_kind_counts()` 自 #43 火油投手起为 9 槽固定顺序：`[剑士, 弓手, 骑兵, 炮兵, 高抛弓手, 长矛兵, 玫瑰骑士, 弓骑兵, 火油投手]`，外部脚本解析时请按 9 槽处理。其中 `stage_ms.snapshot` 为主线程每步提取权威单位/弹丸快照的耗时；实例打包 `pack_ms` 属于渲染路径，由 GUI `[perf]` 日志和 `summary.json.gui` 记录。

---

## 2. 统一性能基准脚本

提供两份等价脚本，输出同一套 `summary.json` 结构：

- Windows：`scripts/perf_bench.ps1`
- macOS / Linux：`scripts/perf_bench.sh`

### 用法

```powershell
# Windows 默认：构建 release → headless 10k/100k（各 200 tick）→ GUI 100k 默认/固定近景采样（360 帧且至少 2.5 秒）→ 阈值校验
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1

# 跳过构建 / 跳过 GUI 采样 / 自定义 tick
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 400

# 高量级基线（额外运行 300k/500k）与重复运行 state_hash 校验
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -VerifyHash
```

```bash
# macOS / Linux
scripts/perf_bench.sh
TICKS=400 SKIP_BUILD=1 SKIP_GUI=1 scripts/perf_bench.sh
# 高量级基线（额外运行 300k/500k）与重复运行 state_hash 校验
TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 scripts/perf_bench.sh
TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

脚本会生成：

| 文件 | 内容 |
| --- | --- |
| `target/perf-bench/10k.json` | `scenes/alpha_10k.ron` 的 headless 原始报告 |
| `target/perf-bench/100k.json` | `scenes/alpha_100k.ron` 的 headless 原始报告 |
| `target/perf-bench/300k.json` | `scenes/alpha_300k.ron` 的高量级原始报告（`HIGH_SCALES=1` / `-HighScales` 时生成） |
| `target/perf-bench/500k.json` | `scenes/alpha_500k.ron` 的高量级原始报告（同上） |
| `target/perf-bench/gui_default_perf.log` | 默认远景 GUI `CRAFT_PERF_LOG=1` 采样日志（可选） |
| `target/perf-bench/gui_closeup_perf.log` | 固定近景 GUI `CRAFT_PERF_LOG=1` 采样日志（可选） |
| `target/perf-bench/summary.json` | 汇总指标、阈值与通过/失败结果 |

`summary.json` 汇总字段：

- `scenes.10k` / `scenes.100k`：`tick_avg_ms`、`tick_p50_ms`、`tick_p95_ms`、`tick_p99_ms`、`tick_max_ms`、`stage_ms`（分阶段耗时统计）、`rss_kb`、`state_hash`、`alive_units`、`build_ms`、`wall_ms`、`ai_max_ms`；
- 启用高量级时额外包含 `scenes.300k` / `scenes.500k`，字段结构与 10k/100k 相同；默认不启用时不改变既有字段与默认运行时长；
- `VERIFY_HASH=1` / `-VerifyHash` 会使用 `craft-tools --expect-hash` 对每个场景重复运行并校验 `state_hash` 一致，不一致时脚本失败；
- `gui`（默认远景）与 `gui_closeup`（固定近景）：`fps`、`sim_ms`、`pack_ms`、`instances`、`lod`、全部原始采样 `samples`；
- `thresholds` / `passed` / `failures`：性能烟测阈值校验结果。

固定近景视角通过 `CRAFT_CAM_*` 环境变量设置：`CRAFT_CAM_FOCUS_X=256`、`CRAFT_CAM_FOCUS_Z=110`、`CRAFT_CAM_YAW=3.14159265`、`CRAFT_CAM_PITCH=0.45`、`CRAFT_CAM_DIST=70`（焦点 y 自动取该处地表高度 +1.5）。该机位聚焦蓝方主战线，约 23 万实例且同时包含 LOD0/LOD1/LOD2，用于覆盖密集会战下实例打包的高负载；默认远景视角（约 10 万实例）保留作为常规基线。

### 默认阈值（宽松，用于发现明显回退）

| 指标 | 默认阈值 | 说明 |
| --- | --- | --- |
| 10k `tick_avg_ms` | ≤ 8.0 ms | 快速烟测，防止小场景明显退化 |
| 100k `tick_avg_ms` | ≤ 40.0 ms | 32 Hz 预算 31.25 ms，留出 Windows 波动余量 |
| 100k `tick_p95_ms` | ≤ 55.0 ms | 防止偶发长帧恶化 |
| GUI 默认远景 `pack_ms` | ≤ 50.0 ms | 主线程实例打包耗时 |
| GUI 固定近景 `pack_ms` | ≤ 30.0 ms | 约 23 万实例密集会战下防止打包明显回退 |
| GUI `fps` | ≥ 20.0 | 10 万规模 + 近景 LOD 的宽松下限（默认/近景均校验） |

可用脚本参数（PowerShell）或环境变量（bash）覆盖，例如 `-Max100kAvgMs 35`、`MAX_100K_AVG_MS=35`。脚本失败时返回非零退出码并打印 `[perf][FAIL]` 原因，可直接接入本地预检或 CI 烟测。未显式跳过 GUI 采样时，若未采集到任何 `[perf]` 日志会直接判定失败，避免 GUI 阈值被静默跳过；GUI 通过 `CRAFT_SCREENSHOT_MIN_SECONDS=2.5` 保证至少运行 2.5 秒（覆盖 `perf_log` 的 2 秒输出周期）。

---

## 3. Release profile 评估

当前 `Cargo.toml` 使用：

```toml
[profile.release]
lto = "thin"
codegen-units = 1
```

评估结论（Windows 11 / i5-12490F 6 核 12 线程 / 16 GB，release，headless 200 tick；表中 `state_hash` 为 #12 之前的历史数据，当前基线见下方最新记录）：

| 指标 | 默认 release | thin LTO + codegen-units=1 | 变化 |
| --- | ---: | ---: | ---: |
| 10k tick avg | 3.19 ms | 3.16 ms | -0.7% |
| 10k tick p95 | 4.05 ms | 4.02 ms | -0.7% |
| 100k tick avg | 21.62 ms | 21.48 ms | -0.6% |
| 100k tick p95 | 35.11 ms | 34.34 ms | -2.2% |
| 100k tick max | 47.90 ms | 43.84 ms | -8.5% |
| 10k state_hash | `0x7e0632700be8c312` | `0x7e0632700be8c312` | 一致 |
| 100k state_hash | `0xe56fb501eea7f2a8` | `0xe56fb501eea7f2a8` | 一致 |

编译耗时对比：

- 默认 release 增量重编 `craft-app`：约 23.7 秒；
- thin LTO + codegen-units=1 全量重建（profile 变更触发全部依赖重建）：10 分 38 秒；
- thin LTO + codegen-units=1 增量重编 `craft-app`：约 3 分 30 秒。

结论：thin LTO + 单 codegen-unit 对模拟单步均值和 p95 有约 0.6%～2.2% 的小幅收益、对长尾 max 有一定收敛，但会显著增加 release 全量/增量编译时间。因此：

- 性能验收和发布统一使用 release profile，并记录构建配置；
- 日常功能开发仍使用 dev 构建，不要把 dev 耗时当成性能基线；
- 若需要快速迭代 release 验证且不关注 p95/max 尾延迟，可临时移除 LTO 配置做对比。

`panic = "abort"` 评估：不启用。它主要减少二进制体积/展开表，但对模拟和渲染热路径收益有限，且会丢失 panic 回溯、影响 Bevy/测试问题定位，不适合当前调试与验收阶段。

---

## 4. 基线数据（Windows）

采集时间：2026-12-20，环境：Windows 11（NT 10.0.26200）、Intel i5-12490F（6 核 12 线程）、16 GB 内存、release（thin LTO + codegen-units=1），各场景 200 tick（`main` 含 #7/#9/#12/#19）：

| 场景 | avg | p50 | p95 | p99 | max | RSS | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k（`scenes/alpha_10k.ron`） | 2.68 ms | 2.43 ms | 3.63 ms | 6.03 ms | 7.80 ms | 40,964 KB | `0xb45460e71bc4934d` |
| 100k（`scenes/alpha_100k.ron`） | 16.19 ms | 14.86 ms | 27.41 ms | 30.73 ms | 30.88 ms | 201,432 KB | `0xc8ea300f35f5406d` |

分阶段耗时基线（同一次 200 tick 运行，单位 ms；`snapshot` 为主线程快照提取，不计入 `tick_ms`）：

| 场景 | 阶段 | avg | p50 | p95 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 10k | AI | 0.003 | 0.002 | 0.015 | 0.018 | 0.034 |
| 10k | 索敌 | 0.076 | 0.067 | 0.119 | 0.136 | 0.155 |
| 10k | 移动 | 1.041 | 0.824 | 1.707 | 4.452 | 5.815 |
| 10k | 分离 | 1.486 | 1.419 | 1.874 | 1.975 | 2.157 |
| 10k | 战斗 | 0.066 | 0.061 | 0.101 | 0.172 | 0.205 |
| 10k | 弹道 | 0.0001 | 0.0001 | 0.0002 | 0.0004 | 0.0005 |
| 10k | 快照 | 0.060 | 0.055 | 0.089 | 0.114 | 0.156 |
| 100k | AI | 0.041 | 0.011 | 0.205 | 0.276 | 0.337 |
| 100k | 索敌 | 1.100 | 1.031 | 1.493 | 1.615 | 2.112 |
| 100k | 移动 | 6.765 | 5.261 | 17.275 | 20.677 | 21.317 |
| 100k | 分离 | 6.575 | 6.481 | 7.298 | 7.780 | 9.606 |
| 100k | 战斗 | 1.041 | 0.994 | 1.356 | 1.487 | 1.627 |
| 100k | 弹道 | 0.572 | 0.0002 | 1.507 | 1.807 | 1.958 |
| 100k | 快照 | 1.125 | 1.081 | 1.434 | 1.641 | 1.733 |

> 阶段基线来自 `perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200`，`state_hash` 与优化前一致，确认分阶段计时未改变模拟确定性。100k 的主要开销在移动（流场/转向）与分离阶段，与 #7 热点优化结论一致。

GUI 采样（`scenes/alpha_100k.ron`，`CRAFT_PERF_LOG=1`，360 帧且至少 2.5 秒）：

| 指标 | 默认远景 | 固定近景 |
| --- | ---: | ---: |
| FPS | 82.5 | 75.9 |
| 模拟步 `sim_ms` | 18.07 ms | 30.69 ms |
| 实例打包 `pack_ms` | 3.81 ms | 5.20 ms |
| 实例数 `inst` | 103,810 | 234,978 |
| LOD 分布 `[L0, L1, L2]` | `[0, 26907, 49996]` | `[14964, 21699, 25709]` |
| 采样条数 | 2 | 1 |

> 基线受硬件、驱动、后台负载影响；同一机器重复运行会有波动，应关注趋势和阈值，不要用单次绝对值判定回归。基线数据同时保存在 `docs/perf_baseline.json`。
> #12 之后 `state_hash` 改为对权威模拟快照取哈希（不再包含表现层 LOD 平滑插值），因此哈希值与旧版不同，同种子同平台仍完全可复现。
> #29 侧翼目标与指令落点地图夹紧修复后，`alpha_10k.ron` / `alpha_100k.ron` 的 `state_hash` 因侧翼单位不再越界滞留而发生预期变化；上表时序基线仍可参考，哈希值需由 Windows 侧按 `scripts/perf_bench.ps1` 复测后刷新。
> #33 近战攻击前摇/命中帧方案 A 落地后，近战伤害生效时刻与单位轨迹发生变化，`alpha_10k.ron` / `alpha_100k.ron` 的 `state_hash` 会再次发生预期变化；时序基线仍可参考，需在目标平台复测后刷新哈希与耗时记录。
> #34 高抛弓兵改为 45° 分段齐射、55m 射程、速度/偏航双散布与速度伤害后，弹丸轨迹与命中时刻变化；本机 `alpha_10k.ron` 200 tick 实测 `state_hash` 仍为 `0x30e917f82dc33578`（前 6.25s 内高抛弹着尚未造成单位状态统计差异），长时基线与其他场景需在目标平台复测后刷新哈希与耗时记录。
> #43 火油投手新增火场与灼烧后，不含火油投手的场景在无灼烧/火场时不写入新增哈希字段，`state_hash` 保持不变；`alpha_100k_all_kinds.ron` 与内置演示会战已加入火油投手，`state_hash` 与性能基线需按平台复测刷新。
> #37 新增第 8 兵种弓骑兵（双武器/骑射风筝）：`alive_by_kind` 由 7 槽扩为 8 槽，内置演示会战与 `scenes/alpha_100k_all_kinds.ron` 已部署弓骑兵，其基线需刷新；`scenes/alpha_10k.ron` / `alpha_100k.ron` 未部署弓骑兵，状态哈希应保持不变（仅弓骑兵快照额外写入 `weapon_mode` 与换武器进度），新增 `scenes/horse_archer_demo.ron` 为轻量骑射演示场景。

### 4.1 实例打包优化与 #19 复测

#18 优化固定近景后，#19（`343805a`）移除了串行路径对整块实例缓冲的零初始化。2026-12-20 在空闲 Windows 环境对默认远景与固定近景做多次复测（3 次 360 帧 + 3 次 900 帧，另含 1 次标准 360 帧）：

| 版本 | 默认远景 `pack_ms` 中位数（范围） | 固定近景 `pack_ms` 中位数（范围） | 说明 |
| --- | ---: | ---: | --- |
| 优化前基线（#15） | 4.29 ms（单次） | 13.71 ms（2 样本） | 未含 #18/#19 |
| #18 后（`2f32d1e`） | 4.92 ms（4.38–7.69 ms，6 次） | 6.48 ms（5.88–7.72 ms，6 次） | 串行路径仍整块零初始化 |
| #19 后（`a75a2d3`） | 4.63 ms（4.33–5.74 ms，7 次） | 5.41 ms（4.60–9.08 ms，7 次） | 串行直接追加，固定近景收益保持 |

- #19 后默认远景中位数较 #18 下降约 6%，较原单次基线 4.29 ms 高约 0.34 ms（约 8%），处于同机采样波动与新增可见列表/双缓冲固定开销范围内，可稳定接受。
- 固定近景仍明显优于优化前基线（约 13.71 → 5.4 ms，下降约 60%）。
- `alpha_100k` 800 tick（2026-12-20 #12 后复测）：avg 17.61 ms、p95 21.90 ms、max 37.77 ms，同种子 `state_hash` 一致 `0x6d810e36c11ce127`。

### 4.2 高量级基准场景（300k / 500k）

为支撑后续模拟性能优化与 Bevy v2 PoC 对比，新增两档高量级 headless 基准场景（GUI 渲染不作为默认目标）：

| 场景文件 | 总兵力 | 每方兵力 | 地图 | LOD 配额（L0/L1） | 小队数 |
| --- | ---: | ---: | --- | --- | ---: |
| `scenes/alpha_300k.ron` | 300,000 | 150,000 | 1536×512 | 15,000 / 150,000 | 5,472 |
| `scenes/alpha_500k.ron` | 500,000 | 250,000 | 2560×512 | 25,000 / 250,000 | 9,120 |

设计口径（由 `alpha_100k.ron` 沿 X 轴分别扩展 3× / 5×）：

- 保持与 100k 基准相同的地图密度、部署纵深（z 坐标不变）、初始两军间隔、兵种比例（剑士/弓手/骑兵/炮兵）和 LOD 配额比例，便于与 10k/100k 的阶段占比直接比较；
- 每方兵力精确为 150,000 / 250,000（剑士 2,064/3,440 小队 ×64、弓手 480/800 小队 ×32、骑兵 120/200 小队 ×20、火炮 72/120 小队 ×2）；
- 场景 seed 为 `20261220`（300k）/ `20261221`（500k），`tick_hz = 32`，`MoraleCollapse` 胜利条件，地图 seed 保持 `777001`；
- 既有 `scenes/alpha_10k.ron` / `scenes/alpha_100k.ron` 内容与 `state_hash` 保持不变。

采集命令：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales -VerifyHash
```

```bash
TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

首轮四档基线记录（macOS / Apple M4，release，200 tick，commit `0b09022`；32Hz 单步预算 31.25 ms）：

- 测量时间：2026-12-22（CST）
- OS：macOS 27.0.1（Build 26A434），arm64
- CPU：Apple M4，10 核（`hw.ncpu=10`）；RAM：16 GB
- rustc / cargo：rustc 1.100.1 (20ddd0171 2026-11-25) / cargo 1.100.1
- release profile：`lto = "thin"`、`codegen-units = 1`；`ticks = 200`
- 采集方式：无 GUI（`SKIP_GUI=1`）headless `craft-tools --headless --scene <scene> --ticks 200 --report <file>`，四档重复运行 `--expect-hash` 校验均通过
- 说明：历史 §3 与 `docs/perf_baseline.json` 为 Windows（Intel Core i5-12490F）10k/100k 基线；跨平台绝对值不可直接对比，性能回归应在同平台同配置下对比。

| 场景 | tick avg | p50 | p95 | p99 | max | RSS | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 0.860 | 0.776 | 0.863 | 2.590 | 2.681 | 30,560 | 26.3 | 179.7 | 9,904 | `[5000, 4904, 0]` | `0x30e917f82dc33578` |
| 100k (`alpha_100k.ron`) | 7.024 | 6.376 | 13.588 | 14.280 | 14.724 | 198,144 | 150.3 | 1486.9 | 99,905 | `[5000, 49971, 44934]` | `0x4dafb9161cf16962` |
| 300k (`alpha_300k.ron`) | 24.541 | 21.968 | 47.348 | 48.769 | 50.833 | 564,208 | 502.6 | 5171.8 | 299,411 | `[14988, 149759, 134664]` | `0x21b1c221c5283507` |
| 500k (`alpha_500k.ron`) | 40.594 | 36.581 | 78.643 | 81.705 | 84.388 | 914,912 | 867.7 | 8565.9 | 499,317 | `[24997, 249846, 224474]` | `0x34f5a66f9d2facc3` |

> `alive_by_kind` 9 槽基线：300k `[263808, 30720, 4800, 83, 0, 0, 0, 0, 0]`，500k `[439983, 51200, 8000, 134, 0, 0, 0, 0, 0]`。
> 近期性能目标：300k 平均 tick ≤ 31.25 ms（32Hz 预算）；500k 作为压力/stretch 基线记录稳定运行与阶段耗时，不设硬性通过阈值。
> 首轮实测评估：300k 平均 24.54 ms（约预算 78.5%），达到均值口径目标；但 p95 47.35 ms / p99 48.77 ms / max 50.83 ms 超过单步预算，尾延迟主要来自 movement（avg 10.24 ms、p95 32.89 ms）。500k 平均 40.59 ms、p95 78.64 ms、RSS 约 915 MB，主要开销为 movement（avg 16.62 ms）与 separation（avg 14.78 ms）；无 panic、非法坐标或异常内存增长。

阶段基线记录（macOS / Apple M4，release，200 tick，单位 ms；`snapshot` 不计入 `tick_ms`）：

| 场景 | 阶段 | avg | p50 | p95 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 300k | AI | 0.089 | 0.012 | 0.444 | 0.655 | 0.708 |
| 300k | 索敌 acquire | 2.069 | 2.050 | 2.243 | 2.487 | 3.114 |
| 300k | 移动 movement | 10.241 | 7.748 | 32.889 | 34.641 | 35.364 |
| 300k | 分离 separation | 8.767 | 8.722 | 9.138 | 9.251 | 12.309 |
| 300k | 战斗 combat | 1.701 | 1.681 | 1.822 | 1.870 | 1.880 |
| 300k | 弹道 projectile | 1.488 | 1.575 | 1.639 | 1.667 | 1.706 |
| 300k | 快照 snapshot | 1.318 | 1.294 | 1.461 | 1.555 | 1.945 |
| 500k | AI | 0.158 | 0.021 | 0.774 | 1.145 | 1.197 |
| 500k | 索敌 acquire | 3.315 | 3.310 | 3.633 | 3.845 | 5.262 |
| 500k | 移动 movement | 16.616 | 12.871 | 54.868 | 58.271 | 60.300 |
| 500k | 分离 separation | 14.783 | 14.729 | 15.179 | 16.326 | 19.955 |
| 500k | 战斗 combat | 2.822 | 2.798 | 2.941 | 2.986 | 3.036 |
| 500k | 弹道 projectile | 2.503 | 2.603 | 2.710 | 2.791 | 2.792 |
| 500k | 快照 snapshot | 2.236 | 2.199 | 2.439 | 2.500 | 3.306 |

### 4.3 非正方形地图相机修复回归复测

`scenes/alpha_300k.ron`（1536×512）与 `scenes/alpha_500k.ron`（2560×512）为非正方形地图。此前 `GameState.map_size` 只保存 `max(size_x, size_z)`，相机/输入按正方形地图处理，导致 300k/500k 初始焦点落在 `(768, y, 768)` / `(1280, y, 1280)`（Z 超出实际 512 地图），相机朝地图外，且平移/指令落点 Z 边界错误。修复将地图尺寸拆为 `map_size_x` / `map_size_z`，相机焦点取 `(size_x/2, ground+1.5, size_z/2)`，平移夹紧与输入落点按 X/Z 分别使用实际边长；视距保持按较大边计算，10k/100k 现有相机参数不变。

下列为本次修复后同机复测结果（macOS / Apple M4，10 核，16 GB，rustc 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick，2026-12-22）：

采集命令：

```bash
TICKS=200 SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

#### Headless 四档复测（`--headless --report`，四档 `--expect-hash` 重复运行均通过）

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 0.874 | 0.779 | 0.960 | 2.985 | 3.476 | 29,984 | 49.4 | 182.3 | 9,904 | `[5000, 4904, 0]` | `0x30e917f82dc33578` |
| 100k (`alpha_100k.ron`) | 6.874 | 6.142 | 13.492 | 13.918 | 14.661 | 191,808 | 148.7 | 1453.2 | 99,905 | `[5000, 49971, 44934]` | `0x4dafb9161cf16962` |
| 300k (`alpha_300k.ron`) | 23.895 | 21.394 | 46.978 | 48.687 | 49.755 | 545,536 | 510.0 | 5019.8 | 299,411 | `[14988, 149759, 134664]` | `0x21b1c221c5283507` |
| 500k (`alpha_500k.ron`) | 39.509 | 35.693 | 77.927 | 81.378 | 82.464 | 883,712 | 865.9 | 8300.6 | 499,317 | `[24997, 249846, 224474]` | `0x34f5a66f9d2facc3` |

> 四档 `state_hash`、`alive_units`、`alive_by_kind`（9 槽）与 §4.2 基线及修复前一致；修复仅涉及 `craft-app` 相机/输入，不影响 `craft-tools` 无头模拟。耗时差异处于同机运行波动范围（与 §4.2 首轮基线同机同口径对比）。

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

#### GUI 100k 回归与阈值（macOS / M4）

`scripts/perf_bench.sh`（360 帧且至少 2.5 秒）默认远景与固定近景均通过全部阈值（`passed=True`，`failures=[]`）：

| 视角 | fps | sim_ms | pack_ms | instances | LOD [L0,L1,L2] | 阈值结果 |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| 默认远景 (`alpha_100k.ron`) | 110.3 | 9.94 | 1.71 | 78,937 | `[0, 0, 78128]` | pack ≤ 50、fps ≥ 20 通过 |
| 固定近景 (`CRAFT_CAM_*` x=256,z=110,yaw=π,pitch=0.45,dist=70) | 116.5 | 11.61 | 2.03 | 167,467 | `[8964, 9485, 49093]` | pack ≤ 30、fps ≥ 20 通过 |

#### 300k / 500k GUI 默认相机视觉验证

- `alpha_300k.ron`：默认相机焦点 `(768, ground+1.5, 256)`，视距 420；截图 `target/perf-bench/camera-fix/alpha_300k_default.png` 确认蓝方（z 小）位于画面下方、红方（z 大）位于上方，镜头从南侧朝 +Z 看向阵线中心，整条 1536 宽阵线正常入画；`[perf] fps=102.9 units=299888 inst=151281 lod=[0,0,149127] sim_ms=39.67 pack_ms=4.50`（首条 2 秒采样参考，非门限）。
- `alpha_500k.ron`：默认相机焦点 `(1280, ground+1.5, 256)`，视距 420；截图 `target/perf-bench/camera-fix/alpha_500k_default.png` 确认蓝方在下、红方在上、方向与构图正确；`[perf] fps=92.0 units=500000 inst=149576 lod=[0,0,149113] sim_ms=112.09 pack_ms=4.33`（首条 2 秒采样参考，非门限）。

#### Windows 平台复测（补充，2026-12-22）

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

> Windows 四档 `state_hash` 与 §4.2/§4.3 macOS 记录（10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`）不同；但 Windows 同平台重复运行 `--expect-hash` 全部通过，`alive_units`、`lod_counts`、`alive_by_kind` 与 macOS 一致。按 PRD「仅承诺同平台确定性」，这属于跨平台浮点差异；本次修复仅涉及 `craft-app` 相机/输入，不影响 `craft-tools` 无头模拟路径。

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

### 4.4 移动阶段确定性并行化（#68）后基线复测

`#68`（`perf/issue-68-movement-parallel`，基于相机修复后的 `main@afbdea8`）将 `update_ai_and_movement` 按连续同阵营块并行计算并保持 `state_hash` 不变；同机复测结果如下（macOS / Apple M4，10 核，16 GB，rustc 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick，2026-12-22，3 次运行中位数，`--expect-hash` 重复校验通过）。

采集命令：

```bash
TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

#### Headless 四档复测（3 次运行中位数）

| 场景 | tick avg | p50 | p95 | p99 | max | RSS (KB) | build_ms | wall_ms | alive_units | LOD [L0,L1,L2] | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10k (`alpha_10k.ron`) | 0.849 | 0.769 | 0.885 | 2.586 | 2.794 | 30,016 | 25.7 | 177.3 | 9,904 | `[5000, 4904, 0]` | `0x30e917f82dc33578` |
| 100k (`alpha_100k.ron`) | 5.259 | 4.501 | 12.305 | 12.988 | 13.891 | 193,408 | 148.0 | 1128.7 | 99,905 | `[5000, 49971, 44934]` | `0x4dafb9161cf16962` |
| 300k (`alpha_300k.ron`) | 19.213 | 16.493 | 43.483 | 45.260 | 46.120 | 551,424 | 500.8 | 4080.4 | 299,411 | `[14988, 149759, 134664]` | `0x21b1c221c5283507` |
| 500k (`alpha_500k.ron`) | 31.848 | 27.646 | 72.832 | 76.180 | 77.870 | 890,352 | 867.5 | 6769.4 | 499,317 | `[24997, 249846, 224474]` | `0x34f5a66f9d2facc3` |

> `state_hash`、`alive_units`、`alive_by_kind` 与 §4.2/§4.3 完全一致；1/2/4/8 worker 下 100k/300k 哈希均一致（1/2/4/8 worker movement avg：100k `3.884/2.399/1.740/1.663 ms`，300k `12.271/7.999/6.283/5.495 ms`，单次参考）。

与 §4.3 相机修复后基线（同机单次运行）对比：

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

#### Windows 平台复测（补充，2026-12-23）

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

> Windows 四档 `state_hash`、`alive_units`、`alive_by_kind` 与基线 `main@afbdea8` 逐位一致（Windows 平台 hash 本身与 macOS 不同，见 §4.3 说明）；四档 `--expect-hash` 重复校验通过。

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

#### Windows 10k 串行路径回退修复复测（commit `1e9f0ce`，2026-12-23）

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

### 4.5 分离阶段内存带宽与候选对优化（#69）

`#69` 在保持 `state_hash` 不变的前提下优化 `apply_separation`：

- 并行分片累积由「4 份稠密 `Vec<SepUnitAccum>` 每 tick 全量清零 + 全量归约」改为带世代戳的稀疏累积（`SepSparseAccum`），只初始化并归约本 tick 实际发生重叠/碰撞的单位；最终仍按分片 0..N 顺序归约，浮点累加顺序不变；
- `SepGrid` 的 `start/end` 合并为 `SepCellSpan`，邻格查询一次取回起止下标；内部格邻域遍历使用预计算线性偏移，去掉桶内必然有限的重复 `is_finite` 检查；
- `sep_units` 构建复用 `kind.def()` 避免重复目录访问；串行路径仍使用稠密累积。

#### 同机对比（macOS / Apple M4，10 核，16 GB，rustc 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick，基线与优化分支交替各 3 次取中位数）

| 场景 | separation avg 基线 → 优化后 | 比例 | separation p95 基线 → 优化后 | tick avg 基线 → 优化后 | tick p95 基线 → 优化后 |
| --- | --- | ---: | --- | --- | --- |
| 10k | 0.240 → 0.192 ms | 80.0% | 0.279 → 0.241 ms | 0.850 → 0.815 ms | 0.858 → 0.837 ms |
| 100k | 2.243 → 1.621 ms | **72.3%**（≤80%） | 2.455 → 1.816 ms | 5.252 → 4.620 ms（-12.0%） | 12.375 → 11.736 ms |
| 300k | 8.563 → 7.043 ms | 82.2% | 8.882 → 7.489 ms | 19.170 → 17.913 ms（-6.6%） | 43.239 → 41.795 ms |
| 500k | 14.356 → 11.786 ms | 82.1% | 14.793 → 12.417 ms | 31.703 → 29.646 ms（-6.5%） | 72.817 → 70.375 ms |

四档 `state_hash` 均保持不变（10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`）。

#### 内存流量与证据（200 tick 采样）

- 优化前：4 个逻辑分片各分配 `dense × size_of::<SepUnitAccum>(24B)` 的稠密缓冲；100k 为 400,000 槽位（9.6 MB），每 tick 清零写 + 归约读约 19.2 MB；300k 为 1,200,000 槽位（28.8 MB），每 tick 约 57.6 MB。
- 优化后：100k 每 tick 实际写入（1/2/4/8 等物理 worker 共 4 逻辑分片）平均 **2,770.5** 个槽位（最大合计 3,218，单分片最大 975），约为稠密槽位的 **0.69%**；300k 平均 **8,613.0** 个槽位（最大合计 10,432，单分片最大 2,870），约 **0.72%**。
- 候选对遍历集合与顺序未改变：100k 平均 341,131 次候选对判定/tick、300k 平均 4,167,175 次/tick；优化只减少累积缓冲初始化/归约内存流量及邻格查询成本。

### 4.6 索敌/战斗/弹道/快照阶段优化（#70）

`#70` 在保持 `state_hash` 不变的前提下优化非 movement/separation 阶段：

- **弹道阶段（projectile）**：不再在存在弹丸时按分离后的新位置整块重建 `SepGrid`，改为复用分离阶段网格并用 `sep_query_slack = (SEP_MAX_SPEED + IMPACT_MAX_KNOCKBACK_SPEED) * dt + 1e-3` 扩展 AABB/圆形查询的单元范围；实际候选仍按单位当前位置精确过滤并排序去重，结果与重建后查询逐位一致。弹道/fire 阶段后余量清零。
- **战斗阶段（combat）**：`CombatUnitCtx` 不再为所有单位复制 64B `UnitStats`，仅在使用武器/视线/近战判定的路径按需读取 `kind.default_stats()`；合并 stance 与小队状态查询，非玫瑰骑士/弓骑兵按兵种跳过稀疏侧表访问。
- **索敌阶段（acquire）**：profiling 显示 `AcquireGrid::rebuild` 约 0.366 ms（100k）；尝试过扁平 CSR 桶方案，100k 因两遍写入反增至约 1.0 ms，已回退保留原实现（分项数据见下）。
- **快照（snapshot）**：数据提取保持原有输出与分配口径（复用调用方缓冲 + `reserve`），本次未改变快照字段/结构；实测为内存带宽主导，耗时与基线持平（见下）。

#### 同机对比（macOS / Apple M4，10 核，16 GB，rustc 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick，基线与优化分支交替各 3 次取中位数）

基线：`main@dfbb43d`。

| 场景 | acquire avg 基线→后 | combat avg 基线→后 | projectile avg 基线→后 | 非 movement/separation tick 阶段合计 | tick avg 基线→后 | tick p95 基线→后 |
| --- | --- | --- | --- | --- | --- | --- |
| 10k | 0.0294 → 0.0295 ms | 0.0615 → 0.0579 ms | ~0 → ~0 ms | 0.0910 → 0.0874 ms（96.1%） | 0.8550 → 0.8536 ms（-0.2%） | 0.8798 → 0.8675 ms |
| 100k | 0.3981 → 0.3958 ms | 0.5217 → 0.4872 ms（-6.6%） | 0.2458 → 0.0078 ms（-96.8%） | **1.1656 → 0.8908 ms（76.4%，-23.6%）** | 5.2602 → 4.9934 ms（-5.1%） | 12.3399 → 11.8884 ms |
| 300k | 1.2822 → 1.2892 ms | 1.5857 → 1.4912 ms（-6.0%） | 1.5393 → 0.0183 ms（-98.8%） | **4.4071 → 2.7987 ms（63.5%，-36.5%）** | 19.2501 → 17.6811 ms（-8.2%） | 43.7198 → 41.8370 ms |
| 500k | 2.2295 → 2.1799 ms | 2.6409 → 2.4579 ms（-6.9%） | 2.5463 → 0.0275 ms（-98.9%） | **7.4166 → 4.6654 ms（62.9%，-37.1%）** | 32.0199 → 29.0781 ms（-9.2%） | 73.0118 → 69.5090 ms |

快照（snapshot）与 AI 分项（100k）：snapshot `0.3820 → 0.3836 ms`（持平，无新增/减少分配，输出缓冲复用），AI `0.0225 → 0.0220 ms`。
四档 `state_hash` 全部不变：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；`alpha_100k_all_kinds`、`fire_pot_demo`、`horse_archer_demo`、`rose_knight_spin_demo` 与 1000 tick 长跑哈希也与基线一致；1/2/4/8 worker 哈希一致。

### 4.7 流场整图计算（FlowField::compute）长尾优化（#79）

`#79` 在保持流场输出与 `state_hash` 逐位一致的前提下优化 `FlowField::compute` 的 Dial 热路径：

- 常规地图（`total * step_diag < u32::MAX`）使用 `u32` 距离数组替代 `u64`，减半距离数组内存访问；超界/极端尺度继续走原 `u64` 路径；
- 将高度表复制为 1 格 NaN 边界包裹的紧凑 `f32` 布局，所有格（含边界）统一使用固定线性邻格/拐角偏移，消除逐格取模除法、逐邻格边界判断与 `Option<f32>` 判别；
- 线程局部 `DialScratch` 复用高度/距离/方向编码与 1415 环桶缓冲（稳态无重复大块分配/页错误）；方向以 `u8` 编码，计算结束后顺序回写 `dirs`/`dists`；
- 邻居遍历顺序、松弛条件（`nd < dist`）、环桶 LIFO 顺序与边权量化完全不变；新增 `fast_and_legacy_dial_flow_fields_are_bitwise_identical` 单测验证快速/原路径逐位一致。

单次 `FlowField::compute` 耗时（macOS / Apple M4，release，200 tick 采样）：

| 场景 | 基线中位数 (max) | 优化后中位数 (max) | 变化 |
| --- | ---: | ---: | ---: |
| 100k（512×512，36 次/200 tick） | 6.660 ms (7.590 ms) | 3.844 ms (4.727 ms) | **-42.3%** |
| 300k（1536×512） | 24.100 ms (27.221 ms) | 13.236 ms (15.389 ms) | **-45.1%** |

tick / movement 对比（基线 `main@dfbb43d`，200 tick，3 次运行中位数）：

| 场景 | tick avg 基线→后 | tick p95 基线→后 | tick p99 基线→后 | movement avg 基线→后 | movement p95 基线→后 | movement p99 基线→后 |
| --- | --- | --- | --- | --- | --- | --- |
| 10k | 0.854 → 0.827 ms（-3.2%） | 0.882 → 0.870 ms | 2.586 → 1.892 ms | 0.520 → 0.495 ms | 0.471 → 0.471 ms | 2.225 → 1.572 ms |
| 100k | 5.180 → 4.923 ms（-5.0%） | 12.253 → 9.535 ms（**-22.2%**） | 12.738 → 9.850 ms（**-22.7%**） | 1.785 → 1.500 ms | 8.533 → 5.836 ms（**-31.6%**） | 9.169 → 6.161 ms（**-32.8%**） |
| 300k | 19.160 → 17.863 ms（-6.8%） | 43.433 → 31.964 ms（**-26.4%**） | 45.797 → 33.395 ms（**-27.1%**） | 6.032 → 4.866 ms | 30.275 → 18.808 ms（**-37.9%**） | 32.016 → 20.328 ms（**-36.5%**） |
| 500k | 31.524 → 29.627 ms（-6.0%） | 72.455 → 52.738 ms（**-27.2%**） | 75.680 → 55.112 ms（**-27.2%**） | 9.552 → 7.818 ms | 50.201 → 31.057 ms（**-38.1%**） | 53.486 → 33.228 ms（**-37.9%**） |

四档 `state_hash` 不变（10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`）；`alpha_100k_all_kinds`、`fire_pot_demo`、`horse_archer_demo`、`rose_knight_spin_demo`、`alpha_100k` 1000 tick 哈希一致；1/2/4/8 worker 哈希一致。

### 4.8 流场 Dial 边掩码与全可通行快路径（#79 路线 A 后续）

在 #79 基础上进一步降低 `FlowField::compute` 单次耗时，仍保持输出与 `state_hash` 逐位一致：

- `NavGrid` 构造时缓存每格 8 邻域可通行位图 `edge_masks: Vec<u8>`（位序与 `NEIGHBORS` 一致，`can_step` 的坡度/不可通行/对角拐角条件完全等价）；`set_surface` 只重算切比雪夫距离 ≤1 的受影响起点掩码（9×8 次检查）；
- 全图所有单元可行走且全部相邻转移允许时置 `all_edges_walkable`，Dial 走无高度读取、无坡度/拐角检查的平坦快路径（边界由 `dist_int` 哨兵 0 阻止）；否则走掩码路径，按位图跳过不可通行方向，避免每邻格重复高度读取与拐角检查；
- 保留 #79 的 `u32` 距离、1 格填充边界、预计算线性偏移、线程局部 `DialScratch` 复用，以及邻居遍历/松弛/Dial LIFO 顺序；
- 新增 `fast_flat_dial_matches_legacy_and_becomes_general_after_edit`、`masked_dial_matches_legacy_after_incremental_nav_edits` 单测，覆盖编辑后掩码增量更新与快速/原 Dial 逐位一致。

单次 `FlowField::compute` 临时插桩采样（macOS / Apple M4，release，200 tick，已移除插桩）：100k 平坦路径中位数 **1.881 ms**（max 2.185）、masked 路径 **3.491 ms**（max 3.573）；300k 平坦 **5.800 ms**（max 7.569）、masked **11.109 ms**（max 11.750）。对比 #79 同机中位数 3.844 ms / 13.236 ms，典型路径分别约 **-51% / -56%**（masked 路径约 -9% / -16%）。

同机对比（macOS M4，200 tick，基线 `main@38173cf`，3 次中位）：

| 场景 | tick avg 基线→后 | tick p95 基线→后 | tick p99 基线→后 | movement avg 基线→后 | movement p95 基线→后 | movement p99 基线→后 |
| --- | --- | --- | --- | --- | --- | --- |
| 10k | 0.785 → 0.751 ms（-4.3%） | 0.823 → 0.835 ms | 1.824 → 1.327 ms（**-27.2%**） | 0.501 → 0.469 ms | 0.473 → 0.463 ms | 1.563 → 1.072 ms（**-31.4%**） |
| 100k | 4.031 → 3.833 ms（-4.9%） | 8.461 → 6.293 ms（**-25.6%**） | 8.750 → 7.645 ms（**-12.6%**） | 1.479 → 1.283 ms（-13.3%） | 5.856 → 3.695 ms（**-36.9%**） | 6.122 → 4.976 ms（**-18.7%**） |
| 300k | 15.075 → 14.359 ms（-4.8%） | 28.983 → 21.901 ms（**-24.4%**） | 30.538 → 26.902 ms（**-11.9%**） | 4.947 → 4.306 ms（-12.9%） | 18.905 → 11.959 ms（**-36.7%**） | 20.260 → 15.927 ms（**-21.4%**） |
| 500k | 24.884 → 23.881 ms（-4.0%） | 48.392 → 36.455 ms（**-24.7%**） | 50.157 → 42.433 ms（**-15.4%**） | 7.827 → 6.782 ms（-13.4%） | 31.470 → 19.689 ms（**-37.4%**） | 33.854 → 21.086 ms（**-37.7%**） |

四档及 `all_kinds`/`fire_pot_demo`/`horse_archer_demo`/`rose_knight_spin_demo`/1000 tick 长跑 `state_hash` 与基线一致；1/2/4/8 worker 一致。1000 tick 100k 长跑 p99 `8.477 → 6.334 ms`（-25.3%），p95 基线与后基本持平（噪声内）。`edge_masks` 额外内存约 1 B/cell（100k 262 KB、300k 786 KB），RSS 实测无明显回退。

### 4.9 流场确定性预取与错峰（#79 路线 B）

`#83` 实现流场后台投机预取：把流场整图计算从关键 tick 移出，同时保持模拟语义与 `state_hash` 逐位不变。

- 预取结果进入独立 staging（不计入 `flow_cache`、不消耗 `flow_budget`、不提前可见）；仍只在原缓存 miss 点（串行 `flow_step_at` 与并行 `first_miss` 提交）消耗预算/插入 `flow_cache`，staging 命中则免算、否则同步回退；后台线程命名 `flow-prefetch`，候选任务队列 + 0 容量握手结果通道，最多保留 1 张就绪 staging + 1 张在途/握手流场；
- 确定性候选：
  - 扫描小队当前 `Move/AttackMove/Charge/Retreat` 指令目标点与独立单位指令目标点（按坐标 bit 去重后再解析 cell）；
  - `predict_battle_group_order_points` 只读预测未来 4 tick 内即将到期战斗群的指令目标点（基于当前战役目标、战斗群 home/lane offset/role 公式与 `clamp_group_objective`/`clamp_to_map`），按 `next_decision_tick` 缓存避免每 tick 重算；
  - `set_nav_grid`/`patch_nav_cells(topology_changed)` 递增预取 epoch 并清空 staging/队列；仅高度变化且可通行拓扑未变时保留 staging；staging TTL 16 tick，避免错误预测长期阻塞流水线；
- 小世界（单位数 < 2048）不启用后台预取，避免线程/扫描开销。

#### 200 tick 对比（macOS M4，基线 `main@19be895`，交替 3 次中位）

| 场景 | tick avg 基线→后 | tick p95 基线→后 | tick p99 基线→后 | movement avg 基线→后 | movement p95 基线→后 | movement p99 基线→后 | RSS 基线→后 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 10k | 0.751 → 0.752 ms（+0.1%） | 0.823 → 0.831 ms | 1.345 → **0.853 ms（-36.6%）** | 0.470 → 0.460 ms（-2.1%） | 0.468 → 0.482 ms | 1.068 → **0.490 ms（-54.1%）** | 30,640 → 31,760 KB |
| 100k | 3.854 → **3.602 ms（-6.5%）** | 6.248 → **4.236 ms（-32.2%）** | 7.651 → **4.374 ms（-42.8%）** | 1.277 → **1.032 ms（-19.2%）** | 3.696 → **1.616 ms（-56.3%）** | 4.917 → **1.702 ms（-65.4%）** | 195,344 → 198,928 KB（+1.8%） |
| 300k | 14.371 → **13.645 ms（-5.1%）** | 21.851 → **15.250 ms（-30.2%）** | 26.210 → **15.826 ms（-39.6%）** | 4.272 → **3.465 ms（-18.9%）** | 11.801 → **5.006 ms（-57.6%）** | 15.081 → **5.212 ms（-65.4%）** | 555,664 → 565,936 KB（+1.8%） |
| 500k | 23.791 → **22.851 ms（-4.0%）** | 36.577 → **25.848 ms（-29.3%）** | 42.519 → **30.095 ms（-29.2%）** | 6.786 → **5.770 ms（-15.0%）** | 19.670 → **8.397 ms（-57.3%）** | 21.818 → **8.887 ms（-59.3%）** | 909,040 → 925,040 KB（+1.8%） |

- staging 命中率：100k/300k 200 tick 内 20 次动态流场 miss 命中 **19 次（95%）**，仅 tick0 首帧回退同步计算（1 次）。
- 10k tick avg +0.1%、movement p95 +3.0%，在噪声/≤5% 验收内；p99 明显改善；100k/300k/500k 长尾大幅下降。
- 额外场景：`alpha_100k_all_kinds` tick avg 4.244→4.092 ms、p95 6.271→4.746 ms；`fire_pot_demo`/`horse_archer_demo`/`rose_knight_spin_demo` 不变；1000 tick 100k 长跑 tick avg 4.570→4.516 ms、p95 5.969→5.919 ms、p99 持平。
- 四档及全部额外场景/1000 tick/1/2/4/8 worker `state_hash` 与基线逐位一致；`cargo test --offline --workspace` 280 passed / 0 failed / 1 ignored doc-test；`craft-sim` clippy 无新增告警。RSS 增加约 1.8%，来自 staging 最多 2 张流场与导航快照，无无界增长。

---

## 5. Windows 性能排查步骤

1. **确认构建类型**：先确认运行的是 `target\release\craft-app.exe` 或 `cargo run --release`，不要用 debug 构建下结论（dev 的 `opt-level=1` 与 debug 断言会显著拖慢模拟/渲染）。
2. **打开性能日志**：设置 `CRAFT_PERF_LOG=1` 后启动 GUI，观察 `[perf]` 日志中的 `fps`、`sim_ms`、`pack_ms`、`lod=[L0,L1,L2]`、`inst`、`tick`：
   - `sim_ms` 高、`pack_ms` 低：瓶颈在模拟单步/后台线程；
   - `pack_ms` 高：瓶颈在主线程实例打包/LOD 选择；
   - 两者都低但 `fps` 低：排查 GPU/驱动/窗口合成/垂直同步。
3. **用基准脚本留档**：运行 `scripts/perf_bench.ps1`，保存 `target/perf-bench/summary.json`，记录机器、系统、构建配置和 tick 数，避免只凭肉眼判断。
4. **隔离模拟与渲染**：用 `--headless --scene scenes/alpha_100k.ron --ticks 200 --report ...` 测纯模拟；再对比 GUI 的 `sim_ms`/`pack_ms`，区分是模拟还是渲染问题。也可用 `CRAFT_RENDER=cpu` 对比 GPU 实例化与 CPU 回退路径。
5. **检查系统干扰**：
   - 电源计划切换为高性能/卓越性能，确认 CPU 未因温度降频；
   - 任务管理器确认没有其他进程抢占 CPU/GPU/磁盘；
   - 将仓库 `target\` 目录与 `cargo` 缓存目录加入 Windows Defender 排除项（避免链接/读写被杀毒扫描拖慢）；
   - 更新显卡驱动，确认未启用强制垂直同步或后台录屏/叠加层。
6. **确认确定性**：同一场景、同一 tick 数在不同运行中 `state_hash` 应一致；若不一致，先排查并行/浮点/迭代顺序问题，再讨论性能。
7. **提交问题信息**：附上 `summary.json`（或 `[perf]` 日志）、构建命令、`--scene` 与 `--ticks`、硬件/系统版本、是否 release，以及是否只在特定地图/规模下复现。

---

## 6. 测试组织与统一验证流程

### 6.1 测试结构

- `craft-sim` 集成测试按关注点拆分到 `crates/craft-sim/tests/sim_tests/`：
  - `core.rs`：属性/布阵/移动/近战/远程/分离/姿态/阵型；
  - `determinism.rs`：确定性、边界安全与分阶段计时无副作用校验；
  - `combat.rs`：导航绕路、LOS/隔墙、溅射与士气、RNG 独立流、溃逃与交战推进；
  - `snapshot_lod.rs`：模拟 LOD 配额与权威快照步进；
  - `ai_momentum.rs`：分层 AI、动量与碰撞冲量；
  - `common.rs`：共享 `MockTerrain`、导航网格与场景构造器。
- `craft-sim` 单元测试保留在各职责模块内（`acquire.rs`/`ballistic.rs`/`formation.rs`/`unit_def.rs` 等）；`craft-nav`、`craft-spatial`、`craft-voxel` 各自维护 `src/tests.rs`。
- `craft-app` 中体积较大的测试块已移出实现文件：`render/instancing_tests.rs`（实例打包/LOD）、`game_tests.rs`（应用状态与场景初始化），其余模块测试保留在各自文件末尾。
- 新增测试按上述归属放置；修改既有行为时优先在对应模块补充回归用例，不减少现有覆盖。

### 6.2 必跑检查

每次提交前在仓库根目录执行（均不依赖网络）：

```bash
cargo test --offline --workspace
cargo clippy --offline -p craft-sim -p craft-app --all-targets
git diff --check
```

### 6.3 性能与稳定性验证命令

```bash
# 1) 统一基准烟测（release 构建 + headless 10k/100k 分阶段耗时 + GUI 远景/近景 pack/fps + 阈值校验）
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1
scripts/perf_bench.sh
# 仅 headless、跳过 GUI（无显示环境/CI）：
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200

# 2) 固定种子确定性 + 状态哈希校验（hash 取上一次 --headless 报告）
target/release/craft-tools --headless --scene scenes/alpha_10k.ron --ticks 200 --expect-hash <hash>

# 3) soak 浸泡：检查内存增长、实体泄漏与不变量
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 2000 --soak --sample-interval 100 --report target/perf-bench/soak.json
```

Windows 下将 `target/release/craft-tools` 替换为 `target\release\craft-tools.exe`。基准结果保存在 `target/perf-bench/summary.json`，与 `docs/perf_baseline.json` 对比时需使用同一硬件、release profile、场景与 tick 数；关注 `tick_ms`、`stage_ms`、`rss_kb`、`state_hash` 与 GUI `pack_ms`/`fps`/`lod`/`instances` 的变化趋势。

### #43 火油投手（FirePotThrower）

- 新增火场 `Vec<FirePatch>` 与 `burning_units` 升序索引；无火场/无灼烧时每 tick 仅空分支判断，不遍历全部单位，既有 `alpha_10k` 200 tick 哈希保持 `0x30e917f82dc33578`。
- 有火场时每 4 tick 重建一次空间哈希并查询 2.8m 半径；最多 256 个火场，灼烧仅遍历 `burning_units`。
- 渲染端（GPU 特效优先）CPU 每帧只打包轻量元数据：视觉合并后的火场集群 2 条 × 32 字节（焦痕/火焰群）+ 每个灼烧单位 1 条 × 32 字节（灼烧单位上限 4096）；火焰与焦痕在 `fire_fx.wesl` 顶点/片元着色器中展开为像素网格硬边 billboard（每集群 1 张不透明像素焦痕 + 24 团随机小火焰 + 2 余烬，单位 5 小火焰 + 1 余烬，焦痕不透明覆盖避免半透明重叠条纹且 0.025m 贴地避免盖住单位），并由 GPU 时间 uniform（12fps 阶梯量化）驱动动画，单次透明 instanced draw（深度测试不写深度）；相比旧方案每火场 6 个方块实例（384 字节、72 三角形）降为每集群 64 字节元数据、最多 1 张焦痕 + 26 张火焰卡片（54 三角形），且不再每帧在 CPU 端重复打包/计算每团火焰。
- `alpha_100k_all_kinds.ron` 与内置演示会战已加入火油投手，`alive_by_kind` 扩为 9 槽，其 `state_hash` / 性能基线需按平台复测后刷新。

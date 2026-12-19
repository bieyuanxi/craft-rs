# Craft-rs 性能验证与发布构建说明

本文档说明如何用 release 构建做性能验证、如何运行统一基准脚本、release profile 的评估结论，以及 Windows 上的性能排查步骤。

> 重要：日常开发使用 `cargo run -p craft-app`（dev profile，`opt-level = 1`）只适合功能调试，**不能用于性能判断**。性能验收和发布必须使用 `--release`。

---

## 1. 发布/性能验证构建命令

```bash
# 只构建 release 可执行文件（推荐用于性能测试）
cargo build --release --offline -p craft-app

# 直接以 release 运行 10 万规模场景
cargo run --release --offline -p craft-app -- --scene scenes/alpha_100k.ron

# 无头模拟（不启动窗口/渲染，用于测模拟单步耗时）
target/release/craft-app --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/100k.json
```

Windows 下可执行文件路径为 `target\release\craft-app.exe`，命令参数相同：

```powershell
target\release\craft-app.exe --scene scenes\alpha_100k.ron
target\release\craft-app.exe --headless --scene scenes\alpha_100k.ron --ticks 200 --report target\perf-bench\100k.json
```

`--headless --report` 输出的 JSON 包含：`tick_ms`（avg/p50/p95/p99/max）、`wall_ms`、`build_ms`、`rss_kb`、`state_hash`、`alive_units`、`ai_max_ms` 等字段。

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
```

```bash
# macOS / Linux
scripts/perf_bench.sh
TICKS=400 SKIP_BUILD=1 SKIP_GUI=1 scripts/perf_bench.sh
```

脚本会生成：

| 文件 | 内容 |
| --- | --- |
| `target/perf-bench/10k.json` | `scenes/alpha_10k.ron` 的 headless 原始报告 |
| `target/perf-bench/100k.json` | `scenes/alpha_100k.ron` 的 headless 原始报告 |
| `target/perf-bench/gui_default_perf.log` | 默认远景 GUI `CRAFT_PERF_LOG=1` 采样日志（可选） |
| `target/perf-bench/gui_closeup_perf.log` | 固定近景 GUI `CRAFT_PERF_LOG=1` 采样日志（可选） |
| `target/perf-bench/summary.json` | 汇总指标、阈值与通过/失败结果 |

`summary.json` 汇总字段：

- `scenes.10k` / `scenes.100k`：`tick_avg_ms`、`tick_p50_ms`、`tick_p95_ms`、`tick_p99_ms`、`tick_max_ms`、`rss_kb`、`state_hash`、`alive_units`、`build_ms`、`wall_ms`、`ai_max_ms`；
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
| 10k（`scenes/alpha_10k.ron`） | 2.97 ms | 2.71 ms | 4.08 ms | 6.24 ms | 7.04 ms | 40,488 KB | `0xb45460e71bc4934d` |
| 100k（`scenes/alpha_100k.ron`） | 16.95 ms | 15.64 ms | 28.57 ms | 31.09 ms | 32.38 ms | 197,100 KB | `0xc8ea300f35f5406d` |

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

# Craft-rs 性能验证与发布构建说明

本文档说明如何用 release 构建做性能验证、如何运行统一基准脚本、release profile 的评估结论，以及 Windows 上的性能排查步骤。单次实测基线不写在本文件，统一记录在 [`docs/perf/records/`](perf/records/)（规范见 [`docs/perf/README.md`](perf/README.md)）。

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

评估结论（Windows 11 / i5-12490F 6 核 12 线程 / 16 GB，release，headless 200 tick；表中 `state_hash` 为 #12 之前的历史数据，当前基线见 `docs/perf/records/` 下各记录）：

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

## 4. 性能基线记录

单次优化、复测与初始基线数据不再追加到本文，而是按“一条优化/验证一条独立记录”保存在 [`docs/perf/records/`](perf/records/) 下；机器可读 JSON 快照保存在 [`docs/perf/baselines/`](perf/baselines/)。

- 目录结构、命名规则、记录模板与追加规则见 [`docs/perf/README.md`](perf/README.md)
- 新记录模板见 [`docs/perf/TEMPLATE.md`](perf/TEMPLATE.md)
- 查看按日期排序的记录索引：`python3 scripts/perf_records.py list`
- 校验全部记录与基线快照：`python3 scripts/perf_records.py check`

> 新增性能数据请只新增 `docs/perf/records/<YYYY-MM-DD>-<topic>-<slug>.md`（以及可选的 `docs/perf/baselines/*.json`），不要修改已有记录或本文，避免多个性能 PR 在同一文件冲突。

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

Windows 下将 `target/release/craft-tools` 替换为 `target\release\craft-tools.exe`。基准结果保存在 `target/perf-bench/summary.json`，与 `docs/perf/records/` 中同平台、同口径基线记录（或 `docs/perf/baselines/` 下的 JSON 快照）对比时需使用同一硬件、release profile、场景与 tick 数；关注 `tick_ms`、`stage_ms`、`rss_kb`、`state_hash` 与 GUI `pack_ms`/`fps`/`lod`/`instances` 的变化趋势。

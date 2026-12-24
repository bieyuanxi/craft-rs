# GUI 快照投影流式化与 LOD 角度折叠快路径

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-gui-projection-streaming` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | PR #114 / 分支 `perf/gui-projection` / commit `e53c124`（记录 `19e452e`）/ 基线 `main@64a91c6` |
| 平台 | macOS 27.0.1（Build 26A434）/ Apple M4（10 核，4P+6E）/ 16 GB / release；Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）/ release（均为 `lto="thin"` + `codegen-units=1`，200 tick） |
| 基线 | `main@64a91c6`；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md) |
| 结论 | macOS GUI worker：100k 固定近景 `sim_ms` 中位数 **-11.6%**、100k 默认远景 **-10.0%**、300k 固定近景 **-11.4%**（均值 -13.6%，max -26%）；worker 采样中快照+投影耗时占 step 比例约 **38%～40% → 20%～21%**。Windows 复测（`19e452e`）：100k 默认/近景、300k 近景 `sim_ms` 中位数 **-12.7% / -9.9% / -6.9%**（均值 -16.2% / -12.2% / -8.9%），pack/fps 基本持平，headless 与 RSS 无回退；双平台四档及额外场景 `state_hash` 全部不变 |

## 背景与发现

此前 GUI 侧采样（`sample` 栈采样 + `CRAFT_PERF_LOG=1`）显示 300k 固定近景中：

- worker 线程除 `step_world` 外，`SimWorld::units_snapshot` 与 `SnapshotProjector::project` 合计占 worker 活跃栈采样约 25%～28%（相对 `step_world` 约 37%～40%）；
- `SnapshotProjector::project` 对每个 LOD 单位每 tick 调用 `lerp_angle`，旧 `wrap_angle` 用 `(angle + PI).rem_euclid(TAU) - PI`，在 300k 单位热路径上产生大量 `fmodf`；
- worker 每 tick 先把全部存活单位写入 `Vec<SimSnapshot>`（300k 约 20MB 级中间缓冲），再由投影层逐项读取并写出 `Vec<UnitSnapshot>`，存在二次内存写读；GUI 主线程渲染/打包在同一进程竞争 CPU，worker 额外耗时直接抬高 `sim_ms`；
- 投影层切片入口每次都全量扫描 `sim.iter().map(|s| s.id).max()` 求最大 id（快照约定按 UnitId 升序，末项即最大 id）。

## 改动

- **流式快照消费**（`crates/craft-sim/src/snapshot.rs`、`crates/craft-app/src/snapshot_projection.rs`、`crates/craft-app/src/sim_worker.rs`）：
  - 新增 `SimWorld::for_each_unit_snapshot`，按 UnitId 升序逐单位回调产出权威 `SimSnapshot`；`units_snapshot` 复用同一实现，保持输出顺序/字段不变；
  - 新增 `SnapshotProjector::project_world` 直接在同一遍历内投影到 `UnitSnapshot`；GUI worker 改为调用 `project_world`，不再分配和读写整块 `Vec<SimSnapshot>`；
  - `project_initial_snapshot` 初始化也走流式入口；`project` 切片入口保留供投影回归测试对照（`#[cfg(test)]`）；
- **投影快路径**（`crates/craft-app/src/snapshot_projection.rs`）：
  - `wrap_angle` 改为与 `craft-sim::util::wrap_angle` 同款、逐位等价的范围折叠快路径，避免热路径 `fmodf`；
  - LOD 步长恒为 1/2/4 的 2 的幂，取余改用位掩码；`states` 入口一次扩容（`project_world` 按 `slot_counts().unit_slots`）；
  - 保留原有 Idle/Windup/Recovery 提示逻辑与 LOD 重置语义；
- **快照字段构建小优化**（`crates/craft-sim/src/snapshot.rs`）：灼烧列表用顺序指针归并替代 `Peekable`；连续同小队单位缓存士气；`hp_ratio` 直接读兵种定义 `max_hp`（与 `Unit::stats()` 同值）；输出字段/顺序不变；
- 更新 `docs/gui-bridge-contract.md` 的流式入口与回归测试说明；不改变模拟规则、渲染布局或 `state_hash` 输入。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；
- 基线二进制：`main@64a91c6` 构建的 `craft-app`（保存为 `craft-app-base64`）；优化二进制：`perf/gui-projection@e53c124` 构建的 `craft-app`；
- A/B 口径：同机交替运行，每次启动 GUI 后 9 秒终止并采集 `CRAFT_PERF_LOG=1` 的 `[perf]` 日志；丢弃每条日志首个启动瞬态采样，保留稳态样本；100k 固定近景/默认远景各 3 轮（每侧 8～9 条稳态样本）、300k 固定近景 4 轮（每侧 8 条）；期间存在系统后台负载（StorageManagementService/桌面进程等），数值取中位数并附 IQR/原始样本；
- 固定近景参数：`CRAFT_CAM_FOCUS_X=256`（300k 为 768）、`CRAFT_CAM_FOCUS_Z=110`、`CRAFT_CAM_YAW=3.14159265`、`CRAFT_CAM_PITCH=0.45`、`CRAFT_CAM_DIST=70`；
- 采集/验证命令：

```bash
cargo build --release --offline --bin craft-app
cargo build --release --offline --bin craft-tools

# 官方烟测（release + 四档 headless + GUI 默认/近景 + 哈希复核）
SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 TICKS=200 GUI_FRAMES=360 \
  OUT_DIR=target/perf-bench/gui-projection-smoke bash scripts/perf_bench.sh

# 确定性/worker 档位
CRAFT_SIM_WORKERS=1 target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --expect-hash 0x21b1c221c5283507
CRAFT_SIM_WORKERS=8 target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --expect-hash 0x21b1c221c5283507

cargo test --offline --workspace
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check
git diff --check
```

## 结果

### GUI A/B（`CRAFT_PERF_LOG=1`，同机交替，稳态采样）

| 场景 | 指标 | 基线 `main@64a91c6` | 优化 `e53c124` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 100k 固定近景 | `sim_ms` 中位数（IQR） | 6.79 ms（6.44～7.20） | **6.00 ms（5.77～6.38）** | **-11.6%** |
| 100k 固定近景 | `sim_ms` 均值 / 样本数 | 7.39 ms / 9（含一次 12.39 瞬时离群） | 6.07 ms / 8 | -17.8%（中位数更稳） |
| 100k 固定近景 | fps / `pack_ms` 中位数 | 144.0 / 1.65 ms | 144.0 / 1.65 ms | 持平 |
| 100k 默认远景 | `sim_ms` 中位数（IQR） | 5.48 ms（5.39～5.81） | **4.93 ms（4.82～5.00）** | **-10.0%** |
| 100k 默认远景 | `sim_ms` 均值 / 样本数 | 5.56 ms / 9 | 4.93 ms / 9 | -11.3% |
| 100k 默认远景 | fps / `pack_ms` 中位数 | 144.0 / 1.90 ms | 144.0 / 1.91 ms | 持平 |
| 300k 固定近景 | `sim_ms` 中位数（IQR） | 24.27 ms（23.48～25.37） | **21.52 ms（19.59～22.91）** | **-11.4%** |
| 300k 固定近景 | `sim_ms` 均值 / max | 24.66 ms / 31.34 ms | **21.30 ms / 23.18 ms** | **-13.6% / -26.0%** |
| 300k 固定近景 | fps / `pack_ms` 中位数 | 124.7 / 4.59 ms | 127.2 / 4.29 ms | +2.0%（fps）/ 噪声内 |

### worker 栈采样（`sample`，300k 固定近景，alpha_300k）

| 轮次 | 基线：快照+投影 / `step_world` 采样 | 优化：`project_world` / `step_world` 采样 | 相对变化 |
| --- | ---: | ---: | ---: |
| 第 1 轮 | (112+67) / 483 = 37.1% | 115 / 569 = 20.2% | -45.5%（相对占比） |
| 第 2 轮 | (145+84) / 574 = 39.9% | 138 / 645 = 21.4% | -46.4%（相对占比） |

- 两轮采样中 worker 总采样基线分别为 705/831，优化为 717/814；快照+投影合并采样占 worker 活跃栈由 25.4%/27.6% 降至 16.0%/17.0%；说明收益主要来自消除 `Vec<SimSnapshot>` 中间缓冲的二遍构造/读取与逐单位角度 `fmodf`，而非模拟步本身变化（`step_world` 占比随系统负载波动）。

### 官方烟测（macOS，`SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 TICKS=200 GUI_FRAMES=360`）

- `passed=true`、`failures=[]`；
- headless 200 tick：10k `0.61 ms`、100k `2.68 ms`、300k `8.14 ms`、500k `13.77 ms`（均通过阈值；运行时有系统后台负载，仅作 smoke 通过记录）；
- GUI 100k（首个稳态采样）：默认 `fps=117.3 sim_ms=5.04 pack_ms=1.71`、固定近景 `fps=117.1 sim_ms=6.70 pack_ms=1.60`，截图与阈值均通过；
- 机器可读 A/B 原始样本与采样计数：[JSON 快照](../baselines/2026-12-24-gui-projection-streaming.json)。

## 对比与结论

- 达到渲染/表现侧首轮目标：三个 GUI 观察视角的 `sim_ms` 中位数均下降约 10%～12%，300k 固定近景均值 -13.6%、最差样本 31.34→23.18 ms；`pack_ms` 与实例/LOD 数不变，说明优化集中在 worker 快照/投影路径且未改变渲染输出；
- 收益分解：角度折叠移除 `fmodf` + 流式快照去掉 300k 单位中间数组，使 worker 栈采样中快照+投影相对 step 的占比从约 38%～40% 降至约 20%～21%；100k/300k 收益方向一致；
- 后续仍可在渲染侧继续评估 `pack_instances`/主线程可见性与实例打包（本轮未改）；模拟侧 backlog 保持独立。

## Windows 复测（PR #114 评论，提交 `19e452e`）

- 环境：Windows 10 Home 10.0.19045（Build 19045）/ AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop GPU（Vulkan）；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；基线 `main@64a91c6`，PR `perf/gui-projection @ 19e452e`；200 tick；
- 基础检查：
  - `cargo check --offline --workspace --all-targets` 通过；
  - `cargo test --offline --workspace`：**290 passed / 0 failed / 1 ignored doc-test**（含新增 `project_world_matches_snapshot_projection_and_clears_output`、`projection_wrap_angle_fast_path_matches_rem_euclid_bitwise`）；
  - `cargo clippy --offline -p craft-sim -p craft-app --all-targets` exit 0（告警均在既有未改动文件，无新增告警）；`cargo clippy --offline -p craft-sim --lib -- -D warnings` 通过；
  - `python scripts/perf_records.py check`：**PASS**（19 条记录，4 个基线 JSON 快照）；
  - 官方 `scripts/perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash`：**PASS**（`passed=true`、`failures=[]`）；headless 四档 10k/100k/300k/500k avg `1.89 / 8.68 / 24.99 / 40.72 ms`（四档 `-VerifyHash` 通过）；GUI default `fps=97.5 sim_ms=17.73 pack_ms=6.12`、closeup `fps=86.3 sim_ms=22.46 pack_ms=9.59`，截图 2880×1800 正常。
- A/B 口径：基线与 PR release 二进制同机交替，每次启动 9 秒并丢弃首个瞬态采样；100k 默认/近景每侧 5 轮共 10 条稳态样本，300k 固定近景每侧 12 轮共 12 条稳态样本（固定近景参数同 PR：`FOCUS_Z=110`、`YAW=3.14159265`、`PITCH=0.45`、`DIST=70`，100k `FOCUS_X=256`、300k `FOCUS_X=768`）。

| 场景 | `sim_ms` 中位数（IQR）基线→PR | `sim_ms` 均值 基线→PR | `pack_ms` 中位 基线→PR | fps 中位 基线→PR |
| --- | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 18.95（18.70～21.43）→ **16.55（16.00～17.59）ms，-12.7%** | 20.41 → **17.09 ms（-16.2%）** | 7.02 → 6.61 ms（-5.8%） | 83.8 → 86.8（+3.6%） |
| 100k 固定近景 | 21.97（21.37～25.59）→ **19.79（19.20～22.18）ms，-9.9%** | 23.81 → **20.91 ms（-12.2%）** | 8.81 → 9.36 ms（+6.2%） | 70.6 → 70.9（+0.4%） |
| 300k 固定近景 | 54.64（49.64～62.59）→ **50.86（47.98～55.86）ms，-6.9%** | 57.75 → **52.63 ms（-8.9%）** | 12.00 → 12.85 ms（+7.1%） | 37.2 → 37.0（-0.5%） |

- Windows 收益方向与 macOS 一致，三组 IQR 均向低值移动；绝对耗时高于 macOS，相对改善稳定在 `-6.9%～-12.7%`（中位数）/ `-8.9%～-16.2%`（均值）；
- 实例数/LOD：100k 默认 `104,856→104,856`、100k 近景 `233,574→233,574`、300k 近景 `239,287→238,530`（-0.3%，帧时机/LOD 采样差异）；
- `pack_ms` 中位变化 `-5.8%～+7.1%`（各场景 IQR 重叠；PR 未改实例打包/渲染路径），fps 中位变化 `-0.5%～+3.6%`；采样期间存在后台负载抖动，未见系统性渲染回退；
- headless 四档 5 次交替 A/B：tick avg 变化 `+1.3% / +0.7% / +0.1% / +0.6%`（`1.855→1.878 / 7.976→8.032 / 23.075→23.101 / 38.390→38.606 ms`），tick p95 变化 `+1.5% / +1.6% / +0.9% / -0.5%`，RSS 基本不变（PR 未修改模拟热路径，噪声内无回退）；
- Windows 确定性：四档 `state_hash` 与基线一致（10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`）；`CRAFT_SIM_WORKERS=1/4/8` 100k/300k `--expect-hash` 全部 exit 0；额外场景一致：`alpha_100k_all_kinds` 400t `0x226c28e0aa335923`、`fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x905408cdf93ea07d`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x6514761da1cf8c84`；
- 结论：Windows 侧复测通过，`sim_ms` 中位数稳定下降 `6.9%～12.7%`，实例数/fps 基本持平，`pack_ms` 波动未构成系统性回退，headless 与 RSS 无回退。

## 确定性与注意事项

- 四档 200 tick `state_hash` 与基线一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；官方脚本四档 `--expect-hash` 独立进程复跑通过；
- `CRAFT_SIM_WORKERS=1/4/8` 下 alpha_100k/alpha_300k 200t 哈希全部一致；
- 额外场景通过：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`、`fire_pot_demo` 400t `0x43bf4d999a228651`、`horse_archer_demo` 400t `0x8a96262553b5d3b4`、`rose_knight_spin_demo` 400t `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`；
- 投影输出不变式由 `project_world_matches_snapshot_projection_and_clears_output` 逐字段对照验证；`wrap_angle` 由位级遍历测试验证与旧公式逐位一致；复用的旧输出条目清空由既有/新增测试共同覆盖；
- GUI 数值受同机后台负载影响明显（macOS 本轮存在 StorageManagementService 等占用），已以交替采样、中位数/IQR 与原始样本记录；Windows 复测已在 `19e452e` 完成并通过（见上），跨平台数值/哈希仅作平台内比较。

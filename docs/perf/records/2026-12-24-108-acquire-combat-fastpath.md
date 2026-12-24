# 战斗无目标快路径与索敌网格并行重建（#108 / PR #109）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-108-acquire-combat-fastpath` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | #108 / PR #109 / commit `bb70918` / `main@34f9670`（PR #101 合并后） |
| 平台 | macOS 27.0.1 / Apple M4（10 核，4P+6E）/ 16 GB / release；Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）/ release（均为 `lto="thin"` + `codegen-units=1`，200 tick） |
| 基线 | `main@34f9670`；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[分离快照优化（#100）](2026-12-24-100-separation-geometry-snapshot.md) |
| 结论 | macOS：100k/300k/500k combat avg **-53.6% / -44.0% / -43.4%**、acquire avg **-27.4% / -22.0% / -20.0%**、tick avg **-10.2% / -11.0% / -10.4%**、tick p95 **-7.5% / -8.3% / -7.6%**；10k combat -46.9%、tick avg -6.1%。Windows 复测（`ae62de3`）：100k/300k/500k combat avg **-30.7% / -20.4% / -20.0%**、acquire avg **-36.9% / -31.9% / -32.7%**、tick avg **-10.8% / -7.5% / -7.3%**、tick p95 **-13.4% / -6.9% / -5.9%**；Windows 300k tick p95 降至 **30.365 ms（进入 31.25 ms 预算）**；双平台各档 `state_hash` 不变，RSS 大场景约 +1.1%～+1.3%（有界） |

## 背景与发现

PR #101 后 300k/500k 阶段占比约为 separation ~34%、movement ~32%、combat ~17%、acquire ~14%；combat 与 acquire 仍是串行阶段：

- 临时子阶段计时（`CRAFT_ACQ_SUB`，已移除）显示 acquire 中约 90% 耗时来自 `rebuild_acquire_grid`：100k `0.38ms`、300k `1.17ms`、500k `1.99ms`；`refresh_squad_targets` 仅约 `0.13/0.29ms`（300k/500k）；
- `update_combat` 每 tick 遍历全部存活单位；大量普通单位处于 `target=None` 且干净 `AttackPhase::Idle`，但仍构造完整 `CombatUnitCtx`、查询小队/姿态/武器/技能并进入完整攻击分支；
- 临时对照验证（已移除）显示：若把并行 acquire 大函数内联进 `rebuild_acquire_grid`，10k 与 `CRAFT_SIM_WORKERS=1` 的串行桶扫描会因 codegen/寄存器压力回退约 0.2～0.3ms/tick；改为 `#[inline(never)]` 后恢复基线水平。

## 改动

- **Combat 无目标 Idle 快路径**（`crates/craft-sim/src/combat.rs`）：
  - 在完成 `attack_cooldown` 递减与 `Recovery → Idle` 转换后，对非 `HorseArcher` / 非 `RoseKnight` 单位，若 `target=None` 且 `windup_timer=0`、`windup_total=0`、`windup_target=None`、`windup_impact_seq=0`，直接 `continue`；
  - 该条件下 HoldFire/Routing 的 `clear_attack_phase` 也是空操作（字段已全零/None），且无 skirmisher/spin 状态，跳过上下文加载与目标/技能分支不改变任何单位字段；
  - 其他单位（HorseArcher、RoseKnight、有目标/前摇/Recovery 等单位）完全走原逻辑；
- **Acquire 网格并行重建**（`crates/craft-sim/src/acquire.rs`、`crates/craft-sim/src/movement/acquire.rs`）：
  - 新增 `AcquireGrid::rebuild_from_units_parallel`：固定 4 个连续 UnitId 分片，由 `StagePool::run_shards` 并行写入每分片本地桶（按 `team*cell` 展平）；随后按分片顺序归并回每格；
  - 分片切片按 UnitId 连续升序，同格条目归并后仍严格按 UnitId 升序，与串行 `rebuild` 的 teams 顺序、每格条目、prefix 和与 total 逐位一致；
  - `SimWorld::rebuild_acquire_grid` 仅在 `units.len() >= 32768 && workers > 1 && teams_aligned` 时走并行；首 tick、小场景（10k）、单 worker 或新 team 未对齐时回退原串行路径；
  - `rebuild_from_units_parallel` 标记 `#[inline(never)]` 以保持串行路径 codegen（已实测恢复 10k/1-worker 性能）；
  - 固定 4 分片对比过 8/16 分片：4 分片 acquire 均值最优（300k `1.036 vs 1.050/1.063ms`、500k `1.861 vs 1.863/1.894ms`）；
- 新增单测 `parallel_rebuild_matches_serial_bit_for_bit`：9000+ 单位、多阵营、死亡/非有限位置、越界位置，验证 `workers=1/2/4/8` 与串行 `teams/total/prefix` 完全一致。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；200 tick；
- 基线：`main@34f9670` release `craft-tools`；优化：PR #109 commit `bb70918` release `craft-tools`；
- A/B 口径：同机交替运行（10k/100k/300k 各 5 次、500k 3 次取中位数）；测量期间确认无自托管 CI/构建任务抢占 CPU；
- 官方烟测：`SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1`，四档独立进程校验 `--expect-hash`；
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/300k.json

TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 \
  OUT_DIR=target/perf-bench/acq-combat-final bash scripts/perf_bench.sh
```

## 结果

### A/B 中位数（同机交替，200 tick）

| 场景 | 指标 | 基线 `main@34f9670` | 优化 `bb70918` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | combat avg / p95 / p99 / max | 0.062 / 0.084 / 0.090 / 0.109 ms | 0.033 / 0.057 / 0.062 / 0.064 ms | **-46.9% / -32.3% / -31.1% / -41.3%** |
| 10k | acquire avg / p95 | 0.035 / 0.054 ms | 0.032 / 0.045 ms | -8.5% / -16.4% |
| 10k | tick avg / p95 / p99 / max | 0.697 / 0.782 / 0.839 / 1.579 ms | 0.654 / 0.734 / 0.764 / 1.579 ms | **-6.1% / -6.1% / -8.9% / 0.0%** |
| 100k | combat avg / p95 / p99 / max | 0.526 / 0.599 / 0.673 / 0.721 ms | 0.244 / 0.284 / 0.439 / 0.490 ms | **-53.6% / -52.6% / -34.8% / -32.0%** |
| 100k | acquire avg / p95 / p99 / max | 0.404 / 0.472 / 0.535 / 0.734 ms | 0.294 / 0.392 / 0.520 / 0.709 ms | **-27.4% / -17.0% / -2.8% / -3.4%** |
| 100k | tick avg / p95 / p99 / max | 3.159 / 3.777 / 4.133 / 8.128 ms | 2.837 / 3.494 / 3.816 / 7.605 ms | **-10.2% / -7.5% / -7.7% / -6.4%** |
| 300k | combat avg / p95 / p99 / max | 1.602 / 1.754 / 1.797 / 1.880 ms | 0.898 / 1.088 / 1.203 / 1.293 ms | **-44.0% / -38.0% / -33.1% / -31.2%** |
| 300k | acquire avg / p95 / p99 / max | 1.345 / 1.559 / 1.712 / 2.460 ms | 1.048 / 1.291 / 1.500 / 2.328 ms | **-22.0% / -17.1% / -12.4% / -5.4%** |
| 300k | tick avg / p95 / p99 / max | 9.918 / 11.558 / 12.270 / 23.841 ms | 8.830 / 10.594 / 11.687 / 22.977 ms | **-11.0% / -8.3% / -4.8% / -3.6%** |
| 500k | combat avg / p95 / p99 / max | 2.680 / 2.851 / 2.904 / 2.927 ms | 1.517 / 1.786 / 1.895 / 2.013 ms | **-43.4% / -37.4% / -34.7% / -31.2%** |
| 500k | acquire avg / p95 / p99 / max | 2.328 / 2.612 / 2.914 / 3.737 ms | 1.862 / 2.159 / 2.560 / 3.909 ms | **-20.0% / -17.4% / -12.2% / +4.6%*** |
| 500k | tick avg / p95 / p99 / max | 16.547 / 19.122 / 19.812 / 39.023 ms | 14.832 / 17.677 / 18.324 / 38.169 ms | **-10.4% / -7.6% / -7.5% / -2.2%** |

\* 500k acquire max 为单样本长尾（p95/p99 与均值均明显改善）；movement avg 噪声内（100k `1.009→0.966`、300k `3.265→3.174`、500k `5.349→5.209`），separation 300k/500k 持平（3.401→3.400 / 5.609→5.645 ms），100k 单轮 separation 偏高约 +0.12ms（1.149→1.266ms，绝对值小且 tick 仍 -10.2%）。

- RSS：10k `31,488→31,552 KB`；100k `195,264→197,728 KB`（+2.4MB）；300k `557,424→564,592 KB`（+7.2MB）；500k `910,960→922,336 KB`（+11.4MB），约为并行分片桶缓存（4 分片本地桶 + 归并），约 +1.3% 有界。

### 官方 `perf_bench.sh` 单次复测（`SKIP_GUI=1`，headless 四档）

| 场景 | tick avg / p95 / p99 / max | combat avg / p95 | acquire avg / p95 | movement avg | separation avg | RSS | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 10k | 0.636 / 0.716 / 0.755 / 1.746 ms | 0.032 / 0.054 ms | 0.030 / 0.045 ms | 0.407 ms | 0.162 ms | 31,584 KB | `0x30e917f82dc33578` |
| 100k | 2.805 / 3.459 / 3.756 / 7.755 ms | 0.240 / 0.267 ms | 0.291 / 0.386 ms | 0.955 ms | 1.243 ms | 197,680 KB | `0x4dafb9161cf16962` |
| 300k | 8.849 / 10.715 / 11.319 / 23.185 ms | 0.895 / 1.113 ms | 1.059 / 1.262 ms | 3.186 ms | 3.395 ms | 564,496 KB | `0x21b1c221c5283507` |
| 500k | 14.944 / 17.811 / 18.401 / 37.838 ms | 1.534 / 1.822 ms | 1.877 / 2.278 ms | 5.277 ms | 5.670 ms | 922,512 KB | `0x34f5a66f9d2facc3` |

- `VERIFY_HASH=1` 四档独立进程校验通过；`summary.json`：`passed=true`、`failures=[]`。

## 对比与结论

- 达到目标：100k/300k/500k combat avg -43%～-54%、acquire avg -20%～-27%、tick avg -10.2%～-11.0%、tick p95 -7.5%～-8.3%；10k tick avg/p95 -6.1%，无 10k 或单 worker 回退；
- combat 快路径通过清楚列举所有会写入状态的条件，直接跳过无目标 Idle 普通单位；acquire 并行重建保持与串行逐位一致的 UnitId 分桶顺序与 teams/prefix/total；
- 下一步可继续优化剩余 separation/movement 尾部、或评估 acquire 分片桶缓存的内存/缓存占用（当前 +1.3% RSS）。

## Windows 复测（PR #109 评论，最终提交 `ae62de3`）

- 环境：Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；基线 `main@34f9670`，PR `ae62de3`（代码 `bb70918`）；200 tick；
- 基础检查：
  - `cargo check --offline --workspace --all-targets` 通过；
  - `cargo test --offline --workspace`：**288 passed / 0 failed / 1 ignored doc-test**（`craft-sim` 34 lib + 81 integration，含新增 `parallel_rebuild_matches_serial_bit_for_bit`）；
  - `cargo clippy --offline -p craft-sim --lib -- -D warnings` 通过；
  - `cargo build --release --offline --bin craft-tools` 成功；
  - `scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales -VerifyHash`：**PASS**（`passed=true`、`failures=[]`，四档 `--expect-hash` 通过）。
- A/B 口径：基线与 PR release 二进制同机交替 5 次取中位数（200 tick）。

| 场景 | combat avg 基线→PR | combat p95 | acquire avg | acquire p95 | tick avg | tick p95 | tick p99 | RSS 基线→PR |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.135 → **0.075 ms（-44.0%）** | 0.236 → 0.164 ms（-30.3%） | 0.143 → 0.144 ms（+0.8%） | 0.214 → 0.206 ms（-3.8%） | 1.864 → 1.854 ms（-0.5%） | 2.470 → 2.411 ms（-2.4%） | 2.772 → 2.730 ms（-1.5%） | 33,988 → 34,100 KB（+0.3%） |
| 100k | 1.216 → **0.843 ms（-30.7%）** | 1.661 → 1.106 ms（-33.4%） | 1.328 → **0.838 ms（-36.9%）** | 1.754 → 1.012 ms（-42.3%） | 9.012 → **8.037 ms（-10.8%）** | 11.044 → **9.559 ms（-13.4%）** | 11.403 → 10.696 ms（-6.2%） | 194,924 → 197,260 KB（+1.2%） |
| 300k | 3.781 → **3.011 ms（-20.4%）** | 4.652 → 3.586 ms（-22.9%） | 4.121 → **2.807 ms（-31.9%）** | 5.173 → 3.309 ms（-36.0%） | 29.053 → **26.887 ms（-7.5%）** | 32.622 → **30.365 ms（-6.9%）** | 35.260 → 32.475 ms（-7.9%） | 552,580 → 558,428 KB（+1.1%） |
| 500k | 6.259 → **5.005 ms（-20.0%）** | 7.500 → 5.993 ms（-20.1%） | 7.022 → **4.724 ms（-32.7%）** | 8.645 → 5.553 ms（-35.8%） | 49.801 → **46.153 ms（-7.3%）** | 58.479 → **55.054 ms（-5.9%）** | 63.653 → 58.062 ms（-8.8%） | 889,832 → 900,280 KB（+1.2%） |

- 重点收益：100k/300k/500k combat avg `-30.7% / -20.4% / -20.0%`、acquire avg `-36.9% / -31.9% / -32.7%`、tick avg `-10.8% / -7.5% / -7.3%`、tick p95 `-13.4% / -6.9% / -5.9%`；10k combat avg -44.0%、tick avg -0.5%/p95 -2.4%、acquire +0.8% 噪声内无回退；
- **Windows 300k tick p95 从 32.622ms 降至 30.365ms，进入 31.25ms 预算内**（tick avg 26.887ms）；
- movement / separation 无串扰：100k movement -4.8%/separation +0.9%，300k movement -2.4%/separation +0.7%，500k movement 0.0%/separation -0.3%；10k movement +3.5% 属小基数波动（约 +0.04ms）；
- RSS 增量符合分片桶缓存预期：100k +2.3MB、300k +5.8MB、500k +10.4MB（+1.1%～+1.2% 有界）；
- Windows 确定性：四档 `state_hash` 与基线一致（10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`）；`CRAFT_SIM_WORKERS=1/4/8` 下 100k/300k `--expect-hash` 全部通过；额外场景一致：`alpha_100k_all_kinds` 400t `0x226c28e0aa335923`、`fire_pot_demo` 400t `0x43bf4d999a228651`、`horse_archer_demo` 400t `0x905408cdf93ea07d`、`rose_knight_spin_demo` 400t `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x6514761da1cf8c84`；
- 结论：Windows 侧复测通过，无系统回退。

## 确定性与注意事项

- 四档 macOS `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外确定性通过：
  - `alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`（tick avg 3.767→3.490ms、acquire 0.460→0.350ms、combat 0.604→0.347ms）；
  - `fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x8a96262553b5d3b4`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`；
  - `alpha_100k` 1000t `0x1027a2b79e1ee9a8`（tick avg 4.259→4.066ms、acquire 0.584→0.504ms、combat 0.705→0.468ms）；
  - `CRAFT_SIM_WORKERS=1/4/8` alpha_300k 200t 哈希一致（`0x21b1c221c5283507`），1/8 worker 也走确定性等价结果；
- 校验通过：`cargo test --offline --workspace`（`craft-sim` 34 lib + 81 integration 等）、`cargo clippy --offline -p craft-sim --lib -- -D warnings`、`python3 scripts/perf_records.py check`、`git diff --check`；
- Windows 已在 `ae62de3` 完成复测并通过（见上）；跨平台数值/哈希仅作平台内比较。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [分离阶段几何快照压缩与单遍网格构建（#100）](2026-12-24-100-separation-geometry-snapshot.md)
- [并行移动分片缓存与导航/索敌热路径优化（#98）](2026-12-24-98-movement-parallel-cache.md)
- [性能记录规范](../README.md)

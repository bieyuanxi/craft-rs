# 并行移动分片缓存与导航/索敌热路径优化（#98 / PR #99）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-98-movement-parallel-cache` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | #98 / PR #99 / commit `4915667` / `main@a513a02` |
| 平台 | macOS 27.0.1 / Apple M4（10 核，4P+6E）/ 16 GB / release（`lto="thin"` + `codegen-units=1`，200 tick） |
| 基线 | `main@a513a02`（PR #97 合并后）；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md) |
| 结论 | 100k/300k/500k movement avg **-11.1% / -11.1% / -10.7%**、movement p95 **-12.2% / -11.6% / -11.1%**、tick avg **-3.9% / -4.2% / -4.6%**、tick p95 **-5.0% / -4.7% / -4.6%**；10k movement avg -3.7%、tick avg -2.3%；四档 `state_hash`、separation、RSS 均不变 |

## 背景与发现

PR #97（#96）合并后，300k/500k 的 separation 明显下降，movement 成为剩余最大/并列最大阶段，长尾仍偏高。使用 macOS `sample` 对 release `craft-tools`（alpha_300k）采样，并对照现有阶段耗时，定位并行移动热路径：

- 移动几何与导航查询占 movement 样本大部分：`steer_unit_internal`、`try_move_xz_cached` / `try_move_xz_segment`、`NavGrid::world_to_cell` / `is_walkable` / `surface_height_at_world` / `can_step`、`apply_steer_move`（含 `atan2f` / `smooth_yaw`）；
- 每活跃单位每 tick 多次重复映射当前位置导航格：脱困检查、流场探针、移动合法性、落地高度采样各做一次 `world_to_cell`；
- 同一逻辑分片内连续单位通常同小队/同目标，但每单位重复解析流场目标单元、查询 NavReach 标签与哈希查找流场；
- `acquire_auto` 对无目标小队仍先复制 stats / 计算 active weapon；AttackMove 清剿判定重复查单位/小队并重复计算未使用的 `at_dest` 距离；
- `wrap_angle` 对常见朝向范围每次调用 `fmodf`。

> 负向试验：实现并测试了 `NavGrid::cell_contains_interior` 同格快速判定，实测 movement 反而约 **+6%** 回退（代码体积/内联变化导致），已完整移除；保留可证明逐位等价且无分支膨胀的热路径优化。

## 改动

- 并行移动分片复用 `OptFlow`：`last_field` 缓存最近一次流场查询（按 cell 命中）；`MoveState` 增加分片内 `flow_target_cache`（目标点 bits -> 目标单元）与 `target_label_cache`（目标单元 -> NavReach 标签），在 `compute_shard` 入口清空；`OptFlow` 每单位仅重置 `first_miss` / `replanned`；
- 当前导航格/高度复用：每活跃单位每 tick 只做一次 `world_to_cell` + `height` 采样，存入 `MoveState::nav_cell/nav_height`；脱困检查、流场探针、移动合法性与落地高度复用；`try_move_xz_cached` 返回候选位置与候选格，当前格已知可走时跳过重复 `is_walkable`；`apply_steer_move` 同格复用高度，不重复 `surface_height_at_world`；
- `NavGrid` 热方法标记 `#[inline]`、`surface_height_at_world` 直接索引、新增 `walkable_cell_at_world`；`cell_size` 为精确 2 的幂时用倒数乘法替代除法（仅当 `1/css` 为精确 2 的幂且 `inv*css==1.0`，乘/除逐位等价，否则保留原除法）；新增 `world_to_cell_exact_reciprocal_matches_division_bitwise` 位级测试覆盖随机点、边界相邻 f32 位型与 2 的幂/非 2 的幂/非零 origin；
- `acquire_auto` 拆分快/慢路径：无目标小队在快路径直接返回 None，不复制 stats/计算武器/LOS；慢路径延迟 LOS 所需的 stats/武器计算；`MoveState` 的 stance 直接复用已查小队引用；AttackMove 清剿判定一次性从已查小队带出所需字段，复用 `cleanup_sweep`，不再每单位重复查单位/小队；小队 AttackMove 单位不再计算未使用的 `at_dest` 距离；
- `wrap_angle` 常见范围（`[-2π, 2π]` 移位范围）直接区间折叠，逐位等价于 `rem_euclid`（仅单次舍入），极端输入回退原实现；新增 `wrap_angle_fast_path_matches_rem_euclid_bitwise` 位级测试；`smooth_yaw`、`NavReach::label_of` 标记内联。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；`rustc 1.100.1 (20ddd0171)`、`cargo 1.100.1 (3acc79c0c)`；release `lto="thin"` + `codegen-units=1`；200 tick；
- 基线：`main@a513a02` release `craft-tools`；优化：PR #99 commit `4915667` release `craft-tools`；
- A/B 口径：同机交替运行基线/优化（10k/100k/300k 各 5 次、500k 3 次取中位数）；
- 官方烟测：`SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1` 单次四档，四档独立进程校验 `--expect-hash`；
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/100k.json
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/300k.json
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report target/perf-bench/500k.json

TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 \
  OUT_DIR=target/perf-bench/move-cache-final bash scripts/perf_bench.sh
```

## 结果

### A/B 中位数（同机交替，200 tick）

| 场景 | 指标 | 基线 `main@a513a02` | 优化 `4915667` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | movement avg / p95 / p99 / max | 0.450 / 0.464 / 0.469 / 1.050 ms | 0.433 / 0.448 / 0.452 / 1.026 ms | -3.7% / -3.5% / -3.6% / -2.3% |
| 10k | tick avg / p95 / p99 / max | 0.699 / 0.762 / 0.787 / 1.637 ms | 0.683 / 0.756 / 0.776 / 1.603 ms | -2.3% / -0.8% / -1.4% / -2.1% |
| 100k | movement avg / p95 / p99 / max | 1.048 / 1.646 / 1.725 / 3.926 ms | 0.932 / 1.445 / 1.578 / 3.857 ms | **-11.1% / -12.2% / -8.5% / -1.8%** |
| 100k | tick avg / p95 / p99 / max | 3.257 / 3.900 / 4.050 / 8.157 ms | 3.130 / 3.706 / 3.843 / 8.059 ms | **-3.9% / -5.0% / -5.1% / -1.2%** |
| 300k | movement avg / p95 / p99 / max | 3.475 / 5.055 / 5.228 / 12.021 ms | 3.090 / 4.468 / 4.632 / 11.762 ms | **-11.1% / -11.6% / -11.4% / -2.2%** |
| 300k | tick avg / p95 / p99 / max | 10.291 / 12.001 / 12.285 / 24.048 ms | 9.859 / 11.439 / 11.785 / 23.691 ms | **-4.2% / -4.7% / -4.1% / -1.5%** |
| 500k | movement avg / p95 / p99 / max | 5.736 / 8.414 / 8.561 / 20.365 ms | 5.124 / 7.476 / 7.673 / 19.789 ms | **-10.7% / -11.1% / -10.4% / -2.8%** |
| 500k | tick avg / p95 / p99 / max | 17.262 / 19.830 / 20.476 / 40.010 ms | 16.475 / 18.917 / 19.659 / 39.726 ms | **-4.6% / -4.6% / -4.0% / -0.7%** |

- 非目标阶段 held：separation avg `0.154/1.237/3.679/6.137` → `0.154/1.236/3.679/6.121 ms`（噪声内）；RSS `31,232/196,544/564,608/923,328` → `31,216/196,592/564,688/923,328 KB`（不变）。

### 官方 `perf_bench.sh` 单次复测（`SKIP_GUI=1`，headless 四档）

| 场景 | tick avg / p95 / p99 / max | movement avg / p95 | separation avg | RSS | state_hash |
| --- | ---: | ---: | ---: | ---: | --- |
| 10k | 0.667 / 0.754 / 0.852 / 2.021 ms | 0.412 / 0.472 ms | 0.162 ms | 31,200 KB | `0x30e917f82dc33578` |
| 100k | 3.165 / 3.732 / 4.147 / 8.148 ms | 0.937 / 1.468 ms | 1.252 ms | 196,624 KB | `0x4dafb9161cf16962` |
| 300k | 9.791 / 11.480 / 11.871 / 23.976 ms | 3.077 / 4.471 ms | 3.665 ms | 564,464 KB | `0x21b1c221c5283507` |
| 500k | 16.645 / 19.326 / 23.097 / 39.260 ms | 5.112 / 6.682 ms | 6.212 ms | 922,176 KB | `0x34f5a66f9d2facc3` |

- `VERIFY_HASH=1` 四档独立进程校验通过；`summary.json`：`passed=true`、`failures=[]`。

## 对比与结论

- 达到目标：100k/300k/500k movement avg `-11.1% / -11.1% / -10.7%`，movement p95 `-12.2% / -11.6% / -11.1%`，tick avg `-3.9% / -4.2% / -4.6%`；10k 无回退（movement -3.7%、tick -2.3%）；
- 优化集中在 navigation/geometry 采样、索敌/清剿判定与流场/目标解析复用，不改变 separation 路径；
- 后续可继续针对剩余 movement 的尾延迟（`atan2f`、移动合法性、流场采样等）与 GUI 桥接做下一轮优化。

## 确定性与注意事项

- 四档 macOS `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外场景/长跑与多 worker 与基线一致：
  - `alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`（tick avg 3.780→3.631 ms）；
  - `fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x8a96262553b5d3b4`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`；
  - `alpha_100k` 1000t `0x1027a2b79e1ee9a8`（tick avg 4.262→4.088 ms）；
  - `CRAFT_SIM_WORKERS=1/4/8` alpha_100k 200t hash 一致，movement avg 基线→优化：`3.066→2.590` / `1.064→0.928` / `0.905→0.828 ms`；
- 校验命令通过：`cargo test --offline --workspace`（`craft-sim` 33 lib + 81 integration、`craft-nav` 19 等全部通过）、`cargo clippy --offline -p craft-sim -p craft-nav --lib -- -D warnings`、`python3 scripts/perf_records.py check`、`git diff --check`；
- `NavGrid::exact_inv_cell_size` 仅在倒数精确为 2 的幂时启用，否则走原除法；位级测试验证 `world_to_cell` 与旧除法公式逐位一致；`wrap_angle` 保留极端输入 `rem_euclid` 回退；Windows 平台数值与哈希口径同平台内比较，需按 PR 评论复测后补充。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [分离阶段大网格紧凑四邻域扫描（#96）](2026-12-24-96-separation-compact-neighbors.md)
- [流场确定性预取与错峰（#83）](2026-12-23-83-flow-prefetch.md)
- [移动阶段确定性并行化（#68）](2026-12-22-68-movement-parallel.md)
- [性能记录规范](../README.md)

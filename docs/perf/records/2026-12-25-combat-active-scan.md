# 战斗阶段并行活跃筛选与空闲冷却快路径（#130 / PR #131）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-combat-active-scan` |
| 类型 | `性能优化` |
| 日期 | `2026-12-25` |
| 关联 | #130 / PR #131 / commit `832ad6e`（修复 10k 回退；初始 `7297c44`）；基线 `main@08455f9`（代码同 `42146c4`，#129 基线） |
| 平台 | macOS 27.0.1 / Apple M4（10 核）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8C16T）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42）/ rustc 1.100.1 / release 同配置 |
| 基线 | `main@08455f9`（#129 Windows 主线基线） |
| 结论 | 大规模场景 combat avg **-56.9%～-58.6%**、tick avg **-5.6%～-7.7%**、GUI `sim_ms` **-4.9%～-12.5%**；10k 小场景经内联/字段布局修复后 tick **-1.5%**、combat **-11.4%** 无回退；四档/worker/额外场景哈希与画面全部通过 |

## 背景与改动

#129 基线显示 500k combat 6.57ms、300k 3.97ms、100k 1.24ms；但 500k 场景中约 499,533/499,998 单位为无目标干净 Idle，原 `update_combat` 每 tick 线性扫描全部单位并写回冷却。本次：

- 大规模（`units.len() >= 32768` 且 workers > 1）用 `StagePool` 按连续 UnitId 分片并行扫描：
  - 干净 Idle 普通兵种仅递减非零冷却（冷却为 0 不写回），不进入活跃列表；
  - 其余单位（有目标/前摇/Recovery/骑射/玫瑰骑士等）收集到分片活跃列表；按分片顺序拼接后仍按 UnitId 升序执行原完整战斗逻辑，保持确定性顺序；
- 小场景保持原串行路径；抽取 `update_combat_unit` 并标记 `#[inline(always)]` 恢复串行路径内联；`combat_active_shards` 放在 `SimWorld` 字段末尾避免改变既有字段布局；
- 新增单测 `parallel_combat_scan_matches_serial_across_workers`（32768 单位混合空闲/目标/前摇/Recovery/特殊兵种，workers1 vs4 全字段/弹丸/事件逐位一致）；
- 仅模拟热路径优化，不改玩法规则/随机流/事件顺序。

## 测量环境与命令

```bash
cargo build --release --offline --bin craft-tools --bin craft-app
cargo test --offline --workspace
cargo check --offline --workspace --all-targets
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check

# Headless A/B（Windows 5 轮交替 200 tick；macOS 3 轮交替 200 tick）
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report ...
# GUI A/B：CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1，100k 默认/近景、300k/500k 近景
```

- Windows 报告见 #130 评论（`pr131b-verify/`）；macOS 本机 3 轮交替中位；全部日志无 `ERROR/WARN/panic/Validation`。

## 结果

### Windows Headless A/B（5 轮交替，200 tick，中位）

| 场景 | tick avg 基线→新 | tick p95 | combat avg 基线→新 | combat p95 | movement avg | acquire avg | separation avg |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 1.823→**1.796 ms（-1.5%）** | 2.425→2.412（-0.6%） | 0.073→**0.064 ms（-11.4%）** | 0.163→0.154（-6.1%） | 1.290→**1.262（-2.2%）** | 0.138→0.138（-0.2%） | 0.309→0.311（+0.5%） |
| 100k | 7.765→**7.166 ms（-7.7%）** | 9.176→8.569（-6.6%） | 0.852→**0.364 ms（-57.2%）** | 1.078→0.488（-54.7%） | 2.435→2.596（+6.6%） | 1.060→**0.803（-24.2%）** | 3.196→3.193（-0.1%） |
| 300k | 25.095→**23.510 ms（-6.3%）** | 28.351→26.975（-4.9%） | 2.985→**1.288 ms（-56.9%）** | 3.422→1.496（-56.3%） | 8.940→9.320（+4.2%） | 3.047→**2.804（-8.0%）** | 9.192→9.183（-0.1%） |
| 500k | 42.960→**40.561 ms（-5.6%）** | 52.067→49.883（-4.2%） | 5.025→**2.083 ms（-58.6%）** | 5.634→2.374（-57.9%） | 15.912→16.788（+5.5%） | 4.992→**4.676（-6.3%）** | 15.193→15.227（+0.2%） |

- 10k 首轮报告曾出现 tick +8.6%/combat +63.1%/movement +8.9% 回退；修复 `832ad6e`（`#[inline(always)]` + 字段移至末尾）后 5/5 轮无回退且 combat -11.4%；
- 大场景 movement 单阶段 +4.2%～+6.6%，但 acquire -6.3%～-24.2%、combat -57%～-59%，总 tick/p95 明显改善（阶段耗时/代码布局再分配，未影响总收益与哈希）；RSS 基本不变。

### Windows GUI A/B（默认路径，`CRAFT_NO_VSYNC=1`，交替中位）

| 场景 | fps 基线→新 | sim_ms 基线→新 | pack_ms 基线→新 |
| --- | ---: | ---: | ---: |
| 100k 默认远景 | 179.1→180.8（+0.9%） | 18.20→**16.95 ms（-6.9%）** | 3.14→3.01（-4.1%） |
| 100k 固定近景 | 191.1→190.8（-0.2%） | 18.56→**17.30 ms（-6.8%）** | 2.41→2.15（-10.6%） |
| 300k 固定近景 | 93.0→96.8（+4.1%） | 42.53→**37.23 ms（-12.5%）** | 4.98→4.83（-3.0%） |
| 500k 固定近景 | 88.2→87.4（-0.9%） | 63.31→**60.23 ms（-4.9%）** | 5.98→5.78（-3.4%） |

### macOS 本机 Headless（3 轮交替中位，200 tick）

| 场景 | tick 基线→新 | combat 基线→新 |
| --- | ---: | ---: |
| 10k | 0.583→0.582 ms | 0.031→0.028 ms |
| 100k | 2.359→**2.248 ms（-4.7%）** | 0.219→**0.112 ms** |
| 300k | 7.508→**7.316 ms（-2.6%）** | 0.789→**0.597 ms** |
| 500k | 12.944→**12.553 ms（-3.0%）** | 1.405→**1.053 ms** |

### 正确性与画面

- Windows 297 tests passed / check / clippy（无新告警）/ perf_records check；新增 `parallel_combat_scan_matches_serial_across_workers` 与 GPU parity 通过；
- 四档、workers 1/4/8、额外场景（all_kinds/fire_pot/horse_archer/rose_knight/100k 1000t）哈希全部一致：`0xda20d345ebd98766` / `0x2e45cc977bdcfc98` / `0x0c46b16abd0d11eb` / `0xdbd22f3293bfd4f6`；
- 截图 100k 默认/300k/500k 近景与 fire_pot/horse_archer/rose_knight demo 全部 2880×1800 正常，无 ERROR/WARN/Validation。

## 对比与结论

- 达成 #130 目标：大场景 combat -57%～-59%、tick -5.6%～-7.7%、GUI sim_ms -4.9%～-12.5%，10k 修复后无回退；哈希/画面/测试全部通过；
- 并行扫描保持 UnitId 升序处理活跃单位，干净 Idle 冷却递减独立；死单位冷却差异不影响哈希/后续模拟（死单位不再参与），单测与全量哈希验证一致；
- 后续可继续优化 separation/acquire/movement 单阶段（当前 movement 单阶段在大场景有 +4%～+7% 的布局再分配，总 tick 仍明显下降）。

## 确定性与注意事项

- 仅改变战斗阶段扫描/调度，不改变玩法规则、随机流、事件顺序与 `state_hash`；四档/worker/额外场景哈希全部一致；跨平台 hash 不可直接比较。
- 10k 修复验证了串行路径内联与 `SimWorld` 字段布局对性能的重要性；后续新增字段应放在结构末尾并复测小场景。
- Windows 大场景 movement 单阶段上升但 acquire/combat 下降，总 tick/p95 改善；若未来 movement 成为硬瓶颈需单独 profile。

## 相关记录

- [主线合并 #117～#128 后 Windows 基准基线（#129）](2026-12-25-mainline-baseline-windows.md)
- [GPU Compute 路径细粒度剖析与基准（#119）](2026-12-25-gpu-compute-profile.md)
- [JSON 快照](../baselines/2026-12-25-combat-active-scan.json)

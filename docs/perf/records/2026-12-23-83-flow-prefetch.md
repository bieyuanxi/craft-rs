# 流场确定性预取与错峰（#83 / PR #86）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-23-83-flow-prefetch` |
| 类型 | 性能优化 |
| 日期 | 2026-12-23 |
| 关联 | #83 / PR #86；commit `179321a` |
| 平台 | macOS / Apple M4（10 核 / 16 GB）/ release；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / release（均为 `lto="thin"` + `codegen-units=1`，200 tick 采样） |
| 基线 | macOS `main@19be895`（含 [路线 A](2026-12-23-79-flowfield-route-a.md)）；Windows `main@1a47dff`（代码与 `19be895` 相同，仅文档更新） |
| 结论 | 流场后台 staging 预取在 macOS 将 100k/300k/500k tick p95 降低 29%～32%、p99 降低 29%～43%，Windows 将 tick p95 降低 3%～25%、movement p95 降低 50%～53%；staging 命中 95%，双平台 `state_hash` 全不变；RSS 约 +1.8%（10k 小基数 +3.5%） |

## 背景与改动

路线 A 后流场单次计算已明显降低，但流场缓存 miss 仍同步落在移动阶段内，继续主导 movement/tick 的 p95/p99。本改动实现 #83「路线 B」——流场后台确定性投机预取：

- 新增 `crates/craft-sim/src/movement/flow_prefetch.rs`：
  - 懒启动后台线程 `flow-prefetch`，候选任务队列 + 0 容量握手结果通道，最多保留 1 张就绪 staging + 1 张后台在途/握手流场；
  - 预取结果只进独立 `staged`，**不计入 `flow_cache`、不消耗 `flow_budget`、不提前对单位可见**；
  - 仍只在原 miss 点消费：串行 `movement/flow.rs::flow_step_at` 与并行 `movement/parallel/mod.rs::first_miss` 在预算/缓存上限判定完成后优先取 staging，未命中则回退同步 `FlowField::compute`，随后照常插入 `flow_cache`；因此缓存可见时刻、预算消耗与 `state_hash` 完全不变；
  - `set_nav_grid` / `patch_nav_cells(topology_changed)` 递增预取 epoch 并清空 staging/队列；仅高度变化且可通行拓扑未变时保留 staging（与现有 `flow_cache` 选择性失效语义一致）；staging TTL 16 tick，避免错误预测长期阻塞流水线；单位数 < 2048 的小世界不启用后台预取。
- 确定性候选：
  - 每 tick 在 AI 更新指令后扫描小队当前 `Move/AttackMove/Charge/Retreat` 目标点与独立单位指令目标点，按坐标 bit 去重后再解析 cell；
  - `SimWorld::predict_battle_group_order_points`（`crates/craft-sim/src/ai.rs`）只读预测未来 4 tick 内即将到期战斗群的指令目标点，复用战役目标、战斗群 `home/lane_offset/role`、`clamp_group_objective`、`clamp_to_map` 规则，并按 `next_decision_tick` 缓存；若预测与真实下发不一致只浪费一次后台计算，不影响模拟。
- 新增单测验证 staging 单次消费、旧 epoch 结果丢弃、主动缓存已占用/TTL 过期丢弃与回退计数。

## 测量环境与命令

- 环境：macOS / Apple M4（10 核）/ 16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；200 tick。
- 口径：基线与 PR release `craft-tools` 交替运行（10k/100k/300k/500k 各 3 次取中位数）；`state_hash` 校验覆盖四档、额外场景、1000 tick 长跑与 1/2/4/8 worker。
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/routeb/final/100k-new-0.json
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/routeb/final/300k-new-0.json
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report target/perf-bench/routeb/final/500k-new-0.json
```

## 结果

| 场景 | 指标 | 基线 | 优化后 | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | tick avg | 0.751 ms | 0.752 ms | +0.1% |
| 10k | tick p99 | 1.345 ms | 0.853 ms | -36.6% |
| 10k | movement p99 | 1.068 ms | 0.490 ms | -54.1% |
| 100k | tick avg | 3.854 ms | 3.602 ms | -6.5% |
| 100k | tick p95 / p99 | 6.248 / 7.651 ms | 4.236 / 4.374 ms | **-32.2% / -42.8%** |
| 100k | movement avg / p95 / p99 | 1.277 / 3.696 / 4.917 ms | 1.032 / 1.616 / 1.702 ms | -19.2% / **-56.3% / -65.4%** |
| 300k | tick avg | 14.371 ms | 13.645 ms | -5.1% |
| 300k | tick p95 / p99 | 21.851 / 26.210 ms | 15.250 / 15.826 ms | **-30.2% / -39.6%** |
| 300k | movement avg / p95 / p99 | 4.272 / 11.801 / 15.081 ms | 3.465 / 5.006 / 5.212 ms | -18.9% / **-57.6% / -65.4%** |
| 500k | tick avg | 23.791 ms | 22.851 ms | -4.0% |
| 500k | tick p95 / p99 | 36.577 / 42.519 ms | 25.848 / 30.095 ms | **-29.3% / -29.2%** |
| 500k | movement avg / p95 / p99 | 6.786 / 19.670 / 21.818 ms | 5.770 / 8.397 / 8.887 ms | -15.0% / **-57.3% / -59.3%** |

- **staging 命中率**：100k/300k 200 tick 内共 20 次动态流场 miss，命中 **19 次（95%）**；仅 tick0 首帧回退同步计算（1 次），满足 ≥75% 目标。
- 10k 整体 tick +0.1%、movement p95 +3.0%（噪声/≤5% 验收内），p99 明显改善；100k/300k/500k 长尾大幅下降。
- 额外场景：`alpha_100k_all_kinds` tick avg 4.244→4.092 ms、p95 6.271→4.746 ms；`fire_pot_demo` / `horse_archer_demo` / `rose_knight_spin_demo` 不变；`alpha_100k` 1000 tick 长跑 tick avg 4.570→4.516 ms、p95 5.969→5.919 ms、p99 6.169→6.169 ms（持平）。
- RSS：100k 195,344→198,928 KB、300k 555,664→565,936 KB、500k 909,040→925,040 KB（约 +1.8%，来自最多 2 张流场 staging + 导航快照，有界无持续增长）。

### Windows 200 tick 复测（PR #86 评论）

Windows 验证环境：Windows 10 Home 10.0.19045，AMD Ryzen 7 6800H（8 核 16 线程），15.2 GiB RAM，NVIDIA RTX 3060 Laptop GPU（驱动 617.42，Vulkan），rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick；基线 `main@1a47dff`（代码与 `19be895` 相同），PR 代码 `179321a`。基线与 PR release 二进制同机交替 3 次取中位数（10k 6 次）。

| 场景 | tick avg 基线→后 | tick p95 基线→后 | tick p99 基线→后 | movement avg 基线→后 | movement p95 基线→后 | movement p99 基线→后 | RSS 基线→后 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 10k | 2.164 → 2.028 ms（**-6.3%**） | 2.981 → 2.620 ms（-12.1%） | 3.604 → 2.894 ms（-19.7%） | 1.415 → 1.274 ms（-10.0%） | 2.211 → 1.778 ms（-19.6%） | 2.712 → 2.039 ms（-24.8%） | 33,208 → 34,366 KB（+3.5%） |
| 100k | 10.717 → 10.335 ms（-3.6%） | 15.734 → **11.867 ms（-24.6%）** | 18.829 → **12.603 ms（-33.1%）** | 3.541 → 3.113 ms（-12.1%） | 8.570 → **3.994 ms（-53.4%）** | 10.678 → **4.330 ms（-59.4%）** | 194,796 → 198,468 KB（+1.9%） |
| 300k | 40.931 → 40.236 ms（-1.7%） | 49.229 → **44.250 ms（-10.1%）** | 63.099 → **47.480 ms（-24.8%）** | 12.726 → 11.538 ms（-9.3%） | 25.338 → **12.796 ms（-49.5%）** | 33.358 → **16.576 ms（-50.3%）** | 552,572 → 562,900 KB（+1.9%） |
| 500k | 69.708 → 68.751 ms（-1.4%） | 80.831 → 78.398 ms（-3.0%） | 103.556 → **80.162 ms（-22.6%）** | 21.573 → 20.086 ms（-6.9%） | 42.123 → **21.164 ms（-49.8%）** | 46.010 → **26.456 ms（-42.5%）** | 890,568 → 907,568 KB（+1.9%） |

- 100k 核心验收：movement p95 **-53.4%**、tick p95 **-24.6%**（目标 ≥15%），p99 **-33.1%**；300k movement p95 **-49.5%**、tick p99 **-24.8%**；500k movement p95 **-49.8%**、tick p99 **-22.6%**；10k tick avg -6.3%、movement avg -10.0%，无回退。
- Windows staging 命中率（独立诊断）：10k `8/9 = 88.9%`、100k `19/20 = 95.0%`、300k `19/20 = 95.0%`、500k `17/18 = 94.4%`，均仅 tick0 回退同步 1 次。
- 额外场景：`alpha_100k_all_kinds` 400t tick avg 12.734→12.664 ms（-0.6%）、p95 16.002→15.627 ms（-2.3%）；`alpha_100k` 1000 tick 长跑 tick avg 14.051→14.168 ms（+0.8%）、p95 17.611→18.047 ms（+2.5%）、p99 18.908→18.951 ms（+0.2%），基本持平。
- 观察：100k/300k 单 tick `max` 偶发抖动 +12.6% / +8.6%（21.794→24.547 ms、67.879→73.725 ms，后台线程调度/测量抖动），但 avg/p95/p99 与 movement 全分位均改善，不构成阻塞；RSS 增量 100k/300k/500k 均 +1.9%，10k 小基数 +3.5%，有界。
## 对比与结论

- 达到 #83 验收：macOS 与 Windows 的 100k/300k/500k movement/tick p95、p99 明显下降，10k 无回退（≤5%）；staging 命中率 95% ≥ 75%；双平台四档与额外场景/长跑/多 worker `state_hash` 全部不变。
- 剩余同步 miss 仅首个 tick 的初始场景预热；预测器覆盖后续指令改单与战场目标变化。

## 确定性与注意事项

- 四档 macOS `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外场景一致：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`、`fire_pot_demo` 400t `0x43bf4d999a228651`、`horse_archer_demo` 400t `0x8a96262553b5d3b4`、`rose_knight_spin_demo` 400t `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`；
- 1/2/4/8 worker 下 100k/300k 哈希一致；跨平台 hash 不可直接比较；
- Windows 四档 `state_hash` 与基线逐位一致：10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`；Windows 额外场景 `all_kinds`/`fire_pot`/`horse_archer`/`rose_knight_spin` 与 1000 tick 长跑（`0x6514761da1cf8c84`）均一致，1/2/4/8 worker 一致；`scripts/perf_bench.ps1 -VerifyHash` PASS；
- `cargo test --offline --workspace`：280 passed / 0 failed / 1 ignored doc-test（macOS 与 Windows 均通过）；`craft-sim` clippy 无新增告警；
- `predict_battle_group_order_points` 只是性能预测器，若未来 AI 公式调整只会影响命中率，不影响模拟结果；后台线程完成时序不影响哈希（staging 不可见，未就绪回退同步计算）。

## 相关记录

- [流场整图计算（FlowField::compute）长尾优化（#79）](2026-12-23-79-flowfield-compute.md)
- [流场 Dial 边掩码与全可通行快路径（#79 路线 A）](2026-12-23-79-flowfield-route-a.md)
- [性能记录规范](../README.md)

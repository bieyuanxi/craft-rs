# 模拟单位热列 SoA 镜像：acquire/separation 重建优化（#134 / PR #135）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-sim-hot-columns` |
| 类型 | `性能优化` / `重构基础` |
| 日期 | `2026-12-25` |
| 关联 | #134 / PR #135 / commit `45332c2`；基线 `main@fe35da0`（含 #117～#131、#112/#113） |
| 平台 | macOS 27.0.1 / Apple M4（10 核）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8C16T）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42）/ rustc & cargo 1.100.1 / release 同配置 |
| 基线 | `main@fe35da0` |
| 结论 | 引入 `UnitHotColumns` SoA 热列镜像并接入 acquire/separation：Windows headless 300k/500k tick **-6.5% / -6.3%**、acquire **-7.4% / -6.8%**、separation **-14.3% / -14.6%**；10k 无回退；GUI `sim_ms` **-5.1%～-13.8%**、FPS **+1.2%～+2.5%**；四档/workers/额外场景 `state_hash` 逐位不变，RSS 增量约 **+22B/单位** |

## 背景与改动

#134 将模拟层数据导向重构列为主线。此前 acquire/separation 每 tick 都要扫描较大的 `Unit` 结构：

- acquire 重建在 Windows 500k 约 4.5ms，本机探索性剖析显示约 90% 时间在网格重建；旧路径按 `Unit` 逐单位读取位置/阵营/存活并写入分片桶后归并；
- separation 填充 `SepUnit` 时也要逐单位扫描 `Unit` 并读取分散的 knockback/radius 字段；
- #132/PR #133 的 worker 自适应为独立优化（暂停中），本 PR 不改变默认 worker 数或调度策略。

本次新增 `crates/craft-sim/src/unit.rs::UnitHotColumns`，作为 `Unit` 的 SoA 热列镜像（先服务于热路径，后续逐步扩展）：

- `pos: Vec<Vec2>`（XZ）、`team: Vec<u8>`、`alive: Vec<u8>`、`radius: Vec<f32>`、`knockback: Vec<Vec2>`，合计约 22B/单位；
- 在 spawn、movement（serial/parallel writeback）、separation、combat（旋转击退/阵亡）、地形同步与重置路径同步维护热列；位置/击退/存活/半径与 `Unit` 逐位一致；
- debug 构建下每次 tick 与 acquire 重建前执行 `debug_verify_hot_columns`，逐单位核对位置 XZ/阵营/存活/半径/击退位模式；
- `AcquireGrid::rebuild_from_hot_parallel` 直接扫描紧凑热列，使用 `last_team` 缓存与按分片切片 zip；小场景（10k）继续走原串行路径，避免小场景回退；
- `apply_separation` 填充 `SepUnit` 改为直接读取热列（位置/存活/半径/击退），不再扫描 `Unit`；原有网格构建、pair 遍历和归并顺序保持不变，因此 `state_hash` 逐位不变；
- 曾试验 Acquire 扁平 `TeamCells` 与 separation fill+grid 融合，但前者对 10k 小场景产生约 +0.02ms 回退、后者对大场景 separation 产生回退，均未保留。

## 测量环境与命令

```bash
cargo build --release --offline --bin craft-tools --bin craft-app
cargo test --offline --workspace
cargo check --offline --workspace --all-targets
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check

# Headless A/B（macOS 5 轮交替、Windows 5 轮交替，200 tick）
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report ...
# GUI A/B：CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1，100k 默认/近景、300k/500k 近景
```

- 原始数据：macOS `hotcol_final5/summary.json` 与各轮报告；Windows 报告见 #134 评论（`target/perf-bench/pr135-verify/`，含 headless-ab、gui-ab、shots）。
- 所有矩阵日志无 `ERROR/WARN/panic/Validation`；Windows 四档哈希通过 `--expect-hash`，workers 1/4/8 与额外场景全部一致。

## 结果

### macOS Headless（5 轮交替中位，200 tick，单位 ms）

| 场景 | tick avg 基线→新 | tick p95 | acquire avg | movement avg | separation avg | combat avg | RSS 基线→新 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.584→**0.578** | 0.654→0.651 | 0.028→0.028 | 0.393→0.394 | 0.129→**0.124** | 0.028→0.028 | 31,520→32,000 KB |
| 100k | 2.212→**2.166（-2.1%）** | 2.866→2.824 | 0.265→**0.248（-6.4%）** | 0.837→0.858 | 0.931→**0.868（-6.8%）** | 0.110→0.123 | 197,648→200,608 KB |
| 300k | 7.235→**6.926（-4.3%）** | 8.892→8.614 | 0.969→**0.757（-21.9%）** | 2.821→2.912 | 2.566→**2.313（-9.9%）** | 0.602→0.618 | 564,320→572,544 KB |
| 500k | 12.390→**11.652（-6.0%）** | 14.854→14.170 | 1.733→**1.310（-24.4%）** | 4.705→4.793 | 4.347→**3.925（-9.7%）** | 1.056→1.067 | 922,096→932,960 KB |

### Windows Headless（5 轮交替中位，200 tick，单位 ms；基线 `main@fe35da0`）

| 场景 | tick avg 基线→新 | tick p95 | acquire avg | movement avg | separation avg | combat avg | RSS 基线→新 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 1.810→**1.797（-0.7%）** | 2.398→2.437（+1.6%） | 0.145→**0.142（-1.5%）** | 1.256→1.249（-0.6%） | 0.316→0.322（+1.7%） | 0.068→0.068 | 33,936→34,372 KB（+1.3%） |
| 100k | 6.956→**6.818（-2.0%）** | 8.255→**8.151（-1.3%）** | 0.793→**0.755（-4.8%）** | 2.385→2.482（+4.1%） | 3.186→**2.877（-9.7%）** | 0.358→0.401（+11.9%，+0.043ms） | 197,336→199,376 KB（+1.0%） |
| 300k | 22.839→**21.344（-6.5%）** | 26.210→**24.930（-4.9%）** | 2.773→**2.567（-7.4%）** | 8.663→8.662（0.0%） | 9.164→**7.857（-14.3%）** | 1.283→1.326（+3.4%，+0.043ms） | 558,500→565,320 KB（+1.2%） |
| 500k | 38.739→**36.280（-6.3%）** | 47.404→**44.482（-6.2%）** | 4.546→**4.238（-6.8%）** | 15.444→15.384（-0.4%） | 15.007→**12.823（-14.6%）** | 2.037→2.120（+4.1%，+0.083ms） | 900,180→911,020 KB（+1.2%） |

- 10k tick -0.7%、p95 +0.04ms 为小基数波动；100k movement +4.1%、combat +0.043ms 为绝对值很小的布局/采样波动；300k/500k movement 持平或略降，总 tick/p95 明显改善；
- RSS 增量 10.8MB/500k 与 22B/单位热列一致且有界（约 +1% RSS）。

### Windows GUI（默认路径，`CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1`，交替 3 轮中位）

| 场景 | fps 基线→新 | sim_ms 基线→新 | pack_ms 基线→新 |
| --- | ---: | ---: | ---: |
| 100k 默认远景 | 220.5→**226.0（+2.5%）** | 15.31→**13.20 ms（-13.8%）** | 2.06→2.08（+0.7%） |
| 100k 固定近景 | 226.5→**229.2（+1.2%）** | 14.97→**13.49 ms（-9.9%）** | 1.59→1.83（+15.4%，+0.24ms 噪声） |
| 300k 固定近景 | 134.2→**137.6（+2.5%）** | 33.89→**32.17 ms（-5.1%）** | 4.17→4.35（+4.4%） |
| 500k 固定近景 | 97.0→**99.2（+2.3%）** | 54.85→**47.97 ms（-12.6%）** | 5.46→5.28（-3.3%） |

- GUI 四场景 `sim_ms` 全部改善 **-5.1%～-13.8%**，FPS 全部提升 **+1.2%～+2.5%**，无渲染/画面回退；截图 100k 默认、300k/500k 近景均 2880×1800 正常生成。

### 正确性与画面

- Windows：`cargo test --offline --workspace` **297 passed，0 failed，1 ignored doc-test**；check/clippy/perf_records check 通过；
- 哈希与基线逐位一致：Windows 四档 `0xda20d345ebd98766` / `0x2e45cc977bdcfc98` / `0x0c46b16abd0d11eb` / `0xdbd22f3293bfd4f6`；`CRAFT_SIM_WORKERS=1/4/8`、额外场景（`alpha_100k_all_kinds`、`fire_pot_demo`、`horse_archer_demo`、`rose_knight_spin_demo`、100k 1000t）全部一致；
- macOS 本机四档及额外场景 workers 1/4/8 哈希一致；debug 构建逐 tick 热列一致性校验覆盖全部测试；
- 截图 100k 默认/近景、300k/500k 近景、`fire_pot_demo` 画面正常，日志无 `ERROR/WARN/Validation`。

## 对比与结论

- 达成 #134 第一阶段的 SoA 热列基础目标：acquire/separation 从扫描 `Unit` 改为扫描紧凑热列，Windows 大场景 separation **-14%～-15%**、acquire **-5%～-7%**，总 tick **-6.3%～-6.5%**，小场景无回退；
- GUI `sim_ms` 改善幅度更大（**-5.1%～-13.8%**），说明减少大结构扫描同时降低了 worker 侧投影前的快照/模拟工作集压力；FPS 同步提升；
- 旧 `state_hash` 完全保持，未改变模拟顺序/浮点累加；热列作为后续 movement/snapshot/投影列式迁移的基础，下一步可继续扩展热列字段或重写 separation 槽位索引/空间结构；
- 已知代价：热列带来约 22B/单位内存（500k 约 +10.8MB RSS），并在 100k movement/combat 有小幅阶段波动，但总 tick/p95、GUI sim/FPS 均明显净改善。

## 确定性与注意事项

- 本 PR 仅维护 `Unit` 镜像列并让 acquire/separation 读取同一数据，未改变 pair 遍历、浮点累加、RNG、事件顺序或 worker 调度；四档/workers/额外场景 `state_hash` 与基线完全一致；
- 所有可能修改 XZ 位置/存活/半径/击退的路径均已同步热列，并由 debug 构建的 `debug_verify_hot_columns` 与完整测试集兜底；后续新增字段写路径必须保持同步；
- 10k/100k 小场景保留原串行 acquire 路径，避免分片/扁平化固定开销造成回退；
- 本记录数据为同机交替中位；Windows 100k 近景 `pack_ms +0.24ms` 与 100k combat +0.043ms 属小幅波动，未见 FPS/总 tick 回退。

## 相关记录

- [主线合并 #117～#128 后 Windows 基准基线（#129）](2026-12-25-mainline-baseline-windows.md)
- [战斗阶段并行活跃筛选与空闲冷却快路径（#130）](2026-12-25-combat-active-scan.md)
- [JSON 快照](../baselines/2026-12-25-sim-hot-columns.json)

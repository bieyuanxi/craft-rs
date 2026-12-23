# 高量级基准场景（300k / 500k）首轮基线

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-22-highscale-300k-500k-baseline` |
| 类型 | 基准基线 |
| 日期 | 2026-12-22 |
| 关联 | #65 / PR #72；commit `0b09022` |
| 平台 | macOS 27.0.1 / Apple M4 10 核 / 16 GB / release |
| 基线 | 首轮高量级基线（新建 `alpha_300k.ron` / `alpha_500k.ron` 场景） |
| 结论 | 四档 200 tick 基线：300k avg 24.541 ms（预算 78.5%）、500k avg 40.594 ms，尾延迟主要来自 movement |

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
- 说明：历史 [Release profile 评估](../../performance.md) 与 [Windows 初始基线记录](2026-12-20-windows-initial-baseline.md) 为 Windows（Intel Core i5-12490F）10k/100k 基线；跨平台绝对值不可直接对比，性能回归应在同平台同配置下对比。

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

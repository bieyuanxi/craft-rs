# 真实 `craft-app` GUI 渲染负载验证（v1 SimWorker 基线）

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 对象：`crates/craft-app`（真实 Bevy GUI + 独立 `SimWorker` 运行 v1 `SimWorld`）
- 相关文档：[v1 池竞争对照](v1-pool-contention.md)、[v2 池竞争/帧负载](bevy-v2-pool-contention.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB，Metal GPU，release；窗口 1440×900；alpha_100k / alpha_300k 场景
- 结论：**在真实 `craft-app` GUI 默认负载（60fps、pack≈2.2～3.1ms/帧）下，v1 SimWorker（StagePool 4 worker）100k `sim_ms` p95≈7.7ms、300k p95≈19.8ms，均低于 31.25ms tick 周期，GPU/渲染未打满全局池；sim_workers=2/1 更慢、没有尾延迟优势。实际 GUI 负载比合成 4M burn/帧轻，但 300k worker 平均约 18.2ms 已占 tick 周期 ~58%，未来增加玩法/能力负载仍有明显溢出风险。**

> 说明：本验证使用真实 `craft-app` 窗口、Bevy 渲染管线、GPU 实例化与 `SimWorker`，不是仅用 burn 任务模拟；但当前 `craft-app` 仍运行 v1 `SimWorld`，v2 尚未接入 GUI 桥，因此这是“真实 GUI 负载 + v1 SimWorker”基线，不是 v2 在真实 GUI 内的性能。

## 1. 采集方法与细节指标

`craft-app` 原有 `CRAFT_PERF_LOG=1` 每 2s 输出一行 `[perf]`（fps、units、inst、lod、sim_ms、pack_ms、tick）。本次在 `CRAFT_PERF_LOG` 启用时追加 `[perf-detail]` 行（未设置该环境变量时无额外开销/行为变化）：

- `GameState::apply_step_output` 记录每步 worker `elapsed_ms`（`SimWorker` 内从 `step_world` 到快照/投影/回传的总耗时）；
- `perf_log` 每 2s 统计窗口内帧时间 p50/p95/p99（`frame_p*`）与 SimWorker 步耗时 `sim_n/avg/p50/p95/p99/max`；
- 使用 `CRAFT_SCREENSHOT=<png> CRAFT_SCREENSHOT_FRAME=600/900 CRAFT_SCREENSHOT_MIN_SECONDS=8/10` 自动跑 10～14s 后退出；每个 case 取多个 2s 稳态窗口的中位数（首窗口含加载/着色器抖动，单独标注）。
- 运行命令示例：

```bash
CRAFT_PERF_LOG=1 CRAFT_SCREENSHOT=/tmp/gui.png CRAFT_SCREENSHOT_FRAME=600 \
CRAFT_SCREENSHOT_MIN_SECONDS=8 CRAFT_SIM_WORKERS=4 \
target/release/craft-app --scene scenes/alpha_100k.ron
```

## 2. 实测结果（真实窗口，60fps 左右）

### alpha_100k（~100k 单位、99,933 存活启动）

| SimWorker `CRAFT_SIM_WORKERS` | `sim_ms` avg 中位 | `sim_ms` p95 中位 | `sim_ms` p99 中位 | fps | pack_ms 中位 | frame p95 中位 | 首窗口 sim p95 / max |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 4（默认） | **7.03 ms** | **7.70 ms** | 7.95 ms | 60.0 | 2.57 | ~18.5 ms | 7.66 / 11.78 ms |
| 2 | 7.80 ms | 8.42 ms | 8.50 ms | 60.0 | 2.22～2.41 | ~18.3 ms | 8.53 / 12.67 ms |
| 1 | 9.47 ms | 9.90 ms | 10.12 ms | 60.0 | 2.03～2.24 | ~18.1 ms | 10.40 / 14.65 ms |

- 默认 4 worker 最快：比 2 worker 快约 **10%**、比 1 worker 快约 **35%**；2/1 worker 在真实 GUI 下没有尾延迟优势（`p95` 反而更高）；
- 首窗口有加载/首帧资源创建抖动（frame p99 76～78ms、sim max 11～15ms），随后稳态 fps 60.0、frame p95 约 18.1～18.5ms；
- `sim_ms`（worker 一步含 step_world+快照+投影）远低于 31.25ms 逻辑 tick 周期，SimWorker 有充足余量；主线程 `pack_ms` ~2.0～2.6ms/帧。

### alpha_300k（~300k 单位）

| `CRAFT_SIM_WORKERS` | `sim_ms` avg 中位 | `sim_ms` p95 中位 | `sim_ms` p99 中位 | fps | pack_ms 中位 | frame p95 中位 | 首窗口 sim p95 / max |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 4 | **18.17 ms** | **19.76 ms** | 20.23 ms | 60.0 | 2.84 | ~19.9 ms | 22.07 / 36.55 ms |
| 2 | 21.47 ms | 23.27 ms | 23.47 ms | 60.0 | 2.59 | ~18.1 ms | 24.83 / 38.73 ms |

- 4 worker 仍优于 2 worker（avg -15.4%，p95 -15.1%）；真实 GUI 下没有“减 worker 更稳”的收益；
- 300k worker p95≈19.8ms，约为 31.25ms tick 周期的 **63%**；平均 18.2ms 约占 58%，未来能力/单位增加导致 worker 时间 +50% 就可能越过 real-time 预算，先体现为积压/插值抖动而非立即掉 fps；
- 主线程渲染/打包仍 60fps、`pack_ms` ~2.6～3.0ms，Metal GPU 未成为主瓶颈。

## 3. 与合成 burn/frame 压力模型对照

- 合成 `craft-v2-pool-probe` 中“重帧 4M×4 burn/帧”约 5.4～6.2ms CPU busy/帧，使共享池 p95 +165%～212%、v1 私有 StagePool 重帧 p95 +55.5%；真实 `craft-app` 默认场景 `pack_ms` ~2.2～3.1ms/帧且大部分渲染在 GPU，全局池 CPU 压力显著低于合成重帧，因此实际 GUI 下 v1 worker p95 仍稳定在 7.7/19.8ms，fps 60；
- 但合成压力模型仍是未来重渲染/大规模特效/高刷/多窗口或资源流式加载的有用上界；本项目已确认：私有池隔离全局队列，但必须把帧 burst/线程预算纳入验收；
- v2 contiguous 私有池已在真实 GUI 通过 `CRAFT_V2_BACKEND=1` 接入并完成首轮同 GUI 对照（见 [v2-gui-backend-validation.md](v2-gui-backend-validation.md)）：100k w4 p95 7.82 vs v1 8.11ms、300k 21.24 vs 19.13ms（功能未等价，非替换验收）。

## 4. 结论与下一步

1. **真实 GUI 校准完成**：当前默认真实 GUI 60fps 下，v1 SimWorker 4 worker 是 100k/300k 的最优配置；worker p95 7.7/19.8ms；main `pack_ms` 2.2～3.1ms；实际负载未触发合成重帧的最坏争抢。
2. **v1 未来扩展风险量化**：300k 正常 GUI 下 worker 已占 tick 周期约 58%～63%；新单位/能力若带入额外主阶段/组件热路径计算，会快速压缩 real-time 余量，且重帧/流式资源加载等突发仍可放大 p95；需要能力/侧表组件化 + 线程/帧预算。
3. **下一步**：
   - 把 v2 contiguous 私有池 clean-slate 探针接到最小真实 GUI 窗口（或 `craft-app` 可切换 SimBackend），在同一 `CRAFT_PERF_LOG`/`CRAFT_SCREENSHOT` 流程下比较真实 GUI 的 `sim_ms` p95、fps、pack_ms；
   - 继续生产内核接入：将 v1 生产 movement/separation/combat/projectile/fire 内核在 v2 contiguous 私有池路径实现同功能集/语义/哈希对照（当前 v2 native 仍为合成能力与简化移动/分离）。

## 5. 复现与备注

```bash
cargo build --release --offline -p craft-app
CRAFT_PERF_LOG=1 CRAFT_SCREENSHOT=/tmp/gui_100k.png CRAFT_SCREENSHOT_FRAME=600 \
CRAFT_SCREENSHOT_MIN_SECONDS=8 CRAFT_SIM_WORKERS=4 \
target/release/craft-app --scene scenes/alpha_100k.ron
# 300k
CRAFT_PERF_LOG=1 CRAFT_SCREENSHOT=/tmp/gui_300k.png CRAFT_SCREENSHOT_FRAME=900 \
CRAFT_SCREENSHOT_MIN_SECONDS=10 CRAFT_SIM_WORKERS=4 \
target/release/craft-app --scene scenes/alpha_300k.ron
```

- `[perf-detail]` 仅在 `CRAFT_PERF_LOG` 设置时采集（`OnceLock` 环境检查 + 每步一次 Mutex push，开销可忽略）；未设置时生产行为不变；
- 该改动位于验证分支 `v2/bevy-poc`，未合入 `main`。

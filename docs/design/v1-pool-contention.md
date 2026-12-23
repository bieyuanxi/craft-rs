# v1 生产 `GameSession` 在共享 ComputeTaskPool 竞争下的表现

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 探针：`crates/craft-v1-pool-probe` → `craft-v1-pool-probe`（真实 `GameSession`/`SimWorld` + 同进程全局 `ComputeTaskPool` burn 任务）
- 关联文档：[v2 池竞争与帧负载验证](bevy-v2-pool-contention.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核：4P+6E）/ 16 GB，release；200 tick、3 次中位
- 结论：**v1 私有 Rayon `StagePool` 确实隔离了 Bevy 全局池的排队耦合（轻帧下 100k p95 仅 +3.3%，对比 v2 共享池 +38.7%），但并不是对 GUI/渲染 CPU 争抢免疫：重帧突发（4×1M burn/帧，约 5.6ms busy/帧）下 v1 100k p95 +55.5%（sim_workers=4）、+42.8%（sim_workers=2）；300k 重帧 p95 +9.1%。用户对“未来扩展导致 v1 尾延迟退化”的担忧成立，私有池隔离 ≠ 线程预算/渲染并发无需治理。**

> 说明：探针直接运行生产 `GameSession::from_scene(alpha_100k/300k)`、开启 stage profiling，逐 tick `session.step()`；状态哈希与正式 `craft-tools` 基线一致（100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`，全部负载不变）。竞争任务由主线程提交到进程全局 Bevy `ComputeTaskPool`（4 线程），v1 使用自己的 `CRAFT_SIM_WORKERS` Rayon 局部池；两者共享同一组 M4 性能核。完整 v1 与 v2 native 功能集不同，绝对值不可直接横比，仅比较各自相对无竞争的退化与架构机制。

## 1. 实测结果（alpha_100k，200 tick）

`sim_workers` 为 v1 `StagePool` worker 数（`CRAFT_SIM_WORKERS`）；`render_tasks=4`、60Hz frame 为 16.6667ms 周期。

| 配置 | 负载 | tick avg / p95 / p99 (ms) | 相对无竞争 avg / p95 | movement / separation avg |
| --- | --- | --- | --- | --- |
| v1 sim_workers=4 | off | 3.560 / 4.090 / 4.232 | — | 1.005 / 1.249 |
| v1 sim_workers=4 | 连续 pool 1M | **4.633 / 5.560 / 5.869** | **+30.1% / +35.9%** | 1.609 / 1.729 |
| v1 sim_workers=4 | 轻帧 1M | 3.588 / 4.225 / 4.535 | +0.8% / **+3.3%** | 1.040 / 1.255 |
| v1 sim_workers=4 | 重帧 4M | 4.144 / **6.358 / 6.614** | +16.4% / **+55.5%** | 1.252 / 1.477 |
| v1 sim_workers=2 | off | 4.233 / 4.853 / 5.019 | — | 1.614 / 1.456 |
| v1 sim_workers=2 | 连续 pool 1M | 5.368 / 6.186 / 6.738 | +26.8% / +27.5% | 2.184 / 1.791 |
| v1 sim_workers=2 | 轻帧 1M | 4.294 / 4.920 / 5.195 | +1.4% / +1.4% | 1.654 / 1.471 |
| v1 sim_workers=2 | 重帧 4M | 4.827 / **6.931 / 7.473** | +14.0% / **+42.8%** | 1.930 / 1.650 |

- 轻帧（≈1.5ms busy/帧、duty≈10%）下 v1 几乎无退化（+0.8%/p95 +3.3%）；同条件 v2 共享池 100k p95 +38.7%，说明 v1 私有 Rayon `StagePool` 有效避免全局任务队列排队；
- **重帧（≈5.6ms busy/帧、duty≈35%）下 v1 p95 仍 +55.5%，连续拥塞 +35.9%**：v1 4 个 Rayon worker 与渲染全局池 4 个 burn 线程在同一 4P 核上竞争，movement/separation 分别被拉慢 +25%/+18%，整体 p95 被长尾拉高；
- `sim_workers=2` 无竞争基线更慢（+18.9% avg），且重帧下仍 +42.8% p95（连续 +27.5%）；减少 worker 数无法消除 frame burst CPU 争抢，只是改变基线吞吐与竞争形态；
- 所有负载 `state_hash` 与正式 v1 alpha100k 基线 `0x4dafb9161cf16962` 逐位一致。

## 2. 实测结果（alpha_300k，200 tick，sim_workers=4）

| 负载 | tick avg / p95 / p99 (ms) | 相对无竞争 avg / p95 | movement / separation avg |
| --- | --- | --- | --- |
| off | 13.275 / 15.202 / 15.824 | — | 3.432 / 5.643 |
| 连续 pool 1M | 15.203 / 16.858 / 18.049 | +14.5% / +10.9% | 4.223 / 7.070 |
| 轻帧 1M | 13.450 / 15.448 / 15.895 | +1.3% / +1.6% | 3.484 / 5.746 |
| 重帧 4M | 14.609 / 16.589 / 17.296 | +10.0% / +9.1% | 4.031 / 6.378 |

- 300k 绝对 tick 更长（13～15ms）而帧 burst 仍 ~5.6～5.8ms，重帧相对影响小于 100k，但 movement +17.5%、separation +13%，p95 +9.1% 仍不可忽略；
- 全部负载哈希与正式 v1 alpha300k 基线 `0x21b1c221c5283507` 逐位一致。

## 3. 对架构与 v1 未来扩展的含义

1. **v1 私有池有架构价值，但不是尾延迟免死金牌**：它隔离了全局 `ComputeTaskPool` 的排队（轻帧下 v1 +3% vs v2 shared +39%），但在渲染重帧与模拟并行 worker 共享有限性能核时，p95 仍可显著膨胀（100k 重帧 +55.5%）。
2. **用户对未来 v1 扩展退化的担忧成立，但归因要精确**：v1 未来增加能力/单位会改变其计算量与核心阶段负载；如果仍然把所有逻辑挂到全局同步/共享阶段，并且 GUI 渲染重帧并存，私有 Rayon 池无法独自兜底。需要同时做好：
   - v1 能力/状态侧表组件化，避免扩大热 Unit/阶段；
   - 模拟 worker 数与渲染线程预算/核心隔离（不要两套 4 线程池都抢 4P 核）；
   - 渲染重帧任务限流/分帧（避免 5ms 级突发同时压满全局池）；
   - 必要时 GUI 与 SimWorker 分进程/核心绑定或降低 sim 并行 worker 数并测算 p95。
3. **v2 的 contiguous 私有池同样有这条约束**：v2 100k `dedicated-contig w4` 重帧 p95 +97.8%、`w2` +10.8%；绝对 p95 仍优于 v2 共享池（4.490 vs 7.371ms），但相对自身也会被帧 burst 拉长。选择 w2/w4、预留 worker 预算、限制渲染帧 burst 对所有架构都是必要条件；不存在“套上 Bevy 或私有池就自动稳”。
4. **下一步**：把生产 v1 的 movement/separate/combat/projectile/fire 内核与 v2 contiguous 私有池路径做同功能集/语义/哈希对照；在真实 `craft-app` 渲染 App 上验证该 worker 预算/帧限流方案，而不仅依赖合成 burn 任务。

## 4. 复现

```bash
cargo build --release --offline -p craft-v1-pool-probe --bin craft-v1-pool-probe
# 基线
target/release/craft-v1-pool-probe --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --sim-workers 4 --load off
# 连续竞争
target/release/craft-v1-pool-probe --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --sim-workers 4 --load on --load-mode pool --burn-iters 1000000 --render-tasks 4
# 60Hz 帧负载（轻帧/重帧）
target/release/craft-v1-pool-probe --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --sim-workers 4 --load on --load-mode frame --frame-ms 16.6667 \
  --burn-iters 4000000 --render-tasks 4
```

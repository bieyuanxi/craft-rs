# Bevy v2 共享 ComputeTaskPool 竞争验证与全私有池原型

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 探针：`crates/craft-sim-bevy/src/bin/craft_v2_pool_probe.rs`（`craft-v2-pool-probe`）
- 关联实现：`crates/craft-sim-bevy/src/native.rs`（`PoolMode::Dedicated` 下的稠密缓冲 movement + 私有池 separation/snapshot）
- 关联文档：[clean-slate 重新架构评估](bevy-v2-native-rearchitecture.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核：4P+6E）/ 16 GB，rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`
- 结论：**GUI/渲染与模拟共享全局 `ComputeTaskPool` 是严重的高 p95 风险（100k p95 可放大 2.67 倍、300k 1.81 倍，哈希不变）；仅给部分内核换局部池不够，且会增加过订阅。改为“单线程 executor + 全私有池（含 movement 稠密缓冲内核）”后，2-worker 私有池在当前竞争下把 p95 增长压到 4.9%～7.8%，但缓冲拷贝/2 线程吞吐代价约 +59%～+64%（300k p95 仍略优于共享池）。要成为最终方案，必须把热状态布局改成真正稠密 SoA/直写缓冲以消除复制与随机写回成本。**

> 重要口径：竞争任务是连续提交到同一全局 `ComputeTaskPool` 的 CPU burn 任务（每任务 1,000,000 次确定性整数迭代，4 并发），用于模拟最坏情况下的渲染/提取并行后台负载；不是生产 GUI 渲染基准。所有运行中 `state_hash` 与无竞争模式逐位一致。

## 1. 探针与两种池路径

`craft-v2-pool-probe` 在同一进程内：

1. 主线程初始化进程级 `ComputeTaskPool`（4 或 8 线程）；
2. 启动模拟 worker 线程，线程内构建/运行 native clean-slate App 200 tick；
3. 模拟运行期间，主线程反复通过 `ComputeTaskPool::scope` 提交 `render_tasks=4` 个 burn 任务（`--load off` 不提交）；
4. 比较无竞争/竞争 tick avg/p95/p99、system 时长与哈希，3 次重复取中位。

模式：

- `shared-multi`：`MultiThreadedExecutor` + 系统内 `Query::par_iter_mut`/`ComputeTaskPool::scope` —— 全走全局池；
- `shared-single`：单线程 executor，仅系统内并行内核使用全局池；
- `dedicated-single`：单线程 executor + **全私有 `TaskPool`**；`PoolMode::Dedicated`（Direct 架构）下 movement 改为 prepare（提取稠密输入）→ 私有池 4 分片纯内核 → apply（按 Entity 写回 `NtPose`），separation/snapshot 也用同一私有池；能力系统在模拟线程串行；
- `serial-isolated`：单线程 executor + kernels serial —— 完全不使用任何任务池，作为“零池干扰”对照。

历史中间版本（commit `88a4d37`）曾让 `dedicated-single` 仅把 separation/snapshot 换局部池、movement 仍用全局 `Query::par_iter_mut`；该版本 100k p95 竞争退化 +73.6%、300k +45.0%，说明**局部专用池不是答案**。本文主表为当前全私有池原型结果。

## 2. 100k 场景结果（alpha_100k，200 tick，同轮 3 次中位）

竞争：4 并发 burn 任务 × 1,000,000 iters 持续占用全局 `ComputeTaskPool`；`aim_work=1` 除非注明。

| 配置 | 负载 | tick avg (ms) | tick p95 (ms) | tick p99 (ms) | movement avg | separation avg | snapshot avg | 相对无竞争 avg / p95 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| shared-multi | off | 2.130 | 2.328 | 2.432 | 0.269 | 1.337 | 0.430 | — |
| shared-multi | on | **4.720** | **6.270** | 6.460 | 0.975 | 2.456 | 1.080 | **+121.6% / +169.3%** |
| shared-single | off | 2.308 | 2.499 | 2.592 | 0.214 | 1.365 | 0.433 | — |
| shared-single | on | 3.553 | 4.775 | 5.670 | 0.339 | 2.005 | 0.951 | +53.9% / +91.1% |
| dedicated-single w4 | off | 2.634 | 2.800 | 2.886 | 0.703 | 1.253 | 0.409 | — |
| dedicated-single w4 | on | 4.240 | 4.543 | 4.952 | 1.241 | 1.712 | 0.917 | +61.0% / +62.3% |
| dedicated-single w2 | off | 3.381 | 3.583 | 3.681 | 0.816 | 1.649 | 0.656 | — |
| dedicated-single w2 | on | **3.596** | **3.864** | 3.966 | 0.876 | 1.723 | 0.717 | **+6.4% / +7.8%** |
| serial-isolated w4 | off | 4.489 | 4.881 | 4.954 | 0.550 | 2.498 | 1.178 | — |
| serial-isolated w4 | on | 4.622 | 5.046 | 5.116 | 0.564 | 2.578 | 1.200 | +3.0% / +3.4% |
| shared-multi `aim_work=16` | off | 2.542 | 2.758 | 2.985 | 0.206 | 1.337 | 0.433 | — |
| shared-multi `aim_work=16` | on | 4.786 | 6.026 | 7.138 | 0.592 | 2.376 | 1.096 | +88.3% / +118.5% |
| dedicated-single w2 `aim_work=16` | off | 3.789 | 4.000 | 4.026 | 0.818 | 1.625 | 0.663 | — |
| dedicated-single w2 `aim_work=16` | on | **3.988** | **4.278** | 4.378 | 0.855 | 1.713 | 0.709 | **+5.3% / +7.0%** |

- 共享池 `shared-multi` 对竞争最敏感（avg +122%、p95 +169%）；`shared-single` 也退化 p95 +91%；全部哈希与 off 一致；
- 全私有池 w2 基本隔离了任务池竞争（avg/p95 +6.4%/+7.8%），且在强竞争下绝对 p95 3.864ms 明显优于 `shared-multi` 6.270ms（**-38.4%**）和 `shared-single` 4.775ms（-19.1%）；`aim_work=16` 同样 p95 4.278 vs 6.026（-29.0%）；
- 代价是吞吐：无竞争时全私有 w2 3.381ms 比 `shared-multi` 2.130ms 慢 **58.7%**；其中缓存/层次拷贝的 movement 从 0.269 涨到 0.816ms（kernel + prepare/apply 查询往返），私有 2 线程的 separation 1.649 vs 1.337、snapshot 0.656 vs 0.430；全私有 w4 无竞争 2.634ms（+23.7%），但 4 线程私有池与 4 个竞争任务造成过订阅，竞争下 p95 涨到 4.543ms（+62.3%），不如 w2 稳定；
- w3 私有池测试：无竞争 2.610ms、竞争 4.202ms / p95 4.397ms（+61%），同样过订阅；**在 4 竞争任务下 w2 是隔离甜点，w4 是无竞争性能点**；
- 这说明“全私有池可隔离 p95”成立，但当前数据流实现还不是可直接采用的性能方案：热点状态必须改为真正稠密 SoA/直写缓冲，否则 prepare/apply 与随机 Entity 写回会吃掉并行收益。

## 3. 300k 场景结果（alpha_300k，200 tick，3 次中位）

| 配置 | 负载 | tick avg (ms) | tick p95 (ms) | tick p99 (ms) | movement avg | separation avg | snapshot avg | 相对无竞争 avg / p95 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| shared-multi w4 | off | 6.279 | 6.610 | 6.897 | 0.652 | 3.901 | 1.257 | — |
| shared-multi w4 | on | **10.030** | **11.989** | 12.150 | 1.488 | 5.365 | 2.064 | **+59.8% / +81.4%** |
| shared-single w4 | off | 6.918 | 7.223 | 7.530 | — | — | — | — |
| shared-single w4 | on | 9.803 | 11.085 | 11.981 | — | — | — | +41.7% / +53.5% |
| dedicated-single w4 | off | 7.959 | 8.256 | 9.199 | 2.099 | 3.626 | 1.186 | — |
| dedicated-single w4 | on | 10.229 | 11.321 | 11.593 | 2.631 | 4.498 | 2.016 | +28.5% / +37.1% |
| dedicated-single w2 | off | 10.270 | 10.568 | 10.694 | 2.489 | 4.824 | 1.974 | — |
| dedicated-single w2 | on | 10.558 | **11.091** | 11.218 | 2.578 | 4.917 | 1.972 | **+2.8% / +5.0%** |
| serial-isolated w4 | off | 13.378 | 13.891 | 14.046 | 0.552 | 2.526 | 1.184 | — |
| serial-isolated w4 | on | 13.722 | 14.284 | 14.382 | 0.564 | 2.559 | 1.200 | +2.6% / +2.8% |

- 300k 无竞争共享池 `shared-multi` 6.28ms；全私有 w2 10.27ms（+63.6%），主要来自 movement 缓冲路径 2.49ms vs 共享直接 `par_iter` 0.65ms，以及 2 线程 separation/snapshot；
- 强竞争下全私有 w2 仍保持 +5% 以内 p95（11.091ms），比 `shared-multi` 11.989ms 略优（-7.5%），avg 10.56 vs 10.03ms（+5.3%）；全私有 w4 avg 10.23 与共享持平，p95 11.32（-5.6%），但无竞争慢 26.8%；
- 结论与 100k 一致：**隔离成立，但当前缓冲式私有内核的拷贝/随机写回成本与 worker 预算尚未达到“无代价替代”**。

## 4. 池预算敏感性（100k，`shared-multi`，竞争 burn 1M）

| pool workers | render_tasks | tick avg (ms) | tick p95 (ms) | tick p99 (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 4 | 1 | 2.485 | 2.685 | 2.833 |
| 4 | 2 | 2.827 | 3.883 | 4.156 |
| 4 | 4 | 4.628 | 6.320 | 7.170 |
| 8 | 1 | 2.423 | 2.623 | 2.677 |
| 8 | 2 | 2.594 | 3.495 | 3.909 |
| 8 | 4 | 3.788 | 4.442 | 5.476 |

- 竞争随渲染并发任务数线性恶化；增加总池线程只能缓解，不能消除；若选择共享池，必须限制渲染并发/任务粒度并预留 `模拟 worker + 渲染并发 + margin` 的线程预算，且以 p95 为门禁；
- 若选择全私有池，建议池 worker 数按宿主性能核/渲染并发留出余量（本探针 M4 4P 核 + 4 渲染任务下 w2 稳定，w4 过订阅）；**绝不能只把部分热点移到私有池而留下 `Query::par_iter*`/共享 executor 在全局池**。

## 5. 架构结论与下一步

1. **风险已量化**：Bevy 0.20 的 `MultiThreadedExecutor` 与 `Query::par_iter*` 硬编码进程全局 `ComputeTaskPool`；GUI 渲染类负载会通过排队/争抢显著放大模拟 tick p95（100k +169%，300k +81%），但 `state_hash` 完全一致。
2. **隔离方案成立但需热状态改造**：单线程 executor + 全私有 2-worker 池能把竞争 p95 增长压到 ~5%～8%；当前临时 prepare→kernel→apply 缓冲实现引入了 0.43ms（100k）/1.45ms（300k）movement 额外成本，使无竞争吞吐明显变慢。正式实现应把权威热状态/移动输入输出改为稠密 SoA/组件直写（例如稳定 SimId 索引映射 dense buffers，避免逐 Entity `get_mut` 随机写回），保持 ECS 只在边界编排，或设计 Bevy 可访问的连续 chunk 内核；不能靠当前查询复制层作为最终形态。
3. **决策分支**：
   - 若 v2 继续走 Bevy ECS：优先级是先做“全私有确定性池 + 稠密直写”的热点内核接口，再做生产阶段/语义对照；否则在 GUI 下 headless 优势不可直接保留；
   - 若暂不重写主线：本条反向强化当前 v1 `StagePool` 私有 Rayon 局部池的架构价值（天然与渲染隔离），可优先回流组件化能力/固定分片/稳定快照索引到 v1，不引入全局 ComputeTaskPool 依赖。
4. **剩余验证**：全私有池的稠密直写 movement 性能回补、真实 GUI 主 App 集成（render task 模式/占空比替代 burn）、生产 Acquire/Combat/Projectile/Fire/steering/separation 接入与 v1 同功能集/语义/哈希对照。

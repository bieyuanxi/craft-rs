# Bevy v2 共享 ComputeTaskPool 竞争验证与全私有池（contiguous 直写）原型

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 探针：`crates/craft-sim-bevy/src/bin/craft_v2_pool_probe.rs`（`craft-v2-pool-probe`）
- 关联实现：`crates/craft-sim-bevy/src/native.rs`（`PoolMode::Dedicated`）
- 关联文档：[clean-slate 重新架构评估](bevy-v2-native-rearchitecture.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核：4P+6E）/ 16 GB，rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`
- 结论：**共享全局 `ComputeTaskPool` 竞争是严重高 p95 风险（100k p95 +169%、300k +81%，哈希不变）。全私有池 + `Query::contiguous_iter_mut()` 直写同列表/组件切片已消除缓冲复制代价：4-worker 私有池无竞争已与共享池持平/略快（100k 2.094 vs 2.140ms，300k 6.317 vs 6.267ms）；2-worker 私有池在 4 并发渲染任务下接近隔离（100k p95 +9.3% / 300k +3.3%），强竞争下 100k p95 3.300 vs 共享 6.271（-47.4%）、300k 9.226 vs 12.005（-23.1%），代价是无竞争基线慢 32%～37%。worker 预算（w2 稳定 / w4 过订阅）是 GUI 并发的关键旋钮。**

> 竞争任务是连续提交到同一全局 `ComputeTaskPool` 的 4 并发 CPU burn 任务（每任务 1,000,000 次确定性整数迭代，`render_tasks=4`），代表最坏情况下渲染/提取并行后台负载；不是生产 GUI 渲染基准。所有运行 `state_hash` 与无竞争逐位一致。

## 1. 探针与全私有池实现

`craft-v2-pool-probe` 在同一进程内：

1. 主线程初始化进程级 `ComputeTaskPool`（4 或 8 线程）；
2. 启动模拟 worker 线程，线程内构建/运行 native clean-slate App 200 tick；
3. 模拟期间主线程反复调用 `global_pool.scope` 提交 4 个 burn 任务（`--load off` 不提交）；
4. 对比无竞争/竞争 tick avg/p95/p99、system 耗时与哈希，3 次中位。

`PoolMode::Dedicated`（Direct）全私有路径：

- **movement**：直接用 `Query<(&mut NtPose, &NtOrder, &NtMoveStats)>::contiguous_iter_mut()` 获取 Bevy Table 列的直接切片（`ContiguousMut<NtPose>` + `&[NtOrder]` + `&[NtMoveStats]`），用私有 `TaskPool::scope` 固定 4 逻辑分片在切片上原地更新 `NtPose`；不经过 `Query::par_iter_mut`，也没有 query→buffer→entity 复制/随机写回；
- **separation / snapshot**：同样用私有 `TaskPool` 的固定 4 逻辑分片（`NtSepScratch`、`NtEntityIndex` 稳定 SimId 顺序）；
- **executor**：`SingleThreadedExecutor`（系统级编排串行，能力系统在模拟线程执行，不触碰全局任务池）；
- 无竞争/竞争所有模式哈希一致；`native::tests::dedicated_pool_matches_shared_hash` 覆盖私有/共享哈希逐位一致。

> 历史中间版本（commit `dfb5c20`）曾用 `prepare→私有池→apply` 的显式稠密缓冲：300k movement 达 2.49ms（共享直接 0.65ms）、无竞争基线慢 59%～64%。当前实现改用 Bevy 0.20 `contiguous_iter_mut` 直写列切片后该复制成本已消除。

## 2. 100k 结果（alpha_100k，200 tick，同轮 3 次中位）

| 配置 | 负载 | tick avg (ms) | tick p95 (ms) | tick p99 (ms) | movement avg | separation avg | snapshot avg | 变化 avg / p95 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| shared-multi w4 | off | 2.140 | 2.361 | 2.645 | 0.271 | 1.344 | 0.435 | — |
| shared-multi w4 | on | **4.585** | **6.271** | 7.136 | 0.914 | 2.381 | 1.042 | **+114.3% / +165.6%** |
| dedicated-contig w4 | off | 2.094 | 2.270 | 2.365 | 0.173 | 1.247 | 0.411 | — |
| dedicated-contig w4 | on | 3.915 | 4.230 | 4.384 | 0.420 | 2.150 | 0.888 | +87.0% / +86.3% |
| dedicated-contig w3 | off | 2.079 | 2.245 | 2.364 | 0.171 | 1.240 | 0.406 | — |
| dedicated-contig w3 | on | 3.916 | 4.190 | 4.317 | 0.422 | 2.150 | 0.891 | +88.4% / +86.6% |
| dedicated-contig w2 | off | 2.830 | 3.020 | 3.062 | 0.285 | 1.626 | 0.652 | — |
| dedicated-contig w2 | on | **3.001** | **3.300** | 3.385 | 0.321 | 1.699 | 0.698 | **+6.0% / +9.3%** |
| shared-multi `aim_work=16` | off | 2.538 | 2.763 | 2.893 | 0.208 | 1.344 | 0.428 | — |
| shared-multi `aim_work=16` | on | 4.742 | 6.041 | 7.123 | 0.582 | 2.350 | 1.102 | +86.8% / +118.6% |
| dedicated-contig w2 `aim_work=16` | off | 3.242 | 3.473 | 3.526 | 0.283 | 1.631 | 0.649 | — |
| dedicated-contig w2 `aim_work=16` | on | **3.473** | **3.766** | 3.828 | 0.324 | 1.703 | 0.707 | **+7.1% / +8.4%** |
| shared-single（对照轮） | off → on | 2.308 → 3.553 | 2.499 → 4.775 | 2.592 → 5.670 | — | — | — | +53.9% / +91.1% |
| serial-isolated（对照轮） | off → on | 4.489 → 4.622 | 4.881 → 5.046 | 4.954 → 5.116 | — | — | — | +3.0% / +3.4% |

- 私有 contiguous w4 无竞争 tick 2.094ms，**已略快于共享池 2.140ms**（movement 0.173 vs 0.271ms，separation 1.247 vs 1.344，snapshot 0.411 vs 0.435）——直写列切片 + 私有池没有吞吐损失；
- 但 4-worker 私有池在 4 个竞争任务下仍 +87% avg/+86% p95：两条 4 线程池叠加过订阅（4P 核）；w3 同样过订阅；
- 2-worker 私有池无竞争 2.830ms（比共享 +32.2%），经过 4 个竞争任务仅 +6.0%/+9.3%，强竞争下 **avg 3.001ms 比共享池 4.585ms 低 34.5%，p95 3.300ms 比 6.271ms 低 47.4%**；`aim_work=16` 同样 p95 3.766 vs 6.041（-37.7%）。

## 3. 300k 结果（alpha_300k，200 tick，3 次中位）

| 配置 | 负载 | tick avg (ms) | tick p95 (ms) | tick p99 (ms) | movement avg | separation avg | snapshot avg | 变化 avg / p95 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| shared-multi w4 | off | 6.267 | 6.597 | 6.802 | 0.613 | 3.906 | 1.245 | — |
| shared-multi w4 | on | **10.004** | **12.005** | 12.109 | 1.374 | 5.523 | 2.133 | **+59.6% / +82.0%** |
| dedicated-contig w4 | off | 6.317 | 6.562 | 7.067 | 0.465 | 3.636 | 1.163 | — |
| dedicated-contig w4 | on | 8.820 | 9.875 | 10.096 | 0.989 | 4.741 | 1.959 | +39.7% / +50.5% |
| dedicated-contig w3 | off | 6.303 | 6.601 | 6.921 | 0.468 | 3.611 | 1.164 | — |
| dedicated-contig w3 | on | 8.744 | 9.782 | 10.000 | 0.964 | 4.683 | 1.915 | +38.7% / +48.2% |
| dedicated-contig w2 | off | 8.580 | 8.933 | 9.046 | 0.834 | 4.749 | 1.927 | — |
| dedicated-contig w2 | on | **8.792** | **9.226** | 9.419 | 0.884 | 4.838 | 1.959 | **+2.5% / +3.3%** |
| serial-isolated（对照轮） | off → on | 13.378 → 13.722 | 13.891 → 14.284 | 14.046 → 14.382 | — | — | — | +2.6% / +2.8% |

- 私有 contiguous w4 无竞争 6.317ms 与共享 6.267ms 基本持平（+0.8%），movement `0.465 vs 0.613` 更快，separation/snapshot 也略低；说明 contiguous 直写+私有池在中性负载没有实质退化；
- 竞争下 w4/w3 仍因 4+4 线程过订阅退化 +50%/+48% p95；**w2 几乎隔离**（+2.5%/+3.3%），强竞争下 avg `8.792` 比共享 `10.004` 低 12.1%，p95 `9.226` 比 `12.005` 低 **23.1%**；
- 无竞争 w2 8.580ms 比共享 6.267ms 慢 36.9%（2 线程内核 + 能力系统串行）；这是隔离稳定性的预算代价。

## 4. 池预算敏感性

共享池 `shared-multi`（100k，竞争 burn 1M）：

| pool workers | render_tasks | tick avg (ms) | tick p95 (ms) | tick p99 (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 4 | 1 | 2.485 | 2.685 | 2.833 |
| 4 | 2 | 2.827 | 3.883 | 4.156 |
| 4 | 4 | 4.628 | 6.320 | 7.170 |
| 8 | 1 | 2.423 | 2.623 | 2.677 |
| 8 | 2 | 2.594 | 3.495 | 3.909 |
| 8 | 4 | 3.788 | 4.442 | 5.476 |

- 竞争随渲染并发任务数上升；共享池增加线程只缓解不消除；
- 全私有池的 worker 数必须按宿主剩余性能核/渲染并发配置：本机 4P 核 + 4 渲染任务下 w2 稳定、w3/w4 过订阅；不能把私有池线程数直接等于共享池 worker 数。

## 5. 架构结论与下一步

1. **共享池风险已量化**：`MultiThreadedExecutor` 与 `Query::par_iter*` 硬编码全局 `ComputeTaskPool`；GUI 渲染并发导致模拟 p95 放大 1.7～2.2 倍，哈希仍一致。坚持共享池必须显式配置 `pool_threads ≥ 模拟 worker + 渲染并发 + margin`、限制渲染并发/任务粒度并以 p95 验收。
2. **Bevy 组件列式存储可直接被私有池利用**：`Query::contiguous_iter_mut()` 返回每个 Table 的直接列切片（`ContiguousMut<T>` 与 `&[T]`），私有 `TaskPool` 可直接在切片上做固定分片确定性内核，无需复制到外部 SoA；这同时保留 Bevy 的 Table 列缓存局部性并绕开全局 `ComputeTaskPool`。前提是热组件保持稳定 Table（稀有组件 SparseSet，避免 Table 碎片形成多 table；contiguous 迭代也会逐 table 处理）。
3. **推荐架构模式**：模拟 worker = `SingleThreadedExecutor` + 私有固定 worker 数的确定性 `TaskPool` + `Query::contiguous_iter_mut()` 原地列内核 + 稳定 SimId 索引快照；worker 数按 GUI 预留预算（本机竞争下 w2），或使用 v1 式私有 `StagePool`。不再依赖 `Query::par_iter*`/共享 `MultiThreadedExecutor` 驱动热点阶段。
4. **权衡**：私有 w4 中性吞吐已与共享持平；若 GUI 渲染负载可控（共享池有余量）可考虑共享池但必须预算/门禁；若渲染并发高，w2 私有池用 32%～37% 无竞争吞吐换取竞争下明显更低的 avg/p95。下一步：用真实 GUI 主 App 的渲染任务模式/占空比替换 burn 任务验证，再将生产 movement/separation/缺失阶段接入 contiguous 私有池路径，做同功能集/语义/哈希对照。

# Bevy-native 重新架构复评：system 级并行与组件布局（clean-slate 探针）

- 关联 issue：#71（Bevy v2 架构设计与效果评估）
- 分支：`v2/bevy-poc`
- 探针代码：`crates/craft-sim-bevy/src/native.rs`、`crates/craft-sim-bevy/src/bin/craft_v2_native.rs`（`craft-v2-native`）
- 关联文档：[Bevy v2 验证报告](bevy-v2-validation-report.md)、[Bevy v2 RFC](bevy-v2.md)、[共享 ComputeTaskPool 竞争验证](bevy-v2-pool-contention.md)、[生产 AcquireGrid 接入验证](v2-production-acquire-validation.md)
- 环境：macOS / Apple M4（10 核）/ 16 GB，rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`
- 结论：**clean-slate ECS 分层确实能把可并行的能力/子操作暴露给 Bevy `MultiThreadedExecutor`，并显著受益于缓存友好的组件布局；但它不能自动并行化共享同一组件的核心阶段。探针中阶段内并行的收益远大于 system 级并行，system 级并行在独立能力负载较重时再叠加约 5%～12% 的收益。**

> 重要口径：本探针故意抛弃 v2 PoC 的组件/调度组织，只复用纯数据场景、导航/流场与静态目录。能力组件、`aim_work` 工作量、`NtMorale` 等是按比例注入的合成负载，不代表现有 alpha 场景的完整玩法语义；`Dataflow` 的“先读 tick 起始 Pose、稍后统一写回”与 v1 的“移动/分离后结算战斗”语义不同。这里只用于回答架构问题，不是生产迁移或性能验收。

## 1. 问题与探针设计

需要回答两个问题：

1. 如果完全抛弃 v1/v2 现有“大阶段串行链”的实现，重新按 Bevy 的组件访问划分 system，能否让原串行操作真正由 `MultiThreadedExecutor` 并行？
2. Bevy ECS 的组件列式/缓存友好优势，在什么数据布局下才能兑现？

探针在同一个 crate 中建立独立于旧 PoC 的组件、资源、Schedule 与 App：

- **热组件（Table）**：`NtSimId`、`NtTeam`、`NtBlueprintTag`、`NtPose`、`NtOrder`、`NtMoveStats`、`NtHealth`、`NtMorale`、`NtMoveDelta`；
- **能力/稀有组件**：`NtFirearm` + `NtAim`（每 5 个单位附加 1 个 ≈20%）、`NtBurning`（每 7 个 ≈14%）、`NtFlight`（每 11 个 ≈9%）；默认 `#[component(storage = "SparseSet")]`；
  - Cargo feature `native-cap-table` 会把四个能力组件改为普通 Table，用于同代码、同哈希对比 archetype 碎片化；组合后最多产生 8 个热组件 archetype；
- **独立 system 的写集**：
  - `move_*` 写 `NtPose`（或 dataflow 下写 `NtMoveDelta`）；
  - `aim_eval` 读 `NtPose`/`NtOrder`/`NtMoveStats`，写 `NtAim`；
  - `update_morale` 写 `NtMorale`；`update_firearm` 写 `NtFirearm`；`update_burning` 写 `NtBurning`；`update_flight` 写 `NtFlight`；
  - `separate_native` 写 `NtPose`，固定 4 逻辑分片（与 v1/v2 PoC 同思路）；
  - `snapshot_native` 读全部状态，使用 setup 时排序好的 `NtEntityIndex`（SimId 升序稠密 Entity 索引）+ 固定 4 块并行计算 record FNV，按块顺序折叠，不再每 tick 对 query 输出排序；
- **两种分层架构**：
  - `Direct`：movement 直接写 `NtPose`；`aim_eval` 因读 `NtPose` 与 movement 竞争，被显式排在 movement 前；其余不访问 `NtPose` 的能力 system 可以和 movement/separation 并行；
  - `Dataflow`：movement 只读 `NtPose`、写 `NtMoveDelta`；`aim_eval` 也只读 `NtPose`、写 `NtAim`，因此二者可以并行；随后 `integrate_pose` 在屏障后应用 delta，再执行 separation。代价是额外的 delta 组件、第二次写回遍历和语义差异；
- **计时**：每个 system 只读 `Res<NativeTimings>`，通过 `AtomicU64` 记录自身 wall ns；避免 `ResMut<StageDurations>` 这种共享可变资源制造额外调度冲突；`parallelism_ratio = 各 system 平均 wall ms 之和 / tick 平均 ms`（串行约 1.0，重叠 >1）；
- **`aim_work`**：目标/瞄准能力的工作量倍数，默认 1；设为 16 用来模拟更重的依赖位置的能力/战斗评估。

`MultiThreadedExecutor` 与 `SingleThreadedExecutor` 必须显式设置：启用 `bevy_ecs` 的 `multi_threaded` feature 后，`bevy_ecs` 的默认 executor 会变成 `MultiThreadedExecutor`，不能用“什么都不设置”代表单线程基线。本次同时修正了 `craft-v2-poc` 的 `--executor single|multi` 选择。

## 2. System 级并行实测（200 tick，3 次中位）

配置缩写：

- `serial`：1 worker、单线程 executor、kernels serial；
- `intra`：4 worker、单线程 executor、系统内 `par_iter`/TaskPool 分片并行（movement/separation/snapshot）；
- `direct+sys`：4 worker、`MultiThreadedExecutor`、Direct 分层 + 系统内并行；
- `data_intra`：4 worker、单线程 executor、Dataflow + 系统内并行；
- `data+sys`：4 worker、`MultiThreadedExecutor`、Dataflow + 系统内并行；
- `direct_sysk`/`data_sysk`：4 worker、`MultiThreadedExecutor`、系统内 kernels 串行（只观察 system 级并行）。

所有模式在相同场景/相同 `aim_work` 下 `state_hash` 逐位一致；单测覆盖 1/2/4/8 worker、单线程/多线程 executor、Direct/Dataflow。

### 2.1 轻量能力负载（`aim_work=1`）

| 场景 | 配置 | tick avg (ms) | tick p95 (ms) | parallelism ratio | aim | movement | integrate | separation | snapshot |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| alpha_10k | serial | 0.529 | 0.674 | 1.00 | 0.005 | 0.065 | 0 | 0.320 | 0.119 |
| alpha_10k | intra | 0.297 | 0.339 | 0.99 | 0.005 | 0.044 | 0 | 0.161 | 0.064 |
| alpha_10k | direct+sys | **0.278** | **0.330** | 1.03 | 0.007 | 0.035 | 0 | 0.162 | 0.055 |
| alpha_10k | data+sys | 0.285 | 0.334 | 1.07 | 0.007 | 0.045 | 0.010 | 0.161 | 0.055 |
| alpha_100k | serial | 4.396 | 4.853 | 1.00 | 0.050 | 0.550 | 0 | 2.407 | 1.172 |
| alpha_100k | intra | 2.112 | 2.306 | 1.00 | 0.054 | 0.227 | 0 | 1.180 | 0.425 |
| alpha_100k | direct+sys | **2.003** | **2.191** | 1.11 | 0.062 | 0.279 | 0 | 1.197 | 0.435 |
| alpha_100k | data_intra | 2.179 | 2.364 | 1.00 | 0.055 | 0.222 | 0.038 | 1.201 | 0.434 |
| alpha_100k | data+sys | 2.057 | 2.265 | 1.14 | 0.064 | 0.363 | 0.030 | 1.210 | 0.436 |
| alpha_100k | direct_sysk | 4.268 | 4.722 | 1.05 | 0.062 | 0.563 | 0 | 2.417 | 1.196 |
| alpha_300k | serial | 13.125 | 13.829 | 1.00 | 0.247 | 1.673 | 0 | 6.843 | 3.545 |
| alpha_300k | intra | 6.442 | 6.784 | 1.00 | 0.254 | 0.618 | 0 | 3.477 | 1.252 |
| alpha_300k | direct+sys | **5.884** | **6.219** | 1.20 | 0.441 | 0.635 | 0 | 3.489 | 1.247 |
| alpha_300k | data_intra | 6.615 | 6.897 | 1.00 | 0.252 | 0.628 | 0.117 | 3.515 | 1.262 |
| alpha_300k | data+sys | 6.043 | 6.335 | 1.24 | 0.354 | 1.171 | 0.117 | 3.490 | 1.235 |

- 只做阶段内并行（`intra` vs `serial`）：10k **-43.9%**、100k **-52.0%**、300k **-50.9%**；这是最大单项收益；
- 在阶段内并行之上再叠加 system 级并行：`direct+sys` 相对 `intra` 10k -6.4%、100k -5.2%、300k **-8.7%**；`data+sys` 相对 `intra` 100k -2.6%、300k -6.2%；
- 只开 system 级并行、关闭系统内并行（`direct_sysk`/`data_sysk` vs `serial`）：100k -2.9%/-3.6%、300k -4.3%/-6.6%；能力 system 确实与 movement/separation 重叠，但两个大热阶段仍是单线程执行，收益远小于系统内并行；
- 轻量 workload 下 Dataflow 的额外 `NtMoveDelta` 写入 + integration 遍历（100k +0.10ms、300k +0.15ms）超过它带来的额外重叠收益，因此 `data+sys` 比 `direct+sys` 略慢约 2.7%。

### 2.2 重依赖位置的评估负载（`aim_work=16`）

| 场景 | 配置 | tick avg (ms) | tick p95 (ms) | ratio | aim | movement | integrate | separation | snapshot |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| alpha_10k | serial | 0.567 | 0.715 | 1.00 | 0.048 | 0.064 | 0 | 0.316 | 0.117 |
| alpha_10k | intra | 0.344 | 0.393 | 1.00 | 0.047 | 0.045 | 0 | 0.164 | 0.065 |
| alpha_10k | direct+sys | 0.324 | 0.372 | 1.02 | 0.053 | 0.038 | 0 | 0.160 | 0.055 |
| alpha_10k | data_intra | 0.349 | 0.398 | 1.00 | 0.050 | 0.044 | 0.011 | 0.160 | 0.063 |
| alpha_10k | data+sys | **0.309** | **0.356** | 1.15 | 0.051 | 0.051 | 0.009 | 0.161 | 0.056 |
| alpha_100k | serial | 4.809 | 5.274 | 1.00 | 0.477 | 0.552 | 0 | 2.394 | 1.171 |
| alpha_100k | intra | 2.565 | 2.754 | 1.00 | 0.512 | 0.224 | 0 | 1.175 | 0.424 |
| alpha_100k | direct+sys | 2.385 | 2.570 | 1.09 | 0.522 | 0.217 | 0 | 1.192 | 0.425 |
| alpha_100k | data_intra | 2.669 | 2.862 | 1.00 | 0.522 | 0.222 | 0.039 | 1.213 | 0.438 |
| alpha_100k | data+sys | **2.287** | **2.580** | 1.24 | 0.521 | 0.410 | 0.032 | 1.179 | 0.425 |
| alpha_300k | serial | 14.634 | 15.232 | 1.00 | 1.779 | 1.664 | 0 | 6.881 | 3.517 |
| alpha_300k | intra | 8.128 | 8.700 | 1.00 | 1.844 | 0.628 | 0 | 3.531 | 1.266 |
| alpha_300k | direct+sys | 7.367 | 7.679 | 1.13 | 1.932 | 0.606 | 0 | 3.503 | 1.254 |
| alpha_300k | data_intra | 8.274 | 8.645 | 1.00 | 1.861 | 0.629 | 0.117 | 3.548 | 1.271 |
| alpha_300k | data+sys | **7.173** | **7.778** | 1.28 | 1.944 | 1.413 | 0.114 | 3.469 | 1.237 |

- 重能力负载下，`data+sys` 相对 `direct+sys`：100k **2.287 vs 2.385（-4.1%）**、300k **7.173 vs 7.367（-2.6%）**、10k **0.309 vs 0.324（-4.6%）**；相对 `intra`：100k **-10.8%**、300k **-11.8%**、10k **-10.2%**；
- 其中 `direct+sys` 相对 `intra` 也能隐藏不读 `NtPose` 的能力（100k -7.0%、300k -9.4%），但读 `NtPose` 的 `aim_eval` 仍被迫串行在 movement 前；Dataflow 把 `aim_eval` 放进同一只读 Pose 的并行层，代价是 integration 与 delta 写回（100k +0.104ms、300k +0.146ms 的 `data_intra` 相对 `intra` 成本）；
- 结论：**intent/double-buffer 分层仅在依赖共享状态的“读侧”工作足够重、能覆盖写回成本时才值得**；本探针在 `aim_work≈16` 时接近/达到拐点，轻负载时不值得。

### 2.3 线程数与嵌套任务池观察

- 300k 下 1/2/4/8 worker 的 `direct+sys` / `data+sys` tick avg（`aim_work=1`）：`13.096 / 8.150 / 5.950 / 5.676`、`8.519 / 5.997 / 5.744`（w=2/4/8）；`aim_work=16`：`14.709 / 9.643 / 7.456 / 7.358`、`9.270 / 7.100 / 7.376`。4 worker 已接近饱和，8 worker 没有稳定额外收益；逻辑分片仍固定为 4，且 `movement→separation→snapshot` 关键路径和 Apply 串行部分限制 Amdahl 上限；
- `MultiThreadedExecutor` 的 system 任务与系统内 `par_iter`/`ComputeTaskPool::scope` 共用同一个全局池。并发时 system 的 wall 时间会膨胀（如 300k `direct+sys` 的 aim `0.254→0.441ms`、burning `.091→.224ms`、flight `.173→.307ms`；`data+sys` movement `.628→1.171ms`），说明 system 级并行与系统内并行不是免费叠加；实际吞吐提升小于各 system 独立耗时之和，需要按池预算/批大小/关键路径整体评估，不能简单堆叠嵌套并行。

## 3. 组件存储 / archetype 碎片实测

相同代码、相同能力比例与相同 `state_hash`，只通过 Cargo feature `native-cap-table` 把能力组件从 `SparseSet` 改为 Table（4 worker、单线程 executor、系统内核 par、`aim_work=1`）：

| 场景 | 存储 | tick avg (ms) | tick p95 (ms) | movement avg (ms) | separation avg (ms) | snapshot avg (ms) | RSS (KB) | state_hash |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| alpha_10k | SparseSet（mix） | **0.298** | 0.344 | 0.045 | 0.163 | 0.065 | 15,552 | `0x2d2c31c61909994e` |
| alpha_10k | Table（mix） | 0.418 (+40.3%) | 0.466 | 0.056 (+24.4%) | 0.277 (+69.9%) | 0.063 | 16,368 (+5.2%) | 同左 |
| alpha_100k | SparseSet（mix） | **2.129** | 2.308 | 0.227 | 1.193 | 0.428 | 61,136 | `0x04e7dffd1d5752b0` |
| alpha_100k | Table（mix） | 3.915 (+83.9%) | 4.397 | 0.397 (+74.9%) | 2.890 (+142.2%) | 0.418 | 65,856 (+7.7%) | 同左 |
| alpha_300k | SparseSet（mix） | **6.432** | 6.704 | 0.632 | 3.476 | 1.255 | 165,344 | `0x7ee11c38aaae99fd` |
| alpha_300k | Table（mix） | 12.347 (+91.9%) | 12.663 | 1.160 (+83.5%) | 9.256 (+166.3%) | 1.304 | 176,464 (+6.7%) | 同左 |

- 同一份逻辑状态（哈希一致）下，仅把 4 个能力组件从 SparseSet 改为 Table，就会让 8 个强制 archetype 对应的 hot columns 被复制/拆分到多张 table；movement/separation 的查询与 `get_mut` 应用遍历多表，300k separation 从 `3.476ms` 升到 `9.256ms`（+166%），总 tick +92%；
- 这验证了用户关注的**组件缓存友好**：Bevy 的列式/archetype 布局只有坚持“热组件稳定紧凑 archetype、稀有/能力组件 SparseSet 或独立侧表、避免 tick 内频繁 add/remove Table 组件”才兑现；随意把新能力作为普通 Table 组件附加在子集实体上，会带来严重 archetype 碎片和缓存/遍历退化；
- 作为背景，SparseSet 能力 mix 相对完全无能力（`--caps none`）的 tick：10k `0.298 vs 0.275`（+8.4%）、100k `2.129 vs 1.918`（+11.0%）、300k `6.432 vs 5.481`（+17.4%），这部分包含新增能力 system 的工作与快照哈希字段，不是纯存储差异；
- 快照同样依赖数据组织：改造成 setup 期稳定 `SimId` 升序稠密 Entity 索引 + 固定 4 块并行 per-record FNV 折叠后，100k snapshot 从约 `1.66ms` 降到 `0.42ms`（并行路径；串行 1.17ms），300k 从串行 `3.55ms` 降到并行 `1.25ms`；若沿用每 tick 查询收集后排序，排序会随并行 query 乱序和结构体大小显著放大（见验证报告 §3.4 负结果）。

## 4. 架构结论：完全抛弃现有实现能带来什么

1. **能确认收益的部分**
   - **同组件阶段内的数据并行仍是第一收益来源**：movement/separation/snapshot 的固定逻辑分片 + `Query::par_iter_mut`/`ComputeTaskPool::scope`，在探针中把 tick 降低约 44%～52%；
   - **重新设计层级后，跨 system 并行可以真实发生**：把能力/状态域拆成访问集不相交的 system（各自写自己的组件/意图缓冲、只读共享状态），`MultiThreadedExecutor` 才能让原本被大阶段链串行的计时、状态、能力评估与移动/分离重叠；本探针在 4 worker 轻/重负载下额外收益约 **5%～12%**，并行 ratio 达 1.1～1.28；
   - **组件布局/缓存友好收益巨大且可测**：正确使用 SparseSet 隔离稀有能力和稳定热 archetype，避免上述 40%～92% 级别的碎片退化；稳定 SimId 稠密索引 + 固定分块并行哈希可去掉排序/串行快照瓶颈；
   - **Dataflow/意图分层在重位置依赖能力下可以翻盘**：`aim_work=16` 时把依赖 `NtPose` 的评估从“必须排在 movement 前/后串行”变成只读快照并行，额外收益可达约 3%～11%，值得为未来重能力系统预留意图组件 + 确定性 resolve 接口。

2. **不能靠更多 system 自动解决的部分**
   - Bevy 调度器按**组件/资源类型**判定访问冲突，不按 `With/Without` 实体子集判定。movement 和 separation 都写 `NtPose`，拆成两个 system 或按空间/阵营/层级加 filter 都不会并行；同组件的跨实体并行仍需 system 内 `par_iter_mut`/固定分片内核，或把状态拆成不同组件类型（如地面/空中 Pose），但后者会带来跨层 join/交互和合并成本，需针对具体玩法评估；
   - 因果关键路径 `movement → separation → snapshot` 无法被 system 级并行消除；本探针在 300k 的最佳 tick 仍有约 5.68～7.17ms，其中 separation ~3.5ms、snapshot ~1.25ms 是关键组成；
   - Dataflow 的“读起始状态 → 写意图 → 统一整合/resolver”会改变语义（例如瞄准/攻击基于移动/分离前的位置，伤害/位移延迟到固定解决阶段），也会增加写回遍历与内存带宽；必须作为显式规则设计变更评审，不能当成无条件加速；
   - 全局 `ComputeTaskPool` 同时承载 executor 的 system 任务与 system 内并行 scope，嵌套并发会互相抢占，wall time 膨胀；8 worker 也没有稳定线性收益。需要固定逻辑分片、限制 pool 预算、按关键路径选择“系统内并行优先，独立能力 system 级并行补充”。
   - 进一步池竞争探针（见 [bevy-v2-pool-contention.md](bevy-v2-pool-contention.md)）：GUI 渲染类任务共享全局池会把 100k `shared-multi` p95 从 2.361ms 放大到 6.271ms（+166%），300k 从 6.597→12.005ms（+82%）；只给 sep/snapshot 局部池仍 +74%；当前全私有池实现直接用 `Query::contiguous_iter_mut()` 拿 Table 列切片（`ContiguousMut<NtPose>`/`&[NtOrder]`/`&[NtMoveStats]`）在私有 `TaskPool` 中原地 4 分片计算，无 buffer/entity 往返：4-worker 无竞争 tick 100k 2.094ms（vs 共享 2.140）、300k 6.317ms（vs 6.267）——**直写吞吐已追平共享池**；竞争下 w4 因 4+4 线程过订阅仍 +50%～86%，w2 私有池几乎隔离（100k p95 +9.3%、300k +3.3%），强竞争下 100k p95 3.300 vs 6.271（-47.4%）、300k 9.226 vs 12.005（-23.1%），代价无竞争慢 32%～37%。`Query::par_iter*`/`MultiThreadedExecutor` 硬编码全局池；GUI worker 推荐单线程 executor + 私有确定性池 + contiguous 列切片内核 + 按宿主剩余性能核/渲染并发选 worker 数（本机 4P+4 渲染任务下 w2 稳定，w4 过订阅）。

3. **对 v1/v2 路线的建议**
   - 不需要为了获得上述架构收益立刻抛弃当前 `main` 的纯 Rust 核心；**本地回流**以下设计即可降低未来扩展退化风险：能力/状态侧表或稀疏化、稳定的 SimId 稠密索引与有序快照、并行意图/确定性 resolver 边界、避免把所有新能力写进共享热状态；
   - 若继续 v2/clean-slate：采用「**热组件稳定 Table + 稀有/能力 SparseSet + 阶段内固定分片并行 + 独立能力域 system 级并行 + 意图/快照双缓冲（只在重读侧工作且语义允许时） + 确定性 SimId resolver**」；
   - 下一步必须补齐生产内核（Acquire/Combat/Projectile/Fire、生产 steering/separation）、与 v1 同功能集/语义对照以及 GUI/渲染共享池的 p95 验证；当前探针只回答了“重新分层是否有并行/缓存收益”，没有证明全量替换的最终收益。

## 5. 复现命令

```bash
# 默认 SparseSet 能力组件
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native
target/release/craft-v2-native --scene scenes/alpha_300k.ron --ticks 200 \
  --workers 4 --executor multi --arch direct --kernels par --caps mix --aim-work 16
target/release/craft-v2-native --scene scenes/alpha_300k.ron --ticks 200 \
  --workers 4 --executor multi --arch dataflow --kernels par --caps mix --aim-work 16

# Table 能力组件（archetype 碎片对比）
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native --features native-cap-table
target/release/craft-v2-native --scene scenes/alpha_300k.ron --ticks 200 \
  --workers 4 --executor single --arch direct --kernels par --caps mix
```

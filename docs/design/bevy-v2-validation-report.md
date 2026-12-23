# Bevy v2 验证报告与 Go / No-Go 结论

- 关联 issue：#71（[Bevy v2][Design + PoC TODO]）
- 分支：`v2/bevy-poc`（验证分支，`main` 未改动）
- 设计文档：[bevy-v2.md](bevy-v2.md)
- Phase 0 报告：[bevy-v2-phase0.md](bevy-v2-phase0.md)
- Clean-slate 重新分层复评：[bevy-v2-native-rearchitecture.md](bevy-v2-native-rearchitecture.md)
- 共享 ComputeTaskPool 竞争验证：[bevy-v2-pool-contention.md](bevy-v2-pool-contention.md)
- v1 生产会话池竞争对照：[v1-pool-contention.md](v1-pool-contention.md)
- 真实 `craft-app` GUI 负载基线：[craft-app-gui-validation.md](craft-app-gui-validation.md)
- 生产 AcquireGrid 内核接入验证：[v2-production-acquire-validation.md](v2-production-acquire-validation.md)
- 生产 Combat 武器档案接入验证：[v2-production-combat-validation.md](v2-production-combat-validation.md)
- 生产 SepGrid 碰撞/动量接入验证：[v2-production-separation-validation.md](v2-production-separation-validation.md)
- 真实 craft-app GUI v2 SimBackend 接入验证：[v2-gui-backend-validation.md](v2-gui-backend-validation.md)
- v2 生产玩法全链路验证（prod-full）：[v2-production-full-validation.md](v2-production-full-validation.md)
- 共享纯 Rust 模拟内核 crate：[shared-sim-kernel-crate.md](shared-sim-kernel-crate.md)
- 共享模拟 API 契约 crate：[craft-sim-api-crate.md](craft-sim-api-crate.md)
- GUI v2 快照桥优化（地形高度缓存）：[v2-gui-bridge-optimization.md](v2-gui-bridge-optimization.md)
- v1/v2 同场景差分对照 harness：[v2-differential-harness.md](v2-differential-harness.md)
- Go/No-Go 最终决策记录：[v2-go-no-go-decision.md](v2-go-no-go-decision.md)
- 主线后续 issue 草稿：[v2-mainline-followups.md](v2-mainline-followups.md)
- 验证日期：2026-12-23（并行架构复评补测同日；2026-12-24 Windows 复测通过并冻结决策）
- 验证环境：macOS / Apple M4（10 核）/ 16 GB，rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`
- **阶段结论：全量 Bevy v2 重写暂不启动（No-Go 保留）；但原“Bevy 并行没有发挥/不可行”的推断已撤回。** 并行优先的「ECS 编排 + 纯 Rust 确定性内核」混合架构已完成机制验证，可作为未来应对新单位/能力扩展的候选路线，下一步需以生产内核同功能集接入后再做 Go/No-Go。

## 1. 结论摘要

| 评估项 | 结果 | 判断 |
| --- | --- | --- |
| 模块化依赖边界 | 无头 PoC 仅依赖 `bevy_app`/`bevy_ecs`/`bevy_tasks` 等模块化 crate，无 `bevy_render`/winit/asset/audio；唯一依赖包 v2 95 个 / v1 `craft-tools` 29 个（引入 `craft-sim` 生产武器/伤害定义桥接后 88→95；初版口径 106/36） | 边界可行，但依赖/编译成本更高（约 3x） |
| 插件 / 组件 / 固定 tick 调度 | 自定义 `SimTick`、显式 `SimSet` 链、ambiguity detection=Error、`core/registry/scenario/movement/separation/snapshot` 插件全部可运行 | ✅ 机制验证通过 |
| SubApp / 显式提取 | 显式 `update_sub_app_by_label` 主→子 extract/update 顺序测试通过；确认 `SubApps::update` 使用 HashMap 遍历，不应用作确定性模拟隐式驱动 | ✅ 边界清晰 |
| 确定性（重复 + 线程扩展） | 真实 `alpha_10k/100k/300k` 场景重复运行哈希一致；1/2/4/8 worker 及 `MultiThreadedExecutor` 哈希一致；PoC 哈希与 v1 不具可比性（内核/阶段不同） | ✅ 线程数无关验证通过；未达到 v1 全阶段哈希对齐 |
| 并行架构（补测） | 初始 PoC 为单线程、未初始化 TaskPool；补测启用 `multi_threaded`、`Query::par_iter_mut`（movement）与 `ComputeTaskPool::scope` 固定 4 逻辑分片（separation）：100k tick avg 3.899→2.170 ms（**-44.3%**），300k 11.233→6.290 ms（**-44.0%**），movement **3.56x/3.99x**、separation **2.12x/2.09x**；纯 `MultiThreadedExecutor` 对阶段链无额外收益 | ✅ 证明机制可行；但需显式并行契约，非 ECS 自动获得 |
| Clean-slate 重新分层 + 组件缓存 | 独立探针（合成能力负载）把独立能力拆成访问集不相交 system：阶段内并行仍贡献约 -44%～-52% tick；叠加 system 级并行再降约 **5%～9%**（轻能力）/可达 **10%～12%**（重位置读能力 + dataflow 意图层，但语义/写回成本需权衡）；同逻辑下能力组件 SparseSet→Table 因 archetype 碎片导致 100k/300k tick **+84%/+92%**、separation **+142%/+166%** | ✅ 缓存布局/分层价值明确；⚠️ system 级并行受共享组件/关键路径限制，不是无限扩展 |
| 生产内核接入（Acquire） | 将生产 `AcquireGrid` 算法移植进 clean-slate v2 的 Acquire 阶段，并以错峰 64 tick 目标刷新 + 攻击意图 + 确定性 `resolve_combat` 写回 `NtHealth`：Direct/Dataflow × 单/多 executor × workers 哈希一致（100k `0x652495e72cf1675b`/1.616M events、300k `0xdb4ff8f336cf1c85`/4.709M）；`--acquire off` 旧哈希不变；100k/300k Dataflow multi tick 3.216/10.085ms 比 Direct single -7.7%/-10.0%、比 Direct multi -1.6%/-3.1% | ✅ 生产内核迁移到 v2 路径的首次闭环；⚠️ 仍缺 movement/分离/Combat/Projectile/Fire 生产对照 |
| 生产内核接入（Combat 武器档案 + windup） | `--combat-prod on` 使用生产 `UnitKind::active_weapon` 射程/伤害/间隔、`vision_range`、`effective_damage` 护甲/克制、冷却与近战 `AttackPhase::Windup`：Direct/Dataflow × single/multi 哈希一致（100k `0x4d2662a77bb3ee77`/28 events、300k `0x5e5a60c9188339f4`/91）；旧 `--acquire on`/off 哈希不变；100k/300k Dataflow multi 2.510/7.543ms 比 Direct single -10.6%/-13.4%、比 Direct multi -2.9%/-4.3% | ✅ 生产武器档案/伤害/冷却/近战前摇接入；⚠️ 仍缺 LOS/弹丸/死亡移除/完整战斗 |
| 生产内核接入（SepGrid 碰撞/动量） | 移植生产 SepGrid 网格/邻格/配对冲量/质量加权位移/伤害/地形合法移动核心到 `--sep-prod on`（NtMotion 动量/失调/击退/冲撞消耗；固定 4 分片）：Direct/Dataflow × single/multi 哈希与 affected events 一致（100k `0xf7a7ca47c3b4e15d`/1.625M、300k `0xc1f85ee2bd1f7292`/2.882M；与 combat 组合 100k `0x0a0ac51be309a7cd`/28 命中、300k `0x44def48a840d4812`/91 命中）；经列切片收集 + 活跃集合 apply 优化后 300k separation 7.75→5.85ms（接近 v1 生产 5.64ms）、tick 11.86→9.92ms；组合模式 100k 3.240ms/300k 11.697ms Direct single，Dataflow multi 2.909/10.582ms（-10.2%/-9.5%），哈希/事件逐位一致 | ✅ 生产分离物理内核接入并优化；⚠️ 仍缺死亡/士气/技能/事件 |
| 生产玩法全链路接入（prod-full） | `--prod-full on` 接入真实 VoxelWorld terrain/NavGrid、LOS/高抛豁免、生产 steering+flow 预取、Squad 士气/溃逃/重整/共享目标、RoseKnight 旋转/重斩、HorseArcher 切武器/风筝、弹丸弹道/散布/连续子步/地形/单位命中、LongArrow 速度系数、Cannon 溅射+小队震慑、FirePot 火场/灼烧、死亡/事件；15 tests passed（含 SparseSet 能力组件 marker 校验），6 配置跨模式/worker/pool 哈希一致，5 个生产场景 event 覆盖；旧模式哈希逐位不变；能力组件方向落地 + 小队 13 tick 共享目标刷新优化后 固定分片 store digest 后 100k prod-full 9.0ms、300k 28.5ms（哈希 0xe50df748bcc8da31 / 0x5106cab0811be4a6）；GUI full 100k 最新 `sim_ms` avg/p95 14.83/15.42ms（60fps 预算内），300k 上一版 p95 101.1ms 超预算；尚未与 v1 字段级哈希对齐 | ✅ 功能类别补齐 + 能力组件/Squad 目标优化；⚠️ 性能/v1 逐字段等价未达 |
| 共享内核抽取（craft-sim-kernel） | 新增纯 Rust `craft-sim-kernel`（1,647 行，仅 craft-core+serde）：UnitKind/UNIT_DEFS/属性/克制/武器档案/GroupRole/ProjectileKind/弹道纯数学/ROSE 常量；`craft-sim` re-export 保持 API 兼容，`craft-sim-bevy` 直接依赖 kernel 定义/弹道；kernel 9 tests、craft-sim 31+80 tests、craft-sim-bevy 15 tests；prod-full 与旧模式哈希不变 | ✅ 内核单一事实源/依赖收敛；⚠️ 快照/事件契约仍暂借 craft-sim，下一步拆 craft-sim-api |
| 共享 API 契约 crate（craft-sim-api） | 新增纯 Rust `craft-sim-api`（177 行，仅 craft-core+craft-sim-kernel）：SimSnapshot/ProjectileSnapshot/FirePatchSnapshot/SimEvent/SimConfig/TeamStats/SimSlotCounts/UnitState；`craft-sim` re-export 保持 API 兼容；`craft-sim-bevy` 已移除 `craft-sim` 依赖，只依赖 kernel+api-voxel/spatial/Bevy；kernel 9 tests、sim 31+80、bevy 15 tests、craft-app check；prod-full/旧模式哈希不变 | ✅ v2 与 v1 world 完全解耦（仅依赖共享内核/API/纯 Rust 工具 crate） |
| 真实 GUI 接入 v2 SimBackend | `CRAFT_V2_BACKEND=1` 在真实 `craft-app` 窗口/渲染管线/`CRAFT_PERF_LOG` 下运行 clean-slate v2（Direct+Dedicated+Acquire/Combat/SepProd，`snapshot_native_sim`→既有 SnapshotProjector→渲染；地形高度由 v1 VoxelWorld 采样）；100k w4 `sim_ms` avg/p95 7.33/7.82ms（v1 7.26/8.11ms，p95 -3.6%）；300k w4 20.03/21.24ms（v1 17.88/19.13ms，p95 +11.0%）；w2 更慢（8.59/24.55ms）；60fps、pack_ms 2.35～3.19ms；截图复测正常（v2 100k 2468×1316/6.0MB/2707 色，蓝红阵列+地形+HUD 可见；v1 100k 与 v2 300k 同轮均正常） | ✅ GUI v2 路径贯通；⚠️ 功能未等价/300k 桥开销待优化 |
| GUI 共享池竞争 + 全私有池（补测） | 模拟 worker 与渲染类 4×1M burn 任务共用全局 `ComputeTaskPool`：100k `shared-multi` tick avg 2.140→4.585 ms（+114.3%）、p95 2.361→6.271 ms（**+165.6%**）；300k 6.267→10.004 ms（+59.6%）、p95 6.597→12.005 ms（**+82.0%**）；全私有池用 `Query::contiguous_iter_mut()` 直接对 Table 列切片原地计算（无缓冲复制）：4-worker 无竞争与共享持平/略快（100k 2.094 vs 2.140，300k 6.317 vs 6.267），竞争下仍因 4+4 线程过订阅；**2-worker 私有池竞争 p95 仅 +9.3%/+3.3%**，强竞争下 100k p95 3.300 vs 6.271（-47.4%）、300k 9.226 vs 12.005（-23.1%），代价无竞争慢 32%～37%；所有哈希不变 | ✅ 风险量化；私有 contiguous 路径恢复吞吐且可按 worker 预算隔离；另用真实 v1 `GameSession` 对照：轻帧 100k p95 +3.3%（私有 Rayon StagePool 隔离全局队列），但重帧/连续拥塞 p95 **+55.5%/+35.9%**（sim_workers=4；=2 时 +42.8%/+27.5%），300k 重帧 +9.1%；全部哈希不变 | ✅ 隔离≠CPU 预算免疫；v1/v2 都需 worker 预算/帧限流；真实 `craft-app` GUI（60fps、pack ~2.2～3.1ms）验证 v1 SimWorker 4 worker：100k sim p95 7.70ms、300k 19.76ms，2/1 worker 更慢且无尾延迟优势；300k worker 已占 tick 周期 ~58%～63% | ✅ 真实 GUI 基线完成；⚠️ 未来扩展余量有限 |
| 性能（同功能集，200 tick 中位） | 原单线程 PoC 100k 3.799 ms，慢于完整 v1 3.202 ms；并行 PoC 100k 2.170 ms / 300k 6.290 ms，但仍缺 Acquire/Combat/Projectile/Fire、生产 steering/分离与快照优化，不能与 v1 完整模拟等价 | ❌ 仍未证明全量迁移的同功能集收益 |
| 扩展性 | `Flying`/`Firearm` 组件骨架 + `FlightPlugin`/`FirearmPlugin` 单测验证：系统只作用于带能力组件的实体，无需扩展 `UnitKind` 分支；新能力能否并行取决于组件/资源访问是否无冲突 | ✅ 组件化/插件方向明确；并行扩展契约待接入真实能力阶段 |
| 迁移成本 / 风险 | v1 `craft-sim` 14,582 行 + `craft-app/game` 15,040 行；v2 PoC 约 9,179 行（含约 7.2k 行 clean-slate/池竞争/生产全链路探针含 native_full 2,918 行）+ v1 池竞争探针约 319 行；功能类别已补齐至 prod-full，但剩余 Squad 阵型/战斗群 AI/动态流场/地形破坏、v1 字段级哈希对齐及性能优化 | ❌ 全量迁移风险高 |

**决定（并行复评后修订）**：

1. **暂不启动全量 Bevy v2 重写**：未达到 issue #71 的“性能不退化 + 完整行为对齐 + 迁移成本可接受”门槛；但此前用于否定的“v2 单线程 PoC 性能不如 v1”不能用于否定 Bevy 并行架构本身；
2. 保留当前 `main` 的确定性纯 Rust 模拟核心作为权威实现与性能基线；
3. **选择性借鉴 v2/clean-slate 已验证的局部模式**（组件化能力/蓝图、SparseSet 稀有能力 + 稳定热 archetype、插件边界、显式访问集/并行优先契约、意图 resolver、SimId 稠密索引/快照桥边界），优先服务未来飞行单位/火枪手扩展；
4. `v2/bevy-poc` 分支保留为研究与实验分支，并按本文 §5/§5.1 的并行契约继续验证：先复用生产内核并实现同功能集/字段级对照，再评估是否升级为增量或全量迁移。

## 2. PoC 范围与未覆盖项

本分支实现的垂直切片：

- `crates/craft-sim-bevy`：模块化 `bevy_app`+`bevy_ecs`，组件/资源/插件/Schedule 骨架；
- 纯数据 `scene.rs`：直接解析场景 RON（不依赖 v1 `craft-game`/`craft-sim`）；
- 真实 `alpha_10k`/`alpha_100k`/`alpha_300k` 部署规模与布阵（10k/100k/300k 单位，对应 256×256 / 512×512 / 1536×512 地图）；
- 共享 `craft-nav::FlowField` 采样移动（简化 steering）；链式网格简化位移分离内核；按 SimId 排序快照与 FNV 哈希；
- 扩展组件/插件示例：`Flying`/`Firearm` + `FlightPlugin`/`FirearmPlugin`；
- headless runner `craft-v2-poc` 输出接近 `craft-tools` 字段规范的 JSON（tick_ms、stage_ms、rss_kb、state_hash 等）。

尚未覆盖（因此性能数字只能作方向性参考，不能作为生产等价结论）：

- v1 的完整 Squad/Formation/Hierarchy AI/流场预取缓存/精确 steering；生产 AcquireGrid 已在 `--acquire on` 模式接入（§3.9），但缺生产 squad 目标刷新/避让等；
- 生产 SepGrid 稀疏分片累积/冲量碰撞/伤害；当前 v2 为固定 4 逻辑分片的简化位移分离（1/2/4/8 worker 确定一致），仍缺生产内核；
- Combat、Projectile、Fire、TerrainSync、事件系统；
- 真实体素地形/导航生成、回放、胜负规则、GUI 渲染桥与测试迁移；
- 生产级哈希逐位对齐（v2 快照字段/顺序与 v1 不同）；
- 快照阶段并行化：当前仍为串行查询收集 + 排序 + 哈希；naive `par_iter` 收集会使顺序打乱并放大排序耗时（详见 §3.4 负结果）；
- GUI 渲染主 App 与模拟 worker 共用进程级 `ComputeTaskPool` 时的线程预算/竞争 p95 验证。

## 3. 测量结果

### 3.1 依赖与工程边界

| 指标 | v1 `craft-tools` | v2 `craft-sim-bevy` PoC |
| --- | ---: | ---: |
| 唯一依赖包（`cargo tree -e normal --prefix none --format '{p}'` 去重；初版口径 36/106；接入生产 Combat 前 88） | 29 | 95 |
| Bevy 相关包（同上口径；初版 18） | 0（工具不依赖 Bevy） | 12（仅 ECS/App/Tasks/Reflect/Platform/Macro 等） |
| `bevy_render` / `bevy_winit` / `bevy_asset` / `bevy_audio` / `wgpu` / `winit` | 无 | 无（验证通过） |
| 源码行数（本原型 / v1 对照） | `craft-sim` 14,582；`craft-app`+`craft-game` 15,040 | v2 **9,179**（垂直切片 1,518 + clean-slate/池竞争/生产全链路探针约 7.2k（含 `native_full.rs` 3,019 行））+ v1 对照探针约 319 行 |

- 验证命令结果：`cargo check --offline --workspace --all-targets` 通过；`cargo test --offline -p craft-sim-bevy` 10 passed（含 1/2/4/8 worker、MultiThreadedExecutor、native Direct/Dataflow、dedicated/shared pool 与生产 Acquire/Combat 模式哈希一致测试）；`cargo clippy --offline -p craft-sim-bevy --all-targets -- -D warnings` 无告警；`--features native-cap-table` check 通过；
- 依赖边界目标“工具不编译渲染栈”可实现，但即使仅 ECS/App/Tasks，无头 PoC 依赖规模约为 v1 工具的 3.0 倍（初版口径约 2.9 倍）；并行补测新增直接依赖 `bevy_tasks`（原先已经间接存在）并启用 `multi_threaded` feature，未引入 render/winit/asset/audio。

### 3.2 初始验证的真实 alpha 场景对比（单线程基线，200 tick，3 次中位）

> 本节保留初次验证的历史数据，用于说明“单线程 PoC 不能代表 Bevy 并行架构”；补测结果见 §3.4。

v1 = 当前 `main@2b1f693` 的 `craft-tools` 完整模拟（包含全部阶段、生产内核、并行调度）；
v2 = 本分支初次 `craft-v2-poc` 单线程简化垂直切片（无 Acquire/Combat/Projectile/Fire，简化移动/分离）。

| 场景 | 指标 | v1 完整模拟 | v2 PoC（简化切片） | v2/v1 比例 |
| --- | --- | ---: | ---: | ---: |
| `alpha_10k` | tick avg | 0.678 ms | 0.483 ms | 71.2% |
| `alpha_10k` | tick p95 / p99 | 0.757 / 0.783 ms | 0.614 / 0.645 ms | 81.1% / 82.4% |
| `alpha_10k` | RSS | ~31 MB | ~13 MB | — |
| `alpha_100k` | tick avg | **3.202 ms** | **3.799 ms** | **118.6%** |
| `alpha_100k` | tick p95 / p99 | 3.799 / 3.927 ms | 4.174 / 4.219 ms | 109.9% / 107.4% |
| `alpha_100k` | RSS | ~196 MB | ~51 MB | — |
| `alpha_300k` | tick avg | **12.249 ms** | **10.780 ms** | **88.0%** |
| `alpha_300k` | tick p95 / p99 | 14.004 / 14.621 ms | 11.372 / 11.470 ms | 81.2% / 78.4% |
| `alpha_300k` | RSS | ~565 MB | ~137 MB | — |

v2 分阶段（100k / 300k）：movement `0.588 / 1.729 ms`、separation `2.350 / 6.558 ms`、snapshot `0.860 / 2.505 ms`；对应 v1：movement `1.019 / 3.476 ms`、separation `1.225 / 5.600 ms`、snapshot `0.379 / 1.193 ms`。

解读：

- 100k 下 v2 PoC 即使**缺失绝大多数玩法阶段**，仍比完整 v1 慢约 18.6%；其中简化分离（单线程/naive 应用）与每 tick 查询收集+排序快照分别明显慢于 v1 的生产优化实现；
- 300k 下 v2 PoC 总耗时较低主要来自未实现 Acquire/Combat/Projectile/Fire 以及更简单的移动逻辑，不能据此认为 ECS 自动更快；
- RSS 较低同样受未实现流场缓存/生产网格/战斗系统影响，不是等价对比；
- 结论符合 issue #71 的先验判断：**ECS 列式存储与调度有架构价值，但不会自动带来性能优势；性能仍取决于专用算法内核和确定性并行设计。**

### 3.3 确定性与扩展验证

- 并行补测后的 v2 PoC，`alpha_10k/100k/300k` 在 1/2/4/8 worker 与 `--executor multi` 下各 3 次运行 `state_hash` 全部一致（10k `0xf1a1d02a0d69745e`、100k `0x16261a4ba2800054`、300k `0x64f41cbb3fb99b51`）；
- 说明：本轮为并行确定性分片把 separation 切换为固定 4 逻辑分片（与 v1 `SEP_DETERMINISTIC_SHARDS` 同思路），浮点累加分组与初始单分片 PoC 不同，因此 PoC 哈希相对初版报告（`0x71a71e...` 等）发生变化；这是 PoC 口径调整，不是 v1 哈希变化，v2 哈希仍不能与 v1 直接比较；
- `fixed_tick_poc_is_deterministic_on_repeat`、`subapp_explicit_update_extracts_main_to_sub_in_order`、`capability_plugins_only_affect_entities_with_components`、`parallel_workers_and_executor_match_single_worker_hash`、`direct_and_dataflow_match_across_executors_and_workers`、`dedicated_pool_matches_shared_hash` 单测全部通过（10 passed）；
- `Flying`/`Firearm` 能力组件与对应插件仅通过 Query 过滤生效，验证了未来飞行/火枪手扩展无需修改核心兵种分支的方向；其系统级并行收益需在后续真实能力阶段中进一步测量。

### 3.4 并行架构复评实测（2026-12-23 补测）

**初始 PoC 确实没有利用 Bevy 并行机制**：此前 `craft-sim-bevy` 未启用 `bevy_ecs/bevy_tasks` 的 `multi_threaded` feature，未初始化 `ComputeTaskPool`，Schedule 仅用单线程 executor，movement/separation 都是串行查询循环。因此用初版 3.8/10.8 ms 的 PoC 得出“Bevy 并行无优势”是不充分的。

本次补测在 `v2/bevy-poc` 上做的最小并行改造：

- 启用 `bevy_ecs`/`bevy_tasks` 的 `multi_threaded`；CLI 新增 `--workers N`（`ComputeTaskPool` 线程数）与 `--executor multi`；
- movement：独立逐单位的 `Query::par_iter_mut()`，不改变每实体更新公式；
- separation：保持网格构建/写回骨架，将累积按**固定 4 逻辑分片**切分，使用 `ComputeTaskPool::scope` 并行执行分片，最后按固定分片顺序合并；逻辑分片数与 worker 数无关，因此 1/2/4/8 worker 算术顺序一致；
- snapshot：仍保持串行查询收集 + 排序 + FNV 哈希（用于观察 Amdahl 瓶颈，见下方负结果）。

环境同 §1；200 tick、每配置 3 次取中位；数据为本机 macOS 结果：

| 场景 | workers | tick avg (ms) | tick p95 (ms) | movement avg (ms) | separation avg (ms) | snapshot avg (ms) | state_hash |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `alpha_10k` | 1 | 0.475 | 0.628 | 0.072 | 0.317 | 0.086 | `0xf1a1d02a0d69745e` |
| `alpha_10k` | 4 | **0.288** | **0.330** | 0.040 | 0.163 | 0.084 | 同左 |
| `alpha_100k` | 1 | 3.899 | 4.332 | 0.633 | 2.408 | 0.856 | `0x16261a4ba2800054` |
| `alpha_100k` | 2 | 2.645 | 2.875 | 0.293 | 1.506 | 0.842 | 同左 |
| `alpha_100k` | **4** | **2.170** | **2.335** | **0.178** | **1.137** | 0.854 | 同左 |
| `alpha_100k` | 8 | 2.152 | 2.321 | 0.166 | 1.125 | 0.857 | 同左 |
| `alpha_300k` | 1 | 11.233 | 11.799 | 1.869 | 6.781 | 2.585 | `0x64f41cbb3fb99b51` |
| `alpha_300k` | 2 | 7.832 | 8.136 | 0.849 | 4.402 | 2.581 | 同左 |
| `alpha_300k` | **4** | **6.290** | **6.496** | **0.468** | **3.240** | 2.579 | 同左 |
| `alpha_300k` | 8 | 6.244 | 6.490 | 0.414 | 3.252 | 2.584 | 同左 |

- 4 worker 相对 1 worker：100k tick avg **-44.3%**（1.80x）、p95 **-46.1%**；300k tick avg **-44.0%**（1.79x）、p95 **-44.9%**；10k tick avg **-39.4%**。
- 分阶段：100k movement `.633→.178 ms`（3.56x）、separation `2.408→1.137 ms`（2.12x）；300k movement `1.869→.468 ms`（3.99x）、separation `6.781→3.240 ms`（2.09x）；snapshot 基本不变（串行，100k `.854 ms`、300k `2.579 ms`）。
- 8 worker 相对 4 worker 几乎无额外收益：separation 固定 4 逻辑分片（上限 4 路），movement 已受益但占比小，且剩余串行部分占主导；RSS 基本持平（100k ~54 MB、300k ~147 MB）。
- 额外 `--workers 4 --executor multi`（`MultiThreadedExecutor`）：100k tick avg `2.159 ms`、300k `6.342 ms`，与显式单线程 executor 的 `2.170 / 6.290 ms` 持平（噪声），哈希一致。原因：当前 `SimSet` 阶段链严格串行且系统都写共享资源/组件，没有系统级并行空间。注意：启用 `bevy_ecs` `multi_threaded` 后其默认 executor 会变成 `MultiThreadedExecutor`；本次已显式设置 `SingleThreadedExecutor`，此前 CLI 的“single-threaded”标签名义与实际不符但阶段链结果不变。
- 同机同轮 v1 完整模拟（`craft-tools`，200 tick 3 次中位）：10k `0.687 ms`、100k `3.185 ms`、300k `12.209 ms`；100k/300k stage 中 Acquire/Combat/Projectile/AI 等缺失阶段约 `.93 / 3.03 ms`，且 v2 movement/separation 仍是简化逻辑，因此**不能**据 `2.170 / 6.290` 宣称 v2 已快于等价完整 v1（clean-slate 探针的 `2.003 / 5.884` 是另一套合成能力负载，见 §3.5）。

**并行快照负结果（重要架构约束）**：

- 尝试用 `Query::par_iter()` + 每 worker `Parallel<Vec<SimSnapshotLite>>` 并行收集快照（复用缓冲避免每 tick 扩容）：300k 的收集阶段 `0.390→0.373 ms`，但随后 `sort_unstable_by_key(SimId)` 从 **0.097 ms 暴涨到 4.8 ms**，snapshot 总计 `2.42→7.1 ms`，整体 tick 反而变慢；已回退该实现。
- 原因：串行查询顺序与实体/SimId 顺序接近，排序近乎线性；并行收集按任务块输出会打乱顺序，排序失去近有序快速路径。这说明**并行查询的输出顺序不保证与 SimId 一致**；正确方案应维护按 SimId 排序的稠密索引/固定有序分块，再按块收集并顺序拼接（或由生产快照桥直接读稳定 SoA），同时解决 FNV 串行哈希瓶颈（当前 300k 哈希耗时约 1.9 ms）。

**并行复评结论**：

- 初版 No-Go 中“v2 没有利用 Bevy 并行优势”的批评成立：接入 TaskPool 后，隐式最大的两个热点阶段获得约 3.1x/2.1x 单阶段加速，总 tick 下降约 44%，且固定逻辑分片保持字节级确定性；
- 但 Bevy 的收益不是由 `MultiThreadedExecutor` 自动产生，而是来自**阶段内数据并行**（`Query::par_iter_mut`/`ComputeTaskPool::scope`）+ 稳定的确定性归约契约；阶段链、共享可变资源与串行快照会成为 Amdahl 上限（当前 parallel 100k 中 snapshot 约 38%、300k 约 40%）；
- 因此后续 v2 设计（以及回流 v1 的局部设计）必须以“并行优先契约”为前提，而不是仅靠组件化外观；详见 §5/§5.1。

### 3.5 Clean-slate 重新分层与组件缓存探针

为回答“如果完全抛弃现有实现/架构，是否能让原本串行操作在 system 之间并行、组件缓存是否有利”，新增独立探针 `src/native.rs` + `craft-v2-native`，详见 [bevy-v2-native-rearchitecture.md](bevy-v2-native-rearchitecture.md)。探针使用独立组件/调度/数据流（能力组件按 20%/14%/9% 比例合成注入，**不是现有场景等价玩法**），所有模式哈希一致：

| 场景 / 合成负载 | serial | 仅阶段内并行 `intra` | Direct + system 级 `direct+sys` | Dataflow + system 级 `data+sys` |
| --- | ---: | ---: | ---: | ---: |
| alpha_10k / `aim_work=1` | 0.529 ms | 0.297 | **0.278** | 0.285 |
| alpha_100k / `aim_work=1` | 4.396 ms | 2.112 | **2.003** | 2.057 |
| alpha_300k / `aim_work=1` | 13.125 ms | 6.442 | **5.884** | 6.043 |
| alpha_10k / `aim_work=16` | 0.567 ms | 0.344 | 0.324 | **0.309** |
| alpha_100k / `aim_work=16` | 4.809 ms | 2.565 | 2.385 | **2.287** |
| alpha_300k / `aim_work=16` | 14.634 ms | 8.128 | 7.367 | **7.173** |

- 阶段内并行仍是最大来源（相对 serial 降约 44%～52%）；重新按访问集拆分独立能力 system 后，`MultiThreadedExecutor` 可再带来约 5%～9%（轻能力）乃至 10%～12%（重位置读能力 + dataflow 意图层）的 tick 降低，parallelism ratio 约 1.1～1.28；
- 轻能力时 Dataflow 的 `MoveDelta` 写回 + integrate 遍历成本超过收益（`data+sys` 比 `direct+sys` 慢约 2.7%）；只有依赖共享 `Pose` 的读侧能力足够重（`aim_work=16`）时才翻盘（100k -4.1%、300k -2.6% 相对 direct+sys），且其语义变为“基于 tick 起始位置评估，再统一 resolver/整合”，不是无代价等价转换；
- system 级并行只对访问集不相交（不同组件/资源写）的 system 有效；movement/separation 同写 `Pose` 的因果阶段仍必须靠阶段内固定分片/`par_iter`，`With/Without` 实体过滤不会让同组件写查询并行。executor 的 system 任务与 system 内并行共用 `ComputeTaskPool`，嵌套并发使单项 wall time 膨胀，8 worker 无稳定收益；
- **组件缓存/archetype 实验**（相同逻辑/相同哈希，只把 4 个能力组件从 SparseSet 改为 Table）：

| 场景 | 口径 | tick avg | movement avg | separation avg | RSS | 相对 SparseSet |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| alpha_10k | SparseSet mix → Table mix | 0.298 → 0.418 ms | 0.045 → 0.056 | 0.163 → 0.277 | 15,552 → 16,368 KB | tick **+40.3%** |
| alpha_100k | SparseSet mix → Table mix | 2.129 → 3.915 ms | 0.227 → 0.397 | 1.193 → 2.890 | 61,136 → 65,856 KB | tick **+83.9%**，sep **+142.2%** |
| alpha_300k | SparseSet mix → Table mix | 6.432 → 12.347 ms | 0.632 → 1.160 | 3.476 → 9.256 | 165,344 → 176,464 KB | tick **+91.9%**，sep **+166.3%** |

- 结论：Bevy 的列式缓存友好只有在“热组件保持稳定紧凑 archetype、稀有/能力组件 SparseSet 或独立侧表、避免 tick 内频繁 add/remove Table 组件”时才兑现；随意把能力作为普通 Table 组件附加在子集上会造成严重 archetype 碎片，性能可接近腰斩；
- 探针同时验证了稳定 `SimId` 升序稠密 Entity 索引 + 固定分块并行 record hash 可显著降低快照成本（100k 约 1.66→0.42 ms 并行路径；300k 串行 3.55 ms / 并行 1.25 ms），但探针快照哈希字段/工作量与 v2 PoC 不同，不能混比；
- 完整探针设计、线程数、嵌套池、负结果与复现命令见 [bevy-v2-native-rearchitecture.md](bevy-v2-native-rearchitecture.md)。

### 3.6 GUI/渲染共享 ComputeTaskPool 竞争验证与全私有 contiguous 池

新增 `craft-v2-pool-probe`（模拟 worker 线程运行 native App，主线程持续向同一进程级 `ComputeTaskPool` 提交 4×1M burn 任务；200 tick，3 次中位；详见 [bevy-v2-pool-contention.md](bevy-v2-pool-contention.md)）。当前 `--pool dedicated`（Direct）为全私有路径：`SingleThreadedExecutor` + 私有 `TaskPool`；movement 使用 `Query<(&mut NtPose,&NtOrder,&NtMoveStats)>::contiguous_iter_mut()` 获取 Bevy Table 列切片（`ContiguousMut<NtPose>` + `&[NtOrder]` + `&[NtMoveStats]`），固定 4 分片在私有池中原地更新；separation/snapshot 同私有池；能力系统在模拟线程串行。

| 场景/配置 | 无竞争 tick avg / p95 | 竞争 tick avg / p95 | 变化 | state_hash |
| --- | --- | --- | --- | --- |
| alpha_100k `shared-multi w4` | 2.140 / 2.361 ms | **4.585 / 6.271 ms** | **+114.3% / +165.6%** | 一致 `0x04e7dffd1d5752b0` |
| alpha_100k `dedicated-contig w4` | 2.094 / 2.270 ms | 3.915 / 4.230 ms | +87.0% / +86.3% | 一致 |
| alpha_100k `dedicated-contig w3` | 2.079 / 2.245 ms | 3.916 / 4.190 ms | +88.4% / +86.6% | 一致 |
| alpha_100k `dedicated-contig w2` | 2.830 / 3.020 ms | **3.001 / 3.300 ms** | **+6.0% / +9.3%** | 一致 |
| alpha_100k `aim_work=16` `shared-multi` | 2.538 / 2.763 ms | 4.742 / 6.041 ms | +86.8% / +118.6% | 一致 `0x10a444ec2004589f` |
| alpha_100k `aim_work=16` `dedicated-contig w2` | 3.242 / 3.473 ms | **3.473 / 3.766 ms** | **+7.1% / +8.4%** | 一致 |
| alpha_100k `serial-isolated`（不用任何池） | 4.489 / 4.881 ms | 4.622 / 5.046 ms | +3.0% / +3.4% | 一致 |
| alpha_300k `shared-multi w4` | 6.267 / 6.597 ms | **10.004 / 12.005 ms** | **+59.6% / +82.0%** | 一致 `0x7ee11c38aaae99fd` |
| alpha_300k `dedicated-contig w4` | 6.317 / 6.562 ms | 8.820 / 9.875 ms | +39.7% / +50.5% | 一致 |
| alpha_300k `dedicated-contig w3` | 6.303 / 6.601 ms | 8.744 / 9.782 ms | +38.7% / +48.2% | 一致 |
| alpha_300k `dedicated-contig w2` | 8.580 / 8.933 ms | **8.792 / 9.226 ms** | **+2.5% / +3.3%** | 一致 |
| alpha_300k `serial-isolated` | 13.378 / 13.891 ms | 13.722 / 14.284 ms | +2.6% / +2.8% | 一致 |

- 共享池竞争 100k p95 +165.6%、300k +82.0%；并发 `render_tasks=1/2/4` 时 100k p95 为 `2.685/3.883/6.320ms`，pool workers 4→8 为 `2.623/3.495/4.442ms`（缓解不消除）；需要显式线程预算/限制渲染并发；
- 历史中间版（commit `dfb5c20`）仅本地 sep/snapshot 池仍 p95 +73.6%；随后用 prepare→buffer→apply 全私有缓冲虽隔离竞争（w2 +7.8%），但 300k movement 缓冲往返 2.49ms（共享 0.65ms），无竞争慢 59%～64%；
- 当前 `Query::contiguous_iter_mut()` 直接列切片原地写消除了复制开销：私有 w4 无竞争 100k 2.094ms / 300k 6.317ms，已与共享 2.140/6.267ms 持平（100k movement 0.173 vs 0.271ms，300k 0.465 vs 0.613ms），并保留 Bevy Table 列式缓存；**hot 组件保持 Table、稀有组件 SparseSet** 是 contiguous 单/少表路径的前提；
- worker 预算决定竞争稳定性：本机 4P 核 + 4 渲染任务下 w4/w3 私有池过订阅仍 +50%～87%；**w2 私有池几乎隔离（100k +6.0%/+9.3%，300k +2.5%/+3.3%）**，强竞争下 100k avg 3.001 vs 4.585（-34.5%）、p95 3.300 vs 6.271（-47.4%），300k avg 8.792 vs 10.004（-12.1%）、p95 9.226 vs 12.005（-23.1%）；代价是无竞争基线慢 32.2%（100k）/36.9%（300k）；
- 结论：**共享池在 GUI 并发下不可直接沿用；`contiguous_iter_mut` + 私有确定性池 + 合理 worker 预算既保留 Table 缓存局部性，又避免 `Query::par_iter*`/共享 `MultiThreadedExecutor` 的全局池排队。** 下一步：真实 GUI 渲染任务模式/占空比替代 burn 负载，并将生产 movement/separation/缺失阶段接入该私有 contiguous 路径做同功能集/语义/哈希对照。
- **60Hz 占空比帧负载补充**（`--load-mode frame --frame-ms 16.6667`；每帧向全局池提交 4 个 burn 任务，轻帧 `1M`约 busy 1.4～2.1ms/帧、duty 9%～13%，重帧 `4M`约 5.4～6.2ms/帧、duty 33%～37%；3 次中位、哈希一致）：
  - 100k 轻帧：共享 `shared-multi w4` 2.261/3.276ms（p95 +38.7%）；私有 contiguous w4 2.167/2.682；w2 2.799/3.062；串行 4.520/4.896；
  - 100k 重帧：共享 2.844/**7.371**ms（p95 +212%）；私有 w4 **2.554**/4.490；私有 w2 2.945/**3.347**；串行 4.526/5.001；
  - 300k 轻帧：共享 6.659/7.776（p95 +17.9%）；私有 w4 6.390/6.948；w2 8.626/8.889；串行 13.480/13.995；
  - 300k 重帧：共享 8.365/**11.730**；私有 w4 **7.356**/9.177；私有 w2 8.915/**9.368**；串行 13.456/14.118；
  - 结论：即使轻帧占空比 ~10%，共享池 p95 已 +39%（100k）；重帧尾部显著放大；w4 私有 contiguous 在帧负载下 avg/p95 均优于共享池（100k p95 -39%、300k -22%），w2 更接近隔离（相对自身无竞争 p95 +4.9%～+10.8%）但吞吐代价较大。帧任务仍是替代负载，真实 `craft-app` 主 App 渲染负载/占空比验证列入下一步。

### 3.7 v1 生产 `GameSession` 池竞争对照（新增 `craft-v1-pool-probe`）

为直接验证“当前 v1 私有 `StagePool` 在 GUI 并发下是否真的安全”，新增 `crates/craft-v1-pool-probe`（真实 `GameSession`/`SimWorld` + 同进程全局 `ComputeTaskPool` burn 任务；200 tick、3 次中位；详见 [v1-pool-contention.md](v1-pool-contention.md)）；所有负载哈希与正式 v1 基线一致（100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`）。

| 场景/配置 | 负载 | tick avg / p95 (ms) | 相对无竞争 avg / p95 |
| --- | --- | --- | --- |
| alpha_100k v1 `sim_workers=4` | off | 3.560 / 4.090 | — |
| alpha_100k v1 `sim_workers=4` | 连续 pool 1M | **4.633 / 5.560** | **+30.1% / +35.9%** |
| alpha_100k v1 `sim_workers=4` | 轻帧 1M | 3.588 / 4.225 | +0.8% / +3.3% |
| alpha_100k v1 `sim_workers=4` | 重帧 4M | **4.144 / 6.358** | +16.4% / **+55.5%** |
| alpha_100k v1 `sim_workers=2` | off | 4.233 / 4.853 | — |
| alpha_100k v1 `sim_workers=2` | 重帧 4M | 4.827 / 6.931 | +14.0% / +42.8% |
| alpha_300k v1 `sim_workers=4` | off | 13.275 / 15.202 | — |
| alpha_300k v1 `sim_workers=4` | 连续 pool 1M | 15.203 / 16.858 | +14.5% / +10.9% |
| alpha_300k v1 `sim_workers=4` | 重帧 4M | 14.609 / 16.589 | +10.0% / +9.1% |

- **轻帧下 v1 私有 Rayon `StagePool` 明显优于 v2 共享池**：100k p95 +3.3% vs v2 共享 +38.7%，证明私有池对“全局任务队列排队”的隔离真实有效；
- **但 v1 并非对 GPU/渲染重帧 CPU 争抢免疫**：100k 重帧/连续拥塞下 p95 +55.5%/+35.9%（movement +25%、separation +18%），`sim_workers=2` 仍 +42.8%；300k 重帧 +9.1%。原因是 v1 私有 Rayon worker 与 Bevy 渲染任务同样竞争 4 个 P 核，线程池隔离不等于线程预算/核心隔离；
- 结论：用户担忧的“v1 未来特性扩展导致性能退化”成立，且即使保持 v1 同步/私有池架构，也必须治理 GUI 线程预算、渲染帧限流/突发与核心隔离；v2 clean-slate contiguous 私有池同样要按 w2/w4 预算（v2 重帧 p95 相对自身 +98%（w4）/+10.8%（w2），绝对仍优于 shared；v1 需要同等级别的线程/渲染预算治理）；
- 下一步：将生产 v1 movement/separation/combat/projectile/fire 内核与 v2 contiguous 私有池路径做同功能集/语义/哈希对照，并在真实 `craft-app` 渲染 App 验证 worker 预算/帧限流。

### 3.8 真实 `craft-app` GUI 负载验证（v1 SimWorker 基线）

为替代纯合成 burn 模型，扩展 `CRAFT_PERF_LOG=1` 输出 `[perf-detail]`（worker `sim_ms` 与 frame time 的 p50/p95/p99；未设置环境变量时行为不变），并用 `CRAFT_SCREENSHOT` 自动运行真实 `craft-app` 窗口（1440×900、Metal、60fps、alpha_100k/300k）。详见 [craft-app-gui-validation.md](craft-app-gui-validation.md)：

| 场景 / SimWorker worker | 稳态 `sim_ms` avg / p95 中位 | p99 中位 | fps | pack_ms 中位 | frame p95 中位 |
| --- | --- | --- | ---: | ---: | ---: |
| alpha_100k / 4（默认） | **7.03 / 7.70 ms** | 7.95 | 60.0 | 2.57 | ~18.5 ms |
| alpha_100k / 2 | 7.80 / 8.42 ms | 8.50 | 60.0 | 2.22～2.41 | ~18.3 ms |
| alpha_100k / 1 | 9.47 / 9.90 ms | 10.12 | 60.0 | 2.03～2.24 | ~18.1 ms |
| alpha_300k / 4 | **18.17 / 19.76 ms** | 20.23 | 60.0 | 2.84 | ~19.9 ms |
| alpha_300k / 2 | 21.47 / 23.27 ms | 23.47 | 60.0 | 2.59 | ~18.1 ms |

- 真实 GUI 默认负载明显轻于合成“重帧 4M burn”（`pack_ms` ~2.2～3.1ms/帧且多数渲染在 GPU）；100k/300k worker p95 7.7/19.8ms 均低于 31.25ms tick 周期，fps 60；默认 4 worker 最优，减少 worker 不会降低尾延迟只会更慢；
- 但 300k 稳态 worker 平均 18.2ms 已占 tick 周期 ~58%，p95 ~63%；未来新单位/能力增加计算或渲染资源加载/多窗口等突发会快速侵蚀 real-time 余量——与 v1池竞争重帧 p95 +55.5% 的结论一致；
- 该验证仍是 **v1 SimWorker 在真实 GUI**（`craft-app` 尚未接 v2 SimBackend）；下一步需在真实 GUI 窗口内对比 v2 contiguous 私有池，并接入生产内核/同功能集语义/哈希。

### 3.9 生产 AcquireGrid 内核接入验证（新增 `--acquire on`）

开始在 clean-slate v2 路径接入真实生产内核（详见 [v2-production-acquire-validation.md](v2-production-acquire-validation.md)）：

- 新增 `crates/craft-sim-bevy/src/native_acquire.rs`：移植生产 `craft-sim/src/acquire.rs` 的 32m 粗格/每阵营桶+2D 前缀和/环形最近敌人与 tie-break 算法；
- `native.rs` 增加 `--acquire on/off`（默认 off，保持旧基线与哈希）：
  - `acquire_rebuild` 用生产的 `AcquireGrid::rebuild` 索引当前 Pose/Team；
  - `aim_eval` 对 20% Firearm 子集按每单位错峰 64 tick（32Hz 下 2s）调用 `nearest_enemy_target(radius 128m)`；命中写 `NtAttack {target,has_target,damage,next_scan_tick}` + `NtAim`；
  - `resolve_combat` 在 Separation 后按 `(source,target)` SimId 排序、用 `NtEntityIndex` 写回 `NtHealth`；统计 `combat_damage_events`；
  - `--acquire off` 不注册 acquire/combat 系统，旧哈希不变；
- 确定性：`cargo test -p craft-sim-bevy` 9 passed（当时新增 Acquire 测试后 8，现已加 Combat 测试）；新增 `production_acquire_combat_matches_across_modes_and_workers`（70 tick 合成场景，Direct/Dataflow × 单/多线程 × worker 1/4 的 hash 与事件数完全一致）及 AcquireGrid 单元测试；真实场景 4 模式哈希一致（100k `0x652495e72cf1675b`/1,616,223 events；300k `0xdb4ff8f336cf1c85`/4,708,843 events），off 基线仍为 `0x04e7dffd1d5752b0` / `0x7ee11c38aaae99fd`；
- 性能（200 tick，3 次中位，Shared pool，4 worker）：

| 场景/模式 | tick avg / p95 (ms) | ratio | acquire / aim / combat / separation / snapshot (ms) |
| --- | --- | ---: | --- |
| 100k off Direct single | 2.307 / 2.491 | 1.00 | 0 / 0.071 / 0 / 1.336 / 0.450 |
| 100k on Direct single | 3.484 / 3.894 | 1.00 | 0.293 / 0.612 / 0.278 / 1.339 / 0.503 |
| 100k on Direct multi | 3.267 / 3.711 | 1.07 | 0.299 / 0.619 / 0.280 / 1.341 / 0.489 |
| 100k on Dataflow single | 3.572 / 3.964 | 1.00 | 0.298 / 0.626 / 0.283 / 1.362 / 0.496 |
| 100k on Dataflow multi | **3.216 / 3.670** | 1.19 | 0.312 / 0.621 / 0.280 / 1.353 / 0.492 |
| 300k off Direct single | 7.079 / 7.320 | 1.00 | 0 / 0.362 / 0 / 3.933 / 1.321 |
| 300k off Direct multi | 6.403 / 6.711 | 1.18 | 0 / 0.487 / 0 / 3.917 / 1.313 |
| 300k on Direct single | 11.200 / 12.191 | 1.00 | 0.897 / 2.410 / 0.943 / 3.968 / 1.438 |
| 300k on Direct multi | 10.411 / 11.549 | 1.10 | 0.923 / 2.431 / 0.948 / 3.968 / 1.450 |
| 300k on Dataflow single | 11.420 / 12.527 | 1.00 | 0.907 / 2.444 / 0.955 / 4.014 / 1.441 |
| 300k on Dataflow multi | **10.085 / 11.119** | 1.24 | 0.939 / 2.388 / 0.920 / 3.880 / 1.421 |

- 生产 Acquire 已作为真实可量化阶段接入：100k/300k rebuild 约 0.29/0.90ms，aim（错峰查询+意图）约 0.61/2.41ms，resolver 约 0.28/0.95ms；Dataflow multi 比 Direct single 快 7.7%（100k）/10.0%（300k），比 Direct multi 快 1.6%/3.1%；
- 限制：目标刷新 64 tick 错峰/128m 半径/0.05 固定伤害是探针参数；尚无生产 movement steering/SepGrid 碰撞/Combat/Projectile/Fire，v2 probe 哈希不能与 v1 直接比；下一步继续移植生产分离/战斗/投射/火焰阶段并最终接真实 GUI v2 backend。

### 3.10 生产 Combat 武器档案 / effective_damage 接入验证（`--combat-prod on`）

在 §3.9 AcquireGrid 基础上，引入纯 Rust `craft-sim` 的生产兵种定义（`UnitKind`/`ActiveWeapon`/`effective_damage`），把 v2 的攻击意图升级为真实武器档案/冷却闭环（`--combat-prod on`，与 `--acquire on` 旧探针路径并存互不改变哈希），详见 [v2-production-combat-validation.md](v2-production-combat-validation.md)：

- 目标索敌半径 = `vision_range.max(weapon.range)`，AcquireGrid 按 64 tick 错峰刷新；
- 每 tick 递减 `NtAttack.cooldown`；近战 `weapon.windup>0` 先进入 `AttackPhase::Windup`，命中帧再校验目标/距离并写 `effective_damage(..., false)`，设置 `cooldown=(interval-windup_total).max(0)`、`shots+=1`、进入 Recovery；远程即时结算并进入 Recovery（尚无弹丸飞行）；`resolve_combat` 按 `(source,target)` 排序写 `NtHealth` 并清空 pending damage；
- `cargo test -p craft-sim-bevy` **9 passed**（新增 `production_combat_weapon_mode_matches_across_modes_and_workers`）；真实 alpha 200 tick 的 Direct/Dataflow × single/multi 哈希一致：100k `0x4d2662a77bb3ee77`（28 次命中）、300k `0x5e5a60c9188339f4`（91 次）；旧 off/`--acquire on` 哈希不变；100k 400 tick 为 58 次（真实射程下阵线接触前命中稀疏）；
- 性能（200 tick，3 次中位，workers=4、Shared）：

| 场景/模式 | tick avg / p95 (ms) | ratio | acquire / aim / combat / separation / snapshot |
| --- | --- | ---: | --- |
| 100k off Direct single | 2.313 / 2.504 | 1.00 | 0 / 0.074 / 0 / 1.330 / 0.447 |
| 100k combat-prod Direct single | 2.807 / 3.054 | 1.00 | 0.295 / 0.166 / 0.025 / 1.344 / 0.525 |
| 100k combat-prod Direct multi | 2.586 / 2.831 | 1.08 | 0.298 / 0.166 / 0.025 / 1.343 / 0.522 |
| 100k combat-prod Dataflow multi | **2.510 / 2.800** | 1.23 | 0.311 / 0.168 / 0.024 / 1.341 / 0.516 |
| 300k off Direct single | 7.134 / 7.390 | 1.00 | 0 / 0.376 / 0 / 3.932 / 1.327 |
| 300k combat-prod Direct single | 8.707 / 9.167 | 1.00 | 0.897 / 0.699 / 0.115 / 3.944 / 1.545 |
| 300k combat-prod Direct multi | 7.878 / 8.326 | 1.13 | 0.924 / 0.699 / 0.112 / 3.932 / 1.544 |
| 300k combat-prod Dataflow multi | **7.543 / 8.065** | 1.27 | 0.931 / 0.709 / 0.110 / 3.825 / 1.477 |

- 加入近战 windup/AttackPhase 后 aim 略增至 0.166/0.699ms，总成本仍显著低于 §3.9 合成固定伤害（100k 2.81 vs 3.40ms；300k 8.71 vs 11.08ms Direct single）；AcquireGrid 重建仍为主新增成本（0.30/0.90ms）；Dataflow multi 比 Direct single -10.6%/-13.4%，比 Direct multi -2.9%/-4.3%；
- 依赖变化：为复用生产 `UnitKind`/武器档案/`effective_damage`，`craft-sim-bevy` 临时新增 `craft-sim` 依赖（唯一包 88→95，含 +7 纯 Rust 包；Bevy 包仍 12；render/winit/asset/audio 仍 NONE）；最终应抽纯共享 kernel crate；
- 尚未接入：LOS/地形遮挡、远程弹丸实体/弹道/溅射/火场、死亡移除、技能/换武器、Squad 目标刷新/士气、生产 movement/steering 与 SepGrid 碰撞；下一步继续补齐并最终接真实 GUI v2 SimBackend。

### 3.11 生产 SepGrid 碰撞/动量/伤害内核接入（`--sep-prod on`）

继续将生产 separation 物理内核接入 v2 clean-slate（详见 [v2-production-separation-validation.md](v2-production-separation-validation.md)）：

- 新增 `native_sep_prod.rs`：移植生产 `SepGrid`（升序链式桶/邻格 12 方向/单格快路径/内部格线性偏移）、`SepSparseAccum` 世代戳稀疏缓冲、`accumulate_separation_chunk/accumulate_sep_pair`（质量加权位移、动量守恒、恢复系数、撞击冷却/伤害、冲撞 charge 消耗）与地形合法 `try_move_xz`，复用 `craft_sim::{UnitKind, UnitTraits, effective_damage}` 与生产常量；
- 全单位新增 `NtMotion`（Table）但仅在 `--sep-prod on` 更新/哈希；movement direct/contiguous/dataflow integration 按生产 MomentumStep 更新 momentum/stagger/impact_cooldown/charge；`separate_prod` 按 SimId 排序构建紧凑快照、固定 4 逻辑分片（私有池/全局池均可，`run_pool_scope`）累积、稀疏归约后升序位图 apply（位移/击退/冲量/失调/charge/健康伤害/地形碰撞），统计 `sep_prod_affected_events`；
- 哈希/事件：`cargo test -p craft-sim-bevy` **10 passed**（新增 `production_separation_matches_across_modes_and_workers`）；真实 alpha 200 tick 4 模式哈希一致：

| 场景 | 模式 | state_hash | sep_affected | combat_events |
| --- | --- | --- | ---: | ---: |
| alpha_100k | `--sep-prod on` | `0xf7a7ca47c3b4e15d` | 1,625,470 | 0 |
| alpha_300k | `--sep-prod on` | `0xc1f85ee2bd1f7292` | 2,882,307 | 0 |
| alpha_100k | `--sep-prod on --combat-prod on` | `0x0a0ac51be309a7cd` | 1,625,470 | 28 |
| alpha_300k | `--sep-prod on --combat-prod on` | `0x44def48a840d4812` | 2,882,307 | 91 |

- 性能（200 tick、3 次中位、workers=4、Shared pool）：
  - 仅 sep_prod：100k Direct single/multi 3.227/3.013ms（Dataflow multi 3.064ms）；300k 11.860/11.038ms（Dataflow multi 11.044ms）；separation 1.96/7.70ms（远高于旧简化 1.33/3.93ms，主要来自逐 Entity apply + 每 tick 单位收集/排序，下一轮需用列切片/活跃集合批写优化）；
  - 组合 sep_prod+combat_prod：100k Direct single 3.714ms、Dataflow multi **3.362ms**（-9.5% vs Direct single，-3.8% vs Direct multi）；300k Direct single 13.333ms、Dataflow multi **12.244ms**（-8.2% vs Direct single，-2.2% vs Direct multi）；acquire/aim/combat 增量与 §3.10 一致；
- 局限：尚无 hp<=0 死亡移除/事件/Squad 士气/旋转大剑/弓骑切换/生产 movement steer；当前 apply 性能高于生产 v1；下一步先优化分离 apply 的 ECS 批量路径，再补齐死亡/事件/Projectile/Fire。

- **性能优化（ECS 列切片收集 + 活跃集合 apply）**：新增 `NtDenseIndex` 稳定稠密槽位，收集改为 `Query::contiguous_iter_mut()` Table 列切片直接写 compact SepUnit 槽位（不再每 tick 排序/收集临时 Entity 元组）；归约后只对活跃集合 `get_mut` apply；300k breakdown collect 1.00→0.66ms、accumulate 3.76→3.39ms、apply 1.25→0.35ms、总 separation 7.75→**5.85ms**（v1 生产 5.64ms，+3.7%），100k separation 1.96→**1.49ms**；哈希/affected events 不变；
- **优化后性能（200 tick、3 次中位、workers=4、Shared pool）**：仅 sep_prod 100k Direct single/multi tick 2.757/2.536ms、Dataflow multi 2.643ms；300k Direct single/multi 9.916/9.241ms、Dataflow multi 9.265ms；全部 prod（`--sep-prod on --combat-prod on`）100k Direct single 3.240ms、Dataflow multi **2.909ms**（-10.2%）、300k Direct single 11.697ms、Dataflow multi **10.582ms**（-9.5%）；相对优化前 tick -12.3%～-16.4%；
- 局限：尚无 hp<=0 死亡移除/事件/Squad 士气/旋转大剑/弓骑切换/生产 movement steer；下一步补死亡/士气/技能/Projectile/Fire/LOS，并接真实 GUI v2 backend；

### 3.12 真实 `craft-app` GUI 接入 v2 SimBackend（`CRAFT_V2_BACKEND=1`）

- 新增基础设施：`craft-sim-bevy::native::{build_native_app, step_native_app, snapshot_native_sim}` 公共运行时与窄 SimSnapshot 桥；`ScenarioSpec` 增加内联 `scene_ron`；`craft-app` 在验证分支临时依赖 `craft-sim-bevy`，`SimWorker::spawn_v2` 在独立工作线程持有 v2 App，沿用既有 `StepOutput`/缓冲池/`SnapshotProjector`/渲染/性能日志管线；宿主一次性从 `VoxelWorld` 采样高度场补 `pos.y`；
- 同 GUI 对照（真实窗口 1440×900、60fps、每配置约 7s×3 条 2s 采样中位）：

| 配置 | sim_avg / p95 / p99 (ms) | fps | pack_ms | 相对同场景 v1 p95 |
| --- | --- | ---: | ---: | ---: |
| v1 100k（4 worker） | 7.26 / 8.11 / 8.56 | 60.0 | 2.46 | — |
| v2 100k w2 dedicated/direct | 8.20 / 8.59 / 8.73 | 60.0 | 2.35 | +5.9% |
| v2 100k w4 dedicated/direct | **7.33 / 7.82 / 7.86** | 60.0 | 2.46 | **-3.6%** |
| v1 300k（4 worker） | 17.88 / 19.13 / 19.95 | 60.0 | 2.75 | — |
| v2 300k w2 dedicated/direct | 23.20 / 24.55 / 24.88 | 60.0 | 2.73 | +28.3% |
| v2 300k w4 dedicated/direct | 20.03 / 21.24 / 21.85 | 60.0 | 3.19 | +11.0% |

- 100k w4 GUI v2 与 v1 基本持平且 p95 略优；300k w4 p95 仍高 +11.0%，部分来自 v2 尚未迁移完整阶段的差异，更主要是当前 v2→GUI 每 tick 全量构造 300k `SimSnapshot` + 高度场采样 + SnapshotProjector 投影的桥开销（v2 当前 lod_stride=1 全量导出），是下一步 GUI 性能优化点；
- 局限：v2 GUI 后端忽略用户指令、无生产 Squad/士气/技能/Projectile/Fire/死亡事件/胜利判定；
- 截图复测（后续重新运行）：`CRAFT_SCREENSHOT` 输出正常真实画面，v2 100k `2468×1316`/6.0MB/2707 色（蓝红方阵、地形与 HUD 可见），同轮 v1 100k 5.5MB/2538 色、v2 300k 7.5MB/2789 色，确认 v1/v2 截图采集均正常；
- 文档：[v2-gui-backend-validation.md](v2-gui-backend-validation.md)。

### 3.13 生产玩法全链路（`--prod-full on`）

> 历史说明：本节 prod-full 哈希值为 §3.17 固定分片 store digest 优化前数值；最新哈希与性能见 §3.17。

- 新增 `native_full.rs`（2,918 行）与 `--prod-full` 模式，补齐第 2 点全部待实现类别，并落地能力组件方向：
  - 地形/视线：按场景 `MapConfig` 生成真实 `VoxelWorld`/`NavGrid`；近战 0.6m / 远程 1.2m LOS，高抛远程豁免直线遮挡；projectile 地形 raycast；
  - 移动：生产 speed/stagger/charge/rout 修正、flow cache 预取查询、`try_move_xz` 滑步/垂直绕障、stuck 计数、HorseArcher 风筝后撤；Direct contiguous 4 分片并行 + Dataflow par_iter 两路径；
  - Squad：部署小队/合成 16 人小队、受击/死亡/侧后/重斩/旋转/火焰/炮击士气冲击、≤0.30 溃逃（≥8 人）、96 tick 无伤重整、小队共享目标缓存；
  - 技能/战斗：RoseKnight 旋转大剑（3.6m/1.5×/击退/0.05 士气）与重斩（2×/0.4 stagger/0.08 士气），HorseArcher 2.2/3.0m 滞回切弓/短剑+移动散布，前摇/命中帧/impact_seq 打断/LOS/effective_damage；
  - 弹丸/火场：低伸/高抛弹道、散布/速度散布、LongArrow 速度系数、0.5m 子步、分段地形/单位圆柱命中、Cannon 溅射+1.8× 冲击士气；FirePot 1.5m 爆燃 + 2.8m/4s 火场 + 0.5s 跳伤/1.5s 余烬/骑兵×1.5 士气、256 火场上限；
  - 死亡/事件：逻辑死亡 hp≤0 移出索敌/移动/战斗/分离活跃集、Squad 死亡士气/人数、`Shot/Impact/Explosion/FireIgnited/UnitDied` 事件每 tick 清理并可导出 GUI；
  - 能力组件化：保留 `UnitDef` + `NtBlueprintTag`，新增 11 个 SparseSet marker（`NtMounted/NtShockCavalry/NtCanCharge/NtSkirmisher/NtSpinCaster/NtHeavyStriker/NtFootArcher/NtMountedArcher/NtSpearInfantry/NtArtillery/NtFirePotThrower`）；`full_combat`/`refresh_info` 用 `Has<...>`，跨 archetype 顺序敏感系统改按 `NtEntityIndex` SimId 顺序 `get_mut` 保证确定性；
  - Squad 共享目标：每小队 13 tick 周期刷新队长视野目标，不再逐单位 6 tick 独立搜索最近敌人；
  - 确定性：`cargo test -p craft-sim-bevy` **15 passed**（prod-full 6 配置跨模式/worker/pool 一致、5 场景事件覆盖、LOS 眼位/高抛测试、弹道散布、能力 marker 与目录一致性测试）；手工复核 fire_pot_demo/horse_archer_demo/alpha_10k 跨模式一致；旧模式哈希逐位不变（off/acquire/combat/sep/both）；
- 生产场景事件（300 tick，最新）：fire_pot_demo 24 shots/21 fire_ignited/9 deaths/2 routs；horse_archer_demo 359 shots/8 swaps；rose_knight_spin_demo 6 spins/2 routs；rose_knight_breakthrough_demo 4 spins/4 heavy hits；rose_knight_artillery_demo 16 explosions/3 spins/1 heavy；
- 性能（200 tick、workers=4、Shared，最新）：alpha_100k prod-full Direct/Dataflow × single/multi 均 `10.2~10.4ms`（p95 11.0~11.2ms），哈希 `0x7ca590095584742c`，155 shots/146 impacts/146 explosions/83 deaths；alpha_300k Direct single 32.82/34.24ms、Dataflow multi 33.25/34.73ms，哈希 `0xb2f422c64ff83367`，478 shots/447 impacts/447 explosions/291 deaths；Squad 共享目标使 acquire 2.9→1.5ms（100k）/9.5→4.9ms（300k）；`parallelism_ratio≈1.0`，剩余主要瓶颈 combat（3.2/10.6ms）、separation（2.0/6.5ms）、snapshot（2.3/7.1ms）；
- 真实 GUI（v2 默认 `CRAFT_V2_PROD_FULL=1`）：100k full w4 最新 `sim_ms` avg/p95/p99 `14.83/15.42/16.40ms`（60Hz 预算内）；300k full w4 上一版 `83.28/101.10/111.18ms`、pack 5.06ms（超预算，需继续优化）；前次正常截图 2468×1316/6.2MB/2780 色，本轮本地采集会话出现黑屏（v1 对照同黑屏，属显示会话限制）；
- Full 热状态组件化：全链路攻击/瞄准状态改用 Table 组件 `NtProdAttack/NtProdAim`（legacy `NtAttack/NtAim` SparseSet 保持不变）；`refresh_info_pre` 不探测能力 SparseSet、`refresh_info_post` 生成 dense `capability_bits`，`full_combat` 不再热探测 4 个 marker；prod-full 哈希与事件计数逐位不变（`0x7ca590095584742c` / `0xb2f422c64ff83367`），性能基本持平（100k ≈10.1ms、300k ≈32.7ms），主要收益是查询边界更清晰；
- 剩余边界：非 v1 字段级哈希等价（Squad 阵型槽位/人工接管/战斗群 AI/动态流场预取/逐单位 LOD 顺序/部分冲锋消耗等仍有差异；弹丸/火场为确定性 Store 而非独立 ECS 实体）；性能需继续优化，GUI 300k full 超预算。详见 [v2-production-full-validation.md](v2-production-full-validation.md)。

### 3.14 共享纯 Rust 模拟内核 `craft-sim-kernel`

- 新增 `crates/craft-sim-kernel`（1,647 行；依赖仅 `craft-core`+`serde`，无 Bevy/ECS/渲染/导航/体素）：迁移 `UnitKind`、`UNIT_DEFS`/`UnitDef`/`UnitStats`/`UnitTraits`/`CounterRule`/动作与技能定义、`ActiveWeapon`/`WeaponMode`/`AttackPhase`、`effective_damage`、`typical_launch_pitch`、`GroupRole`、`ProjectileKind`、全部弹道纯数学与 `ROSE_*`/`EYE_HEIGHT` 常量及 9 个目录/弹道单测；
- `craft-sim` 通过 `pub use craft_sim_kernel::{...}` 维持既有公开 API，删除 `unit_def.rs`/`ballistic.rs` 重复实现，`craft-sim` 31+80 tests 全部通过；`craft-sim-bevy` 的 native/native_full/native_sep_prod 直接从 kernel 引用定义/弹道/伤害，`craft-sim-bevy` 15 tests 通过；`craft-app` check 通过；
- 验证哈希不变：prod-full 100k `0x7ca590095584742c`（~10.0ms）；旧模式 off/acquire/combat-prod/sep-prod 哈希仍为 `0x04e7dffd1d5752b0`/`0x652495e72cf1675b`/`0x4d2662a77bb3ee77`/`0xf7a7ca47c3b4e15d`；clippy/kernel、native-cap-table、perf_records 通过；
- 边界：`craft-sim-bevy` 仍临时依赖 `craft_sim` 的 `SimSnapshot`/`SimEvent`/`ProjectileSnapshot`/`FirePatchSnapshot` 契约类型；下一步抽 `craft-sim-api` 后即可彻底移除 `craft-sim-bevy -> craft-sim` 边。详见 [shared-sim-kernel-crate.md](shared-sim-kernel-crate.md)。

### 3.15 共享 API 契约 crate `craft-sim-api` 与 v1 world 依赖解耦

- 新增 `crates/craft-sim-api`（177 行；依赖仅 `craft-core`+`craft-sim-kernel`）：迁移 `SimSnapshot`/`ProjectileSnapshot`/`FirePatchSnapshot`/`SimEvent`/`SimConfig`/`TeamStats`/`SimSlotCounts` 与 `UnitState`（含 tag），re-export `TeamId`/`UnitId`/`SquadId`；
- `craft-sim` 依赖 kernel+api 并通过 `pub use` 维持原有公开 API，删除 `snapshot.rs`/`order.rs` 中重复类型定义；`craft-sim-bevy` 的 Cargo.toml **移除 `craft-sim` 依赖**，native/native_full 改用 `craft_sim_api::{SimEvent,SimSnapshot,ProjectileSnapshot,FirePatchSnapshot,TeamId,UnitId,UnitState}`；`cargo tree -p craft-sim-bevy` 确认不再包含 `craft-sim`；
- 验证：`craft-sim-kernel` 9 tests、`craft-sim` 31+80 tests、`craft-sim-bevy` 15 tests、`craft-app` check、clippy `-D warnings`、`native-cap-table` check 均通过；哈希未变：prod-full 100k `0x7ca590095584742c`（~10.0ms），旧模式 off/acquire/combat/sep 仍为 `0x04e7dffd1d5752b0`/`0x652495e72cf1675b`/`0x4d2662a77bb3ee77`/`0xf7a7ca47c3b4e15d`；
- 依赖图：`craft-core -> craft-sim-kernel -> craft-sim-api -> craft-sim-bevy`；`craft-sim`/`craft-app` 共享同一 kernel+api；v2 探针不再依赖 v1 SimWorld/阶段实现。详见 [craft-sim-api-crate.md](craft-sim-api-crate.md)。

### 3.16 GUI v2 快照桥优化：地形高度缓存与宿主回填去重

- `NtTerrain` 缓存 dense 1m 地表高度 `Vec<f32>`，`height_at` 由逐次 `VoxelWorld::surface_height` 列扫描改为 O(1) 索引（同时服务 LOS/弹道/火场/快照桥）；`craft-app` v2 worker 在 `prod_full` 下跳过宿主高度场逐单位覆盖，消除 300k×2 份逐单位回填；
- 真实 GUI 300k full w4：`sim_ms` avg/p95/p99 **83.28/101.10/111.18 → 58.09/63.42/69.60ms**（p95 **-37.3%**）；100k full 约 14.75～15.59/16.59～18.62ms（噪声内持平）；截图 300k 7.49MB/2972 色、100k 6.08MB/2889 色，复测显示正常；
- 无状态/哈希变化：prod-full 100k `0x7ca590095584742c`、300k `0xb2f422c64ff83367`；旧模式哈希不变；`craft-sim-bevy` 15 tests passed；300k GUI p95 仍高于 31.25ms 预算，需继续优化快照投影/批量阶段；详见 [v2-gui-bridge-optimization.md](v2-gui-bridge-optimization.md)。

### 3.17 全链路快照 store state_hash 固定分片并行归约

- 优化前 300k snapshot 6.8ms 中 5.17ms 来自顺序 `hash_store`（逐单位 15 字段 FNV 写入）；改为固定 4 逻辑分片单位 chunk digest + 固定顺序合并（n<8192 单分片），小队/弹丸/火场/统计仍固定顺序；worker 数只决定执行线程；
- 效果：snapshot 300k 6.8→3.0ms、100k 2.2→1.0ms；prod-full 200 tick tick avg 100k **10.2→9.0ms**（p95 10.0～10.4ms）、300k **32.8→28.5ms**（Direct dataflow multi 29.2ms，p95 30.2～31.2ms）；
- 新 prod-full 哈希（Direct/Dataflow × single/multi 与 worker/pool 一致；digest 算法变更导致哈希值更新）：100k `0xe50df748bcc8da31`、300k `0x5106cab0811be4a6`；场景 fire_pot_demo `0x8b3c461f5f010125`、horse_archer_demo `0xb206162b23ab989b`、rose_knight_spin_demo `0xd1925e5c24124ab6`、rose_knight_breakthrough_demo `0xf81a7c8bdbdc3bce`、rose_knight_artillery_demo `0xc1ee57f8d9d8ce3f`；旧模式哈希仍逐位不变（off/acquire/combat/sep/both = `0x04e7dffd1d5752b0`/`0x652495e72cf1675b`/`0x4d2662a77bb3ee77`/`0xf7a7ca47c3b4e15d`/`0x0a0ac51be309a7cd`）；
- `craft-sim-bevy` 15 tests、clippy、native-cap-table、perf_records 通过；300k GUI p95 仍有 63.4ms（§3.16），下阶段继续优化 `SnapshotProjector`/worker 主阶段。

### 3.18 `full_combat` contiguous Table 列切片

- `FullCombatQuery` 全为 Table 组件后，`full_combat` 改为 `Query::contiguous_iter_mut()` 列切片遍历，去掉 300k 次 `get_mut(entity)` 实体定位/组件元组查找；
- 保持顺序与事件结算语义不变：prod-full 哈希/事件逐位不变（100k `0xe50df748bcc8da31`、300k `0x5106cab0811be4a6`），6 配置跨模式/worker/pool 测试通过；
- combat 300k 约 10.1→9.2ms（100k 3.0→2.7ms）；完整 tick 约 100k 9.0ms / 300k 28.8ms；其余主瓶颈 separation ~6.8-7.4ms、acquire ~4.6ms、snapshot ~3.0-3.3ms；
- `craft-sim-bevy` 15 tests passed，clippy、native-cap-table、perf_records 通过；下一步针对成功交战/能力分支过滤与确定性战斗事件队列并行化。

### 3.19 战斗 idle fast-path 与后续队列优化方向

- `full_combat` 在读取 dense 信息/能力位后增加 idle fast-path：无目标、Idle、冷却≤0、切武器/旋转/重斩/风筝计时全零且非短剑骑射的单位跳过 rest 逻辑（不修改任何状态）；
- 哈希/事件保持不变（100k `0xe50df748bcc8da31`、300k `0x5106cab0811be4a6`），6 配置测试通过；100k tick 8.99→8.56ms（combat 2.7→2.42ms）；300k combat 约 9.2→9.0ms（整 tick 受机器波动约 28.8～32ms）；
- `craft-sim-bevy` 15 tests、clippy、native-cap-table、perf_records 通过；下一步：成功交战单位稀疏列表 + 确定性战斗事件队列并行结算，继续压缩 combat/separation；同时将 GUI 300k 预算作为并行验收项。

### 3.20 GUI 快照导出与 SnapshotProjector 快路径

- `snapshot_native_sim` 在 prod_full 下改用纯 Table 查询避免稀疏 Option 探测；`SnapshotProjector` stride=1 跳过 prev/cur 写回、Idle 跳过 `active_weapon` 目录查询、移除逐条重复 resize；legacy 分支保留；
- 真实 GUI 300k full w4：sim avg/p95/p99 **58.09/63.42/69.60 → 36.22/45.02/49.73ms**（p95 -29.0%；累计相对最初 101.1ms -55.5%）；100k full w4 16.23/23.30/24.32ms（机器波动）；截图正常（300k 3.22MB/3004 色、100k 2.84MB/2927 色）；
- `craft-app` lib 72 tests、`craft-sim-bevy` 15 tests、clippy、native-cap-table、perf_records 通过；headless 哈希路径未改；300k p95 仍高于 31.25ms 预算，继续优化渲染打包/投影并行与 worker 主阶段。

### 3.21 v1/v2 同场景差分 harness 与首轮阵型/状态对齐

- 新增 `craft-v2-compare`（`craft-compare`）：同场景构建 v1 `GameSession` 与 v2 `build_native_app(prod_full)`，按 checkpoint 输出存活/阵营/兵种差异、共同存活单位位置/HP/士气/攻击阶段/状态误差、投射物/火场数量、双方累计事件与 state_hash；
- 首轮发现并修复：
  1. v2 setup 忽略场景 `formation`、全部按 Square 排布 → 移植生产 5 种 `formation_offsets`（仅 prod_full 生效以保旧模式哈希），fire_pot_demo tick0 位置 mean 2.054→0.085m、p95 6.803→0.058m，horse_archer tick0 p95 0.000m；
  2. v2 快照存活单位恒为 Moving、缺少 Idle → `NtMotion.moving` + prod-full 快照映射 Dead/Attacking/Moving/Idle，tick0 state mismatch 92→0；
  3. HorseArcher 风筝增加 anchor/start-stop/leash(18m) 滞回；
- 首轮差分：fire_pot_demo tick30 火场 8/8、投射物早期节奏一致，但 phase/state mismatch 29/53、death 0/1；horse_archer_demo tick300 存活 v1/v2 80/101、common74、v1 deaths28/v2 deaths7、pos mean18.34m，差异集中指向移动 Squad 阵型/共享目标/AI/skirmish/切武器与攻击时序（尚未对齐）；
- 出生点/生产兵种数值 + Squad order_offset/formation slot_offset 对齐后 prod-full tick0 全字段零误差、fire_pot tick30 92/92 存活与火场 8/8 对齐；哈希更新为 100k `0xe93ddfc9ee3d415a`（~7.4ms）、300k `0xc18f60b7da99fbf0`（~25.0ms）；旧模式哈希不变；`craft-sim-bevy` 15 tests、`craft-app` 72 tests、`craft-v2-compare` clippy 通过；
- 追加对齐：Squad order_offset/formation_radius 与单位 slot_offset 进入 full movement（阵型流场按 anchor 采样、目标按槽位偏移、Hold/Stop 不再误移动）；fire_pot_demo tick15 位置 max 2.12→0.99m、phase mismatch 9→0、tick30 alive 92/92/fire 8/8/deaths 0/0；horse_archer tick300 存活 80/93、deaths 28/15、swaps 13；
- 最新 prod-full 哈希/性能：100k `0xe93ddfc9ee3d415a`（~7.44ms/p95 7.86）、300k `0xc18f60b7da99fbf0`（~25.0ms/p95 26.5）；旧模式哈希仍不变；
- 追加骑射风筝玩法对齐：风筝威胁改查 AcquireGrid 最近敌人（独立于共享小队目标），并按指令门控（仅 AttackMove/AttackTarget；Hold/Stop/Move 不后撤）+ leash 原地驻留；horse_archer tick300 位置 mean 17.8→8.48m、deaths 28/15→28/19、alive 80/93→80/89、swaps 17，fire_pot 保持 92/92 与火场 8/8；combat idle 快速路径前置，300k 约 24.95ms（combat 8.02、separation 5.37、acquire 4.67、snapshot 3.50）；
- **验收口径修正**：逐 tick 表现/phase/state 与 v1 `state_hash` 不再作为 v2 验收门禁；harness 降级为定位工具，门禁改为共享规则一致、关键场景玩法结果容差、v2 内部确定性、性能/GUI 预算与平台功能；
- **性能优化（GUI/headless）**：GUI 关闭不消费的逐 tick state hash（300k 约 3.5ms）；`SpatialHash::rebuild_unique` 跳过 id→Entry 哈希表；`NtProdInfo.spatial` 延迟到有投射物/火场查询时才重建；headless 300k 24.87→**21.36ms**（p95 23.48）、100k 7.01→**6.06ms**；真实 GUI 300k w4 稳态 sim avg/p50/p95 **24.42/24.34/25.81～26.16ms**（2×2s 采样，pack 3.05～3.48ms，60fps，截图 2.9MB），**进入 60Hz 31.25ms 预算**；GUI 100k avg~7.1ms/p95 7.5～7.65ms；prod-full 与旧模式哈希均不变；`craft-spatial` 10 tests、`craft-sim-bevy` 15 tests、`craft-app` lib 72 tests 通过；
- **ACQUIRE 列式化 / INFO 减负**：`rebuild_acquire_full` 直接迭代 Query、`acquire_targets_full` contiguous Table 列切片、`refresh_info_pre` 轻量字段、post 仅骑射算 speed_ratio、SepGrid 复用数组长度；headless 300k **21.36→19.0ms**（p95 20.9～21.7），100k **6.06→5.26ms**；acquire 300k 4.73→2.47ms；GUI 300k 稳态 avg/p50/p95 **23.54/23.73/25.18ms**（p99 25.93，pack 3.50ms），100k avg6.69/p95 7.09ms；哈希/测试不变；
- **真实 GUI v2 玩家指令接入**：新增 `NativeOrder`/`apply_native_order`，v2 worker 不再忽略 `Step { orders }`；支持 Move/AttackMove/AttackTarget/Charge/Retreat/Hold/Stop，按整队/完整小队/部分选择处理阵型偏移、目标钳制、流场补算、溃逃接管与共享目标；`SetFormation/SetStance` 暂忽略；`craft-sim-bevy` 16 tests（新增指令单测）、`craft-app` lib 72 tests 通过；GUI 300k w4 稳态 23.67/24.82ms 无回退；
- **v2 GUI 胜负判定/结算/重开闭环**：v2 worker 接收 `VictoryConfig`，复用 `craft_game::resolve_winner` 回传 `StepOutput.winner`；小场景 v1/v2 胜者一致（tick 132 vs 182，差 50≤容差96）；真实 GUI 在 tick182 显示“蓝方胜利（按 R 重开）”、停止派发并冻结 tick；`restart_battle` 回归测试通过；`craft-app` lib **75 tests** 通过；
- **v2 GUI 阵型/姿态指令**：`NativeOrder` 增加 `SetFormation/SetStance` 并接入 worker；完整小队重算 `slot_offset/formation_radius`；姿态 `Aggressive/Defensive/HoldFire` 进入 `NtProdUnitExt.stance` 与 store digest，HoldFire 清目标/取消前摇/禁风筝/禁开火，Defensive 收窄索敌半径；`craft-sim-bevy` **18 tests**、`craft-app` lib **77 tests** 通过；prod-full 哈希更新为 100k `0x483f835f76e0f967`、300k `0x916305bb26e5656b`（旧模式不变）；GUI 300k w4 稳态 p95 26.73ms；
- **场景姿态 + AI 战斗群/统计回传**：v2 场景解析 `DeploymentConfig.stance` 并写入单位姿态；prod-full 为 AI 部署块建立 Campaign/BattleGroup，32 tick 错峰重算 assault/support/flank 目标并下发 AttackMove/Hold（玩家指令标记 `manual_control` 阻止覆盖），新增 `native_ai_stats/native_battle_groups` 与 worker `StepOutput` 真实统计；`craft-sim-bevy` **19 tests**、`craft-app` lib **78 tests** 通过；GUI HUD 冒烟显示决策15/指令1/战斗群1；prod-full 哈希更新为 100k `0x5568b479fb1eee1f`、300k `0x46d1a0189a54af5b`（旧模式不变）；headless 100k 5.09/5.52ms、300k 18.47/20.25ms；
- **动态地形补丁 MVP**：`TerrainPatch` 上移 `craft-sim-api`；v2 `apply_terrain_full` 处理 Explosion 开坑、更新 dense 高度缓存与 NavGrid、检测邻域拓扑变化并清空失效流场、记录版本/patch，worker `StepOutput` 回传真实 patch/version 并复用主线程 `apply_terrain_patch`；`craft-sim-bevy` **20 tests**、`craft-app` 78 tests、`craft-game` 28 tests 通过；prod-full 哈希更新为 100k `0x030d9e20ee6f9507`/300k `0x4b599a3683e33783`（旧模式不变）；GUI 300k w4 稳态 p95 24.62ms；
- **Windows 首轮验证与缺陷修复**：Windows 上编译/单测/clippy/GUI 启动通过；发现 prod-full 跨进程哈希不稳定（根因：`ai_stats.last_us/max_us` 墙钟计时进入 store digest）与 GUI 爆炸/阵亡统计放大+白色特效簇（根因：v2 复用 events 缓冲未 clear 导致重复累积）。已移除 AI 计时哈希并让 `snapshot_native_events` 先清空缓冲；新增两项回归测试；macOS 跨进程 3× 与 w1/w4/w8/single/multi/direct/dataflow 矩阵哈希统一为 100k `0xd8a21b33de39a03a`、300k `0x6c429d30a50b9924`；GUI 300k 截图 HUD 爆炸242/阵亡210 与实际伤亡 210 吻合、白块消失、稳态 p95 24.54ms；`craft-sim-bevy` **22 tests**、`craft-app` 78 tests；旧模式哈希不变；待 Windows 复测（Windows 300k GUI 性能与跨平台哈希口径待定）；
- **Windows 复测通过（`a8ba0b1`）**：Windows 上 craft-sim-bevy 22 tests / craft-app 78 tests / clippy / release 通过；prod-full 100k `0x8ae60ce249664003`（5 个进程 + w1/w4/w8/single/multi/direct/dataflow 矩阵一致）、300k `0x74511e5d978ff275`（3 进程一致）；旧模式 4 项与首轮 Windows 相同；GUI 阵亡/爆炸统计与实际伤亡吻合、白色方块簇消失、无告警无崩溃；Windows 300k GUI ~96～131ms 记录为平台性能基线/后续优化项，不阻塞架构 Go/No-Go；验收口径确定为**同平台内确定性**；
- 文档：[v2-differential-harness.md](v2-differential-harness.md)、[v2-gui-bridge-optimization.md](v2-gui-bridge-optimization.md)、[v2-gui-backend-validation.md](v2-gui-backend-validation.md) §5/§6/§7/§8/§9/§10。

## 4. 对照 issue #71 Go 条件

| Go 条件 | 实际结果 | 是否满足 |
| --- | --- | --- |
| 100k/300k 不退化于当前优化 v1（p95 不退化，最好有可解释收益） | 并行 PoC 100k/300k tick 2.170/6.290 ms 已低于完整 v1 3.185/12.209 ms，但仍缺 Acquire/Combat/Projectile/Fire 与生产内核、快照未优化，无法做同算法/同功能集对照 | ❌ 无法证明等价；并行机制可行 |
| 确定性（重复运行、线程扩展） | 重复运行及 1/2/4/8 worker、MultiThreadedExecutor 哈希均一致；仍需生产内核/全阶段 v1 对齐 | ✅ 线程确定性通过 / ⚠️ 哈希对齐未完成 |
| 并行架构可行性 | 补测 1/4 worker tick 100k -44.3%、300k -44.0%，movement/separation 显著加速；`MultiThreadedExecutor` 对当前阶段链无收益，但 clean-slate 探针证明按访问集分层后 system 级并行可额外带来约 5%～12% 收益（见 §3.5） | ✅ 机制可行；⚠️ 需显式阶段内并行 + 访问集/组件布局契约 |
| 真实 GUI 渲染负载基线 | `craft-app` 真实窗口 60fps：v1 默认 4 worker 100k sim p95 7.70ms / 300k 19.76ms（均 <31.25ms tick），2/1 worker 更慢；300k worker 已占 tick ~58%～63%，未来扩展余量有限；v2 尚未接入真实 GUI | ✅ 真实 GUI 基线校准；⚠️ v2 GUI 集成与生产内核对照待做 |
| 依赖/编译成本可接受 | 无渲染依赖验证通过，但无头依赖规模约 29→88（初版口径 36→106）、编译成本增加 | ⚠️ |
| 工程可维护性/扩展性 | 插件/组件/能力扩展模式验证通过，明显优于单体 `match UnitKind` | ✅ |
| GUI v2 快照桥优化 | §3.16 地形 dense 高度缓存 + prod-full 跳过宿主高度回填；GUI 300k full p95 101.1→63.4ms（-37.3%），截图复测正常；哈希不变 | ✅ 桥优化有效；⚠️ 300k 仍超 60Hz 预算 |
| v2/v1 依赖解耦 | §3.15 `craft-sim-bevy` 已移除 `craft-sim` 依赖，只依赖共享 kernel+api（纯 Rust/API）+ Bevy/纯 Rust voxel/spatial；所有哈希/测试不变；🟡 GUI/驱动层仍共享同一 SimSnapshot/Event API | ✅ 依赖边界完成解耦 |
| v1/v2 差分 harness | §3.21 新增 `craft-v2-compare` 同场景字段/事件差分；定位并修复阵型排布、出生点/目录、Idle/Moving、Squad 阵型槽位、骑射风筝威胁与指令门控；horse_archer tick300 位置 mean 17.8→8.48m、deaths 28/15→28/19；fire_pot tick30 92/92、fire 8/8；prod-full 哈希 0xe93ddfc9ee3d415a/0xc18f60b7da99fbf0 | ✅ 定位工具与玩法对齐；🔄 按修正口径不再追逐帧/hash，仅修玩法级偏差 |
| GUI 快照导出/投影快路径 | §3.20 SnapshotProjector stride=1/Idle 快路径 + snapshot_sim 纯 Table 查询；§3.21 追加 GUI 关闭逐 tick hash、SpatialHash rebuild_unique、延迟 spatial 重建、ACQUIRE 列式化；GUI 300k full 稳态 p95 **25.18ms**（60Hz 预算内，pack 3.50ms），100k avg6.69ms/p95 7.09ms；headless 300k **19.0ms**；哈希/测试不变 | ✅ 300k GUI 预算达标（macOS）；⚠️ headless 仍慢于 v1 同功能集 |
| 战斗 idle fast-path | §3.19 idle 无目标/无计时单位跳过 rest 逻辑；100k tick 8.99→8.56ms、combat 2.7→2.42ms，哈希/事件不变 | ✅ 低风险收益 |
| full combat contiguous 列切片 | §3.18 `full_combat` 改用 `contiguous_iter_mut()` 直接 Table 列切片，去掉 300k 次 `get_mut(entity)`；combat 300k 10.1→9.2ms（100k 3.0→2.7ms），哈希/事件不变 | ✅ 战斗热循环进一步缓存友好 |
| 快照 store 哈希并行化 | §3.17 固定 4 分片 store digest；prod-full snapshot 300k 6.8→3.0ms、tick 100k 10.2→9.0ms/300k 32.8→28.5ms；新哈希 0xe50df748bcc8da31/0x5106cab0811be4a6，跨模式一致；旧模式哈希不变 | ✅ 全链路延迟进一步下降 |
| 共享内核 crate | §3.14 已新增 `craft-sim-kernel` 纯 Rust 单一事实源（无 Bevy/无渲染/仅 craft-core+serde），v1/v2 共用目录/伤害/弹道/常量，哈希不变；尚余 snapshot/event API crate 抽取 | ✅ 内核边界已收敛；⏳ API crate 待抽 |
| Windows 平台验证 | `a8ba0b1` 复测通过：单测/clippy/构建通过；prod-full Windows 100k `0x8ae60ce249664003` / 300k `0x74511e5d978ff275` 跨进程与 worker/executor/arch 矩阵逐位一致；旧模式 Windows 重复稳定；GUI 统计/画面正常无告警；Windows 300k GUI 96～131ms 记为平台基线，平台内确定性验收口径确认 | ✅ 平台验证通过（性能差异记录为后续优化项） |
| 真实 GUI v2 接入 | §3.12 已贯通真实窗口/渲染循环，§3.21 接入指令/胜负/姿态/战役战斗群 AI/动态地形补丁 MVP；Windows 首轮验证发现并修复哈希计时泄漏与事件缓冲累积 bug；最新 prod-full 哈希 0xd8a21b33de39a03a/0x6c429d30a50b9924；GUI 300k 稳态 p95 24.54ms；`craft-sim-bevy` 22 tests；待 Windows 复测确认确定性与 GUI 统计，Windows 性能基线/跨平台哈希口径待确认 | ⚠️ macOS 全通；Windows 首轮问题已修待复测 |
| 生产玩法全链路（第 2 点） | §3.13 已补齐地形/LOS、steering/flow 预取、Squad 士气/溃逃/共享目标、旋转大剑/重斩/切武器/风筝、弹道/溅射/火场、死亡/事件；能力 marker 组件化 + Squad 13tick 共享目标优化；15 tests、6 配置哈希一致、旧模式哈希不变；100k 10.2ms/300k 32.8ms；未与 v1 字段级哈希对齐 | ✅ 功能类别补齐 + 首轮性能优化；⚠️ 性能/v1 逐字段等价未达 |
| 生产内核迁移进度 | 已接生产 AcquireGrid（§3.9）、Combat 武器档案/windup（§3.10）、SepGrid 网格/碰撞/动量/伤害内核（§3.11，100k/300k affected 1.63M/2.88M，跨模式哈希一致；并完成列切片收集/活跃集合 apply 优化，300k separation 5.85ms≈v1 5.64ms，全部 prod Dataflow multi 比 Direct single -10.2%/-9.5%）；后已通过 §3.13 `--prod-full` 补齐全链路 | ⚠️ 三大内核接入+分离优化，完整迁移/真实 GUI v2 未达标 |

## 5. 最终建议与后续动作

**决策：全量重写 No-Go；v2 分支进入冻结/维护状态，仅保留验证平台；主线按独立 issue 借鉴局部设计（最终决策与治理见 [v2-go-no-go-decision.md](v2-go-no-go-decision.md)、[v2-mainline-followups.md](v2-mainline-followups.md)）。**

建议落到主线的方向（按后续独立 issue 推进，不在本验证分支直接改 `main`）：

1. **能力/蓝图组件化**：在现有纯 Rust 模拟中收敛能力扩展接口与蓝图数据，避免未来飞行、火枪手继续扩展 `UnitKind` 分支（可借鉴 v2 的组件+能力插件模式）；
2. **并行优先的阶段契约（从 v2 复评回流）**：对新增能力明确区分“独立能力评估（互不冲突组件/意图缓冲）”与“共享状态合并（按 SimId 固定顺序）”；热点逐单位阶段用独立写入的并行迭代/固定逻辑分片，避免把所有新逻辑堆进共享可变资源的单一系统；
3. **插件边界与确定性调度契约**：把当前隐藏的阶段顺序/资源所有权写清，保留专用内核作为稳定边界；不为单次重构引入 Bevy 依赖；
4. **快照/表现桥规范化**：继续复用当前快照/投影/worker 通道，并避免并行查询乱序直出；快照按稳定 SimId 稠密索引/固定分块生成；
5. **clean-slate 重新分层的取舍**：采用「热组件稳定 Table + 稀有/能力 SparseSet + 阶段内固定分片 + 独立能力域 system 级并行 + 可选意图/快照层」；Dataflow/意图层只在重位置读负载且规则语义允许时启用，不作为默认重写理由；
6. **GUI 共享池隔离/预算**：共享池竞争 p95 可放大 1.7～2.2 倍；全私有池用 `Query::contiguous_iter_mut()` 直写 Table 列切片可保留吞吐（w4 无竞争≈共享），2-worker 私有池在本机 4 渲染并发下近乎隔离且强竞争下 p95 优 23%～47%，但无竞争慢 32%～37%；**真实 v1 轻帧 p95 +3.3% 但重帧 +55.5%/连续 +35.9%**——私有 Rayon StagePool 只隔离全局队列，不免疫 4P 核 CPU 争抢；v1/v2 GUI worker 都必须做线程预算、渲染帧限流/核心隔离，并以 p95 门禁；
7. **生产内核迁移继续**：已接入 AcquireGrid/Combat/SepGrid（§3.9-§3.11）并完成 `--prod-full` 全链路（§3.13：地形/LOS/steering+flow 预取/Squad/技能/弹丸/火场/死亡/事件）；下一步优化全链路性能（acquire/combat/snapshot 列式化）、对齐 v1 字段级哈希/剩余 Squad 行为，并优化 GUI v2 300k full 预算；
8. **真实 GUI 集成验证**：已用 `craft-app` 真实窗口校准 v1 SimWorker 60fps 基线（100k/300k sim p95 7.7/19.8ms，4 worker 最优，300k 已占 tick ~58%～63%）；下一步需在真实 GUI 窗口中接入/切换 v2 contiguous 私有池 SimBackend，并继续生产内核同功能集/语义/哈希对照；
9. **保留 v2 PoC/探针**：`v2/bevy-poc` 仅作为研究与实验分支；后续验证需先复用生产内核并实现同功能集/同场景字段级对照，并补齐快照、Acquire/Combat/Projectile/Fire、GUI worker 池竞争等验证后再申请 Go/No-Go。

### 5.1 若继续 v2：必须遵守的并行契约

- **阶段内并行优先于系统级并行**：因果链阶段（Acquire→Movement→Separation→Combat→Snapshot）主要靠 `Query::par_iter_mut`/`par_iter` 或纯 Rust 内核 + `ComputeTaskPool::scope`；`MultiThreadedExecutor` 只能重叠访问集确实不相交的系统，不能拆分共享 `SimPose` 的单阶段。
- **固定逻辑分片/归约顺序**：分片数（如 separation 的 4）与 worker 数解耦；每分片局部结果按固定分片序号与 SimId 顺序合并，确保重复运行与不同线程数逐位一致。
- **能力插件分离写**：未来 Flying/Firearm/Burning 等系统只读共享状态、写各自能力组件/意图缓冲；若必须修改 `SimPose`/`SimHealth`，通过意图组件或确定顺序的 resolver 合并，避免直接并行写共享热门组件。
- **消除伪共享资源**：当前 PoC 的系统都写同一个 `ResMut<StageDurations>`；在并行调度下这会制造 ResMut 冲突，后续应为插件使用独立统计资源/关闭统计或显式 scope 内计时，不把调试统计放进权威并行约束。
- **快照顺序与哈希**：不得依赖 `par_iter` 输出顺序；用稳定 SimId 索引/有序分块；FNV 串行哈希会成为 Amdahl 瓶颈，需设计可并行归约的确定性哈希（如记录级哈希并行 + 固定顺序折叠）并明确哈希口径变更。
- **全局池预算**：`ComputeTaskPool` 是进程级全局池；headless 独占较简单，GUI 中模拟 worker 与主 App/渲染可能竞争；需固定线程预算并测试 p95，必要时热点内核回退到专用确定性 StagePool 或复用紧凑 SoA，而不是嵌套等待全局池。

## 6. 复现方式

```bash
# 构建 PoC
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-poc
# 串行基线（workers=1）与并行（workers=4；可选 --executor multi）
target/release/craft-v2-poc --scene scenes/alpha_100k.ron --ticks 200 --workers 1
target/release/craft-v2-poc --scene scenes/alpha_100k.ron --ticks 200 --workers 4
target/release/craft-v2-poc --scene scenes/alpha_300k.ron --ticks 200 --workers 4 --executor multi
# 运行测试（含 1/2/4/8 worker 与 MultiThreadedExecutor 哈希一致）
cargo test --offline -p craft-sim-bevy
# clean-slate 分层/组件存储探针
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native
target/release/craft-v2-native --scene scenes/alpha_300k.ron --ticks 200 \\
  --workers 4 --executor multi --arch dataflow --kernels par --caps mix --aim-work 16
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native --features native-cap-table
# GUI/共享 ComputeTaskPool 竞争探针
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-pool-probe
target/release/craft-v2-pool-probe --scene scenes/alpha_100k.ron --ticks 200 \\
  --workers 4 --executor multi --arch direct --kernels par --pool shared \\
  --load on --load-mode pool --burn-iters 1000000 --render-tasks 4
# 依赖边界检查
cargo tree --offline -p craft-sim-bevy -e normal --format '{p}' | rg -i 'bevy_render|bevy_winit|bevy_asset|bevy_audio|wgpu|winit'
```

本报告为 macOS 本地验证结论；验证分支 `v2/bevy-poc` 未合并 `main`。

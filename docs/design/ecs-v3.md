# Craft-rs Bevy ECS v3 模拟侧架构 RFC（Phase 0）

- 关联 issue：#138（重启 Bevy ECS 模拟侧重设计）
- 前序评估：#71 / `v2/bevy-poc`（全量迁移 No-Go，经验与失败实验见 `docs/design/v2-go-no-go-decision.md`）
- 同期主线路线：#134 / #135（`SimWorld` SoA 热列镜像与热冷拆分，允许新稳定哈希）
- 状态：Phase 1.1–2.14 完成核心模拟循环/指令姿态/地形与碰撞/避让侧表/手动接管/卡死闭环/地形摘要/状态哈希 v7/流场 due-tick 预取/基准口径审计，Phase 2.15 补齐开局即接触的交战期基准场景与 Combat/Projectile 交战性能修复，Phase 2.16 重排交战场景使近战首 tick 多单位接战并新增弓箭/高抛弓对射专项场景，Phase 2.17 逐场景核对并修复弓箭手射程/站位与开火参与度诊断（见第 11–29 节）；不替换主线模拟，不阻塞 #134/#135
- 原型 crate：`crates/craft-sim-ecs`（仅 `bevy_app` + `bevy_ecs` + `bevy_tasks`，无渲染/winit/`craft-sim` 依赖）

## 1. 背景与重新探索的理由

v2 评估已证明“把完整模拟用 Bevy ECS 重写”在旧实现下没有稳定性能优势：Windows 100k/300k 慢于主线，组件 Table/SparseSet 选型敏感，共享 `ComputeTaskPool` 与 GUI 渲染竞争导致 p95 恶化，双实现维护成本高。但 v2 的结论针对旧 PoC 的具体实现，不是对 ECS 数据模型的永久否定。

当前重启有两点新前提：

1. **模拟侧已进入结构性重构阶段**：`Unit` 大结构体中热/冷字段混杂，主线已开始用 `UnitHotColumns`（pos/team/alive/radius/knockback）手写 SoA 镜像并计划逐步迁移权威存储；继续手写热列、镜像与侧表会持续增加维护复杂度。
2. **允许使用新的稳定 `state_hash`**（#134 起）：不再需要与旧 v1 逐位兼容，可以重新设计组件列布局、遍历/归约顺序与哈希 schema；但仍必须保证同平台、同输入、重复运行、独立进程、不同 worker 数下逐位一致。

Bevy ECS 的合理价值不是“自动变快”，而是把以下模式变成原生机制：

- 热组件稳定 Table + 稀有/能力组件 SparseSet/侧表，避免大结构体每次加载冷字段；
- 组件查询与插件/SystemSet 边界表达阶段依赖，减少 `SimWorld` 单体；
- `Query::contiguous_iter_mut()` / 稳定 `SimId` 稠密索引提供连续列切片，与纯 Rust 热内核衔接；
- 未来新兵种/能力按组件 + 插件扩展，避免持续扩散 `match UnitKind`。

## 2. 核心决策

| 编号 | 决策 | 内容 |
| --- | --- | --- |
| D1 | 依赖边界 | 新增 `craft-sim-ecs` 原型 crate，只依赖 `bevy_ecs`/`bevy_app`（按需 `bevy_tasks`）与纯 crate `craft-core`/`craft-sim-api`/`craft-sim-kernel`；不依赖 `craft-sim`/`craft-app`/渲染/winit；其他纯算法 crate 保持 Bevy-free |
| D2 | 固定 tick | 自定义 `SimTick` Schedule，由调用方显式 `world.run_schedule(SimTick)` 或 `step_fixed_tick` 手动驱动；不使用 `FixedUpdate`/墙钟，不依赖 `SubApps::update`/HashMap 迭代顺序 |
| D3 | 显式阶段链 | `SimSet` 显式 `.chain()`：`TickBegin -> AiDecision -> ValidateTargets -> Acquire -> Movement -> Separation -> Combat -> Projectile -> Fire -> Snapshot -> TickEnd`；Schedule ambiguity/hierarchy detection 设为 Error |
| D4 | 组件模型 | 稳定热组件全部普通单位共享（单一热 Table archetype）；稀有/能力状态使用 `#[component(storage = "SparseSet")]` 或 `SimId` 侧表；高频状态放字段枚举而非 marker 组件 |
| D5 | 热内核边界 | `SepGrid`/`AcquireGrid`/`SpatialHash`/`FlowField`/流场预取/弹道/DDA 继续用纯 Rust Resource/函数实现；ECS 只提供连续列切片/稳定 SimId 视图，不把空间算法改写成 Entity Query |
| D6 | 确定性并行 | 阶段内并行使用私有 `TaskPool` + 固定逻辑分片，或基于 `Query::contiguous_iter_mut()` 的连续列切片内核；禁用共享 `ComputeTaskPool` 上的 `Query::par_iter*` 热路径；`workers=1/2/4/8` 结果必须一致 |
| D7 | ID 与哈希 | `UnitId`/`SimId` 与 `Entity` 分离，`Entity` 不进入哈希/排序/回放；快照与 v3 哈希按 `SimId` 升序（后续可固定分块并行哈希 + 固定顺序折叠） |
| D8 | 表现/工具 | 无头工具与 GUI 共用同一 SimApp/Schedule；GUI 仍由独立 worker 线程持有模拟 World，通过通道交换指令与快照，渲染层只读 |
| D9 | 渐进迁移 | 先做 Movement + Separation + Snapshot 垂直切片与 A/B；未达性能/确定性门槛不替换主线，只回流局部设计 |

## 3. 数据模型（Phase 0 组件表）

### 3.1 稳定热组件（Table）

所有普通单位固定拥有同一组热组件，保持单一热 Table archetype，避免每 tick archetype 迁移。

| 组件 | 字段（Phase 0） | 说明 |
| --- | --- | --- |
| `SimIdentity` | `sim_id: UnitId`, `team: TeamId`, `kind: UnitKind`, `radius: f32` | 身份与只读基础属性；`kind` 仅作为数据/表现 tag；最大生命/武器/速度等查 `StaticCatalog` |
| `SimPose` | `pos: Vec3`, `yaw: f32` | 权威位置/朝向 |
| `SimMotion` | `momentum: Vec2`, `knockback: Vec2`, `stagger: f32`, `charge: f32` | 运动/冲量/冲锋热状态 |
| `SimOrderState` | `state: UnitState`, `order_target: Option<Vec2>`, `target: Option<UnitId>`, `squad: Option<SquadId>`, `manual_order: bool` | 指令/目标/状态机；状态用字段而非 marker 组件 |
| `SimHealth` | `hp: f32` | 当前生命；max_hp 在静态目录 |
| `SimCombat` | `attack_cooldown`, `attack_phase`, `windup_timer`, `windup_total`, `windup_target` | 普通攻击前摇/冷却状态 |
| `SimLod` | `stride: u8`, `phase: u8` | 模拟 LOD 步长/错峰相位 |

### 3.2 稀有/能力组件（SparseSet 或侧表）

| 组件 | 存储 | 说明 |
| --- | --- | --- |
| `Burning` | SparseSet | 火场灼烧剩余/比例 |
| `RoseKnightSkill` | SparseSet | 旋转大剑/重斩状态 |
| `HorseArcherState` | SparseSet | 双武器模式、换武器进度、风筝目标 |
| `SkirmisherState` | SparseSet | 临时避让/风筝覆盖 |
| 未来 `Flying` / `Firearm` 等 | SparseSet 或独立 Resource 侧表 | 通过能力插件扩展，不污染热 Table |

实测原则（沿用 v2 经验）：**不要把能力组件批量改成 Table**；v2 探针中仅把 4 个能力组件从 SparseSet 改为 Table 就导致 100k/300k tick 退化 +84%/+92%、separation +142%/+166%。Phase 0 单测 `sparse_ability_components_keep_hot_table_layout` 已验证 `Burning` 等 SparseSet 组件增删不改变热 Table ID。

### 3.3 资源（Resource）

- `SimClock { tick, dt }`：固定 tick 计数，不读墙钟；
- `SimIndex`：`UnitId -> Entity` 稠密映射，`Entity` 不进入排序/哈希/回放；
- `EcsSnapshotBuffer { units, state_hash }`：按 `SimId` 升序快照与 v3 哈希；
- Phase 1 计划加入：`StaticCatalog`、`SimNav`（NavGrid/FlowField/FlowPrefetch）、`SepScratch`、`AcquireScratch`、`SimRngRegistry`（按 SimId 派生独立流）、`StageDurations`（仅诊断、不参与哈希）。

## 4. 组件访问矩阵（初稿）

| 阶段 | 读取组件 | 写入组件 | 备注 |
| --- | --- | --- | --- |
| AI / ValidateTargets | `SimIdentity`, `SimOrderState`, `SimPose` | `SimOrderState` | 小队/战斗群可先用 Resource 结构，Phase 2 再评估组件化 |
| Acquire | `SimIdentity`, `SimPose`, `SimOrderState` + `AcquireGrid` | `SimOrderState.target` | 网格重建用连续列切片/纯内核，不逐 Entity Query 邻居 |
| Movement | `SimIdentity`, `SimPose`, `SimMotion`, `SimOrderState`, `SimLod` + `FlowField` Resource | `SimPose`, `SimMotion`, `SimLod` | 生产 steering/flow 内核以连续切片运行 |
| Separation | `SimIdentity`, `SimPose`, `SimMotion` + `SepScratch` | `SimPose`, `SimMotion` | 直接读组件列，不再每 tick 构造 `SepUnit` 大数组 |
| Combat | `SimIdentity`, `SimPose`, `SimHealth`, `SimCombat`, `SimOrderState` + `Target` | `SimCombat`, `SimHealth` | 能力组件（SparseSet）通过独立 Query/侧表处理 |
| Projectile | 只读单位查询/空间网格 + 弹丸缓冲 | 弹丸缓冲/事件 | 弹丸是否 ECS 实体留到 Phase 2 实测 |
| Fire | `Burning`（SparseSet）、`SimHealth`、火场缓冲 | `Burning`, `SimHealth` | 通过 SparseSet 只访问灼烧单位 |
| Snapshot | 全部只读列 + `SimIndex` | `EcsSnapshotBuffer` | 按 `SimId` 升序，不依赖查询顺序 |

## 5. 确定性、并行与哈希契约

### 5.1 Schedule 与顺序

- `SimTick` Schedule 采用显式 `SimSet` `.chain()`，插件不得依赖插入顺序或 Query 输出顺序；
- `ScheduleBuildSettings` 的 `ambiguity_detection` 与 `hierarchy_detection` 设为 `Error`，任何并行/顺序歧义在测试/CI 中直接失败；
- 固定 tick 不依赖渲染帧率、墙钟或 `Time<Fixed>`。

### 5.2 数据并行

- 阶段内数据并行（Movement/Separation）首选 **私有确定性 TaskPool + 固定逻辑分片**，或 `Query::contiguous_iter_mut()` 拿到单一热 Table 的连续列切片后交给纯 Rust 内核；
- 逻辑分片数与物理 worker 数解耦，分片区间与归约顺序只依赖输入长度和分片编号；
- 不使用全局 `ComputeTaskPool` 上的 `Query::par_iter*`；如未来使用 Bevy `TaskPool` 必须是私有池并单独做与渲染竞争 p95 测试；
- `MultiThreadedExecutor` 仅用于访问集确实不相交的独立能力/意图系统，不指望它并行同组件因果阶段。

### 5.3 v3 状态哈希

允许与 v1 不同，但必须版本化并满足同平台确定性：

- Phase 0 占位实现：`ECS_STATE_HASH_VERSION = 3`，对按 `SimId` 升序的 `EcsUnitSnapshot` 字段做 FNV-1a 64；
- Phase 1 正式契约：按稳定 `SimId` 稠密索引分块计算 per-record 哈希，再固定顺序折叠；并行哈希不得依赖块完成顺序；
- 诊断/墙钟/统计字段不得进入哈希；`state_hash` schema 变化需更新测试/文档/性能基线；
- 行为对照优先于旧 hash：用伤亡统计、事件序列、位置分布、胜负、额外场景回归对比 v1。

## 6. 当前主线基线与 Phase 1 A/B 方案

### 6.1 对照基线（2026-12-25 主线记录）

- Windows Ryzen 7 6800H（#130 5 轮交替中位，headless 200 tick）：
  - 10k ~1.80ms、100k ~7.17ms、300k ~23.51ms、500k ~40.56ms；
  - 主要阶段：movement/separation 占 75%～80%；acquire ~0.8/2.8/4.7ms，combat ~0.36/1.29/2.08ms；
- macOS M4（#130 / 历史记录）：100k ~2.25ms、300k ~7.32ms、500k ~12.55ms；
- GUI Windows 100k 默认/近景 `sim_ms` ~16.95/17.30ms，300k ~37.23ms，500k ~60.23ms；GPU 渲染默认 `GpuCompute`，CPU `pack_ms` ~2～6ms，GPU compute 非瓶颈。

### 6.2 Phase 1 垂直切片范围

1. **接入场景与单位生成**：复用 `craft-sim-api`/`craft-sim-kernel` 的兵种目录、场景配置与 SIB 规则；首版直接使用 `alpha_10k/100k/300k/500k` 场景（可复用/搬运 v2 scene loader 后精简）；
2. **Movement + Separation + Snapshot**：
   - Movement：保留现有流场采样/steering/地形约束内核，通过 `SimPose`/`SimMotion`/`SimOrderState`/`SimLod` 连续列切片调用，接入固定分片私有池；
   - Separation：复用 `SepGrid` 链式桶/稀疏累积确定性内核，输入直接读组件列（不构造 `SepUnit` 临时数组），输出原位写回；
   - Snapshot：按 `SimId` 升序读取热组件列输出 v3 快照/哈希，不读 SparseSet 能力组件；
3. **无头 runner**：输出与 `craft-tools` 对齐的 JSON（`tick_ms`、`stage_ms`、`state_hash`、`RSS`、workers 曲线），支持 `--workers 1/2/4/8`；
4. **A/B 脚本**：同机交替运行 v1（当前主线 release `craft-tools`）与 v3（`craft-sim-ecs` runner），默认 200 tick、多轮中位，覆盖 10k/100k/300k/500k；记录平台/构建配置/场景/声明。

### 6.3 测量指标与门槛

- 主指标：tick avg/p50/p95/p99/max、stage_ms（movement/separation/snapshot）、RSS、worker 扩展曲线；
- 小场景（10k/100k）禁止回退；300k/500k 目标不低于当前主线，并争取降低 `movement`/`separation` 阶段耗时与 p95；
- GUI 竞争测试：`CRAFT_PERF_LOG`/worker 并发场景下 `sim_ms` p95 不恶化（Phase 3 完整接入后）；
- 确定性：`workers=1/2/4/8`、重复运行、独立进程新 hash 逐位一致；额外场景行为/统计对照通过；
- 依赖：`cargo tree -p craft-sim-ecs -e normal` 不含 `bevy_render`/`bevy_winit`/`bevy_asset`/`bevy_audio`/`wgpu`/`winit`；`craft-tools`/`craft-sim` 不新增 Bevy 依赖。

## 7. 分阶段计划

| 阶段 | 内容 | 出口标准 |
| --- | --- | --- |
| Phase 0（本次） | RFC、组件矩阵、`craft-sim-ecs` 骨架（组件/资源/Schedule/快照占位/机制单测） | `cargo test -p craft-sim-ecs` 通过；SparseSet 热 Table 不变量单测通过；无渲染依赖 |
| Phase 1 | Movement + Separation + Snapshot 垂直切片，复用生产内核；无头 runner 与 v1 A/B | 100k/300k/500k 性能不低于主线（目标改善），10k/100k 无回退，1/2/4/8 确定性通过 |
| Phase 2 | 补齐 Acquire/Combat/Projectile/Fire/AI/能力组件，完整玩法语义与行为对照 | 四档与额外场景行为/统计一致，新 hash 稳定；组件布局/SparseSet/热点剖析记录 |
| Phase 3 | GUI worker 接入、池预算/渲染竞争 p95、最终 Go/No-Go | GUI sim_ms/p95 达标；形成继续迁移或仅回流局部设计的结论 |

## 8. 风险与约束

- **不要重蹈 v2 覆辙**：不要用共享 `ComputeTaskPool` 跑热路径 `par_iter`；不要把能力组件批量 Table 化；不要把空间网格改写成 Entity 逐邻居 Query；
- **热 Table 单一化**：任何每 tick 增删组件（状态 marker/临时效果）都会破坏连续切片；动态死亡也需批量/延迟清理；
- **大结构体迁移成本**：Phase 1 先用同一批生产内核验证列布局/调度收益，再逐步迁移更多阶段；不追求一次替换 `craft-sim`；
- **哈希迁移**：新 v3 hash 与旧记录不兼容，需在测试/文档/性能基线中标注版本并保留旧基线对照；不能把墙钟/统计写入哈希；
- **小场景敏感性**：10k/100k 对线程池/代码布局/内联敏感，所有 PR 必须做小场景无回退验证；
- **窗口/平台差异**：Windows 是主要压力平台，A/B 需在 macOS 与 Windows 分别同机对比，不跨平台比较绝对数值。

## 9. 参考

- Bevy v2 Go/No-Go 决策：`v2/bevy-poc` 分支 `docs/design/v2-go-no-go-decision.md`
- Bevy v2 RFC 与共享池/组件布局实测：`v2/bevy-poc` 分支 `docs/design/bevy-v2.md`、`docs/design/bevy-v2-pool-contention.md`
- [模拟层数据导向重构 #134](https://github.com/bieyuanxi/craft-rs/issues/134)
- [主线 Windows 基线 #129](https://github.com/bieyuanxi/craft-rs/issues/129) / [combat 优化 #130](https://github.com/bieyuanxi/craft-rs/issues/130)
- [Windows 渲染 GPU Compute 剖析 #119](https://github.com/bieyuanxi/craft-rs/issues/119)

## 10. Phase 1 垂直切片首轮试验结果（2026-12-25）

已落地 `crates/craft-sim-ecs/src/{scene,movement,separation}.rs` 与 headless 二进制 `craft-ecs-bench`：

- `scene.rs` 直接解析现有 `alpha_*.ron` 部署（兵种/数量/阵型/目标/地图/LOD 配额），构建平坦 NavGrid 与按唯一目标格预计算的共享 FlowField；
- `movement.rs` / `separation.rs` 均通过 `Query::contiguous_iter_mut` 取得连续热 Table 列切片，使用私有 `bevy_tasks::TaskPool` + 固定逻辑分片（movement 64 分片、separation 4 分片固定归约顺序）；未使用全局 `ComputeTaskPool`；
- `craft-ecs-bench` 输出与 `craft-tools --headless` 对齐的 `tick_ms` / `stage_ms` / 新 v3 `state_hash` / `build_ms`。

首轮 macOS M4 release 单次结果（workers=4，200 tick；详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase1.md`](../perf/records/2026-12-25-ecs-v3-phase1.md)）：

| 场景 | tick avg | movement avg | separation avg | snapshot avg |
| --- | ---: | ---: | ---: | ---: |
| 10k | 0.489 ms | 0.076 ms | 0.246 ms | 0.152 ms |
| 100k | 3.574 ms | 0.285 ms | 1.796 ms | 1.476 ms |
| 300k | 11.383 ms | 0.800 ms | 6.025 ms | 4.539 ms |
| 500k | 18.406 ms | 1.297 ms | 9.472 ms | 7.615 ms |

- 确定性：10k/100k 1/2/4/8 worker 200 tick 哈希一致；300k/500k 1/4 worker 50 tick 哈希一致；
- 目前仅简化 movement/separation 内核，无 Acquire/Combat/AI/Projectile/Fire/完整 steering，且 `tick_ms` 包含 snapshot；不能直接与主线完整 tick 做等价对比；
- 初步发现：
  1. 连续列切片的简化 movement 很快（100k 0.285ms），证明热 Table 列访问与私有分片路径成立；
  2. 简化 separation 明显慢于主线（100k 1.80 vs 1.14ms，500k 9.47 vs 4.00ms），需要移植生产 SepGrid 热冷拆分/单态化/稀疏累积优化，而不是停留在首版通用写法；
  3. 普通 Query 写 `Vec<EcsUnitSnapshot>` 后全量排序的 snapshot 成本过高（500k 7.62ms vs 主线 2.05ms），Phase 1.1 必须改为按 `SimId` 稠密索引/有序列分块输出与并行哈希。

结论：**架构可行，继续推进**；下一轮优先做 separation 生产内核移植与 SimId 有序列快照/哈希，再执行同口径多轮交替 A/B 后评估 Go/No-Go。

## 11. Phase 1.1 优化结果（2026-12-25）

在 Phase 1 首轮发现 separation/snapshot 瓶颈后，保持 ECS 架构不变完成第二轮优化（详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase1-1.md`](../perf/records/2026-12-25-ecs-v3-phase1-1.md)）：

- **Separation 生产热路径移植**：每 tick 从热 Table 列切片抽取紧凑 `SepUnit { pos, radius }` 数组（供候选对随机访问；直接对多个组件列做随机访问会放大 cache miss，这是对 6.2 原计划的实测修正）；链式桶网格按稠密索引单遍构建；格宽 >= 2*max_radius 时走 4 邻格压缩路径、否则 12 邻格，`const N` 单态化；内部格线性邻格偏移 + 单单位格快速路径；非重叠对筛选强制内联、重叠结算 out-of-line；活跃单位位图按稠密索引升序写回；
- **Snapshot/哈希快路径**：独占系统直接读连续列切片写快照，热 Table 已按 `SimId` 有序时跳过排序；每 tick 不再计算 FNV 哈希，基准只在最终 tick 调用一次 `update_state_hash`（并单独报告 `hash_ms`），与主线口径对齐；runner 新增 `sim_ms`（不含 snapshot）；
- **同机交替 3 轮中位（macOS M4 release，200 tick，workers=4）**：

| 场景 | v3 tick_ms（含 snapshot） | v3 sim_ms | v3 separation | v3 snapshot | v1 tick_ms（不含 snapshot） | v1 separation | v1 snapshot |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.288 ms | 0.256 ms | 0.175 ms | 0.032 ms | 0.573 ms | 0.124 ms | 0.037 ms |
| 100k | 1.754 ms | 1.418 ms | 1.135 ms | 0.339 ms | 2.023 ms | 0.849 ms | 0.404 ms |
| 300k | 3.847 ms | 2.876 ms | 2.125 ms | 0.971 ms | 6.169 ms | 2.299 ms | 1.218 ms |
| 500k | 6.216 ms | 4.577 ms | 3.364 ms | 1.639 ms | 10.476 ms | 3.870 ms | 2.030 ms |

- 相比 Phase 1 首轮：500k `tick_ms` 18.406→6.216ms（-66.2%），separation 9.472→3.364ms（-64.5%），snapshot 7.615→1.639ms（-78.5%）；100k `tick_ms` 3.574→1.754ms（-50.9%）；
- 确定性：四档 200 tick 的 workers=1/2/4/8 或 1/4 哈希一致，且与 Phase 1 首轮四档哈希逐位相同；
- 需谨慎解读：v3 movement 仍为简化内核，缺少 Acquire/Combat/AI/Projectile/Fire，且与主线运动轨迹不同导致分离候选密度不同；10k/100k separation 仍略慢于主线（固定分片任务启动开销）；下一步 Phase 2 补齐完整系统并优化小规模阈值/分片策略后再做 Go/No-Go 完整 A/B。

## 12. Phase 2.0 基础战斗闭环试验（2026-12-25）

在 Phase 1.1 基础上首次接入 Acquire / Combat / Projectile（详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-0.md`](../perf/records/2026-12-25-ecs-v3-phase2-0.md)）：

- **Acquire**：32m 阵营粗网格 + 中心环最近敌人 + 小队共享目标（stride=13 错峰刷新）；`SimSquads` 记录队长稠密行号与成员区间，队长阵亡后重选；大场景（>=32,768 单位）使用私有 `TaskPool` 4 固定分片并行重建桶并按分片顺序合并，100k 200t 并行前后哈希一致；
- **Combat**：连续列切片只读快照 + 顺序决策；近战前摇/命中、远程弹道（`craft-sim-kernel` 低伸/高抛/散布/长箭系数）生成 `SimProjectile`；伤害统一进稀疏 `DamageQueue`，死亡单位保持热 Table 行、仅 `hp=0/state=Dead`，Snapshot 过滤死亡；
- **Projectile**：活跃弹丸存在时重建 4m 细网格，子步扫掠命中、平坦地面命中、直接/溅射伤害；
- **确定性**：10k/100k/300k/500k 的 1/4 worker 哈希一致（100k 200t 1/2/4/8 也一致）；新增弓手 200 tick 交战测试通过；
- **性能（同机交替 3 轮中位，200 tick，workers=4）**：

| 场景 | v3 tick_ms（含 snapshot） | v3 sim_ms | v3 acquire | v3 movement | v3 separation | v3 combat | v3 projectile | v3 snapshot | v1 tick_ms | v3 阵亡 | v1 阵亡 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.416 | 0.377 | 0.082 | 0.075 | 0.173 | 0.038 | 0.000 | 0.039 | 0.576 | 25 | 96 |
| 100k | 2.810 | 2.389 | 0.342 | 0.281 | 1.141 | 0.351 | 0.258 | 0.421 | 2.024 | 88 | 95 |
| 300k | 6.834 | 5.677 | 1.059 | 0.765 | 2.100 | 0.989 | 0.744 | 1.155 | 6.148 | 253 | 589 |
| 500k | 11.175 | 9.248 | 1.801 | 1.241 | 3.284 | 1.647 | 1.261 | 1.928 | 10.475 | 426 | 683 |

- 当前缺口：仍未接入完整 AI/士气/溃逃/能力/火场/地形高度与视线/完整 steering；v3 比主线慢的主要阶段已定位为 projectile 网格重建、combat 串行快照、acquire 与 10k/100k separation 小场景启动开销；未通过 Go/No-Go 门槛；
- 下一步 Phase 2.1：Projectile 复用 Separation 网格（含位移 slack）或增量索引；Combat 列式/活跃集合优化；补齐完整玩法语义后做完整多轮 A/B 与 GUI worker 竞争测试。

## 13. Phase 2.1 热路径优化结果（2026-12-25）

针对 Phase 2.0 定位的 projectile/combat/acquire 开销完成三项语义保持优化（详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-1.md`](../perf/records/2026-12-25-ecs-v3-phase2-1.md)）：

- **Projectile 复用 Separation 网格**：删除每 tick 重建的 500k 稠密 `ProjectileGrid`；`SepScratch` 暴露链式桶网格与 `grid_tick`，弹丸查询按 `SEP_MAX_SPEED*dt + 1e-3` 位移 slack 扩大 AABB，再用当前 `SimIdentity/SimPose/SimHealth` 列切片精确过滤；500k projectile **1.261→0.008ms（-99.3%）**；
- **Combat 去全量快照 + 惰性冷却 + 动作缓冲**：只读列切片直接决策（目标通过 `SimDenseIndex` 读目标列），`CombatAction` 仅记录变化单位并单遍应用；按 `UnitKind` 缓存攻击距离数组；500k combat **1.647→1.013ms（-38.5%）**，100k **0.351→0.205ms**；
- **Acquire 仅写回变化小队成员区间**：500k assign 0.42→**0.001ms**，acquire 1.801→**1.369ms**；
- **结果与确定性**：四档 200t 哈希与 Phase 2.0 逐位相同（10k `0x1d3946...`、100k `0x17064b...`、300k `0x76179a...`、500k `0x358c8b...`）；10k/100k 200t w1/2/4/8、300k/500k 100t w1/4 一致；
- **同机交替 3 轮中位（200t，workers=4）**：

| 场景 | v3 tick_ms（含 snapshot） | v3 sim_ms | v3 acquire | v3 movement | v3 separation | v3 combat | v3 projectile | v3 snapshot | v1 tick_ms | v1 tick+snap | v3 阵亡/v1 阵亡 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.391 | 0.353 | 0.071 | 0.074 | 0.172 | 0.026 | 0.000 | 0.039 | 0.575 | 0.612 | 25/96 |
| 100k | 2.313 | 1.892 | 0.255 | 0.278 | 1.140 | 0.205 | 0.003 | 0.421 | 2.027 | 2.431 | 88/95 |
| 300k | 5.406 | 4.250 | 0.787 | 0.755 | 2.094 | 0.594 | 0.005 | 1.164 | 6.179 | 7.396 | 253/589 |
| 500k | 8.959 | 6.978 | 1.369 | 1.248 | 3.322 | 1.013 | 0.008 | 1.984 | 10.497 | 12.526 | 426/683 |

- 仍需注意：v3 缺少完整 AI/士气/能力/火场/地形/steering，不能据此判定整体玩法收益；100k separation（1.140 vs 0.853ms）与 combat（0.205 vs 0.086ms）仍慢于主线；下一轮继续优化小图 separation/combat 活跃集，并进入 Phase 2.2 补齐完整玩法语义后再做正式 Go/No-Go。

## 14. Phase 2.2 追击/停步交战与火场 Burning（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-2.md`](../perf/records/2026-12-25-ecs-v3-phase2-2.md)：

- **Movement 追击/停步**：读取本 tick Acquire 的 `dense_pos/dense_alive/dense_team` 与 `SimDenseIndex`，有效目标进入 `attack_range` 即停步并面向目标，否则直接朝目标移动（受限 `NavGrid` 滑动约束）；无目标继续使用共享流场移动；不新增位置快照；
- **火油罐/火场/Burning SparseSet**：`FirePot` 命中生成 1.5m 爆燃 + 2.8m/4s 火场；新增 `SimSet::Fire` 阶段复用分离网格查询候选，每 0.125s 刷新 `Burning`（SparseSet）组件，0.5s 跳 4 点远程伤害、1.5s 余烬，到期/死亡移除组件；`Burning` 字段扩展为整数 tick 状态 + 展示字段；
- **验证**：新增 `phase22_firepot_ignites_burning_and_is_worker_deterministic` 测试；tests 6 passed；clippy/fmt/perf_records 通过；`fire_pot_demo` 92 单位 120t fire 阶段 0.0053ms；`alpha_100k_all_kinds` 100,784 单位 200t 冒烟无 panic；
- **性能（同机交替 3 轮中位，200t，workers=4）**：

| 场景 | v3 tick_ms（含 snapshot） | v3 sim_ms | v3 acquire | v3 movement | v3 separation | v3 combat | v3 projectile | v3 snapshot | v1 tick_ms | v1 tick+snap | v3 阵亡/v1 阵亡 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.381 | 0.343 | 0.072 | 0.075 | 0.160 | 0.026 | 0.000 | 0.039 | 0.574 | 0.611 | 24/96 |
| 100k | 2.321 | 1.898 | 0.255 | 0.282 | 1.140 | 0.207 | 0.003 | 0.423 | 2.033 | 2.436 | 74/95 |
| 300k | 5.425 | 4.263 | 0.795 | 0.764 | 2.089 | 0.595 | 0.005 | 1.161 | 6.169 | 7.382 | 220/589 |
| 500k | 8.922 | 6.954 | 1.384 | 1.247 | 3.307 | 1.003 | 0.007 | 1.968 | 10.526 | 12.557 | 363/683 |

- 确定性：10k/100k 200t、300k/500k 100t 的 workers 1/4 哈希一致；100k 200t 1/2/4/8 一致；alpha 场景不含 FirePot 故 fire_avg≈0；行为变化导致 v3 哈希进入 Phase 2.2 新基线；
- 仍缺：玫瑰骑士/弓骑兵/风筝能力（SparseSet 状态组件）、士气/溃逃与 AI 层级、地形高度/视线/raycast、完整阵型/steering/冲锋；`Burning` 暂未纳入快照/哈希 schema；下一步 Phase 2.3 补齐剩余能力与士气/指令后再做正式 Go/No-Go。

## 15. Phase 2.3 玫瑰骑士/弓骑兵 SparseSet 能力（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-3.md`](../perf/records/2026-12-25-ecs-v3-phase2-3.md)：

- **特殊能力组件**：扩展 `RoseKnightSkill`（spin/heavy 计时冷却）与 `HorseArcherState`（弓/短剑切换计时、风筝威胁/滞回/锚点）；新增 `SimSpecialUnits` 记录特殊单位 id，scene/spawn_unit 插入对应 SparseSet 组件；
- **玫瑰骑士**：旋转大剑 3.6m 范围伤害（1.5×、6s CD、0.65s 锁普攻）与玫瑰重斩（2×、4.5s CD）；复用分离网格查询旋转范围；暂未实现击退/失调/士气冲击；
- **弓骑兵**：2.2m 切短剑/3.0m 切回弓（0.30s 换武器锁定）；新增 `skirmish::update_skirmishers` 在 Movement 中先于主移动运行，4t 错峰威胁缓存 + 9m→14m 滞回后撤 + 18m leash + 受阻停步，主移动跳过 HorseArcher；暂未接入移动射击散布惩罚；
- **热路径隔离**：特殊能力放入独立 `special_combat_system`（与基础 combat 链式执行，无特殊单位立即返回），避免普通兵种 500k 热循环退化；alpha 四档哈希与 Phase 2.2 逐位相同、性能持平（500k 9.04ms、100k 2.33ms、combat 0.988ms@500k）；
- **能力演示/全兵种**：`rose_knight_spin_demo` 160t 阵亡 4→22、场均 tick 0.022–0.025ms、w1/w4 哈希一致；`horse_archer_demo` skirmish 0.0039ms、w1/w4 一致；`alpha_100k_all_kinds`（100,784 单位）200t 2.531ms、combat_special 0.052ms、skirmish 0.030ms、w1/w4 哈希一致；
- **测试**：`cargo test -p craft-sim-ecs` 7 passed（含玫瑰旋转/冷却/阵亡、弓骑兵切剑/风筝后撤与 worker 哈希一致测试）；clippy/fmt/perf_records 通过；
- 仍缺：玫瑰/重斩击退失调士气、弓骑兵移动射击散布、SkirmisherState 避让侧表、士气/溃逃、AI 层级、地形高度/视线、完整阵型/steering；能力/灼烧未纳入快照/哈希 schema；下一步 Phase 2.4 补齐士气/AI/地形与完整移动后做正式 Go/No-Go。

## 16. Phase 2.4 小队士气/溃逃/重整（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-4.md`](../perf/records/2026-12-25-ecs-v3-phase2-4.md)：

- **Squad 士气状态**：`SquadEcsState` 增加 `morale/routing/rout_target/rout_next_retarget/last_damage_tick/calm_ticks/order_target/flow_slot`；
- **士气损耗**：`DamageQueue` 增加稀疏额外士气队列；`apply_damage_queue` 结算受击比 `0.08*(dmg/max_hp)/initial_members.max(8)` 与阵亡 `0.5/initial_members.max(1)`；玫瑰旋转/重斩追加 0.05/0.08 士气冲击；火场灼烧追加 0.008（骑兵×1.5）；
- **溃逃/重整**：Acquire 阶段 `member_count>=8 && morale<=0.30` 触发溃逃：清空目标、远离最近敌人 80m（夹地图 2m 边距）、移速×1.15、64t 重选撤离点；成员 `state=Routing/order_target=rout_target/flow_slot=MAX`；脱离伤害 96t 后重整（士气≥0.55，恢复部署目标并当 tick 可重新索敌）；仅对变化小队成员区间写回；
- **行为联动**：Movement/弓骑兵风筝/Special 能力系统均识别 Routing；基础 Combat 因 target 清空不再攻击；Snapshot state 包含 Routing；
- **验证**：alpha 四档 200t 哈希与 Phase 2.3 逐位相同、性能基本持平（500k 9.17ms、100k 2.40ms、300k 5.64ms、10k 0.39ms）；新增 `phase24_squad_morale_routs_and_rallies_deterministically` 与玫瑰士气冲击断言，测试 8 passed；`fire_pot_demo` 因灼烧士气溃逃阵亡 13→4（w1/w4 一致）；
- 仍缺：侧后攻击/炮兵士气冲击细化、AI 层级指令与清剿/集结、地形高度/视线/raycast、完整阵型/steering/冲锋；能力/灼烧/士气未纳入快照/哈希 schema；下一步 Phase 2.5 补齐地形/完整移动与 AI 层级后做正式 Go/No-Go。

## 17. Phase 2.5 地形/完整移动/快照 v4（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-5.md`](../perf/records/2026-12-25-ecs-v3-phase2-5.md)：

- **体素地形**：`craft-sim-ecs` 引入纯 crate `craft-voxel`（仍无渲染/winit/wgpu）；`MapConfig` 解析 `seed/max_height/base_height/hill_amplitude`；场景用 `VoxelWorld::generate` + `nav_heights` 建真实 NavGrid(max_step=3) 并插入 `SimTerrain(Arc<VoxelWorld>)`；单位出生/移动/分离/弓骑兵后同步地表 y；Projectile 子步先做地形 raycast；Combat/Special 能力增加近战 0.6m/远程 1.2m 视线 LOS（高抛跳过直线 LOS）；
- **完整移动/阵型/冲锋/清剿**：`SimOrderState` 新增 `slot_offset/charge_order`；`SquadEcsState` 新增 `order_offset/reached_dest/cleanup_sweep/attack_move/manual_control`；非追击按阵型槽位推进，AttackMove 到达后进入 64m 清剿/地图中心集结，Charge 加速度 1.4×/冲势累积 1.2s/重骑速度与伤害加成/命中消耗；击退与失调写入 `SimMotion` 并作用 Movement；Hold/Stop 射程外待命；
- **士气/能力二次效果**：侧后攻击额外士气（按 8/initial_members 缩放）、炮兵 1.8× 溅射半径按小队去重 0.03 士气冲击；玫瑰旋转径向击退/失调/0.05 士气、玫瑰重斩 0.4 失调/0.08 士气；弓骑兵移动射击速度比例散布；
- **快照/哈希 v4**：`EcsUnitSnapshot` 新增 `morale/burn_ratio/attack_cooldown/attack_phase/windup_progress/spin_progress/weapon_mode/weapon_swap_progress`；`SnapshotExtras` 从 SparseSet 稀疏打点填充；`ECS_STATE_HASH_VERSION=4`；基础 Combat 增加 clean-idle 快路径；
- **AI 元数据/玩家接管**：新增 `SimAiState/SimBattleGroup/team_advance` 与 `issue_squad_manual_order`/`manual_control`；部署块→战斗群角色目标→小队清剿/集结结构就位（阵营/战斗群周期性动态重算仍使用部署目标加权）；
- **结果（macOS M4 release，交替 3 轮中位，200t，workers=4）**：

| 场景 | v3 tick_ms（含 snapshot） | v3 sim_ms | v3 acquire | v3 movement | v3 separation | v3 combat | v3 snapshot | v1 tick_ms | v1 tick+snap | v3 阵亡/v1 阵亡 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.372 | 0.314 | 0.075 | 0.078 | 0.108 | 0.036 | 0.057 | 0.579 | 0.617 | 96/96 |
| 100k | 2.125 | 1.518 | 0.294 | 0.297 | 0.680 | 0.228 | 0.607 | 2.097 | 2.504 | 62/95 |
| 300k | 6.003 | 4.207 | 0.916 | 0.871 | 1.709 | 0.672 | 1.799 | 6.415 | 7.640 | 236/589 |
| 500k | 10.024 | 7.018 | 1.550 | 1.425 | 2.865 | 1.126 | 3.012 | 10.919 | 12.982 | 632/683 |

- 完整 tick 四档仍快于主线（-39.7%/-15.1%/-21.4%/-22.8%），10k 存活/阵亡与主线完全一致（9904/96）；separation 四档均已快于主线（此前小图差距消除）；snapshot（schema v4）与 combat（LOS/SimMotion）仍高于主线；
- 确定性：四档 200t/100t workers 1/4/1-8 哈希一致（新 schema v4：10k `0x068e...`、100k `0x4d6a...`、300k 100t `0x6ef4...`、500k 100t `0x0e24...`）；演示/全兵种 w1/w4 一致；8 tests passed；clippy/fmt/perf_records 通过；无渲染/winit/wgpu 依赖；
- 仍存边界：动态阵营/战斗群目标重算（集火/侧翼/预备队）、完整生产 steering 避让/卡死/预取、`SkirmisherState` 避让侧表、地形爆炸开坑与导航重建、投射物/火场进入状态哈希；snapshot/combat 性能仍略低于主线，可继续在 Phase 2.6 处理并做 GUI worker 竞争与正式 Go/No-Go。

## 18. Phase 2.6 动态分层 AI 与世界哈希 v5（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-6.md`](../perf/records/2026-12-25-ecs-v3-phase2-6.md)：

- **动态阵营/战斗群 AI**：`SimCampaignState` 维护推进轴/主攻/支援/包抄/集火/预备队/防守目标；`ai::update_ai` 在 `SimSet::AiDecision` 每 32 tick 错峰刷新阵营（评估集火区、按敌军两翼质量选薄弱侧、支援目标后撤 18m）与战斗群（Assault/RangedSupport/Flank/Reserve/Defend 角色+车道偏移，仅变化 >2m 才下发）；跳过溃逃/手动接管/无存活小队；新目标 `flow_slot=u16::MAX` 回退直线+NavGrid 滑动；`StageTimings/bench` 新增 `ai_ms`；
- **玩家接管**：`issue_squad_manual_order` + `manual_control` 避免 AI 覆盖手动目标；新增 `phase26_ai_hierarchy_and_manual_takeover` 测试；
- **哈希 schema v5**：`ECS_STATE_HASH_VERSION=5`；`hash_world_state` 在 v4 单位快照基础上追加活跃弹丸字段与地面火场补丁（位置/半径/剩余 tick/阵营/攻击者/seed）；`update_state_hash` 使用完整世界哈希；
- **结果（macOS M4 release，交替 3 轮中位，200t，workers=4）**：

| 场景 | v3 tick_ms（含 snapshot） | v3 sim_ms | v3 ai | v3 acquire | v3 movement | v3 separation | v3 combat | v3 snapshot | v1 tick_ms | v1 tick+snap | v3 阵亡/v1 阵亡 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.346 | 0.288 | 0.001 | 0.073 | 0.074 | 0.093 | 0.030 | 0.058 | 0.576 | 0.613 | 39/96 |
| 100k | 2.075 | 1.469 | 0.008 | 0.280 | 0.260 | 0.671 | 0.225 | 0.606 | 2.031 | 2.437 | 62/95 |
| 300k | 5.811 | 4.003 | 0.021 | 0.860 | 0.742 | 1.679 | 0.667 | 1.809 | 6.191 | 7.416 | 236/589 |
| 500k | 9.733 | 6.703 | 0.032 | 1.484 | 1.225 | 2.805 | 1.114 | 3.028 | 10.515 | 12.545 | 588/683 |

- 完整 tick 四档相对主线 -43.6% / -14.9% / -21.6% / -22.4%；AI 开销极低（500k 0.032ms）；
- 确定性：`10k 0x723f06dc6b0a23f0`、`100k 0xc29d773ec1f4b764`、`300k 100t 0xd5fd3ea92c080d5a`、`500k 100t 0x1da1bcbfe3a779ab`；workers 1/2/4/8 一致；
- 测试 9 passed（新增 AI/手动接管测试）；演示/全兵种 w1/w4 一致；clippy/fmt/perf_records 通过；
- 剩余边界：地形爆炸开坑/导航重建、完整 steering 避让/卡死/流场预取、`SkirmisherState` 避让侧表、snapshot/combat 单阶段性能、GUI worker 池竞争测试与正式 Go/No-Go（Phase 3）。

## 19. Phase 2.7 地形爆炸开坑与导航增量同步（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-7.md`](../perf/records/2026-12-25-ecs-v3-phase2-7.md)：

- Projectile 溅射命中写入 `SimTerrainEvents`；新增 `terrain::terrain_update_system`（Fire set 中先于 fire_system）：按 `(splash_radius*0.25).clamp(0.6,1.2)` 开坑半径调用 `VoxelWorld::explode`，`Arc::make_mut` 原位修改，受影响列去重后重采样 `surface_top` 并 `NavGrid::set_surface` 增量同步高度；地形变化后清空 `SimNav.flows`（Movement 回退直线+NavGrid 滑动转向）；
- `SimNav` 增加 `max_height`，新增 `SimTerrainEvents` 资源；`StageTimings/bench` 新增 `terrain_ms/terrain_avg`；
- 新增地形开坑测试（10 tests passed）；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.343ms、100k 2.069ms、300k 5.818ms、500k 9.758ms（含 snapshot）；terrain 阶段 0.002–0.008ms@100k–500k；完整 tick 相对主线完整参考 -44.0%/-15.1%/-21.6%/-22.4%；
- 确定性：100k 200t w1/2/4/8 一致（`0x20c2bd80c5f577b8`）；300k/500k 100t w1/w4 分别 `0xb4862f6d123713ff` / `0xdd21e1c8f8236335`；演示/全兵种 w1/w4 一致；
- 剩余边界：流场按需重建/后台预取、完整 steering 避让/卡死、`SkirmisherState` 避让侧表、地形状态纳入哈希、snapshot/combat 单阶段性能、GUI worker 竞争与正式 Go/No-Go（Phase 3）。

## 20. Phase 2.8 垂直滑动、SkirmisherState 避让侧表与按需流场槽位（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-8.md`](../perf/records/2026-12-25-ecs-v3-phase2-8.md)：

- Movement：直行与 X/Z 滑动仍无位移时尝试左右垂直方向滑动；仅实际位移时更新朝向/动量；`SimMotion` 增加 `stuck_ticks` 诊断计数；
- Combat/Acquire：`SimCombat.blocked_ticks` 统计射程内 LOS 连续受阻 tick，达到 16 后写入 SparseSet `SkirmisherState.avoid_target/avoid_until_tick`（TTL 64）；新增 `apply_skirmisher_avoidance` 在 Acquire 后置阶段用 `nearest_enemy_excluding` 重选替代敌人，避让到期后恢复小队共享目标并移除组件；
- Flow：`SimNav.flows` 改为 `Vec<Option<FlowField>>` + `flow_cells/flow_requests`；手动接管 `issue_squad_manual_order` 预留槽位，`prepare_flow_fields` 在 Movement 前置按每 tick 预算 1 张计算；地形爆炸只在 `can_step` 拓扑改变时墓碑失效流场，仅高度变化保留有效流场；动态 AI 目标保持直线+NavGrid 滑动转向，避免 2560×512 地图 17ms/张的同步整图流场尖峰；
- Snapshot/Fire：`SimFireState.burning_active` 维护活跃灼烧标记；无稀疏字段/无特殊兵种时跳过稀疏查询与 `SnapshotExtras` stamp 读取；
- 测试 12 passed（新增手动流场槽位/预算、SkirmisherState 替代与到期测试）；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.345ms（p95 0.384）、100k 2.100ms（p95 2.317）、300k 5.902ms（p95 6.453）、500k 9.871ms（p95 10.794）；相对主线完整参考 -43.6%/-14.4%/-20.6%/-22.2%，p95 四档均更优；flow_avg=0、terrain 0.002–0.010ms；
- 确定性：100k 200t w1/2/4/8 一致（`0x92e5cb01b211d553`）；300k/500k 100t w1/w4 分别 `0x4ef8bdf42294b05d` / `0x3c56aa3fd11164ec`；演示/全兵种 w1/w4 一致；
- 剩余边界：后台流场预取/动态 AI 流场、Movement 受阻触发 `SkirmisherState` 闭环、地形状态纳入哈希、snapshot/combat 单阶段性能、GUI worker 竞争与正式 Go/No-Go（Phase 3）。

## 21. Phase 2.9 指令/姿态/阵型系统与通用手动接管 API（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-9.md`](../perf/records/2026-12-25-ecs-v3-phase2-9.md)：

- 新增 `orders.rs`：`Stance { Aggressive, Defensive, HoldFire }`、`Formation`、`OrderMode { Auto, Hold, Stop, Move, AttackMove, AttackTarget, Charge, Retreat }`、`SquadOrder`、`issue_squad_order` 与主线同口径 `formation_offsets`/`auto_acquire_radius`；`issue_squad_manual_order` 保留兼容包装；
- `DeploymentConfig.stance`（serde default）与 `OrderConfig` 全部变体接入场景：`Move/AttackMove/AttackTarget/Charge/Retreat/Hold/Stop/SetFormation/SetStance`；
- Acquire：HoldFire 禁索敌、Defensive 按 `max(attack_range,4).min(vision)` 限索敌半径、Charge 用视野；AttackTarget 每 tick 校验并在目标失效时回落 `Auto` 自动索敌；Retreat 普通兵种不索敌，弓骑兵可在撤退中射击；清剿/集结仅 Aggressive + AttackMove + 非手动；
- Movement/Skirmish/Combat/Abilities：Move 保持阵型行军；AttackMove 行军保持阵型、Aggressive 抵达后追击；Hold/Stop 原地反击；Auto/Aggressive 追击；AttackTarget/Charge 追击；Retreat 向目标点撤离；HoldFire/Routing 抑制攻击并清理前摇，玫瑰骑士 HoldFire 中断旋转大剑；弓骑兵风筝仅 Auto/AttackMove/AttackTarget 且非 HoldFire；
- Action 指令取消溃逃并恢复士气 ≥0.55；SetFormation 重排存活成员槽位并保留行动指令；SetStance 更新姿态并刷新目标；
- 测试 15 passed（新增 HoldFire/恢复、Defensive 半径、AttackTarget 回落/SetFormation/Retreat/workers 1/4 确定性）；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.357ms（p95 0.402）、100k 2.117ms（p95 2.327）、300k 5.990ms（p95 6.616）、500k 10.113ms（p95 11.370）；相对主线完整参考 -42.3%/-15.6%/-21.8%/-21.9%，p95 四档均更优；四档 alpha 哈希与 Phase 2.8 一致；
- 演示哈希因 Hold/Retreat 风筝规则与姿态语义更新而变化（horse_archer 101/7 `0x547b...`、fire_pot `0xd24e...`、all_kinds `0x6260...`），w1/w4 一致；
- 剩余边界：仅小队级指令/接管 API（未做单兵/部分选中独立指令）、指令/姿态态未纳入 v5 哈希、后台流场预取/动态 AI 流场、Movement 受阻触发避让、地形状态纳入哈希、snapshot/combat 单阶段性能、Phase 3 GUI 竞争与正式 Go/No-Go。

## 22. Phase 2.10 部分选中/单兵独立指令与 SparseSet 手动目标覆盖（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-10.md`](../perf/records/2026-12-25-ecs-v3-phase2-10.md)：

- 新增 `issue_order(units, order)`：过滤死亡并按 `UnitId` 去重；整队存活成员全选时委托 `issue_squad_order`（保留阵型并接管 AI），部分选中/独立单位写为单兵覆盖：`manual_order=true`、`order_mode/order_target/flow_slot` 逐单位写入；Move/AttackMove/Charge/Retreat 扣减所属小队 `order_offset + slot_offset` 保证个体落点为选中目标点；单兵 SetFormation 忽略、SetStance 仅改该单位姿态；
- 新增 SparseSet `ManualAttackTarget` 与 Acquire 后置 `validate_manual_attack_targets`：目标有效时每 tick 锁定；死亡/失效时清除单兵覆盖、`order_mode=Auto`、恢复小队共享目标并移除标记；陈旧标记自动清理；
- Acquire 写回小队目标/模式/溃逃状态跳过 `manual_order` 单位；整队 Action 指令清除单兵覆盖，SetStance/SetFormation 保留单兵覆盖；
- 测试 17 passed（新增部分选中 AttackTarget/回落、全选委托整队、单兵 Move/Retreat 与 workers 1/4 确定性）；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.342ms（p95 0.390）、100k 2.140ms（p95 2.361）、300k 6.311ms（p95 7.160）、500k 10.393ms（p95 11.717）；相对主线完整参考 -44.8%/-17.2%/-22.9%/-24.7%，p95 四档均更优；alpha 四档哈希与 Phase 2.9 完全一致（本轮机器整体同向变慢，主线同步变慢）；
- 演示/全兵种 w1/w4 一致；剩余边界：指令/姿态/手动覆盖态纳入哈希 v6、后台流场预取/动态 AI 流场、Movement 受阻触发避让、地形状态入哈希、snapshot/combat 单阶段性能、Phase 3 GUI 池竞争与正式 Go/No-Go。

## 23. Phase 2.11 卡死避让闭环、地形摘要与状态哈希 v6（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-11.md`](../perf/records/2026-12-25-ecs-v3-phase2-11.md)：

- Movement：`move_range` 对 `stuck_ticks >= 32` 的非手动且有目标单位收集 `(UnitId,target)`，串行/并行分片返回主线程后排序去重，`move_units` 末尾写入 SparseSet `SkirmisherState`（`avoid_target`，TTL 320），与 Combat LOS 避让共用 Acquire 替代目标/到期恢复逻辑；
- 地形摘要：`SimTerrainDigest` 在场景加载由初始导航高度数组 + 实心数生成，爆炸 tick 内按 `(x,y,z)` 排序移除方块并增量更新 hash/version/removed_blocks；
- 状态哈希升级 **schema v6**（`state_hash.rs`）：基础字段补全弹丸/火场完整运行态；新增时钟/参数、火场种子/灼烧标记、地形摘要/实心数/待处理爆炸、单位 `SimOrderState`/`SimMotion`/`SimCombat` 冷字段、稀疏组件 `Burning/RoseKnightSkill/HorseArcherState/SkirmisherState/ManualAttackTarget`、`SimSquads` 全部状态、`SimAiState` 战役/战斗群、`SimNav` 流场槽位就绪/目标格/请求队列；排除 StageTimings/Entity 分配号；
- 测试 19 passed（新增卡死触发避让、v6 哈希覆盖姿态指令与远离单位爆炸地形摘要）；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.337ms（p95 0.385）、100k 2.033ms（p95 2.252）、300k 5.758ms（p95 6.412）、500k 9.621ms（p95 10.596）；相对主线完整参考 -45.6%/-19.3%/-25.3%/-25.9%，p95 四档均更优；alpha 存活/阵亡与 Phase 2.10 一致；
- hash_ms（仅末尾显式计算，不计入 tick/snapshot）：500k 21.91ms（完整 v6 覆盖成本）；新哈希：10k `0xffcf3f70ba04a1e2`、100k `0xacf5ff7b489772ae`、300k 100t `0x7f647494b2ff746a`、500k 100t `0xa611301d4a7b9aaf`；workers 1/2/4/8 一致；演示/全兵种 w1/w4 一致；
- 剩余边界：后台流场预取/动态 AI 流场、snapshot/combat 单阶段性能、Phase 3 GUI/worker 接入、池竞争 p95、Windows 对比与正式 Go/No-Go。

## 24. Phase 2.12 并行快照写出与并行 Combat 活跃过滤（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-12.md`](../perf/records/2026-12-25-ecs-v3-phase2-12.md)：

- Snapshot：新增 `SnapshotScratch`（复用分片缓冲）；抽取 `snapshot_range`；大场景（单热 Table、workers>1、≥32768 单位）用私有池 64 固定分片并行生成快照，主线程按分片序号顺序合并，检查局部/边界 `SimId` 有序，乱序回退排序；多表/小场景保持串行；
- Combat：`CombatScratch.active_shards` 可复用；大场景用 8 固定分片并行过滤特殊兵种与 clean-idle 单位，主线程按分片顺序取活跃稠密索引仍串行调用 `decide_combat_unit`，保持 pending 伤害顺序与语义完全一致；
- 19 tests passed；四档 alpha 与演示/全兵种哈希与 Phase 2.11 完全一致（schema v6 不变）；`issue_order` 补到 crate 根导出；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.319ms（p95 0.361）、100k 1.723ms（p95 1.983）、300k 5.129ms（p95 5.796）、500k 8.599ms（p95 9.828）；相对主线完整参考 -48.5%/-31.6%/-34.7%/-33.9%，p95 -45.2%/-27.9%/-27.9%/-26.3%；
- 单阶段：500k snapshot 1.835 vs 主线 2.056ms、combat 0.666 vs 主线 0.702ms；100k/300k 两阶段也均快于主线；
- 确定性：100k 200t w1/2/4/8 一致（`0xacf5ff7b489772ae`）；300k/500k 100t w1/w4 一致（`0x7f647494b2ff746a` / `0xa611301d4a7b9aaf`）；演示/全兵种 w1/w4 一致；
- 剩余边界：后台流场预取/动态 AI 目标流场、Phase 3 GUI/worker 接入、GUI 渲染与私有池竞争 p95、Windows 对比与正式 Go/No-Go。

## 25. Phase 2.13 确定性流场后台预取、动态 AI 目标流场与状态哈希 v7（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-13.md`](../perf/records/2026-12-25-ecs-v3-phase2-13.md)：

- 调度：`SimNav::flow_requests` 改为 `SimFlowRequest { slot, cell, due_tick, submitted }`；FIFO 确定性排程 `due=max(tick+lead, last_due+spacing)`（≤1M 格 spacing=3/lead=4，>1M 格 spacing=4/lead=5）；新增 `flow_epoch` 地形失效递增；动态槽位受 128MB 估算内存预算约束（10k/100k 预留 8/16 张；300k/500k 超预算回退直线+滑动）；
- 后台预取：新增 `SimFlowPrefetch` 懒启动单线程 `craft-ecs-flow-prefetch`，每个 epoch 持 `Arc<NavGrid>` 快照，最多 2 张 staged/在途；`prepare_flow_fields` 每 tick 非阻塞 drain、提交任务并在到期 tick 安装最多 1 张（未就绪同步计算等价 FlowField）；后台完成时序不影响结果/哈希；
- 动态 AI 目标恢复 16m 量化共享流场预留；手动/部分选中移动指令复用同一 due-tick 预取路径；
- 状态哈希升级 **schema v7**：新增 `flow_epoch` 与请求 `due_tick`（排除预取提交/暂存时序字段）；其余 v6 覆盖保持；
- 测试 19 passed（phase28 验证 due_tick=4 到期安装/预取不提前；phase211 更新 v7 断言）；
- alpha 交替 3 轮中位（200t，workers=4）：10k 0.334ms（p95 0.387）、100k 1.857ms（p95 2.113）、300k 5.033ms（p95 5.665）、500k 8.520ms（p95 9.519）；相对主线完整参考 -46.2%/-26.2%/-34.5%/-34.0%，p95 -41.0%/-22.2%/-30.1%/-28.2%；flow_avg 0.001–0.002ms；
- 确定性：10k 200t `0x314d65295f0f0553`、100k 200t w1/2/4/8 `0x881c18e28f218335`、300k/500k 100t `0x39ce40c8e772db2f`/`0xa03652d21c45f248`；演示/全兵种 w1/w4 一致；
- 剩余边界：300k/500k 大图流场受内存预算限制仍走直线 fallback；Phase 3 GUI/worker 接入、GUI 渲染与私有池竞争 p95、Windows 对比与正式 Go/No-Go。

## 26. Phase 2.14 性能测试口径审计与实现性能回归修复（2026-12-25）

详细数据与审计见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-14.md`](../perf/records/2026-12-25-ecs-v3-phase2-14.md)：

- **审计更正**：
  - Phase 2.13 的 `flow_avg` 未统计后台 `craft-ecs-flow-prefetch` 线程的 `FlowField::compute` 与 NavGrid 克隆/线程启动，旧 A/B 未给 v1 显式设置 `CRAFT_SIM_WORKERS`，缺少 RSS/CPU/p99/max/首 tick/方差与逐阶段统计；旧评论“各阶段均更优”不成立——**acquire 四档均慢于主线（+17%～+156%），10k snapshot 略慢，100k combat 持平**；
  - v3/v1 存活/阵亡全部场景不一致且 hash schema 不同，只是同场景同 tick 各自实现的端到端对比，不是等行为/等工作量 Go/No-Go；
- **修复**：
  - 关闭动态 AI 目标流场默认启用（保留手动/部分选中目标的 due-tick 预取并早退无请求路径）；`SimFlowPrefetch::metrics()` 输出 submitted/worker_count/worker_ms/staged_hits/sync_fallbacks，`flow_sync_ms` 单列同步回退，bench 增加整进程 CPU/RSS/首 tick/stage_stats/--warmup；
  - Acquire 去掉并行重建零填充/重复阵营检查/dense_kind 镜像、分片 4→8；500k acquire 1.62→1.45ms，但仍慢于主线；
  - `warmup_sim_runtime` 在 setup 预热快照/分离/伤害队列缓冲，500k 冷启动首 tick 15.7→9.79ms（build_ms +约 17ms）；
  - 新严格 A/B 脚本 `scripts/bench_ecs_v3_ab.py`：v1 显式 CRAFT_SIM_WORKERS、5 轮交替顺序、tick+snapshot 与 sim tick 双口径、p95/p99/max/first/build/RSS/CPU/逐阶段/outcomes_match；
- **修正后结果（5 轮中位，200t，workers=4，冷启动）**：10k 0.317 vs 0.623ms（-49.2%）、100k 1.653 vs 2.472ms（-33.1%）、300k 4.870 vs 7.510ms（-35.2%）、500k 8.183 vs 12.687ms（-35.5%）；RSS/CPU/tick 与 p95/p99/max 更优；但 acquire 四档慢于主线，行为结局不一致；
- Worker 曲线（100k）：v3 w1/2/4/8 3.556/1.947/1.661/1.613ms vs v1 4.760/3.127/2.470/2.513ms；v3 snapshot/acquire 扩展弱（任务启动+二次拷贝/AoS 镜像带宽），为后续优化点；
- 确定性：10k `0xfd9914e652d5c575`、100k w1/2/4/8 `0x1e6979414cca42f7`、300k 100t `0x39ce40c8e772db2f`、500k 100t `0xa03652d21c45f248`；演示/全兵种 w1/w4 一致；19 tests passed；
- 剩余边界：Acquire 与 snapshot 并行扩展优化、GUI/worker 接入及渲染池竞争 p95、Windows 同机对比、行为对齐后正式 Go/No-Go。

## 27. Phase 2.15 交战期基准与 Combat/Projectile 交战性能修复（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-15.md`](../perf/records/2026-12-25-ecs-v3-phase2-15.md)：

- 旧 `alpha_*` 200t 确实只覆盖接敌前（约 6.25s）；新增 `scenes/battle_10k.ron`、`scenes/battle_100k.ron`（与 alpha 同兵力/兵种编成、开局前沿接触，`bench_ecs_v3_ab.py --prefix battle_`），并保留 alpha 100k/500k 1500t 长时接敌冒烟；
- Combat：抽取 `classify_combat_unit` 供并行过滤与串行路径共用；跳过必然 no-op 的远距目标单位；射程内冷却中的单位在过滤阶段完成冷却递减/平滑转向（不再串行 LOS/目标随机访存），前摇/冷却归零/目标失效进入完整决策；10k 也走同一快路径；新增 combat_active/in_range/actions 与 alive_by_kind/state 诊断；
- Projectile：子步仅在端点/中点接近 NavGrid 地表高度(+0.5m)时执行体素 DDA raycast；高于 max_height+2.3m 跳过单位线段查询；500k 交战期 projectile 平均 0.42→0.28ms；
- 交战期 5 轮中位（200t，workers=4，冷启动）：battle_10k v3 0.580 vs v1 1.337ms（-56.7%，p95 0.675 vs 2.885），battle_100k 3.552 vs 6.293ms（-43.6%，p95 4.934 vs 7.077）；combat 10k 0.087 vs 0.212ms、100k 0.602 vs 1.685ms；
- alpha 1500t 单轮接敌后：100k v3 3.123 vs v1 4.215ms（p95 4.884 vs 5.539），500k 15.911 vs 22.713ms（p95 25.438 vs 31.162）；但 projectile 阶段因 v3 活跃弹丸远多（500k 最终 tick 12,608 vs 1）仍慢于主线，acquire 在 battle_10k/100k 仍慢，且存活/阵亡差异大，不是等行为 Go/No-Go；
- 19 tests passed；新哈希：alpha 10k `0x39c717234f3d45bf`、100k w1/2/4/8 `0x55dabd1a0c4db19e`、300k/500k 100t `0x1b5f7b76e24383e5`/`0xa454f3ed63d0a8c8`、battle 10k/100k `0x4216af30568d1df7`/`0x5ac055a6c8f8e1e1`；演示/全兵种 w1/w4 一致；
- 剩余：battle acquire 慢于主线（+73%/+27%）、500k 交战期活跃弹丸行为差异/性能、snapshot 10k 略慢、双方行为结果不具等量可比性、GUI/worker 池竞争 p95、Windows 对比与正式 Go/No-Go。

## 28. Phase 2.16 交战场景重排与弓箭对射专项场景（2026-12-25）

详细数据见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-16.md`](../perf/records/2026-12-25-ecs-v3-phase2-16.md)：

- 重排 `battle_10k`/`battle_100k` 为平地、近战前排按体型最小非重叠间距贴合（剑/矛 0.72m、骑 1.12m），近战小队缩小/展开增加首 tick 接战单位；`battle_100k` 使用 4096×256 宽正面。首 tick 近战接战单位 55/261（全接战 249/1937），`first_melee_in_range_tick=1`、`first_projectile_tick=1`；5 轮中位 battle_10k 0.660 vs 1.313ms（-49.7%，p95 0.818/1.715），battle_100k 4.707 vs 8.648ms（-45.6%，p95 6.032/10.002）。
- 新增 `archer_duel_10k`（10,240 弓手）、`archer_duel_100k`（100,224 弓手）、`higharc_duel_10k`（10,240 高抛弓）平地 Hold 对射场景：100k 弓手活跃弹丸峰值 86,534 / 平均 27,572，v3 4.890 vs 18.889ms（-74.7%，p95 8.628/26.266）；10k 弓手 0.637 vs 2.066ms（-69.8%）；10k 高抛 0.888 vs 1.387ms（-38.5%）。
- 基准新增 `StageTimings.combat_melee_in_range` 与 bench `contact`（首个射程/近战接战/动作/阵亡/弹丸 tick、活跃弹丸均/峰），A/B 脚本输出 `v3_contact`。
- 所有新场景 workers 1/4 哈希一致；模拟核心行为未改，alpha/demo 哈希保持 Phase 2.15。边界：battle 场景因缩小近战小队改变 squad 粒度（单位数与兵种仍与 alpha 一致）；acquire 在新场景仍慢于主线（10k/100k battle +115%/+28%，弓手场景约 2x），高抛 combat 略慢（0.130/0.122ms），双方阵亡/弹丸结果仍不完全一致，非等行为 Go/No-Go。

## 29. Phase 2.17 逐场景弓箭手参与度核对与修复（2026-12-25）

详细审计与基线见 [`docs/perf/records/2026-12-25-ecs-v3-phase2-17.md`](../perf/records/2026-12-25-ecs-v3-phase2-17.md)：

- 新增开火诊断：`StageTimings.combat_shots[9]`、`CombatScratch` 累计 unique shooters/total shots、bench `initial_by_kind`/`unique_shooters_by_kind`/`total_shots`/`combat_shots_*`、`contact.first_shot_tick/last_shot_tick/ticks_with_shots/zero_shot_ticks/mean_shots_per_shot_tick`。
- 逐个核对并修复：
  - `battle_10k`：弓箭手改为 16 人紧凑小队贴近近战后沿，参与率 630/1024（30t）→ **1024/1024**（t13 前），总计 5536 发达到 200t 理论最大；
  - `battle_100k`：修正剑士/骑兵小队 stride 边缘重叠并重排弓/炮带，**10240 弓手 + 96 火炮全员开火**；
  - `archer_duel_10k`：改单排 160 队/方、18m 间距（首阵亡 tick9→19），**10240/10240 全员开火**；
  - `archer_duel_100k`：阵线间距 8m→4m 使三排均在 28m 射程内，参与率 89.5%→**99.84%**（160 个在 13-tick 索敌批次完成前被 tick5 首轮箭矢击杀）；
  - `higharc_duel_10k`：核对无位置缺陷，**10240/10240 全员开火**。
- 说明：攻速 2.2s/2.5s 与索敌按 `squad_serial % 13` 分批导致 13-tick 齐射窗口 + 静默期（200t 中 143–164 tick 无开火、峰值每 tick 开火约占远程 15–16%），属机制而非场景漏人；若需持续箭雨需另行设计错峰/机制方案。
- 性能（5 轮中位）：battle_10k 0.657 vs 1.423ms（-53.8%）、battle_100k 4.572 vs 8.744ms（-47.7%）、archer_duel_10k 0.629 vs 2.454ms（-74.4%）、archer_duel_100k 5.065 vs 20.347ms（-75.1%）、higharc_duel_10k 0.886 vs 1.442ms（-38.6%）；workers 1/4 哈希一致；alpha/demo 哈希不变（仅新增只读诊断）；acquire 仍慢于主线，结果不等行为，Go/No-Go 仍未通过。

## 30. Phase 3 启动：GUI ECS v3 opt-in 后端接入（2026-12-26）

- `craft-app` 新增 `SimBackend`（`CRAFT_SIM_BACKEND=ecs-v3` opt-in；默认仍为 v1 主线）。`GameState::from_scene` 可按后端选择 v1 或 ECS v3；`--scene` RON 场景在 ECS 后端下由 `craft-sim-ecs` 独立线程 `App` 固定 `SimTick` 驱动。
- 新增 `crates/craft-app/src/ecs_sim.rs` 适配层：
  - `scene_to_ecs`：`craft_game::SceneConfig` → ECS v3 `SceneConfig`（地图/兵力/阵型/姿态/指令/部署坐标保持一致）；
  - 运行时指令 `Order → SquadOrder` 转换、整队/选区指令映射到 `issue_order`；
  - `EcsSnapshotProjector`：ECS 热表快照 → GUI `UnitSnapshot`，补齐 hp 比例、攻击动画计时、瞄准角、冲锋值、LOD 平滑与武器/灼烧/旋转字段；
  - 模拟线程转换 `ProjectileSnapshot`、`FirePatchSnapshot`、`SimEvent`（UnitDied/Explosion）、`TerrainPatch`、队伍统计、AI 统计和胜负；
  - 地形补丁缓冲 `SimTerrainPatchBuffer` 与事件缓冲 `SimEventBuffer` 只在步进收尾被适配层取出，不进入状态哈希；初始渲染世界克隆后 `mark_all_dirty()`。
- 实测（Apple M4 Metal，`archer_duel_100k`）：GUI 模拟 worker `sim_ms` 从 v1 的约 20.6–21.0ms 降到 ECS v3 的约 3.6–3.9ms（约 5.5x），tick 进度保持 32Hz；`battle_100k` ECS v3 `sim_ms≈5.3ms`，UI 显示战斗群/爆炸/阵亡事件正常，实机截图确认地形/单位渲染正常。
- 验证：`cargo test --release -p craft-app --lib` 85 passed（含 ECS 后端指令/事件/地形补丁两测试），`cargo test --release -p craft-sim-ecs` 19 passed；GUI 实机烟雾覆盖 battle_10k/100k、archer_duel_100k、alpha_100k、fire_pot/horse_archer/rose_knight 演示，无控制台警告/漂移。
- 当前边界：无 `--scene` 的内置演示在 ECS 后端下仍回退 v1 并打印提示；ECS 后端默认未切换；`craft-tools --headless`/回放校验仍使用 v1；行为结果/哈希与主线不等价，Windows/worker 竞争 Go/No-Go 未完成。

## 31. GUI 接入补记：弓箭对射残员停火修复（2026-12-26）

- 用户反馈 `archer_duel_100k` 前两排阵亡后弓箭手停止攻击；根因为三排纵深 21.5m + `Hold`，前两排阵亡后后排间距约 36–41.5m 超出 28m 射程且不移动。
- 三个弓箭对射场景（`archer_duel_10k` / `archer_duel_100k` / `higharc_duel_10k`）由 `Hold` 改为 `SetStance(Aggressive)`：ECS v3 以 `OrderMode::Auto` 自动追击/进近，进入射程后停步开火；400t 复测 `archer_duel_100k` `last_shot_tick=400`、450,709 发、唯一开火 100,064/100,224，GUI 实机 tick216 HUD 活跃弹丸 21,666；主线 `craft-tools` 同样可运行。
- 详见 [`docs/perf/records/2026-12-26-ecs-v3-phase2-18.md`](../perf/records/2026-12-26-ecs-v3-phase2-18.md)。

## 32. 弹丸阶段确定性并行预计算（2026-12-26）

- `crates/craft-sim-ecs/src/projectile.rs` 将弹丸推进/地形检测/单位命中候选收集放入 `SimPool` 固定分片并行；随后严格按原始弹丸顺序在顺序阶段用 pending damage 选择首个存活候选并结算 `apply_impact`，保持事件/火场/地形/伤害队列顺序与哈希不变。
- `archer_duel_100k` 200t workers=4：projectile 平均 `2.18→1.07ms`（p95 `5.15→2.87ms`），总 tick `5.30→4.06ms`（p95 约 `10.0→7.68ms`）；`archer_duel_10k` / `higharc_duel_10k` / `battle_100k` 同步下降；哈希均保持不变（如 `archer_duel_100k 0xdba97c490fedf6d0`）。
- 已知代价：w1 无并行收益且预计算分配导致略回退（~5.3→6.67ms），后续可加串行快路径或 scratch 复用；详见 [`docs/perf/records/2026-12-26-ecs-v3-phase2-19.md`](../perf/records/2026-12-26-ecs-v3-phase2-19.md)。

## 33. Phase 3.1：普通箭矢聚合调度 + GPU 视觉展开（2026-12-26）

详细记录见 [`docs/perf/records/2026-12-26-ecs-v3-phase3-1.md`](../perf/records/2026-12-26-ecs-v3-phase3-1.md)。

- **权威模拟拆分**：普通箭/高抛箭在开火时由 `craft-sim-ecs/src/arrows.rs` 计算闭式弹道与命中 tick，进入 `SimArrowShots` 的 `BTreeMap<impact_tick, Vec<ScheduledArrow>>` 延迟桶；Per-tick Projectile 阶段只处理当前到期桶（优先目标，pending 死亡后复用 Separation 网格按落点邻近再分配），不再逐 tick 积分/地形 raycast/扫描 8–9 万支在飞箭矢。炮弹/火油罐/子弹继续逐粒物理模拟。
- **确定性**：桶内保持发射顺序，状态哈希升至 v8 并覆盖 pending 箭矢；`archer_duel_100k` 200t workers 1/2/4/8 哈希一致 `0xfd7eaae557a9b762`。视觉 `fired_fx` 与诊断计数不进入哈希。
- **表现拆分**：`StepOutput.arrow_fx` 只回传本步新开火事件；`craft-app/src/visual_arrows.rs` 按过期 tick 分桶保存解析弹道参数并由主线程/渲染层计算当前位姿。默认 GPU Compute 路径新增 `GpuArrowRenderData`（48B/可见箭矢）+ `unit_expand.wesl` binding 7，CPU 仅剔除/分级 LOD，GPU 展开 6/2/1 部件箭矢实例；`gpu`/`cpu` 回退路径保留可用渲染。
- **性能（headless 200t workers=4）**：`archer_duel_100k` projectile `1.07→0.10ms`（p95 `2.87→0.35ms`），tick 中位 `4.06→3.64ms`；在飞箭矢峰值 87,292 / 均值 24,175 通过 bench `peak_arrows`/`avg_arrows`/`arrows_*` 显式暴露；`archer_duel_10k`/`higharc_duel_10k`/`battle_100k` 的 projectile 阶段降至 `0.016–0.018ms`。
- **边界**：这是行为有意变更的架构切换（箭矢改为开火解析弹道 + 命中 tick 落点邻近再分配，非逐箭连续碰撞），与 v1/v3 旧结果不等价；是否继续校准或接受新语义、默认后端切换与 Go/No-Go 另行评审。
- **验证**：`craft-sim-ecs` 19 passed；`craft-app --lib` 90 passed（含真实 wgpu compute 箭矢 LOD0/1/2 与 CPU 打包逐实例 parity 测试）；GUI opt-in compute/gpu/cpu 路径烟雾无崩溃。

## 34. Phase 3.2：修复 ECS 移动状态不同步导致剑士动画消失（2026-12-26）

详细记录见 [`docs/perf/records/2026-12-26-ecs-v3-phase3-2.md`](../perf/records/2026-12-26-ecs-v3-phase3-2.md)。

- 现象：battle 场景中剑士（及行军单位）行走/肢体摆动动画消失，单位像在滑行。
- 根因：ECS v3 `move_units` 只更新 `SimPose/SimMotion`，从未像主线 `movement` 那样每 tick 写回 `SimOrderState.state = Moving/Idle`。AI 在 tick32 左右下发小队指令时把状态写为 `Idle`，之后即使单位继续移动，渲染层 `moving_flag` 仍为 false，`apply_walk_limbs` 不执行；攻击动画则由 `attack_elapsed` 驱动，因此仅体现为行走/肢体动画丢失。
- 修复：新增 `movement::refresh_movement_states` 并在 `SimSet::Movement` 末尾执行：`momentum` 非零写 `Moving`，否则 `Idle`，保留 `Routing/Dead`；不改变热表布局与战斗行为。修复后 `battle_10k` ECS 剑士 Moving 计数恢复至与 v1 同量级（约 5,000 人），攻击动画计数保持。
- 结果：战斗存活/阵亡与修复前一致，场景快照哈希更新：`battle_10k 0xa5df0e0ea9e861e8`、`archer_duel_100k 0xf7aa0cc6461e5113`，workers 1/4 一致；`craft-sim-ecs` 19 passed、`craft-app --lib` 90 passed。

## 35. Phase 3.3：修复 AttackMove 行军穿过敌阵、不近身交战（2026-12-26）

详细记录见 [`docs/perf/records/2026-12-26-ecs-v3-phase3-3.md`](../perf/records/2026-12-26-ecs-v3-phase3-3.md)。

- 现象：battle 场景里蓝红单位交错穿过彼此，大部分单位继续朝 AttackMove 终点行军而不停下来攻击。
- 根因：ECS v3 的 Movement 阶段缺少主线“行军途中逐单位射程内索敌并停步”的逻辑，只检查小队共享目标（队长最近敌人）是否在射程内，以及 `reached_dest` 后的追击；阵型中远离共享目标的单位因此一路穿过敌阵。
- 修复：新增 `engage_local_enemy_attack_move`：`OrderMode::AttackMove + Stance::Aggressive` 存活单位每 4 tick 错峰查询上一 tick `SepScratch` 细网格，在武器射程内按 `(dist², SimId)` 选最近敌人，写入本地 `order.target`、清零动量并停步转向，Combat 随后的攻击阶段正常结算。
- 结果：`battle_10k` 200t 阵亡 `1,280→2,707`、`battle_100k` `7,732→16,541`（近身接敌显著恢复），`battle_10k` tick 0.585→0.682ms、`battle_100k` 4.404→5.705ms；workers 1/4 哈希一致 `battle_10k 0x6e29afb6f795c94d`、`battle_100k 0x01e3d05bcb3502a8`；`archer_duel_100k` 不受影响（`0xf7aa0cc6461e5113`）。
- 测试：`craft-sim-ecs` **20 passed**（新增 AttackMove 对进不穿阵回归测试）；`craft-app --lib` 90 passed。

## 36. Phase 3.4：修复 LOD 相位吞掉 battle_100k AttackMove 近身接敌（2026-12-26）

详细记录见 [`docs/perf/records/2026-12-26-ecs-v3-phase3-4.md`](../perf/records/2026-12-26-ecs-v3-phase3-4.md)。

- 现象：`battle_100k` 中仍有大量单位穿过敌阵；`battle_10k` 的修复效果明显但 100k 不完整。
- 根因：Phase 3.3 在近身接敌函数内叠加 `(tick + SimId) % 4 == 0` 错峰，而外层 `move_range` 已按 `SimLod.stride` 对 LOD 单位降频。`battle_100k` 多数单位被场景 LOD 配额置为 stride=4，只能在 `tick % 4 == phase` 的 tick 进入移动；再叠加 `(tick + SimId) % 4` 后约 75% 的 SimId 相位永远无法命中，导致近身接敌失效。
- 修复：移除额外模条件，复用 LOD 已有的更新节流（LOD4 单位每 4 tick、LOD2 每 2 tick、LOD0 每 tick 查询）；回归测试强制 `l0_quota=0, l1_quota=0` 覆盖 stride=4。
- 结果：`battle_100k` 200t 阵亡 `16,541→24,806`，两军平均 z 从 tick1 `111.7/136.4` 收敛到 tick200 `122.7/125.9` 停在接触面；`battle_10k` 阵亡 `2,707→2,897`；workers 1/4 哈希一致 `battle_100k 0x0c9dfc6718ee8fb6`、`battle_10k 0x8c6acc03990fa883`；`archer_duel_100k` 不变 `0xf7aa0cc6461e5113`；`craft-sim-ecs` 20 passed、`craft-app --lib` 90 passed。

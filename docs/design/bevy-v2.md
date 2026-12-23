# Craft-rs Bevy v2 架构设计 RFC

- 关联 issue：#71（Bevy 原生 v2 架构设计与效果评估 Demo）
- 状态：验证完成（冻结/维护）— **全量重写 No-Go，保留 v2 作为并行架构/内核验证平台，局部设计按主线独立 issue 回流**；最终决策见 [Go/No-Go 最终决策记录](v2-go-no-go-decision.md)、[主线后续 issue 草稿](v2-mainline-followups.md)；完整证据见 [验证报告及并行复评 §3.4/§3.5/§5](bevy-v2-validation-report.md) 与 [clean-slate 重新分层探针](bevy-v2-native-rearchitecture.md)、[共享 ComputeTaskPool 竞争验证](bevy-v2-pool-contention.md)、[v1 生产会话池竞争对照](v1-pool-contention.md)、[真实 craft-app GUI 基线](craft-app-gui-validation.md)、[生产 AcquireGrid 接入验证](v2-production-acquire-validation.md)、[生产 Combat 武器档案接入验证](v2-production-combat-validation.md)、[生产 SepGrid 接入验证](v2-production-separation-validation.md)、[真实 GUI v2 后端接入验证](v2-gui-backend-validation.md)、[生产玩法全链路验证](v2-production-full-validation.md)、[共享内核 crate](shared-sim-kernel-crate.md)、[共享 API crate](craft-sim-api-crate.md)、[GUI 快照桥优化](v2-gui-bridge-optimization.md)、[v1/v2 差分 harness](v2-differential-harness.md)
- 分支：`v2/bevy-poc`（验证分支，不修改 `main` 现有性能路线）
- 目标：在充分利用 Bevy 机制的前提下，复刻当前模拟/玩法/表现能力，获得更好的性能、可维护性与可扩展性；支持未来飞行单位、火枪手等内容，同时保持固定步长确定性与现有工具链可用。

## 1. 背景与约束

当前项目是“纯 Rust 确定性模拟内核 + 分离的表现/工具层 + Bevy GUI”的结构：

- `craft-core` / `craft-voxel` / `craft-nav` / `craft-spatial` 提供数学、体素、导航/流场、空间索引，均不依赖 Bevy；
- `craft-sim` 是单体 `SimWorld`：`Vec<Unit>`/`Vec<Squad>` + 若干稀疏 `HashMap` 侧表 + 手写阶段调度/并行；
- `craft-game` 负责场景、规则、回放、会话与地形同步；
- `craft-tools` 是无头基准/回归工具；
- `craft-app` 是 Bevy GUI：主线程负责渲染/输入，后台线程 `SimWorker` 持有 `SimWorld`，通过通道交换指令与快照。

v2 必须解决/保留的关键点：

1. **确定性**：固定 32Hz 逻辑 tick；同种子同平台 `state_hash` 稳定；线程数/调度不改变结果；快照按稳定 `SimId` 排序；
2. **性能**：当前已有高度优化的算法内核（流场 Dial、分离稀疏累积/链式桶、流场预取、空间网格、并行分片），不能因为套 ECS 而丢失；
3. **依赖边界**：无头工具和纯算法 crate 不应被迫依赖完整 `bevy`（渲染/winit/Audio 等）；
4. **可维护性/扩展性**：新增单位（飞行、火枪手）应通过组件、蓝图与插件扩展，而不是不断扩散 `match UnitKind`；
5. **渐进验证**：先 PoC 对比再决定是否全量迁移；不阻塞主线性能路线。

## 2. 核心决策摘要

| 编号 | 决策 | 结论 |
| --- | --- | --- |
| D1 | 依赖分层 | 纯算法 crate 保持 Bevy-free；模拟 v2 仅用模块化 Bevy crate（`bevy_ecs`/`bevy_app`/`bevy_time` 等），GUI 才用完整 `bevy` |
| D2 | 模拟架构 | **ECS 编排 + 确定性内核混合**：ECS 管理实体/组件/资源/调度；流场、空间索引、分离/弹道等热点内核保留为纯 Rust 函数/资源，按稳定 `SimId` 读写 |
| D3 | World/线程 | GUI 下模拟仍在独立工作线程拥有的 Bevy `App`（或显式单个 SubApp）中运行；无头 runner 用同一个 SimApp 显式跑固定 tick；不依赖 `FixedUpdate` 虚拟时间 |
| D4 | 数据模型 | 稳定 `SimId` 与 `Entity` 分离；热组件保持稳定 archetype，稀有/能力组件用 SparseSet/组件；逻辑用组件能力而不是按 `UnitKind` 分支；`UnitKind`/蓝图 id 只作为数据/表现 tag |
| D5 | 调度契约 | 显式 `SystemSet` 顺序 + `.chain()`；热点阶段采用**阶段内数据并行**（`Query::par_iter_mut`/纯内核 + `ComputeTaskPool::scope`），固定逻辑分片并与物理 worker 数解耦；`MultiThreadedExecutor` 仅用于访问集确实不相交的系统；禁止依赖并行命令/事件/无序集合/查询输出顺序；ambiguity detection 进验证 |
| D6 | 插件边界 | Spatial/Terrain/Acquire/Movement/Separation/Combat/Projectile/Fire/Ability/Snapshot 各自 Plugin/Module；插件只通过明确 SystemSet 挂载 |
| D7 | 蓝图/未来单位 | 数据驱动 `UnitBlueprint` 在启动时编译为不可变 `StaticCatalog`；能力由组件 + 插件系统实现；飞行/火枪手作为新增组件和插件接入 |
| D8 | 表现/工具 | `craft-app` 继续消费快照（独立表现 ECS World）；`craft-tools` 只构建 headless SimApp，不引入渲染/winit |

## 3. Crate 与依赖拓扑

目标拓扑（PoC 可先只新增 `craft-sim-bevy` 与最小共享类型 crate）：

```text
craft-core                 (纯数学/RNG/TerrainQuery；不依赖 Bevy)
├─ craft-voxel             (纯体素/生成/破坏/网格化)
├─ craft-nav               (NavGrid/FlowField/PathPlanner)
├─ craft-spatial           (SpatialHash 等空间索引)
└─ craft-sim-api           (纯类型：SimId/TeamId/Order/Blueprint/Config/Snapshot/Event/Stats)
   ├─ craft-sim            (v1 保持；对比基线)
   ├─ craft-sim-bevy       (v2 Bevy ECS 实现；只依赖模块化 bevy_ecs/app/time/tasks/math 等)
   ├─ craft-game           (场景/规则/回放/会话；面向 SimBackend 或 SimApi)
   └─ craft-tools          (headless runner / bench / soak；v2 静态链接 SimApp，不拉 render)

craft-app                  (完整 Bevy GUI/渲染/输入；通过快照与 SimWorker 通信)
```

依赖原则：

- `bevy` workspace 完整 meta crate 只允许出现在 `craft-app`；
- `craft-sim-bevy` 初期只依赖 `bevy_ecs` + `bevy_app` + `bevy_time`（若使用）+ `bevy_tasks`（按需），不启用 `bevy_render`/`bevy_winit`/`bevy_audio`/`bevy_asset`；
- `craft-core`/`craft-nav`/`craft-voxel`/`craft-spatial` 不引入 Bevy；如需共享向量类型，继续使用 `glam`（`bevy_math` 底层也是 glam，接口处零拷贝/直接复用类型）；
- `craft-sim-api` 是纯 Rust crate，既供 v1/v2 对比，也避免 `craft-game` 与某个模拟实现强耦合；
- 最终是否让 `craft-game`/`craft-tools` 直接切换 v2 由 PoC Go/No-Go 决定；验证分支可以先保留 v1 并行对比。

## 4. 模拟 World 模型与运行方式

### 4.1 模拟 App / 工作线程

推荐默认方案：**独立 `SimApp` + 专用工作线程**。

- `craft-sim-bevy` 提供构造器：`SimApp::new(config, catalog, scene_assets)`，内部 `App` 只注册模拟插件和必要资源；
- GUI（`craft-app`）主 `App` 只负责渲染、输入、相机、HUD/表现投影；`SimWorker` 线程拥有自己的模拟 World/App，通过有界通道交换：
  - `CommandInbox`：场景初始化、指令、回放输入、暂停/倍速/重置；
  - `SnapshotOutbox`：按 SimId 升序的 `SimSnapshot`/`ProjectileSnapshot`/`FirePatchSnapshot`/事件/地形补丁/统计；
- 主线程仍负责把多个异步结果按 tick 合并到表现层插值缓冲，不直接触碰模拟 World；
- 无头 `craft-tools` 使用同一 SimApp，直接 `app.step_fixed_tick(tick_index)` 循环，不启动窗口/渲染。

### 4.2 SubApp 的使用边界

Bevy 0.20 的 `SubApps` 可用于 World 隔离与 extract，但当前已确认/需要验证的限制：

- `SubApps` 集合按 HashMap 持有，迭代顺序不应作为确定性语义；
- `SubApps::update` 的顺序（main 更新 → extract → subapp 更新）和默认 extract 方向不适合作固定步长权威模拟的隐式驱动；
- `SubApp` 适合作为**显式的单模拟子 App**（例如在 `craft-app` 内或独立 worker 内），由我们手动调用固定 tick/提取流程，而不是依赖 `SubApps::update` 的全量遍历。

因此：

- **默认实现**：模拟线程内一个独立 `App`（等价于单一模拟 World），通过显式 API 推进；
- **PoC 必做验证项**：比较“独立 SimApp 线程”与“主 App 下一个显式 SimSubApp”两种组织方式的复杂度/开销/确定性；只有证明 SubApp 带来净收益且顺序完全显式时才采用。

### 4.3 固定步长与渲染帧解耦

不使用 `FixedUpdate` / `Time<Fixed>` 驱动权威模拟（可能一帧跑 0/1/多次，线程与渲染帧率会影响调度）：

- 模拟统一入口：`advance_simulation_tick(tick_index: u64)`，调用一个明确的 `SimTick` Schedule；
- 无头：依次 `step_fixed_tick(0..ticks)`；
- GUI：主线程保留现有 accumulator/in-flight 调度策略，工作线程按请求逐 tick 执行；表现层继续做快照插值；
- `tick_index` 由模拟步进器维护，是 RNG、AI 错峰、目标准入/冷却等逻辑的显式输入，不读取系统墙钟或帧时间。

## 5. 数据模型：组件、资源、SimId

### 5.1 SimId 与 Entity

- 每个单位/小队/弹丸/火场都有稳定外部 ID（`SimId`/现有 `UnitId`/`SquadId`）；`Entity` 只作 ECS 内部句柄，**绝不进入哈希、排序键或回放/快照**；
- `SimIndex` Resource 维护 `SimId -> Entity`（及排序用稠密数组）；所有事件/快照/伤害结算按 SimId 升序；
- Entity 生命周期：spawn 顺序确定；删除/复用不改变 SimId；并行系统不直接依赖 Entity 顺序。

### 5.2 热组件（稳定 archetype）

尽量减少每 tick 添加/移除组件导致 archetype 迁移；热状态优先固定组件/紧凑字段：

- `SimUnit { sim_id, team, blueprint_id, unit_kind_tag }`：身份与蓝图/表现 tag；
- `SimPose { pos: Vec3, yaw: f32 }`：权威位置/朝向（地形高度可按需由导航/地形查询）；
- `SimVelocity { momentum: Vec2, knockback: Vec2, stagger, impact_cooldown }`；
- `SimHealth { hp, max_hp }`；
- `SimOrderState { order: Option<Order>, target: Option<UnitId>, state: UnitState, stuck_ticks, ... }`；
- `SimCombat { attack_phase, attack_cooldown, windup_timer, windup_total, windup_target, ... }`；
- `SimMovement { charge, charge_arrived, slot_offset, ... }`；
- `SimLod { stride: u8, phase: u8 }`；
- `SimSquad { squad_id, member_index/slot, leader? }`（并非所有单位都需要多组件；按访问频率和 query 模式划分，PoC 实测 archetype/查询成本）。

### 5.3 稀有/能力组件

- 仅少数单位拥有的能力/状态使用稀疏组件或 SparseSet，避免污染热 archetype：
  - `Burning`（火场灼烧）；
  - `RoseKnightSpin`（玫瑰骑士旋转大剑）；
  - `HorseArcherMode`（弓骑双武器/换武状态）；
  - `Skirmisher`（风筝/避让状态）；
  - 未来：`Flying`、`FlightState`、`Firearm`（弹药/装填/齐射）等。
- 系统通过能力组件/Query 过滤（例如 `Query<&mut Firearm, With<Musketeer>>`），核心系统不写 `match UnitKind`；
- `UnitKind` 尽量只出现在数据 tag、快照/回放/表现层和兼容接口；新单位通过蓝图 + 组件 + 插件接入。

### 5.4 资源（Resource）与外部内核

- 全局静态数据：`SimConfig`、`StaticCatalog`（单位/武器/技能/视觉元数据）、`ScenarioRuntime`、`TickClock`/`TickStats`；
- 确定性基础设施：`SimRngRegistry`（按 SimId/种子派生每条独立 RNG，禁止全局 thread RNG）、`EventQueue`、`StateHasher`；
- 专用算法内核（保留高效纯 Rust 结构，不做成逐实体 ECS 组件）：
  - `NavGrid`、`NavReach`、`FlowCache`、`FlowPrefetch`；
  - `AcquireGrid`、`SpatialHash`/`SepGrid`（或 v2 内核适配）；
  - `VoxelWorld`/地形、`ProjectileStore`（或实体化弹丸，按实测决定）；
  - `StagePool`/确定性并行执行器（与 Bevy ComputeTaskPool 的关系在 PoC 实测隔离/线程数配置）。
- 这些资源通过 Systems 读写，但内部仍是当前经过性能验证的数组/网格算法。

### 5.5 混合架构原则（关键）

不把所有东西都改写成 ECS query 循环：

- ECS 负责：实体/组件生命周期、能力组合、插件注册、阶段调度、系统依赖声明、命令/事件、表现端集成；
- 确定性热内核负责：流场 Dial、分离网格与稀疏累积、空间查询、移动 steering、弹道求解、DDA 等逐单位密集数值循环；
- 阶段边界以紧凑数组/快照视图衔接（按 SimId 升序），确保：
  - 候选对遍历顺序、松弛顺序、浮点累加顺序与 v1 一致；
  - 可以逐位对齐 `state_hash`；
  - 性能不回退，同时保留 Bevy 的模块化/组件化维护收益。

## 6. 调度与确定性契约

### 6.1 Schedule / SystemSet

在 `SimTick` Schedule 中显式声明阶段（示例）：

```text
TickBegin
  -> HierarchyAI -> ValidateTargets
  -> AcquireGrid -> RefreshSquadTargets
  -> Movement
  -> Separation
  -> Combat
  -> Projectile
  -> Fire
  -> TerrainSync
  -> TickEnd (events/snapshot outbox/stats/hash)
```

- 每个插件把系统注册到明确的 `SimSet`，跨阶段依赖用 `.chain()` / `.before()` / `.after()`；
- 不在插件间通过“碰巧的插入顺序”决定执行顺序；
- 在 CI/PoC 验证中开启 Schedule ambiguity detection（Error 或至少严格检查，作为可维护性门禁）；
- 需要表现/快照提取的步骤放在 `TickEnd` 或显式 `Extract` 函数中，不混入逻辑阶段。

### 6.2 并行策略（2026-12-23 并行复评修订）

实测前提（详见验证报告 §3.4）：初版 PoC 未启用 `multi_threaded`/未初始化 `ComputeTaskPool`，因此没有利用 Bevy 并行；补测在 4 worker 下把 100k/300k tick 降低约 44%，movement 约 3.1x/3.5x、固定 4 分片 separation 约 2.1x，1/2/4/8 worker 哈希一致。另一方面，仅打开 Bevy `MultiThreadedExecutor` 对当前 `.chain()` 阶段链几乎零收益；并行不能靠 ECS 自动获得。

**并行分层**：

1. **阶段内数据并行（首选）**：
   - 逐实体无交叉写的热点系统用 `Query::par_iter_mut`（如移动）或抽取稳定 `SimId` 稠密数组后由纯 Rust 内核使用 `ComputeTaskPool::scope`（如 separation）；不要把跨单位空间算法硬塞进 ECS query；
   - 逻辑分片数固定（separation=4，与 v1 `SEP_DETERMINISTIC_SHARDS` 对齐），物理 worker 数只决定执行线程；每分片局部缓冲按固定分片索引与 `SimId` 顺序归约，保证算术分组与线程数无关；
   - 任务池参数/批大小需实测；1/2/4/8 worker 结果与重复运行逐位一致是门禁，不得以 worker 数改变分片数/哈希结果。
2. **系统级并行（`MultiThreadedExecutor`）**：
   - 仅用于访问集不相交、无顺序依赖的独立系统（例如互不冲突的能力状态更新）；对共享 `&mut SimPose`/`&mut SimHealth` 的因果阶段无效，反而增加调度开销；
   - 新增能力插件应只读共享状态、写**各自能力组件/意图缓冲**；需要改共享热门组件时，由后续确定性 resolver 按固定 `SimId`/插件顺序合并，而不是并行直写；
   - 避免隐藏冲突：不要让所有系统都写同一个 `ResMut<StageDurations>`/统计资源；并行统计改为独立资源或仅诊断模式收集，不进入权威状态；
3. **快照/哈希**：
   - 并行查询输出顺序不保证与 `SimId` 一致（实测 300k 并行收集后排序 `0.10→4.8 ms`、总快照 `2.4→7.1 ms`）；必须维护稳定 `SimId` 稠密索引/固定有序分块并按块顺序拼接，不能用并行查询乱序后再全量排序；
   - 串行 FNV 会成为 Amdahl 瓶颈（300k 约 1.9 ms）；若要并行哈希，采用记录级哈希并行计算 + 固定顺序折叠，并显式升级哈希口径/测试；
4. **线程池/宿主预算（已实测竞争风险）**：
   - `ComputeTaskPool` 是进程级全局池；且 Bevy 0.20 的 `MultiThreadedExecutor` 与 `Query::par_iter*` 硬编码该池。GUI 渲染类任务共享池时（探针：4×1M burn task），100k `shared-multi` tick p95 `2.361→6.271ms`（**+165.6%**）、300k `6.597→12.005ms`（+82.0%）；全部哈希仍一致但尾延迟不可接受，详见 [bevy-v2-pool-contention.md](bevy-v2-pool-contention.md)；
   - 只把 separation/snapshot 换到局部 `TaskPool` 仍退化（100k p95 +73.6%）：movement 仍走 `Query::par_iter_mut` 全局池，且局部池与全局池并发导致过订阅；
   - 当前全私有池（Direct）改用 **`Query::contiguous_iter_mut()` 直接拿 Table 列切片**（`ContiguousMut<NtPose>` + `&[NtOrder]` + `&[NtMoveStats]`），私有 `TaskPool` 固定 4 分片在切片上原地更新，无 query→buffer→entity 复制/随机写回，配合 `SingleThreadedExecutor` 与私有 separation/snapshot：4-worker 无竞争 tick 100k `2.094` vs 共享 `2.140ms`、300k `6.317` vs `6.267ms`，**已追平共享吞吐**；但 4+4 线程在 4 个渲染任务下仍过订阅（p95 +86%/+50%）；**2-worker 私有池**竞争 p95 仅 +9.3%（100k）/+3.3%（300k），强竞争下 100k p95 `3.300` vs `6.271ms`（-47.4%）、300k `9.226` vs `12.005ms`（-23.1%），代价无竞争基线慢 32%～37%；
   - 真实 v1 生产 `GameSession` 对照（[v1-pool-contention.md](v1-pool-contention.md)）：私有 Rayon `StagePool` 在轻帧下 100k p95 +3.3%（隔离全局队列），但重帧/连续争抢 p95 +55.5%/+35.9%（sim_workers=2 重帧 +42.8%），300k 重帧 +9.1%；**私有池不等于 CPU/线程预算免疫**，v1 未来扩展同样必须治理 GUI 突发与核心隔离；
   - 可行决策：A）模拟 worker 采用**单线程 executor + 私有确定性 `TaskPool` + `Query::contiguous_iter_mut()` 列切片原地内核**（不调用 `Query::par_iter*`/共享 `MultiThreadedExecutor`），按宿主剩余性能核与渲染并发做 worker 预算（本机 4P+4 渲染任务下 w2 稳定、w3/w4 过订阅；但在 60Hz 占空比帧负载下 w4 avg/p95 优于共享池、w2 尾延迟最稳）；热组件稳定 Table + 稀有组件 SparseSet 以保证 contiguous 少 table；B）若坚持共享池/system 级并行，必须显式配置总池线程 `≥ 模拟 worker 槽位 + 渲染并发任务 + margin`，限制渲染并发/任务粒度，以 p95 作为验收门禁；C）v1 即使不改用 Bevy，也需同样治理私有多 worker 池与渲染突发竞争，不能仅依赖 Rayon 私有池；
   - 60Hz 占空比帧负载（每 16.67ms 提交 4 个 burn 任务）：轻帧 duty ~10% 即便共享池 100k p95 +38.7%；重帧 duty ~35% 共享池 100k p95 2.361→7.371ms（+212%）、300k 6.597→11.730ms（+78%）；私有 contiguous **w4** 重帧 avg/p95 100k 2.554/4.490ms、300k 7.356/9.177ms（优于共享）；**w2** 重帧 100k 2.945/3.347ms、300k 8.915/9.368ms（近隔离，代价无竞争慢 32%～37%）。

**Clean-slate 分层/组件布局补充（探针实测，见 [native-rearchitecture](bevy-v2-native-rearchitecture.md)）**：

- **system 级并行的边界**：把独立能力/状态域拆成访问集不相交的 system（只读共享状态、各写自身组件/意图/统计）后，`MultiThreadedExecutor` 可让这些原本被阶段链串行的操作与 movement/separation 重叠；探针在阶段内并行基础上额外降低约 5%～9%（轻能力）至 10%～12%（重位置读能力 + dataflow 意图层）；
- **同组件阶段不能靠拆 system 并行**：Bevy 访问冲突按组件/资源类型判定，`With`/`Without` 不会让同写 `SimPose`/`SimHealth` 的多个查询并行；movement→separation 等同组件因果阶段必须保留阶段内 `par_iter`/固定分片内核（或显式拆成不同组件层，但需承担跨层 join/合并成本）；
- **dataflow/意图层是条件收益**：读 tick 起始只读 `Pose`、写 `MoveDelta`/目标意图，再统一 `Integrate`，可让依赖位置的能力与 movement 并行；但轻能力时写回/整合开销会吃掉收益，只有读侧工作足够重且规则语义允许（评估基于 tick 起始位置、resolver 延迟提交）才启用；
- **缓存友好依赖严谨数据布局**：热组件保持稳定 Table archetype；稀有/能力组件默认 SparseSet（或独立侧表），避免高频 add/remove Table 组件。探针中仅把 4 个能力组件从 SparseSet 改为 Table（同逻辑/同哈希），100k/300k tick 退化 **+84%/+92%**、separation **+142%/+166%**；`ResMut<Timing>` 等共享可变统计也会制造隐藏 system 冲突，应使用独立资源或只读原子统计；
- **快照/哈希**：setup 期建立 `SimId` 升序稠密 Entity 索引，按固定块并行计算 per-record 哈希再按块序折叠；避免并行查询乱序后再排序/大结构体排序。探针中 100k snapshot 约 `1.66→0.42ms`、300k 串行 `3.55ms`/并行 `1.25ms`（探针哈希字段口径与 PoC 不同）。

**禁止依赖**：

- 并行命令/事件队列产生顺序、`HashMap`/`HashSet` 迭代顺序、Entity 分配/复用/查询输出顺序、系统墙钟或渲染帧时间。

所有跨系统输出排序键为 `SimId`；随机数按实体独立流；跨平台哈希仍遵循相同平台确定性口径。

### 6.3 快照/哈希/回放

- `SnapshotExtract` 按 `SimId` 排序输出 `SimSnapshot`/`ProjectileSnapshot`/`FirePatchSnapshot`/事件；
- 状态哈希只覆盖权威模拟字段（不含 Bevy `Entity`、系统执行统计、表现插值/粒子）；
- 回放日志仍使用纯数据 `OrderConfig`/`SimId`，不记录 Entity；
- 事件在 tick 内按固定阶段+tick顺序入队，主线程只消费已排序事件列表。

## 7. 插件边界清单

| 插件/模块 | 主要职责 | 依赖/输出 |
| --- | --- | --- |
| `CoreSimPlugin` | Config/Catalog/TickClock/SimIdIndex/EventQueue/StateHash/StageStats | 提供所有插件基础资源与 `SimSet` 定义 |
| `TerrainPlugin` | 体素世界/导航同步、爆炸地形事件处理、NavGrid/Reach 更新 | 复用 `craft-voxel`/`craft-nav` |
| `HierarchyAiPlugin` | 阵营战役目标、战斗群、小队目标与指令下发 | 读取 SimIndex/Squad/Unit 状态，写 Order/Target |
| `AcquirePlugin` | 粗粒度索敌网格重建、共享目标刷新 | 使用 `AcquireGrid` 纯内核 |
| `MovementPlugin` | 流场缓存/预取、阵型/追击/避让 steering、移动提交 | 使用 `craft-nav` 与确定性并行执行器 |
| `SeparationPlugin` | SepGrid 构建、稀疏分片累积、apply 推送/击退/伤害 | 复用当前 `SepGrid`/链式桶优化 |
| `CombatPlugin` | 近战/远程决策、前摇/冷却、伤害结算、能力触发 | 写事件/Health/CombatState；不直接依赖渲染 |
| `ProjectilePlugin` | 弹丸积分、命中查询、爆炸/溅射/火油命中 | 使用空间索引/地形查询 |
| `FirePlugin` | 火场生命周期、灼烧 tick/伤害 | 事件驱动 |
| `AbilityPlugin`（可拆多插件） | `Burning`/`RoseSpin`/`HorseArchery` 及未来 `Flight`/`Firearm` 能力系统 | 仅对能力组件 Query 生效 |
| `SnapshotPlugin` / `Extract` | 权威快照、统计、事件与哈希输出 | 供 GUI worker/headless/tools 共用 |
| `craft-app` 表现插件 | 渲染实例化、网格、相机、输入、投影/插值、HUD、特效/音频 | 独立 Bevy App；消费快照与指令通道 |

插件边界原则：

- `craft-sim-bevy` 内每个插件可单独注册/测试；场景/工具只选择必要插件；
- 插件之间通过资源/组件/事件契约通信，不直接访问其他插件的私有状态；
- 预留 `SimEvent`/快照扩展点，表现层对未知事件可忽略（版本化/新增变体时集中适配）。

## 8. 数据驱动蓝图与未来内容扩展

### 8.1 UnitBlueprint / StaticCatalog

启动时将场景/资产中的蓝图解析为不可变目录（不在 tick 中异步加载资产）：

```rust
struct UnitBlueprint {
    id: BlueprintId,
    kind_tag: UnitKindTag, // 兼容表现/回放/统计
    stats: UnitStats,
    mass: f32,
    formation: FormationDef,
    ai_role: GroupRole,
    capabilities: Vec<CapabilitySpec>, // 生成对应组件
    weapons: Vec<WeaponSpec>,
    visual: VisualSpec,
}
```

- Spawner 根据 `capabilities` 添加组件（`Flying`/`Firearm`/`Skirmisher`/...）；
- `StaticCatalog` 是不可变 Resource，可在场景构建期验证/预热（流场预取等），tick 内无 I/O/资产异步等待；
- 蓝图 tags 稳定编码到回放/快照/哈希；未来单位新增无需修改核心 `match UnitKind`；
- **扩展并行契约**：能力系统默认只读共享状态、写自身能力组件/意图缓冲；需要修改 `SimPose`/`SimHealth` 等共享热门状态时，由后续确定性 resolver 按固定 `SimId`/插件顺序合并，避免新能力将原本可并行的阶段重新串行化。

### 8.2 飞行单位

- 新增组件：`Flying`（tag）、`FlightState { altitude, climb_rate, airspeed, ... }`、可选 `AirNavigation`；
- 新增插件 `FlightPlugin`：
  - 系统挂载在 `HierarchyAI` 后、`Movement` 阶段或独立 `AirMovement` Set；
  - 使用 3D/分层导航/流场或纯 steering（按飞行规则）；与地面分离/碰撞通过 `AltitudeBand` 过滤，必要时使用独立 3D 空间索引；
  - `CombatPlugin` 查询目标时支持 altitude/可攻击层级；`ProjectilePlugin` 支持对空命中（3D 包围/高度判定）；
  - 快照新增飞行字段/或保持扩展字段，表现层通过飞行组件生成悬浮/扇翅动画，无需核心分支判兵种。
- 验证：飞行单位蓝图的 spawn、移动、对地/对空战斗、地形/爆炸交互均可通过新增组件+插件完成，不修改 `UnitKind` 枚举分支（枚举仅保留 tag 兼容）。

### 8.3 火枪手（Musketeer）

- 新增组件：`Firearm { ammo, reload_timer, fire_mode, ... }`、`VolleyFormation`（可选）；
- 新增插件 `GunpowderPlugin`：
  - 在 `Combat` 阶段加入火枪装填/瞄准/齐射系统（按能力组件过滤）；
  - 子弹使用数据驱动 `ProjectileSpec` 或新 projectile kind，通过 `ProjectilePlugin` 通用发射接口；
  - 烟雾/火光/枪声作为 `SimEvent`/表现事件，由表现层处理；如需影响模拟（如烟幕遮蔽），作为独立组件/规则系统接入；
  - 与现有 `HorseArcher`/`Skirmisher` 类似，用 SparseSet/能力组件承载稀疏状态，避免污染热结构。
- 验证：新增火枪手仅新增蓝图 + 组件 + 插件/系统 + 少量测试，无需改动 `craft-sim-bevy` 核心单位遍历的兵种分支。

## 9. PoC 验证计划（`v2/bevy-poc` 分支）

### Phase 0：依赖与机制验证（先做，低成本）

- 在 `v2/bevy-poc` 新建最小原型 crate（或先基准 crate）：
  - 仅依赖模块化 Bevy crate；确认 `craft-tools` 的依赖树不包含 `bevy_render`/`bevy_winit`；
  - 验证 `SubApp` API/update 顺序、`Schedule` executor 行为、ambiguity detection、固定 tick 手动执行；
  - 对比独立 worker App vs 主 App 单 SubApp 方案；记录结论。
- 用 100k 空实体/简单查询跑微基准，评估 ECS 查询/调度开销和 archetype 影响。

### Phase 1：垂直切片（核心验证）

- 构建 `craft-sim-bevy` 最小场景：组件/资源模型、`StaticCatalog`、场景生成、`SimTick` Schedule；
- 迁移/复用：单位生成、AcquireGrid、Movement（含流场/预取/formation/steer）、Separation（含稀疏累积/链式桶）；先不做完整战斗/弹道/表现；
- 同一 `alpha_10k`/`alpha_100k`/`alpha_300k` 场景与 deterministic RNG，提供 headless runner，输出与现有 `craft-tools` 同构的 tick/stage/RSS/state_hash 报告；
- 与 v1 同算法/同输入对比状态哈希与可观察状态；若由于 ECS/数学类型差异不能逐位一致，定义字段级/行为级对比口径并在报告中明确。

### Phase 2：完整闭环与插件化验证

- 接入 Combat/Projectile/Fire/TerrainSync/Snapshot；复用现有场景/回放/胜负规则；
- 接入 GUI 快照桥，验证主线程渲染/插值不阻塞与现有画面行为一致；
- 用“新增一个最小能力组件 + 插件”验证扩展模式（例如火枪手/飞行单位的骨架测试）。

### Phase 3：评估与 Go/No-Go

评估矩阵：

- **性能**：10k/100k/300k 的 tick avg/p50/p95/p99/max、stage_ms、CPU 利用率、1/2/4/8 worker 扩展、RSS、snapshot/extract 成本；
- **确定性**：同平台重复运行、不同线程数/不同调度配置下 `state_hash` 一致；跨平台口径说明；
- **工程成本**：编译时间、依赖树大小（无头工具不拉渲染栈）、代码量/可读性、测试迁移成本、新增单位改动面；
- **回归风险**：与当前 v1 场景/测试/回放/工具行为的对齐清单。

Go 条件（建议）：

1. 核心性能目标：100k/300k 不低于当前优化后 v1 的 p95（平均耗时最好持平/更优），且确定性、线程数无关性通过；
2. `craft-tools` 不引入渲染/winit；构建/依赖成本可接受；
3. 新增组件/插件扩展路径明显优于当前 `match UnitKind` + 大 `SimWorld` 字段扩展；
4. 现有场景/规则/回放/工具可渐进迁移或提供适配层。

不达性能门槛但架构/可维护性有明确收益时，结论可以是“不全量重写，仅回流组件/插件组织模式”，而不是强行迁移。

## 10. 风险与待验证问题

- **ECS 查询/调度开销**：100k 单位下 Bevy 系统/查询可能比手写 dense 循环慢（初版单线程 PoC 100k 慢于完整 v1）；必须用混合内核并基准验证，不能假设自动变快；并行收益需显式用 `par_iter`/TaskPool/固定分片兑现；
- **Archetype 碎片化（已量化风险）**：能力组件频繁 add/remove 会导致 archetype 迁移；clean-slate 探针中把能力组件从 SparseSet 改为普通 Table（同逻辑/同哈希）使 100k/300k tick +84%/+92%、separation +142%/+166%；优先稳定热组件 + SparseSet/侧表能力状态，避免 tick 内 Table 组件增删；
- **并行调度非确定性/收益边界**：固定逻辑分片 + 固定归约顺序已验证 1/2/4/8 worker 哈希一致；但系统级并行只对无冲突访问有效，快照/哈希/共享组件可能成为 Amdahl 瓶颈；**GUI 共享池竞争已实测**（[bevy-v2-pool-contention.md](bevy-v2-pool-contention.md)）：渲染类 4×1M burn 任务使共享池 100k p95 +166%、300k +82%；局部专用池仍 +74%；全私有池用 `Query::contiguous_iter_mut()` 直写 Table 列切片后 4-worker 无竞争吞吐已追平共享池（100k 2.094 vs 2.140、300k 6.317 vs 6.267），2-worker 竞争 p95 仅 +9.3%/+3.3%，强竞争下 p95 优 23%～47%，代价 w2 无竞争慢 32%～37%；**真实 v1 对照**（[v1-pool-contention.md](v1-pool-contention.md)）轻帧 p95 +3.3%，但重帧 +55.5%/连续 +35.9%（300k 重帧 +9.1%），证明私有 StagePool 同样无法免疫 CPU 争抢，线程预算/帧限流/核心隔离是 v1/v2 共同约束；**真实 `craft-app` GUI 基线**（[craft-app-gui-validation.md](craft-app-gui-validation.md)）60fps 下 v1 SimWorker 4 worker 100k sim p95 7.70ms、300k 19.76ms（<31.25ms tick，pack 2.2～3.1ms；2/1 worker 更慢无尾延迟优势），300k worker 已占 tick ~58%～63%，未来扩展余量有限；v2 尚未接入真实 GUI；
- **SubApp/Asset 时机**：SubApps 无序集合/更新方向与 Asset 异步加载不能泄漏到确定性 tick；蓝图加载必须在 tick 外完成；
- **数学/类型一致性**：`bevy_math` 与 `craft-core` 的 glam 版本/类型布局需核对；跨平台浮点哈希口径沿用现有约定；
- **外观/表现边界**：不要因为迁移 Bevy 而让模拟层直接操作渲染组件；继续通过权威快照/事件隔离，便于无头工具、回放和未来帧同步；
- **迁移范围**：v2 分支先 PoC，不修改 `main` 的性能关键实现；每个阶段保留与 v1 的对照基准和开关。生产内核接入阶段临时新增 `craft-sim` 依赖（复用 `UnitKind`/武器档案/`effective_damage`，依赖包 88→95，仍无 render/winit）；最终应把共享类型/内核抽成独立纯 Rust crate，避免 v2 依赖整个 v1 sim。

## 11. 下一步（本分支顺序，并行复评后）

1. ~~先建 PoC crate/基准脚手架，完成 Phase 0 机制与依赖验证~~（已完成）；
2. ~~实现 Phase 1 的 `craft-sim-bevy` 垂直切片并发布首轮性能/确定性数据~~（已完成，含 1/2/4/8 worker 并行补测）；
3. 若继续 Phase 2/3：AcquireGrid/Combat/SepGrid 与 `--prod-full` 全链路已接入 clean-slate（地形/LOS、steering+flow 预取、Squad 士气/溃逃/共享目标、旋转大剑/重斩/切武器/风筝、弹丸弹道/溅射、FirePot 火场/灼烧、死亡/事件；6 配置跨模式/worker/pool 哈希一致、旧模式哈希不变；能力 marker 组件化 + Squad 13tick 共享目标优化后 100k prod-full 10.2ms/300k 32.8ms，15 tests passed，尚未与 v1 字段级哈希对齐）；真实 GUI `CRAFT_V2_BACKEND=1` 默认 prod-full，100k w4 `sim_ms` 约 14.75～15.59/16.6～18.6ms（60fps 预算内），300k 经地形高度缓存/回填去重 + SnapshotProjector/导出快路径后由 83.28/101.10 降至 **36.22/45.02ms**（累计 p95 -55.5%，仍超预算）；共享内核/契约已拆为纯 Rust `craft-sim-kernel`（定义/伤害/弹道）与 `craft-sim-api`（SimSnapshot/SimEvent/SimConfig/UnitState），`craft-sim-bevy` 已移除 `craft-sim` 依赖（只依赖 kernel+api 与纯 Rust `craft-voxel`/`craft-spatial`），v2 与 v1 world 实现完全解耦且哈希不变；已做 store digest 固定分片并行化与 `full_combat` contiguous Table 列切片（100k ~9.0ms、300k ~28.8ms，哈希更新/不变按阶段记录）；下一步继续战斗稀疏/队列并行化、v1 字段哈希对齐与 GUI 300k 预算优化、补齐 Squad 阵型/AI/动态流场与 v1 字段哈希对齐、优化 GUI 300k 快照桥；
4. 对主线 v1：优先回流“能力/蓝图组件化 + 稀疏能力侧表/缓存局部性 + 并行意图/固定分片契约 + SimId 有序快照”，不引入 Bevy 依赖；v1 私有 `StagePool` 已在并发隔离上具备架构优势。

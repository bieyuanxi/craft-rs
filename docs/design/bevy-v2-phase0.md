# Bevy v2 PoC — Phase 0 / Phase 1 脚手架验证报告

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 原型 crate：`crates/craft-sim-bevy`（`craft-v2-poc` headless 二进制）
- 设计依据：[`bevy-v2.md`](bevy-v2.md)
- 结论：Phase 0 机制/依赖验证通过，Phase 1 已建立可运行 ECS 垂直切片脚手架；当前还不是完整性能对照或 Go/No-Go 结论。
- 并行架构复评补记（2026-12-23）：本页记录初始单线程脚手架；后续已启用 `multi_threaded` + `ComputeTaskPool` 完成 1/2/4/8 worker movement/separation 并行与哈希一致验证，见 [验证报告 §3.4/§5](bevy-v2-validation-report.md)。

## 1. 已完成范围

- 模块化 Bevy 依赖：仅 `bevy_app` + `bevy_ecs`（及间接 `bevy_tasks`/`bevy_reflect`/`bevy_platform` 等），不含渲染/winit；
- 组件/资源模型骨架：
  - 组件：`SimId`、`SimTeam`、`BlueprintTag`、`SimPose`、`SimMoveStats`、`SimOrder`、`SimHealth`、`SimMotion`、`SimLod`，以及未来能力组件骨架 `Flying`、`Firearm`；
  - 资源：`SimConfig`、`SimClock`、`StaticCatalog`、`ScenarioSpec`、`SimNav`（`NavGrid` + `FlowField`）、`SimEntityIndex`、`StageDurations`、`SnapshotBuffer`、`SepScratch`；
- 插件/调度骨架：
  - `CoreSimPlugin`、`ScenarioPlugin`、`MovementPlugin`、`SeparationPlugin`、`SnapshotPlugin`；
  - 自定义 `SimTick` Schedule，显式 `SimSet` 链：`TickBegin -> Acquire -> Movement -> Separation -> Snapshot`；
  - `ScheduleBuildSettings` 设置 ambiguity/hierarchy detection = Error；
  - 不依赖 `FixedUpdate`/帧时间，显式 `World::run_schedule(SimTick)` 固定步进；
- 可运行 headless runner：`craft-v2-poc --preset 10k|100k|300k --ticks N`；
- 移动系统复用 `craft-nav::FlowField` 作为共享流场 Resource；分离阶段通过稳定 `SimId` 排序后的稠密数组 + 纯网格内核 + Entity 写回，验证“ECS 编排 + 纯内核”边界；
- 快照按 `SimId` 排序并计算确定性 FNV 状态哈希；重复运行哈希一致。

## 2. Phase 0 验证结果

### 依赖边界

- `cargo tree -p craft-sim-bevy -e normal --format '{p}'`：**101 个依赖包**，其中 Bevy 相关 **18 个**，全部为 ECS/App 基础模块；
- forbidden 检查（`bevy_render` / `bevy_winit` / `bevy_asset` / `bevy_audio` / `wgpu` / `winit`）：**NONE**；
- 对比：当前 `craft-tools` 依赖包数为 36；说明 v2 模拟 PoC 的依赖体积主要来自模块化 Bevy ECS/App/Reflect/Tasks 基础栈，尚未引入渲染栈（后续可继续裁剪默认 features）。

### SubApp / Schedule 机制验证

- 单测 `fixed_tick_poc_is_deterministic_on_repeat`：同一 `ScenarioSpec` 重复运行 `run_poc`，`state_hash` 与实体数一致；
- 单测 `subapp_explicit_update_extracts_main_to_sub_in_order`：验证主 App `Update` → 显式 `update_sub_app_by_label`（extract main→sub → sub update）顺序正确；
- 源码确认 `SubApps::update` 对主 App 更新后按 HashMap 迭代其余 `sub_apps`；因此确定性模拟不能依赖该隐式顺序，RFC 中的“显式单 SubApp / 独立 worker App”决策保留；
- `SimTick` 设置 ambiguity/hierarchy detection Error 后正常构建执行，跨插件系统顺序由 `.chain()` 明确约束。

### 确定性

- 100k 场景连续两次运行：

```text
hash run1 = 0x30a6e9d76aa59827
hash run2 = 0x30a6e9d76aa59827
```

- `cargo test --offline -p craft-sim-bevy`：2 passed；
- `cargo check --offline --workspace --all-targets`：通过；`cargo clippy --offline -p craft-sim-bevy --all-targets`：无告警。

## 3. 当前 PoC 基准（仅验证机制，不是 v1/v2 Go-No-Go 对照）

环境：macOS / Apple M4 / 16 GB，rustc 1.100.1，release，单线程默认 Schedule，200 tick，合成兵力编队（`map=512`，简化位移分离内核，无碰撞冲量/伤害）。

| 场景 | tick avg | tick p95 | movement avg | separation avg | snapshot avg | build_ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 10k | 0.381 ms | 0.506 ms | 0.079 ms | 0.199 ms | 0.102 ms | 22.7 |
| 100k | 3.774 ms | 4.662 ms | 0.595 ms | 2.344 ms | 0.835 ms | 16.5 |
| 300k | 15.638 ms | 19.694 ms | 1.818 ms | 11.315 ms | 2.503 ms | 34.4 |

> 说明：当前 separation 是 PoC 简化内核（仅几何分离位移），场景为合成阵型，未接入 v1 的完整 Acquire/Combat/Projectile/Fire 与精确生产算法，因此这些数字不能与 v1 alpha 场景直接对比，也不构成性能验收结论；它证明 ECS 调度/组件查询/内核边界在当前规模下可运行且顺序合理。

## 3.1 Phase 1 场景接入进展（真实 alpha 场景）

在 Phase 0 基础上新增纯数据场景加载器 `scene.rs`（仅 `serde` + `ron`，不依赖 `craft-game`/v1 `craft-sim`），直接解析现有 `scenes/alpha_*.ron`：

- 读取地图尺寸/频率/部署配置，按部署块/小队/成员展开并生成对应数量单位（与场景配置一致）；
- `alpha_10k` = 10,000、`alpha_100k` = 100,000、`alpha_300k` = 300,000；地图分别按 256×256、512×512、1536×512 构建 `NavGrid`；
- 同 `SceneConfig` 的部署 `count/squads_x/squads_z/origin/stride/kind/team/order` 已读取并用于生成初始组件；
- 当前简化：移动共享中央流场，分离仍为 PoC 简化位移内核；按部署目标的独立流场缓存、完整 steering/冲量碰撞与 Acquire/Combat 将在 Phase 1 正式切片接入。

真实场景 headless 结果（200 tick，单线程）： 

| 场景 | units | build_ms | tick avg | tick p95 | movement avg | separation avg | snapshot avg | state_hash（重复运行一致） |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `alpha_10k.ron` | 10,000 | 4.9 | 0.487 ms | 0.599 ms | 0.071 ms | 0.324 ms | 0.091 ms | `0x71a71ebfdaf4c703` |
| `alpha_100k.ron` | 100,000 | 15.8 | 3.743 ms | 4.170 ms | 0.573 ms | 2.342 ms | 0.828 ms | `0xef09766e25b2d4e5` |
| `alpha_300k.ron` | 300,000 | 47.6 | 10.756 ms | 11.380 ms | 1.717 ms | 6.587 ms | 2.450 ms | `0xf9e15f9055e6139b` |

> 说明：这些数据仍不是 v1/v2 等价对照（v2 尚无 v1 的 Acquire/Combat/Projectile/Fire、完整移动/碰撞及精确地形），但已用真实场景规模/布阵数据验证 ECS 管线可运行且重复运行哈希一致。`cargo check --offline --workspace --all-targets` 与 `clippy -p craft-sim-bevy --all-targets` 均通过。

## 4. 下一步（Phase 1 正式垂直切片）

1. 抽取纯数据 crate `craft-sim-api`（或先共享现有纯类型）并明确 v1/v2 共用数据契约；
2. 将生产内核（AcquireGrid、完整 Movement steering/流场预取、SepGrid 链式桶/稀疏累积/冲量碰撞）接入 ECS 边界，使用真实 `alpha_10k/100k/300k` 场景配置与相同随机种子；
3. 增加与 v1 的字段级/行为级对比（优先争取同一算法下状态哈希逐位一致，若类型/实现差异则给出量化对比口径）；
4. 评估 Bevy MultiThreadedExecutor 与现有确定性并行分片的组合、SubApp vs 独立 worker App，以及编译耗时/依赖裁剪（默认 features 精简）；
5. 在 Phase 2 接入 Combat/Projectile/Fire/Snapshot 桥与插件扩展验证（Flying/Firearm 组件骨架），最终输出 Go/No-Go 报告。

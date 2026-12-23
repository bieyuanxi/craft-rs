# Bevy v2 验证报告与 Go / No-Go 结论

- 关联 issue：#71（[Bevy v2][Design + PoC TODO]）
- 分支：`v2/bevy-poc`（验证分支，`main` 未改动）
- 设计文档：[bevy-v2.md](bevy-v2.md)
- Phase 0 报告：[bevy-v2-phase0.md](bevy-v2-phase0.md)
- 验证日期：2026-12-23
- 验证环境：macOS / Apple M4（10 核）/ 16 GB，rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`
- **最终结论：No-Go（当前不进行全量 Bevy v2 重写）；建议采用「仅借鉴局部设计」方案。**

## 1. 结论摘要

| 评估项 | 结果 | 判断 |
| --- | --- | --- |
| 模块化依赖边界 | 无头 PoC 仅依赖 `bevy_app`/`bevy_ecs` 等模块化 crate，无 `bevy_render`/winit/asset/audio；依赖包 106 个（v1 `craft-tools` 36 个） | 边界可行，但依赖/编译成本更高 |
| 插件 / 组件 / 固定 tick 调度 | 自定义 `SimTick`、显式 `SimSet` 链、ambiguity detection=Error、`core/registry/scenario/movement/separation/snapshot` 插件全部可运行 | ✅ 机制验证通过 |
| SubApp / 显式提取 | 显式 `update_sub_app_by_label` 主→子 extract/update 顺序测试通过；确认 `SubApps::update` 使用 HashMap 遍历，不应用作确定性模拟隐式驱动 | ✅ 边界清晰 |
| 确定性 | 真实 `alpha_10k/100k/300k` 场景重复运行哈希一致；PoC 哈希与 v1 不具可比性（内核/阶段不同） | 单线程可重复；未达到 v1 全阶段哈希对齐 |
| 性能（相同场景规模，200 tick 中位） | 100k PoC tick 3.799 ms，慢于当前完整 v1 的 3.202 ms（尽管 v2 功能/阶段显著更少）；300k PoC 10.780 ms 快于 v1 12.249 ms，但缺少 Acquire/Combat/Projectile/Fire 与生产分离/移动内核 | ❌ 未证明全量迁移的性能收益 |
| 扩展性 | `Flying`/`Firearm` 组件骨架 + `FlightPlugin`/`FirearmPlugin` 单测验证：系统只作用于带能力组件的实体，无需扩展 `UnitKind` 分支 | ✅ 架构优势明确 |
| 迁移成本 / 风险 | v1 `craft-sim` 14,582 行 + `craft-app/game` 15,040 行；v2 PoC 约 1,277 行仅覆盖垂直切片，尚缺生产内核、全部阶段、地形/回放/工具/渲染桥与哈希对齐 | ❌ 全量迁移风险高 |

**决定**：

1. **不进行全量 Bevy v2 重写**（未达到 issue #71 的性能不退化 + 完整行为对齐门槛）；
2. 保留当前 `main` 的确定性纯 Rust 模拟核心作为权威实现与性能基线；
3. **选择性借鉴 v2 已验证的局部模式**（组件化能力/蓝图、插件边界、显式调度契约、快照桥边界），优先服务未来飞行单位/火枪手扩展；
4. `v2/bevy-poc` 分支继续保留为研究与实验分支，后续仅在“能复用生产内核且在同一功能集下证明不劣于 v1”时再评估。

## 2. PoC 范围与未覆盖项

本分支实现的垂直切片：

- `crates/craft-sim-bevy`：模块化 `bevy_app`+`bevy_ecs`，组件/资源/插件/Schedule 骨架；
- 纯数据 `scene.rs`：直接解析场景 RON（不依赖 v1 `craft-game`/`craft-sim`）；
- 真实 `alpha_10k`/`alpha_100k`/`alpha_300k` 部署规模与布阵（10k/100k/300k 单位，对应 256×256 / 512×512 / 1536×512 地图）；
- 共享 `craft-nav::FlowField` 采样移动（简化 steering）；链式网格简化位移分离内核；按 SimId 排序快照与 FNV 哈希；
- 扩展组件/插件示例：`Flying`/`Firearm` + `FlightPlugin`/`FirearmPlugin`；
- headless runner `craft-v2-poc` 输出接近 `craft-tools` 字段规范的 JSON（tick_ms、stage_ms、rss_kb、state_hash 等）。

尚未覆盖（因此性能数字只能作方向性参考，不能作为生产等价结论）：

- v1 的完整 Squad/Formation/Hierarchy AI/AcquireGrid/流场预取缓存/精确 steering；
- 生产 SepGrid 稀疏分片累积/冲量碰撞/伤害与并行确定性分片；当前 v2 为单线程简化位移分离；
- Combat、Projectile、Fire、TerrainSync、事件系统；
- 真实体素地形/导航生成、回放、胜负规则、GUI 渲染桥与测试迁移；
- 生产级哈希逐位对齐（v2 快照字段/顺序与 v1 不同）。

## 3. 测量结果

### 3.1 依赖与工程边界

| 指标 | v1 `craft-tools` | v2 `craft-sim-bevy` PoC |
| --- | ---: | ---: |
| 唯一依赖包（`cargo tree --format '{p}'`） | 36 | 106 |
| Bevy 相关包 | 0（工具不依赖 Bevy） | 18（仅 ECS/App/Reflect/Tasks/Platform 等） |
| `bevy_render` / `bevy_winit` / `bevy_asset` / `bevy_audio` / `wgpu` / `winit` | 无 | 无（验证通过） |
| 源码行数（本原型 / v1 对照） | `craft-sim` 14,582；`craft-app`+`craft-game` 15,040 | **1,277**（仅垂直切片） |

- 验证命令结果：`cargo check --offline --workspace --all-targets` 通过；`cargo test --offline -p craft-sim-bevy` 3 passed；`cargo clippy --offline -p craft-sim-bevy --all-targets` 无告警；
- 依赖边界目标“工具不编译渲染栈”可实现，但即使仅 ECS/App，无头 PoC 依赖规模约为 v1 工具的 2.9 倍。

### 3.2 真实 alpha 场景性能对比（200 tick，3 次中位）

v1 = 当前 `main@2b1f693` 的 `craft-tools` 完整模拟（包含全部阶段、生产内核、并行调度）；
v2 = 本分支 `craft-v2-poc` 单线程简化垂直切片（无 Acquire/Combat/Projectile/Fire，简化移动/分离）。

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

- `alpha_10k/100k/300k` v2 PoC 各 3 次重复运行 `state_hash` 一致（10k `0x71a71ebfdaf4c703`、100k `0xef09766e25b2d4e5`、300k `0xf9e15f9055e6139b`）；
- v2 哈希使用独立的快照字段/排序口径，不能与 v1 `state_hash` 直接比较（尚未做字段级 v1 对齐）；
- `fixed_tick_poc_is_deterministic_on_repeat`、`subapp_explicit_update_extracts_main_to_sub_in_order`、`capability_plugins_only_affect_entities_with_components` 单测通过；
- `Flying`/`Firearm` 能力组件与对应插件仅通过 Query 过滤生效，验证了未来飞行/火枪手扩展无需修改核心兵种分支的方向。

## 4. 对照 issue #71 Go 条件

| Go 条件 | 实际结果 | 是否满足 |
| --- | --- | --- |
| 100k/300k 不退化于当前优化 v1（p95 不退化，最好有可解释收益） | 100k 慢 18.6%，300k 因缺失阶段不可直接比较；无同算法/同功能集对照 | ❌ |
| 确定性（重复运行、线程扩展） | 单线程重复哈希一致；多线程调度/确定性分片未完成 | ❌ 部分 |
| 依赖/编译成本可接受 | 无渲染依赖验证通过，但无头依赖包 36 → 106、编译成本增加 | ⚠️ |
| 工程可维护性/扩展性 | 插件/组件/能力扩展模式验证通过，明显优于单体 `match UnitKind` | ✅ |
| 完整行为/阶段/测试迁移可接受 | 仅约 1.3k 行垂直切片，距完整 14.6k 行 sim + 15k 行 app/game 仍有巨大差距 | ❌ |

## 5. 最终建议与后续动作

**决策：仅借鉴局部设计（Partial Adoption），不启动全量 v2 重写。**

建议落到主线的方向（按后续独立 issue 推进，不在本验证分支直接改 `main`）：

1. **能力/蓝图组件化**：在现有纯 Rust 模拟中收敛能力扩展接口与蓝图数据，避免未来飞行、火枪手继续扩展 `UnitKind` 分支（可借鉴 v2 的组件+能力插件模式）；
2. **插件边界与确定性调度契约**：把当前隐藏的阶段顺序/资源所有权写清，保留专用内核作为稳定边界；不为单次重构引入 Bevy 依赖；
3. **快照/表现桥规范化**：继续复用当前快照/投影/worker 通道；仅在确需 ECS 表达能力的子系统（例如未来独立表现/技能系统或工具化编辑器）局部使用模块化 Bevy；
4. **保留 v2 PoC**：`v2/bevy-poc` 仅作为研究与实验分支；若未来继续，需先复用生产内核并实现与 v1 同功能集、同场景的字段级/性能对照，再重新申请 Go/No-Go。

## 6. 复现方式

```bash
# 构建 PoC
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-poc
# 运行真实场景
target/release/craft-v2-poc --scene scenes/alpha_100k.ron --ticks 200
# 运行测试
cargo test --offline -p craft-sim-bevy
# 依赖边界检查
cargo tree --offline -p craft-sim-bevy -e normal --format '{p}' | rg -i 'bevy_render|bevy_winit|bevy_asset|bevy_audio|wgpu|winit'
```

本报告为 macOS 本地验证结论；验证分支 `v2/bevy-poc` 未合并 `main`。

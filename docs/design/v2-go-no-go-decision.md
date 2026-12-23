# Craft-rs Bevy v2 Go / No-Go 最终决策记录

- 日期：2026-12-24
- 关联 issue：#71
- 验证分支：`v2/bevy-poc`（不合并 `main`；`main` 保持原路线）
- 最终验证提交：`a8ba0b1`（Windows 复测通过）；文档收口提交 `ae53a33`
- 相关文档：
  - [验证报告与完整证据](bevy-v2-validation-report.md)
  - [RFC](bevy-v2.md)
  - [真实 GUI v2 接入/Windows 验证](v2-gui-backend-validation.md)
  - [生产玩法全链路验证](v2-production-full-validation.md)
  - [共享内核 crate](shared-sim-kernel-crate.md) / [共享 API crate](craft-sim-api-crate.md)
  - [差分 harness](v2-differential-harness.md)
  - [主线后续 issue 草稿](v2-mainline-followups.md)

## 1. 决策

**全量迁移到 Bevy v2：No-Go。**

**后续路线：**

1. `main` 保持现有权威模拟内核与生产路线，不引入 Bevy 依赖，不切换到 v2 实现；
2. `v2/bevy-poc` 进入**维护/冻结状态**：只保留缺陷修复与验证记录，不再扩张新功能；作为并行架构与内核演进验证平台保留；
3. 将 v2 验证有效的局部设计拆成主线独立 issue 推进（见 [v2-mainline-followups.md](v2-mainline-followups.md)），不在本验证分支直接改 `main`；
4. Windows 300k GUI 性能记录为平台基线/后续优化项；若产品明确要求 Windows 300k 60Hz，再单独立项优化并以 Windows 硬件与预算重新验收；
5. 确定性验收口径：**同平台内逐位一致**；跨平台（macOS vs Windows）哈希数值不同按平台分别记录，不作为当前门禁（若未来有跨平台回放/联机需求再立项确定性数值方案）。

## 2. 决策依据

### 2.1 功能覆盖（已通过验证）

v2 `prod_full` 已覆盖并接入真实 GUI：

- 共享纯 Rust 内核/API：`craft-sim-kernel`（目录/属性/伤害/弹道/常量）、`craft-sim-api`（SimSnapshot/SimEvent/TerrainPatch/SimConfig 等），`craft-sim-bevy` 不依赖 `craft-sim`/渲染/winit；
- 生产语义：地形/LOS、Squad 士气/溃逃/重整/共享目标、AcquireGrid、Combat 武器档案/windup/冷却/伤害/克制、SepGrid 碰撞/动量/伤害、投射物弹道/散布/连续子步/地形/单位命中、Cannon 溅射与小队震慑、FirePot 火场/灼烧、RoseKnight 旋转/重斩、HorseArcher 切武器/风筝、死亡/事件；
- 场景与 AI：阵型排布/阵型槽位、姿态（Aggressive/Defensive/HoldFire）、Campaign/BattleGroup AI、AI 统计与 HUD 回传；
- 玩家指令：Move / AttackMove / AttackTarget / Charge / Retreat / Hold / Stop / SetFormation / SetStance；
- 对局闭环：胜负判定（Annihilation / MoraleCollapse）、结算显示、R 重开；
- 表现/GUI：v2 worker 快照桥、SnapshotProjector、真实 `craft-app` 渲染/截图、动态地形补丁（Explosion 开坑、NavGrid 与高度缓存同步、主线程补丁应用）。

仍存差异（不阻塞架构决策，记录为已知项）：

- 模拟 LOD 与 v1 完整逐 tick 表现未追求逐帧字段/hash 对齐；
- Campaign 仅使用默认推进目标；部分选择小队会保护整个受影响小队；
- 地形拓扑变化时清空流场缓存，未做局部增量重算；不支持搭建/恢复；
- 火油罐与 v1 一致不破坏地形。

### 2.2 确定性与跨平台验证（已通过）

**同平台跨进程/矩阵逐位一致：**

| 平台 | 场景 | 稳定 `state_hash` | 验证范围 |
| --- | --- | --- | --- |
| macOS M4 | alpha_100k prod-full | `0xd8a21b33de39a03a` | 连续 3 进程；w1/w4/w8、single/multi、direct/dataflow 矩阵一致 |
| macOS M4 | alpha_300k prod-full | `0x6c429d30a50b9924` | 连续 3 进程一致 |
| Windows 10 / Ryzen 7 6800H | alpha_100k prod-full | `0x8ae60ce249664003` | 连续 5 进程；w1/w4/w8、single/multi、direct/dataflow 矩阵一致 |
| Windows 10 / Ryzen 7 6800H | alpha_300k prod-full | `0x74511e5d978ff275` | 连续 3 进程一致 |

**旧模式回归（同平台重复稳定）：**

| 模式（alpha_100k） | macOS | Windows |
| --- | --- | --- |
| off | `0x04e7dffd1d5752b0` | `0x5a646758d9b69730` |
| `--acquire on` | `0x652495e72cf1675b` | `0xe6354e704a5801cf` |
| `--combat-prod on` | `0x4d2662a77bb3ee77` | `0x742eff063621e4d3` |
| `--sep-prod on` | `0xf7a7ca47c3b4e15d` | `0xc107fd5a7e348f03` |

说明：

- Windows 首轮验证发现的跨进程哈希不稳定由 `ai_stats.last_us/max_us` 墙钟计时进入 store digest 导致，已在 `a8ba0b1` 移除；逻辑计数 `decisions/orders_issued` 仍纳入哈希；
- Windows 首轮 GUI 爆炸/阵亡统计放大与白色特效簇由复用 `events` 缓冲未清空导致，已修复并加回归测试；
- Windows 复测（`a8ba0b1`）：单测/clippy/构建/GUI/哈希矩阵全部通过，GUI 统计与伤亡吻合、白块消失。

### 2.3 性能对照（参考）

| 场景 / 配置 | macOS M4 | Windows（Ryzen 7 6800H） |
| --- | --- | --- |
| headless alpha_100k prod-full avg/p95 | ~5.07 / 5.51 ms | ~14.8～15.4 / 16.7～21.1 ms |
| headless alpha_300k prod-full avg/p95 | ~18.63 / 21.02 ms | ~49.9～57.9 / 59.4～74.2 ms |
| 真实 GUI 300k w4 稳态 sim avg/p95 | ~23.3 / 24.5 ms（60fps，预算内） | ~96～131 / 119～306 ms（未进 31.25ms 预算） |
| 真实 GUI 100k w4 稳态 sim avg/p95 | ~6.7～7.1 / 7.1～7.5 ms | ~27～31 / 34～46 ms |

结论：

- macOS 上 v2 GUI 300k 达到 60Hz 预算，但 headless 仍慢于同功能 v1（约 18.6ms vs v1 约 13.3ms），架构本身未证明可稳定带来净性能收益；
- Windows 上 headless/GUI 耗时约为 macOS 3～4 倍，300k GUI 未进 60Hz；记录为平台基线/后续优化项，不据此直接推进全量重写；
- 硬件、调度/池竞争、快照桥与渲染环境差异都会显著影响结果，性能必须绑定平台与预算考核。

### 2.4 架构与维护成本

- 收益：共享纯 Rust kernel/API 边界验证了“内核与表现解耦”的可行性；ECS 组件/固定分片/纯 Table 列切片/快照投影等设计具有可复用价值；能力 marker + 数据目录扩展模式优于持续扩散 `match UnitKind`；
- 代价：整套 ECS 数据复制/桥接/双实现维护成本高；新增功能需同时维护 v1 权威实现与 v2 等价实现；在未形成明确产品/性能收益前，全量替换不划算；
- 依赖边界：v2 仍需要 Bevy 运行时（bevy_app/bevy_ecs/bevy_tasks 等），且 GUI 已验证共享池竞争/平台差异复杂，不宜将 Bevy 带入无头工具与纯算法 crate。

## 3. 执行与治理

- **冻结 v2 分支功能扩张**：后续仅接受缺陷修复、文档更新；不新增兵种/玩法功能；
- **不合并 `main`**：`main` 仍以 v1 `GameSession`/`craft-app` 为权威基线；
- **主线改进独立推进**：按 [v2-mainline-followups.md](v2-mainline-followups.md) 三个草案分别开 issue/PR，保持可回滚；
- **Issue #71 收尾**：发布最终总结评论，记录决策、Windows 通过结果、已知局限、后续 issue 索引；后续讨论转入对应主线 issue 或新专题；
- **Windows 性能专项条件**：若产品明确 Windows 300k 60Hz 硬指标，另行立项，先给硬件/预算口径，再做 Windows profiling（worker 数/共享池竞争/render pack/快照/战斗/分离分项）。

## 4. 何时重新评估

满足任一条件可重新打开 v2 评估：

1. 产品明确要求跨平台逐位一致的确定性回放/联机；
2. 产品将 Windows 300k GUI 60Hz 作为硬发布指标并给出目标硬件；
3. v2 共享内核/API 与桥接优化带来可复现的显著净收益，且核心功能已可按单一路线维护；
4. 需要 Bevy 生态能力（多平台渲染/插件）且现有工具链无法满足。

## 5. 复现入口

```bash
# 单测/构建/check
cargo test -p craft-sim-api -p craft-sim-kernel -p craft-spatial -p craft-sim-bevy -p craft-game
cargo test -p craft-app --lib
cargo clippy -p craft-sim-api -p craft-spatial -p craft-sim-bevy -p craft-v2-compare --all-targets --no-deps -- -D warnings
cargo build --release -p craft-sim-bevy --bin craft-v2-native -p craft-app

# headless 哈希/性能（macOS 参考）
./target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 --workers 4 --executor single --arch direct --kernels par --pool shared --caps on --aim-work 1 --prod-full on
./target/release/craft-v2-native --scene scenes/alpha_300k.ron --ticks 200 --workers 4 --executor single --arch direct --kernels par --pool shared --caps on --aim-work 1 --prod-full on

# 真实 GUI（macOS）
CRAFT_V2_BACKEND=1 CRAFT_V2_WORKERS=4 CRAFT_PERF_LOG=1 \
  CRAFT_SCREENSHOT=v2_300k.png CRAFT_SCREENSHOT_MIN_SECONDS=6.5 \
  ./target/release/craft-app --scene scenes/alpha_300k.ron
```

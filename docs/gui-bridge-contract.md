# GUI 快照/事件桥契约

- 关联 issue：#91
- 适用范围：`craft-app` 的 `SimWorker` / `StepOutput` / `SnapshotProjector` 与模拟侧快照/事件导出接口

## 1. 复用缓冲契约（必须遵守）

主线程与后台 worker 通过 `RecycledBuffers` 复用 `units / projectiles / events / team_stats` 四个 `Vec`，避免每 tick 分配整块快照。复用缓冲在归还时**保留旧内容与容量**，因此写入方必须遵守：

1. **事件缓冲**：`SimWorker` 在 `step_world` 前显式 `events.clear()`；`SimWorld::drain_events(out)` 自身也保证 `out.clear()` 后再灌入本 tick 事件；任何新的模拟事件导出函数都必须先清空输出；
2. **投射物/火场快照**：`projectiles_snapshot` / `fire_patches_snapshot` 负责 `out.clear()` 后覆盖写入；
3. **单位快照**：模拟 `units_snapshot` 与表现层 `SnapshotProjector::project` 都负责 `out.clear()` 后按当前 tick 列表覆盖写入；
4. **投影状态**：`SnapshotProjector` 内部的 `states` 跨 tick 保留 LOD 插值与最近瞄准角提示，但输出 `out` 绝不允许残留上一 tick 的条目；
5. 禁止在消费端假设缓冲为空，禁止对复用缓冲使用无清空的 `extend`。

> 反例（v2 首轮曾出现）：复用 `events` 只 `extend` 未清空，导致历史事件逐 tick 重复累计，GUI 爆炸/阵亡统计被放大并生成大量重复特效。回归测试需覆盖"缓冲中预先存在旧事件/旧快照"的场景。

## 2. 投影快路径

`SnapshotProjector::project` 保持输出与既有渲染快照布局一致，并针对大量单位做了无行为变化优化：

- 入口按 `sim` 的最大 `UnitId` 一次性扩容 `states`，主循环不再逐条越界检查/扩容；
- `lod_stride <= 1` 单位直接使用权威 `pos/yaw`，不再每 tick 写回 `prev/cur` 插值状态；
- `AttackPhase::Idle` 直接返回 `attack_elapsed = +∞`，跳过 `active_weapon` 目录查询（绝大多数单位处于 Idle）；
- `Windup`/`Recovery` 分支按需查询武器档案，保持原有动画计时语义。

## 3. 回归测试

- `craft-app`：
  - `sim_worker::tests::buffer_pool_reuses_recycled_snapshot_capacities`：缓冲池容量复用；
  - `snapshot_projection::tests::projector_replaces_reused_output_buffer_and_uses_authoritative_stride1_pose`：复用输出缓冲清空旧条目、stride=1 使用权威位置；
  - 既有投影/LOD/瞄准角/灼烧测试继续覆盖行为语义。
- `craft-sim`：
  - `determinism::drain_events_clears_reused_output_buffer`：`drain_events` 必须清空预填旧事件的复用缓冲。
- `craft-game`：`step_world` 文档与实现继续保证事件缓冲进入时清空并只含本步事件。

## 4. 复现

```bash
cargo test -p craft-app --lib
cargo test -p craft-sim --test sim_tests drain_events_clears_reused_output_buffer
cargo test -p craft-game
```

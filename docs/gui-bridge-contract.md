# GUI 快照/事件桥契约

- 关联 issue：#91
- 适用范围：`craft-app` 的 `SimWorker` / `StepOutput` / `SnapshotProjector` 与模拟侧快照/事件导出接口

## 1. 复用缓冲契约（必须遵守）

主线程与后台 worker 通过 `RecycledBuffers` 复用 `units / projectiles / events / team_stats` 四个 `Vec`，避免每 tick 分配整块快照。复用缓冲在归还时**保留旧内容与容量**，因此写入方必须遵守：

1. **事件缓冲**：`SimWorker` 在 `step_world` 前显式 `events.clear()`；`SimWorld::drain_events(out)` 自身也保证 `out.clear()` 后再灌入本 tick 事件；任何新的模拟事件导出函数都必须先清空输出；
2. **投射物/火场快照**：`projectiles_snapshot` / `fire_patches_snapshot` 负责 `out.clear()` 后覆盖写入；
3. **单位快照**：模拟 `units_snapshot` / `for_each_unit_snapshot` 与表现层 `SnapshotProjector::project_world`（单测/非流式切片入口为 `project`）都负责覆盖写入当前 tick 列表；任何复用输出缓冲的入口都必须保证旧条目不会残留；
4. **投影状态**：`SnapshotProjector` 内部的 `states` 跨 tick 保留 LOD 插值与最近瞄准角提示，但输出 `out` 绝不允许残留上一 tick 的条目；
5. 禁止在消费端假设缓冲为空，禁止对复用缓冲使用无清空的 `extend`。

> 反例（v2 首轮曾出现）：复用 `events` 只 `extend` 未清空，导致历史事件逐 tick 重复累计，GUI 爆炸/阵亡统计被放大并生成大量重复特效。回归测试需覆盖"缓冲中预先存在旧事件/旧快照"的场景。

## 2. 投影快路径

`SnapshotProjector::project_world`（GUI worker 生产路径）与单测切片入口 `project` 保持输出与既有渲染快照布局/语义一致，并针对大量单位做了无行为变化优化：

- **流式消费**：模拟侧新增 `SimWorld::for_each_unit_snapshot` 按 UnitId 升序流式产出权威 `SimSnapshot`；`project_world` 直接在同一次遍历内投影到 `UnitSnapshot`，避免 worker 先构造整块 `Vec<SimSnapshot>` 再读取的额外内存流量；`units_snapshot` 仍保留并复用同一迭代实现；
- **入口一次扩容 `states`**：`project_world` 按 `slot_counts().unit_slots` 一次性准备状态槽位，切片 `project` 按升序快照末项最大 `UnitId` 扩容，主循环不再逐条越界检查/扩容；
- **角度平滑快速折叠**：LOD 插值 `wrap_angle` 采用与 `craft-sim::util::wrap_angle` 同款逐位等价范围折叠快路径，避开每单位 `rem_euclid/fmodf`；LOD 步长恒为 1/2/4（2 的幂），取余使用位掩码；
- **`lod_stride <= 1`** 单位直接使用权威 `pos/yaw`，不再每 tick 写回 `prev/cur` 插值状态；
- **提示投影**：`AttackPhase::Idle` 直接返回 `attack_elapsed = +∞`，跳过 `active_weapon` 目录查询（绝大多数单位处于 Idle）；`Windup`/`Recovery` 分支按需查询武器档案，保持原有动画计时语义；
- **快照字段构建**：连续同小队单位缓存士气值，灼烧列表以顺序指针归并读取，`hp_ratio` 直接读取兵种定义 `max_hp`。

## 3. 回归测试

- `craft-app`：
  - `sim_worker::tests::buffer_pool_reuses_recycled_snapshot_capacities`：缓冲池容量复用；
  - `snapshot_projection::tests::projector_replaces_reused_output_buffer_and_uses_authoritative_stride1_pose`：复用输出缓冲清空旧条目、stride=1 使用权威位置；
  - `snapshot_projection::tests::project_world_matches_snapshot_projection_and_clears_output`：流式投影与切片投影逐字段一致，且清空复用输出中的旧条目；
  - `snapshot_projection::tests::projection_wrap_angle_fast_path_matches_rem_euclid_bitwise`：角度快速折叠与旧 `rem_euclid` 公式逐位一致；
  - 既有投影/LOD/瞄准角/燃烧/攻击提示测试继续覆盖行为语义。
- `craft-sim`：
  - `determinism::drain_events_clears_reused_output_buffer`：`drain_events` 必须清空预填旧事件的复用缓冲；
  - 既有 `units_snapshot` 相关回归覆盖流式迭代后的模拟快照字段与顺序。
- `craft-game`：`step_world` 文档与实现继续保证事件缓冲进入时清空并只含本步事件。

## 4. 复现

```bash
cargo test -p craft-app --lib
cargo test -p craft-sim --lib
cargo test -p craft-sim --test sim_tests drain_events_clears_reused_output_buffer
cargo test -p craft-game
```

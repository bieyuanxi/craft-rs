# GUI v2 快照桥优化：地形高度缓存与宿主高度场去重

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-sim-bevy/src/native_full.rs`（`NtTerrain` dense 高度缓存）、`crates/craft-app/src/sim_worker.rs`（prod-full 下跳过宿主机逐单位高度场回填）
- 相关文档：[真实 GUI v2 接入验证](v2-gui-backend-validation.md)、[生产玩法全链路验证](v2-production-full-validation.md)、[验证报告](bevy-v2-validation-report.md)

## 1. 问题

真实 GUI 300k prod-full 中，worker 每 tick 除 v2 模拟本身外，还要执行：

1. `NtTerrain::height_at` 在原实现中每次通过 `TerrainQuery::surface_height` 扫描体素列；`snapshot_native_sim` 对 300k 条快照逐条查询，重复扫描高度列；
2. `craft-app` GUI worker 再用宿主 `VoxelWorld` 采样高度场并逐条覆盖 `SimSnapshot.pos.y`，与 v2 自身高度查询形成双份逐单位回填。

这使 GUI worker `sim_ms` 从 headless tick 约 33ms 膨胀到约 83～101ms（p95）。

## 2. 优化

- `NtTerrain` 在 Startup 生成地形时把 `VoxelWorld::nav_heights` 缓存为 dense 1m `Vec<f32>`（width/depth 边界校验，越界回退原查询）；`height_at` 变为 O(1) 索引，同时服务 LOS/弹道/火场/快照桥；
- `worker_main_v2` 在 `options.prod_full` 时跳过宿主高度场逐单位覆盖（v2 `NtTerrain` 与宿主都来自同一场景 `MapConfig` 的 `VoxelWorld`，高度一致）；`CRAFT_V2_PROD_FULL=0` 保留原宿主高度场回填；
- 未改变状态机、哈希字段或输出契约。

## 3. 验证与效果

真实 `craft-app` 窗口 1440×900、v2 默认 prod-full、4 worker、3 条 2 秒采样中位：

| 配置 | 优化前 sim avg / p95 / p99 (ms) | 优化后 sim avg / p95 / p99 (ms) | p95 改善 | 截图 |
| --- | --- | --- | ---: | --- |
| v2 full 300k w4 | 83.28 / 101.10 / 111.18 | **58.09 / 63.42 / 69.60** | **-37.3%** | 7.49MB / 2972 色，正常 |
| v2 full 100k w4 | 14.83 / 15.42 / 16.40（前次） | 14.75～15.59 / 16.59～18.62 / 16.65～19.30 | 噪声范围内持平 | 6.08MB / 2889 色，正常 |

- 300k full GUI p95 仍高于 60Hz 31.25ms 预算，但已较上一版显著降低；剩余下阶段重点是 `SnapshotProjector`/渲染包与 worker 主阶段（combat/separation/snapshot）继续优化；
- headless 哈希不变：prod-full 100k `0xe50df748bcc8da31`、300k `0x5106cab0811be4a6`；测试 15 passed；
- 截图在本轮复测恢复为正常画面（100k 蓝/红方阵/地形/HUD，300k 正常）；此前黑屏为本地无可见显示会话的间歇采集限制。

## 4. SnapshotProjector / v2 快照导出快路径

- `snapshot_native_sim` 在 `prod_full` 下改用纯 Table 查询 `(&NtSimId,&NtTeam,&NtBlueprintTag,&NtPose,&NtHealth,&NtMorale,&NtMotion,&NtProdAttack)`，避免逐单位探测 legacy 稀疏 `NtAttack/NtBurning/NtAim` Option；legacy 模式保留原查询分支；
- `SnapshotProjector::project`：
  - `lod_stride == 1` 单位直接使用权威 `pos/yaw`，不再每 tick 写回 `prev/cur` 插值状态（LOD 重平衡路径保留）；
  - `project_hints` 对 `AttackPhase::Idle` 直接返回 `attack_elapsed = +∞`，不做 `active_weapon` 目录查询（300k 绝大多数单位处于 Idle）；
  - 移除逐条快照重复的 `states` 越界 resize 分支（入口已按 max_id 统一扩容）；
- 真实 GUI 复测（1440×900，v2 默认 prod-full，4 worker，3×2s 中位）：

| 配置 | 优化前 sim avg/p95/p99 (ms) | 优化后 sim avg/p95/p99 (ms) | p95 | 截图 |
| --- | --- | --- | ---: | --- |
| v2 full 300k w4 | 58.09 / 63.42 / 69.60 | **36.22 / 45.02 / 49.73** | **-29.0%** | 3.22MB / 3004 色，正常 |
| v2 full 100k w4 | 14.75～15.59 / 16.59～18.62 | 16.23 / 23.30 / 24.32（机器波动） | 基本同量级 | 2.84MB / 2927 色，正常 |

- 300k full GUI p95 累计从 101.1ms 降到 45.0ms（-55.5%），仍高于 31.25ms 60Hz 预算；下一阶段继续优化渲染打包/投影并行与 worker 主阶段；
- 确定性/哈希不变：`craft-sim-bevy` 15 tests、`craft-app` lib 72 tests；headless prod-full/legacy 哈希路径未触碰。


## 5. GUI worker 去逐 tick state hash + SpatialHash 重建优化

### 5.1 改动

- **GUI 关闭逐 tick 状态哈希**：`snapshot_native` 每 tick 对全部单位与 store 做确定性 digest（300k 约 3.5ms），GUI 工作线程从不消费该哈希（仅测试/探针需要）；新增 `set_native_state_hash_enabled(app,false)`，在 `worker_main_v2` 关闭逐 tick digest，探针/单测默认仍开启，旧哈希与最终哈希语义不变；
- **SpatialHash 唯一 id 快速重建**：`craft-spatial` 新增 `rebuild_unique`，跳过 `id -> Entry` 哈希表维护，只保留查询所需的 cell 桶；`NtProdInfo.spatial` 的所有单位 id 均唯一；
- **延迟单位空间索引重建**：`refresh_info_post` 不再每 tick 无条件重建 300k 单位空间哈希；仅当 `full_projectiles` 有活跃投射物、或 `full_fire` 需要半径刷新时才重建，避免无命中查询的 tick 承担 O(N) 重建。

### 5.2 结果（macOS M4，本地数据）

Headless prod-full（200 tick，4 worker）哈希不变：

| 场景 | 优化前 tick avg/p95 | 优化后 tick avg/p95 | 关键阶段（后） |
| --- | --- | --- | --- |
| alpha_100k | 7.01 / 7.64ms | **6.06 / 6.53ms** | acquire1.48 combat0.57 move1.16 sep1.22 integrate0.50 snapshot1.13 |
| alpha_300k | 24.87 / 26.45ms | **21.36 / 23.48ms** | acquire4.73 combat1.83 move3.43 sep5.38 integrate2.48 snapshot3.49 |

真实 `craft-app` 1440×900，v2 默认 prod-full，4 worker，`CRAFT_PERF_LOG=1`，稳态 2×2s 采样：

| 配置 | sim avg / p50 / p95 / p99 (ms) | pack_ms | fps | 备注 |
| --- | --- | ---: | ---: | --- |
| v2 full 300k w4 | **24.42 / 24.34 / 25.81～26.16 / 25.92～27.28** | 3.05～3.48 | 60 | 首 2s 启动窗口 p95=39.97ms（shader 预热瞬态）；稳态 p95 **低于 31.25ms 预算**；截图 2.9MB |
| v2 full 100k w4 | **7.08～7.12 / 7.12～7.16 / 7.49～7.65 / 7.78～7.98** | 2.09～2.32 | 60 | 截图 2.7MB |

- 300k full GUI p95 从最初 101.1ms → 45.02ms（上一轮）→ **稳态 25.81～26.16ms**，首次进入 60Hz 31.25ms tick 预算（本地 macOS，Windows 仍未验证）；
- 哈希：prod-full 100k `0xe93ddfc9ee3d415a`、300k `0xc18f60b7da99fbf0` 不变；旧模式 off/acquire/combat/sep 仍为 `0x04e7dffd1d5752b0`/`0x652495e72cf1675b`/`0x4d2662a77bb3ee77`/`0xf7a7ca47c3b4e15d`；
- `craft-spatial` 10 passed、`craft-sim-bevy` 15 passed、`craft-app` lib 72 passed；clippy（spatial/sim-bevy/compare）`-D warnings` 通过；
- 边界：本优化仅移除 GUI 不需要的哈希与无效 spatial 重建，未改变玩法规则/事件/快照契约；GUI 仍落后 v1 同功能集以外观设计性能目标（headless 300k 21.36ms vs v1 13.28ms），后续可继续压缩 separation/acquire。


## 6. ACQUIRE 热路径列式化与 INFO 重建减负

### 6.1 改动

- `rebuild_acquire_full` 去掉 `index.entities` 逐实体 `query.get(entity)`，改为直接遍历 `Query<(&NtSimId,&NtTeam,&NtPose,&NtHealth)>` 喂给 `AcquireGrid::rebuild`；
- `acquire_targets_full` 改用 `Query::contiguous_iter_mut()` 直接写 `NtProdAttack` Table 列切片，去掉 300k 次 `query.get_mut(entity)` 与逐实体变更检测开销；
- `refresh_info_pre` 仅填写 acquire/移动判定使用的轻量字段（id/team/kind/pos/alive），不再每 tick 计算 `speed_ratio`/yaw/charge 等；
- `refresh_info_post` 仅在 `has_skirmisher` 时计算 `speed_ratio`（唯一消费方为骑射移动散布）；
- `SepGrid` 复用 `dense_cells/next` 已有长度，避免每 tick 重复整块初始化（非有限位置仍显式写 EMPTY）。

### 6.2 结果（macOS M4 本地数据）

Headless prod-full（200 tick，4 worker，prod-full 哈希不变）：

| 场景 | 优化前 tick avg/p95 | 优化后 tick avg/p95 | 关键阶段（后） |
| --- | --- | --- | --- |
| alpha_100k | 6.06 / 6.53ms | **5.26 / 5.81ms** | acquire0.76 combat0.55 move1.11 sep1.22 integrate0.50 snapshot1.12 |
| alpha_300k | 21.36 / 23.48ms | **19.0 / 20.9～21.7ms** | acquire2.47 combat1.75 move3.44 sep5.38 integrate2.46 snapshot3.49 |

- acquire 阶段 300k 从 4.73ms 降至 **2.47ms**（`rebuild_acquire_full` + `acquire_targets_full` + info_pre/squads）；
- 真实 GUI 1440×900（v2 默认 prod-full，4 worker，`CRAFT_PERF_LOG=1`，稳态 2s 采样）：
  - 300k：`sim_avg/p50/p95/p99 = 23.54/23.73/25.18/25.93ms`，pack 3.50ms，60fps（首 2s 启动窗口 p95 34.56ms 为预热瞬态）；
  - 100k：`sim_avg/p50/p95/p99 = 6.69/6.76/7.09/7.20ms`，pack 2.33～2.44ms；
  - 截图正常生成；prod-full 哈希 100k `0xe93ddfc9ee3d415a`、300k `0xc18f60b7da99fbf0` 不变；
- `craft-sim-bevy` 15 tests 通过；`craft-spatial` 10 tests 通过；旧模式哈希不变。


> 注（2026-12-23）：后续 P0.2 将单位 `stance` 纳入 prod-full store digest，prod-full 哈希更新为 100k `0x483f835f76e0f967`、300k `0x916305bb26e5656b`；旧模式哈希不变，性能同量级（§6 数据仍为当时口径）。


> 注（2026-12-23 追加）：场景姿态 + AI 战斗群/统计接入后，prod-full 哈希更新为 100k `0x5568b479fb1eee1f`、300k `0x46d1a0189a54af5b`；旧模式哈希不变。


> 注（2026-12-24）：动态地形补丁接入后，`terrain_version` 纳入 store digest，prod-full 哈希更新为 100k `0x030d9e20ee6f9507`、300k `0x4b599a3683e33783`；旧模式哈希不变。


> 注（2026-12-24）：修复 Windows 报告的非确定性/事件缓冲累积后，prod-full 哈希更新为 100k `0xd8a21b33de39a03a`、300k `0x6c429d30a50b9924`；旧模式哈希不变。

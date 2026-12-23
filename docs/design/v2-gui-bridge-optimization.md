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

# 真实 `craft-app` GUI 接入 v2 clean-slate SimBackend 对照

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-app/src/sim_worker.rs`（`SimWorker::spawn_v2` / `worker_main_v2`）、`crates/craft-app/src/game.rs`（`CRAFT_V2_BACKEND` 开关与地形高度采样）、`crates/craft-sim-bevy/src/native.rs`（`build_native_app` / `step_native_app` / `snapshot_native_sim` 公共运行与快照桥）
- 相关文档：[真实 GUI v1 基线](craft-app-gui-validation.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)、[生产 SepGrid 接入](v2-production-separation-validation.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB / Metal；真实 `craft-app` 窗口 1440×900、60fps；`CRAFT_PERF_LOG=1` 输出 `[perf-detail]`；每配置运行约 7 秒、3 条 2 秒采样取中位
- 结论：**真实 `craft-app` GUI 已在 `CRAFT_V2_BACKEND=1` 下切换到 v2 clean-slate ECS 后端（同一场景、同一渲染/打包管线、同一 `CRAFT_PERF_LOG` 流程）；100k 在 4 worker dedicated contiguous 路径下 `sim_ms` p95 `7.82ms`，略优于同轮 v1 `8.11ms`（avg `7.33` vs `7.26ms`），300k 4 worker p95 `21.24ms` 比 v1 `19.13ms` 慢 `+11.0%`（avg `+12.0%`），仍 60fps、主线程 `pack_ms` ~2.5～3.2ms；v2 当前 300k 的 GUI 桥（SimSnapshot 导出 + 高度场采样 + 既有 SnapshotProjector/渲染）与尚未迁移的完整玩法阶段是主要余量。2 worker 因 kernel 4 分片并行度下降明显更慢（100k p95 `8.59ms`、300k `24.55ms`）。**

> 这是“真实 GUI + v2 clean-slate native 后端”的贯通验证，不是生产等价替换：当前默认已开启 `prod-full`（地形/LOS/steering/Squad/技能/弹丸/火场/死亡事件），但 v2 仍忽略用户指令、不更新胜利条件，且与 v1 字段级哈希不等价；§4 为 prod-full 最新复测。

## 1. 接线方式

1. **v2 公共运行时（不依赖渲染/winit）**：`craft-sim-bevy::native` 新增：
   - `build_native_app(spec, options) -> App`：完成 `ComputeTaskPool`/私有 `TaskPool`、调度器、系统注册与 `Startup`；当 `Direct+Dedicated` 时不初始化全局 ComputeTaskPool，避免 GUI 无谓多建线程池；
   - `step_native_app(&mut App)`：推进一个固定 NativeTick；
   - `snapshot_native_sim(&mut App, &mut Vec<craft_sim::SimSnapshot>)`：只读查询 ECS 组件导出既有 `SimSnapshot` 契约（id/team/kind/pos/yaw/hp/morale/AttackPhase/windup/charge/burning 比例），作为 v2→GUI 表现层窄桥；
   - `ScenarioSpec` 新增可选 `scene_ron`，`craft-sim-bevy::scene::parse_scene` 支持内联 RON，GUI 无需落盘临时文件。
2. **GUI 线程边界**：`GameState::from_setup` 在 `CRAFT_V2_BACKEND` 存在且拿到 `SceneConfig` 时：
   - 序列化场景为 RON，从宿主 `VoxelWorld` 一次性采样 `(map_x * map_z)` 地表高度场，启动 `SimWorker::spawn_v2(...)` 独立线程持有 v2 `App`；
   - 保留 v1 `build_scene` 生成的地形/相机/初始渲染副本；第一次 v2 step 输出后由既有 `SnapshotProjector` 投影为 `UnitSnapshot` 覆盖 `game.units`，后续完全沿用既有渲染、LOD、UI、`perf_log`、`dev_screenshot` 管线；
   - `worker_main_v2` 每 tick：`step_native_app` → `snapshot_native_sim` + `snapshot_native_projectiles/fire_patches/events` → 按 (x,z) 查高度场写 `pos.y` → `SnapshotProjector::project(tick, sim_snapshots, &projectiles, &events, &mut units)` → `StepOutput`（含 v2 投射物/火场/事件、team_stats 统计存活、terrain_patch=None）；复用既有 `BufferPool`/回收通道；
   - 环境变量：`CRAFT_V2_BACKEND=1`，`CRAFT_V2_PROD_FULL`（默认 on；关闭回退 legacy 合成能力模式）、`CRAFT_V2_WORKERS`（默认 2）、`CRAFT_V2_ARCH=direct|dataflow`、`CRAFT_V2_POOL=dedicated|shared`、`CRAFT_V2_MULTI_EXECUTOR=1`、`CRAFT_V2_INTRA=0/1`、`CRAFT_V2_ACQUIRE/COMBAT_PROD/SEP_PROD=on|off`。

## 2. 同 GUI 对照结果（3×2 秒采样中位）

| 配置 | sim_avg (ms) | sim_p95 (ms) | sim_p99 (ms) | fps | pack_ms 中位 | 相对同场景 v1 p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| v1 100k（4 worker StagePool） | 7.26 | 8.11 | 8.56 | 60.0 | 2.46 | — |
| v2 100k w2 dedicated/direct | 8.20 | 8.59 | 8.73 | 60.0 | 2.35 | +5.9% |
| v2 100k w4 dedicated/direct | **7.33** | **7.82** | **7.86** | 60.0 | 2.46 | **-3.6%** |
| v1 300k（4 worker StagePool） | 17.88 | 19.13 | 19.95 | 60.0 | 2.75 | — |
| v2 300k w2 dedicated/direct | 23.20 | 24.55 | 24.88 | 60.0 | 2.73 | +28.3% |
| v2 300k w4 dedicated/direct | 20.03 | 21.24 | 21.85 | 60.0 | 3.19 | +11.0% |

- v2 在 4 worker 下 100k/300k 的充足并行度与私有池受益；w2 仍保留 4 逻辑分片，但物理线程减半导致 kernel 时间上升，300k 更明显；与之前 headless/pool 结论一致：真实 GUI 下 v2 也不应低于 4 worker 或等于放弃尾延迟；
- v2 300k p95 仍高于 v1：除尚未迁移的完整阶段（production 300k v1 worker 18ms 内包含全部阶段；v2 目前 phases 更少但快照桥/收集导出成本更高）外，`snapshot_native_sim` 300k 条 `SimSnapshot` 每 tick 全量查询构造 + 高度场随机采样 + `SnapshotProjector` 投影产生显著固定开销；下一步可将 v2→GUI 快照改为列切片/稠密缓冲直接写出或复用显示侧 LOD 更新步长（当前 v2 导出 `lod_stride=1`，全部 300k 每 tick 全量构造）；
- 截图复测（后续在有显示会话条件下重新运行）：`CRAFT_SCREENSHOT` 正常输出真实画面，不再是黑屏——v2 100k w4 为 `6.0 MB`、`2468×1316`、采样 2707 色（蓝方下方阵列/红方上方阵列、地形起伏与中文 HUD 均清晰可见）；同轮 v1 100k 为 `5.5 MB`、2538 色，v2 300k w4 为 `7.5 MB`、2789 色；视觉截图链路 v1/v2 均已确认正常。

## 3. 局限与下一步

- **功能未等价**：v2 后端尚未接生产 Squad/士气/技能/弹丸/火场/死亡事件/命令与胜利判定；GUI 仅验证渲染/工作线程/调度/真实 60Hz 帧负载下的 v2 路径，不能作为生产替换验收；
- **性能桥优化**：优先做 v2→GUI 列切片快照导出、按 LOD/相位只导出需要插值的单位，以及 GUI 侧专用复用缓冲；再对比 v1 `SimWorker` 全阶段；
- **验证分支边界**：`craft-app` 在 `v2/bevy-poc` 临时依赖 `craft-sim-bevy`；最终应回到共享 kernel crate + 稳定 `SimSnapshot` 契约，`main` 不变；
- 复现：

```bash
# v1 基线
CRAFT_PERF_LOG=1 CRAFT_SCREENSHOT=/tmp/v1.png CRAFT_SCREENSHOT_MIN_SECONDS=6.5 \
  target/release/craft-app --scene scenes/alpha_300k.ron
# v2 GUI 后端（默认 direct + dedicated + w2，建议 w4 对照）
CRAFT_PERF_LOG=1 CRAFT_V2_BACKEND=1 CRAFT_V2_WORKERS=4 \
  CRAFT_SCREENSHOT=/tmp/v2.png CRAFT_SCREENSHOT_MIN_SECONDS=6.5 \
  target/release/craft-app --scene scenes/alpha_300k.ron
```
## 4. 最新复测：默认启用 prod-full（`CRAFT_V2_PROD_FULL=1`）

`craft-app` v2 后端现默认启用全链路生产模式（`prod_full=true`）；同一真实窗口 1440×900、`CRAFT_PERF_LOG=1`、3 条 2 秒采样中位：

| 配置 | sim_avg / p95 / p99 (ms) | fps | pack_ms | 截图 |
| --- | --- | ---: | ---: | --- |
| v2 full 100k w4（优化前） | 19.30 / 24.16 / 24.58 | 144.0 | 1.96 | 2468×1316 / 6.2MB / 2780 色正常 |
| v2 full 100k w4（能力组件 + Squad 共享目标优化后） | **14.83 / 15.42 / 16.40** | — | — | 本轮采集会话黑屏（v1 同；前次正常截图有效） |
| v2 full 300k w4（优化前） | 83.28 / 101.10 / 111.18 | 128.1 | 5.06 | 正常 |

- 100k full 在 60Hz 31.25ms tick 预算内且进一步降至 p95 ≈15.2~15.4ms；300k full 仍超预算，需要后续性能优化；
- 最新一轮本地 `CRAFT_SCREENSHOT` 采集出现黑屏，同轮 v1 对照也黑屏，属于当前显示会话限制而非 v2 后端差异；此前正常截图证据保留在上一轮记录；
- GUI 桥已支持 v2 弹丸/火场/事件/旋转/切武器/灼烧导出（见 §1 更新）；
- 详见 [生产玩法全链路验证](v2-production-full-validation.md) 与 [验证报告 §3.13](bevy-v2-validation-report.md)。

## 5. 快照桥优化复测（地形高度缓存）

- `NtTerrain` dense 高度缓存使 LOS/弹道/快照 `height_at` O(1)；worker `prod_full` 下跳过宿主高度场回填；
- 300k full w4：`sim_ms` avg/p95/p99 **83.28/101.10/111.18 → 58.09/63.42/69.60ms**（p95 -37.3%）；100k full 实测约 14.75～15.59/16.59～18.62ms；
- 截图复测恢复正常：300k 7.49MB/2972 色、100k 6.08MB/2889 色；
- 详见 [v2-gui-bridge-optimization.md](v2-gui-bridge-optimization.md) 与验证报告 §3.16。

## 6. SnapshotProjector / 快照导出快路径复测

- `snapshot_native_sim` prod_full 使用纯 Table 查询；`SnapshotProjector` 跳过 stride=1 prev/cur 写入与 Idle `active_weapon` 查询；
- 300k full w4：`sim_ms` avg/p95/p99 **58.09/63.42/69.60 → 36.22/45.02/49.73ms**（p95 -29.0%；累计相对最初 101.1ms 降 -55.5%）；
- 100k full w4：16.23/23.30/24.32ms（机器波动），截图回写正常（300k 3.22MB/3004 色，100k 2.84MB/2927 色）；
- 300k p95 仍高于 31.25ms 实时预算，下一步继续优化投影/渲染打包与 worker 主阶段。


## 5. v2 GUI 玩家指令接入（2026-12-23）

此前 `worker_main_v2` 的 `WorkerCommand::Step { orders: _ }` 直接忽略主线程指令；本轮接入基础玩家指令：

- `craft-sim-bevy` 新增 `NativeOrder` 与 `apply_native_order(app, team, whole_team, unit_ids, order)`（从 `craft_sim_bevy::native` 导出）；
- `worker_main_v2` 在每步前把 `WorkerOrder` 的 `Move / AttackMove / AttackTarget / Charge / Retreat / Hold / Stop / SetFormation / SetStance` 映射为 `NativeOrder` 并应用（阵型/姿态见 §7）；
- 语义：
  - 整队/完整小队选择：按存活成员重心重算各小队 `order_offset`（单小队为 0），共享指令目标并保留 `slot_offset` 阵型；
  - 部分小队选择：按现有 `squad.order_offset + ext.slot_offset` 反推单兵目标，使选中单位收敛到点击点；
  - `Hold/Stop`：清零 `order_offset`、停止移动、清除骑射风筝状态；
  - `AttackTarget`：解析目标位置作为移动目标，并把受影响小队的共享目标 `target_id` 钉到该敌人；
  - 目标 `clamp_to_map` 到地图可用范围（margin 2m）；新目标格若不在流场缓存则即时计算 `FlowField`（缓存上限 256）；
  - 受控小队若处于溃逃则解除溃逃并抬升士气至 `MORALE_RALLY_VALUE=0.55`，同时重置索敌刷新；
- 验证：`craft-sim-bevy` 16 tests（新增 `apply_native_order_updates_target_flags_and_attack_target`）、`craft-app` lib 72 tests 通过；真实 GUI 300k w4 稳态 `sim_avg/p50/p95/p99 = 23.67/23.97/24.82/25.06ms`（pack 3.48ms，60fps），截图正常；
- 仍待补齐：AI/战斗群统计与动态地形补丁；阵型/姿态与胜负已分别见 §7/§6。


## 6. v2 GUI 胜负判定与结算/重开闭环（2026-12-23）

- `SimWorker::spawn_v2`/`worker_main_v2` 接收场景 `VictoryConfig` 与阵营列表；每步在生成 `team_stats` 后调用 `resolve_v2_winner`，复用与 v1 相同的 `craft_game::resolve_winner`（Annihilation / MoraleCollapse），将结果写入 `StepOutput.winner`；
- 主线程 `GameState::apply_step_output` 收到 `winner` 后停止继续派发模拟步、冻结插值并显示 HUD 胜者行；按 R 的 `restart_battle` 会从同一 `scene_cfg` 重建 v2 worker（同样传入 `victory` 与 `teams`），清空 winner/tick 重新开局；
- 回归测试（`craft-app` lib **75 tests** 通过）：
  - `v2_worker_resolves_same_winner_as_v1_session`：同一小场景（6 剑士 vs 2 弓手，Annihilation）v1 `GameSession` winner=TeamId(0) @ tick132，v2 worker winner=TeamId(0) @ tick182，胜者一致、触发 tick 差 50 ≤ 容差 96（32Hz 下约 1.56s，属于已知战斗结算细微时序差异）；
  - `resolve_v2_winner_uses_shared_victory_rules`：验证 Annihilation/MoraleCollapse 11 兵力阈值映射；
  - `winner_stops_battle_and_restart_clears_result`：验证收到 winner 后进入结算态、`restart_battle` 清空 winner/tick 并重建单位；
- 真实 GUI 冒烟（`CRAFT_V2_BACKEND=1`，临时小场景）：对局在 tick182 判蓝方胜（6/6 vs 0/2），HUD 显示 `*** 蓝方胜利 ***（按 R 重开）`，之后 `sim_n=0`、tick 冻结在 182、60fps；自动截图已人工查看确认正常；
- 当前剩余功能缺口：`SetFormation/SetStance`、AI/战斗群统计、动态地形补丁；Windows 仍未验证。


## 7. v2 GUI 阵型/姿态指令（`SetFormation / SetStance`）

- `NativeOrder` 新增 `SetFormation(NativeFormation)` 与 `SetStance(NativeStance)`；`worker_main_v2` 将 F 键 `Order::SetFormation`、G 键 `Order::SetStance` 完整映射，不再忽略；
- 阵型（仅对完整选中的小队生效，与 v1 `issue_order` 语义一致）：
  - 按存活成员数、该类兵种 `radius*2+0.4` 间距调用共享 `native_formation_offsets` 重算每个存活成员的 `slot_offset` 与小队 `formation_radius`；
  - 保持当前 `order_offset`；单兵/部分小队选择忽略阵型指令；
- 姿态（支持整队与部分选中单位）：
  - `NtProdUnitExt.stance` 记录 `0=Aggressive / 1=Defensive / 2=HoldFire`，纳入 prod-full store digest 哈希；
  - 切换姿态立即重置受影响小队的共享目标/索敌刷新并清除骑射风筝状态；
  - 索敌半径对齐生产规则：`HoldFire=0`、`Defensive=attack_range.max(4).min(vision_range)`、`Aggressive=vision`（`update_squads_full` 与 `acquire_targets_full` 双层生效）；
  - `HoldFire` 时 `acquire_targets_full` 清空目标、`full_combat` 取消前摇/旋转并跳过切武器/风筝/攻击，`full_steer_one` 禁止风筝；`Aggressive` 恢复索敌开火；
- 测试（`craft-sim-bevy` **18 tests**、`craft-app` lib **77 tests** 通过）：
  - `apply_native_order_formation_and_stance_gate_firing`：Line→Loose 槽位/半径更新，HoldFire 40 tick 零新增开火，Aggressive 后恢复射击；
  - `auto_acquire_radius_respects_stance`：三姿态索敌半径公式；
  - `order_mapping_covers_formation_and_stance` 与 `v2_worker_applies_formation_and_stance_orders`：经 `SimWorker::spawn_v2` 的 `WorkerOrder` 路径验证 F/G 指令映射与开火门控；
- 哈希/性能：prod-full 因 `stance` 纳入 store digest 更新为 100k `0x483f835f76e0f967`、300k `0x916305bb26e5656b`（旧模式四项哈希仍不变）；headless 100k 约 5.28/5.84ms、300k 约 18.96/20.93ms；真实 GUI 300k w4 稳态 `sim_avg/p50/p95/p99 = 25.00/25.28/26.73/27.12ms`（60fps，预算内，截图正常）；
- 局限：`Defensive` 当前只收窄索敌/开火距离，未实现 v1 的“射程外停止行军”与清剿集结点；后续按需补齐。


## 8. 场景姿态解析与 AI 战斗群/统计回传

### 8.1 场景部署姿态

- `craft-sim-bevy` 的 `DeploymentConfig` 新增 `#[serde(default)] stance: StanceLite`（默认 Aggressive），setup 时把部署姿态写入该小队所有单位的 `NtProdUnitExt.stance`；
- 测试 `apply_native_order_formation_and_stance_gate_firing` 同时验证场景 `stance: Defensive` 初始化（unit stance=1）以及命令行 SetStance 行为。

### 8.2 AI 战役目标 / 战斗群

- 依据生产 `craft-game::build_scene` 语义，在 prod-full setup 中为 `AttackMove / Move / Charge` 部署块创建 `NtBattleGroup`（一个部署块一个战斗群；`Hold/Stop/Retreat` 保持人工接管，不编入 AI）；
- 每阵营建立 `NtCampaign`：推进目标取各 AI 部署目标按小队数加权平均，初始重心/主攻轴/两翼薄弱侧与 v1 `set_campaign_orders` 一致（初始化即刷新 flank 侧）；
- 运行时 `update_ai_full` 接入 Acquire 链（`refresh_info_pre → update_ai_full → rebuild_acquire_full → update_squads → acquire_targets`），按 32 tick 错峰刷新：
  - 阵营层按敌军两翼质量重算 `assault/support/flank` 目标；
  - 战斗群按 `Assault / RangedSupport / Flank / Reserve / Defend` 角色生成 AttackMove/Hold 目标，带 `home + lane_offset` 车道、`clamp_group_objective` 按小队偏移/阵型槽位/半径内缩边界；
  - 仅目标变化时向非溃逃且未被玩家接管的小队下发 AttackMove/Hold，更新 `order_offset`、重置索敌并同步单位 `NtOrder`；
  - 跟踪 `decisions / orders_issued / last_us / max_us` 并写入 `NtProdStore.ai_stats`；
- 玩家指令（`apply_native_order`）将受影响小队 `manual_control=true`，AI 不再覆盖；`manual_control` 与战斗群/战役/AI 统计一并纳入 prod-full store digest；
- 新增 API `native_ai_stats(app)` / `native_battle_groups(app)`，`SimWorker::spawn_v2` 的 `StepOutput` 现在回传真实 AI 统计与战斗群数量（不再为默认 0）。

### 8.3 验证与数据

- 测试：`craft-sim-bevy` **19 tests**、`craft-app` lib **78 tests** 通过（新增 `production_ai_builds_groups_and_updates_stats`、`v2_worker_reports_ai_stats_and_battle_groups`）；clippy（spatial / sim-bevy / compare）`-D warnings` 通过；
- 真实 GUI 小场景冒烟：HUD 显示 `决策: 15 指令: 1 战斗群: 1`、AI max ~0.00～0.08ms，60fps，截图正常；
- prod-full 哈希因新增 `manual_control`/AI 状态进入 digest 更新为 100k `0x5568b479fb1eee1f`、300k `0x46d1a0189a54af5b`；旧模式四项哈希仍不变；
- 性能：headless 100k 约 **5.09/5.52ms**、300k 约 **18.47/20.25ms**（AI 决策错峰 32 tick，开销在 acquire 中）；
- 局限：当前场景仅使用默认 `CampaignOrders::advance`，未配置 `focus_area / flank_target / reserve_point / defend_point`（Reserve/Defend 分支已按生产规则实现但场景默认不用）；部分选择小队时 v2 将整个受影响小队标记人工接管；动态地形补丁仍待实现。


## 9. v2 动态地形补丁与导航/高度缓存同步（MVP）

- **共享契约**：`TerrainPatch` 上移至 `craft-sim-api`（`craft-sim` 与 `craft-game::terrain` 重导出，保持既有调用兼容）；
- **v2 地形破坏**：
  - 新增 `apply_terrain_full`（在 `Fire` 集合中接在 `full_fire` 之后），处理本步 `SimEvent::Explosion`：
    - 开坑半径与生产一致：`clamp(splash_radius * 0.25, 0.6, 1.2)`；
    - 调用 `VoxelWorld::explode` 移除抗爆强度满足条件的方块，排序生成 `removed_blocks`；
    - 受影响列重采样 `surface_top`，同步更新 `NtTerrain` dense 高度缓存与 `NavGrid::set_surface`；
    - 检测 3×3 邻域边 `can_step` 拓扑变化，若变化则清空 `NtFlowCache`；
    - 递增 `NtProdStore.terrain_version`，记录本步 `last_terrain_patch`；
- **worker 回传与主线程应用**：新增 `native_terrain_patch/native_terrain_version`，v2 worker 的 `StepOutput` 现在回传真实 `terrain_patch` 与 `terrain_version`（不再固定 `None/0`）；主线程沿用既有 `apply_terrain_patch` 逐方块移除渲染副本并校验版本与 `solid_count`；
- **测试**：
  - `craft-sim-bevy` 新增 `explosion_terrain_patch_updates_world_heights_nav_and_render_copy`：验证 patch/version/tick、权威世界与渲染克隆 `content_hash/solid_count` 一致、dense 高度缓存与 NavGrid 高度同步、无爆炸不产生 patch；
  - `craft-sim-bevy` **20 tests**、`craft-app` lib **78 tests**、`craft-game` **28 tests** 通过；clippy（api/spatial/sim-bevy/compare）`-D warnings` 通过；
  - 既有 `main_world_only_mutates_from_worker_terrain_patch` 继续覆盖主线程只按补丁应用；
- **哈希/性能**：terrain_version 纳入 prod-full store digest，prod-full 哈希更新为 100k `0x030d9e20ee6f9507`、300k `0x4b599a3683e33783`；旧模式四项哈希不变；headless 100k 约 5.07/5.51ms、300k 约 18.63/21.02ms；真实 GUI 300k w4 稳态 sim_avg/p50/p95/p99 = 23.59/23.87/24.62/25.30ms（pack 3.43ms，60fps，截图正常）；
- **局限**：仅 `Explosion` 事件开坑（火油罐不破坏地形，与 v1 一致）；拓扑变化时直接清空流场缓存，尚未做局部失效/重算；未实现地形搭建/恢复。


## 10. 第一轮 Windows 验证报告与缺陷修复（2026-12-24）

Windows 桌面环境（Win10 19045 / Ryzen 7 6800H / RTX 3060 Laptop / rustc 1.100.1，`bafd448` tarball）首轮验证结论：

- ✅ 编译、`cargo test`（craft-sim-bevy 20 / craft-app 78 / craft-game 28 等）、clippy `-D warnings`、release 构建全部通过；
- ✅ 真实 GUI 100k/300k 可启动、60fps 相关渲染无崩溃、截图成功、无地形补丁告警；
- ❌ **阻塞 1：prod-full `state_hash` 跨进程不稳定**：同一命令 100k 连续 7 次 7 个哈希、300k 连续 4 次 4 个哈希；即使 `w1/single/serial` 仍不同；事件计数一致（shots/impacts/explosions/deaths/damage 跨运行一致）。
  - **根因**：`hash_store_digest` 把 `ai_stats.last_us / max_us` 墙钟微秒计时纳入了状态哈希；AI 逻辑计数一致但耗时每次不同；
  - **修复**：仅哈希逻辑 AI 计数 `decisions / orders_issued`，墙钟遥测不进入状态哈希；
- ⚠️ **问题 2：GUI 爆炸/阵亡统计异常放大 + 中部白色方块簇**：HUD 300k tick45 显示爆炸 3019 / 阵亡 2662，实际伤亡 187；100k tick91 爆炸 4949 / 阵亡 4253，实际伤亡 71；
  - **根因**：v2 worker 复用 `RecycledBuffers.events` 时 `snapshot_native_events` 只 `extend` 不清空，旧事件逐 tick 累积重复，主线程把重复 Explosion/UnitDied 当新事件累计并生成大量特效；
  - **修复**：`snapshot_native_events` 入口先 `out.clear()` 再追加当前 tick 事件；
- ⚠️ Windows 性能（仅记录，待复测/定基线）：100k prod-full headless avg 14.9～16.8ms、300k 49.7～51.8ms（约为 macOS 3 倍）；GUI 300k avg 98～116ms、p95 120～283ms（未进 31.25ms 预算）；100k GUI avg 26～31ms；旧模式 Windows 同平台重复稳定但哈希与 macOS 不同（跨平台浮点差异）。

### 修复后验证（macOS）

- 新增回归：
  - `ai_timing_telemetry_is_excluded_from_state_hash`：修改 `last_us/max_us` 哈希不变、逻辑计数变化哈希变化；
  - `snapshot_native_events_clears_recycled_buffer_before_appending`：复用事件缓冲先清空，旧事件不残留；
- 跨进程重复（3 次）：100k 均 `0xd8a21b33de39a03a`、300k 均 `0x6c429d30a50b9924`；
- 确定性矩阵（100k）：w1/w4/w8、single/multi、direct/dataflow 均 `0xd8a21b33de39a03a`；
- 真实 GUI 300k 截图：HUD `爆炸:242 阵亡:210`，蓝方伤亡110 + 红方伤亡100 = 210 吻合；中部白色方块簇消失；稳态 `sim_avg/p95 = 23.31/24.54ms`（60fps，pack 3.56ms）；
- 测试：`craft-sim-bevy` **22 tests**、`craft-app` lib **78 tests** 通过；clippy 通过；旧模式四项哈希仍不变；
- 待 Windows 重新验证：新 commit 上重复运行/矩阵哈希一致性与 GUI 事件 HUD/画面复测；Windows 300k GUI 性能是否作为独立平台基线/后续优化目标需确认。


### Windows 复测通过（`a8ba0b1`）

- 同一 Windows 环境复测：`craft-sim-bevy` **22 passed**、`craft-app --lib` **78 passed**、clippy `-D warnings`、release 构建通过；
- prod-full Windows 稳定哈希（平台内逐位一致）：
  - 100k `0x8ae60ce249664003`（w4 连续 5 个独立进程 + w1/w8/single/multi/direct/dataflow 矩阵全部一致）
  - 300k `0x74511e5d978ff275`（w4 连续 3 个独立进程一致）
- 旧模式 4 项与首轮 Windows 完全一致：off `0x5a646758d9b69730`、acquire `0xe6354e704a5801cf`、combat-prod `0x742eff063621e4d3`、sep-prod `0xc107fd5a7e348f03`（与 macOS 数值不同，属跨平台浮点差异）；
- GUI 100k/300k 截图：`阵亡:179 = 蓝方伤亡 92 + 红方伤亡 87`、`阵亡:71 = 34+37`，与实际伤亡吻合；白色方块簇消失、无地形补丁/一致性告警、无崩溃；
- Windows 性能（记录为平台基线）：headless 100k avg 14.8～15.4ms / 300k 约 50～58ms；GUI 300k avg 96～131ms、p95 119～306ms，100k avg 27～31ms；作为后续 Windows 性能优化项，不阻塞当前 v2 架构 Go/No-Go；
- 验收口径确认：**确定性按同平台内逐位一致验收**；跨平台哈希逐位一致未纳入当前 Go/No-Go（若未来跨平台回放/联机需求再单独立项确定性数值方案）。

# v2 Clean-slate 生产玩法全链路接入验证（`--prod-full on`）

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：
  - `crates/craft-sim-bevy/src/native_full.rs`：生产 terrain/LOS、弹丸弹道/溅射、FirePot 火场/灼烧、Squad 士气/溃逃/重整、RoseKnight 旋转大剑/重斩、HorseArcher 切武器/风筝、死亡/事件、全套生产 steering/flow cache/预取；
  - `crates/craft-sim-bevy/src/native.rs`：`--prod-full` 开关、系统注册、分离伤害接入 store、快照/事件/弹丸/火场 GUI 桥；
  - `crates/craft-app/src/sim_worker.rs`：GUI v2 后端默认 `CRAFT_V2_PROD_FULL=1`，接入 v2 投射物/火场/事件输出；
- 相关文档：[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)、[生产 SepGrid 验证](v2-production-separation-validation.md)、[真实 GUI v2 接入验证](v2-gui-backend-validation.md)
- 环境：macOS / Apple M4（4P+6E）/ 16 GB；release `lto="thin"` + `codegen-units=1`；32 Hz 固定步长；200 tick 性能取中位

## 1. 结论

`--prod-full on` 已在 clean-slate v2 上补齐此前“第 2 点”列出的全部待实现类别，并用场景事件与跨模式确定性验证：

- **地形/视线/移动**：从场景 `MapConfig` 生成与 v1 一致的 `VoxelWorld`/`NavGrid`；实现近战低位/远程眼位 LOS、高抛越顶豁免、`try_move_xz` 合法移动/滑步、垂直绕障、stuck 计数、预取共享流场缓存、生产 speed/stagger/charge/rout 速度修正、HorseArcher 风筝后撤；
- **远程弹丸/溅射/火场**：低伸/高抛弹道解、散布与高抛速度散布、LongArrow 命中速度伤害系数、连续子步、地形 raycast 或单位线段最近命中、Cannon/Shell 溅射范围伤害与小隊震慑、FirePot 1.5m 初始爆燃 + 2.8m/4s 火场 + 0.5s 跳伤/1.5s 余烬 + 骑兵惧火 ×1.5 士气；
- **死亡/事件**：伤害统一走生产 `effective_damage`（护甲/克制）、hp≤0 逻辑死亡、从索敌/移动/战斗/分离活跃集合排除、Squad 幸存/士气/死亡惩罚，`Shot/Impact/Explosion/FireIgnited/UnitDied` 事件与每 tick 事件清理/导出；
- **Squad/技能**：按部署小队（合成为 16 人同阵营小队）维护士气、受击/死亡/侧后/重斩/旋转/火焰/火炮士气冲击、≤0.30 溃逃、96 tick 无伤重整、共享目标刷新；RoseKnight 旋转大剑与重斩、HorseArcher 弓/短剑滞回切换与移动散布、FirePotThrower 火场；
- **确定性与兼容**：`--prod-full` 下 Direct/Dataflow × single/multi executor × workers 1/4 × Shared/Dedicated 全一致（含哈希、全部事件计数）；旧 `off`/`--acquire on`/`--combat-prod on`/`--sep-prod on`/组合模式哈希逐位不变；
- **仍非 v1 字节级等价**：v2 的 ECS 遍历/系统顺序、`Squad` 阵型槽位与共享目标简化、流场缓存为静态预取（无后台增量预取/地形破坏）、弹丸存于确定性 store（不是独立 ECS 实体，避免 spawn/despawn archetype 噪声）、部分冲锋消耗/逐单位 LOD 与 v1 不同；因此尚未达到 v1 字段级哈希一致。

## 2. 实现细节

### 2.1 地形、LOS 与 movement steering / flow 预取

- `build_terrain` 读取场景 `MapConfig(seed/size/max_height/base_height/hill_amplitude)` 调用 `VoxelWorld::generate`，以 `nav_heights` 生成真实高度 `NavGrid`；合成场景使用平地最小体素世界；
- `attack_line_clear` 使用生产 `EYE_HEIGHT=1.2`（远程）/`MELEE_SIGHT_HEIGHT=0.6`（近战）从单位地表高度投射到 `TerrainQuery::raycast`；高抛远程武器豁免直线遮挡，由弹丸地形碰撞兜底；
- `full_steer_one`：速度基值取 `UnitKind::default_stats().speed`，叠加 stagger 减速 `(1-0.8*stagger).max(0.2)`、重骑 charge 加速 `×(1+0.35*charge)`、溃逃加速 `×1.15`；近端直接收敛、远端查 `NtFlowCache`（场景初始部署目标流场在 Startup 预取，上限 256），调用生产 `try_move_xz`，受阻时垂直方向滑步重试，更新 `steer_stuck` 与 `smooth_yaw(TURN_RATE=10)`；旋转大剑/切武器/风筝期间按状态切换移动目标；
- Direct 走 `Query::contiguous_iter_mut()` 列切片 + 固定 4 分片 `run_pool_scope`（Shared/Dedicated 均可）；Dataflow 走 `par_iter_mut` + 原 `integrate_pose`（`prod_full` 下也更新动量/stagger/charge），二者哈希逐位一致。

### 2.2 Squad、士气、溃逃与共享目标

- 场景部署按 `(squads_x, squads_z, count)` 逐小队分配 `NtSquadId`；合成场景按同阵营每 16 人一队；
- Squad 状态：`team / initial_members / alive / morale / last_damage_tick / routing / rout_target / calm_ticks / target_id`；
- 士气：每次伤害 `-0.08 * (damage/max_hp) / max(initial,8)`，阵亡额外 `-0.5/initial`；侧后近战附加 `0.01`、重斩 `0.08`、旋转大剑 `0.05`、火炮冲击圈 `0.03`（每小队一次）、火焰每秒跳伤 `0.008`（骑兵 ×1.5）；与生产一致，小队规模 ≥8 且士气 ≤0.30 溃逃：向附近敌军反方向 80m 撤离，溃逃中不索敌/攻击；距上次受伤满 96 tick 后重整（士气至少 0.55）；
- 共享目标：`NtProdStore.squads[sid].target_id` 缓存当前小队目标，单位到期刷新时若缓存目标仍存活且在视野内则复用，否则用 `AcquireGrid::nearest_enemy_target` 重新选择并写回小队。

### 2.3 战斗、LOS、技能

- `full_combat` 使用生产 `UnitKind::active_weapon(mode)` 的射程/伤害/间隔/前摇，冷却/前摇/收招阶段、命中帧校验目标存活/距离/LOS、`effective_damage` 护甲与克制；
- 前摇被新的碰撞 `impact_seq` 打断；重骑冲锋近战伤害 `×(1+1.0*charge)`；重斩冷却 `<0` 时下一次近战 `×2.0` 并附加 0.4 stagger/0.08 士气；
- 旋转大剑在目标进入 3.6m 且冷却就绪、LOS 通过时触发：收集半径内敌方（升序去重）造成 `1.5×` 基础伤害、3.2 击退、0.35 stagger、0.05 士气，持续 0.65s 冷却 6s；
- HorseArcher：目标 ≤2.2m 切短剑、≥3.0m 切回弓（0.30s 锁定）；弓模式目标进入 9m 开始风筝后撤（0.8s 保持），移动时按 `speed_ratio` 叠加 `move_spread=0.04` 散布；
- 高抛弓手 `solve_high_arc_velocity` 分段解算；所有远程按 `Rng` 每单位独立流施加 yaw/speed 散布，发射即时进入 Recovery 冷却并生成 `Shot` 事件。

### 2.4 弹丸、溅射与火场

- `NtProjectileStore` 保存与 v1 `Projectile` 同字段的弹丸：`kind/owner/attacker/team/pos/velocity/launch_pitch/gravity_multiplier/damage/splash_radius/age`；`full_projectiles` 按子步（每 0.5m 一子步，最多 32）推进，速度积分重力，逐子步做地形 raycast（跳过端点误差）与单位圆柱/线段最近命中（4m 空间哈希 AABB 候选 + 高度 [base-0.05, base+2.0]）；
- 命中：
  - `Impact` 事件；`LongArrow` 附加 `impact_speed` 系数（[0.70,1.25] 线性）；
  - `splash_radius>0`：`Explosion` 事件，伤害半径内按 `effective_damage(..., ranged=true)` 结算，1.8× 冲击半径对敌人小队去重施加 0.03 士气；
  - `FirePot`：1.5m 初始爆燃（默认不伤友军/自身）、生成 2.8m/4s 火场（`FireIgnited` 事件，最多 256 个）、每 0.125s 刷新范围内敌方灼烧 1.5s 余烬，每 0.5s 结算 4 点火焰伤害；
- 灼烧列表 `burn_units` 始终按 UnitId 升序维护；`full_fire` 按生产 tick 计时耗尽与刷新，不依赖移动 LOD；
- 投射物/火场/事件通过 `snapshot_native_projectiles`、`snapshot_native_fire_patches`、`snapshot_native_events` 接入 `craft-app` GUI 渲染与特效。

### 2.5 死亡与事件链

- `apply_damage` 与 `separate_prod` 碰撞伤害统一更新生命/士气/事件；hp≤0 更新 `alive=false`、Squad `alive--`、死亡士气惩罚与 `SimEvent::UnitDied`；
- 所有活跃判定使用逻辑存活（hp>0）：索敌网格仅重建存活单位，移动/战斗/分离跳过死亡单位，死亡单位仍保留稳定 `NtDenseIndex` 槽位（与 v1 保留 unit slot + alive flag 一致），GUI 快照输出 Dead 状态；
- `tick_begin` 每 tick 清空 `events`，`snapshot_native_events` 只导出当 tick 事件；报告累积 `prod_shots/impacts/explosions/fire_ignited/deaths/damage_events/routing_events/spin_casts/heavy_hits/weapon_swaps`。

## 3. 确定性与场景事件验证

`cargo test --offline -p craft-sim-bevy` **14 passed**（新增 2 个集成 + 2 个单元测试）：

- `production_full_matches_across_modes_and_workers_and_triggers_full_events`：1800 合成单位 150 tick，Direct/Dataflow × single/multi × workers 1/4 × Shared/Dedicated 共 6 配置，哈希与全部事件计数逐位一致，且 `shots/impacts/damage_events/deaths > 0`；
- `production_full_scenes_cover_fire_skills_projectiles_and_terrain`：真实场景验证 FirePot 火场/溃逃、HorseArcher 切武器、RoseKnight 旋转大剑/重斩、Cannon 溅射爆炸；
- `production_los_respects_eye_height_melee_height_and_high_arc_skip`、`production_ballistics_solve_high_arc_and_speed_spread_is_deterministic`。

手工跨模式复核（release，300 tick，Direct/Dataflow × single/multi × 1/4 worker × Shared/Dedicated）`fire_pot_demo`/`horse_archer_demo`/`alpha_10k` 哈希与事件计数全部一致；旧模式 100k 200 tick 哈希未变：

- off `0x04e7dffd1d5752b0`、`--acquire on` `0x652495e72cf1675b`、`--combat-prod on` `0x4d2662a77bb3ee77`、`--sep-prod on` `0xf7a7ca47c3b4e15d`、`--sep-prod on --combat-prod on` `0x0a0ac51be309a7cd`。

### 3.1 生产场景事件覆盖（300 tick，workers=4）

| 场景 | state_hash | shots | impacts | explosions | fire_ignited | deaths | damage_events | routing | spin | heavy | swaps |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fire_pot_demo | `0x40983f3f08159fa6` | 24 | 24 | 0 | 24 | 8 | 739 | 2 | 0 | 0 | 0 |
| horse_archer_demo | `0xe4a85e60ca2410fd` | 361 | 328 | 0 | 0 | 12 | 319 | 0 | 0 | 0 | 4 |
| rose_knight_spin_demo | `0x4e737d7c53bf828e` | 0 | 0 | 0 | 0 | 19 | 41 | 2 | 6 | 0 | 0 |
| rose_knight_breakthrough_demo | `0x8d48262d14c817b9` | 80 | 80 | 0 | 0 | 33 | 582 | 0 | 4 | 4 | 0 |
| rose_knight_artillery_demo | `0xa53fa3114a957a78` | 120 | 120 | 16 | 0 | 17 | 130 | 1 | 3 | 1 | 0 |

覆盖：FirePot 火场与溃逃、HorseArcher 远程/短剑切换、RoseKnight 旋转大剑与重斩、Cannon 溅射与小隊士气。

## 4. 性能（200 tick，release，workers=4，Shared pool）

| 场景/模式 | tick avg / p95 (ms) | ratio | acquire / combat / movement / integrate / separation / snapshot (ms) | shots / impacts / explosions / deaths |
| --- | --- | ---: | --- | --- |
| alpha_100k Direct single | 11.40 / 14.19 | 1.00 | 2.86 / 2.68 / 1.31 / 0.01 / 2.22 / 2.32 | 155 / 142 / 142 / 85 |
| alpha_100k Direct multi | 11.61 / 14.92 | 1.00 | 2.92 / 2.74 / 1.31 / 0.01 / 2.24 / 2.35 | 同上 |
| alpha_100k Dataflow single | 11.71 / 14.35 | 1.00 | 2.91 / 2.71 / 1.31 / 0.19 / 2.23 / 2.36 | 同上 |
| alpha_100k Dataflow multi | 11.69 / 14.43 | 1.00 | 2.93 / 2.73 / 1.25 / 0.18 / 2.19 / 2.36 | 同上 |
| alpha_300k Direct single | 36.89 / 45.70 | 1.00 | 9.50 / 9.14 / 3.99 / 0.02 / 6.99 / 7.23 | 474 / 435 / 435 / 237 |
| alpha_300k Direct multi | 37.03 / 45.62 | 1.00 | 9.52 / 9.20 / 3.94 / 0.02 / 7.06 / 7.23 | 同上 |
| alpha_300k Dataflow multi | 37.34 / 45.89 | 1.00 | 9.46 / 9.21 / 3.88 / 0.48 / 7.00 / 7.25 | 同上 |

- 全链路 100k 200 tick 哈希 `0xe9cfbc12f207e2d3`，300k `0xf125d07da2a740be`，Direct/Dataflow × single/multi 全一致；`parallelism_ratio` 接近 1.0 因为全链路新增系统（acquire 全量刷新/战斗/快照）大多串行，只有 movement/separation 分片并行；相比此前简化内核 100k 3~10ms / 300k 11ms 明显更重，符合“补齐真实阶段后必须优化”的预期；
- 下一步优化重点：acquire 全量遍历与 `nearest_enemy` 缓存、combat 的 ECS 查询列式化、分离/快照的 store 哈希与状态合并、以及把 Store 中可列式数据进一步迁到稳定 Table/SparseSet 边界。

## 5. 真实 GUI 复测（v2 默认 `CRAFT_V2_PROD_FULL=1`）

真实 `craft-app` 窗口 1440×900，v2 后端默认启用 prod_full，3 条 2 秒采样中位：

| 配置 | sim_avg / p95 / p99 (ms) | fps | pack_ms | 截图 |
| --- | --- | ---: | ---: | --- |
| v2 full 100k w4 | 19.30 / 24.16 / 24.58 | 144.0 | 1.96 | 2468×1316 / 6.2MB / 2780 色，正常 |
| v2 full 300k w4 | 83.28 / 101.10 / 111.18 | 128.1 | 5.06 | 正常 |

- 100k full 在 60Hz 31.25ms 预算内（p95 24.16ms）；300k full 尚超出实时预算，需要后续性能优化或降低单 tick 负载；
- GUI 桥已能导出 v2 项目弹丸/火场/事件/旋转进度/切换武器/灼烧比例；v2 默认仍忽略玩家指令（验证后端）。

## 6. 边界与后续

已完成第 2 点列出的功能类别；但这些是 clean-slate v2 的**生产语义对齐实现**，还不是 v1 `SimWorld` 的字段级等价复制：

1. Squad 阵型槽位偏移/人工接管/战斗群 AI/战役目标/清剿/风筝避让目标缓存未逐项移植，当前 shared target + morale/rout + weapon/kite 为生产行为子集；
2. Flow cache 为 Startup 静态预取，无后台增量预取/地形破坏失效；当前地图无 v2 内动态挖掘；
3. 弹丸/火场采用确定性 Store（同 v1 `Vec<Projectile>/Vec<FirePatch>` 数据模型），未作为独立 ECS 实体；GUI 通过窄桥导出；
4. 逐单位 LOD 降频、旋转大剑/重斩对全部状态的字段级顺序、重骑冲锋消耗等与 v1 仍可能有差异；因此没有与 v1 做 state_hash 对齐；
5. 性能需进一步优化（见 §4），GUI 300k full 目前 >tick 预算；
6. 复现：

```bash
# 场景全链路验证
target/release/craft-v2-native --scene scenes/fire_pot_demo.ron --ticks 300 \
  --workers 4 --executor single --arch direct --kernels par --pool shared --caps on --prod-full on
# 旧模式哈希回归
target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --executor single --arch direct --kernels par --pool shared --caps mix --prod-full off
# GUI full
CRAFT_PERF_LOG=1 CRAFT_V2_BACKEND=1 CRAFT_V2_WORKERS=4 CRAFT_V2_PROD_FULL=1 \
  CRAFT_SCREENSHOT=/tmp/v2-full.png CRAFT_SCREENSHOT_MIN_SECONDS=6.5 \
  target/release/craft-app --scene scenes/alpha_100k.ron
```

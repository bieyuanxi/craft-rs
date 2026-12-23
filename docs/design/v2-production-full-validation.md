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
- **能力组件化**：保留 `UnitDef` 单一数据源 + `NtBlueprintTag` 身份，把静态能力拆为 SparseSet marker 组件（`NtMounted/NtShockCavalry/NtCanCharge/NtSkirmisher/NtSpinCaster/NtHeavyStriker/NtFootArcher/NtMountedArcher/NtSpearInfantry/NtArtillery/NtFirePotThrower`）；`full_combat`/`refresh_info` 使用 `Has<...>` 与组件判定能力，旧 tag 仅用于数据查询/表现/哈希；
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
- 共享目标：`update_squads_full` 以 `SQUAD_ACQUIRE_STRIDE=13` 的小队周期，根据存活队长位置/当前武器视野检查缓存目标（存活、敌方、在视野内），失效或到期时用 `AcquireGrid::nearest_enemy_target` 重新选择并写回 `squad.target_id`；`acquire_targets_full` 只做稳定的 SimId 顺序目标分发，不再对每个单位每 6 tick 独立做最近敌搜索（300k acquire 9.5→4.9ms）。

### 2.2.1 能力组件与跨 archetype 确定性

- SparseSet marker 组件按 `UnitDef` 在 Startup 一次性附加（`attach_capabilities`），不参与哈希也不改变 Unit table 列；`full_combat` 用 `Has<NtSkirmisher/ShockCavalry/SpinCaster/HeavyStriker>` 驱动切武器/风筝/旋转/重斩/冲锋分支，`FullInfoQuery` 用 `Has<NtMounted>` 驱动骑兵惧火士气；
- **关键确定性约束**：SparseSet 能力组件虽然不改变 Table 列，但会让单位分属多个 archetype；Bevy Query 跨 archetype 的迭代顺序不能作为确定性顺序。修复/约束：`full_combat`、`acquire_targets_full`、`rebuild_acquire_full` 等跨实体有副作用或顺序敏感的 system 一律按 `NtEntityIndex.entities`（SimId 升序）遍历 `get_mut`，`full_move_direct` 用 `contiguous_iter_mut()` Table 列切片并保持单位独立更新；由此 6 配置跨 worker/pool 哈希一致；
- 能力组件验证：`capability_markers_match_catalog_and_compose_without_kind_components` 对 9 个兵种逐一校验 marker 与 `UnitDef` traits/can_charge/skirmisher/special/artillery/firepot 一致；移动热路径受 contiguous 限制仍直接查 `UnitDef` 目录（不引入 per-kind Table 组件）。

### 2.2.2 Full 热状态 Table 组件拆分与信息查询分层

- 全链路下每单位都有攻击/瞄准状态，原 legacy `NtAttack`/`NtAim` 是 SparseSet（用于旧探针 20% 能力子集）；本轮为 full 模式新增 **Table 组件** `NtProdAttack(NtAttack)` / `NtProdAim(NtAim)`，部署在相同热表中，legacy 模式保持原 SparseSet 组件不变；
- `refresh_info_pre` 只读取基础列（不再探测 mounted/capability SparseSet），`refresh_info_post` 读取攻击/瞄准/能力 marker 并生成 dense `capability_bits` + `mounted`；`full_combat` 热循环不再每次探测 4 个 SparseSet marker，使用 dense 信息判定 skirmisher/shock/spin/heavy；
- full 快照哈希改用 `NtFullSnapshotQuery` 直接读取 Table 组件 `NtProdAim/NtProdAttack`，不再经过 legacy 稀疏 Option 探测；哈希序列保持完全一致（prod-full 哈希仍 `0xe93ddfc9ee3d415a` / `0xc18f60b7da99fbf0`）；
- 实测此步主要收益是边界/查询更清晰，性能变化在噪声范围内（100k ~10.1ms、300k ~32.7ms）；热路径剩余开销主要是 `full_combat` 仍需按 SimId 稳定顺序逐单位 `get_mut`（多 archetype 确定性约束）与 `full` 快照/状态哈希的覆盖量。

### 2.2.3 固定分片 store state_hash digest

- 全链路快照 `hash_store` 原先逐单位顺序写入 15 个字段（300k 约 5.1ms/tick）；改为固定 4 逻辑分片（n≥8192；小场景 1 片）分别计算单位 chunk 摘要，再按固定分片顺序合并，小队/弹丸/火场/统计仍按固定顺序写入；
- 物理 worker 仅决定分片执行线程；1/4 worker/shared/dedicated 产生相同 digest；prod-full 哈希值因 digest 算法升级而变化（100k `0xe93ddfc9ee3d415a`、300k `0xc18f60b7da99fbf0`），旧模式哈希逐位不变；
- snapshot 阶段 300k 6.8→3.0ms、100k 2.2→1.0ms；总 tick 100k ~9.0ms、300k ~28.5ms。

### 2.2.4 `full_combat` 连续 Table 列遍历

- `FullCombatQuery` 只包含 Table 组件（`NtDenseIndex/NtSimId/NtTeam/NtBlueprintTag/NtPose/NtProdAttack/NtProdAim`），`full_combat` 改为 `Query::contiguous_iter_mut()` 直接拿列切片按表行顺序处理，避免 300k 次 `get_mut(entity)` 的实体定位/组件查找；
- 保持单位处理顺序与写入语义不变，prod-full 哈希/事件计数逐位不变（100k `0xe93ddfc9ee3d415a`、300k `0xc18f60b7da99fbf0`）；6 配置跨模式/worker/pool 测试全部通过；
- combat 300k 10.1→9.2ms（100k 3.0→2.7ms）；完整 tick 约 100k 9.0ms / 300k 28.8ms；新增 idle fast-path（无目标、Idle、冷却/切武器/旋转/风筝计时全零且非切短剑的骑射单位直接跳过），100k tick 进一步 8.99→8.56ms、combat 2.7→2.42ms，哈希/事件逐位不变；下一步可继续对成功目标分支/技能分支做稀疏筛选，以及把战斗决策/事件结算拆分为确定性队列并行化。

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

`cargo test --offline -p craft-sim-bevy` **15 passed**（prod-full 集成/单元 + 能力组件校验）：

- `production_full_matches_across_modes_and_workers_and_triggers_full_events`：1800 合成单位 150 tick，Direct/Dataflow × single/multi × workers 1/4 × Shared/Dedicated 共 6 配置，哈希与全部事件计数逐位一致，且 `shots/impacts/damage_events/deaths > 0`；
- `production_full_scenes_cover_fire_skills_projectiles_and_terrain`：真实场景验证 FirePot 火场/溃逃、HorseArcher 切武器、RoseKnight 旋转大剑/重斩、Cannon 溅射爆炸；
- `production_los_respects_eye_height_melee_height_and_high_arc_skip`、`production_ballistics_solve_high_arc_and_speed_spread_is_deterministic`；
- `capability_markers_match_catalog_and_compose_without_kind_components`：SparseSet 能力 marker 与目录一致。

手工跨模式复核（release，300 tick，Direct/Dataflow × single/multi × 1/4 worker × Shared/Dedicated）`fire_pot_demo`/`horse_archer_demo`/`alpha_10k` 哈希与事件计数全部一致；旧模式 100k 200 tick 哈希未变：

- off `0x04e7dffd1d5752b0`、`--acquire on` `0x652495e72cf1675b`、`--combat-prod on` `0x4d2662a77bb3ee77`、`--sep-prod on` `0xf7a7ca47c3b4e15d`、`--sep-prod on --combat-prod on` `0x0a0ac51be309a7cd`。

### 3.1 生产场景事件覆盖（300 tick，workers=4）

| 场景 | state_hash | shots | impacts | explosions | fire_ignited | deaths | damage_events | routing | spin | heavy | swaps |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fire_pot_demo | `0x16ec9890eff2b4e3` | 20 | 20 | 0 | 20 | 9 | 744 | 2 | 0 | 0 | 0 |
| horse_archer_demo | `0xc9cb6be3587d4221` | 347 | 313 | 0 | 0 | 6 | 304 | 0 | 0 | 0 | 0 |
| rose_knight_spin_demo | `0x6c19c07941133b1a` | 0 | 0 | 0 | 0 | 16 | 35 | 1 | 4 | 0 | 0 |
| rose_knight_breakthrough_demo | `0x15d5a5ac484a8b4b` | 80 | 80 | 0 | 0 | 33 | 502 | 1 | 4 | 4 | 0 |
| rose_knight_artillery_demo | `0xb803f874246e3101` | 111 | 111 | 16 | 0 | 17 | 120 | 2 | 3 | 2 | 0 |

覆盖：FirePot 火场与溃逃、HorseArcher 远程/短剑切换、RoseKnight 旋转大剑与重斩、Cannon 溅射与小隊士气。

## 4. 性能（200 tick，release，workers=4，Shared pool）

| 场景/模式 | tick avg / p95 (ms) | ratio | acquire / combat / movement / integrate / separation / snapshot (ms) | shots / impacts / explosions / deaths |
| --- | --- | ---: | --- | --- |
| alpha_100k Direct single | 8.98 / 10.11 | 1.00 | 1.46 / 2.99 / 1.30 / 0.01 / 2.17 / 1.03 | 155 / 146 / 146 / 83 |
| alpha_100k Direct multi | 9.12 / 10.07 | 1.00 | 1.46 / 3.01 / 1.31 / 0.01 / 2.22 / 1.04 | 同上 |
| alpha_100k Dataflow single | 9.22 / 10.35 | 1.00 | 1.47 / 3.03 / 1.28 / 0.18 / 2.22 / 1.04 | 同上 |
| alpha_100k Dataflow multi | 9.25 / 10.27 | 1.00 | 1.48 / 3.02 / 1.27 / 0.18 / 2.23 / 1.04 | 同上 |
| alpha_300k Direct single | 28.51 / 30.21 | 1.00 | 4.59 / 10.14 / 3.90 / 0.02 / 6.83 / 3.01 | 478 / 447 / 447 / 291 |
| alpha_300k Dataflow multi | 29.17 / 31.21 | 1.00 | 4.55 / 10.24 / 3.86 / 0.48 / 6.93 / 3.06 | 同上 |

- 全链路 100k 200 tick 哈希 `0xe93ddfc9ee3d415a`（最新 ~8.2/9.2ms），300k `0xc18f60b7da99fbf0`（avg ~26.6/p95 ~28ms；对齐场景阵型后几何/碰撞负载降低），Direct/Dataflow × single/multi 全一致；`parallelism_ratio` 接近 1.0 因为全链路新增系统（战斗/快照）大多串行，只有 movement/separation 分片并行；
- 本轮 `full_combat` 改为 contiguous Table 列切片遍历：combat 300k 10.1→9.2ms、100k 3.0→2.7ms，哈希/事件不变；
- 固定 4 分片 store state_hash digest：300k snapshot 6.8→3.0ms、100k 2.2→1.0ms，tick 100k 10.2→9.0ms、300k 32.8→28.5ms；`state_hash` 字段内容不变，但 store digest 改为固定分片并行归约，因此 prod-full 哈希值相对上一版更新（旧模式哈希逐位不变）；
- 之前 Squad 共享目标刷新 + 能力组件化：acquire 2.9→1.5ms（100k）、9.5→4.9ms（300k）；combat 从 2.7→3.2ms（100k）因 SimId 稳定排序遍历成本（需同时保证多 archetype 下确定性）；
- 下一步优化重点：combat 的列式/稳定顺序批处理、snapshot 的 store 哈希与状态合并、分离/战斗 Store 数据进一步列式化。

## 5. 真实 GUI 复测（v2 默认 `CRAFT_V2_PROD_FULL=1`）

真实 `craft-app` 窗口 1440×900，v2 后端默认启用 prod_full，3 条 2 秒采样中位：

| 配置 | sim_avg / p95 / p99 (ms) | fps | pack_ms | 截图 |
| --- | --- | ---: | ---: | --- |
| v2 full 100k w4（能力组件/Squad 目标刷新后） | **14.83 / 15.42 / 16.40** | — | — | 本轮采集会话截图黑屏（v1 同，环境显示会话限制）；前次正常截图 2468×1316/6.2MB/2780 色 |
| v2 full 300k w4（上一版全链路基线） | 83.28 / 101.10 / 111.18 | 128.1 | 5.06 | 正常 |

- 100k full 在 60Hz 31.25ms 预算内且 p95 进一步降至约 15.2~15.4ms；300k full 上一版仍超出实时预算，需继续优化；
- 截图采集在本轮重新运行时出现黑屏，v1 对照同样黑屏，确认是当前本地无可见显示会话的环境限制；此前已验证正常截图。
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


## 骑射风筝玩法对齐（2026-12-23）

- 风筝威胁检测改用 AcquireGrid 最近敌人（kite_stop=14m，独立于共享小队目标），并按指令门控（仅 AttackMove/AttackTarget 允许后撤；Hold/Stop/Move 不后撤）+ leash 原地驻留；
- 修复 horse_archer_demo 中路目标过远导致不风筝、以及 Hold 单位被错误后撤的问题；harness tick300 位置 mean 17.8→8.48m、deaths 28/15→28/19、alive 80/93→80/89、swaps 17；
- combat idle 快速路径前置减少 idle 单位拷贝；300k 约 24.95ms（combat 8.02、separation 5.37、acquire 4.67、snapshot 3.50），100k/300k prod-full 哈希仍为 `0xe93ddfc9ee3d415a`/`0xc18f60b7da99fbf0`；旧模式哈希不变；
- 验收口径：不追逐 tick 表现/v1 state_hash，改为玩法不变量 + 内部确定性 + 性能/GUI 预算。


## 性能优化：GUI 去逐 tick hash 与空间索引重建（2026-12-23）

- `set_native_state_hash_enabled(app,false)` 允许 GUI worker 关闭不消费的逐 tick state hash（默认探针/单测仍开启，哈希不变）；
- `craft-spatial::SpatialHash::rebuild_unique` 在单位 id 唯一场景下跳过 `id -> Entry` 哈希表，只构建 cell 桶；
- `NtProdInfo.spatial` 从每 tick 无条件重建改为仅在 `full_projectiles` 有活跃投射物 / `full_fire` 需刷新时重建；
- headless prod-full 300k：24.87/26.45 → **21.36/23.48ms**，100k：7.01/7.64 → **6.06/6.53ms**；prod-full 哈希 100k `0xe93ddfc9ee3d415a`、300k `0xc18f60b7da99fbf0` 不变，旧模式四项哈希不变；
- 真实 GUI 300k w4 稳态 sim avg/p50/p95 **24.42/24.34/25.81～26.16ms**、pack 3.05～3.48ms、60fps（进入 31.25ms 预算）；100k avg~7.1ms/p95 7.5～7.65ms；
- `craft-spatial` 10 tests、`craft-sim-bevy` 15 tests、`craft-app` lib 72 tests 通过；Windows 验证仍待做。


## 性能优化：ACQUIRE 列式化与 INFO 重建减负（2026-12-23）

- `rebuild_acquire_full` 直接遍历 Query（去掉 300k 次 `get(entity)`）；`acquire_targets_full` 使用 `contiguous_iter_mut()` 直写 Table 列；
- `refresh_info_pre` 只写 id/team/kind/pos/alive；`refresh_info_post` 只在 skirmisher 时计算 speed_ratio；
- `SepGrid` 不复位整个 dense_cells/next 数组，仅保证非有限位置写 EMPTY；
- headless prod-full 300k：21.36/23.48 → **19.0/20.9～21.7ms**，100k：6.06/6.53 → **5.26/5.81ms**；acquire 300k 4.73→2.47ms；
- 真实 GUI 300k w4 稳态 sim avg/p50/p95/p99 **23.54/23.73/25.18/25.93ms**（pack 3.50ms，60fps）；100k avg6.69/p95 7.09ms；
- prod-full 100k/300k 哈希与旧模式哈希不变；`craft-sim-bevy` 15 tests 通过。


## 真实 GUI 玩家指令接入（2026-12-23）

- 新增 `NativeOrder` 与 `apply_native_order`：支持 Move/AttackMove/AttackTarget/Charge/Retreat/Hold/Stop；
- `worker_main_v2` 每步前应用 `WorkerOrder`；完整小队/整队按存活重心重算 `order_offset`，部分选择按 `order_offset + slot_offset` 反推单兵目标；目标钳制到地图并补算缺失 FlowField；受控小队解除溃逃、重置索敌；AttackTarget 钉住小队共享目标；
- `SetFormation/SetStance` 暂忽略；胜负判定回传/AI 统计/动态地形补丁仍待补齐；
- `craft-sim-bevy` 16 tests、`craft-app` lib 72 tests 通过；GUI 300k w4 稳态 23.67/24.82ms（pack 3.48ms，60fps）无回退。


## GUI 胜负判定与结算/重开闭环（2026-12-23）

- `SimWorker::spawn_v2` 接收 `VictoryConfig`；v2 worker 每步用共享 `craft_game::resolve_winner` 从 `team_stats` 计算 `winner` 并写入 `StepOutput`；
- 小场景回归（6 剑士 vs 2 弓手，Annihilation）：v1 winner TeamId(0) @132 tick、v2 winner TeamId(0) @182 tick（差 50 ≤ 96 tick 容差）；
- 真实 GUI 冒烟：tick182 判蓝方胜、HUD 显示“蓝方胜利（按 R 重开）”、`sim_n=0`、tick 冻结；`restart_battle` 清空结果并重建单位测试通过；
- `craft-app` lib 75 tests 通过；剩余：SetFormation/SetStance、AI/战斗群统计、动态地形补丁与 Windows 验证。


## GUI 阵型/姿态指令接入（2026-12-23）

- `NativeOrder` 新增 `SetFormation(NativeFormation)` / `SetStance(NativeStance)`；worker 不再忽略 F/G 键指令；
- 阵型：对完整选中存活小队按 `radius*2+0.4` 重算 `slot_offset/formation_radius`，保持 `order_offset`；部分选择忽略；
- 姿态：`NtProdUnitExt.stance`（0/1/2）纳入 prod-full store digest；HoldFire 清零目标/取消前摇与旋转/禁风筝/禁开火；Defensive 索敌半径=`attack_range.max(4).min(vision_range)`；Aggressive 为最大视野；切换姿态重置受影响小队目标刷新；
- 测试：`craft-sim-bevy` 18 tests、`craft-app` lib 77 tests 通过（含 Line→Loose 槽位/半径、HoldFire 零新增射击/Aggressive 恢复、worker 指令路径测试）；
- 哈希：prod-full 因新增 stance 字段 digest 更新为 100k `0x483f835f76e0f967`、300k `0x916305bb26e5656b`；旧模式 off/acquire/combat/sep 仍为 `0x04e7dffd1d5752b0`/`0x652495e72cf1675b`/`0x4d2662a77bb3ee77`/`0xf7a7ca47c3b4e15d`；
- 性能：headless 100k ~5.28/5.84ms、300k ~18.96/20.93ms；GUI 300k w4 稳态 25.00/25.28/26.73/27.12ms（avg/p50/p95/p99，pack 4.0ms，60fps，截图正常）；
- 局限：Defensive 仅收窄索敌/开火距离，未实现 v1 的射程外停止行军/清剿集结点。


## GUI 场景姿态与 AI 战斗群/统计接入（2026-12-23）

- `DeploymentConfig.stance` 解析并初始化单位 `stance`；
- prod-full 建立 `NtCampaign/NtBattleGroup`：部署块按 AttackMove/Move/Charge 编组，推进目标按小队数加权平均，32 tick 错峰重算 assault/support/flank 目标并仅变化时下发 AttackMove/Hold；玩家指令标记小队 `manual_control`；
- `native_ai_stats` / `native_battle_groups` 暴露给 worker，HUD 显示真实决策/指令/战斗群/耗时；`manual_control` 与 AI 状态纳入 store digest；
- 哈希更新：prod-full 100k `0x5568b479fb1eee1f`、300k `0x46d1a0189a54af5b`；旧模式哈希不变；
- headless 100k ~5.09/5.52ms、300k ~18.47/20.25ms；`craft-sim-bevy` 19 tests、`craft-app` lib 78 tests 通过；GUI HUD 冒烟显示决策15/指令1/战斗群1；
- 局限：仅默认 CampaignOrders::advance；partial selection 保护整个受影响小队；动态地形补丁未做。


## 动态地形补丁 MVP（2026-12-24）

- `TerrainPatch` 移至 `craft-sim-api` 并保持 `craft-game::terrain` 重导出；
- v2 `apply_terrain_full` 在 Fire 阶段末处理 Explosion：`clamp(0.25*r,0.6,1.2)` 开坑、重采样受影响列、更新 `NtTerrain` dense 高度与 `NavGrid`、检测 3x3 邻域拓扑变化并清空流场、递增 `terrain_version`/写出 patch；
- 新增 `native_terrain_patch/native_terrain_version`，worker StepOutput 回传真实数据，主线程复用 `apply_terrain_patch`；
- 测试：craft-sim-bevy 20 tests、craft-app lib 78 tests、craft-game 28 tests 通过；
- 哈希：prod-full 100k `0x030d9e20ee6f9507`、300k `0x4b599a3683e33783`；旧模式哈希不变；headless 100k ~5.07/5.51ms、300k ~18.63/21.02ms；GUI 300k w4 稳态 23.59/23.87/24.62/25.30ms（avg/p50/p95/p99，60fps，截图正常）；
- 局限：仅 Explosion 开坑；拓扑变化清空流场缓存无局部重算；不支持搭建/恢复。


## Windows 首轮验证缺陷修复（2026-12-24）

- Windows 验证（`bafd448`）编译/单测/clippy/GUI 启动通过，但暴露两个阻塞：
  1. prod-full 跨进程 state_hash 不稳定：`ai_stats.last_us/max_us` 墙钟计时进入 store digest；
  2. GUI 爆炸/阵亡事件统计异常放大与白色特效簇：`snapshot_native_events` 复用缓冲未 clear 导致事件逐 tick 重复累积；
- 修复：移除 AI 墙钟计时哈希（保留 decisions/orders_issued 逻辑计数）；snapshot_native_events 入口先 clear；
- 回归：新增 timing-not-hashed 与 recycled events buffer 测试；`craft-sim-bevy` 22 tests、`craft-app` 78 tests 通过；
- 结果：macOS 跨进程 3× 与 w1/w4/w8/single/multi/direct/dataflow 矩阵哈希统一 100k `0xd8a21b33de39a03a`、300k `0x6c429d30a50b9924`；GUI 300k 截图 HUD 爆炸242/阵亡210 与实际伤亡 210 一致、白块消失、稳态 p95 24.54ms（60fps）；旧模式哈希不变；
- 待 Windows 新 commit 复测；Windows 300k GUI ~98～116ms 性能显著慢于 macOS，需决定平台预算/基线或继续优化；旧模式跨平台哈希不同（macOS vs Windows 浮点差异）需确认是否按平台记录。


## Windows 复测通过（2026-12-24 / `a8ba0b1`）

- craft-sim-bevy 22 tests、craft-app lib 78 tests、clippy、release 构建通过；
- prod-full Windows 稳定哈希：100k `0x8ae60ce249664003`（连续 5 进程 + w1/w4/w8/single/multi/direct/dataflow 全部一致）、300k `0x74511e5d978ff275`（连续 3 进程一致）；
- 旧模式 Windows 四项重复稳定且与首轮一致；
- GUI 100k/300k 统计与实际伤亡吻合、白色方块簇消失、无告警/无崩溃；
- Windows 300k GUI avg 96～131ms / p95 119～306ms 记录为平台基线，后续按需优化；验收采用同平台内确定性口径，不要求跨平台哈希数值一致。

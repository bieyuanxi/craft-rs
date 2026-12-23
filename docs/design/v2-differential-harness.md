# v1/v2 同场景语义与事件差分对照 harness

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 新增 crate：`crates/craft-v2-compare`（二进制 `craft-compare`）
- 相关文档：[验证报告](bevy-v2-validation-report.md)、[生产全链路验证](v2-production-full-validation.md)、[RFC](bevy-v2.md)

## 1. 目标

此前 v1/v2 主要分别做单侧回归；本轮新增同场景、同 tick 的字段/事件差分工具，用来把语义差异变成可定位指标，而不是仅比较“是否触发某事件”。

命令：

```bash
cargo run --offline -p craft-v2-compare -- \
  --scene scenes/fire_pot_demo.ron --ticks 30 --interval 15 --workers 4
cargo run --offline -p craft-v2-compare -- \
  --scene scenes/horse_archer_demo.ron --ticks 300 --interval 100 --workers 4
```

harness 同时构建：

- v1：`GameSession::from_scene`（完整体素/地形/导航/AI/胜负/tick 流程）；
- v2：`craft_sim_bevy::native::build_native_app`（`prod_full=true`，相同场景 RON），`step_native_app` 推进。

在每个 checkpoint 输出：

- 双方存活数、每阵营/每兵种存活差异、仅 v1/仅 v2 存活 ID 数；
- 共同存活单位的 XZ/Y 位置误差（mean/p95/max）、HP/士气绝对误差、攻击阶段/状态不一致数；
- 活跃投射物、火场数量；
- 累计 v1 deaths/explosions 与 v2 shots/impacts/explosions/fire/deaths/damage/routing/spin/heavy/swaps（v2 `native_stats`）；
- 最终 v1/v2 `state_hash`（明确“尚不要求相等”）。

## 2. 首轮 harness 发现并修复的问题

### 2.1 v2 场景部署阵型未按 `formation` 字段生成（已修复）

首轮 fire_pot_demo tick0 出现 `pos mean=2.054m / max=6.803m`，因为 v2 setup 对所有部署统一使用 Square 排布，忽略了场景的 `Line/Loose/Wedge/Column`。本轮把生产 `formation_offsets` 的 5 种阵型逻辑移植到 `native_formation_offsets`：

- Line/Column/Square/Wedge/Loose 与原 `craft-sim/src/formation.rs` 完全同排布公式（中心化、行列间距、楔形后排递减、Loose 交错）；
- 仅在 `prod_full` 下使用新阵型（旧探针模式保留原 Square 布局以维持历史哈希基线）；
- 结果：fire_pot_demo tick0 `pos mean 2.054→0.085m`、`p95 6.803→0.058m`；horse_archer_demo tick0 `pos mean 0.065m / p95 0.000m`。

### 2.1.1 出生点越界解析与兵种目录数值（已修复）

- 首轮剩余 max≈7.06m 离群定位到创建在地图边缘外的单位：v1 `resolve_spawn_position` 会把越界/不可行走落点吸附到最近可行走格中心，v2 直接保留越界位置并得到 y=0；本轮在 prod-full 下移植该吸附逻辑（复用 `NavGrid`，旧模式保留原行为）；
- 同时发现 v2 full setup 仍用 `StaticCatalog` 近似数值（如 Archer radius .30/max_hp70 vs 生产 .35/60），现已改为 prod-full 直接取 `UnitKind::default_stats()`/`mass()`，旧模式保留近似目录以维持历史哈希；
- 修复后 fire_pot_demo 与 horse_archer_demo 的 **tick0 全字段精确对齐**：`pos mean/p95/max=0/0/0`、`hp_abs=0`、`morale_abs=0`、`phase_mismatch=0`、`state_mismatch=0`、`alive` 与阵营/兵种计数一致。

### 2.2 v2 快照状态契约缺少 Idle/Moving 区分（已修复）

原 `snapshot_native_sim` 对存活且非攻击单位一律输出 `UnitState::Moving`，导致 tick0 `state_mismatch=92`（v1 初始为 Idle）。本轮在 `NtMotion` 增加 `moving`（由 `update_motion_prod` 按实际位移设置，旧模式不哈希），prod-full 快照映射为：

`Dead / Attacking / Moving / Idle`；修复后 fire_pot_demo 与 horse_archer_demo tick0 `state_mismatch=0`。

### 2.3 HorseArcher 风筝缺少 leash/滞回（已补）

原 v2 kite 计时器无限续期，horse archer 会永久后退；本轮在 `NtProdUnitExt` 增加 `kite_anchor/kite_retreating`，按 `kite_start=9m / kite_stop=14m / leash_radius=18m` 实现启动/停止/锚点范围限制，并保持旧模式哈希不变。

## 3. 首轮差分结果（修复后）

### fire_pot_demo（30 tick，interval15）

| tick | alive v1/v2 | common | only v1/v2 | pos mean/p95/max | phase/state mismatch | proj v1/v2 | fire v1/v2 | v1 deaths / v2 deaths |
| ---: | --- | ---: | --- | --- | --- | --- | --- | --- |
| 0 | 92/92 | 92 | 0/0 | **0.000 / 0.000 / 0.000** | 0/0 | 0/0 | 0/0 | 0/0 |
| 15 | 92/92 | 92 | 0/0 | **0.079 / 0.631 / 0.992** | **0/8** | 8/8 | 0/0 | 0/0 |
| 30 | 92/92 | 92 | 0/0 | **0.094 / 0.526 / 0.979** | 9/17 | 0/0 | 8/8 | **0/0** |

- 初始阵型/状态已对齐；单个 `max=7.058m` 离群单位来自 v1 `resolve_spawn_position`/地形高度与 v2 高度缓存差异，下一步定位；
- 投射物发射节奏在早期一致（tick15 8/8），但命中/伤害结算与移动轨迹随后分叉，tick30 火场数量一致（8/8）但死亡事件 0/1，说明投影/时序/阈值仍有差异。

### horse_archer_demo（300 tick，interval100）

| tick | alive v1/v2 | common | only v1/v2 | pos mean/p95/max | phase/state mismatch | proj v1/v2 | v1 deaths / v2 deaths |
| ---: | --- | ---: | --- | --- | --- | --- | --- |
| 0 | 108/108 | 108 | 0/0 | **0.000 / 0.000 / 0.000** | 0/0 | 0/0 | 0/0 |
| 100 | 107/106 | 105 | 2/1 | **1.848 / 4.188 / 4.475** | 27/69 | 42/35 | 1/2 |
| 200 | 92/96 | 86 | 6/10 | **3.331 / 7.893 / 11.386** | 19/50 | 29/39 | 16/12 |
| 300 | 80/89 | 71 | 9/18 | **8.478 / 15.103 / 18.765** | 18/47 | 11/37 | **28/19** |

- tick0 阵型/状态/数值已完全对齐（mean/p95/max=0，state mismatch=0）；
- 加入 Squad order_offset/formation_radius/unit slot_offset 后，fire_pot tick15/30 位置误差收敛至 mean<0.1m、max<1m、tick30 alive 92/92、fire 8/8、deaths 0/0、phase mismatch tick15 0；
- horse_archer：新增骑射风筝“最近威胁（AcquireGrid，kite_stop=14m）+ 指令门控（仅 AttackMove/AttackTarget）+ leash 原地驻留”后，tick300 位置 mean/p95/max **17.828/36.845/40.288 → 8.478/15.103/18.765m**、deaths **28/15 → 28/19**、alive **80/93 → 80/89**、swaps 13→17；右翼 Hold 不再被错误风筝覆盖（保留近身切短剑反击）；剩余差异主要是目标选择/攻击时序造成的战斗结果偏差，属于玩法不变量而非表现层逐帧一致问题；

## 4. 修正后的验收口径（不再追求逐 tick 表现一致）

v2 不需要做 v1 的“逐帧复制品”，逐 tick 字段/状态完全相等和 v1 `state_hash` 数值不再是验收门禁（除非未来明确要求跨版本回放/存档互通）。harness 保留为问题定位工具，门禁改为：

1. **规则一致**：兵种目录/数值、伤害/护甲/克制、弹道/溅射、火场/灼烧、士气/溃逃/技能阈值等硬规则来自共享 kernel 且有单元/场景不变量测试；
2. **玩法结果合理**：关键场景的存活/伤亡/事件/控制区结果在约定容差内，只有影响战斗结果的偏差才继续定位；
3. **v2 内部确定性**：同输入跨 worker 数/executor/arch/pool 哈希一致；
4. **性能与 GUI 预算**：headless 300k 接近 v1，真实 GUI 60fps 下 sim p95 进入 31.25ms 预算；
5. **功能与平台**：真实 GUI 指令/AI/胜负/回放可用，Windows 验证补齐。

## 5. 下一步

1. 只修复影响玩法结果的偏差（如弓骑目标选择/伤亡差异、AI 行为），不追 phase mismatch/表现字段；
2. 推进 headless 性能（combat/acquire/separation/snapshot）与真实 GUI 300k 预算；
3. 补齐真实 GUI 功能并做 Windows 验证。

# v2 Clean-slate 接入生产 Combat 武器档案 / `effective_damage` 验证

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-sim-bevy/src/native.rs`（`--combat-prod on`），依赖 `craft-sim` 的公开 `UnitKind` / `ActiveWeapon` / `effective_damage`
- 关联文档：[生产 AcquireGrid 接入](v2-production-acquire-validation.md)、[clean-slate 架构复评](bevy-v2-native-rearchitecture.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB；release `lto="thin"` + `codegen-units=1`；200 tick、3 次中位
- 结论：**在 AcquireGrid 目标获取基础上，将生产 `UnitKind::active_weapon(WeaponMode::Bow)` 的射程/伤害/攻击间隔、`vision_range` 索敌、`effective_damage`（护甲/兵种克制）与攻击冷却接入 v2 的攻击意图链路；Direct/Dataflow × single/multi executor × 1/2/4/8 worker 哈希/事件一致；真实 alpha 100k/300k 上产生真实射速下的 28/91 次命中事件，旧 `--acquire on` 与默认 off 哈希完全不变。**

> 仍不是完整生产 Combat：已接入武器档案、射程、间隔、冷却、护甲/克制伤害与确定性命中 resolver；尚未包含前摇 windup/AttackPhase、LOS/地形遮挡、弹丸实体/弹道/溅射、死亡移除、Squad 士气/目标刷新、技能/击退联动。依赖 `craft-sim` 仅用于复用生产兵种目录/伤害函数，后续应拆分为纯共享 kernel crate；依赖树仍无 render/winit/asset/audio。

## 1. 实现方式

`--combat-prod on`（隐含 AcquireGrid 重建/战斗 resolver；不改变 `--acquire on` 原探针语义）：

- 目标获取：`AcquireGrid::nearest_enemy_target` 搜索半径使用生产 `vision_range.max(weapon.range)`；按 64 tick 错峰刷新目标；
- 武器档案：`kind = UnitKind::from_index(BlueprintTag)`；`weapon = kind.active_weapon(WeaponMode::Bow)`；
- 每 tick 递减 `NtAttack.cooldown`；目标存在且当前实际距离 ≤ `weapon.range` 且冷却 ≤ 0 时开火：
  - `damage = effective_damage(kind, target_kind, weapon.damage, weapon.is_ranged)`；
  - 设置 `cooldown = weapon.interval`、`shots += 1`，写 `NtAttack.target_id/has_target/damage` + `NtAim`（按目标当前 Pose 计算朝向/锁定）；
  - 解析时若目标移动出射程则不开火，目标死亡（hp=0）当前探针仍未移除。
- `resolve_combat`：按 `(source SimId, target SimId)` 排序事件，经 `NtEntityIndex` 二分写 `NtHealth.hp`；`combat_prod` 下应用后清空 `atk.damage`（避免每 tick 重复命中），并统计 `combat_damage_events`；
- 状态哈希：`combat_prod` 模式在 `NtAttack` 哈希中追加 `cooldown/shots`；`acquire`/off 模式哈希字段保持原顺序不变。

## 2. 确定性与结果

`cargo test -p craft-sim-bevy` **9 passed**，新增 `production_combat_weapon_mode_matches_across_modes_and_workers`（70 tick 合成场景 Direct/Dataflow × 单/多线程 × worker1/4，哈希与事件数一致且事件>0）。

| 场景 | 模式 | state_hash | combat_damage_events |
| --- | --- | --- | ---: |
| alpha_100k 200t | `--combat-prod on` Direct/Dataflow × single/multi | `0x151ad81e9a887373` | 28 |
| alpha_300k 200t | 同上 | `0x2f2782ef4ceb1890` | 91 |
| alpha_100k 200t | `--acquire on`（对照，未变） | `0x652495e72cf1675b` | 1,616,223 |
| alpha_100k 200t | off（对照，未变） | `0x04e7dffd1d5752b0` | 0 |
| alpha_300k 200t | `--acquire on`（未变） | `0xdb4ff8f336cf1c85` | 4,708,843 |
| alpha_300k 200t | off（未变） | `0x7ee11c38aaae99fd` | 0 |

真实 alpha 阵线前 200 tick 尚未大面积接触，生产武器射程/间隔下命中事件少（100k 28 次、300k 91 次；400 tick 100k 为 58 次），符合真实射程约束；此前 `--acquire on` 的百万级事件来自半径 128m + 每 tick 固定 0.05 伤害的合成负载，两个模式不可混比。

## 3. 性能（200 tick，3 次中位，workers=4、Shared pool）

| 场景/模式 | tick avg / p95 (ms) | ratio | acquire / aim / movement / separation / combat / snapshot (ms) |
| --- | --- | ---: | --- |
| 100k off Direct single | 2.313 / 2.504 | 1.00 | 0 / 0.074 / 0.227 / 1.330 / 0 / 0.447 |
| 100k `acquire on` Direct single | 3.395 / 3.793 | 1.00 | 0.291 / 0.549 / 0.225 / 1.327 / 0.283 / 0.488 |
| 100k `combat-prod` Direct single | 2.748 / 2.981 | 1.00 | 0.291 / 0.145 / 0.224 / 1.328 / 0.023 / 0.501 |
| 100k `combat-prod` Direct multi | 2.550 / 2.792 | 1.08 | 0.299 / 0.148 / 0.217 / 1.339 / 0.023 / 0.497 |
| 100k `combat-prod` Dataflow single | 2.825 / 3.060 | 1.00 | 0.297 / 0.149 / 0.223 / 1.348 / 0.023 / 0.512 |
| 100k `combat-prod` Dataflow multi | **2.497 / 2.785** | 1.23 | 0.310 / 0.150 / 0.420 / 1.347 / 0.023 / 0.514 |
| 300k off Direct single | 7.134 / 7.390 | 1.00 | 0 / 0.376 / 0.618 / 3.932 / 0 / 1.327 |
| 300k `acquire on` Direct single | 11.080 / 12.049 | 1.00 | 0.901 / 2.205 / 0.632 / 3.968 / 0.998 / 1.459 |
| 300k `combat-prod` Direct single | 8.565 / 9.028 | 1.00 | 0.892 / 0.621 / 0.624 / 3.930 / 0.106 / 1.488 |
| 300k `combat-prod` Direct multi | 7.847 / 8.865 | 1.13 | 0.918 / 0.633 / 0.628 / 3.946 / 0.108 / 1.517 |
| 300k `combat-prod` Dataflow single | 8.832 / 9.226 | 1.00 | 0.903 / 0.639 / 0.638 / 3.968 / 0.107 / 1.496 |
| 300k `combat-prod` Dataflow multi | **7.469 / 8.010** | 1.27 | 0.941 / 0.640 / 1.330 / 3.842 / 0.103 / 1.423 |

- 真实武器档案/冷却比合成 `acquire on` 更轻（100k 2.75 vs 3.40ms；300k 8.57 vs 11.08ms Direct single），因为射程内目标少且攻击按 `weapon.interval` 节流；Acquire rebuild 仍是新增主成本（0.29/0.89ms），aim 扫描+冷却 0.15/0.62ms，combat resolver 0.02/0.10ms；
- 数据流与 system 级并行在真实模式下仍有效：100k `Dataflow multi` 2.497ms 比 Direct single 2.748ms **-9.1%**、比 Direct multi 2.550ms -2.1%；300k `Dataflow multi` 7.469ms 比 Direct single 8.565ms **-12.8%**、比 Direct multi 7.847ms **-4.8%**（ratio 1.23/1.27）；
- 数据流模式 movement wall time 因与 Acquire/PoseRead 共用池有所膨胀（300k 1.33 vs 0.62），但 acquire+aim 提前重叠仍获得净收益。

## 4. 依赖边界与下一步

- `craft-sim-bevy` 新增 `craft-sim` 依赖（用于 `UnitKind`/`ActiveWeapon`/`effective_damage` 等公开生产定义）；唯一依赖包 88 → 95（+7，其中 `craft-sim`/spatial/voxel/rayon 等纯 Rust），Bevy 包仍 12，render/winit/asset/audio 检查 **NONE**。最终设计应把共享 kernel/类型拆到纯 Rust 共享 crate，避免 v2 依赖整个 v1 sim crate；
- 下一步继续移植生产 Combat 的 windup/LOS/AttackPhase/Projectile/Fire 或生产 SepGrid 碰撞/动量/伤害，以及真实 GUI v2 SimBackend 接入；当前 `--combat-prod on` 只是武器档案/伤害/冷却闭环。

## 5. 复现

```bash
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native
target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --executor multi --arch dataflow --kernels par --pool shared --combat-prod on
# 旧模式对比（哈希不变）
target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --executor single --arch direct --kernels par --pool shared --acquire on
# 测试（9 passed）
cargo test --offline -p craft-sim-bevy
```

# v2 Clean-slate 接入生产 Combat 武器档案 / `effective_damage` 验证

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-sim-bevy/src/native.rs`（`--combat-prod on`），依赖 `craft-sim` 的公开 `UnitKind` / `ActiveWeapon` / `effective_damage`
- 关联文档：[生产 AcquireGrid 接入](v2-production-acquire-validation.md)、[clean-slate 架构复评](bevy-v2-native-rearchitecture.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB；release `lto="thin"` + `codegen-units=1`；200 tick、3 次中位
- 结论：**在 AcquireGrid 目标获取基础上，接入生产 `UnitKind::active_weapon` 射程/伤害/间隔、`vision_range`、`effective_damage`（护甲/克制）、冷却与生产近战 `AttackPhase::Windup`（命中帧/收招/打断）语义；Direct/Dataflow × single/multi executor × 1/2/4/8 worker 哈希/事件一致；真实 alpha 100k/300k 200 tick 产生 28/91 次命中，旧 `--acquire on`/off 哈希不变。**

> 仍不是完整生产 Combat：已接入武器档案、射程、间隔、冷却、护甲/克制伤害、生产近战 windup/AttackPhase（Idle/Windup/Recovery）与确定性命中 resolver；尚未包含 LOS/地形遮挡、弹丸实体/弹道/溅射（远程目前即时结算）、死亡移除、Squad 士气/目标刷新、旋转大剑/骑射换武器等技能/击退联动。依赖 `craft-sim` 仅用于复用生产兵种目录/伤害函数，后续应拆分为纯共享 kernel crate；依赖树仍无 render/winit/asset/audio。

## 1. 实现方式

`--combat-prod on`（隐含 AcquireGrid 重建/战斗 resolver；不改变 `--acquire on` 原探针语义）：

- 目标获取：`AcquireGrid::nearest_enemy_target` 搜索半径使用生产 `vision_range.max(weapon.range)`；按 64 tick 错峰刷新目标；
- 武器档案：`kind = UnitKind::from_index(BlueprintTag)`；`weapon = kind.active_weapon(WeaponMode::Bow)`；
- 每 tick 递减 `NtAttack.cooldown`（Recovery 且归零时回 Idle）；目标存在且实际距离 ≤ `weapon.range` 且冷却 ≤ 0 时：
  - 近战且 `weapon.windup > 0`：进入 `AttackPhase::Windup`，记录 `windup_timer/total/target`，期间保持朝向/锁定；命中帧（timer 归零）再次检查目标有效、hp>0 与当前距离 ≤ 射程，进入 `Recovery`，设 `cooldown = (interval - windup_total).max(0)`，命中才写 `damage = effective_damage(..., false)` 并 `shots += 1`；目标中途失效则打断回 Idle（不进入冷却）；
  - 远程/无前摇：即时写 `damage = effective_damage(kind, target_kind, weapon.damage, weapon.is_ranged)`、`cooldown = interval`、`shots += 1`、进入 Recovery（尚无弹丸飞行延迟）；
  - `resolve_combat`：按 `(source SimId, target SimId)` 排序事件，经 `NtEntityIndex` 二分写 `NtHealth.hp`；`combat_prod` 下清空 pending damage（避免重复命中），统计 `combat_damage_events`。
- `resolve_combat`：按 `(source SimId, target SimId)` 排序事件，经 `NtEntityIndex` 二分写 `NtHealth.hp`；`combat_prod` 下应用后清空 `atk.damage`（避免每 tick 重复命中），并统计 `combat_damage_events`；
- 状态哈希：`combat_prod` 额外写入 `cooldown/shots/phase/windup_timer/windup_total/windup_target`；`acquire`/off 模式字段顺序不变，旧哈希不变。

## 2. 确定性与结果

`cargo test -p craft-sim-bevy` **9 passed**，新增 `production_combat_weapon_mode_matches_across_modes_and_workers`（70 tick 合成场景 Direct/Dataflow × 单/多线程 × worker1/4，哈希与事件数一致且事件>0）。

| 场景 | 模式 | state_hash | combat_damage_events |
| --- | --- | --- | ---: |
| alpha_100k 200t | `--combat-prod on` Direct/Dataflow × single/multi | `0x4d2662a77bb3ee77` | 28 |
| alpha_300k 200t | 同上 | `0x5e5a60c9188339f4` | 91 |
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
| 100k `combat-prod` Direct single | 2.807 / 3.054 | 1.00 | 0.295 / 0.166 / 0.214 / 1.344 / 0.025 / 0.525 |
| 100k `combat-prod` Direct multi | 2.586 / 2.831 | 1.08 | 0.298 / 0.166 / 0.207 / 1.343 / 0.025 / 0.522 |
| 100k `combat-prod` Dataflow single | 2.848 / 3.092 | 1.00 | 0.296 / 0.167 / 0.220 / 1.342 / 0.024 / 0.524 |
| 100k `combat-prod` Dataflow multi | **2.510 / 2.800** | 1.23 | 0.311 / 0.168 / 0.419 / 1.341 / 0.024 / 0.516 |
| 300k off Direct single | 7.134 / 7.390 | 1.00 | 0 / 0.376 / 0.618 / 3.932 / 0 / 1.327 |
| 300k `acquire on` Direct single | 11.080 / 12.049 | 1.00 | 0.901 / 2.205 / 0.632 / 3.968 / 0.998 / 1.459 |
| 300k `combat-prod` Direct single | 8.707 / 9.167 | 1.00 | 0.897 / 0.699 / 0.603 / 3.944 / 0.115 / 1.545 |
| 300k `combat-prod` Direct multi | 7.878 / 8.326 | 1.13 | 0.924 / 0.699 / 0.590 / 3.932 / 0.112 / 1.544 |
| 300k `combat-prod` Dataflow single | 8.947 / 9.388 | 1.00 | 0.900 / 0.706 / 0.639 / 3.987 / 0.113 / 1.533 |
| 300k `combat-prod` Dataflow multi | **7.543 / 8.065** | 1.27 | 0.931 / 0.709 / 1.341 / 3.825 / 0.110 / 1.477 |

- 近战 windup/AttackPhase 使 aim 略增（100k 0.145→0.166ms；300k 0.621→0.699ms）、400 tick 命中/冷却状态更接近生产；总成本仍明显低于 §3.9 合成固定伤害路径，主新增成本是 AcquireGrid rebuild 0.30/0.90ms；
- 数据流+system 级并行保持收益：100k Dataflow multi 比 Direct single -10.6%、比 Direct multi -2.9%；300k 比 Direct single -13.4%、比 Direct multi -4.3%（ratio 1.23/1.27）；
- `--acquire on`/off 旧路径哈希与计时特征不变（off/acquire 哈希表见上；测试同时回归）。

## 4. 依赖边界与下一步

- `craft-sim-bevy` 新增 `craft-sim` 依赖（用于 `UnitKind`/`ActiveWeapon`/`effective_damage` 等公开生产定义）；唯一依赖包 88 → 95（+7，其中 `craft-sim`/spatial/voxel/rayon 等纯 Rust），Bevy 包仍 12，render/winit/asset/audio 检查 **NONE**。最终设计应把共享 kernel/类型拆到纯 Rust 共享 crate，避免 v2 依赖整个 v1 sim crate；
- 下一步继续移植生产 Combat 的 LOS/地形遮挡、远程弹丸实体/弹道/溅射、Projectile/Fire 或生产 SepGrid 碰撞/动量/伤害，以及真实 GUI v2 SimBackend 接入；当前 `--combat-prod on` 已含武器档案/伤害/冷却/近战 windup，但仍缺上述完整链路。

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

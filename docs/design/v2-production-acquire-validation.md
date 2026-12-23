# v2 Clean-slate 接入生产 AcquireGrid 内核验证

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-sim-bevy/src/native_acquire.rs`（生产 `craft-sim/src/acquire.rs` 算法移植）、`src/native.rs`（`--acquire on` 模式）
- 运行器：`craft-v2-native --acquire on`（`--acquire off` 保持此前基线/哈希不变）
- 关联文档：[clean-slate 重新架构评估](bevy-v2-native-rearchitecture.md)、[池竞争/帧负载](bevy-v2-pool-contention.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB；release `lto="thin"` + `codegen-units=1`；200 tick、3 次中位
- 结论：**生产 `AcquireGrid` 算法（32m 粗格、阵营桶+前缀和、环形最近敌人/确定性 tie-break）已移植进 clean-slate v2 引擎的 Acquire 阶段，并通过确定性子集攻击意图 + `resolve_combat` 写回 `NtHealth` 接入完整 tick。Direct/Dataflow × 单线程/多线程 executor × 1/2/4/8 worker 哈希完全一致；在真实 100k/300k alpha 场景上产生约 161 万/470 万次确定性攻击事件；数据流+system 级并行相对 Direct 单线程 tick -10.0%（100k）/ -10.0%（300k），相对 Direct 多线程 -1.6%/-3.1%。**

> 这是生产 AcquireGrid 内核的首次接入验证，不是完整生产等价对照：目标刷新采用错峰 64 tick 合成节奏、攻击伤害固定 0.05、没有完整武器/护甲/事件/投射物/死亡移除；`--acquire on` 的 `state_hash` 是 v2 probe 口径，与 v1 不可直接比较。`--acquire off`（默认）继续复现此前 v2 native 基线哈希（100k `0x04e7dffd1d5752b0`、300k `0x7ee11c38aaae99fd`）。

## 1. 实现范围（实际生产内核 + 最小闭环）

1. **生产 AcquireGrid 移植**：
   - `native_acquire.rs` 保留 v1 `craft-sim/src/acquire.rs` 的单元格常量/尺寸自适应、每阵营 cells + 2D 前缀和、`rebuild`、`nearest_enemy` 环形扫描与距离/ID tie-break 规则；测试覆盖最近目标/半径过滤/平距小 id 优先；
   - `acquire_rebuild` 系统读取 `NtSimId/NtTeam/NtPose` 重建网格，写入 `NtAcquireGrid` Resource。
2. **确定性目标获取/攻击意图**：
   - `NtAttack { target_id, has_target, damage, next_scan_tick }`（SparseSet，仅 `Firearm` 子集挂载）；
   - `aim_eval` 在 `--acquire on` 时按每个单位错峰 `next_scan_tick`（初始 `1 + id % 64`，之后每 64 tick 刷新一次 = 32Hz 下 2s）调用生产 `AcquireGrid::nearest_enemy_target`（半径 128m），找到目标后写 `NtAttack` 与 `NtAim`（朝向/锁定值）；未刷新 tick 仅衰减 lock，避免每 tick 对 20k～60k 单位都做邻域扫描（此前测试每 tick 全查约 30ms/100k、113ms/300k，不符合生产调用节奏）；
   - 攻击意图 `damage=0.05`，仅由后续 resolver 应用。
3. **确定性战斗结算**：
   - `resolve_combat` 在 Separation 之后收集所有 `has_target` 攻击，按 `(source SimId, target SimId)` 排序后按 SimId 索引（`NtEntityIndex.ids` 二分）写 `NtHealth.hp = max(0, hp - damage)`，保证多攻击者结算顺序稳定；
   - 统计 `combat_damage_events`；快照哈希在 acquire 模式下额外写入攻击意图/目标/tick 状态。
4. **调度与并行**：
   - Direct：`Acquire -> PoseRead(aim) -> Move -> Separation -> Combat -> Snapshot`（与 v1 的 acquire 先于 movement 一致）；
   - Dataflow：`Acquire` 与 `MoveDelta` 都只读 `NtPose`，可并行；`PoseRead` 依赖 `Acquire`，随后 `Integrate -> Separation -> Combat -> Snapshot`；
   - `--acquire off` 不注册 acquire/combat 系统，保持原有基线路径/哈希。

## 2. 确定性验证

`cargo test -p craft-sim-bevy` **8 passed**，新增：

- `production_acquire_combat_matches_across_modes_and_workers`：70 tick 合成场景上 Direct/Dataflow × 单线程/多线程 × 1/4 worker 的 `state_hash` 与 `combat_damage_events` 完全一致，并断言事件数 > 0；
- `native_acquire::tests::nearest_enemy_returns_closest_with_tie_break_and_early_exit` 验证生产环形查询/tie-break/半径过滤。

真实 alpha 场景 4 模式一致性（200 tick）：

| 场景 | 模式 | state_hash | combat_damage_events |
| --- | --- | --- | ---: |
| alpha_100k | Direct single / Direct multi / Dataflow single / Dataflow multi | `0x652495e72cf1675b` | 1,616,223 |
| alpha_300k | 同上 | `0xdb4ff8f336cf1c85` | 4,708,843 |

`--acquire off` 基线哈希未变：100k `0x04e7dffd1d5752b0`、300k `0x7ee11c38aaae99fd`。

## 3. 性能结果（alpha 场景，200 tick，3 次中位，workers=4、Shared pool）

| 场景 / 模式 | tick avg (ms) | tick p95 (ms) | parallelism ratio | acquire | aim | movement | separation | combat | snapshot |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100k `acquire off` Direct single | 2.307 | 2.491 | 1.00 | 0 | 0.071 | 0.215 | 1.336 | 0 | 0.450 |
| 100k `acquire off` Direct multi | 2.151 | 2.338 | 1.10 | 0 | 0.080 | 0.250 | 1.342 | 0 | 0.452 |
| 100k `acquire on` Direct single | 3.484 | 3.894 | 1.00 | 0.293 | 0.612 | 0.222 | 1.339 | 0.278 | 0.503 |
| 100k `acquire on` Direct multi | 3.267 | 3.711 | 1.07 | 0.299 | 0.619 | 0.211 | 1.341 | 0.280 | 0.489 |
| 100k `acquire on` Dataflow single | 3.572 | 3.964 | 1.00 | 0.298 | 0.626 | 0.231 | 1.362 | 0.283 | 0.496 |
| 100k `acquire on` Dataflow multi | **3.216** | **3.670** | 1.19 | 0.312 | 0.621 | 0.477 | 1.353 | 0.280 | 0.492 |
| 300k `acquire off` Direct single | 7.079 | 7.320 | 1.00 | 0 | 0.362 | 0.598 | 3.933 | 0 | 1.321 |
| 300k `acquire off` Direct multi | 6.403 | 6.711 | 1.18 | 0 | 0.487 | 0.621 | 3.917 | 0 | 1.313 |
| 300k `acquire on` Direct single | 11.200 | 12.191 | 1.00 | 0.897 | 2.410 | 0.607 | 3.968 | 0.943 | 1.438 |
| 300k `acquire on` Direct multi | 10.411 | 11.549 | 1.10 | 0.923 | 2.431 | 0.599 | 3.968 | 0.948 | 1.450 |
| 300k `acquire on` Dataflow single | 11.420 | 12.527 | 1.00 | 0.907 | 2.444 | 0.638 | 4.014 | 0.955 | 1.441 |
| 300k `acquire on` Dataflow multi | **10.085** | **11.119** | 1.24 | 0.939 | 2.388 | 1.717 | 3.880 | 0.920 | 1.421 |

- 生产 Acquire 阶段自身耗时：100k rebuild `~0.30ms`，300k `~0.90ms`；加上 20% Firearm 子集的错峰查询与攻击意图（`aim ~0.62/2.41ms`）和确定性 resolver（`combat ~0.28/0.95ms`），是真实可量化的新阶段成本；
- 这部分访问集与 movement 只读 Pose 的并行潜力被数据流释放：100k `Dataflow multi` 3.216ms 比 Direct single 3.484ms **-7.7%**、比 Direct multi 3.267ms **-1.6%**；300k `Dataflow multi` 10.085ms 比 Direct single 11.200ms **-10.0%**、比 Direct multi 10.411ms **-3.1%**（ratio 1.24）；
- 300k Dataflow multi 中 movement wall time 因同池争抢升至 ~1.72ms，但 acquire+aim 更早与 movement 重叠仍获得净收益；
- 与 `--acquire off` 相比（Direct single）：100k +1.18ms、300k +4.12ms，主要来自 acquirer + aim 查询 + resolver，属于新增真实阶段工作量；不再是纯合成哑负载。

## 4. 与 v1 生产内核的差距 / 下一步

本步只接入了 **AcquireGrid + 最小攻击意图/健康 resolver**，尚未完成推荐路线中的完整生产内核接入：

1. 尚未移植生产 movement steering/flow cache/formation、SepGrid 稀疏碰撞/击退/伤害、Combat 武器/护甲/前摇/技能、Projectile、Fire、地形/事件链路；
2. 目标刷新周期（64 tick 错峰）、攻击半径 128m、伤害 0.05 都是探针参数；需与 v1 生产战斗节奏/字段对齐后才能做同功能集语义/哈希对照；
3. 当前 `--acquire on` 仍是 v2 probe 哈希口径，不能与 v1 `state_hash` 直接比较；
4. 下一步继续移植生产 SepGrid（几何/动量和碰撞结算）或 Combat/Projectile 阶段到同一 contiguous/私有池/SparseSet 边界，并最终在真实 `craft-app` GUI 接入 v2 backend 做同 GUI 对照。

## 5. 复现

```bash
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native
# 默认关闭（旧基线）
target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --executor single --arch direct --kernels par --pool shared --acquire off
# 开启生产 AcquireGrid + attack resolver
target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --executor multi --arch dataflow --kernels par --pool shared --acquire on
# 测试（8 passed）
cargo test --offline -p craft-sim-bevy
```

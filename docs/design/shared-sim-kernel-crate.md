# 共享纯 Rust 模拟内核 crate：`craft-sim-kernel`

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 新增 crate：`crates/craft-sim-kernel`（1,647 行）
- 相关文档：[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)、[生产全链路验证](v2-production-full-validation.md)

## 1. 目标与边界

此前 clean-slate v2 为了复用生产 `UnitKind`/`UnitDef`/`active_weapon`/`effective_damage` 直接依赖 `craft-sim`，导致 v2 探针依赖整个 v1 世界/事件/快照实现。本轮把“纯数据与纯数学”的共享内核抽为独立 crate：

- **依赖**：仅 `craft-core`（Vec2/Vec3/Rng）与 `serde`；无 Bevy、无 ECS、无渲染/winit、无 `craft-nav`/`craft-voxel`/`craft-game`；
- **内容**：
  - `UnitKind` 枚举及稳定 `index()/tag()/from_index()/from_id()`；
  - `UnitStats`、`UnitTraits`、`CounterRule`、`UnitActionDef`/`UnitArchetype`/`AttackEnvelope`；
  - `ActiveWeapon`、`WeaponMode`、`AttackPhase`；
  - 完整 `UNIT_DEFS` 静态兵种目录与 `UnitKind::def()` / `default_stats()` / `active_weapon()` / `counter_multiplier()` / `mass()`；
  - `effective_damage`、`typical_launch_pitch`；
  - `GroupRole`、`ProjectileKind`；
  - 弹道纯数学：`solve_launch_velocity`、`solve_launch_velocity_arc`、`solve_high_arc_velocity`、`launch_pitch`、`apply_spread`、`apply_spread_with_speed`；
  - 玫瑰骑士/重斩常量（`ROSE_SPIN_DURATION`、`ROSE_SPIN_*`、`ROSE_HEAVY_*`）与 `EYE_HEIGHT`；
  - 目录/克制/动作配置/弹道测试（`craft-sim-kernel` 9 tests）。

## 2. 依赖收敛

- `craft-sim` 依赖 `craft-sim-kernel`，通过 `pub use craft_sim_kernel::{...}` 保持原有公开 API（`UnitKind`/`UnitDef`/`ProjectileKind`/`GroupRole`/`ROSE_SPIN_DURATION`/`effective_damage` 等），原有 `craft-sim` 调用方、场景/回放/工具和 `craft-sim-bevy` 的快照契约无需改动；
- `craft-sim/src/unit_def.rs`、`ballistic.rs` 的重复定义已删除（迁移到 kernel）；`unit.rs`/`projectile.rs`/`tuning.rs` 仅保留 v1 世界/单位/调参剩余部分并 re-export 共享常量；
- `craft-sim-bevy` 的 `native.rs`/`native_full.rs`/`native_sep_prod.rs` 现在直接从 `craft_sim_kernel` 引用兵种定义、武器/伤害/弹道/常量；
- 仍保留的临时边界：`craft-sim-bevy` 的 GUI/快照桥仍依赖 `craft_sim` 的 `SimSnapshot`/`SimEvent`/`ProjectileSnapshot`/`FirePatchSnapshot` 等 API 类型（以及 `craft-app` 的 `craft-sim` 依赖）；后续可把 simulation API/snapshot 契约也抽到独立 `craft-sim-api`，最终删除 `craft-sim-bevy -> craft-sim` 这条边。

## 3. 验证

- `cargo test -p craft-sim-kernel`：9 passed（兵种目录完整性/克制/动作配置/弹道）；
- `cargo test -p craft-sim`：31 passed（lib）+ 80 passed（sim_tests）；
- `cargo test -p craft-sim-bevy`：15 passed；
- `cargo check -p craft-app --all-targets`、`native-cap-table` check、`clippy -D warnings`（kernel/bevy）通过；
- 哈希回归未变：
  - prod-full 100k 200t `0x7ca590095584742c`（~10.0ms）；
  - off `0x04e7dffd1d5752b0`、acquire `0x652495e72cf1675b`、combat-prod `0x4d2662a77bb3ee77`、sep-prod `0xf7a7ca47c3b4e15d`；
- `perf_records.py check` 通过。

## 4. 意义与下一步

- 该 crate 现在是 v1 与 v2 的**单一事实源**：任何新兵种/数值/克制/技能/弹道公式只需修改 `craft-sim-kernel`，不用在 v1 与 v2 同步维护；
- 依赖图更清晰：`craft-core -> craft-sim-kernel -> {craft-sim, craft-sim-bevy}`，为后续把 v2 探针完全脱离 v1 `craft-sim` 世界实现、以及让纯 Rust 回放/平衡工具直接依赖 kernel 打好基础；
- 下一步：把 `SimSnapshot`/`SimEvent`/`ProjectileSnapshot`/`FirePatchSnapshot`/`SimConfig` 等契约抽为 `craft-sim-api`（或纳入 kernel 的 api 模块），移除 `craft-sim-bevy -> craft-sim` 临时依赖，然后继续 v1 字段级哈希对齐与全链路性能/批量 combat 优化。

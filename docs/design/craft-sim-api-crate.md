# 共享模拟 API 契约 crate：`craft-sim-api`

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 新增 crate：`crates/craft-sim-api`（177 行）
- 相关文档：[共享内核 craft-sim-kernel](shared-sim-kernel-crate.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)

## 1. 目标与内容

上一轮抽出 `craft-sim-kernel` 后，`craft-sim-bevy` 仍因 `SimSnapshot`/`SimEvent`/`ProjectileSnapshot`/`FirePatchSnapshot` 等契约类型依赖整个 v1 `craft-sim` 世界 crate。本轮把这些纯数据契约抽为 `craft-sim-api`：

- 依赖仅 `craft-core` + `craft-sim-kernel`（无 ECS/world/导航/体素/渲染/winit）；
- 内容：
  - `SimSnapshot`、`ProjectileSnapshot`、`FirePatchSnapshot`；
  - `SimEvent`（UnitDied/Impact/Explosion/FireIgnited/Shot）；
  - `SimConfig` 及 `Default`（tick_hz/gravity/separation/max_projectile_time/LOD/fire/parallel_workers）；
  - `TeamStats`、`SimSlotCounts`；
  - `UnitState`（Idle/Moving/Attacking/Routing/Dead + 稳定 tag）；
  - re-export `TeamId`/`UnitId`/`SquadId`（`craft_core`）。

## 2. 依赖图变化

之前：

```text
craft-sim-kernel -> craft-sim -> craft-sim-bevy -> craft-app
```

现在：

```text
craft-core -> craft-sim-kernel -> craft-sim-api -> craft-sim-bevy -> craft-app
craft-sim-kernel / craft-sim-api -> craft-sim -> craft-app
```

- `craft-sim` 依赖 `craft-sim-kernel` 与 `craft-sim-api`，继续通过 `pub use` 保持所有既有公开类型/API（`UnitKind`/`UnitDef`/`SimSnapshot`/`SimEvent`/`SimConfig`/`UnitState` 等）不变；`craft-app`/工具/回放无需改动；
- `craft-sim-bevy` 的 `Cargo.toml` **已移除 `craft-sim` 依赖**，只保留 `craft-sim-kernel` + `craft-sim-api`（以及纯 Rust 的 `craft-voxel`/`craft-spatial`/Bevy crates）；
- `cargo tree -p craft-sim-bevy --depth 2` 已确认不存在 `craft-sim` 依赖边。

## 3. 验证

- `cargo test -p craft-sim-api` / `craft-sim-kernel`：kernel 9 passed；
- `cargo test -p craft-sim`：31 + 80 passed；
- `cargo test -p craft-sim-bevy`：15 passed；
- `cargo check -p craft-app --all-targets`、clippy `-D warnings`（api/kernel/bevy）、`native-cap-table` check 通过；
- 哈希逐位不变：
  - prod-full 100k 200t `0x7ca590095584742c`（~10.0ms）；
  - off `0x04e7dffd1d5752b0`、acquire `0x652495e72cf1675b`、combat-prod `0x4d2662a77bb3ee77`、sep-prod `0xf7a7ca47c3b4e15d`。

## 4. 意义与下一步

- v2 探针现在与 v1 仿真世界实现彻底解耦：只依赖共享数据/内核/API 契约与纯 Rust 工具 crate，可独立演进和并行验证；
- 新兵种/数值/弹道/快照/事件契约均可通过共享 crate 单一来源演进；
- 下一步继续：批量 combat / 确定性事件队列优化、v1 字段级哈希对齐、GUI 300k 快照桥优化，以及最终 Go/No-Go 复评。

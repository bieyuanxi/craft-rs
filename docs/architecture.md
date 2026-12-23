# 模拟内核与共享契约边界

- 关联 issue：#89
- 状态：主线共享边界

## 1. 分层

Craft-rs 将“纯规则内核 / 公共快照契约 / 权威模拟 / 玩法规则 / 表现与工具”分层：

| Crate | 职责 | 允许依赖 | 禁止依赖 |
| --- | --- | --- | --- |
| `craft-core` | 数学类型（glam 重导出）、确定性 RNG、时间/地形查询接口 | glam | Bevy、渲染 |
| `craft-sim-kernel` | 兵种目录 `UNIT_DEFS`、`UnitKind`/属性/克制/动作参数、`effective_damage`、弹道求解与散布、共享常量 | `craft-core`、`serde` | Bevy、render、winit、wgpu、`craft-sim` |
| `craft-sim-api` | 表现/工具共享契约：`SimSnapshot`、`ProjectileSnapshot`、`FirePatchSnapshot`、`SimEvent`、`TerrainPatch`、`SimConfig`、`UnitState` 等 | `craft-core`、`craft-sim-kernel` | Bevy、render、winit、wgpu、`craft-sim` |
| `craft-sim` | 权威模拟世界（单位/小队/移动/战斗/弹丸/火场/分离/AI/快照生成） | 上述纯 crate、`craft-nav`、`craft-spatial`、`rayon` | Bevy、render |
| `craft-game` | 场景/回放/胜负/会话/地形同步规则 | `craft-sim`、`craft-voxel`、`craft-nav` | Bevy 渲染 |
| `craft-tools` | 无头 CLI 与回归台 | `craft-game`、`craft-sim` | Bevy |
| `craft-app` | Bevy GUI、渲染、投影与后台 worker | 全部 | — |

## 2. 规则

- 兵种数值、伤害/克制、弹道与共享常量只在 `craft-sim-kernel` 维护，`craft-sim` 通过 `pub use` 保持既有 API 兼容；
- 模拟与工具/表现之间的数据交换只依赖 `craft-sim-api`，避免表现层反向依赖模拟实现；
- `TerrainPatch` 是模拟/玩法与主线程渲染副本之间的唯一地形变更契约，主线程只按补丁应用方块移除；
- 共享 crate 不得引入 Bevy/渲染/winit/wgpu 依赖，以保证无头工具与纯算法可独立构建、复用与测试。

## 3. 验证

```bash
cargo test -p craft-sim-kernel -p craft-sim-api
cargo test -p craft-sim -p craft-game -p craft-tools
cargo tree -p craft-sim-kernel -p craft-sim-api -e normal --format '{p}' \
  | rg -i 'bevy|wgpu|winit|render'
```

最后一条应无匹配输出。当前拆分保持既有玩法语义、事件顺序与确定性哈希不变。

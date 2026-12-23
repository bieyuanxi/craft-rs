# v2 Clean-slate 接入生产 SepGrid 碰撞/动量/伤害内核验证

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-sim-bevy/src/native_sep_prod.rs`（生产 `craft-sim/src/separation.rs` 网格/邻格/配对/冲量/伤害算法移植）、`src/native.rs`（`--sep-prod on`、`NtMotion`、动量/前摇/碰撞 apply 适配）
- 关联文档：[生产 Combat 武器档案验证](v2-production-combat-validation.md)、[生产 AcquireGrid 验证](v2-production-acquire-validation.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB；release `lto="thin"` + `codegen-units=1`；200 tick、3 次中位
- 结论：**生产 SepGrid 网格/邻格遍历/配对质量加权位移/动量冲量/撞击伤害/击退积分/地形合法移动核心已接入 clean-slate v2（`--sep-prod on`）；Direct/Dataflow × single/multi executor × workers 哈希一致；真实 alpha 100k/300k 触发约 162 万/288 万次受影响单位事件，与 Acquire/Combat 组合模式（`--sep-prod on --combat-prod on`）亦跨模式哈希一致；但仍缺死亡移除/Squad 士气/技能与完整事件链，性能因当前逐 Entity 写回与向量收集高于生产 v1，需后续用 ECS 列切片/直写优化。**

> 这不是完整生产 Separation 等价：网格/邻格/配对物理/冲量/伤害公式来自生产内核；apply 目前写 `NtPose/NtMotion/NtHealth`，未移除 hp<=0 单位、未做 Squad 士气/事件、未做旋转大剑/骑射视角与生产 LOD；当前探针地图是平坦 NavGrid，地形高度/遮挡不参与。`--sep-prod off`（默认）旧哈希/旧简化内核保持不变。

## 1. 实现范围

1. **生产 SepGrid 内核移植（`native_sep_prod.rs`）**：
   - 保留生产 32m 附近自适应格尺寸、每格 `heads/next` 升序链式桶、`dense_cells`、`touched` 首次出现顺序、12 方向邻格（同格无序对 + 规范半平面 12 邻格）；
   - 保留 `SepUnitAccum`（disp/impulse/impact/damage）、`SepSparseAccum` 世代戳稀疏累积缓冲、`accumulate_separation_chunk`（单格快路径/内部格线性偏移/边界格慢路径）与 `accumulate_sep_pair` 全部质量加权位移/动量守恒/恢复系数/撞击伤害公式，直接复用 `craft_sim::{UnitKind, effective_damage}`；
   - 保留 `pair_push_dir`/`try_move_xz` 生产语义（平面巡逻网格可通行/邻格步进与滑步）。
2. **v2 ECS 数据/运动接入**：
   - 全单位新增 `NtMotion { momentum, knockback, impact_cooldown, stagger, charge }`（Table）；旧模式不写入且不进哈希，保证旧哈希不变；
   - `--sep-prod on` 时 movement（direct/contiguous/dataflow integration）按生产 MomentumStep 跟踪实际位移动量、衰减 stagger/impact_cooldown、can_charge 兵种积累/衰减 charge；
   - `separate_prod` 按 SimId 排序构建 `SepUnit` 快照、固定 4 逻辑分片用 `run_pool_scope`（private dedicated pool 或 ComputeTaskPool）执行生产 `accumulate_separation_chunk`，稀疏归约后按升序活跃位图 apply：动量/击退/冲量/失调/charge 消耗/地形合法位移/击退摩擦/健康伤害（hp clamp ≥0）；
   - 哈希在 `sep_prod` 下追加 `NtMotion` 字段与 `affected_events` 验证指标；
   - 与 `--acquire on` 的可选 `AcquireGrid`/`NtAttack` 独立，组合 `--sep-prod on --combat-prod on` 可用。

## 2. 确定性与事件

`cargo test -p craft-sim-bevy` **10 passed**（新增 `production_separation_matches_across_modes_and_workers`：70 tick 合成场景 Direct/Dataflow × single/multi × worker1/4 哈希与 affected events 一致且 >0）。真实 alpha 200 tick，4 模式哈希一致：

| 场景/模式 | state_hash | sep_prod_affected_events | combat_damage_events |
| --- | --- | ---: | ---: |
| alpha_100k `--sep-prod on` | `0xf7a7ca47c3b4e15d` | 1,625,470 | 0 |
| alpha_300k `--sep-prod on` | `0xc1f85ee2bd1f7292` | 2,882,307 | 0 |
| alpha_100k `--sep-prod on --combat-prod on` | `0x0a0ac51be309a7cd` | 1,625,470 | 28 |
| alpha_300k `--sep-prod on --combat-prod on` | `0x44def48a840d4812` | 2,882,307 | 91 |

旧模式（未启用 `--sep-prod`）哈希保持或仅由对应新功能自身决定；`--sep-prod` 不改变 `--acquire`/`--combat-prod`/off 的输入与调度语义。

## 3. 性能（200 tick，3 次中位，workers=4、Shared pool）

### 仅 `--sep-prod on`

| 场景/模式 | tick avg / p95 (ms) | ratio | movement | separation | snapshot |
| --- | --- | ---: | ---: | ---: | ---: |
| 100k Direct single | 3.227 / 3.583 | 1.00 | 0.350 | 1.965 | 0.568 |
| 100k Direct multi | **3.013 / 3.385** | 1.08 | 0.362 | 1.957 | 0.570 |
| 100k Dataflow single | 3.248 / 3.570 | 1.00 | 0.218 | 1.969 | 0.571 |
| 100k Dataflow multi | 3.064 / 3.408 | 1.11 | 0.371 | 1.967 | 0.564 |
| 300k Direct single | 11.860 / 12.926 | 1.00 | 1.016 | 7.754 | 1.751 |
| 300k Direct multi | **11.038 / 11.771** | 1.11 | 0.984 | 7.703 | 1.731 |
| 300k Dataflow single | 11.833 / 12.732 | 1.00 | 0.626 | 7.687 | 1.752 |
| 300k Dataflow multi | 11.044 / 11.752 | 1.15 | 1.174 | 7.687 | 1.730 |

### 组合 `--sep-prod on --combat-prod on`

| 场景/模式 | tick avg / p95 (ms) | ratio | acquire / aim / movement / separation / combat / snapshot |
| --- | --- | ---: | --- |
| 100k Direct single | 3.714 / 4.123 | 1.00 | 0.302 / 0.166 / 0.345 / 1.970 / 0.024 / 0.654 |
| 100k Direct multi | 3.493 / 3.904 | 1.06 | 0.305 / 0.167 / 0.338 / 1.968 / 0.023 / 0.656 |
| 100k Dataflow single | 3.699 / 4.093 | 1.00 | 0.300 / 0.165 / 0.215 / 1.946 / 0.023 / 0.653 |
| 100k Dataflow multi | **3.362 / 3.811** | 1.17 | 0.306 / 0.167 / 0.407 / 1.950 / 0.023 / 0.649 |
| 300k Direct single | 13.333 / 14.245 | 1.00 | 0.938 / 0.699 / 1.000 / 7.697 / 0.097 / 2.006 |
| 300k Direct multi | 12.525 / 13.457 | 1.09 | 0.959 / 0.705 / 0.984 / 7.674 / 0.097 / 2.018 |
| 300k Dataflow single | 13.417 / 14.410 | 1.00 | 0.941 / 0.694 / 0.622 / 7.734 / 0.094 / 2.027 |
| 300k Dataflow multi | **12.244 / 13.279** | 1.16 | 0.952 / 0.688 / 1.312 / 7.696 / 0.092 / 2.001 |

- 生产 SepGrid 物理内核使 separation 从旧简化 `1.33/3.93ms` 升至 `1.96/7.70ms`（100k/300k）：一部分是真实动量/冲量/伤害/活跃集合工作量（affected 1.6M/2.88M），很大部分来自当前探针 **按 Entity `get_mut` 随机 apply + 每 tick 构建/排序单位快照**；这是下一轮性能优化重点（稳定 SimId 列切片/压缩 apply）；
- 组合模式下 Dataflow multi 相对 Direct single 快 **9.5%（100k）/ 8.2%（300k）**、相对 Direct multi 快 **3.8%/2.2%**；system 级并行收益仍在；
- Workers=4 固定 4 逻辑分片（生产 4 分片语义），Dataflow/single/multi 哈希与 affected events 全一致。

## 4. 局限与下一步

- 未包含：hp<=0 死亡移除/单位槽位回收/事件队列、Squad 士气/小队级击退影响、旋转大剑/玫瑰重斩/弓骑切武器/冲锋压入完整联动、生产 movement steering/流场预取/阵型、Combat LOS/弹丸/Fire；当前 `--sep-prod` 只是网格/配对/冲量物理内核 + 基础 apply 适配；
- 下一步：
  1. 优化生产 separation 的 ECS apply/收集路径（保持 4 逻辑分片与生产浮点顺序，改为稳定 SimId 列切片/活跃集合批写，目标把 300k separation 从 7.7ms 压回生产量级）；
  2. 继续补齐死亡/事件/士气与 Combat Projectile/Fire；
  3. 最终接入真实 GUI v2 SimBackend 做同 GUI 对照。报告：`docs/design/v2-production-separation-validation.md`、验证报告 §3.11、RFC 已同步。

## 5. 复现

```bash
cargo build --release --offline -p craft-sim-bevy --bin craft-v2-native
target/release/craft-v2-native --scene scenes/alpha_100k.ron --ticks 200 \
  --workers 4 --executor multi --arch dataflow --kernels par --pool shared --sep-prod on
target/release/craft-v2-native --scene scenes/alpha_300k.ron --ticks 200 \
  --workers 4 --executor multi --arch dataflow --kernels par --pool shared \
  --sep-prod on --combat-prod on
cargo test --offline -p craft-sim-bevy   # 10 passed
```

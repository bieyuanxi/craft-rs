# v2 Clean-slate 接入生产 SepGrid 碰撞/动量/伤害内核验证

- 关联 issue：#71
- 分支：`v2/bevy-poc`
- 代码：`crates/craft-sim-bevy/src/native_sep_prod.rs`（生产 `craft-sim/src/separation.rs` 网格/邻格/配对/冲量/伤害算法移植）、`src/native.rs`（`--sep-prod on`、`NtMotion`、动量/前摇/碰撞 apply 适配）
- 关联文档：[生产 Combat 武器档案验证](v2-production-combat-validation.md)、[生产 AcquireGrid 验证](v2-production-acquire-validation.md)、[验证报告](bevy-v2-validation-report.md)、[RFC](bevy-v2.md)
- 环境：macOS / Apple M4（10 核 4P+6E）/ 16 GB；release `lto="thin"` + `codegen-units=1`；200 tick、3 次中位
- 结论：**生产 SepGrid 网格/邻格遍历/配对质量加权位移/动量冲量/撞击伤害/击退积分/地形合法移动核心已接入 clean-slate v2（`--sep-prod on`）；Direct/Dataflow × single/multi executor × workers 哈希一致；真实 alpha 100k/300k 触发约 162 万/288 万次受影响单位事件，与 Acquire/Combat 组合模式（`--sep-prod on --combat-prod on`）亦跨模式哈希一致；并完成 ECS 列切片收集 + 活跃集合 apply 优化，300k separation 从 7.75ms 降到 **5.85ms**（接近 v1 生产 5.64ms，tick 11.86→9.92ms）；但仍缺死亡移除/Squad 士气/技能与完整事件链。**

> 这不是完整生产 Separation 等价：网格/邻格/配对物理/冲量/伤害公式来自生产内核；apply 目前写 `NtPose/NtMotion/NtHealth`，未移除 hp<=0 单位、未做 Squad 士气/事件、未做旋转大剑/骑射视角与生产 LOD；当前探针地图是平坦 NavGrid，地形高度/遮挡不参与。`--sep-prod off`（默认）旧哈希/旧简化内核保持不变。

## 1. 实现范围

1. **生产 SepGrid 内核移植（`native_sep_prod.rs`）**：
   - 保留生产 32m 附近自适应格尺寸、每格 `heads/next` 升序链式桶、`dense_cells`、`touched` 首次出现顺序、12 方向邻格（同格无序对 + 规范半平面 12 邻格）；
   - 保留 `SepUnitAccum`（disp/impulse/impact/damage）、`SepSparseAccum` 世代戳稀疏累积缓冲、`accumulate_separation_chunk`（单格快路径/内部格线性偏移/边界格慢路径）与 `accumulate_sep_pair` 全部质量加权位移/动量守恒/恢复系数/撞击伤害公式，直接复用 `craft_sim::{UnitKind, effective_damage}`；
   - 保留 `pair_push_dir`/`try_move_xz` 生产语义（平面巡逻网格可通行/邻格步进与滑步）。
2. **v2 ECS 数据/运动接入**：
   - 全单位新增 `NtMotion { momentum, knockback, impact_cooldown, stagger, charge }`（Table）；旧模式不写入且不进哈希，保证旧哈希不变；
   - `--sep-prod on` 时 movement（direct/contiguous/dataflow integration）按生产 MomentumStep 跟踪实际位移动量、衰减 stagger/impact_cooldown、can_charge 兵种积累/衰减 charge；
   - `separate_prod` 用 `NtDenseIndex`（稳定 SimId 稠密索引，启动时一次性生成）直接填充 `SepUnit` 稠密槽位，避免每 tick 排序/收集临时向量；进一步用 `Query::contiguous_iter_mut()` 拿 Table 列切片顺序收集（`collect=0.66ms` @300k）；固定 4 逻辑分片用 `run_pool_scope` 执行生产 `accumulate_separation_chunk`，稀疏归约后按升序活跃位图只对活跃集合 `get_mut` apply：动量/击退/冲量/失调/charge 消耗/地形合法位移/击退摩擦/健康伤害（hp clamp ≥0）；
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

- 生产 SepGrid 物理内核使 separation 相比旧简化内核增加真实动量/冲量/伤害/活跃集合计算；经列切片收集与活跃集合 apply 优化后为 **1.49/5.85ms**（100k/300k），接近 v1 生产 `1.25/5.64ms`；
- 组合模式下 Dataflow multi 相对 Direct single 快 **9.5%（100k）/ 8.2%（300k）**、相对 Direct multi 快 **3.8%/2.2%**；system 级并行收益仍在；
- Workers=4 固定 4 逻辑分片（生产 4 分片语义），Dataflow/single/multi 哈希与 affected events 全一致。

### 3.1 优化后复测（ECS 列切片收集 + 活跃集合批写）

首版 `separate_prod` 为按 SimId 排序收集 + 全量 query 扫活跃位图，200 tick 测得 300k breakdown：collect 1.00ms、build 1.19ms、accumulate 3.76ms、merge 0.28ms、apply 1.25ms，总 separation ~7.5ms。优化为：

- 添加 `NtDenseIndex`（启动时与 `NtEntityIndex` 同步分配，所有单位一个稳定稠密槽位），收集改为 `Query::contiguous_iter_mut()` 的 Table 列切片直接写入 `scratch.units[dense_idx]`，彻底移除每 tick 排序与临时 Entity 元组；
- 累积后仍按固定分片顺序归约并构建活跃位图，但 apply 只遍历 `active_dense`（约 1.4 万/tick @300k）并 `get_mut` 写回；对几何/冲量/伤害/击退全部数值和顺序保持逐位一致（哈希/affected events 未变）；
- 优化后 300k breakdown：collect 0.66ms、build 1.18ms、accumulate 3.39ms、merge 0.26ms、apply 0.35ms，总 separation **5.85ms**（v1 生产 300k separation=5.64ms，差距 +3.7%）；100k separation **1.49ms**（v1 1.25ms，与 v1 工作量差异主要是完整碰撞活跃集合与 v2 收集）。

200 tick、3 次中位、workers=4、Shared pool 完整复测：

| 模式 | 场景/模式 | tick avg / p95 (ms) | ratio | movement | separation | snapshot |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| 仅 sep_prod | 100k Direct single | 2.757 / 3.115 | 1.00 | 0.353 | 1.494 | 0.584 |
| 仅 sep_prod | 100k Direct multi | **2.536 / 2.898** | 1.09 | 0.366 | 1.470 | 0.578 |
| 仅 sep_prod | 100k Dataflow single | 2.746 / 3.101 | 1.00 | 0.212 | 1.474 | 0.585 |
| 仅 sep_prod | 100k Dataflow multi | 2.643 / 2.975 | 1.13 | 0.365 | 1.507 | 0.596 |
| 仅 sep_prod | 300k Direct single | 9.916 / 10.600 | 1.00 | 1.006 | 5.849 | 1.779 |
| 仅 sep_prod | 300k Direct multi | **9.241 / 10.020** | 1.13 | 0.985 | 5.844 | 1.774 |
| 仅 sep_prod | 300k Dataflow single | 9.920 / 10.683 | 1.00 | 0.604 | 5.853 | 1.780 |
| 仅 sep_prod | 300k Dataflow multi | 9.265 / 10.040 | 1.17 | 1.172 | 5.871 | 1.773 |
| 全部 prod | 100k Direct single | 3.240 / 3.639 | 1.00 | 0.343 | 1.484 | 0.666 |
| 全部 prod | 100k Direct multi | 3.009 / 3.410 | 1.07 | 0.337 | 1.483 | 0.660 |
| 全部 prod | 100k Dataflow single | 3.263 / 3.680 | 1.00 | 0.217 | 1.487 | 0.661 |
| 全部 prod | 100k Dataflow multi | **2.909 / 3.346** | 1.19 | 0.418 | 1.482 | 0.662 |
| 全部 prod | 300k Direct single | 11.697 / 12.637 | 1.00 | 1.001 | 5.873 | 2.043 |
| 全部 prod | 300k Direct multi | 10.871 / 11.850 | 1.10 | 0.997 | 5.903 | 2.048 |
| 全部 prod | 300k Dataflow single | 11.757 / 12.765 | 1.00 | 0.613 | 5.908 | 2.049 |
| 全部 prod | 300k Dataflow multi | **10.582 / 11.706** | 1.20 | 1.406 | 5.921 | 2.048 |

相对优化前：仅 sep_prod 100k/300k Direct single tick -14.6%/-16.4%、separation -24.0%/-24.6%；全部 prod 100k/300k Direct single tick -12.8%/-12.3%。全部 prod 下 Dataflow multi 相对 Direct single 仍快 **10.2%（100k）/ 9.5%（300k）**，所有模式哈希与 SEP affected events（1,625,470 / 2,882,307）逐位一致。`NtDenseIndex` 为所有单位常驻 Table 列，移动/分离查询已显式包含该列；旧 `--sep-prod off` 路径哈希核对不变（off `0x04e7dffd1d5752b0`、acquire `0x652495e72cf1675b`、combat-prod `0x4d2662a77bb3ee77`）。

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

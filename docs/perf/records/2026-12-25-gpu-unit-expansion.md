# GPU Compute 部件展开与单位姿态计算原型（PR #117）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-gpu-unit-expansion` |
| 类型 | 性能优化 |
| 日期 | 2026-12-25 |
| 关联 | PR #117 / 分支 `perf/gpu-unit-expansion` / commit `9eb9995` / 基线 `main@1210dda` |
| 平台 | macOS 27.0.1（Build 26A434）/ Apple M4（10 核，4P+6E）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 复测待 PR 评论补充 |
| 基线 | `main@1210dda` 旧 `CRAFT_RENDER=gpu` 实例化路径；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[GUI 快照投影优化（PR #114）](2026-12-24-gui-projection-streaming.md) |
| 结论 | 原型路径（`CRAFT_RENDER=compute`）将 CPU 逐部件展开/上传改为 GPU Compute 展开：macOS 无垂直同步 A/B `pack_ms` 中位 100k 近景 **-49.7%**、100k 默认 **-36.9%**、300k 近景 **-33.1%**，FPS 100k 近景 **+4.3%**、300k 近景 **+10.4%**（100k 默认 GPU 绘制上限持平）；GPU 输出与 CPU 打包逐实例误差 `<2e-4`，截图与旧路径一致，四档 `state_hash` 不变；Windows 待验证 |

## 背景与发现

前一阶段 PR #114 优化了快照投影，PR #116 优化了 CPU 实例打包的线程池/复用/快路径，但旧路径仍存在结构性瓶颈：

- 100k 近景约 23 万部件盒实例，CPU 每帧按单位拆部件、逐部件计算姿态/动画并写 ~15MB 实例缓冲；
- CPU 打包随部件数线性增长，近景 `pack_ms` Windows 旧路径可达 8～12ms，且与模拟 worker 争抢 CPU；
- GPU 顶点/计算能力未被用于实例展开与动画计算；PR #116 虽降低了 CPU 打包成本，但仍未改变“CPU 逐部件展开”这一架构。

## 改动

- **新增 GPU Compute 展开路径**（`crates/craft-app/src/render/unit_expand.wesl`、`crates/craft-app/src/render/instancing/expand.rs`）：
  - CPU 只做可见性剔除/LOD 分级，并输出 80B/单位的紧凑 `GpuUnit` 状态（原始插值字段 + 动画参数）；
  - 静态模型部件模板、LOD 模板范围表、队伍调色板、兵种武器动作参数（duration/envelope/body_lunge/body_lean）启动时上传一次；
  - Compute shader 在 GPU 上完成单位姿态（位置/朝向插值、步态/冲锋/攻击包络、瞄准、旋转大剑、武器切换）与部件展开；所有兵种（9 类）的部件变换与 CPU 路径同源移植；
  - CPU 在打包时按可见单位顺序预分配输出实例槽位（`unit_parts` 精确计数），GPU 不使用原子追加，输出顺序确定；间接绘制参数由 CPU 计算 `extra_count + unit_parts`；
  - 非单位实例（投射物/阵亡/爆炸）仍由 CPU 打包并写入输出缓冲头部，GPU 展开的单位实例紧随其后；主通道沿用现有 `instanced_units.wesl` 着色器 + `draw_indirect`；
- **后端选择与回退**：
  - `CRAFT_RENDER=compute` 启用新路径；默认仍为旧 `GpuInstanced`，`CRAFT_RENDER=cpu` 保持 CPU 逐实体回退；
  - 旧路径 `prepare_instanced`/`draw_instanced_units` 在 compute 模式下跳过；动画回归台在 compute 模式下将单模型作为 CPU 额外实例经新管线绘制；
  - `CRAFT_NO_VSYNC=1` 新增用于无垂直同步 GUI 性能对比（`AutoNoVsync`）；
- **GPU/CPU 一致性回归测试**：
  - `render::instancing::expand::tests::gpu_compute_matches_cpu_packed_units`：创建真实 wgpu compute pipeline，覆盖 9 兵种 × Idle/Moving/Attacking/Routing、冲锋/瞄准/旋转大剑/武器切换，以及无相机 LOD0 与混合 LOD 相机，逐实例对比 CPU `pack_scene_into_lod` 输出（位置/四元数/颜色/尺寸误差 <2e-4），无 GPU adapter 环境自动跳过；
- 不改变模拟逻辑、快照契约、LOD 规则、渲染输出语义与 `state_hash`。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；
- A/B：同一 `release craft-app` 二进制，通过 `CRAFT_RENDER=gpu`（旧路径）与 `CRAFT_RENDER=compute`（新路径）切换；`CRAFT_NO_VSYNC=1` 无垂直同步；同机交替运行 9 秒/次，丢弃首条启动瞬态 `[perf]` 采样，取稳态中位数；100k 近景/default 各 2 轮、300k 近景 2 轮（每侧 5～6 条稳态样本）；期间有系统后台负载，原始值见 JSON；
- 官方烟测命令：

```bash
cargo build --release --offline --bin craft-app
cargo test --offline --workspace

CRAFT_RENDER=compute SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 TICKS=200 GUI_FRAMES=360 \
  OUT_DIR=target/perf-bench/gpu-expand-smoke bash scripts/perf_bench.sh
```

- 截图对比：同脚本分别以 `CRAFT_RENDER=gpu`/`compute` 生成 1440×900 截图，默认与近景画面范围/地形/单位/HUD 一致；像素平均绝对差异（0..255）默认约 `0.08`/近景约 `0.33`（主要来自运行时机/动画相位差异，无缺件/错位/花屏）。

## 结果

### 无垂直同步 GUI A/B（macOS M4，`CRAFT_RENDER=gpu` vs `compute`）

| 场景 | 指标 | 旧 GPU 实例路径 | `CRAFT_RENDER=compute` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 100k 固定近景 | `pack_ms` 中位（原始样本） | 1.59 ms（[1.56,1.59,2.25,1.43,2.56]） | **0.80 ms（[0.81,0.77,0.79,1.64,0.97,0.70]）** | **-49.7%** |
| 100k 固定近景 | fps 中位（原始样本） | 152.9（[152.2,153.4,152.9,148.9,153.7]） | **159.4（[158.3,159.4,159.4,158.2,161.7,159.4]）** | **+4.3%** |
| 100k 固定近景 | `sim_ms` 中位 | 5.95 ms | 5.75 ms | 基本持平 |
| 100k 默认远景 | `pack_ms` 中位 | 2.165 ms | **1.365 ms** | **-36.9%** |
| 100k 默认远景 | fps 中位 | 197.6 | 197.2 | -0.2%（GPU 绘制上限附近，噪声内） |
| 100k 默认远景 | `sim_ms` 中位 | 6.31 ms | 6.80 ms | 噪声波动 |
| 300k 固定近景 | `pack_ms` 中位 | 3.085 ms | **2.065 ms** | **-33.1%** |
| 300k 固定近景 | fps 中位 | 136.9 | **151.2** | **+10.4%** |
| 300k 固定近景 | `sim_ms` 中位 | 17.0 ms | 18.57 ms | 噪声波动 |

- 实例数/LOD 分布保持同口径（100k 近景约 231,9xx、默认 107,314、300k 近景约 235,1xx），确认是 CPU 打包成本下降而非减少绘制内容；
- 本机 M4 上 100k 默认已接近 GPU 绘制上限，CPU 打包节省未转化为 FPS；300k 仍受模拟/打包 CPU 争抢，FPS 提升 10.4%；Windows 上旧路径 `pack_ms` 与 CPU 争抢更重，预计收益更明显（待复测）；
- 官方烟测 `CRAFT_RENDER=compute`：`passed=true`、`failures=[]`；四档 headless avg 10k `0.60ms`、100k `2.48ms`、300k `7.77ms`、500k `13.35ms`，四档 `VERIFY_HASH` 通过；GUI 默认 `fps=60 sim_ms=5.02 pack_ms=1.23`、近景 `fps=60 sim_ms=5.40 pack_ms=0.95`（60Hz 垂直同步下）；
- 机器可读原始样本/截图说明：[JSON 快照](../baselines/2026-12-25-gpu-unit-expansion.json)。

## 对比与结论

- 原型验证了“CPU 只做单位级可见性/LOD + 紧凑状态上传，GPU Compute 完成姿态/部件展开”的方向：
  - CPU 每帧实例处理量从约 23 万部件降到约 6 万可见单位；`pack_ms` 降低 33%～50%；
  - GPU 输出与 CPU 打包逐实例数值一致，截图与旧路径一致，验证动画/模板/颜色/朝向/LOD 可用；
- 与 PR #116 的关系：PR #116 优化旧 CPU 打包路径，仍保留为默认/回退路径；本 PR 是 GPU 化第一里程碑，当前通过 `CRAFT_RENDER=compute` opt-in，待 Windows 侧验证 GPU Compute 性能/兼容性后再决定是否设为默认；
- 后续方向：把可见性/LOD 选择与投射物/阵亡/爆炸也移入 GPU、持久缓冲/间接批次优化、以及基于 GPU 展开的高精度模型/合并网格。

## 确定性与注意事项

- 四档 200 tick `state_hash` 与基线一致（`CRAFT_RENDER=compute` 烟测 `VERIFY_HASH` 通过）：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- `cargo test --offline --workspace` 通过；新增 GPU parity 测试在无可用 adapter 环境会跳过；
- `cargo clippy --offline -p craft-app --all-targets` 无新增告警（既有告警仍在）；`python3 scripts/perf_records.py check` 与 `git diff --check` 通过；
- GPU compute 路径当前为实验性开关，Windows 上需重点验证 Vulkan/DX12 shader 编译与运行、截图一致性、`pack_ms`/FPS/战斗期 `sim_ms` 与旧路径对比；跨平台绝对数值不可直接比较。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [GUI 快照投影流式化（PR #114）](2026-12-24-gui-projection-streaming.md)
- [GUI 实例打包常驻线程池与渲染帧开销优化（PR #116）](2026-12-24-gui-render-pack.md)

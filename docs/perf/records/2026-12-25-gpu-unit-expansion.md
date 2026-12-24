# GPU Compute 部件展开与单位姿态计算原型（PR #117）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-gpu-unit-expansion` |
| 类型 | 性能优化 |
| 日期 | 2026-12-25 |
| 关联 | PR #117 / 分支 `perf/gpu-unit-expansion` / 代码 `9eb9995`、DX12 修复 `9f13a7a` / Windows 复测 `75b89b8`、`bc9be1a` / 基线 `main@1210dda` |
| 平台 | macOS 27.0.1（Build 26A434）/ Apple M4（10 核，4P+6E）/ 16 GB / release；Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42 / DX12 32.0.16.1742）/ release（均为 `lto="thin"` + `codegen-units=1`） |
| 基线 | `main@1210dda` 旧 `CRAFT_RENDER=gpu` 实例化路径；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[GUI 快照投影优化（PR #114）](2026-12-24-gui-projection-streaming.md) |
| 结论 | 原型路径（`CRAFT_RENDER=compute`）：macOS `pack_ms` 中位 **-49.7% / -36.9% / -33.1%**，FPS +4.3% / -0.2% / +10.4%；Windows Vulkan 两轮复测：首轮 `pack_ms` 中位 **-54.6% / -27.8% / -53.5%**、FPS **+69.7% / +33.0% / +55.9%**；次轮（含 `9f13a7a`）`pack_ms` **-54.4% / -42.0% / -48.3%**、FPS **+70.0% / +30.9% / +53.0%**，截图/哈希/测试通过；DX12 下 compute 仍静默丢失 3D 世界（parity 测试在 DX12 可通过，应用集成路径问题），按要求暂缓处理，默认保持旧路径 |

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

## Windows 复测（PR #117 评论，`75b89b8` / 代码 `9eb9995`）

- 环境：Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42，DX12 32.0.16.1742，默认 Vulkan）；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；基线 `main@1210dda`；
- 基础检查：
  - `cargo check --offline --workspace --all-targets` 通过；
  - `cargo test --offline --workspace`：**291 passed / 0 failed / 1 ignored doc-test**；`gpu_compute_matches_cpu_packed_units` 在真实 GPU 上运行通过（未跳过）；
  - `cargo clippy --offline -p craft-sim -p craft-app --all-targets` exit 0（无新增告警）；
  - `python scripts/perf_records.py check`：PASS；官方 `scripts/perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash`（`CRAFT_RENDER=compute`，含 GUI 截图）：**PASS**（`passed=true`、`failures=[]`）；
  - smoke headless 10k/100k/300k/500k avg `1.84 / 7.82 / 25.58 / 43.64 ms`，四档 `-VerifyHash` 通过；GUI default `fps=92.7 sim_ms=20.54 pack_ms=4.05 inst=101,059`、closeup `fps=96.9 sim_ms=11.54 pack_ms=1.69 inst=234,895`。
- Vulkan 无垂直同步 GUI A/B（9s/次、丢弃首条瞬态、同机交替 5 轮；100k 每侧 n=10、300k 每侧 n=5）：

| 场景 | `pack_ms` 中位（IQR）旧 GPU→compute | 均值变化 | FPS 中位 旧→compute | `sim_ms` 中位 旧→compute | 实例数中位 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 5.24（5.17～5.53）→ **3.79（2.92～4.13）ms，-27.8%** | -32.1% | 110.2 → **146.4（+33.0%）** | 13.68 → 17.31 ms（+26.6%，预算内） | 104,875 → 104,856 |
| 100k 固定近景 | 7.22（6.85～7.45）→ **3.28（2.92～3.83）ms，-54.6%** | -54.8% | 90.5 → **153.6（+69.7%）** | 15.86 → 16.18 ms（+2.0%） | 233,488 → 233,574 |
| 300k 固定近景 | 11.22（10.71～11.52）→ **5.22（5.18～5.40）ms，-53.5%** | -53.2% | 47.2 → **73.6（+55.9%）** | 40.55 → 39.06 ms（-3.7%） | 238,062 → 238,120 |

- 5/5 轮配对均为 compute `pack_ms` 更低、FPS 更高；LOD/实例数基本一致；战斗期/高负载下 100k 近景 FPS 90→150+（最高160.4）、300k 47→66～75；100k 默认 `sim_ms` +26.6%（5/5 轮一致，仍在31.25ms预算内）推测为更高帧率/GPU提交与 worker 竞争，需持续观察；
- Vulkan 截图：`100k 默认/近景`、`300k 近景`、`fire_pot_demo`、`horse_archer_demo`、`rose_knight_spin_demo`、`alpha_100k_all_kinds` 全部地形/单位/投射物/HUD 正常，与旧路径画面一致，无 ERROR/WARN/panic/Validation；
- Windows 四档 `state_hash` 与基线一致（10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`）；workers 1/4/8、额外场景哈希全部通过。

### DX12 阻塞与修复（`9f13a7a` 待复测）

- DX12 下旧 `CRAFT_RENDER=gpu` 路径单位/HUD 可见但地形缺失（issue #115 已知问题）；
- `CRAFT_RENDER=compute` 在 DX12 可启动、无 validation/shader/driver 错误，但 **3D 世界完全未渲染（仅 HUD，纯天空蓝背景）**，100k 默认/近景 / 多种 `WGPU_DX12_*` 选项/无垂直同步均复现（截图约289KB，Vulkan 6.7～9.1MB）；
- 后续提交 `9f13a7a`：
  - 移除不再需要的间接绘制（CPU 已精确知道总实例数），改回与旧路径一致的 `draw(0..36, 0..draw_count)`；
  - 将 GPU compute dispatch 与主渲染 draw 放入同一 `RenderContext` 命令编码器/系统（每帧一次），避免跨命令缓冲区 storage buffer 写后读同步（DX12 UAV barrier 更敏感）；
  - 仍需 Windows 侧以 `9f13a7a` 复测 DX12 画面与 Vulkan A/B，未复测前 compute 仅作为 Vulkan opt-in，默认保持旧路径。

## Windows 复测 2（PR #117 评论，head `bc9be1a` / 含修复 `9f13a7a`）

- 环境同前（Windows 10 19045 / Ryzen 7 6800H / RTX 3060 Laptop / Vulkan 617.42 / DX12 32.0.16.1742）；使用当前分支头 `bc9be1a` 重新构建 release `craft-app`（SHA256 `06E21124D181F13345831F7DE026AAEDA9302C1178E430E23C511C11A8DCFC60`）；
- 基础检查：`cargo check --offline --workspace --all-targets` 通过；`cargo test --offline --workspace` **291 passed / 0 failed / 1 ignored**，GPU parity 测试通过；强制 `WGPU_BACKEND=vulkan` / `WGPU_BACKEND=dx12` 重跑该 parity 测试均 **1 passed**（DX12 下 compute shader/输出缓冲本身可执行且数值正确）；clippy exit 0；`perf_records.py check` PASS；官方 `perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash`（`CRAFT_RENDER=compute`）PASS（GUI default `fps=91.2 sim=17.22 pack=1.98`、closeup `fps=92.8 sim=13.84 pack=1.61`）。
- Vulkan 无垂直同步 A/B（`CRAFT_NO_VSYNC=1`、9s/次、丢弃首条瞬态、交替 5 轮；100k 每侧 n=10、300k 每侧 n=5）：

| 场景 | `pack_ms` 中位（IQR）旧 GPU→compute | 均值变化 | FPS 中位 旧→compute | `sim_ms` 中位 旧→compute | 实例数中位 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 6.19（5.70～6.52）→ **3.59（3.40～3.66）ms，-42.0%** | -42.2% | 101.6 → **132.9（+30.9%）** | 14.72 → 18.12 ms（+23.1%，预算内） | 104,875 → 104,856 |
| 100k 固定近景 | 7.79（7.63～8.10）→ **3.55（2.91～4.04）ms，-54.4%** | -55.6% | 83.2 → **141.4（+70.0%）** | 17.07 → 18.15 ms（+6.3%） | 233,574 → 233,574 |
| 300k 固定近景 | 10.54（10.41～11.55）→ **5.45（4.94～6.18）ms，-48.3%** | -50.1% | 43.0 → **65.8（+53.0%）** | 44.52 → 42.69 ms（-4.1%） | 238,106 → 238,103 |

- 5/5 轮配对均为 compute `pack_ms` 更低、FPS 更高；LOD/实例数一致；与首轮（`75b89b8`：pack -27.8%/-54.6%/-53.5%，fps +33.0%/+69.7%/+55.9%）同量级（本轮两侧绝对帧率整体低约8%～10%，环境波动）；
- `sim_ms` 100k 默认 +23.1%（18.12ms，仍在31.25ms预算内）、100k 近景 +6.3%、300k -4.1%，与首轮观察一致；
- Vulkan 截图复查正常（100k 默认/近景、300k 近景地形/单位/HUD完整，与旧路径一致），A/B 日志无 `ERROR/WARN/panic/Validation`。
- **DX12 复测**：`9f13a7a`（移除间接绘制 + 同编码器提交）修复**未生效**；`WGPU_BACKEND=dx12 CRAFT_RENDER=compute` 仍仅 HUD、3D 全缺失（截图约290KB；frame 720/1440、FXC 等仍失败）；同二进制 DX12 旧路径可绘制单位/HUD但地形缺失（#115 既有问题）。由于 parity 测试在 DX12 可运行且结果正确，问题定位在应用内 compute 输出→窗口 render pass 的 DX12 集成路径（render pipeline/bind group 读取、UAV→Vertex 同步或 pass 提交顺序），而非 compute shader 本身；按要求 DX12 暂缓，compute 在 Windows 上仅作为 Vulkan opt-in，默认保持旧 GPU 路径，不将 compute 设为默认。

## 确定性与注意事项

- 四档 200 tick `state_hash` 与基线一致（`CRAFT_RENDER=compute` 烟测 `VERIFY_HASH` 通过）：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- `cargo test --offline --workspace` 通过；新增 GPU parity 测试在无可用 adapter 环境会跳过；
- `cargo clippy --offline -p craft-app --all-targets` 无新增告警（既有告警仍在）；`python3 scripts/perf_records.py check` 与 `git diff --check` 通过；
- GPU compute 路径当前为实验性开关；Windows Vulkan 两轮复测已验证通过，DX12 存在静默丢失 3D 世界问题（`9f13a7a` 修复未生效，暂缓排查），默认保持旧 GPU 路径；跨平台绝对数值不可直接比较。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [GUI 快照投影流式化（PR #114）](2026-12-24-gui-projection-streaming.md)
- PR #116（`perf/gui-render-pack`，未合入）：旧 CPU 实例打包路径优化，记录位于该分支。

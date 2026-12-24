# GPU Compute 路径细粒度剖析与基准（#119 / PR #124）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-gpu-compute-profile` |
| 类型 | `性能优化` / `功能开销说明` |
| 日期 | `2026-12-25` |
| 关联 | #119 / PR #124 / commit `116e607`（代码 `638b962` + `gpu_ts` 跨周期保留修复）；基线 `main@3f27459` |
| 平台 | macOS 27.0.1 / Apple M4（10 核）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8C16T）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42，默认 Vulkan）/ rustc 1.100.1 / release 同配置 |
| 基线 | GPU Compute 默认路径（#118 合入后的 `main@3f27459`） |
| 结论 | 剖析开关默认关闭、不改变 `[perf]`/模拟语义；macOS 与 Windows Vulkan 完整矩阵显示主瓶颈在 CPU 主世界打包（300k/500k 以 `fire_ms` 最大，100k 以 `vis/lod/encode` 为主），RenderWorld prepare 约 0.5～1.0ms/帧，GPU compute 仅 0.02～0.36ms/次采样，draw 0.07～2.0ms/次采样；据此将 #121 火场元数据、#122 LOD/记录打包、#120 缓冲准备列为优先，#123 暂缓 |

## 背景与改动

关闭 #118 后 GPU Compute 成为默认路径，但原 `[perf]` 的 `pack_ms` 只覆盖主世界 `pack_gpu_units_into` 与 extras 打包，无法定位新瓶颈：

- 新增 `crates/craft-app/src/render/profile.rs`：`CRAFT_PROFILE=1` 时主世界每 2 秒输出独立一行 `[profile]`，默认关闭，不改变 `[perf]` 格式/脚本解析；
- 主世界拆分：`vis_ms`（Dead/视锥剔除）、`lod_ms`（LOD 配额选择与 part offset）、`encode_ms`（80B `GpuUnit` 记录编码）、`extras_ms`、`fire_ms`；
- RenderWorld `prepare_gpu_expand` 拆分：`prepare_ms`、`upload_kb`、`writes`、`vec_allocs`、`buf_rebuilds`、`bg_rebuilds`；
- GPU：支持 `wgpu::Features::TIMESTAMP_QUERY` 时使用 timestamp（compute pass 0/1、unit render pass 2/3，`CRAFT_PROFILE_GPU_STRIDE` 默认 60 帧采样一次避免每帧阻塞）；不支持时提供明确标注的 `CRAFT_PROFILE_ABLATE=compute|draw|units` 对照消融；
- `docs/performance.md` 记录 env/字段说明；README 增加环境变量表；无模拟/渲染行为改动（仅观测）。

## 测量环境与命令

```bash
# 构建（release）
cargo build --release --offline --bin craft-app --bin craft-tools

# macOS/Windows GUI 矩阵（每轮 7s macOS / 13s Windows，3 轮，丢弃每轮首条启动瞬态；Windows 另测垂直同步 ~64Hz）
CRAFT_PROFILE=1 CRAFT_PERF_LOG=1 CRAFT_PROFILE_GPU_STRIDE=10 CRAFT_NO_VSYNC=1 \
  target/release/craft-app --scene scenes/alpha_100k.ron
CRAFT_PROFILE=1 CRAFT_PERF_LOG=1 CRAFT_PROFILE_GPU_STRIDE=10 CRAFT_NO_VSYNC=1 \
  CRAFT_CAM_FOCUS_X=256 CRAFT_CAM_FOCUS_Z=110 CRAFT_CAM_YAW=3.14159265 \
  CRAFT_CAM_PITCH=0.45 CRAFT_CAM_DIST=70 \
  target/release/craft-app --scene scenes/alpha_100k.ron
# 300k/500k 固定近景、demo 场景、垂直同步组、workers 1/4/8 见 JSON 快照与原始日志路径

# 校验
cargo test --offline --workspace
cargo check --offline --workspace --all-targets
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check
```

- 原始数据：macOS `target/perf-bench/profile-matrix/summary.json` 与 `logs/`；Windows `target/perf-bench/pr124b-verify/matrix-summary.json` 与 `matrix/*.log`（报告见 #119 评论，汇总入 JSON 快照）。
- 所有矩阵日志无 `ERROR/WARN/panic/Validation`；GPU timestamp 在 Windows 93/93 稳态样本可用（macOS 同样 `gpu_ts=1`）。

## 结果

### 无垂直同步 GUI（中位数；GPU 为每次 timestamp 采样均值，非每帧均值）

| 场景 | 平台 | fps | pack_ms | vis_ms | lod_ms | encode_ms | fire_ms | prepare_ms | upload_kb | writes | vec_allocs | gpu_compute_ms | gpu_draw_ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100k 默认远景 | macOS | 196.7 | 1.215 | 0.301 | 0.343 | 0.657 | 0.262 | 1.044 | 6021 | 3.48 | 2 | 0.188 | 0.094 |
| 100k 固定近景 | macOS | 156.8 | 1.100 | 0.275 | 0.270 | 0.565 | 0.267 | 0.826 | 4901 | 3.49 | 2 | 0.316 | 0.682 |
| 300k 固定近景 | macOS | 155.8 | 2.465 | 0.944 | 0.290 | 0.989 | 1.072 | 0.849 | 4126 | 4.00 | 2 | 0.322 | 0.838 |
| 500k 固定近景 | macOS | 156.0 | 2.055 | 1.276 | 0.134 | 1.041 | 1.883 | 0.491 | 2305 | 4.00 | 2 | 0.128 | 0.285 |
| 100k 默认远景 | Windows | 174.4 | 2.84 | 0.931 | 0.974 | 1.329 | 0.467 | 0.818 | 6153 | 3.49 | 2 | 0.044 | 0.865 |
| 100k 固定近景 | Windows | 189.9 | 2.34 | 0.738 | 0.710 | 1.219 | 0.649 | 0.579 | 4916 | 3.49 | 2 | 0.082 | 1.631 |
| 300k 固定近景 | Windows | 109.5 | 4.28 | 1.921 | 0.783 | 1.717 | 2.108 | 0.606 | 5269 | 4.00 | 2 | 0.099 | 1.692 |
| 500k 固定近景 | Windows | 65.3 | 5.90 | 2.779 | 0.759 | 2.466 | 4.158 | 0.597 | 5372 | 4.00 | 2 | 0.083 | 1.681 |

- Windows `extras_ms` 仅 0.009～0.085ms；demo 场景（火油/骑射/旋转大剑）主世界 CPU 与 GPU 成本均 <0.1ms。
- macOS 垂直同步 60Hz 两组：`pack_ms` 1.755/1.495、`prepare_ms` 0.694/0.568；Windows 垂直同步约 64.3Hz：`pack_ms` 2.35/1.68、`prepare_ms` 0.683/0.561。
- 两平台稳态 `buf_rebuilds=0`、`bg_rebuilds=0`（仅启动首帧各 2 次）；每帧 `vec_allocs=2`（params Vec + seen Vec）。
- workers（macOS headless 200 tick）：100k w1/w4/w8 `tick_ms.avg` 4.996/2.706/2.434，300k 14.702/7.662/7.324；Windows GUI 100k 无同步 `sim_ms` w1 23.25/23.62、w4 13.79/13.47、w8 12.03/12.70；300k/500k `sim_ms` 中位 36.24/56.72ms，均超 32Hz 预算（独立模拟侧瓶颈）。

### 瓶颈结论与后续优先级

1. **CPU 主世界打包是最大开销**：100k 约 2～3.8ms/帧；300k `fire_ms` 2.11ms（fire+scan 占主世界约 32%）、500k 4.16ms（41%），`vis_ms` 1.92/2.78ms、`encode_ms` 1.72/2.47ms、`lod_ms` 0.71～0.97ms。→ #121（火场元数据扫描/展开）与 #122（LOD/记录打包）优先；`extras_ms` 很小（<0.1ms），GPU 展开 extras 暂不划算。
2. **RenderWorld prepare/上传固定成本** 0.58～0.82ms/帧，4.9～6.3MB/帧、3～4 次写调用、2 次 Vec 分配。→ #120 持久化/双槽化与缓存去重。
3. **GPU compute 非瓶颈**（0.02～0.11ms/采样）；draw 0.86～2.0ms/采样（100k 近景约占帧 31%），但低于 CPU pack。→ #123 暂缓，等 CPU 主线程降下来后再评估 draw/合并网格/impostor。
4. 300k/500k `sim_ms` 超预算，属于 worker 模拟侧独立瓶颈，不在本 issue 的渲染剖析范围。
5. 消融 `CRAFT_PROFILE_ABLATE=units` 冒烟验证正常运行并标注 `ablate=units`；本矩阵 timestamp 可用，未将消融值混入正常帧。

## 确定性与注意事项

- 四个规模与额外场景 `state_hash` 不变：Windows 10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`；macOS 200 tick 100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`；workers 1/4/8 与重复运行一致（跨平台 hash 不可直接比较）。
- macOS 矩阵运行期间有环境负载波动（本记录为方向性基线）；Windows 矩阵为显式 `WGPU_BACKEND=vulkan`、无 `CRAFT_RENDER` 默认路径，垂直同步上限约 64.3Hz 而非 60Hz。
- GPU timestamp 采样默认每 60 帧一次以免每帧阻塞；矩阵为增加样本使用 `CRAFT_PROFILE_GPU_STRIDE=10`，数值为采样帧的 GPU pass 时间，不是整帧 GPU 时间。
- `gpu_ts` 能力标记在 `116e607` 修复为跨日志周期保留；`638b962` 首轮发现后续 `gpu_ts` 变为 0 但 `gpu_n>0` 仍有效，Windows 已在 `116e607` 复测通过。
- 本功能仅观测，不改变模拟/`state_hash`；默认关闭时无额外 `[profile]` 输出。

## 相关记录

- [GPU Compute 部件展开原型（#117 / PR #117）](2026-12-25-gpu-unit-expansion.md)
- [JSON 快照](../baselines/2026-12-25-gpu-compute-profile.json)

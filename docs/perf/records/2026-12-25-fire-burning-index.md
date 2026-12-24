# 灼烧单位索引预过滤与火场元数据打包优化（#121 / PR #126）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-fire-burning-index` |
| 类型 | `性能优化` / `功能开销说明` |
| 日期 | `2026-12-25` |
| 关联 | #121 / PR #126 / commit `ee5cbc7`（基于 #120 `a0f33a6`）；基线 #119 报告（`main@83889f5` / `116e607`） |
| 平台 | macOS 27.0.1 / Apple M4（10 核）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8C16T）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42）/ rustc 1.100.1 / release 同配置 |
| 基线 | #119 GPU Compute 剖析默认路径；同机 A/B 基线为 #120 `a0f33a6` |
| 结论 | `fire_ms` 在 Windows 四个场景 0.467/0.649/2.108/4.158ms → **0.000～0.001ms**（macOS 100k/300k/500k 亦降至 0），同机 A/B 300k/500k FPS +18.4%/+31.2%（帧时间 -15.5%/-23.7%），截图/哈希/测试通过；`extras_ms` 仅 0.009～0.085ms，GPU 展开 extras 暂缓；需注意高帧率下并发导致的 `pack_ms` 单帧墙钟上升（代码路径未改） |

## 背景与改动

#119 实测 Windows `extras_ms` 仅 0.009～0.085ms/帧，暂不把投射物/阵亡/爆炸搬 GPU；但 `fire_ms` 在 300k/500k 达 2.108/4.158ms/帧，是主世界最大单项。根因是 `pack_fire_fx` 每渲染帧扫描全部 `GameState.units` 过滤 `burn_ratio > 0`（500k 即使几乎无灼烧单位也线性扫描）；火场卡片/像素展开本身已在 `fire_fx.wesl` GPU 端完成。

本次：

- `GameState` 新增 `burning_units: Vec<UnitSnapshot>`，仅在应用新模拟快照（每 tick）时预过滤 `burn_ratio > 0`，保持 UnitId 升序并沿用 `MAX_BURN_SPRITES=4096` 上限；复用容量；
- `pack_instances` 向 `pack_fire_fx` 传入 `game.burning_units`；`pack_fire_fx` 仅消费预过滤列表（保留防御性过滤）；
- 新增单测 `burning_units_index_filters_preserves_order_and_caps`；fire_fx 既有确定性/合并/上限/GPU parity 测试通过；
- 32B 元数据布局、透明独立 pass、模拟语义与 `state_hash` 不变。

## 测量环境与命令

```bash
# 构建与检查
cargo build --release --offline --bin craft-app --bin craft-tools
cargo test --offline --workspace
cargo check --offline --workspace --all-targets
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check

# 剖面 / A-B（Windows 3 轮 13s，或同机 A/B 3 轮 12s；macOS 3 轮 5s）
CRAFT_PROFILE=1 CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1 CRAFT_PROFILE_GPU_STRIDE=10 \
  target/release/craft-app --scene scenes/alpha_100k.ron
# 100k/300k/500k 近景参数同 scripts/perf_bench.ps1（100k FOCUS_X=256，300k FOCUS_X=768，500k FOCUS_X=1280；Z=110, YAW=3.14159265, PITCH=0.45, DIST=70）
```

- Windows 报告由 #121 评论提供：显式 Vulkan、3 轮 13s、丢弃首条启动瞬态；原始日志 `target/perf-bench/pr121-verify/`。
- 全部日志无 `ERROR/WARN/panic/Validation`；GPU timestamp 稳态全可用，`buf_rebuilds=0`、`bg_rebuilds=0`、`vec_allocs=0`。

## 结果

### Windows Vulkan：#119 基线 vs 新分支

| 场景 | `fire_ms` 基线→新 | fps 中位 基线报告→新(13s) | pack_ms 中位 | prepare_ms | writes / vec_allocs |
| --- | ---: | ---: | ---: | ---: | --- |
| 100k 默认远景 | 0.467→**0.000 ms** | 174.4→**184.3（+5.7%）** | 2.84→3.27（+15.1%*） | 0.783 | 2.48 / 0.00 |
| 100k 固定近景 | 0.649→**0.000 ms** | 189.9→**207.0（+9.0%）** | 2.34→2.36（+0.9%） | 0.575 | 2.48 / 0.00 |
| 300k 固定近景 | 2.108→**0.000 ms** | 109.5→**132.0（+20.5%）** | 4.28→4.98（+16.4%*） | 0.837 | 3.00 / 0.00 |
| 500k 固定近景 | 4.158→**0.001 ms** | 65.3→**87.8（+34.5%）** | 5.90→6.39（+8.3%*） | 0.641 | 3.00 / 0.00 |

### Windows 同机交替 A/B（#120 `a0f33a6` 基线 vs #121 `ee5cbc7`，3 轮 12s）

| 场景 | `fire_ms` 基线→新 | fps 基线→新 | 帧时间 基线→新 | sim_ms 基线→新 | pack_ms 基线→新 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 300k 固定近景 | 2.208→**0.000 ms** | 100.0→**118.4（+18.4%）** | 10.00→**8.45 ms（-15.5%）** | 36.12→35.92（-0.6%） | 4.55→5.01（+10.2%*） |
| 500k 固定近景 | 4.169→**0.001 ms** | 50.7→**66.5（+31.2%）** | 19.72→**15.04 ms（-23.7%）** | 59.72→69.73（+16.8%*） | 5.62→7.09（+26.2%*） |

\* `pack_ms`/`sim_ms` 缺口说明：`data.pack_ms` 在 `pack_fire_fx` 之前计时，本 PR 未改 `pack_gpu_units_into`/pack_ms 计时路径；#120 报告同机 100k pack_ms 已在 3.03～3.33ms 间波动（#119 报告 2.84ms 为不同时刻）。更可能为更高 FPS 下主世界/RenderWorld/worker 线程重叠竞争与运行负载变化导致的单帧墙钟上升；帧时间/FPS 与 fire_ms 目标均显著改善。后续以固定帧率/系统 CPU 时间交叉复核。

### macOS CPU 剖面（3 轮稳态中位）

| 场景 | `fire_ms` 基线→新 | 说明 |
| --- | ---: | --- |
| 100k 默认远景 | 0.268→**0.000** | #119 矩阵 → #121 分支 |
| 100k 固定近景 | 0.287→**0.000** | 同上 |
| 300k 固定近景 | 0.530→**0.000** | 同上 |
| 500k 固定近景 | 1.883→**0.000** | #119 矩阵 / 合并分支 500k 观察 |

### 正确性与画面

- Windows 296 tests passed / check / clippy / perf_records check；四档、worker 1/4/8、额外场景哈希全部一致：`0xda20d345ebd98766` / `0x2e45cc977bdcfc98` / `0x0c46b16abd0d11eb` / `0xdbd22f3293bfd4f6`；
- 默认路径截图 100k/300k/500k 近景与 `fire_pot_demo` 均正常，100k/300k/500k 地形/红蓝单位/HUD 无异常，火场/燃烧单位特效完整无缺失/闪烁；500k 与 #120 基线画面布局一致（HUD 步数 102→105 时序差）；
- `extras_ms` 仍为 0.009～0.085ms，投射物/阵亡/爆炸 GPU 展开按 #119 数据暂缓，未纳入本 PR。

## 对比与结论

- 达成 #121 的 fire_fx CPU 扫描优化目标：fire_ms 全规模降至 0.000～0.001ms（300k/500k 从 2.2/4.2ms 消除），同机 A/B 帧时间 -15.5%/-23.7%，FPS +18.4%/+31.2%；画面/哈希/测试通过；
- `pack_ms`/`sim_ms` 单帧墙钟上升与高 FPS 并发竞争相关，且不在本 PR 修改的代码计时路径内；保留本记录中的告警，后续在固定帧率/CPU 时间口径下复核；
- extras GPU 化结论：收益 <0.1ms/帧，不继续；如未来战斗场景实测 extras CPU 占比升高再重开。

## 确定性与注意事项

- 仅改变 CPU 侧灼烧单位数据来源与渲染元数据打包，模拟状态/阶段顺序未变，四档/额外场景/worker 哈希全部一致；跨平台 hash 不可直接比较。
- 灼烧单位列表每模拟 tick 刷新而非每渲染帧，需保证快照更新路径覆盖（初始快照、apply_step_output、重开对局）；单测覆盖过滤/顺序/上限与容量复用。
- Windows 测试为显式 Vulkan；测量受系统后台负载与帧率变化影响，`pack_ms`/`sim_ms` 墙钟需与吞吐/FPS 一并解读。

## 相关记录

- [GPU Compute 路径细粒度剖析与基准（#119）](2026-12-25-gpu-compute-profile.md)
- [GPU 展开动态缓冲双槽化（#120）](2026-12-25-gpu-buffer-ring.md)
- [JSON 快照](../baselines/2026-12-25-fire-burning-index.json)

# GPU 展开动态缓冲双槽化与每帧分配移除（#120 / PR #125）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-gpu-buffer-ring` |
| 类型 | `性能优化` |
| 日期 | `2026-12-25` |
| 关联 | #120 / PR #125 / commit `a0f33a6`；基线 `main@83889f5`（含 #119 剖析） |
| 平台 | macOS 27.0.1 / Apple M4（10 核）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8C16T）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42）/ rustc 1.100.1 / release 同配置 |
| 基线 | `main@83889f5`（#119 GPU Compute 剖析默认路径） |
| 结论 | 双槽环形缓冲 + 每帧分配/重复 uniform 上传消除在 Windows Vulkan 验证通过：稳态 `vec_allocs` 2→0、静态相机 `write_buffer` 4→3（-25%～-29%），`prepare_ms` 持平至 -3.4%，FPS 持平，画面/哈希/内存有界；macOS CPU 剖面 `prepare_ms` -3.3%～-6.9%；双槽固定显存/RSS 开销有界，无逐帧增长 |

## 背景与改动

#119 剖析显示 RenderWorld `prepare_gpu_expand` 每帧约 0.58～1.0ms、上传 4.9～6.3MB、3～4 次 `write_buffer`、2 次小 Vec 分配，unit/output/params 为单槽动态缓冲。本次：

- 动态 unit/output/params 缓冲改为 2 槽环形缓冲（按帧交替）；每槽独立容量/代际与 compute bind group，仅高水位扩容；稳态无重建；
- 每视图每槽缓存 render bind group（`(slot, output_generation)` 复用）；每视图缓存上次 uniform bytes，静态相机下跳过重复 `queue.write_buffer`；
- params 改为栈上 32B 数组、`seen_views` 复用，消除每帧 params Vec 与 seen Vec 分配；
- 仅渲染资源管理变化，不改变 shader/模拟/单位输出内容；`CRAFT_RENDER=gpu/cpu` 回退不变。

## 测量环境与命令

```bash
# 构建与检查（macOS/Windows）
cargo build --release --offline --bin craft-app --bin craft-tools
cargo test --offline --workspace
cargo check --offline --workspace --all-targets
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check

# 剖析 A/B（Windows 4 轮交替 9s；macOS 3 轮 5s CPU 剖面）
CRAFT_PROFILE=1 CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1 CRAFT_PROFILE_GPU_STRIDE=10 \
  target/release/craft-app --scene scenes/alpha_100k.ron
CRAFT_PROFILE=1 CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1 CRAFT_PROFILE_GPU_STRIDE=10 \
  CRAFT_CAM_FOCUS_X=256 CRAFT_CAM_FOCUS_Z=110 CRAFT_CAM_YAW=3.14159265 \
  CRAFT_CAM_PITCH=0.45 CRAFT_CAM_DIST=70 \
  target/release/craft-app --scene scenes/alpha_100k.ron
# 300k 近景：FOCUS_X=768；500k 近景：FOCUS_X=1280；Windows 原始日志见 target/perf-bench/pr120-verify/
```

- Windows 报告由 #120 评论提供（显式 `WGPU_BACKEND=vulkan`；4 轮交替、丢弃首条瞬态；100k 每侧 n=8、300k 每侧 n=4）；macOS 为 3 轮 5s 稳态 CPU 剖面中位。
- 全部日志无 `ERROR/WARN/panic/Validation`。

## 结果

### Windows Vulkan A/B（中位）

| 场景 | fps 基线→新 | sim_ms 基线→新 | pack_ms 基线→新 | prepare_ms 基线→新 | upload_kb | writes/帧 基线→新 | vec_allocs 基线→新 |
| --- | --- | --- | --- | --- | ---: | ---: | ---: |
| 100k 默认远景 | 174.50→174.45（-0.0%） | 14.48→13.79（-4.8%） | 3.33→3.03（-9.0%） | 0.8135→0.8140（+0.1%，持平） | 6011.8→6011.7 | 3.475→2.480（-28.6%） | 2→0 |
| 100k 固定近景 | 184.60→183.05（-0.8%） | 13.82→14.05（+1.6%） | 2.67→2.21（-17.3%） | 0.5980→0.5975（-0.1%） | 4901.0→4900.9 | 3.475→2.475（-28.8%） | 2→0 |
| 300k 固定近景 | 89.35→89.10（-0.3%） | 36.97→36.86（-0.3%） | 4.40→4.68（+6.4%，n=4 波动） | 0.6385→0.6165（-3.4%） | 5316.8→5316.9 | 4.000→3.000（-25.0%） | 2→0 |

- 稳态 `buf_rebuilds=0`、`bg_rebuilds=0`（仅启动高水位有 4/4 首次重建），`gpu_ts=1` 全部稳态样本可用。
- 画面：默认路径基线/新分支 100k 默认/近景、300k 近景、`fire_pot_demo`、`horse_archer_demo`、`rose_knight_spin_demo` 六组 2880×1800 截图日志无错误；火场/骑射/旋转 demo 采样像素平均差 0.018/0.109/0.002，大场景差异来自模拟帧/相位不同，地形/单位/HUD/特效完整。
- 内存（300k 固定近景 40s）：GPU Dedicated 稳定 45.9MB（16 次采样不变），RSS 双槽高水位后 29s 仅 +19.6MB WS（与基线同趋势），无逐帧增长/容量抖动；双槽固定高水位开销有界。
- 四档/额外场景/worker 1/4/8 哈希与基线一致：`0xda20d345ebd98766` / `0x2e45cc977bdcfc98` / `0x0c46b16abd0d11eb` / `0xdbd22f3293bfd4f6`；`CRAFT_RENDER=gpu` 回退正常。

### macOS CPU 剖面（release，3 轮稳态中位）

| 场景 | prepare_ms 基线→新 | vec_allocs | writes/帧 | upload_kb |
| --- | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 0.952→0.921（-3.3%） | 2→0 | 3.57→2.57 | 5953.5→5953.4 |
| 100k 固定近景 | 0.825→0.768（-6.9%） | 2→0 | 3.57→2.58 | 4892.0→4891.8 |
| 300k 固定近景 | 0.544→0.520（-4.4%） | 2→0 | 4.00→3.00 | 4132.3→4132.1 |

> 本机 macOS 测试后半段显示器休眠导致窗口 Core3d 未执行，无法采集 GPU 画面/draw；画面/GPU/内存验证以 Windows Vulkan 报告为准。

## 对比与结论

- 达到 #120 目标：缓冲持久化/双槽化、消除每帧 Vec 分配与重复 uniform 上传；Windows `vec_allocs` 2→0、writes 稳定减少 1 次，prepare_ms 无回退（300k -3.4%），FPS 持平，无画面/同步问题，GPU 内存稳定、RSS 有界；
- `pack_ms` 不在本改动路径，300k +6.4% 为 n=4 波动（两平台/Windows FPS 与 prepare 未回退）；
- 后续 #121（火场扫描）与 #122（LOD/记录编码）基于本分支继续叠加。

## 确定性与注意事项

- 本改动仅渲染资源复用/上传，不改变模拟语义和 `state_hash`；四档/额外场景/worker 哈希全部一致；跨平台 hash 不可直接比较。
- macOS 剖面仅用于 CPU 侧对比；Windows 为显式 Vulkan，且 4 轮交替样本数较小（300k n=4）。
- 双槽缓冲会带来固定高水位显存/内存增量（一次性扩容后稳定）；GPU Dedicated 45.9MB 未见增长。

## 相关记录

- [GPU Compute 路径细粒度剖析与基准（#119）](2026-12-25-gpu-compute-profile.md)
- [JSON 快照](../baselines/2026-12-25-gpu-buffer-ring.json)

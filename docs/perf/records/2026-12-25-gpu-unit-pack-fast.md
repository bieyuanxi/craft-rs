# GPU 单位记录分类编码融合与冗余 LOD 配额跳过（#122 / PR #128）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-25-gpu-unit-pack-fast` |
| 类型 | `性能优化` |
| 日期 | `2026-12-25` |
| 关联 | #122 / PR #128 / commit `e026468`（验证快照 `593e5b2`，代码等价）；基线 #121 父分支 `c6a2c57` / #119 `83889f5` |
| 平台 | macOS 27.0.1 / Apple M4（10 核）/ 16 GB / release（`lto="thin"` + `codegen-units=1`）；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8C16T）/ 15.2 GiB / RTX 3060 Laptop（Vulkan 617.42）/ rustc 1.100.1 / release 同配置 |
| 基线 | #121 父分支（含 #120）`c6a2c57`；另对照 #119 剖析基线 `83889f5` |
| 结论 | 四场景 `lod_ms` 0.71～0.97ms → **0.000ms**；`vis+lod+encode` 较 #121 父分支下降 **10.3%～30.0%**（macOS 11.9%～25.7%），Windows FPS 较 #121 父分支 **+9.3%～+20.5%**、`pack_ms` **-10.8%～-32.4%**；LOD 分布/截图/旧 GPU 路径/四档哈希/296 tests 全部通过 |

## 背景与改动

#119 报告显示 300k/500k `lod_ms` 0.71～0.97ms、`vis+lod+encode` 主世界占比大，而 GPU compute 非瓶颈。本 PR 选择 CPU 快路径而非 GPU 常驻裁剪（全量上传 5～6MB/帧、显存与顺序约束不划算）：

- `pack_gpu_units_into` 合并 LOD 分类/part_offset 与 80B `GpuUnit` 记录编码为单次遍历，移除 `VisibleUnit.part_offset`（结构缩至 16B）；
- 可见性遍历同时统计 `near0/near1`（深度 ≤ LOD0/LOD1 阈值单位数）；当 `near_count <= quota_k`（深度阈值允许集合与数量配额等价）时跳过 `order` 填充与 `select_nth_unstable_by`；
- 旧 `pack_scene_into_lod_inner` 也延迟构建 `order`，无配额截断时不分配/选择；保持 `(depth,id)` 稳定排序、LOD 阈值/配额与输出顺序语义；
- 无模拟语义改动；渲染回退路径保持不变。

## 测量环境与命令

```bash
# 构建/检查/测试
cargo build --release --offline --bin craft-app --bin craft-tools
cargo test --offline --workspace
cargo check --offline --workspace --all-targets
cargo clippy --offline -p craft-sim -p craft-app --all-targets
python3 scripts/perf_records.py check

# 剖面（Windows 3 轮 13s；macOS 3 轮 5s CPU 剖面）
CRAFT_PROFILE=1 CRAFT_PERF_LOG=1 CRAFT_NO_VSYNC=1 CRAFT_PROFILE_GPU_STRIDE=10 \
  target/release/craft-app --scene scenes/alpha_100k.ron
# 100k/300k/500k 近景参数同 scripts/perf_bench.ps1（FOCUS_X=256/768/1280, Z=110, YAW=3.14159265, PITCH=0.45, DIST=70）
```

- Windows 报告由 #122 评论提供，验证快照 `593e5b2` 与最新 tip `e026468` 代码完全一致；原始日志 `target/perf-bench/pr122-verify/`。
- 全部日志无 `ERROR/WARN/panic/Validation`；稳态 `gpu_ts=1`、`buf_rebuilds=0`、`bg_rebuilds=0`、`vec_allocs=0`。

## 结果

### Windows Vulkan（3 轮 13s 中位；父分支为 #121 同口径测量）

| 场景 | lod_ms #119→新 | vis+lod+encode #119→新 | 相对 #121 父分支 | fps 父分支→新 | pack_ms 父分支→新 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 0.974→**0.000** | 3.234→**2.395（-25.9%）** | 3.424→2.395（**-30.0%**） | 184.3→**222.0（+20.5%）** | 3.27→**2.21（-32.4%）** |
| 100k 固定近景 | 0.710→**0.000** | 2.667→**2.235（-16.2%）** | 2.741→2.235（**-18.5%**） | 207.0→**228.9（+10.6%）** | 2.36→**1.84（-22.0%）** |
| 300k 固定近景 | 0.783→**0.000** | 4.421→**4.348（-1.7%）** | 4.846→4.348（**-10.3%**） | 132.0→**146.8（+11.2%）** | 4.98→**4.44（-10.8%）** |
| 500k 固定近景 | 0.759→**0.000** | 6.004→**5.432（-9.5%）** | 6.183→5.432（**-12.1%**） | 87.8→**96.0（+9.3%）** | 6.39→**5.67（-11.3%）** |

- `encode_ms` 现包含融合后的分类+记录写入，不能与旧 `encode_ms` 单字段直接比；以 `vis+lod+encode` 合计对比。
- 相对 #119 报告的 FPS 提升 +20.5%～+47.0% 含 #121 火场优化贡献；单看 #122 相对 #121 父分支仍 +9.3%～+20.5%。
- 300k/500k `vis_ms` 墙钟略升（更高 FPS 下并发/环境波动），总计仍明显下降；无回退。

### macOS CPU 剖面（3 轮稳态中位，ms/帧）

| 场景 | vis 基线→新 | lod 基线→新 | encode 基线→新 | vis+lod+encode 合计 |
| --- | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 0.418→0.421 | 0.370→**0.000** | 0.667→0.668 | 1.455→**1.089（-25.2%）** |
| 100k 固定近景 | 0.452→0.429 | 0.318→**0.000** | 0.631→0.612 | 1.401→**1.041（-25.7%）** |
| 300k 固定近景 | 0.707→0.714 | 0.192→**0.000** | 0.619→0.624 | 1.518→**1.338（-11.9%）** |
| 500k 固定近景（合并栈） | 1.276→1.047 | 0.134→**0.000** | 1.041→0.886 | 2.451→**1.933（-21.1%）** |

> 500k 基线来自 #119 矩阵（display-wake 环境），对后值来自合并分支 CPU 剖面（display sleep 下 Core3d 不执行，但主世界 CPU 字段有效）；仅作方向性参考。

### 正确性与画面

- Windows 296 tests passed / check / clippy（无新告警）/ perf_records check；GPU parity（含混合 LOD）与 LOD 深度配额/视锥/并行/死亡测试通过；
- 四档、worker 1/4/8、额外场景哈希全部一致：`0xda20d345ebd98766` / `0x2e45cc977bdcfc98` / `0x0c46b16abd0d11eb` / `0xdbd22f3293bfd4f6`；
- LOD 分布：100k 默认/近景共有 tick 的 `[perf] lod=[...]` **逐项完全一致**；300k/500k 中位分布差 <1.5%（采样 tick 不同），无跳变/配额异常；
- 截图 100k/300k/500k、`alpha_100k_all_kinds`、`fire_pot_demo`、`horse_archer_demo`、`rose_knight_spin_demo` 及 `CRAFT_RENDER=gpu` 旧路径全部 2880×1800 正常，无缺件/接缝/LOD 跳变/花屏。

## 对比与结论

- 达成 #122 目标：CPU SoA/延迟选择快路径将 `lod_ms` 降至 0，分类与记录写入融合使 Windows `vis+lod+encode` 较父分支减少 10.3%～30.0%、FPS +9.3%～+20.5%、`pack_ms` -10.8%～-32.4%；macOS 合计 -11.9%～-25.7%；
- 无 GPU 常驻裁剪需求证据（GPU compute 仍 <0.11ms/采样，上传带宽 5～6MB/帧）；保留 CPU 可见性/快路径；
- 纯渲染/CPU 打包优化，模拟语义与 `state_hash` 不变；后续若需进一步压缩 `vis_ms`/`encode_ms` 可考虑 SoA 布局或预分配输出，但当前主要 CPU 热点已显著降低。

## 确定性与注意事项

- 所有改动只影响渲染记录构造/分类顺序（保持与原算法相同允许集合与稳定顺序），不改变模拟状态/`state_hash`；跨平台 hash 不可直接比较。
- `lod_ms` 降为 0 是因为测试场景下深度阈值均比数量配额更严格，跳过了 order/quickselect；若场景中 `near_count` 超过配额仍会走完整 `(depth,id)` 选择，语义保持一致。
- Windows 相对 #119 的 FPS 提升混入了 #121 fire 优化；本记录区分了相对 #121 父分支的 #122 独立收益。

## 相关记录

- [GPU Compute 路径细粒度剖析与基准（#119）](2026-12-25-gpu-compute-profile.md)
- [GPU 展开动态缓冲双槽化（#120）](2026-12-25-gpu-buffer-ring.md)
- [灼烧单位索引预过滤（#121）](2026-12-25-fire-burning-index.md)
- [JSON 快照](../baselines/2026-12-25-gpu-unit-pack-fast.json)

# GUI 实例打包常驻线程池与渲染帧开销优化（PR #116）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-gui-render-pack` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | PR #116 / 分支 `perf/gui-render-pack` / commit `aead5c8`（记录 `52449a9`）/ 基线 `main@1210dda` |
| 平台 | macOS 27.0.1（Build 26A434）/ Apple M4（10 核，4P+6E）/ 16 GB / release；Windows 10 Home 10.0.19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop（Vulkan）/ release（均为 `lto="thin"` + `codegen-units=1`） |
| 基线 | `main@1210dda`（含 PR #114）；[2026-12-24 主线基线](2026-12-24-mainline-baseline.md)、[GUI 快照投影优化（PR #114）](2026-12-24-gui-projection-streaming.md) |
| 结论 | macOS GUI `pack_ms`：100k 默认远景 **-30.7%**（均值 -33.7%）、100k 固定近景 **-13.0%**（均值 -18.5%）、300k 固定近景 **-17.6%**（均值 -16.6%）。Windows 复测（`52449a9`）：`pack_ms` 中位 **-55.4% / -42.7% / -44.1%**，FPS 中位 **+23.6% / +42.3% / +57.8%**（300k 40.8→64.4），战斗期 `sim_ms` 升高时 FPS 仍稳定；需留意 300k 高帧率下 worker `sim_ms` +28.6%（CPU 争抢，后续独立评估）；双平台四档及额外场景哈希通过 |

## 背景与发现

Windows 100k scene 在战斗中 `sim_ms` 上升后 FPS 约 60 且随镜头缩放变化；macOS 剖析（`sample` + `CRAFT_PERF_LOG=1`）显示渲染主线程/打包路径存在明显可削减成本：

- 100k 默认远景可见实例约 10.7 万，近景约 23.2 万；`pack_instances` 每帧重建可见单位表、LOD 排名 key、排序/选择临时缓冲；
- `pack_visible_parallel` 每次触发都用 `std::thread::scope` 创建最多 8 个临时线程，并为每块创建 `Mutex<&mut [u8]>` 与 `AtomicU32`；默认 100k 实例数低于旧并行阈值 120k，实际走串行；
- 并行路径 `bytes.resize(unit_bytes, 0)` 每帧整块清零约 15MB 后再覆盖写入；
- `draw_markers` 即使没有选区也逐单位遍历全部 10 万单位并查询 `BTreeSet`；
- `update_hud` 每帧重建完整 HUD 文本并触发文字布局/渲染；`pack_fire_fx` 每帧为预留容量额外扫描全量单位计数；
- 远景 LOD2 单盒代理仍计算 LOD0 才需要的攻击/躯干倾斜姿态；`attack_anim` 对攻击单位重复查询武器目录。

## 改动

- **常驻打包线程池**（`crates/craft-app/src/render/instancing/pack.rs`、`Cargo.toml`）：
  - 新增 `craft-app` 对 workspace 既有 `rayon` 的直接依赖，首次并行打包时惰性创建最多 8 线程的 `craft-pack-*` 常驻线程池；
  - `pack_visible_parallel` 用互不重叠的字节切片并行写入，移除每帧 `std::thread::scope`/`Mutex`/`Atomic` 分配；
  - 并行阈值由 `120_000` 降至 `32_000` 实例，100k 默认远景也能并行；
- **复用临时缓冲与 LOD 快速选择**：
  - `InstancedRenderData` 持有 `PackScratch`（可见单位表、LOD key 缓冲），`pack_instances` 跨帧复用；公开打包入口仍保留局部缓冲兼容测试；
  - LOD 排名 key 编码为单个 `u64`（正 f32 深度 bits + UnitId），`select_nth_unstable` 无需随机访问比较器；
- **未初始化输出写入**：并行打包路径预留容量后通过 `MaybeUninit<u8>` 分块直接写入（每块写入长度断言校验后 `set_len`），避免整块清零；小端平台 64B 实例编码一次 64 字节复制；
- **顶点/姿态快路径**（`pose.rs`、`pack.rs`）：
  - 新增 `compute_unit_lod2_pose`，远景单盒代理跳过 LOD0 攻击包络/躯干倾斜计算（与完整 `compute_unit_pose` 逐字节一致）；
  - LOD0 无攻击/冲锋/步态叠加时直接写模板；`attack_anim` 合并武器目录查询并提前返回非有限攻击时间；
- **主线程帧开销**（`render/mod.rs`、`ui.rs`、`fire_fx.rs`）：
  - `draw_markers` 无选区直接返回，有选区时按 UnitId 升序双指针合并，避免每单位 `BTreeSet::contains`；
  - `update_hud` 将文本重建/重排限制到约 10Hz（FPS 平滑计算仍逐帧）；
  - `pack_fire_fx` 预留容量不再额外扫描全量单位计数。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核（4P+6E），16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；
- 基线：`main@1210dda` release `craft-app`；优化：`perf/gui-render-pack@aead5c8` release `craft-app`；
- A/B 口径：同机交替运行，每次启动 GUI 后 10 秒终止并采集 `CRAFT_PERF_LOG=1` 的 `[perf]` 日志，丢弃首条启动瞬态采样；100k 默认/近景各 3 轮（每侧 9 条稳态样本）、300k 近景 2 轮（每侧 6 条）；macOS 当前窗口垂直同步 60Hz，FPS 均锁定 60.0，因此以应用内 `pack_ms` 直接计时为准；
- 采集/验证命令：

```bash
cargo build --release --offline --bin craft-app
cargo test --offline --workspace
cargo clippy --offline -p craft-sim -p craft-app --all-targets
SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 TICKS=200 GUI_FRAMES=360 \
  OUT_DIR=target/perf-bench/gui-render-pack-smoke bash scripts/perf_bench.sh
python3 scripts/perf_records.py check
git diff --check
```

## 结果

### GUI `pack_ms` A/B（同机交替，10s 运行，稳态样本）

| 场景 | 指标 | 基线 `main@1210dda` | 优化 `aead5c8` | 变化 |
| --- | --- | ---: | ---: | ---: |
| 100k 默认远景 | `pack_ms` 中位（IQR） | 2.31 ms（2.18～2.39） | **1.60 ms（1.33～1.63）** | **-30.7%** |
| 100k 默认远景 | `pack_ms` 均值 / 样本数 | 2.321 ms / 9 | **1.539 ms / 9** | **-33.7%** |
| 100k 固定近景 | `pack_ms` 中位（IQR） | 2.08 ms（1.64～2.37） | **1.81 ms（1.32～1.88）** | **-13.0%** |
| 100k 固定近景 | `pack_ms` 均值 / 样本数 | 1.988 ms / 9 | **1.62 ms / 9** | **-18.5%** |
| 300k 固定近景 | `pack_ms` 中位（IQR） | 2.45 ms（2.41～2.90） | **2.02 ms（1.89～2.81）** | **-17.6%** |
| 300k 固定近景 | `pack_ms` 均值 / 样本数 | 2.718 ms / 6 | **2.268 ms / 6** | **-16.6%** |

- 三组 `sim_ms`/实例数/LOD 统计不变（100k 默认 5.07→5.33ms 噪声、近景 4.95→4.96ms、300k 11.9→11.3ms；实例 107,314 / 231,9xx / 235,150），说明改动集中在渲染打包与主线程；
- macOS FPS 受 60Hz 垂直同步限制均 60.0，无法用 FPS 直接比较；Windows 需按同口径复测 FPS/帧时间。

### 官方烟测（`SKIP_BUILD=1 HIGH_SCALES=1 VERIFY_HASH=1 TICKS=200 GUI_FRAMES=360`）

- `passed=true`、`failures=[]`；
- headless 200 tick：10k `0.59 ms`、100k `2.58 ms`、300k `7.81 ms`、500k `13.40 ms`，四档 `VERIFY_HASH` 通过；
- GUI 100k：默认 `fps=60.0 sim_ms=4.96 pack_ms=1.64 inst=105795`、固定近景 `fps=60.0 sim_ms=5.05 pack_ms=1.39 inst=232950`，截图生成正常；
- 机器可读原始样本/汇总：[JSON 快照](../baselines/2026-12-24-gui-render-pack.json)。

## 对比与结论

- `pack_ms` 在三个视角均下降，默认远景降幅最大（-30.7%）：常驻线程池 + 更低并行阈值消除了默认视角的串行瓶颈，同时避免近景每帧临时线程创建；
- 复用缓冲、未初始化直接写入、LOD2/LOD0 快路径进一步降低近景/300k 的每帧打包 CPU；`draw_markers`/HUD/火场预留扫描降低非打包主线程成本（未包含在 `pack_ms` 指标内）；
- 本轮不改模拟、快照或 GPU 绘制管线，模拟哈希与 LOD/实例语义保持不变；后续若 Windows 复测显示战斗期 FPS 仍受 `sim_ms` 上升拖累，需要继续针对战斗期模拟阶段（separation/acquire/combat）或 worker 调度做独立优化。

## Windows 复测（PR #116 评论，提交 `52449a9`）

- 环境：Windows 10 Home 10.0.19045（Build 19045）/ AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / RTX 3060 Laptop GPU（驱动 617.42，Vulkan，默认后端）；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；基线 `main@1210dda`，PR `perf/gui-render-pack @ 52449a9`（代码 `aead5c8`）；
- 基础检查：
  - `cargo check --offline --workspace --all-targets` 通过；
  - `cargo test --offline --workspace`：**292 passed / 0 failed / 1 ignored doc-test**（新增 `shared_pack_scratch_matches_fresh_pack_across_camera_changes`、`lod2_fast_pose_matches_full_pose_rendering` 通过）；
  - `cargo clippy --offline -p craft-sim -p craft-app --all-targets` exit 0（无新增告警）；
  - `python scripts/perf_records.py check`：**PASS**（20 条记录，5 个基线 JSON 快照）；
  - 官方 `scripts/perf_bench.ps1 -SkipBuild -Ticks 200 -HighScales -VerifyHash`：**PASS**（`passed=true`、`failures=[]`）；headless 四档 10k/100k/300k/500k avg `1.83 / 7.97 / 24.16 / 40.10 ms`（四档 `-VerifyHash` 通过）；GUI default `fps=87.9 sim_ms=17.57 pack_ms=4.54 inst=101,099`、closeup `fps=78.3 sim_ms=22.62 pack_ms=4.45 inst=234,897`，截图 2880×1800 正常。
- GUI A/B 口径：基线与 PR release 二进制同机交替，每次启动 10 秒并丢弃首条瞬态 `[perf]` 采样；100k 默认/近景每侧 5 轮，合并稳态样本 `n=10` / `n=11`；300k 固定近景每侧 5 轮，`n=5`；固定近景参数同 PR。

| 场景 | `pack_ms` 中位（IQR）基线→PR | `pack_ms` 均值 | `fps` 中位 基线→PR | `sim_ms` 中位 基线→PR | 实例数中位 基线→PR |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100k 默认远景 | 5.48（5.38～5.99）→ **2.45（2.11～3.67）ms，-55.4%** | 5.78 → **3.29 ms（-43.1%）** | 93.7 → **115.8（+23.6%）** | 17.69 → 18.37 ms（+3.8%） | 104,875 → 104,856 |
| 100k 固定近景 | 8.27（7.86～9.27）→ **4.74（4.13～5.55）ms，-42.7%** | 8.53 → **4.86 ms（-43.0%）** | 77.1 → **109.7（+42.3%）** | 19.25 → 20.47 ms（+6.3%） | 233,345 → 233,345 |
| 300k 固定近景 | 11.61（11.17～12.19）→ **6.49（6.48～7.45）ms，-44.1%** | 11.71 → **6.88 ms（-41.3%）** | 40.8 → **64.4（+57.8%）** | 47.13 → 60.63 ms（+28.6%） | 238,492 → 238,815（+0.1%） |

- 逐轮配对 5/5 轮均为 PR `pack_ms` 更低、`fps` 更高（各轮 pack 降幅约 -21%～-65%）；LOD 分布与实例数基本一致（默认约 0/2.7万/5.0万、近景约 1.45万/2.5万/2.2万、300k 约 1.5万/2.2万/3.0万），收益来自打包/帧开销而非改变渲染内容；
- **战斗期 FPS**：100k 默认 PR 在 `sim_ms` 多次升到 20～33.92ms 时 fps 仍 111.7～119.9（`sim_ms=33.92` 样本 fps=116.2）；100k 近景 `sim_ms` 最高 27.77ms 时 fps 仍 102.7～114.9；基线同场景 fps 分别 84.2～102.1 / 71.6～84.5，此前“sim_ms 上升→FPS 掉到 60/随镜头缩放变化”在 Windows 明显改善；
- **主线程帧开销**（按 fps 中位换算）：100k 默认 10.67→8.64ms（-2.03ms，pack 中位省 3.03ms）、100k 近景 12.97→9.12ms（-3.85ms，pack 省 3.53ms）、300k 近景 24.51→15.53ms（-8.98ms，pack 省 5.12ms）；帧时间下降与 `pack_ms` 同量级，300k 额外收益与 `draw_markers`/HUD/`pack_fire_fx` 主线程优化方向一致（端到端无法严格拆分单项）；
- **CPU 争抢注意事项**：300k 近景在帧率 40.8→64.4 后 `sim_ms` 中位 47.13→60.63ms（+28.6%，IQR 不重叠），100k +3.8%/+6.3%（噪声内）；PR 未改模拟逻辑（headless 与哈希正常），主因为常驻 8 线程打包池与模拟 worker 在高帧率下争抢 CPU；300k worker 仍高于 31.25ms 预算，后续单独评估 worker 侧优化/打包池线程数或优先级；
- Windows 确定性：四档 `state_hash` 与基线一致（10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`）；`CRAFT_SIM_WORKERS=1/4/8` 100k/300k `--expect-hash` 全部 exit 0；额外场景一致：`alpha_100k_all_kinds` 400t `0x226c28e0aa335923`、`fire_pot_demo` `0x43bf4d999a228651`、`horse_archer_demo` `0x905408cdf93ea07d`、`rose_knight_spin_demo` `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x6514761da1cf8c84`；
- 截图检查：官方默认/近景与额外 300k 固定近景截图均 2880×1800、地形/单位/HUD 正常，无实例错位/缺失/花屏；A/B 日志无 ERROR/WARN/panic/Validation；
- 结论：Windows 侧复测通过，渲染打包收益显著（`pack_ms` 中位 -42.7%～-55.4%，FPS +23.6%～+57.8%），战斗期 FPS 稳定；需关注 300k 高帧率下 worker `sim_ms` CPU 争抢上升，作为后续独立优化项。

## 确定性与注意事项

- 四档 200 tick `state_hash` 与基线一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；官方脚本四档独立进程 `--expect-hash` 通过；
- `cargo test --offline --workspace` 通过；新增回归：
  - `shared_pack_scratch_matches_fresh_pack_across_camera_changes`：复用 `PackScratch` 切换相机/LOD 配额后与新建缓冲逐字节一致；
  - `lod2_fast_pose_matches_full_pose_rendering`：LOD2 快姿态在移动/冲锋/攻击/旋转/溃逃等状态与完整 `compute_unit_pose` 输出逐字节一致；
  - 既有 `parallel_pack_matches_sequential_output` 继续保证并行与串行输出逐字节一致；
- `cargo clippy --offline -p craft-sim --lib -- -D warnings` 通过；`craft-app` clippy 无新增告警；
- GUI 数值受同机后台负载影响，已用交替采样与原始样本留档；Windows 复测已在 `52449a9` 完成并通过（见上），跨平台数值/哈希仅作平台内比较。

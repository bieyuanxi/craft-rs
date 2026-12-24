# 分离阶段大网格紧凑四邻域扫描（#96）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-24-96-separation-compact-neighbors` |
| 类型 | 性能优化 |
| 日期 | 2026-12-24 |
| 关联 | #96 / `main@a6c4d03` / 基线 [2026-12-24 主线基线](2026-12-24-mainline-baseline.md) |
| 平台 | macOS 27.0.1 / Apple M4（10 核，4P+6E）/ 16 GB / release（`lto="thin"` + `codegen-units=1`） |
| 基线 | [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md) |
| 结论 | 300k separation avg **5.640→3.726 ms（-33.9%）**、tick avg **12.334→10.287 ms（-16.6%）**；500k separation **9.428→6.233 ms（-33.9%）**、tick avg **20.717→17.299 ms（-16.5%）**；10k/100k 保持原路径；四档 `state_hash` 不变 |

## 背景与发现

- 主线基线（`main@a6c4d03`）中 separation 是 300k/500k 最大阶段（约 46%～47% tick）；
- `SepGrid` 有 `MAX_SEP_CELLS = 1_048_576` 上限，地图较大时 cell_size 从 `(max_radius + 0.05)` 逐倍放大：
  - alpha_100k（512×512）：cell_size ≈ 0.65m，需要完整 12 个半平面邻格；
  - alpha_300k（1536×512）/ alpha_500k（2560×512）：cell_size ≈ 1.3m；
  - 300k/500k 上 global max_radius ≈ 0.6m，因此 `cell_size >= 2 * max_radius = 1.2m`：相距 2 格及以上的单位对不可能重叠，但原实现仍扫描完整 12 个邻格（其中 8 个 `|dx|/|dz|=2` 邻格必然无效）；
- 临时计数（`CRAFT_SEP_PROFILE`，200 tick）验证：
  - 300k/500k 约 56.6% 的邻格槽检查落入必然不可重叠的半径外区域；
  - 孤立单格比例极低（100k 约 1.3%、300k 约 0.15%），因此“跳过孤立单位/静止单位”对当前 alpha 场景收益上限很小；
  - 对 100k 引入逐格 max-radius 粗筛反而因额外逐格读取/分支回退（100k separation +14.9%），故保留 100k/10k 原快路径。

## 改动

- `SepGrid` 记录本次构建的 `grid_max_radius`；
- `accumulate_separation_chunk` 在 `cell_size >= 2.0 * grid_max_radius` 时仅遍历四个正半平面相邻格 `(0,1),(1,-1),(1,0),(1,1)`；否则继续走原 12 邻格路径；
- 紧凑路径与宽路径遍历顺序一致（只去掉不可能重叠的 `|delta|=2` 邻格），相邻格/同格配对顺序与浮点累加顺序完全不变，因此结果逐位一致；
- 新增回归测试 `compact_neighbor_scan_matches_wide_scan_and_skips_only_non_overlap_cells`：在强制触发紧凑路径的大地图上，对同一网格/Bucket 强制切换宽路径与紧凑路径，逐位比较全部单位累积结果。

## 测量环境与命令

- 环境：macOS 27.0.1（Build 26A434），Apple M4 10 核，16 GB；`rustc 1.100.1`、`cargo 1.100.1`；release `lto="thin"` + `codegen-units=1`；200 tick；
- A/B 方式：同一台机器交替运行基线与优化后的 `target/release/craft-tools`（每档各 3 次取中位数）；
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/sep-compact/100k.json
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/sep-compact/300k.json
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report target/perf-bench/sep-compact/500k.json

TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 \
  OUT_DIR=target/perf-bench/sep-compact bash scripts/perf_bench.sh
```

## 结果

### A/B 中位数（同机交替 3 次，200 tick）

| 场景 | 指标 | 基线 | 优化后 | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | separation avg / p95 | 0.155 / 0.195 ms | 0.159 / 0.204 ms | +2.4% / +4.6%（噪声内，走原路径） |
| 10k | tick avg | 0.685 ms | 0.696 ms | +1.6%（噪声内） |
| 100k | separation avg / p95 | 1.233 / 1.347 ms | 1.243 / 1.406 ms | +0.8% / +4.4%（走原路径，波动） |
| 100k | tick avg | 3.241 ms | 3.247 ms | +0.2% |
| 300k | separation avg / p95 | 5.640 / 6.175 ms | **3.726 / 4.057 ms** | **-33.9% / -34.3%** |
| 300k | tick avg | 12.334 ms | **10.287 ms** | **-16.6%** |
| 500k | separation avg / p95 | 9.428 / 10.005 ms | **6.233 / 6.796 ms** | **-33.9% / -32.1%** |
| 500k | tick avg | 20.717 ms | **17.299 ms** | **-16.5%** |

### 官方 `perf_bench.sh` 单次复测（`SKIP_GUI=1`，headless 四档）

| 场景 | tick avg | tick p95 | separation avg | state_hash |
| --- | ---: | ---: | ---: | --- |
| 10k | 0.663 ms | 0.732 ms | 0.158 ms | `0x30e917f82dc33578` |
| 100k | 3.239 ms | 3.838 ms | 1.242 ms | `0x4dafb9161cf16962` |
| 300k | 10.243 ms | 12.142 ms | 3.708 ms | `0x21b1c221c5283507` |
| 500k | 18.183 ms | 26.428 ms | 6.483 ms | `0x34f5a66f9d2facc3` |

- `VERIFY_HASH=1` 四档独立进程校验全部通过；`perf_bench.sh` `passed=true`。

## 确定性与注意事项

- 四档 `state_hash` 与基线逐位一致（见上）；`compact` 路径仅省略不可能重叠的远邻格，配对遍历顺序不变；
- `cargo test --offline -p craft-sim` 通过（32 lib + 81 integration；包含新回归测试与 worker 1/2/4/8 确定性测试）；
- 未改动 Windows 侧代码；Windows 需按同一提交复测四档与 `-VerifyHash`；
- 该优化针对 `MAX_SEP_CELLS` 触发的较大 cell_size 场景；对 100k 以下 cell_size < 2*max_radius 的场景不改变路径，不引入额外每格半径数组/分支。

## 相关记录

- [2026-12-24 主线 macOS/Windows 复测基线](2026-12-24-mainline-baseline.md)
- [分离阶段二阶稳态优化（#87）](2026-12-23-87-separation-opt2.md)
- [性能记录规范](../README.md)

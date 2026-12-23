# 分离阶段二阶稳态优化（#87）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-23-87-separation-opt2` |
| 类型 | 性能优化 |
| 日期 | 2026-12-23 |
| 关联 | #87 / 分支 `perf/issue-87-separation-opt2` / commit `2178347` |
| 平台 | macOS / Apple M4（10 核 / 16 GB）/ release（`lto="thin"` + `codegen-units=1`，200 tick 采样） |
| 基线 | `main@25b9754` |
| 结论 | separation avg 100k 1.609→1.328 ms（-17.5%）、300k -13.0%、500k -13.4%；tick avg 降低 5.8%～7.8%，全部 `state_hash` 不变 |

## 背景与改动

#69 之后 separation 仍是最高稳态阶段（约占 100k/300k/500k tick avg 的 44% / 51% / 51%）。本改动保持 cell 尺寸、邻居偏移顺序、分片数与浮点累加顺序不变，仅裁剪无效工作与数据访问：

- **apply 活跃集合**：并行路径把稀疏累积 touched 与击退非零单位写入复用位图，扫描位图生成升序活跃稠密下标，apply 仅处理活跃单位（串行小场景仍走完整顺序循环）；
- **SepGrid::build**：拆分借用本地切片，使用 `resize`/下标写入替代 `clear + push`，减少逐单位容量与别名检查；
- **候选累积单格快路径**：占用格绝大多数仅 1 个单位，`bucket.len() == 1` 时预取唯一单位与 `SepUnit`，内部格/边界格分别走专用邻格循环，避免通用同格/嵌套循环；
- **单位快照构建**：连续同兵种缓存 `kind.def()` 派生的 radius/mass/speed，减少重复目录读取。

实现过程中尝试过“邻格占用位图预检”与“从 `SepUnit` 移除 knockback 以缩小结构体”，两者均因额外位图检查/apply 随机访问 `Unit` 造成性能回退（约 +7%～17%），已回退未合入。

## 测量环境与命令

- 环境：macOS / Apple M4（10 核）/ 16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；200 tick。
- 口径：基线 `main@25b9754` 与 PR release `craft-tools` 交替运行，10k/100k/300k/500k 各 3 次取中位数；四档、额外场景、1000 tick 与 1/2/4/8 worker 全部校验 `state_hash`。
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/separ2/final2/100k-new-0.json
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/separ2/final2/300k-new-0.json
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report target/perf-bench/separ2/final2/500k-new-0.json
```

## 结果

| 场景 | 指标 | 基线 | 优化后 | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | separation avg / p95 | 0.1919 / 0.2366 ms | 0.1613 / 0.2044 ms | -15.9% / -13.6% |
| 10k | tick avg / p95 / p99 | 0.7465 / 0.8191 / 0.8273 ms | 0.7035 / 0.7829 / 0.8071 ms | -5.8% / -4.4% / -2.4% |
| 100k | separation avg / p95 | 1.6087 / 1.8309 ms | 1.3275 / 1.4478 ms | **-17.5% / -20.9%** |
| 100k | tick avg / p95 / p99 | 3.6210 / 4.2493 / 4.3470 ms | 3.3393 / 3.9937 / 4.1027 ms | -7.8% / -6.0% / -5.6% |
| 300k | separation avg / p95 | 7.0030 / 7.3948 ms | 6.0933 / 6.4550 ms | **-13.0% / -12.7%** |
| 300k | tick avg / p95 / p99 | 13.6550 / 15.3714 / 15.7043 ms | 12.8205 / 14.5533 / 15.1833 ms | -6.1% / -5.3% / -3.3% |
| 500k | separation avg / p95 | 11.7321 / 12.2748 ms | 10.1559 / 10.7425 ms | **-13.4% / -12.5%** |
| 500k | tick avg / p95 / p99 | 22.9520 / 25.7335 / 27.1446 ms | 21.4324 / 23.9455 / 24.8169 ms | -6.6% / -7.0% / -8.6% |

- 额外场景：`alpha_100k_all_kinds` 400t separation 1.963→1.701 ms（-13.3%），tick avg 4.075→3.795 ms（-6.9%）；`fire_pot_demo` / `horse_archer_demo` / `rose_knight_spin_demo` 行为与耗时不变；`alpha_100k` 1000 tick 长跑 separation 2.176→1.909 ms（-12.3%）、tick avg 4.533→4.256 ms（-6.1%），p99 6.211→6.409 ms 属噪声范围。
- RSS 无回退（100k 198,960→199,072 KB、300k 565,888→565,904 KB、500k 925,072→926,304 KB）。

## 对比与结论

- 达到 #87 验收：100k separation avg **-17.5%（≤85% 基线）**、p95 **-20.9%**（未劣化）；300k/500k separation avg **-13.0% / -13.4%**（目标 ≥10%）；10k tick avg -5.8% 无回退。
- tick p95/p99 同步下降；当前 separation 仍为最大稳态阶段，但 #69 与本轮累计已把 100k separation 从 2.243 ms 降至 1.328 ms（约 -40.8%）。

## 确定性与注意事项

- 四档 `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外场景一致：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`、`fire_pot_demo` 400t `0x43bf4d999a228651`、`horse_archer_demo` 400t `0x8a96262553b5d3b4`、`rose_knight_spin_demo` 400t `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`；
- 1/2/4/8 worker 下 100k/300k 哈希全部一致；
- `cargo test --offline --workspace`：280 passed / 0 failed / 1 ignored doc-test；`craft-sim` clippy 无新增告警。

## 相关记录

- [分离阶段内存带宽与候选对优化（#69）](2026-12-23-69-separation-opt.md)
- [流场确定性预取与错峰（#83）](2026-12-23-83-flow-prefetch.md)
- [性能记录规范](../README.md)

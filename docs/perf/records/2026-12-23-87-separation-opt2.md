# 分离阶段二阶稳态优化（#87）

| 字段 | 内容 |
| --- | --- |
| 记录 ID | `2026-12-23-87-separation-opt2` |
| 类型 | 性能优化 |
| 日期 | 2026-12-23 |
| 关联 | #87 / PR #88 / 分支 `perf/issue-87-separation-opt2` / commits `2178347`、`06fc776` |
| 平台 | macOS / Apple M4（10 核 / 16 GB）/ release；Windows 10 Home 19045 / AMD Ryzen 7 6800H（8 核 16 线程）/ 15.2 GiB / release（均为 `lto="thin"` + `codegen-units=1`，200 tick 采样） |
| 基线 | `main@25b9754` |
| 结论 | macOS separation avg 100k -23.7%、300k -18.8%、500k -18.9%；Windows 100k -16.7%、300k -13.7%、500k -12.1%；双平台 tick avg 降低 5%～11%，全部 `state_hash` 不变，RSS 无回退 |

## 背景与改动

#69 之后 separation 仍是最高稳态阶段（约占 100k/300k/500k tick avg 的 44% / 51% / 51%）。本改动保持 cell 尺寸、邻居偏移顺序、分片数与浮点累加顺序不变，仅裁剪无效工作与数据访问：

- **apply 活跃集合**：并行路径把稀疏累积 touched 与击退非零单位写入复用位图 `sep_active_bits`，扫描位图生成升序活跃稠密下标 `sep_active_dense`，apply 只处理活跃单位（串行小场景仍走完整顺序循环）；
- **SepGrid 升序链式桶**：将原 `spans`（8 B/格）+ `ids`（4 B/单位）CSR 改为每格 `heads`（4 B/格）+ 每稠密单位 `next`（4 B/单位）；第一遍按稠密顺序计算 cell 并记录 `touched` 首次出现顺序，第二遍逆序插入链表头以保持 bucket 内稠密下标升序；消除前缀和与 `ids` 随机回填，并降低网格内存占用；
- **单格 bucket 快路径**：占用格绝大多数仅 1 个单位，`next[head] == EMPTY` 时预取唯一单位与 `SepUnit`，内部格/边界格分别走专用邻格循环；
- **单位快照构建**：连续同兵种缓存 `kind.def()` 的 radius/mass/speed，减少重复目录访问。

实现过程中尝试过“邻格占用位图预检”与“从 `SepUnit` 移除 knockback 以缩小结构体”，两者均因额外位图检查/apply 随机访问 `Unit` 造成性能回退（约 +7%～17%），已回退未合入。

## 测量环境与命令

- 环境：macOS / Apple M4（10 核）/ 16 GB；rustc/cargo 1.100.1；release `lto="thin"` + `codegen-units=1`；200 tick。
- 口径：基线 `main@25b9754` 与 PR release `craft-tools` 交替运行，10k/100k/300k/500k 各 3 次取中位数；四档、额外场景、1000 tick 与 1/2/4/8 worker 全部校验 `state_hash`。
- 采集命令：

```bash
cargo build --release --offline --bin craft-tools
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 --report target/perf-bench/separ2/linkedfinal/100k-new-0.json
target/release/craft-tools --headless --scene scenes/alpha_300k.ron --ticks 200 --report target/perf-bench/separ2/linkedfinal/300k-new-0.json
target/release/craft-tools --headless --scene scenes/alpha_500k.ron --ticks 200 --report target/perf-bench/separ2/linkedfinal/500k-new-0.json
```

## 结果

| 场景 | 指标 | 基线 | 优化后 | 变化 |
| --- | --- | ---: | ---: | ---: |
| 10k | separation avg / p95 | 0.1902 / 0.2354 ms | 0.1557 / 0.1971 ms | -18.1% / -16.3% |
| 10k | tick avg / p95 / p99 | 0.7451 / 0.8213 / 0.8407 ms | 0.7036 / 0.7715 / 0.7935 ms | -5.6% / -6.1% / -5.6% |
| 100k | separation avg / p95 | 1.5992 / 1.6996 ms | 1.2201 / 1.3000 ms | **-23.7% / -23.5%** |
| 100k | tick avg / p95 / p99 | 3.6044 / 4.2359 / 4.3803 ms | 3.1936 / 3.8320 / 3.9830 ms | -11.4% / -9.5% / -9.1% |
| 300k | separation avg / p95 | 6.9462 / 7.3392 ms | 5.6408 / 6.3601 ms | **-18.8% / -13.3%** |
| 300k | tick avg / p95 / p99 | 13.5759 / 15.1179 / 15.7039 ms | 12.3896 / 14.2067 / 15.6741 ms | -8.7% / -6.0% / -0.2% |
| 500k | separation avg / p95 | 11.5516 / 12.1802 ms | 9.3659 / 9.9117 ms | **-18.9% / -18.6%** |
| 500k | tick avg / p95 / p99 | 22.7190 / 25.3527 / 26.1639 ms | 20.5612 / 23.3922 / 24.2365 ms | -9.5% / -7.7% / -7.4% |

- 额外场景：`alpha_100k_all_kinds` 400t separation 1.961→1.597 ms（-18.6%），tick avg 4.084→3.675 ms（-10.0%）、p95 4.793→4.328 ms；`fire_pot_demo` / `horse_archer_demo` / `rose_knight_spin_demo` 行为与耗时不变；`alpha_100k` 1000 tick 长跑 separation 2.167→1.817 ms（-16.1%）、tick avg 4.523→4.137 ms（-8.5%）、p99 6.237→5.841 ms（-6.3%）。
- RSS 无回退且略降：10k 31,776→31,232 KB、100k 198,928→196,624 KB、300k 565,840→564,688 KB、500k 925,056→923,232 KB。

### Windows 200 tick 复测（PR #88 评论）

Windows 验证环境：Windows 10 Home 10.0.19045，AMD Ryzen 7 6800H（8 核 16 线程），15.2 GiB RAM，NVIDIA RTX 3060 Laptop GPU（驱动 617.42，Vulkan），rustc/cargo 1.100.1，release `lto="thin"` + `codegen-units=1`，200 tick；基线 `main@25b9754`，PR `e0cb107`（含升序链式桶补强 `06fc776`）。基线与 PR release 二进制同机交替运行（10k 6 次、100k/300k/500k 各 3 次取中位数）。

| 场景 | separation avg 基线→后 | separation p95 基线→后 | tick avg 基线→后 | tick p95 基线→后 | tick p99 基线→后 | RSS 基线→后 |
| --- | --- | --- | --- | --- | --- | --- |
| 10k | 0.449 → 0.374 ms（**-16.7%**） | 0.603 → 0.525 ms（-12.9%） | 2.071 → 2.072 ms（+0.1%） | 2.664 → 2.722 ms（+2.2%） | 2.825 → 2.952 ms（+4.5%） | 34,258 → 33,734 KB |
| 100k | 4.822 → 4.015 ms（**-16.7%**） | 5.703 → 4.867 ms（**-14.7%**） | 10.782 → 9.941 ms（**-7.8%**） | 12.315 → 11.436 ms（-7.1%） | 12.933 → 12.213 ms（-5.6%） | 198,428 → 196,140 KB |
| 300k | 20.442 → 17.641 ms（**-13.7%**） | 23.752 → 20.760 ms（-12.6%） | 40.947 → 38.089 ms（**-7.0%**） | 45.105 → 42.391 ms（-6.0%） | 47.528 → 44.728 ms（-5.9%） | 562,848 → 561,068 KB |
| 500k | 34.093 → 29.966 ms（**-12.1%**） | 40.008 → 35.440 ms（-11.4%） | 68.523 → 64.817 ms（**-5.4%**） | 78.570 → 74.121 ms（-5.7%） | 81.876 → 77.225 ms（-5.7%） | 907,600 → 904,456 KB |

- Windows 验收：100k separation avg **-16.7%（83.3% 基线，≤85%）**、p95 -14.7%（未劣化）；300k/500k separation avg **-13.7% / -12.1%**（目标 ≥10%）；10k tick avg +0.1% 无回退（p95/p99 +2.2%/+4.5% 在噪声内，均 ≤5%）；全部达标。上轮 `782b06a` 在 Windows 仅 -9.2% / -8.1% / -7.7%，补强升序链式桶后达到验收线。
- Windows 额外场景：`alpha_100k_all_kinds` 400t separation 6.191→5.337 ms（-13.8%）、tick avg 12.734→11.860 ms（-6.9%）；`alpha_100k` 1000 tick 长跑 separation 6.881→6.118 ms（-11.1%）、tick avg 14.086→13.367 ms（-5.1%）、p95 17.923→17.341 ms（-3.3%）、p99 18.663→18.403 ms（-1.4%）。
- Windows RSS 略降：10k 34,258→33,734 KB、100k 198,428→196,140 KB、300k 562,848→561,068 KB、500k 907,600→904,456 KB。

## 对比与结论

- 达到 #87 验收：macOS 100k separation avg **-23.7%（≤85% 基线）**、p95 **-23.5%**（未劣化），300k/500k separation avg **-18.8% / -18.9%**（目标 ≥10%），10k tick avg -5.6% 无回退；Windows 100k separation avg **-16.7%**、p95 **-14.7%**，300k/500k **-13.7% / -12.1%**，10k tick avg +0.1% 无回退（p95/p99 +2.2%/+4.5% 噪声内）。
- tick p95/p99 同步下降；结合 #69 累计把 100k separation avg 从 2.243 ms 降至 1.220 ms（约 -45.6%）。

## 确定性与注意事项

- 四档 `state_hash` 与基线逐位一致：10k `0x30e917f82dc33578`、100k `0x4dafb9161cf16962`、300k `0x21b1c221c5283507`、500k `0x34f5a66f9d2facc3`；
- 额外场景一致：`alpha_100k_all_kinds` 400t `0xa11cd4058168a32a`、`fire_pot_demo` 400t `0x43bf4d999a228651`、`horse_archer_demo` 400t `0x8a96262553b5d3b4`、`rose_knight_spin_demo` 400t `0x4523dd2fc2efca70`、`alpha_100k` 1000t `0x1027a2b79e1ee9a8`；
- 1/2/4/8 worker 下 100k/300k 哈希全部一致；
- Windows 四档 `state_hash` 与基线逐位一致：10k `0xda20d345ebd98766`、100k `0x2e45cc977bdcfc98`、300k `0x0c46b16abd0d11eb`、500k `0xdbd22f3293bfd4f6`；Windows 额外场景 `all_kinds`/`fire_pot`/`horse_archer`/`rose_knight_spin` 与 1000 tick 长跑（`0x6514761da1cf8c84`）均一致，1/2/4/8 worker 一致（100k separation avg 5.484 / 4.613 / 3.870 / 3.752 ms；300k 31.231 / 24.987 / 17.353 / 17.307 ms）；`scripts/perf_bench.ps1 -VerifyHash` PASS；
- `cargo test --offline --workspace`：280 passed / 0 failed / 1 ignored doc-test（macOS 与 Windows 均通过）；`craft-sim` clippy 无新增告警；

## 相关记录

- [分离阶段内存带宽与候选对优化（#69）](2026-12-23-69-separation-opt.md)
- [流场确定性预取与错峰（#83）](2026-12-23-83-flow-prefetch.md)
- [性能记录规范](../README.md)

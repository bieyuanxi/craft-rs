# Craft-rs 性能记录规范

本目录保存每一次性能基线、优化前后对比与回归复测的**逐条独立记录**，用于避免多个性能 PR 同时修改 `docs/performance.md`（或任何共享总表）造成冲突与数据丢失。

## 目录结构

| 路径 | 用途 | 变更频率 |
| --- | --- | --- |
| [`docs/performance.md`](../performance.md) | 稳定的性能验证指南：构建命令、基准脚本、默认阈值、release profile 评估、Windows 排查、测试流程 | 低频（仅流程/阈值/脚本变化时更新） |
| `docs/perf/README.md` | 本规范 | 极低频 |
| `docs/perf/TEMPLATE.md` | 新记录模板 | 极低频 |
| `docs/perf/records/` | 单次基线/优化/复测记录（Markdown，append-only） | 每个性能 PR 只新增自己的文件 |
| `docs/perf/baselines/` | 机器可读基线快照（JSON，append-only） | 每次需要归档机器基线时新增文件 |
| `scripts/perf_records.py` | 记录校验与排序索引输出 | 低频 |

**不维护会被每个 PR 修改的共享索引文件**：`docs/perf/records/` 按文件名（日期前缀）排序即时间顺序，目录本身即索引；需要汇总视图时运行：

```bash
python3 scripts/perf_records.py list
python3 scripts/perf_records.py check
```

## 新增一条记录

1. 复制 [`TEMPLATE.md`](TEMPLATE.md) 为 `docs/perf/records/<YYYY-MM-DD>-<topic>-<slug>.md`。
2. 填写元数据表与正文；记录必须**自包含**：说明改动/基线、测量环境、完整命令、结果表、对比结论与确定性/注意事项。
3. 如有机器可读报告/基线，保存为 `docs/perf/baselines/<YYYY-MM-DD>-<topic>-<slug>.json`，并在记录中引用该相对路径。不要覆盖已有 JSON。
4. 同一 PR 可新增多条记录文件（例如一次提交同时包含两个独立优化），但**不要修改已有记录文件**（除了修正拼写或失效链接）。
5. 运行 `python3 scripts/perf_records.py check` 与 `git diff --check`。

## 命名规则

- 文件名：`<YYYY-MM-DD>-<topic>-<slug>.md`，全部小写字母、数字与连字符，例如：
  - `2026-12-20-windows-initial-baseline.md`
  - `2026-12-23-69-separation-opt.md`
- `<YYYY-MM-DD>`：测量日期；跨天复测可用起始日期，并在元数据 `日期` 字段写明范围。
- `<topic>`：关联 issue/PR 编号或主题（如 `69`、`initial`、`camera`）。
- `<slug>`：简短英文描述。
- 记录 ID 与文件名（不含 `.md`）一致，并写在元数据表中。
- JSON 快照命名规则相同（扩展名 `.json`）。

## 元数据字段

记录开头的元数据表为必填项，由 `scripts/perf_records.py check` 校验：

| 字段 | 说明 |
| --- | --- |
| 记录 ID | 与文件名一致，反引号包裹 |
| 类型 | `基准基线` / `性能优化` / `回归复测` / `功能开销说明` 等 |
| 日期 | `YYYY-MM-DD`，必须与文件名日期前缀一致 |
| 关联 | issue / PR / commit / 分支等可追溯信息 |
| 平台 | 硬件、系统、构建 profile（多平台可写多条） |
| 基线 | 对比基线（commit、记录文件或“无/首轮”） |
| 结论 | 一句话概括关键收益/回退与注意事项 |

标题使用 H1（`# ...`），正文建议包含：背景与改动、测量环境与命令、结果表、对比与结论、确定性与注意事项、相关记录链接。

## 追加与维护规则

- **追加优先**：后续优化或复测即使针对同一 issue/模块，也新建一条带新日期的记录（可在 slug 加 `-followup` 等），旧记录视为历史快照保持原样。
- **只改错别字/链接**：已有记录除修正笔误、失效路径外不重写结论与数据；如需更正数据，新增“更正记录”并在旧记录顶部加一行指向新记录的提示。
- **跨记录引用**：使用相对链接，例如 `[初始基线](2026-12-20-windows-initial-baseline.md)`、`[机器可读快照](../baselines/2026-12-20-windows-initial-baseline.json)`；不要依赖会漂移的章节号（如“见 §4.2”）。
- **稳定文档**：`docs/performance.md` 只描述方法、脚本、阈值与流程；不要在其中追加单次性能数据表。若流程/阈值变化，更新 `docs/performance.md`，并在新记录中记录触发原因。
- **确定性口径**：始终写明 `--ticks`、release profile、平台、是否重复运行取中位数及 `state_hash` 校验结果；跨平台 hash 不可直接比较。

## 校验

```bash
# 校验文件名、元数据表、日期/ID 一致性、基线 JSON 可解析且被记录引用
python3 scripts/perf_records.py check

# 打印按日期排序的 Markdown 索引（不写入仓库，避免共享文件冲突）
python3 scripts/perf_records.py list
```

# Craft-rs

**基于 Bevy 的体素风格大规模战争模拟沙盒** —— 在可破坏的方块战场上，实时模拟十万级单位的编队指挥、冷热兵器混战与群体碰撞，并面向百万级规模持续演进。

Craft-rs 使用 Rust 2024 + Bevy 0.20（当前锁定 0.20.1）+ wgpu，采用“**单一权威模拟 + 固定步长 + 渲染只读快照**”的分层架构：核心模拟不依赖 Bevy，可在无窗口环境下运行、回放与做机器可读的性能验收。当前处于 **M2 Alpha（十万级）** 阶段，已内置 1 万 / 10 万 / 30 万 / 50 万规模基准场景。

- 需求与设计约束：[docs/requirements.md](docs/requirements.md)
- 模拟内核与共享契约边界：[docs/architecture.md](docs/architecture.md)
- 性能验证方法：[docs/performance.md](docs/performance.md)
- 性能基线记录规范与目录：[docs/perf/README.md](docs/perf/README.md)
- GitHub 评论触发与多平台自托管 Runner：[docs/agent-automation.md](docs/agent-automation.md)

## 核心特性

- **体素战场**：32×32×32 稀疏区块存储、固定种子确定性噪声地形、面剔除 + 贪心合并 + 顶点 AO 网格化、DDA 射线查询、爆炸按范围破坏体素并联动导航更新。
- **多兵种战斗**：数据驱动的 9 个兵种——剑士、长矛兵、弓手、高抛弓手、弓骑兵、骑兵、火炮、火油投手、玫瑰骑士；包含兵种克制、近战前摇/命中帧、抛物线箭矢、直射弹道、炮弹溅射、火场持续灼烧、骑兵冲锋、玫瑰骑士旋转大剑与弓骑兵切武器/风筝等行为。
- **RTS 指挥**：单击/框选、集火、攻击移动、移动、停止、坚守、冲锋、撤退；5 种阵型与 3 种姿态；小队与战斗群编制。
- **分层 AI 与士气**：阵营指挥官 → 战斗群 → 小队逐级决策（主攻、包抄、远程支援、预备队、防守），结合伤亡、侧翼压力等触发溃逃与重整。
- **模拟 LOD 与确定性**：按配额划分 L0/L1/L2 模拟精度；每类随机行为使用独立确定性种子流，同平台固定种子、固定 tick 的状态哈希可复现。
- **实例化渲染**：自定义 wgpu 实例化管线与 WESL 着色器，默认 GPU Compute 展开单位部件，支持 `CRAFT_RENDER=gpu` 回退旧 GPU 实例化打包与 `CRAFT_RENDER=cpu` 逐实体回退路径；表现层通过快照插值，不反向写入模拟状态。
- **开发与验收工具**：独立 GUI、兵种动作回归台、无头模拟 CLI、确定性指令回归台、回放录制/校验、浸泡测试与统一性能基准脚本。

## 工程结构

仓库为 Cargo workspace（`resolver = "3"`）：

| Crate | 职责 |
| --- | --- |
| `craft-core` | `UnitId` / `SquadId` / `TeamId`、数学库重导出（glam）、确定性 RNG（SplitMix64）、固定步长与 `TerrainQuery` 接口 |
| `craft-sim-kernel` | 纯 Rust 兵种目录/属性/克制/动作参数、伤害/弹道/散布与共享常量（不依赖 Bevy/渲染） |
| `craft-sim-api` | 模拟/表现共享契约：`SimSnapshot`/`SimEvent`/`TerrainPatch`/`SimConfig`/`UnitState` 等（不依赖 Bevy/渲染） |
| `craft-voxel` | 方块注册表、Chunk 存储、地形生成、网格化、DDA 射线与爆炸破坏 |
| `craft-spatial` | 动态单位空间哈希与统计信息 |
| `craft-nav` | `NavGrid` 导航网格、共享流场（Dial 算法）、A* 与区域分层规划器 |
| `craft-sim` | 权威模拟：单位/小队/阵型/战斗/索敌/弹道/火场/分离碰撞/分层 AI/快照/阶段计时 |
| `craft-game` | 场景配置（RON）、对局会话、规则与胜负、状态哈希、回放日志 |
| `craft-app` | Bevy 应用装配、相机输入、HUD、渲染层、`--anim-lab` 动作回归台（GUI 入口） |
| `craft-tools` | 无头模拟 CLI、`--command-lab` 指令回归台（不依赖 Bevy / 渲染层） |

```mermaid
flowchart TB
    app["craft-app<br/>GUI · 渲染 · 动作回归台"] --> game["craft-game<br/>场景 · 对局 · 回放"]
    app --> sim["craft-sim<br/>权威模拟"]
    tools["craft-tools<br/>无头 CLI · 指令回归台"] --> game
    tools --> sim
    game --> sim
    game --> voxel["craft-voxel"]
    sim --> nav["craft-nav"]
    sim --> spatial["craft-spatial"]
    sim --> kernel["craft-sim-kernel"]
    sim --> api["craft-sim-api"]
    api --> kernel
    kernel --> core["craft-core"]
    api --> core
    voxel --> core
    nav --> core
    spatial --> core
```

依赖边界：`craft-sim-kernel` / `craft-sim-api` 为纯 Rust 共享边界，不依赖 Bevy/渲染/winit；`craft-sim` 不依赖 Bevy/渲染；`craft-tools` 不依赖 Bevy；`craft-game` / `craft-tools` 与 GUI 共用同一套场景、规则和步进内核。

## 快速开始

### 环境要求

- Rust 工具链支持 **Edition 2024**（仓库验证版本：`rustc 1.100.1`）
- 图形界面需要支持 Vulkan / DX12 / Metal 的 GPU 与桌面环境；无头工具 `craft-tools` 不需要 GPU
- 界面中文优先读取系统中文字体；若出现中文缺字，可通过 `CRAFT_UI_FONT` 指定字体文件

### 运行图形界面

```bash
# 默认加载内置演示会战
cargo run --release -p craft-app

# 加载指定 RON 场景（10 万规模基准）
cargo run --release -p craft-app -- --scene scenes/alpha_100k.ron

# 加载场景并回放/录制指令日志
cargo run --release -p craft-app -- --scene scenes/alpha_100k.ron --replay replay.ron --record-replay out.ron
```

> 功能调试可用 dev profile（`cargo run -p craft-app`），但 **性能验收必须使用 `--release`**。release profile 启用 `lto = "thin"` 与 `codegen-units = 1`，首次全量构建耗时较长。

### 操作说明

| 输入 | 功能 |
| --- | --- |
| 左键点击 / 拖拽 | 选择蓝方单位；拖拽框选 |
| Shift + 左键 / 框选 | 加选 / 减选 |
| 右键地面 | 攻击移动（AttackMove） |
| Shift + 右键地面 | 移动（保持阵型） |
| 右键敌方单位 | 集火该目标 |
| `C` / `V` | 向光标位置冲锋 / 撤退 |
| `X` / `H` | 停止 / 坚守原地 |
| `F` | 切换阵型：横线 → 纵队 → 方阵 → 楔形 → 散兵 |
| `G` | 切换姿态：进攻 → 防守 → 停火 |
| `W` `A` `S` `D` / 方向键 | 平移相机（Shift 加速） |
| `Q` / `E` | 旋转相机 |
| `,` / `.` | 调整俯仰 |
| 鼠标滚轮 | 缩放（从单兵近景到战役全图） |
| `Space` | 暂停 / 继续 |
| `[` / `]` | 减速 / 加速（0.25×–4×） |
| `R` | 对局结束后重开 |
| `F12` | 截图保存到当前目录 |

窗口左上角 HUD 实时显示双方兵力与伤亡、模拟步数与耗时、选中数量、阵型/姿态、渲染 LOD 与实例数、AI 与投射物统计。

### 兵种动作回归台

```bash
cargo run --release -p craft-app -- --anim-lab
```

- `Q` / `E`（或左右方向键）：切换兵种
- `1`–`6`：待机 / 移动 / 转向 / 攻击 / 冲锋 / 技能
- `A` / `D` 旋转镜头，`W` / `S` 俯仰，滚轮缩放
- `Space` 暂停，`R` 重置动作，`X` 切换弓/短剑，`[` / `]` 调速

支持通过环境变量预设初始状态，便于脚本化截图与回归（如 `CRAFT_LAB_KIND`、`CRAFT_LAB_ACTION`、`CRAFT_LAB_WEAPON`、`CRAFT_LAB_SWAP`、`CRAFT_LAB_TIME`、`CRAFT_LAB_CAM_*`，详见 `crates/craft-app/src/anim_lab.rs` 顶部注释）。

## 无头工具 `craft-tools`

`craft-tools` 不依赖 Bevy/渲染层，用于自动化测试、确定性校验、浸泡测试与性能基准。

```bash
cargo build --release -p craft-tools

# 无头运行 10 万单位场景 200 tick，输出 JSON 报告
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 200 \
  --report target/perf-bench/100k.json

# 覆盖随机种子并校验状态哈希（不一致返回非零退出码）
target/release/craft-tools --headless --scene scenes/alpha_10k.ron --ticks 200 \
  --seed 42 --expect-hash 0x30e917f82dc33578

# 浸泡测试：检查实体泄漏、内存增长与不变量
target/release/craft-tools --headless --scene scenes/alpha_100k.ron --ticks 2000 \
  --soak --sample-interval 100 --report target/perf-bench/soak.json

# 单位指令回归台（确定性微场景，验证服从性/隔离性/稳定性）
target/release/craft-tools --command-lab --report target/perf-bench/command-lab.json
```

无头模式主要选项：

| 选项 | 说明 |
| --- | --- |
| `--headless --scene <FILE>` | 必填，加载 RON 场景并运行无头模拟 |
| `--ticks <N>` | 最多推进的模拟步数（默认 1000） |
| `--seed <S>` | 覆盖场景随机种子（十进制或 `0x` 十六进制） |
| `--report <FILE>` | 写入 JSON 报告（同时输出到标准输出） |
| `--replay <FILE>` / `--record-replay <FILE>` | 加载回放日志 / 录制本次应用的回放指令 |
| `--expect-hash <HEX>` | 校验结束状态哈希 |
| `--soak` / `--sample-interval <N>` | 浸泡模式与采样间隔（默认 100 tick） |
| `--help` | 查看帮助 |

JSON 报告包含：`tick_ms`（avg/p50/p95/p99/max）、`stage_ms`（`ai` / `acquire` / `movement` / `separation` / `combat` / `projectile` / `snapshot`）、`wall_ms`、`build_ms`、`rss_kb`、`state_hash`、`alive_units`、`alive_by_kind`（9 槽固定顺序：剑士、弓手、骑兵、炮兵、高抛弓手、长矛兵、玫瑰骑士、弓骑兵、火油投手）、`alive_by_state`、`lod_counts`、`ai_*` 以及可选的 `soak` 报告等字段。Windows 下可执行文件为 `target\release\craft-tools.exe`。

> 确定性承诺为**同平台同种子可复现**；不同 CPU 架构/平台间浮点结果可能存在差异，因此 `state_hash` 不可跨平台直接比较。

## 内置场景

场景全部由 RON 数据驱动（`SceneConfig`：地图种子与尺寸、阵营配色、LOD 配额、胜利条件、部署与初始指令），新增战斗只需添加场景文件：

```bash
cargo run --release -p craft-app -- --scene scenes/alpha_100k_all_kinds.ron
```

| 场景文件 | 总兵力 | 地图 | 说明 |
| --- | ---: | --- | --- |
| `scenes/alpha_10k.ron` | 10,000 | 256×256 | 快速基准与烟测 |
| `scenes/alpha_100k.ron` | 100,000 | 512×512 | 10 万规模标准基准 |
| `scenes/alpha_100k_all_kinds.ron` | 100,864 | 512×512 | 包含全部 9 个兵种 |
| `scenes/alpha_300k.ron` | 300,000 | 1536×512 | 30 万高量级基准（非正方形地图） |
| `scenes/alpha_500k.ron` | 500,000 | 2560×512 | 50 万压力基准（非正方形地图） |
| `scenes/*_demo.ron` | 小规模 | 32×32–64×64 | 兵种机制与克制演示：弓手齐射、高抛齐射、骑兵冲锋、长矛方阵反骑、弓骑兵骑射、火油投手、玫瑰骑士（冲阵/破阵/旋转大剑）、马叉弓三角克制综合演示 |

## 性能验证与验收

性能基准统一使用 `--release` 构建：

```bash
# macOS / Linux：构建 + headless 10k/100k + GUI 远景/近景采样 + 阈值校验
scripts/perf_bench.sh

# 可选高量级 300k/500k 与重复运行 state_hash 校验
TICKS=200 SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 VERIFY_HASH=1 scripts/perf_bench.sh
```

```powershell
# Windows 等价脚本
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1
powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -Ticks 200 -HighScales -VerifyHash
```

脚本输出到 `target/perf-bench/`，汇总在 `summary.json`（含指标阈值与 `passed` / `failures`）；GUI 采样可通过 `CRAFT_PERF_LOG=1` 输出 `[perf] fps=... sim_ms=... pack_ms=... lod=[L0,L1,L2]` 日志。阈值见 [docs/performance.md](docs/performance.md)，各平台实测基线按 [docs/perf/README.md](docs/perf/README.md) 规范逐条保存在 `docs/perf/records/`，可用 `python3 scripts/perf_records.py check` 校验、`python3 scripts/perf_records.py list` 查看索引。

M2 验收回归（AS-02 十万单位对局、AS-08 确定性、AS-07 浸泡）：

```bash
scripts/m2_acceptance.sh
# 完整 50,000 步浸泡
CRAFT_FULL_SOAK=1 scripts/m2_acceptance.sh
```

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `CRAFT_UI_FONT` | 指定界面中文字体文件路径 |
| `CRAFT_PERF_LOG=1` | GUI 每 2 秒输出一行 `[perf]` 性能日志 |
| `CRAFT_PROFILE=1` | GUI 每 2 秒额外输出一行 `[profile]` CPU/GPU 细粒度剖析（不改变 `[perf]` 格式） |
| `CRAFT_PROFILE_ABLATE=compute\|draw\|units` | 配合 `CRAFT_PROFILE=1` 的 GPU 对照消融，仅用于定位成本 |
| `CRAFT_PROFILE_GPU_STRIDE=N` | GPU timestamp 采样间隔帧数（默认 60） |
| `CRAFT_RENDER=compute` | 显式启用 GPU Compute 部件展开（默认路径，等价未设置） |
| `CRAFT_RENDER=gpu` | 回退旧 GPU 实例化打包路径 |
| `CRAFT_RENDER=cpu` / `CRAFT_CPU_RENDER=1` | 关闭 GPU 实例化，走逐实体 CPU 回退渲染路径 |
| `CRAFT_SIM_WORKERS=1\|2\|4\|8` | 模拟阶段并行物理 worker 数（默认 4，不影响确定性结果） |
| `CRAFT_CAM_FOCUS_X` / `_Y` / `_Z`、`CRAFT_CAM_YAW`、`CRAFT_CAM_PITCH`、`CRAFT_CAM_DIST` | 覆盖初始相机焦点、朝向、俯仰与视距 |
| `CRAFT_SCREENSHOT`、`CRAFT_SCREENSHOT_FRAME`、`CRAFT_SCREENSHOT_MIN_SECONDS` | 自动截图到指定路径后退出（用于 GUI 采样/验收） |
| `CRAFT_LAB_KIND` / `CRAFT_LAB_ACTION` / `CRAFT_LAB_WEAPON` / `CRAFT_LAB_SWAP` / `CRAFT_LAB_TIME` / `CRAFT_LAB_CAM_*` | 动作回归台初始状态与相机预设 |

## 测试

提交前建议在仓库根目录执行（`--offline` 适用于依赖已缓存的环境，可省略）：

```bash
cargo test --offline --workspace
cargo clippy --offline -p craft-sim -p craft-app -p craft-game --all-targets
git diff --check
```

测试分布：

- `craft-sim/tests/sim_tests/`：属性/移动/近战/远程/分离/阵型、确定性、导航与视线、弹道、火油投手、弓骑兵、玫瑰骑士、AI 与动量、LOD 与快照等集成测试；模块内另有单元测试（弹道、阵型、兵种目录、流场等）
- `craft-nav` / `craft-spatial` / `craft-voxel` / `craft-core`：`src/tests.rs` 或模块内单测
- `craft-app`：`game_tests.rs`、`render/instancing_tests.rs` 及各模块测试（相机、输入、动画等）
- `craft-tools`：`tests/headless_cli.rs`、`tests/command_lab.rs`

## 文档

- [docs/requirements.md](docs/requirements.md)：项目需求文档（PRD），含功能需求、性能预算、架构约束、验收场景与风险
- [docs/performance.md](docs/performance.md)：性能验证方法、基准脚本、默认阈值、release profile 评估与 Windows 排查步骤
- [docs/perf/README.md](docs/perf/README.md)：性能基线记录规范（`docs/perf/records/` 逐条独立记录、`docs/perf/baselines/` 机器可读 JSON 快照、模板 `docs/perf/TEMPLATE.md` 与校验脚本）
- [docs/agent-automation.md](docs/agent-automation.md)：`craft-rs-agent` GitHub App、PR 评论命令与自托管 Actions Runner 配置说明
- [docs/design/ecs-v3.md](docs/design/ecs-v3.md)：Bevy ECS v3 模拟侧重设计 RFC（Phase 0 骨架、组件矩阵、确定性契约与 Phase 1 A/B 方案）

# 主线后续 issue 草稿（源自 Bevy v2 验证）

- 日期：2026-12-24
- 来源：#71 / `v2/bevy-poc @ a8ba0b1` / [v2 Go/No-Go 决策](v2-go-no-go-decision.md)
- 说明：以下为建议在主线独立立项的 issue 草稿，**不在本验证分支直接修改 `main`**；具体优先级由主线排期决定。

---

## 草案 1：在主线引入共享纯 Rust 模拟内核/API 边界

**建议标题**：`refactor(sim): 将兵种目录/伤害/弹道与快照契约收敛为共享纯 Rust crate`

**标签建议**：`refactor`, `simulation`, `architecture`, `P2`

**背景**

Bevy v2 验证分支已将模拟共享边界拆为两个纯 Rust crate：

- `craft-sim-kernel`：兵种目录/属性/伤害/克制/弹道/常量；
- `craft-sim-api`：`SimSnapshot`/`SimEvent`/`TerrainPatch`/`SimConfig`/`UnitState` 等契约。

验证结果表明：该边界可被无头工具、模拟与 GUI 共用，不引入 Bevy/渲染/winit 依赖，并可通过旧模式哈希回归保持语义不变。

**范围**

- 评估并（分步）把上述共享 crate 回流主线，先让 `craft-sim` 通过 re-export 保持 API 兼容；
- 统一 `craft-game`/`craft-app`/`craft-tools` 对兵种目录、伤害、弹道与快照/事件类型的引用；
- 依赖边界检查：纯内核/API crate 不得依赖 Bevy、render、winit、wgpu。

**非目标**

- 不引入 Bevy ECS 到主线模拟；
- 不改变玩法数值、事件顺序、回放格式或确定性哈希语义（除必要的显式版本变更）。

**验收**

- `cargo tree` 依赖检查通过；
- 现有单测/回归台全部通过，保留旧模式/已有场景基准哈希；
- 文档说明 crate 职责、共享契约与禁止依赖；
- 后续新增兵种/能力只需改目录/内核，不再扩散到多个镜像定义。

---

## 草案 2：为确定性哈希增加跨进程回归与状态哈希纪律

**建议标题**：`test(determinism): 增加跨进程 state_hash 回归与哈希字段准入检查`

**标签建议**：`testing`, `determinism`, `ci`, `P1`

**背景**

Windows 首轮验证发现 prod-full `state_hash` 跨进程不一致，根因是 `ai_stats.last_us/max_us` 墙钟计时被写入 store digest；同进程单测无法捕获该类问题。随后 macOS/Windows 跨进程与 worker/executor/arch 矩阵复测均通过。

**范围**

- 新增跨进程确定性测试（至少两个独立进程同配置运行，比较最终 `state_hash` 与关键事件计数）；
- 在 CI 中按平台执行确定性矩阵：至少 `workers 1/4`、`single/multi`、`direct/dataflow`（可先在无头工具/探针落地）；
- 明确状态哈希准入原则：墙钟耗时/遥测、指针地址、随机哈希表迭代顺序不得进入权威 digest；逻辑状态/计数必须进入；
- 记录平台内哈希基线；跨平台浮点差异按平台分别记录，不作跨平台逐位一致门禁（除非产品另行要求）。

**验收**

- 跨进程测试在重复运行/重排调度下稳定通过；
- 若故意把墙钟字段加入哈希，回归测试能失败；
- CI/文档记录平台基准与复现命令；
- 不影响 gameplay 事件与已有回归哈希（除显式记录版本变化）。

---

## 草案 3：快照/事件桥契约与缓冲复用规范

**建议标题**：`fix(bridge): 固化快照/事件缓冲复用与纯 Table 导出契约`

**标签建议**：`gui`, `bridge`, `performance`, `bug-prevention`, `P2`

**背景**

- Windows 首轮验证中 GUI 爆炸/阵亡统计放大与白色特效簇来自 v2 worker 复用 `events` 缓冲未先清空（历史事件逐 tick 累积）；
- 后续优化已证明纯 Table 快照查询、SnapshotProjector 快路径、事件/投射物/火场缓冲复用可显著降低 GUI worker 开销；
- 这些属于跨模拟/表现桥的通用契约风险，不绑定 Bevy 架构。

**范围**

- 审计 `SimWorker`/`RecycledBuffers`/快照导出函数：所有复用缓冲必须明确所有权并在写入前清空/覆盖；
- 对 `snapshot_native_events` / `snapshot_native_projectiles` / `snapshot_native_fire_patches` 等接口补充幂等/清空回归测试；
- 文档化 GUI 桥契约：快照按稳定 SimId/纯 Table 列切片导出、投影层快路径、事件消费者不得依赖历史累积；
- 视收益将验证有效的快路径（如 Idle 分支跳过目录查询）回流主线 `craft-app` 投影层。

**非目标**

- 不改变渲染协议或引入 Bevy 到模拟 crate；
- 不为单次优化改变玩法状态/快照语义。

**验收**

- 回归测试覆盖“复用缓冲已有旧事件/旧快照时输出只包含当前 tick 数据”；
- 真实 GUI 100k/300k 冒烟计数与伤亡一致、无重复特效异常；
- 记录优化前后 `sim_ms`/`pack_ms` 与截图验证，不退化既有测试。

# 确定性与状态哈希纪律

- 关联 issue：#90
- 适用范围：`craft-sim` / `craft-game` / `craft-tools` / `craft-app`

## 1. 验收口径

- 固定 tick 频率（默认 32Hz）、固定场景种子下，**同平台内**重复运行、不同独立进程、不同物理 worker 数（`CRAFT_SIM_WORKERS=1/2/4/8`）必须产生逐位一致的 `state_hash` 与关键逻辑计数；
- 跨平台（macOS / Windows / Linux）因浮点指令/数学库差异，哈希数值可按平台分别记录，不作为当前跨平台逐位一致门禁；
- 若未来需要跨平台回放/联机，应另行设计确定性数值/定点方案，不与本次纪律混用。

## 2. 状态哈希准入规则

`state_hash`（含 `GameSession::state_hash` 与模拟 store digest）只能包含**逻辑模拟状态**：

- 应包含：tick/seed、阵营存活/伤亡统计、地形版本/方块变化计数、单位位置/朝向/HP/士气/状态/武器/灼烧/技能进度、投射物/火场、逻辑 AI 计数（decisions / orders_issued）、确定性事件顺序等；
- 不得包含：墙钟耗时（`tick_ms`/`stage_ms`/`ai_stats.last_us/max_us` 等遥测）、指针地址、线程/调度 ID、`HashMap` 随机迭代顺序、未稳定排序的并行输出顺序；
- 复用缓冲写入前必须显式清空/覆盖，事件流不得跨 tick 累积历史事件；并行阶段归约必须按固定分片/SimId 顺序进行。

## 3. 回归覆盖

- `crates/craft-tools/tests/headless_cli.rs::headless_cli_cross_process_worker_matrix_is_deterministic`：以独立进程运行 `alpha_10k`（超过移动/分离并行阈值），覆盖 `CRAFT_SIM_WORKERS=1/4` 各两次，校验哈希与 deaths/explosions/alive_units 一致；
- `crates/craft-game/src/session.rs::stage_profiling_telemetry_does_not_change_state_hash`：开启/关闭阶段耗时采样，逻辑状态哈希必须相同；
- 既有 `headless_cli_emits_json_report_and_is_deterministic`、`fixed_seed_runs_are_deterministic_and_seed_sensitive`、`craft-sim` 并行/分离确定性测试继续作为基线。

## 4. 复现

```bash
cargo test -p craft-tools --test headless_cli
cargo test -p craft-game stage_profiling_telemetry_does_not_change_state_hash

CRAFT_SIM_WORKERS=1 cargo run --release -p craft-tools -- --headless --scene scenes/alpha_10k.ron --ticks 200
CRAFT_SIM_WORKERS=4 cargo run --release -p craft-tools -- --headless --scene scenes/alpha_10k.ron --ticks 200
```

两次命令的 `state_hash` 应一致；`tick_ms` / `stage_ms` 等耗时字段允许随环境变化。

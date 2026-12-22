#!/usr/bin/env bash
# Craft-rs M2 Alpha 验收回归脚本：
#   AS-02：10 万单位阵线对抗 + 分层 AI + 炮兵，5 分钟模拟时间内完成交战/伤亡/溃逃/胜负并满足第 5 章单步预算；
#   AS-08：固定种子运行一致性（状态哈希 + --expect-hash 校验）；
#   AS-07：32 Hz 浸泡冒烟（一致性校验、实体无泄漏、内存增长受限）；CRAFT_FULL_SOAK=1 时运行 50,000 步完整浸泡。
#
# 用法：scripts/m2_acceptance.sh
# 环境变量：
#   CRAFT_BIN          指定可执行文件（默认 target/debug/craft-tools）
#   CRAFT_OUT_DIR      报告输出目录（默认 target/m2-acceptance）
#   CRAFT_SCENE        基准场景（默认 scenes/alpha_100k.ron）
#   CRAFT_AS02_TICKS   AS-02 最大步数（默认 9600，即 32 Hz 下 5 分钟）
#   CRAFT_DET_TICKS    确定性回归步数（默认 300）
#   CRAFT_SOAK_TICKS   浸泡冒烟步数（默认 1000）
#   CRAFT_FULL_SOAK=1  运行 AS-07 的 50,000 步完整浸泡（耗时较长）
#
# 说明：AS-02 的 GUI 60 FPS 验收通过 `CRAFT_PERF_LOG=1 craft-app --scene scenes/alpha_100k.ron` 观测；
# 本脚本聚焦无头模拟正确性与单步性能预算。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BIN="${CRAFT_BIN:-target/debug/craft-tools}"
OUT_DIR="${CRAFT_OUT_DIR:-target/m2-acceptance}"
SCENE="${CRAFT_SCENE:-scenes/alpha_100k.ron}"
AS02_TICKS="${CRAFT_AS02_TICKS:-9600}"
DET_TICKS="${CRAFT_DET_TICKS:-300}"
SOAK_TICKS="${CRAFT_SOAK_TICKS:-1000}"
if [[ "${CRAFT_FULL_SOAK:-0}" == "1" ]]; then
  SOAK_TICKS=50000
fi
mkdir -p "$OUT_DIR"

if [[ ! -x "$BIN" ]]; then
  echo "[build] cargo build --offline --bin craft-tools"
  cargo build --offline --bin craft-tools
fi

echo "== AS-02：10 万单位阵线对抗（最多 ${AS02_TICKS} tick） =="
"$BIN" --headless --scene "$SCENE" --ticks "$AS02_TICKS" --report "$OUT_DIR/as02_battle.json" >/dev/null
python3 - "$OUT_DIR/as02_battle.json" <<'PY'
import json
import sys

report = json.load(open(sys.argv[1]))
errors = []


def check(cond, msg):
    if not cond:
        errors.append(msg)


initial = sum(t["initial"] for t in report["teams"])
casualties = sum(t["casualties"] for t in report["teams"])
tick_hz = report["tick_hz"]
ticks_run = report["ticks_run"]

check(tick_hz == 32, f"tick_hz={tick_hz} 应为 32")
check(ticks_run > 0, "必须实际推进模拟步")
check(report["winner"] is not None, "5 分钟模拟时间内必须分出胜负")
check(
    ticks_run <= report["ticks_requested"]
    and ticks_run / tick_hz <= 300.0,
    f"对局在 {ticks_run} tick（{ticks_run / max(tick_hz, 1):.1f}s）结束，超出 5 分钟模拟时间上限",
)
check(report["deaths"] > 0, "必须产生伤亡")
check(
    len(report["teams"]) >= 2 and all(t["casualties"] > 0 for t in report["teams"]),
    f"交战双方均应有伤亡：{report['teams']}",
)
check(
    initial > 0 and casualties >= 0.5 * initial,
    f"完整会战应造成大规模伤亡：casualties={casualties} initial={initial}",
)
check(
    report["routing_squads"] > 0 or report["alive_by_state"][3] > 0,
    f"应出现溃逃：routing_squads={report['routing_squads']} alive_by_state={report['alive_by_state']}",
)
check(report["ai_decisions"] > 0, "分层 AI 必须产生决策")
check(report["ai_orders_issued"] > 0, "分层 AI 必须下发小队指令")
check(
    report["tick_ms"]["avg"] <= 20.0,
    f"10 万档单步模拟均值 {report['tick_ms']['avg']:.2f} ms 超出第 5 章预算 20 ms",
)
check(
    report["ai_max_ms"] <= 20.0,
    f"AI 单批决策最大耗时 {report['ai_max_ms']:.2f} ms 超出单步预算 20 ms",
)

if errors:
    for err in errors:
        print(f"  [FAIL] {err}")
    sys.exit(1)

tick = report["tick_ms"]
print(
    f"  [PASS] winner=team {report['winner']}, ticks_run={ticks_run}"
    f"（{ticks_run / tick_hz:.1f}s 模拟时间）, deaths={report['deaths']}"
    f"（{casualties}/{initial} 伤亡）, routing_squads={report['routing_squads']}"
)
print(
    f"  [PASS] tick_ms avg={tick['avg']:.2f} p50={tick['p50']:.2f}"
    f" p95={tick['p95']:.2f} p99={tick['p99']:.2f} max={tick['max']:.2f}"
    f"（预算 avg ≤ 20 ms）, ai_decisions={report['ai_decisions']}"
    f" ai_orders_issued={report['ai_orders_issued']} ai_max_ms={report['ai_max_ms']:.2f}"
)
PY

echo "== AS-08：固定种子确定性（${DET_TICKS} tick 两次运行哈希一致） =="
"$BIN" --headless --scene "$SCENE" --ticks "$DET_TICKS" --report "$OUT_DIR/det_a.json" >/dev/null
"$BIN" --headless --scene "$SCENE" --ticks "$DET_TICKS" --report "$OUT_DIR/det_b.json" >/dev/null
python3 - "$OUT_DIR/det_a.json" "$OUT_DIR/det_b.json" <<'PY'
import json
import sys

a = json.load(open(sys.argv[1]))
b = json.load(open(sys.argv[2]))
errors = []
if a["ticks_run"] != b["ticks_run"]:
    errors.append(f"两次运行步数不一致：{a['ticks_run']} vs {b['ticks_run']}")
if a["state_hash"] != b["state_hash"]:
    errors.append(f"两次运行状态哈希不一致：{a['state_hash']} vs {b['state_hash']}")
if errors:
    for err in errors:
        print(f"  [FAIL] {err}")
    sys.exit(1)
print(f"  [PASS] ticks_run={a['ticks_run']}, state_hash={a['state_hash']}")
PY
HASH="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["state_hash"])' "$OUT_DIR/det_a.json")"
"$BIN" --headless --scene "$SCENE" --ticks "$DET_TICKS" --expect-hash "$HASH" \
  --report "$OUT_DIR/det_expect.json" >/dev/null
echo "  [PASS] --expect-hash $HASH 校验通过"

echo "== AS-07：32 Hz 浸泡（${SOAK_TICKS} tick，每 100 tick 采样） =="
"$BIN" --headless --scene "$SCENE" --ticks "$SOAK_TICKS" --soak --sample-interval 100 \
  --report "$OUT_DIR/soak.json" >/dev/null
python3 - "$OUT_DIR/soak.json" "$SOAK_TICKS" <<'PY'
import json
import sys

report = json.load(open(sys.argv[1]))
expected_ticks = int(sys.argv[2])
soak = report.get("soak")
errors = []
if soak is None:
    print("  [FAIL] 报告缺少 soak 字段")
    sys.exit(1)
if report["ticks_run"] != expected_ticks:
    errors.append(f"浸泡运行步数 {report['ticks_run']} != 请求 {expected_ticks}")
if not soak["passed"]:
    errors.append("soak.passed 不为 true")
if soak["invariant_errors"]:
    errors.append(f"存在一致性校验错误：{soak['invariant_errors'][:3]}")
if soak["entity_leak"]:
    errors.append(
        f"实体泄漏：units {soak['slots_start']['unit_slots']} -> {soak['slots_end']['unit_slots']},"
        f" squads {soak['slots_start']['squad_slots']} -> {soak['slots_end']['squad_slots']}"
    )
if not soak["memory_checked"]:
    errors.append("未能读取进程内存")
elif (
    soak["memory_growth_kb"] is None
    or soak["memory_growth_kb"] > soak["memory_growth_limit_kb"]
):
    errors.append(
        f"内存增长超出限制：growth={soak['memory_growth_kb']} KB"
        f" limit={soak['memory_growth_limit_kb']} KB"
    )
if errors:
    for err in errors:
        print(f"  [FAIL] {err}")
    sys.exit(1)
print(
    f"  [PASS] ticks_run={report['ticks_run']}, samples={len(soak['samples'])}"
    f", invariant_errors=0, entity_leak=false"
)
print(
    f"  [PASS] rss_start={soak['memory_start_kb']} KB end={soak['memory_end_kb']} KB"
    f" growth={soak['memory_growth_kb']} KB (limit {soak['memory_growth_limit_kb']} KB)"
    f" alive_end={soak['alive_end']}"
)
PY

echo "全部 M2 验收检查通过，报告输出目录：$OUT_DIR"

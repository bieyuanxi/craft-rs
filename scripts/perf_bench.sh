#!/usr/bin/env bash
# Craft-rs macOS/Linux 性能基准脚本（release 构建 + headless 10k/100k + 可选 GUI 打包/帧率采样）。
#
# 用法：
#   scripts/perf_bench.sh
#   TICKS=400 SKIP_BUILD=1 scripts/perf_bench.sh
#   SKIP_GUI=1 scripts/perf_bench.sh
#
# 输出：
#   target/perf-bench/10k.json / 100k.json   headless 原始报告（含 tick_ms/state_hash/rss_kb）
#   target/perf-bench/gui_perf.log           GUI CRAFT_PERF_LOG=1 采样日志（可选）
#   target/perf-bench/summary.json           汇总报告（含阈值校验结果）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TICKS="${TICKS:-200}"
OUT_DIR="${OUT_DIR:-$ROOT/target/perf-bench}"
SKIP_BUILD="${SKIP_BUILD:-0}"
SKIP_GUI="${SKIP_GUI:-0}"
GUI_FRAMES="${GUI_FRAMES:-360}"
MAX_10K_AVG_MS="${MAX_10K_AVG_MS:-8.0}"
MAX_100K_AVG_MS="${MAX_100K_AVG_MS:-40.0}"
MAX_100K_P95_MS="${MAX_100K_P95_MS:-55.0}"
MAX_GUI_PACK_MS="${MAX_GUI_PACK_MS:-50.0}"
MIN_GUI_FPS="${MIN_GUI_FPS:-20.0}"

BIN="${CRAFT_BIN:-$ROOT/target/release/craft-app}"
if [[ -f "${BIN}.exe" ]]; then
  BIN="${BIN}.exe"
fi
mkdir -p "$OUT_DIR"

if [[ "$SKIP_BUILD" != "1" ]]; then
  echo "[perf] cargo build --release --offline --bin craft-app"
  cargo build --release --offline --bin craft-app
fi
if [[ ! -x "$BIN" && ! -f "$BIN" ]]; then
  echo "未找到 release 可执行文件：$BIN" >&2
  exit 1
fi

run_headless() {
  local label="$1"
  local scene="$2"
  local report="$OUT_DIR/${label}.json"
  echo "[perf] headless ${label} ticks=${TICKS}"
  "$BIN" --headless --scene "$scene" --ticks "$TICKS" --report "$report" >/dev/null
}

run_headless 10k "$ROOT/scenes/alpha_10k.ron"
run_headless 100k "$ROOT/scenes/alpha_100k.ron"

GUI_LOG="$OUT_DIR/gui_perf.log"
rm -f "$GUI_LOG" "$OUT_DIR/gui_100k.png"
if [[ "$SKIP_GUI" != "1" ]]; then
  echo "[perf] GUI 采样 alpha_100k frames=${GUI_FRAMES} min_seconds=2.5（CRAFT_PERF_LOG=1）"
  CRAFT_PERF_LOG=1 \
  CRAFT_SCREENSHOT="$OUT_DIR/gui_100k.png" \
  CRAFT_SCREENSHOT_FRAME="$GUI_FRAMES" \
  CRAFT_SCREENSHOT_MIN_SECONDS=2.5 \
    "$BIN" --scene "$ROOT/scenes/alpha_100k.ron" >/dev/null 2>"$GUI_LOG" &
  gui_pid=$!
  (
    sleep 120
    kill "$gui_pid" 2>/dev/null || true
  ) &
  watchdog_pid=$!
  wait "$gui_pid" 2>/dev/null || true
  kill "$watchdog_pid" 2>/dev/null || true
  wait "$watchdog_pid" 2>/dev/null || true
fi

python3 - "$OUT_DIR" "$GUI_LOG" "$TICKS" "$GUI_FRAMES" \
  "$MAX_10K_AVG_MS" "$MAX_100K_AVG_MS" "$MAX_100K_P95_MS" \
  "$MAX_GUI_PACK_MS" "$MIN_GUI_FPS" "$SKIP_GUI" <<'PY'
import json
import os
import re
import platform
import sys
from datetime import datetime

out_dir, gui_log, ticks, gui_frames, max_10k, max_100k, max_100k_p95, max_pack, min_fps, skip_gui = sys.argv[1:11]
ticks = int(ticks)
gui_frames = int(gui_frames)
max_10k = float(max_10k)
max_100k = float(max_100k)
max_100k_p95 = float(max_100k_p95)
max_pack = float(max_pack)
min_fps = float(min_fps)
skip_gui = skip_gui == "1"

def load_scene(label):
    raw = json.load(open(os.path.join(out_dir, f"{label}.json")))
    t = raw["tick_ms"]
    return {
        "scene": raw["scene"],
        "ticks": raw["ticks_run"],
        "build_ms": raw["build_ms"],
        "wall_ms": raw["wall_ms"],
        "tick_avg_ms": t["avg"],
        "tick_p50_ms": t["p50"],
        "tick_p95_ms": t["p95"],
        "tick_p99_ms": t["p99"],
        "tick_max_ms": t["max"],
        "rss_kb": raw.get("rss_kb"),
        "state_hash": raw["state_hash"],
        "alive_units": raw["alive_units"],
        "ai_max_ms": raw["ai_max_ms"],
    }

perf_re = re.compile(
    r"^\[perf\]\s+fps=([\d.]+)\s+units=(\d+)\s+inst=(\d+)\s+lod=\[([^\]]*)\]\s+sim_ms=([\d.]+)\s+pack_ms=([\d.]+)\s+tick=(\d+)"
)
gui = None
if not skip_gui and os.path.exists(gui_log):
    samples = []
    with open(gui_log, encoding="utf-8", errors="replace") as f:
        for line in f:
            m = perf_re.match(line.strip())
            if not m:
                continue
            samples.append({
                "fps": float(m.group(1)),
                "units": int(m.group(2)),
                "instances": int(m.group(3)),
                "lod": [int(x.strip()) for x in m.group(4).split(",")],
                "sim_ms": float(m.group(5)),
                "pack_ms": float(m.group(6)),
                "tick": int(m.group(7)),
            })
    if samples:
        last = samples[-1]
        gui = {
            "frames": gui_frames,
            "fps": last["fps"],
            "sim_ms": last["sim_ms"],
            "pack_ms": last["pack_ms"],
            "instances": last["instances"],
            "units": last["units"],
            "lod": last["lod"],
            "samples": samples,
        }

s10 = load_scene("10k")
s100 = load_scene("100k")
failures = []
if s10["tick_avg_ms"] > max_10k:
    failures.append(f"10k tick_avg_ms={s10['tick_avg_ms']:.2f} 超过阈值 {max_10k:.2f}")
if s100["tick_avg_ms"] > max_100k:
    failures.append(f"100k tick_avg_ms={s100['tick_avg_ms']:.2f} 超过阈值 {max_100k:.2f}")
if s100["tick_p95_ms"] > max_100k_p95:
    failures.append(f"100k tick_p95_ms={s100['tick_p95_ms']:.2f} 超过阈值 {max_100k_p95:.2f}")
if gui:
    if gui["pack_ms"] > max_pack:
        failures.append(f"GUI pack_ms={gui['pack_ms']:.2f} 超过阈值 {max_pack:.2f}")
    if gui["fps"] < min_fps:
        failures.append(f"GUI fps={gui['fps']:.1f} 低于阈值 {min_fps:.1f}")
elif not skip_gui:
    failures.append("GUI 未采集到 [perf] 日志（请检查显示环境，或显式使用 SKIP_GUI=1）")

summary = {
    "timestamp": datetime.now().astimezone().isoformat(),
    "platform": platform.platform(),
    "machine": platform.node(),
    "profile": "release",
    "ticks": ticks,
    "binary": os.path.join("target", "release", "craft-app"),
    "scenes": {"10k": s10, "100k": s100},
    "gui": gui,
    "thresholds": {
        "max_10k_avg_ms": max_10k,
        "max_100k_avg_ms": max_100k,
        "max_100k_p95_ms": max_100k_p95,
        "max_gui_pack_ms": max_pack,
        "min_gui_fps": min_fps,
    },
    "passed": not failures,
    "failures": failures,
}
with open(os.path.join(out_dir, "summary.json"), "w", encoding="utf-8") as f:
    json.dump(summary, f, ensure_ascii=False, indent=2)

print(f"[perf] 10k  avg={s10['tick_avg_ms']:.2f}ms p95={s10['tick_p95_ms']:.2f}ms max={s10['tick_max_ms']:.2f}ms rss={s10['rss_kb']}KB hash={s10['state_hash']}")
print(f"[perf] 100k avg={s100['tick_avg_ms']:.2f}ms p95={s100['tick_p95_ms']:.2f}ms max={s100['tick_max_ms']:.2f}ms rss={s100['rss_kb']}KB hash={s100['state_hash']}")
if gui:
    print(f"[perf] GUI  fps={gui['fps']:.1f} sim_ms={gui['sim_ms']:.2f} pack_ms={gui['pack_ms']:.2f} inst={gui['instances']} samples={len(gui['samples'])}")
else:
    print("[perf] GUI 未采集到 [perf] 日志（可检查显示环境或使用 SKIP_GUI=1）")
print(f"[perf] 汇总：{os.path.join(out_dir, 'summary.json')}")
if failures:
    for item in failures:
        print(f"[perf][FAIL] {item}")
    sys.exit(1)
print("[perf][PASS] 性能烟测通过")
PY

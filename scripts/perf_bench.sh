#!/usr/bin/env bash
# Craft-rs macOS/Linux 性能基准脚本（release 构建 + headless 10k/100k + 可选 300k/500k + GUI 采样）。
#
# 用法：
#   scripts/perf_bench.sh
#   TICKS=400 SKIP_BUILD=1 scripts/perf_bench.sh
#   SKIP_GUI=1 scripts/perf_bench.sh
#   SKIP_BUILD=1 SKIP_GUI=1 HIGH_SCALES=1 scripts/perf_bench.sh
#   SKIP_BUILD=1 SKIP_GUI=1 VERIFY_HASH=1 scripts/perf_bench.sh
#
# 输出：
#   target/perf-bench/10k.json / 100k.json       headless 原始报告（含 tick_ms/stage_ms/state_hash/rss_kb）
#   target/perf-bench/300k.json / 500k.json      高量级基准报告（HIGH_SCALES=1 时生成）
#   target/perf-bench/gui_default_perf.log       默认远景 GUI 采样日志（可选）
#   target/perf-bench/gui_closeup_perf.log       固定近景 GUI 采样日志（可选）
#   target/perf-bench/summary.json               汇总报告（含阈值校验结果）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TICKS="${TICKS:-200}"
OUT_DIR="${OUT_DIR:-$ROOT/target/perf-bench}"
SKIP_BUILD="${SKIP_BUILD:-0}"
SKIP_GUI="${SKIP_GUI:-0}"
HIGH_SCALES="${HIGH_SCALES:-0}"
VERIFY_HASH="${VERIFY_HASH:-0}"
GUI_FRAMES="${GUI_FRAMES:-360}"
MAX_10K_AVG_MS="${MAX_10K_AVG_MS:-8.0}"
MAX_100K_AVG_MS="${MAX_100K_AVG_MS:-40.0}"
MAX_100K_P95_MS="${MAX_100K_P95_MS:-55.0}"
MAX_GUI_PACK_MS="${MAX_GUI_PACK_MS:-50.0}"
MAX_GUI_CLOSEUP_PACK_MS="${MAX_GUI_CLOSEUP_PACK_MS:-30.0}"
MIN_GUI_FPS="${MIN_GUI_FPS:-20.0}"

TOOLS_BIN="${CRAFT_TOOLS_BIN:-${CRAFT_BIN:-$ROOT/target/release/craft-tools}}"
GUI_BIN="${CRAFT_GUI_BIN:-${CRAFT_BIN:-$ROOT/target/release/craft-app}}"
if [[ -f "${TOOLS_BIN}.exe" ]]; then
  TOOLS_BIN="${TOOLS_BIN}.exe"
fi
if [[ -f "${GUI_BIN}.exe" ]]; then
  GUI_BIN="${GUI_BIN}.exe"
fi
mkdir -p "$OUT_DIR"

if [[ "$SKIP_BUILD" != "1" ]]; then
  echo "[perf] cargo build --release --offline --bin craft-tools"
  cargo build --release --offline --bin craft-tools
  if [[ "$SKIP_GUI" != "1" ]]; then
    echo "[perf] cargo build --release --offline --bin craft-app"
    cargo build --release --offline --bin craft-app
  fi
fi
if [[ ! -x "$TOOLS_BIN" && ! -f "$TOOLS_BIN" ]]; then
  echo "未找到 release 无头工具可执行文件：$TOOLS_BIN" >&2
  exit 1
fi
if [[ "$SKIP_GUI" != "1" && ! -x "$GUI_BIN" && ! -f "$GUI_BIN" ]]; then
  echo "未找到 release GUI 可执行文件：$GUI_BIN" >&2
  exit 1
fi

run_headless() {
  local label="$1"
  local scene="$2"
  local report="$OUT_DIR/${label}.json"
  echo "[perf] headless ${label} ticks=${TICKS}"
  "$TOOLS_BIN" --headless --scene "$scene" --ticks "$TICKS" --report "$report" >/dev/null
  if [[ "$VERIFY_HASH" == "1" ]]; then
    local hash
    hash="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["state_hash"])' "$report")"
    echo "[perf] verify ${label} expect-hash ${hash}"
    "$TOOLS_BIN" --headless --scene "$scene" --ticks "$TICKS" --expect-hash "$hash" >/dev/null
  fi
}

run_headless 10k "$ROOT/scenes/alpha_10k.ron"
run_headless 100k "$ROOT/scenes/alpha_100k.ron"
if [[ "$HIGH_SCALES" == "1" ]]; then
  run_headless 300k "$ROOT/scenes/alpha_300k.ron"
  run_headless 500k "$ROOT/scenes/alpha_500k.ron"
fi

GUI_DEFAULT_LOG="$OUT_DIR/gui_default_perf.log"
GUI_CLOSEUP_LOG="$OUT_DIR/gui_closeup_perf.log"
rm -f "$GUI_DEFAULT_LOG" "$OUT_DIR/gui_default.png" "$GUI_CLOSEUP_LOG" "$OUT_DIR/gui_closeup.png"

run_gui() {
  local label="$1"
  local scene="$2"
  shift 2
  local log="$OUT_DIR/gui_${label}_perf.log"
  local shot="$OUT_DIR/gui_${label}.png"
  if [[ "$SKIP_GUI" == "1" ]]; then
    return
  fi
  echo "[perf] GUI 采样 ${label} alpha_100k frames=${GUI_FRAMES} min_seconds=2.5（CRAFT_PERF_LOG=1）"
  env CRAFT_PERF_LOG=1 \
    CRAFT_SCREENSHOT="$shot" \
    CRAFT_SCREENSHOT_FRAME="$GUI_FRAMES" \
    CRAFT_SCREENSHOT_MIN_SECONDS=2.5 \
    "$@" \
    "$GUI_BIN" --scene "$scene" >/dev/null 2>"$log" &
  local gui_pid=$!
  (
    sleep 120
    kill "$gui_pid" 2>/dev/null || true
  ) &
  local watchdog_pid=$!
  wait "$gui_pid" 2>/dev/null || true
  kill "$watchdog_pid" 2>/dev/null || true
  wait "$watchdog_pid" 2>/dev/null || true
}

run_gui default "$ROOT/scenes/alpha_100k.ron"
# 固定近景机位：聚焦蓝方主战线（x=256,z=110），俯角 0.45、视距 70、朝向 +Z。
run_gui closeup "$ROOT/scenes/alpha_100k.ron" \
  CRAFT_CAM_FOCUS_X=256 \
  CRAFT_CAM_FOCUS_Z=110 \
  CRAFT_CAM_YAW=3.14159265 \
  CRAFT_CAM_PITCH=0.45 \
  CRAFT_CAM_DIST=70

python3 - "$OUT_DIR" "$GUI_DEFAULT_LOG" "$GUI_CLOSEUP_LOG" "$TICKS" "$GUI_FRAMES" \
  "$MAX_10K_AVG_MS" "$MAX_100K_AVG_MS" "$MAX_100K_P95_MS" \
  "$MAX_GUI_PACK_MS" "$MAX_GUI_CLOSEUP_PACK_MS" "$MIN_GUI_FPS" "$SKIP_GUI" \
  "$HIGH_SCALES" <<'PY'
import json
import os
import re
import platform
import sys
from datetime import datetime

out_dir, gui_log, gui_closeup_log, ticks, gui_frames, max_10k, max_100k, max_100k_p95, max_pack, max_closeup_pack, min_fps, skip_gui, high_scales = sys.argv[1:14]
ticks = int(ticks)
gui_frames = int(gui_frames)
max_10k = float(max_10k)
max_100k = float(max_100k)
max_100k_p95 = float(max_100k_p95)
max_pack = float(max_pack)
max_closeup_pack = float(max_closeup_pack)
min_fps = float(min_fps)
skip_gui = skip_gui == "1"
high_scales = high_scales == "1"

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
        "stage_ms": raw.get("stage_ms"),
        "rss_kb": raw.get("rss_kb"),
        "state_hash": raw["state_hash"],
        "alive_units": raw["alive_units"],
        "ai_max_ms": raw["ai_max_ms"],
    }

perf_re = re.compile(
    r"^\[perf\]\s+fps=([\d.]+)\s+units=(\d+)\s+inst=(\d+)\s+lod=\[([^\]]*)\]\s+sim_ms=([\d.]+)\s+pack_ms=([\d.]+)\s+tick=(\d+)"
)
def load_gui(label, log_path):
    if skip_gui or not os.path.exists(log_path):
        return None
    samples = []
    with open(log_path, encoding="utf-8", errors="replace") as f:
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
    if not samples:
        return None
    last = samples[-1]
    return {
        "view": label,
        "frames": gui_frames,
        "fps": last["fps"],
        "sim_ms": last["sim_ms"],
        "pack_ms": last["pack_ms"],
        "instances": last["instances"],
        "units": last["units"],
        "lod": last["lod"],
        "samples": samples,
    }

gui = load_gui("default", gui_log)
gui_closeup = load_gui("closeup", gui_closeup_log)

s10 = load_scene("10k")
s100 = load_scene("100k")
scenes = {"10k": s10, "100k": s100}
if high_scales:
    scenes["300k"] = load_scene("300k")
    scenes["500k"] = load_scene("500k")
failures = []
if s10["tick_avg_ms"] > max_10k:
    failures.append(f"10k tick_avg_ms={s10['tick_avg_ms']:.2f} 超过阈值 {max_10k:.2f}")
if s100["tick_avg_ms"] > max_100k:
    failures.append(f"100k tick_avg_ms={s100['tick_avg_ms']:.2f} 超过阈值 {max_100k:.2f}")
if s100["tick_p95_ms"] > max_100k_p95:
    failures.append(f"100k tick_p95_ms={s100['tick_p95_ms']:.2f} 超过阈值 {max_100k_p95:.2f}")
for label, view, pack_limit in (
    ("default", gui, max_pack),
    ("closeup", gui_closeup, max_closeup_pack),
):
    if view:
        if view["pack_ms"] > pack_limit:
            failures.append(f"GUI {label} pack_ms={view['pack_ms']:.2f} 超过阈值 {pack_limit:.2f}")
        if view["fps"] < min_fps:
            failures.append(f"GUI {label} fps={view['fps']:.1f} 低于阈值 {min_fps:.1f}")
    elif not skip_gui:
        failures.append(f"GUI {label} 未采集到 [perf] 日志（请检查显示环境，或显式使用 SKIP_GUI=1）")

summary = {
    "timestamp": datetime.now().astimezone().isoformat(),
    "platform": platform.platform(),
    "machine": platform.node(),
    "profile": "release",
    "ticks": ticks,
    "binary": os.path.join("target", "release", "craft-tools"),
    "gui_binary": os.path.join("target", "release", "craft-app"),
    "scenes": scenes,
    "gui": gui,
    "gui_closeup": gui_closeup,
    "thresholds": {
        "max_10k_avg_ms": max_10k,
        "max_100k_avg_ms": max_100k,
        "max_100k_p95_ms": max_100k_p95,
        "max_gui_pack_ms": max_pack,
        "max_gui_closeup_pack_ms": max_closeup_pack,
        "min_gui_fps": min_fps,
    },
    "passed": not failures,
    "failures": failures,
}
with open(os.path.join(out_dir, "summary.json"), "w", encoding="utf-8") as f:
    json.dump(summary, f, ensure_ascii=False, indent=2)

print(f"[perf] 10k  avg={s10['tick_avg_ms']:.2f}ms p95={s10['tick_p95_ms']:.2f}ms max={s10['tick_max_ms']:.2f}ms rss={s10['rss_kb']}KB hash={s10['state_hash']}")
print(f"[perf] 100k avg={s100['tick_avg_ms']:.2f}ms p95={s100['tick_p95_ms']:.2f}ms max={s100['tick_max_ms']:.2f}ms rss={s100['rss_kb']}KB hash={s100['state_hash']}")
if high_scales:
    for label in ("300k", "500k"):
        s = scenes[label]
        print(f"[perf] {label} avg={s['tick_avg_ms']:.2f}ms p95={s['tick_p95_ms']:.2f}ms max={s['tick_max_ms']:.2f}ms rss={s['rss_kb']}KB hash={s['state_hash']}")
for label, view in (("default", gui), ("closeup", gui_closeup)):
    if view:
        print(f"[perf] GUI {label} fps={view['fps']:.1f} sim_ms={view['sim_ms']:.2f} pack_ms={view['pack_ms']:.2f} inst={view['instances']} samples={len(view['samples'])}")
    else:
        print(f"[perf] GUI {label} 未采集到 [perf] 日志（可检查显示环境或使用 SKIP_GUI=1）")
print(f"[perf] 汇总：{os.path.join(out_dir, 'summary.json')}")
if failures:
    for item in failures:
        print(f"[perf][FAIL] {item}")
    sys.exit(1)
print("[perf][PASS] 性能烟测通过")
PY

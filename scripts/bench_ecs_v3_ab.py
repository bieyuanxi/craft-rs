#!/usr/bin/env python3
"""ECS v3 vs 主线 craft-tools 的严格交替 A/B 基准。

改进点（相对早期一次性脚本）：
- 显式给 v1 设置 `CRAFT_SIM_WORKERS`，与 v3 `--workers` 对齐；
- 每轮交替执行顺序，默认 5 轮，输出中位数/min/max，避免单次噪声；
- 记录整进程 CPU（含后台流场预取线程/私有池）、当前与峰值 RSS、存活/阵亡；
- 同时对比 v3 tick（含 snapshot）vs v1 tick+snapshot、以及 v3 sim tick（不含 snapshot）vs v1 tick；
- 逐阶段对比并显式提示行为/快照口径差异；不把 v3 内部背景预取时间藏进 flow_avg。
"""
from __future__ import annotations

import argparse
import json
import os
import resource
import statistics
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def child_cpu_ms(run_fn):
    """返回 (result, child_cpu_ms or None)。Unix 用 RUSAGE_CHILDREN 差值。"""
    try:
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        result = run_fn()
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = (
            (after.ru_utime - before.ru_utime)
            + (after.ru_stime - before.ru_stime)
        ) * 1000.0
    except (AttributeError, OSError):
        result = run_fn()
        cpu = None
    return result, cpu


def run_tool(cmd: list[str], env: dict[str, str], report: Path, stdout_path: Path):
    def _run():
        p = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if p.returncode != 0:
            raise RuntimeError(f"命令失败 ({p.returncode}): {' '.join(cmd)}\n{p.stderr[:500]}")
        if not report.exists():
            report.write_text(p.stdout, encoding="utf-8")
        return json.loads(report.read_text(encoding="utf-8"))
    return child_cpu_ms(_run)


def load_v3(raw: dict) -> dict:
    stage = raw["stage_ms"]
    return {
        "tick_ms": raw["tick_ms"]["avg"],
        "sim_ms": raw["sim_ms"]["avg"],
        "p50_ms": raw["tick_ms"]["p50"],
        "p95_ms": raw["tick_ms"]["p95"],
        "p99_ms": raw["tick_ms"]["p99"],
        "max_ms": raw["tick_ms"]["max"],
        "first_tick_ms": raw.get("first_tick_ms", raw["tick_ms"].get("max", 0.0)),
        "build_ms": raw.get("build_ms"),
        "stage": {
            "ai": stage.get("ai_avg", 0.0),
            "acquire": stage.get("acquire_avg", 0.0),
            "movement": stage.get("movement_avg", 0.0),
            "separation": stage.get("separation_avg", 0.0),
            "combat": stage.get("combat_avg", 0.0),
            "projectile": stage.get("projectile_avg", 0.0),
            "snapshot": stage.get("snapshot_avg", 0.0),
        },
        "stage_stats": raw.get("stage_stats", {}),
        "rss_kb": raw.get("rss_kb"),
        "peak_rss_kb": raw.get("peak_rss_kb"),
        "cpu_user_ms": raw.get("cpu_user_ms"),
        "cpu_sys_ms": raw.get("cpu_sys_ms"),
        "flow_prefetch": raw.get("flow_prefetch", {}),
        "flow_reserved": raw.get("flow_reserved_total", 0),
        "flow_computed": raw.get("flow_computed_total", 0),
        "alive": raw.get("alive_units"),
        "deaths": raw.get("deaths"),
        "projectiles": raw.get("projectiles"),
        "arrows": {
            "pending": raw.get("arrows_pending"),
            "peak": raw.get("peak_arrows"),
            "avg": raw.get("avg_arrows"),
            "fired_total": raw.get("arrows_fired_total"),
            "impacted_total": raw.get("arrows_impacted_total"),
            "missed_total": raw.get("arrows_missed_total"),
        },
        "contact": raw.get("contact"),
        "unique_shooters_by_kind": raw.get("unique_shooters_by_kind"),
        "initial_by_kind": raw.get("initial_by_kind"),
        "total_shots": raw.get("total_shots"),
        "state_hash": raw.get("state_hash"),
        "hash_ms": raw.get("hash_ms"),
    }


def load_v1(raw: dict) -> dict:
    s1 = raw["stage_ms"]
    snap = s1.get("snapshot", {}).get("avg", 0.0)
    tick = raw["tick_ms"]["avg"]
    return {
        "tick_ms": tick,
        "build_ms": raw.get("build_ms"),
        "tick_plus_snapshot_ms": tick + snap,
        "p50_ms": raw["tick_ms"]["p50"],
        "p95_ms": raw["tick_ms"]["p95"],
        "p99_ms": raw["tick_ms"]["p99"],
        "max_ms": raw["tick_ms"]["max"],
        "stage": {
            "ai": s1.get("ai", {}).get("avg", 0.0),
            "acquire": s1.get("acquire", {}).get("avg", 0.0),
            "movement": s1.get("movement", {}).get("avg", 0.0),
            "separation": s1.get("separation", {}).get("avg", 0.0),
            "combat": s1.get("combat", {}).get("avg", 0.0),
            "projectile": s1.get("projectile", {}).get("avg", 0.0),
            "snapshot": snap,
        },
        "rss_kb": raw.get("rss_kb"),
        "peak_rss_kb": None,
        "alive": raw.get("alive_units"),
        "deaths": raw.get("deaths"),
        "projectiles": raw.get("active_projectiles"),
        "state_hash": raw.get("state_hash"),
    }


def med(rows: list[dict], key: str):
    vals = [r[key] for r in rows if r.get(key) is not None]
    return statistics.median(vals) if vals else None


def med_stage(rows: list[dict], stage: str):
    vals = [r["stage"].get(stage) for r in rows if r.get("stage", {}).get(stage) is not None]
    return statistics.median(vals) if vals else 0.0


def span(rows: list[dict], key: str):
    vals = [r[key] for r in rows if r.get(key) is not None]
    return (min(vals), max(vals)) if vals else (None, None)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--v3", default=str(ROOT / "target/release/craft-ecs-bench"))
    ap.add_argument("--v1", default="/Users/terra/Documents/craft-rs/target/release/craft-tools")
    ap.add_argument("--scenes-dir", default=str(ROOT / "scenes"))
    ap.add_argument("--prefix", default="alpha_")
    ap.add_argument("--labels", default="10k,100k,300k,500k")
    ap.add_argument("--ticks", type=int, default=200)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--out", default=str(ROOT / "target/ecs-v3-bench/ab-strict"))
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["CRAFT_SIM_WORKERS"] = str(args.workers)
    labels = [s.strip() for s in args.labels.split(",") if s.strip()]

    summary = {}
    for label in labels:
        scene = str(Path(args.scenes_dir) / f"{args.prefix}{label}.ron")
        v3_rows, v1_rows = [], []
        v3_cpu, v1_cpu = [], []
        for r in range(args.rounds):
            order = [("v3", v3_rows), ("v1", v1_rows)] if r % 2 == 0 else [("v1", v1_rows), ("v3", v3_rows)]
            for tool, rows in order:
                rep = out / f"{label}-{tool}-r{r}.json"
                if tool == "v3":
                    cmd = [args.v3, "--scene", scene, "--ticks", str(args.ticks),
                           "--workers", str(args.workers), "--report", str(rep)]
                    raw, cpu = run_tool(cmd, env, rep, out / f"{label}-v3-r{r}.stdout")
                    rows.append(load_v3(raw))
                    v3_cpu.append(cpu)
                else:
                    cmd = [args.v1, "--headless", "--scene", scene, "--ticks", str(args.ticks),
                           "--report", str(rep)]
                    raw, cpu = run_tool(cmd, env, rep, out / f"{label}-v1-r{r}.stdout")
                    rows.append(load_v1(raw))
                    v1_cpu.append(cpu)

        v3_cpu_med = statistics.median([c for c in v3_cpu if c is not None]) if any(c is not None for c in v3_cpu) else None
        v1_cpu_med = statistics.median([c for c in v1_cpu if c is not None]) if any(c is not None for c in v1_cpu) else None
        v3_med = {
            "tick_ms": med(v3_rows, "tick_ms"),
            "sim_ms": med(v3_rows, "sim_ms"),
            "p95_ms": med(v3_rows, "p95_ms"),
            "p99_ms": med(v3_rows, "p99_ms"),
            "max_ms": med(v3_rows, "max_ms"),
            "first_tick_ms": med(v3_rows, "first_tick_ms"),
            "tick_span": span(v3_rows, "tick_ms"),
            "rss_kb": med(v3_rows, "rss_kb"),
            "peak_rss_kb": med(v3_rows, "peak_rss_kb"),
            "cpu_ms": v3_cpu_med,
            "cpu_ms_per_tick": (v3_cpu_med / args.ticks) if v3_cpu_med else None,
            "alive": med(v3_rows, "alive"),
            "deaths": med(v3_rows, "deaths"),
            "hash": v3_rows[0]["state_hash"],
            "projectiles": med(v3_rows, "projectiles"),
            "arrows": v3_rows[0].get("arrows"),
            "contact": v3_rows[0].get("contact"),
            "unique_shooters_by_kind": v3_rows[0].get("unique_shooters_by_kind"),
            "initial_by_kind": v3_rows[0].get("initial_by_kind"),
            "total_shots": med(v3_rows, "total_shots"),
            "stage": {k: med_stage(v3_rows, k) for k in ("ai", "acquire", "movement", "separation", "combat", "projectile", "snapshot")},
            "flow_prefetch": v3_rows[0]["flow_prefetch"],
            "flow_reserved": v3_rows[0]["flow_reserved"],
            "flow_computed": v3_rows[0]["flow_computed"],
            "hash_ms": med(v3_rows, "hash_ms"),
            "build_ms": med(v3_rows, "build_ms"),
        }
        v1_med = {
            "tick_ms": med(v1_rows, "tick_ms"),
            "tick_plus_snapshot_ms": med(v1_rows, "tick_plus_snapshot_ms"),
            "p95_ms": med(v1_rows, "p95_ms"),
            "p99_ms": med(v1_rows, "p99_ms"),
            "max_ms": med(v1_rows, "max_ms"),
            "tick_span": span(v1_rows, "tick_ms"),
            "rss_kb": med(v1_rows, "rss_kb"),
            "cpu_ms": v1_cpu_med,
            "cpu_ms_per_tick": (v1_cpu_med / args.ticks) if v1_cpu_med else None,
            "alive": med(v1_rows, "alive"),
            "deaths": med(v1_rows, "deaths"),
            "hash": v1_rows[0]["state_hash"],
            "projectiles": med(v1_rows, "projectiles"),
            "stage": {k: med_stage(v1_rows, k) for k in ("ai", "acquire", "movement", "separation", "combat", "projectile", "snapshot")},
            "build_ms": med(v1_rows, "build_ms"),
        }
        summary[label] = {
            "v3": v3_med,
            "v1": v1_med,
            "outcomes_match": (v3_med["alive"] == v1_med["alive"] and v3_med["deaths"] == v1_med["deaths"]),
        }

    (out / "summary.json").write_text(json.dumps({
        "protocol": {
            "ticks": args.ticks,
            "workers": args.workers,
            "rounds": args.rounds,
            "order": "alternating v3/v1 vs v1/v3 per round",
            "cold_start": True,
            "v1_workers_env": "CRAFT_SIM_WORKERS",
        },
        "scenes": summary,
    }, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    print(f"protocol: ticks={args.ticks} workers={args.workers} rounds={args.rounds} (cold start, alternating order; v1 CRAFT_SIM_WORKERS={args.workers})")
    print("| scene | v3 tick+snap | v3 sim tick | v1 tick+snap | v1 tick | Δtotal | v3 p95 | v1 p95 | v3 p99 | v1 p99 | v3 max | v1 max | v3 first | v3 build | v1 build |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for label in labels:
        a, b = summary[label]["v3"], summary[label]["v1"]
        dtotal = (a["tick_ms"] / b["tick_plus_snapshot_ms"] - 1.0) * 100.0
        def fmt(v, nd=2):
            return "n/a" if v is None else f"{v:.{nd}f}"
        print(
            f"| {label} | {a['tick_ms']:.3f} | {a['sim_ms']:.3f} | {b['tick_plus_snapshot_ms']:.3f} | "
            f"{b['tick_ms']:.3f} | {dtotal:+.1f}% | {a['p95_ms']:.3f} | {b['p95_ms']:.3f} | "
            f"{a['p99_ms']:.3f} | {b['p99_ms']:.3f} | {a['max_ms']:.2f} | {b['max_ms']:.2f} | "
            f"{a['first_tick_ms']:.2f} | {fmt(a['build_ms'],1)}ms | {fmt(b['build_ms'],1)}ms |"
        )
    print("\n内存/CPU/行为：\n| scene | v3 rss | v1 rss | v3 cpu/tick | v1 cpu/tick | v3 alive/dead | v1 alive/dead | outcomes_match |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |")
    for label in labels:
        a, b = summary[label]["v3"], summary[label]["v1"]
        def fmt(v, nd=2):
            return "n/a" if v is None else f"{v:.{nd}f}"
        print(f"| {label} | {fmt(a['rss_kb'],0)}KB | {fmt(b['rss_kb'],0)}KB | {fmt(a['cpu_ms_per_tick'])} | {fmt(b['cpu_ms_per_tick'])} | {int(a['alive'])}/{int(a['deaths'])} | {int(b['alive'])}/{int(b['deaths'])} | {summary[label]['outcomes_match']} |")
    print("\n逐阶段平均（ms；v3 snapshot 仅单位，v1 snapshot=units+projectiles；低值粗体意义有限，请看差值）：")
    print("| scene | acq v3/v1 | move v3/v1 | sep v3/v1 | combat v3/v1 | projectile v3/v1 | snapshot v3/v1 | ai v3/v1 |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for label in labels:
        a, b = summary[label]["v3"], summary[label]["v1"]
        sa, sb = a["stage"], b["stage"]
        print(
            f"| {label} | {sa['acquire']:.3f}/{sb['acquire']:.3f} | {sa['movement']:.3f}/{sb['movement']:.3f} | "
            f"{sa['separation']:.3f}/{sb['separation']:.3f} | {sa['combat']:.3f}/{sb['combat']:.3f} | "
            f"{sa['projectile']:.3f}/{sb['projectile']:.3f} | {sa['snapshot']:.3f}/{sb['snapshot']:.3f} | {sa['ai']:.3f}/{sb['ai']:.3f} |"
        )
    print("\n行为/预取说明：")
    for label in labels:
        a, b = summary[label]["v3"], summary[label]["v1"]
        pf = a["flow_prefetch"]
        print(
            f"- {label}: outcomes_match={summary[label]['outcomes_match']} "
            f"v3_hash={a['hash']} v1_hash={b['hash']} "
            f"v3_flow_reserved/computed={a['flow_reserved']}/{a['flow_computed']} "
            f"projectiles_v3/v1={a['projectiles']}/{b['projectiles']} v3_initial={a.get('initial_by_kind')} v3_unique_shooters={a.get('unique_shooters_by_kind')} v3_total_shots={a.get('total_shots')} v3_contact={a.get('contact')} prefetch={pf} v3_hash_ms={a['hash_ms']}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

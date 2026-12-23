#!/usr/bin/env python3
"""Craft-rs 性能记录校验与按日期排序索引输出。

用法：
  python3 scripts/perf_records.py check   # 校验 docs/perf/records 与 docs/perf/baselines
  python3 scripts/perf_records.py list    # 输出按文件名日期排序的 Markdown 索引

规范见 docs/perf/README.md。脚本仅依赖 Python 标准库。
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RECORDS_DIR = ROOT / "docs" / "perf" / "records"
BASELINES_DIR = ROOT / "docs" / "perf" / "baselines"

NAME_RE = re.compile(r"^(?P<date>\d{4}-\d{2}-\d{2})-[a-z0-9]+(?:-[a-z0-9]+)*$")
DATE_RE = re.compile(r"\d{4}-\d{2}-\d{2}")
LINK_RE = re.compile(r"\[[^\]]*\]\(([^)\s]+)\)")
REQUIRED_FIELDS = ("记录 ID", "类型", "日期", "关联", "平台", "基线", "结论")


def split_table_row(line: str) -> list[str] | None:
    stripped = line.strip()
    if not stripped.startswith("|") or not stripped.endswith("|"):
        return None
    return [cell.strip() for cell in stripped[1:-1].split("|")]


def parse_record(path: Path) -> tuple[dict[str, str], list[str]]:
    errors: list[str] = []
    text = path.read_text(encoding="utf-8")
    lines = text.splitlines()
    stem = path.stem

    if not lines or not lines[0].startswith("# "):
        errors.append("缺少 H1 标题（首行应为 `# ...`）")
        title = ""
    else:
        title = lines[0][2:].strip()
        if not title:
            errors.append("H1 标题为空")

    match = NAME_RE.match(stem)
    name_date = ""
    if not match:
        errors.append(
            "文件名不符合 `<YYYY-MM-DD>-<topic>-<slug>.md`（仅小写字母/数字/连字符）"
        )
    else:
        name_date = match.group("date")
        try:
            dt.date.fromisoformat(name_date)
        except ValueError:
            errors.append(f"文件名日期 `{name_date}` 不是合法日期")

    fields: dict[str, str] = {}
    for line in lines[1:]:
        # 元数据表位于第一个二级标题之前
        if line.startswith("## "):
            break
        cells = split_table_row(line)
        if not cells or len(cells) != 2:
            continue
        key, raw_value = cells
        if key in REQUIRED_FIELDS:
            value = raw_value.strip()
            if value.startswith("`") and value.endswith("`") and len(value) >= 2:
                value = value[1:-1].strip()
            fields[key] = value

    for key in REQUIRED_FIELDS:
        value = fields.get(key, "")
        if not value:
            errors.append(f"元数据缺少 `{key}`")
        elif "<" in value and ">" in value:
            errors.append(f"元数据 `{key}` 仍含模板占位符：{value}")

    record_id = fields.get("记录 ID", "")
    if record_id and record_id != stem:
        errors.append(f"`记录 ID`（{record_id}）必须与文件名（{stem}）一致")

    date_field = fields.get("日期", "")
    if date_field:
        dates = DATE_RE.findall(date_field)
        if not dates:
            errors.append(f"`日期` 不是 `YYYY-MM-DD` 格式：{date_field}")
        else:
            for value in dates:
                try:
                    dt.date.fromisoformat(value)
                except ValueError:
                    errors.append(f"`日期` 含非法日期：{value}")
            if name_date and dates[0] != name_date:
                errors.append(
                    f"`日期` 起始日期（{dates[0]}）必须与文件名日期（{name_date}）一致"
                )

    for target in LINK_RE.findall(text):
        if target.startswith(("http://", "https://", "mailto:", "#")):
            continue
        relative = target.split("#", 1)[0]
        if not relative or "<" in relative or ">" in relative:
            continue
        if not (path.parent / relative).exists():
            errors.append(f"相对链接不存在：{target}")

    fields["_title"] = title
    fields["_file"] = path.name
    return fields, errors


def load_records() -> tuple[list[tuple[Path, dict[str, str]]], list[str]]:
    records: list[tuple[Path, dict[str, str]]] = []
    errors: list[str] = []
    if not RECORDS_DIR.is_dir():
        return records, [f"记录目录不存在：{RECORDS_DIR.relative_to(ROOT)}"]

    seen_ids: dict[str, str] = {}
    for path in sorted(RECORDS_DIR.glob("*.md")):
        fields, record_errors = parse_record(path)
        for err in record_errors:
            errors.append(f"{path.relative_to(ROOT)}: {err}")
        record_id = fields.get("记录 ID", "")
        if record_id:
            if record_id in seen_ids:
                errors.append(
                    f"{path.relative_to(ROOT)}: 记录 ID `{record_id}` 与 {seen_ids[record_id]} 重复"
                )
            seen_ids[record_id] = path.name
        records.append((path, fields))
    if not records:
        errors.append("docs/perf/records/ 下没有任何记录")
    return records, errors


def check_baselines(records: list[tuple[Path, dict[str, str]]]) -> list[str]:
    errors: list[str] = []
    if not BASELINES_DIR.is_dir():
        return [f"基线快照目录不存在：{BASELINES_DIR.relative_to(ROOT)}"]

    all_record_text = "\n".join(path.read_text(encoding="utf-8") for path, _ in records)
    for path in sorted(BASELINES_DIR.glob("*.json")):
        stem = path.stem
        match = NAME_RE.match(stem)
        if not match:
            errors.append(
                f"{path.relative_to(ROOT)}: 文件名不符合 `<YYYY-MM-DD>-<topic>-<slug>.json`"
            )
        else:
            try:
                dt.date.fromisoformat(match.group("date"))
            except ValueError:
                errors.append(f"{path.relative_to(ROOT)}: 文件名日期不是合法日期")
        try:
            json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            errors.append(f"{path.relative_to(ROOT)}: JSON 解析失败：{exc}")
        if path.name not in all_record_text:
            errors.append(f"{path.relative_to(ROOT)}: 未被任何性能记录引用")
    return errors


def print_list(records: list[tuple[Path, dict[str, str]]]) -> None:
    print("| 日期 | 类型 | 记录 | 平台 | 结论 |")
    print("| --- | --- | --- | --- | --- |")
    for path, fields in sorted(records, key=lambda item: item[0].name):
        def cell(key: str) -> str:
            return fields.get(key, "").replace("|", "\\|").replace("\n", " ")

        title = cell("_title") or path.stem
        print(
            f"| {cell('日期')} | {cell('类型')} | "
            f"[{title}](records/{path.name}) | {cell('平台')} | {cell('结论')} |"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Craft-rs 性能记录校验与索引输出")
    parser.add_argument("command", choices=("check", "list"), help="check：校验；list：输出索引")
    args = parser.parse_args()

    records, errors = load_records()
    if args.command == "check":
        errors.extend(check_baselines(records))
        if errors:
            for err in errors:
                print(f"[FAIL] {err}", file=sys.stderr)
            print(f"性能记录校验失败：{len(errors)} 项问题", file=sys.stderr)
            return 1
        print(
            f"[PASS] 校验通过：{len(records)} 条记录，"
            f"{len(list(BASELINES_DIR.glob('*.json')))} 个基线 JSON 快照"
        )
        return 0

    if errors:
        for err in errors:
            print(f"[FAIL] {err}", file=sys.stderr)
        return 1
    print_list(records)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

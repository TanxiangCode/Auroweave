#!/usr/bin/env python3
"""
将 rulesets/src/*.json 编译为 sing-box 二进制规则集 (.srs)，并生成 manifest.json。
仅依赖 Python 3 标准库 + sing-box CLI（sing-box rule-set compile）。

用法：
  python3 scripts/build_rulesets.py --sing-box ./sing-box --out-dir dist-rulesets
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import pathlib
import subprocess
import sys
from typing import Any


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def count_rule_items(source_data: dict[str, Any]) -> int:
    total = 0
    for rule in source_data.get("rules", []):
        if not isinstance(rule, dict):
            continue
        for val in rule.values():
            if isinstance(val, list):
                total += len(val)
    return total


def detect_sing_box_version(sing_box_bin: str) -> str:
    try:
        out = subprocess.check_output(
            [sing_box_bin, "version"],
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=10,
        )
        first_line = out.strip().splitlines()[0] if out.strip() else ""
        return first_line
    except Exception:
        return "unknown"


def ensure_utf8_stdio() -> None:
    """在 Windows 默认 cp1252/gbk 控制台下强制切换 stdout/stderr 为 UTF-8，避免中文与符号触发 UnicodeEncodeError。"""
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except Exception:
                pass


def main() -> int:
    ensure_utf8_stdio()
    parser = argparse.ArgumentParser(description="Compile Auroweave sing-box .srs rule-sets")
    parser.add_argument("--sing-box", required=True, help="Path to sing-box executable")
    parser.add_argument("--src-dir", default="rulesets/src", help="Source JSON directory")
    parser.add_argument("--catalog", default="rulesets/catalog.json", help="Catalog metadata JSON")
    parser.add_argument("--out-dir", default="dist-rulesets", help="Output directory for .srs & manifest")
    args = parser.parse_args()

    src_dir = pathlib.Path(args.src_dir)
    out_dir = pathlib.Path(args.out_dir)
    catalog_path = pathlib.Path(args.catalog)

    if not src_dir.is_dir():
        print(f"[build_rulesets] 源目录不存在: {src_dir}", file=sys.stderr)
        return 1

    out_dir.mkdir(parents=True, exist_ok=True)

    catalog_meta: dict[str, dict[str, Any]] = {}
    repo_slug = "TanxiangCode/Auroweave"
    branch_name = "rulesets"
    if catalog_path.is_file():
        raw_catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
        repo_slug = raw_catalog.get("repo", repo_slug)
        branch_name = raw_catalog.get("branch", branch_name)
        for item in raw_catalog.get("rulesets", []):
            if isinstance(item, dict) and item.get("id"):
                catalog_meta[item["id"]] = item

    src_files = sorted(src_dir.glob("*.json"))
    if not src_files:
        print(f"[build_rulesets] 未找到任何规则源文件: {src_dir}/*.json", file=sys.stderr)
        return 1

    sing_box_ver = detect_sing_box_version(args.sing_box)
    print(f"[build_rulesets] 使用内核: {sing_box_ver}，共 {len(src_files)} 个规则集待编译")

    manifest_items: list[dict[str, Any]] = []
    for src_file in src_files:
        ruleset_id = src_file.stem
        source_data = json.loads(src_file.read_text(encoding="utf-8"))
        if source_data.get("version") not in (1, 2, 3):
            print(f"[build_rulesets] 无效的规则源 version: {src_file}", file=sys.stderr)
            return 1

        out_srs = out_dir / f"{ruleset_id}.srs"
        cmd = [args.sing_box, "rule-set", "compile", str(src_file), "-o", str(out_srs)]
        res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
        if res.returncode != 0:
            print(f"[build_rulesets] 编译失败 {ruleset_id}:\n{res.stderr or res.stdout}", file=sys.stderr)
            return res.returncode

        size = out_srs.stat().st_size
        digest = sha256_file(out_srs)
        meta = catalog_meta.get(ruleset_id, {})
        manifest_items.append({
            "id": ruleset_id,
            "label": meta.get("label", ruleset_id),
            "category": meta.get("category", "custom"),
            "rule_type": meta.get("rule_type", "domain_suffix"),
            "description": meta.get("description", ""),
            "file": f"{ruleset_id}.srs",
            "size": size,
            "sha256": digest,
            "item_count": count_rule_items(source_data),
        })

    updated_at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    manifest = {
        "schema_version": 1,
        "repo": repo_slug,
        "branch": branch_name,
        "updated_at": updated_at,
        "sing_box_version": sing_box_ver,
        "count": len(manifest_items),
        "rulesets": manifest_items,
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    readme = (
        "# Auroweave Self-Hosted Rule-Sets (`rulesets` branch)\n\n"
        f"- **Updated at**: `{updated_at}`\n"
        f"- **Compiler**: `{sing_box_ver}`\n"
        f"- **Total Rule-Sets**: `{len(manifest_items)}`\n\n"
        "此分支由 GitHub Actions 自动编译生成，仅存放 `.srs` 二进制规则集与 `manifest.json`。\n"
        "如需修改规则内容，请编辑 `main` 分支的 `rulesets/src/*.json`。\n"
    )
    (out_dir / "README.md").write_text(readme, encoding="utf-8")

    print(f"[build_rulesets] ✅ 成功编译 {len(manifest_items)} 个 .srs 规则集至 {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

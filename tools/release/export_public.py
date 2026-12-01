#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 OpenHL contributors
"""Allowlist export of the public source tree (docs/design/plugins.md §20.4).

Copies ONLY the allowlisted parts of the working tree into a fresh directory, skipping the
denylist (private notes, scratch, build output, logs, game-type files), then scans every exported
text file for things that must never be published: absolute user-home paths (the current user's
name included, without it being written here), private keys and API tokens, and game files. It
never deletes anything, never touches git, and never publishes: it only writes the new directory
and a report.

    python tools/release/export_public.py [--out <dir>] [--scan-only <dir>]

Default --out: %LOCALAPPDATA%/OpenHL/scratch/export/<UTC timestamp> (must not exist).
Exit code 0 = clean, 1 = findings (see export-report.txt in the output dir), 2 = usage error.
"""

import argparse
import datetime
import fnmatch
import getpass
import os
import re
import shutil
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]

# What the public tree is made of (paths relative to the repo root).
ALLOW = [
    "Cargo.toml", "Cargo.lock", ".cargo/config.toml", ".gitignore",
    "README.md", "THIRD_PARTY.md", "LICENSE", "LICENSE-PLUGINS.md", "CONTRIBUTING.md", "SECURITY.md", "CODE_OF_CONDUCT.md",
    "crates", "vendor", "assets", "docs", "plugins", "templates",
    "tools/release", "tools/binkhelper",
]

# Never exported, wherever it sits (glob on the relative path, and on each path segment).
DENY_SEGMENTS = {
    "target", "obj", "bin", ".vs", ".idea", ".git", "node_modules", "__pycache__",
    "scratch", "scratchpad", "lore", "cache", ".cache",
}
DENY_GLOBS = [
    "tools/hlconv/vendor/*", "tools/jev.ps1", "A3", "inspect.rs", "err.log",
    "*.log", "*.out", "*.err", "*.tmp", "*.bak", "*.pdb", "*.exe", "*.dll", "*.lib", "*.cwasm",
    "*.db", "*.db-*", "*.sqlite", "*.sqlite-*",
    # Game-type files (never in the repo; belt and braces).
    "*.pak", "*.utoc", "*.ucas", "*.uasset", "*.uexp", "*.umap", "*.ubulk", "*.usmap", "*.bk2",
    "*.wem", "*.bnk", "*.ogg", "*.glb", "*.gltf", "*.ktx2", "*.dds", "*.psk", "*.psa", "*.fbx",
    "*.pem", "*.key", "*.p12", "*.pfx",
]

TEXT_EXT = {".rs", ".toml", ".md", ".txt", ".ron", ".json", ".wit", ".ps1", ".cmd", ".py", ".cs",
            ".csproj", ".wgsl", ".h", ".c", ".cpp", ".hpp", ".yml", ".yaml", ".lock", ".sh", ".cfg",
            ".uproject", ".ini", ".jsonl", ".gitignore", ""}

def secret_patterns():
    user = re.escape(getpass.getuser())
    return [
        ("user home path (Windows)", re.compile(r"[A-Za-z]:[\\/]+Users[\\/]+(?!Public|Default)[^\\/\s\"'`<>]+", re.I)),
        ("user home path (Unix)", re.compile(r"/(?:home|Users)/(?!runner\b)[a-z0-9._-]+/", re.I)),
        ("current user's name", re.compile(r"(?<![A-Za-z])" + user + r"(?![A-Za-z])", re.I)),
        ("private key block", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
        ("AWS access key", re.compile(r"AKIA[0-9A-Z]{16}")),
        ("OpenAI/OpenRouter-style key", re.compile(r"\bsk-(?:or-|proj-|ant-)?[A-Za-z0-9_-]{20,}")),
        ("GitHub token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{30,}")),
        ("Slack token", re.compile(r"\bxox[abpr]-[A-Za-z0-9-]{10,}")),
        ("hex private key (0x + 64)", re.compile(r"(?i)(?:priv(?:ate)?_?key|secret)\W{0,4}0x[0-9a-f]{64}")),
        ("email address", re.compile(r"\b[A-Za-z0-9._%+-]+@(?:gmail|outlook|hotmail|yahoo|proton(?:mail)?)\.[a-z]{2,}\b", re.I)),
    ]

def denied(rel: str) -> bool:
    parts = rel.split("/")
    if any(p in DENY_SEGMENTS for p in parts[:-1]) or parts[-1] in DENY_SEGMENTS:
        return True
    return any(fnmatch.fnmatch(rel, g) or fnmatch.fnmatch(parts[-1], g) for g in DENY_GLOBS)

def collect():
    out = []
    for entry in ALLOW:
        src = REPO / entry
        if not src.exists():
            continue
        if src.is_file():
            if not denied(entry):
                out.append(entry)
            continue
        for root, dirs, files in os.walk(src):
            rel_root = Path(root).relative_to(REPO).as_posix()
            dirs[:] = sorted(d for d in dirs if not denied(f"{rel_root}/{d}"))
            for f in sorted(files):
                rel = f"{rel_root}/{f}"
                if not denied(rel):
                    out.append(rel)
    return out

def scan(base: Path, files):
    findings = []
    pats = secret_patterns()
    for rel in files:
        p = base / rel
        if p.suffix.lower() not in TEXT_EXT and p.name not in {"LICENSE"}:
            continue
        try:
            text = p.read_text(encoding="utf-8", errors="replace")
        except OSError as e:
            findings.append((rel, 0, "unreadable", str(e)))
            continue
        # This script's own pattern table is allowed to mention the patterns.
        if rel == "tools/release/export_public.py":
            continue
        for n, line in enumerate(text.splitlines(), 1):
            for name, rx in pats:
                m = rx.search(line)
                if m:
                    findings.append((rel, n, name, line.strip()[:160]))
    return findings

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--scan-only", type=Path, help="scan an existing export (or the repo) without copying")
    a = ap.parse_args()
    if a.scan_only:
        base = a.scan_only.resolve()
        files = [p.relative_to(base).as_posix() for p in base.rglob("*") if p.is_file() and not denied(p.relative_to(base).as_posix())]
        out_dir = None
    else:
        stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d-%H%M%S")
        default = Path(os.environ.get("LOCALAPPDATA", Path.home())) / "OpenHL" / "scratch" / "export" / stamp
        out_dir = (a.out or default).resolve()
        if out_dir.exists():
            print(f"export: {out_dir} already exists; pick a new --out (nothing is ever overwritten or deleted)", file=sys.stderr)
            return 2
        if REPO in out_dir.parents or out_dir == REPO:
            print("export: --out must be outside the repository", file=sys.stderr)
            return 2
        files = collect()
        for rel in files:
            dst = out_dir / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO / rel, dst)
        base = out_dir
    findings = scan(base, files)
    report = [f"OpenHL public export: {len(files)} files from {REPO.name}", f"findings: {len(findings)}", ""]
    report += [f"{rel}:{n}: [{kind}] {line}" for rel, n, kind, line in findings]
    text = "\n".join(report) + "\n"
    if out_dir:
        (out_dir.parent / f"{out_dir.name}-report.txt").write_text(text, encoding="utf-8")
        print(f"export: {len(files)} files -> {out_dir}")
        print(f"report: {out_dir.parent / (out_dir.name + '-report.txt')}")
    print(text if findings else f"findings: 0")
    return 1 if findings else 0

if __name__ == "__main__":
    sys.exit(main())

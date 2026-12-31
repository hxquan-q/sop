#!/usr/bin/env python3
"""Generate deterministic rustc --remap-path-prefix flags for Tier-1 desensitized viewer builds.

rustc applies --remap-path-prefix with last-match-wins semantics, so rules are emitted from
general absolute prefixes down to crate directories and individual proprietary .rs files.
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path


def opaque(tag: str) -> str:
    return hashlib.sha256(tag.encode("utf-8")).hexdigest()[:6]


def collect_flags(
    src_dir: Path,
    cargo_home: Path,
    home_dir: Path,
    target_dir: Path | None = None,
) -> list[str]:
    src = src_dir.resolve()
    cargo = cargo_home.resolve()
    home = home_dir.resolve()
    root_rules: list[tuple[str, str]] = [
        (str(src), "w"),
        (str(home), "h"),
        (str(cargo), "c"),
        (str(cargo / "registry" / "src"), "r"),
        (str(cargo / "git" / "checkouts"), "g"),
    ]
    if target_dir is not None:
        root_rules.append((str(target_dir.resolve()), "t"))
    # Order general root prefixes shallowest-first so deeper paths (e.g. src inside HOME) win under last-match-wins.
    rules: list[tuple[str, str]] = sorted(
        root_rules,
        key=lambda item: (len(Path(item[0]).parts), len(item[0]), item[0]),
    )

    # Remap every workspace and third-party crate (including nested crates), shallowest first.
    crate_roots = [
        ("k", src / "crates"),
        ("s", src / "solidcore" / "crates"),
        ("v", src / "vendor"),
    ]
    for prefix, base in crate_roots:
        if not base.is_dir():
            continue
        manifests = sorted(
            (m for m in base.rglob("Cargo.toml") if "sop-studio" not in m.relative_to(base).parts),
            key=lambda p: (len(p.parts), p.as_posix()),
        )
        for manifest in manifests:
            entry = manifest.parent
            rel_crate = entry.relative_to(src).as_posix()
            token = f"{prefix}/{opaque(rel_crate)}"
            rules.append((rel_crate, token))
            rules.append((str(entry), token))
            src_sub = entry / "src"
            if src_sub.is_dir():
                rel_src = src_sub.relative_to(src).as_posix()
                rules.append((rel_src, token))
                rules.append((str(src_sub), token))

    # Remap individual proprietary .rs files last so neither directory nor file names survive.
    proprietary_roots = [
        src / "apps" / "bom-viewer",
        src / "vendor" / "sop-studio",
    ]
    for base in proprietary_roots:
        if not base.is_dir():
            continue
        for rs_file in sorted(base.rglob("*.rs")):
            rel = rs_file.relative_to(src).as_posix()
            token = f"m/{opaque(rel)}"
            rules.append((rel, token))
            rules.append((str(rs_file), token))

    flags: list[str] = []
    seen: set[tuple[str, str]] = set()
    for src_prefix, dst_prefix in rules:
        pair = (src_prefix, dst_prefix)
        if pair in seen:
            continue
        seen.add(pair)
        flags.append(f"--remap-path-prefix={src_prefix}={dst_prefix}")
    return flags


def main() -> None:
    parser = argparse.ArgumentParser(description="Emit desensitized rustc remap flags")
    parser.add_argument("--src-dir", required=True, type=Path)
    parser.add_argument("--cargo-home", default=Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")), type=Path)
    parser.add_argument("--home", default=Path.home(), type=Path)
    parser.add_argument("--target-dir", default=None, type=Path)
    parser.add_argument("--encoded", action="store_true", help="Emit 0x1f-separated CARGO_ENCODED_RUSTFLAGS")
    args = parser.parse_args()

    flags = collect_flags(args.src_dir, args.cargo_home, args.home, args.target_dir)
    sep = "\x1f" if args.encoded else " "
    print(sep.join(flags), end="")


if __name__ == "__main__":
    main()

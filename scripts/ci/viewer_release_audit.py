#!/usr/bin/env python3
"""Check the stripped viewer without exempting source directories or crate names."""

import hashlib
import mmap
from pathlib import Path
import re
import sys

# cadmpeg-registry 0.7.13, docs/dialects.toml. Recheck the upstream document on upgrades.
DIALECTS_START = b"# Dialect identity registry. "
DIALECTS_SIZE = 97018
DIALECTS_SHA256 = "fe4a0546eb6fb028060c26eca65c3dd07ef7169964b070ad28a5e6b569a3a5ac"
CRATE_SOURCE = re.compile(rb"crates[/\\][a-zA-Z0-9_-]+[/\\]src[/\\][^\x00\r\n\"'\s]+?\.rs")


def documented_ranges(data, attribution):
    """Only complete, byte-identical documents can account for a local-looking reference."""
    start = data.find(attribution)
    if attribution and start >= 0:
        yield start, start + len(attribution), "ATTRIBUTION.md"
    start = data.find(DIALECTS_START)
    while start >= 0:
        if hashlib.sha256(data[start:start + DIALECTS_SIZE]).hexdigest() == DIALECTS_SHA256:
            yield start, start + DIALECTS_SIZE, "cadmpeg-registry/docs/dialects.toml"
            break
        start = data.find(DIALECTS_START, start + len(DIALECTS_START))


def audit(data, src_dir, home_dir, target_dir):
    checks = {
        "src_dir": re.escape(src_dir.encode()),
        "target_dir": re.escape(target_dir.encode()),
        "home_dir": re.escape(home_dir.encode()),
        "bom_viewer_src": rb"apps[/\\]bom-viewer[/\\]src[/\\]",
        "sop_studio": rb"(?i)sop[-_]studio",
        "sop_ingest": rb"(?i)sop[-_]ingest",
        "crates_rs": CRATE_SOURCE,
        "obf_app_id": b"BomDesktop",
        "obf_viewbooks": b"viewbooks",
        "obf_sap_label": "SAP新物料编码".encode(),
        "plugins_jit": rb"(?i)wasmtime|cranelift|craft_plugin_wasm",
    }
    documents = list(documented_ranges(data, (Path(src_dir) / "ATTRIBUTION.md").read_bytes()))
    documented = {name: 0 for _, _, name in documents}
    failed = []
    for name, pattern in checks.items():
        hits = 0
        examples = []
        for match in re.finditer(pattern, data):
            if name == "crates_rs":
                document = next((doc for lo, hi, doc in documents if lo <= match.start() and match.end() <= hi), None)
                if document:
                    documented[document] += 1
                    continue
            hits += 1
            if hits <= 3:
                examples.append(match.group())
        print(f"AUDIT {name}: {hits}")
        if hits:
            failed.append((name, hits, examples))
    for name, count in documented.items():
        print(f"DOCUMENTED {name}: {count} references")
    return failed


def main(exe, src_dir, home_dir, target_dir):
    with open(exe, "rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
        failed = audit(data, src_dir, home_dir, target_dir)
    if failed:
        print("DESENSITIZE_AUDIT_FAILED:", failed, file=sys.stderr)
        return 1
    print("DESENSITIZE_AUDIT_OK")
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))

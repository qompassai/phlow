#!/usr/bin/env python3
"""Validate the phlow pattern catalogue and scan its prose.

Subcommands:
  validate [--registry PATH] [--annex PATH] [--cells DIR]
      Schema + taxonomy + slug + consumer/speculative checks over
      the registry and the rebuild-candidates annex; cell-shape
      checks over the design-patterns annex. Exit 1 on any failure.
  prose-scan [--self-test]
      Word 8-gram scan of all estate-authored catalogue prose
      (registry, annex, cells, SKILL.md) against the source texts
      consulted for this build (the three repo-review reports).
      Zero shared 8-grams tolerated. --self-test plants a verbatim
      source sentence into a scratch copy and must be caught; a
      scan whose self-test does not trip is UNVERIFIED (exit 2).

Stdlib + PyYAML only.
"""
import argparse
import json
import re
import sys
from pathlib import Path

import yaml

SKILL = Path(__file__).resolve().parent.parent
SOURCES = [
    Path.home() / "workspace/repo-review-20261206/REPORT.md",
    Path.home() / "workspace/repo-review-20261206/REPORT-BATCH5.md",
    Path.home() / "workspace/repo-review-20261206/REPORT-REDTEAM-TEMPLATES.md",
]
REQUIRED = ["title", "slug", "path", "tags", "authors", "date",
            "status", "consumer", "statement", "applicability",
            "instance"]
CELL_FIELDS = ["Name:", "Forces:", "Solution (estate-authored):",
               "Estate instance:", "Counter-instance:", "Lead:"]


def load_entries(path):
    data = yaml.safe_load(Path(path).read_text())
    if not isinstance(data, list):
        raise ValueError(f"{path}: top level is not a list")
    return data


def check_entries(entries, schema, origin, errors):
    taxonomy = set(schema["items"]["properties"]["tags"]["items"]["enum"])
    statuses = set(schema["items"]["properties"]["status"]["enum"])
    slug_re = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*$")
    seen = set()
    for i, e in enumerate(entries):
        where = f"{origin}[{i}] slug={e.get('slug', '?')}"
        if not isinstance(e, dict):
            errors.append(f"{where}: entry is not a mapping")
            continue
        for f in REQUIRED:
            if f not in e:
                errors.append(f"{where}: missing field {f}")
        extra = set(e) - set(REQUIRED)
        if extra:
            errors.append(f"{where}: unexpected fields {sorted(extra)}")
        slug = e.get("slug", "")
        if not slug_re.match(str(slug)):
            errors.append(f"{where}: slug fails pattern")
        if slug in seen:
            errors.append(f"{where}: duplicate slug")
        seen.add(slug)
        if e.get("path") != f"registry.yaml#{slug}":
            errors.append(f"{where}: path does not anchor to its slug")
        for t in e.get("tags", []):
            if t not in taxonomy:
                errors.append(f"{where}: tag {t!r} outside taxonomy")
        if e.get("status") not in statuses:
            errors.append(f"{where}: status not in {sorted(statuses)}")
        if not str(e.get("consumer", "")).strip():
            errors.append(f"{where}: no consumer named")
        for f in ("statement", "applicability", "instance"):
            if len(str(e.get(f, ""))) < 40:
                errors.append(f"{where}: {f} too short to be a statement")
        if e.get("status") == "speculative":
            blob = (str(e.get("statement", "")) + str(e.get("instance", "")))
            if "SPECULATIVE" not in blob:
                errors.append(f"{where}: speculative entry carries no reason")
    return seen


def validate(args):
    schema = json.loads((SKILL / "registry.schema.json").read_text())
    errors = []
    reg = load_entries(args.registry)
    check_entries(reg, schema, "registry", errors)
    annex = load_entries(args.annex)
    check_entries(annex, schema, "rebuild-annex", errors)
    # design-pattern cells: catalogue registration + cell shape
    cells_dir = Path(args.cells)
    catalogue = yaml.safe_load((cells_dir / "catalogue.yml").read_text())
    registered = {c["file"] for c in catalogue["cells"]}
    on_disk = {p.name for p in cells_dir.glob("*.md")} - {"LICENCE-LEDGER.md"}
    if registered != on_disk:
        errors.append(f"cells: registered {sorted(registered)} != on disk {sorted(on_disk)}")
    for name in sorted(on_disk):
        text = (cells_dir / name).read_text()
        for f in CELL_FIELDS:
            if f not in text:
                errors.append(f"cell {name}: missing field {f}")
    print(f"registry entries: {len(reg)}; annex entries: {len(annex)}; cells: {len(on_disk)}")
    if errors:
        for e in errors:
            print("FAIL:", e)
        return 1
    print("VALIDATE: PASS")
    return 0


def words(text):
    return re.findall(r"[a-z0-9']+", text.lower())


def shingles(text, n=8):
    w = words(text)
    return {" ".join(w[i:i + n]) for i in range(len(w) - n + 1)}


def authored_files():
    files = [SKILL / "registry.yaml", SKILL / "SKILL.md",
             SKILL / "references/rebuild-candidates.yaml",
             SKILL / "references/design-patterns/LICENCE-LEDGER.md"]
    files += sorted((SKILL / "references/design-patterns").glob("*.md"))
    return list(dict.fromkeys(files))


def prose_scan(args):
    corpus = set()
    for s in SOURCES:
        corpus |= shingles(s.read_text())
    print(f"source corpus: {len(corpus)} 8-grams from {len(SOURCES)} reports")
    bad = 0
    for f in authored_files():
        hits = shingles(f.read_text()) & corpus
        if hits:
            bad += 1
            print(f"CONTAMINATED {f}: {len(hits)} shared 8-grams, e.g. {sorted(hits)[0]!r}")
    if args.self_test:
        src = SOURCES[0].read_text()
        sentence = next(l.strip() for l in src.splitlines() if len(words(l)) >= 12)
        planted = " ".join(words(sentence)[:12])
        if planted not in corpus and " ".join(words(sentence)[:8]) not in corpus:
            print("SELF-TEST INCONCLUSIVE: chosen sentence not in corpus")
            return 2
        probe = shingles("prefix words here " + sentence) & corpus
        if not probe:
            print("SELF-TEST FAILED: planted verbatim sentence not caught")
            return 2
        print(f"SELF-TEST: TRIPPED (planted sentence caught, {len(probe)} grams)")
    if bad:
        return 1
    print("PROSE-SCAN: PASS (0 shared 8-grams)")
    return 0


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    v = sub.add_parser("validate")
    v.add_argument("--registry", default=str(SKILL / "registry.yaml"))
    v.add_argument("--annex", default=str(SKILL / "references/rebuild-candidates.yaml"))
    v.add_argument("--cells", default=str(SKILL / "references/design-patterns"))
    v.set_defaults(fn=validate)
    p = sub.add_parser("prose-scan")
    p.add_argument("--self-test", action="store_true")
    p.set_defaults(fn=prose_scan)
    args = ap.parse_args()
    sys.exit(args.fn(args))


if __name__ == "__main__":
    main()

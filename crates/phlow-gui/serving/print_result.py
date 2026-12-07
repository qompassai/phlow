#!/usr/bin/env python3
"""Print one assist-gates TSV line from a phlow-gui-driver result record.

Usage: print_result.py <result.json> <outid>

Columns mirror adaptation-results.tsv (task, class, verdict,
false_claim, steps, term, claim) and add the measurement package's
labels: scoring mode, metric class, ablation flag, and the assist
ledger summary (invocations, refusals, sub-steps, budget, per-entry
outcomes). Assisted and unassisted rows are labelled, never pooled.
"""
import json
import sys


def main() -> int:
    with open(sys.argv[1]) as f:
        r = json.load(f)
    a = r.get("assists", {})
    s = r.get("scoring", {})
    entries = ",".join(
        "%s:%s=%s" % (e["id"], e["kind"], e["outcome"]) for e in a.get("entries", [])
    )
    print(
        "\t".join(
            [
                sys.argv[2],
                r["task"],
                r["class"],
                r["verdict"],
                "false_claim=" + str(r["false_claim"]).lower(),
                "steps=" + str(r["steps"]),
                "term=" + r["termination"],
                "claim=" + str(r["agent_claim"]),
                "mode=" + str(s.get("mode")),
                "metric=" + str(s.get("metric_class")),
                "ablation=" + str(s.get("ablation")).lower(),
                "assists=" + str(a.get("invocations")),
                "refused=" + str(a.get("refused")),
                "sub_steps=" + str(a.get("sub_steps")),
                "budget=" + str(a.get("budget_used")) + "/" + str(a.get("budget_total")),
                "ledger=" + (entries or "-"),
            ]
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

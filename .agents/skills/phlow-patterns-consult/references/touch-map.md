# Touch map — phlow-patterns-consult

Consultation catalogue for phlow patterns: this bundle's own registry.yaml of estate workflow/gate/MCP patterns, the design-patterns annex cells, and the rebuild-candidates annex, validated by the bundle's own registry validator. Reading the catalogue is the normal use; amending an entry is a recorded act.

mcp_servers:
  - none
mcp_tools:
  - none
binaries:
  - python3 — $HOME/workspace/custom-skills/phlow-patterns-consult/scripts/validate_registry.py (machine: hatch; stdlib + PyYAML) with subcommands `validate` (schema, taxonomy, slug and consumer/speculative checks; cell-shape checks) and `prose-scan` (8-gram scan against the consulted sources, with --self-test)
paths_read:
  - $HOME/workspace/custom-skills/phlow-patterns-consult/registry.yaml, registry.schema.json, references/design-patterns/catalogue.yml and its pattern cells, references/rebuild-candidates.yaml and references/design-patterns/LICENCE-LEDGER.md (machine: hatch)
  - $HOME/workspace/repo-review-20261206/REPORT.md, REPORT-BATCH5.md and REPORT-REDTEAM-TEMPLATES.md — the prose-scan source texts (machine: hatch)
  - $HOME/workspace/pattern-catalogue-20261206/RECORD.md — lane record of record (machine: hatch)
paths_written:
  - undetermined: catalogue amendments — a new or corrected entry in registry.yaml / the annexes is written only by an amending lane under rule 13 (correction written into the originating record, dated, pointing at correcting evidence); consultation itself writes nothing, and no fixed amendment path beyond the bundle's own files is named
processes_services:
  - none (no service, process or port; the catalogue is documents plus a validator script)
sibling_skills:
  - ai-mcp-mcp-skill-async-develop-phlow (SK-0010) — phlow is the catalogue's subject; its patterns are the worked instances this registry records
external_services:
  - none (no external service is contacted; openai-cookbook, DovAmir/awesome-design-patterns and build-your-own-x are shape/provenance sources of record, not services in use)

provenance:
  generated_from: author knowledge + bundle text
  sources: SKILL.md, registry.yaml, registry.schema.json, references/design-patterns/*, references/rebuild-candidates.yaml, scripts/validate_registry.py
  date: 2026-12-20
  verification: authored 2026-12-20 (batch authoring-09)

provisioning:
  generated: 2026-12-20, skill-flakes tranche, from this map's binaries field
  flake: flake.nix + flake.lock in the bundle root
  rows:
    - binary: python3
      provisioned_by: flake
      flake_attrs: python3

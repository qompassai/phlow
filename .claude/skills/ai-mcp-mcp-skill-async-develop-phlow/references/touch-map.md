# Touch map — ai-mcp-mcp-skill-async-develop-phlow

What this skill touches across the estate, extracted from the
bundle's own text. Paths use $-variable form wherever a variable
form exists (path-variable convention, 2026-12-20) and are
machine-named (hatch / primo) where a concrete path remains.

mcp_servers:
  - phlow
mcp_tools:
  - phlow_attention_alignment
  - phlow_run
  - phlow_status
binaries:
  - phlow
paths_read:
  - $HOME/workspace/repos/phlow (machine: hatch or primo (mirror trees exist on both))
  - /opt/phlow/bin/phlow (machine: primo)
  - /opt/phlow/specs/ (machine: primo)
  - /opt/phlow/tools/ (machine: primo)
paths_written:
  - $HOME/.GH/Qompass/phlow (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/tutorial-synthesis-20261127/SYNTHESIS.md (machine: hatch or primo (mirror trees exist on both))
  - /opt/phlow (machine: primo)
  - /opt/phlow/config/config.toml (machine: primo)
  - /opt/phlow/specs/agent-card.json (machine: primo)
  - /opt/phlow/specs/server.json (machine: primo)
processes_services:
  - none named in the bundle text
sibling_skills:
  - none named in the bundle text
external_services:
  - none named in the bundle text

provenance:
  generated_from: bundle text (text-extracted); skill was EXPLICIT tier in the 2026-12-20 census
  sources: SKILL.md, references/live-census-20261219.md, skill-card.md, skill.yaml
  date: 2026-12-20
  verification: distilled from the bundle's existing explicit reference enumeration; checked against it 2026-12-20

provisioning:
  generated: 2026-12-20, skill-flakes tranche, from this map's binaries field
  rows:
    - binary: phlow
      provisioned_by: mcp-server

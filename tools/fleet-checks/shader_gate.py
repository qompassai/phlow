#!/usr/bin/env python3
"""Fleet check: shader gate for the torogao render3d shader set.

Contract: the workspace's `torogao-render3d` shaders compile with
the build's own truth, and their compiled parameter blocks match
the declared parameter block. Two gates in one admission check
(shader-tooling walk, Item 5 / plan §6):

(a) Build-truth compile. The shader program list is read from the
    crate's own `build.rs` (`compile(&shader_dir, &out_dir, NAME,
    STAGE)` calls), and each program is compiled with the exact
    argv `build.rs` uses: `glslc -fshader-stage=<stage>
    -I<shader_dir> -o <out> <src>`. A compile failure is a defect
    (exit 1) and the compiler's diagnostic is printed.

(b) Parameter-block reflection diff. Each compiled program is
    reflected with `spirv-cross --reflect`; the reflected uniform
    and push-constant blocks (member name, type, offset) are
    diffed against the declared parameter block given by
    `--declaration` (JSON: {"programs": {PROGRAM: {BLOCK:
    [{"name": ..., "type": ..., "offset": ...}]}}}). Any drift —
    a missing, extra, retyped, or re-offset member, in either
    direction — is a defect (exit 1) and names the member.

    The declaration is an operator-side artefact (it lives outside
    the workspace, like the tree_freeze record, so the measured
    tree cannot rewrite its own contract). When no declaration is
    supplied, part (b) is NOT RUN and the check fails closed:
    exit 2, never 0. A clean compile alone is not a pass.

Exit codes: 0 = both gates pass, 1 = a gate found a defect,
2 = unproven (missing workspace/build.rs/shader/declaration/tool,
unparseable declaration, timeout — the check itself could not
run). 1 and 2 are never conflated.

Scope note: plan §6 also named a theodolite-diagnostics component
for this check; the commissioning brief for this lane scoped the
check to (a) + (b), so diagnostics stay with the bridge routes.
SSBO blocks are not diffed: their reflected members are runtime
arrays, not host-filled parameter blocks.
"""

import argparse
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

COMPILE_TIMEOUT_S = 120
REFLECT_TIMEOUT_S = 60
COMPILE_CALL = re.compile(
    r'compile\(&shader_dir,\s*&out_dir,\s*"([^"]+)",\s*"([^"]+)"\)'
)


class Unproven(Exception):
    """The check itself could not run: exit 2."""


def run(argv, timeout):
    try:
        return subprocess.run(
            argv, capture_output=True, text=True, timeout=timeout
        )
    except subprocess.TimeoutExpired:
        raise Unproven(f"timeout after {timeout}s: {' '.join(argv)}")
    except OSError as exc:
        raise Unproven(f"cannot spawn {argv[0]}: {exc}")


def program_list(build_rs):
    text = build_rs.read_text(encoding="utf-8")
    programs = COMPILE_CALL.findall(text)
    if not programs:
        raise Unproven(f"no compile() calls parsed from {build_rs}")
    return programs


def compile_all(shader_dir, programs, out_dir):
    """Gate (a). Returns {program: spv_path}; raises SystemExit(1)
    via Defect on the first compile failure."""
    spvs = {}
    for name, stage in programs:
        src = shader_dir / name
        if not src.is_file():
            raise Unproven(f"shader listed in build.rs is missing: {src}")
        out = out_dir / f"{name}.spv"
        proc = run(
            [
                "glslc",
                f"-fshader-stage={stage}",
                f"-I{shader_dir}",
                "-o",
                str(out),
                str(src),
            ],
            COMPILE_TIMEOUT_S,
        )
        if proc.returncode != 0:
            print(f"shader_gate: FAIL compile {name} ({stage})")
            for line in (proc.stderr or proc.stdout).splitlines():
                print(f"  {line}")
            raise Defect()
        print(f"shader_gate: compile {name} ({stage}) ok")
        spvs[name] = out
    return spvs


class Defect(Exception):
    """A gate found a defect: exit 1."""


def reflected_blocks(spv):
    proc = run(["spirv-cross", str(spv), "--reflect"], REFLECT_TIMEOUT_S)
    if proc.returncode != 0:
        raise Unproven(f"spirv-cross failed on {spv}: {proc.stderr.strip()}")
    try:
        doc = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise Unproven(f"spirv-cross reflection is not JSON for {spv}: {exc}")
    types = doc.get("types", {})
    blocks = {}
    for section in ("ubos", "push_constants"):
        for entry in doc.get(section, []):
            body = types.get(entry.get("type"), {})
            members = [
                {
                    "name": m.get("name"),
                    "type": m.get("type"),
                    "offset": m.get("offset"),
                }
                for m in body.get("members", [])
            ]
            blocks[entry.get("name")] = members
    return blocks


def diff_blocks(program, declared, reflected):
    """Returns a list of named drift findings (empty = agreement)."""
    findings = []
    for block in sorted(set(declared) | set(reflected)):
        if block not in reflected:
            findings.append(f"{program}:{block}: declared block not reflected")
            continue
        if block not in declared:
            findings.append(f"{program}:{block}: reflected block not declared")
            continue
        want = {m["name"]: m for m in declared[block]}
        got = {m["name"]: m for m in reflected[block]}
        for member in sorted(set(want) | set(got)):
            if member not in got:
                findings.append(f"{program}:{block}.{member}: declared, not reflected")
            elif member not in want:
                findings.append(f"{program}:{block}.{member}: reflected, not declared")
            else:
                for field in ("type", "offset"):
                    if want[member].get(field) != got[member].get(field):
                        findings.append(
                            f"{program}:{block}.{member}: {field} "
                            f"declared {want[member].get(field)!r} "
                            f"!= reflected {got[member].get(field)!r}"
                        )
    return findings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workspace", required=True)
    parser.add_argument("--declaration")
    parser.add_argument(
        "--crate",
        default="crates/torogao-render3d",
        help="workspace-relative crate carrying build.rs + shaders/",
    )
    args = parser.parse_args(argv)

    workspace = Path(args.workspace)
    if not workspace.is_dir():
        print(f"shader_gate: UNPROVEN workspace not a directory: {workspace}")
        return 2
    crate = workspace / args.crate
    build_rs = crate / "build.rs"
    shader_dir = crate / "shaders"
    if not build_rs.is_file():
        print(f"shader_gate: UNPROVEN no build.rs at {build_rs}")
        return 2
    if shutil.which("glslc") is None:
        print("shader_gate: UNPROVEN glslc not on PATH")
        return 2

    try:
        programs = program_list(build_rs)
        with tempfile.TemporaryDirectory(prefix="shader-gate-") as tmp:
            spvs = compile_all(shader_dir, programs, Path(tmp))
            print(f"shader_gate: compile gate ok ({len(programs)} programs)")

            if not args.declaration:
                print(
                    "shader_gate: paramblock NOT-RUN "
                    "(no --declaration supplied; failing closed)"
                )
                print("shader_gate: UNPROVEN parameter block not checked")
                return 2
            declaration_path = Path(args.declaration)
            if not declaration_path.is_file():
                print(
                    "shader_gate: UNPROVEN declaration not found: "
                    f"{declaration_path}"
                )
                return 2
            if shutil.which("spirv-cross") is None:
                print("shader_gate: UNPROVEN spirv-cross not on PATH")
                return 2
            try:
                declaration = json.loads(
                    declaration_path.read_text(encoding="utf-8")
                )
            except (OSError, json.JSONDecodeError) as exc:
                print(f"shader_gate: UNPROVEN declaration unreadable: {exc}")
                return 2
            declared_programs = declaration.get("programs")
            if not isinstance(declared_programs, dict):
                print("shader_gate: UNPROVEN declaration has no 'programs' object")
                return 2

            findings = []
            built = {name for name, _ in programs}
            for program in sorted(set(declared_programs) | built):
                if program not in built:
                    findings.append(f"{program}: declared, not built")
                    continue
                if program not in declared_programs:
                    findings.append(f"{program}: built, not declared")
                    continue
                findings.extend(
                    diff_blocks(
                        program,
                        declared_programs[program],
                        reflected_blocks(spvs[program]),
                    )
                )
            if findings:
                for finding in findings:
                    print(f"shader_gate: FAIL paramblock {finding}")
                print(f"shader_gate: FAIL ({len(findings)} drift findings)")
                return 1
            print(
                "shader_gate: paramblock gate ok "
                f"({len(built)} programs, declaration {declaration_path})"
            )
    except Unproven as exc:
        print(f"shader_gate: UNPROVEN {exc}")
        return 2
    except Defect:
        print("shader_gate: FAIL (compile defect above)")
        return 1

    print("shader_gate: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Fleet check: shader gate for the torogao render3d shader set.

Contract: the workspace's `torogao-render3d` shaders compile with
the build's own truth, and their compiled parameter blocks match
the declared parameter blocks. Two gates in one admission check
(shader-tooling walk, Item 5 / plan §6):

(a) Build-truth compile. The shader program list is read from the
    crate's own `build.rs` (`compile(&shader_dir, &out_dir, NAME,
    STAGE)` calls), and each program is compiled with the exact
    argv `build.rs` uses: `glslc -fshader-stage=<stage>
    -I<shader_dir> -o <out> <src>`. A compile failure is a defect
    (exit 1) and the compiler's diagnostic is printed.

(b) Parameter-block reflection diff. Each compiled program is
    reflected with `spirv-cross --reflect`; the reflected blocks
    (uniform, storage, and push-constant) are diffed against the
    canonical declaration file `paramblocks.json`
    (format `torogao-paramblocks/1`, shader-tooling walk Items
    2+3), consumed from the workspace tree itself at
    `crates/torogao-render3d/shaders/paramblocks.json` — the
    measured tree carries its own contract, versioned with the
    shaders it describes. The diff follows the declaration file's
    own conventions, mirroring the Items 2+3 gate
    (`spirv-paramblock-check`): canonical blocks carry member
    lists; programs carry per-program expectations (which blocks,
    at which set/binding, and for the Uniforms block a prefix
    depth — the bound buffer always carries the full block and
    shaders declare prefixes); push blocks are declared inline
    per program; struct-typed members are compared recursively.
    Expected member offsets are computed from the declared
    members under std140/std430 layout rules and compared with
    the reflected offsets; a uniform block's reflected block_size
    is compared too. Any drift — a missing, extra, renamed,
    reordered, retyped, re-offset, or resized member or block,
    in either direction — is a defect (exit 1) and names the
    member. The declaration's `pending` section (parameter
    conventions of lanes that have not landed) is never gated.

    Supersession note: part (b) originally diffed against an
    operator-side interim declaration
    (`torogao-render3d-params/0-interim`, outside the workspace)
    because the canonical file had not landed. The canonical
    file landed on torogao main at `a28df05d`; the interim file
    is retired and this check reads the canonical declaration
    from the workspace tree. See the Item 5 build record.

    When the workspace tree carries no `paramblocks.json`, part
    (b) is NOT RUN and the check fails closed: exit 2, never 0.
    A clean compile alone is not a pass.

Exit codes: 0 = both gates pass, 1 = a gate found a defect,
2 = unproven (missing workspace/build.rs/shader/declaration/tool,
unparseable or internally inconsistent declaration, timeout —
the check itself could not run). 1 and 2 are never conflated.

Scope note: plan §6 also named a theodolite-diagnostics component
for this check; the commissioning brief for this lane scoped the
check to (a) + (b), so diagnostics stay with the bridge routes.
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
DECL_NAME = "paramblocks.json"
DECL_FORMAT = "torogao-paramblocks/1"


class Unproven(Exception):
    """The check itself could not run: exit 2."""


class Defect(Exception):
    """A gate found a defect: exit 1."""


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
    """Gate (a). Returns {program: spv_path}; raises Defect on the
    first compile failure."""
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


# ---------- layout engine (std140 / std430) ----------
# Mirrors the Items 2+3 gate (spirv-paramblock-check): the
# canonical declaration declares member name/type/array only, so
# expected offsets are computed from the declared members under
# the layout rules and compared with the reflected offsets.

def _round_up(x, a):
    return (x + a - 1) // a * a


def _vec_parts(t):
    """Component count for vec types, else None."""
    for prefix in ("", "i", "u", "b", "d"):
        if t.startswith(prefix + "vec"):
            try:
                return int(t[len(prefix) + 3:])
            except ValueError:
                return None
    return None


def type_metrics(t, layout, structs):
    """(size, align) of a non-array type under the given layout."""
    if t in ("float", "int", "uint", "bool"):
        return (4, 4)
    if t in ("double",):
        return (8, 8)
    n = _vec_parts(t)
    if n is not None:
        comp = 8 if t.startswith("dvec") else 4
        size = comp * n
        align = comp * (2 if n == 2 else 4)
        return (size, align)
    if t.startswith("mat"):
        try:
            cols = int(t[3:])
        except ValueError:
            cols = 4
        col_size, col_align = type_metrics("vec%d" % cols, layout, structs)
        if layout == "std140":
            stride = _round_up(col_size, 16)
            return (stride * cols, 16)
        stride = _round_up(col_size, col_align)
        return (stride * cols, col_align)
    if t in structs:
        _, size, align = layout_members(structs[t]["members"], layout, structs)
        return (size, align)
    raise Unproven(f"declaration uses unknown type {t!r}")


def member_footprint(m, layout, structs):
    """(size, align, stride) for one declared member."""
    size, align = type_metrics(m["type"], layout, structs)
    arr = m.get("array")
    if arr is None:
        return (size, align, None)
    if layout == "std140":
        stride = _round_up(size, 16)
        a_align = max(align, 16) if m["type"] not in structs else align
    else:
        stride = _round_up(size, align)
        a_align = align
    if arr == 0:
        return (0, a_align, stride)
    return (stride * arr, a_align, stride)


def layout_members(members, layout, structs):
    """Lay out a member list. Returns (offsets, total_size,
    block_align)."""
    offsets = []
    cur = 0
    max_align = 1
    for m in members:
        size, align, _ = member_footprint(m, layout, structs)
        cur = _round_up(cur, align)
        offsets.append(cur)
        cur += size
        max_align = max(max_align, align)
    if layout == "std140":
        block_align = _round_up(max_align, 16)
    else:
        block_align = max_align
    return offsets, _round_up(cur, block_align), block_align


# ---------- reflection ----------

def reflected_blocks(spv):
    """Normalize spirv-cross reflection into
    ({kind: {name: block}}, {struct_name: [members]})."""
    proc = run(["spirv-cross", str(spv), "--reflect"], REFLECT_TIMEOUT_S)
    if proc.returncode != 0:
        raise Unproven(f"spirv-cross failed on {spv}: {proc.stderr.strip()}")
    try:
        doc = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise Unproven(f"spirv-cross reflection is not JSON for {spv}: {exc}")
    types = doc.get("types", {})

    def resolve_type(tid):
        t = types.get(tid)
        if isinstance(t, dict) and "members" in t:
            return t.get("name", tid)
        return tid

    def norm_member(m):
        return {
            "name": m.get("name"),
            "type": resolve_type(m.get("type")),
            "offset": m.get("offset"),
            "array": (m.get("array") or [None])[0] if "array" in m else None,
        }

    structs = {}
    for tid, t in types.items():
        if isinstance(t, dict) and "members" in t and t.get("name"):
            structs[t["name"]] = [norm_member(m) for m in t["members"]]
    blocks = {}
    for section, kind in (
        ("ubos", "ubo"),
        ("ssbos", "ssbo"),
        ("push_constants", "push"),
    ):
        for entry in doc.get(section, []):
            body = types.get(entry.get("type"), {})
            name = body.get("name") or entry.get("name")
            blocks.setdefault(kind, {})[name] = {
                "set": entry.get("set"),
                "binding": entry.get("binding"),
                "size": entry.get("block_size"),
                "members": [norm_member(m) for m in body.get("members", [])],
            }
    return blocks, structs


# ---------- the diff ----------

def fmt_member(m):
    if m.get("array") is None:
        return "%s %s" % (m["type"], m["name"])
    if m["array"] == 0:
        return "%s %s[]" % (m["type"], m["name"])
    return "%s %s[%d]" % (m["type"], m["name"], m["array"])


def fmt_array(a):
    if a is None:
        return "scalar"
    if a == 0:
        return "unsized"
    return "[%d]" % a


def compare_members(where, exp_members, layout, exp_structs,
                    got_members, got_structs, findings):
    """Diff one member list in declaration order. Returns the
    declared layout's total size."""
    if len(exp_members) != len(got_members):
        findings.append(
            f"{where}: member count differs: declared "
            f"{len(exp_members)}, reflected {len(got_members)} "
            f"(declared: {', '.join(fmt_member(m) for m in exp_members)}; "
            f"reflected: {', '.join(fmt_member(m) for m in got_members)})"
        )
    offsets, total, _ = layout_members(exp_members, layout, exp_structs)
    for i, em in enumerate(exp_members):
        if i >= len(got_members):
            findings.append(
                f"{where}.{em['name']}: declared, not reflected")
            continue
        gm = got_members[i]
        if em["name"] != gm["name"]:
            findings.append(
                f"{where}: member {i} renamed or reordered: "
                f"declared {em['name']!r}, reflected {gm['name']!r}")
            continue
        if em["type"] != gm["type"]:
            findings.append(
                f"{where}.{em['name']}: type declared {em['type']!r} "
                f"!= reflected {gm['type']!r}")
        if em.get("array") != gm.get("array"):
            findings.append(
                f"{where}.{em['name']}: array declared "
                f"{fmt_array(em.get('array'))} != reflected "
                f"{fmt_array(gm.get('array'))}")
        if gm.get("offset") is not None and gm["offset"] != offsets[i]:
            findings.append(
                f"{where}.{em['name']}: offset declared-layout "
                f"{offsets[i]} != reflected {gm['offset']}")
        if em["type"] in exp_structs and gm["type"] == em["type"]:
            compare_members(
                f"{where}: struct {em['type']}",
                exp_structs[em["type"]]["members"],
                exp_structs[em["type"]]["layout"], exp_structs,
                got_structs.get(em["type"], []), got_structs, findings)
    for j in range(len(exp_members), len(got_members)):
        findings.append(
            f"{where}.{got_members[j]['name']}: reflected, not declared")
    return total


def load_declaration(shader_dir):
    """The canonical declaration, consumed from the workspace
    tree. Returns (canonical_blocks, structs, programs_by_source).
    Raises Unproven when the gate cannot run."""
    decl_path = shader_dir / DECL_NAME
    if not decl_path.is_file():
        print(
            "shader_gate: paramblock NOT-RUN "
            f"(no {DECL_NAME} in the workspace tree; failing closed)"
        )
        raise Unproven(f"declaration not found: {decl_path}")
    try:
        decl = json.loads(decl_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise Unproven(f"declaration unreadable: {exc}")
    if decl.get("format") != DECL_FORMAT:
        raise Unproven(
            f"declaration format is {decl.get('format')!r}, "
            f"expected {DECL_FORMAT!r}")
    canonical = {}
    structs = {}
    for b in decl.get("blocks", []):
        if not isinstance(b, dict) or "name" not in b or "members" not in b:
            raise Unproven("declaration block entry is malformed")
        if b.get("kind") == "struct":
            structs[b["name"]] = b
        else:
            canonical[b["name"]] = b
    programs = {}
    for p in decl.get("programs", []):
        if not isinstance(p, dict) or "source" not in p:
            raise Unproven("declaration program entry is malformed")
        programs[p["source"]] = p
    return canonical, structs, programs


def expected_blocks(program_entry, canonical):
    """Resolve one program's declared expectations, following the
    declaration file's conventions: a `ref` entry names a
    canonical block (a `members` count on the entry is a prefix
    depth — only that many leading members are expected); an
    inline entry declares its members in place (push blocks)."""
    expected = []
    for pb in program_entry.get("blocks", []):
        if "ref" in pb:
            cb = canonical.get(pb["ref"])
            if cb is None:
                raise Unproven(
                    f"program {program_entry['source']} references "
                    f"undeclared block {pb['ref']!r}")
            members = cb["members"]
            if "members" in pb:
                members = members[:pb["members"]]
            expected.append({
                "name": pb["ref"], "kind": cb["kind"],
                "layout": cb["layout"], "set": pb.get("set"),
                "binding": pb.get("binding"), "members": members,
            })
        else:
            expected.append({
                "name": pb["name"], "kind": pb["kind"],
                "layout": "std430", "set": pb.get("set"),
                "binding": pb.get("binding"), "members": pb["members"],
            })
    return expected


def diff_program(program, entry, canonical, structs, spv):
    """Returns (findings, n_members_compared)."""
    findings = []
    got, got_structs = reflected_blocks(spv)
    expected = expected_blocks(entry, canonical)
    seen = set()
    n_members = 0
    for eb in expected:
        where = f"{program}:{eb['name']}"
        gb = got.get(eb["kind"], {}).get(eb["name"])
        if gb is None:
            findings.append(f"{where}: declared block not reflected")
            continue
        seen.add((eb["kind"], eb["name"]))
        if eb["set"] is not None and gb["set"] != eb["set"]:
            findings.append(
                f"{where}: set declared {eb['set']} "
                f"!= reflected {gb['set']}")
        if eb["binding"] is not None and gb["binding"] != eb["binding"]:
            findings.append(
                f"{where}: binding declared {eb['binding']} "
                f"!= reflected {gb['binding']}")
        total = compare_members(
            where, eb["members"], eb["layout"], structs,
            gb["members"], got_structs, findings)
        n_members += len(eb["members"])
        if eb["kind"] == "ubo" and gb["size"] not in (None, 0):
            if gb["size"] != total:
                findings.append(
                    f"{where}: block size declared-layout {total} "
                    f"!= reflected {gb['size']}")
    for kind, by_name in got.items():
        for name in by_name:
            if (kind, name) not in seen:
                findings.append(
                    f"{program}:{name}: reflected block not declared")
    return findings, n_members


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workspace", required=True)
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

            if shutil.which("spirv-cross") is None:
                print("shader_gate: UNPROVEN spirv-cross not on PATH")
                return 2
            canonical, structs, decl_programs = load_declaration(shader_dir)

            findings = []
            n_members = 0
            for name, _stage in programs:
                entry = decl_programs.get(name)
                if entry is None:
                    findings.append(
                        f"{name}: built, not declared in {DECL_NAME}")
                    continue
                f, n = diff_program(
                    name, entry, canonical, structs, spvs[name])
                findings.extend(f)
                n_members += n
            if findings:
                for finding in findings:
                    print(f"shader_gate: FAIL paramblock {finding}")
                print(f"shader_gate: FAIL ({len(findings)} drift findings)")
                return 1
            print(
                "shader_gate: paramblock gate ok "
                f"({len(programs)} programs, {n_members} declared "
                f"members verified, declaration {shader_dir / DECL_NAME})"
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

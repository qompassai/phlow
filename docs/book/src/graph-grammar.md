# Graph grammar: authoring, publishing, migrating

Phlow's workflow graphs follow three rules. They exist because
graph-authoring tools elsewhere (the Scenario workflow skills this
grammar was reverse-engineered from, and ComfyUI in daily estate
practice) each teach one of them the hard way. In phlow they are not
conventions: the `graph` module of `phlow-config` enforces them in
types, in the compiled form, and in the migration tooling.

## Rule 1 — Two representations, and staleness is a state

A graph exists as an editable document (`GraphDoc`) and as a compiled
form (`PublishedGraph`), produced by publishing. Editing the document
does not touch the published form — the stale compiled form is what
runs until re-publish. That is not a defect to hide; it is a state to
name:

- The published form carries the SHA-256 digest of the document it
  was compiled from. `PublishedGraph::state` reports `Current` or
  `Stale` with both digests.
- Admission refuses a stale document by default
  (`StalePolicy::RefuseStale`) — the same digest-at-admission idiom
  as the executable pins in `phlow-checks`.
- Running the stale form anyway is possible only as the named act
  `StalePolicy::UseStaleKnowingly`, and the admission receipt records
  `stale: true` with both digests. A knowingly-stale run is a fact in
  the receipt, not a surprise discovered from divergent behaviour.

## Rule 2 — A list input is one joint invocation

Cardinality is declared on the port, never inferred from the wiring.
An edge joins only ports of equal cardinality, so a list can never
fan out (or collapse) implicitly:

- A node whose input is `Many` receives the whole list in **one**
  invocation. In the compiled plan that node is exactly one
  `PlanStep::Joint`.
- Per-item processing exists only as an explicit loop node
  (`NodeKind::Loop`) naming its body step and the body input it
  feeds. It compiles to `PlanStep::PerItem` — the only per-item step
  a plan can contain.
- The compiled plan is therefore the priced form: joint and per-item
  work are different, countable things in it. (The source system
  priced a dry run as one loop iteration whatever the list length;
  pricing off the plan makes that trap impossible to fall into
  silently.)

## Rule 3 — Foreign graphs are translated, never run

A graph authored in another system — a ComfyUI export is the case
that matters, because the estate does not run ComfyUI — enters phlow
only through translation:

1. **Reduce the export to a table locally.** Do not paste a foreign
   graph into a conversation and improvise. The export is data: parse
   it (`ForeignGraph::parse_api_json`, bounded, structure and
   literals only) and work against the translation table.
2. **Translate node by node.** The `TranslationTable` maps each
   foreign class type to a native step, or names it `Unmappable`
   with a reason. Which of a kind's inputs are list-valued is a fact
   about the kind, so it lives in the table entry (`many_inputs`) —
   that is where Rule 2's knowledge comes from during migration.
3. **Every node accounted for.** `translate` returns a
   `TranslationReport` with exactly one account per foreign node:
   translated, unmappable, or missing from the table. If any node is
   untranslated, translation fails closed: the report is the result,
   and no partial graph is produced. Extending coverage means
   extending the table — deliberately, one kind at a time.

## Persistence and `phlow run`

A graph persists as one JSON bundle (`phlow graph publish doc.json
--out bundle.json`): the document, its published form, and a bundle
digest covering both. Loading revalidates the document through the
grammar's constructors and verifies the bundle digest before
anything runnable exists, so a tampered document, published digest,
or plan fails by name. Saving never judges staleness and loading
never admits; `phlow graph check bundle.json` reports the pair's
publication state, and admission happens at run time under the
staleness law above: `phlow run --graph bundle.json` refuses a stale
graph naming both digests, and `--admit-stale` runs it knowingly with
`stale: true` on the run report's `graph` object. The admitted plan
is rendered in plan order as one bounded task and handed to the same
planner → coder → reviewer runtime as a bare `run`; task words are
the run context and the per-item list for loop steps (a loop step
with no words refuses by name). A graph grants no trust and names no
commands; node parameters are data in the task text, never argv.

## What is deliberately not here yet

Loop bodies are single named steps, not nested subgraphs.
Translation tables are Rust data, not operator files. The foreign
parser covers the ComfyUI API format, not the canvas export. Each of
those is a separate, named decision; the grammar above is the part
they must all obey.

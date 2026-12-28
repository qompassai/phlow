//! Graph-authoring grammar: validated workflow graph documents, the
//! publish/compile split, staleness admission, and foreign-graph
//! migration.
//!
//! Plain words: a workflow graph exists in two representations. The
//! [`GraphDoc`] is the editable form. [`GraphDoc::publish`] compiles it
//! to a [`PublishedGraph`] — the runnable form, carrying the SHA-256
//! digest of the document it was compiled from. Editing the document
//! afterwards does not touch the published form; it makes it *stale*,
//! and staleness is explicit, inspectable state
//! ([`PublishedGraph::state`]), never a surprise. Admission
//! ([`PublishedGraph::admit`]) refuses a stale document by default —
//! the same digest-at-admission idiom as `phlow-checks` executable
//! pins — and the one deliberate exception, running the stale form
//! knowingly, is a named policy that returns a receipt saying so.
//!
//! Cardinality is a property of the port type. A port declares
//! [`Cardinality::One`] or [`Cardinality::Many`]; an edge is valid only
//! when both ends agree, so nothing fans out implicitly. A node fed a
//! `Many` input receives the whole list in one joint invocation — in
//! the compiled plan that is exactly one [`PlanStep::Joint`]. Per-item
//! processing exists only as the explicit [`NodeKind::Loop`], which
//! compiles to the plan's only per-item step kind,
//! [`PlanStep::PerItem`]. The compiled plan is therefore the priced,
//! countable form: joint and per-item work are different things in it.
//!
//! Foreign graphs (today: ComfyUI API-format exports) are never run.
//! They are *translated*: [`ForeignGraph::parse_api_json`] reads the
//! export under hard bounds, and [`translate`] walks it node by node
//! against a [`TranslationTable`]. Every foreign node is accounted for
//! exactly once in the [`TranslationReport`]; if any node cannot be
//! translated, translation fails closed and produces a report, never a
//! partial graph. See `docs/book/src/graph-grammar.md` for the method.
//!
//! # Bounds
//!
//! - [`GRAPH_NODES_MAX`], [`GRAPH_EDGES_MAX`]: document size.
//! - [`GRAPH_ID_CHARS_MAX`], [`GRAPH_PORT_NAME_CHARS_MAX`],
//!   [`GRAPH_PARAM_KEY_CHARS_MAX`], [`GRAPH_PARAM_VALUE_CHARS_MAX`]:
//!   identifier and parameter sizes.
//! - [`GRAPH_PORTS_PER_NODE_MAX`], [`GRAPH_PARAMS_PER_NODE_MAX`]:
//!   per-node fan-in and parameter count.
//! - [`FOREIGN_GRAPH_BYTES_MAX`]: largest foreign export accepted
//!   (matches the `phlow-json` input cap).
//! - [`TRANSLATION_ENTRIES_MAX`], [`TRANSLATION_REASON_CHARS_MAX`]:
//!   translation-table size and unmappable-reason length.
//!
//! # Unsafe policy
//!
//! This module adds no unsafe code; the crate forbids it outright.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use sha2::{Digest, Sha256};

// --- Named bounds (units in the name) --------------------------------------

/// Maximum nodes in one graph document.
pub const GRAPH_NODES_MAX: usize = 256;
/// Maximum edges in one graph document.
pub const GRAPH_EDGES_MAX: usize = 1024;
/// Maximum node-identifier length, in characters.
pub const GRAPH_ID_CHARS_MAX: usize = 64;
/// Maximum ports (inputs or outputs) on one node.
pub const GRAPH_PORTS_PER_NODE_MAX: usize = 32;
/// Maximum port-name length, in characters.
pub const GRAPH_PORT_NAME_CHARS_MAX: usize = 64;
/// Maximum literal parameters on one node.
pub const GRAPH_PARAMS_PER_NODE_MAX: usize = 64;
/// Maximum parameter-key length, in characters.
pub const GRAPH_PARAM_KEY_CHARS_MAX: usize = 64;
/// Maximum parameter-value length, in characters.
pub const GRAPH_PARAM_VALUE_CHARS_MAX: usize = 512;
/// Largest foreign graph export accepted, in bytes.
pub const FOREIGN_GRAPH_BYTES_MAX: usize = 1_048_576;
/// Maximum output-slot index in a foreign link.
pub const FOREIGN_SLOT_MAX: u64 = 1024;
/// Maximum entries in one translation table.
pub const TRANSLATION_ENTRIES_MAX: usize = 512;
/// Maximum foreign class-type length, in characters.
pub const TRANSLATION_KIND_CHARS_MAX: usize = 128;
/// Maximum unmappable-reason length, in characters.
pub const TRANSLATION_REASON_CHARS_MAX: usize = 256;
/// Hex characters in a SHA-256 digest.
pub const DIGEST_HEX_CHARS: usize = 64;

const _: () = assert!(0 < GRAPH_NODES_MAX && GRAPH_NODES_MAX <= 4096);
const _: () = assert!(0 < GRAPH_EDGES_MAX && GRAPH_EDGES_MAX <= 16_384);
const _: () = assert!(0 < GRAPH_ID_CHARS_MAX && GRAPH_ID_CHARS_MAX <= 256);
const _: () = assert!(0 < FOREIGN_GRAPH_BYTES_MAX);

// --- Errors ------------------------------------------------------------------

/// All the ways graph validation, publication, admission, or migration
/// can fail. Nothing in this module panics on authored input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    /// An identifier (node id, port name, parameter key) is empty, too
    /// long, or carries characters outside `[A-Za-z0-9._-]`.
    InvalidIdentifier { what: &'static str, value: String },
    /// A text field exceeded its named bound.
    TextTooLong {
        what: &'static str,
        chars: usize,
        max: usize,
    },
    /// The document holds more nodes than [`GRAPH_NODES_MAX`].
    TooManyNodes { count: usize },
    /// The document holds more edges than [`GRAPH_EDGES_MAX`].
    TooManyEdges { count: usize },
    /// A node exceeds the port or parameter bounds.
    NodeTooLarge { node: String, what: &'static str },
    /// Two nodes share one identifier.
    DuplicateNode { id: String },
    /// One node declares the same port name twice on one side.
    DuplicatePort { node: String, port: String },
    /// An edge, loop body, or body input names a node that does not
    /// exist.
    UnknownNode { id: String },
    /// An edge names a port the node does not declare on that side.
    UnknownPort { node: String, port: String },
    /// The same edge appears twice.
    DuplicateEdge {
        from_node: String,
        from_port: String,
        to_node: String,
        to_port: String,
    },
    /// An edge joins ports of different cardinality. A list never
    /// fans out or collapses implicitly; per-item work needs a loop.
    CardinalityMismatch {
        from_node: String,
        from_port: String,
        to_node: String,
        to_port: String,
    },
    /// A step node was given a loop body, or a loop node has none.
    BodyShape { node: String },
    /// A loop names a body that is not a step, is shared with another
    /// loop, or whose named input is missing, not single-cardinality,
    /// or fed by a direct edge.
    BodyInvalid { node: String, reason: &'static str },
    /// The graph is not a DAG.
    Cycle,
    /// Admission was asked to run a published form whose document has
    /// since been edited, under the default refuse-stale policy.
    StaleGraph {
        published_digest: String,
        current_digest: String,
    },
    /// A foreign export exceeds [`FOREIGN_GRAPH_BYTES_MAX`].
    ForeignTooLarge { bytes: usize },
    /// A foreign export is not valid JSON.
    ForeignParse { message: String },
    /// A foreign export's shape is not the known API format. The
    /// parser names what it found instead of guessing.
    ForeignShape { message: String },
    /// The translation table exceeds its bounds or repeats a kind.
    InvalidTable { reason: String },
    /// At least one foreign node could not be translated. The report
    /// accounts for every foreign node exactly once; no document is
    /// produced.
    TranslationIncomplete { report: TranslationReport },
    /// A stored published form (graph persistence) carries a source
    /// digest that is not a 64-character lowercase hex SHA-256.
    InvalidDigest { value: String },
    /// A stored published form (graph persistence) carries a plan
    /// that is not structurally a plan: too many steps, a repeated
    /// step target, or a malformed step.
    InvalidPlan { reason: String },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::InvalidIdentifier { what, value } => {
                write!(f, "invalid {what} identifier: {value:?}")
            }
            GraphError::TextTooLong { what, chars, max } => {
                write!(f, "{what} is {chars} characters, over the {max} maximum")
            }
            GraphError::TooManyNodes { count } => {
                write!(
                    f,
                    "graph holds {count} nodes, over the {GRAPH_NODES_MAX} maximum"
                )
            }
            GraphError::TooManyEdges { count } => {
                write!(
                    f,
                    "graph holds {count} edges, over the {GRAPH_EDGES_MAX} maximum"
                )
            }
            GraphError::NodeTooLarge { node, what } => {
                write!(f, "node {node:?} exceeds the {what} bound")
            }
            GraphError::DuplicateNode { id } => write!(f, "duplicate node id: {id:?}"),
            GraphError::DuplicatePort { node, port } => {
                write!(f, "node {node:?} declares port {port:?} twice")
            }
            GraphError::UnknownNode { id } => write!(f, "unknown node: {id:?}"),
            GraphError::UnknownPort { node, port } => {
                write!(f, "node {node:?} has no port {port:?} on that side")
            }
            GraphError::DuplicateEdge {
                from_node,
                from_port,
                to_node,
                to_port,
            } => write!(
                f,
                "duplicate edge: {from_node}.{from_port} -> {to_node}.{to_port}"
            ),
            GraphError::CardinalityMismatch {
                from_node,
                from_port,
                to_node,
                to_port,
            } => write!(
                f,
                "cardinality mismatch: {from_node}.{from_port} -> {to_node}.{to_port} \
                 (a list never fans out or collapses implicitly; use a loop node)"
            ),
            GraphError::BodyShape { node } => {
                write!(f, "node {node:?}: only a loop node carries a body")
            }
            GraphError::BodyInvalid { node, reason } => {
                write!(f, "loop {node:?}: body invalid: {reason}")
            }
            GraphError::Cycle => write!(f, "graph is not a DAG (cycle present)"),
            GraphError::StaleGraph {
                published_digest,
                current_digest,
            } => write!(
                f,
                "published graph is stale: published digest {published_digest}, \
                 current document digest {current_digest}"
            ),
            GraphError::ForeignTooLarge { bytes } => {
                write!(
                    f,
                    "foreign graph is {bytes} bytes, over the {FOREIGN_GRAPH_BYTES_MAX} maximum"
                )
            }
            GraphError::ForeignParse { message } => {
                write!(f, "foreign graph is not valid JSON: {message}")
            }
            GraphError::ForeignShape { message } => {
                write!(f, "foreign graph shape not recognised: {message}")
            }
            GraphError::InvalidTable { reason } => {
                write!(f, "invalid translation table: {reason}")
            }
            GraphError::TranslationIncomplete { report } => write!(
                f,
                "translation incomplete: {} of {} foreign nodes untranslated",
                report.untranslated_count(),
                report.accounts().len()
            ),
            GraphError::InvalidDigest { value } => {
                write!(f, "invalid published digest: {value:?}")
            }
            GraphError::InvalidPlan { reason } => {
                write!(f, "invalid published plan: {reason}")
            }
        }
    }
}

impl std::error::Error for GraphError {}

// --- Core types ---------------------------------------------------------------

/// Whether a port carries one value or a whole list. This is a
/// property of the port's type, declared when the node is authored —
/// never inferred from what happens to be wired into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    /// Exactly one value per invocation.
    One,
    /// The whole list, delivered to one joint invocation.
    Many,
}

impl Cardinality {
    fn name(self) -> &'static str {
        match self {
            Cardinality::One => "one",
            Cardinality::Many => "many",
        }
    }
}

/// The native node kinds. The set is closed on purpose: foreign kinds
/// enter only through the translation table, which maps them here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// One bounded unit of work: a role invocation, a named check, a
    /// tool call. The graph does not distinguish them; parameters do.
    Step,
    /// The only fan-out in the grammar. A loop takes a list input and
    /// runs its named body step once per item.
    Loop,
}

impl NodeKind {
    fn name(self) -> &'static str {
        match self {
            NodeKind::Step => "step",
            NodeKind::Loop => "loop",
        }
    }
}

/// One named port on a node, with its declared cardinality.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortSpec {
    name: String,
    cardinality: Cardinality,
}

impl PortSpec {
    /// A port with a validated name and an explicit cardinality.
    pub fn new(name: &str, cardinality: Cardinality) -> Result<PortSpec, GraphError> {
        check_identifier("port", name, GRAPH_PORT_NAME_CHARS_MAX)?;
        Ok(PortSpec {
            name: name.to_owned(),
            cardinality,
        })
    }

    /// The port's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The port's declared cardinality.
    pub fn cardinality(&self) -> Cardinality {
        self.cardinality
    }
}

/// One node in a graph document: a validated value. Obtain one only
/// through [`GraphNode::new`]; fields are private and immutable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    id: String,
    kind: NodeKind,
    params: BTreeMap<String, String>,
    inputs: Vec<PortSpec>,
    outputs: Vec<PortSpec>,
    /// For a loop: the body step's node id and the body input port the
    /// loop feeds per item. `None` for steps.
    body: Option<(String, String)>,
}

impl GraphNode {
    /// Build and validate one node. `body` is `Some((node_id,
    /// input_port))` for loops and must be `None` for steps; the
    /// cross-node body rules are checked by [`GraphDoc::new`].
    pub fn new(
        id: &str,
        kind: NodeKind,
        params: BTreeMap<String, String>,
        inputs: Vec<PortSpec>,
        outputs: Vec<PortSpec>,
        body: Option<(String, String)>,
    ) -> Result<GraphNode, GraphError> {
        check_identifier("node", id, GRAPH_ID_CHARS_MAX)?;
        match (kind, &body) {
            (NodeKind::Step, Some(_)) | (NodeKind::Loop, None) => {
                return Err(GraphError::BodyShape {
                    node: id.to_owned(),
                });
            }
            _ => {}
        }
        if let Some((body_id, body_port)) = &body {
            check_identifier("node", body_id, GRAPH_ID_CHARS_MAX)?;
            check_identifier("port", body_port, GRAPH_PORT_NAME_CHARS_MAX)?;
        }
        if inputs.len() > GRAPH_PORTS_PER_NODE_MAX {
            return Err(GraphError::NodeTooLarge {
                node: id.to_owned(),
                what: "input ports",
            });
        }
        if outputs.len() > GRAPH_PORTS_PER_NODE_MAX {
            return Err(GraphError::NodeTooLarge {
                node: id.to_owned(),
                what: "output ports",
            });
        }
        if params.len() > GRAPH_PARAMS_PER_NODE_MAX {
            return Err(GraphError::NodeTooLarge {
                node: id.to_owned(),
                what: "parameters",
            });
        }
        check_port_side(id, &inputs)?;
        check_port_side(id, &outputs)?;
        for (key, value) in &params {
            check_identifier("parameter", key, GRAPH_PARAM_KEY_CHARS_MAX)?;
            let chars = value.chars().count();
            if chars > GRAPH_PARAM_VALUE_CHARS_MAX {
                return Err(GraphError::TextTooLong {
                    what: "parameter value",
                    chars,
                    max: GRAPH_PARAM_VALUE_CHARS_MAX,
                });
            }
        }
        Ok(GraphNode {
            id: id.to_owned(),
            kind,
            params,
            inputs,
            outputs,
            body,
        })
    }

    /// The node's identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The node's kind.
    pub fn kind(&self) -> NodeKind {
        self.kind
    }

    /// The node's literal parameters.
    pub fn params(&self) -> &BTreeMap<String, String> {
        &self.params
    }

    /// The node's declared input ports.
    pub fn inputs(&self) -> &[PortSpec] {
        &self.inputs
    }

    /// The node's declared output ports.
    pub fn outputs(&self) -> &[PortSpec] {
        &self.outputs
    }

    /// For a loop, the `(body node id, body input port)` pair.
    pub fn body(&self) -> Option<(&str, &str)> {
        self.body
            .as_ref()
            .map(|(id, port)| (id.as_str(), port.as_str()))
    }

    fn input_port(&self, name: &str) -> Option<&PortSpec> {
        self.inputs.iter().find(|port| port.name == name)
    }

    fn output_port(&self, name: &str) -> Option<&PortSpec> {
        self.outputs.iter().find(|port| port.name == name)
    }
}

fn check_port_side(node: &str, ports: &[PortSpec]) -> Result<(), GraphError> {
    let mut seen = BTreeSet::new();
    for port in ports {
        if !seen.insert(port.name.as_str()) {
            return Err(GraphError::DuplicatePort {
                node: node.to_owned(),
                port: port.name.clone(),
            });
        }
    }
    Ok(())
}

fn check_identifier(what: &'static str, value: &str, max: usize) -> Result<(), GraphError> {
    let chars = value.chars().count();
    let valid = chars > 0
        && chars <= max
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(GraphError::InvalidIdentifier {
            what,
            value: value.to_owned(),
        })
    }
}

// --- The document ---------------------------------------------------------------

/// One directed edge between two declared ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    from_node: String,
    from_port: String,
    to_node: String,
    to_port: String,
}

impl Edge {
    /// An edge between `from_node.from_port` (an output) and
    /// `to_node.to_port` (an input). Endpoint and cardinality checks
    /// happen in [`GraphDoc::new`].
    pub fn new(from_node: &str, from_port: &str, to_node: &str, to_port: &str) -> Edge {
        Edge {
            from_node: from_node.to_owned(),
            from_port: from_port.to_owned(),
            to_node: to_node.to_owned(),
            to_port: to_port.to_owned(),
        }
    }

    /// Source node id.
    pub fn from_node(&self) -> &str {
        &self.from_node
    }

    /// Source output port name.
    pub fn from_port(&self) -> &str {
        &self.from_port
    }

    /// Destination node id.
    pub fn to_node(&self) -> &str {
        &self.to_node
    }

    /// Destination input port name.
    pub fn to_port(&self) -> &str {
        &self.to_port
    }
}

/// The editable form: a validated DAG of nodes and edges. Obtain one
/// only through [`GraphDoc::new`]; every cross-node rule (endpoints,
/// cardinality, loop bodies, acyclicity) is enforced there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphDoc {
    nodes: BTreeMap<String, GraphNode>,
    edges: Vec<Edge>,
}

impl GraphDoc {
    /// Build and fully validate a document.
    pub fn new(nodes: Vec<GraphNode>, edges: Vec<Edge>) -> Result<GraphDoc, GraphError> {
        if nodes.len() > GRAPH_NODES_MAX {
            return Err(GraphError::TooManyNodes { count: nodes.len() });
        }
        if edges.len() > GRAPH_EDGES_MAX {
            return Err(GraphError::TooManyEdges { count: edges.len() });
        }
        let mut map: BTreeMap<String, GraphNode> = BTreeMap::new();
        for node in nodes {
            if map.contains_key(&node.id) {
                return Err(GraphError::DuplicateNode {
                    id: node.id.clone(),
                });
            }
            map.insert(node.id.clone(), node);
        }
        let doc = GraphDoc { nodes: map, edges };
        doc.validate_edges()?;
        doc.validate_bodies()?;
        doc.topological_order()?;
        Ok(doc)
    }

    fn validate_edges(&self) -> Result<(), GraphError> {
        let mut seen: BTreeSet<(&str, &str, &str, &str)> = BTreeSet::new();
        for edge in &self.edges {
            let from = self
                .nodes
                .get(&edge.from_node)
                .ok_or_else(|| GraphError::UnknownNode {
                    id: edge.from_node.clone(),
                })?;
            let to = self
                .nodes
                .get(&edge.to_node)
                .ok_or_else(|| GraphError::UnknownNode {
                    id: edge.to_node.clone(),
                })?;
            let from_port =
                from.output_port(&edge.from_port)
                    .ok_or_else(|| GraphError::UnknownPort {
                        node: edge.from_node.clone(),
                        port: edge.from_port.clone(),
                    })?;
            let to_port = to
                .input_port(&edge.to_port)
                .ok_or_else(|| GraphError::UnknownPort {
                    node: edge.to_node.clone(),
                    port: edge.to_port.clone(),
                })?;
            if from_port.cardinality != to_port.cardinality {
                return Err(GraphError::CardinalityMismatch {
                    from_node: edge.from_node.clone(),
                    from_port: edge.from_port.clone(),
                    to_node: edge.to_node.clone(),
                    to_port: edge.to_port.clone(),
                });
            }
            let key = (
                edge.from_node.as_str(),
                edge.from_port.as_str(),
                edge.to_node.as_str(),
                edge.to_port.as_str(),
            );
            if !seen.insert(key) {
                return Err(GraphError::DuplicateEdge {
                    from_node: edge.from_node.clone(),
                    from_port: edge.from_port.clone(),
                    to_node: edge.to_node.clone(),
                    to_port: edge.to_port.clone(),
                });
            }
        }
        Ok(())
    }

    fn validate_bodies(&self) -> Result<(), GraphError> {
        let mut claimed: BTreeMap<&str, &str> = BTreeMap::new();
        for node in self.nodes.values() {
            let Some((body_id, body_port)) = node.body() else {
                continue;
            };
            let body = self
                .nodes
                .get(body_id)
                .ok_or_else(|| GraphError::UnknownNode {
                    id: body_id.to_owned(),
                })?;
            if body.kind != NodeKind::Step {
                return Err(GraphError::BodyInvalid {
                    node: node.id.clone(),
                    reason: "body is not a step node",
                });
            }
            if claimed.insert(body_id, node.id()).is_some() {
                return Err(GraphError::BodyInvalid {
                    node: node.id.clone(),
                    reason: "body is shared with another loop",
                });
            }
            let port = body
                .input_port(body_port)
                .ok_or_else(|| GraphError::BodyInvalid {
                    node: node.id.clone(),
                    reason: "body has no such input port",
                })?;
            if port.cardinality != Cardinality::One {
                return Err(GraphError::BodyInvalid {
                    node: node.id.clone(),
                    reason: "body input fed by a loop must be single-cardinality",
                });
            }
            let fed = self
                .edges
                .iter()
                .any(|edge| edge.to_node == body_id && edge.to_port == body_port);
            if fed {
                return Err(GraphError::BodyInvalid {
                    node: node.id.clone(),
                    reason: "body input is fed by a direct edge as well as the loop",
                });
            }
        }
        Ok(())
    }

    /// Node ids in dependency order (Kahn's algorithm, iterative).
    /// Loop bodies depend on their loop. Errors on a cycle.
    fn topological_order(&self) -> Result<Vec<String>, GraphError> {
        let mut deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for id in self.nodes.keys() {
            deps.insert(id.as_str(), BTreeSet::new());
        }
        for edge in &self.edges {
            deps.get_mut(edge.to_node.as_str())
                .expect("edge endpoints validated")
                .insert(edge.from_node.as_str());
        }
        for node in self.nodes.values() {
            if let Some((body_id, _)) = node.body() {
                deps.get_mut(body_id)
                    .expect("body validated")
                    .insert(node.id.as_str());
            }
        }
        let mut order: Vec<String> = Vec::with_capacity(self.nodes.len());
        let mut placed: BTreeSet<&str> = BTreeSet::new();
        while order.len() < self.nodes.len() {
            let next = deps
                .iter()
                .find(|(id, needs)| !placed.contains(*id) && needs.is_subset(&placed))
                .map(|(id, _)| *id);
            match next {
                Some(id) => {
                    placed.insert(id);
                    order.push(id.to_owned());
                }
                None => return Err(GraphError::Cycle),
            }
        }
        Ok(order)
    }

    /// Look up one node.
    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        self.nodes.get(id)
    }

    /// All nodes, keyed by id.
    pub fn nodes(&self) -> &BTreeMap<String, GraphNode> {
        &self.nodes
    }

    /// All edges, in authored order.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// The document's content digest: SHA-256 over a canonical
    /// encoding (nodes in id order, edges sorted, every field
    /// length-prefixed). Two documents with the same content have the
    /// same digest regardless of construction order.
    pub fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        let mut field = |text: &str| {
            hasher.update((text.len() as u32).to_be_bytes());
            hasher.update(text.as_bytes());
        };
        for node in self.nodes.values() {
            field("node");
            field(&node.id);
            field(node.kind.name());
            match &node.body {
                Some((body_id, body_port)) => {
                    field(body_id);
                    field(body_port);
                }
                None => {
                    field("");
                    field("");
                }
            }
            for (key, value) in &node.params {
                field("param");
                field(key);
                field(value);
            }
            for port in &node.inputs {
                field("in");
                field(&port.name);
                field(port.cardinality.name());
            }
            for port in &node.outputs {
                field("out");
                field(&port.name);
                field(port.cardinality.name());
            }
        }
        let mut edges: Vec<&Edge> = self.edges.iter().collect();
        edges.sort_by(|a, b| {
            (&a.from_node, &a.from_port, &a.to_node, &a.to_port).cmp(&(
                &b.from_node,
                &b.from_port,
                &b.to_node,
                &b.to_port,
            ))
        });
        for edge in edges {
            field("edge");
            field(&edge.from_node);
            field(&edge.from_port);
            field(&edge.to_node);
            field(&edge.to_port);
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(DIGEST_HEX_CHARS);
        for byte in digest.iter() {
            hex.push_str(&format!("{byte:02x}"));
        }
        hex
    }

    /// Compile the document to its published form: the digest of the
    /// document it was compiled from, plus the execution plan.
    pub fn publish(&self) -> Result<PublishedGraph, GraphError> {
        let order = self.topological_order()?;
        let bodies: BTreeSet<&str> = self
            .nodes
            .values()
            .filter_map(|node| node.body().map(|(id, _)| id))
            .collect();
        let mut plan = Vec::with_capacity(order.len());
        for id in &order {
            if bodies.contains(id.as_str()) {
                // A body step runs inside its loop's plan step, never
                // as a standalone invocation.
                continue;
            }
            let node = self
                .nodes
                .get(id)
                .expect("topological order names real nodes");
            match node.kind() {
                NodeKind::Step => plan.push(PlanStep::Joint { node: id.clone() }),
                NodeKind::Loop => {
                    let (body_id, _) = node.body().expect("loop body validated");
                    plan.push(PlanStep::PerItem {
                        loop_node: id.clone(),
                        body: body_id.to_owned(),
                    });
                }
            }
        }
        Ok(PublishedGraph {
            source_digest: self.digest(),
            plan,
        })
    }
}

// --- The compiled form ----------------------------------------------------------

/// One step of a compiled execution plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanStep {
    /// The node runs once. If it takes a list input, it receives the
    /// whole list in this single invocation — joint, never fanned out.
    Joint { node: String },
    /// The loop runs its body step once per item of its list input.
    /// This is the only per-item step kind a plan can contain.
    PerItem { loop_node: String, body: String },
}

/// The compiled form of a graph document: the digest of the document
/// it was compiled from, plus the execution plan. Produced only by
/// [`GraphDoc::publish`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedGraph {
    source_digest: String,
    plan: Vec<PlanStep>,
}

/// Whether a document still matches the published form compiled from
/// it. Staleness is a state, computed on demand — never a surprise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishState {
    /// The document is byte-for-byte the one that was published.
    Current,
    /// The document has been edited since publication. The published
    /// form is untouched and still runnable, knowingly.
    Stale {
        /// Digest recorded at publication.
        published_digest: String,
        /// Digest of the document as it now stands.
        current_digest: String,
    },
}

/// The admission policy for a possibly-stale published form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StalePolicy {
    /// Hard refusal: a stale document never runs. The default posture,
    /// matching the executable-pin idiom in `phlow-checks`.
    RefuseStale,
    /// Run the published (stale) form anyway — the deliberate act the
    /// editable/compiled split exists to make visible. Admission
    /// returns a receipt recording that this happened.
    UseStaleKnowingly,
}

/// The receipt of a successful admission: which form runs, and
/// whether it is stale. A knowingly-stale run carries the fact in its
/// receipt, not in a log line someone might miss.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    /// Digest of the published form that will run.
    pub published_digest: String,
    /// Digest of the document as it now stands.
    pub current_digest: String,
    /// True when the two digests differ — the run uses the stale
    /// compiled form under [`StalePolicy::UseStaleKnowingly`].
    pub stale: bool,
}

impl PublishedGraph {
    /// The digest of the document this form was compiled from.
    pub fn source_digest(&self) -> &str {
        &self.source_digest
    }

    /// The compiled execution plan.
    pub fn plan(&self) -> &[PlanStep] {
        &self.plan
    }

    /// Reconstruct a published form from stored parts (graph
    /// persistence). This is the one constructor besides
    /// [`GraphDoc::publish`], and it is deliberately weaker than it
    /// looks: it validates only the *shape* of the stored form — the
    /// digest is 64 lowercase hex characters, the plan holds at most
    /// [`GRAPH_NODES_MAX`] steps, every step names identifier-shaped
    /// nodes, and no step target repeats. Whether the form belongs to
    /// a given document is not decided here; that is exactly what
    /// [`PublishedGraph::state`] and [`PublishedGraph::admit`] judge,
    /// so a stored stale form reconstructs faithfully instead of
    /// being silently recompiled into a current one.
    pub fn from_stored(source_digest: String, plan: Vec<PlanStep>) -> Result<Self, GraphError> {
        let digest_ok = source_digest.len() == DIGEST_HEX_CHARS
            && source_digest
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
        if !digest_ok {
            return Err(GraphError::InvalidDigest {
                value: source_digest,
            });
        }
        if plan.len() > GRAPH_NODES_MAX {
            return Err(GraphError::InvalidPlan {
                reason: format!(
                    "plan holds {} steps, over the {GRAPH_NODES_MAX} maximum",
                    plan.len()
                ),
            });
        }
        let mut joint_seen: BTreeSet<&str> = BTreeSet::new();
        let mut loop_seen: BTreeSet<&str> = BTreeSet::new();
        let mut body_seen: BTreeSet<&str> = BTreeSet::new();
        for step in &plan {
            match step {
                PlanStep::Joint { node } => {
                    check_identifier("node", node, GRAPH_ID_CHARS_MAX)?;
                    if !joint_seen.insert(node.as_str()) {
                        return Err(GraphError::InvalidPlan {
                            reason: format!("joint step for node {node:?} repeats"),
                        });
                    }
                }
                PlanStep::PerItem { loop_node, body } => {
                    check_identifier("node", loop_node, GRAPH_ID_CHARS_MAX)?;
                    check_identifier("node", body, GRAPH_ID_CHARS_MAX)?;
                    if !loop_seen.insert(loop_node.as_str()) {
                        return Err(GraphError::InvalidPlan {
                            reason: format!("per-item step for loop {loop_node:?} repeats"),
                        });
                    }
                    if !body_seen.insert(body.as_str()) {
                        return Err(GraphError::InvalidPlan {
                            reason: format!("per-item body {body:?} repeats"),
                        });
                    }
                }
            }
        }
        Ok(PublishedGraph {
            source_digest,
            plan,
        })
    }

    /// Compute the publication state of `doc` against this form.
    pub fn state(&self, doc: &GraphDoc) -> PublishState {
        let current = doc.digest();
        if current == self.source_digest {
            PublishState::Current
        } else {
            PublishState::Stale {
                published_digest: self.source_digest.clone(),
                current_digest: current,
            }
        }
    }

    /// Admit this published form to run against the current document.
    /// Under [`StalePolicy::RefuseStale`] a stale document is a typed
    /// refusal; under [`StalePolicy::UseStaleKnowingly`] it is
    /// admitted with `stale: true` on the receipt.
    pub fn admit(&self, doc: &GraphDoc, policy: StalePolicy) -> Result<Admission, GraphError> {
        let current = doc.digest();
        let stale = current != self.source_digest;
        if stale && policy == StalePolicy::RefuseStale {
            return Err(GraphError::StaleGraph {
                published_digest: self.source_digest.clone(),
                current_digest: current,
            });
        }
        Ok(Admission {
            published_digest: self.source_digest.clone(),
            current_digest: current,
            stale,
        })
    }
}

// --- Foreign graphs and migration ----------------------------------------------

/// One link in a foreign graph: input `input` of the owning node is
/// fed by output slot `slot` of node `from_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignLink {
    input: String,
    from_id: String,
    slot: u32,
}

impl ForeignLink {
    /// The owning node's input name this link feeds.
    pub fn input(&self) -> &str {
        &self.input
    }

    /// The node id producing the value.
    pub fn from_id(&self) -> &str {
        &self.from_id
    }

    /// The producer's output slot index.
    pub fn slot(&self) -> u32 {
        self.slot
    }
}

/// One node of a foreign graph: its class type, its literal
/// parameters, and its links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignNode {
    class_type: String,
    params: BTreeMap<String, String>,
    links: Vec<ForeignLink>,
}

impl ForeignNode {
    /// The foreign class type (e.g. a ComfyUI `class_type`).
    pub fn class_type(&self) -> &str {
        &self.class_type
    }

    /// Literal parameters, stringified at parse time.
    pub fn params(&self) -> &BTreeMap<String, String> {
        &self.params
    }

    /// Links feeding this node's inputs.
    pub fn links(&self) -> &[ForeignLink] {
        &self.links
    }
}

/// A foreign graph, parsed from the ComfyUI API format: a JSON object
/// mapping node id to `{ "class_type": ..., "inputs": { ... } }`,
/// where an input is either a literal (string, number, boolean) or a
/// link `[node_id, slot]`. Structure and literals only — the parser
/// assigns no meaning to parameter values, and any other shape is a
/// typed error, never a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignGraph {
    nodes: BTreeMap<String, ForeignNode>,
}

impl ForeignGraph {
    /// Parse a foreign export under the module bounds.
    pub fn parse_api_json(text: &str) -> Result<ForeignGraph, GraphError> {
        if text.len() > FOREIGN_GRAPH_BYTES_MAX {
            return Err(GraphError::ForeignTooLarge { bytes: text.len() });
        }
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|err| GraphError::ForeignParse {
                message: err.to_string(),
            })?;
        let object = value.as_object().ok_or_else(|| GraphError::ForeignShape {
            message: "top level is not an object".to_owned(),
        })?;
        if object.len() > GRAPH_NODES_MAX {
            return Err(GraphError::TooManyNodes {
                count: object.len(),
            });
        }
        let mut nodes: BTreeMap<String, ForeignNode> = BTreeMap::new();
        for (id, raw) in object {
            check_identifier("node", id, GRAPH_ID_CHARS_MAX)?;
            let node = parse_foreign_node(id, raw)?;
            nodes.insert(id.clone(), node);
        }
        // Links may only name nodes the export actually holds.
        for (id, node) in &nodes {
            for link in &node.links {
                if !nodes.contains_key(&link.from_id) {
                    return Err(GraphError::ForeignShape {
                        message: format!("node {id:?} links from unknown node {:?}", link.from_id),
                    });
                }
            }
        }
        Ok(ForeignGraph { nodes })
    }

    /// All foreign nodes, keyed by id.
    pub fn nodes(&self) -> &BTreeMap<String, ForeignNode> {
        &self.nodes
    }
}

fn parse_foreign_node(id: &str, raw: &serde_json::Value) -> Result<ForeignNode, GraphError> {
    let shape = |message: String| GraphError::ForeignShape { message };
    let object = raw
        .as_object()
        .ok_or_else(|| shape(format!("node {id:?} is not an object")))?;
    let class_type = object
        .get("class_type")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| shape(format!("node {id:?} has no string class_type")))?;
    let kind_chars = class_type.chars().count();
    if kind_chars == 0 || kind_chars > TRANSLATION_KIND_CHARS_MAX {
        return Err(GraphError::TextTooLong {
            what: "foreign class type",
            chars: kind_chars,
            max: TRANSLATION_KIND_CHARS_MAX,
        });
    }
    let inputs = object
        .get("inputs")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| shape(format!("node {id:?} has no inputs object")))?;
    let mut params: BTreeMap<String, String> = BTreeMap::new();
    let mut links: Vec<ForeignLink> = Vec::new();
    for (name, value) in inputs {
        check_identifier("port", name, GRAPH_PORT_NAME_CHARS_MAX)?;
        if let Some(pair) = value.as_array() {
            // A link is exactly [node_id, slot].
            let (from, slot) = match pair.as_slice() {
                [
                    serde_json::Value::String(from),
                    serde_json::Value::Number(slot),
                ] => {
                    let slot = slot
                        .as_u64()
                        .filter(|n| *n <= FOREIGN_SLOT_MAX)
                        .ok_or_else(|| {
                            shape(format!(
                                "node {id:?} input {name:?} has an out-of-range slot"
                            ))
                        })?;
                    (from.clone(), slot as u32)
                }
                _ => {
                    return Err(shape(format!(
                        "node {id:?} input {name:?} is an array but not a [node, slot] link"
                    )));
                }
            };
            check_identifier("node", &from, GRAPH_ID_CHARS_MAX)?;
            if links.len() >= GRAPH_PORTS_PER_NODE_MAX {
                return Err(GraphError::NodeTooLarge {
                    node: id.to_owned(),
                    what: "input ports",
                });
            }
            links.push(ForeignLink {
                input: name.clone(),
                from_id: from,
                slot,
            });
        } else {
            let literal = match value {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Number(number) => number.to_string(),
                serde_json::Value::Bool(flag) => flag.to_string(),
                _ => {
                    return Err(shape(format!(
                        "node {id:?} input {name:?} is not a literal or a link"
                    )));
                }
            };
            let chars = literal.chars().count();
            if chars > GRAPH_PARAM_VALUE_CHARS_MAX {
                return Err(GraphError::TextTooLong {
                    what: "parameter value",
                    chars,
                    max: GRAPH_PARAM_VALUE_CHARS_MAX,
                });
            }
            if params.len() >= GRAPH_PARAMS_PER_NODE_MAX {
                return Err(GraphError::NodeTooLarge {
                    node: id.to_owned(),
                    what: "parameters",
                });
            }
            params.insert(name.clone(), literal);
        }
    }
    Ok(ForeignNode {
        class_type: class_type.to_owned(),
        params,
        links,
    })
}

/// What the table says about one foreign class type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Translation {
    /// The foreign kind becomes a native step. `many_inputs` names
    /// the inputs that are list-valued: those ports are declared
    /// [`Cardinality::Many`], so a list wired into one is one joint
    /// invocation, exactly as authored natively. The cardinality
    /// knowledge lives in the table, where it belongs — it is a fact
    /// about the foreign kind, not something to infer per graph.
    Map {
        /// Input names of this kind that carry lists.
        many_inputs: Vec<String>,
    },
    /// The foreign kind has no native equivalent. The reason is
    /// stated, so the migration report can account for the node
    /// honestly instead of dropping it.
    Unmappable {
        /// Why no native form exists.
        reason: String,
    },
}

/// The node-by-node mapping table a foreign graph is translated
/// against. Data, not code paths: extending migration coverage means
/// extending the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationTable {
    entries: BTreeMap<String, Translation>,
}

impl TranslationTable {
    /// Build and validate a table.
    pub fn new(entries: Vec<(String, Translation)>) -> Result<TranslationTable, GraphError> {
        if entries.len() > TRANSLATION_ENTRIES_MAX {
            return Err(GraphError::InvalidTable {
                reason: format!(
                    "{} entries, over the {TRANSLATION_ENTRIES_MAX} maximum",
                    entries.len()
                ),
            });
        }
        let mut map: BTreeMap<String, Translation> = BTreeMap::new();
        for (kind, translation) in entries {
            let chars = kind.chars().count();
            if chars == 0 || chars > TRANSLATION_KIND_CHARS_MAX {
                return Err(GraphError::InvalidTable {
                    reason: format!("class type {kind:?} is empty or over the length bound"),
                });
            }
            match &translation {
                Translation::Map { many_inputs } => {
                    if many_inputs.len() > GRAPH_PORTS_PER_NODE_MAX {
                        return Err(GraphError::InvalidTable {
                            reason: format!("class type {kind:?} names too many list inputs"),
                        });
                    }
                    for name in many_inputs {
                        check_identifier("port", name, GRAPH_PORT_NAME_CHARS_MAX).map_err(
                            |_| GraphError::InvalidTable {
                                reason: format!("class type {kind:?} names invalid port {name:?}"),
                            },
                        )?;
                    }
                }
                Translation::Unmappable { reason } => {
                    let chars = reason.chars().count();
                    if chars == 0 || chars > TRANSLATION_REASON_CHARS_MAX {
                        return Err(GraphError::InvalidTable {
                            reason: format!("class type {kind:?} has an empty or over-long reason"),
                        });
                    }
                }
            }
            if map.insert(kind.clone(), translation).is_some() {
                return Err(GraphError::InvalidTable {
                    reason: format!("class type {kind:?} appears twice"),
                });
            }
        }
        Ok(TranslationTable { entries: map })
    }

    /// The entry for one foreign class type, if the table has one.
    pub fn entry(&self, class_type: &str) -> Option<&Translation> {
        self.entries.get(class_type)
    }
}

/// The accounting for one foreign node after translation. Every
/// foreign node appears in the report exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeAccount {
    /// The node became the named native node.
    Translated {
        /// Foreign node id.
        foreign_id: String,
        /// Foreign class type.
        foreign_kind: String,
        /// Native node id (the same id; translation preserves ids).
        native_id: String,
    },
    /// The table names this kind unmappable, with its reason.
    Unmappable {
        /// Foreign node id.
        foreign_id: String,
        /// Foreign class type.
        foreign_kind: String,
        /// The table's stated reason.
        reason: String,
    },
    /// The table has no entry for this kind at all.
    NoEntry {
        /// Foreign node id.
        foreign_id: String,
        /// Foreign class type.
        foreign_kind: String,
    },
}

/// The full accounting of one translation attempt: one
/// [`NodeAccount`] per foreign node, in node-id order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationReport {
    accounts: Vec<NodeAccount>,
}

impl TranslationReport {
    /// Every account, in foreign node-id order.
    pub fn accounts(&self) -> &[NodeAccount] {
        &self.accounts
    }

    /// How many nodes were translated.
    pub fn translated_count(&self) -> usize {
        self.accounts
            .iter()
            .filter(|a| matches!(a, NodeAccount::Translated { .. }))
            .count()
    }

    /// How many nodes were not translated, for any reason.
    pub fn untranslated_count(&self) -> usize {
        self.accounts.len() - self.translated_count()
    }
}

/// A completed translation: the native document plus its report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationOutcome {
    /// The translated native document.
    pub doc: GraphDoc,
    /// The per-node accounting.
    pub report: TranslationReport,
}

/// Translate a foreign graph against the table, node by node.
///
/// On full coverage this returns the native document and the report.
/// If any node is unmappable or missing from the table, it fails with
/// [`GraphError::TranslationIncomplete`] carrying the complete
/// report — every node accounted for, no partial document.
pub fn translate(
    foreign: &ForeignGraph,
    table: &TranslationTable,
) -> Result<TranslationOutcome, GraphError> {
    let mut accounts: Vec<NodeAccount> = Vec::with_capacity(foreign.nodes.len());
    let mut native_nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
    // Output ports a node needs are decided by its consumers: one
    // port `out<slot>` per distinct slot linked from it, carrying
    // Many if any consuming input is list-valued.
    let mut out_cards: BTreeMap<(&str, u32), Cardinality> = BTreeMap::new();
    for node in foreign.nodes.values() {
        for link in &node.links {
            let many = matches!(
                table.entry(node.class_type()),
                Some(Translation::Map { many_inputs }) if many_inputs.iter().any(|n| n == &link.input)
            );
            let entry = out_cards
                .entry((link.from_id.as_str(), link.slot))
                .or_insert(Cardinality::One);
            if many {
                *entry = Cardinality::Many;
            }
        }
    }
    for (id, node) in &foreign.nodes {
        match table.entry(node.class_type()) {
            None => accounts.push(NodeAccount::NoEntry {
                foreign_id: id.clone(),
                foreign_kind: node.class_type.clone(),
            }),
            Some(Translation::Unmappable { reason }) => {
                accounts.push(NodeAccount::Unmappable {
                    foreign_id: id.clone(),
                    foreign_kind: node.class_type.clone(),
                    reason: reason.clone(),
                });
            }
            Some(Translation::Map { many_inputs }) => {
                let inputs: Vec<PortSpec> = node
                    .links
                    .iter()
                    .map(|link| {
                        let card = if many_inputs.iter().any(|n| n == &link.input) {
                            Cardinality::Many
                        } else {
                            Cardinality::One
                        };
                        PortSpec::new(&link.input, card)
                    })
                    .collect::<Result<_, _>>()?;
                let mut outputs: Vec<PortSpec> = Vec::new();
                for ((from_id, slot), card) in &out_cards {
                    if *from_id == id.as_str() {
                        outputs.push(PortSpec::new(&format!("out{slot}"), *card)?);
                    }
                }
                let native = GraphNode::new(
                    id,
                    NodeKind::Step,
                    node.params.clone(),
                    inputs,
                    outputs,
                    None,
                )?;
                native_nodes.insert(id.clone(), native);
                accounts.push(NodeAccount::Translated {
                    foreign_id: id.clone(),
                    foreign_kind: node.class_type.clone(),
                    native_id: id.clone(),
                });
            }
        }
    }
    let report = TranslationReport { accounts };
    if report.untranslated_count() > 0 {
        return Err(GraphError::TranslationIncomplete { report });
    }
    let mut edges: Vec<Edge> = Vec::new();
    for (id, node) in &foreign.nodes {
        for link in &node.links {
            edges.push(Edge::new(
                &link.from_id,
                &format!("out{}", link.slot),
                id,
                &link.input,
            ));
        }
    }
    let doc = GraphDoc::new(native_nodes.into_values().collect(), edges)?;
    Ok(TranslationOutcome { doc, report })
}

// --- Tests ----------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn port(name: &str, card: Cardinality) -> PortSpec {
        PortSpec::new(name, card).expect("port name valid")
    }

    fn step(
        id: &str,
        params: BTreeMap<String, String>,
        inputs: Vec<PortSpec>,
        outputs: Vec<PortSpec>,
    ) -> GraphNode {
        GraphNode::new(id, NodeKind::Step, params, inputs, outputs, None).expect("node valid")
    }

    /// src --items[Many]--> gen: the list reaches gen jointly.
    fn joint_doc() -> GraphDoc {
        let src = step(
            "src",
            params(&[]),
            vec![],
            vec![port("items", Cardinality::Many)],
        );
        let gen_node = step(
            "gen",
            params(&[("model", "sdxl")]),
            vec![port("items", Cardinality::Many)],
            vec![port("image", Cardinality::One)],
        );
        GraphDoc::new(
            vec![src, gen_node],
            vec![Edge::new("src", "items", "gen", "items")],
        )
        .expect("doc valid")
    }

    #[test]
    fn digest_is_stable_across_construction_order() {
        let a = joint_doc();
        // Same content, nodes and edges supplied in the other order.
        let src = step(
            "src",
            params(&[]),
            vec![],
            vec![port("items", Cardinality::Many)],
        );
        let gen_node = step(
            "gen",
            params(&[("model", "sdxl")]),
            vec![port("items", Cardinality::Many)],
            vec![port("image", Cardinality::One)],
        );
        let b = GraphDoc::new(
            vec![gen_node, src],
            vec![Edge::new("src", "items", "gen", "items")],
        )
        .expect("doc valid");
        assert_eq!(a.digest(), b.digest());
        assert_eq!(a.digest().len(), DIGEST_HEX_CHARS);
    }

    #[test]
    fn publish_then_edit_marks_stale_and_admission_enforces_policy() {
        let doc = joint_doc();
        let published = doc.publish().expect("publish");
        assert_eq!(published.state(&doc), PublishState::Current);
        let receipt = published
            .admit(&doc, StalePolicy::RefuseStale)
            .expect("current admits");
        assert!(!receipt.stale);
        assert_eq!(receipt.published_digest, receipt.current_digest);

        // Edit: same graph, one parameter changed.
        let src = step(
            "src",
            params(&[]),
            vec![],
            vec![port("items", Cardinality::Many)],
        );
        let gen_node = step(
            "gen",
            params(&[("model", "flux")]),
            vec![port("items", Cardinality::Many)],
            vec![port("image", Cardinality::One)],
        );
        let edited = GraphDoc::new(
            vec![src, gen_node],
            vec![Edge::new("src", "items", "gen", "items")],
        )
        .expect("doc valid");

        let state = published.state(&edited);
        assert_eq!(
            state,
            PublishState::Stale {
                published_digest: published.source_digest().to_owned(),
                current_digest: edited.digest(),
            }
        );
        // Default policy refuses, naming both digests.
        let err = published
            .admit(&edited, StalePolicy::RefuseStale)
            .expect_err("stale refuses");
        assert_eq!(
            err,
            GraphError::StaleGraph {
                published_digest: published.source_digest().to_owned(),
                current_digest: edited.digest(),
            }
        );
        // Knowing use admits, and the receipt says so.
        let receipt = published
            .admit(&edited, StalePolicy::UseStaleKnowingly)
            .expect("knowing use admits");
        assert!(receipt.stale);
        assert_eq!(receipt.published_digest, published.source_digest());
        assert_eq!(receipt.current_digest, edited.digest());
        // The published form itself never moved.
        assert_eq!(published.source_digest(), doc.digest());
    }

    #[test]
    fn list_input_compiles_to_exactly_one_joint_step() {
        let published = joint_doc().publish().expect("publish");
        let joints: Vec<&PlanStep> = published
            .plan()
            .iter()
            .filter(|s| matches!(s, PlanStep::Joint { node } if node == "gen"))
            .collect();
        assert_eq!(joints.len(), 1, "a list input is one joint invocation");
        assert!(
            published
                .plan()
                .iter()
                .all(|s| matches!(s, PlanStep::Joint { .. })),
            "no per-item step exists without a loop node"
        );
    }

    #[test]
    fn loop_compiles_to_per_item_and_body_has_no_joint_step() {
        let src = step(
            "src",
            params(&[]),
            vec![],
            vec![port("items", Cardinality::Many)],
        );
        let work = step(
            "work",
            params(&[]),
            vec![port("item", Cardinality::One)],
            vec![port("image", Cardinality::One)],
        );
        let each = GraphNode::new(
            "each",
            NodeKind::Loop,
            params(&[]),
            vec![port("items", Cardinality::Many)],
            vec![],
            Some(("work".to_owned(), "item".to_owned())),
        )
        .expect("loop valid");
        let doc = GraphDoc::new(
            vec![src, work, each],
            vec![Edge::new("src", "items", "each", "items")],
        )
        .expect("doc valid");
        let published = doc.publish().expect("publish");
        assert!(published.plan().contains(&PlanStep::PerItem {
            loop_node: "each".to_owned(),
            body: "work".to_owned(),
        }));
        assert!(
            !published.plan().contains(&PlanStep::Joint {
                node: "work".to_owned()
            }),
            "the body never appears as a standalone joint step"
        );
    }

    #[test]
    fn cardinality_mismatch_is_a_validation_error() {
        let src = step(
            "src",
            params(&[]),
            vec![],
            vec![port("items", Cardinality::Many)],
        );
        let one = step(
            "one",
            params(&[]),
            vec![port("item", Cardinality::One)],
            vec![],
        );
        let err = GraphDoc::new(
            vec![src, one],
            vec![Edge::new("src", "items", "one", "item")],
        )
        .expect_err("many into one refuses");
        assert!(matches!(err, GraphError::CardinalityMismatch { .. }));
    }

    #[test]
    fn loop_body_fed_by_direct_edge_is_rejected() {
        let src = step(
            "src",
            params(&[]),
            vec![],
            vec![port("item", Cardinality::One)],
        );
        let work = step(
            "work",
            params(&[]),
            vec![port("item", Cardinality::One)],
            vec![],
        );
        let each = GraphNode::new(
            "each",
            NodeKind::Loop,
            params(&[]),
            vec![port("items", Cardinality::Many)],
            vec![],
            Some(("work".to_owned(), "item".to_owned())),
        )
        .expect("loop valid");
        let err = GraphDoc::new(
            vec![src, work, each],
            vec![Edge::new("src", "item", "work", "item")],
        )
        .expect_err("direct feed into a loop body refuses");
        assert!(matches!(err, GraphError::BodyInvalid { .. }));
    }

    #[test]
    fn cycle_is_rejected() {
        let a = step(
            "a",
            params(&[]),
            vec![port("x", Cardinality::One)],
            vec![port("y", Cardinality::One)],
        );
        let b = step(
            "b",
            params(&[]),
            vec![port("x", Cardinality::One)],
            vec![port("y", Cardinality::One)],
        );
        let err = GraphDoc::new(
            vec![a, b],
            vec![Edge::new("a", "y", "b", "x"), Edge::new("b", "y", "a", "x")],
        )
        .expect_err("cycle refuses");
        assert_eq!(err, GraphError::Cycle);
    }

    const FIXTURE_A: &str = r#"{
      "1": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "model.safetensors"}},
      "2": {"class_type": "CLIPTextEncode", "inputs": {"text": "a castle", "clip": ["1", 1]}},
      "3": {"class_type": "CLIPTextEncode", "inputs": {"text": "blurry", "clip": ["1", 1]}},
      "4": {"class_type": "EmptyLatentImage", "inputs": {"width": 512, "height": 512, "batch_size": 1}},
      "5": {"class_type": "KSampler", "inputs": {"seed": 42, "steps": 20, "model": ["1", 0], "positive": ["2", 0], "negative": ["3", 0], "latent_image": ["4", 0]}},
      "6": {"class_type": "VAEDecode", "inputs": {"samples": ["5", 0], "vae": ["1", 2]}},
      "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "out", "images": ["6", 0]}}
    }"#;

    fn table_a() -> TranslationTable {
        let kinds = [
            "CheckpointLoaderSimple",
            "CLIPTextEncode",
            "EmptyLatentImage",
            "KSampler",
            "VAEDecode",
            "SaveImage",
        ];
        TranslationTable::new(
            kinds
                .iter()
                .map(|kind| {
                    (
                        kind.to_string(),
                        Translation::Map {
                            many_inputs: vec![],
                        },
                    )
                })
                .collect(),
        )
        .expect("table valid")
    }

    #[test]
    fn foreign_fixture_migrates_with_every_node_accounted() {
        let foreign = ForeignGraph::parse_api_json(FIXTURE_A).expect("fixture parses");
        let outcome = translate(&foreign, &table_a()).expect("full coverage translates");
        assert_eq!(outcome.report.accounts().len(), 7);
        assert_eq!(outcome.report.translated_count(), 7);
        assert_eq!(outcome.report.untranslated_count(), 0);
        assert!(
            outcome
                .report
                .accounts()
                .iter()
                .all(|a| matches!(a, NodeAccount::Translated { .. }))
        );
        let doc = outcome.doc;
        assert_eq!(doc.nodes().len(), 7);
        assert_eq!(doc.edges().len(), 9);
        // The sampler kept its literal parameters and its link ports.
        let sampler = doc.node("5").expect("sampler translated");
        assert_eq!(
            sampler.params().get("steps").map(String::as_str),
            Some("20")
        );
        assert!(sampler.input_port("positive").is_some());
        // The published form of a migrated graph is current by
        // construction.
        let published = doc.publish().expect("publish");
        assert_eq!(published.state(&doc), PublishState::Current);
    }

    #[test]
    fn foreign_fixture_with_gaps_fails_closed_with_complete_report() {
        // Fixture A plus one table-named unmappable node (8) and one
        // node the table does not know (9).
        let mut text = FIXTURE_A.trim_end().trim_end_matches('}').to_owned();
        text.push_str(
            r#", "8": {"class_type": "WanVideoSampler", "inputs": {"image": ["6", 0]}},
                 "9": {"class_type": "MysteryNode", "inputs": {"image": ["6", 0]}} }"#,
        );
        let foreign = ForeignGraph::parse_api_json(&text).expect("fixture parses");
        let mut entries: Vec<(String, Translation)> = [
            "CheckpointLoaderSimple",
            "CLIPTextEncode",
            "EmptyLatentImage",
            "KSampler",
            "VAEDecode",
            "SaveImage",
        ]
        .iter()
        .map(|kind| {
            (
                kind.to_string(),
                Translation::Map {
                    many_inputs: vec![],
                },
            )
        })
        .collect();
        entries.push((
            "WanVideoSampler".to_owned(),
            Translation::Unmappable {
                reason: "hosted video generation has no native step".to_owned(),
            },
        ));
        let table = TranslationTable::new(entries).expect("table valid");
        let err = translate(&foreign, &table).expect_err("gaps fail closed");
        let GraphError::TranslationIncomplete { report } = err else {
            panic!("expected TranslationIncomplete, got {err:?}");
        };
        // Every one of the nine nodes is accounted for exactly once.
        assert_eq!(report.accounts().len(), 9);
        assert_eq!(report.translated_count(), 7);
        assert_eq!(report.untranslated_count(), 2);
        assert!(report.accounts().iter().any(|a| matches!(
            a,
            NodeAccount::Unmappable { foreign_id, .. } if foreign_id == "8"
        )));
        assert!(report.accounts().iter().any(|a| matches!(
            a,
            NodeAccount::NoEntry { foreign_id, .. } if foreign_id == "9"
        )));
    }

    #[test]
    fn foreign_list_input_uses_the_tables_cardinality() {
        // The table says KSampler's latent_image is list-valued: the
        // translated port is Many, and the producer's output is Many.
        let mut entries: Vec<(String, Translation)> = [
            "CheckpointLoaderSimple",
            "CLIPTextEncode",
            "EmptyLatentImage",
            "VAEDecode",
            "SaveImage",
        ]
        .iter()
        .map(|kind| {
            (
                kind.to_string(),
                Translation::Map {
                    many_inputs: vec![],
                },
            )
        })
        .collect();
        entries.push((
            "KSampler".to_owned(),
            Translation::Map {
                many_inputs: vec!["latent_image".to_owned()],
            },
        ));
        let table = TranslationTable::new(entries).expect("table valid");
        let foreign = ForeignGraph::parse_api_json(FIXTURE_A).expect("fixture parses");
        let outcome = translate(&foreign, &table).expect("translates");
        let sampler = outcome.doc.node("5").expect("sampler");
        let latent = sampler.input_port("latent_image").expect("port exists");
        assert_eq!(latent.cardinality(), Cardinality::Many);
        // And in the compiled plan the sampler is still one joint
        // step: the list does not fan it out.
        let published = outcome.doc.publish().expect("publish");
        assert!(published.plan().contains(&PlanStep::Joint {
            node: "5".to_owned()
        }));
    }

    #[test]
    fn foreign_shape_errors_are_typed_not_guessed() {
        // An array input that is not a [node, slot] link.
        let bad = r#"{"1": {"class_type": "X", "inputs": {"a": [1, 2, 3]}}}"#;
        let err = ForeignGraph::parse_api_json(bad).expect_err("bad link refuses");
        assert!(matches!(err, GraphError::ForeignShape { .. }));
        // A link to a node the export does not hold.
        let dangling = r#"{"1": {"class_type": "X", "inputs": {"a": ["9", 0]}}}"#;
        let err = ForeignGraph::parse_api_json(dangling).expect_err("dangling link refuses");
        assert!(matches!(err, GraphError::ForeignShape { .. }));
        // Oversize input.
        let big = " ".repeat(FOREIGN_GRAPH_BYTES_MAX + 1);
        let err = ForeignGraph::parse_api_json(&big).expect_err("oversize refuses");
        assert!(matches!(err, GraphError::ForeignTooLarge { .. }));
    }
}

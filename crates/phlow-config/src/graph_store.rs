//! Persistence for graph documents and their published forms.
//!
//! Plain words: a graph is stored as one JSON bundle holding the
//! editable [`GraphDoc`], the [`PublishedGraph`] compiled from it (or
//! from an earlier edition of it), and a bundle digest covering both.
//! Saving never judges staleness; loading never admits. Loading
//! revalidates the document through the grammar's own constructors,
//! reconstructs the published form through
//! [`PublishedGraph::from_stored`], and verifies the bundle digest
//! before anything runnable exists — so a tampered document, a
//! tampered published digest, and a tampered plan each fail the same
//! named check. Admission stays where the grammar put it:
//! [`PublishedGraph::admit`], at run time.
//!
//! # Bounds
//!
//! - [`GRAPH_FILE_BYTES_MAX`]: largest bundle or document file read.
//!   Sized from the grammar's own bounds (256 nodes with full
//!   parameter and port complements, plus 1024 edges, stay under it).
//!
//! # Unsafe policy
//!
//! This module adds no unsafe code; the crate forbids it outright.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::OpenOptions;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::graph::{
    Cardinality, DIGEST_HEX_CHARS, Edge, GraphDoc, GraphError, GraphNode, NodeKind, PlanStep,
    PortSpec, PublishedGraph,
};

/// Largest graph bundle or document file accepted, in bytes.
pub const GRAPH_FILE_BYTES_MAX: usize = 16 * 1024 * 1024;

/// The bundle format marker, stored under `format`.
pub const GRAPH_FORMAT: &str = "phlow-graph";
/// The bundle format version, stored under `version`.
pub const GRAPH_FORMAT_VERSION: u64 = 1;

/// A graph loaded from a bundle: the document and the published form,
/// exactly as stored. The pair may be stale; that is state to inspect
/// (`published.state(&doc)`), not a load failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedGraph {
    doc: GraphDoc,
    published: PublishedGraph,
}

impl LoadedGraph {
    /// The stored document.
    pub fn doc(&self) -> &GraphDoc {
        &self.doc
    }

    /// The stored published form.
    pub fn published(&self) -> &PublishedGraph {
        &self.published
    }
}

/// All the ways saving or loading a graph bundle can fail. Nothing in
/// this module panics on stored input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphStoreError {
    /// The file could not be read or written.
    Io { path: PathBuf, message: String },
    /// The file exceeds [`GRAPH_FILE_BYTES_MAX`].
    TooLarge { path: PathBuf, bytes: u64 },
    /// The file is not a graph bundle of the stored shape: bad JSON,
    /// wrong format or version, missing or unknown keys, wrong field
    /// types, or an unrecognised cardinality or node kind.
    Malformed { path: PathBuf, message: String },
    /// The grammar itself refused the reconstructed document or
    /// published form.
    Graph { source: GraphError },
    /// The stored bundle digest does not match the digest computed
    /// over the bundle's contents: the file was tampered with or
    /// corrupted after saving.
    BundleDigestMismatch { stored: String, computed: String },
}

impl fmt::Display for GraphStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphStoreError::Io { path, message } => {
                write!(f, "graph file {}: {message}", path.display())
            }
            GraphStoreError::TooLarge { path, bytes } => write!(
                f,
                "graph file {} is {bytes} bytes, over the {GRAPH_FILE_BYTES_MAX} maximum",
                path.display()
            ),
            GraphStoreError::Malformed { path, message } => {
                write!(f, "graph file {} is malformed: {message}", path.display())
            }
            GraphStoreError::Graph { source } => write!(f, "graph refused: {source}"),
            GraphStoreError::BundleDigestMismatch { stored, computed } => write!(
                f,
                "graph bundle digest mismatch: stored {stored}, computed {computed}"
            ),
        }
    }
}

impl std::error::Error for GraphStoreError {}

impl From<GraphError> for GraphStoreError {
    fn from(source: GraphError) -> Self {
        GraphStoreError::Graph { source }
    }
}

fn malformed(message: impl Into<String>) -> GraphStoreError {
    GraphStoreError::Malformed {
        path: PathBuf::new(),
        message: message.into(),
    }
}

fn with_path(err: GraphStoreError, path: &Path) -> GraphStoreError {
    match err {
        GraphStoreError::Malformed { message, .. } => GraphStoreError::Malformed {
            path: path.to_path_buf(),
            message,
        },
        other => other,
    }
}

// --- Digests --------------------------------------------------------------------

/// The bundle integrity digest: SHA-256 over the document digest, the
/// published source digest, and the plan in order, each field
/// length-prefixed exactly as [`GraphDoc::digest`] encodes its fields.
pub fn bundle_digest(doc: &GraphDoc, published: &PublishedGraph) -> String {
    let mut hasher = Sha256::new();
    let mut field = |text: &str| {
        hasher.update((text.len() as u32).to_be_bytes());
        hasher.update(text.as_bytes());
    };
    field("bundle");
    field(&doc.digest());
    field(published.source_digest());
    for step in published.plan() {
        match step {
            PlanStep::Joint { node } => {
                field("joint");
                field(node);
            }
            PlanStep::PerItem { loop_node, body } => {
                field("per_item");
                field(loop_node);
                field(body);
            }
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(DIGEST_HEX_CHARS);
    for byte in digest.iter() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

// --- Encoding -------------------------------------------------------------------

fn encode_port(port: &PortSpec) -> Value {
    serde_json::json!({
        "name": port.name(),
        "cardinality": match port.cardinality() {
            Cardinality::One => "one",
            Cardinality::Many => "many",
        },
    })
}

fn encode_node(node: &GraphNode) -> Value {
    let params: Map<String, Value> = node
        .params()
        .iter()
        .map(|(key, value)| (key.clone(), Value::String(value.clone())))
        .collect();
    let body = match node.body() {
        Some((id, port)) => serde_json::json!({"node": id, "port": port}),
        None => Value::Null,
    };
    serde_json::json!({
        "id": node.id(),
        "kind": match node.kind() {
            NodeKind::Step => "step",
            NodeKind::Loop => "loop",
        },
        "params": Value::Object(params),
        "inputs": node.inputs().iter().map(encode_port).collect::<Vec<_>>(),
        "outputs": node.outputs().iter().map(encode_port).collect::<Vec<_>>(),
        "body": body,
    })
}

fn encode_doc(doc: &GraphDoc) -> Value {
    serde_json::json!({
        "nodes": doc.nodes().values().map(encode_node).collect::<Vec<_>>(),
        "edges": doc.edges().iter().map(|edge| serde_json::json!({
            "from_node": edge.from_node(),
            "from_port": edge.from_port(),
            "to_node": edge.to_node(),
            "to_port": edge.to_port(),
        })).collect::<Vec<_>>(),
    })
}

fn encode_plan(published: &PublishedGraph) -> Value {
    Value::Array(
        published
            .plan()
            .iter()
            .map(|step| match step {
                PlanStep::Joint { node } => serde_json::json!({"kind": "joint", "node": node}),
                PlanStep::PerItem { loop_node, body } => {
                    serde_json::json!({"kind": "per_item", "loop_node": loop_node, "body": body})
                }
            })
            .collect(),
    )
}

// --- Decoding -------------------------------------------------------------------

fn as_object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, GraphStoreError> {
    value
        .as_object()
        .ok_or_else(|| malformed(format!("{what} is not a JSON object")))
}

fn exact_keys(
    map: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> Result<(), GraphStoreError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(malformed(format!("{what} carries unknown key {key:?}")));
        }
    }
    for key in allowed {
        if !map.contains_key(*key) {
            return Err(malformed(format!("{what} is missing key {key:?}")));
        }
    }
    Ok(())
}

fn as_str<'a>(value: &'a Value, what: &str) -> Result<&'a str, GraphStoreError> {
    value
        .as_str()
        .ok_or_else(|| malformed(format!("{what} is not a string")))
}

fn as_array<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, GraphStoreError> {
    value
        .as_array()
        .ok_or_else(|| malformed(format!("{what} is not an array")))
}

fn decode_port(value: &Value) -> Result<PortSpec, GraphStoreError> {
    let map = as_object(value, "port")?;
    exact_keys(map, &["name", "cardinality"], "port")?;
    let cardinality = match as_str(&map["cardinality"], "port cardinality")? {
        "one" => Cardinality::One,
        "many" => Cardinality::Many,
        other => {
            return Err(malformed(format!(
                "port cardinality {other:?} is not \"one\" or \"many\""
            )));
        }
    };
    Ok(PortSpec::new(
        as_str(&map["name"], "port name")?,
        cardinality,
    )?)
}

fn decode_ports(value: &Value, what: &str) -> Result<Vec<PortSpec>, GraphStoreError> {
    as_array(value, what)?.iter().map(decode_port).collect()
}

fn decode_node(value: &Value) -> Result<GraphNode, GraphStoreError> {
    let map = as_object(value, "node")?;
    exact_keys(
        map,
        &["id", "kind", "params", "inputs", "outputs", "body"],
        "node",
    )?;
    let kind = match as_str(&map["kind"], "node kind")? {
        "step" => NodeKind::Step,
        "loop" => NodeKind::Loop,
        other => {
            return Err(malformed(format!(
                "node kind {other:?} is not \"step\" or \"loop\""
            )));
        }
    };
    let mut params: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in as_object(&map["params"], "node params")? {
        params.insert(key.clone(), as_str(value, "parameter value")?.to_owned());
    }
    let body = if map["body"].is_null() {
        None
    } else {
        let body_map = as_object(&map["body"], "loop body")?;
        exact_keys(body_map, &["node", "port"], "loop body")?;
        Some((
            as_str(&body_map["node"], "loop body node")?.to_owned(),
            as_str(&body_map["port"], "loop body port")?.to_owned(),
        ))
    };
    Ok(GraphNode::new(
        as_str(&map["id"], "node id")?,
        kind,
        params,
        decode_ports(&map["inputs"], "node inputs")?,
        decode_ports(&map["outputs"], "node outputs")?,
        body,
    )?)
}

fn decode_doc(value: &Value) -> Result<GraphDoc, GraphStoreError> {
    let map = as_object(value, "graph document")?;
    exact_keys(map, &["nodes", "edges"], "graph document")?;
    let mut nodes = Vec::new();
    for node_value in as_array(&map["nodes"], "graph nodes")? {
        nodes.push(decode_node(node_value)?);
    }
    let mut edges = Vec::new();
    for edge_value in as_array(&map["edges"], "graph edges")? {
        let edge_map = as_object(edge_value, "edge")?;
        exact_keys(
            edge_map,
            &["from_node", "from_port", "to_node", "to_port"],
            "edge",
        )?;
        edges.push(Edge::new(
            as_str(&edge_map["from_node"], "edge from_node")?,
            as_str(&edge_map["from_port"], "edge from_port")?,
            as_str(&edge_map["to_node"], "edge to_node")?,
            as_str(&edge_map["to_port"], "edge to_port")?,
        ));
    }
    Ok(GraphDoc::new(nodes, edges)?)
}

fn decode_published(value: &Value) -> Result<PublishedGraph, GraphStoreError> {
    let map = as_object(value, "published graph")?;
    exact_keys(map, &["source_digest", "plan"], "published graph")?;
    let mut plan = Vec::new();
    for step_value in as_array(&map["plan"], "published plan")? {
        let step_map = as_object(step_value, "plan step")?;
        match step_map.get("kind").and_then(Value::as_str) {
            Some("joint") => {
                exact_keys(step_map, &["kind", "node"], "joint plan step")?;
                plan.push(PlanStep::Joint {
                    node: as_str(&step_map["node"], "joint step node")?.to_owned(),
                });
            }
            Some("per_item") => {
                exact_keys(
                    step_map,
                    &["kind", "loop_node", "body"],
                    "per-item plan step",
                )?;
                plan.push(PlanStep::PerItem {
                    loop_node: as_str(&step_map["loop_node"], "per-item loop node")?.to_owned(),
                    body: as_str(&step_map["body"], "per-item body")?.to_owned(),
                });
            }
            _ => return Err(malformed("plan step kind is not \"joint\" or \"per_item\"")),
        }
    }
    Ok(PublishedGraph::from_stored(
        as_str(&map["source_digest"], "published source_digest")?.to_owned(),
        plan,
    )?)
}

// --- File I/O -------------------------------------------------------------------

fn read_bounded(path: &Path) -> Result<Vec<u8>, GraphStoreError> {
    let io = |message: String| GraphStoreError::Io {
        path: path.to_path_buf(),
        message,
    };
    let metadata = std::fs::metadata(path).map_err(|err| io(err.to_string()))?;
    if metadata.len() > GRAPH_FILE_BYTES_MAX as u64 {
        return Err(GraphStoreError::TooLarge {
            path: path.to_path_buf(),
            bytes: metadata.len(),
        });
    }
    let mut file = std::fs::File::open(path).map_err(|err| io(err.to_string()))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes)
        .map_err(|err| io(err.to_string()))?;
    if bytes.len() > GRAPH_FILE_BYTES_MAX {
        return Err(GraphStoreError::TooLarge {
            path: path.to_path_buf(),
            bytes: bytes.len() as u64,
        });
    }
    Ok(bytes)
}

fn parse_json(bytes: &[u8], path: &Path) -> Result<Value, GraphStoreError> {
    serde_json::from_slice(bytes).map_err(|err| GraphStoreError::Malformed {
        path: path.to_path_buf(),
        message: format!("not valid JSON: {err}"),
    })
}

/// Save a document and its published form as one bundle at `path`,
/// atomically (sibling temp file, flush, rename). Saving performs no
/// admission: a stale pair is a legal thing to store, because
/// staleness is judged at load and run time, never hidden at save
/// time.
pub fn save_graph(
    path: &Path,
    doc: &GraphDoc,
    published: &PublishedGraph,
) -> Result<(), GraphStoreError> {
    let io = |message: String| GraphStoreError::Io {
        path: path.to_path_buf(),
        message,
    };
    let bundle = serde_json::json!({
        "format": GRAPH_FORMAT,
        "version": GRAPH_FORMAT_VERSION,
        "document": encode_doc(doc),
        "published": {
            "source_digest": published.source_digest(),
            "plan": encode_plan(published),
        },
        "bundle_digest": bundle_digest(doc, published),
    });
    let bytes = serde_json::to_vec_pretty(&bundle).map_err(|err| io(err.to_string()))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| io("graph path has no file name".to_owned()))?
        .to_string_lossy()
        .into_owned();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}-{nanos}", std::process::id()));
    let written = (|| -> Result<(), GraphStoreError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|err| io(err.to_string()))?;
        file.write_all(&bytes).map_err(|err| io(err.to_string()))?;
        file.sync_all().map_err(|err| io(err.to_string()))?;
        Ok(())
    })();
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(io(err.to_string()));
    }
    Ok(())
}

/// Load a bundle from `path`. Fails closed, in order: I/O and size,
/// JSON and envelope shape, grammar validation, bundle-digest
/// verification. The loader does not admit: callers inspect
/// `published.state(doc)` and choose a [`crate::StalePolicy`]
/// themselves.
pub fn load_graph(path: &Path) -> Result<LoadedGraph, GraphStoreError> {
    let bytes = read_bounded(path)?;
    let root = parse_json(&bytes, path)?;
    let load = || -> Result<LoadedGraph, GraphStoreError> {
        let map = as_object(&root, "graph bundle")?;
        exact_keys(
            map,
            &[
                "format",
                "version",
                "document",
                "published",
                "bundle_digest",
            ],
            "graph bundle",
        )?;
        if as_str(&map["format"], "bundle format")? != GRAPH_FORMAT {
            return Err(malformed("bundle format is not \"phlow-graph\""));
        }
        let version = map["version"]
            .as_u64()
            .ok_or_else(|| malformed("bundle version is not an unsigned integer"))?;
        if version != GRAPH_FORMAT_VERSION {
            return Err(malformed(format!(
                "bundle version {version} is not supported (this build reads {GRAPH_FORMAT_VERSION})"
            )));
        }
        let doc = decode_doc(&map["document"])?;
        let published = decode_published(&map["published"])?;
        let stored = as_str(&map["bundle_digest"], "bundle digest")?;
        let computed = bundle_digest(&doc, &published);
        if stored != computed {
            return Err(GraphStoreError::BundleDigestMismatch {
                stored: stored.to_owned(),
                computed,
            });
        }
        Ok(LoadedGraph { doc, published })
    };
    load().map_err(|err| with_path(err, path))
}

/// Load a document-only graph file (the `document` encoding of the
/// bundle, as a standalone `{"nodes": [...], "edges": [...]}` JSON
/// object). This is the authoring input to `phlow graph publish`.
pub fn load_graph_document(path: &Path) -> Result<GraphDoc, GraphStoreError> {
    let bytes = read_bounded(path)?;
    let root = parse_json(&bytes, path)?;
    decode_doc(&root).map_err(|err| with_path(err, path))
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

    fn temp_bundle(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("phlow-graph-store-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join(name)
    }

    #[test]
    fn save_load_round_trip_reconstructs_both_forms() {
        let path = temp_bundle("round-trip.phlow-graph.json");
        let doc = joint_doc();
        let published = doc.publish().expect("publish");
        save_graph(&path, &doc, &published).expect("save");
        // A fresh reconstruction from the file alone: digests and plan
        // must be identical, and the pair must read as current.
        let loaded = load_graph(&path).expect("load");
        assert_eq!(loaded.doc().digest(), doc.digest());
        assert_eq!(
            loaded.published().source_digest(),
            published.source_digest()
        );
        assert_eq!(loaded.published().plan(), published.plan());
        assert_eq!(
            loaded.published().state(loaded.doc()),
            crate::graph::PublishState::Current
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tampered_document_fails_the_bundle_digest_check() {
        let path = temp_bundle("tampered-doc.phlow-graph.json");
        let doc = joint_doc();
        let published = doc.publish().expect("publish");
        save_graph(&path, &doc, &published).expect("save");
        let text = std::fs::read_to_string(&path).expect("read bundle");
        // Edit one parameter value in the stored document only.
        let tampered = text.replace("\"sdxl\"", "\"flux\"");
        assert_ne!(text, tampered, "the tamper must change the file");
        std::fs::write(&path, tampered).expect("write tampered bundle");
        let err = load_graph(&path).expect_err("tampered document must refuse");
        assert!(
            matches!(err, GraphStoreError::BundleDigestMismatch { .. }),
            "err: {err}"
        );
        assert!(err.to_string().contains("digest mismatch"), "err: {err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tampered_published_digest_fails_the_bundle_digest_check() {
        let path = temp_bundle("tampered-digest.phlow-graph.json");
        let doc = joint_doc();
        let published = doc.publish().expect("publish");
        save_graph(&path, &doc, &published).expect("save");
        let text = std::fs::read_to_string(&path).expect("read bundle");
        let zeros = "0".repeat(DIGEST_HEX_CHARS);
        let tampered = text.replace(published.source_digest(), &zeros);
        assert_ne!(text, tampered, "the tamper must change the file");
        std::fs::write(&path, tampered).expect("write tampered bundle");
        let err = load_graph(&path).expect_err("tampered digest must refuse");
        assert!(
            matches!(err, GraphStoreError::BundleDigestMismatch { .. }),
            "err: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn stale_pair_loads_and_the_staleness_law_judges_it() {
        use crate::graph::{PublishState, StalePolicy};

        let path = temp_bundle("stale.phlow-graph.json");
        let doc = joint_doc();
        let published = doc.publish().expect("publish");
        // The edited document: one parameter changed after publishing.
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
        .expect("edited doc valid");
        // Saving the stale pair is legal; loading must succeed and
        // report the state, not hide it.
        save_graph(&path, &edited, &published).expect("save stale pair");
        let loaded = load_graph(&path).expect("stale pair loads");
        assert_eq!(
            loaded.published().state(loaded.doc()),
            PublishState::Stale {
                published_digest: published.source_digest().to_owned(),
                current_digest: edited.digest(),
            }
        );
        // Default policy refuses, naming both digests.
        let err = loaded
            .published()
            .admit(loaded.doc(), StalePolicy::RefuseStale)
            .expect_err("stale refuses by default");
        assert_eq!(
            err,
            GraphError::StaleGraph {
                published_digest: published.source_digest().to_owned(),
                current_digest: edited.digest(),
            }
        );
        // Knowing use admits, and the receipt says so.
        let receipt = loaded
            .published()
            .admit(loaded.doc(), StalePolicy::UseStaleKnowingly)
            .expect("knowing use admits");
        assert!(receipt.stale);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn malformed_files_refuse_by_name() {
        let path = temp_bundle("malformed.phlow-graph.json");
        std::fs::write(&path, "{ not json").expect("write malformed");
        let err = load_graph(&path).expect_err("bad JSON refuses");
        assert!(
            matches!(err, GraphStoreError::Malformed { .. }),
            "err: {err}"
        );
        assert!(err.to_string().contains("malformed"), "err: {err}");

        std::fs::write(
            &path,
            r#"{"format":"phlow-graph","version":1,"document":{"nodes":[],"edges":[]},
                "published":{"source_digest":"x","plan":[]},"bundle_digest":"y","bogus":1}"#,
        )
        .expect("write unknown-key bundle");
        let err = load_graph(&path).expect_err("unknown key refuses");
        assert!(
            matches!(err, GraphStoreError::Malformed { .. }),
            "err: {err}"
        );
        assert!(err.to_string().contains("unknown key"), "err: {err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn document_file_loads_through_the_grammar() {
        let path = temp_bundle("document.json");
        std::fs::write(
            &path,
            r#"{"nodes":[
                  {"id":"only","kind":"step","params":{"task":"say hello"},
                   "inputs":[],"outputs":[],"body":null}],
                "edges":[]}"#,
        )
        .expect("write document");
        let doc = load_graph_document(&path).expect("document loads");
        assert_eq!(doc.nodes().len(), 1);
        assert_eq!(
            doc.node("only")
                .expect("node present")
                .params()
                .get("task")
                .map(String::as_str),
            Some("say hello")
        );

        std::fs::write(
            &path,
            r#"{"nodes":[
                  {"id":"only","kind":"step","params":{},
                   "inputs":[{"name":"x","cardinality":"lots"}],"outputs":[],"body":null}],
                "edges":[]}"#,
        )
        .expect("write bad-cardinality document");
        let err = load_graph_document(&path).expect_err("bad cardinality refuses");
        assert!(
            matches!(err, GraphStoreError::Malformed { .. }),
            "err: {err}"
        );
        assert!(err.to_string().contains("cardinality"), "err: {err}");
        let _ = std::fs::remove_file(&path);
    }
}

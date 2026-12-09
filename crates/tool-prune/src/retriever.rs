//! The offline quantized retriever (paper §§2–3), re-authored.
//!
//! Pipeline per tool: field-weighted features → corpus-IDF
//! Count-Sketch into d = 1024 → SRHT rotation (seeded Rademacher +
//! normalized FWHT) → 4-bit symmetric PolarQuant with a QJL sign
//! sketch of the residual. Queries take the same path plus the
//! unseen-stem damping normalization (eq. 2), and scoring uses the
//! unbiased inner-product estimate (eq. 5) with sigmoid calibration.
//!
//! Two constants the paper does not pin down, chosen here and
//! recorded in DESIGN.md: the LCG stream behind the Rademacher
//! diagonals (Numerical Recipes constants, seeds 42 / 4242), and the
//! second FNV-1a hash (domain-separated by a 0xFF prefix byte).

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

use crate::text::{add_literals, extract_features, merge_into, FeatureBag};
use crate::{MAX_TEXT_BYTES, MAX_TOOLS};

/// Sketch dimension (paper: d = 1024).
pub const DIM: usize = 1024;

/// Errors at catalog ingest. All are caller-visible and typed; ingest
/// never panics on untrusted catalog JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum PruneError {
    /// The catalog slice was empty.
    EmptyCatalog,
    /// The catalog exceeded [`MAX_TOOLS`].
    TooManyTools(usize),
    /// A tool entry carried no usable name.
    MissingName(usize),
    /// Two entries share a name; the registry is keyed by name, so
    /// this is refused rather than silently shadowing.
    DuplicateName(String),
    /// The catalog was not a JSON array of objects.
    BadShape(String),
}

impl fmt::Display for PruneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PruneError::EmptyCatalog => write!(f, "catalog is empty"),
            PruneError::TooManyTools(n) => write!(f, "catalog has {n} tools, cap is {MAX_TOOLS}"),
            PruneError::MissingName(i) => write!(f, "tool at index {i} has no name"),
            PruneError::DuplicateName(n) => write!(f, "duplicate tool name: {n}"),
            PruneError::BadShape(m) => write!(f, "bad catalog shape: {m}"),
        }
    }
}

impl std::error::Error for PruneError {}

/// FNV-1a 32-bit (constants are the published FNV parameters).
fn fnv1a(bytes: &[u8], seed_byte: Option<u8>) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    if let Some(b) = seed_byte {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

/// Deterministic ±1 stream (Numerical Recipes LCG constants; the
/// paper specifies only "an LCG with seed=42" for D1).
struct Rademacher {
    state: u64,
}

impl Rademacher {
    fn new(seed: u64) -> Self {
        Rademacher { state: seed }
    }
    fn next_sign(&mut self) -> f64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        if (self.state >> 63) == 1 {
            1.0
        } else {
            -1.0
        }
    }
    fn fill(&mut self) -> Vec<f64> {
        (0..DIM).map(|_| self.next_sign()).collect()
    }
}

/// In-place normalized Fast Walsh-Hadamard Transform. `v.len()` must
/// be a power of two (DIM is).
fn fwht(v: &mut [f64]) {
    let n = v.len();
    let mut step = 1;
    while step < n {
        let mut i = 0;
        while i < n {
            for j in i..i + step {
                let a = v[j];
                let b = v[j + step];
                v[j] = a + b;
                v[j + step] = a - b;
            }
            i += 2 * step;
        }
        step *= 2;
    }
    let scale = 1.0 / (n as f64).sqrt();
    for x in v.iter_mut() {
        *x *= scale;
    }
}

fn truncate_text(s: &str) -> &str {
    if s.len() <= MAX_TEXT_BYTES {
        return s;
    }
    let mut end = MAX_TEXT_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// One tool's retrieval record: its features and quantized vector.
/// The raw schema object lives in [`Catalog::raw`]; nothing here
/// mutates it (the paper's lossless-registry rule).
struct ToolVec {
    bag: FeatureBag,
    quant: Vec<i8>,
    delta: f64,
    resid_norm: f64,
    resid_sketch: [u32; 32],
}

/// A scored candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredTool {
    /// Index into the catalog (catalog order).
    pub index: usize,
    /// Tool name.
    pub name: String,
    /// Raw inner-product estimate ŝ (paper eq. 5).
    pub score: f64,
    /// Calibrated probability p̂ = σ(13·(max(0, ŝ) − 0.21)).
    pub prob: f64,
}

/// An indexed tool catalog, ready to score queries.
pub struct Catalog {
    names: Vec<String>,
    raw: Vec<Value>,
    idf: BTreeMap<String, f64>,
    idf0: f64,
    d1: Vec<f64>,
    d2: Vec<f64>,
    tools: Vec<ToolVec>,
    criteria_hints: Vec<(String, String)>,
}

fn tool_name(raw: &Value, index: usize) -> Result<String, PruneError> {
    let direct = raw.get("name").and_then(Value::as_str);
    let nested = raw
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str);
    match direct.or(nested) {
        Some(n) if !n.is_empty() => Ok(n.to_string()),
        _ => Err(PruneError::MissingName(index)),
    }
}

fn tool_description(raw: &Value) -> String {
    let direct = raw.get("description").and_then(Value::as_str);
    let nested = raw
        .get("function")
        .and_then(|f| f.get("description"))
        .and_then(Value::as_str);
    direct.or(nested).unwrap_or("").to_string()
}

fn tool_title(raw: &Value) -> Option<String> {
    raw.get("title")
        .and_then(Value::as_str)
        .or_else(|| {
            raw.get("annotations")
                .and_then(|a| a.get("title"))
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

fn tool_schema(raw: &Value) -> Option<&Value> {
    raw.get("inputSchema")
        .or_else(|| raw.get("input_schema"))
        .or_else(|| raw.get("parameters"))
        .or_else(|| raw.get("function").and_then(|f| f.get("parameters")))
}

/// Field-weighted feature bag for one tool (paper §3.1 field table,
/// with the DESIGN.md §3 deviation-4 mapping for MCP shapes).
/// `hint` is an optional host-supplied criteria hint for this tool
/// (tranche 2: the paper's synonym-hint mitigation, §6 failure mode
/// (b)); when present its features merge at the criteria field
/// weight (1.8), the same weight as the synthesized rich criteria.
fn tool_bag(raw: &Value, name: &str, hint: Option<&str>) -> FeatureBag {
    let mut bag = FeatureBag::new();
    merge_into(&mut bag, extract_features(name, 2.8));
    if let Some(title) = tool_title(raw) {
        merge_into(&mut bag, extract_features(&title, 2.2));
    }
    let description = tool_description(raw);
    let mut param_names: Vec<String> = Vec::new();
    let mut enum_values: Vec<String> = Vec::new();
    let mut param_descs: Vec<String> = Vec::new();
    if let Some(schema) = tool_schema(raw) {
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (key, prop) in props {
                param_names.push(key.clone());
                if let Some(d) = prop.get("description").and_then(Value::as_str) {
                    param_descs.push(d.to_string());
                }
                if let Some(en) = prop.get("enum").and_then(Value::as_array) {
                    for v in en.iter().take(20) {
                        if let Some(s) = v.as_str() {
                            enum_values.push(s.to_string());
                        }
                    }
                }
            }
        }
    }
    // Rich criteria (paper §2.1): description + up to 12 param names.
    let criteria = if param_names.is_empty() {
        description.clone()
    } else {
        let joined = param_names
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        format!("{description} (params: {joined})")
    };
    merge_into(&mut bag, extract_features(truncate_text(&criteria), 1.8));
    if let Some(hint) = hint {
        merge_into(&mut bag, extract_features(truncate_text(hint), 1.8));
    }
    for p in &param_names {
        merge_into(&mut bag, extract_features(p, 1.25));
    }
    for e in &enum_values {
        merge_into(&mut bag, extract_features(e, 1.1));
    }
    for d in &param_descs {
        merge_into(&mut bag, extract_features(truncate_text(d), 0.7));
    }
    add_literals(&description, &mut bag);
    bag
}

/// Query feature bag: one field, weight 1.0, plus literal detectors.
pub fn query_bag(text: &str) -> FeatureBag {
    let mut bag = extract_features(truncate_text(text), 1.0);
    add_literals(text, &mut bag);
    bag
}

impl Catalog {
    /// Index a catalog from raw tool objects (MCP `tools/list` entries
    /// or OpenAI function shapes). Originals are stored untouched and
    /// returned by [`Catalog::raw`].
    pub fn build(tools: &[Value]) -> Result<Catalog, PruneError> {
        Self::build_with_hints(tools, &[])
    }

    /// Index a catalog with per-tool criteria hints (tranche 2).
    /// Each hint is `(tool_name, hint_text)`; the text merges into
    /// that tool's feature bag at the criteria weight. A hint naming
    /// a tool that is not in the catalog is dropped — never applied,
    /// never an error — and is absent from
    /// [`Catalog::criteria_hints`], so the caller can tell exactly
    /// which hints took effect by comparing what it supplied with
    /// what the catalog records. Multiple hints for one tool are
    /// joined in supply order.
    pub fn build_with_hints(
        tools: &[Value],
        hints: &[(String, String)],
    ) -> Result<Catalog, PruneError> {
        if tools.is_empty() {
            return Err(PruneError::EmptyCatalog);
        }
        if tools.len() > MAX_TOOLS {
            return Err(PruneError::TooManyTools(tools.len()));
        }
        let mut hint_by_name: BTreeMap<&str, String> = BTreeMap::new();
        for (name, text) in hints {
            let entry = hint_by_name.entry(name.as_str()).or_default();
            if !entry.is_empty() {
                entry.push('\n');
            }
            entry.push_str(text);
        }
        let mut names = Vec::with_capacity(tools.len());
        let mut bags = Vec::with_capacity(tools.len());
        let mut applied_hints: Vec<(String, String)> = Vec::new();
        for (i, raw) in tools.iter().enumerate() {
            if !raw.is_object() {
                return Err(PruneError::BadShape(format!("entry {i} is not an object")));
            }
            let name = tool_name(raw, i)?;
            if names.contains(&name) {
                return Err(PruneError::DuplicateName(name));
            }
            let hint = hint_by_name.get(name.as_str());
            if let Some(text) = hint {
                applied_hints.push((name.clone(), text.clone()));
            }
            bags.push(tool_bag(raw, &name, hint.map(String::as_str)));
            names.push(name);
        }
        let n = tools.len() as f64;
        let mut df: BTreeMap<String, usize> = BTreeMap::new();
        for bag in &bags {
            for f in bag.keys() {
                *df.entry(f.clone()).or_insert(0) += 1;
            }
        }
        let idf0 = (1.0 + (n + 0.5) / 0.5).ln() + 0.25;
        let idf: BTreeMap<String, f64> = df
            .iter()
            .map(|(f, d)| {
                let d = *d as f64;
                (f.clone(), (1.0 + (n - d + 0.5) / (d + 0.5)).ln() + 0.25)
            })
            .collect();
        let d1 = Rademacher::new(42).fill();
        let d2 = Rademacher::new(4242).fill();
        let mut tool_vecs = Vec::with_capacity(tools.len());
        for bag in bags {
            let mut dense = sketch(&bag, &idf);
            // Unit-normalize the tool vector before rotation. The
            // paper never states this step, but its calibration
            // constants (midpoint 0.21, floor 0.08, ambiguous bound
            // 0.34, fallback promotion 0.32) are only coherent for
            // scores on a ~[0, 1] scale, which raw IDF-sketch inner
            // products do not produce — they grow with description
            // length. Recorded as deviation 5 in DESIGN.md §3.
            let norm = dense.iter().map(|x| x * x).sum::<f64>().sqrt();
            if norm > 0.0 {
                for x in dense.iter_mut() {
                    *x /= norm;
                }
            }
            let mut x = dense.clone();
            rotate(&mut x, &d1);
            let (quant, delta, resid_norm, resid_sketch) = quantize(&x, &d2);
            tool_vecs.push(ToolVec {
                bag,
                quant,
                delta,
                resid_norm,
                resid_sketch,
            });
        }
        Ok(Catalog {
            names,
            raw: tools.to_vec(),
            idf,
            idf0,
            d1,
            d2,
            tools: tool_vecs,
            criteria_hints: applied_hints,
        })
    }

    /// The criteria hints that actually took effect at build time
    /// (tool name, hint text), in catalog order. Hints supplied for
    /// names outside the catalog are not here — see
    /// [`Catalog::build_with_hints`].
    pub fn criteria_hints(&self) -> &[(String, String)] {
        &self.criteria_hints
    }

    /// Number of tools in the catalog.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether the catalog is empty (it never is after a successful
    /// build; kept for API symmetry).
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Tool names in catalog order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The original schema object for the tool at `index`, untouched.
    pub fn raw(&self, index: usize) -> &Value {
        &self.raw[index]
    }

    /// Index of a tool by name.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    /// The rich-criteria feature bag of one tool (used by the session
    /// layer to score a tool's neighbourhood for escalation).
    pub fn tool_bag(&self, index: usize) -> &FeatureBag {
        &self.tools[index].bag
    }

    /// Score every tool against a query text. Results are sorted by
    /// descending score; ties keep catalog order. `fallback_names`
    /// enables the paper's §3.3 fallback promotion.
    pub fn score_all(&self, query: &str, fallback_names: &[String]) -> Vec<ScoredTool> {
        let bag = query_bag(query);
        self.score_bag(&bag, fallback_names)
    }

    /// Score every tool against a pre-extracted feature bag.
    pub fn score_bag(&self, bag: &FeatureBag, fallback_names: &[String]) -> Vec<ScoredTool> {
        // Query sketch with unseen-feature damping (eq. 2).
        let mut v = vec![0.0f64; DIM];
        let mut unseen = 0usize;
        let mut stem_total = 0usize;
        let mut stem_matched = 0usize;
        for (f, a) in bag {
            if f.starts_with("s:") {
                stem_total += 1;
                if self.idf.contains_key(f) {
                    stem_matched += 1;
                }
            }
            match self.idf.get(f) {
                Some(&idf) => {
                    let term = (1.0 + (1.0 + a).ln()) * idf;
                    let bucket = (fnv1a(f.as_bytes(), None) % DIM as u32) as usize;
                    let sign = if fnv1a(f.as_bytes(), Some(0xFF)).is_multiple_of(2) {
                        1.0
                    } else {
                        -1.0
                    };
                    v[bucket] += sign * term;
                }
                None => unseen += 1,
            }
        }
        let norm_sq: f64 = v.iter().map(|x| x * x).sum();
        let damp =
            (norm_sq + (unseen as f64) * (0.35 * self.idf0).powi(2) + 0.15 * self.idf0 * self.idf0)
                .sqrt();
        if damp > 0.0 {
            for x in v.iter_mut() {
                *x /= damp;
            }
        }
        let mut xq = v;
        rotate(&mut xq, &self.d1);
        let xq_norm = xq.iter().map(|x| x * x).sum::<f64>().sqrt();
        // Query QJL sketch: sgn(H·D2·x_q), packed 32×u32.
        let mut qjl_in = xq.clone();
        for i in 0..DIM {
            qjl_in[i] *= self.d2[i];
        }
        fwht(&mut qjl_in);
        let mut bq = [0u32; 32];
        for i in 0..DIM {
            if qjl_in[i] >= 0.0 {
                bq[i / 32] |= 1 << (i % 32);
            }
        }
        let d = DIM as f64;
        let mut scored: Vec<ScoredTool> = self
            .tools
            .iter()
            .enumerate()
            .map(|(index, t)| {
                let dot: f64 = xq
                    .iter()
                    .zip(t.quant.iter())
                    .map(|(x, q)| x * (*q as f64))
                    .sum();
                let hamming: u32 = bq
                    .iter()
                    .zip(t.resid_sketch.iter())
                    .map(|(a, b)| (a ^ b).count_ones())
                    .sum();
                let score = t.delta * dot
                    + t.resid_norm
                        * (std::f64::consts::PI * xq_norm / (2.0 * d))
                        * (d - 2.0 * hamming as f64);
                ScoredTool {
                    index,
                    name: self.names[index].clone(),
                    score,
                    prob: calibrate(score),
                }
            })
            .collect();
        // Fallback promotion (paper §3.3): promote a registered
        // fallback entry to 0.32 under the three named conditions.
        if !fallback_names.is_empty() {
            let max_score = scored.iter().map(|s| s.score).fold(f64::MIN, f64::max);
            let ratio = if stem_total == 0 {
                0.0
            } else {
                stem_matched as f64 / stem_total as f64
            };
            let promote =
                stem_matched == 0 || max_score < 0.10 || (max_score < 0.16 && ratio <= 0.34);
            if promote {
                for s in scored.iter_mut() {
                    if fallback_names.contains(&s.name) && s.score < 0.32 {
                        s.score = 0.32;
                        s.prob = calibrate(0.32);
                    }
                }
            }
        }
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.index.cmp(&b.index))
        });
        scored
    }
}

/// Sigmoid calibration (paper §3.3): p̂ = σ(13·(max(0, ŝ) − 0.21)).
pub fn calibrate(score: f64) -> f64 {
    let z = 13.0 * (score.max(0.0) - 0.21);
    1.0 / (1.0 + (-z).exp())
}

/// Count-Sketch a feature bag into R^DIM with IDF weighting and the
/// sublinear term squash (1 + ln(1 + a)) · idf.
fn sketch(bag: &FeatureBag, idf: &BTreeMap<String, f64>) -> Vec<f64> {
    let mut v = vec![0.0f64; DIM];
    for (f, a) in bag {
        if let Some(&w) = idf.get(f) {
            let term = (1.0 + (1.0 + a).ln()) * w;
            let bucket = (fnv1a(f.as_bytes(), None) % DIM as u32) as usize;
            let sign = if fnv1a(f.as_bytes(), Some(0xFF)).is_multiple_of(2) {
                1.0
            } else {
                -1.0
            };
            v[bucket] += sign * term;
        }
    }
    v
}

/// SRHT rotation: Rademacher sign flip then normalized FWHT.
fn rotate(v: &mut [f64], signs: &[f64]) {
    for i in 0..DIM {
        v[i] *= signs[i];
    }
    fwht(v);
}

/// 4-bit symmetric PolarQuant of a rotated tool vector, plus the QJL
/// sign sketch of its residual. Returns (q, Δ, ‖r‖₂, sketch).
fn quantize(x: &[f64], d2: &[f64]) -> (Vec<i8>, f64, f64, [u32; 32]) {
    let max_abs = x.iter().map(|v| v.abs()).fold(0.0f64, f64::max);
    let delta = if max_abs > 0.0 { max_abs / 7.0 } else { 1.0 };
    let mut quant = vec![0i8; DIM];
    let mut resid = vec![0.0f64; DIM];
    for i in 0..DIM {
        let q = (x[i] / delta).round().clamp(-7.0, 7.0) as i8;
        quant[i] = q;
        resid[i] = x[i] - q as f64 * delta;
    }
    let resid_norm = resid.iter().map(|r| r * r).sum::<f64>().sqrt();
    for i in 0..DIM {
        resid[i] *= d2[i];
    }
    fwht(&mut resid);
    let mut sketch = [0u32; 32];
    for i in 0..DIM {
        if resid[i] >= 0.0 {
            sketch[i / 32] |= 1 << (i % 32);
        }
    }
    (quant, delta, resid_norm, sketch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_catalog() -> Vec<Value> {
        vec![
            json!({"name": "git_diff_staged", "description": "Show changes that are staged for commit", "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}}),
            json!({"name": "git_diff_unstaged", "description": "Show changes that are not staged yet", "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}}),
            json!({"name": "web_search_query", "description": "Search the web for current information", "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}}}),
            json!({"name": "fs_read_file", "description": "Read a file from disk", "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}}),
        ]
    }

    #[test]
    fn validation_negation_separates_staged_from_unstaged() {
        let cat = Catalog::build(&sample_catalog()).unwrap();
        let scored = cat.score_all("changes I haven't staged", &[]);
        assert_eq!(scored[0].name, "git_diff_unstaged", "scored: {scored:?}");
    }

    #[test]
    fn validation_determinism() {
        let cat = Catalog::build(&sample_catalog()).unwrap();
        let a = cat.score_all("search the web", &[]);
        let b = cat.score_all("search the web", &[]);
        assert_eq!(a, b);
    }

    #[test]
    fn validation_raw_objects_untouched() {
        let tools = sample_catalog();
        let cat = Catalog::build(&tools).unwrap();
        assert_eq!(cat.raw(0), &tools[0]);
    }

    #[test]
    fn adversarial_ingest_refusals() {
        assert!(matches!(Catalog::build(&[]), Err(PruneError::EmptyCatalog)));
        assert!(matches!(
            Catalog::build(&[json!({"description": "no name"})]),
            Err(PruneError::MissingName(0))
        ));
        let dup = vec![
            json!({"name": "x", "description": "one"}),
            json!({"name": "x", "description": "two"}),
        ];
        assert!(matches!(
            Catalog::build(&dup),
            Err(PruneError::DuplicateName(_))
        ));
        assert!(matches!(
            Catalog::build(&[json!("just a string")]),
            Err(PruneError::BadShape(_))
        ));
    }

    #[test]
    fn validation_catalog_hint_bridges_a_lexical_gap() {
        // The tranche-1 record's priced case, in miniature: the
        // query says "cross-reference", the tool says "xrefs", and
        // no stem is shared. A criteria hint carrying the synonym
        // must move the tool to the top of the ranking.
        let tools = vec![
            json!({"name": "get_function_xrefs", "description": "Get xrefs for a function", "inputSchema": {"type": "object", "properties": {"address": {"type": "string"}}}}),
            json!({"name": "get_function_bytes", "description": "Read the raw bytes of a function", "inputSchema": {"type": "object", "properties": {"address": {"type": "string"}}}}),
            json!({"name": "list_functions", "description": "List every function in the binary", "inputSchema": {"type": "object", "properties": {}}}),
            json!({"name": "get_strings", "description": "Extract printable strings from the binary", "inputSchema": {"type": "object", "properties": {}}}),
            json!({"name": "get_imports", "description": "List imported library calls in the binary", "inputSchema": {"type": "object", "properties": {}}}),
            json!({"name": "get_exports", "description": "List exported symbols in the binary", "inputSchema": {"type": "object", "properties": {}}}),
        ];
        let plain = Catalog::build(&tools).unwrap();
        let plain_top = plain.score_all("cross-reference graph for this address", &[])[0]
            .name
            .clone();
        let hinted = Catalog::build_with_hints(
            &tools,
            &[(
                "get_function_xrefs".to_string(),
                "cross-reference".to_string(),
            )],
        )
        .unwrap();
        let hinted_top = hinted.score_all("cross-reference graph for this address", &[])[0]
            .name
            .clone();
        assert_eq!(hinted_top, "get_function_xrefs");
        assert_ne!(plain_top, "get_function_xrefs");
        assert_eq!(
            hinted.criteria_hints(),
            &[(
                "get_function_xrefs".to_string(),
                "cross-reference".to_string()
            )]
        );
    }

    #[test]
    fn adversarial_hint_for_unknown_tool_is_dropped_not_applied() {
        let tools = sample_catalog();
        let cat = Catalog::build_with_hints(
            &tools,
            &[
                ("no_such_tool".to_string(), "cross-reference".to_string()),
                ("git_diff_staged".to_string(), "staged changes".to_string()),
            ],
        )
        .unwrap();
        // Only the hint whose tool exists is recorded as applied.
        assert_eq!(
            cat.criteria_hints(),
            &[("git_diff_staged".to_string(), "staged changes".to_string())]
        );
    }

    #[test]
    fn adversarial_ood_query_scores_near_zero() {
        let cat = Catalog::build(&sample_catalog()).unwrap();
        let scored = cat.score_all("write a poem about compilers and the sea", &[]);
        assert!(
            scored[0].prob < 0.5,
            "OOD top prob should stay low, got {} for {}",
            scored[0].prob,
            scored[0].name
        );
    }
}

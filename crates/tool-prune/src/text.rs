//! Schema-weighted morphological and literal feature extraction.
//!
//! Re-authored from arXiv:2612.12523 §3.1. The paper's stemmer is
//! described only as "Porter-inspired" with no rule list; [`stem`] is
//! a small documented suffix stemmer of ours. Consistency between
//! index-time and query-time extraction is what the method needs, and
//! that is guaranteed: both paths call this module and nothing else.

use std::collections::BTreeMap;

/// Accumulated feature weights for one text field. The value is the
/// weighted occurrence sum (emission weight × field weight); the
/// retriever applies the sublinear tf squash and IDF on top.
pub type FeatureBag = BTreeMap<String, f64>;

/// Words that bind to the next content token as negation features
/// (paper §3.1). Checked before stopword filtering.
const NEGATIONS: [&str; 4] = ["not", "no", "never", "without"];

/// Stopwords dropped during tokenization (paper: "filters stopwords
/// and bare integers"). Negation words are deliberately absent here.
const STOPWORDS: [&str; 48] = [
    "the", "a", "an", "of", "to", "in", "on", "for", "and", "or", "is", "are", "was", "were",
    "this", "that", "these", "those", "with", "by", "at", "from", "as", "it", "its", "be", "been",
    "do", "does", "did", "i", "me", "my", "we", "you", "your", "he", "she", "they", "them",
    "please", "can", "could", "will", "would", "should", "am", "an",
];

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const CURRENCIES: [&str; 8] = ["USD", "EUR", "GBP", "JPY", "CAD", "AUD", "CHF", "CNY"];

fn is_stopword(w: &str) -> bool {
    STOPWORDS.contains(&w)
}

fn is_negation(w: &str) -> bool {
    NEGATIONS.contains(&w)
}

/// Split one raw chunk into identifier subwords: camelCase / PascalCase
/// humps plus `_`, `.`, `-`, `/` separators. Digits stay attached to a
/// piece (a piece that is *only* digits is dropped by the caller).
fn split_identifier(chunk: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    for c in chunk.chars() {
        if c == '_' || c == '.' || c == '-' || c == '/' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev = None;
            continue;
        }
        let hump = match prev {
            Some(p) => {
                (p.is_lowercase() || p.is_ascii_digit()) && c.is_uppercase()
                    || (p.is_uppercase() && c.is_lowercase() && cur.len() >= 2)
            }
            None => false,
        };
        if hump {
            // For an acronym run ("HTTPServer"), the hump is detected
            // one char late: the last capital belongs to the next word.
            if prev.map(|p| p.is_uppercase()).unwrap_or(false) && c.is_lowercase() {
                let last = cur.pop().unwrap_or_default();
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur.push(last);
            } else {
                out.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
        prev = Some(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Tokenize free text into content tokens (lowercased subwords),
/// expanding `n't` contractions and stripping possessives first.
/// Identifier splitting runs on the original case — camel humps are
/// case information — and lowercasing happens per piece, afterwards.
pub fn content_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for chunk in text.split(|c: char| {
        !(c.is_alphanumeric() || c == '_' || c == '.' || c == '-' || c == '/' || c == '\'')
    }) {
        if chunk.is_empty() {
            continue;
        }
        let lower = chunk.to_lowercase();
        // Contraction expansion at chunk level: "haven't" -> the head
        // plus a bare "not" token (the negation binder consumes it).
        // The suffix is ASCII, so byte-slicing the raw chunk is safe.
        if lower.ends_with("n't") && chunk.len() > 3 {
            push_chunk(&chunk[..chunk.len() - 3], &mut tokens);
            tokens.push("not".to_string());
            continue;
        }
        // Possessive strip: trailing "'s" (any case).
        let chunk = if lower.ends_with("'s") && chunk.len() > 2 {
            &chunk[..chunk.len() - 2]
        } else {
            chunk
        };
        let chunk = chunk.trim_matches('\'');
        push_chunk(chunk, &mut tokens);
    }
    tokens
}

fn push_chunk(chunk: &str, tokens: &mut Vec<String>) {
    for piece in split_identifier(chunk) {
        let piece = piece.to_lowercase();
        if piece.is_empty() || piece.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        tokens.push(piece);
    }
}

/// Lightweight suffix stemmer (ours; the paper names no rule list).
/// Applies the first matching rule once; minimum stem length 3.
pub fn stem(word: &str) -> String {
    let w = word;
    if w.len() <= 3 {
        return w.to_string();
    }
    // (suffix, replacement) — longest, most specific first.
    const RULES: [(&str, &str); 14] = [
        ("ational", "ate"),
        ("iveness", "ive"),
        ("fulness", "ful"),
        ("ousness", "ous"),
        ("tional", "tion"),
        ("biliti", "ble"),
        ("ingly", ""),
        ("edly", ""),
        ("ing", ""),
        ("ies", "y"),
        ("ied", "y"),
        ("ed", ""),
        ("es", ""),
        ("s", ""),
    ];
    for (suffix, repl) in RULES {
        if let Some(head) = w.strip_suffix(suffix) {
            if head.len() >= 3 && !(suffix == "s" && head.ends_with('s')) {
                return format!("{head}{repl}");
            }
        }
    }
    w.to_string()
}

/// Derivational root: strip one derivational suffix (paper §3.1 list)
/// from the surface token when the remainder is at least 3 chars.
fn derivational_root(word: &str) -> Option<String> {
    const SUFFIXES: [&str; 9] = [
        "ization", "ation", "ition", "tion", "sion", "ment", "ist", "yer", "er",
    ];
    for suffix in SUFFIXES {
        if let Some(head) = word.strip_suffix(suffix) {
            if head.len() >= 3 {
                return Some(head.to_string());
            }
        }
    }
    None
}

fn add(bag: &mut FeatureBag, key: String, weight: f64) {
    *bag.entry(key).or_insert(0.0) += weight;
}

/// Extract the paper's feature set from one text field at the given
/// field weight. Negation binding replaces the bound token's plain
/// features with `un`-features and carries into the bigram stream,
/// exactly as §3.1 describes.
pub fn extract_features(text: &str, field_weight: f64) -> FeatureBag {
    let mut bag = FeatureBag::new();
    let tokens = content_tokens(text);
    let mut negated_next = false;
    let mut prev_stem: Option<String> = None;
    for token in &tokens {
        if is_negation(token) {
            negated_next = true;
            continue;
        }
        if is_stopword(token) {
            continue;
        }
        let stemmed = stem(token);
        if negated_next {
            add(&mut bag, format!("s:un{stemmed}"), 1.0 * 1.6 * field_weight);
            add(&mut bag, format!("w:un{token}"), 0.55 * 1.2 * field_weight);
            if let Some(prev) = &prev_stem {
                add(
                    &mut bag,
                    format!("b:{prev} un{stemmed}"),
                    0.65 * field_weight,
                );
            }
            prev_stem = Some(format!("un{stemmed}"));
            negated_next = false;
            continue;
        }
        add(&mut bag, format!("s:{stemmed}"), 1.0 * field_weight);
        add(&mut bag, format!("w:{token}"), 0.55 * field_weight);
        if let Some(root) = derivational_root(token) {
            if root != stemmed {
                add(&mut bag, format!("r:{root}"), 0.55 * field_weight);
            }
        }
        let chars: Vec<char> = stemmed.chars().collect();
        if chars.len() >= 4 {
            let p4: String = chars[..4].iter().collect();
            add(&mut bag, format!("p4:{p4}"), 0.16 * field_weight);
        }
        if chars.len() >= 5 {
            let p5: String = chars[..5].iter().collect();
            add(&mut bag, format!("p5:{p5}"), 0.16 * field_weight);
        }
        if let Some(prev) = &prev_stem {
            add(&mut bag, format!("b:{prev} {stemmed}"), 0.65 * field_weight);
        }
        prev_stem = Some(stemmed);
    }
    bag
}

/// Query-literal detectors (paper §3.1): URI schemes, ISO dates and
/// month names, coordinate pairs, currency codes. Emitted as
/// pseudo-features with the paper's multipliers.
pub fn add_literals(text: &str, bag: &mut FeatureBag) {
    if text.contains("://") {
        add(bag, "lit:scheme".to_string(), 1.4);
        add(bag, "lit:url".to_string(), 1.1);
    }
    let bytes = text.as_bytes();
    let mut has_date = false;
    // ISO date: dddd-dd-dd
    if bytes.len() >= 10 {
        for i in 0..=(bytes.len() - 10) {
            let w = &bytes[i..i + 10];
            if w[4] == b'-'
                && w[7] == b'-'
                && w[..4].iter().all(|b| b.is_ascii_digit())
                && w[5..7].iter().all(|b| b.is_ascii_digit())
                && w[8..10].iter().all(|b| b.is_ascii_digit())
            {
                has_date = true;
                break;
            }
        }
    }
    if !has_date {
        let lowered = text.to_lowercase();
        has_date = MONTHS.iter().any(|m| lowered.contains(m));
    }
    if has_date {
        add(bag, "lit:date".to_string(), 0.85);
    }
    // Coordinate pair: two decimal numbers separated by a comma.
    let mut numbers = 0usize;
    let mut current = String::new();
    let mut saw_decimal_pair = false;
    for c in text.chars() {
        if c.is_ascii_digit() || c == '.' || c == '-' {
            current.push(c);
        } else if c == ',' {
            if current.contains('.') && current.len() >= 3 {
                numbers += 1;
            }
            current.clear();
        } else if c.is_whitespace() {
            // keep scanning; a pair may span ", "
        } else {
            if current.contains('.') && current.len() >= 3 {
                numbers += 1;
                if numbers >= 2 {
                    saw_decimal_pair = true;
                }
            }
            current.clear();
        }
    }
    if current.contains('.') && current.len() >= 3 {
        numbers += 1;
        if numbers >= 2 {
            saw_decimal_pair = true;
        }
    }
    if saw_decimal_pair {
        add(bag, "lit:coordinates".to_string(), 0.9);
        add(bag, "lit:location".to_string(), 0.55);
    }
    for code in CURRENCIES {
        // Word-boundary check without regex: split on non-alphanumerics.
        if text
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == code)
        {
            add(bag, "lit:currency".to_string(), 0.85);
            break;
        }
    }
}

/// Merge `other` into `bag` (weight accumulation).
pub fn merge_into(bag: &mut FeatureBag, other: FeatureBag) {
    for (k, v) in other {
        *bag.entry(k).or_insert(0.0) += v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_identifier_splitting() {
        assert_eq!(
            content_tokens("get_function_xrefs camelCase HTTPServer s3://x"),
            vec!["get", "function", "xrefs", "camel", "case", "http", "server", "s3", "x"]
        );
    }

    #[test]
    fn validation_negation_binds_next_token() {
        let bag = extract_features("changes I haven't staged", 1.0);
        assert!(bag.contains_key("s:unstag"), "bag: {bag:?}");
        assert!(!bag.contains_key("s:stag"), "bag: {bag:?}");
    }

    #[test]
    fn validation_stemmer_basics() {
        assert_eq!(stem("functions"), "function");
        assert_eq!(stem("xrefs"), "xref");
        assert_eq!(stem("running"), "runn");
        assert_eq!(stem("classes"), "class");
    }

    #[test]
    fn adversarial_empty_and_stopword_only() {
        assert!(extract_features("", 1.0).is_empty());
        assert!(extract_features("the and of to", 1.0).is_empty());
        assert!(content_tokens("123 456").is_empty());
    }

    #[test]
    fn adversarial_unicode_does_not_panic() {
        let bag = extract_features("検査する función über", 1.5);
        assert!(!bag.is_empty());
        let _ = stem("über");
    }

    #[test]
    fn validation_literals() {
        let mut bag = FeatureBag::new();
        add_literals(
            "fetch s3://bucket/key on 2026-12-09 for 41.0, -71.5 USD",
            &mut bag,
        );
        assert!(bag.contains_key("lit:scheme"));
        assert!(bag.contains_key("lit:date"));
        assert!(bag.contains_key("lit:coordinates"));
        assert!(bag.contains_key("lit:currency"));
    }
}

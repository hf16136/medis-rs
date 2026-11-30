//! Small helpers for raw command replies (`Op::Exec` → `Reply::Value`), shared by the views
//! that talk to module commands (search, time series, probabilistic types).

use medis_core::redis::Value;
use medis_core::worker::Op;

/// Longest text a table cell or info line keeps. Replies can carry megabytes (documents, vector
/// blobs); laying those out every frame would stall the UI.
pub const CELL_LIMIT: usize = 300;

/// A raw command from string parts.
pub fn exec(parts: &[&str]) -> Op {
    Op::Exec(parts.iter().map(|p| p.as_bytes().to_vec()).collect())
}

/// A scalar reply as text. Binary data that is not UTF-8 becomes `<n bytes>`; long text is cut
/// at [`CELL_LIMIT`] characters. Nested values give an empty string.
pub fn text(v: &Value) -> String {
    match v {
        Value::BulkString(b) => match std::str::from_utf8(b) {
            Ok(s) => clip(s),
            Err(_) => format!("<{} bytes>", b.len()),
        },
        Value::SimpleString(s) => clip(s),
        Value::VerbatimString { text, .. } => clip(text),
        Value::Int(n) => n.to_string(),
        Value::Double(d) => d.to_string(),
        Value::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

fn clip(s: &str) -> String {
    match s.char_indices().nth(CELL_LIMIT) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

/// A numeric reply (integers, doubles, or numbers sent as text).
pub fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Int(n) => Some(*n as f64),
        Value::Double(d) => Some(*d),
        Value::BulkString(_) | Value::SimpleString(_) => text(v).parse().ok(),
        _ => None,
    }
}

/// The items of an array-like reply (empty for anything else).
pub fn items(v: &Value) -> &[Value] {
    match v {
        Value::Array(a) | Value::Set(a) => a,
        _ => &[],
    }
}

/// Field/value pairs of a "flat map" reply: `[k1, v1, k2, v2, ..]` in RESP2, a map in RESP3.
pub fn pairs(v: &Value) -> Vec<(String, &Value)> {
    match v {
        Value::Map(m) => m.iter().map(|(k, v)| (text(k), v)).collect(),
        other => items(other).chunks(2).filter_map(|c| Some((text(c.first()?), c.get(1)?))).collect(),
    }
}

/// The scalar entries of a flat map, as text (nested values are left out).
pub fn scalar_pairs(v: &Value) -> Vec<(String, String)> {
    pairs(v)
        .into_iter()
        .filter(|(_, val)| !matches!(val, Value::Array(_) | Value::Map(_) | Value::Set(_) | Value::Nil))
        .map(|(k, val)| (k, text(val)))
        .collect()
}

/// `true` when an error says the server does not know the command (module not loaded, or an
/// older server).
pub fn is_unknown_command(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("unknown command") || m.contains("unknown subcommand")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }

    #[test]
    fn text_and_numbers() {
        assert_eq!(text(&b("abc")), "abc");
        assert_eq!(text(&Value::Int(7)), "7");
        assert_eq!(text(&Value::BulkString(vec![0xff, 0xfe, 0x00])), "<3 bytes>");
        let long = "x".repeat(1000);
        assert_eq!(text(&b(&long)).len(), CELL_LIMIT + 3);
        assert_eq!(number(&b("1.5")), Some(1.5));
        assert_eq!(number(&Value::Int(2)), Some(2.0));
        assert_eq!(number(&b("nope")), None);
    }

    #[test]
    fn flat_maps() {
        let v = Value::Array(vec![b("a"), Value::Int(1), b("nested"), Value::Array(vec![b("x")]), b("c"), b("d")]);
        assert_eq!(pairs(&v).len(), 3);
        assert_eq!(scalar_pairs(&v), [("a".to_string(), "1".to_string()), ("c".to_string(), "d".to_string())]);
        let m = Value::Map(vec![(b("k"), b("v"))]);
        assert_eq!(scalar_pairs(&m), [("k".to_string(), "v".to_string())]);
        assert!(is_unknown_command("ERR unknown command 'FT._LIST', with args"));
        assert!(!is_unknown_command("WRONGTYPE Operation against a key"));
    }
}

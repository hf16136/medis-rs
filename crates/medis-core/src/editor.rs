//! Value-editor encodings (SPEC-2 §5.7): raw / JSON / MessagePack detection and encoding.
//!
//! * `raw`: lossy UTF-8.
//! * `json`: available when the bytes parse as a JSON **object or array**; shown pretty-printed
//!   with TAB indentation.
//! * `messagepack`: only offered when json is not; the bytes must decode (completely) to a map or
//!   array, shown as tab-pretty JSON. Binary values render as `{"type":"Buffer","data":[..]}`.

use serde_json::{Map, Number, Value as J};

/// Editor mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Plain text.
    Raw,
    /// JSON (object/array).
    Json,
    /// MessagePack shown as JSON.
    MessagePack,
    /// The bytes as hex pairs.
    Hex,
    /// The value is Base64 text; shown decoded.
    Base64,
    /// The value is gzip- or zlib-compressed; shown decompressed.
    Compressed,
}

/// Every mode, in the order of the mode selector.
pub const ALL_MODES: [Mode; 6] =
    [Mode::Raw, Mode::Json, Mode::MessagePack, Mode::Hex, Mode::Base64, Mode::Compressed];

/// Hex view is offered up to this size (the text is three times as long as the value).
pub const HEX_LIMIT: usize = 64 * 1024;
/// Decompression stops here (a guard against decompression bombs).
pub const INFLATE_LIMIT: u64 = 8 * 1024 * 1024;
/// Alert text for a bad hex text on save.
pub const INVALID_HEX: &str = "The hex text is invalid: use pairs of 0-9 and a-f.";

/// `de ad be ef`, 16 bytes per line. Table-driven and allocation-free per byte: it runs on
/// every value the editor loads.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(if i % 16 == 0 { b'\n' } else { b' ' });
        }
        out.push(DIGITS[(b >> 4) as usize]);
        out.push(DIGITS[(b & 15) as usize]);
    }
    // Only ASCII was pushed.
    String::from_utf8(out).unwrap_or_default()
}

/// Parses hex pairs, ignoring whitespace.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect()
}

/// Which compression a value uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// gzip (magic `1f 8b`).
    Gzip,
    /// zlib / deflate with header (`78 ..`).
    Zlib,
}

/// Detects gzip / zlib by the header bytes.
pub fn compression_of(bytes: &[u8]) -> Option<Compression> {
    match bytes {
        [0x1f, 0x8b, ..] => Some(Compression::Gzip),
        [0x78, b, ..] if (0x7800u16 + *b as u16).is_multiple_of(31) => Some(Compression::Zlib),
        _ => None,
    }
}

/// Decompresses a gzip / zlib value (`None` if it is neither, is corrupt, or is too large).
pub fn decompress(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    let n = match compression_of(bytes)? {
        Compression::Gzip => flate2::read::GzDecoder::new(bytes).take(INFLATE_LIMIT + 1).read_to_end(&mut out),
        Compression::Zlib => flate2::read::ZlibDecoder::new(bytes).take(INFLATE_LIMIT + 1).read_to_end(&mut out),
    }
    .ok()?;
    (n as u64 <= INFLATE_LIMIT).then_some(out)
}

/// Compresses `data` the way `kind` says.
pub fn compress(kind: Compression, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let level = flate2::Compression::default();
    match kind {
        Compression::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), level);
            let _ = e.write_all(data);
            e.finish().unwrap_or_default()
        }
        Compression::Zlib => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), level);
            let _ = e.write_all(data);
            e.finish().unwrap_or_default()
        }
    }
}

/// Decodes Base64 text (standard or URL-safe alphabet, padding optional) to UTF-8 text. Short
/// values are not offered: plain words like `abcd` are valid Base64 too.
pub fn decode_base64(text: &str) -> Option<String> {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    let t = text.trim();
    if t.len() < 12 || t.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let core = t.trim_end_matches('=');
    let bytes = STANDARD_NO_PAD.decode(core).or_else(|_| URL_SAFE_NO_PAD.decode(core)).ok()?;
    let s = String::from_utf8(bytes).ok()?;
    (!s.chars().any(|c| c.is_control() && !c.is_whitespace())).then_some(s)
}

/// Encodes text as standard, padded Base64.
pub fn encode_base64(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
}

/// Alert text for invalid JSON on save.
pub const INVALID_JSON: &str = "The json is invalid. Please check again.";

/// The per-mode texts of a loaded value; `None` = mode unavailable (disabled in the select).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Modes {
    /// Lossy UTF-8 text.
    pub raw: String,
    /// Pretty JSON, if the bytes are a JSON object/array.
    pub json: Option<String>,
    /// Pretty JSON of the decoded MessagePack (only when `json` is `None`).
    pub messagepack: Option<String>,
    /// Hex dump (values up to [`HEX_LIMIT`]).
    pub hex: Option<String>,
    /// The decoded text when the value is Base64.
    pub base64: Option<String>,
    /// The decompressed text (pretty-printed when it is JSON) of a gzip / zlib value.
    pub compressed: Option<String>,
    /// How the value is compressed, when `compressed` is set.
    pub compression: Option<Compression>,
}

impl Modes {
    /// Analyses `bytes`.
    pub fn detect(bytes: &[u8]) -> Self {
        let raw = String::from_utf8_lossy(bytes).into_owned();
        let json = format_json(&raw, true);
        let compression = compression_of(bytes);
        let compressed = decompress(bytes).map(|d| {
            let text = String::from_utf8_lossy(&d).into_owned();
            format_json(&text, true).unwrap_or(text)
        });
        let compression = compressed.as_ref().and(compression);
        // A compressed blob sometimes also parses as MessagePack by accident; prefer the former.
        let messagepack = if json.is_some() || compressed.is_some() { None } else { format_msgpack(bytes) };
        let hex = (bytes.len() <= HEX_LIMIT).then(|| to_hex(bytes));
        let base64 = if json.is_some() { None } else { decode_base64(&raw) };
        Self { raw, json, messagepack, hex, base64, compressed, compression }
    }

    /// Initial mode: json if available, else messagepack, else raw.
    pub fn initial_mode(&self) -> Mode {
        if self.json.is_some() {
            Mode::Json
        } else if self.messagepack.is_some() {
            Mode::MessagePack
        } else if self.compressed.is_some() {
            Mode::Compressed
        } else {
            Mode::Raw
        }
    }

    /// The text of `mode` (`None` if unavailable).
    pub fn text(&self, mode: Mode) -> Option<&str> {
        match mode {
            Mode::Raw => Some(&self.raw),
            Mode::Json => self.json.as_deref(),
            Mode::MessagePack => self.messagepack.as_deref(),
            Mode::Hex => self.hex.as_deref(),
            Mode::Base64 => self.base64.as_deref(),
            Mode::Compressed => self.compressed.as_deref(),
        }
    }

    /// Whether `mode` can be selected.
    pub fn available(&self, mode: Mode) -> bool {
        self.text(mode).is_some()
    }
}

/// Parses `text` as JSON; only objects/arrays are accepted. Returns the pretty (TAB) or minified
/// text.
pub fn format_json(text: &str, beautify: bool) -> Option<String> {
    let v: J = serde_json::from_str(text).ok()?;
    if !(v.is_object() || v.is_array()) {
        return None;
    }
    Some(if beautify { to_pretty(&v) } else { serde_json::to_string(&v).ok()? })
}

fn to_pretty(v: &J) -> String {
    use serde::Serialize;
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b"\t");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
    if v.serialize(&mut ser).is_err() {
        return v.to_string();
    }
    String::from_utf8(buf).unwrap_or_default()
}

/// Decodes MessagePack `bytes` (the whole buffer) to pretty JSON when the root is a map/array.
pub fn format_msgpack(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let mut cur = std::io::Cursor::new(bytes);
    let v = rmpv::decode::read_value(&mut cur).ok()?;
    if cur.position() as usize != bytes.len() {
        return None;
    }
    if !matches!(v, rmpv::Value::Map(_) | rmpv::Value::Array(_)) {
        return None;
    }
    Some(to_pretty(&mp_to_json(&v)))
}

fn buffer_json(data: &[u8]) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String("Buffer".into()));
    m.insert("data".into(), J::Array(data.iter().map(|b| J::from(*b)).collect()));
    J::Object(m)
}

fn mp_to_json(v: &rmpv::Value) -> J {
    use rmpv::Value as M;
    match v {
        M::Nil => J::Null,
        M::Boolean(b) => J::Bool(*b),
        M::Integer(i) => {
            if let Some(n) = i.as_i64() {
                J::from(n)
            } else if let Some(n) = i.as_u64() {
                J::from(n)
            } else {
                J::Null
            }
        }
        M::F32(f) => Number::from_f64(f64::from(*f)).map_or(J::Null, J::Number),
        M::F64(f) => Number::from_f64(*f).map_or(J::Null, J::Number),
        M::String(s) => J::String(s.as_str().map(str::to_string).unwrap_or_else(|| {
            String::from_utf8_lossy(s.as_bytes()).into_owned()
        })),
        M::Binary(b) => buffer_json(b),
        M::Array(a) => J::Array(a.iter().map(mp_to_json).collect()),
        M::Map(m) => {
            let mut o = Map::new();
            for (k, v) in m {
                let key = match k {
                    M::String(s) => s.as_str().unwrap_or_default().to_string(),
                    M::Integer(i) => i.to_string(),
                    M::Boolean(b) => b.to_string(),
                    M::Nil => "null".to_string(),
                    other => mp_to_json(other).to_string(),
                };
                o.insert(key, mp_to_json(v));
            }
            J::Object(o)
        }
        M::Ext(_, data) => buffer_json(data),
    }
}

fn json_to_mp(v: &J) -> rmpv::Value {
    use rmpv::Value as M;
    match v {
        J::Null => M::Nil,
        J::Bool(b) => M::Boolean(*b),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                M::from(i)
            } else if let Some(u) = n.as_u64() {
                M::from(u)
            } else {
                M::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        J::String(s) => M::from(s.as_str()),
        J::Array(a) => M::Array(a.iter().map(json_to_mp).collect()),
        J::Object(o) => M::Map(o.iter().map(|(k, v)| (M::from(k.as_str()), json_to_mp(v))).collect()),
    }
}

/// Produces the bytes to store for the active `mode` and its edit buffer `text`.
///
/// * raw → the text bytes;
/// * json → must parse to an object/array, stored minified;
/// * messagepack → same validation, then msgpack-encoded.
///
/// Errors carry [`INVALID_JSON`].
pub fn encode_for_save(mode: Mode, text: &str) -> Result<Vec<u8>, String> {
    match mode {
        Mode::Raw => Ok(text.as_bytes().to_vec()),
        Mode::Json => format_json(text, false)
            .map(String::into_bytes)
            .ok_or_else(|| INVALID_JSON.to_string()),
        Mode::MessagePack => {
            let v: J = serde_json::from_str(text).map_err(|_| INVALID_JSON.to_string())?;
            if !(v.is_object() || v.is_array()) {
                return Err(INVALID_JSON.to_string());
            }
            let mut out = Vec::new();
            rmpv::encode::write_value(&mut out, &json_to_mp(&v)).map_err(|e| e.to_string())?;
            Ok(out)
        }
        Mode::Hex => from_hex(text).ok_or_else(|| INVALID_HEX.to_string()),
        Mode::Base64 => Ok(encode_base64(text).into_bytes()),
        // The caller knows the original compression; see `encode_compressed`.
        Mode::Compressed => Ok(compress(Compression::Gzip, text.as_bytes())),
    }
}

/// Bytes to store for an edited [`Mode::Compressed`] text: recompressed like the original.
pub fn encode_compressed(kind: Compression, text: &str) -> Vec<u8> {
    compress(kind, text.as_bytes())
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let bytes: Vec<u8> = (0u8..40).collect();
        let text = to_hex(&bytes);
        assert!(text.starts_with("00 01 02"));
        assert_eq!(text.lines().count(), 3);
        assert_eq!(from_hex(&text).unwrap(), bytes);
        assert_eq!(from_hex("DEAD beef").unwrap(), [0xde, 0xad, 0xbe, 0xef]);
        assert!(from_hex("abc").is_none());
        assert!(from_hex("zz").is_none());
    }

    #[test]
    fn base64_detection() {
        assert_eq!(decode_base64("aGVsbG8gd29ybGQh").as_deref(), Some("hello world!"));
        assert_eq!(decode_base64("eyJhIjoxLCJiIjoyfQ==").as_deref(), Some("{\"a\":1,\"b\":2}"));
        assert!(decode_base64("abcd").is_none());
        assert!(decode_base64("not base64 at all!").is_none());
        assert_eq!(encode_base64("hello world!"), "aGVsbG8gd29ybGQh");
    }

    #[test]
    fn compressed_values() {
        for kind in [Compression::Gzip, Compression::Zlib] {
            let packed = compress(kind, br#"{"name":"medis","n":[1,2]}"#);
            assert_eq!(compression_of(&packed), Some(kind));
            let m = Modes::detect(&packed);
            assert_eq!(m.initial_mode(), Mode::Compressed);
            assert!(m.compressed.as_deref().unwrap().contains("\"name\": \"medis\""));
            assert_eq!(m.compression, Some(kind));
            let again = encode_compressed(kind, "changed");
            assert_eq!(decompress(&again).unwrap(), b"changed");
        }
        assert!(decompress(b"plain text").is_none());
        assert!(Modes::detect(b"plain text").compressed.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_json() {
        let m = Modes::detect(br#"{"a":1,"b":[1,2]}"#);
        assert_eq!(m.initial_mode(), Mode::Json);
        assert!(m.json.as_ref().unwrap().contains("\n\t\"a\": 1"));
        assert!(m.messagepack.is_none());
        assert_eq!(Modes::detect(b"42").initial_mode(), Mode::Raw);
        assert_eq!(Modes::detect(b"\"str\"").initial_mode(), Mode::Raw);
        assert_eq!(Modes::detect(b"hello").initial_mode(), Mode::Raw);
        assert_eq!(Modes::detect(b"").initial_mode(), Mode::Raw);
    }

    #[test]
    fn msgpack_round_trip() {
        let bytes = encode_for_save(Mode::MessagePack, r#"{"a":1,"b":[true,null,"x"],"c":1.5}"#).unwrap();
        let m = Modes::detect(&bytes);
        assert_eq!(m.initial_mode(), Mode::MessagePack);
        let txt = m.messagepack.unwrap();
        let v: J = serde_json::from_str(&txt).unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"][2], "x");
        assert_eq!(v["c"], 1.5);
        assert!(txt.contains("\n\t"));
    }

    #[test]
    fn msgpack_binary_is_buffer() {
        // fixmap 1: "k" -> bin8 [1,2]
        let bytes = [0x81, 0xa1, b'k', 0xc4, 0x02, 0x01, 0x02];
        let t = format_msgpack(&bytes).unwrap();
        let v: J = serde_json::from_str(&t).unwrap();
        assert_eq!(v["k"]["type"], "Buffer");
        assert_eq!(v["k"]["data"], serde_json::json!([1, 2]));
        // trailing garbage is rejected
        assert!(format_msgpack(&[0x90, 0x00]).is_none());
        // primitives are rejected
        assert!(format_msgpack(&[0x01]).is_none());
    }

    #[test]
    fn save_validation() {
        assert_eq!(encode_for_save(Mode::Raw, "x").unwrap(), b"x");
        assert_eq!(encode_for_save(Mode::Json, "{ \"a\" : 1 }").unwrap(), br#"{"a":1}"#);
        assert_eq!(encode_for_save(Mode::Json, "12").unwrap_err(), INVALID_JSON);
        assert_eq!(encode_for_save(Mode::MessagePack, "{").unwrap_err(), INVALID_JSON);
    }
}

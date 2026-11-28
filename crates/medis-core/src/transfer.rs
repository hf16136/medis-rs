//! Import / export files: keys (as `DUMP` payloads) and connection profiles.
//!
//! Both are JSON so they can be read, diffed and kept in version control.
//!
//! * Keys: `{"format":"medis-keys","version":1,"server":"Redis 7.2.4","keys":[{"key":..,
//!   "pttl":0,"dump":"<base64>"}]}`. `dump` is what `DUMP` returned, so a file restores exactly,
//!   but only into a server whose RDB version is the same or newer.
//! * Connections: `{"format":"medis-connections","version":1,"connections":[..]}`. A bare JSON
//!   array of connections (the app's own `favorites.json`) is accepted on import too.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::config::ConnectionConfig;
use crate::ops::DumpedKey;

const KEYS_FORMAT: &str = "medis-keys";
const CONNECTIONS_FORMAT: &str = "medis-connections";

#[derive(Serialize, Deserialize)]
struct KeyEntry {
    key: String,
    #[serde(default)]
    pttl: u64,
    dump: String,
}

#[derive(Serialize, Deserialize)]
struct KeysFile {
    format: String,
    version: u32,
    #[serde(default)]
    server: String,
    keys: Vec<KeyEntry>,
}

#[derive(Serialize, Deserialize)]
struct ConnectionsFile {
    format: String,
    version: u32,
    connections: Vec<ConnectionConfig>,
}

/// Serializes exported keys. `server` is informational (e.g. `Valkey 8.0.1`).
pub fn encode_keys(server: &str, items: &[DumpedKey]) -> String {
    let file = KeysFile {
        format: KEYS_FORMAT.into(),
        version: 1,
        server: server.into(),
        keys: items
            .iter()
            .map(|i| KeyEntry { key: i.key.clone(), pttl: i.pttl, dump: STANDARD.encode(&i.data) })
            .collect(),
    };
    serde_json::to_string_pretty(&file).unwrap_or_default()
}

/// Parses a keys file written by [`encode_keys`].
pub fn decode_keys(text: &str) -> Result<Vec<DumpedKey>, String> {
    let file: KeysFile = serde_json::from_str(text).map_err(|e| format!("This is not a Medis keys file ({e})."))?;
    if file.format != KEYS_FORMAT {
        return Err("This is not a Medis keys file.".into());
    }
    file.keys
        .into_iter()
        .map(|k| {
            let data = STANDARD.decode(&k.dump).map_err(|_| format!("The entry for \"{}\" is damaged.", k.key))?;
            Ok(DumpedKey { key: k.key, pttl: k.pttl, data })
        })
        .collect()
}

/// Serializes connection profiles. Passwords and key material are included as stored.
pub fn encode_connections(list: &[ConnectionConfig]) -> String {
    let file = ConnectionsFile { format: CONNECTIONS_FORMAT.into(), version: 1, connections: list.to_vec() };
    serde_json::to_string_pretty(&file).unwrap_or_default()
}

/// Parses a connections file, or a bare array of connections.
pub fn decode_connections(text: &str) -> Result<Vec<ConnectionConfig>, String> {
    if let Ok(file) = serde_json::from_str::<ConnectionsFile>(text) {
        if file.format != CONNECTIONS_FORMAT {
            return Err("This is not a Medis connections file.".into());
        }
        return Ok(file.connections);
    }
    serde_json::from_str::<Vec<ConnectionConfig>>(text).map_err(|_| "This is not a Medis connections file.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        let items = vec![
            DumpedKey { key: "a".into(), pttl: 0, data: vec![0, 1, 2, 255] },
            DumpedKey { key: "user:1".into(), pttl: 5000, data: b"xyz".to_vec() },
        ];
        let text = encode_keys("Redis 7.2.4", &items);
        assert!(text.contains("\"medis-keys\""));
        assert_eq!(decode_keys(&text).unwrap(), items);
        assert!(decode_keys("[]").is_err());
        assert!(decode_keys("{\"format\":\"other\",\"version\":1,\"keys\":[]}").is_err());
    }

    #[test]
    fn connections_round_trip() {
        let mut c = ConnectionConfig::new_favorite();
        c.name = "prod".into();
        c.read_only = true;
        c.color = "red".into();
        c.sentinel.enabled = true;
        c.sentinel.master_name = "mymaster".into();
        let text = encode_connections(std::slice::from_ref(&c));
        assert_eq!(decode_connections(&text).unwrap(), vec![c.clone()]);
        // The app's own favorites.json is a bare array.
        let bare = serde_json::to_string(&vec![c.clone()]).unwrap();
        assert_eq!(decode_connections(&bare).unwrap(), vec![c]);
        assert!(decode_connections("{}").is_err());
    }
}

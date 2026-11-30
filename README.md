# Medis (Rust)

A fast, native Redis and Valkey GUI for macOS, Windows and Linux. A Rust port of
[Medis](https://github.com/luin/medis), built with [egui](https://github.com/emilk/egui).

![Connect screen](docs/images/connect-light.png)
![Browsing keys in the dark theme](docs/images/browse-dark.png)
![Tree view](docs/images/tree-view.png)
![A stream](docs/images/stream-view.png)

## Download

Grab the latest build from [Releases](https://github.com/hf16136/medis-rs/releases/latest):

| Platform | File |
|---|---|
| Windows (64-bit) | `Medis-<version>-windows-x86_64.zip`: unzip and run `medis.exe` |
| macOS, Apple Silicon (M1 and later) | `Medis-<version>-macos-arm64.dmg` |
| macOS, Intel | `Medis-<version>-macos-x86_64.dmg` |
| Linux (x86_64) | `Medis-<version>-linux-x86_64.tar.gz`: extract and run `./medis` |

The macOS builds are not notarized yet. The first time, right-click **Medis.app** and choose
**Open**, or run:

```sh
xattr -dr com.apple.quarantine /Applications/Medis.app
```

## Features

Works with **Redis** and **Valkey**.

- **Connections**: host/port, username + password (ACL), SSL/TLS (custom CA, client
  certificates, skip verification), SSH tunnels (password or private key), Redis Cluster and
  **Sentinel**.
- **Favorites** to save connections, with **color tags** and a **read-only mode** that refuses
  every command that changes data. Import and export connections as a JSON file.
- **Key browser** with pattern filtering, saved patterns, database switching and type badges.
  Switch between a flat list and a **tree view** that groups keys by `:`.
- **Multi-select** (Ctrl/Cmd-click, Shift-click, Ctrl/Cmd+A) to delete or export many keys at
  once, or a whole tree folder.
- **Editors** for strings, hashes, lists, sets, sorted sets, **streams** and RedisJSON documents.
- **Time series** shown as a chart (long series are averaged on the server, never fetched whole),
  and info pages for **Bloom filters, cuckoo filters, top-k, count-min sketches and t-digests**
  with a box to check an item.
- **Search** tab: browse search indexes (Redis Query Engine, valkey-search), see their fields, and
  run queries.
- **Value formats**: raw text, JSON, MessagePack, hex, Base64, and gzip / zlib-compressed values
  shown decompressed.
- **Key operations**: add, rename, duplicate, delete, set expiration, and expiration of single
  hash fields (Redis 7.4+ / Valkey 9+).
- **Import / export keys** as a JSON file (exact copies, TTL included).
- **Terminal** tab for running commands, a **Pub/Sub** tab to watch and publish messages, an
  **Analysis** tab with the slow log and memory use by key prefix, and a **Config** tab for
  server settings.
- Built for large databases: the key list only draws what is visible and handles hundreds of
  thousands of keys, and bulk delete, export and memory analysis send commands in batches.
- Several connections at once, in tabs or windows.
- Light and dark themes: use the sun/moon button, or **View → Appearance** to follow the system.

## Build from source

Requires Rust 1.95 or newer.

```sh
cargo run --release -p medis-app
```

On Linux you may need the windowing development packages first (Debian/Ubuntu):

```sh
sudo apt install libxkbcommon-dev libwayland-dev libgl1-mesa-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev
```

To make a macOS `.app` and `.dmg`, see [packaging/README.md](packaging/README.md).

### Tests

```sh
cargo test --workspace
```

The integration and GUI tests that need a server run only when `MEDIS_TEST_REDIS` is set. Fill
the server with the sample keys first (use a throwaway server, not one you care about):

```sh
./scripts/seed-test-data.sh 6379            # or: ./scripts/seed-test-data.sh 6379 valkey-cli
MEDIS_TEST_REDIS=redis://127.0.0.1:6379 cargo test --workspace
```

## Project layout

| Path | What's there |
|---|---|
| `crates/medis-core` | Connections, SSH tunnels, scanning and Redis operations. No UI code. |
| `crates/medis-app` | The egui desktop app (`medis` binary). |
| `docs/` | Behaviour specs and design notes for the port. |
| `packaging/`, `scripts/` | macOS packaging. |

## Releasing

Push a version tag. GitHub Actions builds all four packages and publishes the release:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

Bump `version` in the root `Cargo.toml` first so the file names match the tag.

## License

MIT

//! Key browser (left panel): pattern input, key list, "Scan more" row, and the `Keys: N` / `DB:` footer of the panel (SPEC-1 4.1-4.2, SPEC-2 4.3-4.11).
//!
//! Owns `inst.selected_key` and `inst.db`. Requests: `Op::Scan`, `Op::SelectDb` and the key ops. The
//! first scan starts lazily the first time `show` runs (state is reset on every connect). The
//! `Keys: N` / `DB:` bar and the `INFO` polling live in `footer.rs` and are drawn from here.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use egui::text::{CCursorRange, LayoutJob};
use egui::{
    Align, CursorIcon, EventFilter, FontId, Id, Key, Layout, Margin, Modifiers, Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, UiBuilder, Vec2,
};
use medis_core::ops::{DumpedKey, KeyKind};
use medis_core::transfer;
use medis_core::worker::{Op, Reply};
use medis_core::{CoreError, Evt, KeyItem, ReqId, ScanCursor};

use crate::instance::{Cx, Instance, Module};
use crate::ui::footer;
use crate::ui::modal::{Field, ModalSpec};
use crate::ui::patterns;
use crate::ui::theme::{badge_color, badge_label};
use crate::ui::widgets;

const ROW_H: f32 = 24.0;
const TYPE_COL: f32 = 40.0;
const DEBOUNCE: f64 = 0.2;

/// What a request we sent is for, so the reply can be handled.
enum Pending {
    SelectDb,
    Add(String),
    RenameExists { old: String, new: String },
    Rename { old: String, new: String },
    Delete,
    Pttl(String),
    Expire,
    Duplicate(String),
    DeleteMany,
    Export,
    Import,
}

/// Indent of one tree level.
const INDENT: f32 = 14.0;
/// Folder separator of the tree view.
const SEP: char = ':';

/// One visible row of the list.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// A group of keys. Boxed so a row stays small: a list of a million keys is a million rows.
    Folder(Box<FolderRow>),
    /// `items[idx]`; the label starts at byte `label` of the key.
    Key { idx: usize, depth: u16, label: usize },
}

/// A folder of the tree: the keys sharing `path` (which ends with the separator).
#[derive(Clone, Debug, PartialEq)]
struct FolderRow {
    path: String,
    name: String,
    depth: u16,
    count: usize,
    open: bool,
}

/// Builds the visible rows. Flat: one row per key, in scan order. Tree: keys sorted by name and
/// grouped by `:`-separated prefix; a prefix becomes a folder only when at least two keys share
/// it, folders come before the keys of the same level, and closed folders hide their children.
fn build_rows(items: &[KeyItem], tree: bool, open: &HashSet<String>) -> Vec<Row> {
    if !tree {
        return (0..items.len()).map(|idx| Row::Key { idx, depth: 0, label: 0 }).collect();
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|a, b| items[*a].key.cmp(&items[*b].key));
    let mut out = Vec::with_capacity(items.len());
    group(items, &order, 0, 0, open, &mut out);
    out
}

/// Orders text the way people read it: digit runs compare as numbers, so `key:2` sorts before
/// `key:10`. Allocation-free: sorting a large tree calls this millions of times.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let run = |s: &[u8], from: usize| (from..s.len()).find(|k| !s[*k].is_ascii_digit()).unwrap_or(s.len());
            let (ie, je) = (run(a, i), run(b, j));
            // Compare without leading zeros: the longer number is bigger, equal lengths compare
            // digit by digit.
            let strip = |s: &[u8], from: usize, to: usize| (from..to).find(|k| s[*k] != b'0').unwrap_or(to);
            let (x, y) = (&a[strip(a, i, ie)..ie], &b[strip(b, j, je)..je]);
            let ord = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if ord != Ordering::Equal {
                return ord;
            }
            (i, j) = (ie, je);
        } else {
            if a[i] != b[j] {
                return a[i].cmp(&b[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then_with(|| a.cmp(b))
}

/// Emits the rows of one tree level. `order` holds the item indexes of this level sorted by key,
/// so the keys sharing a prefix are next to each other.
fn group(items: &[KeyItem], order: &[usize], prefix: usize, depth: u16, open: &HashSet<String>, out: &mut Vec<Row>) {
    let mut leaves: Vec<usize> = Vec::new();
    // (start, end) ranges of `order`, with the byte where the folder's path ends.
    let mut folders: Vec<(usize, usize, usize)> = Vec::new();
    let mut i = 0;
    while i < order.len() {
        let key = &items[order[i]].key;
        let seg_end = key[prefix..].find(SEP).map(|p| prefix + p + SEP.len_utf8());
        let Some(end) = seg_end else {
            leaves.push(order[i]);
            i += 1;
            continue;
        };
        let path = &key[..end];
        let mut j = i + 1;
        while j < order.len() && items[order[j]].key.starts_with(path) {
            j += 1;
        }
        if j - i < 2 {
            leaves.push(order[i]);
        } else {
            folders.push((i, j, end));
        }
        i = j;
    }
    let name_of = |f: &(usize, usize, usize)| &items[order[f.0]].key[prefix..f.2 - SEP.len_utf8()];
    folders.sort_by(|a, b| natural_cmp(name_of(a), name_of(b)));
    for f in &folders {
        let path = &items[order[f.0]].key[..f.2];
        let is_open = open.contains(path);
        out.push(Row::Folder(Box::new(FolderRow {
            path: path.to_string(),
            name: name_of(f).to_string(),
            depth,
            count: f.1 - f.0,
            open: is_open,
        })));
        if is_open {
            group(items, &order[f.0..f.1], f.2, depth + 1, open, out);
        }
    }
    leaves.sort_by(|a, b| natural_cmp(&items[*a].key[prefix..], &items[*b].key[prefix..]));
    out.extend(leaves.into_iter().map(|idx| Row::Key { idx, depth, label: prefix }));
}

/// An inline rename in progress.
struct Rename {
    idx: usize,
    text: String,
    started: bool,
    scroll_y: f32,
}

/// State of this module, stored in `Instance::keys`. Reset (`Default`) on every connect.
#[derive(Default)]
pub struct KeysState {
    started: bool,
    /// The text of the pattern input.
    pattern: String,
    /// The pattern of the scan that filled the list (used by "Scan more").
    applied: String,
    items: Vec<KeyItem>,
    cursor: ScanCursor,
    scanning: bool,
    scan_id: Option<ReqId>,
    /// When a (debounced) refresh is due.
    scan_at: Option<f64>,
    auto_selected: bool,
    selected: Option<usize>,
    /// A key to select again on the next frame (forces the content pane to reload it).
    reselect: Option<String>,
    pending: HashMap<ReqId, Pending>,
    rename: Option<Rename>,
    scroll_y: f32,
    view_h: f32,
    scroll_set: Option<f32>,
    /// Tree view on (loaded from the settings the first time the list shows).
    tree: bool,
    /// Open folders of the tree, by path.
    open: HashSet<String>,
    /// The visible rows, rebuilt when `rows_sig` no longer matches.
    rows: Vec<Row>,
    rows_sig: Option<(u64, usize, bool)>,
    /// When `rows` was last rebuilt in full.
    rows_built: Option<std::time::Instant>,
    /// Bumped whenever `items` or `open` change.
    rev: u64,
    /// Every selected key (the primary one, `selected`, included).
    multi: HashSet<String>,
    /// Row a Shift-click extends from.
    anchor: Option<usize>,
}

/// How many keys the list holds.
pub fn loaded_count(inst: &Instance) -> usize {
    inst.keys.items.len()
}

/// Names of the keys loaded in the list (for the memory analysis).
pub fn loaded_keys(inst: &Instance) -> Vec<String> {
    inst.keys.items.iter().map(|i| i.key.clone()).collect()
}

/// While a scan streams keys in, the tree is re-sorted at most this often.
const TREE_REBUILD_EVERY: f64 = 0.25;

/// Makes `st.rows` match the items / tree mode / open folders.
///
/// Cost matters here: a scan appends thousands of keys per batch, many times a second.
/// * Flat list: appended keys only extend `rows` (no rebuild).
/// * Tree: a rebuild sorts every key, so while keys are still arriving it runs at most every
///   [`TREE_REBUILD_EVERY`] seconds; anything else (opening a folder, deleting) rebuilds at once.
fn ensure_rows(st: &mut KeysState) {
    let sig = (st.rev, st.items.len(), st.tree);
    if st.rows_sig == Some(sig) {
        return;
    }
    let appended_only = st.rows_sig.is_some_and(|(rev, len, tree)| rev == st.rev && tree == st.tree && len <= st.items.len());
    if appended_only && !st.tree {
        let from = st.rows.len();
        st.rows.extend((from..st.items.len()).map(|idx| Row::Key { idx, depth: 0, label: 0 }));
        st.rows_sig = Some(sig);
        return;
    }
    if appended_only && st.tree && st.scanning && st.rows_built.is_some_and(|t| t.elapsed().as_secs_f64() < TREE_REBUILD_EVERY) {
        return;
    }
    st.rows = build_rows(&st.items, st.tree, &st.open);
    st.rows_sig = Some(sig);
    st.rows_built = Some(std::time::Instant::now());
}

fn row_of(st: &KeysState, idx: usize) -> Option<usize> {
    st.rows.iter().position(|r| matches!(r, Row::Key { idx: i, .. } if *i == idx))
}

/// The selected keys, in list order.
fn selected_keys(st: &KeysState) -> Vec<String> {
    st.items.iter().filter(|i| st.multi.contains(&i.key)).map(|i| i.key.clone()).collect()
}

fn list_id(inst_id: u64) -> Id {
    Id::unique(("keys-list", inst_id))
}

fn send(inst: &mut Instance, op: Op, pending: Pending) {
    let id = inst.send(Module::Keys, op);
    inst.keys.pending.insert(id, pending);
}

// ---- scanning ---------------------------------------------------------------------------------

/// Clears the list and starts a fresh scan with the current pattern.
fn refresh(inst: &mut Instance) {
    let pattern = inst.keys.pattern.clone();
    let st = &mut inst.keys;
    st.items.clear();
    st.rev += 1;
    st.multi.clear();
    st.anchor = None;
    st.cursor = ScanCursor::default();
    st.selected = None;
    st.rename = None;
    st.auto_selected = false;
    st.scan_at = None;
    st.scroll_set = Some(0.0);
    st.applied = pattern.clone();
    st.scanning = true;
    inst.selected_key = None;
    let id = inst.send(
        Module::Keys,
        Op::Scan { pattern, first_time: true, have_keys: false, cursor: ScanCursor::default() },
    );
    inst.keys.scan_id = Some(id);
}

fn scan_more(inst: &mut Instance) {
    let st = &mut inst.keys;
    if st.scanning || !st.cursor.has_more() {
        return;
    }
    st.scanning = true;
    let op = Op::Scan { pattern: st.applied.clone(), first_time: false, have_keys: true, cursor: st.cursor.clone() };
    let id = inst.send(Module::Keys, op);
    inst.keys.scan_id = Some(id);
}

/// Empties the list without scanning (the db changed).
fn clear_list(inst: &mut Instance) {
    let st = &mut inst.keys;
    st.items.clear();
    st.rev += 1;
    st.multi.clear();
    st.anchor = None;
    st.cursor = ScanCursor::default();
    st.selected = None;
    st.rename = None;
    st.scanning = false;
    st.scan_id = None;
    st.pattern.clear();
    st.applied.clear();
    st.scan_at = Some(0.0);
    inst.selected_key = None;
}

/// `true` while a `SELECT` we sent has not been answered yet.
pub fn db_switch_pending(inst: &Instance) -> bool {
    inst.keys.pending.values().any(|p| matches!(p, Pending::SelectDb))
}

/// Switches to database `n`: `SELECT n`, empties the pattern and refreshes. Called by the footer.
pub fn change_db(inst: &mut Instance, n: u32) {
    if inst.db == n {
        return;
    }
    inst.db = n;
    clear_list(inst);
    send(inst, Op::SelectDb(n), Pending::SelectDb);
}

/// The list should show a key that was just created: put its name in the pattern and refresh.
fn on_create(inst: &mut Instance, key: String) {
    inst.keys.pattern = key;
    inst.keys.scan_at = Some(0.0);
    inst.content_version += 1;
}

// ---- selection --------------------------------------------------------------------------------

/// Selects exactly one key.
fn select(inst: &mut Instance, idx: usize) {
    inst.keys.multi.clear();
    set_primary(inst, idx);
    inst.keys.anchor = inst.keys.selected.and_then(|i| row_of(&inst.keys, i));
}

/// Makes `items[idx]` the primary selection (the key the content pane shows) and adds it to the
/// selected set.
fn set_primary(inst: &mut Instance, idx: usize) {
    let key = inst.keys.items.get(idx).map(|i| i.key.clone());
    match key {
        Some(k) => {
            inst.keys.selected = Some(idx);
            inst.keys.multi.insert(k.clone());
            inst.selected_key = Some(k);
            ensure_rows(&mut inst.keys);
            ensure_visible(&mut inst.keys, idx);
        }
        None => {
            inst.keys.selected = None;
            inst.selected_key = None;
        }
    }
}

/// Ctrl/Cmd-click: adds the key to the selection, or takes it out.
fn toggle_select(inst: &mut Instance, idx: usize) {
    let Some(key) = inst.keys.items.get(idx).map(|i| i.key.clone()) else { return };
    if inst.keys.multi.contains(&key) && inst.keys.multi.len() > 1 {
        inst.keys.multi.remove(&key);
        if inst.keys.selected == Some(idx) {
            let next = inst.keys.items.iter().position(|i| inst.keys.multi.contains(&i.key));
            if let Some(n) = next {
                set_primary(inst, n);
            }
        }
    } else {
        set_primary(inst, idx);
    }
    inst.keys.anchor = row_of(&inst.keys, idx);
}

/// Shift-click: selects every key between the anchor row and `row`.
fn range_select(inst: &mut Instance, row: usize, idx: usize) {
    let from = inst.keys.anchor.unwrap_or(row).min(inst.keys.rows.len().saturating_sub(1));
    let (a, b) = (from.min(row), from.max(row));
    let keys: Vec<String> = inst.keys.rows[a..=b.min(inst.keys.rows.len() - 1)]
        .iter()
        .filter_map(|r| match r {
            Row::Key { idx, .. } => inst.keys.items.get(*idx).map(|i| i.key.clone()),
            Row::Folder(_) => None,
        })
        .collect();
    inst.keys.multi = keys.into_iter().collect();
    set_primary(inst, idx);
}

fn select_all(inst: &mut Instance) {
    inst.keys.multi = inst.keys.items.iter().map(|i| i.key.clone()).collect();
    if inst.keys.selected.is_none() && !inst.keys.items.is_empty() {
        set_primary(inst, 0);
    }
}

fn ensure_visible(st: &mut KeysState, idx: usize) {
    let Some(row) = row_of(st, idx) else { return };
    let top = row as f32 * ROW_H;
    let bottom = top + ROW_H;
    if top < st.scroll_y {
        st.scroll_set = Some(top);
    } else if st.view_h > 0.0 && bottom > st.scroll_y + st.view_h {
        st.scroll_set = Some(bottom - st.view_h);
    }
}

fn position(inst: &Instance, key: &str) -> Option<usize> {
    inst.keys.items.iter().position(|i| i.key == key)
}

// ---- key flows --------------------------------------------------------------------------------

fn add_flow(cx: &mut Cx) {
    let spec = ModalSpec::form(
        "",
        "Create Key",
        "",
        vec![Field::text("Key Name:"), Field::choice("Type:", &["string", "hash", "list", "set", "zset"])],
    );
    cx.modal(spec, |inst, _cx, out| {
        if !out.is_ok() {
            return;
        }
        let key = out.text(0);
        let kind = match out.text(1).as_str() {
            "hash" => KeyKind::Hash,
            "list" => KeyKind::List,
            "set" => KeyKind::Set,
            "zset" => KeyKind::ZSet,
            _ => KeyKind::String,
        };
        send(inst, Op::AddKey { key: key.clone(), kind }, Pending::Add(key));
    });
}

fn delete_flow(cx: &mut Cx, key: String) {
    let spec = ModalSpec::confirm(
        "Delete selected key?",
        "Delete",
        "Are you sure you want to delete the selected key? This action cannot be undone.",
    );
    cx.modal(spec, move |inst, _cx, out| {
        if !out.is_ok() {
            return;
        }
        if let Some(idx) = position(inst, &key) {
            inst.keys.items.remove(idx);
            inst.keys.rev += 1;
            ensure_rows(&mut inst.keys);
            let len_after = inst.keys.items.len() as isize;
            let next = if idx as isize >= len_after - 1 { idx as isize - 1 } else { idx as isize };
            if next < 0 {
                inst.keys.selected = None;
                inst.selected_key = None;
            } else {
                select(inst, next as usize);
            }
        }
        send(inst, Op::Delete(key.clone()), Pending::Delete);
    });
}

/// Deletes several keys after one confirm. `what` describes them in the dialog.
fn delete_many_flow(cx: &mut Cx, keys: Vec<String>, what: String) {
    if keys.is_empty() {
        return;
    }
    let spec = ModalSpec::confirm(
        &format!("Delete {} keys?", keys.len()),
        "Delete",
        format!("Are you sure you want to delete {what}? This action cannot be undone."),
    );
    cx.modal(spec, move |inst, _cx, out| {
        if !out.is_ok() {
            return;
        }
        let gone: HashSet<&String> = keys.iter().collect();
        inst.keys.items.retain(|i| !gone.contains(&i.key));
        inst.keys.rev += 1;
        inst.keys.multi.clear();
        inst.keys.anchor = None;
        inst.keys.selected = None;
        inst.selected_key = None;
        send(inst, Op::DeleteMany(keys.clone()), Pending::DeleteMany);
    });
}

/// Keys loaded under a tree folder.
fn keys_under(inst: &Instance, path: &str) -> Vec<String> {
    inst.keys.items.iter().filter(|i| i.key.starts_with(path)).map(|i| i.key.clone()).collect()
}

fn export_flow(inst: &mut Instance, cx: &mut Cx, keys: Vec<String>) {
    if keys.is_empty() {
        cx.alert("Select the keys to export first.");
        return;
    }
    send(inst, Op::DumpKeys(keys), Pending::Export);
}

fn server_label(inst: &Instance) -> String {
    inst.info.as_deref().map(|i| format!("{} {}", i.server, i.version)).unwrap_or_default()
}

fn save_export(inst: &Instance, cx: &mut Cx, items: &[DumpedKey]) {
    if items.is_empty() {
        cx.alert("None of the selected keys exist any more.");
        return;
    }
    let Some(path) = crate::ui::dialogs::save_json("Export Keys", "medis-keys.json") else {
        return;
    };
    match std::fs::write(&path, transfer::encode_keys(&server_label(inst), items)) {
        Ok(()) => cx.alert(format!("Exported {} keys to {}", items.len(), path.display())),
        Err(e) => cx.alert(format!("Could not write {}: {e}", path.display())),
    }
}

fn import_flow(cx: &mut Cx) {
    let Some(path) = crate::ui::dialogs::open_json("Import Keys") else {
        return;
    };
    let items = match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| transfer::decode_keys(&t)) {
        Ok(items) => items,
        Err(e) => {
            cx.alert(format!("Could not import {}: {e}", path.display()));
            return;
        }
    };
    let spec = ModalSpec::form(
        "",
        "Import",
        &format!("Import {} keys into this database?", items.len()),
        vec![Field::flag("Replace existing keys:", false)],
    );
    cx.modal(spec, move |inst, _cx, out| {
        if out.is_ok() {
            send(inst, Op::RestoreKeys { items: items.clone(), replace: out.flag(0) }, Pending::Import);
        }
    });
}

fn duplicate_flow(cx: &mut Cx, key: String) {
    let spec = ModalSpec::form("", "Duplicate Key", "", vec![Field::text("Target Key:"), Field::flag("Keep TTL:", false)]);
    cx.modal(spec, move |inst, _cx, out| {
        if !out.is_ok() {
            return;
        }
        let target = out.text(0);
        let op = Op::Duplicate { source: key.clone(), target: target.clone(), keep_ttl: out.flag(1) };
        send(inst, op, Pending::Duplicate(target));
    });
}

fn start_rename(inst: &mut Instance, idx: usize) {
    if idx >= inst.keys.items.len() {
        return;
    }
    select(inst, idx);
    let st = &mut inst.keys;
    st.rename = Some(Rename { idx, text: st.items[idx].key.clone(), started: false, scroll_y: st.scroll_y });
}

fn commit_rename(inst: &mut Instance, idx: usize, new: String) {
    let Some(old) = inst.keys.items.get(idx).map(|i| i.key.clone()) else { return };
    if new.is_empty() || new == old {
        return;
    }
    send(inst, Op::Exists(new.clone()), Pending::RenameExists { old, new });
}

fn do_rename(inst: &mut Instance, old: String, new: String) {
    send(inst, Op::Rename { old: old.clone(), new: new.clone() }, Pending::Rename { old, new });
}

/// Selects the same key again on the next frame so the content pane loads it from scratch.
fn reload_selected(inst: &mut Instance, cx: &Cx) {
    if let Some(k) = inst.selected_key.take() {
        inst.keys.reselect = Some(k);
        cx.ctx.request_repaint();
    }
}

fn on_reply(inst: &mut Instance, cx: &mut Cx, pending: Pending, result: &Result<Reply, CoreError>) {
    let reply = match result {
        Ok(r) => r,
        Err(e) => {
            cx.alert(e.message.clone());
            return;
        }
    };
    match pending {
        Pending::SelectDb => {}
        Pending::Add(key) | Pending::Duplicate(key) => on_create(inst, key),
        Pending::RenameExists { old, new } => {
            if matches!(reply, Reply::Bool(true)) {
                let spec = ModalSpec::confirm(
                    "Overwrite the key?",
                    "Overwrite",
                    format!("Key \"{new}\" already exists. Are you sure you want to overwrite this key?"),
                );
                cx.modal(spec, move |inst, _cx, out| {
                    if out.is_ok() {
                        do_rename(inst, old, new);
                    }
                });
            } else {
                do_rename(inst, old, new);
            }
        }
        Pending::Rename { old, new } => {
            inst.keys.rev += 1;
            if let Some(mut idx) = position(inst, &old) {
                inst.keys.items[idx].key = new.clone();
                let dup = inst.keys.items.iter().enumerate().position(|(j, k)| j != idx && k.key == new);
                if let Some(j) = dup {
                    inst.keys.items.remove(j);
                    if j < idx {
                        idx -= 1;
                    }
                }
                select(inst, idx);
            }
            inst.selected_key = Some(new);
            inst.content_version += 1;
        }
        Pending::Delete | Pending::Expire | Pending::DeleteMany => inst.content_version += 1,
        Pending::Export => {
            if let Reply::Dump(items) = reply {
                save_export(inst, cx, items);
            }
        }
        Pending::Import => {
            if let Reply::Restored { ok, failed } = reply {
                let mut msg = format!("Imported {ok} keys.");
                if let Some((key, err)) = failed.first() {
                    msg.push_str(&format!(" {} could not be imported (\"{key}\": {err}).", failed.len()));
                }
                cx.alert(msg);
                refresh(inst);
            }
        }
        Pending::Pttl(key) => {
            let current = if let Reply::Int(n) = reply { *n } else { -1 };
            let spec = ModalSpec::form("", "Set Expiration", "", vec![Field::number("PTTL (ms):", Some(current as f64))]);
            cx.modal(spec, move |inst, _cx, out| {
                if out.is_ok() {
                    let pttl_ms = out.number(0) as i64;
                    send(inst, Op::SetExpire { key, pttl_ms }, Pending::Expire);
                }
            });
        }
    }
}

/// Receives worker events. Called for replies to requests this module sent (`Module::Keys`),
/// for every `ScanBatch` of its scans, and for every unsolicited event.
pub fn handle_evt(inst: &mut Instance, cx: &mut Cx, evt: &Evt) {
    match evt {
        Evt::ScanBatch { id, keys, cursor } if inst.keys.scan_id == Some(*id) => {
            let st = &mut inst.keys;
            // Appending does not bump `rev`: `ensure_rows` sees a longer list and extends.
            st.items.extend(keys.iter().cloned());
            st.cursor = cursor.clone();
            if !st.auto_selected && inst.selected_key.is_none() && !inst.keys.items.is_empty() {
                inst.keys.auto_selected = true;
                select(inst, 0);
            }
        }
        Evt::ScanDone { id, result } if inst.keys.scan_id == Some(*id) => {
            inst.keys.scanning = false;
            match result {
                Ok(cursor) => inst.keys.cursor = cursor.clone(),
                Err(e) => cx.alert(e.message.clone()),
            }
        }
        // A `SELECT` typed in the terminal: the app already updated `inst.db`.
        Evt::DbSelected(_) => clear_list(inst),
        Evt::Reply { id, result } => {
            if let Some(p) = inst.keys.pending.remove(id) {
                on_reply(inst, cx, p, result);
            }
        }
        _ => {}
    }
}

// ---- drawing ----------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum MenuAct {
    Copy,
    Reload,
    Expire,
    Rename,
    Duplicate,
    Export,
    Delete,
}

#[derive(Clone)]
enum FolderAct {
    Toggle,
    SelectAll,
    Delete,
    Export,
    CopyPrefix,
}

#[derive(Default)]
struct Events {
    /// Row and modifiers of a click on a key row.
    click_row: Option<(usize, Modifiers)>,
    folder: Option<(String, FolderAct)>,
    delete_selected: bool,
    export_selected: bool,
    click: Option<usize>,
    dbl: Option<usize>,
    secondary: Option<usize>,
    menu: Option<(usize, MenuAct)>,
    more: bool,
    /// `Some(None)` = the rename was cancelled, `Some(Some(..))` = commit.
    rename_end: Option<Option<(usize, String)>>,
}

/// Draws the module into `ui` (the region the app shell gave it).
pub fn show(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let ctx = cx.ctx.clone();
    let now = ctx.input(|i| i.time);

    if !inst.keys.started {
        inst.keys.started = true;
        inst.keys.tree = cx.storage.load_settings().tree_view;
        refresh(inst);
    }
    ensure_rows(&mut inst.keys);
    if let Some(k) = inst.keys.reselect.take() {
        inst.selected_key = Some(k);
    }
    run_debounce(inst, &ctx, now);
    keyboard(inst, cx);

    ui.spacing_mut().item_spacing = Vec2::ZERO;
    pattern_bar(ui, inst, cx, now);
    header_bar(ui, inst, cx);

    let width = ui.available_width();
    let list_h = (ui.available_height() - footer::BAR_HEIGHT).max(ROW_H);
    ui.allocate_ui(Vec2::new(width, list_h), |ui| list(ui, inst, cx));

    footer::browser_footer(ui, inst, cx);
}

fn run_debounce(inst: &mut Instance, ctx: &egui::Context, now: f64) {
    let Some(at) = inst.keys.scan_at else { return };
    let at = if at == 0.0 { now + DEBOUNCE } else { at };
    if now >= at {
        refresh(inst);
    } else {
        inst.keys.scan_at = Some(at);
        ctx.request_repaint_after(Duration::from_secs_f64(at - now));
    }
}

fn keyboard(inst: &mut Instance, cx: &mut Cx) {
    if cx.modals.is_open() {
        return;
    }
    let ctx = cx.ctx.clone();
    if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::R)) {
        refresh(inst);
        return;
    }
    if inst.keys.rename.is_some() || !ctx.memory(|m| m.has_focus(list_id(inst.id))) {
        return;
    }
    let copy = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
        || ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::C));
    if copy && let Some(k) = &inst.selected_key {
        ctx.copy_text(k.clone());
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
        select_all(inst);
    }
    let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
    let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
    if up || down {
        // Move over the visible key rows (folders are skipped).
        let st = &inst.keys;
        let key_idx = |r: &Row| if let Row::Key { idx, .. } = r { Some(*idx) } else { None };
        let cur = st.selected.and_then(|i| row_of(st, i));
        let next = match (cur, down) {
            (None, _) => st.rows.iter().find_map(key_idx),
            (Some(r), true) => st.rows[r + 1..].iter().find_map(key_idx).or(st.selected),
            (Some(r), false) => st.rows[..r].iter().rev().find_map(key_idx).or(st.selected),
        };
        if let Some(n) = next {
            select(inst, n);
        }
    }
    let del = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace))
        || ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete));
    if del {
        delete_selection(inst, cx);
    }
}

/// Deletes the selection: the usual single-key confirm, or one confirm for all of them.
fn delete_selection(inst: &mut Instance, cx: &mut Cx) {
    let keys = selected_keys(&inst.keys);
    if keys.len() > 1 {
        let what = format!("the {} selected keys", keys.len());
        delete_many_flow(cx, keys, what);
    } else if let Some(k) = inst.selected_key.clone() {
        delete_flow(cx, k);
    }
}

fn set_tree(inst: &mut Instance, cx: &Cx, on: bool) {
    inst.keys.tree = on;
    inst.keys.anchor = None;
    inst.keys.scroll_set = Some(0.0);
    let mut settings = cx.storage.load_settings();
    settings.tree_view = on;
    let _ = cx.storage.save_settings(&settings);
}

fn pattern_bar(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx, now: f64) {
    let pal = cx.pal;
    let mut picked: Option<String> = None;
    let mut manage = false;
    let mut enter = false;
    let saved = patterns::list(cx, &inst.pattern_key());

    egui::Frame::new().inner_margin(Margin::symmetric(8, 7)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 24.0).max(40.0);
            let te = TextEdit::singleline(&mut inst.keys.pattern)
                .hint_text("Key name or patterns (e.g. user:*)")
                .desired_width(w)
                .margin(Margin::symmetric(6, 3));
            let r = ui.add(te);
            if r.changed() {
                inst.keys.scan_at = Some(now + DEBOUNCE);
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                enter = true;
            }
            let chev = widgets::icon_button(ui, &pal, |p, rect, col| {
                let c = rect.center();
                let s = Stroke::new(1.4, col);
                p.line_segment([Pos2::new(c.x - 4.0, c.y - 1.5), Pos2::new(c.x, c.y + 2.5)], s);
                p.line_segment([Pos2::new(c.x, c.y + 2.5), Pos2::new(c.x + 4.0, c.y - 1.5)], s);
            });
            egui::Popup::menu(&chev).close_behavior(egui::PopupCloseBehavior::CloseOnClick).show(|ui| {
                ui.set_min_width(190.0);
                if saved.is_empty() {
                    ui.add_enabled(false, egui::Label::new("No saved patterns"));
                }
                for p in &saved {
                    if ui.button(&p.name).on_hover_text(&p.value).clicked() {
                        picked = Some(p.value.clone());
                    }
                }
                ui.separator();
                if ui.button("Manage Patterns...").clicked() {
                    manage = true;
                }
            });
        });
    });

    if let Some(v) = picked {
        inst.keys.pattern = v;
        refresh(inst);
    }
    if enter {
        refresh(inst);
    }
    if manage {
        patterns::open(inst, cx);
    }
}

fn header_bar(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, pal.toolbar);
    p.line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, pal.border));
    p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, pal.border));
    p.text(
        Pos2::new(rect.left() + TYPE_COL + 2.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "name",
        FontId::proportional(12.0),
        pal.text_dim,
    );
    let inner = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 8.0, rect.bottom()));
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::right_to_left(Align::Center)));
    child.spacing_mut().item_spacing.x = 4.0;
    if widgets::add_button(&mut child, &pal).on_hover_text("New key").clicked() {
        add_flow(cx);
    }
    if widgets::reload_button(&mut child, &pal).on_hover_text("Reload keys").clicked() {
        refresh(inst);
    }
    if widgets::tree_button(&mut child, &pal, inst.keys.tree).clicked() {
        let on = !inst.keys.tree;
        set_tree(inst, cx, on);
    }
    let more = widgets::more_button(&mut child, &pal);
    let n_sel = inst.keys.multi.len();
    let mut act = None;
    egui::Popup::menu(&more).close_behavior(egui::PopupCloseBehavior::CloseOnClick).show(|ui| {
        ui.set_min_width(210.0);
        if ui.button("Select All Loaded Keys").clicked() {
            act = Some(0);
        }
        if ui.add_enabled(n_sel > 1, egui::Button::new(format!("Delete {n_sel} Selected Keys..."))).clicked() {
            act = Some(1);
        }
        ui.separator();
        if ui.add_enabled(n_sel > 0, egui::Button::new(format!("Export {n_sel} Selected Keys..."))).clicked() {
            act = Some(2);
        }
        if ui.button("Import Keys...").clicked() {
            act = Some(3);
        }
        if inst.keys.tree {
            ui.separator();
            if ui.button("Expand All Folders").clicked() {
                act = Some(4);
            }
            if ui.button("Collapse All Folders").clicked() {
                act = Some(5);
            }
        }
    });
    match act {
        Some(0) => select_all(inst),
        Some(1) => delete_selection(inst, cx),
        Some(2) => {
            let keys = selected_keys(&inst.keys);
            export_flow(inst, cx, keys);
        }
        Some(3) => import_flow(cx),
        Some(4) => {
            let mut open = HashSet::new();
            for item in &inst.keys.items {
                for (i, _) in item.key.match_indices(SEP) {
                    open.insert(item.key[..i + SEP.len_utf8()].to_string());
                }
            }
            inst.keys.open = open;
            inst.keys.rev += 1;
        }
        Some(5) => {
            inst.keys.open.clear();
            inst.keys.rev += 1;
        }
        _ => {}
    }
}

fn list(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    let lid = list_id(inst.id);
    let focused = cx.ctx.memory(|m| m.has_focus(lid));
    ensure_rows(&mut inst.keys);
    let more_row = inst.keys.cursor.has_more() || inst.keys.scanning;
    let n_rows = inst.keys.rows.len();
    let total = n_rows + usize::from(more_row);
    let tree = inst.keys.tree;
    let n_sel = inst.keys.multi.len();
    let mut rename = inst.keys.rename.take();
    let mut ev = Events::default();
    let selected = inst.keys.selected;
    let scanning = inst.keys.scanning;
    let more_text = if scanning {
        format!("Scanning...(cursor {})", inst.keys.cursor.display())
    } else {
        "Scan more".to_string()
    };
    let mono = FontId::monospace(12.0);

    let mut area = ScrollArea::vertical().id_salt(lid).auto_shrink([false, false]);
    let programmatic = inst.keys.scroll_set.take();
    if let Some(y) = programmatic {
        area = area.vertical_scroll_offset(y);
    }
    let items = &inst.keys.items;
    let rows = &inst.keys.rows;
    let multi = &inst.keys.multi;
    let out = area.show_rows(ui, ROW_H, total, |ui, range| {
        for row in range {
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::CLICK);
            if row >= n_rows {
                let col = if scanning { pal.text_faint } else { pal.text_dim };
                if resp.hovered() && !scanning {
                    ui.painter().rect_filled(rect, 0.0, pal.hover);
                }
                ui.painter().text(
                    Pos2::new(rect.left() + 10.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    &more_text,
                    FontId::proportional(12.0),
                    col,
                );
                if !scanning && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    ev.more = true;
                }
                continue;
            }
            let (i, depth, label_from) = match &rows[row] {
                Row::Key { idx, depth, label } => (*idx, *depth, *label),
                Row::Folder(f) => {
                    folder_row(ui, rect, &resp, &pal, &f.path, &f.name, f.depth, f.count, f.open, &mut ev);
                    continue;
                }
            };
            let Some(item) = items.get(i) else { continue };
            let indent = if tree { depth as f32 * INDENT + INDENT } else { 0.0 };
            let is_sel = selected == Some(i) || multi.contains(&item.key);
            // The row is painted by hand, so describe it for screen readers (and the GUI tests).
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, is_sel, &item.key));
            let (bg, fg) = if is_sel && focused {
                (Some(pal.accent), pal.accent_text)
            } else if is_sel {
                (Some(pal.tab_active), pal.text)
            } else if resp.hovered() {
                (Some(pal.hover), pal.text)
            } else {
                (None, pal.text)
            };
            if let Some(bg) = bg {
                ui.painter().rect_filled(rect, 0.0, bg);
            }
            paint_badge(ui, rect.translate(Vec2::new(indent, 0.0)), &item.ktype);

            let name_rect = Rect::from_min_max(
                Pos2::new(rect.left() + indent + TYPE_COL + 2.0, rect.top()),
                Pos2::new(rect.right() - 8.0, rect.bottom()),
            );
            match rename.as_mut().filter(|r| r.idx == i) {
                Some(r) => rename_edit(ui, name_rect, r, &mono, &mut ev, ui.scope_id().with(i)),
                None => {
                    let label = item.key.get(label_from..).unwrap_or(&item.key).to_string();
                    let mut job = LayoutJob::simple_singleline(label, mono.clone(), fg);
                    job.wrap.max_width = name_rect.width();
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                    let galley = ui.painter().layout_job(job);
                    let pos = Pos2::new(name_rect.left(), name_rect.center().y - galley.size().y / 2.0);
                    ui.painter().with_clip_rect(name_rect).galley(pos, galley, fg);
                }
            }

            if resp.clicked() {
                ev.click = Some(i);
                ev.click_row = Some((row, ui.input(|inp| inp.modifiers)));
            }
            if resp.double_clicked() {
                ev.dbl = Some(i);
            }
            if resp.secondary_clicked() {
                ev.secondary = Some(i);
            }
            let in_multi = n_sel > 1 && multi.contains(&item.key);
            resp.context_menu(|ui| {
                ui.set_min_width(180.0);
                if in_multi {
                    if ui.button(format!("Export {n_sel} Keys...")).clicked() {
                        ev.export_selected = true;
                        ui.close();
                    }
                    if ui.button(format!("Delete {n_sel} Keys...")).clicked() {
                        ev.delete_selected = true;
                        ui.close();
                    }
                    return;
                }
                let entries = [
                    ("Copy to Clipboard", MenuAct::Copy),
                    ("Reload", MenuAct::Reload),
                    ("", MenuAct::Copy),
                    ("Set expiration", MenuAct::Expire),
                    ("Rename Key...", MenuAct::Rename),
                    ("Duplicate Key...", MenuAct::Duplicate),
                    ("Export Key...", MenuAct::Export),
                    ("Delete", MenuAct::Delete),
                ];
                for (label, act) in entries {
                    if label.is_empty() {
                        ui.separator();
                    } else if ui.button(label).clicked() {
                        ev.menu = Some((i, act));
                        ui.close();
                    }
                }
            });
        }
    });
    let scroll_y = out.state.clamped_offset().y;
    inst.keys.view_h = out.inner_rect.height();
    inst.keys.rename = rename;

    // Keep the list focusable so the arrow keys and shortcuts work, without stealing arrows from
    // the rest of the window.
    ui.interact(out.inner_rect, lid, Sense::focusable_noninteractive());
    if focused {
        let filter = EventFilter { vertical_arrows: true, ..Default::default() };
        cx.ctx.memory_mut(|m| m.set_focus_lock_filter(lid, filter));
    }
    if total == 0 {
        let c = out.inner_rect.center();
        ui.painter().text(c, egui::Align2::CENTER_CENTER, "No keys found", FontId::proportional(12.0), pal.text_faint);
    }
    // Scrolling by the user cancels a rename; our own scroll-into-view does not.
    if let Some(r) = &mut inst.keys.rename {
        if programmatic.is_some() {
            r.scroll_y = scroll_y;
        } else if (scroll_y - r.scroll_y).abs() > 0.5 {
            inst.keys.rename = None;
        }
    }
    inst.keys.scroll_y = scroll_y;

    apply_events(inst, cx, ev);
}

#[allow(clippy::too_many_arguments)]
fn folder_row(
    ui: &mut egui::Ui,
    rect: Rect,
    resp: &egui::Response,
    pal: &crate::ui::theme::Palette,
    path: &str,
    name: &str,
    depth: u16,
    count: usize,
    open: bool,
    ev: &mut Events,
) {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Folder {path}")));
    if resp.hovered() {
        ui.painter().rect_filled(rect, 0.0, pal.hover);
    }
    let x = rect.left() + depth as f32 * INDENT + 12.0;
    widgets::paint_chevron(ui.painter(), Pos2::new(x, rect.center().y), open, pal.text_dim);
    let count_text = count.to_string();
    let count_w = count_text.len() as f32 * 7.0 + 14.0;
    ui.painter().text(
        Pos2::new(rect.right() - 10.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        count_text,
        FontId::proportional(11.0),
        pal.text_faint,
    );
    let name_rect = Rect::from_min_max(Pos2::new(x + 10.0, rect.top()), Pos2::new(rect.right() - count_w, rect.bottom()));
    let mut job = LayoutJob::simple_singleline(name.to_string(), FontId::monospace(12.0), pal.text);
    job.wrap.max_width = name_rect.width();
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let pos = Pos2::new(name_rect.left(), name_rect.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(name_rect).galley(pos, galley, pal.text);

    if resp.clicked() {
        ev.folder = Some((path.to_string(), FolderAct::Toggle));
    }
    resp.context_menu(|ui| {
        ui.set_min_width(200.0);
        let entries = [
            (format!("Select {count} Keys"), FolderAct::SelectAll),
            ("Copy Prefix".to_string(), FolderAct::CopyPrefix),
            (format!("Export {count} Keys..."), FolderAct::Export),
            (format!("Delete {count} Keys..."), FolderAct::Delete),
        ];
        for (label, act) in entries {
            if ui.button(label).clicked() {
                ev.folder = Some((path.to_string(), act));
                ui.close();
            }
        }
    });
}

fn paint_badge(ui: &egui::Ui, row: Rect, ktype: &str) {
    let rect = Rect::from_center_size(Pos2::new(row.left() + TYPE_COL / 2.0 + 2.0, row.center().y), Vec2::new(32.0, 16.0));
    let p = ui.painter();
    if ktype.is_empty() {
        let col = ui.visuals().widgets.noninteractive.bg_stroke.color;
        p.rect_stroke(rect, 3.0, Stroke::new(1.0, col), StrokeKind::Inside);
    } else {
        p.rect_filled(rect, 3.0, badge_color(ktype));
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            badge_label(ktype).to_uppercase(),
            FontId::proportional(10.0),
            egui::Color32::WHITE,
        );
    }
}

fn rename_edit(ui: &mut egui::Ui, rect: Rect, r: &mut Rename, font: &FontId, ev: &mut Events, id: Id) {
    let ctx = ui.ctx().clone();
    if !r.started {
        let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::select_all_str(&r.text)));
        state.store(&ctx, id);
        ctx.memory_mut(|m| m.request_focus(id));
    }
    let out = ui
        .scope_builder(UiBuilder::new().max_rect(rect.shrink2(Vec2::new(0.0, 2.0))), |ui| {
            TextEdit::singleline(&mut r.text)
                .id(id)
                .font(font.clone())
                .desired_width(rect.width())
                .margin(Margin::symmetric(4, 1))
                .show(ui)
        })
        .inner;
    if r.started && out.response.lost_focus() {
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ev.rename_end = Some(None);
        } else {
            ev.rename_end = Some(Some((r.idx, r.text.clone())));
        }
    }
    r.started = true;
}

fn apply_events(inst: &mut Instance, cx: &mut Cx, ev: Events) {
    let lid = list_id(inst.id);
    if let Some((path, act)) = ev.folder {
        cx.ctx.memory_mut(|m| m.request_focus(lid));
        match act {
            FolderAct::Toggle => {
                if !inst.keys.open.remove(&path) {
                    inst.keys.open.insert(path);
                }
                inst.keys.rev += 1;
                inst.keys.anchor = None;
            }
            FolderAct::SelectAll => {
                let keys = keys_under(inst, &path);
                let first = keys.first().and_then(|k| position(inst, k));
                inst.keys.multi = keys.into_iter().collect();
                if let Some(i) = first {
                    set_primary(inst, i);
                }
            }
            FolderAct::CopyPrefix => cx.ctx.copy_text(path),
            FolderAct::Export => {
                let keys = keys_under(inst, &path);
                export_flow(inst, cx, keys);
            }
            FolderAct::Delete => {
                let keys = keys_under(inst, &path);
                let what = format!("the {} loaded keys under \"{path}\"", keys.len());
                delete_many_flow(cx, keys, what);
            }
        }
        return;
    }
    if ev.delete_selected {
        delete_selection(inst, cx);
        return;
    }
    if ev.export_selected {
        let keys = selected_keys(&inst.keys);
        export_flow(inst, cx, keys);
        return;
    }
    if let Some(i) = ev.secondary {
        cx.ctx.memory_mut(|m| m.request_focus(lid));
        let key = inst.keys.items.get(i).map(|k| k.key.clone());
        // A right-click inside a multi-selection keeps it; anywhere else selects that row.
        if !key.is_some_and(|k| inst.keys.multi.len() > 1 && inst.keys.multi.contains(&k)) && inst.keys.selected != Some(i) {
            select(inst, i);
        }
    } else if let (Some(i), Some((row, mods))) = (ev.click, ev.click_row) {
        cx.ctx.memory_mut(|m| m.request_focus(lid));
        if mods.shift {
            range_select(inst, row, i);
        } else if mods.command {
            toggle_select(inst, i);
        } else if inst.keys.selected != Some(i) || inst.keys.multi.len() > 1 {
            // Choosing another row also ends a rename of the old one.
            select(inst, i);
        } else {
            inst.keys.anchor = Some(row);
        }
    }
    if let Some(end) = ev.rename_end {
        inst.keys.rename = None;
        if let Some((idx, text)) = end {
            commit_rename(inst, idx, text);
        }
        cx.ctx.memory_mut(|m| m.request_focus(lid));
    }
    if let Some(i) = ev.dbl {
        start_rename(inst, i);
    }
    if ev.more {
        scan_more(inst);
    }
    if let Some((i, act)) = ev.menu {
        select(inst, i);
        let Some(key) = inst.keys.items.get(i).map(|k| k.key.clone()) else { return };
        match act {
            MenuAct::Copy => cx.ctx.copy_text(key),
            MenuAct::Reload => reload_selected(inst, cx),
            MenuAct::Expire => send(inst, Op::Pttl(key.clone()), Pending::Pttl(key)),
            MenuAct::Rename => start_rename(inst, i),
            MenuAct::Duplicate => duplicate_flow(cx, key),
            MenuAct::Export => export_flow(inst, cx, vec![key]),
            MenuAct::Delete => delete_flow(cx, key),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(keys: &[&str]) -> Vec<KeyItem> {
        keys.iter().map(|k| KeyItem { key: k.to_string(), ktype: "string".into() }).collect()
    }

    fn describe(rows: &[Row], items: &[KeyItem]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Folder(f) => format!("{}[{}] {}{}", "  ".repeat(f.depth as usize), f.name, f.count, if f.open { " open" } else { "" }),
                Row::Key { idx, depth, label } => format!("{}{}", "  ".repeat(*depth as usize), &items[*idx].key[*label..]),
            })
            .collect()
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["key:10", "key:2", "key:1", "a", "key:02", "b10", "b9"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a", "b9", "b10", "key:1", "key:02", "key:2", "key:10"]);
    }

    #[test]
    fn flat_rows_keep_scan_order() {
        let it = items(&["b", "a:1", "a:2"]);
        assert_eq!(describe(&build_rows(&it, false, &HashSet::new()), &it), ["b", "a:1", "a:2"]);
    }

    #[test]
    fn tree_rows() {
        let it = items(&["user:10", "plain", "user:2", "session:only", "user:1", "user:meta:a", "user:meta:b", "a.b"]);
        let mut open = HashSet::new();
        // Closed: one folder for the three-or-more `user:` keys; a prefix with a single key stays
        // a plain row; folders come first.
        assert_eq!(describe(&build_rows(&it, true, &open), &it), ["[user] 5", "a.b", "plain", "session:only"]);
        open.insert("user:".to_string());
        assert_eq!(
            describe(&build_rows(&it, true, &open), &it),
            ["[user] 5 open", "  [meta] 2", "  1", "  2", "  10", "a.b", "plain", "session:only"]
        );
        open.insert("user:meta:".to_string());
        let rows = build_rows(&it, true, &open);
        assert_eq!(describe(&rows, &it)[1..4], ["  [meta] 2 open", "    a", "    b"]);
        // Every key is reachable exactly once when everything is open.
        let keys = rows.iter().filter(|r| matches!(r, Row::Key { .. })).count();
        assert_eq!(keys, it.len());
    }

    /// Prints how long the row building takes on a big key list. Not a pass/fail test:
    /// `cargo test --release -p medis-app perf_ -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn perf_rows_on_a_large_key_list() {
        let n = 300_000;
        let it: Vec<KeyItem> = (0..n)
            .map(|i| KeyItem { key: format!("app{}:user:{}:field{}", i % 7, i / 30, i % 30), ktype: "string".into() })
            .collect();
        let time = |what: &str, f: &mut dyn FnMut() -> usize| {
            let t = std::time::Instant::now();
            let rows = f();
            eprintln!("{what:<44} {:>8.1} ms  ({rows} rows)", t.elapsed().as_secs_f64() * 1e3);
        };
        let none = HashSet::new();
        time("flat, full build", &mut || build_rows(&it, false, &none).len());
        time("tree, all folders closed", &mut || build_rows(&it, true, &none).len());
        let mut open = HashSet::new();
        for item in &it {
            for (i, _) in item.key.match_indices(SEP) {
                open.insert(item.key[..i + 1].to_string());
            }
        }
        time("tree, every folder open", &mut || build_rows(&it, true, &open).len());

        // What a scan batch costs: the flat list only extends.
        let mut st = KeysState { items: it[..n - 2000].to_vec(), ..Default::default() };
        ensure_rows(&mut st);
        eprintln!("size of one row: {} bytes", std::mem::size_of::<Row>());
        // The first append may grow the buffer once; later ones are the steady state.
        for part in it[n - 2000..].chunks(1000) {
            st.items.extend_from_slice(part);
            time("flat, scan batch of 1000 more keys", &mut || {
                ensure_rows(&mut st);
                st.rows.len()
            });
        }
    }
}

//! Stream view: a virtualized table of entry IDs on the left (newest first), the fields of the
//! selected entry as JSON on the right.
//!
//! * Pages come from `XREVRANGE key <last id | +> - COUNT n`; the first row of a follow-up page
//!   repeats the last loaded entry and is dropped (works on every server version, unlike the
//!   exclusive `(` ranges of 6.2+).
//! * Entries are immutable in Redis, so the editor is read-only here. Entries can be added
//!   (`XADD`) and deleted (`XDEL`).
//! * Everything goes through `Op::Exec`, i.e. the raw command path of the terminal.

use std::collections::HashMap;

use egui::{Align, Key, Label, Layout, Modifiers, Rect, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use medis_core::redis::Value;
use medis_core::worker::Op;
use medis_core::{CoreError, Reply, ReqId};

use super::common;
use crate::instance::{Cx, Instance, Module};
use crate::ui::content::View;
use crate::ui::modal::{Field, ModalSpec};
use crate::ui::{editor, widgets};

const ROW_HEIGHT: f32 = 24.0;
const PAGE: usize = 200;

/// One stream entry: its ID and the field/value pairs.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub fields: Vec<(String, Vec<u8>)>,
}

enum Pending {
    Add,
    Delete(String),
}

enum Act {
    Select(usize),
    Delete(usize),
    Add,
}

pub struct State {
    pub key: String,
    pub len: u64,
    entries: Vec<Entry>,
    done: bool,
    failed: bool,
    page_req: Option<ReqId>,
    sel: Option<usize>,
    max_row: usize,
    scroll_to: Option<usize>,
    active: bool,
    pending: HashMap<ReqId, Pending>,
}

fn args(parts: &[&str]) -> Op {
    Op::Exec(parts.iter().map(|p| p.as_bytes().to_vec()).collect())
}

fn bytes_of(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::BulkString(b) => Some(b.clone()),
        Value::SimpleString(s) => Some(s.clone().into_bytes()),
        Value::Int(n) => Some(n.to_string().into_bytes()),
        _ => None,
    }
}

/// Parses the reply of `XRANGE` / `XREVRANGE`: `[[id, [field, value, ...]], ...]` (the field list
/// is a map in RESP3).
pub fn parse_entries(v: &Value) -> Vec<Entry> {
    let Value::Array(rows) = v else { return Vec::new() };
    rows.iter()
        .filter_map(|row| {
            let Value::Array(parts) = row else { return None };
            let id = String::from_utf8_lossy(&bytes_of(parts.first()?)?).into_owned();
            let fields = match parts.get(1) {
                Some(Value::Array(fv)) => fv
                    .chunks(2)
                    .filter_map(|c| Some((String::from_utf8_lossy(&bytes_of(c.first()?)?).into_owned(), bytes_of(c.get(1)?)?)))
                    .collect(),
                Some(Value::Map(pairs)) => pairs
                    .iter()
                    .filter_map(|(f, val)| Some((String::from_utf8_lossy(&bytes_of(f)?).into_owned(), bytes_of(val)?)))
                    .collect(),
                _ => Vec::new(),
            };
            Some(Entry { id, fields })
        })
        .collect()
}

/// The fields of an entry as a JSON object (insertion order kept; values as lossy text).
pub fn entry_json(e: &Entry) -> Vec<u8> {
    let mut map = serde_json::Map::new();
    for (f, v) in &e.fields {
        map.insert(f.clone(), serde_json::Value::String(String::from_utf8_lossy(v).into_owned()));
    }
    serde_json::to_vec(&serde_json::Value::Object(map)).unwrap_or_default()
}

impl State {
    pub fn new(key: String, len: u64) -> Self {
        Self {
            key,
            len,
            entries: Vec::new(),
            done: false,
            failed: false,
            page_req: None,
            sel: None,
            max_row: 0,
            scroll_to: None,
            active: true,
            pending: HashMap::new(),
        }
    }

    fn send(&mut self, inst: &mut Instance, op: Op, pending: Pending) {
        let id = inst.send(Module::Content, op);
        self.pending.insert(id, pending);
    }

    fn request_page(&mut self, inst: &mut Instance) {
        let end = self.entries.last().map(|e| e.id.clone()).unwrap_or_else(|| "+".into());
        let count = (PAGE + 1).to_string();
        let op = args(&["XREVRANGE", &self.key, &end, "-", "COUNT", &count]);
        self.page_req = Some(inst.send(Module::Content, op));
    }

    fn reload(&mut self, inst: &mut Instance) {
        self.entries.clear();
        self.done = false;
        self.failed = false;
        self.sel = None;
        editor::load(&mut inst.editor, None);
        self.request_page(inst);
    }

    fn select(&mut self, inst: &mut Instance, row: usize) {
        if let Some(e) = self.entries.get(row) {
            self.sel = Some(row);
            editor::load_read_only(&mut inst.editor, entry_json(e));
        }
    }

    fn ask_add(&mut self, cx: &mut Cx) {
        let key = self.key.clone();
        let id_field = Field { initial: "*".into(), ..Field::text("ID:") };
        let spec = ModalSpec::form(
            "Add Entry",
            "Add Entry",
            "Use * as the ID to let the server generate one.",
            vec![id_field, Field::text("Field:"), Field::text("Value:")],
        );
        cx.modal(spec, move |inst, cx, out| {
            if !out.is_ok() {
                return;
            }
            let (id, field, value) = (out.text(0), out.text(1), out.text(2));
            if field.is_empty() {
                cx.alert("An entry needs at least one field.");
                return;
            }
            let id = if id.trim().is_empty() { "*".to_string() } else { id };
            with_state(inst, move |st, inst| {
                if st.key == key {
                    st.send(inst, args(&["XADD", &key, &id, &field, &value]), Pending::Add);
                }
            });
        });
    }

    fn ask_delete(&mut self, cx: &mut Cx, row: usize) {
        let Some(e) = self.entries.get(row) else { return };
        let (key, id) = (self.key.clone(), e.id.clone());
        common::confirm_delete(cx, move |inst, _cx| {
            with_state(inst, move |st, inst| {
                if st.key == key {
                    st.send(inst, args(&["XDEL", &key, &id]), Pending::Delete(id));
                }
            });
        });
    }

    fn keys(&mut self, cx: &Cx, acts: &mut Vec<Act>) {
        if cx.blocked || !self.active || cx.ctx.egui_wants_keyboard_input() {
            return;
        }
        let (up, down, del) = cx.ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Backspace) | i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        let cur = self.sel.filter(|i| *i < self.entries.len());
        if up && let Some(i) = cur.filter(|i| *i > 0) {
            self.scroll_to = Some(i - 1);
            acts.push(Act::Select(i - 1));
        }
        if down && let Some(i) = cur.filter(|i| i + 1 < self.entries.len()) {
            self.scroll_to = Some(i + 1);
            acts.push(Act::Select(i + 1));
        }
        if del && let Some(i) = cur {
            acts.push(Act::Delete(i));
        }
    }

    fn table(&mut self, ui: &mut egui::Ui, cx: &mut Cx, inst_id: u64, acts: &mut Vec<Act>) {
        let pal = cx.pal;
        let total = (self.len as usize).max(self.entries.len());
        self.max_row = 0;
        let scroll_to = self.scroll_to.take();
        let Self { entries, sel, max_row, .. } = self;

        common::tight_rows(ui);
        let mut builder = TableBuilder::new(ui)
            .id_salt(("stream-table", inst_id))
            .sense(Sense::click())
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().clip(true));
        if let Some(r) = scroll_to {
            builder = builder.scroll_to_row(r, None);
        }
        builder
            .header(22.0, |mut h| {
                h.col(|ui| {
                    common::cell_pad(ui);
                    ui.label(RichText::new("entry id (newest first)").color(pal.text_dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(6.0);
                        if widgets::add_button(ui, &pal).on_hover_text("Add entry").clicked() {
                            acts.push(Act::Add);
                        }
                    });
                });
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, total, |mut row| {
                    let i = row.index();
                    *max_row = (*max_row).max(i);
                    row.set_selected(*sel == Some(i));
                    let loaded = i < entries.len();
                    row.col(|ui| {
                        common::cell_pad(ui);
                        if loaded {
                            ui.add(Label::new(RichText::new(&entries[i].id).monospace().size(12.0).color(pal.text)).truncate().selectable(false));
                        } else {
                            ui.add(Label::new(RichText::new("Loading...").color(pal.text_faint)).selectable(false));
                        }
                    });
                    if !loaded {
                        return;
                    }
                    let resp = row.response();
                    if resp.clicked() || resp.secondary_clicked() {
                        acts.push(Act::Select(i));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Copy ID").clicked() {
                            ui.ctx().copy_text(entries[i].id.clone());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Delete").clicked() {
                            acts.push(Act::Select(i));
                            acts.push(Act::Delete(i));
                            ui.close();
                        }
                    });
                });
            });
    }
}

fn with_state(inst: &mut Instance, f: impl FnOnce(&mut State, &mut Instance)) {
    let mut view = std::mem::take(&mut inst.content.view);
    if let View::Stream(st) = &mut view {
        f(st, inst);
    }
    if matches!(inst.content.view, View::Empty) {
        inst.content.view = view;
    }
}

pub fn start(st: &mut State, inst: &mut Instance, _cx: &mut Cx) {
    if st.len == 0 {
        st.done = true;
        return;
    }
    st.request_page(inst);
}

pub fn show(st: &mut State, ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let mut acts = Vec::new();
    st.keys(cx, &mut acts);

    if !st.done && !st.failed && st.page_req.is_none() && st.max_row + 1 >= st.entries.len() && !st.entries.is_empty() {
        st.request_page(inst);
    }

    let mut left_rect = Rect::NOTHING;
    let inst_id = inst.id;
    common::split(
        ui,
        cx,
        inst_id,
        |ui, cx| {
            left_rect = ui.max_rect();
            st.table(ui, cx, inst_id, &mut acts);
        },
        |ui, cx| {
            let _ = editor::show(ui, inst, cx);
        },
    );
    if let Some(p) = cx.ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None }) {
        st.active = left_rect.contains(p);
    }
    for act in acts {
        match act {
            Act::Select(row) => {
                if st.sel != Some(row) {
                    st.select(inst, row);
                }
            }
            Act::Delete(row) => st.ask_delete(cx, row),
            Act::Add => st.ask_add(cx),
        }
    }
}

pub fn on_reply(st: &mut State, inst: &mut Instance, cx: &mut Cx, id: ReqId, result: &Result<Reply, CoreError>) {
    if st.page_req == Some(id) {
        st.page_req = None;
        match result {
            Ok(Reply::Value(v)) => {
                let mut page = parse_entries(v);
                let got = page.len();
                // A follow-up page starts with the entry we already have.
                if let Some(last) = st.entries.last()
                    && page.first().is_some_and(|e| e.id == last.id)
                {
                    page.remove(0);
                }
                st.entries.extend(page);
                if got < PAGE + 1 {
                    st.done = true;
                    st.len = st.entries.len() as u64;
                } else if st.len < st.entries.len() as u64 {
                    st.len = st.entries.len() as u64;
                }
                if st.sel.is_none() && !st.entries.is_empty() {
                    st.select(inst, 0);
                }
            }
            Ok(_) => st.failed = true,
            Err(e) => {
                st.failed = true;
                cx.alert(e.to_string());
            }
        }
        return;
    }
    let Some(pending) = st.pending.remove(&id) else { return };
    match (pending, result) {
        (_, Err(e)) => cx.alert(e.to_string()),
        (Pending::Add, Ok(_)) => {
            st.len += 1;
            inst.content_version += 1;
            st.scroll_to = Some(0);
            st.reload(inst);
        }
        (Pending::Delete(entry_id), Ok(_)) => {
            inst.content_version += 1;
            st.len = st.len.saturating_sub(1);
            let Some(idx) = st.entries.iter().position(|e| e.id == entry_id) else { return };
            st.entries.remove(idx);
            match common::reselect_after_delete(idx, st.entries.len()) {
                Some(n) => {
                    st.sel = None;
                    st.select(inst, n);
                }
                None => {
                    st.sel = None;
                    editor::load(&mut inst.editor, None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }

    #[test]
    fn parses_xrange_reply() {
        let v = Value::Array(vec![
            Value::Array(vec![b("2-0"), Value::Array(vec![b("name"), b("b"), b("n"), b("2")])]),
            Value::Array(vec![b("1-0"), Value::Array(vec![b("name"), b("a")])]),
        ]);
        let entries = parse_entries(&v);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "2-0");
        assert_eq!(entries[0].fields, vec![("name".to_string(), b"b".to_vec()), ("n".to_string(), b"2".to_vec())]);
        assert_eq!(String::from_utf8(entry_json(&entries[0])).unwrap(), r#"{"name":"b","n":"2"}"#);
        assert!(parse_entries(&Value::Nil).is_empty());
    }
}

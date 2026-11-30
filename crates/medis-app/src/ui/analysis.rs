//! Analysis tab: the server's slow log, and memory use of the loaded keys grouped by prefix.
//!
//! * Slow log: `SLOWLOG GET 128` (on a cluster this asks whichever node the command lands on).
//! * Memory: `MEMORY USAGE` for every key currently loaded in the key list (at most
//!   [`MEMORY_LIMIT`]), summed per top-level prefix (`user:*`), plus the biggest single keys.

use egui::{Align, Layout, RichText, ScrollArea, Sense, Vec2};
use egui_extras::{Column, TableBuilder};
use medis_core::redis::Value;
use medis_core::worker::Op;
use medis_core::{Evt, Reply, ReqId};

use crate::instance::{Cx, Instance, Module};
use crate::ui::keys;
use crate::ui::modal::ModalSpec;
use crate::ui::theme::primary_button;

/// Most keys measured in one run.
pub const MEMORY_LIMIT: usize = 20_000;
const TOP_KEYS: usize = 25;
/// Prefix groups drawn (the list is sorted by size).
const MAX_GROUPS_SHOWN: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Page {
    #[default]
    SlowLog,
    Memory,
}

/// One slow log entry.
#[derive(Clone, Debug, PartialEq)]
pub struct SlowEntry {
    pub id: i64,
    /// Unix time in seconds.
    pub at: i64,
    pub micros: i64,
    pub command: String,
    pub client: String,
}

/// Memory of one prefix group.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub prefix: String,
    pub bytes: u64,
    pub keys: usize,
}

/// Result of a memory run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Memory {
    pub groups: Vec<Group>,
    pub top: Vec<(String, u64)>,
    pub total: u64,
    pub measured: usize,
}

#[derive(Default)]
pub struct AnalysisState {
    page: Page,
    slow: Vec<SlowEntry>,
    slow_req: Option<ReqId>,
    slow_loaded: bool,
    reset_req: Option<ReqId>,
    mem: Option<Memory>,
    mem_req: Option<(ReqId, Vec<String>)>,
    /// The key list held more keys than [`MEMORY_LIMIT`] when the run started.
    mem_capped: bool,
}

fn text_of(v: &Value) -> String {
    match v {
        Value::BulkString(b) => String::from_utf8_lossy(b).into_owned(),
        Value::SimpleString(s) => s.clone(),
        Value::Int(n) => n.to_string(),
        _ => String::new(),
    }
}

fn int_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Int(n)) => *n,
        Some(other) => text_of(other).parse().unwrap_or(0),
        None => 0,
    }
}

/// Parses `SLOWLOG GET`: `[[id, unix time, microseconds, [args..], client addr, client name]..]`.
pub fn parse_slowlog(v: &Value) -> Vec<SlowEntry> {
    let Value::Array(rows) = v else { return Vec::new() };
    rows.iter()
        .filter_map(|row| {
            let Value::Array(p) = row else { return None };
            let command = match p.get(3) {
                Some(Value::Array(args)) => args.iter().map(text_of).collect::<Vec<_>>().join(" "),
                _ => String::new(),
            };
            Some(SlowEntry {
                id: int_of(p.first()),
                at: int_of(p.get(1)),
                micros: int_of(p.get(2)),
                command,
                client: p.get(4).map(text_of).unwrap_or_default(),
            })
        })
        .collect()
}

/// Sums sizes per top-level prefix (text before the first `:`, shown as `prefix:*`; keys without
/// one are grouped as `(no prefix)`), largest first, and lists the biggest keys.
pub fn summarize(keys: &[String], sizes: &[Option<u64>]) -> Memory {
    // Prefix -> index into `groups`, so 20,000 keys over thousands of prefixes stay linear.
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut top: Vec<(String, u64)> = Vec::new();
    let mut total = 0;
    let mut measured = 0;
    for (key, size) in keys.iter().zip(sizes) {
        let Some(size) = *size else { continue };
        measured += 1;
        total += size;
        let prefix = key.split_once(':').map(|(p, _)| p);
        let slot = *index.entry(prefix.unwrap_or("\u{0}")).or_insert_with(|| {
            groups.push(Group { prefix: prefix.map(|p| format!("{p}:*")).unwrap_or_else(|| "(no prefix)".to_string()), bytes: 0, keys: 0 });
            groups.len() - 1
        });
        groups[slot].bytes += size;
        groups[slot].keys += 1;
        top.push((key.clone(), size));
    }
    groups.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.prefix.cmp(&b.prefix)));
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    top.truncate(TOP_KEYS);
    Memory { groups, top, total, measured }
}

/// `1.5 KB`, `12 MB`, ...
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

fn human_duration(micros: i64) -> String {
    if micros >= 1_000_000 {
        format!("{:.2} s", micros as f64 / 1e6)
    } else {
        format!("{:.1} ms", micros as f64 / 1e3)
    }
}

fn when(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn exec(parts: &[&str]) -> Op {
    Op::Exec(parts.iter().map(|p| p.as_bytes().to_vec()).collect())
}

fn load_slow(inst: &mut Instance) {
    inst.analysis.slow_req = Some(inst.send(Module::Analysis, exec(&["SLOWLOG", "GET", "128"])));
}

fn run_memory(inst: &mut Instance) {
    let mut keys = keys::loaded_keys(inst);
    inst.analysis.mem_capped = keys.len() > MEMORY_LIMIT;
    keys.truncate(MEMORY_LIMIT);
    let id = inst.send(Module::Analysis, Op::MemoryUsage(keys.clone()));
    inst.analysis.mem_req = Some((id, keys));
}

pub fn show(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    if !inst.analysis.slow_loaded && inst.analysis.slow_req.is_none() {
        inst.analysis.slow_loaded = true;
        load_slow(inst);
    }
    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.horizontal(|ui| {
            for (page, label) in [(Page::SlowLog, "Slow Log"), (Page::Memory, "Memory")] {
                if ui.selectable_label(inst.analysis.page == page, label).clicked() {
                    inst.analysis.page = page;
                }
            }
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);
        match inst.analysis.page {
            Page::SlowLog => slow_page(ui, inst, cx),
            Page::Memory => memory_page(ui, inst, &pal),
        }
    });
}

fn slow_page(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Commands that took longer than the server's slowlog-log-slower-than setting.").color(pal.text_dim));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Clear...").clicked() {
                let spec = ModalSpec::confirm("Clear the slow log?", "Clear", "This removes every entry from the server's slow log.");
                cx.modal(spec, |inst, _cx, out| {
                    if out.is_ok() {
                        inst.analysis.reset_req = Some(inst.send(Module::Analysis, exec(&["SLOWLOG", "RESET"])));
                    }
                });
            }
            if ui.add_enabled(inst.analysis.slow_req.is_none(), egui::Button::new("Refresh")).clicked() {
                load_slow(inst);
            }
            if inst.analysis.slow_req.is_some() {
                ui.spinner();
            }
        });
    });
    ui.add_space(6.0);
    let rows = &inst.analysis.slow;
    if rows.is_empty() {
        ui.add_space(30.0);
        ui.vertical_centered(|ui| ui.label(RichText::new("The slow log is empty.").color(pal.text_faint)));
        return;
    }
    TableBuilder::new(ui)
        .id_salt(("slowlog", inst.id))
        .striped(true)
        .auto_shrink([false, false])
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::exact(150.0))
        .column(Column::exact(80.0))
        .column(Column::remainder().clip(true))
        .column(Column::exact(150.0).clip(true))
        .header(22.0, |mut h| {
            for title in ["time", "duration", "command", "client"] {
                h.col(|ui| {
                    ui.label(RichText::new(title).color(pal.text_dim));
                });
            }
        })
        .body(|body| {
            body.rows(24.0, rows.len(), |mut row| {
                let e = &rows[row.index()];
                row.col(|ui| {
                    ui.label(RichText::new(when(e.at)).size(12.0));
                });
                row.col(|ui| {
                    ui.label(RichText::new(human_duration(e.micros)).size(12.0).strong());
                });
                row.col(|ui| {
                    ui.add(egui::Label::new(RichText::new(&e.command).monospace().size(12.0)).truncate()).on_hover_text(&e.command);
                });
                row.col(|ui| {
                    ui.add(egui::Label::new(RichText::new(&e.client).size(12.0).color(pal.text_dim)).truncate());
                });
            });
        });
}

fn memory_page(ui: &mut egui::Ui, inst: &mut Instance, pal: &crate::ui::theme::Palette) {
    let loaded = keys::loaded_count(inst);
    let busy = inst.analysis.mem_req.is_some();
    let mut run = false;
    ui.horizontal(|ui| {
        let n = loaded.min(MEMORY_LIMIT);
        if ui.add_enabled(!busy && loaded > 0, primary_button(pal, format!("Analyze {n} Loaded Keys"))).clicked() {
            run = true;
        }
        if busy {
            ui.spinner();
            ui.label(RichText::new("Measuring...").color(pal.text_dim));
        } else {
            ui.label(RichText::new("Measures the keys in the key list. Use the filter and \"Scan more\" to choose them.").color(pal.text_dim));
        }
    });
    if run {
        run_memory(inst);
    }
    let Some(mem) = &inst.analysis.mem else { return };
    ui.add_space(8.0);
    let mut note = format!("{} in {} keys", human_bytes(mem.total), mem.measured);
    if inst.analysis.mem_capped {
        note.push_str(&format!(" (only the first {MEMORY_LIMIT} loaded keys were measured)"));
    }
    ui.label(RichText::new(note).strong());
    ui.add_space(6.0);
    let max = mem.groups.first().map(|g| g.bytes).unwrap_or(1).max(1);
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.label(RichText::new("BY PREFIX").size(11.0).color(pal.text_dim));
        ui.add_space(2.0);
        // Drawing is per frame: show the biggest groups only.
        for g in mem.groups.iter().take(MAX_GROUPS_SHOWN) {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(Vec2::new(220.0, 18.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(&g.prefix).monospace().size(12.0)).truncate());
                });
                let (rect, _) = ui.allocate_exact_size(Vec2::new(200.0, 10.0), Sense::hover());
                ui.painter().rect_filled(rect, 3.0, pal.hover);
                let mut fill = rect;
                fill.set_width((rect.width() * g.bytes as f32 / max as f32).max(2.0));
                ui.painter().rect_filled(fill, 3.0, pal.accent);
                ui.label(RichText::new(human_bytes(g.bytes)).size(12.0));
                ui.label(RichText::new(format!("{} keys", g.keys)).size(12.0).color(pal.text_dim));
            });
        }
        if mem.groups.len() > MAX_GROUPS_SHOWN {
            ui.label(RichText::new(format!("and {} smaller prefixes", mem.groups.len() - MAX_GROUPS_SHOWN)).size(12.0).color(pal.text_dim));
        }
        ui.add_space(12.0);
        ui.label(RichText::new("BIGGEST KEYS").size(11.0).color(pal.text_dim));
        ui.add_space(2.0);
        for (key, bytes) in &mem.top {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(Vec2::new(70.0, 18.0), Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(human_bytes(*bytes)).size(12.0));
                });
                ui.add(egui::Label::new(RichText::new(key).monospace().size(12.0)).truncate());
            });
        }
    });
}

pub fn handle_evt(inst: &mut Instance, cx: &mut Cx, evt: &Evt) {
    let Evt::Reply { id, result } = evt else { return };
    let st = &mut inst.analysis;
    if st.slow_req == Some(*id) {
        st.slow_req = None;
        match result {
            Ok(Reply::Value(v)) => st.slow = parse_slowlog(v),
            Ok(_) => {}
            Err(e) => cx.alert(e.to_string()),
        }
    } else if st.reset_req == Some(*id) {
        st.reset_req = None;
        match result {
            Ok(_) => load_slow(inst),
            Err(e) => cx.alert(e.to_string()),
        }
    } else if st.mem_req.as_ref().is_some_and(|(rid, _)| rid == id) {
        let Some((_, keys)) = st.mem_req.take() else { return };
        match result {
            Ok(Reply::Sizes(sizes)) => st.mem = Some(summarize(&keys, sizes)),
            Ok(_) => {}
            Err(e) => cx.alert(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_memory_by_prefix() {
        let keys: Vec<String> = ["user:1", "user:2", "session:a", "plain", "gone"].iter().map(|s| s.to_string()).collect();
        let sizes = [Some(100), Some(300), Some(50), Some(1024), None];
        let m = summarize(&keys, &sizes);
        assert_eq!(m.total, 1474);
        assert_eq!(m.measured, 4);
        assert_eq!(m.groups[0], Group { prefix: "(no prefix)".into(), bytes: 1024, keys: 1 });
        assert_eq!(m.groups[1], Group { prefix: "user:*".into(), bytes: 400, keys: 2 });
        assert_eq!(m.top[0], ("plain".to_string(), 1024));
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(12), "12 B");
    }

    #[test]
    fn parses_slowlog() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let v = Value::Array(vec![Value::Array(vec![
            Value::Int(7),
            Value::Int(1_700_000_000),
            Value::Int(15_500),
            Value::Array(vec![b("KEYS"), b("*")]),
            b("127.0.0.1:5000"),
            b(""),
        ])]);
        let rows = parse_slowlog(&v);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command, "KEYS *");
        assert_eq!(rows[0].micros, 15_500);
        assert_eq!(human_duration(rows[0].micros), "15.5 ms");
        assert_eq!(rows[0].client, "127.0.0.1:5000");
    }
}

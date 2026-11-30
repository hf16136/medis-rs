//! Search tab: the server's search indexes (Redis Query Engine / RediSearch, valkey-search), the
//! fields of the chosen one, and a query box.
//!
//! * Indexes: `FT._LIST`; details: `FT.INFO`.
//! * Query: `FT.SEARCH index query LIMIT 0 n`. Only one page is fetched and every cell is
//!   clipped (see `resp::CELL_LIMIT`), so a huge index or huge documents cannot stall the UI;
//!   the table itself only lays out the visible rows.

use egui::{Align, Layout, RichText, ScrollArea};
use egui_extras::{Column, TableBuilder};
use medis_core::redis::Value;
use medis_core::{Evt, Reply, ReqId};

use crate::instance::{Cx, Instance, Module};
use crate::ui::resp;
use crate::ui::theme::primary_button;

/// Documents fetched per query.
pub const PAGE: usize = 100;
/// Most result columns shown.
const MAX_COLS: usize = 12;

/// One indexed field.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub kind: String,
}

/// What `FT.INFO` says about an index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexInfo {
    pub docs: Option<String>,
    pub attributes: Vec<Attribute>,
    /// The other scalar entries, for the details list.
    pub details: Vec<(String, String)>,
}

/// One page of `FT.SEARCH` results.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Results {
    pub total: i64,
    pub columns: Vec<String>,
    /// Document key, then one cell per column.
    pub rows: Vec<(String, Vec<String>)>,
}

pub struct SearchState {
    started: bool,
    /// The server has no search commands.
    unsupported: bool,
    indexes: Vec<String>,
    list_req: Option<ReqId>,
    selected: Option<String>,
    info: Option<IndexInfo>,
    info_req: Option<ReqId>,
    query: String,
    search_req: Option<ReqId>,
    results: Option<Results>,
    error: Option<String>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            started: false,
            unsupported: false,
            indexes: Vec::new(),
            list_req: None,
            selected: None,
            info: None,
            info_req: None,
            query: "*".into(),
            search_req: None,
            results: None,
            error: None,
        }
    }
}

/// Parses `FT.INFO`. Redis and Valkey differ in the details but both send a flat map with an
/// `attributes` list whose entries are flat maps holding the field name and its `type`.
pub fn parse_info(v: &Value) -> IndexInfo {
    let mut info = IndexInfo::default();
    for (key, val) in resp::pairs(v) {
        match key.as_str() {
            "num_docs" => info.docs = Some(resp::text(val)),
            "attributes" | "fields" => {
                for attr in resp::items(val) {
                    let fields = resp::pairs(attr);
                    let get = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| resp::text(v));
                    let name = get("attribute").or_else(|| get("identifier")).unwrap_or_default();
                    // Valkey nests the type inside an "index" map for vector fields.
                    let kind = get("type").filter(|t| !t.is_empty()).unwrap_or_else(|| "?".into());
                    if !name.is_empty() {
                        info.attributes.push(Attribute { name, kind });
                    }
                }
            }
            _ => {
                if !matches!(val, Value::Array(_) | Value::Map(_) | Value::Set(_) | Value::Nil) {
                    info.details.push((key, resp::text(val)));
                }
            }
        }
    }
    info
}

/// Parses `FT.SEARCH`: `[total, key, [field, value, ..], key, [..], ..]`.
pub fn parse_results(v: &Value) -> Results {
    let items = resp::items(v);
    let mut out = Results { total: items.first().and_then(resp::number).unwrap_or(0.0) as i64, ..Default::default() };
    let mut docs: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut i = 1;
    while i < items.len() {
        let key = resp::text(&items[i]);
        let fields = match items.get(i + 1) {
            Some(f @ (Value::Array(_) | Value::Map(_))) => {
                i += 2;
                resp::pairs(f).into_iter().map(|(k, val)| (k, resp::text(val))).collect()
            }
            // NOCONTENT-style replies carry only keys.
            _ => {
                i += 1;
                Vec::new()
            }
        };
        for (name, _) in &fields {
            if out.columns.len() < MAX_COLS && !out.columns.contains(name) {
                out.columns.push(name.clone());
            }
        }
        docs.push((key, fields));
    }
    out.rows = docs
        .into_iter()
        .map(|(key, fields)| {
            let cells = out
                .columns
                .iter()
                .map(|c| fields.iter().find(|(k, _)| k == c).map(|(_, v)| v.clone()).unwrap_or_default())
                .collect();
            (key, cells)
        })
        .collect();
    out
}

fn load_list(inst: &mut Instance) {
    inst.search.list_req = Some(inst.send(Module::Search, resp::exec(&["FT._LIST"])));
}

fn select(inst: &mut Instance, name: String) {
    inst.search.info = None;
    inst.search.results = None;
    inst.search.error = None;
    inst.search.info_req = Some(inst.send(Module::Search, resp::exec(&["FT.INFO", &name])));
    inst.search.selected = Some(name);
    run_query(inst);
}

fn run_query(inst: &mut Instance) {
    let Some(index) = inst.search.selected.clone() else { return };
    let query = if inst.search.query.trim().is_empty() { "*".to_string() } else { inst.search.query.clone() };
    inst.search.error = None;
    let op = resp::exec(&["FT.SEARCH", &index, &query, "LIMIT", "0", &PAGE.to_string()]);
    inst.search.search_req = Some(inst.send(Module::Search, op));
}

pub fn show(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    if !inst.search.started {
        inst.search.started = true;
        load_list(inst);
    }
    if inst.search.unsupported {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("This server has no search commands.\nThey come with Redis 8, Redis Stack, or the valkey-search module.")
                    .color(pal.text_faint),
            );
        });
        return;
    }
    let mut pick: Option<String> = None;
    let mut refresh = false;
    let mut go = false;

    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            // Index list.
            ui.allocate_ui_with_layout(egui::Vec2::new(200.0, ui.available_height()), Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("INDEXES").size(11.0).color(pal.text_dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Refresh").clicked() {
                            refresh = true;
                        }
                    });
                });
                ui.add_space(4.0);
                if inst.search.indexes.is_empty() && inst.search.list_req.is_none() {
                    ui.label(RichText::new("No indexes.").color(pal.text_faint));
                }
                ScrollArea::vertical().id_salt(("search-indexes", inst.id)).auto_shrink([false, false]).show(ui, |ui| {
                    for name in &inst.search.indexes {
                        let on = inst.search.selected.as_deref() == Some(name.as_str());
                        if ui.selectable_label(on, RichText::new(name).monospace().size(12.0)).clicked() && !on {
                            pick = Some(name.clone());
                        }
                    }
                });
            });
            ui.separator();

            // Details, query and results.
            ui.vertical(|ui| {
                let Some(index) = inst.search.selected.clone() else {
                    ui.add_space(30.0);
                    ui.label(RichText::new("Choose an index to see its fields and search it.").color(pal.text_faint));
                    return;
                };
                if let Some(info) = &inst.search.info {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&index).strong());
                        if let Some(docs) = &info.docs {
                            ui.label(RichText::new(format!("{docs} documents")).color(pal.text_dim));
                        }
                        for a in &info.attributes {
                            ui.label(RichText::new(format!("{}: {}", a.name, a.kind)).monospace().size(11.5).color(pal.text_dim))
                                .on_hover_text("Indexed field and its type");
                        }
                    });
                    ui.collapsing("Index details", |ui| {
                        egui::Grid::new(("search-details", inst.id)).num_columns(2).striped(true).show(ui, |ui| {
                            for (k, v) in &info.details {
                                ui.label(RichText::new(k).size(12.0).color(pal.text_dim));
                                ui.label(RichText::new(v).monospace().size(12.0));
                                ui.end_row();
                            }
                        });
                    });
                } else {
                    ui.label(RichText::new(&index).strong());
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(inst.search.search_req.is_none(), primary_button(&pal, "Search")).clicked() {
                            go = true;
                        }
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut inst.search.query)
                                .hint_text("query, e.g. * or @city:{hanoi}")
                                .font(egui::TextStyle::Monospace)
                                .desired_width(ui.available_width()),
                        );
                        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Search query"));
                        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            go = true;
                        }
                    });
                });
                ui.add_space(4.0);
                if let Some(err) = &inst.search.error {
                    ui.label(RichText::new(err).color(pal.danger));
                    return;
                }
                let Some(res) = &inst.search.results else {
                    if inst.search.search_req.is_some() {
                        ui.spinner();
                    }
                    return;
                };
                let shown = res.rows.len();
                let note = if (shown as i64) < res.total {
                    format!("{} results, showing the first {shown}", res.total)
                } else {
                    format!("{} results", res.total)
                };
                ui.label(RichText::new(note).size(12.0).color(pal.text_dim));
                results_table(ui, inst.id, res, &pal);
            });
        });
    });

    if refresh {
        load_list(inst);
    }
    if let Some(name) = pick {
        select(inst, name);
    } else if go {
        run_query(inst);
    }
}

fn results_table(ui: &mut egui::Ui, inst_id: u64, res: &Results, pal: &crate::ui::theme::Palette) {
    ScrollArea::horizontal().id_salt(("search-results-x", inst_id)).auto_shrink([false, false]).show(ui, |ui| {
        let mut table = TableBuilder::new(ui)
            .id_salt(("search-results", inst_id))
            .striped(true)
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(220.0).resizable(true).clip(true));
        for _ in &res.columns {
            table = table.column(Column::initial(160.0).resizable(true).clip(true));
        }
        table
            .header(22.0, |mut h| {
                h.col(|ui| {
                    ui.label(RichText::new("key").color(pal.text_dim));
                });
                for c in &res.columns {
                    h.col(|ui| {
                        ui.label(RichText::new(c).color(pal.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, res.rows.len(), |mut row| {
                    let (key, cells) = &res.rows[row.index()];
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(key).monospace().size(12.0)).truncate());
                    });
                    for cell in cells {
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(cell).monospace().size(12.0)).truncate());
                        });
                    }
                });
            });
    });
}

pub fn handle_evt(inst: &mut Instance, _cx: &mut Cx, evt: &Evt) {
    let Evt::Reply { id, result } = evt else { return };
    let st = &mut inst.search;
    if st.list_req == Some(*id) {
        st.list_req = None;
        match result {
            Ok(Reply::Value(v)) => {
                let mut names: Vec<String> = resp::items(v).iter().map(resp::text).collect();
                names.sort();
                st.indexes = names;
                if st.selected.as_ref().is_some_and(|s| !st.indexes.contains(s)) {
                    st.selected = None;
                    st.info = None;
                    st.results = None;
                }
            }
            Ok(_) => {}
            Err(e) if resp::is_unknown_command(&e.message) => st.unsupported = true,
            Err(e) => st.error = Some(e.to_string()),
        }
    } else if st.info_req == Some(*id) {
        st.info_req = None;
        if let Ok(Reply::Value(v)) = result {
            st.info = Some(parse_info(v));
        }
    } else if st.search_req == Some(*id) {
        st.search_req = None;
        match result {
            Ok(Reply::Value(v)) => st.results = Some(parse_results(v)),
            Ok(_) => {}
            Err(e) => {
                st.results = None;
                st.error = Some(e.to_string());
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
    fn parses_search_results() {
        let v = Value::Array(vec![
            Value::Int(42),
            b("doc:1"),
            Value::Array(vec![b("city"), b("hanoi"), b("price"), b("10")]),
            b("doc:2"),
            Value::Array(vec![b("price"), b("20"), b("note"), b("x")]),
        ]);
        let r = parse_results(&v);
        assert_eq!(r.total, 42);
        assert_eq!(r.columns, ["city", "price", "note"]);
        assert_eq!(r.rows[0], ("doc:1".to_string(), vec!["hanoi".to_string(), "10".to_string(), String::new()]));
        assert_eq!(r.rows[1].1, ["", "20", "x"]);
        // Keys only.
        let v = Value::Array(vec![Value::Int(2), b("a"), b("b")]);
        let r = parse_results(&v);
        assert_eq!(r.rows.len(), 2);
        assert!(r.columns.is_empty());
        assert_eq!(parse_results(&Value::Nil), Results::default());
    }

    #[test]
    fn parses_index_info() {
        let attr = |name: &str, kind: &str| Value::Array(vec![b("identifier"), b(name), b("attribute"), b(name), b("type"), b(kind)]);
        let v = Value::Array(vec![
            b("index_name"),
            b("idx"),
            b("attributes"),
            Value::Array(vec![attr("city", "TAG"), attr("price", "NUMERIC")]),
            b("num_docs"),
            Value::Int(3),
            b("index_definition"),
            Value::Array(vec![b("key_type"), b("HASH")]),
        ]);
        let info = parse_info(&v);
        assert_eq!(info.docs.as_deref(), Some("3"));
        assert_eq!(info.attributes, [Attribute { name: "city".into(), kind: "TAG".into() }, Attribute { name: "price".into(), kind: "NUMERIC".into() }]);
        assert_eq!(info.details, [("index_name".to_string(), "idx".to_string())]);
    }
}

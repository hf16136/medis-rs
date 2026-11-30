//! Probabilistic types: Bloom filter, cuckoo filter, top-k, count-min sketch and t-digest.
//!
//! Their contents cannot be listed like a set, so the view shows what the server reports about
//! the structure (`*.INFO`), the items of a top-k, and a box to ask about one item. Everything
//! is a handful of small commands, whatever the size of the structure.

use egui::RichText;
use medis_core::redis::Value;
use medis_core::{CoreError, Reply, ReqId};

use crate::instance::{Cx, Instance, Module};
use crate::ui::resp;
use crate::ui::theme::primary_button;

/// Which structure a key holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bloom,
    Cuckoo,
    TopK,
    CountMin,
    TDigest,
}

impl Kind {
    /// From the name `TYPE` reports (Redis module types, and valkey-bloom's).
    pub fn from_type(t: &str) -> Option<Self> {
        Some(match t {
            "MBbloom--" | "bloomfltr" => Kind::Bloom,
            "MBbloomCF" => Kind::Cuckoo,
            "TopK-TYPE" => Kind::TopK,
            "CMSk-TYPE" => Kind::CountMin,
            "TDIS-TYPE" => Kind::TDigest,
            _ => return None,
        })
    }

    fn title(self) -> &'static str {
        match self {
            Kind::Bloom => "Bloom filter",
            Kind::Cuckoo => "Cuckoo filter",
            Kind::TopK => "Top-K",
            Kind::CountMin => "Count-min sketch",
            Kind::TDigest => "t-digest",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Kind::Bloom => "Answers \"was this item added?\" using very little memory. It can say yes by mistake, never no by mistake.",
            Kind::Cuckoo => "Like a Bloom filter, but items can also be removed.",
            Kind::TopK => "Keeps the most frequent items of a stream.",
            Kind::CountMin => "Estimates how often each item was seen. Counts can be too high, never too low.",
            Kind::TDigest => "Estimates percentiles of a stream of numbers.",
        }
    }

    fn info_command(self) -> &'static str {
        match self {
            Kind::Bloom => "BF.INFO",
            Kind::Cuckoo => "CF.INFO",
            Kind::TopK => "TOPK.INFO",
            Kind::CountMin => "CMS.INFO",
            Kind::TDigest => "TDIGEST.INFO",
        }
    }

    fn check_command(self) -> &'static str {
        match self {
            Kind::Bloom => "BF.EXISTS",
            Kind::Cuckoo => "CF.EXISTS",
            Kind::TopK => "TOPK.QUERY",
            Kind::CountMin => "CMS.QUERY",
            Kind::TDigest => "TDIGEST.QUANTILE",
        }
    }

    fn prompt(self) -> (&'static str, &'static str) {
        match self {
            Kind::TDigest => ("Quantile:", "0.5 for the median, 0.99 for the 99th percentile"),
            _ => ("Item:", "the item to ask about"),
        }
    }

    /// Turns the reply of the check command into a sentence.
    pub fn verdict(self, reply: &Value) -> String {
        let first = match reply {
            Value::Array(a) => a.first().unwrap_or(reply),
            other => other,
        };
        let yes = matches!(first, Value::Int(1) | Value::Boolean(true));
        match self {
            Kind::Bloom | Kind::Cuckoo if yes => "Probably in the filter.".into(),
            Kind::Bloom | Kind::Cuckoo => "Definitely not in the filter.".into(),
            Kind::TopK if yes => "In the top-k list.".into(),
            Kind::TopK => "Not in the top-k list.".into(),
            Kind::CountMin => format!("Estimated count: {}", resp::text(first)),
            Kind::TDigest => format!("Value at that quantile: {}", resp::text(first)),
        }
    }
}

pub struct State {
    pub key: String,
    kind: Kind,
    info_req: Option<ReqId>,
    list_req: Option<ReqId>,
    check_req: Option<ReqId>,
    loaded: bool,
    info: Vec<(String, String)>,
    /// Top-k items with their counts.
    list: Vec<(String, String)>,
    input: String,
    verdict: Option<String>,
}

impl State {
    pub fn new(key: String, kind: Kind) -> Self {
        Self {
            key,
            kind,
            info_req: None,
            list_req: None,
            check_req: None,
            loaded: false,
            info: Vec::new(),
            list: Vec::new(),
            input: String::new(),
            verdict: None,
        }
    }
}

pub fn start(st: &mut State, inst: &mut Instance, _cx: &mut Cx) {
    st.info_req = Some(inst.send(Module::Content, resp::exec(&[st.kind.info_command(), &st.key])));
    if st.kind == Kind::TopK {
        st.list_req = Some(inst.send(Module::Content, resp::exec(&["TOPK.LIST", &st.key, "WITHCOUNT"])));
    }
}

pub fn show(st: &mut State, ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    if !st.loaded {
        ui.centered_and_justified(|ui| ui.spinner());
        return;
    }
    let mut check = false;
    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.label(RichText::new(st.kind.title()).size(16.0).strong());
        ui.label(RichText::new(st.kind.about()).color(pal.text_dim));
        ui.add_space(8.0);
        egui::Grid::new(("prob-info", inst.id)).num_columns(2).striped(true).spacing([24.0, 4.0]).show(ui, |ui| {
            for (k, v) in &st.info {
                ui.label(RichText::new(k).color(pal.text_dim));
                ui.label(RichText::new(v).monospace());
                ui.end_row();
            }
        });
        ui.add_space(12.0);
        let (label, hint) = st.kind.prompt();
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).color(pal.text_dim));
            let r = ui.add(egui::TextEdit::singleline(&mut st.input).hint_text(hint).desired_width(260.0));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Item to check"));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let can = !st.input.is_empty() && st.check_req.is_none();
            if (ui.add_enabled(can, primary_button(&pal, "Check")).clicked() || enter) && can {
                check = true;
            }
        });
        if let Some(v) = &st.verdict {
            ui.add_space(4.0);
            ui.label(RichText::new(v).strong());
        }
        if st.kind == Kind::TopK {
            ui.add_space(12.0);
            ui.label(RichText::new("TOP ITEMS").size(11.0).color(pal.text_dim));
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                egui::Grid::new(("prob-topk", inst.id)).num_columns(2).striped(true).spacing([24.0, 4.0]).show(ui, |ui| {
                    for (item, count) in &st.list {
                        ui.label(RichText::new(item).monospace());
                        ui.label(RichText::new(count).color(pal.text_dim));
                        ui.end_row();
                    }
                });
            });
        }
    });
    if check {
        st.verdict = None;
        let op = resp::exec(&[st.kind.check_command(), &st.key, &st.input]);
        st.check_req = Some(inst.send(Module::Content, op));
    }
}

pub fn on_reply(st: &mut State, _inst: &mut Instance, cx: &mut Cx, id: ReqId, result: &Result<Reply, CoreError>) {
    if st.info_req == Some(id) {
        st.info_req = None;
        st.loaded = true;
        match result {
            Ok(Reply::Value(v)) => st.info = resp::scalar_pairs(v),
            Ok(_) => {}
            Err(e) => cx.alert(e.to_string()),
        }
    } else if st.list_req == Some(id) {
        st.list_req = None;
        if let Ok(Reply::Value(v)) = result {
            st.list = resp::items(v).chunks(2).filter_map(|c| Some((resp::text(c.first()?), resp::text(c.get(1)?)))).collect();
        }
    } else if st.check_req == Some(id) {
        st.check_req = None;
        match result {
            Ok(Reply::Value(v)) => st.verdict = Some(st.kind.verdict(v)),
            Ok(_) => {}
            Err(e) => st.verdict = Some(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_verdicts() {
        assert_eq!(Kind::from_type("MBbloom--"), Some(Kind::Bloom));
        assert_eq!(Kind::from_type("bloomfltr"), Some(Kind::Bloom));
        assert_eq!(Kind::from_type("TDIS-TYPE"), Some(Kind::TDigest));
        assert_eq!(Kind::from_type("string"), None);
        assert_eq!(Kind::Bloom.verdict(&Value::Int(1)), "Probably in the filter.");
        assert_eq!(Kind::Bloom.verdict(&Value::Boolean(false)), "Definitely not in the filter.");
        assert_eq!(Kind::TopK.verdict(&Value::Array(vec![Value::Int(0)])), "Not in the top-k list.");
        assert_eq!(Kind::CountMin.verdict(&Value::Array(vec![Value::Int(12)])), "Estimated count: 12");
        let q = Value::Array(vec![Value::BulkString(b"42.5".to_vec())]);
        assert_eq!(Kind::TDigest.verdict(&q), "Value at that quantile: 42.5");
    }
}

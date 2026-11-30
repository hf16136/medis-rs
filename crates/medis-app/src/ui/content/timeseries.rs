//! Time series view (RedisTimeSeries, built into Redis 8): a summary line, a chart of the samples
//! and a way to add one.
//!
//! Performance: a series can hold millions of samples. The view never fetches them all: when
//! there are more than [`MAX_POINTS`] it asks the server for averages over equal time buckets
//! (`TS.RANGE .. AGGREGATION avg <bucket>`), so the reply and the chart stay small.

use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use medis_core::redis::Value;
use medis_core::{CoreError, Reply, ReqId};

use crate::instance::{Cx, Instance, Module};
use crate::ui::content::View;
use crate::ui::modal::{Field, ModalSpec};
use crate::ui::resp;

/// Most points fetched and drawn.
pub const MAX_POINTS: i64 = 1000;

pub struct State {
    pub key: String,
    info_req: Option<ReqId>,
    range_req: Option<ReqId>,
    add_req: Option<ReqId>,
    loaded: bool,
    total: i64,
    first: i64,
    last: i64,
    retention: i64,
    labels: Vec<(String, String)>,
    /// Bucket size in ms when the chart shows averages.
    bucket: Option<i64>,
    points: Vec<(i64, f64)>,
}

impl State {
    pub fn new(key: String, _len: u64) -> Self {
        Self {
            key,
            info_req: None,
            range_req: None,
            add_req: None,
            loaded: false,
            total: 0,
            first: 0,
            last: 0,
            retention: 0,
            labels: Vec::new(),
            bucket: None,
            points: Vec::new(),
        }
    }

    fn load(&mut self, inst: &mut Instance) {
        self.info_req = Some(inst.send(Module::Content, resp::exec(&["TS.INFO", &self.key])));
    }
}

/// Bucket size (ms) that brings `total` samples between `first` and `last` down to about
/// [`MAX_POINTS`]; `None` when everything fits.
pub fn bucket_for(total: i64, first: i64, last: i64) -> Option<i64> {
    (total > MAX_POINTS).then(|| ((last - first) / MAX_POINTS).max(1))
}

/// Parses `TS.RANGE`: `[[timestamp, value], ..]`.
pub fn parse_range(v: &Value) -> Vec<(i64, f64)> {
    resp::items(v)
        .iter()
        .filter_map(|p| {
            let p = resp::items(p);
            Some((resp::number(p.first()?)? as i64, resp::number(p.get(1)?)?))
        })
        .collect()
}

fn when(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| ms.to_string())
}

fn span(ms: i64) -> String {
    match ms {
        m if m >= 86_400_000 => format!("{:.1} days", m as f64 / 86_400_000.0),
        m if m >= 3_600_000 => format!("{:.1} hours", m as f64 / 3_600_000.0),
        m if m >= 60_000 => format!("{:.1} minutes", m as f64 / 60_000.0),
        m if m >= 1000 => format!("{:.1} seconds", m as f64 / 1000.0),
        m => format!("{m} ms"),
    }
}

fn with_state(inst: &mut Instance, f: impl FnOnce(&mut State, &mut Instance)) {
    let mut view = std::mem::take(&mut inst.content.view);
    if let View::TimeSeries(st) = &mut view {
        f(st, inst);
    }
    if matches!(inst.content.view, View::Empty) {
        inst.content.view = view;
    }
}

pub fn start(st: &mut State, inst: &mut Instance, _cx: &mut Cx) {
    st.load(inst);
}

pub fn show(st: &mut State, ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    if !st.loaded {
        ui.centered_and_justified(|ui| ui.spinner());
        return;
    }
    let mut add = false;
    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{} samples", st.total)).strong());
            if st.total > 0 {
                ui.label(RichText::new(format!("{}  to  {}", when(st.first), when(st.last))).color(pal.text_dim));
            }
            let keep = if st.retention > 0 { format!("kept for {}", span(st.retention)) } else { "kept forever".to_string() };
            ui.label(RichText::new(keep).color(pal.text_dim));
            for (k, v) in &st.labels {
                ui.label(RichText::new(format!("{k}={v}")).monospace().size(11.5).color(pal.text_dim));
            }
            if ui.button("Add Sample...").clicked() {
                add = true;
            }
            if ui.button("Reload").clicked() {
                st.load(inst);
            }
        });
        if let Some(bucket) = st.bucket {
            ui.label(RichText::new(format!("Showing the average of every {} ({} points).", span(bucket), st.points.len())).size(12.0).color(pal.text_dim));
        }
        ui.add_space(6.0);
        if st.points.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("No samples yet.").color(pal.text_faint)));
            return;
        }
        chart(ui, &st.points, pal.accent, pal.text_dim, pal.border);
    });
    if add {
        let key = st.key.clone();
        let ts = Field { initial: "*".into(), ..Field::text("Timestamp (ms):") };
        let spec = ModalSpec::form("Add Sample", "Add Sample", "Use * as the timestamp for \"now\".", vec![ts, Field::number("Value:", Some(0.0))]);
        cx.modal(spec, move |inst, _cx, out| {
            if !out.is_ok() {
                return;
            }
            let ts = if out.text(0).trim().is_empty() { "*".to_string() } else { out.text(0) };
            let value = out.number(1).to_string();
            with_state(inst, move |st, inst| {
                if st.key == key {
                    st.add_req = Some(inst.send(Module::Content, resp::exec(&["TS.ADD", &key, &ts, &value])));
                }
            });
        });
    }
}

/// A line chart filling the remaining space. Draws at most [`MAX_POINTS`] points as one polyline;
/// hovering shows the nearest sample.
fn chart(ui: &mut egui::Ui, points: &[(i64, f64)], line: Color32, text: Color32, grid: Color32) {
    let size = Vec2::new(ui.available_width(), (ui.available_height() - 4.0).max(120.0));
    let (outer, resp) = ui.allocate_exact_size(size, Sense::hover());
    let rect = Rect::from_min_max(Pos2::new(outer.left() + 64.0, outer.top() + 8.0), Pos2::new(outer.right() - 8.0, outer.bottom() - 22.0));
    let p = ui.painter();
    let (t0, t1) = (points[0].0, points[points.len() - 1].0);
    let (mut lo, mut hi) = points.iter().fold((f64::MAX, f64::MIN), |(lo, hi), (_, v)| (lo.min(*v), hi.max(*v)));
    if (hi - lo).abs() < f64::EPSILON {
        (lo, hi) = (lo - 1.0, hi + 1.0);
    }
    let x_of = |t: i64| if t1 == t0 { rect.center().x } else { rect.left() + rect.width() * ((t - t0) as f64 / (t1 - t0) as f64) as f32 };
    let y_of = |v: f64| rect.bottom() - rect.height() * ((v - lo) / (hi - lo)) as f32;

    p.rect_stroke(rect, 0.0, Stroke::new(1.0, grid), egui::StrokeKind::Inside);
    let font = egui::FontId::proportional(11.0);
    for (v, y) in [(hi, rect.top()), ((hi + lo) / 2.0, rect.center().y), (lo, rect.bottom())] {
        p.text(Pos2::new(rect.left() - 6.0, y), egui::Align2::RIGHT_CENTER, format!("{v:.4}"), font.clone(), text);
    }
    p.text(Pos2::new(rect.left(), rect.bottom() + 4.0), egui::Align2::LEFT_TOP, when(t0), font.clone(), text);
    p.text(Pos2::new(rect.right(), rect.bottom() + 4.0), egui::Align2::RIGHT_TOP, when(t1), font.clone(), text);

    let pts: Vec<Pos2> = points.iter().map(|(t, v)| Pos2::new(x_of(*t), y_of(*v))).collect();
    if pts.len() == 1 {
        p.circle_filled(pts[0], 3.0, line);
    } else {
        p.add(egui::epaint::PathShape::line(pts.clone(), Stroke::new(1.5, line)));
    }
    if let Some(pos) = resp.hover_pos().filter(|pos| rect.expand(4.0).contains(*pos)) {
        // Points are sorted by time, so the nearest one is found by binary search.
        let i = pts.partition_point(|q| q.x < pos.x).min(pts.len() - 1);
        let i = if i > 0 && (pts[i - 1].x - pos.x).abs() < (pts[i].x - pos.x).abs() { i - 1 } else { i };
        p.circle_filled(pts[i], 3.5, line);
        p.line_segment([Pos2::new(pts[i].x, rect.top()), Pos2::new(pts[i].x, rect.bottom())], Stroke::new(1.0, grid));
        resp.on_hover_text_at_pointer(format!("{}\n{}", when(points[i].0), points[i].1));
    }
}

pub fn on_reply(st: &mut State, inst: &mut Instance, cx: &mut Cx, id: ReqId, result: &Result<Reply, CoreError>) {
    if st.info_req == Some(id) {
        st.info_req = None;
        match result {
            Ok(Reply::Value(v)) => {
                for (key, val) in resp::pairs(v) {
                    let n = resp::number(val).unwrap_or(0.0) as i64;
                    match key.as_str() {
                        "totalSamples" => st.total = n,
                        "firstTimestamp" => st.first = n,
                        "lastTimestamp" => st.last = n,
                        "retentionTime" => st.retention = n,
                        "labels" => {
                            st.labels = resp::items(val)
                                .iter()
                                .filter_map(|l| {
                                    let l = resp::items(l);
                                    Some((resp::text(l.first()?), resp::text(l.get(1)?)))
                                })
                                .collect();
                        }
                        _ => {}
                    }
                }
                st.bucket = bucket_for(st.total, st.first, st.last);
                let op = match st.bucket {
                    Some(b) => resp::exec(&["TS.RANGE", &st.key, "-", "+", "AGGREGATION", "avg", &b.to_string()]),
                    None => resp::exec(&["TS.RANGE", &st.key, "-", "+"]),
                };
                st.range_req = Some(inst.send(Module::Content, op));
            }
            Ok(_) => st.loaded = true,
            Err(e) => {
                st.loaded = true;
                cx.alert(e.to_string());
            }
        }
    } else if st.range_req == Some(id) {
        st.range_req = None;
        st.loaded = true;
        match result {
            Ok(Reply::Value(v)) => st.points = parse_range(v),
            Ok(_) => {}
            Err(e) => cx.alert(e.to_string()),
        }
    } else if st.add_req == Some(id) {
        st.add_req = None;
        match result {
            Ok(_) => {
                inst.content_version += 1;
                st.load(inst);
            }
            Err(e) => cx.alert(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsampling_bucket() {
        assert_eq!(bucket_for(500, 0, 10_000), None);
        assert_eq!(bucket_for(1000, 0, 10_000), None);
        // A million samples over 1000 s: one point per second.
        assert_eq!(bucket_for(1_000_000, 0, 1_000_000), Some(1000));
        // Never a zero bucket.
        assert_eq!(bucket_for(5000, 0, 10), Some(1));
    }

    #[test]
    fn parses_range() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let v = Value::Array(vec![Value::Array(vec![Value::Int(1000), b("1.5")]), Value::Array(vec![Value::Int(2000), Value::Double(2.5)])]);
        assert_eq!(parse_range(&v), [(1000, 1.5), (2000, 2.5)]);
        assert!(parse_range(&Value::Nil).is_empty());
    }
}

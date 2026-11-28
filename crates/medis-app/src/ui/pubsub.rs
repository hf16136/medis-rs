//! Pub/Sub tab: subscribe to channels or patterns, watch the messages, publish one.
//!
//! Uses the worker's dedicated pub/sub connection (`Op::PubSubStart` / `Op::PubSubStop`), the
//! same one the terminal's `SUBSCRIBE` uses, so only one of the two listens at a time.

use std::collections::VecDeque;

use egui::{Align, Layout, RichText};
use egui_extras::{Column, TableBuilder};
use medis_core::worker::{Op, StreamKind};
use medis_core::{Evt, ReqId};

use crate::instance::{Cx, Instance, Module};
use crate::ui::theme::primary_button;

/// Messages kept (older ones are dropped).
const KEEP: usize = 2000;

struct Message {
    time: String,
    channel: String,
    payload: String,
}

pub struct PubSubState {
    /// Channels / patterns to listen to, separated by spaces or commas.
    targets: String,
    listening: bool,
    start_req: Option<ReqId>,
    messages: VecDeque<Message>,
    total: u64,
    channel: String,
    message: String,
    publish_req: Option<ReqId>,
    /// Receivers of the last publish.
    delivered: Option<i64>,
}

impl Default for PubSubState {
    fn default() -> Self {
        Self {
            targets: "*".into(),
            listening: false,
            start_req: None,
            messages: VecDeque::new(),
            total: 0,
            channel: String::new(),
            message: String::new(),
            publish_req: None,
            delivered: None,
        }
    }
}

/// Splits the input into exact channels and glob patterns (anything with `*`, `?` or `[`).
pub fn split_targets(input: &str) -> (Vec<String>, Vec<String>) {
    let mut channels = Vec::new();
    let mut patterns = Vec::new();
    for t in input.split([' ', ',', '\n']).map(str::trim).filter(|t| !t.is_empty()) {
        if t.contains(['*', '?', '[']) {
            patterns.push(t.to_string());
        } else {
            channels.push(t.to_string());
        }
    }
    (channels, patterns)
}

pub fn show(ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    let pal = cx.pal;
    let mut start = false;
    let mut stop = false;
    let mut publish = false;
    let st = &mut inst.pubsub;

    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Listen to:").color(pal.text_dim));
            let busy = st.start_req.is_some();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if st.listening {
                    if ui.button("Stop").clicked() {
                        stop = true;
                    }
                } else if ui.add_enabled(!busy, primary_button(&pal, "Subscribe")).clicked() {
                    start = true;
                }
                if ui.button("Clear").clicked() {
                    st.messages.clear();
                    st.total = 0;
                }
                let r = ui.add_enabled(
                    !st.listening,
                    egui::TextEdit::singleline(&mut st.targets)
                        .hint_text("channels or patterns, e.g. orders news:*")
                        .desired_width(ui.available_width()),
                );
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !st.listening {
                    start = true;
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Publish:").color(pal.text_dim));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can = !st.channel.trim().is_empty() && st.publish_req.is_none();
                if ui.add_enabled(can, egui::Button::new("Publish")).clicked() {
                    publish = true;
                }
                if let Some(n) = st.delivered {
                    ui.label(RichText::new(format!("{n} received")).size(12.0).color(pal.text_dim));
                }
                let w = ui.available_width();
                ui.add(egui::TextEdit::singleline(&mut st.message).hint_text("message").desired_width(w * 0.62));
                ui.add(egui::TextEdit::singleline(&mut st.channel).hint_text("channel").desired_width(ui.available_width()));
            });
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(2.0);

        let status = if st.listening {
            format!("Listening. {} messages", st.total)
        } else if st.total > 0 {
            format!("Stopped. {} messages", st.total)
        } else {
            "Not listening.".to_string()
        };
        ui.label(RichText::new(status).size(12.0).color(pal.text_dim));
        ui.add_space(2.0);

        let n = st.messages.len();
        TableBuilder::new(ui)
            .id_salt(("pubsub", inst.id))
            .striped(true)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(80.0))
            .column(Column::initial(180.0).resizable(true).clip(true))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for title in ["time", "channel", "message"] {
                    h.col(|ui| {
                        ui.label(RichText::new(title).color(pal.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, n, |mut row| {
                    let m = &st.messages[row.index()];
                    row.col(|ui| {
                        ui.label(RichText::new(&m.time).size(12.0).color(pal.text_dim));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(&m.channel).monospace().size(12.0)).truncate());
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(&m.payload).monospace().size(12.0)).truncate()).on_hover_text(&m.payload);
                    });
                });
            });
    });

    if start {
        let (channels, patterns) = split_targets(&inst.pubsub.targets);
        if channels.is_empty() && patterns.is_empty() {
            cx.alert("Enter at least one channel or pattern.");
        } else {
            inst.pubsub.start_req = Some(inst.send(Module::PubSub, Op::PubSubStart { channels, patterns }));
        }
    }
    if stop {
        inst.pubsub.listening = false;
        inst.send(Module::PubSub, Op::PubSubStop);
    }
    if publish {
        let args = vec![b"PUBLISH".to_vec(), inst.pubsub.channel.trim().as_bytes().to_vec(), inst.pubsub.message.as_bytes().to_vec()];
        inst.pubsub.publish_req = Some(inst.send(Module::PubSub, Op::Exec(args)));
    }
}

pub fn handle_evt(inst: &mut Instance, cx: &mut Cx, evt: &Evt) {
    let st = &mut inst.pubsub;
    match evt {
        Evt::Reply { id, result } if st.start_req == Some(*id) => {
            st.start_req = None;
            match result {
                Ok(_) => st.listening = true,
                Err(e) => cx.alert(e.to_string()),
            }
        }
        Evt::Reply { id, result } if st.publish_req == Some(*id) => {
            st.publish_req = None;
            match result {
                Ok(medis_core::Reply::Value(medis_core::redis::Value::Int(n))) => st.delivered = Some(*n),
                Ok(_) => {}
                Err(e) => cx.alert(e.to_string()),
            }
        }
        Evt::PubSub(m) if st.listening => {
            st.total += 1;
            st.messages.push_back(Message {
                time: chrono::Local::now().format("%H:%M:%S").to_string(),
                channel: m.channel.clone(),
                payload: String::from_utf8_lossy(&m.payload).into_owned(),
            });
            while st.messages.len() > KEEP {
                st.messages.pop_front();
            }
        }
        Evt::StreamEnded { kind: StreamKind::PubSub, error } if st.listening => {
            st.listening = false;
            if let Some(e) = error {
                cx.alert(format!("The subscription ended: {e}"));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_channels_and_patterns() {
        let (c, p) = split_targets("orders, news:*  user.? plain");
        assert_eq!(c, ["orders", "plain"]);
        assert_eq!(p, ["news:*", "user.?"]);
        assert_eq!(split_targets("  "), (vec![], vec![]));
    }
}

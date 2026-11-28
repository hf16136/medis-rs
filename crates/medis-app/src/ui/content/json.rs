//! RedisJSON view (type `ReJSON-RL`): the document fills the pane, like a string.
//!
//! Load: `JSON.GET key`. Save: `JSON.SET key $ <text>`; the server validates the JSON.

use medis_core::redis::Value;
use medis_core::worker::Op;
use medis_core::{CoreError, Reply, ReqId};

use crate::instance::{Cx, Instance, Module};
use crate::ui::editor;

pub struct State {
    pub key: String,
    load: Option<ReqId>,
    save: Option<(ReqId, Vec<u8>)>,
    loaded: bool,
}

impl State {
    pub fn new(key: String, _len: u64) -> Self {
        Self { key, load: None, save: None, loaded: false }
    }
}

fn exec(parts: &[&[u8]]) -> Op {
    Op::Exec(parts.iter().map(|p| p.to_vec()).collect())
}

pub fn start(st: &mut State, inst: &mut Instance, _cx: &mut Cx) {
    st.load = Some(inst.send(Module::Content, exec(&[b"JSON.GET", st.key.as_bytes()])));
}

pub fn show(st: &mut State, ui: &mut egui::Ui, inst: &mut Instance, cx: &mut Cx) {
    if !st.loaded {
        ui.centered_and_justified(|ui| ui.spinner());
        return;
    }
    let Some(bytes) = editor::show(ui, inst, cx) else { return };
    if st.save.is_some() {
        return;
    }
    let id = inst.send(Module::Content, exec(&[b"JSON.SET", st.key.as_bytes(), b"$", &bytes]));
    st.save = Some((id, bytes));
}

pub fn on_reply(st: &mut State, inst: &mut Instance, cx: &mut Cx, id: ReqId, result: &Result<Reply, CoreError>) {
    if st.load == Some(id) {
        st.load = None;
        match result {
            Ok(Reply::Value(v)) => {
                st.loaded = true;
                let bytes = match v {
                    Value::BulkString(b) => b.clone(),
                    Value::SimpleString(s) => s.clone().into_bytes(),
                    _ => Vec::new(),
                };
                editor::load(&mut inst.editor, Some(bytes));
            }
            Ok(_) => {}
            Err(e) => cx.alert(e.message.clone()),
        }
        return;
    }
    if st.save.as_ref().is_some_and(|(sid, _)| *sid == id) {
        let Some((_, bytes)) = st.save.take() else { return };
        match result {
            Ok(_) => {
                editor::mark_saved(&mut inst.editor, bytes);
                inst.content_version += 1;
            }
            Err(e) => cx.alert(format!("Redis save failed: {}", e.message)),
        }
    }
}

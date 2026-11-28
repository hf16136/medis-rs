//! Headless GUI smoke tests (egui_kittest) against a live Redis.
//!
//! Gated on `MEDIS_TEST_REDIS=redis://host:port`; each test returns early when it is unset.

use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};

use crate::app::MedisApp;

pub(crate) fn redis_addr() -> Option<(String, String)> {
    let url = std::env::var("MEDIS_TEST_REDIS").ok()?;
    let hp = url.strip_prefix("redis://").unwrap_or(&url).trim_end_matches('/');
    let (h, p) = hp.rsplit_once(':')?;
    Some((h.to_string(), p.to_string()))
}

fn make_harness() -> Harness<'static, MedisApp> {
    make_harness_sized(egui::Vec2::new(1100.0, 700.0), false)
}

pub(crate) fn make_harness_sized(size: egui::Vec2, render: bool) -> Harness<'static, MedisApp> {
    medis_core::install_crypto_provider();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().unwrap();
    let dir = std::env::temp_dir().join(format!("medis-smoke-{}", uuid::Uuid::new_v4().simple()));
    let storage = medis_core::storage::Storage::new(dir);
    let mut builder = Harness::builder().with_size(size).with_accessibility_check(false);
    if render {
        builder = builder.wgpu();
    }
    builder.build_eframe(move |cc| MedisApp::with_storage(&cc.egui_ctx, rt, storage))
}


const TIMEOUT: Duration = Duration::from_secs(10);

/// Steps the harness until `cond` holds (or the timeout), sleeping between frames so the async
/// worker can answer. Returns whether the condition was met.
pub(crate) fn wait_for(h: &mut Harness<'_, MedisApp>, what: &str, mut cond: impl FnMut(&Harness<'_, MedisApp>) -> bool) -> bool {
    let start = Instant::now();
    loop {
        h.step();
        if cond(h) {
            return true;
        }
        if start.elapsed() > TIMEOUT {
            println!("timed out waiting for: {what}");
            dump_tree(h);
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn dump_tree(h: &Harness<'_, MedisApp>) {
    fn walk(n: &egui_kittest::Node<'_>, d: usize) {
        let a = n.accesskit_node();
        println!("{}{:?} label={:?} value={:?}", "  ".repeat(d), a.role(), a.label(), a.value());
        for c in n.children() {
            walk(&c, d + 1);
        }
    }
    walk(&h.root(), 0);
}


/// Is there any node whose label (or, for text labels, value) contains `text`?
pub(crate) fn has(h: &Harness<'_, MedisApp>, text: &str) -> bool {
    h.query_all_by_label_contains(text).next().is_some()
}

pub(crate) fn expect(h: &mut Harness<'_, MedisApp>, text: &str) {
    assert!(wait_for(h, text, |h| has(h, text)), "\"{text}\" never appeared");
}

fn expect_gone(h: &mut Harness<'_, MedisApp>, text: &str) {
    assert!(wait_for(h, &format!("{text} to disappear"), |h| !has(h, text)), "\"{text}\" never went away");
}

/// Types into the widget that currently has keyboard focus.
fn type_focused(h: &mut Harness<'_, MedisApp>, text: &str) {
    h.event(egui::Event::Text(text.to_string()));
    h.step();
}

pub(crate) fn press(h: &mut Harness<'_, MedisApp>, key: egui::Key) {
    h.key_press(key);
    h.step();
    h.step();
}

/// Replaces the text of the `n`-th single-line text input.
pub(crate) fn set_text_input(h: &mut Harness<'_, MedisApp>, n: usize, text: &str) {
    {
        let inputs: Vec<_> = h.query_all_by_role(Role::TextInput).collect();
        inputs[n].focus();
    }
    h.step();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(h, text);
}

pub(crate) fn connect(h: &mut Harness<'_, MedisApp>, host: &str, port: &str) {
    h.run();
    set_text_input(h, 0, host);
    set_text_input(h, 1, port);
    h.get_by_label("Connect").click();
    h.step();
}

/// Starts an app and connects to the test server; waits for the connected UI.
pub(crate) fn connected() -> Option<Harness<'static, MedisApp>> {
    connected_sized(egui::Vec2::new(1100.0, 700.0), false)
}

pub(crate) fn connected_sized(size: egui::Vec2, render: bool) -> Option<Harness<'static, MedisApp>> {
    let Some((host, port)) = redis_addr() else {
        eprintln!("MEDIS_TEST_REDIS is not set; skipping the GUI smoke test");
        return None;
    };
    let mut h = make_harness_sized(size, render);
    connect(&mut h, &host, &port);
    expect(&mut h, "Keys: ");
    Some(h)
}

/// Filters the key list with `pattern` (the first text input of the connected UI) and waits
/// for `key` to show up. The first key of a fresh scan is selected automatically.
pub(crate) fn filter_to(h: &mut Harness<'_, MedisApp>, pattern: &str, key: &str) {
    set_text_input(h, 0, pattern);
    press(h, egui::Key::Enter);
    expect(h, key);
}

pub(crate) fn select_key(h: &mut Harness<'_, MedisApp>, key: &str) {
    filter_to(h, key, key);
    h.get_by_label(key).click();
    h.step();
}

pub(crate) fn open_tab(h: &mut Harness<'_, MedisApp>, tab: &str) {
    h.get_by_role_and_label(Role::Tab, tab).click();
    h.step();
}

#[test]
fn a_connect_and_browse() {
    let Some(mut h) = connected() else { return };
    // The connect form is gone; the key browser has the key count and the DB selector.
    assert!(!has(&h, "Quick Connect"));
    expect(&mut h, "DB:");
    assert!(h.query_all_by_role(Role::ComboBox).next().is_some(), "no DB selector");
    // Wait for the INFO reply: the db shows its key count, e.g. `0 (1509)`.
    assert!(wait_for(&mut h, "db key count", |h| {
        h.query_all_by_role(Role::ComboBox).any(|n| n.accesskit_node().value().is_some_and(|v| v.contains('(')))
    }));
    // The key list lists keys; "greeting" is one of them.
    filter_to(&mut h, "greeting", "greeting");
}

#[test]
fn b_select_keys_of_each_type() {
    let Some(mut h) = connected() else { return };

    select_key(&mut h, "greeting");
    // The string editor shows the value.
    assert!(
        wait_for(&mut h, "hello world in editor", |h| {
            h.query_all_by_role(Role::MultilineTextInput)
                .any(|n| n.accesskit_node().value().is_some_and(|v| v.contains("hello world")))
        }),
        "editor did not show the string value"
    );

    select_key(&mut h, "user:1");
    expect(&mut h, "email");

    select_key(&mut h, "tags");
    expect(&mut h, "rust");
}

#[test]
fn c_terminal() {
    let Some(mut h) = connected() else { return };
    open_tab(&mut h, "Terminal");
    h.run();
    // The terminal input takes the focus when the tab opens.
    type_focused(&mut h, "PING");
    press(&mut h, egui::Key::Enter);
    expect(&mut h, "PONG");

    type_focused(&mut h, "SET smoke:t 1");
    press(&mut h, egui::Key::Enter);
    expect(&mut h, "OK");

    type_focused(&mut h, "GET smoke:t");
    press(&mut h, egui::Key::Enter);
    // The echoed `redis> GET smoke:t` line is already there; the reply is a row that is exactly `1`.
    assert!(wait_for(&mut h, "GET reply", |h| h.query_all_by_label("1").next().is_some()), "GET reply never appeared");

    type_focused(&mut h, "DEL smoke:t");
    press(&mut h, egui::Key::Enter);
    // Integer replies print bare, so now there are two rows that are exactly `1` (GET and DEL).
    assert!(
        wait_for(&mut h, "DEL reply", |h| h.query_all_by_label("1").count() >= 2),
        "DEL reply never appeared"
    );
}

#[test]
fn d_config_tab() {
    let Some(mut h) = connected() else { return };
    open_tab(&mut h, "Config");
    expect(&mut h, "maxmemory");
}

#[test]
fn e_pattern_filters_keys() {
    let Some(mut h) = connected() else { return };
    filter_to(&mut h, "greeting", "greeting");
    set_text_input(&mut h, 0, "bulk:key:1*");
    press(&mut h, egui::Key::Enter);
    expect_gone(&mut h, "greeting");
    expect(&mut h, "bulk:key:1");
    // A pattern without matches empties the list.
    set_text_input(&mut h, 0, "smoke:nothing:*");
    press(&mut h, egui::Key::Enter);
    // ("No keys found" is painted without an AccessKit node, so check that no key row is left.)
    assert!(
        wait_for(&mut h, "empty key list", |h| h.query_all_by_role(Role::ListBoxOption).next().is_none()),
        "the key list was not emptied"
    );
}

#[test]
fn f_bad_port_shows_an_error() {
    if redis_addr().is_none() {
        eprintln!("MEDIS_TEST_REDIS is not set; skipping the GUI smoke test");
        return;
    }
    let mut h = make_harness();
    connect(&mut h, "127.0.0.1", "1");
    // The failed connect opens an alert dialog with an OK button.
    assert!(wait_for(&mut h, "alert", |h| h.query_all_by_label("OK").next().is_some()), "no error alert");
    h.get_by_label("OK").click();
    h.step();
    // Back on the connect form, still alive.
    expect(&mut h, "Quick Connect");
    assert!(h.query_all_by_label("Connect").next().is_some());
}

#[test]
fn g_list_view() {
    let Some(mut h) = connected() else { return };
    select_key(&mut h, "queue:jobs");
    expect(&mut h, "job1");
}

#[test]
fn h_zset_view() {
    let Some(mut h) = connected() else { return };
    select_key(&mut h, "leaderboard");
    expect(&mut h, "alice");
}

#[test]
fn theme_toggle_flips_light_and_dark() {
    let mut h = make_harness();
    h.run();
    h.ctx.set_theme(egui::ThemePreference::Light);
    h.run();
    h.get_by_label("Switch to dark theme").click();
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Dark);
    expect(&mut h, "Switch to light theme");
    h.get_by_label("Switch to light theme").click();
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    expect(&mut h, "Switch to dark theme");

    // Optional: render both states for a human to look at.
    if let Ok(dir) = std::env::var("MEDIS_SHOTS_DIR") {
        let mut h = make_harness_sized(egui::Vec2::new(900.0, 560.0), true);
        for (name, pref) in [("theme-light", egui::ThemePreference::Light), ("theme-dark", egui::ThemePreference::Dark)] {
            h.ctx.set_theme(pref);
            h.run();
            std::fs::create_dir_all(&dir).unwrap();
            h.render().expect("render failed").save(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
        }
        // The connected screen has its own switch, in the main tab bar.
        if let Some(mut h) = connected_sized(egui::Vec2::new(1000.0, 560.0), true) {
            h.ctx.set_theme(egui::ThemePreference::Light);
            h.run();
            h.get_by_label("Switch to dark theme").click();
            h.run();
            assert_eq!(h.ctx.theme(), egui::Theme::Dark);
            h.render().expect("render failed").save(std::path::Path::new(&dir).join("theme-connected-dark.png")).unwrap();
        }
    }
}

#[test]
fn theme_choice_carries_over_to_new_windows() {
    medis_core::install_crypto_provider();
    let dir = std::env::temp_dir().join(format!("medis-theme-{}", uuid::Uuid::new_v4().simple()));
    let open = |dir: std::path::PathBuf| {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(1).build().unwrap();
        let storage = medis_core::storage::Storage::new(dir);
        Harness::builder()
            .with_size(egui::Vec2::new(900.0, 560.0))
            .with_accessibility_check(false)
            .build_eframe(move |cc| MedisApp::with_storage(&cc.egui_ctx, rt, storage))
    };

    let mut first = open(dir.clone());
    first.run();
    first.ctx.set_theme(egui::ThemePreference::Light);
    first.run();
    first.get_by_label("Switch to dark theme").click();
    first.run();
    assert_eq!(first.ctx.theme(), egui::Theme::Dark);

    // A new window is a new process on the same storage: it starts dark.
    let mut second = open(dir.clone());
    second.run();
    assert_eq!(second.ctx.options(|o| o.theme_preference), egui::ThemePreference::Dark);

    // Switching back in the new window reaches the first one too.
    second.get_by_label("Switch to light theme").click();
    second.run();
    // Other windows are checked about once a second (of egui time, which the harness advances
    // per frame).
    for _ in 0..90 {
        first.step();
    }
    assert_eq!(first.ctx.options(|o| o.theme_preference), egui::ThemePreference::Light);
    let _ = std::fs::remove_dir_all(dir);
}

// ---- v0.2 features -----------------------------------------------------------------------------

/// A blocking client on the test server, for seeding keys a test owns.
fn side_client() -> Option<medis_core::redis::Connection> {
    let (host, port) = redis_addr()?;
    medis_core::redis::Client::open(format!("redis://{host}:{port}/")).ok()?.get_connection().ok()
}

fn side(conn: &mut medis_core::redis::Connection, parts: &[&str]) {
    let mut cmd = medis_core::redis::cmd(parts[0]);
    for p in &parts[1..] {
        cmd.arg(*p);
    }
    let _: medis_core::redis::Value = cmd.query(conn).expect("seed command");
}

/// Saves a screenshot when `MEDIS_SHOTS_DIR` is set (the harness must have been built to render).
fn shot(h: &mut Harness<'_, MedisApp>, name: &str) {
    if let Ok(dir) = std::env::var("MEDIS_SHOTS_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        h.run();
        h.render().expect("render failed").save(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
    }
}

fn rendering() -> bool {
    std::env::var("MEDIS_SHOTS_DIR").is_ok()
}

#[test]
fn k_tree_view_groups_keys() {
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    filter_to(&mut h, "bulk:key:*", "bulk:key:1");
    h.get_by_label("Show keys as a tree").click();
    h.run();
    // Thirty keys collapse into one folder; the keys are hidden until it is opened.
    expect(&mut h, "Folder bulk:");
    expect_gone(&mut h, "bulk:key:1");
    h.get_by_label("Folder bulk:").click();
    h.run();
    h.get_by_label("Folder bulk:key:").click();
    h.run();
    expect(&mut h, "bulk:key:1");
    shot(&mut h, "tree-view");
    // Back to the flat list (the choice is saved in the settings; restore it for other tests).
    h.get_by_label("Show keys as a flat list").click();
    h.run();
    expect(&mut h, "Show keys as a tree");
    expect_gone(&mut h, "Folder bulk:");
}

#[test]
fn l_stream_view() {
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:stream:{}", uuid::Uuid::new_v4().simple());
    side(&mut conn, &["XADD", &key, "1-1", "type", "signup", "user", "alice"]);
    side(&mut conn, &["XADD", &key, "2-1", "type", "login", "user", "bob"]);
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    select_key(&mut h, &key);
    // Newest first, and the newest entry's fields show as JSON in the (read-only) editor.
    expect(&mut h, "2-1");
    expect(&mut h, "1-1");
    assert!(
        wait_for(&mut h, "stream entry in editor", |h| {
            h.query_all_by_role(Role::MultilineTextInput)
                .any(|n| n.accesskit_node().value().is_some_and(|v| v.contains("login") && v.contains("bob")))
        }),
        "the entry's fields never showed"
    );
    expect(&mut h, "Read-only");
    expect(&mut h, "Entries: 2");
    shot(&mut h, "stream-view");
    side(&mut conn, &["DEL", &key]);
}

#[test]
fn m_select_all_and_bulk_delete() {
    let Some(mut conn) = side_client() else { return };
    let prefix = format!("smoke:bulkdel:{}:", uuid::Uuid::new_v4().simple());
    for i in 0..4 {
        side(&mut conn, &["SET", &format!("{prefix}{i}"), "x"]);
    }
    let Some(mut h) = connected() else { return };
    let first = format!("{prefix}0");
    filter_to(&mut h, &format!("{prefix}*"), &first);
    h.get_by_label(&first).click();
    h.step();
    h.step();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    h.step();
    press(&mut h, egui::Key::Delete);
    expect(&mut h, "Delete 4 keys?");
    h.get_by_label("Delete").click();
    h.step();
    expect_gone(&mut h, &first);
    let left: Vec<String> = medis_core::redis::cmd("KEYS").arg(format!("{prefix}*")).query(&mut conn).unwrap();
    assert!(left.is_empty(), "keys left on the server: {left:?}");
}

#[test]
fn n_compressed_and_base64_values() {
    let Some(mut h) = connected() else { return };
    let editor_has = |h: &Harness<'_, MedisApp>, text: &str| {
        h.query_all_by_role(Role::MultilineTextInput).any(|n| n.accesskit_node().value().is_some_and(|v| v.contains(text)))
    };
    select_key(&mut h, "blob:gz");
    assert!(wait_for(&mut h, "decompressed value", |h| editor_has(h, "stored gzip-compressed")), "gzip value was not decompressed");
    // Base64 text is offered decoded, but opens as the raw text it is.
    select_key(&mut h, "token:b64");
    assert!(wait_for(&mut h, "raw base64", |h| editor_has(h, "eyJ1c2VyIjoi")), "base64 value did not show");
}

#[test]
fn o_pubsub_tab_receives_messages() {
    let Some(mut conn) = side_client() else { return };
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    open_tab(&mut h, "Pub/Sub");
    h.run();
    expect(&mut h, "Not listening.");
    h.get_by_label("Subscribe").click();
    expect(&mut h, "Listening. 0 messages");
    side(&mut conn, &["PUBLISH", "smoke:news", "hello subscribers"]);
    expect(&mut h, "hello subscribers");
    expect(&mut h, "smoke:news");
    shot(&mut h, "pubsub");
    h.get_by_label("Stop").click();
    expect(&mut h, "Stopped. 1 messages");
}

#[test]
fn p_analysis_tab() {
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    filter_to(&mut h, "bulk:key:*", "bulk:key:1");
    open_tab(&mut h, "Analysis");
    h.run();
    expect(&mut h, "Slow Log");
    h.get_by_label("Memory").click();
    h.run();
    let button = h
        .query_all_by_role(Role::Button)
        .find(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Analyze ")))
        .expect("analyze button");
    button.click();
    expect(&mut h, "BY PREFIX");
    expect(&mut h, "bulk:*");
    expect(&mut h, "BIGGEST KEYS");
    shot(&mut h, "analysis-memory");
}

#[test]
fn q_read_only_connection() {
    let Some((host, port)) = redis_addr() else { return };
    let mut h = make_harness();
    h.run();
    h.get_by_label("Refuse commands that change data").click();
    connect(&mut h, &host, &port);
    expect(&mut h, "Keys: ");
    expect(&mut h, "READ-ONLY");
    open_tab(&mut h, "Terminal");
    h.run();
    type_focused(&mut h, "SET smoke:readonly 1");
    press(&mut h, egui::Key::Enter);
    expect(&mut h, "This connection is read-only");
    type_focused(&mut h, "PING");
    press(&mut h, egui::Key::Enter);
    expect(&mut h, "PONG");
}

#[test]
fn r_connect_form_has_new_options() {
    let mut h = make_harness_sized(egui::Vec2::new(900.0, 760.0), rendering());
    h.run();
    h.get_by_label("The host above is a Sentinel").click();
    h.run();
    expect(&mut h, "Master Name:");
    h.get_by_label("Color red").click();
    h.run();
    shot(&mut h, "connect-form");
}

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
    settle(h);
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
    settle(&mut h);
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
    settle(&mut h);
    h.ctx.set_theme(egui::ThemePreference::Light);
    settle(&mut h);
    h.get_by_label("Switch to dark theme").click();
    settle(&mut h);
    assert_eq!(h.ctx.theme(), egui::Theme::Dark);
    expect(&mut h, "Switch to light theme");
    h.get_by_label("Switch to light theme").click();
    settle(&mut h);
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    expect(&mut h, "Switch to dark theme");

    // Optional: render both states for a human to look at.
    if let Some(dir) = shots_dir() {
        let mut h = make_harness_sized(egui::Vec2::new(900.0, 560.0), true);
        for (name, pref) in [("theme-light", egui::ThemePreference::Light), ("theme-dark", egui::ThemePreference::Dark)] {
            h.ctx.set_theme(pref);
            settle(&mut h);
            std::fs::create_dir_all(&dir).unwrap();
            h.render().expect("render failed").save(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
        }
        // The connected screen has its own switch, in the main tab bar.
        if let Some(mut h) = connected_sized(egui::Vec2::new(1000.0, 560.0), true) {
            h.ctx.set_theme(egui::ThemePreference::Light);
            settle(&mut h);
            h.get_by_label("Switch to dark theme").click();
            settle(&mut h);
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
    settle(&mut first);
    first.ctx.set_theme(egui::ThemePreference::Light);
    settle(&mut first);
    first.get_by_label("Switch to dark theme").click();
    settle(&mut first);
    assert_eq!(first.ctx.theme(), egui::Theme::Dark);

    // A new window is a new process on the same storage: it starts dark.
    let mut second = open(dir.clone());
    settle(&mut second);
    assert_eq!(second.ctx.options(|o| o.theme_preference), egui::ThemePreference::Dark);

    // Switching back in the new window reaches the first one too.
    second.get_by_label("Switch to light theme").click();
    settle(&mut second);
    // Other windows are checked about once a second (of egui time, which the harness advances
    // per frame).
    for _ in 0..90 {
        first.step();
    }
    assert_eq!(first.ctx.options(|o| o.theme_preference), egui::ThemePreference::Light);
    let _ = std::fs::remove_dir_all(dir);
}

// ---- v0.2 features -----------------------------------------------------------------------------

/// Runs a few frames. Unlike `Harness::run` this never fails because the app keeps repainting
/// (a scan in progress, a spinner), which depends on timing.
fn settle(h: &mut Harness<'_, MedisApp>) {
    for _ in 0..4 {
        h.step();
    }
}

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
    if let Some(dir) = shots_dir() {
        std::fs::create_dir_all(&dir).unwrap();
        settle(h);
        h.render().expect("render failed").save(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
    }
}

/// Where to save screenshots: `MEDIS_SHOTS_DIR`, when set and not empty.
fn shots_dir() -> Option<String> {
    std::env::var("MEDIS_SHOTS_DIR").ok().filter(|d| !d.is_empty())
}

fn rendering() -> bool {
    shots_dir().is_some()
}

#[test]
fn k_tree_view_groups_keys() {
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    filter_to(&mut h, "bulk:key:*", "bulk:key:1");
    h.get_by_label("Show keys as a tree").click();
    settle(&mut h);
    // Thirty keys collapse into one folder; the keys are hidden until it is opened.
    expect(&mut h, "Folder bulk:");
    expect_gone(&mut h, "bulk:key:1");
    h.get_by_label("Folder bulk:").click();
    settle(&mut h);
    h.get_by_label("Folder bulk:key:").click();
    settle(&mut h);
    expect(&mut h, "bulk:key:1");
    shot(&mut h, "tree-view");
    // Back to the flat list (the choice is saved in the settings; restore it for other tests).
    h.get_by_label("Show keys as a flat list").click();
    settle(&mut h);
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
    expect_server_keys(&mut conn, &prefix, &[]);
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
    settle(&mut h);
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
    settle(&mut h);
    expect(&mut h, "Slow Log");
    h.get_by_label("Memory").click();
    settle(&mut h);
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
    settle(&mut h);
    h.get_by_label("Refuse commands that change data").click();
    connect(&mut h, &host, &port);
    expect(&mut h, "Keys: ");
    expect(&mut h, "READ-ONLY");
    open_tab(&mut h, "Terminal");
    settle(&mut h);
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
    settle(&mut h);
    h.get_by_label("The host above is a Sentinel").click();
    settle(&mut h);
    expect(&mut h, "Master Name:");
    h.get_by_label("Color red").click();
    settle(&mut h);
    shot(&mut h, "connect-form");
}

// ---- selection with modifiers, import / export ----------------------------------------------

/// Labels of the visible key rows starting with `prefix`, top to bottom.
fn rows_in_order(h: &Harness<'_, MedisApp>, prefix: &str) -> Vec<String> {
    let mut rows: Vec<(f32, String)> = h
        .query_all_by_label_contains(prefix)
        .filter_map(|n| {
            let label = n.accesskit_node().label()?;
            (label.starts_with(prefix) && n.accesskit_node().role() != Role::TextInput).then(|| (n.rect().top(), label))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.dedup_by(|a, b| a.1 == b.1);
    rows.into_iter().map(|r| r.1).collect()
}

fn server_keys(conn: &mut medis_core::redis::Connection, prefix: &str) -> Vec<String> {
    let mut keys: Vec<String> = medis_core::redis::cmd("KEYS").arg(format!("{prefix}*")).query(conn).unwrap();
    keys.sort();
    keys
}

/// Waits until the server holds exactly `want` under `prefix` (deletes run in the background).
fn expect_server_keys(conn: &mut medis_core::redis::Connection, prefix: &str, want: &[String]) {
    let mut want = want.to_vec();
    want.sort();
    let start = Instant::now();
    loop {
        let got = server_keys(conn, prefix);
        if got == want {
            return;
        }
        assert!(start.elapsed() < TIMEOUT, "keys on the server: {got:?}, expected {want:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn click_with(h: &mut Harness<'_, MedisApp>, label: &str, modifiers: egui::Modifiers) {
    h.get_by_label(label).click_modifiers(modifiers);
    h.step();
    h.step();
}

#[test]
fn s_ctrl_click_and_shift_click_select_keys() {
    let Some(mut conn) = side_client() else { return };
    let prefix = format!("smoke:sel:{}:", uuid::Uuid::new_v4().simple());
    for i in 0..6 {
        side(&mut conn, &["SET", &format!("{prefix}{i}"), "x"]);
    }
    let Some(mut h) = connected() else { return };
    filter_to(&mut h, &format!("{prefix}*"), &format!("{prefix}0"));
    let rows = rows_in_order(&h, &prefix);
    assert_eq!(rows.len(), 6, "rows: {rows:?}");

    // Ctrl/Cmd-click adds single rows: the 1st and the 4th.
    click_with(&mut h, &rows[0], egui::Modifiers::NONE);
    click_with(&mut h, &rows[3], egui::Modifiers::COMMAND);
    press(&mut h, egui::Key::Delete);
    expect(&mut h, "Delete 2 keys?");
    h.get_by_label("Delete").click();
    h.step();
    expect_gone(&mut h, &rows[3]);
    let want: Vec<String> = [1, 2, 4, 5].iter().map(|i| rows[*i].clone()).collect();
    expect_server_keys(&mut conn, &prefix, &want);

    // Ctrl/Cmd-click on a selected row takes it out again.
    let rows = rows_in_order(&h, &prefix);
    assert_eq!(rows.len(), 4);
    click_with(&mut h, &rows[0], egui::Modifiers::NONE);
    click_with(&mut h, &rows[1], egui::Modifiers::COMMAND);
    click_with(&mut h, &rows[2], egui::Modifiers::COMMAND);
    click_with(&mut h, &rows[1], egui::Modifiers::COMMAND);
    press(&mut h, egui::Key::Delete);
    expect(&mut h, "Delete 2 keys?");
    h.get_by_label("Cancel").click();
    h.step();
    h.step();

    // Shift-click selects the range: 1st to 3rd of the remaining four.
    click_with(&mut h, &rows[0], egui::Modifiers::NONE);
    click_with(&mut h, &rows[2], egui::Modifiers::SHIFT);
    press(&mut h, egui::Key::Delete);
    expect(&mut h, "Delete 3 keys?");
    h.get_by_label("Delete").click();
    h.step();
    expect_gone(&mut h, &rows[0]);
    expect_server_keys(&mut conn, &prefix, &[rows[3].clone()]);
    side(&mut conn, &["DEL", &rows[3]]);
}

#[test]
fn t_export_and_import_keys_through_the_menu() {
    use crate::ui::dialogs;
    let Some(mut conn) = side_client() else { return };
    let prefix = format!("smoke:xfer:{}:", uuid::Uuid::new_v4().simple());
    let (s, hkey, l) = (format!("{prefix}str"), format!("{prefix}hash"), format!("{prefix}list"));
    side(&mut conn, &["SET", &s, "kept exactly", "EX", "3600"]);
    side(&mut conn, &["HSET", &hkey, "name", "alice", "plan", "pro"]);
    side(&mut conn, &["RPUSH", &l, "a", "b", "c"]);
    let file = std::env::temp_dir().join(format!("medis-export-{}.json", uuid::Uuid::new_v4().simple()));

    let Some(mut h) = connected() else { return };
    filter_to(&mut h, &format!("{prefix}*"), &s);
    click_with(&mut h, &s, egui::Modifiers::NONE);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    h.step();

    // A cancelled dialog exports nothing.
    dialogs::set_test_path(None);
    h.get_by_label("More actions").click();
    h.step();
    h.step();
    h.get_by_label("Export 3 Selected Keys...").click();
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!has(&h, "Exported"));
    assert!(!file.exists());

    // Export to the chosen file.
    dialogs::set_test_path(Some(file.clone()));
    h.get_by_label("More actions").click();
    h.step();
    h.step();
    h.get_by_label("Export 3 Selected Keys...").click();
    expect(&mut h, "Exported 3 keys to");
    h.get_by_label("OK").click();
    h.step();
    h.step();
    let exported = medis_core::transfer::decode_keys(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut names: Vec<&str> = exported.iter().map(|k| k.key.as_str()).collect();
    names.sort();
    assert_eq!(names, [hkey.as_str(), l.as_str(), s.as_str()]);
    assert!(exported.iter().find(|k| k.key == s).unwrap().pttl > 0);

    // Lose the keys, then import the file.
    side(&mut conn, &["DEL", &s, &hkey, &l]);
    assert!(server_keys(&mut conn, &prefix).is_empty());
    h.get_by_label("More actions").click();
    h.step();
    h.step();
    h.get_by_label("Import Keys...").click();
    expect(&mut h, "Import 3 keys into this database?");
    h.get_by_label("Import").click();
    expect(&mut h, "Imported 3 keys.");
    h.get_by_label("OK").click();
    h.step();

    let get: String = medis_core::redis::cmd("GET").arg(&s).query(&mut conn).unwrap();
    assert_eq!(get, "kept exactly");
    let ttl: i64 = medis_core::redis::cmd("TTL").arg(&s).query(&mut conn).unwrap();
    assert!(ttl > 3000 && ttl <= 3600, "ttl {ttl}");
    let plan: String = medis_core::redis::cmd("HGET").arg(&hkey).arg("plan").query(&mut conn).unwrap();
    assert_eq!(plan, "pro");
    let items: Vec<String> = medis_core::redis::cmd("LRANGE").arg(&l).arg(0).arg(-1).query(&mut conn).unwrap();
    assert_eq!(items, ["a", "b", "c"]);
    // The list was reloaded and shows them again.
    expect(&mut h, &hkey);

    // Importing over existing keys reports the ones it skipped.
    h.get_by_label("More actions").click();
    h.step();
    h.step();
    h.get_by_label("Import Keys...").click();
    expect(&mut h, "Import 3 keys into this database?");
    h.get_by_label("Import").click();
    expect(&mut h, "Imported 0 keys. 3 could not be imported");

    // A file that is not an export is refused with a message.
    h.get_by_label("OK").click();
    h.step();
    h.step();
    std::fs::write(&file, "{\"hello\":1}").unwrap();
    h.get_by_label("More actions").click();
    h.step();
    h.step();
    h.get_by_label("Import Keys...").click();
    expect(&mut h, "Could not import");

    dialogs::set_test_path(None);
    side(&mut conn, &["DEL", &s, &hkey, &l]);
    let _ = std::fs::remove_file(&file);
}

#[test]
fn u_export_and_import_connections() {
    use crate::ui::dialogs;
    medis_core::install_crypto_provider();
    let dir = std::env::temp_dir().join(format!("medis-conns-{}", uuid::Uuid::new_v4().simple()));
    let storage = medis_core::storage::Storage::new(dir.clone());
    let mut fav = medis_core::ConnectionConfig::new_favorite();
    fav.name = "prod-cache".into();
    fav.host = "cache.internal".into();
    fav.password = "s3cret".into();
    fav.read_only = true;
    fav.color = "red".into();
    fav.sentinel.enabled = true;
    fav.sentinel.master_name = "mymaster".into();
    storage.create_favorite(fav).unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(1).build().unwrap();
    let app_storage = medis_core::storage::Storage::new(dir.clone());
    let mut h = Harness::builder()
        .with_size(egui::Vec2::new(900.0, 600.0))
        .with_accessibility_check(false)
        .build_eframe(move |cc| MedisApp::with_storage(&cc.egui_ctx, rt, app_storage));
    settle(&mut h);
    expect(&mut h, "Favorite prod-cache");

    let file = std::env::temp_dir().join(format!("medis-conns-{}.json", uuid::Uuid::new_v4().simple()));
    dialogs::set_test_path(Some(file.clone()));
    h.get_by_label("Import or export connections").click();
    h.step();
    h.step();
    h.get_by_label("Export Connections...").click();
    expect(&mut h, "Exported 1 connections to");
    h.get_by_label("OK").click();
    h.step();
    h.step();
    let exported = medis_core::transfer::decode_connections(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].name, "prod-cache");
    assert_eq!(exported[0].password, "s3cret");
    assert!(exported[0].read_only && exported[0].sentinel.enabled);
    assert_eq!(exported[0].color, "red");

    h.get_by_label("Import or export connections").click();
    h.step();
    h.step();
    h.get_by_label("Import Connections...").click();
    expect(&mut h, "Imported 1 connections.");
    let favs = storage.load_favorites();
    assert_eq!(favs.len(), 2);
    assert_ne!(favs[0].key, favs[1].key);
    assert!(favs.iter().all(|f| f.name == "prod-cache" && f.host == "cache.internal" && f.read_only));

    dialogs::set_test_path(None);
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_dir_all(dir);
}

// ---- RedisJSON and hash-field expiration, against a simulated newer server -------------------
//
// These need Redis 8 / Redis Stack (JSON) and Redis 7.4+ or Valkey 9+ (HPEXPIRE), which the test
// server may not be. `ModuleProxy` sits between the app and the real test server: it passes
// everything through, and answers the few newer commands itself the way the documentation says
// those servers do. That exercises the app's side (commands sent, replies parsed, dialogs)
// without claiming anything about a real newer server.

mod proxy {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct Shared {
        /// Key that reports the type `ReJSON-RL`, and its document.
        pub json_key: String,
        pub json_doc: String,
        /// `(key, field)` → PTTL in ms.
        pub field_ttl: HashMap<(String, String), i64>,
        /// Every command the proxy answered itself.
        pub log: Vec<Vec<String>>,
    }

    pub struct ModuleProxy {
        pub port: u16,
        pub shared: Arc<Mutex<Shared>>,
    }

    fn read_line(r: &mut impl BufRead) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        (r.read_until(b'\n', &mut line).ok()? > 0).then_some(line)
    }

    fn num(line: &[u8]) -> i64 {
        String::from_utf8_lossy(&line[1..]).trim().parse().unwrap_or(-1)
    }

    /// One whole RESP value (request or reply), as raw bytes.
    fn read_value(r: &mut impl BufRead) -> Option<Vec<u8>> {
        let mut out = read_line(r)?;
        match out[0] {
            b'$' | b'=' | b'!' => {
                let n = num(&out);
                if n >= 0 {
                    let mut body = vec![0; n as usize + 2];
                    r.read_exact(&mut body).ok()?;
                    out.extend(body);
                }
            }
            b'*' | b'~' | b'>' | b'%' => {
                let n = num(&out) * if out[0] == b'%' { 2 } else { 1 };
                for _ in 0..n.max(0) {
                    out.extend(read_value(r)?);
                }
            }
            _ => {}
        }
        Some(out)
    }

    /// The arguments of a request (`*n` of bulk strings).
    fn parse_args(raw: &[u8]) -> Vec<String> {
        let mut r = BufReader::new(raw);
        let Some(head) = read_line(&mut r) else { return vec![] };
        (0..num(&head).max(0))
            .filter_map(|_| {
                let len = num(&read_line(&mut r)?);
                let mut body = vec![0; len.max(0) as usize + 2];
                r.read_exact(&mut body).ok()?;
                body.truncate(len.max(0) as usize);
                Some(String::from_utf8_lossy(&body).into_owned())
            })
            .collect()
    }

    fn bulk(s: &str) -> Vec<u8> {
        format!("${}\r\n{s}\r\n", s.len()).into_bytes()
    }

    /// The proxy's own answer, or `None` to pass the command through.
    fn answer(shared: &Mutex<Shared>, args: &[String]) -> Option<Vec<u8>> {
        let cmd = args.first()?.to_ascii_uppercase();
        let mut s = shared.lock().unwrap();
        let key = args.get(1).cloned().unwrap_or_default();
        let reply = match cmd.as_str() {
            "TYPE" if key == s.json_key && !key.is_empty() => b"+ReJSON-RL\r\n".to_vec(),
            "JSON.GET" if key == s.json_key => bulk(&s.json_doc.clone()),
            "JSON.SET" if key == s.json_key && args.get(2).map(String::as_str) == Some("$") => {
                // Like the real module: refuse text that is not JSON.
                match serde_json::from_str::<serde_json::Value>(&args[3]) {
                    Ok(_) => {
                        s.json_doc = args[3].clone();
                        b"+OK\r\n".to_vec()
                    }
                    Err(_) => b"-ERR expected value at line 1 column 1\r\n".to_vec(),
                }
            }
            "HPTTL" | "HPERSIST" if args.get(2).map(|a| a.to_ascii_uppercase()) == Some("FIELDS".into()) => {
                let f = (key, args[4].clone());
                if cmd == "HPERSIST" {
                    s.field_ttl.insert(f, -1);
                    b"*1\r\n:1\r\n".to_vec()
                } else {
                    format!("*1\r\n:{}\r\n", s.field_ttl.get(&f).copied().unwrap_or(-1)).into_bytes()
                }
            }
            "HPEXPIRE" if args.get(3).map(|a| a.to_ascii_uppercase()) == Some("FIELDS".into()) => {
                let ms = args[2].parse().unwrap_or(0);
                s.field_ttl.insert((key, args[5].clone()), ms);
                b"*1\r\n:1\r\n".to_vec()
            }
            _ => return None,
        };
        s.log.push(args.to_vec());
        Some(reply)
    }

    fn serve(client: TcpStream, upstream: &str, shared: &Mutex<Shared>) -> Option<()> {
        let up = TcpStream::connect(upstream).ok()?;
        let (mut cw, mut uw) = (client.try_clone().ok()?, up.try_clone().ok()?);
        let (mut cr, mut ur) = (BufReader::new(client), BufReader::new(up));
        loop {
            let req = read_value(&mut cr)?;
            let reply = match answer(shared, &parse_args(&req)) {
                Some(r) => r,
                None => {
                    uw.write_all(&req).ok()?;
                    read_value(&mut ur)?
                }
            };
            cw.write_all(&reply).ok()?;
        }
    }

    impl ModuleProxy {
        /// Starts a proxy in front of `upstream` (`host:port`).
        pub fn start(upstream: String, shared: Shared) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let shared = Arc::new(Mutex::new(shared));
            let s2 = shared.clone();
            std::thread::spawn(move || {
                for client in listener.incoming().flatten() {
                    let (up, s3) = (upstream.clone(), s2.clone());
                    std::thread::spawn(move || serve(client, &up, &s3));
                }
            });
            Self { port, shared }
        }

        pub fn log(&self) -> Vec<Vec<String>> {
            self.shared.lock().unwrap().log.clone()
        }
    }
}

fn wait_until(what: &str, h: &mut Harness<'_, MedisApp>, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < TIMEOUT, "timed out waiting for {what}");
        h.step();
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn editor_text(h: &Harness<'_, MedisApp>) -> String {
    h.query_all_by_role(Role::MultilineTextInput).filter_map(|n| n.accesskit_node().value()).collect::<Vec<_>>().join("\n")
}

#[test]
fn v_redisjson_document_view() {
    let Some((host, port)) = redis_addr() else { return };
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:json:{}", uuid::Uuid::new_v4().simple());
    // A placeholder so the key shows up in SCAN; the proxy reports it as a JSON document.
    side(&mut conn, &["SET", &key, "placeholder"]);
    let p = proxy::ModuleProxy::start(
        format!("{host}:{port}"),
        proxy::Shared { json_key: key.clone(), json_doc: r#"{"name":"medis","tags":["a","b"]}"#.into(), ..Default::default() },
    );

    let mut h = make_harness();
    connect(&mut h, "127.0.0.1", &p.port.to_string());
    expect(&mut h, "Keys: ");
    select_key(&mut h, &key);
    // Loaded with JSON.GET and pretty-printed.
    assert!(wait_for(&mut h, "json document", |h| editor_text(h).contains("\"name\": \"medis\"")), "document not shown: {}", editor_text(&h));
    assert!(p.log().iter().any(|c| c[0] == "JSON.GET" && c[1] == key));

    // Replace the document and save: JSON.SET key $ <minified json>.
    {
        let editor = h.query_all_by_role(Role::MultilineTextInput).next().expect("editor");
        editor.focus();
    }
    h.step();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(&mut h, r#"{"saved": true, "n": [1, 2]}"#);
    h.get_by_label("Save Changes").click();
    wait_until("JSON.SET", &mut h, || p.log().iter().any(|c| c[0] == "JSON.SET"));
    let set = p.log().into_iter().find(|c| c[0] == "JSON.SET").unwrap();
    assert_eq!(set[1..], [key.clone(), "$".to_string(), r#"{"saved":true,"n":[1,2]}"#.to_string()]);
    assert_eq!(p.shared.lock().unwrap().json_doc, r#"{"saved":true,"n":[1,2]}"#);
    // The placeholder string on the real server was never touched by a string command.
    let raw: String = medis_core::redis::cmd("GET").arg(&key).query(&mut conn).unwrap();
    assert_eq!(raw, "placeholder");
    side(&mut conn, &["DEL", &key]);
}

/// Opens the field-expiration dialog for `field` of the selected hash.
fn open_field_expiration(h: &mut Harness<'_, MedisApp>, field: &str) {
    h.get_by_label(field).click_secondary();
    h.step();
    h.step();
    h.get_by_label("Set Field Expiration...").click();
    h.step();
}

#[test]
fn w_hash_field_expiration() {
    let Some((host, port)) = redis_addr() else { return };
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:hfe:{}", uuid::Uuid::new_v4().simple());
    side(&mut conn, &["HSET", &key, "fieldx", "1", "fieldy", "2"]);
    let p = proxy::ModuleProxy::start(format!("{host}:{port}"), proxy::Shared::default());

    let mut h = make_harness();
    connect(&mut h, "127.0.0.1", &p.port.to_string());
    expect(&mut h, "Keys: ");
    select_key(&mut h, &key);
    expect(&mut h, "fieldx");

    // No expiration yet: the dialog starts at -1. Set 5000 ms.
    open_field_expiration(&mut h, "fieldx");
    expect(&mut h, "Expiration of the field \"fieldx\"");
    assert!(p.log().iter().any(|c| c[..] == ["HPTTL", key.as_str(), "FIELDS", "1", "fieldx"]), "{:?}", p.log());
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(&mut h, "5000");
    h.get_by_label("Set Expiration").click();
    wait_until("HPEXPIRE", &mut h, || p.log().iter().any(|c| c[0] == "HPEXPIRE"));
    let cmd = p.log().into_iter().find(|c| c[0] == "HPEXPIRE").unwrap();
    assert_eq!(cmd, ["HPEXPIRE", key.as_str(), "5000", "FIELDS", "1", "fieldx"]);

    // The dialog now starts from the stored value; a negative number removes it (HPERSIST).
    open_field_expiration(&mut h, "fieldx");
    expect(&mut h, "Expiration of the field \"fieldx\"");
    assert!(
        wait_for(&mut h, "current ttl in dialog", |h| {
            h.query_all_by_role(Role::TextInput).any(|n| n.accesskit_node().value().is_some_and(|v| v.starts_with("5000")))
        }),
        "the dialog did not show the current expiration"
    );
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(&mut h, "-1");
    h.get_by_label("Set Expiration").click();
    wait_until("HPERSIST", &mut h, || p.log().iter().any(|c| c[0] == "HPERSIST"));
    let cmd = p.log().into_iter().find(|c| c[0] == "HPERSIST").unwrap();
    assert_eq!(cmd, ["HPERSIST", key.as_str(), "FIELDS", "1", "fieldx"]);
    assert_eq!(p.shared.lock().unwrap().field_ttl[&(key.clone(), "fieldx".to_string())], -1);
    side(&mut conn, &["DEL", &key]);
}

/// On a server without per-field expiration the app says so instead of failing oddly. Only
/// meaningful when the test server is such a server; newer ones are skipped.
#[test]
fn x_hash_field_expiration_on_an_old_server() {
    let Some(mut conn) = side_client() else { return };
    let probe: Result<medis_core::redis::Value, _> = medis_core::redis::cmd("HPTTL").arg("smoke:none").arg("FIELDS").arg(1).arg("f").query(&mut conn);
    if probe.is_ok() {
        eprintln!("the test server supports HPTTL; skipping");
        return;
    }
    let key = format!("smoke:hfe-old:{}", uuid::Uuid::new_v4().simple());
    side(&mut conn, &["HSET", &key, "fieldx", "1"]);
    let Some(mut h) = connected() else { return };
    select_key(&mut h, &key);
    expect(&mut h, "fieldx");
    open_field_expiration(&mut h, "fieldx");
    expect(&mut h, "This server cannot expire single hash fields");
    side(&mut conn, &["DEL", &key]);
}

// ---- the same two features against a real server that has them ---------------------------------
//
// These run only when the test server supports the commands (Redis 8 / a JSON module; Redis 7.4+
// or Valkey 9+ for hash field expiration). CI runs them against such servers; set
// `MEDIS_REQUIRE_NEW_SERVER=1` to fail instead of skip when the server lacks them.

fn skip_or_fail(what: &str) {
    assert!(std::env::var("MEDIS_REQUIRE_NEW_SERVER").is_err(), "the test server does not support {what}");
    eprintln!("the test server does not support {what}; skipping");
}

#[test]
fn y_redisjson_on_a_real_server() {
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:realjson:{}", uuid::Uuid::new_v4().simple());
    let made: Result<String, _> =
        medis_core::redis::cmd("JSON.SET").arg(&key).arg("$").arg(r#"{"name":"medis","tags":["a","b"]}"#).query(&mut conn);
    if made.is_err() {
        skip_or_fail("JSON documents");
        return;
    }
    let Some(mut h) = connected() else { return };
    select_key(&mut h, &key);
    assert!(wait_for(&mut h, "json document", |h| editor_text(h).contains("\"name\": \"medis\"")), "document not shown: {}", editor_text(&h));

    {
        let editor = h.query_all_by_role(Role::MultilineTextInput).next().expect("editor");
        editor.focus();
    }
    h.step();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(&mut h, r#"{"saved": true, "n": [1, 2]}"#);
    h.get_by_label("Save Changes").click();
    let start = Instant::now();
    loop {
        h.step();
        let doc: String = medis_core::redis::cmd("JSON.GET").arg(&key).query(&mut conn).unwrap();
        if doc == r#"{"saved":true,"n":[1,2]}"# {
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "the document on the server is still {doc}");
        std::thread::sleep(Duration::from_millis(25));
    }
    side(&mut conn, &["DEL", &key]);
}

#[test]
fn z_hash_field_expiration_on_a_real_server() {
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:realhfe:{}", uuid::Uuid::new_v4().simple());
    side(&mut conn, &["HSET", &key, "fieldx", "1", "fieldy", "2"]);
    let pttl = |conn: &mut medis_core::redis::Connection, field: &str| -> Result<Vec<i64>, medis_core::redis::RedisError> {
        medis_core::redis::cmd("HPTTL").arg(&key).arg("FIELDS").arg(1).arg(field).query(conn)
    };
    if pttl(&mut conn, "fieldx").is_err() {
        side(&mut conn, &["DEL", &key]);
        skip_or_fail("hash field expiration");
        return;
    }
    let Some(mut h) = connected() else { return };
    select_key(&mut h, &key);
    expect(&mut h, "fieldx");

    open_field_expiration(&mut h, "fieldx");
    expect(&mut h, "Expiration of the field \"fieldx\"");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(&mut h, "600000");
    h.get_by_label("Set Expiration").click();
    let start = Instant::now();
    loop {
        h.step();
        let ms = pttl(&mut conn, "fieldx").unwrap()[0];
        if ms > 500_000 && ms <= 600_000 {
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "the field's PTTL on the server is {ms}");
        std::thread::sleep(Duration::from_millis(25));
    }
    // The other field is untouched.
    assert_eq!(pttl(&mut conn, "fieldy").unwrap(), [-1]);

    // The dialog reads the remaining time back from the server; a negative number removes it.
    open_field_expiration(&mut h, "fieldx");
    expect(&mut h, "Expiration of the field \"fieldx\"");
    assert!(
        wait_for(&mut h, "current ttl in dialog", |h| {
            h.query_all_by_role(Role::TextInput)
                .any(|n| n.accesskit_node().value().and_then(|v| v.parse::<i64>().ok()).is_some_and(|v| v > 500_000 && v <= 600_000))
        }),
        "the dialog did not show the current expiration"
    );
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(&mut h, "-1");
    h.get_by_label("Set Expiration").click();
    let start = Instant::now();
    loop {
        h.step();
        if pttl(&mut conn, "fieldx").unwrap() == [-1] {
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "the expiration was not removed");
        std::thread::sleep(Duration::from_millis(25));
    }
    side(&mut conn, &["DEL", &key]);
}

/// A key deleted behind the app's back shows the "deleted" page when it is selected. (The test
/// harness panics on characters the fonts cannot draw, so this also guards the icon there.)
#[test]
fn zz_deleted_key_page() {
    let Some(mut conn) = side_client() else { return };
    let prefix = format!("smoke:vanish:{}:", uuid::Uuid::new_v4().simple());
    let (a, b) = (format!("{prefix}a"), format!("{prefix}b"));
    side(&mut conn, &["SET", &a, "x"]);
    side(&mut conn, &["SET", &b, "x"]);
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    filter_to(&mut h, &format!("{prefix}*"), &a);
    expect(&mut h, &b);
    side(&mut conn, &["DEL", &a, &b]);
    // One of the two is already selected; selecting the other one finds it gone.
    click_with(&mut h, &a, egui::Modifiers::NONE);
    click_with(&mut h, &b, egui::Modifiers::NONE);
    expect(&mut h, "The key has been deleted");
    shot(&mut h, "deleted-key");
}

// ---- search, time series and probabilistic types (real servers that have them) ---------------

fn is_valkey(conn: &mut medis_core::redis::Connection) -> bool {
    let info: String = medis_core::redis::cmd("INFO").arg("server").query(conn).unwrap_or_default();
    info.contains("valkey_version") || info.contains("server_name:valkey")
}

fn try_cmd(conn: &mut medis_core::redis::Connection, parts: &[&str]) -> Result<medis_core::redis::Value, medis_core::redis::RedisError> {
    let mut cmd = medis_core::redis::cmd(parts[0]);
    for p in &parts[1..] {
        cmd.arg(*p);
    }
    cmd.query(conn)
}

/// Skips (returns `false`) when the server lacks a feature; fails instead when CI says this
/// server must have it (`required`).
fn available(probe: Result<medis_core::redis::Value, medis_core::redis::RedisError>, what: &str, required: bool) -> bool {
    match probe {
        Ok(_) => true,
        Err(e) => {
            assert!(!(required && std::env::var("MEDIS_REQUIRE_NEW_SERVER").is_ok()), "the test server does not support {what}: {e}");
            eprintln!("SKIPPED: the test server does not support {what} ({e})");
            // CI prints this file after the run, since output of passing tests is hidden.
            if let Ok(path) = std::env::var("MEDIS_SKIP_LOG") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "skipped: {what} ({e})");
                }
            }
            false
        }
    }
}

fn type_into(h: &mut Harness<'_, MedisApp>, label: &str, text: &str) {
    h.get_by_label(label).focus();
    h.step();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    type_focused(h, text);
    press(h, egui::Key::Enter);
}

#[test]
fn za_search_tab() {
    let Some(mut conn) = side_client() else { return };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let (index, prefix) = (format!("smokeidx{id}"), format!("smoke:doc:{id}:"));
    let valkey = is_valkey(&mut conn);
    let made = try_cmd(&mut conn, &["FT.CREATE", &index, "ON", "HASH", "PREFIX", "1", &prefix, "SCHEMA", "city", "TAG", "price", "NUMERIC"]);
    // Redis 8 must have it; on Valkey it depends on the valkey-search version.
    if !available(made, "search indexes on hashes with TAG and NUMERIC fields", !valkey) {
        return;
    }
    for (n, city, price) in [("1", "hanoi", "10"), ("2", "saigon", "20"), ("3", "hanoi", "30")] {
        side(&mut conn, &["HSET", &format!("{prefix}{n}"), "city", city, "price", price]);
    }
    let start = Instant::now();
    loop {
        let found = try_cmd(&mut conn, &["FT.SEARCH", &index, "@city:{hanoi}", "LIMIT", "0", "0"]);
        if matches!(&found, Ok(medis_core::redis::Value::Array(a)) if matches!(a.first(), Some(medis_core::redis::Value::Int(2)))) {
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "the index never caught up: {found:?}");
        std::thread::sleep(Duration::from_millis(50));
    }

    let Some(mut h) = connected_sized(egui::Vec2::new(1200.0, 700.0), rendering()) else { return };
    open_tab(&mut h, "Search");
    expect(&mut h, &index);
    h.get_by_label(&index).click();
    // The fields of the index, with their types.
    expect(&mut h, "city: TAG");
    expect(&mut h, "price: NUMERIC");
    // A tag query: only the one document from saigon.
    type_into(&mut h, "Search query", "@city:{saigon}");
    expect(&mut h, "1 results");
    expect(&mut h, "saigon");
    // (The document keys are also in the key list on the left, so look at the city cells.)
    expect_gone(&mut h, "hanoi");
    type_into(&mut h, "Search query", "@city:{hanoi}");
    expect(&mut h, "2 results");
    expect_gone(&mut h, "saigon");
    shot(&mut h, "search-tab");
    // A broken query shows the server's error instead of results.
    type_into(&mut h, "Search query", "@city:{");
    assert!(
        wait_for(&mut h, "query error", |h| !has(h, "2 results")),
        "a malformed query still showed the old results"
    );

    let _ = try_cmd(&mut conn, &["FT.DROPINDEX", &index]);
    for n in ["1", "2", "3"] {
        side(&mut conn, &["DEL", &format!("{prefix}{n}")]);
    }
}

#[test]
fn zb_search_tab_without_the_module() {
    let Some(mut conn) = side_client() else { return };
    if try_cmd(&mut conn, &["FT._LIST"]).is_ok() {
        return;
    }
    let Some(mut h) = connected() else { return };
    open_tab(&mut h, "Search");
    assert!(
        wait_for(&mut h, "no-search message", |h| h.query_by_label_contains("This server has no search commands").is_some()),
        "the tab did not explain that search is unavailable"
    );
}

#[test]
fn zc_time_series_view() {
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:ts:{}", uuid::Uuid::new_v4().simple());
    let valkey = is_valkey(&mut conn);
    if !available(try_cmd(&mut conn, &["TS.CREATE", &key, "LABELS", "sensor", "a"]), "time series", !valkey) {
        return;
    }
    for (t, v) in [("1000", "1.5"), ("2000", "2.5"), ("3000", "2")] {
        side(&mut conn, &["TS.ADD", &key, t, v]);
    }
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    select_key(&mut h, &key);
    expect(&mut h, "3 samples");
    expect(&mut h, "sensor=a");
    expect(&mut h, "kept forever");
    // Add one through the dialog ("*" = now).
    h.get_by_label("Add Sample...").click();
    expect(&mut h, "Use * as the timestamp for \"now\".");
    h.get_by_role_and_label(Role::Button, "Add Sample").click();
    expect(&mut h, "4 samples");

    // A long series is charted as averages instead of being fetched whole.
    let big = format!("{key}:big");
    side(&mut conn, &["TS.CREATE", &big]);
    let mut pipe = medis_core::redis::pipe();
    for i in 0..5000 {
        pipe.cmd("TS.ADD").arg(&big).arg(1_000_000 + i * 1000).arg(i % 50);
    }
    let _: medis_core::redis::Value = pipe.query(&mut conn).unwrap();
    filter_to(&mut h, &format!("{key}*"), &big);
    click_with(&mut h, &big, egui::Modifiers::NONE);
    expect(&mut h, "5000 samples");
    assert!(
        wait_for(&mut h, "downsampling note", |h| h.query_by_label_contains("Showing the average of every").is_some()),
        "5000 samples were not downsampled"
    );
    shot(&mut h, "time-series");
    side(&mut conn, &["DEL", &key, &big]);
}

#[test]
fn zd_bloom_filter_view() {
    let Some(mut conn) = side_client() else { return };
    let key = format!("smoke:bloom:{}", uuid::Uuid::new_v4().simple());
    if !available(try_cmd(&mut conn, &["BF.ADD", &key, "apple"]), "Bloom filters", true) {
        return;
    }
    let Some(mut h) = connected_sized(egui::Vec2::new(1100.0, 700.0), rendering()) else { return };
    select_key(&mut h, &key);
    expect(&mut h, "Bloom filter");
    type_into(&mut h, "Item to check", "apple");
    expect(&mut h, "Probably in the filter.");
    type_into(&mut h, "Item to check", "never-added-item");
    expect(&mut h, "Definitely not in the filter.");
    shot(&mut h, "bloom-filter");
    side(&mut conn, &["DEL", &key]);
}

#[test]
fn ze_other_probabilistic_views() {
    let Some(mut conn) = side_client() else { return };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let valkey = is_valkey(&mut conn);
    let (topk, cms, td, cf) = (format!("smoke:topk:{id}"), format!("smoke:cms:{id}"), format!("smoke:td:{id}"), format!("smoke:cf:{id}"));
    if !available(try_cmd(&mut conn, &["TOPK.RESERVE", &topk, "3"]), "top-k, count-min sketch and t-digest", !valkey) {
        return;
    }
    side(&mut conn, &["TOPK.ADD", &topk, "a", "a", "a", "b"]);
    side(&mut conn, &["CMS.INITBYDIM", &cms, "2000", "5"]);
    side(&mut conn, &["CMS.INCRBY", &cms, "apple", "12"]);
    side(&mut conn, &["TDIGEST.CREATE", &td]);
    side(&mut conn, &["TDIGEST.ADD", &td, "1", "2", "3", "4", "5"]);
    side(&mut conn, &["CF.ADD", &cf, "apple"]);

    let Some(mut h) = connected() else { return };
    select_key(&mut h, &topk);
    expect(&mut h, "Top-K");
    expect(&mut h, "TOP ITEMS");
    type_into(&mut h, "Item to check", "a");
    expect(&mut h, "In the top-k list.");

    select_key(&mut h, &cms);
    expect(&mut h, "Count-min sketch");
    type_into(&mut h, "Item to check", "apple");
    expect(&mut h, "Estimated count: 12");

    select_key(&mut h, &td);
    expect(&mut h, "t-digest");
    type_into(&mut h, "Item to check", "0.5");
    expect(&mut h, "Value at that quantile: 3");

    select_key(&mut h, &cf);
    expect(&mut h, "Cuckoo filter");
    type_into(&mut h, "Item to check", "apple");
    expect(&mut h, "Probably in the filter.");
    side(&mut conn, &["DEL", &topk, &cms, &td, &cf]);
}

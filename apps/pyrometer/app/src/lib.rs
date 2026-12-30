// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Pyrometer's window, menu bar item and notifications around
//! `pyrometer-core`. The page never sees a key: it hands one over when a
//! server is added, and only this side reads it again.

mod vault;

use pyrometer_core::api::{self, Api};
use pyrometer_core::checks::{self, MessageTest};
use pyrometer_core::now_ms;
use pyrometer_core::watch::{merge_outage, Book, Notice, Server};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Notify;
use vault::Kind;

/// Between rounds with the window open, and with it closed.
const EVERY_SHOWN: Duration = Duration::from_secs(15);
const EVERY_HIDDEN: Duration = Duration::from_secs(60);
/// The week of samples changes slowly.
const HISTORY_EVERY_MS: i64 = 300_000;

struct Shared {
    book: Mutex<Book>,
    file: PathBuf,
    /// One client a server, so connections are kept.
    apis: Mutex<HashMap<String, Api>>,
    testing: Mutex<HashSet<String>>,
    wake: Notify,
}
type App<'a> = State<'a, Arc<Shared>>;
type Answer<T = Value> = Result<T, String>;

fn words(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

impl Shared {
    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Written beside the file and moved over it, so a crash leaves the
    /// old list rather than half of the new one.
    fn save(&self) -> anyhow::Result<()> {
        let text = serde_json::to_vec_pretty(&*self.book())?;
        let tmp = self.file.with_extension("tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.file)?;
        Ok(())
    }

    fn api(&self, id: &str) -> Answer<Api> {
        let mut apis = self.apis.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = apis.get(id) {
            return Ok(a.clone());
        }
        let url = self
            .book()
            .server(id)
            .map(|s| s.url.clone())
            .ok_or("That server is no longer in the list.")?;
        let key = vault::get(id, Kind::Admin).map_err(words)?;
        let a = Api::new(api::parse_address(&url)?, key).map_err(words)?;
        apis.insert(id.into(), a.clone());
        Ok(a)
    }

    fn forget_api(&self, id: &str) {
        self.apis
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }
}

/// What came besides the dashboard document; `None` where it wasn't asked
/// or didn't answer.
#[derive(Default)]
struct More {
    features: Option<Value>,
    upkeep: Option<Value>,
    teams: Option<Value>,
}

impl More {
    /// What the server offers is asked as seldom as the history; its teams
    /// each time.
    async fn ask(a: &Api, seldom: bool, known: Value) -> Self {
        let mut m = Self::default();
        if seldom {
            m.features = a.well_known().await.ok().map(|mut w| w["features"].take());
        }
        let has = m.features.as_ref().unwrap_or(&known);
        let (upkeep, teams) = (
            seldom && !has[api::UPKEEP].is_null(),
            !has[api::HOSTING].is_null(),
        );
        if upkeep {
            m.upkeep = a.upkeep().await.ok();
        }
        if teams {
            m.teams = a.teams().await.ok();
        }
        m
    }
}

/// Asks every server at once and returns what to notify.
async fn round(sh: &Shared) -> Vec<Notice> {
    let now = now_ms();
    let asks: Vec<(String, bool, Value)> = {
        let b = sh.book();
        b.servers
            .iter()
            .map(|s| {
                let l = b.live.get(&s.id);
                let seldom = now - l.map_or(0, |l| l.history_at) > HISTORY_EVERY_MS;
                let known = l.map_or(Value::Null, |l| l.features.clone());
                (s.id.clone(), seldom, known)
            })
            .collect()
    };
    let answers =
        pyrometer_core::join_all(asks.into_iter().map(|(id, seldom, known)| async move {
            let r = match sh.api(&id) {
                Ok(a) => {
                    let t = Instant::now();
                    let r = a
                        .dashboard(seldom)
                        .await
                        .map(|d| (d, t.elapsed().as_millis() as u64));
                    let more = match r {
                        Ok(_) => More::ask(&a, seldom, known).await,
                        Err(_) => More::default(),
                    };
                    (r, more)
                }
                Err(e) => (Err(api::Fault::Refused(e)), More::default()),
            };
            (id, r)
        }))
        .await;
    let mut b = sh.book();
    let mut out = vec![];
    for (id, (r, more)) in answers {
        out.extend(b.absorb(&id, now, r));
        if let Some(l) = b.live.get_mut(&id) {
            if let Some(f) = more.features {
                // A server put back to an older version offers less.
                l.upkeep = l.upkeep.take().filter(|_| !f[api::UPKEEP].is_null());
                l.teams = l.teams.take().filter(|_| !f[api::HOSTING].is_null());
                l.features = f;
            }
            l.upkeep = more.upkeep.or(l.upkeep.take());
        }
        if let Some(t) = more.teams {
            out.extend(b.absorb_teams(&id, t));
        }
    }
    let down = b
        .servers
        .iter()
        .filter(|s| b.state(&s.id) == "down")
        .count();
    merge_outage(out, b.servers.len(), down)
}

async fn watch(app: AppHandle, sh: Arc<Shared>) {
    let mut saved = Instant::now();
    loop {
        for n in round(&sh).await {
            let _ = app
                .notification()
                .builder()
                .title(n.title)
                .body(n.body)
                .show();
        }
        let _ = app.emit("changed", ());
        tray_words(&app, &sh);
        if saved.elapsed() > Duration::from_secs(60) {
            saved = Instant::now();
            if let Err(e) = sh.save() {
                eprintln!("the list couldn't be saved: {e:#}");
            }
        }
        let shown = app
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(false));
        let nap = if shown { EVERY_SHOWN } else { EVERY_HIDDEN };
        tokio::select! {
            _ = tokio::time::sleep(nap) => {}
            _ = sh.wake.notified() => {}
        }
    }
}

// MARK: what the page may ask

#[tauri::command]
fn servers(sh: App) -> Value {
    sh.book().view()
}

#[tauri::command]
fn refresh(sh: App) {
    sh.wake.notify_one();
}

fn clean_key(key: &str) -> Answer<String> {
    let key = key.trim();
    if !key.starts_with(api::KEY_PREFIX) {
        return Err("That isn't an admin key. It starts with bfadm_.".into());
    }
    Ok(key.into())
}

/// Tries an address and key before anything is kept.
async fn try_key(url: &url::Url, key: &str) -> Answer<Value> {
    let a = Api::new(url.clone(), Some(key.into())).map_err(words)?;
    a.well_known().await.map_err(words)?;
    a.dashboard(false).await.map_err(words)
}

#[tauri::command]
async fn add_server(sh: App<'_>, address: String, key: String) -> Answer<String> {
    let url = api::parse_address(&address)?;
    let key = clean_key(&key)?;
    let taken = |b: &Book| b.servers.iter().any(|s| s.url == url.as_str());
    if taken(&sh.book()) {
        return Err("That server is already in the list.".into());
    }
    let d = try_key(&url, &key).await?;
    let id = format!("s{}", now_ms());
    vault::put(&id, Kind::Admin, &key).map_err(words)?;
    let name = d["server"]["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .or(url.host_str())
        .unwrap_or("Server")
        .chars()
        .take(80)
        .collect();
    {
        let mut b = sh.book();
        // A second click while the first was asking.
        if taken(&b) {
            drop(b);
            let _ = vault::delete(&id, Kind::Admin);
            return Err("That server is already in the list.".into());
        }
        b.servers.push(Server {
            id: id.clone(),
            name,
            url: url.to_string(),
            ..Default::default()
        });
    }
    sh.save().map_err(words)?;
    sh.wake.notify_one();
    Ok(id)
}

fn address_of(sh: &Shared, id: &str) -> Answer<url::Url> {
    let url = sh
        .book()
        .server(id)
        .map(|s| s.url.clone())
        .ok_or("That server is no longer in the list.")?;
    api::parse_address(&url)
}

#[tauri::command]
async fn replace_key(sh: App<'_>, id: String, key: String) -> Answer<()> {
    let key = clean_key(&key)?;
    try_key(&address_of(&sh, &id)?, &key).await?;
    vault::put(&id, Kind::Admin, &key).map_err(words)?;
    sh.forget_api(&id);
    sh.wake.notify_one();
    Ok(())
}

#[tauri::command]
fn remove_server(sh: App, id: String) -> Answer<()> {
    // The keys go first: if that fails the server stays listed, so they
    // aren't left behind unseen.
    vault::delete(&id, Kind::Test).map_err(words)?;
    vault::delete(&id, Kind::Admin).map_err(words)?;
    sh.forget_api(&id);
    {
        let mut b = sh.book();
        b.servers.retain(|s| s.id != id);
        b.live.remove(&id);
    }
    sh.save().map_err(words)
}

#[tauri::command]
fn set_muted(sh: App, id: String, muted: bool) -> Answer<()> {
    if let Some(s) = sh.book().server_mut(&id) {
        s.muted = muted;
    }
    sh.save().map_err(words)
}

/// The message test's token; `None` turns the test off.
#[tauri::command]
async fn set_test_token(sh: App<'_>, id: String, token: Option<String>) -> Answer<()> {
    let url = address_of(&sh, &id)?;
    match token {
        Some(t) => {
            let t = t.trim().to_string();
            if !t.starts_with(api::TEST_TOKEN_PREFIX) {
                return Err("That isn't an integration token. It starts with bfit_.".into());
            }
            let a = Api::new(url, Some(t.clone())).map_err(words)?;
            a.get("/v1/integration").await.map_err(words)?;
            vault::put(&id, Kind::Test, &t).map_err(words)?;
        }
        None => vault::delete(&id, Kind::Test).map_err(words)?,
    }
    if let Some(s) = sh.book().server_mut(&id) {
        s.test_post = None;
    }
    sh.save().map_err(words)
}

#[tauri::command]
fn has_test_token(id: String) -> Answer<bool> {
    Ok(vault::get(&id, Kind::Test).map_err(words)?.is_some())
}

#[tauri::command]
async fn run_tests(app: AppHandle, sh: App<'_>, id: String) -> Answer {
    let api = sh.api(&id)?;
    let msg = MessageTest {
        token: vault::get(&id, Kind::Test).map_err(words)?,
        post: sh.book().server(&id).and_then(|s| s.test_post.clone()),
    };
    if !sh
        .testing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone())
    {
        return Err("The tests are already running.".into());
    }
    let (at, t) = (now_ms(), Instant::now());
    let r = checks::run(&api, msg, |c| {
        let _ = app.emit("check", json!({"server": id, "check": c}));
    })
    .await;
    sh.testing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    let report = checks::report_json(at, t.elapsed().as_millis() as u64, &r.checks);
    if let Some(s) = sh.book().server_mut(&id) {
        s.report = Some(report.clone());
        s.test_post = r.post;
    }
    sh.save().map_err(words)?;
    Ok(report)
}

#[tauri::command]
async fn logs(sh: App<'_>, id: String, level: String) -> Answer {
    sh.api(&id)?.logs(&level, 300).await.map_err(words)
}

#[tauri::command]
async fn settings(sh: App<'_>, id: String) -> Answer {
    sh.api(&id)?.settings().await.map_err(words)
}

#[tauri::command]
async fn set_setting(sh: App<'_>, id: String, key: String, value: Value) -> Answer {
    let r = sh.api(&id)?.set_setting(&key, value).await.map_err(words)?;
    sh.wake.notify_one();
    Ok(r)
}

/// An answer, or `{confirm: …}` with what the server says when it wants a
/// yes first.
fn or_confirm(sh: &Shared, r: Result<Value, api::Fault>) -> Answer {
    match r {
        Ok(v) => {
            sh.wake.notify_one();
            Ok(v)
        }
        Err(api::Fault::Confirm(c)) => Ok(json!({ "confirm": c })),
        Err(e) => Err(words(e)),
    }
}

#[tauri::command]
async fn restore_setting(sh: App<'_>, id: String, key: String, confirm: bool) -> Answer {
    let r = sh.api(&id)?.restore_setting(&key, confirm).await;
    or_confirm(&sh, r)
}

#[tauri::command]
async fn new_team(sh: App<'_>, id: String, name: String, address: Option<String>) -> Answer {
    let a = sh.api(&id)?;
    let r = a.new_team(&name, address.as_deref()).await.map_err(words)?;
    sh.wake.notify_one();
    Ok(r)
}

#[tauri::command]
async fn team_do(sh: App<'_>, id: String, team: String, act: api::TeamAct) -> Answer {
    let r = sh.api(&id)?.team_do(&team, act).await.map_err(words)?;
    sh.wake.notify_one();
    Ok(r)
}

#[tauri::command]
async fn list_team(sh: App<'_>, id: String, team: String, listed: bool) -> Answer {
    let r = sh.api(&id)?.list_team(&team, listed).await.map_err(words)?;
    sh.wake.notify_one();
    Ok(r)
}

#[tauri::command]
async fn access(sh: App<'_>, id: String) -> Answer {
    sh.api(&id)?.access().await.map_err(words)
}

#[tauri::command]
async fn members(sh: App<'_>, id: String, q: String, after: Option<String>) -> Answer {
    sh.api(&id)?
        .members(&q, after.as_deref())
        .await
        .map_err(words)
}

#[tauri::command]
async fn set_access(
    sh: App<'_>,
    id: String,
    member: String,
    areas: Vec<String>,
    leave: bool,
) -> Answer {
    let r = sh.api(&id)?.set_access(&member, &areas, leave).await;
    or_confirm(&sh, r)
}

#[tauri::command]
async fn invite(sh: App<'_>, id: String, areas: Option<Vec<String>>) -> Answer {
    sh.api(&id)?.invite(areas.as_deref()).await.map_err(words)
}

#[tauri::command]
async fn translate_ai(sh: App<'_>, id: String) -> Answer {
    let a = sh.api(&id)?;
    let mut ai = a.translate_ai().await.map_err(words)?;
    ai["providers"] = a.ai_providers().await.map_err(words)?;
    Ok(ai)
}

#[tauri::command]
async fn set_translate_ai(sh: App<'_>, id: String, ai: Value) -> Answer {
    sh.api(&id)?.set_translate_ai(&ai).await.map_err(words)
}

#[tauri::command]
async fn pause_repeats(sh: App<'_>, id: String, member: String) -> Answer {
    sh.api(&id)?.pause_repeats(&member).await.map_err(words)
}

#[tauri::command]
async fn channels(sh: App<'_>, id: String) -> Answer {
    sh.api(&id)?.channels().await.map_err(words)
}

#[tauri::command]
async fn set_channel(sh: App<'_>, id: String, kind: String, values: Value) -> Answer {
    let r = sh.api(&id)?.set_channel(&kind, &values).await;
    r.map_err(words)
}

#[tauri::command]
async fn check_update(sh: App<'_>, id: String) -> Answer {
    let u = sh.api(&id)?.check_update().await.map_err(words)?;
    if let Some(l) = sh.book().live.get_mut(&id) {
        l.upkeep = Some(u.clone());
    }
    Ok(u)
}

/// Opens the release page a server named, only if it is on GitHub.
#[tauri::command]
fn open_release(app: AppHandle, sh: App, id: String) -> Answer<()> {
    let u = sh
        .book()
        .live
        .get(&id)
        .and_then(|l| {
            l.upkeep.as_ref()?["update"]["url"]
                .as_str()
                .map(String::from)
        })
        .filter(|u| u.starts_with("https://github.com/"))
        .ok_or("The server gave no release page.")?;
    app.opener().open_url(u, None::<&str>).map_err(words)
}

/// `at`: a place on the page, such as `teams/<id>`.
#[tauri::command]
fn open_dashboard(app: AppHandle, sh: App, id: String, at: Option<String>) -> Answer<()> {
    let mut u = address_of(&sh, &id)?.join("dashboard").map_err(words)?;
    u.set_fragment(at.as_deref());
    app.opener()
        .open_url(u.as_str(), None::<&str>)
        .map_err(words)
}

// MARK: menu bar

const TRAY: &str = "main";

fn summary(b: &Book) -> String {
    let n = |want: &[&str]| {
        b.servers
            .iter()
            .filter(|s| want.contains(&b.state(&s.id)))
            .count()
    };
    let (bad, warn) = (n(&["down", "critical"]), n(&["warn", "key"]));
    match (b.servers.len(), bad, warn) {
        (0, ..) => "No servers yet".into(),
        (_, 0, 0) => "All well".into(),
        (_, 0, w) => format!("{w} need attention"),
        (_, x, 0) => format!("{x} down or critical"),
        (_, x, w) => format!("{x} down or critical, {w} need attention"),
    }
}

#[cfg(desktop)]
fn tray_words(app: &AppHandle, sh: &Shared) {
    if let Some(t) = app.tray_by_id(TRAY) {
        let _ = t.set_tooltip(Some(format!("Pyrometer: {}", summary(&sh.book()))));
    }
}
#[cfg(not(desktop))]
fn tray_words(_: &AppHandle, _: &Shared) {}

#[cfg(desktop)]
fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        app.state::<Arc<Shared>>().wake.notify_one();
    }
}

#[cfg(desktop)]
fn tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    let open = MenuItem::with_id(app, "open", "Open Pyrometer", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit (stops watching)", true, None::<&str>)?;
    let mut t = tauri::tray::TrayIconBuilder::with_id(TRAY)
        .menu(&Menu::with_items(app, &[&open, &quit])?)
        .tooltip("Pyrometer")
        .on_menu_event(|app, e| match e.id.as_ref() {
            "open" => show(app),
            "quit" => app.exit(0),
            _ => {}
        });
    if let Some(i) = app.default_window_icon() {
        t = t.icon(i.clone());
    }
    t.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut b = tauri::Builder::default();
    #[cfg(desktop)]
    {
        // Must be the first plugin. A second copy would notify twice.
        b = b.plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)));
        // Closing the window keeps watching; Quit is in the menu.
        b = b.on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        });
    }
    let app = b
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            servers,
            refresh,
            add_server,
            replace_key,
            remove_server,
            set_muted,
            set_test_token,
            has_test_token,
            run_tests,
            logs,
            settings,
            set_setting,
            restore_setting,
            check_update,
            new_team,
            team_do,
            list_team,
            access,
            members,
            set_access,
            invite,
            translate_ai,
            set_translate_ai,
            pause_repeats,
            channels,
            set_channel,
            open_release,
            open_dashboard,
        ])
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let file = dir.join("servers.json");
            let book = match std::fs::read(&file) {
                Ok(b) => serde_json::from_slice(&b)
                    .map_err(|e| anyhow::anyhow!("{} can't be read: {e}", file.display()))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Book::default(),
                Err(e) => return Err(e.into()),
            };
            let sh = Arc::new(Shared {
                book: Mutex::new(book),
                file,
                apis: Mutex::default(),
                testing: Mutex::default(),
                wake: Notify::new(),
            });
            app.manage(sh.clone());
            #[cfg(desktop)]
            tray(app)?;
            tauri::async_runtime::spawn(watch(app.handle().clone(), sh));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Pyrometer couldn't start");
    app.run(|app, e| match e {
        // The Dock icon, with the window closed.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => show(app),
        tauri::RunEvent::Exit => {
            let _ = app.state::<Arc<Shared>>().save();
        }
        _ => {}
    });
}

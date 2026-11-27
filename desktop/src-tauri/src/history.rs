use crate::{
    as_message, clipboard_image, history_db as db, key, response, store, AppState, Profile,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use reqwest::Url;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::Duration,
};
use store::Result;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};
use uuid::Uuid;

pub(crate) mod image_library;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Settings {
    device_name: String,
    recording: bool,
    auto_sync: bool,
    #[serde(default = "default_image_limit")]
    image_limit_mb: u8,
    #[serde(default = "search_clipboard_default")]
    search_clipboard: bool,
    #[serde(default)]
    pub(crate) search_key: crate::quick_search::SearchKey,
    autostart: bool,
    shortcut: String,
    density: Density,
    theme: Theme,
}

fn default_image_limit() -> u8 {
    3
}

fn search_clipboard_default() -> bool {
    true
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Density {
    Comfortable,
    Compact,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Clone, Deserialize, Serialize)]
struct Preferences {
    device_id: Uuid,
    settings: Settings,
}

pub(crate) struct History {
    root: PathBuf,
    local: Mutex<Local>,
    network: tokio::sync::Mutex<()>,
    image_network: tokio::sync::Mutex<()>,
    prefs_write: tokio::sync::Mutex<()>,
    wake: tokio::sync::Notify,
}

struct Local {
    preferences: Preferences,
    shortcut: Option<Shortcut>,
    shortcut_error: Option<String>,
    capture_error: Option<String>,
    sync_error: Option<String>,
    image_sync_error: Option<String>,
    paused: bool,
    observed: Option<(Option<Uuid>, u64)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    settings: Settings,
    records: Vec<db::Row>,
    paused: bool,
    account: bool,
    clear: Option<ClearStatus>,
    shortcut_error: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClearStatus {
    undo_until: Option<String>,
    waiting: bool,
}

#[derive(Deserialize)]
struct Scope {
    through: i64,
}
#[derive(Deserialize)]
struct Accepted {
    accepted: Vec<Uuid>,
}
#[derive(Deserialize)]
struct Cleared {
    cleared: bool,
}

impl History {
    pub(crate) fn new(root: &Path) -> Result<Self> {
        let prefs_path = root.join("clipboard-settings.json");
        let preferences = match std::fs::read(&prefs_path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = std::env::var("COMPUTERNAME").ok().or_else(|| {
                    std::process::Command::new("hostname")
                        .output()
                        .ok()
                        .filter(|output| output.status.success())
                        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                });
                let device_name: String = name
                    .as_deref()
                    .filter(|name| !name.is_empty())
                    .unwrap_or("这台电脑")
                    .chars()
                    .take(40)
                    .collect();
                let preferences = Preferences {
                    device_id: Uuid::new_v4(),
                    settings: Settings {
                        device_name,
                        recording: false,
                        auto_sync: false,
                        image_limit_mb: default_image_limit(),
                        search_clipboard: search_clipboard_default(),
                        search_key: Default::default(),
                        autostart: false,
                        shortcut: "Ctrl+Alt+V".into(),
                        density: Density::Comfortable,
                        theme: Theme::System,
                    },
                };
                save(root, &preferences)?;
                preferences
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            root: root.to_owned(),
            local: Mutex::new(Local {
                preferences,
                shortcut: None,
                shortcut_error: None,
                capture_error: None,
                sync_error: None,
                image_sync_error: None,
                paused: false,
                observed: None,
            }),
            network: tokio::sync::Mutex::new(()),
            image_network: tokio::sync::Mutex::new(()),
            prefs_write: tokio::sync::Mutex::new(()),
            wake: tokio::sync::Notify::new(),
        })
    }

    fn local(&self) -> MutexGuard<'_, Local> {
        self.local
            .lock()
            .expect("clipboard history state lock poisoned")
    }

    fn database(&self, account: Option<Uuid>) -> Result<Connection> {
        let file = account.map_or_else(
            || "clipboard-local.sqlite3".into(),
            |id| format!("clipboard-{id}.sqlite3"),
        );
        let db = store::open(&self.root.join(file))?;
        db::initialize(&db)?;
        image_library::initialize(&db)?;
        Ok(db)
    }

    pub(crate) fn search_rows(&self, account: Option<Uuid>) -> Result<Option<Vec<db::Row>>> {
        let local = self.local();
        if !local.preferences.settings.search_clipboard {
            return Ok(None);
        }
        let database = self.database(account)?;
        db::prune(&database, Utc::now().timestamp_millis())?;
        Ok(Some(db::rows(&database)?))
    }

    pub(crate) fn favorites(&self, account: Option<Uuid>) -> Result<Vec<image_library::Favorite>> {
        let _local = self.local();
        image_library::list(&self.database(account)?)
    }

    pub(crate) fn profile_changed(&self, app: &AppHandle) {
        {
            let mut local = self.local();
            local.observed = None;
            local.sync_error = None;
            local.image_sync_error = None;
        }
        self.wake.notify_one();
        updated(app);
    }

    pub(crate) fn setup(&self, app: &AppHandle) {
        let mut local = self.local();
        crate::quick_search::set_key(local.preferences.settings.search_key);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let extended = crate::extended_hotkeys::uses_extended(app, crate::extended_hotkeys::Action::Clipboard);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let extended = false;
        if !extended {
            match parse_shortcut(&local.preferences.settings.shortcut).and_then(|shortcut| {
                register_shortcut(app, shortcut)?;
                Ok(shortcut)
            }) {
                Ok(shortcut) => local.shortcut = Some(shortcut),
                Err(err) => local.shortcut_error = Some(err),
            }
        }
        match app.autolaunch().is_enabled() {
            Ok(enabled) => local.preferences.settings.autostart = enabled,
            Err(err) => local.shortcut_error = Some(format!("无法读取开机自启状态：{err}")),
        }
    }

    pub(crate) fn is_shortcut(&self, shortcut: &Shortcut) -> bool {
        self.local().shortcut.as_ref() == Some(shortcut)
    }

    pub(crate) fn write_clipboard(&self, text: String) -> Result<()> {
        let mut local = self.local();
        let mut clipboard = arboard::Clipboard::new()?;
        clipboard.set_text(text)?;
        if let Some((account, _)) = local.observed {
            local.observed = Some((account, sequence()));
        }
        Ok(())
    }

    fn capture(&self, account: Option<Uuid>) -> Result<bool> {
        let mut local = self.local();
        if !local.preferences.settings.recording || local.paused {
            return Ok(false);
        }
        let stamp = sequence();
        match local.observed {
            Some((observed_account, old)) if observed_account == account && old == stamp => {
                return Ok(false)
            }
            Some((observed_account, _)) if observed_account == account => {}
            _ => {
                local.observed = Some((account, stamp));
                return Ok(false);
            }
        }
        let mut clipboard = arboard::Clipboard::new()?;
        let text = match clipboard.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(error) => return Err(error.into()),
        };
        let image = if text.as_ref().is_none_or(|value| value.trim().is_empty()) {
            clipboard_image::read(&mut clipboard, local.preferences.settings.image_limit_mb)
        } else {
            Ok(None)
        };
        if sequence() != stamp {
            return Ok(false);
        }
        let image_png = match image {
            Ok(png) => png,
            Err(error) => {
                local.observed = Some((account, stamp));
                return Err(error);
            }
        };
        let mut changed = false;
        let text = text.filter(|text| {
            !text.trim().is_empty() && text.encode_utf16().count() <= 16384 && !text.contains('\0')
        });
        if text.is_some() || image_png.is_some() {
            let pending = local.preferences.settings.auto_sync && account.is_some();
            db::insert(
                &self.database(account)?,
                &db::Record {
                    id: Uuid::new_v4(),
                    device_id: local.preferences.device_id,
                    device_name: local.preferences.settings.device_name.clone(),
                    text: text.unwrap_or_default(),
                    recorded_at: Utc::now(),
                    image_png,
                    manual: false,
                },
                pending,
            )?;
            if pending {
                self.wake.notify_one();
            }
            changed = true;
        }
        local.observed = Some((account, stamp));
        Ok(changed)
    }

    fn snapshot(&self, account: Option<Uuid>) -> Result<Snapshot> {
        let local = self.local();
        let database = self.database(account)?;
        let now = Utc::now().timestamp_millis();
        db::prune(&database, now)?;
        let clear = db::clear(&database)?
            .map(|state| -> Result<_> {
                Ok(ClearStatus {
                    undo_until: (state.deadline > now)
                        .then(|| db::date(state.deadline).map(|date| date.to_rfc3339()))
                        .transpose()?,
                    waiting: state.deadline <= now,
                })
            })
            .transpose()?;
        let error = [
            local.shortcut_error.as_deref(),
            local.capture_error.as_deref(),
            local.sync_error.as_deref(),
            local.image_sync_error.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("。 ");
        Ok(Snapshot {
            settings: local.preferences.settings.clone(),
            records: db::rows(&database)?,
            paused: local.paused,
            account: account.is_some(),
            clear,
            shortcut_error: local.shortcut_error.clone(),
            error: (!error.is_empty()).then_some(error),
        })
    }

    async fn sync(&self, app_state: &AppState, app: &AppHandle) -> Result<bool> {
        let _network = self.network.lock().await;
        let profile = app_state.profile.lock().await.clone();
        let account = profile.as_ref().map(|profile| profile.account_id);
        let mut changed = {
            let _local = self.local();
            let mut database = self.database(account)?;
            let now = Utc::now().timestamp_millis();
            let mut changed = db::prune(&database, now)?;
            if account.is_none() && db::clear(&database)?.is_some_and(|clear| clear.deadline <= now)
            {
                db::end_clear(&mut database, true)?;
                changed = true;
            }
            changed
        };
        let Some(profile) = profile else {
            return Ok(changed);
        };
        let token = token(&profile)?;
        let pending = {
            let _local = self.local();
            db::clear(&self.database(account)?)?
        };
        if let Some(clear) = pending {
            if clear.deadline > Utc::now().timestamp_millis() {
                return Ok(changed);
            }
            let result: Cleared = response(
                app_state
                    .http
                    .post(endpoint(&profile, "clear")?)
                    .bearer_auth(&token)
                    .json(&clear),
            )
            .await?;
            if !result.cleared {
                return Err("服务端未确认清空历史".into());
            }
            let _local = self.local();
            db::end_clear(&mut self.database(account)?, true)?;
            updated(app);
            changed = true;
        }
        for _ in 0..10 {
            let batch = {
                let local = self.local();
                db::batch(
                    &self.database(account)?,
                    local.preferences.settings.auto_sync,
                )?
            };
            if batch.is_empty() {
                break;
            }
            let result: Accepted = response(
                app_state
                    .http
                    .post(endpoint(&profile, "upload")?)
                    .bearer_auth(&token)
                    .json(&serde_json::json!({"records":batch})),
            )
            .await?;
            if !result
                .accepted
                .iter()
                .copied()
                .eq(batch.iter().map(|value| value.id))
            {
                return Err("服务端返回了无效的历史上传回执".into());
            }
            let _local = self.local();
            db::acknowledge(&mut self.database(account)?, &result.accepted)?;
        }
        for _ in 0..25 {
            let cursor = {
                let _local = self.local();
                db::cursor(&self.database(account)?)?
            };
            let page: db::Page = response(
                app_state
                    .http
                    .get(endpoint(&profile, "changes")?)
                    .bearer_auth(&token)
                    .query(&[("images", true)])
                    .query(&[("cursor", cursor), ("limit", 100)]),
            )
            .await?;
            let more = page.has_more;
            let page_changed = {
                let _local = self.local();
                let mut database = self.database(account)?;
                db::apply(&mut database, page)?
                    | db::prune(&database, Utc::now().timestamp_millis())?
            };
            if page_changed {
                updated(app);
            }
            changed |= page_changed;
            if !more {
                break;
            }
        }
        Ok(changed)
    }
}

pub(crate) fn start(app: &AppHandle) {
    let capture = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut time = tokio::time::interval(Duration::from_millis(200));
        let history = capture.state::<History>();
        let state = capture.state::<AppState>();
        loop {
            time.tick().await;
            let account = account(&state).await;
            let (changed, error) = match history.capture(account) {
                Ok(false) => continue,
                Ok(true) => (true, None),
                Err(error) => (false, Some(format!("无法记录剪贴板：{error}"))),
            };
            let mut local = history.local();
            let error_changed = local.capture_error != error;
            local.capture_error = error;
            drop(local);
            if changed || error_changed {
                updated(&capture);
            }
        }
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let history = app.state::<History>();
        let state = app.state::<AppState>();
        loop {
            let (changed, error) = match history.sync(&state, &app).await {
                Ok(changed) => (changed, None),
                Err(error) => (false, Some(format!("历史同步未完成：{error}"))),
            };
            let image_error = image_library::sync(&history, &state, &app)
                .await
                .err()
                .map(|error| format!("图片同步未完成：{error}"));
            {
                let mut local = history.local();
                let error_changed =
                    local.sync_error != error || local.image_sync_error != image_error;
                local.sync_error = error;
                local.image_sync_error = image_error;
                if changed || error_changed {
                    updated(&app);
                }
            }
            let account = account(&state).await;
            let until_clear = (|| -> Result<Option<u64>> {
                let _local = history.local();
                let now = Utc::now().timestamp_millis();
                Ok(db::clear(&history.database(account)?)?.and_then(|clear| {
                    (clear.deadline > now).then_some((clear.deadline - now) as u64)
                }))
            })();
            if let Err(ref error) = until_clear {
                eprintln!("Could not load clipboard clear deadline: {error}");
            }
            let sleep = until_clear.ok().flatten().unwrap_or(8000);
            let _ =
                tokio::time::timeout(Duration::from_millis(sleep), history.wake.notified()).await;
        }
    });
}

fn save(root: &Path, preferences: &Preferences) -> Result<()> {
    let temp = root.join("clipboard-settings.tmp");
    std::fs::write(&temp, serde_json::to_vec(preferences)?)?;
    std::fs::rename(temp, root.join("clipboard-settings.json"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn sequence() -> u64 {
    objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() as u64
    })
}

#[cfg(target_os = "windows")]
fn sequence() -> u64 {
    u64::from(unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() })
}

pub(crate) fn updated(app: &AppHandle) {
    if let Err(error) = app.emit("history-updated", ()) {
        eprintln!("Could not refresh clipboard history: {error}");
    }
}

async fn account(state: &AppState) -> Option<Uuid> {
    state
        .profile
        .lock()
        .await
        .as_ref()
        .map(|profile| profile.account_id)
}

fn token(profile: &Profile) -> Result<String> {
    key(profile.account_id)?
        .get_password()
        .map_err(|error| match error {
            keyring::Error::NoEntry => "请重新登录后同步剪贴板历史".into(),
            _ => error.into(),
        })
}

fn endpoint(profile: &Profile, route: &str) -> Result<Url> {
    Ok(Url::parse(&profile.server)?.join(&format!("api/history/{route}"))?)
}

#[tauri::command]
pub(crate) fn history_preferences(history: State<'_, History>) -> Settings {
    history.local().preferences.settings.clone()
}

#[tauri::command]
pub(crate) async fn history_state(
    history: State<'_, History>,
    state: State<'_, AppState>,
) -> std::result::Result<Snapshot, String> {
    history.snapshot(account(&state).await).map_err(as_message)
}

fn parse_shortcut(value: &str) -> std::result::Result<Shortcut, String> {
    let shortcut: Shortcut = value.trim().parse().map_err(|error| format!("快捷键无效：{error}"))?;
    if shortcut.mods.is_empty() {
        return Err("快捷键至少需要一个修饰键，例如 Ctrl 或 Alt".into());
    }
    Ok(shortcut)
}

fn register_shortcut(app: &AppHandle, shortcut: Shortcut) -> std::result::Result<(), String> {
    if app.global_shortcut().is_registered(shortcut) {
        return Err("此快捷键已被 ClipShelf 的其他操作使用".into());
    }
    app.global_shortcut().register(shortcut).map_err(|error| format!("无法注册快捷键：{error}"))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn suspend_shortcut(app: &AppHandle) -> std::result::Result<Option<Shortcut>, String> {
    let history = app.state::<History>();
    let previous = history.local().shortcut;
    if let Some(shortcut) = previous {
        app.global_shortcut().unregister(shortcut).map_err(|error| error.to_string())?;
        history.local().shortcut = None;
    }
    Ok(previous)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn restore_shortcut(app: &AppHandle, shortcut: Shortcut) -> std::result::Result<(), String> {
    register_shortcut(app, shortcut)?;
    app.state::<History>().local().shortcut = Some(shortcut);
    Ok(())
}

#[tauri::command]
pub(crate) async fn save_clipboard_shortcut(
    app: AppHandle,
    window: tauri::WebviewWindow,
    history: State<'_, History>,
    state: State<'_, AppState>,
    shortcut: String,
) -> std::result::Result<(), String> {
    if window.label() != "main" {
        return Err("只能在设置页更改快捷键".into());
    }
    let _update = state.shortcut_update.lock().await;
    let _prefs = history.prefs_write.lock().await;
    let next = parse_shortcut(&shortcut)?;
    let (before, previous) = {
        let local = history.local();
        (local.preferences.clone(), local.shortcut)
    };
    let mut preferences = before.clone();
    if previous != Some(next) {
        register_shortcut(&app, next)?;
    }
    let old = previous.filter(|old| *old != next);
    if let Some(old) = old {
        if let Err(error) = app.global_shortcut().unregister(old) {
            app.global_shortcut().unregister(next).map_err(|rollback| format!("{error}；无法撤销新快捷键：{rollback}"))?;
            return Err(format!("无法移除原快捷键：{error}"));
        }
    }
    preferences.settings.shortcut = shortcut.trim().into();
    let result = save(&history.root, &preferences).map_err(as_message);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let result = result.and_then(|()| {
        crate::extended_hotkeys::clear_binding(&app, crate::extended_hotkeys::Action::Clipboard).map_err(|error| {
            match save(&history.root, &before) {
                Ok(()) => error,
                Err(rollback) => format!("{error}；无法恢复原设置：{rollback}"),
            }
        })
    });
    if let Err(error) = result {
        if previous != Some(next) {
            app.global_shortcut().unregister(next).map_err(|rollback| format!("{error}；无法撤销新快捷键：{rollback}"))?;
        }
        if let Some(old) = old {
            register_shortcut(&app, old).map_err(|rollback| format!("{error}；无法恢复原快捷键：{rollback}"))?;
        }
        return Err(error);
    }
    {
        let mut local = history.local();
        local.preferences = preferences;
        local.shortcut = Some(next);
        local.shortcut_error = None;
    }
    updated(&app);
    Ok(())
}

#[tauri::command]
pub(crate) async fn save_search_shortcut(
    app: AppHandle,
    window: tauri::WebviewWindow,
    history: State<'_, History>,
    state: State<'_, AppState>,
    key: crate::quick_search::SearchKey,
) -> std::result::Result<(), String> {
    if window.label() != "main" {
        return Err("只能在设置页更改快捷键".into());
    }
    let _update = state.shortcut_update.lock().await;
    let _prefs = history.prefs_write.lock().await;
    let mut local = history.local();
    let mut preferences = local.preferences.clone();
    preferences.settings.search_key = key;
    save(&history.root, &preferences).map_err(as_message)?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Err(error) = crate::extended_hotkeys::clear_binding(&app, crate::extended_hotkeys::Action::Search) {
        save(&history.root, &local.preferences).map_err(|rollback| format!("{error}；无法恢复原设置：{rollback}"))?;
        return Err(error);
    }
    local.preferences = preferences;
    crate::quick_search::set_key(key);
    drop(local);
    crate::quick_search::start_listener(&app);
    updated(&app);
    Ok(())
}

#[tauri::command]
pub(crate) async fn history_settings(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    mut settings: Settings,
) -> std::result::Result<Snapshot, String> {
    let _prefs = history.prefs_write.lock().await;
    let account = account(&state).await;
    settings.device_name = settings.device_name.trim().to_owned();
    if settings.device_name.is_empty()
        || settings.device_name.contains('\0')
        || settings.device_name.encode_utf16().count() > 80
    {
        return Err("请输入不超过 80 个字符的设备名称".into());
    }
    if !matches!(settings.image_limit_mb, 3 | 5) {
        return Err("图片上限只能选 3 MB 或 5 MB".into());
    }
    let before = history.local().preferences.clone();
    settings.shortcut.clone_from(&before.settings.shortcut);
    settings.search_key = before.settings.search_key;
    let configured = (|| -> Result<()> {
        if settings.autostart != before.settings.autostart {
            if settings.autostart {
                app.autolaunch().enable()?;
            } else {
                app.autolaunch().disable()?;
            }
        }
        let mut local = history.local();
        if before.settings.auto_sync && !settings.auto_sync {
            for file in std::fs::read_dir(&history.root)? {
                let path = file?.path();
                if path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(|stem| stem.strip_prefix("clipboard-"))
                    .is_some_and(|stem| Uuid::parse_str(stem).is_ok())
                    && path
                        .extension()
                        .is_some_and(|extension| extension == "sqlite3")
                {
                    db::discard_pending(&store::open(&path)?)?;
                }
            }
        }
        let preferences = Preferences {
            device_id: before.device_id,
            settings,
        };
        save(&history.root, &preferences)?;
        if preferences.settings.recording != before.settings.recording {
            local.paused = false;
            local.observed = preferences
                .settings
                .recording
                .then(|| (account, sequence()));
        }
        local.preferences = preferences;
        Ok(())
    })();
    configured.map_err(as_message)?;
    history.wake.notify_one();
    if let Err(error) = app.emit("history-preferences", ()) {
        eprintln!("Could not refresh clipboard preferences: {error}");
    }
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_pause(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    paused: bool,
) -> std::result::Result<Snapshot, String> {
    let account = account(&state).await;
    {
        let mut local = history.local();
        if !local.preferences.settings.recording {
            return Err("请先在设置中开启自动记录".into());
        }
        local.paused = paused;
        local.observed = (!paused).then(|| (account, sequence()));
    }
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_copy(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
) -> std::result::Result<Snapshot, String> {
    let account = account(&state).await;
    let result = (|| -> Result<()> {
        let mut local = history.local();
        let database = history.database(account)?;
        db::prune(&database, Utc::now().timestamp_millis())?;
        let (text, image) = db::content(&database, id)?;
        let mut clipboard = arboard::Clipboard::new()?;
        if let Some(png) = image {
            clipboard.set_image(clipboard_image::decode(&png)?)?;
        } else {
            clipboard.set_text(text)?;
        }
        if let Some((account, _)) = local.observed {
            local.observed = Some((account, sequence()));
        }
        db::flag(&database, id, "used", true)
    })();
    result.map_err(as_message)?;
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) fn history_read_clipboard(
    history: State<'_, History>,
) -> std::result::Result<ClipboardPreview, String> {
    let local = history.local();
    let result = (|| -> Result<_> {
        let mut clipboard = arboard::Clipboard::new()?;
        match clipboard.get_text() {
            Ok(text) if !text.trim().is_empty() => return Ok(ClipboardPreview::Text(text)),
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(error) => return Err(error.into()),
        }
        let png = clipboard_image::read(&mut clipboard, local.preferences.settings.image_limit_mb)?
            .ok_or("剪贴板里没有文字或图片")?;
        Ok(ClipboardPreview::Image(STANDARD.encode(png)))
    })();
    result.map_err(as_message)
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase", tag = "kind", content = "data")]
pub(crate) enum ClipboardPreview {
    Text(String),
    Image(String),
}

#[tauri::command]
pub(crate) async fn history_image_preview(
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    thumbnail: Option<bool>,
) -> std::result::Result<String, String> {
    let account = account(&state).await;
    let result = (|| -> Result<_> {
        let _local = history.local();
        let database = history.database(account)?;
        db::prune(&database, Utc::now().timestamp_millis())?;
        let (_, image) = db::content(&database, id)?;
        Ok(image.ok_or("这条记录不是图片")?)
    })()
    .and_then(|png| clipboard_image::preview(png, thumbnail == Some(true)));
    result.map(|png| STANDARD.encode(png)).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_send_image(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    image_png: String,
) -> std::result::Result<Snapshot, String> {
    let account = Some(state.current().await.map_err(as_message)?.account_id);
    let result = (|| -> Result<()> {
        let local = history.local();
        let png =
            clipboard_image::from_base64(&image_png, local.preferences.settings.image_limit_mb)?;
        clipboard_image::decode(&png)?;
        db::insert(
            &history.database(account)?,
            &db::Record {
                id: Uuid::new_v4(),
                device_id: local.preferences.device_id,
                device_name: local.preferences.settings.device_name.clone(),
                text: String::new(),
                recorded_at: Utc::now(),
                image_png: Some(png),
                manual: true,
            },
            true,
        )
    })();
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_sync_now(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
) -> std::result::Result<(), String> {
    let result = history.sync(&state, &app).await;
    history.local().sync_error = result
        .as_ref()
        .err()
        .map(|error| format!("历史同步未完成：{error}"));
    updated(&app);
    let image_result = image_library::sync(&history, &state, &app).await;
    history.local().image_sync_error = image_result
        .as_ref()
        .err()
        .map(|error| format!("图片同步未完成：{error}"));
    updated(&app);
    result.map(|_| ()).and(image_result).map_err(as_message)
}

async fn flag(
    app: &AppHandle,
    history: &History,
    state: &AppState,
    id: Uuid,
    action: &str,
    value: bool,
) -> Result<Snapshot> {
    let account = account(state).await;
    {
        let _local = history.local();
        let database = history.database(account)?;
        db::prune(&database, Utc::now().timestamp_millis())?;
        db::flag(&database, id, action, value)?;
    }
    updated(app);
    history.snapshot(account)
}

#[tauri::command]
pub(crate) async fn history_pin(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    pinned: bool,
) -> std::result::Result<Snapshot, String> {
    flag(&app, &history, &state, id, "pin", pinned)
        .await
        .map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_remove(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
) -> std::result::Result<Snapshot, String> {
    flag(&app, &history, &state, id, "remove", false)
        .await
        .map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_clear(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
) -> std::result::Result<Snapshot, String> {
    let _network = history.network.lock().await;
    let profile = state.profile.lock().await.clone();
    let account = profile.as_ref().map(|profile| profile.account_id);
    let result = async {
        let local_through = {
            let _local = history.local();
            let database = history.database(account)?;
            if db::clear(&database)?.is_some() {
                return Err("已有一次清空请求正在处理".into());
            }
            db::max_row(&database)?
        };
        let through = if let Some(profile) = &profile {
            let scope: Scope = response(
                state
                    .http
                    .post(endpoint(profile, "clear-scope")?)
                    .bearer_auth(token(profile)?),
            )
            .await?;
            scope.through
        } else {
            0
        };
        let _local = history.local();
        db::start_clear(
            &mut history.database(account)?,
            through,
            local_through,
            Utc::now().timestamp_millis(),
        )
    }
    .await;
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_clear_undo(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
) -> std::result::Result<Snapshot, String> {
    let account = account(&state).await;
    let result = (|| -> Result<()> {
        let _local = history.local();
        let mut database = history.database(account)?;
        if !db::clear(&database)?
            .is_some_and(|clear| clear.deadline > Utc::now().timestamp_millis())
        {
            return Err("撤销时间已结束".into());
        }
        db::end_clear(&mut database, false)
    })();
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

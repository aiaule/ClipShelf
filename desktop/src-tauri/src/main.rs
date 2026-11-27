#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clip_hover;
mod clipboard_image;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod extended_hotkeys;
mod favorites;
mod history;
mod history_db;
mod ocr;
mod public_web;
mod quick_capture;
mod quick_search;
mod store;

use keyring::Entry;
use reqwest::{Client, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use store::{Item, Kind, Page, Receipt, Result, Row, Visibility};
use tauri::{
    image::Image, menu::MenuBuilder, tray::TrayIconBuilder, Emitter, Manager, WindowEvent,
};
use tauri_plugin_global_shortcut::ShortcutState;
use tokio::sync::Mutex;
use uuid::Uuid;

const KEYRING_SERVICE: &str = "com.clipshelf.desktop";
const DEVICE_HEADER: &str = "X-ClipShelf-Device";

struct AppState {
    root: PathBuf,
    device: String,
    http: Client,
    profile: Mutex<Option<Profile>>,
    library_epoch: std::sync::atomic::AtomicU64,
    shortcut_update: Mutex<()>,
    shortcut_recorder: std::sync::Mutex<Option<String>>,
    sync: Mutex<()>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    server: String,
    username: String,
    account_id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    account_id: Uuid,
    token: String,
}

#[derive(Deserialize)]
struct Receipts {
    results: Vec<Receipt>,
}

fn validated_url(value: &str) -> Result<Url> {
    let url = Url::parse(value.trim()).map_err(|_| "请输入完整的 HTTP 或 HTTPS 地址")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("只支持 HTTP 或 HTTPS 地址".into());
    }
    Ok(url)
}

fn server_address(value: &str) -> Result<String> {
    let mut url = validated_url(value)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("服务地址不能包含凭据、查询参数或片段".into());
    }
    let path = format!("{}/", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Ok(url.to_string())
}

fn key(account: Uuid) -> Result<Entry> {
    Ok(Entry::new(KEYRING_SERVICE, &account.to_string())?)
}

fn db_path(root: &Path, account: Uuid) -> PathBuf {
    root.join(format!("{account}.sqlite3"))
}

fn load_profile(root: &Path) -> Result<Option<Profile>> {
    match std::fs::read(root.join("profile.json")) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save_profile(root: &Path, profile: &Profile) -> Result<()> {
    let temp = root.join("profile.tmp");
    std::fs::write(&temp, serde_json::to_vec(profile)?)?;
    std::fs::rename(temp, root.join("profile.json"))?;
    Ok(())
}

fn as_message(error: Box<dyn std::error::Error + Send + Sync>) -> String {
    error.to_string()
}

fn network_error(error: reqwest::Error) -> Box<dyn std::error::Error + Send + Sync> {
    if error.is_timeout() {
        "连接超时，本机更改已保留".into()
    } else if error.is_connect() {
        #[cfg(target_os = "macos")]
        return "连不上服务，请检查地址和 macOS 的本地网络权限。本机更改已保留".into();
        #[cfg(not(target_os = "macos"))]
        return "连不上服务，本机更改已保留".into();
    } else if error.is_decode() {
        "无法读取服务响应，请核对服务地址".into()
    } else {
        "与 ClipShelf 服务通信失败".into()
    }
}

async fn response<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
    decode_response(request.send().await.map_err(network_error)?).await
}

async fn decode_response<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    match response.status() {
        StatusCode::OK => Ok(response.json().await.map_err(network_error)?),
        StatusCode::UNAUTHORIZED => Err("账号密码有误或会话已过期，请重新登录".into()),
        StatusCode::TOO_MANY_REQUESTS => Err("登录尝试过多，请稍后再试".into()),
        status => Err(format!("ClipShelf 服务返回 {}", status.as_u16()).into()),
    }
}

impl AppState {
    async fn current(&self) -> Result<Profile> {
        self.profile
            .lock()
            .await
            .clone()
            .ok_or_else(|| "请先连接 ClipShelf".into())
    }

    async fn connect(&self, server: &str, username: &str, password: &str) -> Result<Profile> {
        let _sync = self.sync.lock().await;
        let server = server_address(server)?;
        let username = username.trim().to_ascii_lowercase();
        let endpoint = Url::parse(&server)?.join("api/login")?;
        let session: Session = response(
            self.http
                .post(endpoint)
                .json(&serde_json::json!({"username": username, "password": password})),
        )
        .await?;
        let mut active = self.profile.lock().await;
        if active
            .as_ref()
            .is_some_and(|before| before.account_id != session.account_id)
        {
            return Err("这是另一个账号。若要切换，请先退出当前账号".into());
        }
        let profile = Profile {
            server,
            username,
            account_id: session.account_id,
        };
        store::initialize(&db_path(&self.root, profile.account_id))?;
        key(profile.account_id)?.set_password(&session.token)?;
        save_profile(&self.root, &profile)?;
        if active.is_none() {
            self.library_epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        *active = Some(profile.clone());
        Ok(profile)
    }

    async fn synchronize(&self) -> Result<bool> {
        let _sync = self.sync.lock().await;
        let profile = self.current().await?;
        let path = db_path(&self.root, profile.account_id);
        let key = key(profile.account_id)?;
        let token = match key.get_password() {
            Ok(token) => token,
            Err(keyring::Error::NoEntry) => return Err("找不到登录凭据，请重新登录".into()),
            Err(error) => return Err(error.into()),
        };
        let base = Url::parse(&profile.server)?;
        let push = base.join("api/operations")?;
        let pull = base.join("api/changes")?;
        let mut changed = false;
        let mut upgrade_required = false;
        loop {
            let operations = store::batch(&mut store::open(&path)?)?;
            if operations.is_empty() {
                break;
            }
            let device_write = operations.iter().any(|op| {
                op.item
                    .as_ref()
                    .is_some_and(|item| item.visibility == Visibility::Device)
            });
            let custom_icon = operations
                .iter()
                .any(|op| op.item.as_ref().is_some_and(|item| item.icon_url.is_some()));
            let summary_write = operations.iter().any(|op| op.item.as_ref().is_some_and(|item| item.summary.is_some()));
            let endpoint = if summary_write {
                base.join("api/favorite-summaries/operations")?
            } else if custom_icon {
                base.join("api/bookmark-icons/operations")?
            } else if device_write {
                base.join("api/device-items/operations")?
            } else {
                push.clone()
            };
            let reply = self
                .http
                .post(endpoint)
                .bearer_auth(&token)
                .header(DEVICE_HEADER, &self.device)
                .json(&serde_json::json!({"operations": operations}))
                .send()
                .await
                .map_err(network_error)?;
            if (summary_write || custom_icon || device_write) && reply.status() == StatusCode::NOT_FOUND {
                upgrade_required = true;
                break;
            }
            let receipts: Receipts = decode_response(reply).await?;
            store::receipts(&mut store::open(&path)?, &operations, &receipts.results)?;
            changed = true;
        }
        loop {
            let cursor = store::cursor(&store::open(&path)?)?;
            let page: Page = response(
                self.http
                    .get(pull.clone())
                    .bearer_auth(&token)
                    .header(DEVICE_HEADER, &self.device)
                    .query(&[("cursor", cursor), ("limit", 100)]),
            )
            .await?;
            let more = page.has_more;
            changed |= !page.changes.is_empty();
            store::apply(&mut store::open(&path)?, page)?;
            if !more {
                break;
            }
        }
        if upgrade_required {
            return Err("请先升级飞牛，收藏更改已保留在本机".into());
        }
        Ok(changed)
    }

    async fn database(&self) -> Result<rusqlite::Connection> {
        self.library(
            self.profile
                .lock()
                .await
                .as_ref()
                .map(|profile| profile.account_id),
        )
    }

    fn library(&self, account: Option<Uuid>) -> Result<rusqlite::Connection> {
        let path = account.map_or_else(
            || self.root.join("favorites-local.sqlite3"),
            |id| db_path(&self.root, id),
        );
        store::open(&path)
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn valid_item(item: &Item) -> Result<()> {
    if [&item.title, &item.text, &item.url]
        .into_iter()
        .chain(&item.tags)
        .any(|value| value.contains('\0'))
    {
        return Err("文字中含有空字符，请移除后再保存".into());
    }
    if item.summary.as_ref().is_some_and(|summary| {
        !matches!(item.kind, Kind::Note | Kind::Bookmark) || summary.trim().is_empty()
            || utf16_len(summary) > 2048 || summary.contains('\0')
    }) {
        return Err("摘要无效或内容过长".into());
    }
    if utf16_len(&item.title) > 512
        || utf16_len(&item.text) > 16384
        || utf16_len(&item.url) > 4096
        || item.tags.len() > 20
        || item
            .tags
            .iter()
            .any(|tag| tag.is_empty() || utf16_len(tag) > 64)
    {
        return Err("内容太长，请缩短后重试".into());
    }
    match item.kind {
        Kind::Bookmark => {
            if item.title.trim().is_empty() || !item.text.is_empty() {
                return Err("书签需要标题和网址".into());
            }
            validated_url(&item.url)?;
        }
        Kind::Note if item.text.trim().is_empty() || !item.url.is_empty() => {
            return Err("请填写常用文本".into())
        }
        Kind::Inbox
            if item.text.trim().is_empty()
                || !item.title.is_empty()
                || !item.url.is_empty()
                || item.visibility != Visibility::Shared
                || !item.tags.is_empty() =>
        {
            return Err("收件箱只接受非空纯文本".into())
        }
        Kind::Folder | Kind::File | Kind::Command
            if item.visibility != Visibility::Device
                || item.title.trim().is_empty()
                || item.text.trim().is_empty()
                || !item.url.is_empty() =>
        {
            return Err("文件、文件夹和命令需要标题和内容，且仅本机可见".into())
        }
        _ => {}
    }
    if let Some(icon) = &item.icon_url {
        if item.kind != Kind::Bookmark
            || utf16_len(icon) > 4096
            || icon.chars().any(char::is_control)
        {
            return Err("图标网址无效".into());
        }
        favorites::icon_url(icon)?;
    }
    Ok(())
}

#[tauri::command]
async fn status(state: tauri::State<'_, AppState>) -> std::result::Result<Option<Profile>, String> {
    Ok(state.profile.lock().await.clone())
}

#[tauri::command]
async fn connect(
    app: tauri::AppHandle,
    history: tauri::State<'_, history::History>,
    state: tauri::State<'_, AppState>,
    server: String,
    username: String,
    password: String,
) -> std::result::Result<Profile, String> {
    let profile = state
        .connect(&server, &username, &password)
        .await
        .map_err(as_message)?;
    history.profile_changed(&app);
    Ok(profile)
}

#[tauri::command]
async fn disconnect(
    app: tauri::AppHandle,
    history: tauri::State<'_, history::History>,
    state: tauri::State<'_, AppState>,
) -> std::result::Result<(), String> {
    let _sync = state.sync.lock().await;
    let mut active = state.profile.lock().await;
    if let Some(profile) = active.as_ref() {
        match key(profile.account_id)
            .map_err(as_message)?
            .delete_credential()
        {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(error) => return Err(error.to_string()),
        }
        std::fs::remove_file(state.root.join("profile.json")).map_err(|error| error.to_string())?;
        *active = None;
        state.library_epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        history.profile_changed(&app);
    }
    Ok(())
}

#[tauri::command]
async fn list_items(state: tauri::State<'_, AppState>) -> std::result::Result<Vec<Row>, String> {
    store::rows(&state.database().await.map_err(as_message)?).map_err(as_message)
}

#[tauri::command]
async fn save_item(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: Option<Uuid>,
    version: i64,
    item: Option<Item>,
) -> std::result::Result<Vec<Row>, String> {
    if version < 0 || id.is_none() && (item.is_none() || version != 0) {
        return Err("无效的本地操作".into());
    }
    if let Some(item) = &item {
        valid_item(item).map_err(as_message)?;
    }
    let active = state.profile.lock().await;
    let account = active.as_ref().map(|profile| profile.account_id);
    let db = state.write_favorite(account, id.unwrap_or_else(Uuid::new_v4), version, item.as_ref()).map_err(as_message)?;
    app.emit("favorites-updated", ())
        .map_err(|error| error.to_string())?;
    store::rows(&db).map_err(as_message)
}

impl AppState {
    fn write_favorite(&self, account: Option<Uuid>, id: Uuid, version: i64, item: Option<&Item>) -> Result<rusqlite::Connection> {
        let mut db = self.library(account)?;
        if account.is_some() {
            store::save(&mut db, id, version, item)?;
        } else {
            store::save_local(&mut db, id, item)?;
        }
        Ok(db)
    }
}

#[tauri::command]
async fn resolve_item(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: Uuid,
    keep_local: bool,
) -> std::result::Result<Vec<Row>, String> {
    let mut db = state.database().await.map_err(as_message)?;
    store::resolve(&mut db, id, keep_local).map_err(as_message)?;
    app.emit("favorites-updated", ())
        .map_err(|error| error.to_string())?;
    store::rows(&db).map_err(as_message)
}

#[tauri::command]
async fn sync_items(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> std::result::Result<(), String> {
    let result = state.synchronize().await.map_err(as_message)?;
    if result {
        app.emit("favorites-updated", ())
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn copy_text(
    history: tauri::State<'_, history::History>,
    text: String,
) -> std::result::Result<(), String> {
    history.write_clipboard(text).map_err(as_message)
}

#[tauri::command]
async fn update_inbox_local(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: Uuid,
    action: String,
    text: Option<String>,
    pinned: Option<bool>,
) -> std::result::Result<(), String> {
    match (action.as_str(), text.as_deref(), pinned) {
        ("edit", Some(text), None) => valid_item(&Item {
            kind: Kind::Inbox,
            text: text.into(),
            title: String::new(),
            url: String::new(),
            icon_url: None,
            tags: Vec::new(),
            summary: None,
            visibility: Visibility::Shared,
        })
        .map_err(as_message)?,
        ("pin", None, Some(_)) | ("remove", None, None) => (),
        _ => return Err("无效的收件箱操作".into()),
    }
    let mut database = state.database().await.map_err(as_message)?;
    store::update_inbox_local(&mut database, id, &action, text.as_deref(), pinned)
        .map_err(as_message)?;
    app.emit("inbox-updated", ())
        .map_err(|error| error.to_string())?;
    history::updated(&app);
    Ok(())
}

#[tauri::command]
fn open_bookmark(url: String) -> std::result::Result<(), String> {
    let url = validated_url(&url).map_err(as_message)?;
    open::that(url.as_str()).map_err(|error| error.to_string())
}

fn show(app: &tauri::AppHandle, label: &str) -> std::result::Result<(), String> {
    let app = app.clone();
    let label = label.to_owned();
    app.clone()
        .run_on_main_thread(move || {
            if let Err(error) = show_only(&app, &label) {
                eprintln!("Could not open ClipShelf: {error}");
            }
        })
        .map_err(|error| error.to_string())
}

fn hide_other_windows(app: &tauri::AppHandle, target: &str) -> tauri::Result<()> {
    for label in ["main", "history", "search"] {
        clip_hover::dismiss(app, label)?;
        if label != target {
            app.get_webview_window(label)
                .expect("ClipShelf window is configured")
                .hide()?;
        }
    }
    Ok(())
}

fn show_only(app: &tauri::AppHandle, label: &str) -> std::result::Result<(), String> {
    hide_other_windows(app, label).map_err(|error| error.to_string())?;
    let window = app
        .get_webview_window(label)
        .ok_or_else(|| format!("找不到窗口：{label}"))?;
    window
        .show()
        .and_then(|_| window.unminimize())
        .and_then(|_| window.set_focus())
        .map_err(|error| error.to_string())
}

fn show_from_os(app: &tauri::AppHandle, label: &str) {
    if let Err(error) = show(app, label) {
        eprintln!("Could not open ClipShelf: {error}");
    }
}

#[tauri::command]
fn show_main(app: tauri::AppHandle) -> std::result::Result<(), String> {
    show(&app, "main")
}

#[tauri::command]
fn set_shortcut_recording(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    recorder: String,
    recording: bool,
) -> std::result::Result<(), String> {
    if window.label() != "main" {
        return Err("只能在设置页录入快捷键".into());
    }
    let mut active = state.shortcut_recorder.lock().unwrap();
    if recording {
        *active = Some(recorder);
    } else if active.as_ref() == Some(&recorder) {
        *active = None;
    }
    Ok(())
}

fn record_registered_shortcut(app: &tauri::AppHandle, shortcut: &tauri_plugin_global_shortcut::Shortcut) -> bool {
    let state = app.state::<AppState>();
    let recorder = state.shortcut_recorder.lock().unwrap().clone();
    let Some(recorder) = recorder else {
        return false;
    };
    let window = app.get_webview_window("main").expect("main window is configured");
    if !window.is_focused().unwrap_or(false) {
        return false;
    }
    if let Err(error) = window.emit("shortcut-recorded", (recorder, shortcut.to_string())) {
        eprintln!("无法回传快捷键：{error}");
    }
    true
}

#[tauri::command]
fn show_history(app: tauri::AppHandle) -> std::result::Result<(), String> {
    show(&app, "history")
}

fn main() {
    tauri::Builder::default()
        .manage(clip_hover::Hover::default())
        .manage(quick_search::SearchPlacement::default())
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--background") {
                show_from_os(app, "main");
            }
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .arg("--background")
                .build(),
        )
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() == ShortcutState::Pressed && app.state::<history::History>().is_shortcut(shortcut)
                        && !record_registered_shortcut(app, shortcut) {
                        show_from_os(app, "history");
                    }
                })
                .build(),
        )
        .setup(move |app| {
            let root = app.path().app_data_dir()?;
            std::fs::create_dir_all(&root)?;
            store::initialize(&root.join("favorites-local.sqlite3"))
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let profile =
                load_profile(&root).map_err(|error| std::io::Error::other(error.to_string()))?;
            if let Some(profile) = &profile {
                store::initialize(&db_path(&root, profile.account_id))
                    .map_err(|error| std::io::Error::other(error.to_string()))?;
            }
            let http = Client::builder()
                .timeout(Duration::from_secs(8))
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let capture = quick_capture::QuickCapture::load(&root)?;
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            app.manage(extended_hotkeys::ExtendedHotkeys::load(&root)?);
            app.manage(ocr::Ocr::load(&root)?);
            app.manage(
                history::History::new(&root)
                    .map_err(|error| std::io::Error::other(error.to_string()))?,
            );
            app.manage(AppState {
                device: favorites::device_secret(&root)
                    .map_err(|error| std::io::Error::other(error.to_string()))?,
                root,
                http,
                profile: Mutex::new(profile),
                library_epoch: Default::default(),
                shortcut_update: Mutex::new(()),
                shortcut_recorder: Default::default(),
                sync: Mutex::new(()),
            });
            app.manage(capture);
            for config in &app.config().app.windows {
                if !matches!(config.label.as_str(), "main" | "history" | "search") {
                    continue;
                }
                let mut config = config.clone();
                if cfg!(target_os = "windows") && config.label == "search" {
                    config.shadow = false;
                    config.window_effects = None;
                }
                tauri::WebviewWindowBuilder::from_config(app, &config)?.build()?;
            }
            app.get_webview_window("clip-preview")
                .expect("clip preview window is configured")
                .set_ignore_cursor_events(true)?;
            let menu = MenuBuilder::new(app)
                .text("search", "快捷搜索")
                .text("history", "剪贴板")
                .text("ocr", "框选取字")
                .text("open", "打开 ClipShelf")
                .separator()
                .text("quit", "退出")
                .build()?;
            TrayIconBuilder::new()
                .icon(Image::from_bytes(include_bytes!("../icons/32x32.png"))?)
                .tooltip("ClipShelf")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => show_from_os(app, "main"),
                    "search" => quick_search::show_from_os(app),
                    "history" => show_from_os(app, "history"),
                    "ocr" => ocr::start(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            app.state::<history::History>().setup(app.handle());
            quick_capture::setup(app.handle());
            ocr::setup(app.handle());
            quick_search::start_listener(app.handle());
            #[cfg(target_os = "macos")]
            extended_hotkeys::start(app.handle());
            history::start(app.handle());
            if !std::env::args().any(|arg| arg == "--background") {
                show_from_os(app.handle(), "main");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, WindowEvent::Focused(false)) {
                *window.state::<AppState>().shortcut_recorder.lock().unwrap() = None;
            }
            if window.label() == ocr::WINDOW && matches!(event, WindowEvent::Focused(false) | WindowEvent::CloseRequested { .. }) {
                ocr::lost_focus(window.app_handle());
            }
            if matches!(window.label(), "main" | "history" | "search")
                && matches!(
                    event,
                    WindowEvent::Focused(false)
                        | WindowEvent::Moved(_)
                        | WindowEvent::Resized(_)
                        | WindowEvent::CloseRequested { .. }
                )
            {
                if let Err(error) = clip_hover::dismiss(window.app_handle(), window.label()) {
                    eprintln!("Could not hide clip preview: {error}");
                }
            }
            if window.label() == "search" && matches!(event, WindowEvent::Focused(false)) {
                #[cfg(target_os = "windows")]
                let hidden = quick_search::dismiss_on_blur(window);
                #[cfg(not(target_os = "windows"))]
                let hidden = window.hide();
                if let Err(error) = hidden {
                    eprintln!("Could not hide quick search: {error}");
                }
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if let Err(error) = window.hide() {
                    eprintln!("Could not hide ClipShelf: {error}");
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            extended_hotkeys::extended_hotkey_preferences,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            extended_hotkeys::save_extended_hotkey,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            extended_hotkeys::enable_extended_hotkeys,
            ocr::ocr_preferences,
            ocr::set_ocr_shortcut,
            ocr::ocr_pending,
            ocr::ocr_preview,
            ocr::ocr_show,
            ocr::ocr_cancel,
            ocr::ocr_finish,
            status,
            connect,
            disconnect,
            list_items,
            save_item,
            resolve_item,
            sync_items,
            copy_text,
            open_bookmark,
            favorites::open_favorite,
            favorites::bookmark_icon,
            show_main,
            set_shortcut_recording,
            show_history,
            clip_hover::show_clip_hover,
            clip_hover::hide_clip_hover,
            clip_hover::clip_hover_content,
            clip_hover::present_clip_hover,
            quick_search::show_quick_search,
            quick_search::resize_quick_search,
            quick_search::hide_quick_search,
            quick_search::quick_search_data,
            quick_search::quick_search_shortcut_status,
            quick_search::enable_quick_search_shortcut,
            quick_capture::capture_preferences,
            quick_capture::capture_shortcut_preferences,
            quick_capture::save_capture_shortcut,
            quick_capture::save_capture_ai,
            quick_capture::test_capture_ai,
            quick_capture::capture_notice,
            quick_capture::present_capture_notice,
            history::history_preferences,
            history::history_state,
            history::history_settings,
            history::save_clipboard_shortcut,
            history::save_search_shortcut,
            history::history_pause,
            history::history_copy,
            history::history_read_clipboard,
            history::history_image_preview,
            history::history_send_image,
            history::history_sync_now,
            history::history_pin,
            history::history_remove,
            history::history_clear,
            history::history_clear_undo,
            update_inbox_local,
            history::image_library::history_edit_text,
            history::image_library::history_rename_image,
            history::image_library::image_favorites,
            history::image_library::image_favorite,
            history::image_library::choose_favorite_image,
            history::image_library::import_favorite_image,
            history::image_library::image_favorite_rename,
            history::image_library::image_favorite_remove,
            history::image_library::image_favorite_copy,
            history::image_library::image_favorite_preview,
            history::image_library::image_favorite_pin
        ])
        .run(tauri::generate_context!())
        .expect("Could not start ClipShelf");
}

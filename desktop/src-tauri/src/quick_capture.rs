mod ai;
mod platform;

use crate::{
    as_message,
    store::{Item, Kind, Visibility},
    valid_item, validated_url, AppState, KEYRING_SERVICE,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Mutex,
    },
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, State, WebviewWindow, WebviewWindowBuilder,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use uuid::Uuid;

#[derive(Clone, Default, Deserialize, Serialize)]
struct Settings {
    shortcut: Option<String>,
    ai: AiSettings,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AiSettings {
    enabled: bool,
    base_url: String,
    model: String,
}

impl AiSettings {
    fn endpoint(&self) -> Result<reqwest::Url, String> {
        if self.base_url.is_empty() {
            return Err("请填写 AI 接口地址".into());
        }
        if self.model.is_empty() || self.model.len() > 256 || self.model.chars().any(char::is_control) {
            return Err("请填写有效的模型名".into());
        }
        ai::endpoint(&self.base_url).map_err(as_message)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preferences {
    ai: AiSettings,
    has_key: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShortcutPreferences {
    shortcut: Option<String>,
    shortcut_error: Option<String>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Notice {
    id: u32,
    message: String,
    error: bool,
}

pub(crate) struct QuickCapture {
    path: PathBuf,
    settings: tokio::sync::Mutex<Settings>,
    shortcut_error: Mutex<Option<String>>,
    registered: Mutex<Option<Shortcut>>,
    pressed: AtomicBool,
    busy: AtomicBool,
    notice_id: AtomicU32,
    notice: Mutex<Option<Notice>>,
}

impl QuickCapture {
    pub(crate) fn load(root: &Path) -> std::io::Result<Self> {
        let path = root.join("quick-capture.json");
        let settings = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|error| std::io::Error::other(format!("无法读取快捷收藏设置：{error}")))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            settings: tokio::sync::Mutex::new(settings),
            shortcut_error: Mutex::default(),
            registered: Mutex::default(),
            pressed: AtomicBool::default(),
            busy: AtomicBool::default(),
            notice_id: AtomicU32::default(),
            notice: Mutex::default(),
        })
    }

    fn persist(&self, settings: &Settings) -> Result<(), String> {
        let temp = self.path.with_extension("tmp");
        std::fs::write(
            &temp,
            serde_json::to_vec(settings).map_err(|error| error.to_string())?,
        )
        .and_then(|_| std::fs::rename(temp, &self.path))
        .map_err(|error| format!("无法保存快捷收藏设置：{error}"))
    }
}

fn parse_shortcut(value: &str) -> Result<Shortcut, String> {
    let shortcut: Shortcut = value
        .trim()
        .parse()
        .map_err(|error| format!("快捷键无效：{error}"))?;
    if shortcut.mods.is_empty() {
        return Err("快捷键至少需要一个修饰键".into());
    }
    Ok(shortcut)
}

fn register(app: &AppHandle, shortcut: Shortcut) -> Result<(), String> {
    if app.global_shortcut().is_registered(shortcut) {
        return Err("此快捷键已被 ClipShelf 的其他操作使用".into());
    }
    app.global_shortcut()
        .on_shortcut(shortcut, |app, shortcut, event| {
            handle_shortcut(app, shortcut, event.state())
        })
        .map_err(|error| format!("无法注册收藏快捷键：{error}"))
}

pub(crate) fn setup(app: &AppHandle) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if crate::extended_hotkeys::uses_extended(app, crate::extended_hotkeys::Action::Favorite) {
        return;
    }
    let state = app.state::<QuickCapture>();
    let settings = state
        .settings
        .try_lock()
        .expect("capture settings are available at startup");
    if let Some(value) = &settings.shortcut {
        match parse_shortcut(value).and_then(|shortcut| {
            register(app, shortcut)?;
            Ok(shortcut)
        }) {
            Ok(shortcut) => *state.registered.lock().unwrap() = Some(shortcut),
            Err(error) => *state.shortcut_error.lock().unwrap() = Some(error),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn suspend_shortcut(app: &AppHandle) -> Result<Option<Shortcut>, String> {
    let state = app.state::<QuickCapture>();
    let previous = *state.registered.lock().unwrap();
    if let Some(shortcut) = previous {
        app.global_shortcut().unregister(shortcut).map_err(|error| error.to_string())?;
        *state.registered.lock().unwrap() = None;
        state.pressed.store(false, Ordering::Relaxed);
    }
    Ok(previous)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn restore_shortcut(app: &AppHandle, shortcut: Shortcut) -> Result<(), String> {
    register(app, shortcut)?;
    *app.state::<QuickCapture>().registered.lock().unwrap() = Some(shortcut);
    Ok(())
}

fn credential() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, "quick-capture-ai")
        .map_err(|_| "无法打开 AI 密钥存储".into())
}

fn read_key() -> Result<Option<String>, String> {
    match credential()?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("无法读取 AI 密钥".into()),
    }
}

fn write_key(value: Option<&str>) -> Result<(), String> {
    let entry = credential()?;
    match value {
        Some(value) => entry.set_password(value),
        None => entry.delete_credential(),
    }
    .or_else(|error| {
        if value.is_none() && matches!(error, keyring::Error::NoEntry) {
            Ok(())
        } else {
            Err(error)
        }
    })
    .map_err(|_| "无法更新 AI 密钥".into())
}

#[tauri::command]
pub(crate) async fn capture_preferences(
    state: State<'_, QuickCapture>,
) -> Result<Preferences, String> {
    let settings = state.settings.lock().await;
    Ok(Preferences {
        ai: settings.ai.clone(),
        has_key: read_key()?.is_some(),
    })
}

#[tauri::command]
pub(crate) async fn capture_shortcut_preferences(state: State<'_, QuickCapture>) -> Result<ShortcutPreferences, String> {
    let settings = state.settings.lock().await;
    Ok(ShortcutPreferences {
        shortcut: settings.shortcut.clone(),
        shortcut_error: state.shortcut_error.lock().unwrap().clone(),
    })
}

#[tauri::command]
pub(crate) async fn save_capture_shortcut(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, QuickCapture>,
    app_state: State<'_, AppState>,
    shortcut: Option<String>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("只能在设置页更改快捷键".into());
    }
    let _shortcut_update = app_state.shortcut_update.lock().await;
    let mut settings = state.settings.lock().await;
    let next = shortcut.as_deref().map(parse_shortcut).transpose()?;
    let before = *state.registered.lock().unwrap();
    let mut updated = settings.clone();
    updated.shortcut = shortcut.map(|value| value.trim().into());
    if next != before {
        if let Some(shortcut) = next {
            register(&app, shortcut)?;
        }
        if let Some(previous) = before {
            if let Err(error) = app.global_shortcut().unregister(previous) {
                if let Some(shortcut) = next {
                    app.global_shortcut()
                        .unregister(shortcut)
                        .map_err(|rollback| {
                            format!("无法移除旧快捷键：{error}，也无法撤销新快捷键：{rollback}")
                        })?;
                }
                return Err(format!("无法移除旧快捷键：{error}"));
            }
        }
    }
    let persisted = state.persist(&updated);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let persisted = persisted.and_then(|()| {
        crate::extended_hotkeys::clear_binding(&app, crate::extended_hotkeys::Action::Favorite).map_err(|error| {
            match state.persist(&settings) {
                Ok(()) => error,
                Err(rollback) => format!("{error}；无法恢复原设置：{rollback}"),
            }
        })
    });
    if let Err(error) = persisted {
        if next != before {
            if let Some(shortcut) = next {
                app.global_shortcut()
                    .unregister(shortcut)
                    .map_err(|rollback| format!("{error}，也无法撤销新快捷键：{rollback}"))?;
            }
            if let Some(shortcut) = before {
                register(&app, shortcut)
                    .map_err(|rollback| format!("{error}，也无法恢复旧快捷键：{rollback}"))?;
            }
        }
        return Err(error);
    }
    *state.registered.lock().unwrap() = next;
    if next != before {
        state.pressed.store(false, Ordering::Relaxed);
    }
    *state.shortcut_error.lock().unwrap() = None;
    *settings = updated;
    Ok(())
}

#[tauri::command]
pub(crate) async fn save_capture_ai(
    state: State<'_, QuickCapture>,
    mut ai: AiSettings,
    api_key: Option<String>,
) -> Result<(), String> {
    let mut settings = state.settings.lock().await;
    ai.base_url = ai.base_url.trim().trim_end_matches('/').to_owned();
    ai.model = ai.model.trim().to_owned();
    let configured = ai.enabled
        || !ai.base_url.is_empty()
        || !ai.model.is_empty()
        || api_key.as_ref().is_some_and(|key| !key.is_empty());
    let endpoint = configured.then(|| ai.endpoint()).transpose()?;
    let old_key = read_key()?;
    if api_key.is_none()
        && old_key.is_some()
        && settings.ai.base_url != ai.base_url
        && !endpoint.is_some_and(|new| {
            settings.ai.endpoint().is_ok_and(|old| old.origin() == new.origin())
        })
    {
        return Err("更换接口域名时，请重新填写或清除密钥".into());
    }
    if let Some(key) = &api_key {
        if key.len() > 4096 || key.chars().any(|character| !character.is_ascii_graphic()) {
            return Err("AI 密钥格式无效".into());
        }
        write_key((!key.is_empty()).then_some(key.as_str()))?;
    }
    let updated = Settings {
        ai,
        shortcut: settings.shortcut.clone(),
    };
    if let Err(error) = state.persist(&updated) {
        if api_key.is_some() {
            write_key(old_key.as_deref())
                .map_err(|rollback| format!("{error}，且无法恢复密钥：{rollback}"))?;
        }
        return Err(error);
    }
    *settings = updated;
    Ok(())
}

#[tauri::command]
pub(crate) async fn test_capture_ai(state: State<'_, QuickCapture>) -> Result<(), String> {
    let (ai, key) = {
        let settings = state.settings.lock().await;
        (settings.ai.clone(), read_key()?)
    };
    ai::analyze(
        ai.endpoint()?,
        &ai.model,
        key.as_deref(),
        "ClipShelf 用快捷键收藏选中文字，并用标签整理收藏。",
    )
    .await
    .map(|_| ())
    .map_err(as_message)
}

fn handle_shortcut(app: &AppHandle, shortcut: &Shortcut, event: ShortcutState) {
    let state = app.state::<QuickCapture>();
    if state.registered.lock().unwrap().as_ref() != Some(shortcut) {
        return;
    }
    if event == ShortcutState::Released {
        state.pressed.store(false, Ordering::Relaxed);
        return;
    }
    if state.pressed.swap(true, Ordering::Relaxed) || crate::record_registered_shortcut(app, shortcut) {
        return;
    }
    start_capture(app);
}

pub(crate) fn start_capture(app: &AppHandle) {
    let state = app.state::<QuickCapture>();
    if state.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let epoch = app
        .state::<AppState>()
        .library_epoch
        .load(Ordering::Relaxed);
    let foreground = platform::foreground();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = capture(&app, epoch, foreground).await;
        let (message, error) = match result {
            Ok(message) => (message, false),
            Err(error) => (error, true),
        };
        if let Err(error) = notify(&app, message, error) {
            eprintln!("无法显示快捷收藏反馈：{error}");
        }
        app.state::<QuickCapture>()
            .busy
            .store(false, Ordering::Release);
    });
}

fn item_from_capture(capture: platform::Capture) -> Result<Item, String> {
    let mut item = Item {
        kind: Kind::Note,
        title: String::new(),
        text: String::new(),
        url: String::new(),
        icon_url: None,
        tags: Vec::new(),
        summary: None,
        visibility: Visibility::Shared,
    };
    match capture {
        platform::Capture::Text(text) => item.text = text,
        platform::Capture::Bookmark { title, url } => {
            let address =
                validated_url(&url).map_err(|_| "当前标签页不是可收藏的网页".to_owned())?;
            if !address.username().is_empty() || address.password().is_some() {
                return Err("不收藏带登录凭据的网页地址".into());
            }
            item.kind = Kind::Bookmark;
            item.title = if title.trim().is_empty() {
                address.host_str().unwrap().into()
            } else {
                title
                    .trim()
                    .chars()
                    .scan(0, |length, character| {
                        *length += character.len_utf16();
                        (*length <= 512).then_some(character)
                    })
                    .collect()
            };
            item.url = address.into();
        }
        platform::Capture::Empty => return Err("没有选中文字".into()),
    }
    valid_item(&item).map_err(as_message)?;
    Ok(item)
}

async fn capture(
    app: &AppHandle,
    epoch: u64,
    foreground: platform::Foreground,
) -> Result<String, String> {
    let captured = tauri::async_runtime::spawn_blocking(move || platform::capture(foreground))
        .await
        .map_err(|error| format!("快捷收藏读取失败：{error}"))??;
    let mut item = item_from_capture(captured)?;
    let state = app.state::<QuickCapture>();
    let analysis = {
        let settings = state.settings.lock().await;
        settings
            .ai
            .enabled
            .then(|| (settings.ai.clone(), read_key()))
    };
    let app_state = app.state::<AppState>();
    if app_state.library_epoch.load(Ordering::Relaxed) != epoch {
        return Err("账号已切换，本次没有保存".into());
    }
    let mut message = if item.kind == Kind::Note {
        "已收藏文字".to_owned()
    } else {
        "已收藏网页".to_owned()
    };
    if let Some((config, key)) = analysis {
        if let Err(error) = notify(app, "正在用 AI 整理…".into(), false) {
            eprintln!("无法显示快捷收藏进度：{error}");
        }
        let result = async {
            let key = key?;
            let endpoint = config.endpoint()?;
            let result = if item.kind == Kind::Note {
                Some(ai::analyze(endpoint, &config.model, key.as_deref(), &item.text).await)
            } else {
                match tokio::time::timeout(Duration::from_secs(8), ai::public_text(&item.url)).await {
                    Ok(Ok(text)) => Some(ai::analyze(endpoint, &config.model, key.as_deref(), &text).await),
                    _ => {
                        item.tags = ai::bookmark_tags(endpoint, &config.model, key.as_deref(), &item.title, &item.url)
                            .await.map_err(as_message)?;
                        None
                    }
                }
            };
            result.transpose().map_err(as_message)
        }
        .await;
        match result {
            Ok(Some(result)) => {
                item.title = result.title;
                item.summary = Some(result.summary);
                item.tags = result.tags;
            }
            Ok(None) => message = format!("{message}。未读到正文，已按标题生成标签"),
            Err(error) => message = format!("{message}，未整理。{error}"),
        }
    }
    let active = app_state.profile.lock().await;
    if app_state.library_epoch.load(Ordering::Relaxed) != epoch {
        return Err("账号已切换，本次没有保存".into());
    }
    valid_item(&item).map_err(as_message)?;
    app_state
        .write_favorite(
            active.as_ref().map(|profile| profile.account_id),
            Uuid::new_v4(),
            0,
            Some(&item),
        )
        .map_err(as_message)?;
    drop(active);
    if let Err(error) = app.emit("favorites-updated", ()) {
        eprintln!("无法刷新收藏列表：{error}");
    }
    Ok(message)
}

pub(crate) fn notify(app: &AppHandle, message: String, error: bool) -> tauri::Result<()> {
    let state = app.state::<QuickCapture>();
    let id = state
        .notice_id
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    let notice = Notice { id, message, error };
    *state.notice.lock().unwrap() = Some(notice);
    let window = if let Some(window) = app.get_webview_window("capture-notice") {
        window
    } else {
        let config = app
            .config()
            .app
            .windows
            .iter()
            .find(|window| window.label == "capture-notice")
            .expect("capture notice window is configured");
        let window = WebviewWindowBuilder::from_config(app, config)?.build()?;
        window.set_ignore_cursor_events(true)?;
        window
    };
    if let Some(monitor) = app
        .cursor_position()
        .ok()
        .and_then(|position| {
            app.monitor_from_point(position.x, position.y)
                .ok()
                .flatten()
        })
        .or(app.primary_monitor()?)
    {
        let work = monitor.work_area();
        let scale = monitor.scale_factor();
        window.set_position(PhysicalPosition::new(
            work.position.x + (work.size.width as i32 - (372.0 * scale) as i32).max(0),
            work.position.y + (16.0 * scale) as i32,
        ))?;
    }
    app.emit_to("capture-notice", "capture-notice-changed", ())
}

#[tauri::command]
pub(crate) fn capture_notice(
    window: WebviewWindow,
    state: State<'_, QuickCapture>,
) -> Result<Option<Notice>, String> {
    if window.label() != "capture-notice" {
        return Err("不是收藏提示窗口".into());
    }
    Ok(state.notice.lock().unwrap().clone())
}

#[tauri::command]
pub(crate) fn present_capture_notice(
    window: WebviewWindow,
    state: State<'_, QuickCapture>,
    id: u32,
    visible: bool,
) -> Result<(), String> {
    if window.label() != "capture-notice" {
        return Err("不是收藏提示窗口".into());
    }
    let mut notice = state.notice.lock().unwrap();
    if notice.as_ref().is_some_and(|notice| notice.id == id) {
        if visible {
            window.show()
        } else {
            *notice = None;
            window.hide()
        }
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

mod engine;
mod platform;

use crate::{history::History, quick_capture, AppState};
use image::{codecs::jpeg::JpegEncoder, imageops, RgbImage};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tauri::{ipc::Response, AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

pub(crate) const WINDOW: &str = "ocr-overlay";
const DEFAULT_SHORTCUT: &str = "Ctrl+Alt+R";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preferences {
    shortcut: Option<String>,
    shortcut_error: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Settings {
    shortcut: Option<String>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Capturing,
    Selecting {
        id: u32,
        frame: RgbImage,
        shown: bool,
    },
    Recognizing,
}

#[derive(Default)]
struct Capture {
    next_id: u32,
    phase: Phase,
}

pub(crate) struct Ocr {
    path: PathBuf,
    preferences: Mutex<Preferences>,
    registered: Mutex<Option<Shortcut>>,
    capture: Mutex<Capture>,
}

impl Ocr {
    pub(crate) fn load(root: &Path) -> std::io::Result<Self> {
        let path = root.join("ocr-settings.json");
        let settings = match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice::<Settings>(&bytes).map_err(std::io::Error::other)?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings {
                shortcut: Some(DEFAULT_SHORTCUT.into()),
            },
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            preferences: Mutex::new(Preferences {
                shortcut: settings.shortcut,
                shortcut_error: None,
            }),
            registered: Mutex::default(),
            capture: Mutex::default(),
        })
    }
}

fn register(app: &AppHandle, shortcut: Shortcut) -> Result<(), String> {
    if app.global_shortcut().is_registered(shortcut) {
        return Err("此快捷键已被 ClipShelf 的其他操作使用".into());
    }
    app.global_shortcut()
        .on_shortcut(shortcut, |app, shortcut, event| {
            if event.state() == ShortcutState::Pressed
                && app.state::<Ocr>().registered.lock().unwrap().as_ref() == Some(shortcut)
                && !crate::record_registered_shortcut(app, shortcut)
            {
                start(app);
            }
        })
        .map_err(|error| format!("无法注册框选取字快捷键：{error}"))
}

fn parse(value: &str) -> Result<Shortcut, String> {
    let shortcut: Shortcut = value
        .parse()
        .map_err(|error| format!("快捷键无效：{error}"))?;
    if shortcut.mods.is_empty() {
        return Err("快捷键至少需要一个修饰键".into());
    }
    Ok(shortcut)
}

fn persist(path: &Path, shortcut: Option<String>) -> Result<(), String> {
    let temp = path.with_extension("tmp");
    let bytes = serde_json::to_vec(&Settings { shortcut }).map_err(|error| error.to_string())?;
    std::fs::write(&temp, bytes).and_then(|_| std::fs::rename(&temp, path))
        .map_err(|error| format!("无法保存框选取字快捷键：{error}"))
}

pub(crate) fn setup(app: &AppHandle) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if crate::extended_hotkeys::uses_extended(app, crate::extended_hotkeys::Action::Ocr) {
        return;
    }
    let state = app.state::<Ocr>();
    let mut preferences = state.preferences.lock().unwrap();
    if let Some(value) = preferences.shortcut.as_deref() {
        match parse(value).and_then(|shortcut| register(app, shortcut).map(|()| shortcut)) {
            Ok(shortcut) => *state.registered.lock().unwrap() = Some(shortcut),
            Err(error) => preferences.shortcut_error = Some(error),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn suspend_shortcut(app: &AppHandle) -> Result<Option<Shortcut>, String> {
    let state = app.state::<Ocr>();
    let previous = *state.registered.lock().unwrap();
    if let Some(shortcut) = previous {
        app.global_shortcut().unregister(shortcut).map_err(|error| error.to_string())?;
        *state.registered.lock().unwrap() = None;
    }
    Ok(previous)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn restore_shortcut(app: &AppHandle, shortcut: Shortcut) -> Result<(), String> {
    register(app, shortcut)?;
    *app.state::<Ocr>().registered.lock().unwrap() = Some(shortcut);
    Ok(())
}

#[tauri::command]
pub(crate) fn ocr_preferences(state: State<'_, Ocr>) -> Preferences {
    let preferences = state.preferences.lock().unwrap();
    Preferences {
        shortcut: preferences.shortcut.clone(),
        shortcut_error: preferences.shortcut_error.clone(),
    }
}

#[tauri::command]
pub(crate) async fn set_ocr_shortcut(
    app: AppHandle,
    window: WebviewWindow,
    shortcut: Option<String>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("只能在设置页更改快捷键".into());
    }
    let shared = app.state::<AppState>();
    let _update = shared.shortcut_update.lock().await;
    let state = app.state::<Ocr>();
    let previous = *state.registered.lock().unwrap();
    let next = shortcut.as_deref().map(parse).transpose()?;
    if next != previous {
        if let Some(next) = next {
            register(&app, next)?;
        }
        if let Some(previous) = previous {
            if let Err(error) = app.global_shortcut().unregister(previous) {
                if let Some(next) = next {
                    app.global_shortcut()
                        .unregister(next)
                        .map_err(|rollback| format!("{error}；无法撤销新快捷键：{rollback}"))?;
                }
                return Err(error.to_string());
            }
        }
    }
    let shortcut = next.map(|shortcut| shortcut.to_string());
    let persisted = persist(&state.path, shortcut.clone());
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let persisted = persisted.and_then(|()| {
        crate::extended_hotkeys::clear_binding(&app, crate::extended_hotkeys::Action::Ocr).map_err(|error| {
            let previous = state.preferences.lock().unwrap().shortcut.clone();
            match persist(&state.path, previous) {
                Ok(()) => error,
                Err(rollback) => format!("{error}；无法恢复原设置：{rollback}"),
            }
        })
    });
    if let Err(error) = persisted {
        if previous != next {
            if let Some(next) = next {
                app.global_shortcut()
                    .unregister(next)
                    .map_err(|rollback| format!("{error}；无法撤销新快捷键：{rollback}"))?;
            }
            if let Some(previous) = previous {
                register(&app, previous)
                    .map_err(|rollback| format!("{error}；无法恢复原快捷键：{rollback}"))?;
            }
        }
        return Err(error);
    }
    *state.registered.lock().unwrap() = next;
    *state.preferences.lock().unwrap() = Preferences {
        shortcut,
        shortcut_error: None,
    };
    Ok(())
}

fn notify(app: &AppHandle, message: String, error: bool) {
    if let Err(error) = quick_capture::notify(app, message, error) {
        eprintln!("无法显示框选取字提示：{error}");
    }
}

fn overlay(app: &AppHandle) -> WebviewWindow {
    app.get_webview_window(WINDOW)
        .expect("OCR overlay is configured")
}

pub(crate) fn start(app: &AppHandle) {
    let state = app.state::<Ocr>();
    {
        let mut capture = state.capture.lock().unwrap();
        if !matches!(capture.phase, Phase::Idle) {
            return;
        }
        capture.phase = Phase::Capturing;
    }
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        let target = match platform::target(&handle) {
            Ok(target) => target,
            Err(error) => {
                fail(&handle, error);
                return;
            }
        };
        tauri::async_runtime::spawn(async move {
            match tauri::async_runtime::spawn_blocking(move || {
                let image = platform::capture(&target)?;
                Ok::<_, String>((target, image))
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result)
            {
                Ok((target, image)) => {
                    let callback = handle.clone();
                    if let Err(error) = handle.run_on_main_thread(move || {
                        if let Err(error) = platform::place(&overlay(&callback), &target) {
                            fail(&callback, error);
                            return;
                        }
                        let state = callback.state::<Ocr>();
                        let id = {
                            let mut capture = state.capture.lock().unwrap();
                            capture.next_id = capture.next_id.wrapping_add(1);
                            let id = capture.next_id;
                            capture.phase = Phase::Selecting {
                                id,
                                frame: image,
                                shown: false,
                            };
                            id
                        };
                        if let Err(error) = callback.emit_to(WINDOW, "ocr-frame", id) {
                            fail(&callback, error.to_string());
                            return;
                        }
                        let timeout = callback.clone();
                        tauri::async_runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(10)).await;
                            if take_selection(&timeout, |active, shown| active == id && !shown)
                                .is_some()
                            {
                                notify(&timeout, "无法打开框选窗口".into(), true);
                            }
                        });
                    }) {
                        fail(&handle, error.to_string());
                    }
                }
                Err(error) => fail(&handle, error),
            }
        });
    }) {
        fail(app, error.to_string());
    }
}

fn fail(app: &AppHandle, error: String) {
    app.state::<Ocr>().capture.lock().unwrap().phase = Phase::Idle;
    notify(app, error, true);
}

fn overlay_only(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != WINDOW {
        return Err("不是框选取字窗口".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn ocr_pending(
    window: WebviewWindow,
    state: State<'_, Ocr>,
) -> Result<Option<u32>, String> {
    overlay_only(&window)?;
    let capture = state.capture.lock().unwrap();
    Ok(match capture.phase {
        Phase::Selecting { id, .. } => Some(id),
        _ => None,
    })
}

#[tauri::command]
pub(crate) async fn ocr_preview(window: WebviewWindow, id: u32) -> Result<Response, String> {
    overlay_only(&window)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let frame = {
            let state = app.state::<Ocr>();
            let capture = state.capture.lock().unwrap();
            match &capture.phase {
                Phase::Selecting {
                    id: active, frame, ..
                } if *active == id => frame.clone(),
                _ => return Err("框选已结束".into()),
            }
        };
        let preview = if frame.width().max(frame.height()) > 1920 {
            imageops::thumbnail(&frame, 1920, 1920)
        } else {
            frame
        };
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 88)
            .encode_image(&preview)
            .map_err(|error| error.to_string())?;
        Ok(Response::new(bytes))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn ocr_show(
    window: WebviewWindow,
    state: State<'_, Ocr>,
    id: u32,
) -> Result<(), String> {
    overlay_only(&window)?;
    {
        let mut capture = state.capture.lock().unwrap();
        match &mut capture.phase {
            Phase::Selecting {
                id: active, shown, ..
            } if *active == id => *shown = true,
            _ => return Ok(()),
        }
    }
    window
        .show()
        .and_then(|_| window.set_focus())
        .map_err(|error| error.to_string())
}

fn take_selection(app: &AppHandle, matches: impl FnOnce(u32, bool) -> bool) -> Option<u32> {
    let state = app.state::<Ocr>();
    let mut capture = state.capture.lock().unwrap();
    if let Phase::Selecting { id, shown, .. } = capture.phase {
        if matches(id, shown) {
            capture.phase = Phase::Idle;
            return Some(id);
        }
    }
    None
}

pub(crate) fn lost_focus(app: &AppHandle) {
    if let Some(id) = take_selection(app, |_, shown| shown) {
        if let Err(error) = overlay(app).hide() {
            eprintln!("无法隐藏框选窗口：{error}");
        }
        if let Err(error) = app.emit_to(WINDOW, "ocr-dismissed", id) {
            eprintln!("无法清理框选预览：{error}");
        }
    }
}

#[tauri::command]
pub(crate) fn ocr_cancel(window: WebviewWindow, id: u32, failed: bool) -> Result<(), String> {
    overlay_only(&window)?;
    let app = window.app_handle();
    if take_selection(app, |active, _| active == id).is_some() {
        window.hide().map_err(|error| error.to_string())?;
        if failed {
            notify(app, "无法显示屏幕图像".into(), true);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub(crate) struct Region {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Region {
    fn pixels(&self, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        if ![self.left, self.top, self.right, self.bottom]
            .iter()
            .all(|value| (0.0..=1.0).contains(value))
            || self.left >= self.right
            || self.top >= self.bottom
        {
            return None;
        }
        let left = (self.left * f64::from(width)).floor() as u32;
        let top = (self.top * f64::from(height)).floor() as u32;
        let right = (self.right * f64::from(width)).ceil() as u32;
        let bottom = (self.bottom * f64::from(height)).ceil() as u32;
        Some((left, top, right - left, bottom - top))
    }
}

#[tauri::command]
pub(crate) async fn ocr_finish(
    window: WebviewWindow,
    id: u32,
    region: Region,
) -> Result<(), String> {
    overlay_only(&window)?;
    let app = window.app_handle();
    let state = app.state::<Ocr>();
    let frame = {
        let mut capture = state.capture.lock().unwrap();
        if !matches!(&capture.phase, Phase::Selecting { id: active, shown: true, .. } if *active == id)
        {
            return Ok(());
        }
        let Phase::Selecting { frame, .. } =
            std::mem::replace(&mut capture.phase, Phase::Recognizing)
        else {
            unreachable!()
        };
        frame
    };
    if let Err(error) = window.hide() {
        fail(app, error.to_string());
        return Ok(());
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        let Some((left, top, width, height)) = region.pixels(frame.width(), frame.height()) else {
            return Ok(String::new());
        };
        let cropped = imageops::crop_imm(&frame, left, top, width, height).to_image();
        drop(frame);
        engine::recognize(&cropped)
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|result| result);
    match result {
        Ok(text) if text.trim().is_empty() => notify(app, "没有识别到文字".into(), false),
        Ok(text) => match app.state::<History>().write_clipboard(text) {
            Ok(()) => notify(app, "已复制识别文字".into(), false),
            Err(error) => notify(app, format!("无法复制识别文字：{error}"), true),
        },
        Err(error) => notify(app, format!("识别失败：{error}"), true),
    }
    state.capture.lock().unwrap().phase = Phase::Idle;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_uses_original_pixel_dimensions() {
        let region = Region {
            left: 0.25,
            top: 0.1,
            right: 1.0,
            bottom: 0.5,
        };
        assert_eq!(region.pixels(3024, 1964), Some((756, 196, 2268, 786)));
    }

    #[test]
    fn invalid_or_empty_selection_is_rejected() {
        let mut region = Region {
            left: 0.2,
            top: 0.3,
            right: 0.2,
            bottom: 0.7,
        };
        assert!(region.pixels(100, 100).is_none());
        region.right = f64::NAN;
        assert!(region.pixels(100, 100).is_none());
    }
}

use crate::{as_message, history::History, store, AppState};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
#[cfg(not(target_os = "macos"))]
use tauri::Monitor;
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, State, WebviewWindow};
use uuid::Uuid;

#[cfg(target_os = "macos")]
#[path = "quick_search_macos.rs"]
mod native;

const SEARCH_WIDTH: u32 = 636;
const COLLAPSED_HEIGHT: u32 = 66;
const MAX_HEIGHT: u32 = 560;

#[derive(Default)]
pub(crate) struct SearchPlacement(Mutex<Option<Placement>>);

impl SearchPlacement {
    fn get(&self) -> Option<Placement> {
        *self.0.lock().expect("search placement lock poisoned")
    }

    fn set(&self, placement: Option<Placement>) {
        *self.0.lock().expect("search placement lock poisoned") = placement;
    }
}

#[derive(Clone, Copy)]
struct Placement {
    left: f64,
    top: f64,
    width: u32,
    height: u32,
    #[cfg(not(target_os = "macos"))]
    scale: f64,
}

impl Placement {
    #[cfg(not(target_os = "macos"))]
    fn new(monitor: &Monitor) -> Self {
        let work = monitor.work_area();
        let scale = monitor.scale_factor();
        Self {
            left: f64::from(work.position.x) / scale,
            top: f64::from(work.position.y) / scale,
            width: (f64::from(work.size.width) / scale).floor() as u32,
            height: (f64::from(work.size.height) / scale).floor() as u32,
            scale,
        }
    }

    fn max_height(self) -> u32 {
        self.height.clamp(COLLAPSED_HEIGHT, MAX_HEIGHT)
    }

    fn layout(self, requested: u32) -> (LogicalPosition<f64>, LogicalSize<u32>) {
        let width = SEARCH_WIDTH.min(self.width);
        let height = requested.clamp(COLLAPSED_HEIGHT, self.max_height());
        let anchor = f64::from(self.height.saturating_sub(self.max_height())) / 2.0;
        (
            LogicalPosition::new(
                self.left + f64::from(self.width.saturating_sub(width)) / 2.0,
                self.top + anchor.min(f64::from(self.height.saturating_sub(height))),
            ),
            LogicalSize::new(width, height),
        )
    }

    #[cfg(not(target_os = "macos"))]
    fn place(self, window: &WebviewWindow, requested: u32) -> tauri::Result<()> {
        let (position, size) = self.layout(requested);
        let position = position.to_physical::<i32>(self.scale);
        let size = size.to_physical::<u32>(self.scale);
        #[cfg(target_os = "windows")]
        return place_windows(window, position, size, self.scale);
        #[cfg(not(target_os = "windows"))]
        {
            window.set_size(size)?;
            window.set_position(position)
        }
    }
}

#[cfg(target_os = "windows")]
fn place_windows(
    window: &WebviewWindow,
    position: tauri::PhysicalPosition<i32>,
    size: tauri::PhysicalSize<u32>,
    scale: f64,
) -> tauri::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
    use windows_sys::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn};

    let hwnd = window.hwnd()?;
    let width = size.width as i32;
    let height = size.height as i32;
    let diameter = (38.0 * scale).round() as i32;
    unsafe {
        SetWindowPos(hwnd, None, position.x, position.y, width, height, SWP_NOACTIVATE | SWP_NOZORDER)
            .map_err(std::io::Error::other)?;
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        if region.is_null() {
            return Err(std::io::Error::other("无法创建快捷搜索窗口的圆角区域").into());
        }
        if SetWindowRgn(hwnd.0, region, 1) == 0 {
            DeleteObject(region);
            return Err(std::io::Error::other("无法应用快捷搜索窗口的圆角区域").into());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn place_macos(window: &objc2_app_kit::NSWindow, placement: Placement, requested: u32) {
    let (position, size) = placement.layout(requested);
    window.setFrame_display(
        objc2_foundation::NSRect::new(
            objc2_foundation::NSPoint::new(position.x, -position.y - f64::from(size.height)),
            objc2_foundation::NSSize::new(f64::from(size.width), f64::from(size.height)),
        ),
        true,
    );
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SearchKey {
    #[default]
    Option,
    Control,
    Shift,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchData {
    clipboard_enabled: bool,
    items: Vec<FavoriteItem>,
    clipboard: Vec<Clip>,
    favorites: Vec<crate::history::image_library::Favorite>,
}

#[derive(Serialize)]
struct FavoriteItem {
    id: Uuid,
    #[serde(flatten)]
    item: store::Item,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Clip {
    id: Uuid,
    title: String,
    detail: String,
    action: &'static str,
    image_bytes: Option<usize>,
    image_width: Option<u32>,
    image_height: Option<u32>,
    image_name: Option<String>,
    recorded_at: Option<chrono::DateTime<chrono::Utc>>,
    pinned: bool,
}

#[tauri::command]
pub(crate) async fn quick_search_data(
    history: State<'_, History>,
    state: State<'_, AppState>,
) -> std::result::Result<SearchData, String> {
    let profile = state.profile.lock().await.clone();
    let result = (|| -> store::Result<_> {
        let id = profile.as_ref().map(|profile| profile.account_id);
        let rows = history.search_rows(id)?;
        let clipboard_enabled = rows.is_some();
        let mut clipboard = rows
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                let image = row.image_bytes.is_some();
                Clip {
                    id: row.record.id,
                    title: if image {
                        "剪贴板图片".into()
                    } else {
                        row.record.text
                    },
                    detail: row.record.device_name,
                    action: "history",
                    image_bytes: row.image_bytes,
                    image_width: row.image_width,
                    image_height: row.image_height,
                    image_name: row.image_name,
                    recorded_at: Some(row.record.recorded_at),
                    pinned: row.pinned,
                }
            })
            .collect::<Vec<_>>();
        let mut items = Vec::new();
        for row in store::rows(&state.library(id)?)? {
            let Some(item) = row.item else { continue };
            match item.kind {
                store::Kind::Inbox if clipboard_enabled => clipboard.push(Clip {
                    id: row.id,
                    title: item.text,
                    detail: "手动发送".into(),
                    action: "text",
                    image_bytes: None,
                    image_width: None,
                    image_height: None,
                    image_name: None,
                    recorded_at: row.recorded_at,
                    pinned: row.pinned,
                }),
                store::Kind::Inbox => {}
                _ => items.push(FavoriteItem { id: row.id, item }),
            }
        }
        Ok(SearchData {
            clipboard_enabled,
            items,
            clipboard,
            favorites: history.favorites(id)?,
        })
    })();
    result.map_err(as_message)
}

#[tauri::command]
pub(crate) fn show_quick_search(app: AppHandle) -> std::result::Result<(), String> {
    app.clone()
        .run_on_main_thread(move || show_from_os(&app))
        .map_err(|error| error.to_string())
}

pub(crate) fn show_from_os(app: &AppHandle) {
    if let Err(error) = show(app) {
        eprintln!("Could not open quick search: {error}");
    }
}

#[cfg(target_os = "macos")]
fn show(app: &AppHandle) -> tauri::Result<()> {
    let window = app
        .get_webview_window("search")
        .expect("search window is configured");
    let panel = window.clone();
    window.with_webview(move |webview| {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSEvent, NSScreen, NSView};
        let view = unsafe { &*webview.inner().cast::<NSView>() };
        let Some(window) = view.window() else {
            return;
        };
        let mtm = MainThreadMarker::new().expect("webview callback is on the main thread");
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(mtm);
        let screen = (0..screens.count())
            .map(|index| screens.objectAtIndex(index))
            .find(|screen| {
                let frame = screen.frame();
                mouse.x >= frame.origin.x
                    && mouse.x < frame.origin.x + frame.size.width
                    && mouse.y >= frame.origin.y
                    && mouse.y < frame.origin.y + frame.size.height
            })
            .or_else(|| window.screen())
            .or_else(|| NSScreen::mainScreen(mtm));
        let placement = screen.map(|screen| {
            let work = screen.visibleFrame();
            Placement {
                left: work.origin.x,
                top: -(work.origin.y + work.size.height),
                width: work.size.width.floor() as u32,
                height: work.size.height.floor() as u32,
            }
        });
        panel.state::<SearchPlacement>().set(placement);
        if let Some(placement) = placement {
            place_macos(&window, placement, COLLAPSED_HEIGHT);
        }
        let result = crate::hide_other_windows(panel.app_handle(), "search")
            .and_then(|()| panel.show())
            .and_then(|()| panel.set_focus())
            .and_then(|()| {
                window.makeFirstResponder(Some(view));
                panel.emit(
                    "quick-search-opened",
                    placement.map_or(MAX_HEIGHT, Placement::max_height),
                )
            });
        if let Err(error) = result {
            eprintln!("Could not open quick search: {error}");
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn show(app: &AppHandle) -> tauri::Result<()> {
    let window = app
        .get_webview_window("search")
        .expect("search window is configured");
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|cursor| app.monitor_from_point(cursor.x, cursor.y).ok().flatten())
        .or(window.current_monitor()?)
        .or(app.primary_monitor()?);
    let placement = monitor.as_ref().map(Placement::new);
    app.state::<SearchPlacement>().set(placement);
    if let Some(placement) = placement {
        placement.place(&window, COLLAPSED_HEIGHT)?;
    } else {
        window.set_size(LogicalSize::new(SEARCH_WIDTH, COLLAPSED_HEIGHT))?;
        window.center()?;
    }
    window.show()?;
    window.set_focus()?;
    #[cfg(target_os = "windows")]
    window.as_ref().set_focus()?;
    crate::hide_other_windows(app, "search")?;
    window.emit(
        "quick-search-opened",
        placement.map_or(MAX_HEIGHT, Placement::max_height),
    )
}

#[cfg(target_os = "windows")]
pub(crate) fn dismiss_on_blur(window: &tauri::Window) -> tauri::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let panel = window.clone();
    window.run_on_main_thread(move || {
        let result = panel.hwnd().and_then(|hwnd| {
            if unsafe { GetForegroundWindow() } != hwnd {
                panel.hide()?;
            }
            Ok(())
        });
        if let Err(error) = result {
            eprintln!("无法隐藏快捷搜索：{error}");
        }
    })
}

#[tauri::command]
pub(crate) fn resize_quick_search(
    window: WebviewWindow,
    height: u32,
) -> std::result::Result<(), String> {
    if window.label() != "search" {
        return Err("只能调整快捷搜索窗口".into());
    }
    let Some(target) = window.state::<SearchPlacement>().get() else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    let resized = window.with_webview(move |webview| {
        let view = unsafe { &*webview.inner().cast::<objc2_app_kit::NSView>() };
        if let Some(window) = view.window() {
            place_macos(&window, target, height);
        }
    });
    #[cfg(target_os = "windows")]
    let resized = {
        let panel = window.clone();
        window.run_on_main_thread(move || {
            if let Err(error) = target.place(&panel, height) {
                eprintln!("无法调整快捷搜索窗口：{error}");
            }
        })
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let resized = target.place(&window, height);
    resized.map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn hide_quick_search(app: AppHandle) -> std::result::Result<(), String> {
    crate::clip_hover::dismiss(&app, "search").map_err(|error| error.to_string())?;
    app.get_webview_window("search")
        .expect("search window is configured")
        .hide()
        .map_err(|error| error.to_string())
}

pub(crate) fn start_listener(_app: &AppHandle) {
    #[cfg(target_os = "macos")]
    if double_press_enabled(_app) {
        native::start(_app);
    }
    #[cfg(target_os = "windows")]
    crate::extended_hotkeys::start(_app);
}

#[cfg(target_os = "macos")]
fn double_press_enabled(app: &AppHandle) -> bool {
    !crate::extended_hotkeys::uses_extended(app, crate::extended_hotkeys::Action::Search)
}

pub(crate) fn set_key(_key: SearchKey) {
    #[cfg(target_os = "macos")]
    native::set_key(_key);
    #[cfg(target_os = "windows")]
    WINDOWS_SEARCH_KEY.store(_key as u8, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "windows")]
static WINDOWS_SEARCH_KEY: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(SearchKey::Option as u8);

#[cfg(target_os = "windows")]
pub(crate) fn windows_double_press_key(app: &AppHandle) -> Option<SearchKey> {
    use crate::extended_hotkeys::{uses_extended, Action};
    if uses_extended(app, Action::Search) {
        None
    } else {
        Some(match WINDOWS_SEARCH_KEY.load(std::sync::atomic::Ordering::Relaxed) {
            key if key == SearchKey::Control as u8 => SearchKey::Control,
            key if key == SearchKey::Shift as u8 => SearchKey::Shift,
            _ => SearchKey::Option,
        })
    }
}

#[tauri::command]
pub(crate) fn quick_search_shortcut_status(_app: AppHandle) -> &'static str {
    #[cfg(target_os = "macos")]
    {
        if native::status() == "ready" {
            start_listener(&_app);
        }
        return native::status();
    }
    #[cfg(target_os = "windows")]
    return crate::extended_hotkeys::windows::status(&_app);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    "unsupported"
}

#[tauri::command]
pub(crate) fn enable_quick_search_shortcut(_app: AppHandle) -> std::result::Result<(), String> {
    #[cfg(target_os = "macos")]
    return if double_press_enabled(&_app) { native::enable(&_app) } else { Ok(()) };
    #[cfg(target_os = "windows")]
    {
        start_listener(&_app);
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    Err("当前平台不支持双按修饰键，请从菜单打开快捷搜索".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_reserves_centered_space_and_keeps_the_input_still() {
        let work = Placement {
            left: -1280.0,
            top: 35.0,
            width: 1280,
            height: 830,
            #[cfg(not(target_os = "macos"))]
            scale: 1.25,
        };
        let (collapsed, size) = work.layout(COLLAPSED_HEIGHT);
        assert_eq!(collapsed.x + f64::from(size.width) / 2.0, -640.0);
        assert_eq!(collapsed.y, 170.0);
        assert_eq!(work.layout(400).0, collapsed);
        let (expanded, size) = work.layout(560);
        assert_eq!(expanded, collapsed);
        assert_eq!(expanded.y + f64::from(size.height) / 2.0, 450.0);
        assert_eq!(work.layout(COLLAPSED_HEIGHT).0, collapsed);
    }
}

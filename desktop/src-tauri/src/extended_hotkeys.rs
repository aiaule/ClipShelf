mod machine;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

use crate::AppState;
#[cfg(target_os = "macos")]
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopRunResult};
#[cfg(target_os = "macos")]
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CallbackResult, EventField,
};
use machine::{Input, Machine};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::{cell::RefCell, time::{Duration, Instant}};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU8, Ordering},
        Mutex,
    },
};
use tauri::{AppHandle, Manager, State, WebviewWindow};

const STOPPED: u8 = 0;
const STARTING: u8 = 1;
const ACTIVE: u8 = 2;
const FAILED: u8 = 3;
#[cfg(target_os = "macos")]
const REPLAY_TAG: i64 = 0x434c49504b455953;
#[cfg(target_os = "macos")]
const MODIFIERS: CGEventFlags = CGEventFlags::CGEventFlagShift
    .union(CGEventFlags::CGEventFlagControl)
    .union(CGEventFlags::CGEventFlagAlternate)
    .union(CGEventFlags::CGEventFlagCommand)
    .union(CGEventFlags::CGEventFlagSecondaryFn);

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: core_foundation::dictionary::CFDictionaryRef)
        -> bool;
    static kAXTrustedCheckOptionPrompt: core_foundation::string::CFStringRef;
}

#[cfg(target_os = "macos")]
#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Clipboard,
    Favorite,
    Ocr,
    Search,
}

#[derive(Clone, Serialize, Deserialize)]
struct Key {
    code: String,
    label: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub(crate) action: Action,
    prefix: Key,
    key: Key,
}

type Chord = (u16, u16, Action);

pub(crate) struct ExtendedHotkeys {
    path: PathBuf,
    bindings: Mutex<Vec<Binding>>,
    chords: Mutex<Vec<Chord>>,
    listener: AtomicU8,
}

pub(crate) fn uses_extended(app: &AppHandle, action: Action) -> bool {
    app.state::<ExtendedHotkeys>().contains(action)
}

#[derive(Serialize)]
pub(crate) struct Preferences {
    bindings: Vec<Binding>,
    status: &'static str,
}

impl ExtendedHotkeys {
    pub(crate) fn load(root: &Path) -> std::io::Result<Self> {
        let path = root.join("extended-hotkeys.json");
        let bindings: Vec<Binding> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::other)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let chords = validate(&bindings).map_err(std::io::Error::other)?;
        Ok(Self {
            path,
            bindings: Mutex::new(bindings),
            chords: Mutex::new(chords),
            listener: AtomicU8::new(STOPPED),
        })
    }

    fn preferences(&self) -> Preferences {
        let bindings = self.bindings.lock().unwrap().clone();
        let status = if bindings.is_empty() {
            "disabled"
        } else {
            self.status()
        };
        Preferences { bindings, status }
    }

    fn status(&self) -> &'static str {
        if !trusted() {
            "permission"
        } else {
            match self.listener.load(Ordering::Acquire) {
                ACTIVE if listener_available() => "active",
                STARTING => "starting",
                _ => "unavailable",
            }
        }
    }

    fn contains(&self, action: Action) -> bool {
        self.chords.lock().unwrap().iter().any(|(_, _, current)| *current == action)
    }

    fn clear(&self, action: Action) -> Result<(), String> {
        let mut bindings = self.bindings.lock().unwrap().clone();
        let previous_count = bindings.len();
        bindings.retain(|binding| binding.action != action);
        if bindings.len() != previous_count {
            let chords = validate(&bindings)?;
            self.replace(bindings, chords)?;
        }
        Ok(())
    }

    fn replace(&self, bindings: Vec<Binding>, chords: Vec<Chord>) -> Result<(), String> {
        let mut saved = self.bindings.lock().unwrap();
        let bytes = serde_json::to_vec(&bindings).map_err(|error| error.to_string())?;
        let temp = self.path.with_extension("tmp");
        std::fs::write(&temp, bytes)
            .and_then(|_| std::fs::rename(&temp, &self.path))
            .map_err(|error| format!("无法保存扩展热键：{error}"))?;
        *self.chords.lock().unwrap() = chords;
        *saved = bindings;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn listener_available() -> bool {
    !unsafe { IsSecureEventInputEnabled() }
}

#[cfg(target_os = "windows")]
use windows::{keycode, run};

#[cfg(target_os = "windows")]
fn listener_available() -> bool {
    true
}

#[cfg(target_os = "windows")]
fn trusted() -> bool {
    true
}

#[cfg(target_os = "macos")]
fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

#[cfg(target_os = "windows")]
fn request_permission() -> bool {
    true
}

#[cfg(target_os = "macos")]
fn request_permission() -> bool {
    use core_foundation::{
        base::TCFType, boolean::CFBoolean, dictionary::CFDictionary, string::CFString,
    };
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) }
}

#[cfg(target_os = "macos")]
fn keycode(code: &str) -> Option<u16> {
    let value = match code {
        "KeyA" => 0,
        "KeyS" => 1,
        "KeyD" => 2,
        "KeyF" => 3,
        "KeyH" => 4,
        "KeyG" => 5,
        "KeyZ" => 6,
        "KeyX" => 7,
        "KeyC" => 8,
        "KeyV" => 9,
        "IntlBackslash" => 10,
        "KeyB" => 11,
        "KeyQ" => 12,
        "KeyW" => 13,
        "KeyE" => 14,
        "KeyR" => 15,
        "KeyY" => 16,
        "KeyT" => 17,
        "Digit1" => 18,
        "Digit2" => 19,
        "Digit3" => 20,
        "Digit4" => 21,
        "Digit6" => 22,
        "Digit5" => 23,
        "Equal" => 24,
        "Digit9" => 25,
        "Digit7" => 26,
        "Minus" => 27,
        "Digit8" => 28,
        "Digit0" => 29,
        "BracketRight" => 30,
        "KeyO" => 31,
        "KeyU" => 32,
        "BracketLeft" => 33,
        "KeyI" => 34,
        "KeyP" => 35,
        "KeyL" => 37,
        "KeyJ" => 38,
        "Quote" => 39,
        "KeyK" => 40,
        "Semicolon" => 41,
        "Backslash" => 42,
        "Comma" => 43,
        "Slash" => 44,
        "KeyN" => 45,
        "KeyM" => 46,
        "Period" => 47,
        "Space" => 49,
        "Backquote" => 50,
        "IntlYen" => 93,
        "IntlRo" => 94,
        _ => return None,
    };
    Some(value)
}

fn validate(bindings: &[Binding]) -> Result<Vec<Chord>, String> {
    let mut actions = HashSet::new();
    let mut pairs = HashSet::new();
    bindings
        .iter()
        .map(|binding| {
            let code = |key: &Key| {
                if key.label.is_empty()
                    || key.label.chars().count() > 16
                    || key.label.chars().any(char::is_control)
                {
                    return Err("键帽名称无效");
                }
                keycode(&key.code).ok_or("此按键不能用于扩展热键")
            };
            let prefix = code(&binding.prefix)?;
            let second = code(&binding.key)?;
            if prefix == second {
                return Err("前缀和第二颗键必须不同".into());
            }
            if !actions.insert(binding.action) || !pairs.insert((prefix, second)) {
                return Err("扩展热键不能重复绑定".into());
            }
            Ok((prefix, second, binding.action))
        })
        .collect()
}

fn settings_only(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("只能在设置页更改扩展热键".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn extended_hotkey_preferences(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, ExtendedHotkeys>,
) -> Result<Preferences, String> {
    settings_only(&window)?;
    if state.listener.load(Ordering::Acquire) == STOPPED {
        start(&app);
    }
    Ok(state.preferences())
}

#[tauri::command]
pub(crate) async fn save_extended_hotkey(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, ExtendedHotkeys>,
    binding: Binding,
) -> Result<Preferences, String> {
    settings_only(&window)?;
    let shared = app.state::<AppState>();
    let _update = shared.shortcut_update.lock().await;
    let action = binding.action;
    let mut bindings = state.bindings.lock().unwrap().clone();
    bindings.retain(|current| current.action != action);
    bindings.push(binding);
    let chords = validate(&bindings)?;
    let suspended = suspend_ordinary(&app, action)?;
    if let Err(error) = state.replace(bindings, chords) {
        if let Some(shortcut) = suspended {
            restore_ordinary(&app, action, shortcut).map_err(|rollback| format!("{error}；无法恢复原快捷键：{rollback}"))?;
        }
        return Err(error);
    }
    start(&app);
    Ok(state.preferences())
}

pub(crate) fn clear_binding(app: &AppHandle, action: Action) -> Result<(), String> {
    app.state::<ExtendedHotkeys>().clear(action)
}

fn suspend_ordinary(app: &AppHandle, action: Action) -> Result<Option<tauri_plugin_global_shortcut::Shortcut>, String> {
    match action {
        Action::Clipboard => crate::history::suspend_shortcut(app),
        Action::Favorite => crate::quick_capture::suspend_shortcut(app),
        Action::Ocr => crate::ocr::suspend_shortcut(app),
        Action::Search => Ok(None),
    }
}

fn restore_ordinary(app: &AppHandle, action: Action, shortcut: tauri_plugin_global_shortcut::Shortcut) -> Result<(), String> {
    match action {
        Action::Clipboard => crate::history::restore_shortcut(app, shortcut),
        Action::Favorite => crate::quick_capture::restore_shortcut(app, shortcut),
        Action::Ocr => crate::ocr::restore_shortcut(app, shortcut),
        Action::Search => unreachable!(),
    }
}

#[tauri::command]
pub(crate) fn enable_extended_hotkeys(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, ExtendedHotkeys>,
) -> Result<Preferences, String> {
    settings_only(&window)?;
    if trusted() || request_permission() {
        start(&app);
    }
    Ok(state.preferences())
}

pub(crate) fn start(app: &AppHandle) {
    let state = app.state::<ExtendedHotkeys>();
    let previous = state.listener.load(Ordering::Acquire);
    #[cfg(target_os = "macos")]
    if state.chords.lock().unwrap().is_empty() {
        return;
    }
    if !matches!(previous, STOPPED | FAILED)
        || !trusted()
        || state
            .listener
            .compare_exchange(previous, STARTING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    let handle = app.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("extended-hotkeys".into())
        .spawn(move || run(&handle))
    {
        eprintln!("无法启动扩展热键：{error}");
        state.listener.store(FAILED, Ordering::Release);
    }
}

#[cfg(target_os = "macos")]
fn run(app: &AppHandle) {
    let state = app.state::<ExtendedHotkeys>();
    let shared = app.state::<AppState>();
    let keyboard = RefCell::new((Machine::default(), None::<CGEvent>));
    let result = CGEventTap::with_enabled(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        vec![
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged,
            CGEventType::LeftMouseDown,
            CGEventType::RightMouseDown,
            CGEventType::OtherMouseDown,
        ],
        |proxy, kind, event| {
            if matches!(
                kind,
                CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
            ) {
                CFRunLoop::get_current().stop();
                return CallbackResult::Keep;
            }
            if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == REPLAY_TAG {
                return CallbackResult::Keep;
            }
            let code = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
            let input = match kind {
                CGEventType::KeyDown => Input::Down {
                    code,
                    repeat: event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT)
                        != 0,
                    plain: !event.get_flags().intersects(MODIFIERS),
                },
                CGEventType::KeyUp => Input::Up(code),
                _ => Input::Interrupt,
            };
            let paused = shared.shortcut_recorder.lock().unwrap().is_some();
            let mut keyboard = keyboard.borrow_mut();
            let (machine, saved) = &mut *keyboard;
            let decision =
                machine.handle(input, Instant::now(), &state.chords.lock().unwrap(), paused);
            if decision.replay {
                let original = saved.take().expect("pending prefix event");
                original.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, REPLAY_TAG);
                original.post_from_tap(proxy);
            } else if machine.pending().is_none() {
                *saved = None;
            } else if saved.is_none() {
                *saved = Some(event.clone());
            }
            if let Some(action) = decision.action {
                dispatch(app, action);
            }
            if decision.drop_event {
                CallbackResult::Drop
            } else {
                CallbackResult::Keep
            }
        },
        || {
            state.listener.store(ACTIVE, Ordering::Release);
            loop {
                let mode = unsafe { kCFRunLoopDefaultMode };
                if matches!(
                    CFRunLoop::run_in_mode(mode, Duration::from_millis(350), false),
                    CFRunLoopRunResult::Stopped | CFRunLoopRunResult::Finished
                ) {
                    break FAILED;
                }
                if !trusted() {
                    break STOPPED;
                }
                if unsafe { IsSecureEventInputEnabled() } {
                    *keyboard.borrow_mut() = (Machine::default(), None);
                }
                if state.chords.lock().unwrap().is_empty() && keyboard.borrow().0.is_idle() {
                    break STOPPED;
                }
            }
        },
    );
    state
        .listener
        .store(result.unwrap_or(FAILED), Ordering::Release);
    if matches!(result, Ok(STOPPED)) {
        start(app);
    }
}

fn dispatch(app: &AppHandle, action: Action) {
    #[cfg(target_os = "windows")]
    let foreground = windows::foreground();
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        #[cfg(target_os = "windows")]
        if windows::foreground() != foreground {
            return;
        }
        if !uses_extended(&handle, action) {
            return;
        }
        match action {
            Action::Clipboard => crate::show_from_os(&handle, "history"),
            Action::Favorite => crate::quick_capture::start_capture(&handle),
            Action::Ocr => crate::ocr::start(&handle),
            Action::Search => crate::quick_search::show_from_os(&handle),
        }
    }) {
        eprintln!("无法触发扩展热键：{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting_ordinary_removes_only_that_actions_extended_binding_on_disk() {
        let root = std::env::temp_dir().join(format!("clipshelf-hotkeys-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("extended-hotkeys.json"), r#"[
            {"action":"clipboard","prefix":{"code":"Backquote","label":"`"},"key":{"code":"Digit1","label":"1"}},
            {"action":"ocr","prefix":{"code":"Backquote","label":"`"},"key":{"code":"KeyR","label":"R"}}
        ]"#).unwrap();
        let state = ExtendedHotkeys::load(&root).unwrap();
        assert!(state.contains(Action::Clipboard));
        state.clear(Action::Clipboard).unwrap();
        assert!(!state.contains(Action::Clipboard));
        assert_eq!(*state.chords.lock().unwrap(), vec![(keycode("Backquote").unwrap(), keycode("KeyR").unwrap(), Action::Ocr)]);
        let restored = ExtendedHotkeys::load(&root).unwrap();
        assert!(!restored.contains(Action::Clipboard));
        assert!(restored.contains(Action::Ocr));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn independent_or_shared_prefixes_work_but_duplicate_pairs_do_not() {
        let binding = |action, prefix: &str, key: &str| Binding {
            action,
            prefix: Key {
                code: prefix.into(),
                label: prefix.into(),
            },
            key: Key {
                code: key.into(),
                label: key.into(),
            },
        };
        let first = binding(Action::Clipboard, "Backquote", "Digit1");
        let second = binding(Action::Ocr, "IntlBackslash", "KeyR");
        assert_eq!(
            validate(&[first.clone(), second]).unwrap(),
            vec![
                (keycode("Backquote").unwrap(), keycode("Digit1").unwrap(), Action::Clipboard),
                (keycode("IntlBackslash").unwrap(), keycode("KeyR").unwrap(), Action::Ocr),
            ]
        );
        assert!(validate(&[first.clone(), binding(Action::Ocr, "Backquote", "Digit1")]).is_err());
        assert!(validate(&[first, binding(Action::Ocr, "Backquote", "KeyR")]).is_ok());
    }
}

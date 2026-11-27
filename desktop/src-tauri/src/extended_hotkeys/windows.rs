use super::{dispatch, ExtendedHotkeys, Input, Machine, ACTIVE, FAILED};
use crate::{
    quick_search::{self, SearchKey},
    AppState,
};
use std::{
    cell::RefCell,
    mem::size_of,
    ptr::null_mut,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC_EX,
            VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
            VK_RSHIFT, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetGUIThreadInfo, GetMessageW, PeekMessageW,
            SetWindowsHookExW, UnhookWindowsHookEx, GUITHREADINFO, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
            LLKHF_INJECTED, LLKHF_UP, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL,
            WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_XBUTTONDOWN,
        },
    },
};

const MODIFIERS: [u16; 8] = [
    VK_LMENU,
    VK_RMENU,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LWIN,
    VK_RWIN,
];
const REPLAY_TAG: usize = 0x434c4950;

pub(super) fn keycode(code: &str) -> Option<u16> {
    Some(match code {
        "Digit1" => 0x02,
        "Digit2" => 0x03,
        "Digit3" => 0x04,
        "Digit4" => 0x05,
        "Digit5" => 0x06,
        "Digit6" => 0x07,
        "Digit7" => 0x08,
        "Digit8" => 0x09,
        "Digit9" => 0x0a,
        "Digit0" => 0x0b,
        "Minus" => 0x0c,
        "Equal" => 0x0d,
        "KeyQ" => 0x10,
        "KeyW" => 0x11,
        "KeyE" => 0x12,
        "KeyR" => 0x13,
        "KeyT" => 0x14,
        "KeyY" => 0x15,
        "KeyU" => 0x16,
        "KeyI" => 0x17,
        "KeyO" => 0x18,
        "KeyP" => 0x19,
        "BracketLeft" => 0x1a,
        "BracketRight" => 0x1b,
        "KeyA" => 0x1e,
        "KeyS" => 0x1f,
        "KeyD" => 0x20,
        "KeyF" => 0x21,
        "KeyG" => 0x22,
        "KeyH" => 0x23,
        "KeyJ" => 0x24,
        "KeyK" => 0x25,
        "KeyL" => 0x26,
        "Semicolon" => 0x27,
        "Quote" => 0x28,
        "Backquote" => 0x29,
        "Backslash" => 0x2b,
        "KeyZ" => 0x2c,
        "KeyX" => 0x2d,
        "KeyC" => 0x2e,
        "KeyV" => 0x2f,
        "KeyB" => 0x30,
        "KeyN" => 0x31,
        "KeyM" => 0x32,
        "Comma" => 0x33,
        "Period" => 0x34,
        "Slash" => 0x35,
        "Space" => 0x39,
        "IntlBackslash" => 0x56,
        "IntlRo" => 0x73,
        "IntlYen" => 0x7d,
        _ => return None,
    })
}

pub(super) fn foreground() -> (isize, isize) {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetGUIThreadInfo(0, &mut info);
        (GetForegroundWindow() as isize, info.hwndFocus as isize)
    }
}

#[derive(Default)]
struct Taps {
    pressed: Option<(u16, Instant)>,
    last: Option<(u16, Instant)>,
}

impl Taps {
    fn update(
        &mut self,
        code: u16,
        up: bool,
        repeat: bool,
        plain: bool,
        matches: bool,
        now: Instant,
    ) -> bool {
        if !matches || !plain {
            *self = Self::default();
            return false;
        }
        if !up {
            if !repeat {
                self.pressed = Some((code, now));
            }
            return false;
        }
        if !self.pressed.take().is_some_and(|(pressed, at)| {
            pressed == code && now.duration_since(at) <= Duration::from_millis(250)
        }) {
            self.last = None;
            return false;
        }
        if self.last.take().is_some_and(|(last, at)| {
            last == code && now.duration_since(at) <= Duration::from_millis(430)
        }) {
            true
        } else {
            self.last = Some((code, now));
            false
        }
    }
}

struct Keyboard {
    app: AppHandle,
    machine: Machine,
    down: [bool; 512],
    taps: Taps,
    search_key: Option<SearchKey>,
    target: (isize, isize),
}

thread_local! {
    static KEYBOARD: RefCell<Option<Keyboard>> = const { RefCell::new(None) };
}

fn key_input(code: u16, up: bool) -> INPUT {
    let mut input = INPUT {
        r#type: INPUT_KEYBOARD,
        ..Default::default()
    };
    input.Anonymous.ki = KEYBDINPUT {
        wScan: code & 0xff,
        dwFlags: KEYEVENTF_SCANCODE
            | if code & 0x100 != 0 {
                KEYEVENTF_EXTENDEDKEY
            } else {
                0
            }
            | if up { KEYEVENTF_KEYUP } else { 0 },
        dwExtraInfo: REPLAY_TAG,
        ..Default::default()
    };
    input
}

unsafe extern "system" fn keyboard_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code != 0 {
        return CallNextHookEx(null_mut(), code, message, data);
    }
    let event = &*(data as *const KBDLLHOOKSTRUCT);
    if (event.flags & LLKHF_INJECTED != 0 && event.dwExtraInfo == REPLAY_TAG)
        || event.scanCode > 0xff
    {
        return CallNextHookEx(null_mut(), code, message, data);
    }
    let mapped = if event.scanCode == 0 {
        MapVirtualKeyW(event.vkCode, MAPVK_VK_TO_VSC_EX)
    } else {
        event.scanCode
    };
    let scan = (mapped & 0xff) as u16
        | if event.flags & LLKHF_EXTENDED != 0 || mapped & 0xff00 == 0xe000 {
            0x100
        } else {
            0
        };
    let up = event.flags & LLKHF_UP != 0;
    let virtual_key = match event.vkCode as u16 {
        VK_MENU => {
            if scan & 0x100 != 0 {
                VK_RMENU
            } else {
                VK_LMENU
            }
        }
        VK_CONTROL => {
            if scan & 0x100 != 0 {
                VK_RCONTROL
            } else {
                VK_LCONTROL
            }
        }
        VK_SHIFT => {
            if scan & 0xff == 0x36 {
                VK_RSHIFT
            } else {
                VK_LSHIFT
            }
        }
        key => key,
    };
    let (decision, pending, action, search, app) = KEYBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let keyboard = slot.as_mut().expect("hook thread keyboard state");
        let repeat = std::mem::replace(&mut keyboard.down[scan as usize], !up) && !up;
        let target = foreground();
        if target != keyboard.target {
            keyboard.machine.discard_pending();
            if target.0 != keyboard.target.0 {
                keyboard.taps = Taps::default();
            }
            keyboard.target = target;
        }
        let plain = MODIFIERS.iter().all(|modifier| {
            *modifier == virtual_key || GetAsyncKeyState(i32::from(*modifier)) >= 0
        });
        let now = Instant::now();
        let hotkeys = keyboard.app.state::<ExtendedHotkeys>();
        let paused = keyboard
            .app
            .state::<AppState>()
            .shortcut_recorder
            .lock()
            .unwrap()
            .is_some();
        let configured = quick_search::windows_double_press_key(&keyboard.app);
        if configured != keyboard.search_key {
            keyboard.taps = Taps::default();
            keyboard.search_key = configured;
        }
        let matches = !paused
            && match configured {
                Some(SearchKey::Option) => virtual_key == VK_LMENU || virtual_key == VK_RMENU,
                Some(SearchKey::Control) => {
                    virtual_key == VK_LCONTROL || virtual_key == VK_RCONTROL
                }
                Some(SearchKey::Shift) => virtual_key == VK_LSHIFT || virtual_key == VK_RSHIFT,
                None => false,
            };
        let search = keyboard
            .taps
            .update(virtual_key, up, repeat, plain, matches, now);
        let pending = keyboard.machine.pending();
        let input = if up {
            Input::Up(scan)
        } else if MODIFIERS.contains(&virtual_key) {
            Input::Interrupt
        } else {
            Input::Down {
                code: scan,
                repeat,
                plain,
            }
        };
        let decision = keyboard
            .machine
            .handle(input, now, &hotkeys.chords.lock().unwrap(), paused);
        let action = decision.action;
        (
            decision,
            pending,
            action,
            configured.filter(|_| search).map(|key| (target.0, key)),
            keyboard.app.clone(),
        )
    });
    if decision.replay {
        let prefix = pending.expect("replayed pending prefix");
        let inputs = [key_input(prefix, false), key_input(scan, up)];
        let sent = SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32);
        if sent == 2 {
            return 1;
        }
        if sent == 0 && !up {
            KEYBOARD.with(|slot| {
                slot.borrow_mut()
                    .as_mut()
                    .unwrap()
                    .machine
                    .discard_replay(prefix)
            });
        }
    }
    if let Some(action) = action {
        dispatch(&app, action);
    }
    if let Some((target, key)) = search {
        let handle = app.clone();
        if let Err(error) = app.run_on_main_thread(move || {
            if foreground().0 == target
                && quick_search::windows_double_press_key(&handle) == Some(key)
            {
                quick_search::show_from_os(&handle);
            }
        }) {
            eprintln!("无法打开快捷搜索：{error}");
        }
    }
    if decision.drop_event {
        1
    } else {
        CallNextHookEx(null_mut(), code, message, data)
    }
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == 0
        && matches!(
            message as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        KEYBOARD.with(|slot| {
            let mut slot = slot.borrow_mut();
            let keyboard = slot.as_mut().expect("hook thread keyboard state");
            keyboard.taps = Taps::default();
            keyboard.machine.discard_pending();
        });
    }
    CallNextHookEx(null_mut(), code, message, data)
}

pub(super) fn run(app: &AppHandle) {
    let state = app.state::<ExtendedHotkeys>();
    KEYBOARD.with(|slot| {
        *slot.borrow_mut() = Some(Keyboard {
            app: app.clone(),
            machine: Machine::default(),
            down: [false; 512],
            taps: Taps::default(),
            search_key: None,
            target: (0, 0),
        })
    });
    let result = unsafe {
        let mut message = MSG::default();
        PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
        let module = GetModuleHandleW(null_mut());
        let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0);
        if keyboard.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0);
            let result = if mouse.is_null() {
                Err(std::io::Error::last_os_error())
            } else {
                state
                    .listener
                    .store(ACTIVE, std::sync::atomic::Ordering::Release);
                let result = loop {
                    let result = GetMessageW(&mut message, null_mut(), 0, 0);
                    if result <= 0 {
                        break if result == 0 {
                            Ok(())
                        } else {
                            Err(std::io::Error::last_os_error())
                        };
                    }
                    windows_sys::Win32::UI::WindowsAndMessaging::TranslateMessage(&message);
                    windows_sys::Win32::UI::WindowsAndMessaging::DispatchMessageW(&message);
                };
                UnhookWindowsHookEx(mouse);
                result
            };
            UnhookWindowsHookEx(keyboard);
            result
        }
    };
    state
        .listener
        .store(FAILED, std::sync::atomic::Ordering::Release);
    if let Err(error) = result {
        eprintln!("Windows 全局热键监听失败：{error}");
    }
}

pub(crate) fn status(app: &AppHandle) -> &'static str {
    app.state::<ExtendedHotkeys>().status()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_press_requires_two_clean_taps_on_the_same_key() {
        let mut taps = Taps::default();
        let now = Instant::now();
        let mut event = |time, key, up, plain| {
            taps.update(
                key,
                up,
                false,
                plain,
                true,
                now + Duration::from_millis(time),
            )
        };
        assert!(!event(0, VK_LMENU, false, true));
        assert!(!event(50, VK_LMENU, true, true));
        assert!(!event(100, VK_RMENU, false, true));
        assert!(!event(150, VK_RMENU, true, true));
        assert!(!event(200, VK_RMENU, false, true));
        assert!(event(250, VK_RMENU, true, true));
        assert!(!event(400, VK_LMENU, false, true));
        assert!(!event(651, VK_LMENU, true, true));
        assert!(!event(700, VK_LMENU, false, false));
        assert!(!event(750, VK_LMENU, true, true));
    }
}

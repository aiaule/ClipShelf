use super::SearchKey;
use core_foundation::runloop::CFRunLoop;
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CallbackResult, EventField,
};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU8, Ordering},
    time::{Duration, Instant},
};
use tauri::AppHandle;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

const IDLE: u8 = 0;
const STARTING: u8 = 1;
const ACTIVE: u8 = 2;
const FAILED: u8 = 3;
static LISTENER: AtomicU8 = AtomicU8::new(IDLE);
static KEY: AtomicU8 = AtomicU8::new(0);

pub(super) fn set_key(key: SearchKey) {
    KEY.store(key as u8, Ordering::Relaxed);
}

pub(super) fn status() -> &'static str {
    match LISTENER.load(Ordering::Acquire) {
        ACTIVE => "active",
        STARTING => "starting",
        FAILED => "unavailable",
        _ if unsafe { CGPreflightListenEventAccess() } => "ready",
        _ => "permission",
    }
}

pub(super) fn enable(app: &AppHandle) -> Result<(), String> {
    if unsafe { CGPreflightListenEventAccess() || CGRequestListenEventAccess() } {
        start(app);
    }
    Ok(())
}

pub(super) fn start(app: &AppHandle) {
    let previous = LISTENER.load(Ordering::Acquire);
    if !matches!(previous, IDLE | FAILED)
        || !unsafe { CGPreflightListenEventAccess() }
        || LISTENER
            .compare_exchange(previous, STARTING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    let app = app.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("quick-search-key".into())
        .spawn(move || {
            let taps = RefCell::new(Taps::default());
            let result = CGEventTap::with_enabled(
                CGEventTapLocation::Session,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                vec![
                    CGEventType::FlagsChanged,
                    CGEventType::KeyDown,
                    CGEventType::LeftMouseDown,
                    CGEventType::RightMouseDown,
                    CGEventType::OtherMouseDown,
                ],
                |_, event_type, event| {
                    let mut taps = taps.borrow_mut();
                    if matches!(
                        event_type,
                        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
                    ) {
                        CFRunLoop::get_current().stop();
                    } else if matches!(event_type, CGEventType::FlagsChanged) && super::double_press_enabled(&app) {
                        let keycode =
                            event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                        let flags = event.get_flags();
                        let key = KEY.load(Ordering::Relaxed);
                        if taps.update(key, keycode, flags, Instant::now()) {
                            let on_main = app.clone();
                            if let Err(error) =
                                app.run_on_main_thread(move || {
                                    if super::double_press_enabled(&on_main) {
                                        super::show_from_os(&on_main);
                                    }
                                })
                            {
                                eprintln!("Could not dispatch quick search: {error}");
                            }
                        }
                    } else {
                        *taps = Taps::default();
                    }
                    CallbackResult::Keep
                },
                || {
                    LISTENER.store(ACTIVE, Ordering::Release);
                    CFRunLoop::run_current();
                },
            );
            LISTENER.store(FAILED, Ordering::Release);
            if result.is_err() {
                eprintln!("Could not install the macOS quick search event listener");
            }
        })
    {
        LISTENER.store(FAILED, Ordering::Release);
        eprintln!("Could not start the quick search key listener: {error}");
    }
}

#[derive(Default)]
struct Taps {
    pressed: Option<(i64, Instant)>,
    last: Option<(i64, Instant)>,
    key: u8,
}

impl Taps {
    fn update(&mut self, key: u8, code: i64, flags: CGEventFlags, now: Instant) -> bool {
        use CGEventFlags as Flags;
        if self.key != key {
            *self = Self {
                key,
                ..Self::default()
            };
        }
        let (modifier, keycodes) = match key {
            value if value == SearchKey::Control as u8 => (Flags::CGEventFlagControl, [59, 62]),
            value if value == SearchKey::Shift as u8 => (Flags::CGEventFlagShift, [56, 60]),
            _ => (Flags::CGEventFlagAlternate, [58, 61]),
        };
        let chord = Flags::CGEventFlagAlternate
            | Flags::CGEventFlagControl
            | Flags::CGEventFlagShift
            | Flags::CGEventFlagCommand
            | Flags::CGEventFlagSecondaryFn;
        if !keycodes.contains(&code) || flags.intersects(chord - modifier) {
            self.pressed = None;
            self.last = None;
            return false;
        }
        if flags.contains(modifier) {
            if self.pressed.is_some() {
                self.pressed = None;
                self.last = None;
            } else {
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
        if self.last.is_some_and(|(last, at)| {
            last == code && now.duration_since(at) <= Duration::from_millis(430)
        }) {
            self.last = None;
            return true;
        }
        self.last = Some((code, now));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_two_quick_taps_but_not_holds_or_modifier_chords() {
        let mut taps = Taps::default();
        let now = Instant::now();
        let option = CGEventFlags::CGEventFlagAlternate;
        let none = CGEventFlags::empty();
        let shift = CGEventFlags::CGEventFlagShift;
        let mut event = |time, code, flags| {
            taps.update(
                SearchKey::Option as u8,
                code,
                flags,
                now + Duration::from_millis(time),
            )
        };
        assert!(!event(0, 58, option));
        assert!(!event(60, 58, none));
        assert!(!event(160, 58, option));
        assert!(event(220, 58, none));
        assert!(!event(350, 58, option));
        assert!(!event(620, 58, none));
        assert!(!event(730, 58, option));
        assert!(!event(780, 56, option | shift));
        assert!(!event(830, 58, none));
        assert!(!event(870, 58, option));
        assert!(!event(930, 58, none));
    }

    #[test]
    fn changing_key_resets_sequence_and_left_right_do_not_mix() {
        let mut taps = Taps::default();
        let now = Instant::now();
        let none = CGEventFlags::empty();
        let option = CGEventFlags::CGEventFlagAlternate;
        let shift = CGEventFlags::CGEventFlagShift;
        let mut event = |key: SearchKey, code, flags, time| {
            taps.update(key as u8, code, flags, now + Duration::from_millis(time))
        };
        assert!(!event(SearchKey::Option, 58, option, 0));
        assert!(!event(SearchKey::Option, 58, none, 30));
        assert!(!event(SearchKey::Option, 61, option, 100));
        assert!(!event(SearchKey::Option, 61, none, 130));
        assert!(!event(SearchKey::Shift, 56, shift, 160));
        assert!(!event(SearchKey::Shift, 56, none, 190));
        assert!(!event(SearchKey::Shift, 56, shift, 230));
        assert!(event(SearchKey::Shift, 56, none, 260));
    }
}

use super::Action;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

const HOLD: Duration = Duration::from_millis(200);

pub(super) enum Input {
    Down {
        code: u16,
        repeat: bool,
        plain: bool,
    },
    Up(u16),
    Interrupt,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Decision {
    pub drop_event: bool,
    pub replay: bool,
    pub action: Option<Action>,
}

#[derive(Default)]
pub(super) struct Machine {
    pending: Option<(u16, Instant)>,
    blocked_until_up: Option<u16>,
    consumed: HashSet<u16>,
}

impl Machine {
    pub fn pending(&self) -> Option<u16> {
        self.pending.map(|(code, _)| code)
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn is_idle(&self) -> bool {
        self.pending.is_none() && self.consumed.is_empty()
    }

    #[cfg(target_os = "windows")]
    pub fn discard_pending(&mut self) {
        if let Some((prefix, _)) = self.pending.take() {
            self.consumed.insert(prefix);
        }
    }

    #[cfg(target_os = "windows")]
    pub fn discard_replay(&mut self, prefix: u16) {
        if self.blocked_until_up == Some(prefix) {
            self.consumed.insert(prefix);
        }
    }

    pub fn handle(
        &mut self,
        input: Input,
        now: Instant,
        bindings: &[(u16, u16, Action)],
        paused: bool,
    ) -> Decision {
        let mut result = Decision::default();
        match input {
            Input::Up(code) => {
                if self.blocked_until_up == Some(code) {
                    self.blocked_until_up = None;
                }
                result.drop_event = self.consumed.remove(&code);
                if self.pending() == Some(code) {
                    self.pending = None;
                    result.replay = true;
                }
            }
            Input::Down {
                code,
                repeat,
                plain,
            } => {
                if self.consumed.contains(&code) || self.pending() == Some(code) {
                    result.drop_event = true;
                } else if let Some((prefix, since)) = self.pending.take() {
                    self.blocked_until_up = Some(prefix);
                    if !paused && plain && !repeat && now.duration_since(since) >= HOLD {
                        result.action = bindings
                            .iter()
                            .find(|(first, second, _)| *first == prefix && *second == code)
                            .map(|(_, _, action)| *action);
                    }
                    if result.action.is_some() {
                        self.consumed.extend([prefix, code]);
                        result.drop_event = true;
                    } else {
                        result.replay = true;
                    }
                } else if !paused
                    && plain
                    && !repeat
                    && self.blocked_until_up.is_none()
                    && bindings.iter().any(|(prefix, _, _)| *prefix == code)
                {
                    self.pending = Some((code, now));
                    result.drop_event = true;
                }
            }
            Input::Interrupt => {
                if let Some((prefix, _)) = self.pending.take() {
                    self.blocked_until_up = Some(prefix);
                    result.replay = true;
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BINDINGS: [(u16, u16, Action); 3] = [
        (50, 15, Action::Ocr),
        (50, 18, Action::Clipboard),
        (10, 15, Action::Favorite),
    ];

    fn down(code: u16, repeat: bool) -> Input {
        Input::Down {
            code,
            repeat,
            plain: true,
        }
    }

    #[test]
    fn tap_or_hold_without_second_key_replays_only_once() {
        for milliseconds in [40, 1000] {
            let mut machine = Machine::default();
            let now = Instant::now();
            assert!(
                machine
                    .handle(down(50, false), now, &BINDINGS, false)
                    .drop_event
            );
            let repeat = machine.handle(down(50, true), now + HOLD, &BINDINGS, false);
            assert!(repeat.drop_event && repeat.action.is_none() && !repeat.replay);
            let release = machine.handle(
                Input::Up(50),
                now + Duration::from_millis(milliseconds),
                &BINDINGS,
                false,
            );
            assert!(release.replay && !release.drop_event && release.action.is_none());
        }
    }

    #[test]
    fn early_or_unmapped_key_replays_before_passing_and_disarms_until_release() {
        for (second, elapsed) in [(15, 199), (20, 250)] {
            let mut machine = Machine::default();
            let now = Instant::now();
            machine.handle(down(50, false), now, &BINDINGS, false);
            let unhandled = machine.handle(
                down(second, false),
                now + Duration::from_millis(elapsed),
                &BINDINGS,
                false,
            );
            assert!(unhandled.replay && !unhandled.drop_event);
            assert_eq!(
                machine.handle(down(18, false), now + HOLD, &BINDINGS, false),
                Decision::default()
            );
            assert_eq!(
                machine.handle(Input::Up(50), now + HOLD, &BINDINGS, false),
                Decision::default()
            );
        }
    }

    #[test]
    fn exact_threshold_and_release_in_either_order() {
        for order in [[50, 15], [15, 50]] {
            let mut machine = Machine::default();
            let now = Instant::now();
            machine.handle(down(50, false), now, &BINDINGS, false);
            let triggered = machine.handle(down(15, false), now + HOLD, &BINDINGS, false);
            assert_eq!(triggered.action, Some(Action::Ocr));
            assert!(triggered.drop_event);
            assert!(
                machine
                    .handle(down(15, true), now + HOLD, &BINDINGS, false)
                    .drop_event
            );
            assert_eq!(
                machine.handle(down(18, false), now + HOLD, &BINDINGS, false),
                Decision::default()
            );
            assert!(
                machine
                    .handle(Input::Up(order[0]), now + HOLD, &BINDINGS, false)
                    .drop_event
            );
            assert!(
                machine
                    .handle(down(order[1], true), now + HOLD, &BINDINGS, false)
                    .drop_event
            );
            assert!(
                machine
                    .handle(Input::Up(order[1]), now + HOLD, &BINDINGS, false)
                    .drop_event
            );
            assert!(machine.is_idle());
            machine.handle(down(10, false), now + HOLD, &BINDINGS, false);
            assert_eq!(
                machine
                    .handle(down(15, false), now + HOLD + HOLD, &BINDINGS, false)
                    .action,
                Some(Action::Favorite)
            );
        }
    }

    #[test]
    fn modifier_interrupt_and_recording_leave_input_alone() {
        let mut machine = Machine::default();
        let now = Instant::now();
        machine.handle(down(50, false), now, &BINDINGS, false);
        assert!(
            machine
                .handle(Input::Interrupt, now, &BINDINGS, false)
                .replay
        );
        machine.handle(Input::Up(50), now, &BINDINGS, false);
        assert_eq!(
            machine.handle(down(50, false), now, &BINDINGS, true),
            Decision::default()
        );
        assert_eq!(
            machine.handle(
                Input::Down {
                    code: 50,
                    repeat: false,
                    plain: false
                },
                now,
                &BINDINGS,
                false
            ),
            Decision::default()
        );
    }
}

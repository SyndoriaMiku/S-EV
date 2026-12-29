//! Platform-free keystroke decisions. The hook thread translates OS events into `KeyEvent`s and
//! passes an `InputSink` that reports how many injected events Windows accepted. The engine
//! commits its shown text only after delivery, so its state never claims text that did not land.

use sev_config::InputMethod;
use sev_core::{WordBuffer, is_boundary_for};

use crate::edit_diff::{Edit, edit_diff};

/// Longest word the engine owns. Longer runs pass through and reset, which bounds both the
/// callback cost and the backspace count.
pub const MAX_WORD_CHARS: usize = 64;

/// Tag S-EV writes into `dwExtraInfo` on every input it injects. Hook callbacks skip tagged input.
pub const SEV_EXTRA_INFO: usize = 0x5345_5600;

const VK_BACK: u32 = 0x08;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_CAPITAL: u32 = 0x14;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;

/// Who produced a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A key pressed on the keyboard.
    Physical,
    /// Input that S-EV injected. The hook must ignore it so the engine never re-reads its output.
    Sev,
    /// Input injected by another program. Its order relative to our word is unknown, so reset.
    Other,
}

/// Classifies a hook event from its `KBDLLHOOKSTRUCT` injection flag and `dwExtraInfo`.
pub fn origin_of(injected: bool, extra_info: usize) -> Origin {
    if extra_info == SEV_EXTRA_INFO {
        Origin::Sev
    } else if injected {
        Origin::Other
    } else {
        Origin::Physical
    }
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_CAPITAL
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

fn is_system_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        VK_CONTROL | VK_MENU | VK_LCONTROL | VK_RCONTROL | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN
    )
}

/// One key-down or key-up as seen by the hook, already reduced to what the decision needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk: u32,
    pub key_up: bool,
    pub origin: Origin,
    /// Character from the current layout. `None` means no single character (arrows, dead keys).
    pub translated: Option<char>,
    /// Ctrl, Alt or Win is held.
    pub chord: bool,
    /// The foreground window changed since the previous event.
    pub foreground_changed: bool,
    /// Telex or VNI applies to the foreground app right now.
    pub active: bool,
    /// Input method currently selected for the foreground app.
    pub method: InputMethod,
    /// Telex only: `z` clears the active tone mark.
    pub z_clears_tone: bool,
    /// The app can own an inline selection, so edits with deletions clear it with a guard first.
    pub fix_suggestions: bool,
}

/// What the hook does with the physical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Let the key reach the app unchanged.
    Pass,
    /// Swallow the key. S-EV either delivered its edit or deliberately sent nothing.
    Swallow,
}

/// Whether Windows accepted the injected events of one edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Every event was accepted (also true for an edit that needs no events).
    Complete,
    /// Some events were accepted and some were not.
    Partial,
    /// No event was accepted.
    None,
}

/// Maps the number of accepted events for an edit of `expected` events to a delivery outcome.
pub fn classify_delivery(expected: usize, accepted: usize) -> Delivery {
    if accepted >= expected {
        Delivery::Complete
    } else if accepted == 0 {
        Delivery::None
    } else {
        Delivery::Partial
    }
}

/// Sends injected events. Implemented by the Win32 `SendInput` adapter and by test fakes.
pub trait InputSink {
    /// Sends the edit's events in order and returns how many the OS accepted.
    fn send(&mut self, edit: &Edit) -> usize;
}

fn deliver<S: InputSink>(sink: &mut S, edit: &Edit) -> Delivery {
    let expected = edit.event_count();
    if expected == 0 {
        return Delivery::Complete;
    }
    classify_delivery(expected, sink.send(edit))
}

/// Text S-EV has put on screen for the current word, and the raw keys that produced it.
#[derive(Default)]
pub struct Engine {
    buffer: WordBuffer,
    shown: String,
    typed: usize,
}

impl Engine {
    /// Extends the word with an ASCII letter or (in VNI mode) a digit. The caller passes every
    /// other key through.
    pub fn typed<S: InputSink>(&mut self, sink: &mut S, c: char, fix_suggestions: bool) -> Step {
        if self.typed == MAX_WORD_CHARS {
            self.reset();
            return Step::Pass;
        }
        let result = self.buffer.push_key(c);
        if !result.consumed {
            self.reset();
            return Step::Pass;
        }
        self.typed += 1;
        self.show(sink, &result.display, fix_suggestions)
    }

    /// Deletes one character of an owned word. With no owned text the key passes through.
    pub fn backspace<S: InputSink>(&mut self, sink: &mut S, fix_suggestions: bool) -> Step {
        if self.typed == 0 {
            return Step::Pass;
        }
        self.typed -= 1;
        let desired = self.buffer.backspace();
        self.show(sink, &desired, fix_suggestions)
    }

    /// Forgets the word without touching text already on screen.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.shown.clear();
        self.typed = 0;
    }

    pub fn buffer_method(&self) -> InputMethod {
        self.buffer.method()
    }

    pub fn set_method(&mut self, method: InputMethod) {
        self.buffer.set_method(method);
    }

    pub fn z_clears_tone(&self) -> bool {
        self.buffer.z_clears_tone()
    }

    pub fn set_z_clears_tone(&mut self, z_clears_tone: bool) {
        self.buffer.set_z_clears_tone(z_clears_tone);
    }

    /// Sends the edit to `desired` and commits it only if the OS accepted every event.
    fn show<S: InputSink>(&mut self, sink: &mut S, desired: &str, fix_suggestions: bool) -> Step {
        let mut edit = edit_diff(&self.shown, desired);
        if fix_suggestions && edit.backspaces > 0 {
            edit.guard = true;
            edit.backspaces += 1;
        }
        match deliver(sink, &edit) {
            Delivery::Complete => {
                self.shown = desired.to_owned();
                Step::Swallow
            }
            // Nothing landed: the original key reaches the app, and the word is forgotten so no
            // later edit assumes text that never appeared.
            Delivery::None => {
                self.reset();
                Step::Pass
            }
            // Some events landed, so the on-screen text is unknown. The word is forgotten and the
            // key swallowed so the partial edit is not doubled.
            Delivery::Partial => {
                self.reset();
                Step::Swallow
            }
        }
    }
}

/// Decides one key event. Synthetic input, key-ups and modifier keys never change the engine.
pub fn decide_key<S: InputSink>(engine: &mut Engine, sink: &mut S, event: &KeyEvent) -> Step {
    match event.origin {
        Origin::Sev => return Step::Pass,
        Origin::Other => {
            engine.reset();
            return Step::Pass;
        }
        Origin::Physical => {}
    }
    if event.foreground_changed {
        engine.reset();
    }
    if is_system_modifier_vk(event.vk) {
        engine.reset();
        return Step::Pass;
    }
    if event.key_up || is_modifier_vk(event.vk) {
        return Step::Pass;
    }
    if event.chord || !event.active {
        engine.reset();
        return Step::Pass;
    }
    if engine.buffer_method() != event.method || engine.z_clears_tone() != event.z_clears_tone {
        engine.reset();
        engine.set_method(event.method);
        engine.set_z_clears_tone(event.z_clears_tone);
    }
    if event.vk == VK_BACK {
        return engine.backspace(sink, event.fix_suggestions);
    }
    match event.translated {
        Some(c) if c.is_ascii() && !is_boundary_for(event.method, c) => {
            engine.typed(sink, c, event.fix_suggestions)
        }
        _ => {
            engine.reset();
            Step::Pass
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::{
        Delivery, Engine, InputMethod, InputSink, KeyEvent, MAX_WORD_CHARS, Origin, SEV_EXTRA_INFO,
        Step, classify_delivery, decide_key, origin_of,
    };
    use crate::edit_diff::Edit;

    /// Fake OS: records each edit it is asked to send and accepts events as scripted.
    #[derive(Default)]
    struct FakeSink {
        accepted: VecDeque<usize>,
        sent: Vec<Edit>,
    }

    impl FakeSink {
        /// The next send is accepted with this many events. Later sends accept everything.
        fn accept_next(&mut self, accepted: usize) {
            self.accepted.push_back(accepted);
        }

        fn last(&self) -> Edit {
            self.sent.last().cloned().expect("an edit was sent")
        }
    }

    impl InputSink for FakeSink {
        fn send(&mut self, edit: &Edit) -> usize {
            self.sent.push(edit.clone());
            self.accepted.pop_front().unwrap_or(edit.event_count())
        }
    }

    fn letter(c: char) -> KeyEvent {
        KeyEvent {
            vk: c.to_ascii_uppercase() as u32,
            key_up: false,
            origin: Origin::Physical,
            translated: Some(c),
            chord: false,
            foreground_changed: false,
            active: true,
            method: InputMethod::Telex,
            z_clears_tone: true,
            fix_suggestions: false,
        }
    }

    fn backspace() -> KeyEvent {
        KeyEvent {
            vk: 0x08,
            translated: None,
            ..letter('a')
        }
    }

    fn press(engine: &mut Engine, sink: &mut FakeSink, event: KeyEvent) -> Step {
        decide_key(engine, sink, &event)
    }

    fn edit(backspaces: u16, insert: &[u16]) -> Edit {
        Edit {
            backspaces,
            insert: insert.to_vec(),
            guard: false,
        }
    }

    #[test]
    fn origin_is_taken_from_tag_and_injection_flag() {
        assert_eq!(origin_of(false, 0), Origin::Physical);
        assert_eq!(origin_of(true, 0), Origin::Other);
        assert_eq!(origin_of(true, SEV_EXTRA_INFO), Origin::Sev);
    }

    #[test]
    fn delivery_is_complete_only_when_every_event_is_accepted() {
        assert_eq!(classify_delivery(0, 0), Delivery::Complete);
        assert_eq!(classify_delivery(4, 4), Delivery::Complete);
        assert_eq!(classify_delivery(4, 0), Delivery::None);
        assert_eq!(classify_delivery(4, 2), Delivery::Partial);
    }

    #[test]
    fn first_letter_is_inserted() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn vni_digits_edit_unicode_output_and_telex_digits_pass_through() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        assert_eq!(
            press(
                &mut engine,
                &mut sink,
                KeyEvent {
                    method: InputMethod::Vni,
                    ..letter('a')
                }
            ),
            Step::Swallow
        );
        assert_eq!(
            press(
                &mut engine,
                &mut sink,
                KeyEvent {
                    method: InputMethod::Vni,
                    ..letter('1')
                }
            ),
            Step::Swallow
        );
        assert_eq!(sink.last(), edit(1, &[0x00E1]));
        assert_eq!(
            press(
                &mut engine,
                &mut sink,
                KeyEvent {
                    method: InputMethod::Vni,
                    ..backspace()
                }
            ),
            Step::Swallow
        );
        assert_eq!(sink.last(), edit(1, &[0x0061]));

        let (mut telex, mut telex_sink) = (Engine::default(), FakeSink::default());
        assert_eq!(
            press(&mut telex, &mut telex_sink, letter('a')),
            Step::Swallow
        );
        assert_eq!(press(&mut telex, &mut telex_sink, letter('1')), Step::Pass);
        assert_eq!(telex_sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn switching_method_resets_the_owned_word_before_new_keys() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(
            &mut engine,
            &mut sink,
            KeyEvent {
                method: InputMethod::Vni,
                ..letter('a')
            },
        );
        press(
            &mut engine,
            &mut sink,
            KeyEvent {
                method: InputMethod::Vni,
                ..letter('1')
            },
        );
        assert_eq!(
            press(&mut engine, &mut sink, letter('a')),
            Step::Swallow,
            "the first Telex key after switching should start a fresh word"
        );
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn telex_z_tone_clear_option_can_be_disabled() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        for c in "as".chars() {
            let event = KeyEvent {
                z_clears_tone: false,
                ..letter(c)
            };
            assert_eq!(press(&mut engine, &mut sink, event), Step::Swallow);
        }
        let z = KeyEvent {
            z_clears_tone: false,
            ..letter('z')
        };
        assert_eq!(press(&mut engine, &mut sink, z), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x007A]));
    }

    #[test]
    fn telex_vowel_replaces_the_shown_letter() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(1, &[0x00E2]));
    }

    #[test]
    fn complete_delivery_commits_the_shown_text() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        press(&mut engine, &mut sink, letter('a'));
        // The next edit starts from the committed "â", so it removes exactly one character.
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Swallow);
        assert_eq!(sink.last(), edit(1, &[0x0061]));
    }

    #[test]
    fn backspace_deletes_one_shown_character() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('b'));
        press(&mut engine, &mut sink, letter('a'));
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Swallow);
        assert_eq!(sink.last(), edit(1, &[]));
    }

    #[test]
    fn backspace_removes_the_tone_mark_it_undoes() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        for c in "tieengs".chars() {
            press(&mut engine, &mut sink, letter(c));
        }
        // "tiếng" minus the tone key is "tiêng": the ế loses its mark, and "ti" stays shown.
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Swallow);
        assert_eq!(sink.last(), edit(3, &[0x00EA, 0x006E, 0x0067]));
    }

    #[test]
    fn backspace_without_owned_text_passes_through() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Pass);
        press(&mut engine, &mut sink, letter('a'));
        press(&mut engine, &mut sink, backspace());
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Pass);
    }

    #[test]
    fn space_ends_the_word_and_next_letter_starts_fresh() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        press(&mut engine, &mut sink, letter('a'));
        assert_eq!(press(&mut engine, &mut sink, letter(' ')), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn backspace_after_boundary_passes_through() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        press(&mut engine, &mut sink, letter(' '));
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Pass);
    }

    #[test]
    fn chord_passes_through_and_resets_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let ctrl_c = KeyEvent {
            chord: true,
            ..letter('c')
        };
        assert_eq!(press(&mut engine, &mut sink, ctrl_c), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn control_key_down_resets_the_word_before_shortcut_key() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let control = KeyEvent {
            vk: 0x11,
            translated: None,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, control), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn shift_between_letters_keeps_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let shift = KeyEvent {
            vk: 0x10,
            translated: None,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, shift), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(1, &[0x00E2]));
    }

    #[test]
    fn foreground_change_starts_a_new_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let switched = KeyEvent {
            foreground_changed: true,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, switched), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn inactive_app_passes_through_and_forgets_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let excluded = KeyEvent {
            active: false,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, excluded), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn synthetic_input_passes_without_changing_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let echoed = KeyEvent {
            origin: Origin::Sev,
            ..letter('x')
        };
        assert_eq!(press(&mut engine, &mut sink, echoed), Step::Pass);
        assert_eq!(sink.sent.len(), 1, "synthetic input never reaches the sink");
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Swallow);
        assert_eq!(sink.last(), edit(1, &[]));
    }

    #[test]
    fn foreign_injected_input_passes_and_resets_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let foreign = KeyEvent {
            origin: Origin::Other,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, foreign), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn key_release_passes_without_changing_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let release = KeyEvent {
            key_up: true,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, release), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(1, &[0x00E2]));
    }

    #[test]
    fn untranslatable_or_non_ascii_key_resets_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        let arrow = KeyEvent {
            translated: None,
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, arrow), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
        let accented = KeyEvent {
            translated: Some('é'),
            ..letter('a')
        };
        assert_eq!(press(&mut engine, &mut sink, accented), Step::Pass);
    }

    #[test]
    fn word_longer_than_cap_passes_through_and_starts_over() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        for _ in 0..MAX_WORD_CHARS {
            assert_eq!(press(&mut engine, &mut sink, letter('b')), Step::Swallow);
        }
        assert_eq!(press(&mut engine, &mut sink, letter('b')), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('b')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0062]));
    }

    #[test]
    fn telex_word_applies_edits_to_reproduce_the_output() {
        let mut screen = String::new();
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        for c in "tieengs".chars() {
            let before = sink.sent.len();
            assert_eq!(press(&mut engine, &mut sink, letter(c)), Step::Swallow);
            for applied in &sink.sent[before..] {
                for _ in 0..applied.backspaces {
                    screen.pop();
                }
                screen.push_str(&String::from_utf16(&applied.insert).unwrap());
            }
        }
        assert_eq!(screen, "tiếng");
    }

    #[test]
    fn suggestion_guard_clears_app_inline_selection_before_replacing() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        let key = |c| KeyEvent {
            fix_suggestions: true,
            ..letter(c)
        };
        for c in "dat".chars() {
            assert_eq!(press(&mut engine, &mut sink, key(c)), Step::Swallow);
        }
        assert_eq!(press(&mut engine, &mut sink, key('a')), Step::Swallow);
        assert_eq!(
            sink.last(),
            Edit {
                backspaces: 3,
                insert: vec![0x00E2, 0x0074],
                guard: true,
            }
        );
    }

    #[test]
    fn suggestion_guard_is_off_without_the_app_flag() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        for c in "dat".chars() {
            press(&mut engine, &mut sink, letter(c));
        }
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(2, &[0x00E2, 0x0074]));
    }

    #[test]
    fn zero_delivery_passes_the_original_key_and_forgets_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        sink.accept_next(0);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Pass);
        assert_eq!(sink.last(), edit(1, &[0x00E2]));
        // The word is forgotten, so the next key starts a fresh word instead of editing "a".
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }

    #[test]
    fn zero_delivery_on_backspace_passes_the_key_through() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        sink.accept_next(0);
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Pass);
        assert_eq!(
            sink.sent.len(),
            2,
            "no edit is sent once the word is forgotten"
        );
    }

    #[test]
    fn partial_delivery_swallows_and_forgets_the_word() {
        let (mut engine, mut sink) = (Engine::default(), FakeSink::default());
        press(&mut engine, &mut sink, letter('a'));
        sink.accept_next(1);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(press(&mut engine, &mut sink, backspace()), Step::Pass);
        assert_eq!(press(&mut engine, &mut sink, letter('a')), Step::Swallow);
        assert_eq!(sink.last(), edit(0, &[0x0061]));
    }
}

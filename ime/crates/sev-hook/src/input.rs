//! Platform-free keystroke decisions. The hook thread translates OS events into `KeyEvent`s,
//! then executes the returned `Step`.

use sev_core::{WordBuffer, is_boundary};

use crate::edit_diff::{Edit, edit_diff};

/// Longest word the engine owns. Longer runs pass through and reset, which bounds both the
/// callback cost and the backspace count.
pub const MAX_WORD_CHARS: usize = 64;

/// Tag S-EV writes into `dwExtraInfo` on every input it injects. Hook callbacks skip tagged input.
pub const SEV_EXTRA_INFO: usize = 0x5345_5600;

const VK_BACK: u32 = 0x08;
const VK_CAPITAL: u32 = 0x14;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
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
    /// Telex is enabled and this app is not excluded.
    pub active: bool,
}

/// What the hook does with the physical key.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Let the key reach the app unchanged.
    Pass,
    /// Swallow the key and send this edit instead.
    Replace(Edit),
}

/// Text S-EV has put on screen for the current word, and the raw keys that produced it.
#[derive(Default)]
pub struct Engine {
    buffer: WordBuffer,
    shown: String,
    typed: usize,
}

impl Engine {
    /// Extends the word with an ASCII letter. The caller passes every other key through.
    pub fn typed(&mut self, c: char) -> Step {
        if self.typed == MAX_WORD_CHARS {
            self.reset();
            return Step::Pass;
        }
        self.typed += 1;
        let desired = self.buffer.push(c);
        self.show(&desired)
    }

    /// Deletes one character of an owned word. With no owned text the key passes through.
    pub fn backspace(&mut self) -> Step {
        if self.typed == 0 {
            return Step::Pass;
        }
        self.typed -= 1;
        let desired = self.buffer.backspace();
        self.show(&desired)
    }

    /// Forgets the word without touching text already on screen.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.shown.clear();
        self.typed = 0;
    }

    fn show(&mut self, desired: &str) -> Step {
        let edit = edit_diff(&self.shown, desired);
        self.shown = desired.to_owned();
        Step::Replace(edit)
    }
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_CAPITAL
            | VK_LSHIFT
            | VK_RSHIFT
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

/// Decides one key event. Synthetic input, key-ups and modifier keys never change the engine.
pub fn decide_key(engine: &mut Engine, event: &KeyEvent) -> Step {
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
    if event.vk == VK_BACK {
        return engine.backspace();
    }
    match event.translated {
        Some(c) if c.is_ascii() && !is_boundary(c) => engine.typed(c),
        _ => {
            engine.reset();
            Step::Pass
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Engine, KeyEvent, MAX_WORD_CHARS, Origin, SEV_EXTRA_INFO, Step, decide_key, origin_of,
    };
    use crate::edit_diff::Edit;

    fn letter(c: char) -> KeyEvent {
        KeyEvent {
            vk: c.to_ascii_uppercase() as u32,
            key_up: false,
            origin: Origin::Physical,
            translated: Some(c),
            chord: false,
            foreground_changed: false,
            active: true,
        }
    }

    fn backspace() -> KeyEvent {
        KeyEvent {
            vk: 0x08,
            translated: None,
            ..letter('a')
        }
    }

    fn replace(backspaces: u16, insert: &[u16]) -> Step {
        Step::Replace(Edit {
            backspaces,
            insert: insert.to_vec(),
        })
    }

    #[test]
    fn origin_is_taken_from_tag_and_injection_flag() {
        assert_eq!(origin_of(false, 0), Origin::Physical);
        assert_eq!(origin_of(true, 0), Origin::Other);
        assert_eq!(origin_of(true, SEV_EXTRA_INFO), Origin::Sev);
    }

    #[test]
    fn first_letter_is_inserted() {
        let mut engine = Engine::default();
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
    }

    #[test]
    fn telex_vowel_replaces_the_shown_letter() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(1, &[0x00E2]));
    }

    #[test]
    fn backspace_deletes_one_shown_character() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('b'));
        decide_key(&mut engine, &letter('a'));
        assert_eq!(decide_key(&mut engine, &backspace()), replace(1, &[]));
    }

    #[test]
    fn backspace_removes_the_tone_mark_it_undoes() {
        let mut engine = Engine::default();
        for c in "tieengs".chars() {
            decide_key(&mut engine, &letter(c));
        }
        // "tiếng" minus the tone key is "tiêng": the ế loses its mark, and "ti" stays shown.
        assert_eq!(
            decide_key(&mut engine, &backspace()),
            replace(3, &[0x00EA, 0x006E, 0x0067])
        );
    }

    #[test]
    fn backspace_without_owned_text_passes_through() {
        let mut engine = Engine::default();
        assert_eq!(decide_key(&mut engine, &backspace()), Step::Pass);
        decide_key(&mut engine, &letter('a'));
        decide_key(&mut engine, &backspace());
        assert_eq!(decide_key(&mut engine, &backspace()), Step::Pass);
    }

    #[test]
    fn space_ends_the_word_and_next_letter_starts_fresh() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        decide_key(&mut engine, &letter('a'));
        assert_eq!(decide_key(&mut engine, &letter(' ')), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
    }

    #[test]
    fn backspace_after_boundary_passes_through() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        decide_key(&mut engine, &letter(' '));
        assert_eq!(decide_key(&mut engine, &backspace()), Step::Pass);
    }

    #[test]
    fn chord_passes_through_and_resets_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let ctrl_c = KeyEvent {
            chord: true,
            ..letter('c')
        };
        assert_eq!(decide_key(&mut engine, &ctrl_c), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
    }

    #[test]
    fn control_key_down_resets_the_word_before_shortcut_key() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let control = KeyEvent {
            vk: 0x11,
            translated: None,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &control), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
    }

    #[test]
    fn shift_between_letters_keeps_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let shift = KeyEvent {
            vk: 0x10,
            translated: None,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &shift), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(1, &[0x00E2]));
    }

    #[test]
    fn foreground_change_starts_a_new_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let switched = KeyEvent {
            foreground_changed: true,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &switched), replace(0, &[0x0061]));
    }

    #[test]
    fn inactive_app_passes_through_and_forgets_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let excluded = KeyEvent {
            active: false,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &excluded), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
    }

    #[test]
    fn synthetic_input_passes_without_changing_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let echoed = KeyEvent {
            origin: Origin::Sev,
            ..letter('x')
        };
        assert_eq!(decide_key(&mut engine, &echoed), Step::Pass);
        assert_eq!(decide_key(&mut engine, &backspace()), replace(1, &[]));
    }

    #[test]
    fn foreign_injected_input_passes_and_resets_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let foreign = KeyEvent {
            origin: Origin::Other,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &foreign), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
    }

    #[test]
    fn key_release_passes_without_changing_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let release = KeyEvent {
            key_up: true,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &release), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(1, &[0x00E2]));
    }

    #[test]
    fn untranslatable_or_non_ascii_key_resets_the_word() {
        let mut engine = Engine::default();
        decide_key(&mut engine, &letter('a'));
        let arrow = KeyEvent {
            translated: None,
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &arrow), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('a')), replace(0, &[0x0061]));
        let accented = KeyEvent {
            translated: Some('é'),
            ..letter('a')
        };
        assert_eq!(decide_key(&mut engine, &accented), Step::Pass);
    }

    #[test]
    fn word_longer_than_cap_passes_through_and_starts_over() {
        let mut engine = Engine::default();
        for _ in 0..MAX_WORD_CHARS {
            assert_eq!(decide_key(&mut engine, &letter('b')), replace(0, &[0x0062]));
        }
        assert_eq!(decide_key(&mut engine, &letter('b')), Step::Pass);
        assert_eq!(decide_key(&mut engine, &letter('b')), replace(0, &[0x0062]));
    }

    #[test]
    fn telex_word_applies_edits_to_reproduce_the_output() {
        let mut screen = String::new();
        let mut engine = Engine::default();
        for c in "tieengs".chars() {
            let Step::Replace(edit) = decide_key(&mut engine, &letter(c)) else {
                panic!("letters must be owned");
            };
            for _ in 0..edit.backspaces {
                screen.pop();
            }
            screen.push_str(&String::from_utf16(&edit.insert).unwrap());
        }
        assert_eq!(screen, "tiếng");
    }
}

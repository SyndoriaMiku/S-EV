//! Telex and VNI engines. `transform_with` recomputes the whole raw word from its keys, so
//! the result does not depend on whether a mark key comes before or after the consonant.

use crate::InputMethod;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Plain,
    Circumflex,
    Breve,
    Horn,
}

#[derive(Clone, Copy)]
struct Letter {
    /// Lowercase base: a vowel, a consonant, a literal `w`, or `d`.
    base: char,
    shape: Shape,
    /// `d` with a stroke (`đ`).
    stroke: bool,
    upper: bool,
}

impl Letter {
    fn new(base: char, upper: bool) -> Self {
        Self {
            base,
            shape: Shape::Plain,
            stroke: false,
            upper,
        }
    }

    fn is_vowel(&self) -> bool {
        matches!(self.base, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Sac,
    Huyen,
    Hoi,
    Nga,
    Nang,
}

impl Tone {
    fn from_key(key: char) -> Option<Tone> {
        match key {
            's' => Some(Tone::Sac),
            'f' => Some(Tone::Huyen),
            'r' => Some(Tone::Hoi),
            'x' => Some(Tone::Nga),
            'j' => Some(Tone::Nang),
            _ => None,
        }
    }

    fn from_vni_key(key: char) -> Option<Tone> {
        match key {
            '1' => Some(Tone::Sac),
            '2' => Some(Tone::Huyen),
            '3' => Some(Tone::Hoi),
            '4' => Some(Tone::Nga),
            '5' => Some(Tone::Nang),
            _ => None,
        }
    }

    /// Index of this tone inside a vowel row (0 is the unmarked vowel).
    fn index(tone: Option<Tone>) -> usize {
        match tone {
            None => 0,
            Some(Tone::Sac) => 1,
            Some(Tone::Huyen) => 2,
            Some(Tone::Hoi) => 3,
            Some(Tone::Nga) => 4,
            Some(Tone::Nang) => 5,
        }
    }
}

/// Indices of the vowel group that a mark applies to: the last run of vowels.
/// `i` after `g` and `u` after `q` are consonants when another vowel follows.
fn vowel_run(letters: &[Letter]) -> Vec<usize> {
    let is_vowel_at = |i: usize| {
        let l = letters[i];
        if !l.is_vowel() {
            return false;
        }
        let next_is_vowel = letters.get(i + 1).is_some_and(Letter::is_vowel);
        let prev = i.checked_sub(1).map(|p| letters[p].base);
        let gi_or_qu = (l.base == 'i' && prev == Some('g')) || (l.base == 'u' && prev == Some('q'));
        !(next_is_vowel && gi_or_qu)
    };
    let Some(end) = (0..letters.len()).rev().find(|&i| is_vowel_at(i)) else {
        return Vec::new();
    };
    let mut start = end;
    while start > 0 && is_vowel_at(start - 1) {
        start -= 1;
    }
    (start..=end).collect()
}

/// Vietnamese tone placement: shaped vowel first; then final vowel of a closed
/// syllable; then the middle of an open three-vowel run; then the old-style first vowel.
fn tone_target(letters: &[Letter]) -> Option<usize> {
    let run = vowel_run(letters);
    if run.is_empty() {
        return None;
    }
    if let Some(&i) = run
        .iter()
        .rev()
        .find(|&&i| letters[i].shape != Shape::Plain)
    {
        return Some(i);
    }
    let closed = run[run.len() - 1] + 1 < letters.len();
    if closed {
        return run.last().copied();
    }
    if run.len() == 3 {
        Some(run[1])
    } else {
        run.first().copied()
    }
}

fn vowel_char(base: char, shape: Shape, tone: Option<Tone>) -> char {
    let row = match (base, shape) {
        ('a', Shape::Plain) => "aáàảãạ",
        ('a', Shape::Breve) => "ăắằẳẵặ",
        ('a', Shape::Circumflex) => "âấầẩẫậ",
        ('e', Shape::Plain) => "eéèẻẽẹ",
        ('e', Shape::Circumflex) => "êếềểễệ",
        ('i', Shape::Plain) => "iíìỉĩị",
        ('o', Shape::Plain) => "oóòỏõọ",
        ('o', Shape::Circumflex) => "ôốồổỗộ",
        ('o', Shape::Horn) => "ơớờởỡợ",
        ('u', Shape::Plain) => "uúùủũụ",
        ('u', Shape::Horn) => "ưứừửữự",
        ('y', Shape::Plain) => "yýỳỷỹỵ",
        _ => return base,
    };
    row.chars().nth(Tone::index(tone)).unwrap_or(base)
}

struct PendingTone {
    digit: char,
    insert_at: usize,
}

struct Word {
    letters: Vec<Letter>,
    tone: Option<Tone>,
    /// VNI tone digit whose validity still depends on the rest of the syllable.
    pending_tone: Option<PendingTone>,
    method: InputMethod,
    /// True when the user explicitly escaped a modifier key into literal text.
    literal_escape: bool,
    /// True while the last vowel-affecting key was a tone key, so `z` can undo it.
    tone_claim: bool,
}

impl Default for Word {
    fn default() -> Self {
        Self {
            letters: Vec::new(),
            tone: None,
            pending_tone: None,
            method: InputMethod::Telex,
            literal_escape: false,
            tone_claim: false,
        }
    }
}

impl Word {
    fn new(method: InputMethod) -> Self {
        Self {
            method,
            ..Self::default()
        }
    }

    fn flush_pending_tone(&mut self) {
        if let Some(pending) = self.pending_tone.take() {
            self.tone = None;
            let index = pending.insert_at.min(self.letters.len());
            self.letters
                .insert(index, Letter::new(pending.digit, false));
        }
    }

    fn has_vowel(&self) -> bool {
        self.letters.iter().any(Letter::is_vowel)
    }

    /// VNI tone digits may precede the final consonants (`tie61ng`), but only when the
    /// letters after the vowel run still form a Vietnamese coda.
    fn vni_pending_still_valid(&self) -> bool {
        if self.pending_tone.is_none() {
            return true;
        }
        let run = vowel_run(&self.letters);
        let Some(&last_vowel) = run.last() else {
            return false;
        };
        let tail: String = self.letters[last_vowel + 1..]
            .iter()
            .map(|l| l.base)
            .collect();
        matches!(
            tail.as_str(),
            "" | "c" | "ch" | "m" | "n" | "ng" | "nh" | "p" | "t"
        )
    }

    fn key(&mut self, c: char) {
        if self.method == InputMethod::Vni && matches!(c, '1'..='9') {
            self.key_vni_digit(c);
            return;
        }
        // Unsupported Unicode letters pass through literally; only ASCII keys are controls.
        if !c.is_ascii() {
            self.flush_pending_tone();
            self.letters.push(Letter::new(c, false));
            return;
        }
        let upper = c.is_ascii_uppercase();
        let lower = c.to_ascii_lowercase();
        let vowel_seen = self.has_vowel();
        if self.method == InputMethod::Vni && self.pending_tone.is_some() {
            self.letters.push(Letter::new(lower, upper));
            if !self.vni_pending_still_valid() {
                // An invalid coda cancels the pending tone and leaves the digit in place.
                if let Some(pending) = self.pending_tone.take() {
                    self.tone = None;
                    let index = pending.insert_at.min(self.letters.len().saturating_sub(1));
                    self.letters
                        .insert(index, Letter::new(pending.digit, false));
                }
            }
            return;
        }
        self.flush_pending_tone();
        if self.method == InputMethod::Telex {
            if let Some(t) = Tone::from_key(lower).filter(|_| vowel_seen) {
                if self.tone == Some(t) {
                    // Repeating the active tone key cancels the tone and types the key literally.
                    self.tone = None;
                    self.tone_claim = false;
                    if self.is_vietnamese_syllable() {
                        self.literal_escape = true;
                    }
                    self.letters.push(Letter::new(lower, upper));
                } else {
                    // A different tone key replaces the active tone.
                    self.tone = Some(t);
                    self.tone_claim = true;
                }
                return;
            }
            if lower == 'z' && vowel_seen {
                if self.tone.is_some() && self.tone_claim {
                    self.tone = None;
                    self.tone_claim = false;
                    return;
                }
                if self.tone.is_none() {
                    self.literal_escape = true;
                }
            }
        }
        match self.method {
            InputMethod::Telex => match lower {
                'w' => self.key_w(upper),
                'a' | 'e' | 'o' => self.key_vowel(lower, upper),
                'd' => self.key_d(upper),
                _ => self.letters.push(Letter::new(lower, upper)),
            },
            InputMethod::Vni => self.letters.push(Letter::new(lower, upper)),
        }
    }

    /// Whether a VNI digit key would apply a tone/shape/stroke to the current word.
    fn vni_digit_applies(&self, c: char) -> bool {
        let run = vowel_run(&self.letters);
        match c {
            '1'..='5' => self.has_vowel(),
            '6' => self.vni_has_target(
                &run,
                &[
                    ('a', Shape::Plain),
                    ('a', Shape::Circumflex),
                    ('e', Shape::Plain),
                    ('e', Shape::Circumflex),
                    ('o', Shape::Plain),
                    ('o', Shape::Circumflex),
                ],
            ),
            '7' => self.vni_has_target(
                &run,
                &[
                    ('o', Shape::Plain),
                    ('o', Shape::Horn),
                    ('u', Shape::Plain),
                    ('u', Shape::Horn),
                ],
            ),
            '8' => self.vni_has_target(&run, &[('a', Shape::Plain), ('a', Shape::Breve)]),
            '9' => self.letters.iter().any(|l| l.base == 'd'),
            _ => false,
        }
    }

    fn vni_has_target(&self, run: &[usize], targets: &[(char, Shape)]) -> bool {
        run.iter().any(|&i| {
            let l = self.letters[i];
            targets.contains(&(l.base, l.shape))
        })
    }

    fn key_vni_digit(&mut self, c: char) {
        let run = vowel_run(&self.letters);
        if let Some(tone) = Tone::from_vni_key(c) {
            if self.has_vowel() {
                if self.tone == Some(tone) {
                    // Repeating the active tone digit cancels the tone and types the digit.
                    self.tone = None;
                    self.pending_tone = None;
                    self.letters.push(Letter::new(c, false));
                } else {
                    // A different tone digit replaces the active tone.
                    self.tone = Some(tone);
                    self.pending_tone = Some(PendingTone {
                        digit: c,
                        insert_at: self.letters.len(),
                    });
                }
            } else {
                self.flush_pending_tone();
                self.letters.push(Letter::new(c, false));
            }
            return;
        }
        self.pending_tone = None;
        match c {
            '6' => {
                if let Some(&i) = run.iter().rev().find(|&&i| {
                    matches!(self.letters[i].base, 'a' | 'e' | 'o')
                        && self.letters[i].shape == Shape::Circumflex
                }) {
                    self.letters[i].shape = Shape::Plain;
                    self.letters.push(Letter::new(c, false));
                } else if let Some(&i) = run.iter().rev().find(|&&i| {
                    matches!(self.letters[i].base, 'a' | 'e' | 'o')
                        && self.letters[i].shape == Shape::Plain
                }) {
                    self.letters[i].shape = Shape::Circumflex;
                } else {
                    self.push_vni_literal(c);
                }
            }
            '7' => {
                let plain_targets: Vec<usize> = run
                    .iter()
                    .copied()
                    .filter(|&i| {
                        matches!(self.letters[i].base, 'o' | 'u')
                            && self.letters[i].shape == Shape::Plain
                    })
                    .collect();
                let horned: Vec<usize> = run
                    .iter()
                    .copied()
                    .filter(|&i| {
                        matches!(self.letters[i].base, 'o' | 'u')
                            && self.letters[i].shape == Shape::Horn
                    })
                    .collect();
                if plain_targets.is_empty() && !horned.is_empty() {
                    for i in horned {
                        self.letters[i].shape = Shape::Plain;
                    }
                    self.letters.push(Letter::new(c, false));
                } else {
                    let run_last = run.last().copied();
                    let closed = run_last.is_some_and(|i| i + 1 < self.letters.len());
                    let has_u = run.iter().any(|&i| {
                        self.letters[i].base == 'u' && self.letters[i].shape == Shape::Plain
                    });
                    let has_o = run.iter().any(|&i| {
                        self.letters[i].base == 'o' && self.letters[i].shape == Shape::Plain
                    });
                    let mut applied = false;
                    if closed && has_u && has_o {
                        for &i in &run {
                            if matches!(self.letters[i].base, 'o' | 'u')
                                && self.letters[i].shape == Shape::Plain
                            {
                                self.letters[i].shape = Shape::Horn;
                                applied = true;
                            }
                        }
                    } else if let Some(&i) = run.iter().rev().find(|&&i| {
                        self.letters[i].base == 'o' && self.letters[i].shape == Shape::Plain
                    }) {
                        self.letters[i].shape = Shape::Horn;
                        applied = true;
                    } else if let Some(&i) = run.iter().rev().find(|&&i| {
                        self.letters[i].base == 'u' && self.letters[i].shape == Shape::Plain
                    }) {
                        self.letters[i].shape = Shape::Horn;
                        applied = true;
                    }
                    if !applied {
                        self.push_vni_literal(c);
                    }
                }
            }
            '8' => {
                if let Some(&i) = run.iter().rev().find(|&&i| {
                    self.letters[i].base == 'a' && self.letters[i].shape == Shape::Breve
                }) {
                    self.letters[i].shape = Shape::Plain;
                    self.letters.push(Letter::new(c, false));
                } else if let Some(&i) = run.iter().rev().find(|&&i| {
                    self.letters[i].base == 'a' && self.letters[i].shape == Shape::Plain
                }) {
                    self.letters[i].shape = Shape::Breve;
                } else {
                    self.push_vni_literal(c);
                }
            }
            '9' => {
                if let Some(i) = self.letters.iter().position(|l| l.base == 'd' && l.stroke) {
                    self.letters[i].stroke = false;
                    self.letters.push(Letter::new(c, false));
                } else if let Some(i) = self.letters.iter().position(|l| l.base == 'd') {
                    self.letters[i].stroke = true;
                } else {
                    self.push_vni_literal(c);
                }
            }
            _ => self.push_vni_literal(c),
        }
    }

    fn push_vni_literal(&mut self, c: char) {
        self.flush_pending_tone();
        self.letters.push(Letter::new(c, false));
    }

    /// Simple Telex: a standalone `w` stays `w`; `w` only shapes `a`/`o`/`u`.
    fn key_w(&mut self, upper: bool) {
        let run = vowel_run(&self.letters);
        if run.is_empty() {
            self.letters.push(Letter::new('w', upper));
            return;
        }

        let undo: Vec<usize> = run
            .iter()
            .copied()
            .filter(|&i| {
                let l = self.letters[i];
                matches!(
                    (l.base, l.shape),
                    ('a', Shape::Breve) | ('o' | 'u', Shape::Horn)
                )
            })
            .collect();
        if !undo.is_empty() {
            for i in undo {
                self.letters[i].shape = Shape::Plain;
            }
            self.letters.push(Letter::new('w', upper));
            return;
        }

        if let Some(&i) = run
            .iter()
            .find(|&&i| self.letters[i].base == 'a' && self.letters[i].shape == Shape::Plain)
        {
            self.letters[i].shape = Shape::Breve;
            return;
        }
        let mut applied = false;
        for &i in &run {
            let l = &mut self.letters[i];
            if matches!(l.base, 'o' | 'u') && l.shape == Shape::Plain {
                l.shape = Shape::Horn;
                applied = true;
            }
        }
        if !applied {
            self.letters.push(Letter::new('w', upper));
        }
    }

    fn key_vowel(&mut self, k: char, upper: bool) {
        self.tone_claim = false;
        let Some(last) = self.letters.last_mut() else {
            self.letters.push(Letter::new(k, upper));
            return;
        };
        if last.is_vowel() && last.base == k {
            match last.shape {
                Shape::Circumflex => {
                    last.shape = Shape::Plain;
                    self.letters.push(Letter::new(k, upper));
                }
                Shape::Plain => last.shape = Shape::Circumflex,
                Shape::Breve | Shape::Horn => self.letters.push(Letter::new(k, upper)),
            }
            return;
        }
        self.letters.push(Letter::new(k, upper));
    }

    /// `dd` strokes the leading `d`; a third `d` undoes the stroke.
    fn key_d(&mut self, upper: bool) {
        let end = self
            .letters
            .iter()
            .position(Letter::is_vowel)
            .unwrap_or(self.letters.len());
        if let Some(i) = self.letters[..end]
            .iter()
            .position(|l| l.base == 'd' && l.stroke)
        {
            self.letters[i].stroke = false;
            self.letters.push(Letter::new('d', upper));
        } else if let Some(i) = self.letters[..end].iter().position(|l| l.base == 'd') {
            self.letters[i].stroke = true;
        } else {
            self.letters.push(Letter::new('d', upper));
        }
    }

    fn is_vietnamese_syllable(&self) -> bool {
        let mut vowel_indices = self
            .letters
            .iter()
            .enumerate()
            .filter_map(|(index, letter)| letter.is_vowel().then_some(index));
        let Some(first) = vowel_indices.next() else {
            return true;
        };
        let mut last = first;
        let mut count = 1;
        for index in vowel_indices {
            if index != last + 1 {
                return false;
            }
            last = index;
            count += 1;
        }
        if count > 3 {
            return false;
        }
        let onset: String = self.letters[..first]
            .iter()
            .map(|letter| letter.base.to_ascii_lowercase())
            .collect();
        let valid_onset = matches!(
            onset.as_str(),
            "" | "b"
                | "c"
                | "ch"
                | "d"
                | "g"
                | "gh"
                | "h"
                | "k"
                | "kh"
                | "l"
                | "m"
                | "n"
                | "ng"
                | "ngh"
                | "nh"
                | "p"
                | "ph"
                | "q"
                | "r"
                | "s"
                | "t"
                | "th"
                | "tr"
                | "v"
                | "x"
        );
        let coda: String = self.letters[last + 1..]
            .iter()
            .map(|letter| letter.base.to_ascii_lowercase())
            .collect();
        valid_onset
            && matches!(
                coda.as_str(),
                "" | "c" | "ch" | "m" | "n" | "ng" | "nh" | "p" | "t"
            )
    }

    fn render(&self) -> String {
        let marked = tone_target(&self.letters).zip(self.tone);
        let mut out = String::new();
        for (i, l) in self.letters.iter().enumerate() {
            let c = if l.is_vowel() {
                let tone = marked.and_then(|(j, t)| (j == i).then_some(t));
                vowel_char(l.base, l.shape, tone)
            } else if l.base == 'd' && l.stroke {
                'đ'
            } else {
                l.base
            };
            if l.upper {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
        }
        out
    }
}

/// Renders the display text for a raw Telex keystroke sequence.
pub fn transform(raw: &str) -> String {
    transform_with(raw, InputMethod::Telex)
}

/// Renders the display text for a raw keystroke sequence in the selected input method.
pub fn transform_with(raw: &str, method: InputMethod) -> String {
    let mut word = Word::new(method);
    for c in raw.chars() {
        word.key(c);
    }
    let rendered = word.render();
    if method == InputMethod::Telex && !word.literal_escape && !word.is_vietnamese_syllable() {
        raw.to_owned()
    } else {
        rendered
    }
}

/// Non-letter keys end the current word. Digits, punctuation and whitespace are all boundaries.
pub fn is_boundary(c: char) -> bool {
    !c.is_alphabetic()
}

/// Whether `c` ends the current word for `method`. VNI treats digits `1`-`9` as word keys.
pub fn is_boundary_for(method: InputMethod, c: char) -> bool {
    match method {
        InputMethod::Telex => is_boundary(c),
        InputMethod::Vni if c.is_ascii_digit() => c == '0',
        InputMethod::Vni => is_boundary(c),
    }
}

/// Outcome of pushing one key into a word buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    pub display: String,
    /// False when the key ended the word instead of extending it.
    pub consumed: bool,
}

/// Raw keystrokes of the word being typed.
pub struct WordBuffer {
    raw: String,
    method: InputMethod,
}

impl Default for WordBuffer {
    fn default() -> Self {
        Self::new(InputMethod::Telex)
    }
}

impl WordBuffer {
    pub fn new(method: InputMethod) -> Self {
        Self {
            raw: String::new(),
            method,
        }
    }

    pub fn method(&self) -> InputMethod {
        self.method
    }

    /// Changes the input method and forgets the in-progress raw word.
    pub fn set_method(&mut self, method: InputMethod) {
        if self.method != method {
            self.method = method;
            self.raw.clear();
        }
    }

    /// Whether pushing `c` would extend the current word in the active method.
    pub fn accepts(&self, c: char) -> bool {
        match self.method {
            InputMethod::Telex => !is_boundary(c),
            InputMethod::Vni if matches!(c, '1'..='9') => {
                let mut word = Word::new(InputMethod::Vni);
                for ch in self.raw.chars() {
                    word.key(ch);
                }
                word.vni_digit_applies(c)
            }
            InputMethod::Vni => !is_boundary(c),
        }
    }

    /// Returns the display text. A boundary clears the buffer and returns an empty string.
    pub fn push(&mut self, c: char) -> String {
        self.push_key(c).display
    }

    /// Pushes one key, reporting whether it extended the word.
    pub fn push_key(&mut self, c: char) -> PushResult {
        if self.method == InputMethod::Vni && matches!(c, '1'..='9') {
            if !self.accepts(c) {
                self.raw.clear();
                return PushResult {
                    display: String::new(),
                    consumed: false,
                };
            }
        } else if is_boundary_for(self.method, c) {
            self.raw.clear();
            return PushResult {
                display: String::new(),
                consumed: false,
            };
        }
        self.raw.push(c);
        PushResult {
            display: transform_with(&self.raw, self.method),
            consumed: true,
        }
    }

    pub fn backspace(&mut self) -> String {
        self.raw.pop();
        transform_with(&self.raw, self.method)
    }

    pub fn clear(&mut self) {
        self.raw.clear();
    }
}

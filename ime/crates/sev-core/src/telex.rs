//! Telex engine. `transform` recomputes the whole raw word from its keys, so the
//! result does not depend on whether a mark key comes before or after the consonant.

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
    /// `ư` created from a standalone `w`; undo turns it back into a literal `w`.
    from_w: bool,
}

impl Letter {
    fn new(base: char, upper: bool) -> Self {
        Self {
            base,
            shape: Shape::Plain,
            stroke: false,
            upper,
            from_w: false,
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

#[derive(Default)]
struct Word {
    letters: Vec<Letter>,
    tone: Option<Tone>,
}

impl Word {
    fn key(&mut self, c: char) {
        // Unsupported Unicode letters pass through literally; only ASCII keys are Telex controls.
        if !c.is_ascii() {
            self.letters.push(Letter::new(c, false));
            return;
        }
        let upper = c.is_ascii_uppercase();
        let lower = c.to_ascii_lowercase();
        let vowel_seen = self.letters.iter().any(Letter::is_vowel);
        if let Some(t) = Tone::from_key(lower).filter(|_| vowel_seen) {
            if self.tone == Some(t) {
                // Repeating the active tone key cancels the tone and types the key literally.
                self.tone = None;
                self.letters.push(Letter::new(lower, upper));
            } else {
                // A different tone key replaces the active tone.
                self.tone = Some(t);
            }
        } else if lower == 'z' && vowel_seen {
            self.tone = None;
        } else {
            match lower {
                'w' => self.key_w(upper),
                'a' | 'e' | 'o' => self.key_vowel(lower, upper),
                'd' => self.key_d(upper),
                _ => self.letters.push(Letter::new(lower, upper)),
            }
        }
    }

    fn key_w(&mut self, upper: bool) {
        let run = vowel_run(&self.letters);
        if run.is_empty() {
            if self
                .letters
                .last()
                .is_some_and(|l| l.base == 'w' && l.from_w)
            {
                // `www` ends as a single `w`, per the design table.
                return;
            } else if self.letters.iter().any(|l| l.base == 'w') {
                self.letters.push(Letter::new('w', upper));
            } else {
                self.letters.push(Letter {
                    shape: Shape::Horn,
                    from_w: true,
                    ..Letter::new('u', upper)
                });
            }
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
            let mut literal_needed = true;
            for i in undo {
                let l = &mut self.letters[i];
                if l.from_w {
                    l.base = 'w';
                    l.shape = Shape::Plain;
                    literal_needed = false;
                } else {
                    l.shape = Shape::Plain;
                }
            }
            if literal_needed {
                self.letters.push(Letter::new('w', upper));
            }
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
        let run = vowel_run(&self.letters);
        if let Some(&i) = run
            .iter()
            .find(|&&i| self.letters[i].base == k && self.letters[i].shape == Shape::Circumflex)
        {
            self.letters[i].shape = Shape::Plain;
            self.letters.push(Letter::new(k, upper));
            return;
        }
        if let Some(&i) = run
            .iter()
            .rev()
            .find(|&&i| self.letters[i].base == k && self.letters[i].shape == Shape::Plain)
        {
            self.letters[i].shape = Shape::Circumflex;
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

/// Renders the display text for a raw keystroke sequence.
pub fn transform(raw: &str) -> String {
    let mut word = Word::default();
    for c in raw.chars() {
        word.key(c);
    }
    word.render()
}

/// Non-letter keys end the current word. Digits, punctuation and whitespace are all boundaries.
pub fn is_boundary(c: char) -> bool {
    !c.is_alphabetic()
}

/// Raw keystrokes of the word being typed.
#[derive(Default)]
pub struct WordBuffer {
    raw: String,
}

impl WordBuffer {
    /// Returns the display text. A boundary clears the buffer and returns an empty string.
    pub fn push(&mut self, c: char) -> String {
        if is_boundary(c) {
            self.raw.clear();
            return String::new();
        }
        self.raw.push(c);
        transform(&self.raw)
    }

    pub fn backspace(&mut self) -> String {
        self.raw.pop();
        transform(&self.raw)
    }

    pub fn clear(&mut self) {
        self.raw.clear();
    }
}

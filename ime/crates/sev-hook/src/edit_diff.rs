/// Keystrokes that turn text already shown in an app into the desired text: `backspaces`
/// deletions, then `insert` as UTF-16 code units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub backspaces: u16,
    pub insert: Vec<u16>,
}

/// Keeps the longest common prefix of Unicode scalars. Every remaining scalar of `shown` costs
/// one backspace; `insert` is encoded as UTF-16 for `SendInput`.
pub fn edit_diff(shown: &str, desired: &str) -> Edit {
    let prefix = shown
        .chars()
        .zip(desired.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let backspaces = shown.chars().count() - prefix;
    Edit {
        backspaces: u16::try_from(backspaces).expect("owned word length is capped"),
        insert: desired.chars().skip(prefix).flat_map(utf16).collect(),
    }
}

fn utf16(c: char) -> Vec<u16> {
    let mut units = [0u16; 2];
    let len = c.encode_utf16(&mut units).len();
    units[..len].to_vec()
}

#[cfg(test)]
mod tests {
    use super::{Edit, edit_diff};

    #[test]
    fn table_of_literal_edits() {
        let cases: &[(&str, &str, u16, &[u16])] = &[
            ("", "", 0, &[]),
            ("tiếng", "tiếng", 0, &[]),
            ("", "a", 0, &[0x0061]),
            ("ab", "abc", 0, &[0x0063]),
            ("tiê", "tiế", 1, &[0x1EBF]),
            ("â", "aa", 1, &[0x0061, 0x0061]),
            ("abc", "ab", 1, &[]),
            ("ab", "", 2, &[]),
            ("e\u{301}", "é", 2, &[0x00E9]),
            ("", "𝔸", 0, &[0xD835, 0xDD38]),
            ("𝔸x", "𝔸y", 1, &[0x0079]),
        ];
        for &(shown, desired, backspaces, insert) in cases {
            assert_eq!(
                edit_diff(shown, desired),
                Edit {
                    backspaces,
                    insert: insert.to_vec()
                },
                "{shown:?} -> {desired:?}"
            );
        }
    }
}

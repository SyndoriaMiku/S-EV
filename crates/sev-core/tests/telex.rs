use sev_core::{InputMethod, WordBuffer, is_boundary, transform, transform_with};

fn check(cases: &[(&str, &str)]) {
    let fails: Vec<String> = cases
        .iter()
        .filter_map(|(raw, want)| {
            let got = transform(raw);
            (got != *want).then(|| format!("{raw:?}: want {want:?}, got {got:?}"))
        })
        .collect();
    assert!(fails.is_empty(), "mismatches:\n{}", fails.join("\n"));
}

#[test]
fn spec_examples() {
    check(&[
        ("thuonwgf", "thường"),
        ("thuowngf", "thường"),
        ("thuongwf", "thường"),
        ("tieengs", "tiếng"),
        ("vieetj", "việt"),
        ("ddaauf", "đầu"),
        ("hoaf", "hòa"),
        ("thuys", "thúy"),
        ("khoer", "khỏe"),
        ("chowf", "chờ"),
        ("aaa", "aa"),
        ("dd", "đ"),
        ("w", "w"),
        ("Thuowngf", "Thường"),
    ]);
}

#[test]
fn flexible_order_placement() {
    check(&[
        ("dangd", "đang"),
        ("nguoiwf", "người"),
        ("duowcj", "dược"),
        ("tuw", "tư"),
    ]);
}

#[test]
fn simple_telex_keeps_standalone_w_literal() {
    check(&[
        ("w", "w"),
        ("ww", "ww"),
        ("www", "www"),
        ("tw", "tw"),
        ("wa", "wa"),
        ("aw", "ă"),
        ("ow", "ơ"),
        ("uw", "ư"),
        ("uow", "ươ"),
        ("new", "new"),
    ]);
}

#[test]
fn legacy_tone_placement() {
    check(&[
        ("hoais", "hoái"),
        ("gias", "giá"),
        ("gis", "gí"),
        ("quys", "quý"),
        ("tuyeenj", "tuyện"),
        ("tuyeetj", "tuyệt"),
    ]);
}

#[test]
fn shape_keys() {
    check(&[
        ("aa", "â"),
        ("ee", "ê"),
        ("oo", "ô"),
        ("aw", "ă"),
        ("ow", "ơ"),
        ("uw", "ư"),
        ("quaw", "quă"),
    ]);
}

#[test]
fn repeated_keys_reverse() {
    check(&[
        ("aaa", "aa"),
        ("eee", "ee"),
        ("ooo", "oo"),
        ("ddd", "dd"),
        ("www", "www"),
    ]);
}

#[test]
fn tone_keys_and_z() {
    check(&[
        ("as", "á"),
        ("asf", "à"),
        ("ass", "as"),
        ("asff", "af"),
        ("asfs", "á"),
        ("asz", "a"),
        ("az", "az"),
        ("aszz", "az"),
        ("zz", "zz"),
        ("z", "z"),
        ("s", "s"),
    ]);
}

#[test]
fn z_clears_tone_can_be_disabled() {
    let mut enabled = WordBuffer::default();
    for c in "as".chars() {
        enabled.push(c);
    }
    assert_eq!(enabled.push('z'), "a");

    let mut disabled = WordBuffer::new(InputMethod::Telex);
    disabled.set_z_clears_tone(false);
    for c in "as".chars() {
        disabled.push(c);
    }
    assert_eq!(disabled.push('z'), "áz");
}

#[test]
fn flexible_modifier_order_is_preserved() {
    check(&[
        ("tienge", "tiêng"),
        ("tieesng", "tiếng"),
        ("tieengsz", "tiêng"),
        ("hofez", "hoe"),
    ]);
}

#[test]
fn backspace_does_not_collapse_displayed_length() {
    let mut wb = WordBuffer::default();
    let mut shown = String::new();
    for c in "Deepseek".chars() {
        shown = wb.push(c);
    }
    for _ in 0..8 {
        let before = shown.chars().count();
        shown = wb.backspace();
        let after = shown.chars().count();
        assert!(
            before.abs_diff(after) <= 1,
            "Backspace changed {before} displayed chars to {after} ({shown:?})"
        );
    }
}

#[test]
fn repeated_tone_key_cancels_tone_and_types_the_key() {
    check(&[
        ("ses", "sé"),
        ("sess", "ses"),
        ("sessi", "sesi"),
        ("session", "sesion"),
        ("ASS", "AS"),
    ]);
}

#[test]
fn closed_syllables_put_the_tone_on_the_last_vowel() {
    check(&[
        ("ddoanj", "đoạn"),
        ("toans", "toán"),
        ("toanf", "toàn"),
        ("toanr", "toản"),
        ("toanx", "toãn"),
        ("hoangf", "hoàng"),
        ("hoangx", "hoãng"),
        ("hoangr", "hoảng"),
        ("hoangj", "hoạng"),
        ("loangx", "loãng"),
        ("hoachj", "hoạch"),
        ("huynhf", "huỳnh"),
        ("quynhf", "quỳnh"),
        ("thoaij", "thoại"),
        ("hoas", "hóa"),
        ("thuyr", "thủy"),
        ("giauf", "giàu"),
        ("quans", "quán"),
    ]);
}

#[test]
fn uppercase_is_kept_per_key() {
    check(&[
        ("THUOWNGF", "THƯỜNG"),
        ("DDAAUF", "ĐẦU"),
        ("Aa", "Â"),
        ("GIAS", "GIÁ"),
    ]);
}

#[test]
fn word_buffer_returns_display_and_reflects_backspace() {
    let mut wb = WordBuffer::default();
    for c in "thuo".chars() {
        wb.push(c);
    }
    assert_eq!(wb.push('w'), "thươ");
    for c in "ngf".chars() {
        wb.push(c);
    }
    assert_eq!(wb.backspace(), "thương");
    assert_eq!(wb.backspace(), "thươn");
    wb.clear();
    assert_eq!(wb.push('a'), "a");
}

#[test]
fn fourth_repeat_starts_new_sequence() {
    check(&[("aaaa", "aâ"), ("eeee", "eê"), ("oooo", "oô")]);
}

#[test]
fn non_ascii_letters_are_literal_and_kept_in_word() {
    check(&[("ư", "ư"), ("Ư", "Ư"), ("bưa", "bưa"), ("đà", "đà")]);

    for c in ['ư', 'Ư', 'đ', 'é', 'Ế', 'ữ', 'ß', 'ñ'] {
        assert!(!is_boundary(c), "{c:?} is a letter, not a boundary");
        let mut wb = WordBuffer::default();
        assert_eq!(wb.push(c), c.to_string(), "{c:?} must not be dropped");
    }

    let mut wb = WordBuffer::default();
    wb.push('b');
    assert_eq!(
        wb.push('ư'),
        "bư",
        "non-ASCII letter must stay in the active word"
    );
    assert_eq!(wb.push('a'), "bưa");
}

#[test]
fn non_letter_keys_are_boundaries() {
    for c in ['“', '”', '…', '\u{00A0}', '–'] {
        assert!(is_boundary(c), "{c:?} should be a boundary");
    }
}

#[test]
fn boundary_keys_never_enter_raw() {
    for c in [' ', '\t', '\r', '\n', '.', ',', '!', '?', '1', '-'] {
        assert!(is_boundary(c), "{c:?} should be a boundary");
        let mut wb = WordBuffer::default();
        wb.push('b');
        wb.push('a');
        assert_eq!(wb.push(c), "", "boundary {c:?} must end the word");
        // If the boundary had entered raw, the next letter would not start a fresh word.
        assert_eq!(wb.push('a'), "a", "boundary {c:?} must not stay in raw");
    }
    for c in ['a', 'Z', 'w'] {
        assert!(!is_boundary(c), "{c:?} is a letter, not a boundary");
    }
}

fn check_vni(cases: &[(&str, &str)]) {
    let fails: Vec<String> = cases
        .iter()
        .filter_map(|(raw, want)| {
            let got = transform_with(raw, InputMethod::Vni);
            (got != *want).then(|| format!("{raw:?}: want {want:?}, got {got:?}"))
        })
        .collect();
    assert!(fails.is_empty(), "mismatches:\n{}", fails.join("\n"));
}

#[test]
fn vni_tones_shapes_and_flexible_order() {
    check_vni(&[
        ("a1", "á"),
        ("a2", "à"),
        ("a3", "ả"),
        ("a4", "ã"),
        ("a5", "ạ"),
        ("a6", "â"),
        ("e6", "ê"),
        ("o6", "ô"),
        ("o7", "ơ"),
        ("u7", "ư"),
        ("a8", "ă"),
        ("d9", "đ"),
        ("a61", "ấ"),
        ("a16", "ấ"),
        ("tie6ng1", "tiếng"),
        ("tie61ng", "tiếng"),
        ("thu7o7ng2", "thường"),
        ("thuong72", "thường"),
        ("d9i", "đi"),
        ("di9", "đi"),
        ("hoa2", "hòa"),
        ("thuy1", "thúy"),
        ("khoe3", "khỏe"),
        ("d9oan5", "đoạn"),
        ("toan1", "toán"),
        ("huynh2", "huỳnh"),
        ("o71", "ớ"),
        ("o17", "ớ"),
        ("a81", "ắ"),
        ("a18", "ắ"),
        ("u7o7", "ươ"),
        ("uo7", "uơ"),
        ("u7o", "ưo"),
        ("D9", "Đ"),
        ("A61", "Ấ"),
        ("O71", "Ớ"),
        ("A81", "Ắ"),
        ("tie6ng1", "tiếng"),
        ("TIE61NG", "TIẾNG"),
    ]);
}

#[test]
fn vni_repeated_keys_cancel_and_replace() {
    check_vni(&[
        ("a11", "a1"),
        ("a12", "à"),
        ("a66", "a6"),
        ("o77", "o7"),
        ("u77", "u7"),
        ("a88", "a8"),
        ("d99", "d9"),
        ("a55", "a5"),
    ]);
}

#[test]
fn vni_invalid_digits_end_the_word_and_type_literally() {
    check_vni(&[
        ("a1b", "a1b"),
        ("a5b", "a5b"),
        ("2026", "2026"),
        ("v1", "v1"),
        ("a51", "á"),
        ("a10", "a10"),
    ]);
    let mut wb = WordBuffer::new(InputMethod::Vni);
    for c in "a1".chars() {
        wb.push(c);
    }
    assert_eq!(wb.push('b'), "a1b");
    let mut wb = WordBuffer::new(InputMethod::Vni);
    for c in "a5".chars() {
        wb.push(c);
    }
    let result = wb.push_key('1');
    assert_eq!(result.display, "á");
    assert!(result.consumed);
    assert_eq!(wb.push('0'), "");
    assert_eq!(wb.push('x'), "x");
}

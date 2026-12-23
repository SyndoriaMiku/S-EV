use sev_core::{WordBuffer, is_boundary, transform};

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
        ("w", "ư"),
        ("Thuowngf", "Thường"),
    ]);
}

#[test]
fn flexible_order_placement() {
    check(&[
        ("dangd", "đang"),
        ("nguoiwf", "người"),
        ("duowcj", "dược"),
        ("tw", "tư"),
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
        ("www", "w"),
    ]);
}

#[test]
fn tone_keys_and_z() {
    check(&[
        ("as", "á"),
        ("asf", "à"),
        ("ass", "á"),
        ("asff", "à"),
        ("asfs", "á"),
        ("asz", "a"),
        ("az", "a"),
        ("z", "z"),
        ("s", "s"),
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

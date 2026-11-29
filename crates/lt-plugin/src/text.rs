//! Text a plug-in controls (its name, summary, labels, error messages) before the host
//! shows it: one line, no control or bidirectional-override characters, capped. The
//! app shows it only quoted inside its own sentences ("“Film Border” says: …"), never
//! as a prompt or a sheet title.

/// Caps, in characters.
pub const NAME_MAX: usize = 40;
pub const LABEL_MAX: usize = 40;
pub const SUMMARY_MAX: usize = 200;
pub const MESSAGE_MAX: usize = 300;

/// Bidi controls and invisible characters that can reorder or hide text, or split a
/// word without showing (soft hyphens, joiners, fillers, variation selectors, tags:
/// Unicode's default-ignorable code points).
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FFF0}'..='\u{FFF8}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E0FFF}')
}

/// `s` as one clean line of at most `max` characters (an ellipsis marks a cut).
#[must_use]
pub fn clean(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !hidden(*c))
        .collect();
    let one = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let mut cut: String = one.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

/// A message that may quote a plug-in (its own error text, a load problem naming a
/// manifest value) as the app shows it: one clean line of at most [`MESSAGE_MAX`].
#[must_use]
pub fn message(s: &str) -> String {
    clean(s, MESSAGE_MAX)
}

/// Names only Luxtable's own plug-ins may use (they would pass for the app).
#[must_use]
pub fn reserved_name(name: &str) -> bool {
    let n = name.to_lowercase();
    [
        "luxtable",
        "built-in",
        "builtin",
        "apple",
        "macos",
        "system",
        // The app's former name: a plug-in can't pass for part of it either.
        "darkslide",
    ]
    .iter()
    .any(|r| n.contains(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_and_caps() {
        assert_eq!(clean("  Film\nBorder\t ", 40), "Film Border");
        assert_eq!(clean("a\u{202E}gnp.exe", 40), "agnp.exe");
        assert_eq!(clean("abcdef", 4), "abc…");
        assert_eq!(clean("\u{200B}", 4), "");
    }

    /// Invisible characters don't get a reserved name past the check, and a message is
    /// one capped line.
    #[test]
    fn invisible_characters_go_and_messages_are_capped() {
        for c in [
            '\u{00AD}',
            '\u{034F}',
            '\u{180E}',
            '\u{2064}',
            '\u{3164}',
            '\u{FE0F}',
            '\u{E0061}',
        ] {
            let name = clean(&format!("Lux{c}table"), NAME_MAX);
            assert_eq!(name, "Luxtable", "{:04X}", c as u32);
            assert!(reserved_name(&name));
        }
        let m = message(&format!("line one\nline\u{202E} two {}", "x".repeat(400)));
        assert!(m.starts_with("line one line two xxx"), "{m}");
        assert_eq!(m.chars().count(), MESSAGE_MAX);
        assert!(m.ends_with('…'));
    }

    #[test]
    fn reserved_names() {
        assert!(reserved_name("Luxtable Helper"));
        assert!(reserved_name("Darkslide Looks"));
        assert!(reserved_name("BUILT-IN looks"));
        assert!(!reserved_name("Film Border"));
    }
}

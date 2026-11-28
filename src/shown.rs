//! Showing text from outside csvdt on a terminal: fields, file names and TZ.

use std::borrow::Cow;

/// TEXT as a message quotes it: a file name, a directory or a TZ value, any
/// of which may come from somewhere untrusted. Escaped as [`escaped`] says,
/// with a backslash left single, so a Windows path reads as it is written.
pub(crate) fn shown(text: &str) -> Cow<'_, str> {
    escaped(text, false)
}

/// PATH as [`shown`] gives text. A name that is not UTF-8 has each byte that
/// is not shown as U+FFFD, as std displays a path.
pub(crate) fn shown_path(path: &std::path::Path) -> String {
    shown(&path.to_string_lossy()).into_owned()
}

/// TEXT on one line, with nothing a terminal would act on.
///
/// A newline, a carriage return or a tab is shown as the two characters,
/// so a field or a name stays on its line and in its column. Every other
/// control character, and the marks that reorder text drawn right to left,
/// is shown by its code point, as \u{1b}. Written as it stands, an escape
/// sequence would be run by the terminal: text can recolour the screen,
/// retitle the window, or, with a bidi override, show itself in an order
/// other than the one it holds.
///
/// Where DOUBLE_BACKSLASHES is set a backslash is shown as two, so that a
/// backslash the text holds cannot be read as the start of an escape.
/// Text with nothing to escape is handed back as it is.
pub(crate) fn escaped(text: &str, double_backslashes: bool) -> Cow<'_, str> {
    let plain = |character: char| {
        !(character.is_control() || is_bidi_control(character) || (double_backslashes && character == '\\'))
    };
    if text.chars().all(plain) {
        return Cow::Borrowed(text);
    }
    let mut shown = String::with_capacity(text.len() + 8);
    for character in text.chars() {
        match character {
            '\\' if double_backslashes => shown.push_str("\\\\"),
            '\t' => shown.push_str("\\t"),
            '\r' => shown.push_str("\\r"),
            '\n' => shown.push_str("\\n"),
            _ if !plain(character) => shown.push_str(&format!("\\u{{{:x}}}", u32::from(character))),
            _ => shown.push(character),
        }
    }
    Cow::Owned(shown)
}

/// Whether a character is one of Unicode's bidirectional formatting
/// characters: the embeddings and overrides, the isolates, and the three
/// marks. None of them draws anything; they change the order the characters
/// around them are drawn in.
pub(crate) fn is_bidi_control(character: char) -> bool {
    matches!(character, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

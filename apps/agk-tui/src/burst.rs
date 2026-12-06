//! Turns typed bursts back into the paste they were.
//!
//! Some terminals deliver a paste or a file drop as ordinary keystrokes
//! instead of a bracketed paste: macOS Terminal types a dropped file's path,
//! and terminals without bracketed paste type every pasted line. Forwarded
//! key by key, a provider sees typing, not a paste: Claude Code never turns a
//! dropped image path into an image, each pasted newline presses Enter and
//! sends a half-written prompt, and a pasted Tab switches AGK sessions.
//!
//! A person cannot type several keys within one input drain (a few
//! milliseconds), so a run of text keys that arrived together is forwarded as
//! one paste. The provider then receives exactly what a directly attached
//! terminal would have given it.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Fewest text keys in one drain that count as a paste rather than typing.
const MIN_BURST_KEYS: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TextKey {
    Char(char),
    Enter,
    Tab,
}

fn text_key(event: &Event) -> Option<TextKey> {
    let Event::Key(KeyEvent {
        code,
        modifiers,
        kind,
        ..
    }) = event
    else {
        return None;
    };
    if !matches!(kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    let plain = modifiers.difference(KeyModifiers::SHIFT).is_empty();
    match code {
        KeyCode::Char(character) if plain => Some(TextKey::Char(*character)),
        KeyCode::Enter if modifiers.is_empty() => Some(TextKey::Enter),
        KeyCode::Tab if modifiers.is_empty() => Some(TextKey::Tab),
        _ => None,
    }
}

/// Replaces each burst of text keys with one `Event::Paste`.
///
/// Every other event keeps its place and order. A burst must hold at least
/// one visible character, so a held Enter key is never turned into text.
/// Trailing Enter presses after a single-line burst stay real Enter presses:
/// that is lagged typing of "answer⏎", and the provider should receive the
/// submit.
///
/// Only the start of a drain is coalesced. A Tab that does not continue a
/// burst, or any other non-text event (a chord, a mouse click), may change
/// AGK's focus or mode, so it and everything after it are forwarded
/// unchanged: the keys that follow reach whichever handler the event leaves
/// in charge instead of being folded into a paste for the provider.
pub fn coalesce(events: Vec<Event>) -> Vec<Event> {
    let mut output = Vec::with_capacity(events.len());
    let mut run: Vec<(Event, TextKey)> = Vec::new();
    let mut events = events.into_iter();
    for event in events.by_ref() {
        if matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Release) {
            // Releases carry no text and never reach a provider, so they
            // must not split a burst (kitty keyboard protocol reports them).
            output.push(event);
            continue;
        }
        match text_key(&event) {
            Some(TextKey::Tab) if run.is_empty() => {
                output.push(event);
                break;
            }
            Some(key) => run.push((event, key)),
            None => {
                flush(&mut run, &mut output);
                output.push(event);
                break;
            }
        }
    }
    flush(&mut run, &mut output);
    output.extend(events);
    output
}

fn flush(run: &mut Vec<(Event, TextKey)>, output: &mut Vec<Event>) {
    let keys: Vec<TextKey> = run.iter().map(|(_, key)| *key).collect();
    let visible = keys
        .iter()
        .any(|key| matches!(key, TextKey::Char(character) if !character.is_whitespace()));
    if keys.len() < MIN_BURST_KEYS || !visible {
        output.extend(run.drain(..).map(|(event, _)| event));
        return;
    }
    let trailing_enters = keys
        .iter()
        .rev()
        .take_while(|key| **key == TextKey::Enter)
        .count();
    let body = &keys[..keys.len() - trailing_enters];
    let multi_line = body.contains(&TextKey::Enter);
    let pasted = if multi_line { &keys[..] } else { body };
    let text: String = pasted
        .iter()
        .map(|key| match key {
            TextKey::Char(character) => *character,
            TextKey::Enter => '\n',
            TextKey::Tab => '\t',
        })
        .collect();
    let pasted_keys = pasted.len();
    output.push(Event::Paste(text));
    output.extend(run.drain(..).skip(pasted_keys).map(|(event, _)| event));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(text: &str) -> Vec<Event> {
        text.chars()
            .map(|character| match character {
                '\n' => key(KeyCode::Enter),
                '\t' => key(KeyCode::Tab),
                other => key(KeyCode::Char(other)),
            })
            .collect()
    }

    #[test]
    fn a_dropped_file_path_becomes_one_paste() {
        let path = "/Users/me/Pictures/drop\\ test.png ";
        assert_eq!(coalesce(typed(path)), [Event::Paste(path.into())]);
    }

    #[test]
    fn a_multi_line_paste_keeps_its_newlines_and_tabs_inside_the_paste() {
        let text = "fn main() {\n\tprintln!(\"hi\");\n}\n";
        assert_eq!(coalesce(typed(text)), [Event::Paste(text.into())]);
    }

    #[test]
    fn single_keys_and_short_typing_are_forwarded_unchanged() {
        assert_eq!(coalesce(typed("ab")), typed("ab"));
        assert_eq!(coalesce(typed("y")), typed("y"));
    }

    #[test]
    fn a_held_enter_or_space_stays_keys() {
        assert_eq!(coalesce(typed("\n\n\n\n")), typed("\n\n\n\n"));
        assert_eq!(coalesce(typed("    ")), typed("    "));
    }

    #[test]
    fn lagged_single_line_typing_still_submits() {
        let mut expected = vec![Event::Paste("yes".into())];
        expected.extend(typed("\n"));
        assert_eq!(coalesce(typed("yes\n")), expected);
    }

    #[test]
    fn keys_after_a_session_switching_tab_reach_the_new_focus_unchanged() {
        // Tab in the Sessions list enters the pane, so the keys after it
        // change destination: they must stay single keys, never a paste
        // that started in the list.
        assert_eq!(coalesce(typed("\tjjj")), typed("\tjjj"));
    }

    #[test]
    fn a_tab_inside_a_burst_is_pasted_text() {
        assert_eq!(coalesce(typed("a\tb\nc")), [Event::Paste("a\tb\nc".into())]);
    }

    #[test]
    fn events_after_a_chord_are_forwarded_unchanged() {
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let mut events = typed("abc");
        events.push(ctrl_c.clone());
        events.extend(typed("defg"));
        let mut expected = vec![Event::Paste("abc".into()), ctrl_c];
        expected.extend(typed("defg"));
        assert_eq!(coalesce(events), expected);
    }

    #[test]
    fn shifted_characters_are_text() {
        let events: Vec<Event> = "ABC"
            .chars()
            .map(|c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)))
            .collect();
        assert_eq!(coalesce(events), [Event::Paste("ABC".into())]);
    }

    #[test]
    fn key_releases_are_not_text_and_do_not_split_a_burst() {
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        let only = vec![release.clone(), release.clone(), release.clone()];
        assert_eq!(coalesce(only.clone()), only);

        let mut events = Vec::new();
        for event in typed("abc") {
            events.push(event);
            events.push(release.clone());
        }
        let mut expected = vec![release.clone(), release.clone(), release];
        expected.push(Event::Paste("abc".into()));
        assert_eq!(coalesce(events), expected);
    }
}

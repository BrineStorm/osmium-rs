//! The few regular expressions the original uses in its tests.

/// Searches `text` for a pattern made of characters, `.`, `.*` and anchors
/// at the ends. As in CMake the anchors mean the ends of the whole text, and
/// `.` matches a line feed.
pub fn is_match(pattern: &str, text: &[u8]) -> bool {
    let (start, pattern) = match pattern.strip_prefix('^') {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    let (end, pattern) = match pattern.strip_suffix('$') {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    let unknown = |c: char| "[]()+?|\\^$".contains(c);
    assert!(!pattern.contains(unknown), "unsupported pattern {pattern}");
    let mut pieces: Vec<&[u8]> = pattern.split(".*").map(str::as_bytes).collect();
    assert!(
        pieces.iter().all(|piece| !piece.contains(&b'*')),
        "unsupported pattern {pattern}"
    );

    let mut rest = text;
    let last = if end { pieces.pop() } else { None };
    let mut anchored = start;
    for piece in &pieces {
        let limit = if anchored { 0 } else { rest.len() };
        let Some(at) = (0..=limit).find(|&at| starts_with(&rest[at..], piece)) else {
            return false;
        };
        rest = &rest[at + piece.len()..];
        anchored = false;
    }
    match last {
        None => true,
        Some(piece) if anchored => rest.len() == piece.len() && starts_with(rest, piece),
        Some(piece) => {
            rest.len() >= piece.len() && starts_with(&rest[rest.len() - piece.len()..], piece)
        }
    }
}

fn starts_with(text: &[u8], piece: &[u8]) -> bool {
    text.len() >= piece.len() && piece.iter().zip(text).all(|(&p, &t)| p == b'.' || p == t)
}

#[test]
fn patterns_match_like_in_cmake() {
    assert!(is_match("^$", b""));
    assert!(!is_match("^$", b"\n"));
    assert!(is_match("^yes\n$", b"yes\n"));
    assert!(!is_match("^yes\n$", b"yes\nyes\n"));
    assert!(is_match("^Usage: .*COMMANDS:", b"Usage: x\n\nCOMMANDS:\n"));
    assert!(!is_match("^Usage: .*COMMANDS:", b"\nUsage: COMMANDS:"));
    assert!(is_match("same version.", b"with same version.\n"));
    assert!(!is_match("same version.", b"same version"));
    assert!(is_match("a.*b$", b"ab ab"));
    assert!(!is_match("ab.*b$", b"ab"));
}

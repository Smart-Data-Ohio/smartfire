//! A linear check for tags with very many attributes, made before parsing: the tokenizer compares
//! each attribute's name with all the earlier ones in its tag before anyone sees the tag.

/// Where a scan of one tag stands: the tokenizer states of the HTML specification that decide
/// where an attribute begins.
#[derive(Clone, Copy, PartialEq)]
enum State {
    TagName,
    BeforeName,
    Name,
    AfterName,
    BeforeValue,
    DoubleQuoted,
    SingleQuoted,
    Unquoted,
}

/// Whether some tag in `html` has more than `limit` attributes, counting repeated names.
///
/// Every `<` that could open a tag is followed as if it did, because only the tokenizer knows
/// whether one is inside a comment, a script or a quoted value. Tags being followed that reach the
/// same state carry on together with the higher count, so a byte costs at most one step per state.
/// The answer can only be wrong the safe way: text that looks like such a tag.
pub(super) fn exceeds(html: &str, limit: usize) -> bool {
    let bytes = html.as_bytes();
    let mut open: Vec<(State, usize)> = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        let byte = bytes[position];
        let before = &bytes[..position];
        let opens_tag =
            byte.is_ascii_alphabetic() && (before.ends_with(b"<") || before.ends_with(b"</"));
        let mut next = Vec::with_capacity(open.len() + 1);
        for &(state, count) in &open {
            if let Some((state, starts_attribute)) = step(state, byte) {
                let count = count + usize::from(starts_attribute);
                if count > limit {
                    return true;
                }
                merge(&mut next, state, count);
            }
        }
        if opens_tag {
            merge(&mut next, State::TagName, 0);
        }
        open = next;
        position += 1;
        // The bytes after an ordinary one leave every state as it is, up to the next delimiter
        if !is_delimiter(byte) {
            position += bytes[position..]
                .iter()
                .position(|&byte| is_delimiter(byte))
                .unwrap_or(bytes.len() - position);
        }
    }
    false
}

/// Keeps the highest count of each state, so there are never more entries than states.
fn merge(open: &mut Vec<(State, usize)>, state: State, count: usize) {
    match open.iter_mut().find(|(other, _)| *other == state) {
        Some((_, highest)) => *highest = count.max(*highest),
        None => open.push((state, count)),
    }
}

/// Whether a byte can move a tag to another state wherever it stands.
fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'"' | b'\'' | b'/' | b'<' | b'=' | b'>'
    )
}

/// The state after `byte` and whether an attribute starts there, or `None` once the tag ends.
fn step(state: State, byte: u8) -> Option<(State, bool)> {
    let space = matches!(byte, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ');
    let next = match (state, byte) {
        (State::DoubleQuoted, b'"') | (State::SingleQuoted, b'\'') => State::BeforeName,
        (State::DoubleQuoted | State::SingleQuoted, _) => state,
        (_, b'>') => return None,
        (State::BeforeValue, _) if space => State::BeforeValue,
        (State::BeforeValue, b'"') => State::DoubleQuoted,
        (State::BeforeValue, b'\'') => State::SingleQuoted,
        (State::BeforeValue, _) => State::Unquoted,
        (State::Name, _) if space => State::AfterName,
        (State::AfterName, _) if space => State::AfterName,
        (_, _) if space => State::BeforeName,
        (State::Unquoted, _) => State::Unquoted,
        (_, b'/') => State::BeforeName,
        (State::Name | State::AfterName, b'=') => State::BeforeValue,
        (State::BeforeName | State::AfterName, _) => return Some((State::Name, true)),
        (State::TagName | State::Name, _) => state,
    };
    Some((next, false))
}

#[cfg(test)]
mod tests {
    use super::exceeds;

    #[track_caller]
    fn assert_attributes(html: &str, count: usize) {
        assert!(!exceeds(html, count), "more than {count} in {html:?}");
        assert!(
            count == 0 || exceeds(html, count - 1),
            "under {count} in {html:?}"
        );
    }

    #[test]
    fn counts_the_attributes_of_the_longest_tag() {
        assert_attributes("a < b, c > d", 0);
        assert_attributes("<p><br/></p>", 0);
        assert_attributes("<a b c=d e = f/g h='i j' k=\"l m\"n o/p>q r s", 8);
        assert_attributes("<a b=\"> c d\" e><i f>", 2);
        assert_attributes("<a =\"b c d>", 3);
        assert_attributes("</a b c>", 2);
        assert_attributes("<a b c", 2);
    }

    #[test]
    fn follows_a_tag_that_begins_after_an_unfinished_one() {
        assert_attributes("<!-- <a b=\" --><i c d e f>", 4);
        assert_attributes("<script>'<a b=\"'</script><i c d e f>", 4);
    }
}

//! Users::PresencesController: a read-only, batched workspace presence/status poll.
use serde_json::Value;

/// Integer(value, exception: false), including Ruby's base autodetection. Some(None) is a
/// valid integer outside SQLite's signed-64-bit key range; None is invalid input.
pub fn integer_id(value: &Value) -> Option<Option<i64>> {
    if let Value::Number(n) = value {
        if let Some(n) = n.as_i64() {
            return Some(Some(n));
        }
        if n.as_u64().is_some() {
            return Some(None);
        }
        let n = n.as_f64()?.trunc();
        return Some((n >= i64::MIN as f64 && n < -(i64::MIN as f64)).then_some(n as i64));
    }
    let text = value
        .as_str()?
        .trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (negative, digits) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (radix, digits) = if digits.len() > 1 && digits.starts_with('0') {
        match digits.as_bytes()[1] {
            b'x' | b'X' => (16, &digits[2..]),
            b'b' | b'B' => (2, &digits[2..]),
            b'o' | b'O' => (8, &digits[2..]),
            b'd' | b'D' => (10, &digits[2..]),
            _ => (8, digits),
        }
    } else {
        (10, digits)
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits
            .chars()
            .all(|c| c == '_' || c.is_ascii() && c.is_digit(radix))
    {
        return None;
    }
    let digits = digits.replace('_', "");
    Some(
        i128::from_str_radix(&digits, radix)
            .ok()
            .and_then(|n| i64::try_from(if negative { -n } else { n }).ok()),
    )
}

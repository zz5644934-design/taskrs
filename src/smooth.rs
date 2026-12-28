//! In-between values shown right after new data arrives.

use std::borrow::Cow;

pub fn mix(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// Blends two 0xAARRGGBB colours. A transparent end borrows the other's hue.
pub fn color(from: u32, to: u32, t: f32) -> u32 {
    let (from, to) = match (from >> 24, to >> 24) {
        (0, _) => (to & 0x00FF_FFFF, to),
        (_, 0) => (from, from & 0x00FF_FFFF),
        _ => (from, to),
    };
    [24, 16, 8, 0].iter().fold(0, |result, &shift| {
        let channel = |c: u32| (c >> shift & 0xFF) as f32;
        result | (mix(channel(from), channel(to), t).round() as u32) << shift
    })
}

/// Decimal and thousands separators.
type Separators = (char, char);

/// Splits a text into the parts around its numbers and the numbers themselves.
fn split(text: &str, separators: Separators) -> (Vec<&str>, Vec<&str>) {
    let (mut words, mut numbers) = (Vec::new(), Vec::new());
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        let mut end = start;
        let mut chars = rest[start..].char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            // A separator counts only between digits.
            let inner = (c == separators.0 || c == separators.1) && chars.peek().is_some_and(|n| n.1.is_ascii_digit());
            if !c.is_ascii_digit() && !inner {
                break;
            }
            end = start + at + c.len_utf8();
        }
        words.push(&rest[..start]);
        numbers.push(&rest[start..end]);
        rest = &rest[end..];
    }
    words.push(rest);
    (words, numbers)
}

fn value(number: &str, separators: Separators) -> f64 {
    number.replace(separators.1, "").replace(separators.0, ".").parse().unwrap_or(0.0)
}

/// `value` written the way `like` is.
fn written(value: f64, like: &str, separators: Separators) -> String {
    let decimals = like.split_once(separators.0).map_or(0, |p| p.1.len());
    let plain = format!("{value:.decimals$}");
    let (whole, fraction) = plain.split_once('.').unwrap_or((&plain, ""));
    let mut out = String::new();
    // Fixed width numbers such as "05".
    if decimals == 0 && like.len() > 1 && like.starts_with('0') {
        out.extend(std::iter::repeat_n('0', like.len().saturating_sub(whole.len())));
    }
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && like.contains(separators.1) && (whole.len() - i) % 3 == 0 {
            out.push(separators.1);
        }
        out.push(c);
    }
    if decimals > 0 {
        out.push(separators.0);
        out.push_str(fraction);
    }
    out
}

/// The text `t` of the way from `from` to `to`. Texts that differ in more than
/// their numbers, and clock times, switch at once.
pub fn text<'a>(from: &str, to: &'a str, t: f32) -> Cow<'a, str> {
    between(from, to, t, crate::lang::separators())
}

fn between<'a>(from: &str, to: &'a str, t: f32, separators: Separators) -> Cow<'a, str> {
    if t >= 1.0 || from == to {
        return Cow::Borrowed(to);
    }
    let (old_words, old) = split(from, separators);
    let (words, new) = split(to, separators);
    if old_words != words || words.iter().skip(1).any(|w| *w == ":") {
        return Cow::Borrowed(to);
    }
    let mut out = words[0].to_string();
    for ((a, b), word) in old.iter().zip(&new).zip(&words[1..]) {
        if a == b {
            out.push_str(b);
        } else {
            let (a, z) = (value(a, separators), value(b, separators));
            out.push_str(&written(a + (z - a) * t as f64, b, separators));
        }
        out.push_str(word);
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text<'a>(from: &str, to: &'a str, t: f32) -> Cow<'a, str> {
        between(from, to, t, (',', '\u{a0}'))
    }

    #[test]
    fn english_separators() {
        assert_eq!(between("1,000.0 MB", "2,000.0 MB", 0.5, ('.', ',')), "1,500.0 MB");
    }

    #[test]
    fn numbers_move_and_units_stay() {
        assert_eq!(text("1\u{a0}000,0 МБ", "2\u{a0}000,0 МБ", 0.5), "1\u{a0}500,0 МБ");
        assert_eq!(text("0%", "4,0%", 0.5), "2,0%");
        assert_eq!(text("02", "06", 0.5), "04");
        assert_eq!(text("9,0/12,0 ГБ (75%)", "10,0/12,0 ГБ (83%)", 0.5), "9,5/12,0 ГБ (79%)");
        assert_eq!(text("900 КБ/с", "1,0 МБ/с", 0.5), "1,0 МБ/с");
        assert_eq!(text("0:00:59", "0:01:00", 0.5), "0:01:00");
        assert_eq!(text("5 из 6", "6 из 6", 1.0), "6 из 6");
    }
}

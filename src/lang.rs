//! Interface language and number format, both taken from Windows. Texts are
//! written in English in the code, each file in `lang/` translates them into one
//! more language.

use std::collections::HashMap;
use std::sync::OnceLock;

use windows::Win32::Globalization::*;
use windows::core::{PCWSTR, PWSTR};

/// Language code and its table. A new language is a file and a line here.
const LANGUAGES: [(&str, &str); 1] = [("ru", include_str!("lang/ru.txt"))];

/// The first language of the Windows interface, `TASKRS_LANG` overrides it.
fn language() -> String {
    if let Ok(forced) = std::env::var("TASKRS_LANG") {
        return forced;
    }
    let mut buffer = [0u16; 256];
    let (mut count, mut length) = (0u32, buffer.len() as u32);
    let found = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(buffer.as_mut_ptr())), &mut length)
    };
    if found.is_err() {
        return String::new();
    }
    String::from_utf16_lossy(buffer.split(|&u| u == 0).next().unwrap_or_default())
}

/// Lines of `English = translation`; `\n` stands for a line break.
fn parse(table: &'static str) -> HashMap<&'static str, String> {
    table
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(" = "))
        .map(|(key, value)| (key, value.replace("\\n", "\n")))
        .collect()
}

/// The translation of an English text. A `context|` prefix tells apart texts
/// that are equal in English only.
pub fn tr(key: &'static str) -> &'static str {
    static TABLE: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let language = language().to_lowercase();
        LANGUAGES
            .iter()
            .find(|l| language.split('-').next() == Some(l.0))
            .map(|l| parse(l.1))
            .unwrap_or_default()
    });
    match table.get(key) {
        Some(found) => found,
        None => key.split_once('|').map_or(key, |k| k.1),
    }
}

/// A translated text with `{0}`, `{1}`… replaced.
pub fn fill(key: &'static str, arguments: &[&str]) -> String {
    arguments
        .iter()
        .enumerate()
        .fold(tr(key).to_string(), |text, (i, value)| text.replace(&format!("{{{i}}}"), value))
}

fn locale_character(kind: u32, fallback: char) -> char {
    let mut buffer = [0u16; 8];
    let length = unsafe { GetLocaleInfoEx(PCWSTR::null(), kind, Some(&mut buffer)) };
    char::from_u32(buffer[0] as u32).filter(|_| length > 1).unwrap_or(fallback)
}

/// Decimal and thousands separators of the user's region.
pub fn separators() -> (char, char) {
    static SEPARATORS: OnceLock<(char, char)> = OnceLock::new();
    *SEPARATORS.get_or_init(|| (locale_character(LOCALE_SDECIMAL, '.'), locale_character(LOCALE_STHOUSAND, ',')))
}

/// A number with a fixed count of decimals, without grouping.
pub fn number(value: f64, decimals: usize) -> String {
    format!("{value:.decimals$}").replace('.', &separators().0.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text the program shows needs a line in every table.
    #[test]
    fn tables_are_complete() {
        let sources = [
            include_str!("actions.rs"),
            include_str!("hardware.rs"),
            include_str!("impact.rs"),
            include_str!("main.rs"),
            include_str!("menus.rs"),
            include_str!("pages.rs"),
            include_str!("system.rs"),
            include_str!("ui.rs"),
        ];
        let mut keys: Vec<&str> = Vec::new();
        for source in sources {
            for call in ["tr(\"", "fill(\"", "missing(\""] {
                for (at, _) in source.match_indices(call) {
                    let rest = &source[at + call.len()..];
                    keys.push(&rest[..rest.find('"').unwrap_or(0)]);
                }
            }
        }
        keys.extend(crate::ui::PAGES.iter().map(|p| p.0));
        keys.extend((0..8).flat_map(crate::pages::specs).map(|s| s.title));
        keys.extend(crate::system::SPEEDS.iter().map(|s| s.0));
        keys.extend(crate::actions::PRIORITIES.iter().map(|p| p.0));
        for (language, table) in LANGUAGES {
            let table = parse(table);
            let missing: Vec<&&str> = keys.iter().filter(|k| !table.contains_key(**k)).collect();
            assert!(missing.is_empty(), "{language} lacks {missing:?}");
        }
    }
}

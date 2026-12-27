//! Locale detection and message selection for `powerchord` CLI output.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliLocale {
    Tr,
    En,
}

impl CliLocale {
    pub fn text<'a>(self, tr: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::Tr => tr,
            Self::En => en,
        }
    }
}

pub fn parse_locale_tag(raw: &str) -> Option<CliLocale> {
    for entry in raw.split(':') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let primary = trimmed
            .split(['.', '@', '_', '-'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match primary.as_str() {
            "en" => return Some(CliLocale::En),
            "tr" => return Some(CliLocale::Tr),
            "c" | "posix" => return None,
            _ => continue,
        }
    }
    None
}

pub fn resolve_locale(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    language: Option<&str>,
    saved_gui_locale: Option<&str>,
    lang: Option<&str>,
) -> CliLocale {
    [lc_all, lc_messages, language, saved_gui_locale, lang]
        .into_iter()
        .flatten()
        .find_map(parse_locale_tag)
        .unwrap_or(CliLocale::Tr)
}

fn saved_gui_locale() -> Option<String> {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    // The native GUI mirrors its selected language here for tray-only launches.
    config_dir
        .and_then(|dir| std::fs::read_to_string(dir.join("co.syndice.powerchord/tray-locale")).ok())
}

pub fn detect() -> CliLocale {
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_messages = std::env::var("LC_MESSAGES").ok();
    let language = std::env::var("LANGUAGE").ok();
    let saved = saved_gui_locale();
    let lang = std::env::var("LANG").ok();
    resolve_locale(
        lc_all.as_deref(),
        lc_messages.as_deref(),
        language.as_deref(),
        saved.as_deref(),
        lang.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_locale_tags_and_lists() {
        assert_eq!(parse_locale_tag("en"), Some(CliLocale::En));
        assert_eq!(parse_locale_tag("en\n"), Some(CliLocale::En));
        assert_eq!(parse_locale_tag("en_US.UTF-8"), Some(CliLocale::En));
        assert_eq!(parse_locale_tag("en-GB@euro"), Some(CliLocale::En));
        assert_eq!(parse_locale_tag("tr_TR.UTF-8"), Some(CliLocale::Tr));
        assert_eq!(parse_locale_tag("de_DE:en_GB"), Some(CliLocale::En));
        assert_eq!(parse_locale_tag("fr_FR:tr_TR"), Some(CliLocale::Tr));
        assert_eq!(parse_locale_tag("C"), None);
        assert_eq!(parse_locale_tag("POSIX"), None);
        assert_eq!(parse_locale_tag(""), None);
        assert_eq!(parse_locale_tag("   "), None);
        assert_eq!(parse_locale_tag("de_DE"), None);
    }

    #[test]
    fn resolves_locale_precedence() {
        assert_eq!(
            resolve_locale(
                Some("en_US.UTF-8"),
                Some("tr_TR.UTF-8"),
                Some("tr"),
                Some("tr"),
                Some("tr_TR.UTF-8"),
            ),
            CliLocale::En
        );
        assert_eq!(
            resolve_locale(
                Some("C"),
                Some("en_US.UTF-8"),
                Some("tr"),
                Some("tr"),
                Some("tr_TR.UTF-8"),
            ),
            CliLocale::En
        );
        assert_eq!(
            resolve_locale(
                None,
                None,
                Some("en_GB:tr"),
                Some("tr\n"),
                Some("tr_TR.UTF-8"),
            ),
            CliLocale::En
        );
        // Empty LANGUAGE falls through to saved GUI locale.
        assert_eq!(
            resolve_locale(None, None, Some(""), Some("en\n"), Some("tr_TR.UTF-8")),
            CliLocale::En
        );
        // Saved GUI locale overrides ambient LANG.
        assert_eq!(
            resolve_locale(None, None, None, Some("en"), Some("tr_TR.UTF-8")),
            CliLocale::En
        );
        assert_eq!(
            resolve_locale(None, None, None, Some("tr"), Some("en_US.UTF-8")),
            CliLocale::Tr
        );
        // Missing GUI locale falls back to LANG.
        assert_eq!(
            resolve_locale(None, None, None, None, Some("en_US.UTF-8")),
            CliLocale::En
        );
        // Defaults to Turkish when nothing matches.
        assert_eq!(
            resolve_locale(None, None, None, None, Some("C")),
            CliLocale::Tr
        );
        assert_eq!(resolve_locale(None, None, None, None, None), CliLocale::Tr);
    }
}

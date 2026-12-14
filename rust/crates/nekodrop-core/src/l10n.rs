// SPDX-License-Identifier: GPL-2.0-only
//! 9-language localization loader and formatter matching `app/NekoDrop.Core/Localization/L10n.cs`,
//! ready for the native Rust Slint desktop client.

use std::collections::BTreeMap;
use std::path::Path;

pub const SUPPORTED_LOCALES: &[&str] = &[
    "en", "zh", "zh-Hant", "fr", "es", "ko", "ja", "ru", "uk",
];

/// Resolves a user setting (`"auto"` or explicit locale code) + Windows UI culture
/// tag (e.g. `"zh-TW"`, `"fr-CA"`) into one of [`SUPPORTED_LOCALES`].
pub fn detect_locale(choice: &str, system_culture: &str) -> &'static str {
    let trimmed = choice.trim();
    if let Some(&exact) = SUPPORTED_LOCALES.iter().find(|&&c| c == trimmed) {
        return exact;
    }
    let parts: Vec<String> = system_culture
        .split(['-', '_'])
        .map(|s| s.to_ascii_lowercase())
        .collect();
    match parts.first().map(String::as_str) {
        Some("zh") => {
            if parts
                .iter()
                .any(|p| matches!(p.as_str(), "hant" | "tw" | "hk" | "mo"))
            {
                "zh-Hant"
            } else {
                "zh"
            }
        }
        Some("fr") => "fr",
        Some("es") => "es",
        Some("ko") => "ko",
        Some("ja") => "ja",
        Some("ru") => "ru",
        Some("uk") => "uk",
        _ => "en",
    }
}

/// Loaded string catalog with automatic English fallback.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub code: String,
    strings: BTreeMap<String, String>,
    fallback: BTreeMap<String, String>,
}

impl Catalog {
    /// Loads `<locales_dir>/en.json` as fallback and `<locales_dir>/<code>.json`
    /// when present.
    pub fn load_from_dir(locales_dir: &Path, code: &str) -> Result<Self, String> {
        let fallback = load_json_map(&locales_dir.join("en.json"))?;
        let strings = if code == "en" {
            fallback.clone()
        } else {
            let p = locales_dir.join(format!("{code}.json"));
            if p.is_file() {
                load_json_map(&p)?
            } else {
                BTreeMap::new()
            }
        };
        Ok(Self {
            code: code.to_string(),
            strings,
            fallback,
        })
    }

    pub fn from_maps(
        code: impl Into<String>,
        strings: BTreeMap<String, String>,
        fallback: BTreeMap<String, String>,
    ) -> Self {
        Self {
            code: code.into(),
            strings,
            fallback,
        }
    }

    /// Looks up a UI string by key, falling back to English and then the key itself.
    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        self.strings
            .get(key)
            .or_else(|| self.fallback.get(key))
            .map(String::as_str)
            .unwrap_or(key)
    }

    /// Formats `{0}`, `{1}`, ... placeholders (including `{0:P0}` percentage format
    /// matching .NET `string.Format`).
    pub fn format(&self, key: &str, args: &[&str]) -> String {
        format_template(self.t(key), args)
    }

    pub fn len(&self) -> usize {
        self.fallback.len().max(self.strings.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub fn format_template(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                out.push('{');
                i += 2;
                continue;
            }
            if let Some(close) = template[i + 1..].find('}') {
                let inner = &template[i + 1..i + 1 + close];
                let (idx_part, fmt_part) = inner
                    .split_once(':')
                    .map(|(a, b)| (a, Some(b)))
                    .unwrap_or((inner, None));
                if let Ok(idx) = idx_part.trim().parse::<usize>() {
                    if let Some(&val) = args.get(idx) {
                        if matches!(fmt_part, Some("P0")) {
                            if let Ok(f) = val.parse::<f64>() {
                                out.push_str(&format!("{}%", (f * 100.0).round() as i64));
                            } else {
                                out.push_str(val);
                            }
                        } else {
                            out.push_str(val);
                        }
                        i += close + 2;
                        continue;
                    }
                }
            }
        } else if bytes[i] == b'}' && bytes.get(i + 1) == Some(&b'}') {
            out.push('}');
            i += 2;
            continue;
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn load_json_map(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read locale {}: {e}", path.display()))?;
    let trimmed = raw.trim_start_matches('\u{FEFF}');
    serde_json::from_str::<BTreeMap<String, String>>(trimmed)
        .map_err(|e| format!("parse locale {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_supported_locales() {
        for (input, want) in [
            ("zh-CN", "zh"),
            ("zh-Hans", "zh"),
            ("zh-TW", "zh-Hant"),
            ("zh-HK", "zh-Hant"),
            ("zh-MO", "zh-Hant"),
            ("fr-CA", "fr"),
            ("es-MX", "es"),
            ("ko-KR", "ko"),
            ("ja-JP", "ja"),
            ("ru-RU", "ru"),
            ("uk-UA", "uk"),
            ("de-DE", "en"),
        ] {
            assert_eq!(detect_locale("auto", input), want);
        }
        assert_eq!(detect_locale("ja", "en-US"), "ja");
    }

    #[test]
    fn loads_all_shipped_locale_json_packs_and_formats_placeholders() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/client/Locales");
        let en = Catalog::load_from_dir(&dir, "en").unwrap();
        assert!(en.len() > 200);
        assert_eq!(en.format("ask.title", &["iPhone"]), "iPhone wants to AirDrop");
        assert_eq!(en.format("req.receivingPct", &["0.42"]), "Receiving 42%");

        for code in ["zh-Hant", "fr", "es", "ko", "ja", "ru", "uk"] {
            let cat = Catalog::load_from_dir(&dir, code).unwrap();
            assert_eq!(cat.len(), en.len(), "locale {code} key count drifted");
        }
    }
}

// SPDX-License-Identifier: GPL-2.0-only
//! `.nekotheme` (v1 JSON & v2 ZIP with art/font/background assets) parser and
//! palette/geometry resolver for the native Rust Slint desktop UI.
//!
//! Preserves full compatibility with v1/v2 theme packs (colors, `@Token:alpha`
//! references, light/dark palettes, geometry radii, chrome, swatch, fonts, and
//! image assets) while ignoring WPF-only `styles.xaml` overlays.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

const MAX_THEME_JSON_BYTES: usize = 512 * 1024;
const MAX_ASSET_BYTES: usize = 16 * 1024 * 1024;

/// RGBA color (`0..=255` per channel), ready to convert directly into `slint::Color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Parses `#RGB`, `#RRGGBB`, or `#AARRGGBB` (matching WPF / `.nekotheme` hex convention).
    pub fn parse_hex(raw: &str) -> Option<Self> {
        let hex = raw.trim().strip_prefix('#')?;
        match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(Self::rgb(r, g, b))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Self::rgb(r, g, b))
            }
            8 => {
                let a = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let r = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let g = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let b = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(Self::new(r, g, b, a))
            }
            _ => None,
        }
    }

    pub fn with_alpha_factor(self, alpha: f32) -> Self {
        let clamped = alpha.clamp(0.0, 1.0);
        let a = ((self.a as f32) * clamped).round().clamp(0.0, 255.0) as u8;
        Self { a, ..self }
    }

    pub fn to_argb_u32(self) -> u32 {
        ((self.a as u32) << 24)
            | ((self.r as u32) << 16)
            | ((self.g as u32) << 8)
            | (self.b as u32)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeChrome {
    pub title_bar: String,
    pub backdrop: String,
    pub corners: String,
}

impl Default for ThemeChrome {
    fn default() -> Self {
        Self {
            title_bar: "windows".into(),
            backdrop: "mica".into(),
            corners: "round".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeGeometry {
    pub card_radius: f32,
    pub dialog_radius: f32,
    pub popup_radius: f32,
    pub button_radius: f32,
    pub input_radius: f32,
    pub segment_radius: f32,
    pub menu_item_radius: f32,
    pub list_row_radius: f32,
    pub button_border_thickness: f32,
}

impl Default for ThemeGeometry {
    fn default() -> Self {
        Self {
            card_radius: 10.0,
            dialog_radius: 12.0,
            popup_radius: 10.0,
            button_radius: 6.0,
            input_radius: 6.0,
            segment_radius: 6.0,
            menu_item_radius: 6.0,
            list_row_radius: 8.0,
            button_border_thickness: 1.0,
        }
    }
}

/// Parsed `.nekotheme` pack (JSON manifest plus any extracted v2 ZIP asset bytes).
#[derive(Debug, Clone)]
pub struct ThemePack {
    pub schema_version: u32,
    pub id: String,
    pub order: i32,
    pub kind: String,
    pub name: BTreeMap<String, String>,
    pub description: BTreeMap<String, String>,
    pub author: String,
    pub version: String,
    pub base: String,
    pub mode: String,
    pub brand_mark: String,
    pub framed_cards: bool,
    pub chrome: ThemeChrome,
    pub geometry: ThemeGeometry,
    pub raw: Value,
    /// Optional bundled v2 assets (images/fonts keyed by normalized relative path).
    /// WPF-only `styles.xaml` entries are intentionally ignored.
    pub assets: BTreeMap<String, Vec<u8>>,
}

/// Concrete resolved colors & metrics for one active light/dark mode, ready to
/// apply to Slint UI properties.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTheme {
    pub id: String,
    pub dark: bool,
    pub brand_mark: String,
    pub framed_cards: bool,
    pub chrome: ThemeChrome,
    pub geometry: ThemeGeometry,
    pub colors: BTreeMap<String, Rgba>,
    pub relay_palette: Vec<Rgba>,
}

impl ResolvedTheme {
    pub fn color(&self, key: &str, fallback: Rgba) -> Rgba {
        self.colors.get(key).copied().unwrap_or(fallback)
    }
}

impl ThemePack {
    /// Parses a `.nekotheme` file (either plain UTF-8 JSON v1/v2 or a v2 ZIP bundle).
    pub fn load_file(path: &Path) -> Result<Self, String> {
        let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut head = [0u8; 4];
        let n = f.read(&mut head).map_err(|e| e.to_string())?;
        if n >= 2 && head[0] == b'P' && head[1] == b'K' {
            Self::load_zip(path)
        } else {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            Self::parse_json(&text, BTreeMap::new())
        }
    }

    fn load_zip(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut archive =
            zip::ZipArchive::new(file).map_err(|e| format!("invalid theme zip: {e}"))?;
        let mut theme_json: Option<String> = None;
        let mut assets = BTreeMap::new();

        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name().replace('\\', "/");
            if name.starts_with('/') || name.contains("..") {
                return Err(format!("unsafe path inside theme pack: {name}"));
            }
            let lower = name.to_ascii_lowercase();
            if lower == "styles.xaml" || lower.ends_with(".xaml") {
                // WPF-only XAML overlays are intentionally skipped in the Rust Slint UI.
                continue;
            }
            if lower == "theme.json" || lower.ends_with(".nekotheme") {
                if entry.size() as usize > MAX_THEME_JSON_BYTES {
                    return Err("theme.json exceeds 512 KiB limit".into());
                }
                let mut text = String::new();
                entry.read_to_string(&mut text).map_err(|e| e.to_string())?;
                theme_json = Some(text);
                continue;
            }
            if matches!(
                Path::new(&lower).extension().and_then(|s| s.to_str()),
                Some("png" | "jpg" | "jpeg" | "webp" | "svg" | "ttf" | "otf")
            ) {
                if entry.size() as usize > MAX_ASSET_BYTES {
                    return Err(format!("theme asset {name} exceeds 16 MiB limit"));
                }
                let mut buf = Vec::with_capacity(entry.size() as usize);
                io::Read::take(&mut entry, (MAX_ASSET_BYTES + 1) as u64)
                    .read_to_end(&mut buf)
                    .map_err(|e| e.to_string())?;
                if buf.len() > MAX_ASSET_BYTES {
                    return Err(format!("theme asset {name} exceeds 16 MiB limit"));
                }
                assets.insert(name, buf);
            }
        }
        let json = theme_json.ok_or("theme zip has no theme.json")?;
        Self::parse_json(&json, assets)
    }

    /// Parses raw `.nekotheme` JSON text.
    pub fn parse_json(text: &str, assets: BTreeMap<String, Vec<u8>>) -> Result<Self, String> {
        let trimmed = text.trim_start_matches('\u{FEFF}');
        let raw: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid theme JSON: {e}"))?;
        let obj = raw
            .as_object()
            .ok_or("theme JSON root must be an object")?;
        let schema_version = obj
            .get("schemaVersion")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        if !(1..=2).contains(&schema_version) {
            return Err(format!("unsupported theme schemaVersion: {schema_version}"));
        }
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let order = obj.get("order").and_then(Value::as_i64).unwrap_or(100) as i32;
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("theme")
            .to_string();
        let name = read_localized_map(obj.get("name"));
        let description = read_localized_map(obj.get("description"));
        let author = obj
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let version = obj
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("1.0.0")
            .to_string();
        let base = obj
            .get("base")
            .and_then(Value::as_str)
            .unwrap_or("fluent")
            .to_string();
        let mode = obj
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .to_string();
        let brand_mark = obj
            .get("brandMark")
            .and_then(Value::as_str)
            .unwrap_or("cat")
            .to_string();
        let framed_cards = obj
            .get("framedCards")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut chrome = ThemeChrome::default();
        if let Some(bd) = obj.get("backdrop").and_then(Value::as_str) {
            chrome.backdrop = bd.to_string();
        }
        if let Some(c) = obj.get("chrome").and_then(Value::as_object) {
            if let Some(v) = c.get("titleBar").and_then(Value::as_str) {
                chrome.title_bar = v.to_string();
            }
            if let Some(v) = c.get("backdrop").and_then(Value::as_str) {
                chrome.backdrop = v.to_string();
            }
            if let Some(v) = c.get("corners").and_then(Value::as_str) {
                chrome.corners = v.to_string();
            }
        }

        let mut geometry = ThemeGeometry::default();
        if let Some(v) = obj.get("listRowRadius").and_then(Value::as_f64) {
            geometry.list_row_radius = v as f32;
        }
        if let Some(g) = obj.get("geometry").and_then(Value::as_object) {
            let f = |k: &str, d: f32| g.get(k).and_then(Value::as_f64).map(|x| x as f32).unwrap_or(d);
            geometry.card_radius = f("cardRadius", geometry.card_radius);
            geometry.dialog_radius = f("dialogRadius", geometry.dialog_radius);
            geometry.popup_radius = f("popupRadius", geometry.popup_radius);
            geometry.button_radius = f("buttonRadius", geometry.button_radius);
            geometry.input_radius = f("inputRadius", geometry.input_radius);
            geometry.segment_radius = f("segmentRadius", geometry.segment_radius);
            geometry.menu_item_radius = f("menuItemRadius", geometry.menu_item_radius);
            geometry.button_border_thickness =
                f("buttonBorderThickness", geometry.button_border_thickness);
        }

        Ok(Self {
            schema_version,
            id,
            order,
            kind,
            name,
            description,
            author,
            version,
            base,
            mode,
            brand_mark,
            framed_cards,
            chrome,
            geometry,
            raw,
            assets,
        })
    }

    pub fn display_name<'a>(&'a self, lang: &str) -> &'a str {
        let short = lang.split('-').next().unwrap_or(lang);
        self.name
            .get(lang)
            .or_else(|| self.name.get(short))
            .or_else(|| self.name.get("en"))
            .or_else(|| self.name.values().next())
            .map(String::as_str)
            .unwrap_or(&self.id)
    }

    /// Resolves all colors and `@Token[:alpha]` references for the requested
    /// system dark-mode flag and optional Windows system accent color.
    pub fn resolve(&self, system_dark: bool, system_accent: Option<Rgba>) -> ResolvedTheme {
        let dark = match self.mode.as_str() {
            "dark" => true,
            "light" => false,
            _ => system_dark,
        };

        let mut colors = default_fluent_palette(dark);
        if let Some(acc) = system_accent {
            colors.insert("Accent".into(), acc);
        }

        // Apply accent block (light / dark / lightOn / darkOn).
        if let Some(acc) = self.raw.get("accent").and_then(Value::as_object) {
            let key = if dark { "dark" } else { "light" };
            let on_key = if dark { "darkOn" } else { "lightOn" };
            if let Some(c) = acc.get(key).and_then(Value::as_str).and_then(Rgba::parse_hex) {
                colors.insert("Accent".into(), c);
                colors.insert("AccentText".into(), c);
                colors.insert("Sending".into(), c);
            }
            if let Some(c) = acc
                .get(on_key)
                .and_then(Value::as_str)
                .and_then(Rgba::parse_hex)
            {
                colors.insert("OnAccent".into(), c);
            }
        }

        // Collect raw color tokens from `colors` + mode-specific (`light` / `dark`) section.
        let mut raw_tokens: BTreeMap<String, String> = BTreeMap::new();
        for section in ["colors", if dark { "dark" } else { "light" }] {
            if let Some(map) = self.raw.get(section).and_then(Value::as_object) {
                for (k, v) in map {
                    if let Some(s) = extract_primary_color_expr(v) {
                        raw_tokens.insert(k.clone(), s);
                    }
                }
            }
        }

        // Two passes resolve direct hex colors first, then `@Token[:alpha]` aliases.
        for (k, expr) in &raw_tokens {
            if let Some(c) = Rgba::parse_hex(expr) {
                colors.insert(k.clone(), c);
            }
        }
        for _ in 0..4 {
            for (k, expr) in &raw_tokens {
                if let Some(c) = resolve_color_expr(expr, &colors) {
                    colors.insert(k.clone(), c);
                }
            }
        }

        let relay_palette = self
            .raw
            .get("relayPalette")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|s| resolve_color_expr(s, &colors))
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                vec![
                    colors["Accent"],
                    colors["Sending"],
                    colors["Success"],
                    colors["Asking"],
                ]
            });

        ResolvedTheme {
            id: self.id.clone(),
            dark,
            brand_mark: self.brand_mark.clone(),
            framed_cards: self.framed_cards,
            chrome: self.chrome.clone(),
            geometry: self.geometry.clone(),
            colors,
            relay_palette,
        }
    }
}

fn read_localized_map(v: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    match v {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            out.insert("en".into(), s.trim().to_string());
        }
        Some(Value::Object(map)) => {
            for (k, val) in map {
                if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(k.clone(), s.to_string());
                }
            }
        }
        _ => {}
    }
    out
}

fn extract_primary_color_expr(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Object(o) => o
            .get("from")
            .or_else(|| o.get("color"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string()),
        _ => None,
    }
}

fn resolve_color_expr(expr: &str, colors: &BTreeMap<String, Rgba>) -> Option<Rgba> {
    let s = expr.trim();
    if let Some(hex) = Rgba::parse_hex(s) {
        return Some(hex);
    }
    let rest = s.strip_prefix('@')?;
    if let Some((token, alpha_str)) = rest.split_once(':') {
        let base = *colors.get(token.trim())?;
        let alpha = alpha_str.trim().parse::<f32>().ok()?;
        Some(base.with_alpha_factor(alpha))
    } else {
        colors.get(rest.trim()).copied()
    }
}

fn default_fluent_palette(dark: bool) -> BTreeMap<String, Rgba> {
    let mut m = BTreeMap::new();
    if dark {
        m.insert("Accent".into(), Rgba::rgb(0x4C, 0xC2, 0xFF));
        m.insert("AccentText".into(), Rgba::rgb(0x4C, 0xC2, 0xFF));
        m.insert("AccentSubtle".into(), Rgba::new(0x4C, 0xC2, 0xFF, 0x26));
        m.insert("OnAccent".into(), Rgba::rgb(0x00, 0x1B, 0x2E));
        m.insert("Window".into(), Rgba::rgb(0x20, 0x20, 0x20));
        m.insert("Mica".into(), Rgba::rgb(0x20, 0x20, 0x20));
        m.insert("MicaSolid".into(), Rgba::rgb(0x27, 0x27, 0x27));
        m.insert("MicaAlt".into(), Rgba::rgb(0x2C, 0x2C, 0x2C));
        m.insert("Card".into(), Rgba::rgb(0x2B, 0x2B, 0x2B));
        m.insert("CardHover".into(), Rgba::rgb(0x34, 0x34, 0x34));
        m.insert("DialogSurface".into(), Rgba::rgb(0x2B, 0x2B, 0x2B));
        m.insert("RadarBg".into(), Rgba::rgb(0x24, 0x24, 0x24));
        m.insert("Border".into(), Rgba::new(0xFF, 0xFF, 0xFF, 0x18));
        m.insert("BorderStrong".into(), Rgba::new(0xFF, 0xFF, 0xFF, 0x2E));
        m.insert("Text".into(), Rgba::rgb(0xF5, 0xF5, 0xF5));
        m.insert("Text2".into(), Rgba::rgb(0xB8, 0xB8, 0xB8));
        m.insert("Text3".into(), Rgba::rgb(0x8A, 0x8A, 0x8A));
        m.insert("Success".into(), Rgba::rgb(0x6C, 0xCB, 0x5F));
        m.insert("SuccessBg".into(), Rgba::new(0x6C, 0xCB, 0x5F, 0x28));
        m.insert("Warn".into(), Rgba::rgb(0xFC, 0xE1, 0x00));
        m.insert("WarnBg".into(), Rgba::new(0xFC, 0xE1, 0x00, 0x24));
        m.insert("Error".into(), Rgba::rgb(0xFF, 0x99, 0xA4));
        m.insert("ErrorBg".into(), Rgba::new(0xFF, 0x99, 0xA4, 0x28));
        m.insert("Sending".into(), Rgba::rgb(0x4C, 0xC2, 0xFF));
        m.insert("Asking".into(), Rgba::rgb(0xFF, 0xB9, 0x00));
        m.insert("AskingBg".into(), Rgba::new(0xFF, 0xB9, 0x00, 0x26));
    } else {
        m.insert("Accent".into(), Rgba::rgb(0x00, 0x67, 0xC0));
        m.insert("AccentText".into(), Rgba::rgb(0x00, 0x67, 0xC0));
        m.insert("AccentSubtle".into(), Rgba::rgb(0xE8, 0xF3, 0xFC));
        m.insert("OnAccent".into(), Rgba::rgb(0xFF, 0xFF, 0xFF));
        m.insert("Window".into(), Rgba::rgb(0xF3, 0xF3, 0xF3));
        m.insert("Mica".into(), Rgba::rgb(0xF3, 0xF3, 0xF3));
        m.insert("MicaSolid".into(), Rgba::rgb(0xF9, 0xF9, 0xF9));
        m.insert("MicaAlt".into(), Rgba::rgb(0xF5, 0xF5, 0xF5));
        m.insert("Card".into(), Rgba::rgb(0xFF, 0xFF, 0xFF));
        m.insert("CardHover".into(), Rgba::rgb(0xF6, 0xF6, 0xF6));
        m.insert("DialogSurface".into(), Rgba::rgb(0xFF, 0xFF, 0xFF));
        m.insert("RadarBg".into(), Rgba::rgb(0xF7, 0xF9, 0xFC));
        m.insert("Border".into(), Rgba::new(0x00, 0x00, 0x00, 0x14));
        m.insert("BorderStrong".into(), Rgba::new(0x00, 0x00, 0x00, 0x26));
        m.insert("Text".into(), Rgba::rgb(0x1A, 0x1A, 0x1A));
        m.insert("Text2".into(), Rgba::rgb(0x5C, 0x5C, 0x5C));
        m.insert("Text3".into(), Rgba::rgb(0x88, 0x88, 0x88));
        m.insert("Success".into(), Rgba::rgb(0x0F, 0x7B, 0x0F));
        m.insert("SuccessBg".into(), Rgba::rgb(0xDF, 0xF6, 0xDD));
        m.insert("Warn".into(), Rgba::rgb(0x9D, 0x5D, 0x00));
        m.insert("WarnBg".into(), Rgba::rgb(0xFF, 0xF4, 0xCE));
        m.insert("Error".into(), Rgba::rgb(0xC4, 0x2B, 0x1C));
        m.insert("ErrorBg".into(), Rgba::rgb(0xFD, 0xE7, 0xE9));
        m.insert("Sending".into(), Rgba::rgb(0x00, 0x67, 0xC0));
        m.insert("Asking".into(), Rgba::rgb(0x9D, 0x5D, 0x00));
        m.insert("AskingBg".into(), Rgba::rgb(0xFF, 0xF4, 0xCE));
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_all_builtin_nekotheme_packs() {
        let themes_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../app/client/Themes");
        let mut count = 0;
        for entry in std::fs::read_dir(&themes_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|s| s.to_str()) != Some("nekotheme") {
                continue;
            }
            let pack = ThemePack::load_file(&path).unwrap_or_else(|e| {
                panic!("failed to parse {}: {e}", path.display());
            });
            let light = pack.resolve(false, None);
            let dark = pack.resolve(true, None);
            assert!(light.colors.contains_key("Window"));
            assert!(dark.colors.contains_key("Text"));
            assert!(!light.relay_palette.is_empty());
            count += 1;
        }
        assert!(count >= 9, "expected at least 9 built-in themes, got {count}");
    }

    #[test]
    fn resolves_token_references_and_alpha_modifiers() {
        let comic = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../app/client/Themes/comic.nekotheme");
        let pack = ThemePack::load_file(&comic).unwrap();
        let resolved = pack.resolve(true, None);
        assert!(!resolved.dark, "comic locks mode=light");
        assert!(resolved.framed_cards);
        // Border is "@Text:0.16", Text is "#1B1F3B"
        let border = resolved.colors["Border"];
        assert_eq!((border.r, border.g, border.b), (0x1B, 0x1F, 0x3B));
        assert_eq!(border.a, 41); // round(255 * 0.16)
    }

    #[test]
    fn loads_v2_zip_theme_and_ignores_styles_xaml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom.nekotheme");
        let file = File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("theme.json", opts).unwrap();
        zw.write_all(
            br##"{
              "schemaVersion": 2,
              "id": "sakura",
              "name": {"en": "Sakura"},
              "mode": "light",
              "accent": {"light": "#FF6B9D"}
            }"##,
        )
        .unwrap();
        zw.start_file("styles.xaml", opts).unwrap();
        zw.write_all(b"<ResourceDictionary/>").unwrap();
        zw.start_file("assets/bg.png", opts).unwrap();
        zw.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
        zw.finish().unwrap();

        let pack = ThemePack::load_file(&path).unwrap();
        assert_eq!(pack.id, "sakura");
        assert!(pack.assets.contains_key("assets/bg.png"));
        assert!(!pack.assets.contains_key("styles.xaml"));
        let r = pack.resolve(false, None);
        assert_eq!(r.colors["Accent"], Rgba::rgb(0xFF, 0x6B, 0x9D));
    }
}

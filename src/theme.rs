//! Lossless Zed theme-family import and local theme discovery, independent of GPUI.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    pub appearance: String,
    /// All top-level string style entries, including unknown future Zed keys.
    pub colors: HashMap<String, String>,
    /// Complete style, including null, nested syntax, players, accents and numbers.
    #[serde(default)]
    pub style: Map<String, Value>,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
    /// Theme-level metadata, retained for round trips and future extensions.
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

/// An immutable palette compiled for the caller's own dense role enum/indices.
/// Rebuild when the selected theme or fallback changes, including overrides.
/// Theme.colors remains public and mutable, so a hidden cache inside Theme
/// would be unsafe: this explicit snapshot cannot silently become stale.
#[derive(Clone, Debug)]
pub struct PreparedColors<const N: usize> {
    colors: [Rgba; N],
}
impl<const N: usize> PreparedColors<N> {
    /// Uses exactly Workspace::c's precedence (see [`resolve_role`]).
    /// Compile once after theme activation, outside render.
    pub fn new(theme: &Theme, fallback: &Theme, roles: [(&str, &str); N]) -> Self {
        Self {
            colors: roles.map(|(key, literal)| resolve_role(theme, fallback, key, literal)),
        }
    }
    /// Constant-index callers compile to a direct load: no hashing or parsing.
    pub fn get(&self, role: usize) -> Rgba {
        self.colors[role]
    }
}

/// One role lookup for the desktop: the theme's own value, then a role derived
/// from the theme's own surfaces (Shadowroom-only roles of imported themes),
/// then the fallback theme, then the supplied literal. An invalid selected
/// value retries the fallback theme; anything still unparseable is opaque grey.
pub fn resolve_role(theme: &Theme, fallback: &Theme, key: &str, literal: &str) -> Rgba {
    let from_fallback = || {
        fallback
            .colors
            .get(key)
            .and_then(|value| Rgba::parse(value))
    };
    match theme.colors.get(key) {
        Some(value) => Rgba::parse(value).or_else(from_fallback),
        None => theme
            .derived_color(key)
            .or_else(|| match fallback.colors.get(key) {
                Some(value) => Rgba::parse(value),
                None => Rgba::parse(literal),
            }),
    }
    .unwrap_or(Rgba {
        r: 128,
        g: 128,
        b: 128,
        a: 255,
    })
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

pub const HIGH_CONTRAST_DARK: &str = "Shadowroom High Contrast Dark";
pub const HIGH_CONTRAST_LIGHT: &str = "Shadowroom High Contrast Light";

/// Photo-overlay roles, identical in both built-in palettes. Thumbnail badges
/// and on-photo captions sit on image content, which can be white or black in
/// either appearance, so their colours are tuned for the dark scrim plate
/// (worst case: the plate over a white photo region) rather than for chrome.
pub const PHOTO_OVERLAY: [(&str, &str); 13] = [
    ("shadowroom.scrim", "#0f0f0fd0"),
    ("shadowroom.scrim.text", "#e6e6e6"),
    ("shadowroom.scrim.muted", "#b8b8b8"),
    ("shadowroom.scrim.pick", "#7fbf7f"),
    ("shadowroom.scrim.reject", "#e07a7a"),
    ("shadowroom.scrim.rating", "#e0b341"),
    ("shadowroom.scrim.accent", "#7fb3e6"),
    ("shadowroom.scrim.label.red", "#e0918a"),
    ("shadowroom.scrim.label.yellow", "#d9bd72"),
    ("shadowroom.scrim.label.green", "#86bfa8"),
    ("shadowroom.scrim.label.blue", "#b8c3ff"),
    ("shadowroom.scrim.label.purple", "#c79fc5"),
    // Initial on a filled label chip (all five fills are light pastels).
    ("shadowroom.scrim.label.text", "#0f0f0f"),
];

impl Theme {
    /// Built-in dark palette, including visible hover states on dialog surfaces.
    pub fn dark() -> Self {
        Self::builtin(
            "Shadowroom Dark",
            "dark",
            &[
                ("background", "#0f0f0f"),
                ("surface.background", "#181818"),
                ("elevated_surface.background", "#202020"),
                ("panel.background", "#181818"),
                ("editor.background", "#0f0f0f"),
                ("title_bar.background", "#181818"),
                ("status_bar.background", "#181818"),
                ("toolbar.background", "#181818"),
                ("text", "#e6e6e6"),
                ("text.muted", "#9a9a9a"),
                ("text.disabled", "#666666"),
                ("text.accent", "#5b9bd5"),
                ("icon", "#b8b8b8"),
                ("icon.muted", "#8a8a8a"),
                ("border", "#292929"),
                ("border.variant", "#333333"),
                ("border.focused", "#5b9bd5"),
                ("element.background", "#202020"),
                ("element.hover", "#303030"),
                ("element.active", "#2a2a2a"),
                ("element.selected", "#232323"),
                // Translucent ghost fills keep hover a whisper below selection
                // on every surface (panel, dialog, canvas).
                ("ghost_element.hover", "#ffffff08"),
                ("ghost_element.selected", "#ffffff12"),
                ("success", "#7fbf7f"),
                ("error", "#d46a6a"),
                // Orange, 30° (OKLCH) from rating amber and darker than it,
                // so a warning never reads as a star, protan and deutan
                // vision included; 35° from error red.
                ("warning", "#ce7629"),
                ("info", "#5b9bd5"),
                ("scrollbar.thumb.background", "#8a8a8a40"),
                ("scrollbar.thumb.hover_background", "#8a8a8a80"),
                ("editor.selection.background", "#5b9bd533"),
                ("editor.foreground", "#e6e6e6"),
                ("shadowroom.canvas", "#0f0f0f"),
                ("shadowroom.well", "#161616"),
                ("shadowroom.histogram.background", "#0f0f0f"),
                ("shadowroom.histogram.grid", "#1c1c1c"),
                ("shadowroom.control_border", "#707070"),
                ("shadowroom.pick", "#7fbf7f"),
                ("shadowroom.reject", "#d46a6a"),
                ("shadowroom.rating", "#e0b341"),
                ("shadowroom.label.red", "#e0918a"),
                ("shadowroom.label.yellow", "#d9bd72"),
                ("shadowroom.label.green", "#86bfa8"),
                // Periwinkle, 29° from the accent and much lighter, so a blue
                // strip never reads as the "current" underline in any colour
                // vision; Purple leans magenta and darker, away from Blue.
                ("shadowroom.label.blue", "#b8c3ff"),
                ("shadowroom.label.purple", "#c79fc5"),
                ("shadowroom.label.text", "#0f0f0f"),
                // Cull ledger: the unreviewed hairline rail and reviewed
                // (rated or labelled, unflagged) cells, 3:1+ apart.
                ("shadowroom.ledger.rail", "#3a3a3a"),
                ("shadowroom.ledger.reviewed", "#8a8a8a"),
                ("shadowroom.focus_ring", "#5b9bd5"),
                ("shadowroom.scrim.modal", "#00000099"),
            ],
        )
    }

    pub fn light() -> Self {
        Self::builtin(
            "Shadowroom Light",
            "light",
            &[
                ("background", "#f1f2f4"),
                ("surface.background", "#f8f9fb"),
                ("elevated_surface.background", "#ffffff"),
                ("panel.background", "#f8f9fb"),
                ("editor.background", "#e7e9ed"),
                ("title_bar.background", "#f8f9fb"),
                ("status_bar.background", "#f8f9fb"),
                ("toolbar.background", "#f8f9fb"),
                ("text", "#292e37"),
                ("text.muted", "#566070"),
                ("text.disabled", "#8992a0"),
                ("text.accent", "#245c91"),
                ("icon", "#434e5f"),
                ("icon.muted", "#626c7c"),
                ("border", "#cbd1da"),
                ("border.variant", "#dce0e7"),
                ("border.focused", "#3979b4"),
                ("element.background", "#e5e9ef"),
                ("element.hover", "#dce2ea"),
                ("element.active", "#ced8e5"),
                ("element.selected", "#3979b429"),
                ("ghost_element.hover", "#1728420a"),
                ("ghost_element.selected", "#3979b418"),
                ("success", "#39734f"),
                ("error", "#a53e42"),
                ("warning", "#985f3b"),
                ("info", "#245c91"),
                ("scrollbar.thumb.background", "#626c7c40"),
                ("scrollbar.thumb.hover_background", "#626c7c80"),
                ("editor.selection.background", "#3979b433"),
                ("editor.foreground", "#292e37"),
                // Neutral (R=G=B) so the photo's white balance is not tinted.
                ("shadowroom.canvas", "#dcdcdc"),
                ("shadowroom.well", "#e4e4e4"),
                ("shadowroom.histogram.background", "#ffffff"),
                ("shadowroom.histogram.grid", "#00000014"),
                ("shadowroom.control_border", "#717a88"),
                ("shadowroom.pick", "#2f6844"),
                ("shadowroom.reject", "#a53e42"),
                ("shadowroom.rating", "#5e4508"),
                ("shadowroom.label.red", "#b3362e"),
                ("shadowroom.label.yellow", "#7e6200"),
                ("shadowroom.label.green", "#2a7560"),
                ("shadowroom.label.blue", "#5d55f3"),
                ("shadowroom.label.purple", "#832692"),
                ("shadowroom.label.text", "#ffffff"),
                ("shadowroom.ledger.rail", "#c4c9d1"),
                ("shadowroom.ledger.reviewed", "#626c7c"),
                ("shadowroom.focus_ring", "#3979b4"),
                ("shadowroom.scrim.modal", "#1f2a3a59"),
            ],
        )
    }

    /// Shadowroom Dark with every role pushed to high contrast: the same
    /// neutral near-black chrome and single blue accent, black canvas, white
    /// text, AAA (7:1) body and secondary text, and outlines strong enough
    /// (3:1+) that hairlines, fields and choice groups stay visible.
    pub fn high_contrast_dark() -> Self {
        Self::builtin(
            HIGH_CONTRAST_DARK,
            "dark",
            &[
                ("background", "#000000"),
                ("surface.background", "#0d0d0d"),
                ("elevated_surface.background", "#161616"),
                ("panel.background", "#0d0d0d"),
                ("editor.background", "#000000"),
                ("title_bar.background", "#0d0d0d"),
                ("status_bar.background", "#0d0d0d"),
                ("toolbar.background", "#0d0d0d"),
                ("text", "#ffffff"),
                ("text.muted", "#dadada"),
                ("text.disabled", "#8f8f8f"),
                ("text.accent", "#8cc4ff"),
                ("icon", "#f2f2f2"),
                ("icon.muted", "#c4c4c4"),
                ("border", "#8a8a8a"),
                ("border.variant", "#9a9a9a"),
                ("border.focused", "#8cc4ff"),
                ("element.background", "#1a1a1a"),
                ("element.hover", "#333333"),
                ("element.active", "#2b2b2b"),
                ("element.selected", "#2a2a2a"),
                ("ghost_element.hover", "#ffffff14"),
                ("ghost_element.selected", "#ffffff2e"),
                ("success", "#8fe08f"),
                ("error", "#ff8a8a"),
                ("warning", "#ea8e48"),
                ("info", "#8cc4ff"),
                ("scrollbar.thumb.background", "#cfcfcf80"),
                ("scrollbar.thumb.hover_background", "#cfcfcfc0"),
                ("editor.selection.background", "#8cc4ff40"),
                ("editor.foreground", "#ffffff"),
                ("shadowroom.canvas", "#000000"),
                ("shadowroom.well", "#121212"),
                ("shadowroom.histogram.background", "#000000"),
                ("shadowroom.histogram.grid", "#333333"),
                ("shadowroom.control_border", "#b0b0b0"),
                ("shadowroom.pick", "#8fe08f"),
                ("shadowroom.reject", "#ff8a8a"),
                ("shadowroom.rating", "#ffd166"),
                ("shadowroom.label.red", "#ffa59e"),
                ("shadowroom.label.yellow", "#f0d58a"),
                ("shadowroom.label.green", "#9fe0c4"),
                ("shadowroom.label.blue", "#8a8ef6"),
                ("shadowroom.label.purple", "#d1a7d1"),
                ("shadowroom.label.text", "#000000"),
                // The rail stays dim even here: `border` (3:1 outlines) as the
                // rail made reviewed vs unreviewed 1.98:1.
                ("shadowroom.ledger.rail", "#4a4a4a"),
                ("shadowroom.ledger.reviewed", "#c4c4c4"),
                ("shadowroom.focus_ring", "#8cc4ff"),
                ("shadowroom.scrim.modal", "#000000b3"),
            ],
        )
    }

    /// Shadowroom Light at high contrast: white surfaces, black text, a
    /// darker accent, and dark outlines; the photo canvas stays neutral grey.
    pub fn high_contrast_light() -> Self {
        Self::builtin(
            HIGH_CONTRAST_LIGHT,
            "light",
            &[
                ("background", "#ffffff"),
                ("surface.background", "#f5f5f5"),
                ("elevated_surface.background", "#ffffff"),
                ("panel.background", "#f5f5f5"),
                ("editor.background", "#ececec"),
                ("title_bar.background", "#f5f5f5"),
                ("status_bar.background", "#f5f5f5"),
                ("toolbar.background", "#f5f5f5"),
                ("text", "#000000"),
                ("text.muted", "#2a303a"),
                ("text.disabled", "#6b7280"),
                ("text.accent", "#0a4a85"),
                ("icon", "#1d2530"),
                ("icon.muted", "#3a4452"),
                ("border", "#5c6470"),
                ("border.variant", "#6e7682"),
                ("border.focused", "#0a4a85"),
                ("element.background", "#e6e9ee"),
                ("element.hover", "#d5dae2"),
                ("element.active", "#c4ccd8"),
                ("element.selected", "#0a4a8533"),
                ("ghost_element.hover", "#00000012"),
                ("ghost_element.selected", "#0a4a8529"),
                ("success", "#1f5c36"),
                ("error", "#8f1d22"),
                ("warning", "#924a02"),
                ("info", "#0a4a85"),
                ("scrollbar.thumb.background", "#3a445280"),
                ("scrollbar.thumb.hover_background", "#3a4452c0"),
                ("editor.selection.background", "#0a4a8540"),
                ("editor.foreground", "#000000"),
                // Neutral (R=G=B) so the photo's white balance is not tinted.
                ("shadowroom.canvas", "#d6d6d6"),
                ("shadowroom.well", "#e0e0e0"),
                ("shadowroom.histogram.background", "#ffffff"),
                ("shadowroom.histogram.grid", "#00000026"),
                ("shadowroom.control_border", "#3d4450"),
                ("shadowroom.pick", "#1f5c36"),
                ("shadowroom.reject", "#8f1d22"),
                ("shadowroom.rating", "#3d2c00"),
                ("shadowroom.label.red", "#9c2a22"),
                ("shadowroom.label.yellow", "#5f4a00"),
                ("shadowroom.label.green", "#1d5c4a"),
                ("shadowroom.label.blue", "#4d39e3"),
                ("shadowroom.label.purple", "#6a126e"),
                ("shadowroom.label.text", "#ffffff"),
                ("shadowroom.ledger.rail", "#a0a6b0"),
                ("shadowroom.ledger.reviewed", "#3a4452"),
                ("shadowroom.focus_ring", "#0a4a85"),
                ("shadowroom.scrim.modal", "#0000008c"),
            ],
        )
    }

    /// Every built-in palette: Shadowroom Dark/Light and their high-contrast
    /// variants.
    pub fn builtins() -> Vec<Self> {
        vec![
            Self::dark(),
            Self::light(),
            Self::high_contrast_dark(),
            Self::high_contrast_light(),
        ]
    }

    /// The high-contrast variant used for `name` when the system asks for more
    /// contrast: only the two standard Shadowroom palettes have one; imported
    /// and already high-contrast themes are used as chosen.
    pub fn high_contrast_variant(name: &str) -> Option<&'static str> {
        match name {
            "Shadowroom Dark" => Some(HIGH_CONTRAST_DARK),
            "Shadowroom Light" => Some(HIGH_CONTRAST_LIGHT),
            _ => None,
        }
    }

    fn builtin(name: &str, appearance: &str, pairs: &[(&str, &str)]) -> Self {
        let mut colors: HashMap<_, _> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        // A repeated key would silently override an earlier, reviewed value.
        debug_assert_eq!(colors.len(), pairs.len(), "duplicate colour key in {name}");
        for (key, source) in [
            ("text.placeholder", "text.muted"),
            ("icon.placeholder", "icon.muted"),
            ("icon.disabled", "text.disabled"),
            ("icon.accent", "text.accent"),
            ("title_bar.inactive_background", "panel.background"),
            ("tab_bar.background", "panel.background"),
            ("tab.inactive_background", "panel.background"),
            ("tab.active_background", "background"),
            ("border.selected", "border.focused"),
            ("border.disabled", "border.variant"),
            ("element.disabled", "element.background"),
            ("ghost_element.active", "element.active"),
            ("ghost_element.disabled", "element.disabled"),
            ("panel.focused_border", "border.focused"),
            ("pane.focused_border", "border.focused"),
            ("scrollbar.thumb.border", "border.variant"),
            ("scrollbar.track.border", "border.variant"),
            ("link_text.hover", "text.accent"),
            ("search.match_background", "editor.selection.background"),
            ("drop_target.background", "editor.selection.background"),
        ] {
            if let Some(value) = colors.get(source).cloned() {
                colors.insert(key.into(), value);
            }
        }
        // Overlays drawn on photographs (thumbnail badges, compare captions)
        // sit on image content, not chrome, so both appearances share them.
        for (key, value) in PHOTO_OVERLAY {
            colors.insert(key.to_string(), value.to_string());
        }
        for key in [
            "ghost_element.background",
            "border.transparent",
            "scrollbar.track.background",
        ] {
            colors.insert(key.into(), "#00000000".into());
        }
        for status in ["success", "error", "warning", "info"] {
            if let Some(mut color) = colors.get(status).and_then(|s| Rgba::parse(s)) {
                color.a = 26;
                colors.insert(format!("{status}.background"), color.to_hex());
                color.a = 128;
                colors.insert(format!("{status}.border"), color.to_hex());
            }
        }
        let style = colors
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        Self {
            name: name.into(),
            appearance: appearance.into(),
            colors,
            style,
            family: "Shadowroom".into(),
            author: "Shadowroom".into(),
            source: None,
            metadata: Map::new(),
        }
    }

    /// Accepts a Zed family, single theme, or array. JSONC comments and trailing
    /// commas are accepted; quoted URLs and comment-like string contents survive.
    pub fn from_zed_json(json: &str) -> Result<Vec<Self>> {
        let value: Value =
            serde_json::from_str(&normalize_jsonc(json)?).context("Invalid Zed theme JSON")?;
        let family = value.get("name").and_then(Value::as_str).unwrap_or("");
        let author = value.get("author").and_then(Value::as_str).unwrap_or("");
        let entries: Vec<&Value> = if let Some(themes) = value.get("themes") {
            themes
                .as_array()
                .context("Zed family 'themes' must be an array")?
                .iter()
                .collect()
        } else if let Some(array) = value.as_array() {
            array.iter().collect()
        } else {
            vec![&value]
        };
        if entries.is_empty() {
            bail!("Theme family contains no themes");
        }
        entries
            .into_iter()
            .map(|entry| {
                let object = entry.as_object().context("Theme must be an object")?;
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .context("Theme requires a name")?
                    .to_string();
                let appearance = entry
                    .get("appearance")
                    .and_then(Value::as_str)
                    .unwrap_or("dark")
                    .to_string();
                if appearance != "dark" && appearance != "light" {
                    bail!("Theme {name:?} has invalid appearance {appearance:?}");
                }
                let style = entry
                    .get("style")
                    .and_then(Value::as_object)
                    .context("Theme requires a style object")?
                    .clone();
                let colors = style
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect();
                let mut metadata = object.clone();
                for key in ["name", "appearance", "style"] {
                    metadata.remove(key);
                }
                Ok(Self {
                    name,
                    appearance,
                    colors,
                    style,
                    family: family.into(),
                    author: author.into(),
                    source: None,
                    metadata,
                })
            })
            .collect()
    }

    /// Missing, null and unsupported color formats use the supplied fallback.
    /// Supported alpha values are preserved, never silently truncated.
    pub fn color(&self, key: &str, fallback: &str) -> String {
        self.colors
            .get(key)
            .filter(|s| Rgba::parse(s).is_some())
            .cloned()
            .unwrap_or_else(|| fallback.to_string())
    }

    pub fn color_rgba(&self, key: &str, fallback: Rgba) -> Rgba {
        self.colors
            .get(key)
            .and_then(|s| Rgba::parse(s))
            .unwrap_or(fallback)
    }

    /// The built-in palette of an appearance, built once.
    pub fn fallback_for(appearance: &str) -> &'static Self {
        static LIGHT: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
        static DARK: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
        if appearance == "light" {
            LIGHT.get_or_init(Self::light)
        } else {
            DARK.get_or_init(Self::dark)
        }
    }

    /// Resolve a missing theme color against the same-appearance built-in palette.
    pub fn resolved_color(&self, key: &str) -> String {
        let base = Self::fallback_for(&self.appearance);
        self.color(
            key,
            base.colors
                .get(key)
                .map(String::as_str)
                .unwrap_or("#808080"),
        )
    }

    /// Shadowroom-only surface roles that Zed themes never define, derived from
    /// the theme's own surfaces. An imported palette then keeps a visible
    /// thumbnail well and a perceivable control outline instead of borrowing
    /// the built-in near-black values. `None` when the theme lacks the inputs;
    /// callers fall back to the same-appearance built-in palette. Colours the
    /// theme supplies itself always win (see `Workspace::c`).
    pub fn derived_color(&self, key: &str) -> Option<Rgba> {
        let get = |k: &str| self.colors.get(k).and_then(|s| Rgba::parse(s));
        let (top, base, share) = match key {
            // Between the window background and the panel: a contact-sheet well.
            "shadowroom.well" => (get("panel.background")?, get("background")?, 0.4),
            // Muted text pulled toward the panel: a 3:1-class control outline.
            "shadowroom.control_border" => (get("text.muted")?, get("panel.background")?, 0.65),
            _ => return None,
        };
        let base = Rgba { a: 255, ..base };
        Some(
            Rgba {
                a: (f64::from(top.a) * share).round() as u8,
                ..top
            }
            .composite_over(base),
        )
    }

    /// Recursively merge Zed overrides. Null and unknown style values survive;
    /// arrays replace arrays, while nested syntax attributes merge independently.
    pub fn apply_style_overrides(&mut self, overrides: &Map<String, Value>) {
        merge_style(&mut self.style, overrides);
        self.colors = self
            .style
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|value| (k.clone(), value.into())))
            .collect();
    }

    /// Contrast of explicitly supplied roles. Missing/invalid roles return None;
    /// translucent backgrounds composite over the theme's main background.
    pub fn contrast_ratio(&self, foreground: &str, background: &str) -> Option<f64> {
        let foreground = self.colors.get(foreground).and_then(|s| Rgba::parse(s))?;
        let background = self.colors.get(background).and_then(|s| Rgba::parse(s))?;
        let opaque = if self.appearance == "light" {
            Rgba::parse("#f1f2f4").unwrap()
        } else {
            Rgba::parse("#0f0f0f").unwrap()
        };
        let canvas = self
            .colors
            .get("background")
            .and_then(|s| Rgba::parse(s))
            .unwrap_or(opaque)
            .composite_over(opaque);
        Some(foreground.contrast_ratio(background.composite_over(canvas)))
    }

    /// Advisory diagnostics only: external theme colors are never rewritten.
    pub fn accessibility_diagnostics(&self) -> Vec<String> {
        let mut issues = Vec::new();
        for key in ["text", "background"] {
            if !self.colors.contains_key(key) {
                issues.push(format!(
                    "{}: sparse theme lacks {key}; appearance fallback is used",
                    self.name
                ));
            }
        }
        for key in [
            "text",
            "text.muted",
            "text.placeholder",
            "icon",
            "icon.muted",
            "background",
            "panel.background",
            "title_bar.background",
            "status_bar.background",
            "ghost_element.hover",
            "element.selected",
        ] {
            if let Some(value) = self.colors.get(key) {
                if Rgba::parse(value).is_none() {
                    issues.push(format!(
                        "{}: unsupported {key} color {value:?}; appearance fallback is used",
                        self.name
                    ));
                }
            }
        }
        for (foreground, background, minimum) in [
            ("text", "background", 4.5),
            ("text", "panel.background", 4.5),
            ("text", "title_bar.background", 4.5),
            ("text", "status_bar.background", 4.5),
            ("text.muted", "panel.background", 4.5),
            ("text.placeholder", "panel.background", 4.5),
            ("icon", "panel.background", 3.0),
        ] {
            if let Some(ratio) = self.contrast_ratio(foreground, background) {
                if ratio < minimum {
                    issues.push(format!("{}: {foreground} on {background} contrast {ratio:.2}:1 is below {minimum}:1 (advisory; colors preserved)",self.name));
                }
            }
        }
        issues
    }
}

fn merge_style(target: &mut Map<String, Value>, overrides: &Map<String, Value>) {
    for (key, value) in overrides {
        if let (Some(Value::Object(existing)), Value::Object(replacement)) =
            (target.get_mut(key), value)
        {
            merge_style(existing, replacement);
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// Linear light of every channel value.
fn linear_light() -> &'static [f64; 256] {
    static TABLE: std::sync::OnceLock<[f64; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|channel| {
            let value = channel as f64 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        })
    })
}

impl Rgba {
    /// Zed colors use CSS hexadecimal order: #RGBA / #RRGGBBAA (alpha last).
    pub fn parse(input: &str) -> Option<Self> {
        let s = input.trim();
        if s.eq_ignore_ascii_case("transparent") {
            return Some(Self {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            });
        }
        let h = s.strip_prefix('#')?;
        if !h.is_ascii() {
            return None;
        }
        let byte = |range: std::ops::Range<usize>| u8::from_str_radix(&h[range], 16).ok();
        match h.len() {
            3 | 4 => {
                let digit = |i| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
                Some(Self {
                    r: digit(0)?,
                    g: digit(1)?,
                    b: digit(2)?,
                    a: if h.len() == 4 { digit(3)? } else { 255 },
                })
            }
            6 | 8 => Some(Self {
                r: byte(0..2)?,
                g: byte(2..4)?,
                b: byte(4..6)?,
                a: if h.len() == 8 { byte(6..8)? } else { 255 },
            }),
            _ => None,
        }
    }
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
    }
    pub fn composite_over(self, background: Self) -> Self {
        let a = self.a as f64 / 255.0;
        let ba = background.a as f64 / 255.0;
        let out = a + ba * (1.0 - a);
        if out == 0.0 {
            return Self {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            };
        }
        let blend = |f: u8, b: u8| ((f as f64 * a + b as f64 * ba * (1.0 - a)) / out).round() as u8;
        Self {
            r: blend(self.r, background.r),
            g: blend(self.g, background.g),
            b: blend(self.b, background.b),
            a: (out * 255.0).round() as u8,
        }
    }
    pub fn relative_luminance(self) -> f64 {
        let table = linear_light();
        let linear = |channel: u8| table[usize::from(channel)];
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }
    /// Foreground alpha composites over an opaque supplied background.
    /// OKLCH hue in degrees (0-360), for keeping semantic hues apart.
    pub fn oklch_hue(self) -> f64 {
        let lin = |c: u8| {
            let c = f64::from(c) / 255.;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = (lin(self.r), lin(self.g), lin(self.b));
        let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
        let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
        let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
        let a = 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s;
        let b = 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s;
        b.atan2(a).to_degrees().rem_euclid(360.)
    }
    pub fn contrast_ratio(self, background: Self) -> f64 {
        let a = self.composite_over(background).relative_luminance();
        let b = background.relative_luminance();
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ThemeDiscovery {
    pub themes: Vec<Theme>,
    pub diagnostics: Vec<String>,
}

/// Config themes override installed extensions of the same name; Shadowroom
/// themes override Zed themes. Files are sorted for deterministic selection.
pub fn discover_themes() -> ThemeDiscovery {
    discover_themes_in(&theme_search_paths())
}

pub fn theme_search_paths() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = directories::BaseDirs::new() {
        let h = home.home_dir();
        // Linux stable/preview/dev installs and XDG overrides.
        for app in ["zed", "zed-preview", "zed-dev"] {
            roots.push(home.data_dir().join(app).join("extensions/installed"));
            roots.push(
                h.join(".local/share")
                    .join(app)
                    .join("extensions/installed"),
            );
            roots.push(
                h.join("Library/Application Support")
                    .join(app)
                    .join("extensions/installed"),
            );
            roots.push(home.data_dir().join(app).join("extensions/work"));
        }
        // Windows Zed uses capitalized Roaming/Local directories.
        roots.push(home.data_local_dir().join("Zed/extensions/installed"));
        // Every local config theme has precedence over every extension edition.
        // Stable comes last so an installed preview does not replace its choices.
        for app in ["zed-dev", "zed-preview", "zed"] {
            roots.push(home.config_dir().join(app).join("themes"));
            roots.push(h.join(".config").join(app).join("themes"));
        }
        roots.push(home.config_dir().join("Zed/themes"));
        roots.push(home.config_dir().join("shadowroom/themes"));
        roots.push(h.join(".config/shadowroom/themes"));
    }
    let mut seen = HashSet::new();
    roots.retain(|p| seen.insert(p.clone()));
    roots
}

pub fn discover_themes_in(roots: &[PathBuf]) -> ThemeDiscovery {
    let mut result = ThemeDiscovery {
        themes: Theme::builtins(),
        diagnostics: Vec::new(),
    };
    let mut seen = HashSet::new();
    for root in roots {
        if !root.exists() {
            continue;
        }
        let mut files = Vec::new();
        for entry in walkdir::WalkDir::new(root).max_depth(8).follow_links(false) {
            match entry {
                Ok(entry) if entry.file_type().is_file() => {
                    let path = entry.path();
                    let extension = path.extension().and_then(|x| x.to_str()).unwrap_or("");
                    // Extension manifests, language files and package metadata are not themes.
                    if (extension.eq_ignore_ascii_case("json")
                        || extension.eq_ignore_ascii_case("jsonc"))
                        && (root.ends_with("themes")
                            || path.strip_prefix(root).is_ok_and(|relative| {
                                relative.ancestors().skip(1).any(|p| p.ends_with("themes"))
                            }))
                    {
                        files.push(path.to_path_buf());
                    }
                }
                Ok(_) => {}
                Err(error) => result.diagnostics.push(error.to_string()),
            }
        }
        files.sort();
        for path in files {
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen.insert(canonical) {
                continue;
            }
            match read_theme_file(&path) {
                Ok(themes) => {
                    for mut theme in themes {
                        theme.source = Some(path.clone());
                        if let Some(index) = result.themes.iter().position(|t| t.name == theme.name)
                        {
                            result.themes[index] = theme;
                        } else {
                            result.themes.push(theme);
                        }
                    }
                }
                Err(error) => result
                    .diagnostics
                    .push(format!("{}: {error:#}", path.display())),
            }
        }
    }
    result
}

pub fn read_theme_file(path: &Path) -> Result<Vec<Theme>> {
    // Bound untrusted local files to avoid allocating without limit during discovery.
    if fs::metadata(path)?.len() > 16 * 1024 * 1024 {
        bail!("Theme exceeds 16 MiB");
    }
    Theme::from_zed_json(
        &fs::read_to_string(path).with_context(|| format!("Read {}", path.display()))?,
    )
}

pub(crate) fn normalize_jsonc(input: &str) -> Result<String> {
    let input = input.trim_start_matches('\u{feff}');
    if let Some(bytes) = crate::kernels::services::jsonc(input) {
        let bytes = bytes.context("Unterminated JSON block comment")?;
        return String::from_utf8(bytes).context("Invalid UTF-8 in JSON");
    }
    normalize_jsonc_in_rust(input)
}

pub(crate) fn normalize_jsonc_in_rust(input: &str) -> Result<String> {
    let mut bytes = input.as_bytes().to_vec();
    let mut i = 0;
    let mut quoted = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if quoted => {
                i += 2;
                continue;
            }
            b'"' => quoted = !quoted,
            b'/' if !quoted && bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    bytes[i] = b' ';
                    i += 1;
                }
                continue;
            }
            b'/' if !quoted && bytes.get(i + 1) == Some(&b'*') => {
                bytes[i] = b' ';
                bytes[i + 1] = b' ';
                i += 2;
                loop {
                    if i + 1 >= bytes.len() {
                        bail!("Unterminated JSON block comment");
                    }
                    if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        bytes[i] = b' ';
                        bytes[i + 1] = b' ';
                        i += 2;
                        break;
                    }
                    if bytes[i] != b'\n' && bytes[i] != b'\r' {
                        bytes[i] = b' ';
                    }
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    quoted = false;
    i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if quoted => {
                i += 2;
                continue;
            }
            b'"' => quoted = !quoted,
            b',' if !quoted => {
                let next = bytes[i + 1..].iter().find(|b| !b.is_ascii_whitespace());
                if matches!(next, Some(b'}' | b']')) {
                    bytes[i] = b' ';
                }
            }
            _ => {}
        }
        i += 1;
    }
    String::from_utf8(bytes).context("Invalid UTF-8 in JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use cvd::Vision;

    /// Colour-vision simulation (Machado, Oliveira & Fernandes 2009, severity
    /// 1.0) and CIEDE2000, for palette tests.
    mod cvd {
        use super::Rgba;

        #[derive(Clone, Copy, Debug)]
        pub enum Vision {
            Normal,
            Protan,
            Deutan,
        }

        fn lin(c: f64) -> f64 {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }

        fn unlin(v: f64) -> f64 {
            let v = v.clamp(0., 1.);
            if v <= 0.003_130_8 {
                12.92 * v
            } else {
                1.055 * v.powf(1. / 2.4) - 0.055
            }
        }

        fn simulate(c: Rgba, vision: Vision) -> [f64; 3] {
            let rgb = [c.r, c.g, c.b].map(|v| f64::from(v) / 255.);
            let m = match vision {
                Vision::Normal => return rgb,
                Vision::Protan => [
                    [0.152_286, 1.052_583, -0.204_868],
                    [0.114_503, 0.786_281, 0.099_216],
                    [-0.003_882, -0.048_116, 1.051_998],
                ],
                Vision::Deutan => [
                    [0.367_322, 0.860_646, -0.227_968],
                    [0.280_085, 0.672_501, 0.047_413],
                    [-0.011_820, 0.042_940, 0.968_881],
                ],
            };
            let l = rgb.map(lin);
            m.map(|row| unlin(row[0] * l[0] + row[1] * l[1] + row[2] * l[2]))
        }

        fn lab(rgb: [f64; 3]) -> [f64; 3] {
            let [r, g, b] = rgb.map(lin);
            let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
            let f = |t: f64| {
                if t > 216. / 24389. {
                    t.cbrt()
                } else {
                    (24389. / 27. * t + 16.) / 116.
                }
            };
            let (fx, fy, fz) = (f(x), f(y), f(z));
            [116. * fy - 16., 500. * (fx - fy), 200. * (fy - fz)]
        }

        /// CIEDE2000 between two colours as seen with `vision`.
        pub fn delta_e(a: Rgba, b: Rgba, vision: Vision) -> f64 {
            let [l1, a1, b1] = lab(simulate(a, vision));
            let [l2, a2, b2] = lab(simulate(b, vision));
            let (c1, c2) = (a1.hypot(b1), a2.hypot(b2));
            let cm = (c1 + c2) / 2.;
            let g = 0.5 * (1. - (cm.powi(7) / (cm.powi(7) + 25f64.powi(7))).sqrt());
            let (a1p, a2p) = ((1. + g) * a1, (1. + g) * a2);
            let (c1p, c2p) = (a1p.hypot(b1), a2p.hypot(b2));
            let h1p = b1.atan2(a1p).to_degrees().rem_euclid(360.);
            let h2p = b2.atan2(a2p).to_degrees().rem_euclid(360.);
            let (dlp, dcp) = (l2 - l1, c2p - c1p);
            let mut dh = h2p - h1p;
            if c1p * c2p == 0. {
                dh = 0.;
            } else if dh > 180. {
                dh -= 360.;
            } else if dh < -180. {
                dh += 360.;
            }
            let dhp = 2. * (c1p * c2p).sqrt() * (dh / 2.).to_radians().sin();
            let (lpm, cpm) = ((l1 + l2) / 2., (c1p + c2p) / 2.);
            let hpm = if c1p * c2p == 0. {
                h1p + h2p
            } else if (h1p - h2p).abs() <= 180. {
                (h1p + h2p) / 2.
            } else if h1p + h2p < 360. {
                (h1p + h2p + 360.) / 2.
            } else {
                (h1p + h2p - 360.) / 2.
            };
            let cos = |deg: f64| deg.to_radians().cos();
            let t = 1. - 0.17 * cos(hpm - 30.) + 0.24 * cos(2. * hpm) + 0.32 * cos(3. * hpm + 6.)
                - 0.20 * cos(4. * hpm - 63.);
            let dtheta = 30. * (-((hpm - 275.) / 25.).powi(2)).exp();
            let rc = 2. * (cpm.powi(7) / (cpm.powi(7) + 25f64.powi(7))).sqrt();
            let sl = 1. + 0.015 * (lpm - 50.).powi(2) / (20. + (lpm - 50.).powi(2)).sqrt();
            let (sc, sh) = (1. + 0.045 * cpm, 1. + 0.015 * cpm * t);
            let rt = -(2. * dtheta).to_radians().sin() * rc;
            ((dlp / sl).powi(2)
                + (dcp / sc).powi(2)
                + (dhp / sh).powi(2)
                + rt * (dcp / sc) * (dhp / sh))
                .sqrt()
        }
    }

    #[test]
    fn built_in_states_overlays_and_labels_hold_contrast() {
        let white = Rgba::parse("#ffffff").unwrap();
        for theme in Theme::builtins() {
            let c = |key: &str| Rgba::parse(&theme.colors[key]).unwrap();
            let name = &theme.name;
            for surface in ["panel.background", "elevated_surface.background"] {
                let base = c(surface);
                let hover = c("ghost_element.hover").composite_over(base);
                let selected = c("ghost_element.selected").composite_over(base);
                assert!(
                    selected.contrast_ratio(base) > hover.contrast_ratio(base),
                    "{name}: hover must stay weaker than selection on {surface}"
                );
                assert!(c("shadowroom.control_border").contrast_ratio(base) >= 3.0);
                assert!(
                    c("text.muted").contrast_ratio(selected) >= 4.5,
                    "{name} {surface}"
                );
            }
            // Text fields sit on the window background, keycaps on the canvas.
            for surface in ["background", "shadowroom.canvas"] {
                assert!(
                    c("shadowroom.control_border").contrast_ratio(c(surface)) >= 3.0,
                    "{name}: control outline on {surface}"
                );
            }
            for surface in ["panel.background", "shadowroom.canvas"] {
                assert!(
                    c("text.muted").contrast_ratio(c(surface)) >= 4.5,
                    "{name} {surface}"
                );
                assert!(c("shadowroom.rating").contrast_ratio(c(surface)) >= 4.5);
            }
            // On-photo roles are identical in both appearances and readable on
            // the scrim plate over the worst case, a white photo region.
            let plate = c("shadowroom.scrim").composite_over(white);
            for (key, value) in PHOTO_OVERLAY {
                assert_eq!(theme.colors[key], value, "{name}: {key}");
                if key == "shadowroom.scrim.label.text" {
                    // Drawn on the filled label chip, not on the plate.
                    for label in ["red", "yellow", "green", "blue", "purple"] {
                        let fill = c(&format!("shadowroom.scrim.label.{label}"));
                        assert!(c(key).contrast_ratio(fill) >= 7.0, "{name}: {label}");
                    }
                } else if key != "shadowroom.scrim" {
                    let minimum = if key.contains("label") || key.ends_with("text") {
                        4.5
                    } else {
                        3.0
                    };
                    assert!(c(key).contrast_ratio(plate) >= minimum, "{name}: {key}");
                }
            }
            for label in ["red", "yellow", "green", "blue", "purple"] {
                let swatch = c(&format!("shadowroom.label.{label}"));
                assert!(
                    swatch.contrast_ratio(c("panel.background")) >= 3.0,
                    "{name} {label}"
                );
                assert!(c("shadowroom.label.text").contrast_ratio(swatch) >= 4.5);
                // Thumbnail label strips sit on the image well and the
                // filmstrip's canvas slot.
                for surface in ["shadowroom.well", "shadowroom.canvas"] {
                    assert!(
                        swatch.contrast_ratio(c(surface)) >= 3.0,
                        "{name} {label} on {surface}"
                    );
                }
            }
            // Cull ledger ticks on the panel: decisions and reviewed frames
            // are graphics that must read (3:1); unreviewed is the dim
            // hairline rail, visible on the panel and 3:1 from reviewed cells
            // in every palette, High Contrast included (R4-design-01).
            for key in [
                "shadowroom.pick",
                "shadowroom.reject",
                "shadowroom.ledger.reviewed",
                "text.accent",
            ] {
                assert!(
                    c(key).contrast_ratio(c("panel.background")) >= 3.0,
                    "{name}: ledger {key}"
                );
            }
            let rail = c("shadowroom.ledger.rail");
            assert!(
                c("shadowroom.ledger.reviewed").contrast_ratio(rail) >= 3.0,
                "{name}: reviewed vs unreviewed ledger cells"
            );
            assert!(
                rail.contrast_ratio(c("panel.background")) >= 1.5,
                "{name}: ledger rail on the panel"
            );
            // Warnings never read as ratings, and blue labels never as the
            // accent: at least 25° apart in OKLCH hue.
            let hue = |key: &str| c(key).oklch_hue();
            let apart = |a: f64, b: f64| {
                let d = (a - b).abs() % 360.;
                d.min(360. - d)
            };
            assert!(
                apart(hue("warning"), hue("shadowroom.rating")) >= 25.,
                "{name}: warning vs rating"
            );
            assert!(
                apart(hue("shadowroom.label.blue"), hue("shadowroom.focus_ring")) >= 25.,
                "{name}: label blue vs accent"
            );
            // Errors never read as warnings: 25° apart and a different glyph
            // (circle-x vs triangle) at every render site (R5-design-06).
            assert!(
                apart(hue("warning"), hue("error")) >= 25.,
                "{name}: warning vs error"
            );
            // The same pairs hold apart by lightness too, so protan and deutan
            // viewers still tell them apart: CIEDE2000 >= 12 after a Machado
            // (2009) simulation, the bar SCRATCH contrast.py audits
            // (R5-a11y-04). Blue and Purple, the closest label pair, keep
            // >= 12 in normal vision and >= 10 in both simulations.
            for (a, b, minimum) in [
                ("warning", "shadowroom.rating", 12.),
                ("shadowroom.label.blue", "text.accent", 12.),
                ("shadowroom.label.blue", "shadowroom.label.purple", 10.),
            ] {
                for vision in [Vision::Protan, Vision::Deutan] {
                    let delta = cvd::delta_e(c(a), c(b), vision);
                    assert!(
                        delta >= minimum,
                        "{name}: {a} vs {b} {vision:?} dE2000 {delta:.1}"
                    );
                }
            }
            assert!(
                cvd::delta_e(
                    c("shadowroom.label.blue"),
                    c("shadowroom.label.purple"),
                    Vision::Normal
                ) >= 12.,
                "{name}: Blue vs Purple"
            );
            let canvas = c("shadowroom.canvas");
            assert!(
                canvas.r == canvas.g && canvas.g == canvas.b,
                "{name}: canvas tint"
            );
        }
    }

    #[test]
    fn imported_themes_derive_shadowroom_surfaces_from_their_own_roles() {
        let themes = Theme::from_zed_json(
            r##"{"name":"Probe","appearance":"dark","style":{
                "background":"#282c34","panel.background":"#21252b",
                "text.muted":"#9da5b4","shadowroom.control_border":"#ff0000"}}"##,
        )
        .unwrap();
        let theme = &themes[0];
        let fallback = Theme::dark();
        let well = resolve_role(theme, &fallback, "shadowroom.well", "#000000");
        // Between the theme's background and panel, not the built-in #161616.
        assert_eq!(well, Rgba::parse("#252930").unwrap());
        // A role the theme supplies always wins over derivation.
        assert_eq!(
            resolve_role(theme, &fallback, "shadowroom.control_border", "#000000"),
            Rgba::parse("#ff0000").unwrap()
        );
        // Roles that cannot be derived use the same-appearance built-in.
        assert_eq!(
            resolve_role(theme, &fallback, "shadowroom.scrim.pick", "#000000"),
            Rgba::parse("#7fbf7f").unwrap()
        );
        let sparse = &Theme::from_zed_json(r#"{"name":"Sparse","style":{}}"#).unwrap()[0];
        assert_eq!(
            resolve_role(sparse, &fallback, "shadowroom.well", "#000000"),
            Rgba::parse("#161616").unwrap()
        );
        // Imported colors are never rewritten by derivation.
        assert!(!theme.colors.contains_key("shadowroom.well"));
    }
    #[test]
    fn contrast_diagnostics_preserve_theme_fidelity_and_alpha() {
        assert!(
            (Rgba::parse("#fff")
                .unwrap()
                .contrast_ratio(Rgba::parse("#000").unwrap())
                - 21.0)
                .abs()
                < 0.0001
        );
        let mut theme=Theme::from_zed_json(r##"{"name":"Low contrast","style":{"text":"#11111180","background":"#111111","panel.background":"#111111","icon":"#111"}}"##).unwrap().remove(0);
        assert_eq!(theme.contrast_ratio("text", "background"), Some(1.0));
        assert!(
            theme
                .accessibility_diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.contains("below 4.5"))
        );
        assert_eq!(theme.color("text", "#fff"), "#11111180");
        theme.apply_style_overrides(
            serde_json::json!({"text":null,"future":{"a":[1,2]}})
                .as_object()
                .unwrap(),
        );
        assert!(theme.style["text"].is_null());
        assert_eq!(theme.color("text", "#fff"), "#fff");
        assert!(
            theme
                .accessibility_diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.contains("sparse"))
        );
        for base in [Theme::dark(), Theme::light()] {
            for key in [
                "icon.accent",
                "icon.disabled",
                "text.placeholder",
                "title_bar.inactive_background",
                "ghost_element.active",
                "error.background",
                "scrollbar.track.background",
            ] {
                assert!(Rgba::parse(&base.resolved_color(key)).is_some());
            }
            assert!(base.contrast_ratio("text", "panel.background").unwrap() >= 4.5);
        }
    }
    #[test]
    fn high_contrast_variants_reach_aaa_text_and_strong_outlines() {
        for (theme, base) in [
            (Theme::high_contrast_dark(), Theme::dark()),
            (Theme::high_contrast_light(), Theme::light()),
        ] {
            let name = &theme.name;
            assert_eq!(theme.appearance, base.appearance);
            // Same roles as the palette it varies, so nothing falls back.
            for key in base.colors.keys() {
                assert!(theme.colors.contains_key(key), "{name}: {key}");
            }
            let c = |key: &str| Rgba::parse(&theme.colors[key]).unwrap();
            for surface in [
                "background",
                "panel.background",
                "elevated_surface.background",
                "toolbar.background",
                "status_bar.background",
                "shadowroom.canvas",
            ] {
                let s = c(surface);
                let selected = c("ghost_element.selected").composite_over(s);
                for text in ["text", "text.muted"] {
                    assert!(
                        c(text).contrast_ratio(s) >= 7.0,
                        "{name}: {text} on {surface}"
                    );
                    assert!(
                        c(text).contrast_ratio(selected) >= 7.0,
                        "{name}: {text} on selected {surface}"
                    );
                }
                for key in ["text.accent", "error", "success", "warning"] {
                    assert!(
                        c(key).contrast_ratio(s) >= 4.5,
                        "{name}: {key} on {surface}"
                    );
                }
                for key in [
                    "border",
                    "border.variant",
                    "shadowroom.control_border",
                    "shadowroom.focus_ring",
                    "icon.muted",
                ] {
                    assert!(
                        c(key).contrast_ratio(s) >= 3.0,
                        "{name}: {key} on {surface}"
                    );
                }
            }
            // The high-contrast palette is at least as strong as its base.
            for (fg, bg) in [
                ("text.muted", "panel.background"),
                ("border", "panel.background"),
                ("shadowroom.control_border", "elevated_surface.background"),
            ] {
                assert!(
                    theme.contrast_ratio(fg, bg).unwrap() > base.contrast_ratio(fg, bg).unwrap(),
                    "{name}: {fg} on {bg}"
                );
            }
        }
    }
    #[test]
    fn imports_family_losslessly_with_optional_values() {
        let family = r##"{ // comment
            "name":"Example", "author":"A", "themes":[{
            "name":"Cool", "appearance":"dark", "style":{
                "background":"#1238", "text":null,
                "syntax":{"comment":{"color":"#ABCDEF80","font_style":"italic"}},
                "players":[{"cursor":"#fff"}], "future":42,
                "url":"https://example.org//theme",},},],}"##;
        let themes = Theme::from_zed_json(family).unwrap();
        let t = &themes[0];
        assert_eq!(t.color("background", "#000"), "#1238");
        assert_eq!(t.color("text", "#fff"), "#fff");
        assert!(t.style["text"].is_null());
        assert_eq!(t.style["syntax"]["comment"]["font_style"], "italic");
        assert_eq!(t.style["future"], 42);
        assert_eq!(t.style["url"], "https://example.org//theme");
        assert_eq!(t.author, "A");
    }
    #[test]
    fn prepared_colors_preserve_workspace_fallback_precedence_and_are_snapshots() {
        let mut theme = Theme::dark();
        let mut base = Theme::light();
        theme.colors.insert("text".into(), "unsupported".into());
        base.colors.insert("invalid".into(), "unsupported".into());
        let roles = [
            ("text", "#123"),
            ("missing", "#1234"),
            ("invalid", "#fff"),
            ("background", "#fff"),
        ];
        let prepared = PreparedColors::new(&theme, &base, roles);
        for (i, (key, fallback)) in roles.into_iter().enumerate() {
            let selected = theme
                .colors
                .get(key)
                .or_else(|| base.colors.get(key))
                .map(String::as_str)
                .unwrap_or(fallback);
            let expected = Rgba::parse(selected)
                .or_else(|| base.colors.get(key).and_then(|c| Rgba::parse(c)))
                .unwrap_or(Rgba {
                    r: 128,
                    g: 128,
                    b: 128,
                    a: 255,
                });
            assert_eq!(prepared.get(i), expected);
        }
        let old = prepared.get(3);
        theme.colors.insert("background".into(), "#123".into());
        assert_eq!(prepared.get(3), old);
        assert_ne!(PreparedColors::new(&theme, &base, roles).get(3), old);
    }
    #[test]
    #[ignore]
    fn bench_theme_colors() {
        let theme = Theme::dark();
        let began = std::time::Instant::now();
        for _ in 0..1_000_000 {
            std::hint::black_box(theme.color_rgba(
                std::hint::black_box("panel.background"),
                Rgba {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                },
            ));
        }
        eprintln!("theme lookup and parse 1m {:?}", began.elapsed());
        let palette = PreparedColors::new(&theme, &Theme::dark(), [("panel.background", "#000")]);
        let began = std::time::Instant::now();
        for _ in 0..1_000_000 {
            std::hint::black_box(std::hint::black_box(&palette).get(0));
        }
        eprintln!("prepared palette 1m {:?}", began.elapsed());
    }
    #[test]
    fn colors_preserve_alpha_and_reject_bad_input() {
        assert_eq!(Rgba::parse("#1234").unwrap().to_hex(), "#11223344");
        assert_eq!(Rgba::parse("#AABBCC80").unwrap().a, 128);
        assert_eq!(Rgba::parse("#fff").unwrap().a, 255);
        assert!(Rgba::parse("#☃fff").is_none());
        assert!(Rgba::parse("#12xz").is_none());
        assert_eq!(
            Rgba::parse("#ff000080")
                .unwrap()
                .composite_over(Rgba::parse("#000").unwrap()),
            Rgba {
                r: 128,
                g: 0,
                b: 0,
                a: 255
            }
        );
    }
    #[test]
    fn discovery_is_deterministic_and_reports_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let extension = dir.path().join("installed/example/themes");
        let local = dir.path().join("themes");
        fs::create_dir_all(&extension).unwrap();
        fs::create_dir_all(&local).unwrap();
        fs::write(
            extension.join("one.json"),
            r##"{"name":"One","style":{"text":"#fff"}}"##,
        )
        .unwrap();
        fs::write(
            local.join("one.json"),
            r##"{"name":"One","style":{"text":"#000"}}"##,
        )
        .unwrap();
        fs::write(local.join("broken.json"), "bad").unwrap();
        let result = discover_themes_in(&[dir.path().join("installed"), local]);
        assert_eq!(result.themes.iter().filter(|t| t.name == "One").count(), 1);
        assert_eq!(
            result
                .themes
                .iter()
                .find(|t| t.name == "One")
                .unwrap()
                .color("text", ""),
            "#000"
        );
        assert_eq!(result.diagnostics.len(), 1);
    }
    #[test]
    fn malformed_families_return_errors() {
        for json in [
            "{}",
            "[]",
            "{\"themes\":{}}",
            "/* incomplete",
            "{\"themes\":[]}",
        ] {
            assert!(Theme::from_zed_json(json).is_err());
        }
    }
}

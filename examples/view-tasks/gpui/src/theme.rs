//! Colors and sizes, read from autumn-ui's `tokens.css`.
//!
//! The web and this client read the same file, so a token changed there
//! changes both. A token this client cannot read falls back to the light
//! value it had when the client was written, and its name is kept in
//! [`Theme::missing`] so the window can say so.

use autumn_ui::tokens::inspect::{self, Scheme};

/// One CSS pixel per rem unit at the browser default, 16px.
pub const REM_PX: f32 = 16.0;

/// A space step in pixels.
#[must_use]
pub const fn space(step: autumn_view::Space) -> f32 {
    step.rem() * REM_PX
}

/// The colors and sizes the renderer draws with.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// `--bg`: the window background.
    pub bg: u32,
    /// `--surface`: cards and secondary buttons.
    pub surface: u32,
    /// `--surface-muted`: hover fill and empty states.
    pub surface_muted: u32,
    /// `--text`.
    pub text: u32,
    /// `--text-muted`.
    pub text_muted: u32,
    /// `--border`: card and empty-state borders.
    pub border: u32,
    /// `--control-border`: the secondary button's border.
    pub control_border: u32,
    /// `--primary`: the primary button and links.
    pub primary: u32,
    /// `--primary-hover`.
    pub primary_hover: u32,
    /// `--on-primary`: text on a primary fill.
    pub on_primary: u32,
    /// `--danger`: the destructive button and error panels.
    pub danger: u32,
    /// `--danger-hover`.
    pub danger_hover: u32,
    /// `--danger-light`: the error panel's fill.
    pub danger_light: u32,
    /// `--on-danger`: text on a danger fill.
    pub on_danger: u32,
    /// `--radius`, in pixels.
    pub radius: f32,
    /// `--font-size-sm`, in pixels: buttons and footers.
    pub font_sm: f32,
    /// `--font-size-md`, in pixels: body text.
    pub font_md: f32,
    /// `--font-size-lg`, in pixels: card and empty-state titles.
    pub font_lg: f32,
    /// `--font-family`, split into its families, in order.
    pub font_families: Vec<String>,
    /// The font family the window draws with, once [`pick_font`] found one
    /// of [`Self::font_families`] installed. `None` keeps GPUI's default.
    pub font: Option<String>,
    /// The tokens that were missing or unreadable, so a fallback drew them.
    pub missing: Vec<&'static str>,
}

impl Theme {
    /// The theme for `scheme`, read from autumn-ui's `tokens.css`.
    #[must_use]
    pub fn load(scheme: Scheme) -> Self {
        let declarations = inspect::declarations(inspect::main_block());
        Self::from_lookup(
            |name| inspect::color(name, scheme),
            |name| {
                declarations
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, value)| (*value).to_owned())
            },
        )
    }

    /// The theme `color` and `value` give. Each returns a token's value by
    /// its name, with the leading `--`, or `None`. A color is `#rrggbb`. A
    /// length is `<n>rem`, `<n>px` or `var(--other)`. `--font-family` is a
    /// CSS family list.
    #[must_use]
    pub fn from_lookup(
        color: impl Fn(&str) -> Option<String>,
        value: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let length = value;
        let mut missing = Vec::new();
        let mut c = |name: &'static str, fallback: u32| {
            color(name)
                .as_deref()
                .and_then(parse_hex)
                .unwrap_or_else(|| {
                    missing.push(name);
                    fallback
                })
        };
        let bg = c("--bg", 0xf9_fa_fb);
        let surface = c("--surface", 0xff_ff_ff);
        let surface_muted = c("--surface-muted", 0xf1_f5_f9);
        let text = c("--text", 0x11_18_27);
        let text_muted = c("--text-muted", 0x66_6e_7b);
        let border = c("--border", 0xe5_e7_eb);
        let control_border = c("--control-border", 0x84_8b_98);
        let primary = c("--primary", 0x7c_3a_ed);
        let primary_hover = c("--primary-hover", 0x6d_28_d9);
        let on_primary = c("--on-primary", 0xff_ff_ff);
        let danger = c("--danger", 0xdc_26_26);
        let danger_hover = c("--danger-hover", 0xb9_1c_1c);
        let danger_light = c("--danger-light", 0xfe_e2_e2);
        let on_danger = c("--on-danger", 0xff_ff_ff);

        let mut l = |name: &'static str, fallback: f32| {
            resolve_length(name, &length).unwrap_or_else(|| {
                missing.push(name);
                fallback
            })
        };
        let radius = l("--radius", 8.0);
        let font_sm = l("--font-size-sm", 14.0);
        let font_md = l("--font-size-md", 16.0);
        let font_lg = l("--font-size-lg", 18.0);
        let font_families =
            length("--font-family").map_or_else(Vec::new, |value| font_families(&value));
        if font_families.is_empty() {
            missing.push("--font-family");
        }

        Self {
            bg,
            surface,
            surface_muted,
            text,
            text_muted,
            border,
            control_border,
            primary,
            primary_hover,
            on_primary,
            danger,
            danger_hover,
            danger_light,
            on_danger,
            radius,
            font_sm,
            font_md,
            font_lg,
            font_families,
            font: None,
            missing,
        }
    }

    /// The color of a token named as [`autumn_view::Tone::color_token`] names
    /// it, without the leading `--`. An unknown name gets `--text`.
    #[must_use]
    pub fn tone(&self, token: &str) -> u32 {
        match token {
            "text-muted" => self.text_muted,
            _ => self.text,
        }
    }
}

/// CSS generic families. The platform maps each to a real family; this
/// client asks [`pick_font`]'s resolver to do the same.
const GENERIC_FAMILIES: &[&str] = &[
    "system-ui",
    "-apple-system",
    "BlinkMacSystemFont",
    "ui-sans-serif",
    "sans-serif",
];

/// The families of a CSS `font-family` value, in order, without quotes.
#[must_use]
pub fn font_families(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|family| family.trim().trim_matches(['"', '\'']).trim())
        .filter(|family| !family.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The first of `families` that is installed, as `installed` spells it. A
/// generic family is first turned into a real one by `resolve_generic`; one
/// it cannot resolve is skipped.
#[must_use]
pub fn pick_font(
    families: &[String],
    installed: &[String],
    resolve_generic: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    families.iter().find_map(|family| {
        let name = if GENERIC_FAMILIES
            .iter()
            .any(|g| g.eq_ignore_ascii_case(family))
        {
            resolve_generic(family)?
        } else {
            family.clone()
        };
        installed
            .iter()
            .find(|font| font.eq_ignore_ascii_case(&name))
            .cloned()
    })
}

/// The family fontconfig gives for a generic family, as a browser on Linux
/// asks it. `None` where fontconfig is not installed or has no answer.
#[must_use]
pub fn fontconfig_family(generic: &str) -> Option<String> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", generic])
        .output()
        .ok()?;
    let family = String::from_utf8(output.stdout).ok()?;
    let family = family.trim();
    (output.status.success() && !family.is_empty()).then(|| family.to_owned())
}

/// `#rrggbb` as `0xrrggbb`. Anything else is `None`: a short `#rgb`, a name,
/// `rgb()`, or a value with an alpha channel.
#[must_use]
pub fn parse_hex(value: &str) -> Option<u32> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// A length in pixels: `<n>rem` (at [`REM_PX`]), `<n>px`, or `var(--other)`
/// followed one step. A chain longer than that, or anything else, is `None`.
#[must_use]
pub fn parse_length(value: &str) -> Option<f32> {
    let value = value.trim();
    let (number, scale) = match value.strip_suffix("rem") {
        Some(n) => (n, REM_PX),
        None => (value.strip_suffix("px")?, 1.0),
    };
    let n: f32 = number.trim().parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n * scale)
}

fn resolve_length(name: &str, lookup: &impl Fn(&str) -> Option<String>) -> Option<f32> {
    let value = lookup(name)?;
    if let Some(inner) = value
        .trim()
        .strip_prefix("var(")
        .and_then(|v| v.strip_suffix(')'))
    {
        return parse_length(&lookup(inner.trim())?);
    }
    parse_length(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_colors_parse() {
        assert_eq!(parse_hex("#7c3aed"), Some(0x7c_3a_ed));
        assert_eq!(parse_hex(" #FFFFFF "), Some(0xff_ff_ff));
        assert_eq!(parse_hex("#000000"), Some(0));
    }

    #[test]
    fn other_color_forms_are_refused() {
        for value in [
            "",
            "#",
            "#fff",
            "#7c3aedff",
            "7c3aed",
            "#7c3aeg",
            "red",
            "rgb(0 0 0)",
            "#+12345",
        ] {
            assert_eq!(parse_hex(value), None, "{value:?}");
        }
    }

    #[test]
    fn lengths_parse_in_rem_and_px() {
        assert_eq!(parse_length("0.5rem"), Some(8.0));
        assert_eq!(parse_length("1.125rem"), Some(18.0));
        assert_eq!(parse_length("12px"), Some(12.0));
        for value in [
            "",
            "1em",
            "-1rem",
            "NaNrem",
            "infpx",
            "var(--x)",
            "calc(1rem)",
        ] {
            assert_eq!(parse_length(value), None, "{value:?}");
        }
    }

    #[test]
    fn the_real_tokens_load_with_nothing_missing() {
        for scheme in Scheme::BOTH {
            let theme = Theme::load(scheme);
            assert!(theme.missing.is_empty(), "{scheme:?}: {:?}", theme.missing);
        }
        let light = Theme::load(Scheme::Light);
        assert_eq!(light.primary, 0x7c_3a_ed);
        assert_eq!(light.text, 0x11_18_27);
        // `--radius` is `var(--radius-md)`, which is 0.5rem.
        assert!((light.radius - 8.0).abs() < f32::EPSILON);
        assert_ne!(Theme::load(Scheme::Dark).bg, light.bg);
    }

    #[test]
    fn a_missing_or_bad_token_falls_back_and_is_named() {
        let theme = Theme::from_lookup(
            |name| match name {
                "--primary" => Some("not a color".to_owned()),
                "--bg" => None,
                _ => Some("#123456".to_owned()),
            },
            |name| match name {
                "--radius" => Some("var(--nowhere)".to_owned()),
                "--nowhere" | "--font-family" => None,
                _ => Some("1rem".to_owned()),
            },
        );
        assert_eq!(theme.primary, 0x7c_3a_ed);
        assert_eq!(theme.bg, 0xf9_fa_fb);
        assert_eq!(theme.text, 0x12_34_56);
        assert!((theme.radius - 8.0).abs() < f32::EPSILON);
        assert!((theme.font_sm - 16.0).abs() < f32::EPSILON);
        assert_eq!(
            theme.missing,
            ["--bg", "--primary", "--radius", "--font-family"]
        );
    }

    #[test]
    fn font_family_lists_split_and_unquote() {
        assert_eq!(
            font_families(r#"system-ui, -apple-system, "Segoe UI", 'Noto Sans', sans-serif"#),
            [
                "system-ui",
                "-apple-system",
                "Segoe UI",
                "Noto Sans",
                "sans-serif"
            ]
        );
        assert!(font_families(" , ").is_empty());
        assert_eq!(
            Theme::load(Scheme::Light).font_families,
            ["system-ui", "-apple-system", "sans-serif"]
        );
    }

    #[test]
    fn pick_font_takes_the_first_installed_family() {
        let installed: Vec<String> = ["DejaVu Sans", "Inter", "Noto Sans"]
            .map(str::to_owned)
            .to_vec();
        let families = font_families("Segoe UI, noto sans, Inter");
        assert_eq!(
            pick_font(&families, &installed, |_| None).as_deref(),
            Some("Noto Sans")
        );
    }

    #[test]
    fn pick_font_resolves_generic_families_and_skips_unresolved_ones() {
        let installed: Vec<String> = vec!["Inter".to_owned()];
        let families = font_families("system-ui, -apple-system, sans-serif");
        // Only `sans-serif` resolves, as on a Linux box without a
        // `system-ui` alias.
        let resolve = |g: &str| (g == "sans-serif").then(|| "Inter".to_owned());
        assert_eq!(
            pick_font(&families, &installed, resolve).as_deref(),
            Some("Inter")
        );
        assert_eq!(pick_font(&families, &installed, |_| None), None);
        // A resolved family that is not installed is skipped too.
        let elsewhere = |_: &str| Some("Helvetica".to_owned());
        assert_eq!(pick_font(&families, &installed, elsewhere), None);
    }

    #[test]
    fn tone_tokens_map_to_their_colors() {
        let theme = Theme::load(Scheme::Light);
        assert_eq!(
            theme.tone(autumn_view::Tone::Muted.color_token()),
            theme.text_muted
        );
        assert_eq!(
            theme.tone(autumn_view::Tone::Default.color_token()),
            theme.text
        );
        assert_eq!(theme.tone("unknown"), theme.text);
    }
}

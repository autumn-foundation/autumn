//! Colors and sizes, from autumn-ui's design token table.
//!
//! `autumn_ui::tokens::table` also writes the web's `tokens.css`, so a token
//! changed there changes both. The values are Rust constants: this client
//! parses no CSS, and a token it draws with cannot be missing.

use autumn_ui::tokens::inspect::Scheme;
use autumn_ui::tokens::table::{Color, FontFamily, FontSize, Length, Radius};

/// Pixels per rem: the browser default.
pub const REM_PX: f32 = Length::ROOT_PX;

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
    /// `--warning-text`: text about a state that needs a look.
    pub warning_text: u32,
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
    /// The families of `--font-family`, in order.
    pub font_families: &'static [&'static str],
    /// The font family the window draws with, once [`pick_font`] found one
    /// of [`Self::font_families`] installed. `None` keeps GPUI's default.
    pub font: Option<String>,
    /// The families of `--font-mono`, in order.
    pub mono_families: &'static [&'static str],
    /// The same for code. `None` keeps [`Self::font`].
    pub mono: Option<String>,
}

impl Theme {
    /// The theme for `scheme`.
    #[must_use]
    pub const fn load(scheme: Scheme) -> Self {
        const fn color(color: Color, scheme: Scheme) -> u32 {
            color.in_scheme(scheme).to_u32()
        }
        Self {
            bg: color(Color::Bg, scheme),
            surface: color(Color::Surface, scheme),
            surface_muted: color(Color::SurfaceMuted, scheme),
            text: color(Color::Text, scheme),
            text_muted: color(Color::TextMuted, scheme),
            warning_text: color(Color::WarningText, scheme),
            border: color(Color::Border, scheme),
            control_border: color(Color::ControlBorder, scheme),
            primary: color(Color::Primary, scheme),
            primary_hover: color(Color::PrimaryHover, scheme),
            on_primary: color(Color::OnPrimary, scheme),
            danger: color(Color::Danger, scheme),
            danger_hover: color(Color::DangerHover, scheme),
            danger_light: color(Color::DangerLight, scheme),
            on_danger: color(Color::OnDanger, scheme),
            radius: Radius::DEFAULT.value().px(),
            font_sm: FontSize::Sm.value().px(),
            font_md: FontSize::Md.value().px(),
            font_lg: FontSize::Lg.value().px(),
            font_families: FontFamily::Sans.value().0,
            font: None,
            mono_families: FontFamily::Mono.value().0,
            mono: None,
        }
    }

    /// The color of a token named as [`autumn_view::Tone::color_token`] names
    /// it, without the leading `--`. An unknown name gets `--text`.
    #[must_use]
    pub fn tone(&self, token: &str) -> u32 {
        match token {
            "text-muted" => self.text_muted,
            "warning-text" => self.warning_text,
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
    "monospace",
];

/// The first of `families` that is installed, as `installed` spells it. A
/// generic family is first turned into a real one by `resolve_generic`; one
/// it cannot resolve is skipped.
#[must_use]
pub fn pick_font(
    families: &[&str],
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
            (*family).to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use autumn_ui::tokens::table::Space;

    #[test]
    fn the_theme_is_the_token_table() {
        let light = Theme::load(Scheme::Light);
        assert_eq!(light.primary, 0x7c_3a_ed);
        assert_eq!(light.text, 0x11_18_27);
        assert_eq!(Theme::load(Scheme::Dark).bg, 0x0f_11_17);
        for (px, expected) in [
            (light.radius, 8.0),
            (light.font_sm, 14.0),
            (light.font_md, 16.0),
            (light.font_lg, 18.0),
        ] {
            assert!((px - expected).abs() < f32::EPSILON, "{px} != {expected}");
        }
        assert_eq!(
            light.font_families,
            ["system-ui", "-apple-system", "sans-serif"]
        );
    }

    #[test]
    fn code_takes_a_fixed_width_family() {
        let families = Theme::load(Scheme::Light).mono_families;
        let installed = ["DejaVu Sans", "DejaVu Sans Mono"].map(str::to_owned);
        // `fc-match` answers a name it does not know with a sans family, so
        // only `monospace` may be asked.
        let resolve = |generic: &str| {
            Some(
                if generic == "monospace" {
                    "DejaVu Sans Mono"
                } else {
                    "DejaVu Sans"
                }
                .to_owned(),
            )
        };
        assert_eq!(
            pick_font(families, &installed, resolve).as_deref(),
            Some("DejaVu Sans Mono")
        );
    }

    /// autumn-view's core cannot name the table, so it repeats the lengths.
    #[test]
    fn a_space_step_is_the_token_it_names() {
        for step in autumn_view::Space::ALL {
            let Some(var) = step.css_var() else {
                continue;
            };
            let token = Space::ALL
                .iter()
                .find(|token| token.css_var() == var)
                .unwrap_or_else(|| panic!("{var} is not in the table"));
            assert!((space(step) - token.value().px()).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn pick_font_takes_the_first_installed_family() {
        let installed: Vec<String> = ["DejaVu Sans", "Inter", "Noto Sans"]
            .map(str::to_owned)
            .to_vec();
        let families = ["Segoe UI", "noto sans", "Inter"];
        assert_eq!(
            pick_font(&families, &installed, |_| None).as_deref(),
            Some("Noto Sans")
        );
    }

    #[test]
    fn pick_font_resolves_generic_families_and_skips_unresolved_ones() {
        let installed: Vec<String> = vec!["Inter".to_owned()];
        let families = ["system-ui", "-apple-system", "sans-serif"];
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
        assert_eq!(
            theme.tone(autumn_view::Tone::Warning.color_token()),
            theme.warning_text
        );
        assert_ne!(theme.warning_text, theme.text);
        assert_eq!(theme.tone("unknown"), theme.text);
    }
}

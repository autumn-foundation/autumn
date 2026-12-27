//! The design tokens as Rust values: the source of `tokens.css`.
//!
//! Each scale is an enum. [`css`] writes the stylesheet from them, and a
//! native renderer reads the same values with no CSS parser. To change a
//! token, change it here, then write `tokens.css` again:
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test -p autumn-ui --test tokens_css
//! ```
//!
//! ```
//! use autumn_ui::tokens::inspect::Scheme;
//! use autumn_ui::tokens::table::{Color, Radius};
//!
//! assert_eq!(Color::Primary.css_var(), "--primary");
//! assert_eq!(Color::Primary.in_scheme(Scheme::Dark).to_string(), "#a78bfa");
//! assert_eq!(Radius::DEFAULT.value().px(), 8.0);
//! ```

use std::fmt::{self, Display, Write as _};

use super::inspect::Scheme;
use crate::theme::{Density, Theme};

/// An opaque sRGB color. It displays as CSS `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(u32);

impl Rgb {
    /// The color `0xrrggbb`.
    ///
    /// # Panics
    ///
    /// When `hex` has more than 24 bits. In a `const` that is a compile
    /// error.
    #[must_use]
    pub const fn new(hex: u32) -> Self {
        assert!(hex <= 0x00ff_ffff, "a color is 0xrrggbb");
        Self(hex)
    }

    /// The color as `0xrrggbb`.
    #[must_use]
    pub const fn to_u32(self) -> u32 {
        self.0
    }
}

impl Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:06x}", self.0)
    }
}

/// A color in each scheme. It displays as CSS `light-dark(#…, #…)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LightDark {
    /// The color in the light scheme.
    pub light: Rgb,
    /// The color in the dark scheme.
    pub dark: Rgb,
}

impl Display for LightDark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "light-dark({}, {})", self.light, self.dark)
    }
}

/// A length. It displays as CSS, such as `0.5rem`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    /// A multiple of the root font size.
    Rem(f32),
    /// CSS pixels.
    Px(f32),
}

impl Length {
    /// The browser's default root font size, in pixels.
    pub const ROOT_PX: f32 = 16.0;

    /// The length in pixels, at a root font size of [`Self::ROOT_PX`].
    #[must_use]
    pub const fn px(self) -> f32 {
        match self {
            Self::Rem(n) => n * Self::ROOT_PX,
            Self::Px(n) => n,
        }
    }
}

impl Display for Length {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rem(n) => write!(f, "{n}rem"),
            Self::Px(n) => write!(f, "{n}px"),
        }
    }
}

/// A list of font families, best first. It displays as a CSS `font-family`
/// value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Families(pub &'static [&'static str]);

impl Display for Families {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join(", "))
    }
}

/// An enum with one variant for each token of a scale: its CSS name and its
/// value.
macro_rules! tokens {
    (
        $(#[$meta:meta])*
        $Name:ident: $Value:ty {
            $( $(#[$doc:meta])* $Variant:ident = $css:literal, $value:expr; )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $Name {
            $( $(#[$doc])* $Variant, )+
        }

        impl $Name {
            /// Every token of the scale, in `tokens.css` order.
            pub const ALL: &'static [Self] = &[$(Self::$Variant),+];

            /// The custom property in `tokens.css`, with the leading `--`.
            #[must_use]
            pub const fn css_var(self) -> &'static str {
                match self {
                    $( Self::$Variant => $css, )+
                }
            }

            /// The token's value.
            #[must_use]
            pub const fn value(self) -> $Value {
                match self {
                    $( Self::$Variant => const { $value }, )+
                }
            }
        }
    };
}

/// A color pair, light then dark, each `0xrrggbb`.
const fn pair(light: u32, dark: u32) -> LightDark {
    LightDark {
        light: Rgb::new(light),
        dark: Rgb::new(dark),
    }
}

tokens! {
    /// The colors.
    Color: LightDark {
        /// The page background.
        Bg = "--bg", pair(0xf9_fa_fb, 0x0f_11_17);
        /// Cards and panels.
        Surface = "--surface", pair(0xff_ff_ff, 0x18_1b_24);
        /// A quiet fill: hover, table heads, empty states.
        SurfaceMuted = "--surface-muted", pair(0xf1_f5_f9, 0x26_2a_38);
        /// Body text.
        Text = "--text", pair(0x11_18_27, 0xe6_e8_ef);
        /// Secondary text.
        TextMuted = "--text-muted", pair(0x66_6e_7b, 0xa1_a7_b8);
        /// A decorative border.
        Border = "--border", pair(0xe5_e7_eb, 0x36_3c_50);
        /// The border of a text input: 3:1 on every surface.
        ControlBorder = "--control-border", pair(0x84_8b_98, 0x70_77_8e);
        /// The accent: main buttons and links.
        Primary = "--primary", pair(0x7c_3a_ed, 0xa7_8b_fa);
        /// The accent under the pointer.
        PrimaryHover = "--primary-hover", pair(0x6d_28_d9, 0xc4_b5_fd);
        /// A tint of the accent.
        PrimaryLight = "--primary-light", pair(0xed_e9_fe, 0x2e_1f_5c);
        /// Text on a `--primary` fill.
        OnPrimary = "--on-primary", pair(0xff_ff_ff, 0x1a_10_33);
        /// Destructive actions and errors.
        Danger = "--danger", pair(0xdc_26_26, 0xf8_71_71);
        /// A destructive action under the pointer, and error text on a tint.
        DangerHover = "--danger-hover", pair(0xb9_1c_1c, 0xfc_a5_a5);
        /// A tint of the danger color.
        DangerLight = "--danger-light", pair(0xfe_e2_e2, 0x3f_15_18);
        /// Text on a `--danger` fill.
        OnDanger = "--on-danger", pair(0xff_ff_ff, 0x2a_0a_0a);
        /// A success mark.
        Success = "--success", pair(0x05_96_69, 0x34_d3_99);
        /// A tint of the success color.
        SuccessLight = "--success-light", pair(0xec_fd_f5, 0x0f_2e_24);
        /// Success text.
        SuccessText = "--success-text", pair(0x06_5f_46, 0x6e_e7_b7);
        /// A warning mark.
        Warning = "--warning", pair(0xd9_77_06, 0xfb_bf_24);
        /// A tint of the warning color.
        WarningLight = "--warning-light", pair(0xff_fb_eb, 0x33_26_0a);
        /// Warning text.
        WarningText = "--warning-text", pair(0x92_40_0e, 0xfc_d3_4d);
        /// Information text and marks.
        Info = "--info", pair(0x1e_3a_8a, 0x93_c5_fd);
        /// A tint of the information color.
        InfoLight = "--info-light", pair(0xef_f6_ff, 0x17_20_36);
    }
}

impl Color {
    /// The color in `scheme`.
    #[must_use]
    pub const fn in_scheme(self, scheme: Scheme) -> Rgb {
        let LightDark { light, dark } = self.value();
        match scheme {
            Scheme::Light => light,
            Scheme::Dark => dark,
        }
    }
}

/// One layer of [`SHADOW`]: black, straight down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowLayer {
    /// The offset down.
    pub y: Length,
    /// The blur radius.
    pub blur: Length,
    /// The opacity in the light scheme, in percent.
    pub light_percent: u8,
    /// The opacity in the dark scheme, in percent.
    pub dark_percent: u8,
}

/// `--shadow`: the shadow of a raised surface.
pub const SHADOW: [ShadowLayer; 2] = [
    ShadowLayer {
        y: Length::Px(1.0),
        blur: Length::Px(3.0),
        light_percent: 10,
        dark_percent: 50,
    },
    ShadowLayer {
        y: Length::Px(1.0),
        blur: Length::Px(2.0),
        light_percent: 6,
        dark_percent: 30,
    },
];

tokens! {
    /// The font stacks.
    FontFamily: Families {
        /// Text.
        Sans = "--font-family", Families(&["system-ui", "-apple-system", "sans-serif"]);
        /// Code.
        Mono = "--font-mono", Families(&["ui-monospace", "SFMono-Regular", "Menlo", "monospace"]);
    }
}

tokens! {
    /// The type scale.
    FontSize: Length {
        /// Extra small.
        Xs = "--font-size-xs", Length::Rem(0.75);
        /// Small: buttons, captions and footers.
        Sm = "--font-size-sm", Length::Rem(0.875);
        /// Body text.
        Md = "--font-size-md", Length::Rem(1.0);
        /// Large: a card title.
        Lg = "--font-size-lg", Length::Rem(1.125);
        /// Extra large.
        Xl = "--font-size-xl", Length::Rem(1.25);
        /// The largest size.
        Xxl = "--font-size-2xl", Length::Rem(1.5);
    }
}

tokens! {
    /// The line heights, as a multiple of the font size.
    LineHeight: f32 {
        /// Headings.
        Tight = "--line-height-tight", 1.25;
        /// Body text.
        Normal = "--line-height-normal", 1.5;
    }
}

tokens! {
    /// The font weights.
    FontWeight: u16 {
        /// Body text.
        Normal = "--font-weight-normal", 400;
        /// Medium.
        Medium = "--font-weight-medium", 500;
        /// Semibold.
        Semibold = "--font-weight-semibold", 600;
        /// Bold.
        Bold = "--font-weight-bold", 700;
    }
}

tokens! {
    /// The corner radii.
    Radius: Length {
        /// Small.
        Sm = "--radius-sm", Length::Rem(0.25);
        /// Medium.
        Md = "--radius-md", Length::Rem(0.5);
        /// Large.
        Lg = "--radius-lg", Length::Rem(0.75);
        /// A pill or a circle.
        Full = "--radius-full", Length::Px(9999.0);
    }
}

impl Radius {
    /// The default control radius, `--radius`.
    pub const DEFAULT: Self = Self::Md;
}

tokens! {
    /// The stacking order.
    ZIndex: u16 {
        /// A menu.
        Dropdown = "--z-dropdown", 50;
        /// A sticky header.
        Sticky = "--z-sticky", 100;
        /// A banner across the page.
        Banner = "--z-banner", 1000;
        /// A toast.
        Toast = "--z-toast", 1100;
        /// A tooltip.
        Tooltip = "--z-tooltip", 1200;
    }
}

tokens! {
    /// The breakpoints. In CSS they are for reference only: `@media` cannot
    /// read `var()`.
    Breakpoint: Length {
        /// Small.
        Sm = "--breakpoint-sm", Length::Px(640.0);
        /// Medium.
        Md = "--breakpoint-md", Length::Px(768.0);
        /// Large.
        Lg = "--breakpoint-lg", Length::Px(1024.0);
        /// Extra large.
        Xl = "--breakpoint-xl", Length::Px(1280.0);
    }
}

tokens! {
    /// The space scale, at comfortable density. The number is the size in
    /// quarters of a rem. [`Density::scale`] multiplies it.
    Space: Length {
        /// 0.25 rem.
        S1 = "--space-1", Length::Rem(0.25);
        /// 0.5 rem.
        S2 = "--space-2", Length::Rem(0.5);
        /// 0.75 rem.
        S3 = "--space-3", Length::Rem(0.75);
        /// 1 rem.
        S4 = "--space-4", Length::Rem(1.0);
        /// 1.25 rem.
        S5 = "--space-5", Length::Rem(1.25);
        /// 1.5 rem.
        S6 = "--space-6", Length::Rem(1.5);
        /// 2 rem.
        S8 = "--space-8", Length::Rem(2.0);
    }
}

impl Density {
    /// `--density-scale`: what the [`Space`] tokens are multiplied by.
    #[must_use]
    pub const fn scale(self) -> f32 {
        match self {
            Self::Compact => 0.75,
            Self::Comfortable => 1.0,
            Self::Spacious => 1.25,
        }
    }
}

/// The value of `--shadow`. `alpha` writes the color of a layer.
fn shadow(alpha: impl Fn(&ShadowLayer) -> String) -> String {
    SHADOW
        .iter()
        .map(|layer| format!("0 {} {} {}", layer.y, layer.blur, alpha(layer)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Black at `percent` opacity.
fn black(percent: u8) -> String {
    format!("rgb(0 0 0 / {percent}%)")
}

/// The stylesheet being written. A write to a `String` cannot fail.
struct Css(String);

impl Css {
    fn text(&mut self, text: &str) {
        self.0.push_str(text);
    }

    /// One declaration in the main `:root` block.
    fn declare(&mut self, name: &str, value: impl Display) {
        let _ = writeln!(self.0, "    {name}: {value};");
    }

    /// One declaration in the fallback `:root` block.
    fn fall_back(&mut self, name: &str, value: impl Display) {
        let _ = writeln!(self.0, "        {name}: {value};");
    }
}

/// `tokens.css`, written from the tables in this module.
///
/// [`TOKENS_CSS`](super::TOKENS_CSS) is the committed copy. Use that one: a
/// test holds the two equal.
#[must_use]
pub fn css() -> String {
    let mut css = Css(String::new());
    main_block(&mut css);
    space_and_attributes(&mut css);
    fallback(&mut css);
    css.0
}

fn main_block(css: &mut Css) {
    css.text(
        "/* Autumn design tokens v2 (#3396).
   Colors: light-dark(<light>, <dark>). The OS selects the scheme.
   data-theme=\"light|dark\" overrides it on any element. */
:root {
    color-scheme: light dark;

",
    );
    for &color in Color::ALL {
        if color == Color::ControlBorder {
            css.text(
                "    /* A text input's only boundary: 3:1 on every surface (WCAG 1.4.11). */\n",
            );
        }
        css.declare(color.css_var(), color.value());
    }

    css.text("\n");
    css.declare(
        "--shadow",
        shadow(|layer| {
            format!(
                "light-dark({}, {})",
                black(layer.light_percent),
                black(layer.dark_percent)
            )
        }),
    );

    css.text("\n    /* Type scale. */\n");
    for &family in FontFamily::ALL {
        css.declare(family.css_var(), family.value());
    }
    for &size in FontSize::ALL {
        css.declare(size.css_var(), size.value());
    }
    for &height in LineHeight::ALL {
        css.declare(height.css_var(), height.value());
    }
    for &weight in FontWeight::ALL {
        css.declare(weight.css_var(), weight.value());
    }

    css.text("\n    /* Radius scale. --radius is the default control radius. */\n");
    for &radius in Radius::ALL {
        css.declare(radius.css_var(), radius.value());
    }
    css.declare("--radius", format!("var({})", Radius::DEFAULT.css_var()));

    css.text("\n    /* Z-index scale. */\n");
    for &z in ZIndex::ALL {
        css.declare(z.css_var(), z.value());
    }

    css.text("\n    /* Breakpoints. For reference only: @media cannot read var(). */\n");
    for &breakpoint in Breakpoint::ALL {
        css.declare(breakpoint.css_var(), breakpoint.value());
    }

    css.text("\n");
    css.declare("--density-scale", Density::default().scale());
    css.text("}\n");
}

fn space_and_attributes(css: &mut Css) {
    css.text(
        "
/* Space scale. The [data-density] rule declares it again. Thus a subtree
   with its own density gets new values. */
:root,
[data-density] {
",
    );
    for &space in Space::ALL {
        css.declare(
            space.css_var(),
            format!("calc({} * var(--density-scale))", space.value()),
        );
    }
    css.text("}\n\n");
    for density in Density::ALL {
        let _ = writeln!(
            css.0,
            "[data-density=\"{}\"] {{ --density-scale: {}; }}",
            density.as_str(),
            density.scale()
        );
    }
    css.text("\n");
    for scheme in Theme::ALL.into_iter().filter_map(Theme::data_theme) {
        let _ = writeln!(
            css.0,
            "[data-theme=\"{scheme}\"] {{ color-scheme: {scheme}; }}"
        );
    }
}

fn fallback(css: &mut Css) {
    css.text(
        "
/* Browsers without light-dark(): the light values, in the light scheme. */
@supports not (color: light-dark(#000, #fff)) {
    :root {
        color-scheme: light;
",
    );
    for &color in Color::ALL {
        css.fall_back(color.css_var(), color.value().light);
    }
    css.fall_back("--shadow", shadow(|layer| black(layer.light_percent)));
    css.text("    }\n    [data-theme] { color-scheme: light; }\n}\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_display_as_css() {
        assert_eq!(Rgb::new(0x05_96_69).to_string(), "#059669");
        assert_eq!(Rgb::new(0).to_string(), "#000000");
        assert_eq!(
            pair(0, 0xff_ff_ff).to_string(),
            "light-dark(#000000, #ffffff)"
        );
        assert_eq!(Length::Rem(1.0).to_string(), "1rem");
        assert_eq!(Length::Rem(0.875).to_string(), "0.875rem");
        assert_eq!(Length::Px(9999.0).to_string(), "9999px");
        assert_eq!(Families(&["a", "b"]).to_string(), "a, b");
    }

    #[test]
    #[should_panic(expected = "a color is 0xrrggbb")]
    fn a_color_with_an_alpha_channel_is_refused() {
        let _ = Rgb::new(0xff_7c_3a_ed);
    }

    #[test]
    fn a_length_in_pixels_uses_the_root_font_size() {
        for (length, px) in [
            (Length::Rem(0.5), 8.0),
            (Length::Rem(1.125), 18.0),
            (Length::Px(640.0), 640.0),
        ] {
            assert!((length.px() - px).abs() < f32::EPSILON, "{length}");
        }
    }

    #[test]
    fn a_color_has_a_side_for_each_scheme() {
        assert_eq!(Color::Bg.in_scheme(Scheme::Light).to_u32(), 0xf9_fa_fb);
        assert_eq!(Color::Bg.in_scheme(Scheme::Dark).to_u32(), 0x0f_11_17);
    }

    /// The main block declares each name once, so no table repeats a name
    /// and `css` leaves no table out.
    #[test]
    fn every_token_is_declared_once() {
        let css = css();
        let block = super::super::inspect::main_block_of(&css).unwrap();
        let main = super::super::inspect::declarations(block);
        let space = &css[css.find("[data-density] {").unwrap()..];
        let space = super::super::inspect::declarations(&space[..space.find('}').unwrap()]);
        let mut names: Vec<&str> = main.iter().chain(&space).map(|(name, _)| *name).collect();
        let tables = [
            Color::ALL.len(),
            FontFamily::ALL.len(),
            FontSize::ALL.len(),
            LineHeight::ALL.len(),
            FontWeight::ALL.len(),
            Radius::ALL.len(),
            ZIndex::ALL.len(),
            Breakpoint::ALL.len(),
            Space::ALL.len(),
        ];
        // `--shadow`, `--radius` and `--density-scale` are not in a table.
        assert_eq!(names.len(), tables.iter().sum::<usize>() + 3, "{names:?}");
        names.sort_unstable();
        let declared = names.len();
        names.dedup();
        assert_eq!(names.len(), declared, "a name is declared twice");
    }
}

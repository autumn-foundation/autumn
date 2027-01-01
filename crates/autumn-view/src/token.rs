//! Design choices as types, named after autumn-ui's design tokens.
//!
//! The values belong to the table in `autumn_ui::tokens::table`, which writes
//! `tokens.css` (ADR 0060, decision 10). This core is std only, so it does not
//! name autumn-ui: [`Space::rem`] repeats the lengths, and a test here holds
//! each one to the generated `tokens.css`. A renderer maps a choice to its own
//! form: a CSS class on the web, a length or a color natively.

/// A gap or padding size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum Space {
    /// No gap.
    None,
    /// `--space-1`, 0.25 rem.
    Xs,
    /// `--space-2`, 0.5 rem.
    Sm,
    /// `--space-4`, 1 rem. The default.
    #[default]
    Md,
    /// `--space-6`, 1.5 rem.
    Lg,
    /// `--space-8`, 2 rem.
    Xl,
}

impl Space {
    /// Every size, smallest first.
    pub const ALL: [Self; 6] = [Self::None, Self::Xs, Self::Sm, Self::Md, Self::Lg, Self::Xl];

    /// The custom property in `tokens.css`, or `None` for no gap.
    #[must_use]
    pub const fn css_var(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Xs => Some("--space-1"),
            Self::Sm => Some("--space-2"),
            Self::Md => Some("--space-4"),
            Self::Lg => Some("--space-6"),
            Self::Xl => Some("--space-8"),
        }
    }

    /// The size in rem at comfortable density: the value of [`Self::css_var`].
    #[must_use]
    pub const fn rem(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Xs => 0.25,
            Self::Sm => 0.5,
            Self::Md => 1.0,
            Self::Lg => 1.5,
            Self::Xl => 2.0,
        }
    }

    /// The suffix of the HTML renderer's gap class, as in `autumn-view-gap-md`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Xs => "xs",
            Self::Sm => "sm",
            Self::Md => "md",
            Self::Lg => "lg",
            Self::Xl => "xl",
        }
    }
}

/// The look of a button. The same choices as autumn-ui's `ButtonVariant`,
/// less the link look, which is [`crate::View::Link`] here. A link can take
/// one of these looks too: see [`crate::link_button`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum Variant {
    /// The main action. The default.
    #[default]
    Primary,
    /// A second action.
    Secondary,
    /// A quiet action.
    Ghost,
    /// An action that deletes data or cannot be undone.
    Destructive,
}

/// How text reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum Tone {
    /// `--text`. The default.
    #[default]
    Default,
    /// `--text-muted`, for secondary or finished items.
    Muted,
    /// `--text` in a semibold weight, for the name of a thing among its
    /// details.
    Strong,
    /// `--warning-text`, for a state that needs a look. The words say what is
    /// wrong; the color alone does not.
    Warning,
}

impl Tone {
    /// Every tone.
    pub const ALL: [Self; 4] = [Self::Default, Self::Muted, Self::Strong, Self::Warning];

    /// The color token in `tokens.css`, without the leading `--`.
    #[must_use]
    pub const fn color_token(self) -> &'static str {
        match self {
            Self::Default | Self::Strong => "text",
            Self::Muted => "text-muted",
            Self::Warning => "warning-text",
        }
    }
}

/// A heading level. Three are enough for a screen; a page title is `H1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum Level {
    /// The page title.
    #[default]
    H1,
    /// A section.
    H2,
    /// A subsection.
    H3,
}

impl Level {
    /// The font size in rem a native renderer uses.
    #[must_use]
    pub const fn rem(self) -> f32 {
        match self {
            Self::H1 => 1.75,
            Self::H2 => 1.375,
            Self::H3 => 1.125,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_sizes_grow_and_match_their_names() {
        let rems: Vec<f32> = Space::ALL.iter().map(|s| s.rem()).collect();
        assert!(rems.windows(2).all(|w| w[0] < w[1]), "{rems:?}");
        assert_eq!(Space::None.css_var(), None);
        let names: Vec<&str> = Space::ALL.iter().map(|s| s.name()).collect();
        assert_eq!(names, ["none", "xs", "sm", "md", "lg", "xl"]);
    }

    /// The core may not depend on autumn-ui, so the generated `tokens.css`
    /// stands in for its table: autumn-ui's tests hold the two equal.
    #[test]
    fn every_token_has_the_value_tokens_css_declares() {
        let css = include_str!("../../autumn-ui/src/tokens.css");
        for space in Space::ALL {
            let Some(var) = space.css_var() else {
                assert!(space.rem().abs() < f32::EPSILON, "no token, so no gap");
                continue;
            };
            let rule = format!("{var}: calc({}rem * var(--density-scale));", space.rem());
            assert!(css.contains(&rule), "tokens.css does not declare `{rule}`");
        }
        for tone in Tone::ALL {
            let var = format!("--{}: light-dark(", tone.color_token());
            assert!(css.contains(&var), "{var} is not in tokens.css");
        }
    }
}

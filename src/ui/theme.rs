//! The colour system: semantic tokens over one palette.
//!
//! Views never name a colour. They name the *role* a colour plays —
//! `theme().text_muted`, `theme().border_active` — so the palette is decided in
//! one file rather than at two hundred call sites, and a view that wants to look
//! de-emphasised cannot drift from every other view that wants the same thing.
//!
//! OpenCode's default TUI palette is copied exactly for every shared token.
//! The pinned upstream JSON and MIT notice live in `tests/fixtures/themes/`
//! and `THIRD_PARTY_NOTICES.md`; a parity test checks both appearances.
//! Ducky-only provider and activity tokens reuse that palette.
//!
//! The sixteen ANSI colours are deliberately unused. They are whatever the
//! user's terminal says they are, which is exactly the control a considered
//! palette needs to keep.

use crate::ProviderId;
use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    str::FromStr,
    sync::atomic::{AtomicU8, Ordering},
};

/// Palette entries are written as hex because that is how they are designed,
/// compared, and copied out of a theme file.
const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Which end of the ramp the terminal is showing.
///
/// Configured rather than detected: asking a terminal for its background colour
/// works on some and quietly lies on others, and a palette that guesses wrong is
/// worse than one that was told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    Dark,
    Light,
}

impl Appearance {
    pub const ALL: [Self; 2] = [Self::Dark, Self::Light];

    /// The canonical name: what the user types after `/theme`, what `serde`
    /// writes into `config.toml`, and what every completion list is built from.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// The other one. With two appearances a picker and a toggle are the same
    /// gesture, so `/theme` on its own is this.
    pub fn other(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

impl fmt::Display for Appearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A word that is not an appearance.
#[derive(Debug)]
pub struct ParseAppearanceError(pub String);

impl fmt::Display for ParseAppearanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not dark or light", self.0)
    }
}

impl FromStr for Appearance {
    type Err = ParseAppearanceError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|appearance| appearance.as_str() == value)
            .ok_or(ParseAppearanceError(value))
    }
}

/// One colour per role the interface has to express.
///
/// Every field is a role, not a hue. `warning` is "the user should look at
/// this", not "orange" — a theme is free to disagree about the hue and the
/// views stay correct.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// The interface's own colour: active borders, selection, the cursor, the
    /// things Ducky is asking you to look at first.
    pub primary: Color,
    pub secondary: Color,
    pub accent: Color,

    pub error: Color,
    pub warning: Color,
    pub success: Color,
    pub info: Color,

    /// Body text at full strength.
    pub text: Color,
    /// Supporting text: still meant to be read.
    pub text_muted: Color,
    /// Reference annotations share OpenCode's muted text tone.
    pub text_subtle: Color,
    /// Text drawn *on top of* `primary`, where the usual `text` would vanish.
    pub selected_text: Color,

    pub background: Color,
    pub background_panel: Color,
    pub background_element: Color,

    pub border: Color,
    pub border_active: Color,
    pub border_subtle: Color,

    pub markdown_heading: Color,
    pub markdown_code: Color,
    pub markdown_link: Color,
    pub markdown_emph: Color,
    pub markdown_strong: Color,
    pub markdown_rule: Color,
    pub markdown_list_item: Color,
    pub markdown_block_quote: Color,

    /// The diff viewer. These were in opencode's token set from the start and
    /// were left out until something drew a diff — a token nothing renders is a
    /// colour nobody has ever checked.
    ///
    /// The two backgrounds are deliberately close to the background: a whole
    /// changed line washed in colour is unreadable, and the sign and the
    /// foreground are already saying which way it went.
    pub diff_added: Color,
    pub diff_removed: Color,
    pub diff_context: Color,
    pub diff_added_bg: Color,
    pub diff_removed_bg: Color,
    pub diff_hunk_header: Color,
    pub diff_line_number: Color,

    /// One colour per provider, wherever that provider is named.
    ///
    /// Held explicitly rather than borrowed from `accent`/`secondary`, because a
    /// provider's hue has to mean the same thing in both appearances and those
    /// roles do not keep the same hue across them.
    pub provider_claude: Color,
    pub provider_codex: Color,
    pub provider_mistral: Color,

    /// A day with no activity in the graph.
    pub heat_empty: Color,
    /// Four weights of activity, lightest use to heaviest.
    pub heat: [Color; 4],
    /// Stable per-model colours, assigned by rank.
    pub wheel: [Color; 6],
}

/// OpenCode's default dark palette, with Ducky-only semantic aliases.
const DARK: Theme = Theme {
    primary: rgb(0xfab283),
    secondary: rgb(0x5c9cf5),
    accent: rgb(0x9d7cd8),

    error: rgb(0xe06c75),
    warning: rgb(0xf5a742),
    success: rgb(0x7fd88f),
    info: rgb(0x56b6c2),

    text: rgb(0xeeeeee),          // step12
    text_muted: rgb(0x808080),    // step11
    text_subtle: rgb(0x808080),   // muted alias
    selected_text: rgb(0x0a0a0a), /* step1: the background, punched out of primary */

    background: rgb(0x0a0a0a),         // step1
    background_panel: rgb(0x141414),   // step2
    background_element: rgb(0x1e1e1e), // step3

    border: rgb(0x484848),        // step7
    border_active: rgb(0x606060), // step8
    border_subtle: rgb(0x3c3c3c), // step6

    markdown_heading: rgb(0x9d7cd8),
    markdown_code: rgb(0x7fd88f),
    markdown_link: rgb(0xfab283),
    markdown_emph: rgb(0xe5c07b),
    markdown_strong: rgb(0xf5a742),
    markdown_rule: rgb(0x808080),
    markdown_list_item: rgb(0xfab283),
    markdown_block_quote: rgb(0xe5c07b),

    diff_added: rgb(0x4fd6be),
    diff_removed: rgb(0xc53b53),
    diff_context: rgb(0x828bb8),
    diff_added_bg: rgb(0x20303b),
    diff_removed_bg: rgb(0x37222c),
    diff_hunk_header: rgb(0x828bb8),
    diff_line_number: rgb(0x8f8f8f),

    provider_claude: rgb(0x9d7cd8),  // purple
    provider_codex: rgb(0x7fd88f),   // green
    provider_mistral: rgb(0xe5c07b), // yellow

    // Step 6 rather than something dimmer: empty days are most of the graph, so
    // they are what gives it its shape, and they have to survive being the
    // background of it.
    heat_empty: rgb(0x3c3c3c), // step6
    // The graph exists to show a ramp, so its steps climb toward `primary`
    // rather than sitting on some unrelated hue.
    heat: [rgb(0x604633), rgb(0x94694e), rgb(0xc78e68), rgb(0xfab283)],
    wheel: [
        rgb(0x9d7cd8),
        rgb(0x7fd88f),
        rgb(0xf5a742),
        rgb(0xe06c75),
        rgb(0x56b6c2),
        rgb(0x5c9cf5),
    ],
};

/// OpenCode's default light palette, with Ducky-only semantic aliases.
const LIGHT: Theme = Theme {
    primary: rgb(0x3b7dd8),
    secondary: rgb(0x7b5bb6),
    accent: rgb(0xd68c27),

    error: rgb(0xd1383d),
    warning: rgb(0xd68c27),
    success: rgb(0x3d9a57),
    info: rgb(0x318795),

    text: rgb(0x1a1a1a), // step12
    text_muted: rgb(0x8a8a8a),
    text_subtle: rgb(0x8a8a8a),
    selected_text: rgb(0xffffff),

    background: rgb(0xffffff),         // step1
    background_panel: rgb(0xfafafa),   // step2
    background_element: rgb(0xf5f5f5), // step3

    border: rgb(0xb8b8b8),        // step7
    border_active: rgb(0xa0a0a0), // step8
    border_subtle: rgb(0xd4d4d4), // step6

    markdown_heading: rgb(0xd68c27),
    markdown_code: rgb(0x3d9a57),
    markdown_link: rgb(0x3b7dd8),
    markdown_emph: rgb(0xb0851f),
    markdown_strong: rgb(0xd68c27),
    markdown_rule: rgb(0x8a8a8a),
    markdown_list_item: rgb(0x3b7dd8),
    markdown_block_quote: rgb(0xb0851f),

    diff_added: rgb(0x1e725c),
    diff_removed: rgb(0xc53b53),
    diff_context: rgb(0x7086b5),
    diff_added_bg: rgb(0xd5e5d5),
    diff_removed_bg: rgb(0xf7d8db),
    diff_hunk_header: rgb(0x7086b5),
    diff_line_number: rgb(0x595959),

    // Ducky-only provider labels reuse OpenCode accent hues.
    provider_claude: rgb(0x7b5bb6),  // purple
    provider_codex: rgb(0x3d9a57),   // green
    provider_mistral: rgb(0xb0851f), // yellow

    heat_empty: rgb(0xebebeb), // step4
    heat: [rgb(0xd8e5f7), rgb(0xa5c2eb), rgb(0x709fe0), rgb(0x3b7dd8)],
    wheel: [
        rgb(0x7b5bb6),
        rgb(0x3d9a57),
        rgb(0xd68c27),
        rgb(0xd1383d),
        rgb(0x318795),
        rgb(0x3b7dd8),
    ],
};

impl Theme {
    pub const fn of(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => DARK,
            Appearance::Light => LIGHT,
        }
    }

    /// The colour that identifies a provider wherever it is named.
    ///
    /// Each keeps the hue it has always had, drawn from the palette rather than
    /// from the terminal's idea of `Magenta`.
    pub fn provider(&self, provider: ProviderId) -> Color {
        match provider {
            ProviderId::Claude => self.provider_claude,
            ProviderId::Codex => self.provider_codex,
            ProviderId::Mistral => self.provider_mistral,
            ProviderId::OpenCode => self.text,
            ProviderId::Cursor => self.info,
        }
    }
}

/// Which end of the ramp is showing, as the one number every view reads.
///
/// An atomic, where this used to be a `OnceLock` fixed before the first frame.
/// The invariant that mattered was never "decided once" — it was that **no frame
/// is drawn from two palettes**, and that still holds: [`theme`] is a pure read,
/// a frame is drawn synchronously inside a single `terminal.draw`, and the only
/// thing that writes here is the key handler, on the same thread, between
/// frames. What is gone is only the part that made changing your mind a restart.
static APPEARANCE: AtomicU8 = AtomicU8::new(DARK_BIT);

const DARK_BIT: u8 = 0;
const LIGHT_BIT: u8 = 1;

/// The theme every view draws from.
///
/// By value rather than by reference. `Theme` is `Copy` and every field is a
/// `Color`, so this is a read of one atomic and a copy of a constant — and a
/// borrow of a cell that can now change is a borrow that could outlive what it
/// describes.
pub fn theme() -> Theme {
    Theme::of(appearance())
}

pub fn appearance() -> Appearance {
    match APPEARANCE.load(Ordering::Relaxed) {
        LIGHT_BIT => Appearance::Light,
        _ => Appearance::Dark,
    }
}

/// Choose the appearance. Takes effect on the next frame.
pub fn set_appearance(appearance: Appearance) {
    APPEARANCE.store(
        match appearance {
            Appearance::Dark => DARK_BIT,
            Appearance::Light => LIGHT_BIT,
        },
        Ordering::Relaxed,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every appearance the user can name has to be a palette, and every palette
    /// a name — a picker built from `ALL` cannot offer what `Theme::of` will not
    /// draw.
    #[test]
    fn every_appearance_parses_from_the_name_it_prints() {
        for appearance in Appearance::ALL {
            assert_eq!(
                appearance.as_str().parse::<Appearance>().unwrap(),
                appearance
            );
            assert_eq!(
                appearance.to_string().parse::<Appearance>().unwrap(),
                appearance
            );
            assert_eq!(appearance.other().other(), appearance, "the toggle returns");
        }
        assert!("chartreuse".parse::<Appearance>().is_err());
        assert_eq!(
            "  LIGHT ".parse::<Appearance>().unwrap(),
            Appearance::Light,
            "typed by a person, not a parser"
        );
    }

    /// The whole of §8.2: the palette used to be a `OnceLock`, so changing your
    /// mind cost a restart. This test is the thing that was impossible.
    ///
    /// The appearance is process-global, so this puts back what it found — a
    /// test that leaves the palette flipped would fail whichever colour test the
    /// harness happens to run next.
    #[test]
    fn the_appearance_switches_and_every_view_sees_it() {
        let restore = appearance();

        set_appearance(Appearance::Dark);
        assert_eq!(theme().primary, DARK.primary);
        set_appearance(Appearance::Light);
        assert_eq!(
            theme().primary,
            LIGHT.primary,
            "the next frame draws from the other palette"
        );

        set_appearance(restore);
    }

    /// WCAG relative luminance.
    fn relative_luminance(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            panic!("the palette must be RGB, found {color:?}")
        };
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    }

    /// WCAG contrast ratio, 1:1 (identical) to 21:1 (black on white).
    fn contrast(a: Color, b: Color) -> f64 {
        let (a, b) = (relative_luminance(a), relative_luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Body text and selected items remain readable. Supporting text uses
    /// OpenCode's own muted ramp (3:1 in the light appearance).
    #[test]
    fn text_stays_legible_on_its_background() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::of(appearance);
            for (name, color, floor) in [
                ("text", theme.text, 4.5),
                ("text_muted", theme.text_muted, 3.0),
                ("text_subtle", theme.text_subtle, 3.0),
            ] {
                let ratio = contrast(color, theme.background);
                assert!(
                    ratio >= floor,
                    "{appearance:?} {name} is {ratio:.2}:1 on the background, \
                     below the {floor}:1 floor"
                );
            }

            // Selection inverts: this one is read *on* primary, not on the
            // background, and white-on-amber is the pairing that fails.
            let selected = contrast(theme.selected_text, theme.primary);
            assert!(
                selected >= 3.0,
                "{appearance:?} selected_text is {selected:.2}:1 on primary"
            );
        }
    }

    /// Check against the pinned upstream artifact, rather than repeating the
    /// implementation's literals in a test. Light accent contrast follows
    /// OpenCode's design; changing those hues would stop being its palette.
    #[test]
    fn shared_tokens_match_opencode_source_in_both_appearances() {
        let source: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/themes/opencode.json"))
                .unwrap();
        for appearance in Appearance::ALL {
            let palette = Theme::of(appearance);
            assert_eq!(palette.selected_text, palette.background);
            let tokens = [
                ("primary", palette.primary),
                ("secondary", palette.secondary),
                ("accent", palette.accent),
                ("error", palette.error),
                ("warning", palette.warning),
                ("success", palette.success),
                ("info", palette.info),
                ("text", palette.text),
                ("textMuted", palette.text_muted),
                ("background", palette.background),
                ("backgroundPanel", palette.background_panel),
                ("backgroundElement", palette.background_element),
                ("border", palette.border),
                ("borderActive", palette.border_active),
                ("borderSubtle", palette.border_subtle),
                ("markdownHeading", palette.markdown_heading),
                ("markdownCode", palette.markdown_code),
                ("markdownLink", palette.markdown_link),
                ("markdownEmph", palette.markdown_emph),
                ("markdownStrong", palette.markdown_strong),
                ("markdownListItem", palette.markdown_list_item),
                ("markdownBlockQuote", palette.markdown_block_quote),
                ("diffAdded", palette.diff_added),
                ("diffRemoved", palette.diff_removed),
                ("diffContext", palette.diff_context),
                ("diffAddedBg", palette.diff_added_bg),
                ("diffRemovedBg", palette.diff_removed_bg),
                ("diffHunkHeader", palette.diff_hunk_header),
                ("diffLineNumber", palette.diff_line_number),
                ("markdownHorizontalRule", palette.markdown_rule),
            ];
            for (token, actual) in tokens {
                let value = source["theme"][token][appearance.as_str()]
                    .as_str()
                    .unwrap();
                let hex = source["defs"][value].as_str().unwrap_or(value);
                let expected = rgb(u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap());
                assert_eq!(
                    actual, expected,
                    "{appearance} {token} differs from OpenCode"
                );
            }
        }
    }

    const PROVIDERS: [ProviderId; 5] = ProviderId::ALL;

    #[test]
    fn providers_stay_distinguishable() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::of(appearance);
            let colors = PROVIDERS.map(|provider| theme.provider(provider));
            for (index, color) in colors.iter().enumerate() {
                assert!(
                    !colors[index + 1..].contains(color),
                    "{appearance:?}: two providers share {color:?}, so the badge \
                     stops identifying anything"
                );
            }
        }
    }

    #[test]
    fn activity_legend_colors_stay_distinct() {
        for appearance in Appearance::ALL {
            let wheel = Theme::of(appearance).wheel;
            for (index, color) in wheel.iter().enumerate() {
                assert!(
                    !wheel[index + 1..].contains(color),
                    "{appearance} reuses an activity legend color"
                );
            }
        }
    }

    /// A provider's colour is how it is recognised, so switching appearance may
    /// change the shade but must not move it to a different hue.
    #[test]
    fn a_provider_keeps_its_hue_across_appearances() {
        fn hue(color: Color) -> f64 {
            let Color::Rgb(r, g, b) = color else {
                panic!("the palette must be RGB, found {color:?}")
            };
            let (r, g, b) = (
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
            );
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            let span = max - min;
            if span == 0.0 {
                return 0.0;
            }
            let degrees = if max == r {
                60.0 * (((g - b) / span) % 6.0)
            } else if max == g {
                60.0 * ((b - r) / span + 2.0)
            } else {
                60.0 * ((r - g) / span + 4.0)
            };
            (degrees + 360.0) % 360.0
        }

        for provider in PROVIDERS {
            let dark = hue(Theme::of(Appearance::Dark).provider(provider));
            let light = hue(Theme::of(Appearance::Light).provider(provider));
            let apart = (dark - light).abs().min(360.0 - (dark - light).abs());
            assert!(
                apart < 30.0,
                "{provider:?} is {dark:.0}° on dark but {light:.0}° on light, \
                 which is a different colour rather than a different shade"
            );
        }
    }

    fn luma(color: Color) -> f64 {
        match color {
            Color::Rgb(r, g, b) => {
                0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b)
            }
            other => panic!("the palette must be RGB, found {other:?}"),
        }
    }

    #[test]
    fn a_busier_day_reads_louder_than_a_quieter_one() {
        // A graph whose steps are not ordered is not a ramp, and the graph is
        // only there for the ramp. "Louder" is distance from the background, not
        // brightness: on light the ramp descends toward ink, on dark it climbs
        // toward light, and both have to say the same thing.
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::of(appearance);
            let contrast = theme
                .heat
                .map(|step| (luma(step) - luma(theme.background)).abs());
            assert!(
                contrast.windows(2).all(|pair| pair[0] < pair[1]),
                "{appearance:?} heat ramp is not monotonic against its background: {contrast:?}"
            );
        }
    }

    #[test]
    fn an_empty_day_stays_quieter_than_any_busy_one() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::of(appearance);
            let background = luma(theme.background);
            let empty = (luma(theme.heat_empty) - background).abs();
            let quietest = (luma(theme.heat[0]) - background).abs();
            assert!(
                empty < quietest,
                "{appearance:?} draws an empty day louder than a busy one"
            );
        }
    }
}

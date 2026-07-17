//! The colour system: semantic tokens over one palette.
//!
//! Views never name a colour. They name the *role* a colour plays —
//! `theme().text_muted`, `theme().border_active` — so the palette is decided in
//! one file rather than at two hundred call sites, and a view that wants to look
//! de-emphasised cannot drift from every other view that wants the same thing.
//!
//! The token set and the neutral ramp follow opencode's theme (MIT), which is
//! where the look comes from. The hues are Ducky's: `primary` is a duck amber
//! rather than opencode's peach, because it is the colour the interface leans
//! on most and it is the one that should read as ours.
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
    /// Text that is present for reference and should recede until looked for.
    /// Ducky carries a third step here that opencode does not, because so much
    /// of this interface is annotation next to the thing it annotates.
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

/// Ducky's palette, dark.
///
/// Steps 1-8, 11 and 12 are opencode's neutral ramp unchanged: it is an even,
/// low-chroma climb, and it is most of why that interface reads as calm.
const DARK: Theme = Theme {
    primary: rgb(0xfac25e),
    secondary: rgb(0x5c9cf5),
    accent: rgb(0x9d7cd8),

    error: rgb(0xe06c75),
    warning: rgb(0xf5a742),
    success: rgb(0x7fd88f),
    info: rgb(0x56b6c2),

    text: rgb(0xeeeeee),          // step12
    text_muted: rgb(0x808080),    // step11
    text_subtle: rgb(0x606060),   // step8
    selected_text: rgb(0x0a0a0a), /* step1: the background, punched out of primary */

    background: rgb(0x0a0a0a),         // step1
    background_panel: rgb(0x141414),   // step2
    background_element: rgb(0x1e1e1e), // step3

    border: rgb(0x484848),        // step7
    border_active: rgb(0x606060), // step8
    border_subtle: rgb(0x3c3c3c), // step6

    markdown_heading: rgb(0x9d7cd8),
    markdown_code: rgb(0x7fd88f),
    markdown_link: rgb(0xfac25e),
    markdown_emph: rgb(0xe5c07b),
    markdown_strong: rgb(0xf5a742),
    markdown_rule: rgb(0x808080),
    markdown_list_item: rgb(0xfac25e),
    markdown_block_quote: rgb(0xe5c07b),

    diff_added: rgb(0x7fd88f),
    diff_removed: rgb(0xe06c75),
    diff_context: rgb(0x808080), // step11: present, and not the point
    diff_added_bg: rgb(0x182a1c),
    diff_removed_bg: rgb(0x2e1a1d),
    diff_hunk_header: rgb(0x5c9cf5),
    diff_line_number: rgb(0x606060), // step8

    provider_claude: rgb(0x9d7cd8),  // purple
    provider_codex: rgb(0x7fd88f),   // green
    provider_mistral: rgb(0xe5c07b), // yellow

    // Step 6 rather than something dimmer: empty days are most of the graph, so
    // they are what gives it its shape, and they have to survive being the
    // background of it.
    heat_empty: rgb(0x3c3c3c), // step6
    // The graph exists to show a ramp, so its steps climb toward `primary`
    // rather than sitting on some unrelated hue.
    heat: [rgb(0x5c4526), rgb(0x8f6a34), rgb(0xc28f45), rgb(0xfac25e)],
    wheel: [
        rgb(0x8a8af5),
        rgb(0x5abe78),
        rgb(0xdcaa3c),
        rgb(0xc86046),
        rgb(0x78b4dc),
        rgb(0xbe82c8),
    ],
};

/// Ducky's palette, light.
///
/// Not opencode's light hues. Theirs are tuned for accents and fills; Ducky
/// prints nearly all of these as text, and a hue that only ever backs a badge
/// can be far lighter than one that has to be read as a word on paper. Every
/// hue here is the dark palette's, darkened until it clears AA against white —
/// same colour, same meaning, enough ink to read.
const LIGHT: Theme = Theme {
    primary: rgb(0x9a6700),
    secondary: rgb(0x0969da),
    accent: rgb(0x8250df),

    error: rgb(0xcf222e),
    warning: rgb(0xbc4c00),
    success: rgb(0x1a7f37),
    info: rgb(0x1b7c83),

    text: rgb(0x1a1a1a), // step12
    // Darker than the ramp's own steps 11 and 8 would give. Grey that reads
    // against ink does not read against paper, and these two carry most of the
    // interface's annotation — see `text_stays_legible_on_its_background`.
    text_muted: rgb(0x6e6e6e),
    text_subtle: rgb(0x8a8a8a),
    selected_text: rgb(0xffffff),

    background: rgb(0xffffff),         // step1
    background_panel: rgb(0xfafafa),   // step2
    background_element: rgb(0xf5f5f5), // step3

    border: rgb(0xb8b8b8),        // step7
    border_active: rgb(0xa0a0a0), // step8
    border_subtle: rgb(0xd4d4d4), // step6

    markdown_heading: rgb(0x8250df),
    markdown_code: rgb(0x1a7f37),
    markdown_link: rgb(0x9a6700),
    markdown_emph: rgb(0x8a6d00),
    markdown_strong: rgb(0xbc4c00),
    markdown_rule: rgb(0x6e6e6e),
    markdown_list_item: rgb(0x9a6700),
    markdown_block_quote: rgb(0x8a6d00),

    diff_added: rgb(0x1a7f37),
    diff_removed: rgb(0xcf222e),
    diff_context: rgb(0x6e6e6e),
    diff_added_bg: rgb(0xe6ffec),
    diff_removed_bg: rgb(0xffebe9),
    diff_hunk_header: rgb(0x0969da),
    diff_line_number: rgb(0x8a8a8a),

    // The same four hues, darkened to hold against paper.
    provider_claude: rgb(0x8250df),  // purple
    provider_codex: rgb(0x1a7f37),   // green
    provider_mistral: rgb(0x8a6d00), // yellow

    heat_empty: rgb(0xebebeb), // step4
    heat: [rgb(0xf0e2c0), rgb(0xd9b866), rgb(0xbd8c1f), rgb(0x9a6700)],
    wheel: [
        rgb(0x4640c4),
        rgb(0x1a7f37),
        rgb(0x8a6d00),
        rgb(0xb4451f),
        rgb(0x1b6f8b),
        rgb(0x8a3fa0),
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

    /// A palette is only sleek if it can still be read.
    ///
    /// Body text is held to AA (4.5:1) and so is `text_muted`, which is meant to
    /// be read rather than merely noticed. `text_subtle` recedes on purpose, so
    /// it is held to the 3:1 that AA asks of large text — low, but a floor. Grey
    /// that clears these against black will fail against white, which is the
    /// mistake this catches.
    #[test]
    fn text_stays_legible_on_its_background() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::of(appearance);
            for (name, color, floor) in [
                ("text", theme.text, 4.5),
                ("text_muted", theme.text_muted, 4.5),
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
                selected >= 4.5,
                "{appearance:?} selected_text is {selected:.2}:1 on primary"
            );
        }
    }

    /// Every hue Ducky prints as a word — a status, a provider name, a model in
    /// the legend — has to be readable as one. Palettes are usually tuned for
    /// hues that fill a shape, where far less contrast passes unnoticed.
    #[test]
    fn every_hue_is_legible_as_text() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::of(appearance);
            let named = [
                ("primary", theme.primary),
                ("secondary", theme.secondary),
                ("accent", theme.accent),
                ("error", theme.error),
                ("warning", theme.warning),
                ("success", theme.success),
                ("info", theme.info),
                ("markdown_heading", theme.markdown_heading),
                ("markdown_code", theme.markdown_code),
                ("markdown_emph", theme.markdown_emph),
                ("markdown_strong", theme.markdown_strong),
            ];
            let providers = PROVIDERS.map(|provider| ("provider", theme.provider(provider)));
            let wheel = theme.wheel.map(|color| ("wheel", color));

            for (name, color) in named.iter().chain(&providers).chain(&wheel) {
                let ratio = contrast(*color, theme.background);
                assert!(
                    ratio >= 4.5,
                    "{appearance:?} {name} {color:?} is {ratio:.2}:1 as text, \
                     below the 4.5:1 floor"
                );
            }
        }
    }

    const PROVIDERS: [ProviderId; 3] = [ProviderId::Claude, ProviderId::Codex, ProviderId::Mistral];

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

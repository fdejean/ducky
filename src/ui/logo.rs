//! Provider marks in the answer header, rasterized from `assets/providers`.
//!
//! The files there are the logos. A terminal cell is too coarse for the SVG, so
//! each one is drawn as a few rows of half-blocks from the rendered pixels.

use super::*;
use std::sync::OnceLock;

/// Pixel box the mark is fitted into. Two pixels stack into one cell, so the
/// header grows by half this height.
const WIDTH: u32 = 8;
const HEIGHT: u32 = 8;

struct Raster {
    width: u32,
    height: u32,
    /// Straight (not premultiplied) RGBA, row by row.
    pixels: Vec<u8>,
}

pub(super) fn provider_logo(provider: ProviderId) -> Option<Vec<Line<'static>>> {
    let raster = raster(provider)?;
    Some(half_blocks(raster))
}

fn raster(provider: ProviderId) -> Option<&'static Raster> {
    // Parsed once. OpenCode has no file in assets/providers, so it has no mark.
    // Codex and Vibe are the OpenAI and Mistral marks; the file names are the
    // brands on disk, and this match is the only place that joins them.
    static CLAUDE: OnceLock<Option<Raster>> = OnceLock::new();
    static CODEX: OnceLock<Option<Raster>> = OnceLock::new();
    static MISTRAL: OnceLock<Option<Raster>> = OnceLock::new();
    static CURSOR: OnceLock<Option<Raster>> = OnceLock::new();
    let (slot, svg) = match provider {
        ProviderId::Claude => (
            &CLAUDE,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/providers/claude-ai.svg"
            )),
        ),
        ProviderId::Codex => (
            &CODEX,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/providers/openai.svg"
            )),
        ),
        ProviderId::Mistral => (
            &MISTRAL,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/providers/mistral.svg"
            )),
        ),
        ProviderId::Cursor => (
            &CURSOR,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/providers/cursor.svg"
            )),
        ),
        ProviderId::OpenCode => return None,
    };
    slot.get_or_init(|| render(svg)).as_ref()
}

fn render(svg: &str) -> Option<Raster> {
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(WIDTH, HEIGHT)?;
    let scale = (WIDTH as f32 / size.width()).min(HEIGHT as f32 / size.height());
    let offset_x = (WIDTH as f32 - size.width() * scale) / 2.0;
    let offset_y = (HEIGHT as f32 - size.height() * scale) / 2.0;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(offset_x, offset_y),
        &mut pixmap.as_mut(),
    );
    let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
    for pixel in pixmap.pixels() {
        let alpha = u16::from(pixel.alpha());
        if alpha == 0 {
            pixels.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        pixels.push(((u16::from(pixel.red()) * 255) / alpha) as u8);
        pixels.push(((u16::from(pixel.green()) * 255) / alpha) as u8);
        pixels.push(((u16::from(pixel.blue()) * 255) / alpha) as u8);
        pixels.push(pixel.alpha());
    }
    Some(Raster {
        width: WIDTH,
        height: HEIGHT,
        pixels,
    })
}

fn half_blocks(raster: &Raster) -> Vec<Line<'static>> {
    let width = raster.width as usize;
    let mut rows = Vec::new();
    let mut y = 0;
    while y + 1 < raster.height as usize {
        let mut spans = Vec::new();
        for x in 0..width {
            let top = ink(raster, x, y);
            let bottom = ink(raster, x, y + 1);
            match (top, bottom) {
                (None, None) => push_same(&mut spans, " ", Style::default()),
                (Some(color), None) => {
                    push_same(&mut spans, "▀", Style::default().fg(color));
                }
                (None, Some(color)) => {
                    push_same(&mut spans, "▄", Style::default().fg(color));
                }
                (Some(above), Some(below)) if above == below => {
                    push_same(&mut spans, "█", Style::default().fg(above));
                }
                (Some(above), Some(below)) => {
                    push_same(&mut spans, "▀", Style::default().fg(above).bg(below));
                }
            }
        }
        rows.push(Line::from(spans));
        y += 2;
    }
    rows
}

fn push_same(spans: &mut Vec<Span<'static>>, symbol: &'static str, style: Style) {
    if let Some(span) = spans.last_mut()
        && span.style == style
    {
        span.content.to_mut().push_str(symbol);
        return;
    }
    spans.push(Span::styled(symbol, style));
}

/// A painted pixel, or nothing where the SVG is transparent.
///
/// OpenAI's blossom and Cursor's cube are near-white. On the light theme that
/// is the paper colour, so they take the text colour and stay visible.
fn ink(raster: &Raster, x: usize, y: usize) -> Option<Color> {
    let index = (y * raster.width as usize + x) * 4;
    let [red, green, blue, alpha] = raster.pixels[index..index + 4] else {
        return None;
    };
    if alpha < 32 {
        return None;
    }
    let light_ink = red > 220 && green > 220 && blue > 220;
    let Color::Rgb(paper_r, paper_g, paper_b) = theme().background else {
        return Some(Color::Rgb(red, green, blue));
    };
    let light_paper = u16::from(paper_r) + u16::from(paper_g) + u16::from(paper_b) > 500;
    if light_ink && light_paper {
        return Some(theme().text);
    }
    Some(Color::Rgb(red, green, blue))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_is_the_svg_not_a_stand_in_glyph() {
        let raster = raster(ProviderId::Claude).expect("claude-ai.svg renders");
        let orange = raster.pixels.chunks(4).any(|pixel| {
            let [red, green, blue, alpha] = pixel else {
                return false;
            };
            *alpha > 200
                && red.abs_diff(0xd9) < 24
                && green.abs_diff(0x77) < 24
                && blue.abs_diff(0x57) < 24
        });
        assert!(
            orange,
            "the header mark has to be the clay from assets/providers/claude-ai.svg"
        );
    }

    #[test]
    fn every_logo_file_paints_something_and_opencode_has_none() {
        for provider in [
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Mistral,
            ProviderId::Cursor,
        ] {
            let rows = provider_logo(provider).expect("a logo file");
            assert!(!rows.is_empty(), "{provider}");
            let painted = rows.iter().any(|row| {
                row.spans
                    .iter()
                    .any(|span| span.content.chars().any(|ch| ch != ' '))
            });
            assert!(painted, "{provider} rasterized to blank");
        }
        assert!(provider_logo(ProviderId::OpenCode).is_none());
    }
}

//! Provider marks in the answer header, taken from `assets/providers`.
//!
//! Each SVG is rasterized at 64×64 and placed with the Kitty graphics protocol,
//! which Ghostty speaks. The bitmap stays that sharp. The terminal scales it
//! into one text row, wide enough that the square stays square beside the
//! model name.

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

/// Source resolution. The placement is one text row; this is what keeps the
/// scaled mark sharp.
const PIXELS: u32 = 64;

/// Placeholder the terminal replaces with the placed image. The two combining
/// marks after it are the row and the column inside that image.
const MARK: char = '\u{10EEEE}';

/// Kitty's row/column diacritics, in order. Index `n` is the mark for row or
/// column `n`. Enough for a 64px image even in a 1px cell.
const DIACRITICS: &[u32] = &[
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C,
    0x0350, 0x0351, 0x0352, 0x0357, 0x035B, 0x0363, 0x0364, 0x0365, 0x0366, 0x0367, 0x0368, 0x0369,
    0x036A, 0x036B, 0x036C, 0x036D, 0x036E, 0x036F, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0592,
    0x0593, 0x0594, 0x0595, 0x0597, 0x0598, 0x0599, 0x059C, 0x059D, 0x059E, 0x059F, 0x05A0, 0x05A1,
    0x05A8, 0x05A9, 0x05AB, 0x05AC, 0x05AF, 0x05C4, 0x0610, 0x0611, 0x0612, 0x0613, 0x0614, 0x0615,
    0x0616, 0x0617, 0x0657, 0x0658,
];

struct Raster {
    pixels: Vec<u8>,
}

/// Cell size in pixels, learned from the real terminal. Tests leave the default,
/// which is a plausible cell, so the grid they assert on does not depend on
/// whoever's monitor ran them.
static CELL_W: AtomicU16 = AtomicU16::new(8);
static CELL_H: AtomicU16 = AtomicU16::new(16);
static PLACEMENT_READY: AtomicBool = AtomicBool::new(false);

pub(super) fn provider_logo(provider: ProviderId) -> Option<Vec<Line<'static>>> {
    lines_for(
        provider,
        CELL_W.load(Ordering::Relaxed),
        CELL_H.load(Ordering::Relaxed),
    )
}

/// Read the terminal's cell size and send the placements. Called before a real
/// frame, so the placeholders that frame draws already name an image.
pub(super) fn prepare() {
    if let Ok(size) = crossterm::terminal::window_size()
        && size.columns > 0
        && size.rows > 0
        && size.width > 0
        && size.height > 0
    {
        CELL_W.store(size.width / size.columns, Ordering::Relaxed);
        CELL_H.store(size.height / size.rows, Ordering::Relaxed);
    }
    if !std::io::stdout().is_terminal() {
        return;
    }
    let _ = transmit();
}

/// The next real frame sends the images again. A program that borrowed the
/// terminal may have dropped them.
pub(super) fn invalidate() {
    PLACEMENT_READY.store(false, Ordering::Relaxed);
}

fn lines_for(provider: ProviderId, cell_w: u16, cell_h: u16) -> Option<Vec<Line<'static>>> {
    let id = image_id(provider)?;
    let (columns, rows) = cells(cell_w, cell_h);
    let style = Style::default()
        .fg(Color::Indexed(id))
        .bg(theme().background);
    Some(
        (0..rows)
            .map(|row| Line::from(Span::styled(row_text(row, columns), style)))
            .collect(),
    )
}

fn image_id(provider: ProviderId) -> Option<u8> {
    Some(match provider {
        ProviderId::Claude => 1,
        ProviderId::Codex => 2,
        ProviderId::Mistral => 3,
        ProviderId::Cursor => 4,
        ProviderId::OpenCode => return None,
    })
}

/// One text row, and as many columns as that height needs to stay square.
/// A cell is about twice as tall as it is wide, so two columns is the usual mark.
fn cells(cell_w: u16, cell_h: u16) -> (u16, u16) {
    let cell_w = u32::from(cell_w.max(1));
    let cell_h = u32::from(cell_h.max(1));
    let columns = ((cell_h + cell_w / 2) / cell_w).clamp(1, DIACRITICS.len() as u32) as u16;
    (columns, 1)
}

fn row_text(row: u16, columns: u16) -> String {
    let mut text = String::new();
    for column in 0..columns {
        text.push(MARK);
        text.push(diacritic(row));
        text.push(diacritic(column));
    }
    text
}

fn diacritic(n: u16) -> char {
    char::from_u32(DIACRITICS[usize::from(n)]).unwrap_or(MARK)
}

fn transmit() -> std::io::Result<()> {
    let key = Placement {
        cell_w: CELL_W.load(Ordering::Relaxed),
        cell_h: CELL_H.load(Ordering::Relaxed),
        paper: rgb(theme().background),
        ink: rgb(theme().text),
    };
    if PLACEMENT_READY.load(Ordering::Relaxed) && sent_key() == Some(key) {
        return Ok(());
    }
    let (columns, rows) = cells(key.cell_w, key.cell_h);
    let mut bytes = Vec::new();
    for provider in [
        ProviderId::Claude,
        ProviderId::Codex,
        ProviderId::Mistral,
        ProviderId::Cursor,
    ] {
        let Some(id) = image_id(provider) else {
            continue;
        };
        let Some(png) = png(provider, key.paper, key.ink) else {
            continue;
        };
        bytes.extend(command(id, columns, rows, &png));
    }
    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    remember(key);
    PLACEMENT_READY.store(true, Ordering::Relaxed);
    Ok(())
}

fn command(id: u8, columns: u16, rows: u16, png: &[u8]) -> Vec<u8> {
    let encoded = STANDARD.encode(png);
    let mut out = Vec::new();
    let mut rest = encoded.as_str();
    let mut first = true;
    while !rest.is_empty() {
        let end = rest.len().min(4096);
        let (chunk, tail) = rest.split_at(end);
        rest = tail;
        let more = u8::from(!rest.is_empty());
        out.extend_from_slice(b"\x1b_G");
        if first {
            let _ = write!(
                out,
                "a=T,f=100,q=2,i={id},s={PIXELS},v={PIXELS},c={columns},r={rows},U=1,t=d,"
            );
            first = false;
        }
        let _ = write!(out, "m={more};");
        out.extend_from_slice(chunk.as_bytes());
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

fn png(provider: ProviderId, paper: [u8; 3], ink: [u8; 3]) -> Option<Vec<u8>> {
    let raster = raster(provider)?;
    let mut pixels = raster.pixels.clone();
    let light_paper = u16::from(paper[0]) + u16::from(paper[1]) + u16::from(paper[2]) > 500;
    if light_paper {
        for pixel in pixels.chunks_exact_mut(4) {
            if pixel[3] >= 32 && pixel[0] > 220 && pixel[1] > 220 && pixel[2] > 220 {
                pixel[0] = ink[0];
                pixel[1] = ink[1];
                pixel[2] = ink[2];
            }
        }
    }
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(std::io::Cursor::new(&mut encoded), PIXELS, PIXELS);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .ok()?
        .write_image_data(&pixels)
        .ok()?;
    Some(encoded)
}

fn rgb(color: Color) -> [u8; 3] {
    match color {
        Color::Rgb(red, green, blue) => [red, green, blue],
        _ => [0, 0, 0],
    }
}

fn raster(provider: ProviderId) -> Option<&'static Raster> {
    use std::sync::OnceLock;
    // Parsed once. OpenCode has no file in assets/providers. Codex and Vibe are
    // the OpenAI and Mistral marks; the file names are the brands on disk.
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
    let mut pixmap = resvg::tiny_skia::Pixmap::new(PIXELS, PIXELS)?;
    let scale = (PIXELS as f32 / size.width()).min(PIXELS as f32 / size.height());
    let offset_x = (PIXELS as f32 - size.width() * scale) / 2.0;
    let offset_y = (PIXELS as f32 - size.height() * scale) / 2.0;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(offset_x, offset_y),
        &mut pixmap.as_mut(),
    );
    let mut pixels = Vec::with_capacity((PIXELS * PIXELS * 4) as usize);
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
    Some(Raster { pixels })
}

/// Cell width, cell height, paper colour, and ink colour of the placement
/// already sent. A frame that still matches it does not upload again.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    cell_w: u16,
    cell_h: u16,
    paper: [u8; 3],
    ink: [u8; 3],
}

fn sent_key() -> Option<Placement> {
    SENT.lock().ok().and_then(|guard| *guard)
}

fn remember(key: Placement) {
    if let Ok(mut guard) = SENT.lock() {
        *guard = Some(key);
    }
}

static SENT: std::sync::Mutex<Option<Placement>> = std::sync::Mutex::new(None);

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn claude_is_the_svg_not_a_stand_in_glyph() {
        let raster = raster(ProviderId::Claude).expect("claude-ai.svg renders");
        assert_eq!(raster.pixels.len(), (PIXELS * PIXELS * 4) as usize);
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
    fn a_mark_sits_on_one_line_and_stays_square() {
        let lines = lines_for(ProviderId::Claude, 8, 16).expect("a logo");
        assert_eq!(lines.len(), 1, "one text row, however tall the cell is");
        let text: String = lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text.width(), 2, "two columns keep a 2:1 cell square");
        assert!(text.contains(MARK));

        let tall = lines_for(ProviderId::Claude, 10, 22).expect("a logo");
        assert_eq!(tall.len(), 1);
        let tall: String = tall[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            tall.width(),
            2,
            "22px tall over 10px wide still rounds to two"
        );

        let square = lines_for(ProviderId::Claude, 16, 16).expect("a logo");
        assert_eq!(square.len(), 1);
        let square: String = square[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(square.width(), 1, "a square cell is one column");
        assert!(lines_for(ProviderId::OpenCode, 8, 16).is_none());
    }

    #[test]
    fn every_logo_file_paints_something_and_opencode_has_none() {
        for provider in [
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Mistral,
            ProviderId::Cursor,
        ] {
            let png = png(provider, [10, 10, 10], [238, 238, 238]).expect("png");
            assert!(png.starts_with(b"\x89PNG"), "{provider}");
        }
        assert!(provider_logo(ProviderId::OpenCode).is_none());
    }
}

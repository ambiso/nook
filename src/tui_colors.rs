use crossterm::event::{PendingColorReplies, buffer_input_with_pending_color_replies};
use palette::{FromColor, LinSrgb, Oklab, Oklch, Srgb, convert::FromColorUnclamped};
use ratatui::style::Color;
use std::{
    env,
    io::{self, Write},
    time::{Duration, Instant},
};

type Rgb = [u8; 3];

const HUE_COUNT: usize = 24;
const MIN_CONTRAST: f64 = 4.5;

pub(crate) struct ProfilePalette(Vec<Color>);

impl ProfilePalette {
    /// Call in raw mode before reading crossterm events so the query owns input.
    pub fn detect() -> io::Result<Self> {
        let term = env::var("TERM").unwrap_or_default();
        let truecolor = term.ends_with("-direct")
            || env::var("COLORTERM")
                .is_ok_and(|color| matches!(color.as_str(), "truecolor" | "24bit"));
        if !truecolor && !term.ends_with("-256color") {
            return Ok(Self(vec![
                Color::Blue,
                Color::Cyan,
                Color::Green,
                Color::Magenta,
                Color::Red,
                Color::Yellow,
            ]));
        }
        Ok(Self::themed(truecolor, query_background()?))
    }

    fn themed(truecolor: bool, background: Option<Rgb>) -> Self {
        let light_background = background.is_some_and(|[r, g, b]| {
            0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b) > 128.0
        });
        // Use low chroma for a muted look, with three lightness levels to
        // help distinguish nearby hues. Keep the hue order across both themes.
        let lightness = if light_background {
            [0.46, 0.51, 0.56]
        } else {
            [0.74, 0.80, 0.86]
        };
        Self(
            lightness
                .into_iter()
                .flat_map(|lightness| {
                    (0..HUE_COUNT).map(move |index| {
                        let hue = index as f32 * (360.0 / HUE_COUNT as f32);
                        muted_accent(lightness, hue)
                    })
                })
                .map(|preferred| {
                    if truecolor {
                        let [r, g, b] =
                            background.map_or(preferred, |bg| readable_rgb(preferred, bg));
                        Color::Rgb(r, g, b)
                    } else {
                        indexed_accent(preferred, background)
                    }
                })
                .collect(),
        )
    }

    pub fn color(&self, name: &str) -> Color {
        // Like Codex's thread colors, the assignment stays stable as the list changes.
        let hash = name.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        self.0[(hash % self.0.len() as u64) as usize]
    }
}

fn muted_accent(lightness: f32, hue: f32) -> Rgb {
    const CHROMA: f32 = 0.095;
    let linear_rgb = |chroma| LinSrgb::from_color_unclamped(Oklch::new(lightness, chroma, hue));
    let in_gamut = |rgb: LinSrgb| {
        [rgb.red, rgb.green, rgb.blue]
            .iter()
            .all(|channel| (0.0..=1.0).contains(channel))
    };
    let mut rgb = linear_rgb(CHROMA);
    if !in_gamut(rgb) {
        // Some hues can't reach the target chroma in sRGB. Reduce chroma alone
        // so we can keep the hue and lightness without clipping a channel.
        let (mut low, mut high) = (0.0, CHROMA);
        rgb = linear_rgb(low);
        for _ in 0..12 {
            let chroma = (low + high) / 2.0;
            let candidate = linear_rgb(chroma);
            if in_gamut(candidate) {
                low = chroma;
                rgb = candidate;
            } else {
                high = chroma;
            }
        }
    }
    let srgb = Srgb::<f32>::from_linear(rgb).into_format::<u8>();
    [srgb.red, srgb.green, srgb.blue]
}

/// Only wait briefly for color selection. Hand any incomplete OSC 11
/// sequence to the same reader that will process the selector's keys.
fn query_background() -> io::Result<Option<Rgb>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut output = io::stdout().lock();
    output.write_all(b"\x1b]11;?\x07")?;
    output.flush()?;
    drop(output);

    let mut input = [0; 256];
    let used = crate::tui::read_terminal_reply(&mut input, Duration::from_millis(80), |bytes| {
        background_reply(bytes).is_some()
    })?;
    let input = &input[..used];
    let reply = background_reply(input);
    // Replay the whole read. Crossterm consumes OSC reports, preserves
    // adjacent keystrokes, and completes partial reports across reads.
    buffer_input_with_pending_color_replies(
        input,
        PendingColorReplies {
            foreground: false,
            background: reply.is_none(),
        },
        deadline.saturating_duration_since(Instant::now()),
    )?;
    Ok(reply.and_then(parse_background))
}

/// Return the payload only once the BEL or ST terminator is complete.
fn background_reply(input: &[u8]) -> Option<&[u8]> {
    const PREFIX: &[u8] = b"\x1b]11;";
    let start = input.windows(PREFIX.len()).position(|w| w == PREFIX)?;
    let body = &input[start + PREFIX.len()..];
    let end = body.iter().position(|b| matches!(b, 7 | 27))?;
    (body[end] == 7 || body[end..].starts_with(b"\x1b\\")).then_some(&body[..end])
}

fn parse_background(payload: &[u8]) -> Option<Rgb> {
    match crossterm::style::Color::from_osc_rgb(std::str::from_utf8(payload).ok()?)? {
        crossterm::style::Color::Rgb { r, g, b } => Some([r, g, b]),
        _ => None,
    }
}

fn relative_luminance([r, g, b]: Rgb) -> f64 {
    let rgb = Srgb::new(r, g, b).into_format::<f64>().into_linear();
    0.2126 * rgb.red + 0.7152 * rgb.green + 0.0722 * rgb.blue
}

fn contrast(rgb: Rgb, background_luminance: f64) -> f64 {
    let foreground = relative_luminance(rgb);
    (foreground.max(background_luminance) + 0.05) / (foreground.min(background_luminance) + 0.05)
}

fn readable_rgb(preferred: Rgb, background: Rgb) -> Rgb {
    let luminance = relative_luminance(background);
    let black = [0; 3];
    let white = [255; 3];
    let endpoint = if contrast(black, luminance) >= contrast(white, luminance) {
        black
    } else {
        white
    };
    // Keep the first shade that meets the contrast target as we move from the accent
    // toward the more readable endpoint. This keeps as much of the original hue as possible.
    (0..=255_u16)
        .map(|step| {
            std::array::from_fn(|i| {
                ((u16::from(preferred[i]) * (255 - step) + u16::from(endpoint[i]) * step) / 255)
                    as u8
            })
        })
        .find(|&shade| contrast(shade, luminance) >= MIN_CONTRAST)
        .unwrap_or(endpoint)
}

fn indexed_accent(preferred: Rgb, background: Option<Rgb>) -> Color {
    fn oklab([r, g, b]: Rgb) -> Oklab {
        Oklab::from_color(Srgb::new(r, g, b).into_format::<f32>())
    }
    let preferred = oklab(preferred);
    let luminance = background.map(relative_luminance);
    // The first 16 entries are terminal-defined. The fixed xterm cube and gray
    // ramp let us check contrast against the color that will actually be drawn.
    (16..=255)
        .filter_map(|index| {
            let rgb = xterm_rgb(index);
            if luminance.is_some_and(|bg| contrast(rgb, bg) < MIN_CONTRAST) {
                return None;
            }
            let candidate = oklab(rgb);
            let distance = (preferred.l - candidate.l).powi(2)
                + (preferred.a - candidate.a).powi(2)
                + (preferred.b - candidate.b).powi(2);
            Some((distance, index))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(Color::Reset, |(_, index)| Color::Indexed(index))
}

fn xterm_rgb(index: u8) -> Rgb {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if index >= 232 {
        return [8 + 10 * (index - 232); 3];
    }
    let entry = usize::from(index - 16);
    [LEVELS[entry / 36], LEVELS[entry / 6 % 6], LEVELS[entry % 6]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typical_backgrounds_preserve_all_generated_truecolors() {
        for background in [[30, 30, 46], [239, 241, 245]] {
            let colors = ProfilePalette::themed(true, Some(background)).0;
            let distinct: std::collections::HashSet<_> = colors.into_iter().collect();
            assert_eq!(distinct.len(), 3 * HUE_COUNT);
        }
    }

    #[test]
    fn light_and_dark_accents_survive_terminal_color_quantization() {
        for background in [[30, 30, 46], [239, 241, 245], [120, 120, 120]] {
            for truecolor in [false, true] {
                let palette = ProfilePalette::themed(truecolor, Some(background));
                for color in palette.0 {
                    let rgb = match color {
                        Color::Rgb(r, g, b) => [r, g, b],
                        Color::Indexed(index) => xterm_rgb(index),
                        _ => panic!("expected a readable accent for {background:?}"),
                    };
                    assert!(contrast(rgb, relative_luminance(background)) >= MIN_CONTRAST);
                }
            }
        }
    }

    #[test]
    fn background_reply_handles_varied_channel_precision() {
        let parse = |input: &[u8]| background_reply(input).and_then(parse_background);
        assert_eq!(
            parse(b"j\x1b]11;rgb:efef/f1f1/f5f5\x1b\\q"),
            Some([239, 241, 245])
        );
        assert_eq!(parse(b"\x1b]11;rgb:00/80/ff\x07"), Some([0, 128, 255]));
        assert_eq!(parse(b"\x1b]11;rgb:00/80/cc\x1b"), None);
        assert_eq!(parse("\x1b]11;rgb:00/☃/ff\x07".as_bytes()), None);
    }
}

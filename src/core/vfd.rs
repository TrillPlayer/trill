//! One-bit, column-major SlimProto graphics for the Boom and Squeezebox 2/3.

use bytes::Bytes;
use std::time::Duration;

const GLYPHS: usize = 95;
const GLYPH_BYTES: usize = 41;
const FONT: &[u8; 2 * GLYPHS * GLYPH_BYTES] = include_bytes!("vfd-font.bin");

#[derive(Clone, Copy)]
pub(super) enum Panel {
    Boom,
    Classic,
}

impl Panel {
    pub(super) fn for_device(id: u8) -> Option<Self> {
        match id {
            4 => Some(Self::Classic),
            10 => Some(Self::Boom),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Boom => "graphic-160x32",
            Self::Classic => "graphic-320x32",
        }
    }

    pub(super) fn brightness(self, power: bool) -> u16 {
        match (self, power) {
            (Self::Boom, true) => 0x0b02, // ambient sensor divisor and minimum level
            (Self::Boom, false) => 1,
            (Self::Classic, true) => 3,
            (Self::Classic, false) => 0,
        }
    }

    fn width(self) -> usize {
        match self {
            Self::Boom => 160,
            Self::Classic => 320,
        }
    }

    pub(super) fn frame(self, screen: &Screen, age: Duration) -> Bytes {
        let width = self.width();
        let mut columns = vec![0; width];
        let left = 4;
        let right = width - 4;

        let detail = glyph_columns(&screen.detail, false);
        let divider = if detail.is_empty() { right } else { right.saturating_sub(detail.len() + 8) };
        draw(&mut columns, left, divider, 2, &glyph_columns(&screen.heading, false), 0);
        draw(&mut columns, right.saturating_sub(detail.len()), right, 2, &detail, 0);

        let mut text = glyph_columns(&screen.text, true);
        let limit = right - left;
        let offset = if text.len() > limit {
            text.extend([0; 28]);
            let step = age.as_millis().saturating_sub(1300) / 90 * 2;
            step as usize % text.len()
        } else { 0 };
        draw(&mut columns, left, right, 14, &text, offset);

        if let Some((position, length)) = screen.progress {
            let filled = (limit as u64 * position.min(length) as u64 / length.max(1) as u64) as usize;
            for (i, column) in columns[left..right].iter_mut().enumerate() {
                if i < filled || i % 4 == 0 {
                    *column |= 1;
                }
            }
        }

        let mut payload = Vec::with_capacity(4 + 4 * width);
        payload.extend_from_slice(b"\0\0c\0");
        for column in columns {
            payload.extend_from_slice(&column.to_be_bytes());
        }
        crate::slimproto::frame(b"grfe", &payload)
    }
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Screen {
    pub(super) heading: String,
    pub(super) text: String,
    pub(super) detail: String,
    pub(super) progress: Option<(u32, u32)>,
}

impl Screen {
    pub(super) fn lines(heading: impl Into<String>, text: impl Into<String>) -> Self {
        Self { heading: heading.into(), text: text.into(), ..Self::default() }
    }
}

fn glyph_columns(text: &str, large: bool) -> Vec<u16> {
    let ascii = deunicode::deunicode(text);
    let mut columns = Vec::new();
    for byte in ascii.bytes().take(240) {
        let code = if (32..127).contains(&byte) { byte } else { b' ' };
        let start = (usize::from(large) * GLYPHS + usize::from(code - 32)) * GLYPH_BYTES;
        let width = usize::from(FONT[start]);
        columns.extend(FONT[start + 1..start + 1 + 2 * width].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])));
        columns.push(0);
    }
    columns
}

fn draw(panel: &mut [u32], x: usize, right: usize, y: usize, glyphs: &[u16], offset: usize) {
    if glyphs.is_empty() || x >= right {
        return;
    }
    for (column, glyph) in panel[x..right].iter_mut().zip(glyphs.iter().cycle().skip(offset).take(glyphs.len())) {
        *column |= u32::from(glyph.reverse_bits()) << (16 - y);
    }
}

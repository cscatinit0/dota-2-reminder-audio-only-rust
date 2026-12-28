//! Colors, fonts and pictures: night blue, teal and gold, like Oracle. Everything is drawn in a bitmap in memory.
use std::ptr::null_mut;

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::core::w;

// colors are 0xRRGGBB
pub const BACK: u32 = 0x0c1522; // window
pub const PANEL: u32 = 0x111f30; // table, fields
pub const STRIPE: u32 = 0x15263a; // every second row
pub const HOVER: u32 = 0x1f3b52;
pub const LINE: u32 = 0x26405a; // borders
pub const TEXT: u32 = 0xdce8ea;
pub const WHITE: u32 = 0xffffff;
pub const DIM: u32 = 0x7f95a5; // help
pub const FAINT: u32 = 0x546879; // disabled and ended rules
pub const DAY_TITLE: u32 = 0xfff0bf; // gold is too dark on the day banner
pub const GOLD: u32 = 0xdcb765;
pub const GOLD_HOVER: u32 = 0xf0d28a;
pub const TEAL: u32 = 0x63dfe4;
pub const SELECTED: u32 = 0x1d5563;
pub const SELECTED_DIM: u32 = 0x8fa9b3; // text of a selected row that is off
pub const RED: u32 = 0xff7a70;
pub const MUTED: u32 = 0x5a2730;
pub const MUTED_HOVER: u32 = 0x74323d;

pub const LEFT: DRAW_TEXT_FORMAT = DT_LEFT;
pub const RIGHT: DRAW_TEXT_FORMAT = DT_RIGHT;

#[derive(Clone, Copy)]
pub enum Font {
    Text,
    Heading,
    Title,
    Caption,
    Tip,
}

thread_local! {
    // Consolas is part of Windows. Its license does not allow to put the font file in the project or the exe
    static FONTS: [HFONT; 5] = [(16, 400), (16, 700), (29, 700), (13, 700), (15, 400)].map(|(size, weight)| unsafe {
        CreateFontW(-size, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Consolas"))
    });
}

pub fn font(font: Font) -> HFONT {
    FONTS.with(|fonts| fonts[font as usize])
}

/// Color for Windows, it wants blue first.
pub fn color(color: u32) -> COLORREF {
    COLORREF(color.swap_bytes() >> 8)
}

/// Color between two colors. part 0 = color, 1 = other.
pub fn mix(color: u32, other: u32, part: f32) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = ((color >> shift & 255) as f32, (other >> shift & 255) as f32);
        ((a + (b - a) * part).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

pub const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT { left, top, right, bottom }
}

pub fn contains(area: &RECT, x: i32, y: i32) -> bool {
    (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y)
}

/// The part that is in both. It can be empty.
pub fn overlap(a: &RECT, b: &RECT) -> RECT {
    rect(a.left.max(b.left), a.top.max(b.top), a.right.min(b.right), a.bottom.min(b.bottom))
}

pub fn is_empty(area: &RECT) -> bool {
    area.left >= area.right || area.top >= area.bottom
}

pub struct Image {
    pub width: i32,
    pub height: i32,
    pixels: Vec<[u8; 4]>, // red, green, blue, alpha
}

impl Image {
    /// The pictures are inside the exe, so they are always right.
    pub fn read(data: &[u8]) -> Image {
        let mut reader = png::Decoder::new(std::io::Cursor::new(data)).read_info().expect("bad picture");
        let mut bytes = vec![0; reader.output_buffer_size().expect("bad picture")];
        let info = reader.next_frame(&mut bytes).expect("bad picture");
        let size = info.color_type.samples();
        let pixels = bytes.chunks_exact(size).map(|pixel| [pixel[0], pixel[1], pixel[2], if size == 4 { pixel[3] } else { 255 }]);
        Image { width: info.width as i32, height: info.height as i32, pixels: pixels.collect() }
    }
}

/// Bitmap in memory. Drawing changes only the pixels inside `clip`.
pub struct Canvas {
    pub dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    pixels: *mut u32,
    pub width: i32,
    pub height: i32,
    pub clip: RECT,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Canvas {
        let (width, height) = (width.max(1), height.max(1));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // first row on top
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = null_mut();
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).expect("no memory for the window");
            let old_bitmap = SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            Canvas { dc, bitmap, old_bitmap, pixels: pixels.cast(), width, height, clip: rect(0, 0, width, height) }
        }
    }

    pub fn set_clip(&mut self, area: RECT) {
        self.clip = overlap(&area, &rect(0, 0, self.width, self.height));
        if is_empty(&self.clip) {
            self.clip = RECT::default(); // Windows would swap the sides
        }
        unsafe {
            SelectClipRgn(self.dc, None);
            IntersectClipRect(self.dc, self.clip.left, self.clip.top, self.clip.right, self.clip.bottom);
        }
    }

    pub fn shows(&self, area: &RECT) -> bool {
        !is_empty(&overlap(area, &self.clip))
    }

    /// One row of pixels. The part must be inside the bitmap.
    fn line(&mut self, y: i32, left: i32, right: i32) -> &mut [u32] {
        assert!(0 <= y && y < self.height && 0 <= left && left <= right && right <= self.width);
        // the bitmap has width * height pixels, see new(), and the assert checks the place
        unsafe { std::slice::from_raw_parts_mut(self.pixels.add((y * self.width + left) as usize), (right - left) as usize) }
    }

    pub fn fill(&mut self, area: RECT, color: u32) {
        let area = overlap(&area, &self.clip);
        if !is_empty(&area) {
            for y in area.top..area.bottom {
                self.line(y, area.left, area.right).fill(color);
            }
        }
    }

    /// Bring everything in this area closer to one color. part 0 = no change, 1 = only this color.
    pub fn fade(&mut self, area: RECT, color: u32, part: f32) {
        let area = overlap(&area, &self.clip);
        if !is_empty(&area) {
            for y in area.top..area.bottom {
                for pixel in self.line(y, area.left, area.right) {
                    *pixel = mix(*pixel, color, part);
                }
            }
        }
    }

    /// Border of 1 pixel.
    pub fn frame(&mut self, area: RECT, color: u32) {
        let RECT { left, top, right, bottom } = area;
        for side in [
            rect(left, top, right, top + 1),
            rect(left, bottom - 1, right, bottom),
            rect(left, top, left + 1, bottom),
            rect(right - 1, top, right, bottom),
        ] {
            self.fill(side, color);
        }
    }

    pub fn image(&mut self, image: &Image, x: i32, y: i32) {
        self.part(image, rect(0, 0, image.width, image.height), x, y);
    }

    /// Draw one small picture out of a sheet.
    pub fn part(&mut self, image: &Image, from: RECT, x: i32, y: i32) {
        let (width, height) = (from.right - from.left, from.bottom - from.top);
        let area = overlap(&rect(x, y, x + width, y + height), &self.clip);
        if is_empty(&area) {
            return;
        }
        for row in area.top..area.bottom {
            let start = ((from.top + row - y) * image.width + from.left + area.left - x) as usize;
            let line = self.line(row, area.left, area.right);
            for (pixel, &[r, g, b, alpha]) in line.iter_mut().zip(&image.pixels[start..]) {
                let new = u32::from_be_bytes([0, r, g, b]);
                *pixel = if alpha == 255 { new } else { mix(*pixel, new, f32::from(alpha) / 255.0) };
            }
        }
    }

    /// Thick line with round ends and smooth edges. A circle if both ends are the same.
    pub fn round_line(&mut self, x1: f32, x2: f32, y: f32, radius: f32, color: u32) {
        let area = rect((x1 - radius) as i32 - 1, (y - radius) as i32 - 1, (x2 + radius) as i32 + 2, (y + radius) as i32 + 2);
        let area = overlap(&area, &self.clip);
        if is_empty(&area) {
            return;
        }
        for row in area.top..area.bottom {
            for (pixel, column) in self.line(row, area.left, area.right).iter_mut().zip(area.left..) {
                let (px, py) = (column as f32 + 0.5, row as f32 + 0.5);
                let distance = (px - px.clamp(x1, x2)).hypot(py - y);
                *pixel = mix(*pixel, color, (radius + 0.5 - distance).clamp(0.0, 1.0));
            }
        }
    }

    /// Small triangle that points down, or up.
    pub fn arrow(&mut self, x: i32, y: i32, up: bool, color: u32) {
        for i in 0..4 {
            let row = if up { y + 3 - i } else { y + i };
            self.fill(rect(x - 3 + i, row, x + 4 - i, row + 1), color);
        }
    }

    /// Small triangle that points left, or right.
    pub fn side_arrow(&mut self, x: i32, y: i32, left: bool, color: u32) {
        for i in 0..4 {
            let column = if left { x + 3 - i } else { x + i };
            self.fill(rect(column, y - 3 + i, column + 1, y + 4 - i), color);
        }
    }

    /// One line of text, in the middle of the height of `area`. Text outside of `area` is cut.
    pub fn text(&mut self, text: &str, area: RECT, style: Font, ink: u32, align: DRAW_TEXT_FORMAT) {
        if text.is_empty() || !self.shows(&area) {
            return;
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut area = area;
        unsafe {
            let old = SelectObject(self.dc, font(style).into());
            SetTextColor(self.dc, color(ink));
            DrawTextW(self.dc, &mut wide, &mut area, align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            SelectObject(self.dc, old);
            let _ = GdiFlush(); // Windows must be ready before we change pixels again
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_only_inside() {
        assert_eq!((mix(0x102030, 0xffffff, 0.0), mix(0x102030, 0xff00ff, 1.0)), (0x102030, 0xff00ff));
        assert_eq!(color(0x102030).0, 0x302010);
        let mut canvas = Canvas::new(10, 10);
        canvas.set_clip(rect(2, 2, 5, 5));
        canvas.fill(rect(-5, -5, 50, 50), GOLD);
        canvas.round_line(-3.0, 20.0, 9.0, 30.0, TEAL);
        assert_eq!((canvas.line(1, 0, 10)[3], canvas.line(3, 0, 10)[3], canvas.line(3, 0, 10)[5]), (0, TEAL, 0));
    }
}

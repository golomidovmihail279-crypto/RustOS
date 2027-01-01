use bootloader_api::info::{FrameBuffer, FrameBufferInfo, PixelFormat};
use core::fmt::{self, Write};
use rustos_input_core::{Key, KeyEvent};

const BACKGROUND_TOP: (u8, u8, u8) = (7, 12, 24);
const BACKGROUND_BOTTOM: (u8, u8, u8) = (16, 29, 52);
const LOGO_COLOR: (u8, u8, u8) = (94, 190, 255);
const ACCENT_COLOR: (u8, u8, u8) = (45, 114, 170);

/// Draws a small RustOS startup splash directly into the bootloader framebuffer.
///
/// Returns false when the framebuffer format or dimensions are unsupported.
pub fn draw_boot_splash(framebuffer: &mut FrameBuffer) -> bool {
    let info = framebuffer.info();

    if info.width == 0
        || info.height == 0
        || info.bytes_per_pixel == 0
        || info.stride < info.width
        || !supports_format(info)
    {
        return false;
    }

    let pixels = framebuffer.buffer_mut();

    for y in 0..info.height {
        let amount = (y.saturating_mul(255) / info.height.max(1)) as u16;
        let background = blend(BACKGROUND_TOP, BACKGROUND_BOTTOM, amount);

        for x in 0..info.width {
            set_pixel(pixels, info, x, y, background);
        }
    }

    let scale = (info.width / 80).min(info.height / 24).clamp(1, 6);
    let glyph_width = 5 * scale;
    let glyph_height = 7 * scale;
    let spacing = 2 * scale;
    let text_width = 6 * glyph_width + 5 * spacing;
    let start_x = info.width.saturating_sub(text_width) / 2;
    let start_y = info.height.saturating_sub(glyph_height) / 2;

    let letters = [b'R', b'U', b'S', b'T', b'O', b'S'];
    for (index, letter) in letters.iter().enumerate() {
        if let Some(rows) = glyph(*letter) {
            let left = start_x + index * (glyph_width + spacing);
            draw_glyph(pixels, info, left, start_y, scale, rows, LOGO_COLOR);
        }
    }

    let line_width = (text_width / 2).max(12).min(info.width);
    let line_x = info.width.saturating_sub(line_width) / 2;
    let line_y = (start_y + glyph_height + 3 * scale).min(info.height.saturating_sub(1));
    draw_rect(
        pixels,
        info,
        line_x,
        line_y,
        line_width,
        scale.max(1),
        ACCENT_COLOR,
    );

    true
}


/// A low-overhead text console rendered directly into the bootloader framebuffer.
///
/// It owns no heap memory and performs all drawing with bounded framebuffer writes.
/// The console is intentionally single-screen and single-task until the kernel has
/// a real scheduler and a desktop/window service.
pub struct TextConsole<'a> {
    buffer: &'a mut [u8],
    info: FrameBufferInfo,
    cursor_x: usize,
    cursor_y: usize,
    columns: usize,
    rows: usize,
    scale: usize,
}

impl<'a> TextConsole<'a> {
    /// Creates a console over an owned framebuffer byte slice.
    ///
    /// The caller must pass the framebuffer's complete mutable buffer and its
    /// matching layout, obtained from the bootloader framebuffer object.
    pub fn new(buffer: &'a mut [u8], info: FrameBufferInfo) -> Option<Self> {
        if info.width == 0
            || info.height == 0
            || info.bytes_per_pixel == 0
            || info.stride < info.width
            || !supports_format(info)
        {
            return None;
        }

        let required_bytes = info
            .stride
            .checked_mul(info.bytes_per_pixel)?
            .checked_mul(info.height)?;
        if required_bytes > buffer.len() || required_bytes > info.byte_len {
            return None;
        }

        let scale = if info.width >= 1600 { 2 } else { 1 };
        let cell_width = 6 * scale;
        let cell_height = 8 * scale;
        let columns = info.width / cell_width;
        let rows = info.height / cell_height;
        if columns < 20 || rows < 8 {
            return None;
        }

        let mut console = Self {
            buffer,
            info,
            cursor_x: 0,
            cursor_y: 0,
            columns,
            rows,
            scale,
        };
        console.clear();
        Some(console)
    }

    /// Clears the screen and returns the text cursor to the upper-left corner.
    pub fn clear(&mut self) {
        self.cursor_x = 0;
        self.cursor_y = 0;
        draw_rect(
            self.buffer,
            self.info,
            0,
            0,
            self.info.width,
            self.info.height,
            (8, 14, 25),
        );
    }

    /// Adds a keyboard event to the visible console.
    pub fn push_key_event(&mut self, event: KeyEvent) {
        if !event.pressed {
            return;
        }

        match event.key {
            Key::Character(character) => {
                let _ = self.write_char(character);
            }
            Key::Enter => {
                let _ = self.write_str("\n> ");
            }
            Key::Backspace => self.backspace(),
            Key::Tab => {
                let _ = self.write_str("    ");
            }
            Key::Escape => {
                let _ = self.write_str("[ESC]");
            }
            Key::ArrowUp => {
                let _ = self.write_str("[UP]");
            }
            Key::ArrowDown => {
                let _ = self.write_str("[DOWN]");
            }
            Key::ArrowLeft => {
                let _ = self.write_str("[LEFT]");
            }
            Key::ArrowRight => {
                let _ = self.write_str("[RIGHT]");
            }
            Key::ShiftLeft | Key::ShiftRight | Key::CapsLock | Key::Unknown(_) => {}
        }
    }

    fn put_character(&mut self, character: char) {
        match character {
            '\n' => self.new_line(),
            '\r' => self.cursor_x = 0,
            '\x08' => self.backspace(),
            '\t' => {
                for _ in 0..4 {
                    self.put_printable(b' ');
                }
            }
            value if value.is_ascii_control() => {}
            value if value.is_ascii() => self.put_printable(value as u8),
            _ => self.put_printable(b'?'),
        }
    }

    fn put_printable(&mut self, character: u8) {
        if self.cursor_x >= self.columns {
            self.new_line();
        }

        let x = self.cursor_x * 6 * self.scale;
        let y = self.cursor_y * 8 * self.scale;
        let cell_width = 6 * self.scale;
        let cell_height = 8 * self.scale;

        draw_rect(
            self.buffer,
            self.info,
            x,
            y,
            cell_width,
            cell_height,
            (8, 14, 25),
        );

        let rows = glyph(character).unwrap_or_else(|| glyph(b'?').unwrap_or([0; 7]));
        draw_glyph(
            self.buffer,
            self.info,
            x,
            y,
            self.scale,
            rows,
            (224, 233, 246),
        );

        self.cursor_x += 1;
        if self.cursor_x >= self.columns {
            self.new_line();
        }
    }

    fn new_line(&mut self) {
        self.cursor_x = 0;
        self.cursor_y += 1;
        if self.cursor_y >= self.rows {
            self.scroll();
        }
    }

    fn backspace(&mut self) {
        // Do not cross an explicit or wrapped line boundary.
        if self.cursor_x == 0 {
            return;
        }
        self.cursor_x -= 1;

        let x = self.cursor_x * 6 * self.scale;
        let y = self.cursor_y * 8 * self.scale;
        draw_rect(
            self.buffer,
            self.info,
            x,
            y,
            6 * self.scale,
            8 * self.scale,
            (8, 14, 25),
        );
    }

    fn scroll(&mut self) {
        let Some(row_bytes) = self.info.stride.checked_mul(self.info.bytes_per_pixel) else {
            return;
        };
        let Some(shift_bytes) = row_bytes.checked_mul(8 * self.scale) else {
            return;
        };
        let Some(active_bytes) = row_bytes.checked_mul(self.info.height) else {
            return;
        };
        let active_bytes = active_bytes.min(self.buffer.len());

        if shift_bytes < active_bytes {
            self.buffer.copy_within(shift_bytes..active_bytes, 0);
            let last_row_y = self.rows.saturating_sub(1) * 8 * self.scale;
            draw_rect(
                self.buffer,
                self.info,
                0,
                last_row_y,
                self.info.width,
                8 * self.scale,
                (8, 14, 25),
            );
        }

        self.cursor_y = self.rows.saturating_sub(1);
    }
}

impl Write for TextConsole<'_> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        for character in value.chars() {
            self.put_character(character);
        }
        Ok(())
    }
}

fn supports_format(info: FrameBufferInfo) -> bool {
    match info.pixel_format {
        PixelFormat::Rgb | PixelFormat::Bgr => info.bytes_per_pixel >= 3,
        PixelFormat::U8 => info.bytes_per_pixel >= 1,
        PixelFormat::Unknown {
            red_position,
            green_position,
            blue_position,
        } => {
            channel_fits(red_position, info.bytes_per_pixel)
                && channel_fits(green_position, info.bytes_per_pixel)
                && channel_fits(blue_position, info.bytes_per_pixel)
        }
        _ => false,
    }
}

fn channel_fits(position: u8, bytes_per_pixel: usize) -> bool {
    position % 8 == 0 && usize::from(position / 8) < bytes_per_pixel
}

fn blend(
    start: (u8, u8, u8),
    end: (u8, u8, u8),
    amount: u16,
) -> (u8, u8, u8) {
    let amount = amount.min(255);
    let mix = |a: u8, b: u8| {
        let a = u16::from(a);
        let b = u16::from(b);
        ((a * (255 - amount) + b * amount) / 255) as u8
    };

    (mix(start.0, end.0), mix(start.1, end.1), mix(start.2, end.2))
}

fn set_pixel(
    buffer: &mut [u8],
    info: FrameBufferInfo,
    x: usize,
    y: usize,
    color: (u8, u8, u8),
) {
    if x >= info.width || y >= info.height {
        return;
    }

    let Some(pixel_index) = y
        .checked_mul(info.stride)
        .and_then(|row| row.checked_add(x))
    else {
        return;
    };

    let Some(start) = pixel_index.checked_mul(info.bytes_per_pixel) else {
        return;
    };
    let Some(end) = start.checked_add(info.bytes_per_pixel) else {
        return;
    };
    let Some(pixel) = buffer.get_mut(start..end) else {
        return;
    };

    match info.pixel_format {
        PixelFormat::Rgb => {
            pixel[0] = color.0;
            pixel[1] = color.1;
            pixel[2] = color.2;
        }
        PixelFormat::Bgr => {
            pixel[0] = color.2;
            pixel[1] = color.1;
            pixel[2] = color.0;
        }
        PixelFormat::U8 => {
            pixel[0] = ((u16::from(color.0) * 77
                + u16::from(color.1) * 150
                + u16::from(color.2) * 29)
                >> 8) as u8;
        }
        PixelFormat::Unknown {
            red_position,
            green_position,
            blue_position,
        } => {
            pixel.fill(0);
            write_channel(pixel, red_position, color.0);
            write_channel(pixel, green_position, color.1);
            write_channel(pixel, blue_position, color.2);
        }
        _ => {}
    }
}

fn write_channel(pixel: &mut [u8], bit_position: u8, value: u8) {
    if bit_position % 8 != 0 {
        return;
    }

    if let Some(channel) = pixel.get_mut(usize::from(bit_position / 8)) {
        *channel = value;
    }
}

fn draw_rect(
    buffer: &mut [u8],
    info: FrameBufferInfo,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    color: (u8, u8, u8),
) {
    let right = x.saturating_add(width).min(info.width);
    let bottom = y.saturating_add(height).min(info.height);

    for py in y.min(info.height)..bottom {
        for px in x.min(info.width)..right {
            set_pixel(buffer, info, px, py, color);
        }
    }
}

fn draw_glyph(
    buffer: &mut [u8],
    info: FrameBufferInfo,
    x: usize,
    y: usize,
    scale: usize,
    rows: [u8; 7],
    color: (u8, u8, u8),
) {
    for (row_index, row_bits) in rows.iter().enumerate() {
        for column in 0..5 {
            if row_bits & (1 << (4 - column)) == 0 {
                continue;
            }

            draw_rect(
                buffer,
                info,
                x + column * scale,
                y + row_index * scale,
                scale,
                scale,
                color,
            );
        }
    }
}

fn glyph(letter: u8) -> Option<[u8; 7]> {
    Some(match letter.to_ascii_uppercase() {
        b' ' => [0, 0, 0, 0, 0, 0, 0],
        b'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110],
        b'6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        b'.' => [0, 0, 0, 0, 0, 0b00100, 0b00100],
        b',' => [0, 0, 0, 0, 0b00100, 0b00100, 0b01000],
        b':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        b';' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0b01000],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        b'=' => [0, 0b11111, 0, 0b11111, 0, 0, 0],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'\\' => [0b10000, 0b01000, 0b01000, 0b00100, 0b00010, 0b00010, 0b00001],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b'[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        b']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        b'<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        b'>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        b'\'' => [0b00100, 0b00100, 0b00010, 0, 0, 0, 0],
        b'"' => [0b01010, 0b01010, 0b01010, 0, 0, 0, 0],
        b'#' => [0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0, 0],
        b'%' => [0b11001, 0b11010, 0b00100, 0b01000, 0b10110, 0b00110, 0],
        b'*' => [0, 0b10101, 0b01110, 0b11111, 0b01110, 0b10101, 0],
        b'|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        _ => return None,
    })
}

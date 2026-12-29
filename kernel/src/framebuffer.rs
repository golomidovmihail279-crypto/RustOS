use bootloader_api::info::{FrameBuffer, FrameBufferInfo, PixelFormat};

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
    match letter {
        b'R' => Some([0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001]),
        b'U' => Some([0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        b'S' => Some([0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110]),
        b'T' => Some([0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100]),
        b'O' => Some([0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        _ => None,
    }
}

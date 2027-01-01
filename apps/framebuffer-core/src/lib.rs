#![no_std]

/// Pixel layout used by a framebuffer supplied by firmware or a bootloader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb,
    Bgr,
    U8,
    Unknown {
        red_position: u8,
        green_position: u8,
        blue_position: u8,
    },
    Unsupported,
}

/// Validated framebuffer geometry. Padding at the end of each scanline is
/// represented by \`stride\`, measured in pixels rather than bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramebufferInfo {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub bytes_per_pixel: usize,
    pub pixel_format: PixelFormat,
}

/// Fills a clipped rectangle and returns the number of pixels written.
///
/// The routine validates each scanline once, then writes contiguous pixels
/// without repeating coordinate, multiplication, and slice-bound checks for
/// every individual pixel. It performs no allocation and is suitable for
/// no_std kernels running on older CPUs.
pub fn fill_rect(
    buffer: &mut [u8],
    info: FramebufferInfo,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    color: (u8, u8, u8),
) -> usize {
    if !valid_layout(info) || width == 0 || height == 0 {
        return 0;
    }

    let left = x.min(info.width);
    let top = y.min(info.height);
    let right = x.saturating_add(width).min(info.width);
    let bottom = y.saturating_add(height).min(info.height);
    if left >= right || top >= bottom {
        return 0;
    }

    let Some(row_stride_bytes) = info.stride.checked_mul(info.bytes_per_pixel) else {
        return 0;
    };
    let Some(left_bytes) = left.checked_mul(info.bytes_per_pixel) else {
        return 0;
    };
    let Some(row_bytes) = (right - left).checked_mul(info.bytes_per_pixel) else {
        return 0;
    };

    let mut written = 0usize;
    for row in top..bottom {
        let Some(row_start) = row.checked_mul(row_stride_bytes) else {
            break;
        };
        let Some(start) = row_start.checked_add(left_bytes) else {
            break;
        };
        let Some(end) = start.checked_add(row_bytes) else {
            break;
        };
        let Some(scanline) = buffer.get_mut(start..end) else {
            break;
        };

        write_scanline(scanline, info.bytes_per_pixel, info.pixel_format, color);
        written = written.saturating_add(right - left);
    }

    written
}

/// Writes one pixel when both the framebuffer layout and destination are valid.
pub fn set_pixel(
    buffer: &mut [u8],
    info: FramebufferInfo,
    x: usize,
    y: usize,
    color: (u8, u8, u8),
) -> bool {
    if !valid_layout(info) || x >= info.width || y >= info.height {
        return false;
    }

    let Some(pixel_index) = y
        .checked_mul(info.stride)
        .and_then(|row| row.checked_add(x))
    else {
        return false;
    };
    let Some(start) = pixel_index.checked_mul(info.bytes_per_pixel) else {
        return false;
    };
    let Some(end) = start.checked_add(info.bytes_per_pixel) else {
        return false;
    };
    let Some(pixel) = buffer.get_mut(start..end) else {
        return false;
    };

    write_pixel(pixel, info.pixel_format, color);
    true
}

fn valid_layout(info: FramebufferInfo) -> bool {
    if info.width == 0
        || info.height == 0
        || info.bytes_per_pixel == 0
        || info.stride < info.width
    {
        return false;
    }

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
        PixelFormat::Unsupported => false,
    }
}

fn channel_fits(position: u8, bytes_per_pixel: usize) -> bool {
    position % 8 == 0 && usize::from(position / 8) < bytes_per_pixel
}

fn write_scanline(
    scanline: &mut [u8],
    bytes_per_pixel: usize,
    format: PixelFormat,
    color: (u8, u8, u8),
) {
    match (format, bytes_per_pixel) {
        (PixelFormat::Rgb, 3) => {
            for pixel in scanline.chunks_exact_mut(3) {
                pixel.copy_from_slice(&[color.0, color.1, color.2]);
            }
        }
        (PixelFormat::Bgr, 3) => {
            for pixel in scanline.chunks_exact_mut(3) {
                pixel.copy_from_slice(&[color.2, color.1, color.0]);
            }
        }
        (PixelFormat::U8, 1) => {
            scanline.fill(luminance(color));
        }
        _ => {
            for pixel in scanline.chunks_exact_mut(bytes_per_pixel) {
                write_pixel(pixel, format, color);
            }
        }
    }
}

fn write_pixel(pixel: &mut [u8], format: PixelFormat, color: (u8, u8, u8)) {
    match format {
        PixelFormat::Rgb => {
            if pixel.len() >= 3 {
                pixel[0] = color.0;
                pixel[1] = color.1;
                pixel[2] = color.2;
            }
        }
        PixelFormat::Bgr => {
            if pixel.len() >= 3 {
                pixel[0] = color.2;
                pixel[1] = color.1;
                pixel[2] = color.0;
            }
        }
        PixelFormat::U8 => {
            if let Some(value) = pixel.first_mut() {
                *value = luminance(color);
            }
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
        PixelFormat::Unsupported => {}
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

fn luminance(color: (u8, u8, u8)) -> u8 {
    ((u16::from(color.0) * 77
        + u16::from(color.1) * 150
        + u16::from(color.2) * 29)
        >> 8) as u8
}

#[cfg(test)]
mod tests {
    use super::{fill_rect, set_pixel, FramebufferInfo, PixelFormat};

    fn info(width: usize, height: usize, stride: usize, bpp: usize, pixel_format: PixelFormat) -> FramebufferInfo {
        FramebufferInfo { width, height, stride, bytes_per_pixel: bpp, pixel_format }
    }

    #[test]
    fn fills_clipped_rgb_rows_and_preserves_scanline_padding() {
        let layout = info(3, 2, 4, 3, PixelFormat::Rgb);
        let mut buffer = [0xEE_u8; 24];

        let written = fill_rect(&mut buffer, layout, 1, 0, usize::MAX, 2, (10, 20, 30));

        assert_eq!(written, 4);
        assert_eq!(&buffer[0..3], &[0xEE; 3]);
        assert_eq!(&buffer[3..9], &[10, 20, 30, 10, 20, 30]);
        assert_eq!(&buffer[9..12], &[0xEE; 3]);
        assert_eq!(&buffer[12..15], &[0xEE; 3]);
        assert_eq!(&buffer[15..21], &[10, 20, 30, 10, 20, 30]);
        assert_eq!(&buffer[21..24], &[0xEE; 3]);
    }

    #[test]
    fn fast_bgr_scanline_swaps_red_and_blue() {
        let layout = info(2, 1, 2, 3, PixelFormat::Bgr);
        let mut buffer = [0_u8; 6];
        assert_eq!(fill_rect(&mut buffer, layout, 0, 0, 2, 1, (1, 2, 3)), 2);
        assert_eq!(buffer, [3, 2, 1, 3, 2, 1]);
    }

    #[test]
    fn rgb_with_four_byte_pixels_preserves_the_reserved_byte() {
        let layout = info(1, 1, 1, 4, PixelFormat::Rgb);
        let mut buffer = [0xA5; 4];
        assert!(set_pixel(&mut buffer, layout, 0, 0, (11, 22, 33)));
        assert_eq!(buffer, [11, 22, 33, 0xA5]);
    }

    #[test]
    fn fills_u8_framebuffer_with_weighted_luminance() {
        let layout = info(3, 1, 3, 1, PixelFormat::U8);
        let mut buffer = [0_u8; 3];
        assert_eq!(fill_rect(&mut buffer, layout, 0, 0, 3, 1, (255, 0, 0)), 3);
        assert_eq!(buffer, [76, 76, 76]);
    }

    #[test]
    fn supports_custom_channel_positions() {
        let layout = info(
            1,
            1,
            1,
            4,
            PixelFormat::Unknown {
                red_position: 16,
                green_position: 8,
                blue_position: 0,
            },
        );
        let mut buffer = [0xFF; 4];
        assert!(set_pixel(&mut buffer, layout, 0, 0, (1, 2, 3)));
        assert_eq!(buffer, [3, 2, 1, 0]);
    }

    #[test]
    fn rejects_invalid_layout_and_out_of_bounds_pixels() {
        let invalid = info(2, 2, 1, 3, PixelFormat::Rgb);
        let mut buffer = [0_u8; 16];
        assert_eq!(fill_rect(&mut buffer, invalid, 0, 0, 2, 2, (1, 2, 3)), 0);
        assert!(!set_pixel(&mut buffer, invalid, 0, 0, (1, 2, 3)));

        let valid = info(2, 2, 2, 3, PixelFormat::Rgb);
        assert!(!set_pixel(&mut buffer, valid, 2, 0, (1, 2, 3)));
        assert!(!set_pixel(&mut buffer, valid, 0, 2, (1, 2, 3)));
    }

    #[test]
    fn safely_stops_when_the_backing_buffer_is_short() {
        let layout = info(2, 2, 2, 3, PixelFormat::Rgb);
        let mut buffer = [0_u8; 9];
        assert_eq!(fill_rect(&mut buffer, layout, 0, 0, 2, 2, (7, 8, 9)), 2);
        assert_eq!(&buffer[0..6], &[7, 8, 9, 7, 8, 9]);
        assert_eq!(&buffer[6..9], &[0, 0, 0]);
    }

    #[test]
    fn does_nothing_for_empty_or_unsupported_rectangles() {
        let layout = info(2, 2, 2, 4, PixelFormat::Unsupported);
        let mut buffer = [0_u8; 16];
        assert_eq!(fill_rect(&mut buffer, layout, 0, 0, 2, 2, (1, 2, 3)), 0);
        let supported = info(2, 2, 2, 3, PixelFormat::Rgb);
        assert_eq!(fill_rect(&mut buffer, supported, 0, 0, 0, 2, (1, 2, 3)), 0);
    }
}

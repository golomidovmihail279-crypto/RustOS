use bootloader_api::info::{FrameBuffer, FrameBufferInfo, PixelFormat};
use core::fmt::{self, Write};
use rustos_input_core::{Key, KeyEvent};
use crate::mouse::MouseEvent;

const BACKGROUND_TOP: (u8, u8, u8) = (7, 12, 24);
const BACKGROUND_BOTTOM: (u8, u8, u8) = (16, 29, 52);
const LOGO_COLOR: (u8, u8, u8) = (94, 190, 255);
const ACCENT_COLOR: (u8, u8, u8) = (45, 114, 170);

const CURSOR_WIDTH: usize = 12;
const CURSOR_HEIGHT: usize = 16;
const CURSOR_MAX_BYTES_PER_PIXEL: usize = 8;
const CURSOR_SAVE_BYTES: usize =
    CURSOR_WIDTH * CURSOR_HEIGHT * CURSOR_MAX_BYTES_PER_PIXEL;
const CURSOR_SHAPE: [u16; CURSOR_HEIGHT] = [
    0b0000_0000_0001,
    0b0000_0000_0011,
    0b0000_0000_0111,
    0b0000_0000_1111,
    0b0000_0001_1111,
    0b0000_0011_1111,
    0b0000_0111_1111,
    0b0000_1111_1111,
    0b0001_1111_1111,
    0b0000_0111_1111,
    0b0000_0110_0011,
    0b0000_1100_0011,
    0b0001_1000_0011,
    0b0011_0000_0011,
    0b0110_0000_0011,
    0b0100_0000_0001,
];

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
                let _ = self.write_char('\n');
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



/// Boot-time facts exposed by the first graphical desktop.
#[derive(Clone, Copy)]
pub struct DesktopStats {
    pub cpu_brand: [u8; 48],
    pub usable_memory_mib: u64,
    pub heap_used: usize,
    pub heap_capacity: usize,
    pub keyboard_ready: bool,
    pub mouse_ready: bool,
    pub cpu_x64: bool,
    pub cpu_sse2: bool,
    pub cpu_nx: bool,
    pub security_wp: bool,
    pub security_smep: bool,
    pub security_smap: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DesktopPage {
    Home,
    System,
    Files,
    Browser,
    Writer,
    Terminal,
}

/// First framebuffer desktop shell.
///
/// It provides a rendered home screen, a start menu, and navigable application
/// windows. Files, browser, and Writer windows are honest status surfaces until
/// their device and process services exist. The terminal reuses the diagnostic
/// command loop in the kernel.
pub struct Desktop<'a> {
    buffer: &'a mut [u8],
    info: FrameBufferInfo,
    stats: DesktopStats,
    page: DesktopPage,
    menu_open: bool,
    menu_selection: usize,
    terminal_x: usize,
    terminal_y: usize,
    window_offset_x: i32,
    window_offset_y: i32,
    dragging_window: bool,
    cursor_x: usize,
    cursor_y: usize,
    cursor_buttons: u8,
    cursor_visible: bool,
    cursor_saved_width: usize,
    cursor_saved_height: usize,
    cursor_saved: [u8; CURSOR_SAVE_BYTES],
}

impl<'a> Desktop<'a> {
    pub fn new(
        buffer: &'a mut [u8],
        info: FrameBufferInfo,
        stats: DesktopStats,
    ) -> Option<Self> {
        if info.width < 640
            || info.height < 480
            || info.bytes_per_pixel == 0
            || info.stride < info.width
            || !supports_format(info)
        {
            return None;
        }

        let required = info
            .stride
            .checked_mul(info.bytes_per_pixel)?
            .checked_mul(info.height)?;
        if required > buffer.len() || required > info.byte_len {
            return None;
        }

        let mut desktop = Self {
            buffer,
            info,
            stats,
            page: DesktopPage::Home,
            menu_open: false,
            menu_selection: 0,
            terminal_x: 0,
            terminal_y: 0,
            window_offset_x: 0,
            window_offset_y: 0,
            dragging_window: false,
            cursor_x: info.width / 2,
            cursor_y: info.height / 2,
            cursor_buttons: 0,
            cursor_visible: false,
            cursor_saved_width: 0,
            cursor_saved_height: 0,
            cursor_saved: [0; CURSOR_SAVE_BYTES],
        };
        desktop.render();
        Some(desktop)
    }

    pub const fn is_terminal(&self) -> bool {
        matches!(self.page, DesktopPage::Terminal)
    }

    /// Handles desktop navigation. Returns true when the event belongs to the
    /// desktop shell and must not be passed to the diagnostic terminal.
    pub fn handle_key(&mut self, event: KeyEvent) -> bool {
        if !event.pressed {
            return !self.is_terminal();
        }

        if matches!(event.key, Key::Escape) {
            self.menu_open = false;
            self.page = DesktopPage::Home;
            self.render();
            return true;
        }

        if self.is_terminal() {
            return false;
        }

        if self.menu_open {
            match event.key {
                Key::ArrowUp => {
                    self.menu_selection = self.menu_selection.saturating_add(4) % 5;
                }
                Key::ArrowDown => {
                    self.menu_selection = (self.menu_selection + 1) % 5;
                }
                Key::Enter => {
                    self.open_menu_selection();
                }
                Key::Character('s') | Key::Character('S') => {
                    self.menu_open = false;
                }
                _ => {}
            }
            self.render();
            return true;
        }

        match event.key {
            Key::Character('s') | Key::Character('S') => {
                self.menu_open = true;
                self.menu_selection = 0;
            }
            Key::Character('h') | Key::Character('H') => self.page = DesktopPage::Home,
            Key::Character('1') => self.page = DesktopPage::System,
            Key::Character('2') => self.page = DesktopPage::Files,
            Key::Character('3') => self.page = DesktopPage::Browser,
            Key::Character('4') => self.page = DesktopPage::Writer,
            Key::Character('5') => {
                self.page = DesktopPage::Terminal;
                self.terminal_x = 0;
                self.terminal_y = 0;
            }
            _ => {}
        }

        self.render();
        true
    }

    /// Updates the saved-under pointer and handles clicks and title-bar dragging.
    pub fn handle_mouse(&mut self, event: MouseEvent) {
        let previous_buttons = self.cursor_buttons;
        self.restore_cursor();

        let max_x = self.info.width.saturating_sub(1).min(i32::MAX as usize) as i32;
        let max_y = self.info.height.saturating_sub(1).min(i32::MAX as usize) as i32;
        self.cursor_x = (self.cursor_x as i32)
            .saturating_add(i32::from(event.delta_x))
            .clamp(0, max_x) as usize;
        self.cursor_y = (self.cursor_y as i32)
            .saturating_add(i32::from(event.delta_y))
            .clamp(0, max_y) as usize;

        let left_down = event.buttons & 0x01 != 0;
        let left_pressed = left_down && previous_buttons & 0x01 == 0;
        self.cursor_buttons = event.buttons;

        let mut redraw = false;
        if self.dragging_window {
            if left_down {
                if event.delta_x != 0 || event.delta_y != 0 {
                    let min_offset_x = -16;
                    let max_offset_x = self.info.width.saturating_sub(86 + 220) as i32;
                    let min_offset_y = -16;
                    let max_offset_y = self.info.height.saturating_sub(54 + 150) as i32;
                    self.window_offset_x = self
                        .window_offset_x
                        .saturating_add(i32::from(event.delta_x))
                        .clamp(min_offset_x, max_offset_x.max(min_offset_x));
                    self.window_offset_y = self
                        .window_offset_y
                        .saturating_add(i32::from(event.delta_y))
                        .clamp(min_offset_y, max_offset_y.max(min_offset_y));
                    redraw = true;
                }
            } else {
                self.dragging_window = false;
            }
        } else if left_pressed {
            redraw = self.pointer_press();
        }

        if redraw {
            self.render();
        } else {
            self.draw_cursor();
        }
    }

    /// Echoes a key into the terminal window when it is open.
    pub fn push_key_event(&mut self, event: KeyEvent) {
        if !self.is_terminal() || !event.pressed {
            return;
        }

        self.restore_cursor();
        match event.key {
            Key::Character(character) => self.terminal_put_character(character),
            Key::Enter => self.terminal_put_character('\n'),
            Key::Backspace => self.terminal_backspace(),
            Key::Tab => {
                for _ in 0..4 {
                    self.terminal_put_character(' ');
                }
            }
            _ => {}
        }
        self.draw_cursor();
    }

    /// Clears terminal output without hiding the desktop window.
    pub fn clear(&mut self) {
        self.restore_cursor();
        if self.is_terminal() {
            self.render_terminal_body();
            self.draw_cursor();
        } else {
            self.render();
        }
    }

    fn open_menu_selection(&mut self) {
        self.page = match self.menu_selection {
            0 => DesktopPage::System,
            1 => DesktopPage::Files,
            2 => DesktopPage::Browser,
            3 => DesktopPage::Writer,
            _ => DesktopPage::Terminal,
        };
        self.menu_open = false;
        if self.is_terminal() {
            self.terminal_x = 0;
            self.terminal_y = 0;
        }
    }

    fn render(&mut self) {
        self.restore_cursor();
        self.draw_wallpaper();
        self.draw_top_bar();
        self.draw_dock();
        self.draw_taskbar();

        match self.page {
            DesktopPage::Home => self.draw_home(),
            DesktopPage::System => self.draw_system_window(),
            DesktopPage::Files => self.draw_status_window(
                "FILE MANAGER",
                "STORAGE DRIVER NOT AVAILABLE",
                "THE FAT32 READER CORE IS PRESENT, BUT NO PHYSICAL DISK DRIVER",
                "OR MOUNTED FILESYSTEM IS CONNECTED YET.",
                "INTERNAL DISKS ARE NOT MODIFIED BY THIS PREVIEW.",
            ),
            DesktopPage::Browser => self.draw_status_window(
                "RUSTOS BROWSER",
                "BROWSER CORE: EARLY DEVELOPMENT",
                "HTML TOKENIZER AND BASIC DOCUMENT MODEL TESTS EXIST.",
                "NETWORK, TCP/IP, TLS, PAGE RENDERING AND TABS ARE NOT READY.",
                "THIS WINDOW IS A STATUS VIEW, NOT A WORKING WEB BROWSER.",
            ),
            DesktopPage::Writer => self.draw_status_window(
                "RUSTOS WRITER",
                "DOCUMENT CORE: AVAILABLE FOR TESTING",
                "TEXT MODEL, EDIT OPERATIONS AND PAGE LAYOUT CORE EXIST.",
                "GRAPHICAL EDITOR, FILE ACCESS AND DOCX/ODT SUPPORT ARE NOT READY.",
                "THIS WINDOW IS A STATUS VIEW, NOT A FINISHED OFFICE APP.",
            ),
            DesktopPage::Terminal => self.draw_terminal_window(),
        }

        if self.menu_open {
            self.draw_start_menu();
        }
        self.draw_cursor();
    }

    fn draw_wallpaper(&mut self) {
        for y in 0..self.info.height {
            let amount = (y.saturating_mul(255) / self.info.height.max(1)) as u16;
            let color = blend((8, 18, 35), (17, 43, 68), amount);
            draw_rect(self.buffer, self.info, 0, y, self.info.width, 1, color);
        }

        let w = self.info.width;
        let h = self.info.height;
        draw_rect(
            self.buffer,
            self.info,
            w.saturating_mul(2) / 3,
            h.saturating_mul(2) / 3,
            w / 3,
            h / 3,
            (14, 34, 58),
        );
        draw_rect(
            self.buffer,
            self.info,
            w.saturating_mul(3) / 4,
            h.saturating_mul(3) / 4,
            w / 4,
            h / 4,
            (19, 51, 79),
        );
        draw_rect(
            self.buffer,
            self.info,
            w.saturating_mul(5) / 6,
            h.saturating_mul(5) / 6,
            w / 6,
            h / 6,
            (24, 62, 94),
        );
    }

    fn draw_top_bar(&mut self) {
        draw_rect(self.buffer, self.info, 0, 0, self.info.width, 34, (5, 12, 24));
        draw_text(self.buffer, self.info, 18, 10, "RUSTOS", 2, (102, 202, 255));
        draw_text(
            self.buffer,
            self.info,
            116,
            13,
            "CORE 2 DEVELOPMENT PREVIEW",
            1,
            (170, 190, 211),
        );
        draw_text(
            self.buffer,
            self.info,
            self.info.width.saturating_sub(148),
            13,
            "BUILD 0.1",
            1,
            (135, 165, 190),
        );
    }

    fn draw_dock(&mut self) {
        let x = 12;
        let y = 52;
        let width = 58;
        let height = self.info.height.saturating_sub(112);
        draw_rect(self.buffer, self.info, x, y, width, height, (8, 17, 31));

        let entries = [
            (b'H', "HOME"),
            (b'1', "SYSTEM"),
            (b'2', "FILES"),
            (b'3', "WEB"),
            (b'4', "WRITE"),
            (b'5', "TERM"),
        ];

        for (index, (letter, label)) in entries.iter().enumerate() {
            let top = y + 12 + index * 64;
            if top + 50 >= self.info.height.saturating_sub(48) {
                break;
            }
            let active = match index {
                0 => self.page == DesktopPage::Home,
                1 => self.page == DesktopPage::System,
                2 => self.page == DesktopPage::Files,
                3 => self.page == DesktopPage::Browser,
                4 => self.page == DesktopPage::Writer,
                _ => self.page == DesktopPage::Terminal,
            };
            let bg = if active { (28, 91, 137) } else { (18, 35, 55) };
            draw_rect(self.buffer, self.info, x + 7, top, 44, 44, bg);
            if let Some(rows) = glyph(*letter) {
                draw_glyph(self.buffer, self.info, x + 20, top + 12, 2, rows, (224, 240, 255));
            }
            draw_text(self.buffer, self.info, x + 8, top + 47, label, 1, (160, 185, 207));
        }
    }

    fn draw_taskbar(&mut self) {
        let y = self.info.height.saturating_sub(42);
        draw_rect(self.buffer, self.info, 0, y, self.info.width, 42, (5, 12, 24));
        draw_rect(self.buffer, self.info, 12, y + 7, 86, 28, (23, 80, 121));
        draw_text(self.buffer, self.info, 28, y + 17, "START [S]", 1, (242, 248, 255));
        draw_text(
            self.buffer,
            self.info,
            116,
            y + 17,
            "1 SYSTEM   2 FILES   3 BROWSER   4 WRITER   5 TERMINAL",
            1,
            (160, 184, 207),
        );
        draw_text(
            self.buffer,
            self.info,
            self.info.width.saturating_sub(110),
            y + 17,
            "ESC HOME",
            1,
            (136, 165, 191),
        );
    }

    fn window_bounds(&self) -> (usize, usize, usize, usize) {
        let max_x = self.info.width.saturating_sub(220) as i32;
        let max_y = self.info.height.saturating_sub(160) as i32;
        let x = (86_i32 + self.window_offset_x).clamp(70, max_x.max(70)) as usize;
        let y = (54_i32 + self.window_offset_y).clamp(38, max_y.max(38)) as usize;
        let width = self.info.width.saturating_sub(x + 24);
        let height = self.info.height.saturating_sub(y + 108);
        (x, y, width, height)
    }

    fn draw_window_frame(&mut self, title: &str) -> (usize, usize, usize, usize) {
        let (x, y, width, height) = self.window_bounds();
        draw_rect(self.buffer, self.info, x + 5, y + 6, width, height, (3, 8, 16));
        draw_rect(self.buffer, self.info, x, y, width, height, (18, 31, 48));
        draw_rect(self.buffer, self.info, x, y, width, 34, (10, 23, 39));
        draw_rect(self.buffer, self.info, x, y, width, 2, (57, 153, 207));
        draw_text(self.buffer, self.info, x + 18, y + 13, title, 1, (227, 239, 251));
        draw_text(
            self.buffer,
            self.info,
            x + width.saturating_sub(52),
            y + 13,
            "[ESC]",
            1,
            (145, 177, 201),
        );
        (x, y, width, height)
    }

    fn draw_home(&mut self) {
        let (x, y, width, height) = self.draw_window_frame("RUSTOS DESKTOP");
        draw_text(self.buffer, self.info, x + 28, y + 64, "WELCOME TO RUSTOS", 3, (111, 204, 255));
        draw_text(
            self.buffer,
            self.info,
            x + 30,
            y + 104,
            "A RUST-NATIVE SYSTEM FOR THE ASUS X51RL",
            1,
            (187, 210, 230),
        );
        draw_rect(self.buffer, self.info, x + 30, y + 128, width.saturating_sub(60), 2, (43, 111, 157));
        draw_text(
            self.buffer,
            self.info,
            x + 30,
            y + 148,
            "OPEN AN APP WITH THE NUMBER KEYS OR USE START [S].",
            1,
            (166, 192, 214),
        );

        let card_x = x + 28;
        let card_y = y + 184;
        let gap = 12;
        let card_width = width.saturating_sub(80) / 3;
        let card_height = 62;
        let cards = [
            ("1  SYSTEM", "HARDWARE AND MEMORY"),
            ("2  FILES", "STORAGE STATUS"),
            ("3  BROWSER", "NETWORK STATUS"),
            ("4  WRITER", "DOCUMENT CORE"),
            ("5  TERMINAL", "DIAGNOSTIC COMMANDS"),
            ("S  START MENU", "APP LAUNCHER"),
        ];

        for (index, (title, subtitle)) in cards.iter().enumerate() {
            let column = index % 3;
            let row = index / 3;
            let left = card_x + column * (card_width + gap);
            let top = card_y + row * (card_height + 12);
            draw_rect(self.buffer, self.info, left, top, card_width, card_height, (23, 44, 66));
            draw_rect(self.buffer, self.info, left, top, 3, card_height, (55, 153, 210));
            draw_text(self.buffer, self.info, left + 12, top + 15, title, 1, (229, 241, 252));
            draw_text(self.buffer, self.info, left + 12, top + 37, subtitle, 1, (148, 181, 207));
        }

        draw_text(
            self.buffer,
            self.info,
            x + 30,
            y + height.saturating_sub(28),
            "EXPERIMENTAL PREVIEW - NOT A DAILY-USE OS",
            1,
            (238, 190, 117),
        );
    }

    fn draw_system_window(&mut self) {
        let (x, y, width, _height) = self.draw_window_frame("SYSTEM INFORMATION");
        let text_x = x + 28;
        let mut line_y = y + 62;
        draw_text(self.buffer, self.info, text_x, line_y, "HARDWARE OVERVIEW", 2, (107, 198, 250));
        line_y += 34;

        let brand = core::str::from_utf8(&self.stats.cpu_brand)
            .unwrap_or("UNKNOWN CPU")
            .trim_matches('\0')
            .trim();
        draw_text(self.buffer, self.info, text_x, line_y, "CPU:", 1, (143, 176, 202));
        draw_text(self.buffer, self.info, text_x + 42, line_y, brand, 1, (232, 241, 250));
        line_y += 24;

        draw_text(self.buffer, self.info, text_x, line_y, "ARCH: X86_64", 1, (218, 234, 248));
        line_y += 22;
        draw_text(
            self.buffer,
            self.info,
            text_x,
            line_y,
            if self.stats.cpu_sse2 { "SSE2: AVAILABLE" } else { "SSE2: MISSING" },
            1,
            (218, 234, 248),
        );
        line_y += 22;
        draw_text(
            self.buffer,
            self.info,
            text_x,
            line_y,
            if self.stats.cpu_nx { "NX: ENABLED" } else { "NX: NOT AVAILABLE" },
            1,
            (218, 234, 248),
        );
        line_y += 22;

        draw_number_line(
            self.buffer,
            self.info,
            text_x,
            line_y,
            "USABLE RAM:",
            self.stats.usable_memory_mib,
            "MIB",
            (218, 234, 248),
        );
        line_y += 22;
        draw_number_line(
            self.buffer,
            self.info,
            text_x,
            line_y,
            "KERNEL HEAP USED:",
            self.stats.heap_used as u64,
            "BYTES",
            (218, 234, 248),
        );
        line_y += 22;
        draw_number_line(
            self.buffer,
            self.info,
            text_x,
            line_y,
            "KERNEL HEAP CAPACITY:",
            self.stats.heap_capacity as u64,
            "BYTES",
            (218, 234, 248),
        );
        line_y += 22;

        let input_status = match (self.stats.keyboard_ready, self.stats.mouse_ready) {
            (true, true) => "KEYBOARD: READY | MOUSE: READY",
            (true, false) => "KEYBOARD: READY | MOUSE: NOT FOUND",
            (false, true) => "KEYBOARD: NOT FOUND | MOUSE: READY",
            (false, false) => "INPUT DEVICES: NOT DETECTED",
        };
        draw_text(self.buffer, self.info, text_x, line_y, input_status, 1, (218, 234, 248));
        line_y += 22;
        draw_text(
            self.buffer,
            self.info,
            text_x,
            line_y,
            if self.stats.security_wp { "SUPERVISOR WRITE-PROTECT: ON" } else { "SUPERVISOR WRITE-PROTECT: OFF" },
            1,
            (218, 234, 248),
        );
        line_y += 22;
        draw_text(
            self.buffer,
            self.info,
            text_x,
            line_y,
            if self.stats.security_smep { "SMEP: ON" } else { "SMEP: UNSUPPORTED" },
            1,
            (218, 234, 248),
        );
        line_y += 22;
        draw_text(
            self.buffer,
            self.info,
            text_x,
            line_y,
            if self.stats.security_smap { "SMAP: ON" } else { "SMAP: UNSUPPORTED" },
            1,
            (218, 234, 248),
        );

        if width > 680 {
            let right_x = x + width / 2;
            draw_rect(self.buffer, self.info, right_x - 14, y + 54, 1, 250, (40, 73, 99));
            draw_text(self.buffer, self.info, right_x + 12, y + 62, "BOOT STATUS", 2, (107, 198, 250));
            draw_text(self.buffer, self.info, right_x + 12, y + 104, "KERNEL: RUNNING", 1, (160, 226, 182));
            draw_text(self.buffer, self.info, right_x + 12, y + 128, "FRAMEBUFFER: ACTIVE", 1, (160, 226, 182));
            draw_text(self.buffer, self.info, right_x + 12, y + 152, "PCI SCAN: AVAILABLE", 1, (160, 226, 182));
            draw_text(self.buffer, self.info, right_x + 12, y + 194, "LIMITATIONS", 1, (238, 190, 117));
            draw_text(self.buffer, self.info, right_x + 12, y + 218, "NO USER PROCESSES", 1, (218, 234, 248));
            draw_text(self.buffer, self.info, right_x + 12, y + 242, "NO STORAGE DRIVER", 1, (218, 234, 248));
            draw_text(self.buffer, self.info, right_x + 12, y + 266, "NO NETWORK DRIVER", 1, (218, 234, 248));
        }
    }

    fn draw_status_window(
        &mut self,
        title: &str,
        heading: &str,
        line_one: &str,
        line_two: &str,
        line_three: &str,
    ) {
        let (x, y, width, height) = self.draw_window_frame(title);
        draw_text(self.buffer, self.info, x + 28, y + 68, heading, 2, (108, 198, 250));
        draw_rect(self.buffer, self.info, x + 28, y + 104, width.saturating_sub(56), 2, (45, 114, 160));
        draw_text(self.buffer, self.info, x + 28, y + 132, line_one, 1, (213, 230, 245));
        draw_text(self.buffer, self.info, x + 28, y + 158, line_two, 1, (213, 230, 245));
        draw_text(self.buffer, self.info, x + 28, y + 184, line_three, 1, (213, 230, 245));
        draw_text(
            self.buffer,
            self.info,
            x + 28,
            y + height.saturating_sub(30),
            "PRESS ESC TO RETURN TO THE DESKTOP",
            1,
            (145, 177, 201),
        );
    }

    fn draw_terminal_window(&mut self) {
        let (x, y, width, height) = self.draw_window_frame("TERMINAL - DIAGNOSTICS");
        draw_text(
            self.buffer,
            self.info,
            x + 20,
            y + 48,
            "RUSTOS FIXED-COMMAND SHELL",
            1,
            (107, 198, 250),
        );
        draw_rect(
            self.buffer,
            self.info,
            x + 14,
            y + 66,
            width.saturating_sub(28),
            height.saturating_sub(82),
            (5, 11, 19),
        );
        self.terminal_x = 0;
        self.terminal_y = 0;
        self.terminal_write_raw("READY. TYPE HELP FOR COMMANDS.\n> ");
    }

    fn render_terminal_body(&mut self) {
        let (x, y, width, height) = self.window_bounds();
        draw_rect(
            self.buffer,
            self.info,
            x + 14,
            y + 66,
            width.saturating_sub(28),
            height.saturating_sub(82),
            (5, 11, 19),
        );
        self.terminal_x = 0;
        self.terminal_y = 0;
        self.terminal_write_raw("TERMINAL CLEARED.\n> ");
    }

    fn terminal_origin(&self) -> (usize, usize, usize, usize) {
        let (x, y, width, height) = self.window_bounds();
        let left = x + 22;
        let top = y + 74;
        let columns = width.saturating_sub(48) / 6;
        let rows = height.saturating_sub(98) / 8;
        (left, top, columns.max(1), rows.max(1))
    }

    fn terminal_write_raw(&mut self, value: &str) {
        for character in value.chars() {
            self.terminal_put_character(character);
        }
    }

    fn terminal_put_character(&mut self, character: char) {
        if !self.is_terminal() {
            return;
        }
        let (left, top, columns, rows) = self.terminal_origin();

        match character {
            '\n' => {
                self.terminal_x = 0;
                self.terminal_y = self.terminal_y.saturating_add(1);
            }
            '\r' => self.terminal_x = 0,
            value if value.is_ascii_control() => return,
            value if value.is_ascii() => {
                if self.terminal_x >= columns {
                    self.terminal_x = 0;
                    self.terminal_y = self.terminal_y.saturating_add(1);
                }
                if self.terminal_y >= rows {
                    self.render_terminal_body();
                    return;
                }
                let px = left + self.terminal_x * 6;
                let py = top + self.terminal_y * 8;
                draw_rect(self.buffer, self.info, px, py, 6, 8, (5, 11, 19));
                let rows = glyph(value as u8).unwrap_or([0; 7]);
                draw_glyph(self.buffer, self.info, px, py, 1, rows, (225, 237, 248));
                self.terminal_x += 1;
                return;
            }
            _ => return,
        }

        if self.terminal_y >= rows {
            self.render_terminal_body();
        }
    }

    fn terminal_backspace(&mut self) {
        if !self.is_terminal() || self.terminal_x == 0 {
            return;
        }
        self.terminal_x -= 1;
        let (left, top, _, _) = self.terminal_origin();
        let px = left + self.terminal_x * 6;
        let py = top + self.terminal_y * 8;
        draw_rect(self.buffer, self.info, px, py, 6, 8, (5, 11, 19));
    }

    fn pointer_press(&mut self) -> bool {
        let px = self.cursor_x;
        let py = self.cursor_y;

        if self.menu_open {
            let menu_x = 84;
            let menu_y = self.info.height.saturating_sub(298);
            if px >= menu_x + 10 && px < menu_x + 270 {
                for index in 0..5 {
                    let item_y = menu_y + 52 + index * 34;
                    if py >= item_y.saturating_sub(5) && py < item_y + 23 {
                        self.menu_selection = index;
                        self.open_menu_selection();
                        return true;
                    }
                }
            }
            self.menu_open = false;
            return true;
        }

        let taskbar_y = self.info.height.saturating_sub(42);
        if px >= 12 && px < 98 && py >= taskbar_y + 7 && py < taskbar_y + 35 {
            self.menu_open = !self.menu_open;
            self.menu_selection = 0;
            return true;
        }

        for index in 0..6 {
            let item_y = 64 + index * 64;
            if px >= 12 && px < 70 && py >= item_y && py < item_y + 56 {
                self.page = match index {
                    0 => DesktopPage::Home,
                    1 => DesktopPage::System,
                    2 => DesktopPage::Files,
                    3 => DesktopPage::Browser,
                    4 => DesktopPage::Writer,
                    _ => DesktopPage::Terminal,
                };
                self.menu_open = false;
                self.dragging_window = false;
                if self.is_terminal() {
                    self.terminal_x = 0;
                    self.terminal_y = 0;
                }
                return true;
            }
        }

        if self.page == DesktopPage::Home {
            let (x, y, width, _) = self.window_bounds();
            let card_x = x + 28;
            let card_y = y + 184;
            let gap = 12;
            let card_width = width.saturating_sub(80) / 3;
            let card_height = 62;

            if card_width == 0 {
                return false;
            }

            for index in 0..6 {
                let left = card_x + (index % 3) * (card_width + gap);
                let top = card_y + (index / 3) * (card_height + 12);
                if px >= left
                    && px < left.saturating_add(card_width)
                    && py >= top
                    && py < top + card_height
                {
                    if index == 5 {
                        self.menu_open = true;
                        self.menu_selection = 0;
                    } else {
                        self.page = match index {
                            0 => DesktopPage::System,
                            1 => DesktopPage::Files,
                            2 => DesktopPage::Browser,
                            3 => DesktopPage::Writer,
                            _ => DesktopPage::Terminal,
                        };
                        if self.is_terminal() {
                            self.terminal_x = 0;
                            self.terminal_y = 0;
                        }
                    }
                    return true;
                }
            }
            return false;
        }

        let (x, y, width, _) = self.window_bounds();
        let close_left = x + width.saturating_sub(60);
        if px >= close_left
            && px < x.saturating_add(width)
            && py >= y
            && py < y + 34
        {
            self.page = DesktopPage::Home;
            self.dragging_window = false;
            return true;
        }

        if px >= x
            && px < close_left
            && py >= y
            && py < y + 34
        {
            self.dragging_window = true;
            return true;
        }

        false
    }

    fn restore_cursor(&mut self) {
        if !self.cursor_visible {
            return;
        }

        let bytes_per_pixel = self.info.bytes_per_pixel;
        if bytes_per_pixel == 0 || bytes_per_pixel > CURSOR_MAX_BYTES_PER_PIXEL {
            self.cursor_visible = false;
            return;
        }

        let width = self.cursor_saved_width;
        let height = self.cursor_saved_height;
        let saved = &self.cursor_saved;
        let buffer = &mut self.buffer;

        for row in 0..height {
            let screen_start = ((self.cursor_y + row) * self.info.stride + self.cursor_x)
                * bytes_per_pixel;
            let saved_start = row * CURSOR_WIDTH * bytes_per_pixel;
            let byte_count = width * bytes_per_pixel;
            let screen_end = screen_start.saturating_add(byte_count);
            let saved_end = saved_start.saturating_add(byte_count);

            if screen_end <= buffer.len() && saved_end <= saved.len() {
                buffer[screen_start..screen_end]
                    .copy_from_slice(&saved[saved_start..saved_end]);
            }
        }

        self.cursor_visible = false;
    }

    fn draw_cursor(&mut self) {
        if !self.stats.mouse_ready || self.info.bytes_per_pixel == 0
            || self.info.bytes_per_pixel > CURSOR_MAX_BYTES_PER_PIXEL
        {
            return;
        }

        let width = CURSOR_WIDTH.min(self.info.width.saturating_sub(self.cursor_x));
        let height = CURSOR_HEIGHT.min(self.info.height.saturating_sub(self.cursor_y));
        if width == 0 || height == 0 {
            return;
        }

        let bytes_per_pixel = self.info.bytes_per_pixel;
        for row in 0..height {
            for column in 0..width {
                let screen_start =
                    ((self.cursor_y + row) * self.info.stride + self.cursor_x + column)
                        * bytes_per_pixel;
                let saved_start = (row * CURSOR_WIDTH + column) * bytes_per_pixel;
                let screen_end = screen_start.saturating_add(bytes_per_pixel);
                let saved_end = saved_start.saturating_add(bytes_per_pixel);

                if screen_end <= self.buffer.len() && saved_end <= self.cursor_saved.len() {
                    self.cursor_saved[saved_start..saved_end]
                        .copy_from_slice(&self.buffer[screen_start..screen_end]);
                }
            }
        }

        for row in 0..height {
            let mask = CURSOR_SHAPE[row];
            for column in 0..width {
                let bit = 1_u16 << column;
                if mask & bit == 0 {
                    continue;
                }

                let left_or_right = column == 0
                    || column + 1 >= CURSOR_WIDTH
                    || mask & (1_u16 << column.saturating_sub(1)) == 0
                    || mask & (1_u16 << (column + 1)) == 0;
                let above = row == 0 || CURSOR_SHAPE[row - 1] & bit == 0;
                let below = row + 1 >= CURSOR_HEIGHT || CURSOR_SHAPE[row + 1] & bit == 0;
                let color = if left_or_right || above || below {
                    (5, 10, 18)
                } else {
                    (244, 249, 255)
                };
                set_pixel(
                    self.buffer,
                    self.info,
                    self.cursor_x + column,
                    self.cursor_y + row,
                    color,
                );
            }
        }

        self.cursor_saved_width = width;
        self.cursor_saved_height = height;
        self.cursor_visible = true;
    }

    fn draw_start_menu(&mut self) {
        let width = 280;
        let height = 250;
        let x = 84;
        let y = self.info.height.saturating_sub(height + 48);
        draw_rect(self.buffer, self.info, x + 4, y + 4, width, height, (2, 6, 12));
        draw_rect(self.buffer, self.info, x, y, width, height, (12, 26, 43));
        draw_rect(self.buffer, self.info, x, y, width, 3, (61, 164, 220));
        draw_text(self.buffer, self.info, x + 18, y + 16, "RUSTOS START", 2, (111, 204, 255));

        let entries = ["SYSTEM INFORMATION", "FILE MANAGER", "BROWSER STATUS", "WRITER STATUS", "TERMINAL"];
        for (index, entry) in entries.iter().enumerate() {
            let top = y + 52 + index * 34;
            let selected = index == self.menu_selection;
            if selected {
                draw_rect(self.buffer, self.info, x + 10, top - 5, width - 20, 28, (31, 88, 130));
            }
            draw_text(
                self.buffer,
                self.info,
                x + 20,
                top + 3,
                entry,
                1,
                if selected { (255, 255, 255) } else { (185, 207, 226) },
            );
        }
        draw_text(self.buffer, self.info, x + 18, y + height - 19, "UP/DOWN + ENTER", 1, (139, 169, 194));
    }
}

impl Write for Desktop<'_> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        self.restore_cursor();
        self.terminal_write_raw(value);
        self.draw_cursor();
        Ok(())
    }
}

fn draw_text(
    buffer: &mut [u8],
    info: FrameBufferInfo,
    mut x: usize,
    y: usize,
    value: &str,
    scale: usize,
    color: (u8, u8, u8),
) {
    for byte in value.bytes() {
        if x.saturating_add(5 * scale) >= info.width {
            break;
        }
        let rows = glyph(byte).unwrap_or([0; 7]);
        draw_glyph(buffer, info, x, y, scale, rows, color);
        x = x.saturating_add(6 * scale);
    }
}

fn draw_number_line(
    buffer: &mut [u8],
    info: FrameBufferInfo,
    x: usize,
    y: usize,
    label: &str,
    value: u64,
    suffix: &str,
    color: (u8, u8, u8),
) {
    draw_text(buffer, info, x, y, label, 1, (143, 176, 202));
    let value_x = x + label.len() * 6 + 8;
    draw_number(buffer, info, value_x, y, value, 1, color);
    draw_text(
        buffer,
        info,
        value_x.saturating_add(decimal_digits(value) * 6 + 8),
        y,
        suffix,
        1,
        (143, 176, 202),
    );
}

fn decimal_digits(mut value: u64) -> usize {
    let mut count = 1;
    while value >= 10 {
        value /= 10;
        count += 1;
    }
    count
}

fn draw_number(
    buffer: &mut [u8],
    info: FrameBufferInfo,
    mut x: usize,
    y: usize,
    mut value: u64,
    scale: usize,
    color: (u8, u8, u8),
) {
    let mut digits = [0_u8; 20];
    let mut length = 0;
    loop {
        digits[length] = b'0' + (value % 10) as u8;
        length += 1;
        value /= 10;
        if value == 0 || length == digits.len() {
            break;
        }
    }
    for index in (0..length).rev() {
        let rows = glyph(digits[index]).unwrap_or([0; 7]);
        draw_glyph(buffer, info, x, y, scale, rows, color);
        x = x.saturating_add(6 * scale);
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

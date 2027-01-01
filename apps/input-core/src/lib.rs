#![no_std]

/// Keyboard keys understood by the initial PS/2 Set 1 decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Character(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    ShiftLeft,
    ShiftRight,
    CapsLock,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Unknown(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub pressed: bool,
}


/// One decoded relative movement or pointing-device button-state change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseEvent {
    pub delta_x: i16,
    /// Positive values move the pointer down the framebuffer.
    pub delta_y: i16,
    /// Bit 0 = left, bit 1 = right, bit 2 = middle.
    pub buttons: u8,
}

/// Decodes standard three-byte PS/2 mouse packets independently of hardware I/O.
#[derive(Clone, Copy, Debug, Default)]
pub struct MouseDecoder {
    packet: [u8; 3],
    packet_len: usize,
    buttons: u8,
}

impl MouseDecoder {
    pub const fn new() -> Self {
        Self {
            packet: [0; 3],
            packet_len: 0,
            buttons: 0,
        }
    }

    /// Feeds one byte and returns an event when a complete packet is available.
    pub fn feed(&mut self, byte: u8) -> Option<MouseEvent> {
        if self.packet_len == 0 && byte & 0x08 == 0 {
            return None;
        }

        self.packet[self.packet_len] = byte;
        self.packet_len += 1;
        if self.packet_len < 3 {
            return None;
        }
        self.packet_len = 0;

        let flags = self.packet[0];
        let buttons = flags & 0x07;
        let overflow = flags & 0xC0 != 0;
        let delta_x = if overflow {
            0
        } else {
            i16::from(self.packet[1] as i8)
        };
        let delta_y = if overflow {
            0
        } else {
            -i16::from(self.packet[2] as i8)
        };
        let changed = buttons != self.buttons;
        self.buttons = buttons;

        if delta_x == 0 && delta_y == 0 && !changed {
            return None;
        }

        Some(MouseEvent {
            delta_x,
            delta_y,
            buttons,
        })
    }

    pub const fn buttons(&self) -> u8 {
        self.buttons
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Set1Decoder {
    extended: bool,
    shift_left: bool,
    shift_right: bool,
    caps_lock: bool,
}

impl Set1Decoder {
    pub const fn new() -> Self {
        Self {
            extended: false,
            shift_left: false,
            shift_right: false,
            caps_lock: false,
        }
    }

    pub fn feed(&mut self, scancode: u8) -> Option<KeyEvent> {
        if scancode == 0xE0 {
            self.extended = true;
            return None;
        }

        let extended = core::mem::replace(&mut self.extended, false);
        let pressed = scancode & 0x80 == 0;
        let code = scancode & 0x7F;

        if extended {
            let key = match code {
                0x48 => Key::ArrowUp,
                0x50 => Key::ArrowDown,
                0x4B => Key::ArrowLeft,
                0x4D => Key::ArrowRight,
                0x1C => Key::Enter,
                0x35 => Key::Character('/'),
                other => Key::Unknown(other),
            };
            return Some(KeyEvent { key, pressed });
        }

        match code {
            0x2A => {
                self.shift_left = pressed;
                return Some(KeyEvent {
                    key: Key::ShiftLeft,
                    pressed,
                });
            }
            0x36 => {
                self.shift_right = pressed;
                return Some(KeyEvent {
                    key: Key::ShiftRight,
                    pressed,
                });
            }
            0x3A => {
                if pressed {
                    self.caps_lock = !self.caps_lock;
                }
                return Some(KeyEvent {
                    key: Key::CapsLock,
                    pressed,
                });
            }
            _ => {}
        }

        let key = match code {
            0x01 => Key::Escape,
            0x0E => Key::Backspace,
            0x0F => Key::Tab,
            0x1C => Key::Enter,
            0x39 => Key::Character(' '),
            _ => match base_character(code) {
                Some(base) => {
                    let shifted = self.shift_left || self.shift_right;
                    Key::Character(translate_character(base, shifted, self.caps_lock))
                }
                None => Key::Unknown(code),
            },
        };

        Some(KeyEvent { key, pressed })
    }

    pub const fn shift_active(&self) -> bool {
        self.shift_left || self.shift_right
    }

    pub const fn caps_lock_active(&self) -> bool {
        self.caps_lock
    }
}

fn base_character(code: u8) -> Option<char> {
    Some(match code {
        0x02 => '1', 0x03 => '2', 0x04 => '3', 0x05 => '4', 0x06 => '5',
        0x07 => '6', 0x08 => '7', 0x09 => '8', 0x0A => '9', 0x0B => '0',
        0x0C => '-', 0x0D => '=',

        0x10 => 'q', 0x11 => 'w', 0x12 => 'e', 0x13 => 'r', 0x14 => 't',
        0x15 => 'y', 0x16 => 'u', 0x17 => 'i', 0x18 => 'o', 0x19 => 'p',
        0x1A => '[', 0x1B => ']', 0x2B => '\\',

        0x1E => 'a', 0x1F => 's', 0x20 => 'd', 0x21 => 'f', 0x22 => 'g',
        0x23 => 'h', 0x24 => 'j', 0x25 => 'k', 0x26 => 'l',
        0x27 => ';', 0x28 => '\'', 0x29 => '`',

        0x2C => 'z', 0x2D => 'x', 0x2E => 'c', 0x2F => 'v', 0x30 => 'b',
        0x31 => 'n', 0x32 => 'm', 0x33 => ',', 0x34 => '.', 0x35 => '/',

        _ => return None,
    })
}

fn translate_character(base: char, shift: bool, caps: bool) -> char {
    if base.is_ascii_alphabetic() {
        return if shift ^ caps {
            base.to_ascii_uppercase()
        } else {
            base
        };
    }

    if !shift {
        return base;
    }

    match base {
        '1' => '!', '2' => '@', '3' => '#', '4' => '$', '5' => '%',
        '6' => '^', '7' => '&', '8' => '*', '9' => '(', '0' => ')',
        '-' => '_', '=' => '+', '[' => '{', ']' => '}', '\\' => '|',
        ';' => ':', '\'' => '"', '`' => '~', ',' => '<', '.' => '>', '/' => '?',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::{Key, MouseDecoder, MouseEvent, Set1Decoder};

    #[test]
    fn decodes_letters_and_key_release() {
        let mut decoder = Set1Decoder::new();

        assert_eq!(
            decoder.feed(0x1E).unwrap(),
            super::KeyEvent {
                key: Key::Character('a'),
                pressed: true
            }
        );
        assert_eq!(
            decoder.feed(0x9E).unwrap(),
            super::KeyEvent {
                key: Key::Character('a'),
                pressed: false
            }
        );
    }

    #[test]
    fn applies_shift_and_caps_lock() {
        let mut decoder = Set1Decoder::new();

        decoder.feed(0x2A);
        assert_eq!(decoder.feed(0x1E).unwrap().key, Key::Character('A'));
        decoder.feed(0xAA);

        decoder.feed(0x3A);
        assert_eq!(decoder.feed(0x1E).unwrap().key, Key::Character('A'));

        decoder.feed(0x2A);
        assert_eq!(decoder.feed(0x1E).unwrap().key, Key::Character('a'));
    }

    #[test]
    fn decodes_shifted_numbers() {
        let mut decoder = Set1Decoder::new();
        decoder.feed(0x2A);
        assert_eq!(decoder.feed(0x02).unwrap().key, Key::Character('!'));
    }

    #[test]
    fn decodes_extended_arrow_keys() {
        let mut decoder = Set1Decoder::new();
        assert_eq!(decoder.feed(0xE0), None);
        assert_eq!(decoder.feed(0x48).unwrap().key, Key::ArrowUp);
    }

    #[test]
    fn decodes_control_keys() {
        let mut decoder = Set1Decoder::new();
        assert_eq!(decoder.feed(0x1C).unwrap().key, Key::Enter);
        assert_eq!(decoder.feed(0x0E).unwrap().key, Key::Backspace);
        assert_eq!(decoder.feed(0x0F).unwrap().key, Key::Tab);
        assert_eq!(decoder.feed(0x01).unwrap().key, Key::Escape);
    }
    #[test]
    fn decodes_signed_mouse_motion() {
        let mut decoder = MouseDecoder::new();
        assert_eq!(decoder.feed(0x38), None);
        assert_eq!(decoder.feed(0xFE), None);
        assert_eq!(
            decoder.feed(0xFD),
            Some(MouseEvent {
                delta_x: -2,
                delta_y: 3,
                buttons: 0,
            })
        );
    }

    #[test]
    fn reports_mouse_button_press_without_motion() {
        let mut decoder = MouseDecoder::new();
        assert_eq!(decoder.feed(0x09), None);
        assert_eq!(decoder.feed(0), None);
        assert_eq!(
            decoder.feed(0),
            Some(MouseEvent {
                delta_x: 0,
                delta_y: 0,
                buttons: 1,
            })
        );
        assert_eq!(decoder.buttons(), 1);
    }

    #[test]
    fn ignores_mouse_noise_and_overflow_motion() {
        let mut decoder = MouseDecoder::new();
        assert_eq!(decoder.feed(0x01), None);
        assert_eq!(decoder.feed(0x48), None);
        assert_eq!(decoder.feed(0x7F), None);
        assert_eq!(decoder.feed(0x7F), None);
    }

}

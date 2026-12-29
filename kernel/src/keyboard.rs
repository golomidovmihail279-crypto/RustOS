use rustos_input_core::{Key, KeyEvent, Set1Decoder};
use x86_64::instructions::port::Port;

/// Polled driver for the legacy i8042-compatible PS/2 keyboard controller.
///
/// This is a bootstrap driver. Interrupt-driven input will replace polling
/// after RustOS has an IDT, PIC/APIC setup, and timer.
pub struct Ps2Keyboard {
    decoder: Set1Decoder,
}

impl Ps2Keyboard {
    pub const fn new() -> Self {
        Self {
            decoder: Set1Decoder::new(),
        }
    }

    /// Reads one scancode when the controller output buffer is ready.
    pub fn poll(&mut self) -> Option<KeyEvent> {
        let status = unsafe {
            let mut port: Port<u8> = Port::new(0x64);
            port.read()
        };

        // Bit 0 indicates that the output buffer contains a byte.
        if status & 1 == 0 {
            return None;
        }

        let scancode = unsafe {
            let mut port: Port<u8> = Port::new(0x60);
            port.read()
        };

        self.decoder.feed(scancode)
    }
}

impl Default for Ps2Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

/// Writes a printable key event to the serial debug console.
pub fn write_key_event(
    output: &mut impl core::fmt::Write,
    event: KeyEvent,
) -> core::fmt::Result {
    if !event.pressed {
        return Ok(());
    }

    match event.key {
        Key::Character(character) => output.write_char(character),
        Key::Enter => output.write_str("\r\n"),
        Key::Backspace => output.write_str("\x08 \x08"),
        Key::Tab => output.write_str("    "),
        Key::Escape => output.write_str("[ESC]"),
        Key::ArrowUp => output.write_str("[UP]"),
        Key::ArrowDown => output.write_str("[DOWN]"),
        Key::ArrowLeft => output.write_str("[LEFT]"),
        Key::ArrowRight => output.write_str("[RIGHT]"),
        Key::ShiftLeft | Key::ShiftRight | Key::CapsLock | Key::Unknown(_) => Ok(()),
    }
}

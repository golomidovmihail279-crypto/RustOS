use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use x86_64::instructions::port::Port;

const QUEUE_CAPACITY: usize = 64;
const CONTROLLER_WAIT_LIMIT: usize = 100_000;

static AUX_BYTES: [AtomicU8; QUEUE_CAPACITY] =
    [const { AtomicU8::new(0) }; QUEUE_CAPACITY];
static QUEUE_HEAD: AtomicUsize = AtomicUsize::new(0);
static QUEUE_TAIL: AtomicUsize = AtomicUsize::new(0);
static QUEUE_OVERFLOWS: AtomicU64 = AtomicU64::new(0);

/// Enables the i8042 auxiliary port and asks a PS/2 pointing device to stream
/// standard three-byte mouse packets. Every controller wait is bounded.
pub fn enable_controller() -> bool {
    drain_pending_output();

    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x64, 0xA8); // Enable auxiliary (mouse/touchpad) port.

    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x64, 0x20); // Read controller configuration byte.
    let Some(mut configuration) = wait_for_controller_byte() else {
        return false;
    };

    configuration |= 0x02;  // Enable IRQ12 for the auxiliary port.
    configuration &= !0x20; // Enable the auxiliary clock.

    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x64, 0x60); // Write controller configuration byte.
    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x60, configuration);

    if !send_auxiliary_command(0xF4) { // Enable data reporting.
        return false;
    }

    matches!(wait_for_auxiliary_reply(), Some(0xFA)) // Device ACK.
}

/// Called only from IRQ12. Reads at most one controller byte and never allocates.
pub(super) fn on_interrupt() {
    let status = read_port(0x64);
    if status & 0x01 == 0 {
        return;
    }

    let byte = read_port(0x60);
    if status & 0x20 != 0 {
        push_aux_byte(byte);
    } else {
        // Defensive recovery if a keyboard byte was left in the shared
        // controller output buffer when the auxiliary interrupt arrived.
        crate::keyboard::push_scancode(byte);
    }
}

/// Number of auxiliary bytes dropped because the fixed queue was full.
pub fn dropped_bytes() -> u64 {
    QUEUE_OVERFLOWS.load(Ordering::Relaxed)
}

/// One decoded relative movement or button-state change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseEvent {
    pub delta_x: i16,
    /// Positive values move the pointer down the framebuffer.
    pub delta_y: i16,
    /// Bit 0 = left, bit 1 = right, bit 2 = middle.
    pub buttons: u8,
}

/// Decodes standard three-byte PS/2 mouse packets.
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

/// Foreground-side packet decoder for bytes queued by IRQ12.
pub struct Ps2Mouse {
    decoder: MouseDecoder,
}

impl Ps2Mouse {
    pub const fn new() -> Self {
        Self {
            decoder: MouseDecoder::new(),
        }
    }

    pub fn poll(&mut self) -> Option<MouseEvent> {
        loop {
            let byte = pop_aux_byte()?;
            if let Some(event) = self.decoder.feed(byte) {
                return Some(event);
            }
        }
    }
}

impl Default for Ps2Mouse {
    fn default() -> Self {
        Self::new()
    }
}

fn drain_pending_output() {
    for _ in 0..QUEUE_CAPACITY {
        let status = read_port(0x64);
        if status & 0x01 == 0 {
            break;
        }

        let byte = read_port(0x60);
        if status & 0x20 != 0 {
            push_aux_byte(byte);
        } else {
            crate::keyboard::push_scancode(byte);
        }
    }
}

fn wait_for_controller_byte() -> Option<u8> {
    for _ in 0..CONTROLLER_WAIT_LIMIT {
        let status = read_port(0x64);
        if status & 0x01 != 0 {
            let byte = read_port(0x60);
            if status & 0x20 != 0 {
                push_aux_byte(byte);
            } else {
                return Some(byte);
            }
        }
        core::hint::spin_loop();
    }
    None
}

fn wait_for_auxiliary_reply() -> Option<u8> {
    for _ in 0..CONTROLLER_WAIT_LIMIT {
        let status = read_port(0x64);
        if status & 0x01 != 0 {
            let byte = read_port(0x60);
            if status & 0x20 != 0 {
                return Some(byte);
            }
            crate::keyboard::push_scancode(byte);
        }
        core::hint::spin_loop();
    }
    None
}

fn send_auxiliary_command(command: u8) -> bool {
    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x64, 0xD4); // Route the next data byte to the auxiliary device.

    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x60, command);
    true
}

fn wait_for_input_empty() -> bool {
    for _ in 0..CONTROLLER_WAIT_LIMIT {
        if read_port(0x64) & 0x02 == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn push_aux_byte(byte: u8) {
    let head = QUEUE_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % QUEUE_CAPACITY;
    if next == QUEUE_TAIL.load(Ordering::Acquire) {
        QUEUE_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    AUX_BYTES[head].store(byte, Ordering::Relaxed);
    QUEUE_HEAD.store(next, Ordering::Release);
}

fn pop_aux_byte() -> Option<u8> {
    let tail = QUEUE_TAIL.load(Ordering::Relaxed);
    if tail == QUEUE_HEAD.load(Ordering::Acquire) {
        return None;
    }

    let byte = AUX_BYTES[tail].load(Ordering::Relaxed);
    QUEUE_TAIL.store((tail + 1) % QUEUE_CAPACITY, Ordering::Release);
    Some(byte)
}

fn read_port(port: u16) -> u8 {
    unsafe {
        let mut device: Port<u8> = Port::new(port);
        device.read()
    }
}

fn write_port(port: u16, value: u8) {
    unsafe {
        let mut device: Port<u8> = Port::new(port);
        device.write(value);
    }
}

#[cfg(test)]
mod tests {
    use super::{MouseDecoder, MouseEvent};

    #[test]
    fn decodes_signed_relative_motion() {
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
    fn reports_button_press_without_motion() {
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
    }

    #[test]
    fn ignores_unsynchronised_bytes_and_suppresses_overflow_motion() {
        let mut decoder = MouseDecoder::new();
        assert_eq!(decoder.feed(0x01), None);
        assert_eq!(decoder.feed(0x48), None);
        assert_eq!(decoder.feed(0x7F), None);
        assert_eq!(
            decoder.feed(0x7F),
            None
        );
    }
}

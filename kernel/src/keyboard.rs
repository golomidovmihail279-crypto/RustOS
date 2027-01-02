use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use rustos_input_core::{Key, KeyEvent, Set1Decoder};
use x86_64::instructions::port::Port;

const QUEUE_CAPACITY: usize = 64;

static SCANCODES: [AtomicU8; QUEUE_CAPACITY] =
    [const { AtomicU8::new(0) }; QUEUE_CAPACITY];
static QUEUE_HEAD: AtomicUsize = AtomicUsize::new(0);
static QUEUE_TAIL: AtomicUsize = AtomicUsize::new(0);
static QUEUE_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
static PROCESSED_KEY_EVENTS: AtomicU64 = AtomicU64::new(0);

/// Enables the first PS/2 port's interrupt in the i8042 controller.
///
/// Every wait is bounded. Machines without a compatible controller continue
/// booting with the keyboard IRQ masked instead of hanging during startup.
pub fn enable_controller() -> bool {
    if !wait_for_input_empty() {
        return false;
    }

    write_port(0x64, 0x20); // Read controller configuration byte.
    if !wait_for_output_full() {
        return false;
    }

    let mut configuration = read_port(0x60);
    configuration |= 0x01;  // Enable first-port IRQ.
    configuration &= !0x10; // Enable the first PS/2 port.

    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x64, 0x60); // Write controller configuration byte.

    if !wait_for_input_empty() {
        return false;
    }
    write_port(0x60, configuration);
    true
}

/// Called only from IRQ1. Reads at most one byte and performs no allocation.
pub(super) fn on_interrupt() {
    let status = read_port(0x64);

    // Bit 0 means data is ready. Bit 5 marks auxiliary (usually mouse) data.
    if status & 0x01 == 0 || status & 0x20 != 0 {
        return;
    }

    push_scancode(read_port(0x60));
}

/// Number of decoded key-down events consumed by the kernel main loop.
pub fn processed_key_events() -> u64 {
    PROCESSED_KEY_EVENTS.load(Ordering::Relaxed)
}

/// A diagnostic counter for scancodes dropped because the queue was full.
pub fn dropped_scancodes() -> u64 {
    QUEUE_OVERFLOWS.load(Ordering::Relaxed)
}

/// Converts queued hardware scancodes into decoded keyboard events.
pub struct Ps2Keyboard {
    decoder: Set1Decoder,
}

impl Ps2Keyboard {
    pub const fn new() -> Self {
        Self {
            decoder: Set1Decoder::new(),
        }
    }

    /// Returns the next complete key event, skipping decoder prefix bytes.
    pub fn poll(&mut self) -> Option<KeyEvent> {
        loop {
            let scancode = pop_scancode()?;
            if let Some(event) = self.decoder.feed(scancode) {
                return Some(event);
            }
        }
    }
}

impl Default for Ps2Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn push_scancode(scancode: u8) {
    let head = QUEUE_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % QUEUE_CAPACITY;

    if next == QUEUE_TAIL.load(Ordering::Acquire) {
        QUEUE_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    SCANCODES[head].store(scancode, Ordering::Relaxed);
    QUEUE_HEAD.store(next, Ordering::Release);
}

fn pop_scancode() -> Option<u8> {
    let tail = QUEUE_TAIL.load(Ordering::Relaxed);
    if tail == QUEUE_HEAD.load(Ordering::Acquire) {
        return None;
    }

    let scancode = SCANCODES[tail].load(Ordering::Relaxed);
    QUEUE_TAIL.store((tail + 1) % QUEUE_CAPACITY, Ordering::Release);
    Some(scancode)
}

fn wait_for_input_empty() -> bool {
    for _ in 0..100_000 {
        if read_port(0x64) & 0x02 == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn wait_for_output_full() -> bool {
    for _ in 0..100_000 {
        if read_port(0x64) & 0x01 != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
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

/// Writes a printable key event to the serial debug console.
pub fn write_key_event(
    output: &mut impl core::fmt::Write,
    event: KeyEvent,
) -> core::fmt::Result {
    if !event.pressed {
        return Ok(());
    }

    PROCESSED_KEY_EVENTS.fetch_add(1, Ordering::Relaxed);

    match event.key {
        Key::Character(character) => {
            output.write_str("RUSTOS_KEY_EVENT=")?;
            output.write_char(character)?;
            output.write_str("\r\n")?;
            output.write_char(character)
        },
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

use core::sync::atomic::{AtomicU64, Ordering};
use x86_64::instructions::port::Port;
use x86_64::structures::idt::{
    InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode,
};

const MASTER_PIC_COMMAND: u16 = 0x20;
const MASTER_PIC_DATA: u16 = 0x21;
const SLAVE_PIC_COMMAND: u16 = 0xA0;
const SLAVE_PIC_DATA: u16 = 0xA1;

const TIMER_VECTOR: u8 = 32;
const KEYBOARD_VECTOR: u8 = 33;
pub const TIMER_FREQUENCY_HZ: u32 = 100;
const PIT_INPUT_HZ: u32 = 1_193_182;

static TICKS: AtomicU64 = AtomicU64::new(0);
static mut IDT: InterruptDescriptorTable = InterruptDescriptorTable::new();

/// Installs exception and hardware interrupt handlers, remaps the legacy PIC,
/// configures the PIT, and finally enables maskable interrupts.
pub fn init(keyboard_enabled: bool) {
    x86_64::instructions::interrupts::disable();

    unsafe {
        // The IDT lives for the entire lifetime of the kernel.
        let idt: &'static mut InterruptDescriptorTable =
            &mut *core::ptr::addr_of_mut!(IDT);

        idt.divide_error.set_handler_fn(fatal_exception);
        idt.debug.set_handler_fn(fatal_exception);
        idt.non_maskable_interrupt.set_handler_fn(fatal_exception);
        idt.breakpoint.set_handler_fn(breakpoint_handler);
        idt.invalid_opcode.set_handler_fn(fatal_exception);
        idt.device_not_available.set_handler_fn(fatal_exception);
        idt.double_fault
            .set_handler_fn(double_fault_handler)
            .set_stack_index(crate::gdt::DOUBLE_FAULT_IST_INDEX);
        idt.invalid_tss.set_handler_fn(fatal_exception_with_code);
        idt.segment_not_present.set_handler_fn(fatal_exception_with_code);
        idt.stack_segment_fault.set_handler_fn(fatal_exception_with_code);
        idt.general_protection_fault.set_handler_fn(fatal_exception_with_code);
        idt.page_fault.set_handler_fn(page_fault_handler);

        idt[TIMER_VECTOR].set_handler_fn(timer_interrupt_handler);
        idt[KEYBOARD_VECTOR].set_handler_fn(keyboard_interrupt_handler);

        idt.load();
        remap_pic(keyboard_enabled);
        configure_pit();
    }

    x86_64::instructions::interrupts::enable();
}

/// Returns the number of PIT ticks since interrupt initialization.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Atomically enables interrupts and halts until one arrives.
///
/// STI delays interrupt recognition until after the following instruction.
/// Keeping STI and HLT in one assembly block avoids a lost-wakeup race
/// between the kernel checking its input queue and entering the idle state.
pub fn halt_until_interrupt() {
    unsafe {
        core::arch::asm!("sti", "hlt", options(nostack));
    }
}

extern "x86-interrupt" fn timer_interrupt_handler(_frame: InterruptStackFrame) {
    TICKS.fetch_add(1, Ordering::Relaxed);
    unsafe {
        send_eoi(0);
    }
}

extern "x86-interrupt" fn keyboard_interrupt_handler(_frame: InterruptStackFrame) {
    crate::keyboard::on_interrupt();
    unsafe {
        send_eoi(1);
    }
}

extern "x86-interrupt" fn breakpoint_handler(_frame: InterruptStackFrame) {
    // A breakpoint is recoverable; returning resumes at the next instruction.
}

extern "x86-interrupt" fn fatal_exception(_frame: InterruptStackFrame) {
    halt_forever();
}

extern "x86-interrupt" fn fatal_exception_with_code(
    _frame: InterruptStackFrame,
    _error_code: u64,
) {
    halt_forever();
}

extern "x86-interrupt" fn page_fault_handler(
    _frame: InterruptStackFrame,
    _error_code: PageFaultErrorCode,
) {
    halt_forever();
}

extern "x86-interrupt" fn double_fault_handler(
    _frame: InterruptStackFrame,
    _error_code: u64,
) -> ! {
    halt_forever()
}

fn halt_forever() -> ! {
    loop {
        x86_64::instructions::hlt();
    }
}

unsafe fn remap_pic(keyboard_enabled: bool) {
    let master_mask = if keyboard_enabled { 0xFC } else { 0xFE };

    // Start the two 8259 PICs in initialization mode.
    write_port(MASTER_PIC_COMMAND, 0x11);
    io_wait();
    write_port(SLAVE_PIC_COMMAND, 0x11);
    io_wait();

    // Put the master and slave IRQs after the 32 CPU exception vectors.
    write_port(MASTER_PIC_DATA, 0x20);
    io_wait();
    write_port(SLAVE_PIC_DATA, 0x28);
    io_wait();

    // Tell the master PIC that a slave is connected to IRQ2.
    write_port(MASTER_PIC_DATA, 0x04);
    io_wait();
    write_port(SLAVE_PIC_DATA, 0x02);
    io_wait();

    // Select 8086 mode.
    write_port(MASTER_PIC_DATA, 0x01);
    io_wait();
    write_port(SLAVE_PIC_DATA, 0x01);
    io_wait();

    // Enable only the PIT timer and, when detected, the PS/2 keyboard.
    write_port(MASTER_PIC_DATA, master_mask);
    write_port(SLAVE_PIC_DATA, 0xFF);
}

unsafe fn configure_pit() {
    let divisor = (PIT_INPUT_HZ / TIMER_FREQUENCY_HZ) as u16;

    // Channel 0, low byte/high byte, square-wave mode, binary counting.
    write_port(0x43, 0x36);
    write_port(0x40, divisor as u8);
    write_port(0x40, (divisor >> 8) as u8);
}

unsafe fn send_eoi(irq: u8) {
    if irq >= 8 {
        write_port(SLAVE_PIC_COMMAND, 0x20);
    }
    write_port(MASTER_PIC_COMMAND, 0x20);
}

unsafe fn write_port(port: u16, value: u8) {
    let mut device: Port<u8> = Port::new(port);
    device.write(value);
}

unsafe fn io_wait() {
    // Port 0x80 is conventionally used for a short legacy I/O delay.
    write_port(0x80, 0);
}

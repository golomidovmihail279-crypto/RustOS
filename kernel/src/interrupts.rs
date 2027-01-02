use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};
use rustos_exception_core::PageFaultFlags;
use x86_64::instructions::port::Port;
use x86_64::structures::idt::{
    InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode,
};
#[cfg(feature = "ring3-smoke")]
use x86_64::PrivilegeLevel;

const MASTER_PIC_COMMAND: u16 = 0x20;
const MASTER_PIC_DATA: u16 = 0x21;
const SLAVE_PIC_COMMAND: u16 = 0xA0;
const SLAVE_PIC_DATA: u16 = 0xA1;

const TIMER_VECTOR: u8 = 32;
const KEYBOARD_VECTOR: u8 = 33;
const MOUSE_VECTOR: u8 = 44;
#[cfg(feature = "ring3-smoke")]
const SYSCALL_TEST_VECTOR: u8 = 0x80;
pub const TIMER_FREQUENCY_HZ: u32 = 100;
const PIT_INPUT_HZ: u32 = 1_193_182;

static TICKS: AtomicU64 = AtomicU64::new(0);
static mut IDT: InterruptDescriptorTable = InterruptDescriptorTable::new();

/// Installs exception and hardware interrupt handlers, remaps the legacy PIC,
/// configures the PIT, and finally enables maskable interrupts.
pub fn init(keyboard_enabled: bool, mouse_enabled: bool) {
    x86_64::instructions::interrupts::disable();

    unsafe {
        // The IDT lives for the entire lifetime of the kernel.
        let idt: &'static mut InterruptDescriptorTable =
            &mut *core::ptr::addr_of_mut!(IDT);

        idt.divide_error.set_handler_fn(fatal_exception);
        idt.debug.set_handler_fn(fatal_exception);
        idt.non_maskable_interrupt.set_handler_fn(fatal_exception);
        #[cfg(feature = "ring3-smoke")]
        idt.breakpoint
            .set_handler_fn(breakpoint_handler)
            .set_privilege_level(PrivilegeLevel::Ring3);
        #[cfg(not(feature = "ring3-smoke"))]
        idt.breakpoint.set_handler_fn(breakpoint_handler);
        #[cfg(feature = "ring3-smoke")]
        idt[SYSCALL_TEST_VECTOR]
            .set_handler_fn(syscall_test_handler)
            .set_privilege_level(PrivilegeLevel::Ring3);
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
        idt[MOUSE_VECTOR].set_handler_fn(mouse_interrupt_handler);

        idt.load();
        remap_pic(keyboard_enabled, mouse_enabled);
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

    // The timer scheduler is inactive during normal boot and the earlier
    // cooperative probe. During its bounded test, it may switch away from
    // this interrupt frame and resume it later on the same task's stack.
    crate::context::on_timer_interrupt();
}

extern "x86-interrupt" fn keyboard_interrupt_handler(_frame: InterruptStackFrame) {
    crate::keyboard::on_interrupt();
    unsafe {
        send_eoi(1);
    }
}

extern "x86-interrupt" fn mouse_interrupt_handler(_frame: InterruptStackFrame) {
    crate::mouse::on_interrupt();
    unsafe {
        send_eoi(12);
    }
}

#[cfg(feature = "ring3-smoke")]
extern "x86-interrupt" fn syscall_test_handler(frame: InterruptStackFrame) {
    if frame.code_segment.rpl() == PrivilegeLevel::Ring3 {
        if let Some(mut output) = crate::serial() {
            let _ = writeln!(
                output,
                "RUSTOS_SYSCALL_GATE_READY cs={:?}",
                frame.code_segment
            );
        }
    }
    // Returning from this interrupt gate executes IRETQ and resumes the user
    // instruction stream. The next INT3 in the probe verifies that return.
}

extern "x86-interrupt" fn breakpoint_handler(_frame: InterruptStackFrame) {
    #[cfg(feature = "ring3-smoke")]
    if _frame.code_segment.rpl() == PrivilegeLevel::Ring3 {
        if let Some(mut output) = crate::serial() {
            let _ = writeln!(
                output,
                "RUSTOS_RING3_TRAP_READY cs={:?}",
                _frame.code_segment
            );
        }
        // The opt-in probe deliberately stops here after verifying the
        // ring-3 -> ring-0 transition and TSS.RSP0 stack switch.
        halt_forever();
    }

    // Without ring3-smoke, user-mode software INT3 is not enabled by the IDT.
    // A kernel breakpoint remains recoverable.
}

extern "x86-interrupt" fn fatal_exception(frame: InterruptStackFrame) {
    report_exception("Unrecoverable CPU exception", &frame, None);
    halt_forever();
}

extern "x86-interrupt" fn fatal_exception_with_code(
    frame: InterruptStackFrame,
    error_code: u64,
) {
    report_exception("Unrecoverable CPU exception with error code", &frame, Some(error_code));
    halt_forever();
}

extern "x86-interrupt" fn page_fault_handler(
    frame: InterruptStackFrame,
    error_code: PageFaultErrorCode,
) {
    let fault_address = read_cr2();
    let flags = PageFaultFlags::decode(error_code.bits());

    if let Some(mut output) = crate::serial() {
        let _ = writeln!(
            output,
            "RUSTOS PAGE FAULT: CR2={:#018x}, error={:#010x}, present={}, write={}, user={}, reserved={}, instruction_fetch={}, protection_key={}, shadow_stack={}, sgx={}, rmp={}",
            fault_address,
            error_code.bits(),
            flags.protection_violation,
            flags.caused_by_write,
            flags.user_mode,
            flags.malformed_page_table,
            flags.instruction_fetch,
            flags.protection_key,
            flags.shadow_stack,
            flags.sgx,
            flags.rmp
        );
        let _ = writeln!(output, "Faulting interrupt frame: {:#?}", frame);
    }

    halt_forever();
}

extern "x86-interrupt" fn double_fault_handler(
    frame: InterruptStackFrame,
    error_code: u64,
) -> ! {
    report_exception("DOUBLE FAULT", &frame, Some(error_code));
    halt_forever()
}

fn report_exception(
    label: &str,
    frame: &InterruptStackFrame,
    error_code: Option<u64>,
) {
    if let Some(mut output) = crate::serial() {
        let _ = writeln!(output, "RUSTOS EXCEPTION: {label}");
        if let Some(code) = error_code {
            let _ = writeln!(output, "Error code: {code:#018x}");
        }
        let _ = writeln!(output, "Interrupt frame: {:#?}", frame);
    }
}

fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: reading CR2 is permitted at kernel privilege level and has no side effects.
    unsafe {
        core::arch::asm!(
            "mov {}, cr2",
            out(reg) value,
            options(nomem, nostack, preserves_flags),
        );
    }
    value
}

fn halt_forever() -> ! {
    loop {
        x86_64::instructions::hlt();
    }
}

unsafe fn remap_pic(keyboard_enabled: bool, mouse_enabled: bool) {
    let mut master_mask = 0xFF;
    master_mask &= !0x01; // PIT timer IRQ0 is always enabled.
    if keyboard_enabled {
        master_mask &= !0x02; // PS/2 keyboard IRQ1.
    }
    if mouse_enabled {
        master_mask &= !0x04; // Cascade IRQ2 carries slave PIC interrupts.
    }
    let slave_mask = if mouse_enabled { 0xEF } else { 0xFF }; // IRQ12 = slave IRQ4.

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

    // Keep every unused IRQ masked; enable IRQ12 only for a detected AUX device.
    write_port(MASTER_PIC_DATA, master_mask);
    write_port(SLAVE_PIC_DATA, slave_mask);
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

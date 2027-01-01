use core::arch::asm;

/// Transfers control to a validated user-mode entry point using an IRETQ frame.
///
/// # Safety
/// The caller must ensure that:
/// - `entry` is mapped user-readable/executable in the active process address space;
/// - `user_stack_top` is mapped user-readable/writable and points below the end of
///   the user stack region;
/// - the process address space is active and contains supervisor-only kernel mappings;
/// - TSS.RSP0 refers to a mapped, supervisor-writable kernel stack with guard pages;
/// - the IDT contains valid handlers for every exception the user code can raise.
///
/// This routine disables maskable interrupts before building the privilege frame.
/// The IRETQ restores IF=0, so the first user-mode probe is deterministic.
pub unsafe fn enter_user_mode(entry: u64, user_stack_top: u64) -> ! {
    let user_code = crate::gdt::user_code_selector_raw()
        .unwrap_or_else(|error| panic!("User code selector unavailable: {:?}", error));
    let user_data = crate::gdt::user_data_selector_raw()
        .unwrap_or_else(|error| panic!("User data selector unavailable: {:?}", error));

    // SAFETY: the caller contract guarantees that entry, user_stack_top,
    // the current address-space root, the GDT selectors, and TSS.RSP0 are valid.
    unsafe {
        asm!(
            "cli",
            "push {user_data}",
            "push {user_stack}",
            "pushfq",
            "push {user_code}",
            "push {user_entry}",
            "iretq",
            user_data = in(reg) u64::from(user_data),
            user_stack = in(reg) user_stack_top,
            user_code = in(reg) u64::from(user_code),
            user_entry = in(reg) entry,
            options(noreturn),
        );
    }
}

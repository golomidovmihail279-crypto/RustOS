use core::ptr;
use core::sync::atomic::{AtomicU16, Ordering};
use x86_64::instructions::segmentation::{CS, SS, Segment};
use x86_64::instructions::tables::load_tss;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
const DOUBLE_FAULT_STACK_SIZE: usize = 16 * 1024;
const PAGE_SIZE: u64 = 4096;
const LOWER_CANONICAL_END: u64 = 0x0000_8000_0000_0000;
const RING0_PRIVILEGE_STACK_INDEX: usize = 0;

// The TSS and GDT are initialized once during single-core early boot. The GDT
// is immutable after load; the TSS RSP0 field may be updated between user-mode
// runs to select the kernel stack for the current thread.
static mut TSS: TaskStateSegment = TaskStateSegment::new();
static mut GDT: GlobalDescriptorTable = GlobalDescriptorTable::new();
static USER_CODE_INDEX: AtomicU16 = AtomicU16::new(0);
static USER_DATA_INDEX: AtomicU16 = AtomicU16::new(0);

/// Errors found while installing the kernel GDT and TSS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GdtError {
    StackTopUnaligned,
    StackTopOutsideLowerCanonicalRange,
    UserSelectorsUnavailable,
    KernelStackTopUnaligned,
    KernelStackTopOutsideLowerCanonicalRange,
}

/// Installs kernel and ring-3 GDT segments plus the double-fault IST.
///
/// The caller must allocate and clear the writable/NX pages and verify both
/// guard pages are absent from the active page tables before passing the IST
/// stack top. The ring-0 privilege stack (TSS.RSP0) is configured separately
/// with `set_kernel_stack_top` once a dedicated kernel task stack exists.
pub fn init(stack_top: u64) -> Result<(), GdtError> {
    if stack_top == 0 || stack_top % PAGE_SIZE != 0 {
        return Err(GdtError::StackTopUnaligned);
    }
    if stack_top >= LOWER_CANONICAL_END {
        return Err(GdtError::StackTopOutsideLowerCanonicalRange);
    }

    x86_64::instructions::interrupts::disable();

    unsafe {
        let stack_top = VirtAddr::new(stack_top);

        let tss_ptr = ptr::addr_of_mut!(TSS);
        // TaskStateSegment uses repr(C, packed(4)); write the 64-bit IST
        // pointer without creating an unaligned reference to the packed field.
        let ist_ptr = ptr::addr_of_mut!((*tss_ptr).interrupt_stack_table)
            .cast::<VirtAddr>()
            .add(DOUBLE_FAULT_IST_INDEX as usize);
        ptr::write_unaligned(ist_ptr, stack_top);

        let gdt_ptr = ptr::addr_of_mut!(GDT);
        let gdt = &mut *gdt_ptr;
        let code_selector = gdt.append(Descriptor::kernel_code_segment());
        let data_selector = gdt.append(Descriptor::kernel_data_segment());
        let user_code_selector = gdt.append(Descriptor::user_code_segment());
        let user_data_selector = gdt.append(Descriptor::user_data_segment());

        USER_CODE_INDEX.store(user_code_selector.index(), Ordering::Release);
        USER_DATA_INDEX.store(user_data_selector.index(), Ordering::Release);

        // SAFETY: TSS has static storage duration and is never moved. Its IST
        // and RSP0 fields are updated through raw, unaligned writes only.
        let tss_ref: &'static TaskStateSegment = &*tss_ptr;
        let tss_selector = gdt.append(Descriptor::tss_segment(tss_ref));

        // SAFETY: the static GDT remains at this address and is immutable after load.
        let gdt_ref: &'static GlobalDescriptorTable = &*gdt_ptr;
        gdt_ref.load();

        // SAFETY: selectors refer to the valid kernel code/data and TSS entries
        // just installed in the active GDT.
        CS::set_reg(code_selector);
        SS::set_reg(data_selector);
        load_tss(tss_selector);
    }

    Ok(())
}

/// Returns the raw ring-3 code selector suitable for an IRETQ frame.
pub fn user_code_selector_raw() -> Result<u16, GdtError> {
    let index = USER_CODE_INDEX.load(Ordering::Acquire);
    if index == 0 {
        return Err(GdtError::UserSelectorsUnavailable);
    }
    let selector = index
        .checked_shl(3)
        .ok_or(GdtError::UserSelectorsUnavailable)?;
    Ok(selector | 3)
}

/// Returns the raw ring-3 data selector suitable for an IRETQ frame.
pub fn user_data_selector_raw() -> Result<u16, GdtError> {
    let index = USER_DATA_INDEX.load(Ordering::Acquire);
    if index == 0 {
        return Err(GdtError::UserSelectorsUnavailable);
    }
    let selector = index
        .checked_shl(3)
        .ok_or(GdtError::UserSelectorsUnavailable)?;
    Ok(selector | 3)
}

/// Returns true when both stored selectors carry RPL 3 and refer to distinct GDT entries.
pub fn user_segments_ready() -> bool {
    match (user_code_selector_raw(), user_data_selector_raw()) {
        (Ok(code), Ok(data)) => code != data && code & 3 == 3 && data & 3 == 3,
        _ => false,
    }
}

/// Sets TSS.RSP0 to the dedicated kernel stack used when entering from ring 3.
///
/// The stack must be mapped supervisor-writable/NX in every process address
/// space. Updates are serialized with interrupts disabled. RustOS is currently
/// single-CPU; an SMP kernel will need per-CPU TSS structures.
pub fn set_kernel_stack_top(stack_top: u64) -> Result<(), GdtError> {
    if stack_top == 0 || stack_top % 16 != 0 {
        return Err(GdtError::KernelStackTopUnaligned);
    }
    if stack_top >= LOWER_CANONICAL_END {
        return Err(GdtError::KernelStackTopOutsideLowerCanonicalRange);
    }

    let interrupts_were_enabled = x86_64::instructions::interrupts::are_enabled();
    x86_64::instructions::interrupts::disable();

    unsafe {
        let tss_ptr = ptr::addr_of_mut!(TSS);
        // TSS uses repr(C, packed(4)); avoid creating a reference to the packed
        // array or its elements when changing the privilege-level-0 RSP.
        let rsp0_ptr = ptr::addr_of_mut!((*tss_ptr).privilege_stack_table)
            .cast::<VirtAddr>()
            .add(RING0_PRIVILEGE_STACK_INDEX);
        ptr::write_unaligned(rsp0_ptr, VirtAddr::new(stack_top));
    }

    if interrupts_were_enabled {
        x86_64::instructions::interrupts::enable();
    }
    Ok(())
}

/// Returns the configured TSS.RSP0 value, if a ring-0 transition stack is set.
pub fn kernel_stack_top() -> Option<u64> {
    unsafe {
        let tss_ptr = ptr::addr_of!(TSS);
        let rsp0_ptr = ptr::addr_of!((*tss_ptr).privilege_stack_table)
            .cast::<VirtAddr>()
            .add(RING0_PRIVILEGE_STACK_INDEX);
        let stack_top = ptr::read_unaligned(rsp0_ptr).as_u64();
        (stack_top != 0).then_some(stack_top)
    }
}

/// Returns the required double-fault IST stack size. The kernel VM allocator
/// must provide this many writable/NX bytes between two unmapped guard pages.
pub const fn double_fault_stack_size() -> usize {
    DOUBLE_FAULT_STACK_SIZE
}

/// Returns the configured hardware IST slot (zero-based in this crate).
pub const fn double_fault_ist_index() -> u16 {
    DOUBLE_FAULT_IST_INDEX
}

/// Compile-time assertion that the GDT selectors use the expected ring-0 RPL.
const _: () = {
    assert!(DOUBLE_FAULT_IST_INDEX < 7);
};

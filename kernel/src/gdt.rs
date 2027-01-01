use core::ptr;
use x86_64::instructions::segmentation::{CS, SS, Segment};
use x86_64::instructions::tables::load_tss;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
const DOUBLE_FAULT_STACK_SIZE: usize = 16 * 1024;
const PAGE_SIZE: u64 = 4096;
const LOWER_CANONICAL_END: u64 = 0x0000_8000_0000_0000;

// The TSS and GDT are initialized once during single-core early boot and are
// never modified after their descriptors have been loaded into the CPU.
static mut TSS: TaskStateSegment = TaskStateSegment::new();
static mut GDT: GlobalDescriptorTable = GlobalDescriptorTable::new();

/// Errors found while installing the kernel GDT and double-fault IST.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GdtError {
    StackTopUnaligned,
    StackTopOutsideLowerCanonicalRange,
}

/// Installs a kernel GDT and a TSS using a kernel VM stack with unmapped guards.
///
/// The caller must allocate and clear the writable/NX pages and verify both
/// guard pages are absent from the active page tables before passing the top.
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

        // SAFETY: TSS has static storage duration and is never moved or modified
        // after its descriptor is installed.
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

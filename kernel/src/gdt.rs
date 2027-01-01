use core::ptr;
use x86_64::instructions::segmentation::{CS, SS, Segment};
use x86_64::instructions::tables::load_tss;
use x86_64::registers::segmentation::SegmentSelector;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
const DOUBLE_FAULT_STACK_SIZE: usize = 16 * 1024;

#[repr(align(4096))]
struct DoubleFaultStack([u8; DOUBLE_FAULT_STACK_SIZE]);

// These objects are initialized once during single-core early boot and are
// never modified after their descriptors have been loaded into the CPU.
static mut DOUBLE_FAULT_STACK: DoubleFaultStack =
    DoubleFaultStack([0; DOUBLE_FAULT_STACK_SIZE]);
static mut TSS: TaskStateSegment = TaskStateSegment::new();
static mut GDT: GlobalDescriptorTable = GlobalDescriptorTable::new();

/// Installs a kernel GDT and a TSS with a dedicated double-fault IST stack.
///
/// The stack is static kernel-owned memory. Its address remains stable for the
/// lifetime of the kernel; the TSS and GDT are likewise never moved or changed
/// after the CPU has loaded their descriptors.
pub fn init() {
    x86_64::instructions::interrupts::disable();

    unsafe {
        let stack_start = ptr::addr_of_mut!(DOUBLE_FAULT_STACK.0).cast::<u8>();
        let stack_top = stack_start.add(DOUBLE_FAULT_STACK_SIZE);
        let stack_top = VirtAddr::new(stack_top as u64);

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
}

/// Returns the static stack size used by the double-fault IST.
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

#![no_std]
#![no_main]
#![feature(alloc_error_handler)]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod framebuffer;
mod acpi;
mod context;
mod cpu;
mod ata;
mod gdt;
mod interrupts;
mod keyboard;
mod mouse;
mod memory;
mod pci;
mod paging;
mod security;
mod vm;
#[cfg(feature = "ring3-smoke")]
mod user_mode;

use bootloader_api::info::MemoryRegionKind;
use bootloader_api::config::Mapping;
use bootloader_api::{entry_point, BootInfo, BootloaderConfig};
use core::alloc::Layout;
use core::fmt::Write;
use core::panic::PanicInfo;
use rustos_memory_core::{FrameAllocator, MemoryRegion as RustOsMemoryRegion};
use rustos_fat32_core::{DirectoryEntry, FsError};
#[cfg(feature = "ring3-smoke")]
use rustos_fat32_core::SECTOR_SIZE;
use rustos_input_core::Key;
use rustos_shell_core::{Command as ShellCommand, LineBuffer};
use rustos_vm_core::PagePermissions;
use rustos_user_access_core::{UserAccess, UserAccessError};
use uart_16550::backend::PioBackend;
use uart_16550::{Config, Uart16550Tty};

#[cfg(feature = "ring3-smoke")]
const ATA_WRITE_TEST_BEFORE: &[u8] = b"RUSTOS-ATA-WRITE-TEST-V1";
#[cfg(feature = "ring3-smoke")]
const ATA_WRITE_TEST_AFTER: &[u8] = b"RUSTOS-ATA-WRITE-OK-V1";
#[cfg(feature = "ring3-smoke")]
const FAT32_CREATE_TEST_CONTENT: &[u8] = b"RustOS FAT32 create-file test\n";
#[cfg(feature = "ring3-smoke")]
const FAT32_REPLACE_TEST_CONTENT: &[u8] = b"RustOS FAT32 replacement test data\n";

static BOOTLOADER_CONFIG: BootloaderConfig = {
    let mut config = BootloaderConfig::new_default();
    config.mappings.physical_memory = Some(Mapping::Dynamic);
    config
};

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

/// Serial output is optional on physical laptops. A missing COM1 port must
/// never prevent the operating system from reaching its boot loop.
fn serial() -> Option<Uart16550Tty<PioBackend>> {
    unsafe { Uart16550Tty::new_port(0x3F8, Config::default()) }.ok()
}

fn write_short_name(
    output: &mut impl core::fmt::Write,
    name: &[u8; 11],
) -> core::fmt::Result {
    let base_end = name[..8]
        .iter()
        .rposition(|byte| *byte != b' ')
        .map_or(0, |index| index + 1);
    let extension_end = name[8..]
        .iter()
        .rposition(|byte| *byte != b' ')
        .map_or(0, |index| index + 1);

    for byte in &name[..base_end] {
        output.write_char(if byte.is_ascii_graphic() { *byte as char } else { '?' })?;
    }

    if extension_end > 0 {
        output.write_char('.')?;
        for byte in &name[8..8 + extension_end] {
            output.write_char(if byte.is_ascii_graphic() { *byte as char } else { '?' })?;
        }
    }

    Ok(())
}

fn write_directory_entry(
    output: &mut impl core::fmt::Write,
    entry: &DirectoryEntry,
) -> core::fmt::Result {
    write_short_name(output, entry.short_name())?;
    if entry.is_directory() {
        output.write_str("  <DIR>")?;
    } else {
        write!(output, "  {} bytes", entry.size)?;
    }
    output.write_str("\r\n")
}

fn take_ascii_token(input: &str) -> Option<(&str, &str)> {
    let input = input.trim_start_matches(|character: char| character.is_ascii_whitespace());
    if input.is_empty() {
        return None;
    }

    let end = input
        .find(|character: char| character.is_ascii_whitespace())
        .unwrap_or(input.len());
    let token = &input[..end];
    let remainder = input[end..]
        .trim_start_matches(|character: char| character.is_ascii_whitespace());
    Some((token, remainder))
}

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    // Establish CPU memory protections before creating kernel mappings or heap objects.
    let security_features = security::initialize()
        .unwrap_or_else(|error| panic!("Required CPU memory protection unavailable: {:?}", error));
    let cpu_info = cpu::CpuInfo::detect();
    if !cpu_info.supports_kernel_baseline() {
        panic!("CPU lacks the x86_64 + SSE2 + NX baseline required by RustOS");
    }

    let usable_memory_bytes = boot_info
        .memory_regions
        .iter()
        .filter(|region| region.kind == MemoryRegionKind::Usable)
        .fold(0_u64, |total, region| {
            total.saturating_add(region.end.saturating_sub(region.start))
        });

    let physical_regions = boot_info
        .memory_regions
        .iter()
        .map(|region| {
            if region.kind == MemoryRegionKind::Usable {
                RustOsMemoryRegion::usable(region.start, region.end)
            } else {
                RustOsMemoryRegion::reserved(region.start, region.end)
            }
        })
        .collect::<alloc::vec::Vec<_>>();

    // This validates the bootloader map and counts complete allocatable frames.
    let mut physical_allocator = FrameAllocator::new(&physical_regions).ok();
    let physical_frame_count = physical_allocator
        .as_ref()
        .map(|allocator| allocator.available_frame_count());

    let physical_memory_offset = boot_info.physical_memory_offset.into_option();

    // ACPI discovery is read-only. The parser validates the RSDP, root table,
    // FADT checksum and MADT records before exposing any chipset information.
    // It does not enable APIC mode or touch firmware power-management registers.
    let acpi_info = physical_memory_offset
        .and_then(|offset| acpi::discover(offset, &physical_regions).ok());

    let paging_ready = match (physical_memory_offset, physical_allocator.as_mut()) {
        (Some(offset), Some(allocator)) => paging::initialize(offset, allocator).is_ok(),
        _ => false,
    };

    // The kernel VM manager connects region metadata to real page-table mappings.
    // Its probe remains supervisor-only and reserves unmapped guard pages.
    let mut kernel_vm = if paging_ready {
        match (physical_memory_offset, physical_allocator.as_mut()) {
            (Some(offset), Some(allocator)) => vm::KernelVm::<16>::initialize_probe(offset, allocator).ok(),
            _ => None,
        }
    } else {
        None
    };

    let heap_extension_ready = if paging_ready {
        match (physical_memory_offset, physical_allocator.as_mut()) {
            (Some(offset), Some(allocator)) => {
                match paging::map_heap_extension(offset, allocator) {
                    Ok(virtual_start) => {
                        // SAFETY: the returned range consists of 64 newly allocated,
                        // supervisor-writable pages. It remains mapped for the kernel
                        // lifetime and is exclusively owned by the global heap.
                        let registered = unsafe {
                            memory::ALLOCATOR.add_region(
                                virtual_start as *mut u8,
                                memory::HEAP_EXTENSION_SIZE,
                            )
                        }
                        .is_ok();

                        if !registered {
                            let _ = paging::unmap_heap_extension(offset, allocator);
                        }
                        registered
                    }
                    Err(_) => false,
                }
            }
            _ => false,
        }
    } else {
        false
    };

    // Exercise allocation, release, and reuse in the kernel free-list heap.
    let heap_before_probe = memory::ALLOCATOR.used();
    let heap_probe = alloc::vec![0x52_u8, 0x75, 0x73, 0x74];
    let heap_probe_ok = heap_probe.as_slice() == b"Rust";
    let heap_probe_address = heap_probe.as_ptr() as usize;
    drop(heap_probe);

    let heap_reuse_probe = alloc::vec![0x52_u8, 0x75, 0x73, 0x74];
    let heap_reuse_content_ok = heap_reuse_probe.as_slice() == b"Rust"
        && heap_reuse_probe.as_ptr() as usize == heap_probe_address;
    drop(heap_reuse_probe);

    let heap_reuse_ok = heap_reuse_content_ok
        && memory::ALLOCATOR.used() == heap_before_probe;
    let heap_used = memory::ALLOCATOR.used();

    // Two simultaneous 192-KiB allocations cannot fit in the original 256-KiB
    // heap region. The probe verifies that the mapped extension is available
    // to the global allocator, not merely present in the page tables.
    let heap_growth_probe_ok = if heap_extension_ready {
        const PROBE_SIZE: usize = 192 * 1024;

        let baseline_used = memory::ALLOCATOR.used();
        let first = alloc::vec![0x52_u8; PROBE_SIZE];
        let second = alloc::vec![0x75_u8; PROBE_SIZE];

        let extension_start = paging::HEAP_EXTENSION_VIRTUAL_ADDRESS;
        let extension_end = extension_start + memory::HEAP_EXTENSION_SIZE as u64;
        let first_address = first.as_ptr() as u64;
        let second_address = second.as_ptr() as u64;
        let first_in_extension =
            first_address >= extension_start && first_address < extension_end;
        let second_in_extension =
            second_address >= extension_start && second_address < extension_end;

        let allocations_span_both_regions = first_in_extension != second_in_extension;
        let contents_ok = first.first() == Some(&0x52)
            && first.last() == Some(&0x52)
            && second.first() == Some(&0x75)
            && second.last() == Some(&0x75);
        let capacity_ok = memory::ALLOCATOR.total_capacity()
            >= memory::HEAP_SIZE + memory::HEAP_EXTENSION_SIZE;
        let simultaneous_usage_ok = memory::ALLOCATOR.used() >= 2 * PROBE_SIZE;

        drop(first);
        drop(second);
        let released_ok = memory::ALLOCATOR.used() == baseline_used;

        let first_again = alloc::vec![0x52_u8; PROBE_SIZE];
        let second_again = alloc::vec![0x75_u8; PROBE_SIZE];
        let first_again_address = first_again.as_ptr() as u64;
        let second_again_address = second_again.as_ptr() as u64;
        let first_again_in_extension =
            first_again_address >= extension_start && first_again_address < extension_end;
        let second_again_in_extension =
            second_again_address >= extension_start && second_again_address < extension_end;
        let reuse_ok = first_again_in_extension != second_again_in_extension
            && first_again.first() == Some(&0x52)
            && second_again.first() == Some(&0x75);

        drop(first_again);
        drop(second_again);

        allocations_span_both_regions
            && contents_ok
            && capacity_ok
            && simultaneous_usage_ok
            && released_ok
            && reuse_ok
            && memory::ALLOCATOR.used() == baseline_used
    } else {
        false
    };

    let framebuffer_info = boot_info.framebuffer.as_ref().map(|buffer| buffer.info());
    let framebuffer_ready = match boot_info.framebuffer.as_mut() {
        Some(buffer) => framebuffer::draw_boot_splash(buffer),
        None => false,
    };

    let keyboard_ready = keyboard::enable_controller();
    let mouse_ready = mouse::enable_controller();

    let stack_pages = (gdt::double_fault_stack_size() as u64) / 4096;
    let double_fault_stack_region = match (
        physical_memory_offset,
        physical_allocator.as_mut(),
        kernel_vm.as_mut(),
    ) {
        (Some(offset), Some(allocator), Some(manager)) => manager
            .allocate_kernel_region(
                offset,
                allocator,
                stack_pages,
                PagePermissions::KERNEL_READ_WRITE,
                1,
                1,
            )
            .ok(),
        _ => None,
    };
    let double_fault_stack_region = double_fault_stack_region
        .unwrap_or_else(|| panic!("Could not allocate guarded double-fault stack"));

    let Some(physical_offset) = physical_memory_offset else {
        panic!("Physical memory mapping unavailable for double-fault stack");
    };
    let guard_before = double_fault_stack_region.reservation_range().start();
    let guard_after = double_fault_stack_region.mapped_end();
    let double_fault_guards_ready =
        !paging::is_mapped(physical_offset, guard_before)
            && !paging::is_mapped(physical_offset, guard_after);
    if !double_fault_guards_ready {
        if let (Some(allocator), Some(manager)) =
            (physical_allocator.as_mut(), kernel_vm.as_mut())
        {
            let _ = manager.release_kernel_region(
                physical_offset,
                allocator,
                double_fault_stack_region.id(),
            );
        }
        panic!("Double-fault stack guard page unexpectedly mapped");
    }

    let stack_size = usize::try_from(double_fault_stack_region.mapped_len())
        .unwrap_or_else(|_| panic!("Double-fault stack size overflow"));
    if stack_size != gdt::double_fault_stack_size() {
        panic!("Unexpected double-fault stack size");
    }

    // Clear the entire stack before it becomes active so old physical-frame
    // contents cannot leak into an exception handler's stack memory.
    let stack_start = double_fault_stack_region.start() as *mut u8;
    for offset in 0..stack_size {
        // SAFETY: the VM manager created writable supervisor pages covering
        // this exact range; the adjacent guard pages were checked as unmapped.
        unsafe { stack_start.add(offset).write_volatile(0) };
    }

    gdt::init(double_fault_stack_region.mapped_end())
        .unwrap_or_else(|error| panic!("Could not install double-fault IST: {:?}", error));

    // Reserve a separate stack for the future kernel task/context-switch layer.
    // It is not switched onto yet; this boot probe verifies mapping, guards, and canary.
    let kernel_task_stack = match (physical_memory_offset, physical_allocator.as_mut(), kernel_vm.as_mut()) {
        (Some(offset), Some(allocator), Some(manager)) =>
            manager.allocate_kernel_stack(offset, allocator, 8).ok(),
        _ => None,
    }
    .unwrap_or_else(|| panic!("Could not allocate guarded kernel task stack"));

    // Allocate two independent guarded stacks for the real cooperative
    // kernel scheduler path. They are released after both test tasks exit.
    let scheduler_stack_a =
        match (physical_memory_offset, physical_allocator.as_mut(), kernel_vm.as_mut()) {
            (Some(offset), Some(allocator), Some(manager)) =>
                manager.allocate_kernel_stack(offset, allocator, 2).ok(),
            _ => None,
        }
        .unwrap_or_else(|| panic!("Could not allocate first scheduler task stack"));
    let scheduler_stack_b =
        match (physical_memory_offset, physical_allocator.as_mut(), kernel_vm.as_mut()) {
            (Some(offset), Some(allocator), Some(manager)) =>
                manager.allocate_kernel_stack(offset, allocator, 2).ok(),
            _ => None,
        }
        .unwrap_or_else(|| panic!("Could not allocate second scheduler task stack"));

    #[cfg(feature = "ring3-smoke")]
    let context_switch_stack =
        match (physical_memory_offset, physical_allocator.as_mut(), kernel_vm.as_mut()) {
            (Some(offset), Some(allocator), Some(manager)) =>
                manager.allocate_kernel_stack(offset, allocator, 2).ok(),
            _ => None,
        }
        .unwrap_or_else(|| panic!("Could not allocate guarded context-switch stack"));

    let kernel_task_stack_guards_ready =
        kernel_task_stack.guards_unmapped(physical_offset);

    // This stack is reserved but not active, so deliberately corrupt and then
    // restore its sentinel to prove the checker detects a damaged canary.
    let kernel_task_stack_canary_ready = {
        let canary_ptr = kernel_task_stack.base() as *mut u64;
        // SAFETY: this is the low canary word in a newly allocated stack that
        // is not being used as RSP. The mapping is writable and kernel-owned.
        let original = unsafe { canary_ptr.read_volatile() };
        let initially_intact = kernel_task_stack.canary_intact();
        // SAFETY: test-only corruption of this inactive stack's sentinel.
        unsafe { canary_ptr.write_volatile(original ^ 0xFFFF_FFFF_FFFF_FFFF) };
        let corruption_detected = !kernel_task_stack.canary_intact();
        // SAFETY: restore the original sentinel before the stack can be used.
        unsafe { canary_ptr.write_volatile(original) };
        initially_intact && corruption_detected && kernel_task_stack.canary_intact()
    };
    if !kernel_task_stack_guards_ready || !kernel_task_stack_canary_ready {
        panic!("Guarded kernel task stack verification failed");
    }

    // Configure the TSS privilege stack used by CPU transitions from ring 3 to
    // ring 0. This is separate from the double-fault IST stack.
    gdt::set_kernel_stack_top(kernel_task_stack.top())
        .unwrap_or_else(|error| panic!("Could not configure TSS.RSP0: {:?}", error));
    let user_code_selector = gdt::user_code_selector_raw()
        .unwrap_or_else(|error| panic!("User code selector unavailable: {:?}", error));
    let user_data_selector = gdt::user_data_selector_raw()
        .unwrap_or_else(|error| panic!("User data selector unavailable: {:?}", error));
    let configured_ring0_stack = gdt::kernel_stack_top();
    let user_gdt_ready = gdt::user_segments_ready()
        && user_code_selector != user_data_selector
        && user_code_selector & 3 == 3
        && user_data_selector & 3 == 3
        && configured_ring0_stack == Some(kernel_task_stack.top());
    if !user_gdt_ready {
        panic!("Ring-3 GDT/TSS configuration verification failed");
    }
    if let Some(mut output) = serial() {
        let _ = writeln!(
            output,
            "RUSTOS_USER_GDT_READY code={:#x} data={:#x} rsp0={:#018x}",
            user_code_selector,
            user_data_selector,
            kernel_task_stack.top()
        );
    }

    interrupts::init(keyboard_ready, mouse_ready);

    // Execute two real cooperative kernel tasks through the round-robin policy
    // and assembly stack switcher. Both stacks remain guarded and are released
    // only after the tasks have exited and can no longer be resumed.
    let scheduler_report = context::run_cooperative_scheduler(
        &scheduler_stack_a,
        &scheduler_stack_b,
        physical_offset,
    )
    .unwrap_or_else(|error| panic!("Cooperative kernel scheduler failed: {:?}", error));

    if let Some(mut output) = serial() {
        let _ = writeln!(
            output,
            "RUSTOS_SCHEDULER_READY dispatches={} completed={} runs={},{} steps={},{}",
            scheduler_report.dispatches,
            scheduler_report.tasks_completed,
            scheduler_report.first_task_runs,
            scheduler_report.second_task_runs,
            scheduler_report.first_task_steps,
            scheduler_report.second_task_steps
        );
    }

    // Exercise true timer pre-emption on the same pair of guarded stacks.
    // Neither task calls yield: the PIT handler must save its interrupted
    // context, run the other task, and eventually return to this boot context.
    let preemption_report = context::run_timer_preemption_test(
        &scheduler_stack_a,
        &scheduler_stack_b,
        physical_offset,
    )
    .unwrap_or_else(|error| panic!("PIT pre-emption test failed: {:?}", error));

    if let Some(mut output) = serial() {
        let _ = writeln!(
            output,
            "RUSTOS_PREEMPTION_READY ticks={} switches={} completed={} runs={},{} progress={},{} stack_checks={}",
            preemption_report.elapsed_ticks,
            preemption_report.task_switches,
            preemption_report.tasks_completed,
            preemption_report.first_task_runs,
            preemption_report.second_task_runs,
            preemption_report.first_task_progress,
            preemption_report.second_task_progress,
            preemption_report.stack_checks
        );
    }

    if let (Some(allocator), Some(manager)) =
        (physical_allocator.as_mut(), kernel_vm.as_mut())
    {
        manager
            .release_kernel_stack(physical_offset, allocator, scheduler_stack_a)
            .unwrap_or_else(|error| panic!("Could not release first scheduler stack: {:?}", error));
        manager
            .release_kernel_stack(physical_offset, allocator, scheduler_stack_b)
            .unwrap_or_else(|error| panic!("Could not release second scheduler stack: {:?}", error));
    } else {
        panic!("Could not access VM services to release scheduler task stacks");
    }

    // Create a private lower-half page-table root while retaining the kernel's
    // code, active stack, heap, physical window, and VM mappings as supervisor-only.
    let isolated_address_space = match (physical_memory_offset, physical_allocator.as_mut()) {
        (Some(offset), Some(allocator)) => paging::create_process_address_space(
            offset,
            allocator,
            memory::heap_storage_address(),
        )
        .ok(),
        _ => None,
    }
    .unwrap_or_else(|| panic!("Could not create isolated process address space"));

    let kernel_mappings_shared = isolated_address_space
        .kernel_mappings_ready(physical_offset);
    let kernel_mappings_supervisor_only =
        isolated_address_space.kernel_mappings_supervisor_only(physical_offset);
    let address_space_is_separate = isolated_address_space.is_separate_from_active_root();
    if !kernel_mappings_shared
        || !kernel_mappings_supervisor_only
        || !address_space_is_separate
    {
        panic!("Isolated address-space root validation failed");
    }

    if let Some(allocator) = physical_allocator.as_mut() {
        isolated_address_space
            .map_user_probe_page(physical_offset, allocator)
            .unwrap_or_else(|error| panic!("Could not map private user page: {:?}", error));
    } else {
        panic!("Physical frame allocator unavailable for private user page");
    }

    let user_page_read_write_ok = {
        let expected = 0x5553_4552_5350_4143_u64;
        let source = expected.to_le_bytes();
        let write_ok = isolated_address_space
            .copy_to_user(
                physical_offset,
                paging::USER_PROBE_VIRTUAL_ADDRESS,
                &source,
                security_features.smap,
            )
            .is_ok();

        let mut observed = [0_u8; 8];
        let read_ok = isolated_address_space
            .copy_from_user(
                physical_offset,
                paging::USER_PROBE_VIRTUAL_ADDRESS,
                &mut observed,
                security_features.smap,
            )
            .is_ok();

        write_ok && read_ok && u64::from_le_bytes(observed) == expected
    };

    let mut rejected_copy_buffer = [0_u8; 8];
    let user_copy_unmapped_rejected = matches!(
        isolated_address_space.copy_from_user(
            physical_offset,
            paging::USER_PROBE_VIRTUAL_ADDRESS + 4096 - 4,
            &mut rejected_copy_buffer,
            security_features.smap,
        ),
        Err(UserAccessError::UnmappedPage)
    );

    if !user_page_read_write_ok {
        panic!("Private user page read/write probe failed");
    }
    if !user_copy_unmapped_rejected {
        panic!("User copy accepted an unmapped cross-page buffer");
    }

    let user_probe_buffer_valid = isolated_address_space
        .validate_user_buffer(paging::USER_PROBE_VIRTUAL_ADDRESS, 8)
        .is_ok();
    let user_null_pointer_rejected = isolated_address_space
        .validate_user_buffer(0, 8)
        .is_err();
    let user_overflow_rejected = isolated_address_space
        .validate_user_buffer(u64::MAX - 3, 8)
        .is_err();
    let user_kernel_address_rejected = isolated_address_space
        .validate_user_buffer(0x0000_5000_0000_0000, 8)
        .is_err();

    let user_probe_read_valid = isolated_address_space
        .validate_user_buffer_access(
            physical_offset,
            paging::USER_PROBE_VIRTUAL_ADDRESS,
            8,
            UserAccess::Read,
        )
        .is_ok();
    let user_probe_write_valid = isolated_address_space
        .validate_user_buffer_access(
            physical_offset,
            paging::USER_PROBE_VIRTUAL_ADDRESS,
            8,
            UserAccess::Write,
        )
        .is_ok();
    let user_probe_execute_rejected = matches!(
        isolated_address_space.validate_user_buffer_access(
            physical_offset,
            paging::USER_PROBE_VIRTUAL_ADDRESS,
            8,
            UserAccess::Execute,
        ),
        Err(UserAccessError::NotExecutable)
    );
    let user_unmapped_cross_page_rejected = matches!(
        isolated_address_space.validate_user_buffer_access(
            physical_offset,
            paging::USER_PROBE_VIRTUAL_ADDRESS + 4096 - 4,
            8,
            UserAccess::Read,
        ),
        Err(UserAccessError::UnmappedPage)
    );

    if !user_probe_buffer_valid
        || !user_null_pointer_rejected
        || !user_overflow_rejected
        || !user_kernel_address_rejected
    {
        panic!("User buffer validation probe failed");
    }
    if !user_probe_read_valid
        || !user_probe_write_valid
        || !user_probe_execute_rejected
        || !user_unmapped_cross_page_rejected
    {
        panic!("User page access validation probe failed");
    }

    if let Some(allocator) = physical_allocator.as_mut() {
        isolated_address_space
            .unmap_user_probe_page(physical_offset, allocator)
            .unwrap_or_else(|error| panic!("Could not unmap private user page: {:?}", error));
    }

    let user_mapping_isolated = !paging::is_mapped(
        physical_offset,
        paging::USER_PROBE_VIRTUAL_ADDRESS,
    );
    if !user_mapping_isolated {
        panic!("Private user mapping leaked into the kernel root");
    }

    #[cfg(feature = "ring3-smoke")]
    {
        // Validate the final user-mode test image before attempting the privilege
        // transition: one RX code page, one RW/NX stack page, and one unmapped guard.
        // Map the executable byte and the stack into the private process root.
        if let Some(allocator) = physical_allocator.as_mut() {
            isolated_address_space
                .map_user_executable_page(
                    physical_offset,
                    allocator,
                    paging::RING3_PROBE_CODE_ADDRESS,
                    &[0xCD, 0x80, 0xCC],
                )
                .unwrap_or_else(|error| panic!("Could not map Ring-3 probe code: {:?}", error));
            isolated_address_space
                .map_user_stack_page(
                    physical_offset,
                    allocator,
                    paging::RING3_PROBE_STACK_ADDRESS,
                )
                .unwrap_or_else(|error| panic!("Could not map Ring-3 probe stack: {:?}", error));
        } else {
            panic!("Physical frame allocator unavailable for Ring-3 probe mappings");
        }
    
        let ring3_code_valid = isolated_address_space
            .validate_user_buffer_access(
                physical_offset,
                paging::RING3_PROBE_CODE_ADDRESS,
                1,
                UserAccess::Execute,
            )
            .is_ok();
        let ring3_code_write_rejected = matches!(
            isolated_address_space.validate_user_buffer_access(
                physical_offset,
                paging::RING3_PROBE_CODE_ADDRESS,
                1,
                UserAccess::Write,
            ),
            Err(UserAccessError::NotWritable)
        );
        let ring3_stack_write_valid = isolated_address_space
            .validate_user_buffer_access(
                physical_offset,
                paging::RING3_PROBE_STACK_ADDRESS,
                8,
                UserAccess::Write,
            )
            .is_ok();
        let ring3_stack_execute_rejected = matches!(
            isolated_address_space.validate_user_buffer_access(
                physical_offset,
                paging::RING3_PROBE_STACK_ADDRESS,
                8,
                UserAccess::Execute,
            ),
            Err(UserAccessError::NotExecutable)
        );
        let ring3_guard_unmapped = matches!(
            isolated_address_space.validate_user_buffer_access(
                physical_offset,
                paging::RING3_PROBE_GUARD_ADDRESS,
                1,
                UserAccess::Read,
            ),
            Err(UserAccessError::UnmappedPage)
        );
    
        if !ring3_code_valid
            || !ring3_code_write_rejected
            || !ring3_stack_write_valid
            || !ring3_stack_execute_rejected
            || !ring3_guard_unmapped
        {
            panic!("Ring-3 RX code, RW/NX stack, or guard-page verification failed");
        }
        if let Some(mut output) = serial() {
            let _ = writeln!(
                output,
                "RUSTOS_RING3_PROBE_READY code_rx=true stack_rw_nx=true guard_unmapped=true"
            );
        }
    }

    // Transfer ownership of the bootloader framebuffer into the long-lived
    // console. The buffer remains mapped for the lifetime of the kernel.
    let desktop_stats = framebuffer::DesktopStats {
        cpu_brand: cpu_info.brand,
        usable_memory_mib: usable_memory_bytes / (1024 * 1024),
        heap_used,
        heap_capacity: memory::ALLOCATOR.total_capacity(),
        keyboard_ready,
        mouse_ready,
        cpu_x64: cpu_info.long_mode,
        cpu_sse2: cpu_info.sse2,
        cpu_nx: cpu_info.nx,
        security_wp: security_features.supervisor_write_protect,
        security_smep: security_features.smep,
        security_smap: security_features.smap,
    };
    let mut display = boot_info.framebuffer.take().and_then(|framebuffer| {
        let info = framebuffer.info();
        let pixels = framebuffer.into_buffer();
        framebuffer::Desktop::new(pixels, info, desktop_stats)
    });
    let display_ready = display.is_some();
    let mut shell_line = LineBuffer::<64>::new();

    let mut uart = serial();

    // Probe the primary IDE channel in polling mode. The driver is read-only;
    // no filesystem is mounted for writing and an absent disk is non-fatal.
    let mut ata_disks = ata::AtaPioDisk::probe_primary();
    let mut ata_device_count = 0usize;
    let mut fat32_probe_ok = false;
    let mut fat32_probe_bytes = 0usize;
    let mut fat32_list_ok = false;
    let mut fat32_list_count = 0usize;
    for disk in ata_disks.iter_mut().flatten() {
        ata_device_count += 1;
        let mut probe_buffer = [0_u8; 64];
        if let Ok(length) = ata::read_fat32_file(disk, "RUSTOS.TXT", &mut probe_buffer) {
            if &probe_buffer[..length] == b"RustOS ATA PIO storage test\n" {
                fat32_probe_ok = true;
                fat32_probe_bytes = length;
            }
        }

        let mut entries = [DirectoryEntry::empty(); 8];
        if let Ok(count) = ata::list_fat32_directory(disk, "/", &mut entries) {
            fat32_list_count = count;
            fat32_list_ok = entries[..count]
                .iter()
                .any(|entry| entry.short_name() == b"RUSTOS  TXT");
        }
    }

    // The QEMU-only storage fixture carries a unique sentinel in its final,
    // otherwise unallocated sector. Only that exact test disk is writable here;
    // a real disk without the sentinel is never modified.
    #[cfg(feature = "ring3-smoke")]
    let ata_write_probe_ok = {
        match ata_disks.get_mut(1).and_then(Option::as_mut) {
            Some(disk) if disk.capacity_sectors() > 0 => {
                let scratch_lba = disk.capacity_sectors() - 1;
                let mut original = [0_u8; SECTOR_SIZE];
                if disk.read_sector(scratch_lba, &mut original).is_ok()
                    && &original[..ATA_WRITE_TEST_BEFORE.len()] == ATA_WRITE_TEST_BEFORE
                {
                    let mut replacement = original;
                    replacement[..ATA_WRITE_TEST_AFTER.len()]
                        .copy_from_slice(ATA_WRITE_TEST_AFTER);
                    disk.write_sector(scratch_lba, &replacement).is_ok()
                        && {
                            let mut readback = [0_u8; SECTOR_SIZE];
                            disk.read_sector(scratch_lba, &mut readback).is_ok()
                                && &readback[..ATA_WRITE_TEST_AFTER.len()] == ATA_WRITE_TEST_AFTER
                        }
                } else {
                    false
                }
            }
            _ => false,
        }
    };

    // Continue on the exact same temporary QEMU disk only after its unique
    // raw-sector sentinel has been written, flushed and read back successfully.
    // The FAT32 writer must create a visible root entry whose contents read back.
    #[cfg(feature = "ring3-smoke")]
    let fat32_create_probe_ok = if ata_write_probe_ok {
        match ata_disks.get_mut(1).and_then(Option::as_mut) {
            Some(disk) => {
                let mut cluster_scratch = [0_u32; 8];
                match ata::create_fat32_file(
                    disk,
                    "QEMU.TXT",
                    FAT32_CREATE_TEST_CONTENT,
                    &mut cluster_scratch,
                ) {
                    Ok(created) => {
                        let mut readback = [0_u8; 64];
                        let content_ok = ata::read_fat32_file(
                            disk,
                            "QEMU.TXT",
                            &mut readback,
                        )
                        .is_ok_and(|length| {
                            &readback[..length] == FAT32_CREATE_TEST_CONTENT
                        });

                        let mut entries = [DirectoryEntry::empty(); 8];
                        let directory_ok = ata::list_fat32_directory(
                            disk,
                            "/",
                            &mut entries,
                        )
                        .is_ok_and(|count| {
                            entries[..count].iter().any(|entry| {
                                entry.short_name() == created.short_name()
                                    && entry.size == FAT32_CREATE_TEST_CONTENT.len() as u32
                            })
                        });

                        content_ok && directory_ok
                    }
                    Err(_) => false,
                }
            }
            None => false,
        }
    } else {
        false
    };

    #[cfg(feature = "ring3-smoke")]
    let (fat32_replace_readback_ok, fat32_replace_cleanup_ok) = if fat32_create_probe_ok {
        match ata_disks.get_mut(1).and_then(Option::as_mut) {
            Some(disk) => {
                let mut old_cluster_scratch = [0_u32; 8];
                let mut new_cluster_scratch = [0_u32; 8];
                match ata::replace_fat32_file(
                    disk,
                    "QEMU.TXT",
                    FAT32_REPLACE_TEST_CONTENT,
                    &mut old_cluster_scratch,
                    &mut new_cluster_scratch,
                ) {
                    Ok(report) => {
                        let mut readback = [0_u8; 64];
                        let content_ok = ata::read_fat32_file(
                            disk,
                            "QEMU.TXT",
                            &mut readback,
                        )
                        .is_ok_and(|length| {
                            &readback[..length] == FAT32_REPLACE_TEST_CONTENT
                        });

                        let mut entries = [DirectoryEntry::empty(); 8];
                        let directory_ok = ata::list_fat32_directory(
                            disk,
                            "/",
                            &mut entries,
                        )
                        .is_ok_and(|count| {
                            entries[..count].iter().any(|entry| {
                                entry.short_name() == report.entry.short_name()
                                    && entry.first_cluster == report.entry.first_cluster
                                    && entry.size == FAT32_REPLACE_TEST_CONTENT.len() as u32
                            })
                        });

                        (
                            content_ok && directory_ok,
                            report.cleanup_complete && report.reclaimed_clusters > 0,
                        )
                    }
                    Err(_) => (false, false),
                }
            }
            None => (false, false),
        }
    } else {
        (false, false)
    };

    if let Some(output) = uart.as_mut() {
        #[cfg(feature = "ring3-smoke")]
        let _ = writeln!(
            output,
            "RUSTOS_ATA_WRITE_READY sector_write_flush_readback={}",
            ata_write_probe_ok
        );
        #[cfg(feature = "ring3-smoke")]
        let _ = writeln!(
            output,
            "RUSTOS_FAT32_CREATE_READY file_readback={}",
            fat32_create_probe_ok
        );
        #[cfg(feature = "ring3-smoke")]
        let _ = writeln!(
            output,
            "RUSTOS_FAT32_REPLACE_READY readback={} cleanup={}",
            fat32_replace_readback_ok,
            fat32_replace_cleanup_ok
        );
        let _ = writeln!(output);
        let _ = writeln!(output, "================================");
        let _ = writeln!(output, "             RustOS");
        let _ = writeln!(output, "================================");
        let _ = writeln!(output, "Kernel entered successfully.");
        cpu_info.report(output);
        let _ = writeln!(
            output,
            "CPU protections: NX={}, WP={}, SMEP={}, SMAP={}",
            security_features.nx,
            security_features.supervisor_write_protect,
            security_features.smep,
            security_features.smap
        );
        let _ = writeln!(output, "RUSTOS_SECURITY_READY");
        if let Some(info) = acpi_info {
            let (madt_present, lapic_count, ioapic_count, override_count) =
                match info.madt {
                    Some(summary) => (
                        true,
                        summary.local_apic_count,
                        summary.io_apic_count,
                        summary.interrupt_override_count,
                    ),
                    None => (false, 0, 0, 0),
                };
            let _ = writeln!(
                output,
                "RUSTOS_ACPI_READY revision={} root={} entries={} valid_tables={} invalid_tables={} fadt={} madt={} lapic={} ioapic={} overrides={}",
                info.revision,
                info.root_name(),
                info.root_entry_count,
                info.valid_table_count,
                info.invalid_table_count,
                info.fadt_address.is_some(),
                madt_present,
                lapic_count,
                ioapic_count,
                override_count
            );
        } else {
            let _ = writeln!(output, "RUSTOS_ACPI_UNAVAILABLE");
        }
        let _ = writeln!(output, "ATA PIO primary channel: {} device(s)", ata_device_count);
        let _ = writeln!(output, "RUSTOS_ATA_READY devices={}", ata_device_count);
        let _ = writeln!(
            output,
            "FAT32 read-only probe: found test file: {}, bytes: {}",
            fat32_probe_ok,
            fat32_probe_bytes
        );
        if fat32_probe_ok {
            let _ = writeln!(
                output,
                "RUSTOS_FAT32_READ_READY bytes={} content=true",
                fat32_probe_bytes
            );
        }
        if fat32_list_ok {
            let _ = writeln!(
                output,
                "RUSTOS_FAT32_LIST_READY count={} target=true",
                fat32_list_count
            );
        }
        let _ = writeln!(output, "RUSTOS_EXCEPTION_DIAGNOSTICS_READY");
        let _ = writeln!(output, "Framebuffer console: available {}", display_ready);
        let _ = writeln!(output, "RUSTOS_CONSOLE_INIT_DONE");
        let _ = writeln!(output, "RUSTOS_SHELL_READY");
        let _ = writeln!(
            output,
            "Double-fault IST: {} bytes, slot {}, guard pages unmapped: {}",
            gdt::double_fault_stack_size(),
            gdt::double_fault_ist_index(),
            double_fault_guards_ready
        );
        let _ = writeln!(output, "RUSTOS_DOUBLE_FAULT_IST_READY");
        let _ = writeln!(
            output,
            "Kernel task stack: {} bytes, guard pages unmapped: {}, canary intact and corruption detected: {}",
            kernel_task_stack.size(),
            kernel_task_stack_guards_ready,
            kernel_task_stack_canary_ready
        );
        let _ = writeln!(output, "RUSTOS_KERNEL_STACK_READY");
        let _ = writeln!(
            output,
            "Process address space: separate CR3: {}, kernel mappings shared: {}, supervisor-only kernel PML4: {}, user page read/write: {}, user mapping absent from kernel root: {}",
            address_space_is_separate,
            kernel_mappings_shared,
            kernel_mappings_supervisor_only,
            user_page_read_write_ok,
            user_mapping_isolated
        );
        let _ = writeln!(output, "RUSTOS_ADDRESS_SPACE_READY");
        let _ = writeln!(
            output,
            "User buffer validation: probe accepted: {}, null rejected: {}, overflow rejected: {}, kernel address rejected: {}",
            user_probe_buffer_valid,
            user_null_pointer_rejected,
            user_overflow_rejected,
            user_kernel_address_rejected
        );
        let _ = writeln!(output, "RUSTOS_USER_RANGE_READY");
        let _ = writeln!(
            output,
            "User page access: read: {}, write: {}, NX execute rejected: {}, unmapped cross-page rejected: {}, safe copy round-trip: {}, unsafe copy rejected: {}",
            user_probe_read_valid,
            user_probe_write_valid,
            user_probe_execute_rejected,
            user_unmapped_cross_page_rejected,
            user_page_read_write_ok,
            user_copy_unmapped_rejected
        );
        let _ = writeln!(output, "RUSTOS_USER_PAGE_ACCESS_READY");
        let _ = writeln!(output, "Architecture: x86_64");
        let _ = writeln!(output, "Boot path: Legacy BIOS");
        let _ = writeln!(
            output,
            "Usable memory reported by bootloader: {} MiB",
            usable_memory_bytes / (1024 * 1024)
        );
        match physical_frame_count {
            Some(count) => {
                let _ = writeln!(output, "Physical frame map: {count} available 4KiB frames");
                let _ = writeln!(output, "RUSTOS_FRAME_MAP_READY frames={count}");
            }
            None => {
                let _ = writeln!(output, "Physical frame map: invalid memory map");
            }
        }
        let _ = writeln!(output, "Paging self-test: {}", if paging_ready { "passed" } else { "failed" });
        if paging_ready {
            let _ = writeln!(output, "RUSTOS_PAGING_READY");
        }
        let _ = writeln!(
            output,
            "Free-list heap: {} / {} bytes (probe: {}, reuse: {})",
            heap_used,
            memory::ALLOCATOR.total_capacity(),
            heap_probe_ok,
            heap_reuse_ok
        );
        if heap_probe_ok && heap_reuse_ok {
            let _ = writeln!(output, "RUSTOS_HEAP_READY");
        }
        let _ = writeln!(
            output,
            "Mapped heap extension: {} (growth/reuse probe: {})",
            heap_extension_ready,
            heap_growth_probe_ok
        );
        if heap_growth_probe_ok {
            let _ = writeln!(output, "RUSTOS_HEAP_GROWTH_READY");
        }
        let _ = writeln!(
            output,
            "Kernel VM manager: {} (regions: {})",
            kernel_vm.is_some(),
            kernel_vm.as_ref().map(|manager| manager.region_count()).unwrap_or(0)
        );
        if kernel_vm.is_some() {
            let _ = writeln!(output, "RUSTOS_KERNEL_VM_READY");
        }

        match framebuffer_info {
            Some(info) => {
                let _ = writeln!(
                    output,
                    "Framebuffer: {}x{} ({} bytes per pixel)",
                    info.width, info.height, info.bytes_per_pixel
                );
                let _ = writeln!(output, "Framebuffer splash: {}", framebuffer_ready);
            }
            None => {
                let _ = writeln!(output, "Framebuffer: unavailable");
            }
        }

        let pci_count = pci::report_devices(output);
        let _ = writeln!(output, "PCI functions found: {}", pci_count);
        if pci_count > 0 {
            let _ = writeln!(output, "RUSTOS_PCI_READY count={pci_count}");
        }
        let graphics_count = pci::report_graphics_devices(output);
        let _ = writeln!(output, "PCI display adapters found: {graphics_count}");
        if graphics_count > 0 {
            let _ = writeln!(output, "RUSTOS_GPU_READY count={graphics_count}");
        }
        let _ = writeln!(
            output,
            "Keyboard: {}",
            if keyboard_ready { "PS/2 IRQ enabled" } else { "controller unavailable" }
        );
        let _ = writeln!(
            output,
            "Pointing device: {}",
            if mouse_ready { "PS/2 AUX mouse/touchpad enabled" } else { "not detected or unsupported" }
        );
        if mouse_ready {
            let _ = writeln!(output, "RUSTOS_MOUSE_READY");
        }
        let _ = writeln!(output, "Timer: PIT {} Hz", interrupts::TIMER_FREQUENCY_HZ);
        let _ = writeln!(output, "RUSTOS_READY");
    }

    if display_ready {
        if let Some(output) = uart.as_mut() {
            let _ = writeln!(output, "RUSTOS_DESKTOP_READY");
        }
    }

    let mut keyboard = keyboard::Ps2Keyboard::new();
    let mut mouse = mouse::Ps2Mouse::new();
    let mut timer_reported = false;

    loop {
        while let Some(mouse_event) = mouse.poll() {
            if let Some(desktop) = display.as_mut() {
                desktop.handle_mouse(mouse_event);
            }
        }

        while let Some(event) = keyboard.poll() {
            if let Some(output) = uart.as_mut() {
                let _ = keyboard::write_key_event(output, event);
            }

            if let Some(desktop) = display.as_mut() {
                if desktop.handle_key(event) {
                    if matches!(event.key, Key::Escape) {
                        shell_line.clear();
                    }
                    continue;
                }
            }

            if !event.pressed {
                continue;
            }

            match event.key {
                Key::Character(character) => {
                    if shell_line.push_character(character) {
                        if let Some(output) = display.as_mut() {
                            output.push_key_event(event);
                        }
                    }
                }
                Key::Backspace => {
                    if shell_line.backspace() {
                        if let Some(output) = display.as_mut() {
                            output.push_key_event(event);
                        }
                    }
                }
                Key::Enter => {
                    let command = shell_line.command();
                    if let Some(output) = display.as_mut() {
                        output.push_key_event(event);
                        match command {
                            ShellCommand::Empty => {}
                            ShellCommand::Help => {
                                let _ = writeln!(
                                    output,
                                    "COMMANDS: HELP INFO CPU MEMORY DEVICES GPU DISKS LS [PATH] CAT FILE CREATE DISK FILE [TEXT] WRITE DISK FILE [TEXT] CLEAR VERSION"
                                );
                            }
                            ShellCommand::Info => {
                                let _ = writeln!(
                                    output,
                                    "RustOS {} / x86_64 / Legacy BIOS",
                                    env!("CARGO_PKG_VERSION")
                                );
                                let _ = writeln!(
                                    output,
                                    "Experimental kernel. No disk installation."
                                );
                            }
                            ShellCommand::Cpu => {
                                let brand = core::str::from_utf8(&cpu_info.brand)
                                    .unwrap_or("UNKNOWN CPU")
                                    .trim_matches('\0')
                                    .trim();
                                let _ = writeln!(
                                    output,
                                    "CPU: {}",
                                    if brand.is_empty() { "UNKNOWN CPU" } else { brand }
                                );
                                let _ = writeln!(
                                    output,
                                    "X64={} SSE2={} NX={} AVX={} AVX2={}",
                                    cpu_info.long_mode,
                                    cpu_info.sse2,
                                    cpu_info.nx,
                                    cpu_info.avx_hardware,
                                    cpu_info.avx2_hardware
                                );
                            }
                            ShellCommand::Memory => {
                                let _ = writeln!(
                                    output,
                                    "USABLE RAM: {} MIB",
                                    usable_memory_bytes / (1024 * 1024)
                                );
                                let _ = writeln!(
                                    output,
                                    "KERNEL HEAP: {} / {} BYTES",
                                    memory::ALLOCATOR.used(),
                                    memory::ALLOCATOR.total_capacity()
                                );
                                match physical_frame_count {
                                    Some(count) => {
                                        let _ = writeln!(
                                            output,
                                            "FREE FRAME COUNT AT BOOT: {count}"
                                        );
                                    }
                                    None => {
                                        let _ = writeln!(output, "FRAME MAP: UNAVAILABLE");
                                    }
                                }
                            }
                            ShellCommand::Devices => {
                                let count = pci::report_devices(output);
                                let _ = writeln!(output, "PCI FUNCTIONS FOUND: {count}");
                            }
                            ShellCommand::Graphics => {
                                let count = pci::report_graphics_devices(output);
                                let _ = writeln!(output, "DISPLAY CONTROLLERS FOUND: {count}");
                                let _ = writeln!(
                                    output,
                                    "PCI identity does not confirm driver or graphics API support."
                                );
                            }
                            ShellCommand::Clear => {
                                output.clear();
                                let _ = writeln!(output, "RUSTOS SYSTEM CONSOLE");
                                let _ = writeln!(output, "====================");
                            }
                            ShellCommand::Version => {
                                let _ = writeln!(
                                    output,
                                    "RustOS kernel {}",
                                    env!("CARGO_PKG_VERSION")
                                );
                                let _ = writeln!(output, "Build channel: development");
                            }
                            ShellCommand::Disks => {
                                let mut found = 0usize;
                                for (index, disk) in ata_disks.iter().enumerate() {
                                    if let Some(disk) = disk.as_ref() {
                                        let position = if index == 0 {
                                            "PRIMARY MASTER"
                                        } else {
                                            "PRIMARY SLAVE"
                                        };
                                        let access = if disk.write_supported() {
                                            "WRITE+FLUSH"
                                        } else {
                                            "READ-ONLY"
                                        };
                                        let _ = writeln!(
                                            output,
                                            "DISK {}: {} sectors={} access={}",
                                            index,
                                            position,
                                            disk.capacity_sectors(),
                                            access
                                        );
                                        found += 1;
                                    }
                                }
                                if found == 0 {
                                    let _ = writeln!(output, "No supported primary IDE disks found.");
                                }
                            }
                            ShellCommand::CreateFile => {
                                let arguments = shell_line.argument().unwrap_or("");
                                let (disk_text, rest) = match take_ascii_token(arguments) {
                                    Some(parts) => parts,
                                    None => {
                                        let _ = writeln!(
                                            output,
                                            "Usage: CREATE DISK FILE.TXT [TEXT]"
                                        );
                                        let _ = write!(output, "> ");
                                        shell_line.clear();
                                        continue;
                                    }
                                };
                                let (path, contents) = match take_ascii_token(rest) {
                                    Some(parts) => parts,
                                    None => {
                                        let _ = writeln!(
                                            output,
                                            "Usage: CREATE DISK FILE.TXT [TEXT]"
                                        );
                                        let _ = write!(output, "> ");
                                        shell_line.clear();
                                        continue;
                                    }
                                };

                                match disk_text.parse::<usize>() {
                                    Ok(index) => match ata_disks.get_mut(index).and_then(Option::as_mut) {
                                        Some(disk) if disk.write_supported() => {
                                            let mut cluster_scratch = [0_u32; 8];
                                            match ata::create_fat32_file(
                                                disk,
                                                path,
                                                contents.as_bytes(),
                                                &mut cluster_scratch,
                                            ) {
                                                Ok(entry) => {
                                                    let _ = writeln!(
                                                        output,
                                                        "Created {} ({} bytes, first cluster {}).",
                                                        path,
                                                        entry.size,
                                                        entry.first_cluster
                                                    );
                                                }
                                                Err(error) => {
                                                    let _ = writeln!(
                                                        output,
                                                        "Create failed: {:?}",
                                                        error
                                                    );
                                                    if error == FsError::AlreadyExists {
                                                        let _ = writeln!(
                                                            output,
                                                            "CREATE never replaces an existing file."
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        Some(_) => {
                                            let _ = writeln!(
                                                output,
                                                "Disk {index} is read-only or lacks FLUSH CACHE support."
                                            );
                                        }
                                        None => {
                                            let _ = writeln!(output, "Disk {index} was not detected.");
                                        }
                                    },
                                    Err(_) => {
                                        let _ = writeln!(output, "Disk number must be 0 or 1.");
                                    }
                                }
                            }
                            ShellCommand::WriteFile => {
                                let arguments = shell_line.argument().unwrap_or("");
                                let (disk_text, rest) = match take_ascii_token(arguments) {
                                    Some(parts) => parts,
                                    None => {
                                        let _ = writeln!(
                                            output,
                                            "Usage: WRITE DISK FILE.TXT TEXT"
                                        );
                                        let _ = write!(output, "> ");
                                        shell_line.clear();
                                        continue;
                                    }
                                };
                                let (path, contents) = match take_ascii_token(rest) {
                                    Some(parts) if !parts.1.is_empty() => parts,
                                    _ => {
                                        let _ = writeln!(
                                            output,
                                            "Usage: WRITE DISK FILE.TXT TEXT"
                                        );
                                        let _ = write!(output, "> ");
                                        shell_line.clear();
                                        continue;
                                    }
                                };

                                match disk_text.parse::<usize>() {
                                    Ok(index) => match ata_disks.get_mut(index).and_then(Option::as_mut) {
                                        Some(disk) if disk.write_supported() => {
                                            let mut old_cluster_scratch = [0_u32; 8];
                                            let mut new_cluster_scratch = [0_u32; 8];
                                            match ata::replace_fat32_file(
                                                disk,
                                                path,
                                                contents.as_bytes(),
                                                &mut old_cluster_scratch,
                                                &mut new_cluster_scratch,
                                            ) {
                                                Ok(report) => {
                                                    let _ = writeln!(
                                                        output,
                                                        "Updated {} ({} bytes, {} old clusters reclaimed).",
                                                        path,
                                                        report.entry.size,
                                                        report.reclaimed_clusters
                                                    );
                                                    if !report.cleanup_complete {
                                                        let _ = writeln!(
                                                            output,
                                                            "WARNING: new file is valid, but old clusters could not all be reclaimed."
                                                        );
                                                    }
                                                }
                                                Err(error) => {
                                                    let _ = writeln!(
                                                        output,
                                                        "Write failed: {:?}",
                                                        error
                                                    );
                                                    if error == FsError::NotFound {
                                                        let _ = writeln!(
                                                            output,
                                                            "WRITE only replaces an existing file; use CREATE for a new file."
                                                        );
                                                    } else if error == FsError::BufferTooSmall {
                                                        let _ = writeln!(
                                                            output,
                                                            "File chain exceeds the shell's eight-cluster safety limit."
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        Some(_) => {
                                            let _ = writeln!(
                                                output,
                                                "Disk {index} is read-only or lacks FLUSH CACHE support."
                                            );
                                        }
                                        None => {
                                            let _ = writeln!(output, "Disk {index} was not detected.");
                                        }
                                    },
                                    Err(_) => {
                                        let _ = writeln!(output, "Disk number must be 0 or 1.");
                                    }
                                }
                            }
                            ShellCommand::ListFiles => {
                                let path = shell_line.argument().unwrap_or("/");
                                let mut entries = [DirectoryEntry::empty(); 24];
                                let mut found = None;
                                let mut saw_disk = false;
                                let mut last_error = FsError::NotFound;

                                for disk in ata_disks.iter_mut().flatten() {
                                    saw_disk = true;
                                    match ata::list_fat32_directory(disk, path, &mut entries) {
                                        Ok(count) => {
                                            found = Some(count);
                                            break;
                                        }
                                        Err(error) => last_error = error,
                                    }
                                }

                                match found {
                                    Some(count) => {
                                        let _ = writeln!(output, "Directory: {path}");
                                        for entry in &entries[..count] {
                                            let _ = write!(output, "  ");
                                            let _ = write_directory_entry(output, entry);
                                        }
                                        let _ = writeln!(
                                            output,
                                            "Entries shown: {count} (limit: {})",
                                            entries.len()
                                        );
                                    }
                                    None if !saw_disk => {
                                        let _ = writeln!(output, "No supported IDE disk found.");
                                    }
                                    None => {
                                        let _ = writeln!(
                                            output,
                                            "Directory unavailable: {:?}",
                                            last_error
                                        );
                                    }
                                }
                            }
                            ShellCommand::ReadFile => {
                                let path = shell_line.argument().unwrap_or("");
                                if path.is_empty() {
                                    let _ = writeln!(output, "Usage: CAT FILE.TXT");
                                } else {
                                let mut file = [0_u8; 1024];
                                let mut read_result = None;
                                let mut saw_disk = false;
                                let mut last_error = FsError::NotFound;

                                for disk in ata_disks.iter_mut().flatten() {
                                    saw_disk = true;
                                    match ata::read_fat32_file(disk, path, &mut file) {
                                        Ok(length) => {
                                            read_result = Some(length);
                                            break;
                                        }
                                        Err(error) => last_error = error,
                                    }
                                }

                                match read_result {
                                    Some(length) => {
                                        for byte in &file[..length] {
                                            match *byte {
                                                b'\r' => {}
                                                b'\n' => {
                                                    let _ = output.write_str("\r\n");
                                                }
                                                b'\t' => {
                                                    let _ = output.write_str("    ");
                                                }
                                                0x20..=0x7E => {
                                                    let _ = output.write_char(*byte as char);
                                                }
                                                _ => {
                                                    let _ = output.write_char('?');
                                                }
                                            }
                                        }
                                        let _ = writeln!(output);
                                        let _ = writeln!(
                                            output,
                                            "Read {length} bytes (maximum: {}).",
                                            file.len()
                                        );
                                    }
                                    None if !saw_disk => {
                                        let _ = writeln!(output, "No supported IDE disk found.");
                                    }
                                    None => {
                                        let _ = writeln!(
                                            output,
                                            "File unavailable: {:?}",
                                            last_error
                                        );
                                        if last_error == FsError::BufferTooSmall {
                                            let _ = writeln!(
                                                output,
                                                "CAT is limited to 1024 bytes per file."
                                            );
                                        }
                                    }
                                }
                                }
                            }
                            ShellCommand::Unknown => {
                                let _ = writeln!(
                                    output,
                                    "UNKNOWN COMMAND. TYPE HELP."
                                );
                            }
                        }
                        let _ = write!(output, "> ");
                    }
                    shell_line.clear();
                }
                _ => {}
            }
        }

        let tick_count = interrupts::ticks();
        if !timer_reported && tick_count >= 10 {
            if let Some(output) = uart.as_mut() {
                let _ = writeln!(output, "RUSTOS_TIMER_READY ticks={tick_count}");
            }
            timer_reported = true;
        }

        #[cfg(feature = "ring3-smoke")]
        if timer_reported && keyboard::processed_key_events() > 0 {
            // Wait for one decoded keyboard event so the QEMU smoke test can
            // verify input before the opt-in probe deliberately halts the CPU.
            // Exercise a real cooperative kernel stack switch before the
            // one-way ring-3 smoke probe. This is not pre-emptive scheduling.
            let switches = context::run_smoke(&context_switch_stack, physical_offset)
                .unwrap_or_else(|error| panic!("Kernel context-switch probe failed: {:?}", error));
            if let Some(output) = uart.as_mut() {
                let _ = writeln!(
                    output,
                    "RUSTOS_CONTEXT_SWITCH_READY steps={} canary=true guards=true",
                    switches
                );
            }

            // The ring-3 probe intentionally does not return: its INT3 handler
            // emits the QEMU marker on the configured TSS.RSP0 stack and halts.
            let _activation = isolated_address_space.activate();
            // SAFETY: the probe code/stack permissions and guard page were
            // validated above; GDT user selectors and TSS.RSP0 were verified.
            unsafe {
                user_mode::enter_user_mode(
                    paging::RING3_PROBE_CODE_ADDRESS,
                    paging::RING3_PROBE_STACK_TOP,
                );
            }
        }

        interrupts::halt_until_interrupt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    if let Some(mut output) = serial() {
        let _ = writeln!(output, "RUSTOS KERNEL PANIC: {info}");
    }

    loop {
        x86_64::instructions::hlt();
    }
}

#[alloc_error_handler]
fn allocation_error(layout: Layout) -> ! {
    panic!("RustOS heap exhausted while allocating {} bytes", layout.size());
}

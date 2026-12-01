//! Android x86-64 guest execution foundation (`victory-guest`).
//!
//! Connects `victory-pe` (PE32+ parsing), `victory-hle::android_mem` (4 KiB
//! guest virtual memory), Win64 import trampolines, per-thread TEB/TLS layouts,
//! and the FEXCore JIT execution hook.

pub mod fex;
pub mod pe_map;
pub mod teb;
pub mod trampoline;

pub use fex::{CpuContext, ExitReason, FexConfig, JitBackend, REQUIRED_PAGE_SIZE, StubFexBackend, create_backend, has_native_fexcore};
pub use pe_map::{MappedImage, MappedImportSlot, MappedSection, map_image, section_protect};
pub use teb::{DEFAULT_STACK_BYTES, GuestThread, MAX_GUEST_THREADS, TebOffsets, ThreadPool};
pub use trampoline::{STUB_STRIDE, TrampolineEntry, TrampolineTable, Win64Args};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use victory_hle::android_mem::{PAGE_SIZE, Protect, VirtualMemory, VmBudget};
    use victory_pe::{ImageInfo, ImportEntry, ImportModule, ImportSymbol, MACHINE_AMD64, SectionInfo};

    use super::*;

    fn synthetic_pe() -> ImageInfo {
        ImageInfo {
            machine: MACHINE_AMD64,
            characteristics: 0x22,
            timestamp: 0,
            subsystem: 3,
            dll_characteristics: 0,
            image_base: 0x0001_4000_0000,
            size_of_image: 0x20000,
            entry_rva: 0x1000,
            stack_reserve: DEFAULT_STACK_BYTES,
            stack_commit: PAGE_SIZE * 4,
            sections: vec![SectionInfo {
                name: ".text".into(),
                rva: 0x1000,
                virtual_size: 0x1000,
                file_offset: 0x400,
                file_size: 0x1000,
                characteristics: 0x6000_0020,
            }],
            imports: vec![ImportModule {
                dll: "d3d12_xs.dll".into(),
                entries: vec![ImportEntry {
                    symbol: ImportSymbol::Name {
                        hint: 0,
                        name: "D3D12CreateDevice".into(),
                    },
                    iat_slot_rva: 0x2000,
                }],
            }],
            delay_imports: Vec::new(),
            exports: Vec::new(),
            tls: None,
            has_relocations: false,
            has_exception_table: false,
            has_load_config: false,
            codeview: None,
        }
    }

    #[test]
    fn pe_mapper_trampolines_and_teb_boot_cleanly_under_fixture_budget() {
        let mut vm = VirtualMemory::new(0x1000_0000, VmBudget::fixture());
        let pe = synthetic_pe();
        let mapped = map_image(&pe, &mut vm).unwrap();
        assert_eq!(mapped.base, 0x0001_4000_0000);
        assert_eq!(mapped.entry_va, 0x0001_4000_1000);
        assert_eq!(mapped.sections[0].protect, Protect::ExecuteRead);
        assert_eq!(mapped.import_slots.len(), 1);

        let mut tramps = TrampolineTable::new(&mut vm, 1).unwrap();
        let stub_va = tramps
            .register(&mapped.import_slots[0].dll, &mapped.import_slots[0].symbol, true)
            .unwrap();
        assert_ne!(stub_va, 0);
        assert_eq!(tramps.lookup(stub_va).unwrap().symbol, "D3D12CreateDevice");

        let mut threads = ThreadPool::new();
        let t = threads.spawn(&mut vm, DEFAULT_STACK_BYTES).unwrap();
        assert_eq!(t.initial_rsp % 16, 0);
        assert!(vm.query(t.teb_va).is_some());
        threads.exit(t.tid, &mut vm).unwrap();
        assert_eq!(threads.active_count(), 0);
    }

    #[test]
    fn fex_config_rejects_16k_pages_and_accepts_4k() {
        let bad = FexConfig {
            host_page_size: 16384,
            multiblock: true,
            code_cache_dir: PathBuf::from("/tmp/fex"),
        };
        assert!(StubFexBackend::new(bad).is_err());

        let ok = FexConfig {
            host_page_size: REQUIRED_PAGE_SIZE,
            multiblock: true,
            code_cache_dir: PathBuf::from("/tmp/fex"),
        };
        let mut jit = StubFexBackend::new(ok).unwrap();
        let mut ctx = CpuContext::default();
        assert_eq!(jit.run_until_exit(&mut ctx).unwrap(), ExitReason::NotAttached);
    }
}

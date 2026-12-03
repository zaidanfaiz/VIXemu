//! Android x86-64 guest execution foundation (`victory-guest`).
//!
//! Connects `victory-pe` (PE32+ parsing), `victory-hle::android_mem` (4 KiB
//! guest virtual memory), Win64 import trampolines, per-thread TEB/TLS layouts,
//! built-in x86-64 PE32+ self-test, and the FEXCore JIT execution bridge.

pub mod fex;
pub mod pe_map;
pub mod selftest;
pub mod teb;
pub mod trampoline;

pub use fex::{
    CpuContext, ExitReason, FexConfig, HleStep, JitBackend, REQUIRED_PAGE_SIZE, StubFexBackend,
    create_backend, has_native_fexcore, register_probe,
};
pub use pe_map::{
    LoadedTls, MappedImage, MappedImportSlot, MappedSection, load_image_bytes, load_tls_template,
    map_image, section_protect,
};
pub use selftest::build_selftest_pe;
pub use teb::{DEFAULT_STACK_BYTES, GuestThread, MAX_GUEST_THREADS, StaticTlsTemplate, TebOffsets, ThreadPool};
pub use trampoline::{STUB_STRIDE, TrampolineEntry, TrampolineTable, Win64Args, encode_stub};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use victory_gpu::vulkan::Budget;
    use victory_hle::android_dispatch::{HleCallArgs, HleDispatcher, HleOutcome};
    use victory_hle::android_io::IoBudget;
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
        tramps.emit_stubs(&mut vm).unwrap();
        assert_ne!(stub_va, 0);
        assert_eq!(tramps.lookup(stub_va).unwrap().symbol, "D3D12CreateDevice");
        let mut stub_bytes = [0u8; 16];
        vm.read_bytes(stub_va, &mut stub_bytes).unwrap();
        assert_eq!(stub_bytes, encode_stub(0));

        let mut threads = ThreadPool::new();
        let t = threads.spawn(&mut vm, DEFAULT_STACK_BYTES).unwrap();
        assert_eq!(t.initial_rsp % 16, 0);
        assert_eq!(vm.read_u64(t.teb_va + TebOffsets::SELF_PTR).unwrap(), t.teb_va);
        assert_eq!(vm.read_u64(t.teb_va + TebOffsets::THREAD_ID).unwrap(), u64::from(t.tid));
        threads.exit(t.tid, &mut vm).unwrap();
        assert_eq!(threads.active_count(), 0);
    }

    #[test]
    fn selftest_pe_parses_loads_patches_iat_and_dispatches_hle() {
        let bytes = build_selftest_pe();
        let info = ImageInfo::parse(&bytes).expect("selftest PE32+ must parse cleanly");
        assert_eq!(info.entry_rva, 0x1000);
        assert_eq!(info.imports.len(), 1);
        assert_eq!(info.imports[0].entries.len(), 3);

        let mut hle = HleDispatcher::new(VmBudget::fixture(), IoBudget::fixture(), Budget::fixture());
        let mapped = map_image(&info, &mut hle.vm).unwrap();
        let mut tramps = TrampolineTable::new(&mut hle.vm, 1).unwrap();
        for slot in &mapped.import_slots {
            tramps.register(&slot.dll, &slot.symbol, true).unwrap();
        }
        tramps.emit_stubs(&mut hle.vm).unwrap();

        let (_relocs, patched) = load_image_bytes(&bytes, &mapped, &mut hle.vm, &tramps).unwrap();
        assert_eq!(patched, 3);

        // Verify entry instruction bytes copied into guest memory (`sub rsp, 0x28`).
        let mut entry_bytes = [0u8; 4];
        hle.vm.read_bytes(mapped.entry_va, &mut entry_bytes).unwrap();
        assert_eq!(entry_bytes, [0x48, 0x83, 0xEC, 0x28]);

        // Verify IAT slot 0 points to trampoline 0 and dispatches GetCurrentThreadId.
        let iat0_va = hle.vm.read_u64(mapped.import_slots[0].iat_va).unwrap();
        let entry0 = tramps.lookup(iat0_va).unwrap();
        assert_eq!(entry0.symbol, "GetCurrentThreadId");
        assert_eq!(
            hle.dispatch(&entry0.dll, &entry0.symbol, HleCallArgs::default()),
            HleOutcome::Return(1)
        );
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

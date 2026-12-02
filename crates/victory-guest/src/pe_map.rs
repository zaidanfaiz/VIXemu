//! 4 KiB PE32+ (x86-64) image layout mapper and loader for Android guest address space.

use anyhow::{Result, bail};
use victory_hle::android_mem::{ALLOC_GRANULARITY, PAGE_SIZE, Protect, VirtualMemory};
use victory_pe::{ImageInfo, MACHINE_AMD64};

use crate::teb::StaticTlsTemplate;
use crate::trampoline::TrampolineTable;

const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
const IMAGE_REL_BASED_DIR64: u16 = 10;

/// One mapped PE section inside the guest virtual address space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedSection {
    pub name: String,
    pub va: u64,
    pub virtual_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub protect: Protect,
}

/// One IAT slot requiring an import trampoline address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedImportSlot {
    pub dll: String,
    pub symbol: String,
    pub iat_va: u64,
}

/// Result of reserving and committing an Xbox Series PE32+ image in guest VA.
#[derive(Clone, Debug)]
pub struct MappedImage {
    pub base: u64,
    pub preferred_base: u64,
    pub size: u64,
    pub entry_va: u64,
    pub tls_directory_va: Option<u64>,
    pub sections: Vec<MappedSection>,
    pub import_slots: Vec<MappedImportSlot>,
}

/// Maps PE section characteristic flags to [`Protect`].
pub fn section_protect(characteristics: u32) -> Protect {
    let x = characteristics & IMAGE_SCN_MEM_EXECUTE != 0;
    let r = characteristics & IMAGE_SCN_MEM_READ != 0;
    let w = characteristics & IMAGE_SCN_MEM_WRITE != 0;
    match (x, w, r) {
        (true, true, _) => Protect::ExecuteReadWrite,
        (true, false, _) => Protect::ExecuteRead,
        (false, true, _) => Protect::ReadWrite,
        (false, false, true) => Protect::ReadOnly,
        (false, false, false) => Protect::NoAccess,
    }
}

/// Reserves and commits `info` inside `vm` using 4 KiB pages, preferring
/// `info.image_base` when 64 KiB aligned and available.
pub fn map_image(info: &ImageInfo, vm: &mut VirtualMemory) -> Result<MappedImage> {
    if info.machine != MACHINE_AMD64 {
        bail!(
            "unsupported PE machine {:#x}; expected x86-64 ({:#x})",
            info.machine,
            MACHINE_AMD64
        );
    }
    if info.size_of_image == 0 {
        bail!("PE image has zero SizeOfImage");
    }

    let size = u64::from(info.size_of_image);
    let preferred = if info.image_base >= ALLOC_GRANULARITY && info.image_base % ALLOC_GRANULARITY == 0 {
        Some(info.image_base)
    } else {
        None
    };

    let base = match vm.reserve(preferred, size, Protect::ReadWrite) {
        Ok(addr) => addr,
        Err(_) if preferred.is_some() => vm.reserve(None, size, Protect::ReadWrite)?,
        Err(err) => return Err(err.into()),
    };
    vm.commit(base, size, Protect::ReadWrite)?;

    let mut sections = Vec::with_capacity(info.sections.len());
    for sec in &info.sections {
        let va = base
            .checked_add(u64::from(sec.rva))
            .ok_or_else(|| anyhow::anyhow!("section {} VA overflow", sec.name))?;
        let protect = section_protect(sec.characteristics);
        sections.push(MappedSection {
            name: sec.name.clone(),
            va,
            virtual_size: sec.virtual_size.max(PAGE_SIZE as u32),
            file_offset: sec.file_offset,
            file_size: sec.file_size,
            protect,
        });
    }

    let mut import_slots = Vec::new();
    for module in &info.imports {
        for entry in &module.entries {
            import_slots.push(MappedImportSlot {
                dll: module.dll.clone(),
                symbol: entry.symbol.to_string(),
                iat_va: base + u64::from(entry.iat_slot_rva),
            });
        }
    }

    let entry_va = base + u64::from(info.entry_rva);
    let tls_directory_va = info
        .tls
        .as_ref()
        .map(|tls| base + u64::from(tls.directory_rva));

    Ok(MappedImage {
        base,
        preferred_base: info.image_base,
        size,
        entry_va,
        tls_directory_va,
        sections,
        import_slots,
    })
}

/// Copies PE32+ headers and sections into committed guest memory, applies
/// `IMAGE_REL_BASED_DIR64` base relocations if rebased, patches every IAT slot
/// with its non-null trampoline stub VA, and enables executable protection.
///
/// Returns `(relocations_applied, iat_slots_patched)`.
pub fn load_image_bytes(
    pe_bytes: &[u8],
    mapped: &MappedImage,
    vm: &mut VirtualMemory,
    trampolines: &TrampolineTable,
) -> Result<(usize, usize)> {
    // 1. Copy PE headers (up to first section raw offset or 4 KiB).
    let header_len = mapped
        .sections
        .iter()
        .filter(|s| s.file_offset > 0)
        .map(|s| s.file_offset as usize)
        .min()
        .unwrap_or(0x400)
        .min(pe_bytes.len())
        .min(PAGE_SIZE as usize);
    if header_len > 0 {
        vm.write_bytes(mapped.base, &pe_bytes[..header_len])?;
    }

    // 2. Copy raw section bytes into mapped VAs.
    for sec in &mapped.sections {
        let start = sec.file_offset as usize;
        let len = sec.file_size as usize;
        if len == 0 || start >= pe_bytes.len() {
            continue;
        }
        let end = start.saturating_add(len).min(pe_bytes.len());
        vm.write_bytes(sec.va, &pe_bytes[start..end])?;
    }

    // 3. Apply DIR64 base relocations if loaded at a different base than preferred.
    let mut relocs_applied = 0usize;
    let delta = mapped.base.wrapping_sub(mapped.preferred_base);
    if delta != 0
        && let Some((reloc_rva, reloc_size)) = parse_basereloc_dir(pe_bytes)
        && reloc_rva > 0
        && reloc_size >= 8
    {
        let mut cursor = 0u64;
        while cursor + 8 <= u64::from(reloc_size) {
            let block_va = mapped.base + u64::from(reloc_rva) + cursor;
            let page_rva = vm.read_u32(block_va)?;
            let block_size = vm.read_u32(block_va + 4)?;
            if block_size < 8 {
                break;
            }
            let entry_count = (block_size - 8) / 2;
            for i in 0..entry_count {
                let mut eb = [0u8; 2];
                vm.read_bytes(block_va + 8 + u64::from(i) * 2, &mut eb)?;
                let entry = u16::from_le_bytes(eb);
                let kind = entry >> 12;
                let off = u64::from(entry & 0x0FFF);
                if kind == IMAGE_REL_BASED_DIR64 {
                    let target_va = mapped.base + u64::from(page_rva) + off;
                    let orig = vm.read_u64(target_va)?;
                    vm.write_u64(target_va, orig.wrapping_add(delta))?;
                    relocs_applied += 1;
                }
            }
            cursor += u64::from(block_size);
        }
    }

    // 4. Patch IAT entries with live trampoline stub VAs.
    let mut iat_patched = 0usize;
    for slot in &mapped.import_slots {
        if let Some(stub_va) = trampolines.lookup_va(&slot.dll, &slot.symbol) {
            vm.write_u64(slot.iat_va, stub_va)?;
            iat_patched += 1;
        }
    }

    // 5. Mark the image RWX so .text executes and .data/IAT remain writable.
    let _ = vm.protect(mapped.base, Protect::ExecuteReadWrite)?;
    Ok((relocs_applied, iat_patched))
}

fn parse_basereloc_dir(pe_bytes: &[u8]) -> Option<(u32, u32)> {
    if pe_bytes.len() < 0x40 || &pe_bytes[0..2] != b"MZ" {
        return None;
    }
    let lfanew = u32::from_le_bytes(pe_bytes[0x3C..0x40].try_into().ok()?) as usize;
    let opt = lfanew.checked_add(24)?;
    // PE32+ DataDirectory[5] (Base Relocation Table) starts at opt + 112 + 5 * 8 = opt + 152.
    let dir = opt.checked_add(152)?;
    if dir + 8 > pe_bytes.len() {
        return None;
    }
    let rva = u32::from_le_bytes(pe_bytes[dir..dir + 4].try_into().ok()?);
    let size = u32::from_le_bytes(pe_bytes[dir + 4..dir + 8].try_into().ok()?);
    Some((rva, size))
}

/// Parsed `IMAGE_TLS_DIRECTORY64` metadata and static TLS template from a mapped PE32+ image.
#[derive(Clone, Debug, Default)]
pub struct LoadedTls {
    pub directory_va: u64,
    pub start_va: u64,
    pub end_va: u64,
    pub index_va: u64,
    pub callbacks_va: u64,
    pub zero_fill: u32,
    pub template: StaticTlsTemplate,
}

/// Reads `IMAGE_TLS_DIRECTORY64` from the loaded & relocated PE image in `vm`,
/// initializes `*_tls_index = 0`, and returns the static TLS template to copy
/// into every guest thread's slot-0 TLS block.
pub fn load_tls_template(mapped: &MappedImage, vm: &mut VirtualMemory) -> Result<Option<LoadedTls>> {
    let Some(dir_va) = mapped.tls_directory_va else {
        return Ok(None);
    };
    let start_va = vm.read_u64(dir_va)?;
    let end_va = vm.read_u64(dir_va + 0x08)?;
    let index_va = vm.read_u64(dir_va + 0x10)?;
    let callbacks_va = vm.read_u64(dir_va + 0x18)?;
    let zero_fill = vm.read_u32(dir_va + 0x20)?;

    if index_va != 0 {
        let _ = vm.write_u32(index_va, 0);
    }

    let mut raw_data = Vec::new();
    if end_va > start_va {
        let len = end_va - start_va;
        if len <= 16 * 1024 * 1024 {
            raw_data.resize(len as usize, 0);
            vm.read_bytes(start_va, &mut raw_data)?;
        }
    }

    Ok(Some(LoadedTls {
        directory_va: dir_va,
        start_va,
        end_va,
        index_va,
        callbacks_va,
        zero_fill,
        template: StaticTlsTemplate {
            raw_data,
            zero_fill: zero_fill as usize,
        },
    }))
}

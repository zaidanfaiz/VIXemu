//! 4 KiB PE32+ (x86-64) image layout mapper for Android guest address space.

use anyhow::{Result, bail};
use victory_hle::android_mem::{ALLOC_GRANULARITY, PAGE_SIZE, Protect, VirtualMemory};
use victory_pe::{ImageInfo, MACHINE_AMD64};

const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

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
        size,
        entry_va,
        tls_directory_va,
        sections,
        import_slots,
    })
}

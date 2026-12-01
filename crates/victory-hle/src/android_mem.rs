//! 4 KiB page-aligned guest virtual memory manager for Android HLE.
//!
//! Models Xbox / Win32 `VirtualAlloc` (`MEM_RESERVE`, `MEM_COMMIT`),
//! `VirtualFree` (`MEM_DECOMMIT`, `MEM_RELEASE`), and `VirtualProtect` under an
//! explicit [`VmBudget`] so guest allocations stay strictly bounded on a 16 GB
//! shared-memory Android device with 4 KiB kernel pages.
//!
//! On Android (`target_os = "android"`), regions are backed by real OS `mmap` /
//! `mprotect` / `munmap` pages so FEXCore executes directly out of guest VA
//! space. On desktop test hosts, committed regions are backed by an in-process
//! byte buffer so unit tests validate PE loading, relocations, IAT patching,
//! and TEB initialization without touching host virtual memory.

use std::collections::BTreeMap;
use std::io::{self, Error, ErrorKind};

/// 4 KiB kernel page size required by FEXCore and mobile HLE.
pub const PAGE_SIZE: u64 = 4096;

/// 64 KiB allocation granularity used by Win32 / Xbox `VirtualAlloc`.
pub const ALLOC_GRANULARITY: u64 = 65_536;

#[cfg(target_os = "android")]
mod os_mem {
    use std::ffi::c_void;
    use std::io::{self, Error};

    use super::Protect;

    const PROT_NONE: i32 = 0x0;
    const PROT_READ: i32 = 0x1;
    const PROT_WRITE: i32 = 0x2;
    const PROT_EXEC: i32 = 0x4;

    const MAP_PRIVATE: i32 = 0x02;
    const MAP_ANONYMOUS: i32 = 0x20;
    const MAP_FIXED_NOREPLACE: i32 = 0x10_0000;

    unsafe extern "C" {
        fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        fn mprotect(addr: *mut c_void, length: usize, prot: i32) -> i32;
        fn munmap(addr: *mut c_void, length: usize) -> i32;
    }

    pub fn to_prot(p: Protect) -> i32 {
        match p {
            Protect::NoAccess => PROT_NONE,
            Protect::ReadOnly => PROT_READ,
            Protect::ReadWrite => PROT_READ | PROT_WRITE,
            Protect::ExecuteRead => PROT_READ | PROT_EXEC,
            Protect::ExecuteReadWrite => PROT_READ | PROT_WRITE | PROT_EXEC,
        }
    }

    pub fn reserve(preferred: Option<u64>, size: u64) -> io::Result<u64> {
        let len = usize::try_from(size)
            .map_err(|_| Error::new(io::ErrorKind::InvalidInput, "mmap size overflow"))?;
        let map_failed = usize::MAX as *mut c_void;
        if let Some(addr) = preferred {
            let ptr = unsafe {
                mmap(
                    addr as *mut c_void,
                    len,
                    PROT_NONE,
                    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE,
                    -1,
                    0,
                )
            };
            if ptr != map_failed && (ptr as u64) == addr {
                return Ok(addr);
            }
            if ptr != map_failed {
                let _ = unsafe { munmap(ptr, len) };
            }
            return Err(Error::last_os_error());
        }
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_NONE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == map_failed {
            return Err(Error::last_os_error());
        }
        Ok(ptr as u64)
    }

    pub fn protect(base: u64, size: u64, prot: Protect) -> io::Result<()> {
        let len = usize::try_from(size)
            .map_err(|_| Error::new(io::ErrorKind::InvalidInput, "mprotect size overflow"))?;
        let rc = unsafe { mprotect(base as *mut c_void, len, to_prot(prot)) };
        if rc != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    pub fn release(base: u64, size: u64) {
        if let Ok(len) = usize::try_from(size) {
            let _ = unsafe { munmap(base as *mut c_void, len) };
        }
    }
}

/// Explicit virtual memory ceilings preventing runaway guest commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmBudget {
    pub max_reserve_bytes: u64,
    pub max_commit_bytes: u64,
    pub max_regions: usize,
}

impl VmBudget {
    /// Lightweight ceiling for unit tests and synthetic fixtures.
    pub const fn fixture() -> Self {
        Self {
            max_reserve_bytes: 64 * 1024 * 1024,
            max_commit_bytes: 16 * 1024 * 1024,
            max_regions: 128,
        }
    }

    /// Strict mobile ceiling for a 16 GB shared-memory Android phone.
    pub const fn phone() -> Self {
        Self {
            max_reserve_bytes: 128 * 1024 * 1024 * 1024,
            max_commit_bytes: 10 * 1024 * 1024 * 1024,
            max_regions: 8192,
        }
    }
}

/// Page protection flags mapped from Win32 `PAGE_*` constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protect {
    NoAccess,
    ReadOnly,
    ReadWrite,
    ExecuteRead,
    ExecuteReadWrite,
}

impl Protect {
    /// Converts Win32 `PAGE_*` flags to [`Protect`].
    pub const fn from_win32(flags: u32) -> Self {
        match flags & 0xFF {
            0x01 => Self::NoAccess,
            0x02 => Self::ReadOnly,
            0x04 | 0x08 => Self::ReadWrite,
            0x10 | 0x20 => Self::ExecuteRead,
            0x40 | 0x80 => Self::ExecuteReadWrite,
            _ => Self::ReadWrite,
        }
    }

    /// Converts [`Protect`] back to Win32 `PAGE_*` flags.
    pub const fn to_win32(self) -> u32 {
        match self {
            Self::NoAccess => 0x01,
            Self::ReadOnly => 0x02,
            Self::ReadWrite => 0x04,
            Self::ExecuteRead => 0x20,
            Self::ExecuteReadWrite => 0x40,
        }
    }
}

/// Reservation / commit state of a tracked virtual memory region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionState {
    Reserved,
    Committed,
}

/// Metadata for one reserved guest virtual address range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmRegion {
    pub base: u64,
    pub size: u64,
    pub committed: u64,
    pub state: RegionState,
    pub protect: Protect,
}

impl VmRegion {
    pub fn end(&self) -> u64 {
        self.base.saturating_add(self.size)
    }

    pub fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.end()
    }
}

/// Rounds `value` up to a multiple of `align` (power of two).
pub fn align_up(value: u64, align: u64) -> io::Result<u64> {
    if align == 0 || !align.is_power_of_two() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("alignment {align} must be a non-zero power of two"),
        ));
    }
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|v| v & !mask)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "align_up overflow"))
}

/// Tracks guest virtual address reservations, committed byte counts, and page
/// protections within a strict [`VmBudget`].
pub struct VirtualMemory {
    budget: VmBudget,
    next_hint: u64,
    reserved_bytes: u64,
    committed_bytes: u64,
    regions: BTreeMap<u64, VmRegion>,
    #[cfg(not(target_os = "android"))]
    backing: BTreeMap<u64, Vec<u8>>,
}

impl VirtualMemory {
    /// Creates a virtual memory table starting automatic placements at
    /// `base_hint` (rounded up to 64 KiB, minimum `0x0001_0000`).
    pub fn new(base_hint: u64, budget: VmBudget) -> Self {
        let clamped = base_hint.max(ALLOC_GRANULARITY);
        let hint = align_up(clamped, ALLOC_GRANULARITY).unwrap_or(ALLOC_GRANULARITY);
        Self {
            budget,
            next_hint: hint,
            reserved_bytes: 0,
            committed_bytes: 0,
            regions: BTreeMap::new(),
            #[cfg(not(target_os = "android"))]
            backing: BTreeMap::new(),
        }
    }

    pub fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    pub fn committed_bytes(&self) -> u64 {
        self.committed_bytes
    }

    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        if let Some((_, prev)) = self.regions.range(..=start).next_back()
            && prev.end() > start
        {
            return true;
        }
        if let Some((&next_base, _)) = self.regions.range(start..).next()
            && next_base < end
        {
            return true;
        }
        false
    }

    fn find_free_base(&self, size: u64) -> io::Result<u64> {
        let mut candidate = self.next_hint;
        loop {
            let end = candidate
                .checked_add(size)
                .ok_or_else(|| Error::new(ErrorKind::OutOfMemory, "guest VA space exhausted"))?;
            if !self.overlaps(candidate, end) {
                return Ok(candidate);
            }
            if let Some((_, prev)) = self.regions.range(..=candidate).next_back()
                && prev.end() > candidate
            {
                candidate = align_up(prev.end(), ALLOC_GRANULARITY)?;
                continue;
            }
            if let Some((_, next)) = self.regions.range(candidate..).next() {
                candidate = align_up(next.end(), ALLOC_GRANULARITY)?;
            } else {
                return Err(Error::new(ErrorKind::OutOfMemory, "guest VA space exhausted"));
            }
        }
    }

    /// Reserves a 4 KiB-page-aligned region (`MEM_RESERVE`), optionally at
    /// `preferred_base` (which must be non-zero and 64 KiB aligned).
    pub fn reserve(
        &mut self,
        preferred_base: Option<u64>,
        size: u64,
        protect: Protect,
    ) -> io::Result<u64> {
        if size == 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "reserve size must be non-zero"));
        }
        if self.regions.len() >= self.budget.max_regions {
            return Err(Error::new(
                ErrorKind::OutOfMemory,
                format!("region limit reached ({})", self.budget.max_regions),
            ));
        }
        let aligned_size = align_up(size, PAGE_SIZE)?;
        let next_reserved = self
            .reserved_bytes
            .checked_add(aligned_size)
            .ok_or_else(|| Error::new(ErrorKind::OutOfMemory, "reserved byte counter overflow"))?;
        if next_reserved > self.budget.max_reserve_bytes {
            return Err(Error::new(
                ErrorKind::OutOfMemory,
                format!(
                    "reserve of {aligned_size} bytes exceeds max_reserve_bytes ({})",
                    self.budget.max_reserve_bytes
                ),
            ));
        }

        let base = match preferred_base {
            Some(0) => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "null address is never a valid guest mapping base",
                ));
            }
            Some(addr) => {
                if addr % ALLOC_GRANULARITY != 0 {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        format!("preferred base {addr:#x} is not 64 KiB aligned"),
                    ));
                }
                let end = addr
                    .checked_add(aligned_size)
                    .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "address range overflow"))?;
                if self.overlaps(addr, end) {
                    return Err(Error::new(
                        ErrorKind::AlreadyExists,
                        format!("preferred range {addr:#x}..{end:#x} overlaps an existing region"),
                    ));
                }
                #[cfg(target_os = "android")]
                {
                    os_mem::reserve(Some(addr), aligned_size)?
                }
                #[cfg(not(target_os = "android"))]
                {
                    addr
                }
            }
            None => {
                #[cfg(target_os = "android")]
                {
                    let hint = self.find_free_base(aligned_size).ok();
                    if let Some(candidate) = hint
                        && let Ok(mapped) = os_mem::reserve(Some(candidate), aligned_size)
                    {
                        mapped
                    } else {
                        os_mem::reserve(None, aligned_size)?
                    }
                }
                #[cfg(not(target_os = "android"))]
                {
                    self.find_free_base(aligned_size)?
                }
            }
        };

        self.regions.insert(
            base,
            VmRegion {
                base,
                size: aligned_size,
                committed: 0,
                state: RegionState::Reserved,
                protect,
            },
        );
        self.reserved_bytes = next_reserved;
        if preferred_base.is_none()
            && let Ok(next) = align_up(base.saturating_add(aligned_size), ALLOC_GRANULARITY)
        {
            self.next_hint = next;
        }
        Ok(base)
    }

    /// Commits `size` bytes within an existing reserved region (`MEM_COMMIT`).
    pub fn commit(&mut self, addr: u64, size: u64, protect: Protect) -> io::Result<()> {
        if addr == 0 || size == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "commit address and size must be non-zero",
            ));
        }
        let aligned_size = align_up(size, PAGE_SIZE)?;
        let Some((&base, region)) = self.regions.range_mut(..=addr).next_back() else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("no reserved region contains {addr:#x}"),
            ));
        };
        let req_end = addr
            .checked_add(aligned_size)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "commit end overflow"))?;
        if req_end > region.end() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "commit range {addr:#x}..{req_end:#x} exceeds region {base:#x}..{:#x}",
                    region.end()
                ),
            ));
        }
        let new_region_commit = region.committed.max((req_end - base).min(region.size));
        let delta = new_region_commit.saturating_sub(region.committed);
        let next_total_commit = self
            .committed_bytes
            .checked_add(delta)
            .ok_or_else(|| Error::new(ErrorKind::OutOfMemory, "commit counter overflow"))?;
        if next_total_commit > self.budget.max_commit_bytes {
            return Err(Error::new(
                ErrorKind::OutOfMemory,
                format!(
                    "commit delta {delta} bytes exceeds max_commit_bytes ({})",
                    self.budget.max_commit_bytes
                ),
            ));
        }

        #[cfg(target_os = "android")]
        os_mem::protect(base, new_region_commit, protect)?;

        #[cfg(not(target_os = "android"))]
        {
            let target_len = usize::try_from(new_region_commit)
                .map_err(|_| Error::new(ErrorKind::OutOfMemory, "backing size overflow"))?;
            let buf = self.backing.entry(base).or_default();
            if buf.len() < target_len {
                buf.resize(target_len, 0);
            }
        }

        region.committed = new_region_commit;
        region.state = RegionState::Committed;
        region.protect = protect;
        self.committed_bytes = next_total_commit;
        Ok(())
    }

    /// Decommits pages within a region (`MEM_DECOMMIT`), keeping the VA range
    /// reserved.
    pub fn decommit(&mut self, base: u64) -> io::Result<()> {
        let Some(region) = self.regions.get_mut(&base) else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("no region with base {base:#x}"),
            ));
        };
        #[cfg(target_os = "android")]
        if region.committed > 0 {
            os_mem::protect(base, region.size, Protect::NoAccess)?;
        }
        #[cfg(not(target_os = "android"))]
        {
            self.backing.remove(&base);
        }
        self.committed_bytes = self.committed_bytes.saturating_sub(region.committed);
        region.committed = 0;
        region.state = RegionState::Reserved;
        Ok(())
    }

    /// Releases a reserved region (`MEM_RELEASE`) and returns all reserved and
    /// committed bytes to the budget.
    pub fn release(&mut self, base: u64) -> io::Result<()> {
        let Some(region) = self.regions.remove(&base) else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("no region with base {base:#x}"),
            ));
        };
        #[cfg(target_os = "android")]
        os_mem::release(region.base, region.size);
        #[cfg(not(target_os = "android"))]
        {
            self.backing.remove(&base);
        }
        self.reserved_bytes = self.reserved_bytes.saturating_sub(region.size);
        self.committed_bytes = self.committed_bytes.saturating_sub(region.committed);
        Ok(())
    }

    /// Updates protection on the region containing `addr` and returns the
    /// previous protection.
    pub fn protect(&mut self, addr: u64, protect: Protect) -> io::Result<Protect> {
        let Some((_, region)) = self.regions.range_mut(..=addr).next_back() else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("no region contains {addr:#x}"),
            ));
        };
        if !region.contains(addr) {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("address {addr:#x} is unmapped"),
            ));
        }
        #[cfg(target_os = "android")]
        if region.committed > 0 {
            os_mem::protect(region.base, region.committed, protect)?;
        }
        let prev = region.protect;
        region.protect = protect;
        Ok(prev)
    }

    /// Queries the region containing `addr`, returning `None` for null or
    /// unmapped pointers.
    pub fn query(&self, addr: u64) -> Option<&VmRegion> {
        if addr == 0 {
            return None;
        }
        let (_, region) = self.regions.range(..=addr).next_back()?;
        region.contains(addr).then_some(region)
    }

    /// Writes `data` into a committed guest address range.
    pub fn write_bytes(&mut self, addr: u64, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let len = data.len() as u64;
        let end = addr
            .checked_add(len)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "write range overflow"))?;
        let Some((&base, region)) = self.regions.range(..=addr).next_back() else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("write address {addr:#x} is unmapped"),
            ));
        };
        if region.state != RegionState::Committed || end > base + region.committed {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                format!("write range {addr:#x}..{end:#x} is not committed"),
            ));
        }

        #[cfg(target_os = "android")]
        {
            let prev = region.protect;
            let needs_rw = matches!(prev, Protect::NoAccess | Protect::ReadOnly | Protect::ExecuteRead);
            if needs_rw {
                os_mem::protect(base, region.committed, Protect::ReadWrite)?;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), addr as *mut u8, data.len());
            }
            if needs_rw {
                os_mem::protect(base, region.committed, prev)?;
            }
            Ok(())
        }

        #[cfg(not(target_os = "android"))]
        {
            let offset = (addr - base) as usize;
            let buf = self
                .backing
                .get_mut(&base)
                .ok_or_else(|| Error::new(ErrorKind::NotFound, "missing backing buffer"))?;
            buf[offset..offset + data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    /// Reads bytes from a committed guest address range into `out`.
    pub fn read_bytes(&self, addr: u64, out: &mut [u8]) -> io::Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        let len = out.len() as u64;
        let end = addr
            .checked_add(len)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "read range overflow"))?;
        let Some((&base, region)) = self.regions.range(..=addr).next_back() else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("read address {addr:#x} is unmapped"),
            ));
        };
        if region.state != RegionState::Committed || end > base + region.committed {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                format!("read range {addr:#x}..{end:#x} is not committed"),
            ));
        }

        #[cfg(target_os = "android")]
        {
            unsafe {
                std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), out.len());
            }
            Ok(())
        }

        #[cfg(not(target_os = "android"))]
        {
            let offset = (addr - base) as usize;
            let buf = self
                .backing
                .get(&base)
                .ok_or_else(|| Error::new(ErrorKind::NotFound, "missing backing buffer"))?;
            out.copy_from_slice(&buf[offset..offset + out.len()]);
            Ok(())
        }
    }

    pub fn write_u64(&mut self, addr: u64, value: u64) -> io::Result<()> {
        self.write_bytes(addr, &value.to_le_bytes())
    }

    pub fn read_u64(&self, addr: u64) -> io::Result<u64> {
        let mut buf = [0u8; 8];
        self.read_bytes(addr, &mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    pub fn write_u32(&mut self, addr: u64, value: u32) -> io::Result<()> {
        self.write_bytes(addr, &value.to_le_bytes())
    }

    pub fn read_u32(&self, addr: u64) -> io::Result<u32> {
        let mut buf = [0u8; 4];
        self.read_bytes(addr, &mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    /// Reads a NUL-terminated UTF-16LE string from guest memory (capped at `max_chars`).
    pub fn read_utf16_z(&self, addr: u64, max_chars: usize) -> io::Result<String> {
        let mut units = Vec::new();
        for i in 0..max_chars {
            let mut b = [0u8; 2];
            self.read_bytes(addr + (i as u64) * 2, &mut b)?;
            let ch = u16::from_le_bytes(b);
            if ch == 0 {
                break;
            }
            units.push(ch);
        }
        Ok(String::from_utf16_lossy(&units))
    }
}

#[cfg(target_os = "android")]
impl Drop for VirtualMemory {
    fn drop(&mut self) {
        for region in self.regions.values() {
            os_mem::release(region.base, region.size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ALLOC_GRANULARITY, PAGE_SIZE, Protect, RegionState, VirtualMemory, VmBudget};

    #[test]
    fn reserve_commit_decommit_release_tracks_budgets_and_alignment() {
        let mut vm = VirtualMemory::new(0x1000_0000, VmBudget::fixture());
        let base = vm.reserve(None, 5000, Protect::ReadWrite).unwrap();
        assert_eq!(base % ALLOC_GRANULARITY, 0);
        assert_eq!(vm.reserved_bytes(), PAGE_SIZE * 2);
        assert_eq!(vm.committed_bytes(), 0);

        vm.commit(base, PAGE_SIZE, Protect::ReadWrite).unwrap();
        assert_eq!(vm.committed_bytes(), PAGE_SIZE);
        let region = vm.query(base + 128).unwrap();
        assert_eq!(region.state, RegionState::Committed);

        vm.write_u64(base + 16, 0xDEAD_BEEF_CAFE_BABE).unwrap();
        assert_eq!(vm.read_u64(base + 16).unwrap(), 0xDEAD_BEEF_CAFE_BABE);

        let prev = vm.protect(base, Protect::ExecuteRead).unwrap();
        assert_eq!(prev, Protect::ReadWrite);

        vm.decommit(base).unwrap();
        assert_eq!(vm.committed_bytes(), 0);
        assert_eq!(vm.reserved_bytes(), PAGE_SIZE * 2);

        vm.release(base).unwrap();
        assert_eq!(vm.reserved_bytes(), 0);
        assert_eq!(vm.region_count(), 0);
    }

    #[test]
    fn preferred_base_overlap_is_rejected_and_null_query_returns_none() {
        let mut vm = VirtualMemory::new(0x1000_0000, VmBudget::fixture());
        assert!(vm.query(0).is_none());
        assert!(vm.reserve(Some(0), PAGE_SIZE, Protect::ReadWrite).is_err());

        let fixed = 0x2000_0000u64;
        assert_eq!(
            vm.reserve(Some(fixed), PAGE_SIZE * 4, Protect::ReadWrite).unwrap(),
            fixed
        );
        assert!(vm.reserve(Some(fixed), PAGE_SIZE, Protect::ReadWrite).is_err());
        assert!(vm.query(fixed + PAGE_SIZE * 5).is_none());
    }

    #[test]
    fn commit_respects_fixture_budget_ceiling() {
        let budget = VmBudget {
            max_reserve_bytes: 1024 * 1024,
            max_commit_bytes: PAGE_SIZE * 2,
            max_regions: 8,
        };
        let mut vm = VirtualMemory::new(0x1000_0000, budget);
        let base = vm.reserve(None, PAGE_SIZE * 4, Protect::ReadWrite).unwrap();
        assert!(vm.commit(base, PAGE_SIZE * 3, Protect::ReadWrite).is_err());
        vm.commit(base, PAGE_SIZE * 2, Protect::ReadWrite).unwrap();
        assert_eq!(vm.committed_bytes(), PAGE_SIZE * 2);
    }
}

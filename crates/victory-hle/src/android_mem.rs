//! 4 KiB page-aligned guest virtual memory manager for Android HLE.
//!
//! Models Xbox / Win32 `VirtualAlloc` (`MEM_RESERVE`, `MEM_COMMIT`),
//! `VirtualFree` (`MEM_DECOMMIT`, `MEM_RELEASE`), and `VirtualProtect` under an
//! explicit [`VmBudget`] so guest allocations stay strictly bounded on a 16 GB
//! shared-memory Android device with 4 KiB kernel pages.

use std::collections::BTreeMap;
use std::io::{self, Error, ErrorKind};

/// 4 KiB kernel page size required by FEXCore and mobile HLE.
pub const PAGE_SIZE: u64 = 4096;

/// 64 KiB allocation granularity used by Win32 / Xbox `VirtualAlloc`.
pub const ALLOC_GRANULARITY: u64 = 65_536;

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
            max_reserve_bytes: 16 * 1024 * 1024 * 1024,
            max_commit_bytes: 4 * 1024 * 1024 * 1024,
            max_regions: 4096,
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
                addr
            }
            None => self.find_free_base(aligned_size)?,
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

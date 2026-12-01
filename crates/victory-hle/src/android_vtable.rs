//! COM / GDK virtual-function table guard preventing null-slot dispatch faults.
//!
//! When a guest calls through an HLE object's vtable (`call [rax + slot*8]`),
//! an uninitialized `0x0` slot crashes the guest thread with no context (such as
//! a job-system worker pool calling an unfilled virtual slot). [`VtableGuard`]
//! rejects null bindings at setup time, audits missing slots, and can backfill
//! every remaining slot with a diagnostic non-null stub address.

use std::collections::HashMap;
use std::io::{self, Error, ErrorKind};

/// State of one 8-byte virtual-function table slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotEntry {
    Unbound,
    Implemented { name: String, target: u64 },
    FallbackStub { name: String, target: u64 },
}

impl SlotEntry {
    pub fn target(&self) -> u64 {
        match self {
            SlotEntry::Unbound => 0,
            SlotEntry::Implemented { target, .. } | SlotEntry::FallbackStub { target, .. } => {
                *target
            }
        }
    }
}

/// Diagnostic audit summary of a single COM / runtime vtable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotAudit {
    pub interface: String,
    pub total: usize,
    pub implemented: usize,
    pub stubbed: usize,
    pub null_slots: Vec<usize>,
}

impl SlotAudit {
    /// True only when zero slots can ever dispatch to a null function pointer.
    pub fn is_safe(&self) -> bool {
        self.null_slots.is_empty()
    }
}

/// Checked builder and runtime verifier for one COM / GDK vtable.
#[derive(Clone, Debug)]
pub struct VtableGuard {
    interface: String,
    slots: Vec<SlotEntry>,
}

impl VtableGuard {
    pub fn new(interface: impl Into<String>, slot_count: usize) -> io::Result<Self> {
        if slot_count == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "vtable must declare at least one slot",
            ));
        }
        Ok(Self {
            interface: interface.into(),
            slots: vec![SlotEntry::Unbound; slot_count],
        })
    }

    pub fn interface(&self) -> &str {
        &self.interface
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Binds `slot` to a real HLE implementation target, rejecting null
    /// pointers and out-of-bounds indices.
    pub fn bind(&mut self, slot: usize, name: impl Into<String>, target: u64) -> io::Result<()> {
        if target == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "{} slot {slot} (+{:#x}) cannot bind null target",
                    self.interface,
                    slot * 8
                ),
            ));
        }
        let Some(entry) = self.slots.get_mut(slot) else {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "{} slot {slot} out of bounds (len {})",
                    self.interface,
                    self.slots.len()
                ),
            ));
        };
        *entry = SlotEntry::Implemented {
            name: name.into(),
            target,
        };
        Ok(())
    }

    /// Fills every currently unbound slot with a non-null diagnostic stub
    /// target so indirect calls never jump to `0x0`.
    pub fn fill_unbound_with_stub(&mut self, stub_target: u64) -> io::Result<usize> {
        if stub_target == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "diagnostic stub target must be non-zero",
            ));
        }
        let mut filled = 0usize;
        for (idx, entry) in self.slots.iter_mut().enumerate() {
            if matches!(entry, SlotEntry::Unbound) {
                *entry = SlotEntry::FallbackStub {
                    name: format!("{}::slot_{idx}_stub", self.interface),
                    target: stub_target,
                };
                filled += 1;
            }
        }
        Ok(filled)
    }

    /// Resolves `slot` for dispatch, returning a descriptive error if the slot
    /// is out of bounds or still unbound (null).
    pub fn resolve(&self, slot: usize) -> io::Result<u64> {
        let Some(entry) = self.slots.get(slot) else {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "{} dispatch slot {slot} (+{:#x}) out of bounds (len {})",
                    self.interface,
                    slot * 8,
                    self.slots.len()
                ),
            ));
        };
        let target = entry.target();
        if target == 0 {
            return Err(Error::new(
                ErrorKind::Other,
                format!(
                    "null vtable slot in {} at slot {slot} (+{:#x})",
                    self.interface,
                    slot * 8
                ),
            ));
        }
        Ok(target)
    }

    /// Produces a slot-by-slot safety audit of this vtable.
    pub fn audit(&self) -> SlotAudit {
        let mut implemented = 0usize;
        let mut stubbed = 0usize;
        let mut null_slots = Vec::new();
        for (idx, entry) in self.slots.iter().enumerate() {
            match entry {
                SlotEntry::Implemented { .. } => implemented += 1,
                SlotEntry::FallbackStub { .. } => stubbed += 1,
                SlotEntry::Unbound => null_slots.push(idx),
            }
        }
        SlotAudit {
            interface: self.interface.clone(),
            total: self.slots.len(),
            implemented,
            stubbed,
            null_slots,
        }
    }

    /// Exports the raw 64-bit pointer table (ready to copy into guest memory)
    /// only if every slot is non-null.
    pub fn export_checked(&self) -> io::Result<Vec<u64>> {
        let audit = self.audit();
        if !audit.is_safe() {
            return Err(Error::new(
                ErrorKind::Other,
                format!(
                    "refusing to export {} vtable with null slots: {:?}",
                    self.interface, audit.null_slots
                ),
            ));
        }
        Ok(self.slots.iter().map(SlotEntry::target).collect())
    }
}

/// Registry holding named HLE interface vtables for startup safety audits.
#[derive(Default, Debug)]
pub struct VtableRegistry {
    tables: HashMap<String, VtableGuard>,
}

impl VtableRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, table: VtableGuard) {
        self.tables.insert(table.interface().to_owned(), table);
    }

    pub fn get(&self, interface: &str) -> Option<&VtableGuard> {
        self.tables.get(interface)
    }

    /// Audits every registered vtable in deterministic alphabetical order.
    pub fn audit_all(&self) -> Vec<SlotAudit> {
        let mut names: Vec<&String> = self.tables.keys().collect();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| self.tables.get(name).map(VtableGuard::audit))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{VtableGuard, VtableRegistry};

    #[test]
    fn bind_rejects_null_pointer_and_out_of_bounds_slot() {
        let mut vt = VtableGuard::new("IJobPoolWorker", 4).unwrap();
        assert!(vt.bind(0, "QueryInterface", 0).is_err());
        assert!(vt.bind(4, "Overflow", 0x1000).is_err());
        vt.bind(0, "QueryInterface", 0x1000).unwrap();
        assert_eq!(vt.resolve(0).unwrap(), 0x1000);
        assert!(vt.resolve(1).is_err());
    }

    #[test]
    fn audit_detects_missing_slots_and_fill_stubs_eliminates_nulls() {
        let mut vt = VtableGuard::new("IJobPoolWorker", 4).unwrap();
        vt.bind(0, "QueryInterface", 0x1000).unwrap();
        vt.bind(1, "AddRef", 0x1010).unwrap();
        vt.bind(2, "Release", 0x1020).unwrap();

        let before = vt.audit();
        assert!(!before.is_safe());
        assert_eq!(before.null_slots, vec![3]);
        assert!(vt.export_checked().is_err());

        let filled = vt.fill_unbound_with_stub(0xDEAD_0000).unwrap();
        assert_eq!(filled, 1);

        let after = vt.audit();
        assert!(after.is_safe());
        assert_eq!(after.implemented, 3);
        assert_eq!(after.stubbed, 1);
        assert_eq!(
            vt.export_checked().unwrap(),
            vec![0x1000, 0x1010, 0x1020, 0xDEAD_0000]
        );
    }

    #[test]
    fn registry_audits_all_interfaces_deterministically() {
        let mut reg = VtableRegistry::new();
        let mut a = VtableGuard::new("ID3D12Device", 2).unwrap();
        a.fill_unbound_with_stub(0x2000).unwrap();
        let b = VtableGuard::new("IGameInput", 3).unwrap();
        reg.register(b);
        reg.register(a);

        let audits = reg.audit_all();
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0].interface, "ID3D12Device");
        assert!(audits[0].is_safe());
        assert_eq!(audits[1].interface, "IGameInput");
        assert!(!audits[1].is_safe());
        assert_eq!(audits[1].null_slots, vec![0, 1, 2]);
    }
}

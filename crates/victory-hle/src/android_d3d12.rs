//! Android D3D12.X HLE bridge onto `victory_gpu::vulkan::Executor`.
//!
//! Translates the minimum Xbox GDK `D3D12.X` object creation and submission
//! surface (`ID3D12Device`, `ID3D12CommandQueue`, `ID3D12GraphicsCommandList6`,
//! `ID3D12DescriptorHeap`, `ID3D12Fence`) onto the Vulkan backend while
//! guarding every COM vtable through [`VtableGuard`] so no guest call can ever
//! dispatch through a null slot.

use std::collections::HashMap;
use std::io::{self, Error, ErrorKind};

use victory_gpu::vulkan::{self, Budget, BufferId, Executor, FenceId, HeapId};

use crate::android_vtable::{SlotAudit, VtableGuard, VtableRegistry};

/// Diagnostic non-null trampoline base used for unimplemented D3D12.X COM slots.
pub const D3D12_STUB_BASE: u64 = 0x7FFF_D312_0000;

/// D3D12 descriptor heap type mirrored onto `victory_gpu::vulkan::reflect::Kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorHeapKind {
    CbvSrvUav,
    Sampler,
}

/// Metadata for a guest-created D3D12.X command queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueObject {
    pub handle: u64,
    pub kind: u32,
    pub submissions: u64,
}

/// Metadata for a guest-created D3D12.X descriptor heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapObject {
    pub handle: u64,
    pub kind: DescriptorHeapKind,
    pub capacity: u32,
    pub vk_heap: Option<HeapId>,
}

/// Metadata for a guest-created D3D12.X fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FenceObject {
    pub handle: u64,
    pub value: u64,
    pub vk_fence: Option<FenceId>,
}

/// Metadata for a guest-created committed GPU buffer resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferObject {
    pub handle: u64,
    pub size: u64,
    pub vk_buffer: Option<BufferId>,
}

/// Android D3D12.X device bridge owning COM vtables, guest handle maps, and an
/// optional live [`Executor`] (omitted in headless unit tests).
pub struct D3d12DeviceBridge {
    budget: Budget,
    allocated_bytes: u64,
    next_handle: u64,
    vtables: VtableRegistry,
    queues: HashMap<u64, QueueObject>,
    heaps: HashMap<u64, HeapObject>,
    fences: HashMap<u64, FenceObject>,
    buffers: HashMap<u64, BufferObject>,
    executor: Option<Executor>,
    presents: u64,
}

impl D3d12DeviceBridge {
    /// Creates a bridge with pre-audited non-null COM vtables for the core
    /// D3D12.X interfaces under `budget`.
    pub fn new(budget: Budget) -> io::Result<Self> {
        let mut vtables = VtableRegistry::new();
        for (name, slots, stub_offset) in [
            ("ID3D12Device", 44usize, 0x0100u64),
            ("ID3D12CommandQueue", 20, 0x0200),
            ("ID3D12CommandAllocator", 9, 0x0300),
            ("ID3D12GraphicsCommandList6", 84, 0x0400),
            ("ID3D12DescriptorHeap", 12, 0x0500),
            ("ID3D12Fence", 12, 0x0600),
        ] {
            let mut vt = VtableGuard::new(name, slots)?;
            vt.bind(0, "QueryInterface", D3D12_STUB_BASE + stub_offset)?;
            vt.bind(1, "AddRef", D3D12_STUB_BASE + stub_offset + 8)?;
            vt.bind(2, "Release", D3D12_STUB_BASE + stub_offset + 16)?;
            vt.fill_unbound_with_stub(D3D12_STUB_BASE + stub_offset + 0x80)?;
            vtables.register(vt);
        }

        Ok(Self {
            budget,
            allocated_bytes: 0,
            next_handle: 1,
            vtables,
            queues: HashMap::new(),
            heaps: HashMap::new(),
            fences: HashMap::new(),
            buffers: HashMap::new(),
            executor: None,
            presents: 0,
        })
    }

    /// Attaches a live Vulkan [`Executor`] once the Android surface is ready.
    pub fn attach_executor(&mut self, executor: Executor) {
        self.executor = Some(executor);
    }

    pub fn executor_mut(&mut self) -> Option<&mut Executor> {
        self.executor.as_mut()
    }

    /// Audits every registered D3D12.X COM vtable to verify zero null slots.
    pub fn audit_vtables(&self) -> Vec<SlotAudit> {
        self.vtables.audit_all()
    }

    pub fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }

    pub fn present_count(&self) -> u64 {
        self.presents
    }

    fn alloc_handle(&mut self) -> io::Result<u64> {
        let h = self.next_handle;
        self.next_handle = self
            .next_handle
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::Other, "D3D12 handle space exhausted"))?;
        Ok(h)
    }

    /// `ID3D12Device::CreateCommandQueue`
    pub fn create_command_queue(&mut self, kind: u32) -> io::Result<u64> {
        let handle = self.alloc_handle()?;
        self.queues.insert(
            handle,
            QueueObject {
                handle,
                kind,
                submissions: 0,
            },
        );
        Ok(handle)
    }

    /// `ID3D12Device::CreateDescriptorHeap` (clamped to mobile power-of-two cap).
    pub fn create_descriptor_heap(
        &mut self,
        device: Option<&ash::Device>,
        kind: DescriptorHeapKind,
        requested_slots: u32,
    ) -> io::Result<u64> {
        let capacity =
            vulkan::descriptor::heap_capacity(requested_slots, vulkan::descriptor::MAX_HEAP_SLOTS);
        let vk_heap = match (self.executor.as_mut(), device) {
            (Some(exec), Some(dev)) => {
                let reflect_kind = match kind {
                    DescriptorHeapKind::CbvSrvUav => vulkan::reflect::Kind::SampledImage,
                    DescriptorHeapKind::Sampler => vulkan::reflect::Kind::Sampler,
                };
                let stages = ash::vk::ShaderStageFlags::ALL;
                let id = exec
                    .create_heap(dev, reflect_kind, capacity, stages)
                    .map_err(|e| Error::new(ErrorKind::Other, format!("{e:#}")))?;
                Some(id)
            }
            _ => None,
        };
        let handle = self.alloc_handle()?;
        self.heaps.insert(
            handle,
            HeapObject {
                handle,
                kind,
                capacity,
                vk_heap,
            },
        );
        Ok(handle)
    }

    /// `ID3D12Device::CreateFence`
    ///
    /// # Safety
    ///
    /// When `device` is `Some`, it must have Vulkan 1.2 `timelineSemaphore` enabled.
    pub unsafe fn create_fence(
        &mut self,
        device: Option<&ash::Device>,
        initial_value: u64,
    ) -> io::Result<u64> {
        let vk_fence = match (self.executor.as_mut(), device) {
            (Some(exec), Some(dev)) => {
                let id = unsafe { exec.create_fence(dev, initial_value) }
                    .map_err(|e| Error::new(ErrorKind::Other, format!("{e:#}")))?;
                Some(id)
            }
            _ => None,
        };
        let handle = self.alloc_handle()?;
        self.fences.insert(
            handle,
            FenceObject {
                handle,
                value: initial_value,
                vk_fence,
            },
        );
        Ok(handle)
    }

    /// `ID3D12Device::CreateCommittedResource` (buffer path, enforced by [`Budget`]).
    ///
    /// # Safety
    ///
    /// When `device` is `Some`, it must own the attached [`Executor`].
    pub unsafe fn create_committed_buffer(
        &mut self,
        device: Option<&ash::Device>,
        size: u64,
        host_visible: bool,
    ) -> io::Result<u64> {
        self.budget
            .check_buffer(size, self.allocated_bytes)
            .map_err(|e| Error::new(ErrorKind::OutOfMemory, format!("{e:#}")))?;
        let vk_buffer = match (self.executor.as_mut(), device) {
            (Some(exec), Some(dev)) => {
                let usage = ash::vk::BufferUsageFlags::TRANSFER_SRC
                    | ash::vk::BufferUsageFlags::TRANSFER_DST
                    | ash::vk::BufferUsageFlags::UNIFORM_BUFFER
                    | ash::vk::BufferUsageFlags::STORAGE_BUFFER;
                let id = unsafe { exec.create_buffer(dev, size, usage, host_visible) }
                    .map_err(|e| Error::new(ErrorKind::Other, format!("{e:#}")))?;
                Some(id)
            }
            _ => None,
        };
        self.allocated_bytes = self.allocated_bytes.saturating_add(size);
        let handle = self.alloc_handle()?;
        self.buffers.insert(
            handle,
            BufferObject {
                handle,
                size,
                vk_buffer,
            },
        );
        Ok(handle)
    }

    /// Records a queue submission (`ID3D12CommandQueue::ExecuteCommandLists`).
    pub fn record_queue_submit(&mut self, queue_handle: u64, list_count: usize) -> io::Result<u64> {
        vulkan::sync::validate_batch_len(list_count)
            .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("{e:#}")))?;
        let Some(queue) = self.queues.get_mut(&queue_handle) else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("unknown D3D12 command queue handle {queue_handle}"),
            ));
        };
        queue.submissions += 1;
        Ok(queue.submissions)
    }

    /// Signals a fence monotonically (`ID3D12CommandQueue::Signal`).
    pub fn signal_fence(&mut self, fence_handle: u64, value: u64) -> io::Result<u64> {
        let Some(fence) = self.fences.get_mut(&fence_handle) else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("unknown D3D12 fence handle {fence_handle}"),
            ));
        };
        if value < fence.value {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("fence value {value} regressed below {}", fence.value),
            ));
        }
        fence.value = value;
        Ok(fence.value)
    }

    /// Marks one completed frame presentation (`PresentX`).
    pub fn note_present(&mut self) -> u64 {
        self.presents += 1;
        if let Some(exec) = self.executor.as_mut() {
            exec.reset_staging();
        }
        self.presents
    }

    pub fn heap(&self, handle: u64) -> Option<&HeapObject> {
        self.heaps.get(&handle)
    }

    pub fn fence(&self, handle: u64) -> Option<&FenceObject> {
        self.fences.get(&handle)
    }

    pub fn buffer(&self, handle: u64) -> Option<&BufferObject> {
        self.buffers.get(&handle)
    }
}

#[cfg(test)]
mod tests {
    use victory_gpu::vulkan::Budget;

    use super::{D3d12DeviceBridge, DescriptorHeapKind};

    #[test]
    fn all_d3d12_vtables_are_audited_free_of_null_slots() {
        let bridge = D3d12DeviceBridge::new(Budget::fixture()).unwrap();
        let audits = bridge.audit_vtables();
        assert_eq!(audits.len(), 6);
        assert!(audits.iter().all(|a| a.is_safe()));
    }

    #[test]
    fn d3d12_object_lifecycle_enforces_budget_and_monotonic_fences() {
        let mut bridge = D3d12DeviceBridge::new(Budget::fixture()).unwrap();
        let queue = bridge.create_command_queue(0).unwrap();
        let heap = bridge
            .create_descriptor_heap(None, DescriptorHeapKind::CbvSrvUav, 300)
            .unwrap();
        assert_eq!(bridge.heap(heap).unwrap().capacity, 512);

        let fence = unsafe { bridge.create_fence(None, 1).unwrap() };
        assert_eq!(bridge.signal_fence(fence, 5).unwrap(), 5);
        assert!(bridge.signal_fence(fence, 4).is_err());

        let buf = unsafe { bridge.create_committed_buffer(None, 65_536, true).unwrap() };
        assert_eq!(bridge.buffer(buf).unwrap().size, 65_536);
        assert!(
            unsafe {
                bridge.create_committed_buffer(None, Budget::fixture().max_buffer_bytes + 1, false)
            }
            .is_err()
        );

        assert_eq!(bridge.record_queue_submit(queue, 2).unwrap(), 1);
        assert_eq!(bridge.note_present(), 1);
    }
}

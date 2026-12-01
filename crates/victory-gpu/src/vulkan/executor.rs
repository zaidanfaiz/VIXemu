//! Unified Vulkan GPU executor backing the D3D12.X object model on Android.
//!
//! Combines [`Pool`](super::command::Pool), [`Heap`](super::descriptor::Heap),
//! [`TimelineFence`](super::sync::TimelineFence), and bounded
//! [`GpuBuffer`](super::memory::GpuBuffer) / [`RingAllocator`](super::memory::RingAllocator)
//! behind opaque typed handles (`BufferId`, `HeapId`, `FenceId`) with strict
//! global [`Budget`](super::memory::Budget) accounting.

use std::collections::HashMap;

use anyhow::{Result, anyhow, bail};
use ash::vk;

use super::command::{CommandList, Pool};
use super::descriptor::Heap;
use super::memory::{Budget, GpuBuffer, RingAllocator, RingSlice};
use super::reflect;
use super::sync::{self, TimelineFence, TimelineSignal, TimelineWait};

/// Opaque handle to a GPU buffer managed by [`Executor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferId(pub u64);

/// Opaque handle to an `UPDATE_AFTER_BIND` descriptor heap managed by [`Executor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeapId(pub u64);

/// Opaque handle to a 64-bit timeline fence managed by [`Executor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FenceId(pub u64);

/// Pure-Rust monotonic handle allocator (starts at 1 so 0 is never a valid ID).
#[derive(Clone, Copy, Debug)]
pub struct HandleAllocator {
    next: u64,
}

impl Default for HandleAllocator {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl HandleAllocator {
    pub fn alloc(&mut self) -> Result<u64> {
        let id = self.next;
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| anyhow!("Vulkan executor handle space exhausted"))?;
        Ok(id)
    }
}

/// Pure-Rust global GPU memory ledger enforcing [`Budget`] across buffer
/// allocations and frees.
#[derive(Clone, Copy, Debug)]
pub struct BudgetLedger {
    budget: Budget,
    allocated: u64,
}

impl BudgetLedger {
    pub fn new(budget: Budget) -> Self {
        Self {
            budget,
            allocated: 0,
        }
    }

    pub fn budget(&self) -> Budget {
        self.budget
    }

    pub fn allocated(&self) -> u64 {
        self.allocated
    }

    pub fn reserve(&mut self, size: u64) -> Result<()> {
        self.budget.check_buffer(size, self.allocated)?;
        self.allocated = self
            .allocated
            .checked_add(size)
            .ok_or_else(|| anyhow!("budget ledger overflow"))?;
        Ok(())
    }

    pub fn release(&mut self, size: u64) {
        self.allocated = self.allocated.saturating_sub(size);
    }
}

/// Top-level Vulkan backend executor owning command lists, staging uploads,
/// descriptor heaps, buffers, and timeline fences within an explicit mobile
/// memory budget.
pub struct Executor {
    queue: vk::Queue,
    memory_props: vk::PhysicalDeviceMemoryProperties,
    ledger: BudgetLedger,
    handles: HandleAllocator,
    pool: Pool,
    staging_buffer: GpuBuffer,
    staging_ring: RingAllocator,
    buffers: HashMap<BufferId, GpuBuffer>,
    heaps: HashMap<HeapId, Heap>,
    fences: HashMap<FenceId, TimelineFence>,
}

impl Executor {
    /// Initializes the Vulkan executor with a bounded command pool and
    /// host-visible per-frame staging ring sized to `staging_bytes`.
    ///
    /// # Safety
    ///
    /// `device` and `queue` must be alive, `queue_family` must match `queue`,
    /// and `memory_props` must belong to `device`'s physical device.
    pub unsafe fn new(
        device: &ash::Device,
        queue: vk::Queue,
        queue_family: u32,
        memory_props: vk::PhysicalDeviceMemoryProperties,
        budget: Budget,
        list_count: u32,
        staging_bytes: u64,
    ) -> Result<Self> {
        let staging_ring = RingAllocator::new(staging_bytes, &budget)?;
        let mut pool = unsafe { Pool::new(device, queue_family, list_count)? };
        let staging_buffer = match unsafe {
            GpuBuffer::new(
                device,
                &memory_props,
                staging_bytes,
                vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::UNIFORM_BUFFER,
                true,
                &budget,
            )
        } {
            Ok(buf) => buf,
            Err(err) => {
                unsafe { pool.destroy(device) };
                return Err(err);
            }
        };
        let mut ledger = BudgetLedger::new(budget);
        if let Err(err) = ledger.reserve(staging_bytes) {
            let mut staging_buffer = staging_buffer;
            unsafe {
                staging_buffer.destroy(device);
                pool.destroy(device);
            }
            return Err(err);
        }

        Ok(Self {
            queue,
            memory_props,
            ledger,
            handles: HandleAllocator::default(),
            pool,
            staging_buffer,
            staging_ring,
            buffers: HashMap::new(),
            heaps: HashMap::new(),
            fences: HashMap::new(),
        })
    }

    pub fn allocated_bytes(&self) -> u64 {
        self.ledger.allocated()
    }

    pub fn budget(&self) -> Budget {
        self.ledger.budget()
    }

    pub fn list(&mut self, index: usize) -> Option<&mut CommandList> {
        self.pool.list(index)
    }

    /// Allocates a tracked GPU buffer within the executor's global [`Budget`].
    ///
    /// # Safety
    ///
    /// `device` must be the device this executor was created with.
    pub unsafe fn create_buffer(
        &mut self,
        device: &ash::Device,
        size: u64,
        usage: vk::BufferUsageFlags,
        host_visible: bool,
    ) -> Result<BufferId> {
        self.ledger.reserve(size)?;
        let buffer = match unsafe {
            GpuBuffer::new(
                device,
                &self.memory_props,
                size,
                usage,
                host_visible,
                &self.ledger.budget(),
            )
        } {
            Ok(b) => b,
            Err(err) => {
                self.ledger.release(size);
                return Err(err);
            }
        };
        let id = BufferId(self.handles.alloc()?);
        self.buffers.insert(id, buffer);
        Ok(id)
    }

    pub fn buffer(&self, id: BufferId) -> Option<&GpuBuffer> {
        self.buffers.get(&id)
    }

    /// Destroys a tracked buffer and returns its bytes to the budget ledger.
    ///
    /// # Safety
    ///
    /// No submitted command buffer may still reference `id`.
    pub unsafe fn destroy_buffer(&mut self, device: &ash::Device, id: BufferId) -> Result<()> {
        let Some(mut buf) = self.buffers.remove(&id) else {
            bail!("unknown BufferId({})", id.0);
        };
        let size = buf.size();
        unsafe { buf.destroy(device) };
        self.ledger.release(size);
        Ok(())
    }

    /// Creates an `UPDATE_AFTER_BIND` descriptor heap tracked by [`HeapId`].
    pub fn create_heap(
        &mut self,
        device: &ash::Device,
        kind: reflect::Kind,
        requested_slots: u32,
        stages: vk::ShaderStageFlags,
    ) -> Result<HeapId> {
        let heap = Heap::new(device, kind, requested_slots, stages)?;
        let id = HeapId(self.handles.alloc()?);
        self.heaps.insert(id, heap);
        Ok(id)
    }

    pub fn heap(&self, id: HeapId) -> Option<&Heap> {
        self.heaps.get(&id)
    }

    /// # Safety
    ///
    /// No submitted command buffer may still reference `id`.
    pub unsafe fn destroy_heap(&mut self, device: &ash::Device, id: HeapId) -> Result<()> {
        let Some(heap) = self.heaps.remove(&id) else {
            bail!("unknown HeapId({})", id.0);
        };
        unsafe { heap.destroy(device) };
        Ok(())
    }

    /// Creates a 64-bit timeline fence tracked by [`FenceId`].
    ///
    /// # Safety
    ///
    /// `device` must have `timelineSemaphore` enabled.
    pub unsafe fn create_fence(
        &mut self,
        device: &ash::Device,
        initial_value: u64,
    ) -> Result<FenceId> {
        let fence = unsafe { TimelineFence::new(device, initial_value)? };
        let id = FenceId(self.handles.alloc()?);
        self.fences.insert(id, fence);
        Ok(id)
    }

    pub fn fence(&self, id: FenceId) -> Option<&TimelineFence> {
        self.fences.get(&id)
    }

    pub fn fence_mut(&mut self, id: FenceId) -> Option<&mut TimelineFence> {
        self.fences.get_mut(&id)
    }

    /// # Safety
    ///
    /// No pending queue operation may still wait on or signal `id`.
    pub unsafe fn destroy_fence(&mut self, device: &ash::Device, id: FenceId) -> Result<()> {
        let Some(mut fence) = self.fences.remove(&id) else {
            bail!("unknown FenceId({})", id.0);
        };
        unsafe { fence.destroy(device) };
        Ok(())
    }

    /// Copies `data` into the bounded per-frame staging ring and returns the
    /// backing `vk::Buffer` plus its aligned [`RingSlice`].
    ///
    /// # Safety
    ///
    /// The caller must ensure prior frames using the ring have completed before
    /// calling [`reset_staging`](Self::reset_staging).
    pub unsafe fn stage_upload(
        &mut self,
        data: &[u8],
        alignment: u64,
    ) -> Result<(vk::Buffer, RingSlice)> {
        let Some(slice) = self.staging_ring.alloc(data.len() as u64, alignment)? else {
            bail!(
                "staging ring exhausted (requested {} bytes, remaining {})",
                data.len(),
                self.staging_ring.remaining()
            );
        };
        unsafe { self.staging_buffer.write_at(slice.offset, data)? };
        Ok((self.staging_buffer.buffer, slice))
    }

    /// Resets the staging ring offset to 0 at a safe frame boundary.
    pub fn reset_staging(&mut self) {
        self.staging_ring.reset();
    }

    /// Submits closed command lists by pool index on the executor's queue.
    ///
    /// # Safety
    ///
    /// All referenced semaphores and `host_fence` must be valid.
    pub unsafe fn submit(
        &mut self,
        device: &ash::Device,
        list_indices: &[usize],
        waits: &[TimelineWait],
        signals: &[TimelineSignal],
        host_fence: vk::Fence,
    ) -> Result<()> {
        let mut refs: Vec<&CommandList> = Vec::with_capacity(list_indices.len());
        for &idx in list_indices {
            // Validate index bounds before building immutable references.
            if idx >= self.pool.len() {
                bail!("command list index {idx} out of bounds (pool len {})", self.pool.len());
            }
        }
        // Pool holds distinct command lists; collect raw pointers safely via
        // immutable borrow through a helper slice would require `&Pool`, so
        // borrow sequentially using a small checked lookup.
        for &idx in list_indices {
            let list = self
                .pool
                .list(idx)
                .ok_or_else(|| anyhow!("command list index {idx} out of bounds"))?;
            // Re-borrow as shared reference by pointer; indices are validated
            // and `self.pool` is not mutated during `submit_batch`.
            let ptr: *const CommandList = list;
            refs.push(unsafe { &*ptr });
        }
        unsafe { sync::submit_batch(device, self.queue, &refs, waits, signals, host_fence) }
    }

    /// Destroys every Vulkan object owned by this executor in safe order.
    ///
    /// # Safety
    ///
    /// The GPU must be idle (`vkDeviceWaitIdle`) before calling `destroy`.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        for (_, mut buf) in self.buffers.drain() {
            let size = buf.size();
            unsafe { buf.destroy(device) };
            self.ledger.release(size);
        }
        for (_, heap) in self.heaps.drain() {
            unsafe { heap.destroy(device) };
        }
        for (_, mut fence) in self.fences.drain() {
            unsafe { fence.destroy(device) };
        }
        let staging_size = self.staging_buffer.size();
        unsafe {
            self.staging_buffer.destroy(device);
            self.pool.destroy(device);
        }
        self.ledger.release(staging_size);
    }
}

#[cfg(test)]
mod tests {
    use super::{BudgetLedger, HandleAllocator};
    use crate::vulkan::memory::{Budget, PAGE_SIZE};

    #[test]
    fn handle_allocator_starts_at_one_and_increments() {
        let mut alloc = HandleAllocator::default();
        assert_eq!(alloc.alloc().unwrap(), 1);
        assert_eq!(alloc.alloc().unwrap(), 2);
        assert_eq!(alloc.alloc().unwrap(), 3);
    }

    #[test]
    fn budget_ledger_tracks_reserves_and_releases() {
        let budget = Budget::fixture();
        let mut ledger = BudgetLedger::new(budget);
        assert_eq!(ledger.allocated(), 0);
        ledger.reserve(PAGE_SIZE * 4).unwrap();
        assert_eq!(ledger.allocated(), PAGE_SIZE * 4);
        assert!(ledger.reserve(budget.total_gpu_bytes).is_err());
        ledger.release(PAGE_SIZE * 2);
        assert_eq!(ledger.allocated(), PAGE_SIZE * 2);
        ledger.release(PAGE_SIZE * 10);
        assert_eq!(ledger.allocated(), 0);
    }
}

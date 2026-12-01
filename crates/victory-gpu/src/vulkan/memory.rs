//! Mobile-disciplined Vulkan memory budgets, buffers, and linear ring upload.
//!
//! Desktop builds of VIctory can spend 40+ GB of private memory across command
//! list allocators and staging uploads. On an Android phone with 16 GB shared
//! CPU/GPU RAM (4 KiB kernel pages), every GPU buffer and staging ring must
//! stay inside an explicit [`Budget`] with deterministic unmap and cleanup.

use anyhow::{Context, Result, anyhow, bail};
use ash::vk;

/// Kernel page size required by FEXCore and enforced for mobile allocations.
pub const PAGE_SIZE: u64 = 4096;

/// Explicit memory ceilings for GPU buffers and per-frame staging uploads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Maximum size of a single GPU buffer allocation, in bytes.
    pub max_buffer_bytes: u64,
    /// Maximum capacity of the host-visible staging upload ring, in bytes.
    pub max_staging_bytes: u64,
    /// Total GPU buffer bytes permitted under this budget.
    pub total_gpu_bytes: u64,
}

impl Budget {
    /// Lightweight ceiling for unit tests and synthetic fixtures.
    pub const fn fixture() -> Self {
        Self {
            max_buffer_bytes: 16 * 1024 * 1024,
            max_staging_bytes: 4 * 1024 * 1024,
            total_gpu_bytes: 64 * 1024 * 1024,
        }
    }

    /// Strict mobile ceiling for a 16 GB shared-memory Android device
    /// (e.g. POCO F7 Ultra / Snapdragon 8 Elite / Adreno 830).
    pub const fn phone() -> Self {
        Self {
            max_buffer_bytes: 256 * 1024 * 1024,
            max_staging_bytes: 64 * 1024 * 1024,
            total_gpu_bytes: 2 * 1024 * 1024 * 1024,
        }
    }

    /// Checks whether a single buffer of `size` bytes fits within this budget.
    pub fn check_buffer(&self, size: u64, already_allocated: u64) -> Result<()> {
        if size == 0 {
            bail!("GPU buffer size must be non-zero");
        }
        if size > self.max_buffer_bytes {
            bail!(
                "requested GPU buffer ({size} bytes) exceeds max_buffer_bytes ({})",
                self.max_buffer_bytes
            );
        }
        let next_total = already_allocated
            .checked_add(size)
            .ok_or_else(|| anyhow!("GPU allocation total overflow"))?;
        if next_total > self.total_gpu_bytes {
            bail!(
                "GPU allocation total ({next_total} bytes) exceeds budget ({})",
                self.total_gpu_bytes
            );
        }
        Ok(())
    }
}

/// Rounds `value` up to the next multiple of `alignment` (which must be a
/// non-zero power of two).
pub fn align_up(value: u64, alignment: u64) -> Result<u64> {
    if alignment == 0 || !alignment.is_power_of_two() {
        bail!("alignment {alignment} must be a non-zero power of two");
    }
    let mask = alignment - 1;
    value
        .checked_add(mask)
        .map(|v| v & !mask)
        .ok_or_else(|| anyhow!("align_up overflow for value {value} and alignment {alignment}"))
}

/// One slice reserved inside a linear [`RingAllocator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingSlice {
    pub offset: u64,
    pub size: u64,
}

/// Pure-Rust linear offset allocator for a bounded per-frame staging buffer.
/// Resets cleanly at frame boundaries without allocating new device memory.
#[derive(Clone, Copy, Debug)]
pub struct RingAllocator {
    capacity: u64,
    cursor: u64,
}

impl RingAllocator {
    pub fn new(capacity: u64, budget: &Budget) -> Result<Self> {
        if capacity == 0 || capacity > budget.max_staging_bytes {
            bail!(
                "staging ring capacity {capacity} must be in 1..={}",
                budget.max_staging_bytes
            );
        }
        Ok(Self {
            capacity,
            cursor: 0,
        })
    }

    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    pub fn used(&self) -> u64 {
        self.cursor
    }

    pub fn remaining(&self) -> u64 {
        self.capacity.saturating_sub(self.cursor)
    }

    /// Reserves `size` bytes aligned to `alignment`, returning `None` if the
    /// ring cannot fit the request without exceeding `capacity`.
    pub fn alloc(&mut self, size: u64, alignment: u64) -> Result<Option<RingSlice>> {
        if size == 0 {
            bail!("ring allocation size must be non-zero");
        }
        let aligned = align_up(self.cursor, alignment)?;
        let Some(end) = aligned.checked_add(size) else {
            return Ok(None);
        };
        if end > self.capacity {
            return Ok(None);
        }
        self.cursor = end;
        Ok(Some(RingSlice {
            offset: aligned,
            size,
        }))
    }

    /// Rewinds the ring to offset 0 once the GPU fence for prior frames has
    /// completed.
    pub fn reset(&mut self) {
        self.cursor = 0;
    }
}

/// A Vulkan buffer with its bound `VkDeviceMemory` and optional persistent CPU
/// mapping (for host-visible staging/uniform buffers).
pub struct GpuBuffer {
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    mapped: Option<*mut u8>,
}

// SAFETY: GpuBuffer owns its mapped Vulkan memory exclusively under external Mutex sync.
unsafe impl Send for GpuBuffer {}

impl GpuBuffer {
    /// Allocates a Vulkan buffer subject to `budget`.
    ///
    /// # Safety
    ///
    /// `device` must be alive and `memory_props` must belong to its physical
    /// device.
    pub unsafe fn new(
        device: &ash::Device,
        memory_props: &vk::PhysicalDeviceMemoryProperties,
        size: u64,
        usage: vk::BufferUsageFlags,
        host_visible: bool,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check_buffer(size, 0)?;
        let create = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&create, None) }
            .context("creating Vulkan GPU buffer")?;
        let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
        let desired_flags = if host_visible {
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
        } else {
            vk::MemoryPropertyFlags::DEVICE_LOCAL
        };
        let Some(mem_type) = find_memory_type(memory_props, reqs.memory_type_bits, desired_flags)
        else {
            unsafe { device.destroy_buffer(buffer, None) };
            bail!("no suitable Vulkan memory type for GPU buffer");
        };
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type);
        let memory = match unsafe { device.allocate_memory(&alloc, None) } {
            Ok(m) => m,
            Err(err) => {
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(err).context("allocating Vulkan GPU buffer memory");
            }
        };
        if let Err(err) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                device.destroy_buffer(buffer, None);
                device.free_memory(memory, None);
            }
            return Err(err).context("binding Vulkan GPU buffer memory");
        }
        let mapped = if host_visible {
            match unsafe { device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) } {
                Ok(ptr) => Some(ptr.cast::<u8>()),
                Err(err) => {
                    unsafe {
                        device.destroy_buffer(buffer, None);
                        device.free_memory(memory, None);
                    }
                    return Err(err).context("mapping host-visible GPU buffer");
                }
            }
        } else {
            None
        };
        Ok(Self {
            buffer,
            memory,
            size,
            mapped,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Writes `data` at `offset` in a host-visible buffer, checking bounds.
    ///
    /// # Safety
    ///
    /// The target byte range must not be concurrently read by an in-flight GPU
    /// command buffer.
    pub unsafe fn write_at(&self, offset: u64, data: &[u8]) -> Result<()> {
        let Some(base) = self.mapped else {
            bail!("cannot CPU-write a non-host-visible GPU buffer");
        };
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| anyhow!("write_at offset overflow"))?;
        if end > self.size {
            bail!(
                "write_at range {offset}..{end} exceeds buffer size {}",
                self.size
            );
        }
        if !data.is_empty() {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    base.add(offset as usize),
                    data.len(),
                );
            }
        }
        Ok(())
    }

    /// Unmaps (if mapped), destroys the buffer, and frees its device memory.
    ///
    /// # Safety
    ///
    /// No submitted command buffer may still reference this buffer.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        if self.mapped.take().is_some() {
            unsafe { device.unmap_memory(self.memory) };
        }
        if self.buffer != vk::Buffer::null() {
            unsafe { device.destroy_buffer(self.buffer, None) };
            self.buffer = vk::Buffer::null();
        }
        if self.memory != vk::DeviceMemory::null() {
            unsafe { device.free_memory(self.memory, None) };
            self.memory = vk::DeviceMemory::null();
        }
    }
}

fn find_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    flags: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..props.memory_type_count).find(|i| {
        type_bits & (1 << i) != 0 && props.memory_types[*i as usize].property_flags.contains(flags)
    })
}

#[cfg(test)]
mod tests {
    use super::{Budget, PAGE_SIZE, RingAllocator, RingSlice, align_up};

    #[test]
    fn align_up_handles_page_size_and_rejects_non_power_of_two() {
        assert_eq!(align_up(0, PAGE_SIZE).unwrap(), 0);
        assert_eq!(align_up(1, PAGE_SIZE).unwrap(), PAGE_SIZE);
        assert_eq!(align_up(PAGE_SIZE, PAGE_SIZE).unwrap(), PAGE_SIZE);
        assert_eq!(align_up(PAGE_SIZE + 1, PAGE_SIZE).unwrap(), PAGE_SIZE * 2);
        assert!(align_up(16, 0).is_err());
        assert!(align_up(16, 3).is_err());
    }

    #[test]
    fn budget_enforces_fixture_and_phone_caps() {
        let fixture = Budget::fixture();
        assert!(fixture.check_buffer(0, 0).is_err());
        assert!(fixture.check_buffer(PAGE_SIZE, 0).is_ok());
        assert!(fixture.check_buffer(fixture.max_buffer_bytes + 1, 0).is_err());
        assert!(
            fixture
                .check_buffer(PAGE_SIZE, fixture.total_gpu_bytes)
                .is_err()
        );

        let phone = Budget::phone();
        assert!(phone.max_staging_bytes > fixture.max_staging_bytes);
        assert!(phone.check_buffer(64 * 1024 * 1024, 0).is_ok());
    }

    #[test]
    fn ring_allocator_aligns_exhausts_and_resets_cleanly() {
        let budget = Budget::fixture();
        let mut ring = RingAllocator::new(1024, &budget).unwrap();
        assert_eq!(
            ring.alloc(100, 256).unwrap(),
            Some(RingSlice {
                offset: 0,
                size: 100
            })
        );
        assert_eq!(
            ring.alloc(200, 256).unwrap(),
            Some(RingSlice {
                offset: 256,
                size: 200
            })
        );
        assert_eq!(ring.used(), 456);
        // 600 aligned to 256 starts at 512 -> 1112 > 1024, so returns None.
        assert_eq!(ring.alloc(600, 256).unwrap(), None);
        ring.reset();
        assert_eq!(ring.used(), 0);
        assert_eq!(ring.remaining(), 1024);
        assert_eq!(
            ring.alloc(600, 256).unwrap(),
            Some(RingSlice {
                offset: 0,
                size: 600
            })
        );
    }
}

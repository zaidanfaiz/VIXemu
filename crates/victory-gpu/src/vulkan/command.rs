//! Vulkan command pool and command list recorder.
//!
//! This is the Vulkan executor side that [`crate::list`]'s D3D12.X command list
//! methods land on. It enforces a strict recording state machine so barriers
//! and dispatches can never be emitted before `vkBeginCommandBuffer` or inside
//! an active render pass (a silent crash on Adreno drivers), caches redundant
//! pipeline binds, and bounds pool allocation to a mobile-safe ceiling.

use anyhow::{Context, Result, bail};
use ash::vk;

use super::barrier::{self, BufferTransition, ImageTransition, Tracker};

/// Upper bound on primary command lists allocated in a single mobile pool.
pub const MAX_LISTS: u32 = 64;

/// Clamps a requested command-list pool size to `[1, MAX_LISTS]`.
pub fn pool_capacity(requested: u32) -> u32 {
    requested.clamp(1, MAX_LISTS)
}

/// Recording lifecycle of a [`CommandList`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListState {
    Initial,
    Recording,
    Closed,
}

/// One reusable Vulkan graphics/compute command list.
pub struct CommandList {
    buffer: vk::CommandBuffer,
    state: ListState,
    in_render_pass: bool,
    bound_graphics_pipeline: vk::Pipeline,
    bound_compute_pipeline: vk::Pipeline,
    tracker: Tracker,
}

impl CommandList {
    /// Wraps an already-allocated primary `VkCommandBuffer`.
    pub fn new(buffer: vk::CommandBuffer) -> Self {
        Self {
            buffer,
            state: ListState::Initial,
            in_render_pass: false,
            bound_graphics_pipeline: vk::Pipeline::null(),
            bound_compute_pipeline: vk::Pipeline::null(),
            tracker: Tracker::new(),
        }
    }

    pub fn handle(&self) -> vk::CommandBuffer {
        self.buffer
    }

    pub fn state(&self) -> ListState {
        self.state
    }

    pub fn in_render_pass(&self) -> bool {
        self.in_render_pass
    }

    /// Resets and opens the command buffer for one-time submission.
    ///
    /// # Safety
    ///
    /// No GPU queue may still be executing this command buffer.
    pub unsafe fn begin(&mut self, device: &ash::Device) -> Result<()> {
        if self.state == ListState::Recording {
            bail!("command list is already recording");
        }
        unsafe {
            device
                .reset_command_buffer(self.buffer, vk::CommandBufferResetFlags::empty())
                .context("resetting Vulkan command buffer")?;
            let info = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device
                .begin_command_buffer(self.buffer, &info)
                .context("beginning Vulkan command buffer")?;
        }
        self.state = ListState::Recording;
        self.in_render_pass = false;
        self.bound_graphics_pipeline = vk::Pipeline::null();
        self.bound_compute_pipeline = vk::Pipeline::null();
        self.tracker.clear();
        Ok(())
    }

    /// Closes the command buffer, ending any open render pass first.
    ///
    /// # Safety
    ///
    /// `device` must be the device that owns this command buffer.
    pub unsafe fn close(&mut self, device: &ash::Device) -> Result<()> {
        if self.state != ListState::Recording {
            bail!("cannot close command list in state {:?}", self.state);
        }
        if self.in_render_pass {
            unsafe { device.cmd_end_render_pass(self.buffer) };
            self.in_render_pass = false;
        }
        unsafe {
            device
                .end_command_buffer(self.buffer)
                .context("ending Vulkan command buffer")?;
        }
        self.state = ListState::Closed;
        Ok(())
    }

    fn ensure_recording(&self, op: &str) -> Result<()> {
        if self.state != ListState::Recording {
            bail!("{op} requires a recording command list (currently {:?})", self.state);
        }
        Ok(())
    }

    fn ensure_outside_render_pass(&self, op: &str) -> Result<()> {
        self.ensure_recording(op)?;
        if self.in_render_pass {
            bail!("{op} cannot be recorded inside an active render pass");
        }
        Ok(())
    }

    /// Records a D3D12-style image state transition, eliding redundant
    /// read-only barriers through the per-list [`Tracker`].
    ///
    /// # Safety
    ///
    /// `image` must be a valid Vulkan image owned by `device`.
    pub unsafe fn transition_image(
        &mut self,
        device: &ash::Device,
        image: vk::Image,
        aspect: vk::ImageAspectFlags,
        before: u32,
        after: u32,
    ) -> Result<()> {
        self.ensure_outside_render_pass("transition_image")?;
        if let Some((from, to)) = self.tracker.track_image(image, before, after) {
            let item = [ImageTransition {
                image,
                aspect,
                before: from,
                after: to,
            }];
            unsafe { barrier::record_barriers(device, self.buffer, &item, &[], false) };
        }
        Ok(())
    }

    /// Records a D3D12-style buffer state transition.
    ///
    /// # Safety
    ///
    /// `buffer` must be a valid Vulkan buffer owned by `device`.
    pub unsafe fn transition_buffer(
        &mut self,
        device: &ash::Device,
        buffer: vk::Buffer,
        offset: u64,
        size: u64,
        before: u32,
        after: u32,
    ) -> Result<()> {
        self.ensure_outside_render_pass("transition_buffer")?;
        if let Some((from, to)) = self.tracker.track_buffer(buffer, before, after) {
            let item = [BufferTransition {
                buffer,
                offset,
                size,
                before: from,
                after: to,
            }];
            unsafe { barrier::record_barriers(device, self.buffer, &[], &item, false) };
        }
        Ok(())
    }

    /// Records a global UAV memory barrier between shader writes and reads.
    ///
    /// # Safety
    ///
    /// `device` must own this command buffer.
    pub unsafe fn uav_barrier(&mut self, device: &ash::Device) -> Result<()> {
        self.ensure_outside_render_pass("uav_barrier")?;
        unsafe { barrier::record_barriers(device, self.buffer, &[], &[], true) };
        Ok(())
    }

    /// Begins an inline render pass.
    ///
    /// # Safety
    ///
    /// `render_pass` and `framebuffer` must be valid and compatible.
    pub unsafe fn begin_render_pass(
        &mut self,
        device: &ash::Device,
        render_pass: vk::RenderPass,
        framebuffer: vk::Framebuffer,
        extent: vk::Extent2D,
        clear_values: &[vk::ClearValue],
    ) -> Result<()> {
        self.ensure_outside_render_pass("begin_render_pass")?;
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent,
        };
        let info = vk::RenderPassBeginInfo::default()
            .render_pass(render_pass)
            .framebuffer(framebuffer)
            .render_area(area)
            .clear_values(clear_values);
        unsafe { device.cmd_begin_render_pass(self.buffer, &info, vk::SubpassContents::INLINE) };
        self.in_render_pass = true;
        Ok(())
    }

    /// Ends the currently active render pass.
    ///
    /// # Safety
    ///
    /// `device` must own this command buffer.
    pub unsafe fn end_render_pass(&mut self, device: &ash::Device) -> Result<()> {
        self.ensure_recording("end_render_pass")?;
        if !self.in_render_pass {
            bail!("end_render_pass called without an active render pass");
        }
        unsafe { device.cmd_end_render_pass(self.buffer) };
        self.in_render_pass = false;
        Ok(())
    }

    /// Binds a graphics or compute pipeline, skipping redundant rebinds.
    ///
    /// # Safety
    ///
    /// `pipeline` must be valid for `bind_point`.
    pub unsafe fn set_pipeline(
        &mut self,
        device: &ash::Device,
        bind_point: vk::PipelineBindPoint,
        pipeline: vk::Pipeline,
    ) -> Result<()> {
        self.ensure_recording("set_pipeline")?;
        let slot = match bind_point {
            vk::PipelineBindPoint::GRAPHICS => &mut self.bound_graphics_pipeline,
            vk::PipelineBindPoint::COMPUTE => &mut self.bound_compute_pipeline,
            other => bail!("unsupported pipeline bind point {other:?}"),
        };
        if *slot == pipeline {
            return Ok(());
        }
        unsafe { device.cmd_bind_pipeline(self.buffer, bind_point, pipeline) };
        *slot = pipeline;
        Ok(())
    }

    /// Sets a dynamic viewport.
    ///
    /// # Safety
    ///
    /// `device` must own this command buffer.
    pub unsafe fn set_viewport(&self, device: &ash::Device, viewport: vk::Viewport) -> Result<()> {
        self.ensure_recording("set_viewport")?;
        unsafe { device.cmd_set_viewport(self.buffer, 0, &[viewport]) };
        Ok(())
    }

    /// Sets a dynamic scissor rectangle.
    ///
    /// # Safety
    ///
    /// `device` must own this command buffer.
    pub unsafe fn set_scissor(&self, device: &ash::Device, scissor: vk::Rect2D) -> Result<()> {
        self.ensure_recording("set_scissor")?;
        unsafe { device.cmd_set_scissor(self.buffer, 0, &[scissor]) };
        Ok(())
    }

    /// Binds one or more descriptor sets.
    ///
    /// # Safety
    ///
    /// `layout` and every set in `sets` must be valid and compatible with the
    /// bound pipeline.
    pub unsafe fn set_descriptor_sets(
        &self,
        device: &ash::Device,
        bind_point: vk::PipelineBindPoint,
        layout: vk::PipelineLayout,
        first_set: u32,
        sets: &[vk::DescriptorSet],
    ) -> Result<()> {
        self.ensure_recording("set_descriptor_sets")?;
        if sets.is_empty() {
            return Ok(());
        }
        unsafe {
            device.cmd_bind_descriptor_sets(self.buffer, bind_point, layout, first_set, sets, &[]);
        }
        Ok(())
    }

    /// Records a non-indexed draw call.
    ///
    /// # Safety
    ///
    /// A compatible graphics pipeline and render pass must be active.
    pub unsafe fn draw(
        &self,
        device: &ash::Device,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    ) -> Result<()> {
        self.ensure_recording("draw")?;
        if !self.in_render_pass {
            bail!("draw requires an active render pass");
        }
        unsafe {
            device.cmd_draw(
                self.buffer,
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
            );
        }
        Ok(())
    }

    /// Records an indexed draw call.
    ///
    /// # Safety
    ///
    /// A compatible graphics pipeline, index buffer, and render pass must be
    /// active.
    pub unsafe fn draw_indexed(
        &self,
        device: &ash::Device,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) -> Result<()> {
        self.ensure_recording("draw_indexed")?;
        if !self.in_render_pass {
            bail!("draw_indexed requires an active render pass");
        }
        unsafe {
            device.cmd_draw_indexed(
                self.buffer,
                index_count,
                instance_count,
                first_index,
                vertex_offset,
                first_instance,
            );
        }
        Ok(())
    }

    /// Records a compute dispatch (outside any render pass).
    ///
    /// # Safety
    ///
    /// A compatible compute pipeline and descriptor sets must be bound.
    pub unsafe fn dispatch(
        &self,
        device: &ash::Device,
        group_x: u32,
        group_y: u32,
        group_z: u32,
    ) -> Result<()> {
        self.ensure_outside_render_pass("dispatch")?;
        unsafe { device.cmd_dispatch(self.buffer, group_x, group_y, group_z) };
        Ok(())
    }

    /// Records a buffer-to-buffer copy (outside any render pass).
    ///
    /// # Safety
    ///
    /// `src` and `dst` must be valid buffers with `TRANSFER_SRC` /
    /// `TRANSFER_DST` usage and sufficient size.
    pub unsafe fn copy_buffer(
        &self,
        device: &ash::Device,
        src: vk::Buffer,
        dst: vk::Buffer,
        src_offset: u64,
        dst_offset: u64,
        size: u64,
    ) -> Result<()> {
        self.ensure_outside_render_pass("copy_buffer")?;
        if size == 0 {
            return Ok(());
        }
        let region = [vk::BufferCopy::default()
            .src_offset(src_offset)
            .dst_offset(dst_offset)
            .size(size)];
        unsafe { device.cmd_copy_buffer(self.buffer, src, dst, &region) };
        Ok(())
    }
}

/// A resettable Vulkan command pool owning a bounded set of primary
/// [`CommandList`]s.
pub struct Pool {
    pool: vk::CommandPool,
    lists: Vec<CommandList>,
}

impl Pool {
    /// Creates a `RESET_COMMAND_BUFFER` pool on `queue_family` and allocates
    /// `count` primary command lists (clamped to `[1, MAX_LISTS]`).
    ///
    /// # Safety
    ///
    /// `device` must be alive and `queue_family` a valid queue family index.
    pub unsafe fn new(device: &ash::Device, queue_family: u32, count: u32) -> Result<Self> {
        let count = pool_capacity(count);
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let pool = unsafe { device.create_command_pool(&pool_info, None) }
            .context("creating Vulkan command pool")?;
        let alloc_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(count);
        let buffers = match unsafe { device.allocate_command_buffers(&alloc_info) } {
            Ok(buffers) => buffers,
            Err(err) => {
                unsafe { device.destroy_command_pool(pool, None) };
                return Err(err).context("allocating Vulkan command lists");
            }
        };
        let lists = buffers.into_iter().map(CommandList::new).collect();
        Ok(Self { pool, lists })
    }

    pub fn len(&self) -> usize {
        self.lists.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lists.is_empty()
    }

    pub fn list(&mut self, index: usize) -> Option<&mut CommandList> {
        self.lists.get_mut(index)
    }

    /// # Safety
    ///
    /// No command buffer from this pool may still be executing on the GPU.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        self.lists.clear();
        if self.pool != vk::CommandPool::null() {
            unsafe { device.destroy_command_pool(self.pool, None) };
            self.pool = vk::CommandPool::null();
        }
    }
}

#[cfg(test)]
mod tests {
    use ash::vk;

    use super::{CommandList, ListState, MAX_LISTS, pool_capacity};

    #[test]
    fn pool_capacity_clamps_to_mobile_budget() {
        assert_eq!(pool_capacity(0), 1);
        assert_eq!(pool_capacity(1), 1);
        assert_eq!(pool_capacity(16), 16);
        assert_eq!(pool_capacity(MAX_LISTS), MAX_LISTS);
        assert_eq!(pool_capacity(10_000), MAX_LISTS);
    }

    #[test]
    fn new_command_list_starts_initial_and_rejects_recording_guards() {
        let list = CommandList::new(vk::CommandBuffer::null());
        assert_eq!(list.state(), ListState::Initial);
        assert!(!list.in_render_pass());
        assert!(list.ensure_recording("draw").is_err());
        assert!(list.ensure_outside_render_pass("dispatch").is_err());
    }
}

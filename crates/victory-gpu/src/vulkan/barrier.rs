//! D3D12.X resource states translated to Vulkan pipeline barriers.
//!
//! A console title describes synchronization in terms of D3D12 resource state
//! bits (`RENDER_TARGET`, `PIXEL_SHADER_RESOURCE`, `UNORDERED_ACCESS`, …).
//! Vulkan splits those into an image layout, a pipeline stage mask, and an
//! access mask. This module translates those bits, tracks per-resource states
//! to skip redundant read-only transitions, and batches barriers into a single
//! `vkCmdPipelineBarrier` call to keep Adreno TBDR passes intact.

use std::collections::HashMap;

use ash::vk::{self, Handle};

/// D3D12_RESOURCE_STATES bit constants used by Xbox GDK / D3D12.X titles.
pub struct D3d12State;

impl D3d12State {
    pub const COMMON: u32 = 0x0;
    pub const VERTEX_AND_CONSTANT_BUFFER: u32 = 0x1;
    pub const INDEX_BUFFER: u32 = 0x2;
    pub const RENDER_TARGET: u32 = 0x4;
    pub const UNORDERED_ACCESS: u32 = 0x8;
    pub const DEPTH_WRITE: u32 = 0x10;
    pub const DEPTH_READ: u32 = 0x20;
    pub const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    pub const PIXEL_SHADER_RESOURCE: u32 = 0x80;
    pub const STREAM_OUT: u32 = 0x100;
    pub const INDIRECT_ARGUMENT: u32 = 0x200;
    pub const COPY_DEST: u32 = 0x400;
    pub const COPY_SOURCE: u32 = 0x800;
    pub const PRESENT: u32 = 0x0;
    pub const GENERIC_READ: u32 = Self::VERTEX_AND_CONSTANT_BUFFER
        | Self::INDEX_BUFFER
        | Self::NON_PIXEL_SHADER_RESOURCE
        | Self::PIXEL_SHADER_RESOURCE
        | Self::INDIRECT_ARGUMENT
        | Self::COPY_SOURCE;
}

/// The Vulkan layout, stage mask, and access mask corresponding to a D3D12
/// resource state bitmask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub layout: vk::ImageLayout,
    pub stage: vk::PipelineStageFlags,
    pub access: vk::AccessFlags,
}

/// Translates a D3D12 `D3D12_RESOURCE_STATES` bitmask into Vulkan barrier
/// parameters.
pub fn translate(state: u32) -> Mapping {
    if state == D3d12State::COMMON {
        return Mapping {
            layout: vk::ImageLayout::GENERAL,
            stage: vk::PipelineStageFlags::TOP_OF_PIPE,
            access: vk::AccessFlags::empty(),
        };
    }

    let mut stage = vk::PipelineStageFlags::empty();
    let mut access = vk::AccessFlags::empty();

    if state & D3d12State::VERTEX_AND_CONSTANT_BUFFER != 0 {
        stage |= vk::PipelineStageFlags::VERTEX_INPUT
            | vk::PipelineStageFlags::VERTEX_SHADER
            | vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::COMPUTE_SHADER;
        access |= vk::AccessFlags::VERTEX_ATTRIBUTE_READ | vk::AccessFlags::UNIFORM_READ;
    }
    if state & D3d12State::INDEX_BUFFER != 0 {
        stage |= vk::PipelineStageFlags::VERTEX_INPUT;
        access |= vk::AccessFlags::INDEX_READ;
    }
    if state & D3d12State::INDIRECT_ARGUMENT != 0 {
        stage |= vk::PipelineStageFlags::DRAW_INDIRECT;
        access |= vk::AccessFlags::INDIRECT_COMMAND_READ;
    }
    if state & D3d12State::RENDER_TARGET != 0 {
        stage |= vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        access |= vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE;
    }
    if state & D3d12State::UNORDERED_ACCESS != 0 {
        stage |= vk::PipelineStageFlags::VERTEX_SHADER
            | vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::COMPUTE_SHADER;
        access |= vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE;
    }
    if state & D3d12State::DEPTH_WRITE != 0 {
        stage |= vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
        access |= vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
    }
    if state & D3d12State::DEPTH_READ != 0 {
        stage |= vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
        access |= vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ;
    }
    if state & D3d12State::NON_PIXEL_SHADER_RESOURCE != 0 {
        stage |= vk::PipelineStageFlags::VERTEX_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
        access |= vk::AccessFlags::SHADER_READ;
    }
    if state & D3d12State::PIXEL_SHADER_RESOURCE != 0 {
        stage |= vk::PipelineStageFlags::FRAGMENT_SHADER;
        access |= vk::AccessFlags::SHADER_READ;
    }
    if state & D3d12State::COPY_DEST != 0 {
        stage |= vk::PipelineStageFlags::TRANSFER;
        access |= vk::AccessFlags::TRANSFER_WRITE;
    }
    if state & D3d12State::COPY_SOURCE != 0 {
        stage |= vk::PipelineStageFlags::TRANSFER;
        access |= vk::AccessFlags::TRANSFER_READ;
    }

    let layout = if state & D3d12State::RENDER_TARGET != 0 {
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    } else if state & D3d12State::DEPTH_WRITE != 0 {
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
    } else if state & D3d12State::UNORDERED_ACCESS != 0 {
        vk::ImageLayout::GENERAL
    } else if state & D3d12State::COPY_DEST != 0 {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    } else if state & D3d12State::COPY_SOURCE != 0 {
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL
    } else if state & D3d12State::DEPTH_READ != 0 {
        vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL
    } else if state
        & (D3d12State::PIXEL_SHADER_RESOURCE | D3d12State::NON_PIXEL_SHADER_RESOURCE)
        != 0
    {
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    } else {
        vk::ImageLayout::GENERAL
    };

    if stage.is_empty() {
        stage = vk::PipelineStageFlags::ALL_COMMANDS;
    }

    Mapping {
        layout,
        stage,
        access,
    }
}

/// Whether `state` includes any GPU write access that requires synchronization
/// even when transitioning back to the same state (e.g. UAV-to-UAV).
pub fn is_write_state(state: u32) -> bool {
    const WRITE_MASK: u32 = D3d12State::RENDER_TARGET
        | D3d12State::UNORDERED_ACCESS
        | D3d12State::DEPTH_WRITE
        | D3d12State::COPY_DEST
        | D3d12State::STREAM_OUT;
    state & WRITE_MASK != 0
}

/// One pending image state transition.
#[derive(Clone, Copy, Debug)]
pub struct ImageTransition {
    pub image: vk::Image,
    pub aspect: vk::ImageAspectFlags,
    pub before: u32,
    pub after: u32,
}

/// One pending buffer state transition.
#[derive(Clone, Copy, Debug)]
pub struct BufferTransition {
    pub buffer: vk::Buffer,
    pub offset: u64,
    pub size: u64,
    pub before: u32,
    pub after: u32,
}

/// Tracks the last known D3D12 resource state per Vulkan handle so redundant
/// read-to-same-read transitions can be elided while write hazards remain
/// strictly synchronized.
#[derive(Default, Debug)]
pub struct Tracker {
    states: HashMap<u64, u32>,
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears tracked states (e.g. when resetting a command list).
    pub fn clear(&mut self) {
        self.states.clear();
    }

    /// Returns the last recorded state for `handle`, or `fallback` if unseen.
    pub fn state_or(&self, handle: u64, fallback: u32) -> u32 {
        self.states.get(&handle).copied().unwrap_or(fallback)
    }

    /// Records a transition for `handle` from `before` to `after`.
    /// Returns `Some((effective_before, after))` when a barrier must be
    /// emitted, or `None` when the transition is a redundant read-only no-op.
    pub fn transition(&mut self, handle: u64, before: u32, after: u32) -> Option<(u32, u32)> {
        let effective_before = self.states.get(&handle).copied().unwrap_or(before);
        self.states.insert(handle, after);
        if effective_before == after && !is_write_state(after) {
            return None;
        }
        Some((effective_before, after))
    }

    /// Convenience helper for tracking a `vk::Image`.
    pub fn track_image(&mut self, image: vk::Image, before: u32, after: u32) -> Option<(u32, u32)> {
        self.transition(image.as_raw(), before, after)
    }

    /// Convenience helper for tracking a `vk::Buffer`.
    pub fn track_buffer(
        &mut self,
        buffer: vk::Buffer,
        before: u32,
        after: u32,
    ) -> Option<(u32, u32)> {
        self.transition(buffer.as_raw(), before, after)
    }
}

/// Records a batch of image, buffer, and optional UAV memory barriers into
/// `command` with a single `vkCmdPipelineBarrier` call.
///
/// # Safety
///
/// `command` must be in the recording state and **outside** any active render
/// pass. Every image and buffer handle must be valid.
pub unsafe fn record_barriers(
    device: &ash::Device,
    command: vk::CommandBuffer,
    images: &[ImageTransition],
    buffers: &[BufferTransition],
    uav_barrier: bool,
) {
    if images.is_empty() && buffers.is_empty() && !uav_barrier {
        return;
    }

    let mut src_stage = vk::PipelineStageFlags::empty();
    let mut dst_stage = vk::PipelineStageFlags::empty();

    let mut img_barriers = Vec::with_capacity(images.len());
    for item in images {
        let from = translate(item.before);
        let to = translate(item.after);
        src_stage |= from.stage;
        dst_stage |= to.stage;
        let old_layout = if item.before == D3d12State::COMMON {
            vk::ImageLayout::UNDEFINED
        } else {
            from.layout
        };
        img_barriers.push(
            vk::ImageMemoryBarrier::default()
                .src_access_mask(from.access)
                .dst_access_mask(to.access)
                .old_layout(old_layout)
                .new_layout(to.layout)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(item.image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(item.aspect)
                        .base_mip_level(0)
                        .level_count(vk::REMAINING_MIP_LEVELS)
                        .base_array_layer(0)
                        .layer_count(vk::REMAINING_ARRAY_LAYERS),
                ),
        );
    }

    let mut buf_barriers = Vec::with_capacity(buffers.len());
    for item in buffers {
        let from = translate(item.before);
        let to = translate(item.after);
        src_stage |= from.stage;
        dst_stage |= to.stage;
        buf_barriers.push(
            vk::BufferMemoryBarrier::default()
                .src_access_mask(from.access)
                .dst_access_mask(to.access)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(item.buffer)
                .offset(item.offset)
                .size(item.size),
        );
    }

    let mut mem_barriers = Vec::new();
    if uav_barrier {
        let uav = translate(D3d12State::UNORDERED_ACCESS);
        src_stage |= uav.stage;
        dst_stage |= uav.stage;
        mem_barriers.push(
            vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE),
        );
    }

    if src_stage.is_empty() {
        src_stage = vk::PipelineStageFlags::TOP_OF_PIPE;
    }
    if dst_stage.is_empty() {
        dst_stage = vk::PipelineStageFlags::BOTTOM_OF_PIPE;
    }

    unsafe {
        device.cmd_pipeline_barrier(
            command,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &mem_barriers,
            &buf_barriers,
            &img_barriers,
        );
    }
}

#[cfg(test)]
mod tests {
    use ash::vk;

    use super::{D3d12State, Tracker, is_write_state, translate};

    #[test]
    fn render_target_to_pixel_shader_read_maps_to_expected_layouts_and_stages() {
        let rt = translate(D3d12State::RENDER_TARGET);
        assert_eq!(rt.layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        assert!(rt.stage.contains(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT));
        assert!(rt.access.contains(vk::AccessFlags::COLOR_ATTACHMENT_WRITE));

        let ps = translate(D3d12State::PIXEL_SHADER_RESOURCE);
        assert_eq!(ps.layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert!(ps.stage.contains(vk::PipelineStageFlags::FRAGMENT_SHADER));
        assert!(ps.access.contains(vk::AccessFlags::SHADER_READ));
    }

    #[test]
    fn copy_states_map_to_transfer_layouts_and_access() {
        let dst = translate(D3d12State::COPY_DEST);
        assert_eq!(dst.layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        assert_eq!(dst.stage, vk::PipelineStageFlags::TRANSFER);
        assert_eq!(dst.access, vk::AccessFlags::TRANSFER_WRITE);

        let src = translate(D3d12State::COPY_SOURCE);
        assert_eq!(src.layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        assert_eq!(src.stage, vk::PipelineStageFlags::TRANSFER);
        assert_eq!(src.access, vk::AccessFlags::TRANSFER_READ);
    }

    #[test]
    fn depth_write_and_read_map_to_depth_stencil_layouts() {
        let dw = translate(D3d12State::DEPTH_WRITE);
        assert_eq!(dw.layout, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        assert!(dw.access.contains(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE));

        let dr = translate(D3d12State::DEPTH_READ);
        assert_eq!(dr.layout, vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL);
        assert_eq!(dr.access, vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ);
    }

    #[test]
    fn tracker_elides_redundant_reads_but_keeps_uav_hazards() {
        let mut tracker = Tracker::new();
        let id = 0x1000u64;

        // First transition COMMON -> PIXEL_SHADER_RESOURCE must emit.
        assert_eq!(
            tracker.transition(id, D3d12State::COMMON, D3d12State::PIXEL_SHADER_RESOURCE),
            Some((D3d12State::COMMON, D3d12State::PIXEL_SHADER_RESOURCE))
        );
        // Same read-only state again is elided.
        assert_eq!(
            tracker.transition(
                id,
                D3d12State::PIXEL_SHADER_RESOURCE,
                D3d12State::PIXEL_SHADER_RESOURCE
            ),
            None
        );
        // Transition to UAV must emit.
        assert_eq!(
            tracker.transition(
                id,
                D3d12State::PIXEL_SHADER_RESOURCE,
                D3d12State::UNORDERED_ACCESS
            ),
            Some((
                D3d12State::PIXEL_SHADER_RESOURCE,
                D3d12State::UNORDERED_ACCESS
            ))
        );
        // UAV -> UAV is a write hazard and must still emit.
        assert!(is_write_state(D3d12State::UNORDERED_ACCESS));
        assert_eq!(
            tracker.transition(id, D3d12State::UNORDERED_ACCESS, D3d12State::UNORDERED_ACCESS),
            Some((D3d12State::UNORDERED_ACCESS, D3d12State::UNORDERED_ACCESS))
        );
    }
}

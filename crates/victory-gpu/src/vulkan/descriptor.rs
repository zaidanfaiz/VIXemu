//! Descriptor sets, laid out from what the modules asked for.
//!
//! The backend never writes a binding table by hand: it asks each translated
//! module what it binds ([`reflect`]) and builds the layouts from the union. A
//! title's shader then works when the host has something to put in each slot,
//! which is the only remaining problem, and the one the draw has to solve
//! anyway.
//!
//! Bindless arrays are the case worth getting right early: an array binding's
//! declared length is what the layout reserves and what the set gets allocated
//! with, so a title that indexes a descriptor table costs one binding instead
//! of one per resource. A table with no declared length reserves
//! [`reflect::UNBOUNDED_CAP`], because Vulkan's layout wants a number and the
//! writer has to fill that many.

use anyhow::{Context, Result};
use ash::vk;

use super::reflect::{self, Binding};

/// One set's layout, and what it expects in each slot.
pub struct SetLayout {
    pub layout: vk::DescriptorSetLayout,
    pub bindings: Vec<Binding>,
}

/// Every set the modules use, and the pipeline layout that goes with them.
pub struct Layouts {
    pub sets: Vec<SetLayout>,
    pub pipeline: vk::PipelineLayout,
    /// The push-constant size the modules declared, in bytes.
    pub push_constants: u32,
}

impl Layouts {
    /// The set layouts, in order, for `vkAllocateDescriptorSets`.
    pub fn handles(&self) -> Vec<vk::DescriptorSetLayout> {
        self.sets.iter().map(|set| set.layout).collect()
    }

    /// The bindings of one set, which is what the writes have to fill.
    pub fn set(&self, index: usize) -> &[Binding] {
        self.sets
            .get(index)
            .map_or(&[], |set| set.bindings.as_slice())
    }

    /// # Safety
    ///
    /// The layouts must not be in use by a submitted command buffer.
    pub unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_pipeline_layout(self.pipeline, None);
            for set in &self.sets {
                device.destroy_descriptor_set_layout(set.layout, None);
            }
        }
    }
}

/// Builds the set layouts and the pipeline layout for `modules`.
///
/// `stages` is what the sets are visible to; the host's draws are one vertex
/// and one fragment stage, and a title's compute work would say compute.
pub fn layouts(
    device: &ash::Device,
    modules: &[&reflect::Module],
    stages: vk::ShaderStageFlags,
) -> Result<Layouts> {
    let set_count = modules
        .iter()
        .map(|module| module.sets())
        .max()
        .unwrap_or(0);

    let mut sets = Vec::with_capacity(set_count as usize);
    for index in 0..set_count {
        // One slot, one entry, across every module that binds to this set.
        let mut bindings: Vec<Binding> = Vec::new();
        for module in modules {
            for binding in module.set(index) {
                match bindings
                    .iter_mut()
                    .find(|existing| existing.binding == binding.binding)
                {
                    Some(existing) => existing.count = widest(existing.count, binding.count),
                    None => bindings.push(binding),
                }
            }
        }

        let descriptors: Vec<vk::DescriptorSetLayoutBinding> = bindings
            .iter()
            .map(|binding| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(binding.binding)
                    .descriptor_type(binding.kind.descriptor_type())
                    .descriptor_count(binding.reserve())
                    .stage_flags(stages)
            })
            .collect();
        let create = vk::DescriptorSetLayoutCreateInfo::default().bindings(&descriptors);
        let layout = unsafe { device.create_descriptor_set_layout(&create, None) }
            .with_context(|| format!("creating descriptor set layout {index}"))?;
        sets.push(SetLayout { layout, bindings });
    }

    let push_constants = modules
        .iter()
        .map(|module| module.push_constants)
        .max()
        .unwrap_or(0);
    let handles = sets.iter().map(|set| set.layout).collect::<Vec<_>>();
    let mut create = vk::PipelineLayoutCreateInfo::default().set_layouts(&handles);
    let range = [vk::PushConstantRange::default()
        .stage_flags(stages)
        .offset(0)
        .size(push_constants)];
    if push_constants > 0 {
        create = create.push_constant_ranges(&range);
    }
    let pipeline = unsafe { device.create_pipeline_layout(&create, None) }
        .context("creating the pipeline layout")?;

    Ok(Layouts {
        sets,
        pipeline,
        push_constants,
    })
}

/// Two modules disagreeing on how long a binding is: the wider one wins, and an
/// unbounded array is wider than any declared length.
fn widest(one: u32, other: u32) -> u32 {
    if one == 0 || other == 0 {
        0
    } else {
        one.max(other)
    }
}

/// Points every image and sampler binding in `bindings` at `view` and
/// `sampler`.
///
/// Which slot holds what comes from the reflection: a module that samples
/// through a `texture_2d` and a `sampler` gets two descriptors, one that binds
/// a combined image sampler gets one. The image is written in
/// `SHADER_READ_ONLY_OPTIMAL`, which is the layout [`super::image::Image`]
/// leaves it in.
///
/// # Safety
///
/// The set must be allocated from a layout built for these modules, and
/// neither descriptor may be in use.
pub unsafe fn bind_image(
    device: &ash::Device,
    set: vk::DescriptorSet,
    bindings: &[Binding],
    view: vk::ImageView,
    sampler: vk::Sampler,
) -> Result<()> {
    let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
    let mut plans = Vec::new();
    for binding in bindings {
        let (info, ty) = match binding.kind {
            reflect::Kind::SampledImage => (
                vk::DescriptorImageInfo::default()
                    .image_view(view)
                    .image_layout(layout),
                vk::DescriptorType::SAMPLED_IMAGE,
            ),
            reflect::Kind::CombinedImageSampler => (
                vk::DescriptorImageInfo::default()
                    .image_view(view)
                    .sampler(sampler)
                    .image_layout(layout),
                vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            ),
            reflect::Kind::Sampler => (
                vk::DescriptorImageInfo::default().sampler(sampler),
                vk::DescriptorType::SAMPLER,
            ),
            _ => continue,
        };
        plans.push((binding.binding, ty, info));
    }
    if plans.is_empty() {
        return Err(anyhow::anyhow!("the module binds no image to point at"));
    }

    let infos: Vec<vk::DescriptorImageInfo> = plans.iter().map(|(_, _, info)| *info).collect();
    let writes: Vec<vk::WriteDescriptorSet> = plans
        .iter()
        .enumerate()
        .map(|(at, (binding, ty, _))| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(*binding)
                .descriptor_type(*ty)
                .image_info(&infos[at..at + 1])
        })
        .collect();
    unsafe { device.update_descriptor_sets(&writes, &[]) };
    Ok(())
}

/// Points the texel-buffer binding in `bindings` at `view`.
///
/// # Safety
///
/// The set must be allocated from a layout built for these modules, `view` must
/// be a texel buffer view of the format the module declared, and neither may be
/// in use.
pub unsafe fn bind_texels(
    device: &ash::Device,
    set: vk::DescriptorSet,
    bindings: &[Binding],
    view: vk::BufferView,
) -> Result<()> {
    let mut plans = Vec::new();
    for binding in bindings {
        let ty = match binding.kind {
            reflect::Kind::SampledTexelBuffer => vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
            reflect::Kind::StorageTexelBuffer => vk::DescriptorType::STORAGE_TEXEL_BUFFER,
            _ => continue,
        };
        plans.push((binding.binding, ty));
    }
    if plans.is_empty() {
        return Err(anyhow::anyhow!("the module binds no texel buffer"));
    }
    let views = [view];
    let writes: Vec<vk::WriteDescriptorSet> = plans
        .iter()
        .map(|(binding, ty)| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(*binding)
                .descriptor_type(*ty)
                .texel_buffer_view(&views)
        })
        .collect();
    unsafe { device.update_descriptor_sets(&writes, &[]) };
    Ok(())
}

/// A pool large enough for one set per layout, and for `images` images and
/// samplers in each.
pub fn pool(device: &ash::Device, layouts: &Layouts) -> Result<vk::DescriptorPool> {
    let mut sizes = Vec::new();
    for kind in [
        reflect::Kind::UniformBuffer,
        reflect::Kind::StorageBuffer,
        reflect::Kind::SampledImage,
        reflect::Kind::Sampler,
        reflect::Kind::CombinedImageSampler,
        reflect::Kind::StorageImage,
        reflect::Kind::SampledTexelBuffer,
        reflect::Kind::StorageTexelBuffer,
    ] {
        let count: u32 = layouts
            .sets
            .iter()
            .flat_map(|set| set.bindings.iter())
            .filter(|binding| binding.kind == kind)
            .map(|binding| binding.reserve())
            .sum();
        if count > 0 {
            sizes.push(
                vk::DescriptorPoolSize::default()
                    .ty(kind.descriptor_type())
                    .descriptor_count(count),
            );
        }
    }
    let set_count = layouts.sets.len().max(1) as u32;
    let create = vk::DescriptorPoolCreateInfo::default()
        .max_sets(set_count)
        .pool_sizes(&sizes);
    unsafe { device.create_descriptor_pool(&create, None) }.context("creating the descriptor pool")
}

/// Default upper bound on slots in a single update-after-bind descriptor heap.
/// Mobile GPUs (such as Adreno 830) share RAM with the CPU, so a title asking
/// for a million-entry desktop heap is clamped to a safe power-of-two ceiling.
pub const MAX_HEAP_SLOTS: u32 = 65_536;

/// Rounds a requested descriptor-heap slot count up to the next power of two,
/// clamped to `[1, limit]` (where `limit` is itself floored to a power of two).
pub fn heap_capacity(requested: u32, limit: u32) -> u32 {
    let cap = limit.max(1);
    let max_pow2 = 1u32 << (31 - cap.leading_zeros());
    let need = requested.max(1);
    let pow2 = need.checked_next_power_of_two().unwrap_or(max_pow2);
    pow2.min(max_pow2)
}

/// One update-after-bind descriptor heap, matching a console's 2^n-slot
/// descriptor table (CBV/SRV/UAV or sampler heap) on Vulkan.
pub struct Heap {
    pub kind: reflect::Kind,
    pub capacity: u32,
    pub layout: vk::DescriptorSetLayout,
    pub pool: vk::DescriptorPool,
    pub set: vk::DescriptorSet,
}

impl Heap {
    /// Creates an `UPDATE_AFTER_BIND` descriptor set layout, pool, and single
    /// descriptor set sized to a power-of-two slot count capped at
    /// [`MAX_HEAP_SLOTS`].
    pub fn new(
        device: &ash::Device,
        kind: reflect::Kind,
        requested_slots: u32,
        stages: vk::ShaderStageFlags,
    ) -> Result<Self> {
        let capacity = heap_capacity(requested_slots, MAX_HEAP_SLOTS);
        let binding = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(kind.descriptor_type())
            .descriptor_count(capacity)
            .stage_flags(stages)];
        let binding_flags = [
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND,
        ];
        let mut flags_info =
            vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&binding_flags);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
            .bindings(&binding)
            .push_next(&mut flags_info);
        let layout = unsafe { device.create_descriptor_set_layout(&layout_info, None) }
            .context("creating update-after-bind descriptor heap layout")?;

        let pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(kind.descriptor_type())
            .descriptor_count(capacity)];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
            .max_sets(1)
            .pool_sizes(&pool_sizes);
        let pool = match unsafe { device.create_descriptor_pool(&pool_info, None) } {
            Ok(pool) => pool,
            Err(err) => {
                unsafe { device.destroy_descriptor_set_layout(layout, None) };
                return Err(err).context("creating update-after-bind descriptor heap pool");
            }
        };

        let layouts = [layout];
        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&layouts);
        let set = match unsafe { device.allocate_descriptor_sets(&alloc_info) } {
            Ok(sets) => sets[0],
            Err(err) => {
                unsafe {
                    device.destroy_descriptor_pool(pool, None);
                    device.destroy_descriptor_set_layout(layout, None);
                }
                return Err(err).context("allocating update-after-bind descriptor heap set");
            }
        };

        Ok(Self {
            kind,
            capacity,
            layout,
            pool,
            set,
        })
    }

    /// Writes an image or sampler descriptor into `slot`.
    ///
    /// # Safety
    ///
    /// `view` and `sampler` must remain valid while referenced by submitted work.
    pub unsafe fn write_image(
        &self,
        device: &ash::Device,
        slot: u32,
        view: vk::ImageView,
        sampler: vk::Sampler,
    ) -> Result<()> {
        if slot >= self.capacity {
            anyhow::bail!(
                "descriptor heap slot {slot} out of bounds (capacity {})",
                self.capacity
            );
        }
        let info = match self.kind {
            reflect::Kind::SampledImage => vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
            reflect::Kind::CombinedImageSampler => vk::DescriptorImageInfo::default()
                .image_view(view)
                .sampler(sampler)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
            reflect::Kind::Sampler => vk::DescriptorImageInfo::default().sampler(sampler),
            reflect::Kind::StorageImage => vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::GENERAL),
            other => anyhow::bail!("heap kind {other:?} does not accept image descriptors"),
        };
        let infos = [info];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.set)
            .dst_binding(0)
            .dst_array_element(slot)
            .descriptor_type(self.kind.descriptor_type())
            .image_info(&infos)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
        Ok(())
    }

    /// Writes a uniform or storage buffer descriptor into `slot`.
    ///
    /// # Safety
    ///
    /// `buffer` must remain valid while referenced by submitted work.
    pub unsafe fn write_buffer(
        &self,
        device: &ash::Device,
        slot: u32,
        buffer: vk::Buffer,
        offset: u64,
        range: u64,
    ) -> Result<()> {
        if slot >= self.capacity {
            anyhow::bail!(
                "descriptor heap slot {slot} out of bounds (capacity {})",
                self.capacity
            );
        }
        match self.kind {
            reflect::Kind::UniformBuffer | reflect::Kind::StorageBuffer => {}
            other => anyhow::bail!("heap kind {other:?} does not accept buffer descriptors"),
        }
        let infos = [vk::DescriptorBufferInfo::default()
            .buffer(buffer)
            .offset(offset)
            .range(range)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.set)
            .dst_binding(0)
            .dst_array_element(slot)
            .descriptor_type(self.kind.descriptor_type())
            .buffer_info(&infos)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
        Ok(())
    }

    /// Writes a uniform or storage texel-buffer view into `slot`.
    ///
    /// # Safety
    ///
    /// `view` must remain valid while referenced by submitted work.
    pub unsafe fn write_texels(
        &self,
        device: &ash::Device,
        slot: u32,
        view: vk::BufferView,
    ) -> Result<()> {
        if slot >= self.capacity {
            anyhow::bail!(
                "descriptor heap slot {slot} out of bounds (capacity {})",
                self.capacity
            );
        }
        match self.kind {
            reflect::Kind::SampledTexelBuffer | reflect::Kind::StorageTexelBuffer => {}
            other => anyhow::bail!("heap kind {other:?} does not accept texel buffer descriptors"),
        }
        let views = [view];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.set)
            .dst_binding(0)
            .dst_array_element(slot)
            .descriptor_type(self.kind.descriptor_type())
            .texel_buffer_view(&views)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
        Ok(())
    }

    /// # Safety
    ///
    /// The heap must not be in use by a submitted command buffer.
    pub unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_descriptor_set_layout(self.layout, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_HEAP_SLOTS, heap_capacity, widest};

    #[test]
    fn heap_capacity_rounds_to_power_of_two_and_clamps() {
        assert_eq!(heap_capacity(0, MAX_HEAP_SLOTS), 1);
        assert_eq!(heap_capacity(1, MAX_HEAP_SLOTS), 1);
        assert_eq!(heap_capacity(3, MAX_HEAP_SLOTS), 4);
        assert_eq!(heap_capacity(64, MAX_HEAP_SLOTS), 64);
        assert_eq!(heap_capacity(65, MAX_HEAP_SLOTS), 128);
        assert_eq!(heap_capacity(u32::MAX, MAX_HEAP_SLOTS), MAX_HEAP_SLOTS);
        assert_eq!(heap_capacity(100, 100), 64);
    }

    #[test]
    fn an_unbounded_array_wins_over_a_declared_length() {
        assert_eq!(widest(16, 4), 16);
        assert_eq!(widest(4, 16), 16);
        assert_eq!(widest(0, 16), 0);
        assert_eq!(widest(16, 0), 0);
        assert_eq!(widest(0, 0), 0);
    }
}

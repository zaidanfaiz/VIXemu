//! D3D12.X timeline fences and validated Vulkan queue submission.
//!
//! Xbox GDK / D3D12.X titles synchronize CPU and GPU work through monotonically
//! increasing 64-bit fence values (`ID3D12Fence` + `ID3D12CommandQueue::Signal`
//! / `Wait`). Vulkan 1.2 timeline semaphores match that contract one-to-one on
//! Adreno 830 (Vulkan 1.3+).

use anyhow::{Context, Result, bail};
use ash::vk;

use super::command::{CommandList, ListState};

/// Maximum command lists submitted in a single `vkQueueSubmit` batch.
pub const MAX_BATCH_LISTS: usize = 32;

/// Validates a batch of command-list count against mobile submission limits.
pub fn validate_batch_len(count: usize) -> Result<()> {
    if count == 0 {
        bail!("cannot submit an empty command-list batch");
    }
    if count > MAX_BATCH_LISTS {
        bail!("command-list batch size {count} exceeds MAX_BATCH_LISTS ({MAX_BATCH_LISTS})");
    }
    Ok(())
}

/// Pure-Rust monotonic tracker for 64-bit D3D12 fence values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonotonicValue {
    last_submitted: u64,
}

impl MonotonicValue {
    pub fn new(initial: u64) -> Self {
        Self {
            last_submitted: initial,
        }
    }

    pub fn last(&self) -> u64 {
        self.last_submitted
    }

    /// Advances the tracked value if `next` is strictly greater than the
    /// previous signal, rejecting regressions.
    pub fn advance(&mut self, next: u64) -> Result<u64> {
        if next < self.last_submitted {
            bail!(
                "timeline fence value {next} regressed below last value {}",
                self.last_submitted
            );
        }
        self.last_submitted = next;
        Ok(next)
    }
}

/// A 64-bit timeline semaphore backing a D3D12.X `ID3D12Fence`.
pub struct TimelineFence {
    semaphore: vk::Semaphore,
    tracker: MonotonicValue,
}

impl TimelineFence {
    /// Creates a Vulkan 1.2 timeline semaphore initialized to `initial_value`.
    ///
    /// # Safety
    ///
    /// `device` must have the `timelineSemaphore` feature enabled (core in
    /// Vulkan 1.2 / Adreno 830).
    pub unsafe fn new(device: &ash::Device, initial_value: u64) -> Result<Self> {
        let mut type_info = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(initial_value);
        let create_info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);
        let semaphore = unsafe { device.create_semaphore(&create_info, None) }
            .context("creating Vulkan timeline semaphore")?;
        Ok(Self {
            semaphore,
            tracker: MonotonicValue::new(initial_value),
        })
    }

    pub fn handle(&self) -> vk::Semaphore {
        self.semaphore
    }

    pub fn last_submitted(&self) -> u64 {
        self.tracker.last()
    }

    /// Reads the GPU-completed 64-bit value (`ID3D12Fence::GetCompletedValue`).
    ///
    /// # Safety
    ///
    /// `device` must own this timeline semaphore.
    pub unsafe fn completed_value(&self, device: &ash::Device) -> Result<u64> {
        unsafe { device.get_semaphore_counter_value(self.semaphore) }
            .context("querying timeline semaphore value")
    }

    /// Signals the timeline semaphore from the CPU (`ID3D12Fence::Signal`).
    ///
    /// # Safety
    ///
    /// `device` must own this timeline semaphore.
    pub unsafe fn signal_cpu(&mut self, device: &ash::Device, value: u64) -> Result<()> {
        self.tracker.advance(value)?;
        let info = vk::SemaphoreSignalInfo::default()
            .semaphore(self.semaphore)
            .value(value);
        unsafe { device.signal_semaphore(&info) }.context("signaling timeline semaphore from CPU")
    }

    /// Blocks the calling thread until the semaphore reaches `value` or
    /// `timeout_ns` expires (`SetEventOnCompletion` + wait).
    ///
    /// # Safety
    ///
    /// `device` must own this timeline semaphore.
    pub unsafe fn wait_cpu(
        &self,
        device: &ash::Device,
        value: u64,
        timeout_ns: u64,
    ) -> Result<bool> {
        let semaphores = [self.semaphore];
        let values = [value];
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        match unsafe { device.wait_semaphores(&info, timeout_ns) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(err) => Err(err).context("waiting on timeline semaphore"),
        }
    }

    /// # Safety
    ///
    /// No pending queue operation may still wait on or signal this semaphore.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        if self.semaphore != vk::Semaphore::null() {
            unsafe { device.destroy_semaphore(self.semaphore, None) };
            self.semaphore = vk::Semaphore::null();
        }
    }
}

/// One timeline-semaphore wait dependency on a queue submission.
#[derive(Clone, Copy, Debug)]
pub struct TimelineWait {
    pub semaphore: vk::Semaphore,
    pub value: u64,
    pub stage: vk::PipelineStageFlags,
}

/// One timeline-semaphore signal emitted when a queue submission completes.
#[derive(Clone, Copy, Debug)]
pub struct TimelineSignal {
    pub semaphore: vk::Semaphore,
    pub value: u64,
}

/// Submits a validated batch of closed [`CommandList`]s to `queue` with
/// optional timeline semaphore waits/signals and an optional binary host fence.
///
/// # Safety
///
/// Every handle (`queue`, command buffers, semaphores, `host_fence`) must be
/// valid and owned by `device`.
pub unsafe fn submit_batch(
    device: &ash::Device,
    queue: vk::Queue,
    lists: &[&CommandList],
    waits: &[TimelineWait],
    signals: &[TimelineSignal],
    host_fence: vk::Fence,
) -> Result<()> {
    validate_batch_len(lists.len())?;
    for (index, list) in lists.iter().enumerate() {
        if list.state() != ListState::Closed {
            bail!(
                "command list at batch index {index} is {:?}; all lists must be Closed before submit",
                list.state()
            );
        }
    }

    let cmd_handles: Vec<vk::CommandBuffer> = lists.iter().map(|l| l.handle()).collect();
    let wait_sems: Vec<vk::Semaphore> = waits.iter().map(|w| w.semaphore).collect();
    let wait_vals: Vec<u64> = waits.iter().map(|w| w.value).collect();
    let wait_stages: Vec<vk::PipelineStageFlags> = waits.iter().map(|w| w.stage).collect();
    let signal_sems: Vec<vk::Semaphore> = signals.iter().map(|s| s.semaphore).collect();
    let signal_vals: Vec<u64> = signals.iter().map(|s| s.value).collect();

    let mut timeline_info = vk::TimelineSemaphoreSubmitInfo::default()
        .wait_semaphore_values(&wait_vals)
        .signal_semaphore_values(&signal_vals);
    let mut submit = vk::SubmitInfo::default()
        .command_buffers(&cmd_handles)
        .push_next(&mut timeline_info);
    if !wait_sems.is_empty() {
        submit = submit
            .wait_semaphores(&wait_sems)
            .wait_dst_stage_mask(&wait_stages);
    }
    if !signal_sems.is_empty() {
        submit = submit.signal_semaphores(&signal_sems);
    }

    unsafe { device.queue_submit(queue, &[submit], host_fence) }
        .context("submitting Vulkan command-list batch")
}

#[cfg(test)]
mod tests {
    use super::{MAX_BATCH_LISTS, MonotonicValue, validate_batch_len};

    #[test]
    fn monotonic_value_advances_and_rejects_regression() {
        let mut mv = MonotonicValue::new(10);
        assert_eq!(mv.last(), 10);
        assert_eq!(mv.advance(10).unwrap(), 10);
        assert_eq!(mv.advance(42).unwrap(), 42);
        assert!(mv.advance(41).is_err());
        assert_eq!(mv.last(), 42);
    }

    #[test]
    fn batch_length_validation_enforces_non_empty_mobile_ceiling() {
        assert!(validate_batch_len(0).is_err());
        assert!(validate_batch_len(1).is_ok());
        assert!(validate_batch_len(MAX_BATCH_LISTS).is_ok());
        assert!(validate_batch_len(MAX_BATCH_LISTS + 1).is_err());
    }
}

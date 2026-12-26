// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Experimental Vulkan device and submission owner. Smithay 0.7.1 supplies
//! its existing loader/instance/physical-device enumeration; all commands,
//! images, and synchronization in this backend belong to one logical device.
//! The offscreen constructor is not a native DRM-device fallback.
#![allow(unsafe_code)]
use super::foreign_storage::{ForeignGemKey, ForeignStorageClaims};
pub(crate) use super::foreign_storage::{ForeignStorageClaim, ForeignStorageKey};
use ash::vk;
use lawn_toolkit::base::signal::Signal;
use smithay::backend::vulkan::{Instance, PhysicalDevice, version::Version};
use std::{
    any::Any,
    cell::{Cell, RefCell},
    ffi::CStr,
    fmt,
    rc::Rc,
};

#[derive(Clone, Debug)]
pub enum VulkanError {
    Vk(vk::Result),
    Instance(String),
    Unsupported(&'static str),
    NotReady(&'static str),
    /// An actual retained KMS client-plane claim, not a pending GPU
    /// dependency. Native promotion is currently disabled, so a normal
    /// composition encountering this must fail closed instead of retrying
    /// until a nonexistent GPU readiness fence appears.
    ForeignPlaneOwned,
    Invalid(&'static str),
    Poisoned,
    Timeout,
}
impl fmt::Display for VulkanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vk(error) => write!(f, "Vulkan error {error:?}"),
            Self::Instance(error) => write!(f, "Vulkan instance: {error}"),
            Self::Unsupported(reason) => write!(f, "Vulkan unsupported: {reason}"),
            Self::NotReady(reason) => write!(f, "Vulkan not ready: {reason}"),
            Self::ForeignPlaneOwned => {
                f.write_str("Vulkan foreign storage remains owned by a retained KMS client plane")
            }
            Self::Invalid(reason) => write!(f, "Vulkan invalid operation: {reason}"),
            Self::Poisoned => f.write_str("Vulkan device has no trustworthy completion proof"),
            Self::Timeout => f.write_str("Vulkan submission completion timed out"),
        }
    }
}
impl VulkanError {
    /// Only an unsubmitted GPU/acquire dependency may use native renderer
    /// retry scheduling. A displayed KMS owner requires an actual distinct
    /// retirement handoff, not a render readiness retry.
    pub(crate) fn is_retryable_gpu_dependency(&self) -> bool {
        matches!(self, Self::NotReady(_))
    }
}
impl std::error::Error for VulkanError {}
impl From<vk::Result> for VulkanError {
    fn from(value: vk::Result) -> Self {
        Self::Vk(value)
    }
}
pub type Result<T> = std::result::Result<T, VulkanError>;

/// Device-wide CPU staging charge across all outputs, copied surfaces and
/// compositor-owned textures. Unused/hidden surfaces must not accumulate
/// unbounded duplicate CPU bytes waiting for some future output draw.
const MAX_PENDING_UPLOAD_BYTES: usize = 512 * 1024 * 1024;
struct PendingUploadBudget {
    used: Cell<usize>,
    limit: Cell<usize>,
}
impl Default for PendingUploadBudget {
    fn default() -> Self {
        Self {
            used: Cell::new(0),
            limit: Cell::new(MAX_PENDING_UPLOAD_BYTES),
        }
    }
}
impl PendingUploadBudget {
    fn reserve(self: &Rc<Self>, bytes: usize) -> Option<PendingUploadCharge> {
        let next = self.used.get().checked_add(bytes)?;
        if next > self.limit.get() {
            return None;
        }
        self.used.set(next);
        Some(PendingUploadCharge {
            budget: self.clone(),
            bytes,
        })
    }
}
pub(crate) struct PendingUploadCharge {
    budget: Rc<PendingUploadBudget>,
    bytes: usize,
}
impl PendingUploadCharge {
    /// Only the unique unobserved CPU version can change its own charge.
    /// A failed growth leaves both the old budget and pixels valid.
    pub(crate) fn resize(&mut self, bytes: usize) -> bool {
        let used = self.budget.used.get();
        let Some(next) = used
            .checked_sub(self.bytes)
            .and_then(|n| n.checked_add(bytes))
        else {
            return false;
        };
        if bytes > self.bytes && next > self.budget.limit.get() {
            return false;
        }
        self.budget.used.set(next);
        self.bytes = bytes;
        true
    }
}
impl Drop for PendingUploadCharge {
    fn drop(&mut self) {
        self.budget.used.set(
            self.budget
                .used
                .get()
                .checked_sub(self.bytes)
                .expect("exact pending upload charge"),
        );
    }
}

// Retain only empty, reset native pools on their exact device. The total
// descriptor-slot bound prevents a large/varied pass graph from leaving
// an unbounded driver allocation cache after its real work retires.
pub(super) const MAX_IDLE_DESCRIPTOR_POOLS: usize = 32;
pub(super) const MAX_IDLE_DESCRIPTOR_SLOTS: u32 = 32 * 1024;

struct IdleDescriptorPool {
    handle: vk::DescriptorPool,
    draws: u32,
    textures: u32,
}
impl IdleDescriptorPool {
    fn slots(&self) -> u32 {
        // Only bounded, checked capacities ever enter the idle list.
        self.draws + self.textures
    }
}

/// One owner-thread logical device, on the selected actual physical adapter.
/// A native callers' DRM device identity and extension checks must precede
/// this constructor; offscreen/testing must explicitly use open_offscreen.
pub struct VulkanDevice {
    device: ash::Device,
    physical: PhysicalDevice,
    memory: vk::PhysicalDeviceMemoryProperties,
    extensions: Vec<&'static CStr>,
    queue: vk::Queue,
    queue_family: u32,
    command_pool: vk::CommandPool,
    poisoned: Cell<bool>,
    poisoned_signal: Signal<()>,
    foreign_storage: Rc<ForeignStorageClaims>,
    pending_uploads: Rc<PendingUploadBudget>,
    // Raw reset handles, no resource Rc or descriptor set contents.
    idle_descriptor_pools: RefCell<Vec<IdleDescriptorPool>>,
    #[cfg(test)]
    descriptor_pools_created: Cell<u64>,
    #[cfg(test)]
    descriptor_pools_reused: Cell<u64>,
    #[cfg(test)]
    accepted_submissions: Cell<u64>,
    #[cfg(test)]
    fence_waits: Cell<u64>,
}
impl VulkanDevice {
    pub fn enumerate() -> Result<Vec<PhysicalDevice>> {
        let instance = Instance::new(Version::VERSION_1_3, None)
            .map_err(|e| VulkanError::Instance(e.to_string()))?;
        Ok(PhysicalDevice::enumerate(&instance)?.collect())
    }
    /// Offscreen qualification only. It intentionally permits software
    /// physical devices and must not be used for production native DRM.
    pub fn open_offscreen() -> Result<Rc<Self>> {
        let mut last = VulkanError::Unsupported("no graphics-capable Vulkan 1.3 device");
        for physical in Self::enumerate()? {
            match Self::from_physical(physical, &[]) {
                Ok(device) => return Ok(device),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
    /// Create the actual device on a caller-selected physical device.
    /// Required extensions are a receipt, not silently optional. The native
    /// interop owner must select an exact DRM-matched device and supply the
    /// dependency-closed external-memory/foreign-queue/sync-fd extension set.
    pub fn from_physical(
        physical: PhysicalDevice,
        required_extensions: &[&'static CStr],
    ) -> Result<Rc<Self>> {
        if physical.api_version() < Version::VERSION_1_3 {
            return Err(VulkanError::Unsupported("Vulkan 1.3 is required"));
        }
        let mut extensions = required_extensions.to_vec();
        extensions.sort_unstable();
        extensions.dedup();
        if extensions
            .iter()
            .any(|name| !physical.has_device_extension(name))
        {
            return Err(VulkanError::Unsupported(
                "required device extension unavailable",
            ));
        }
        let instance = physical.instance().handle();
        let handle = physical.handle();
        // SAFETY: Smithay keeps the instance and enumerated physical device
        // alive. Query structures and queue properties are owned here.
        let queue_families =
            unsafe { instance.get_physical_device_queue_family_properties(handle) };
        let queue_family = queue_families
            .iter()
            .position(|family| {
                family.queue_count != 0 && family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
            })
            .ok_or(VulkanError::Unsupported("graphics queue unavailable"))?
            as u32;
        let mut v13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut v13);
        unsafe { instance.get_physical_device_features2(handle, &mut features) };
        if v13.dynamic_rendering != vk::TRUE || v13.synchronization2 != vk::TRUE {
            return Err(VulkanError::Unsupported(
                "dynamic rendering or synchronization2 unavailable",
            ));
        }
        let priorities = [1.0];
        let queue_info = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family)
            .queue_priorities(&priorities)];
        let names = extensions
            .iter()
            .map(|name| name.as_ptr())
            .collect::<Vec<_>>();
        let mut enabled = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true);
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_info)
            .enabled_extension_names(&names)
            .push_next(&mut enabled);
        // SAFETY: requested core features and queue were queried on this
        // exact physical device. Extension names were verified available.
        let device = unsafe { instance.create_device(handle, &info, None) }?;
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        let memory = unsafe { instance.get_physical_device_memory_properties(handle) };
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        let command_pool = match unsafe { device.create_command_pool(&pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe { device.destroy_device(None) };
                return Err(error.into());
            }
        };
        Ok(Rc::new(Self {
            device,
            physical,
            memory,
            extensions,
            queue,
            queue_family,
            command_pool,
            poisoned: Cell::new(false),
            poisoned_signal: Signal::default(),
            foreign_storage: Rc::new(ForeignStorageClaims::default()),
            pending_uploads: Rc::default(),
            idle_descriptor_pools: RefCell::default(),
            #[cfg(test)]
            descriptor_pools_created: Cell::new(0),
            #[cfg(test)]
            descriptor_pools_reused: Cell::new(0),
            #[cfg(test)]
            accepted_submissions: Cell::new(0),
            #[cfg(test)]
            fence_waits: Cell::new(0),
        }))
    }
    /// Lease one empty pool with the same exact descriptor capacity that the
    /// recorder previously allocated. A live/recording/submitted lease is
    /// absent from this idle list, even when its fence has become signaled.
    pub(super) fn lease_descriptor_pool(
        &self,
        draws: u32,
        textures: u32,
    ) -> Result<vk::DescriptorPool> {
        if self.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if draws == 0 {
            return Err(VulkanError::Invalid("no descriptors"));
        }
        {
            let mut idle = self.idle_descriptor_pools.borrow_mut();
            if let Some(index) = idle
                .iter()
                .position(|pool| pool.draws == draws && pool.textures == textures)
            {
                #[cfg(test)]
                self.descriptor_pools_reused
                    .set(self.descriptor_pools_reused.get() + 1);
                return Ok(idle.remove(index).handle);
            }
        }
        let mut sizes = vec![
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(draws),
        ];
        if textures > 0 {
            sizes.push(
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(textures),
            );
        }
        let info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(draws)
            .pool_sizes(&sizes);
        let handle = self.check_vk(unsafe { self.device.create_descriptor_pool(&info, None) })?;
        #[cfg(test)]
        self.descriptor_pools_created
            .set(self.descriptor_pools_created.get() + 1);
        Ok(handle)
    }
    /// Return an exclusive descriptor-pool lease. No wait here.
    ///
    /// # Safety
    /// The caller is the unique native pool lease from this device; every
    /// command referring to any allocated set was either never submitted
    /// (cannot submit later) or positively completed. Unproved command
    /// acceptance/completion retains or quarantines the lease instead.
    pub(super) unsafe fn recycle_descriptor_pool(
        &self,
        handle: vk::DescriptorPool,
        draws: u32,
        textures: u32,
    ) {
        let slots = draws.checked_add(textures);
        if self.is_poisoned() || slots.is_none_or(|n| n > MAX_IDLE_DESCRIPTOR_SLOTS) {
            unsafe { self.device.destroy_descriptor_pool(handle, None) };
            return;
        }
        // vkResetDescriptorPool invalidates/frees every set. Cached pools
        // retain neither the descriptor bindings nor their resource owners.
        let result = unsafe {
            self.device
                .reset_descriptor_pool(handle, vk::DescriptorPoolResetFlags::empty())
        };
        if let Err(error) = result {
            unsafe { self.device.destroy_descriptor_pool(handle, None) };
            if error == vk::Result::ERROR_DEVICE_LOST {
                self.poison();
            }
            return;
        }
        let evicted = {
            let mut idle = self.idle_descriptor_pools.borrow_mut();
            let mut total = idle.iter().map(IdleDescriptorPool::slots).sum::<u32>();
            let slots = slots.expect("checked idle pool capacity");
            let mut evicted = Vec::new();
            while idle.len() >= MAX_IDLE_DESCRIPTOR_POOLS
                || total + slots > MAX_IDLE_DESCRIPTOR_SLOTS
            {
                let old = idle.remove(0);
                total -= old.slots();
                evicted.push(old.handle);
            }
            idle.push(IdleDescriptorPool {
                handle,
                draws,
                textures,
            });
            evicted
        };
        // All evicted handles are reset idle pools, never GPU-owned sets.
        for handle in evicted {
            unsafe { self.device.destroy_descriptor_pool(handle, None) };
        }
    }
    fn discard_idle_descriptor_pools(&self) {
        let idle = std::mem::take(&mut *self.idle_descriptor_pools.borrow_mut());
        for pool in idle {
            unsafe { self.device.destroy_descriptor_pool(pool.handle, None) };
        }
    }
    #[cfg(test)]
    pub(super) fn descriptor_pool_activity(&self) -> (u64, u64, usize, u32) {
        let idle = self.idle_descriptor_pools.borrow();
        (
            self.descriptor_pools_created.get(),
            self.descriptor_pools_reused.get(),
            idle.len(),
            idle.iter().map(IdleDescriptorPool::slots).sum(),
        )
    }
    pub(crate) fn reserve_pending_upload(&self, bytes: usize) -> Option<PendingUploadCharge> {
        self.pending_uploads.reserve(bytes)
    }
    #[cfg(test)]
    pub(crate) fn pending_upload_bytes(&self) -> usize {
        self.pending_uploads.used.get()
    }
    #[cfg(test)]
    pub(crate) fn set_pending_upload_limit(&self, bytes: usize) {
        assert!(bytes >= self.pending_upload_bytes());
        self.pending_uploads.limit.set(bytes);
    }
    #[cfg(test)]
    pub(crate) fn queue_activity(&self) -> (u64, u64) {
        (self.accepted_submissions.get(), self.fence_waits.get())
    }
    pub(crate) fn claim_foreign_storage(
        &self,
        key: ForeignStorageKey,
    ) -> Result<ForeignStorageClaim> {
        if self.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        self.foreign_storage.acquire(key)
    }
    pub(crate) fn claim_foreign_storage_with_gem(
        &self,
        key: ForeignStorageKey,
        gem: ForeignGemKey,
    ) -> Result<ForeignStorageClaim> {
        if self.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        self.foreign_storage.acquire_with_gem(key, gem)
    }
    pub(crate) fn claim_capture_destination(
        &self,
        key: ForeignStorageKey,
        gem: ForeignGemKey,
    ) -> Result<ForeignStorageClaim> {
        if self.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        self.foreign_storage.acquire_capture_write(key, gem)
    }
    pub(crate) fn foreign_storage_claims(&self) -> &Rc<ForeignStorageClaims> {
        &self.foreign_storage
    }
    pub fn physical(&self) -> &PhysicalDevice {
        &self.physical
    }
    pub fn physical_handle(&self) -> vk::PhysicalDevice {
        self.physical.handle()
    }
    pub fn instance(&self) -> &ash::Instance {
        self.physical.instance().handle()
    }
    pub fn device(&self) -> &ash::Device {
        &self.device
    }
    pub fn queue(&self) -> vk::Queue {
        self.queue
    }
    pub fn queue_family(&self) -> u32 {
        self.queue_family
    }
    pub fn extension_enabled(&self, name: &CStr) -> bool {
        self.extensions.iter().any(|extension| *extension == name)
    }
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.get()
    }
    pub fn poison(&self) {
        if !self.poisoned.replace(true) {
            self.foreign_storage.withdraw();
            // Only proven idle handles; in-flight leases stay under the
            // submission's existing conservative quarantine.
            self.discard_idle_descriptor_pools();
            self.poisoned_signal.emit(());
        }
    }
    pub(crate) fn poisoned_signal(&self) -> &Signal<()> {
        &self.poisoned_signal
    }
    /// Record real VkResult failures at the boundary where they occur.
    /// In particular a failed allocation or command setup can report device
    /// loss before queue_submit2; subsequent frames must not reuse it.
    pub(crate) fn check_vk<T>(&self, result: std::result::Result<T, vk::Result>) -> Result<T> {
        result.map_err(|error| {
            if error == vk::Result::ERROR_DEVICE_LOST {
                self.poison();
            }
            VulkanError::Vk(error)
        })
    }
    pub fn find_memory_type(
        &self,
        bits: u32,
        required: vk::MemoryPropertyFlags,
        preferred: vk::MemoryPropertyFlags,
    ) -> Option<(u32, vk::MemoryPropertyFlags)> {
        let mut suitable = (0..self.memory.memory_type_count).filter_map(|index| {
            let flags = self.memory.memory_types[index as usize].property_flags;
            (bits & (1u32 << index) != 0 && flags.contains(required)).then_some((index, flags))
        });
        suitable
            .clone()
            .find(|(_, flags)| flags.contains(preferred))
            .or_else(|| suitable.next())
    }
    /// Allocate a transient, one-time command buffer on this device.
    pub(crate) fn command(self: &Rc<Self>) -> Result<VulkanCommand> {
        if self.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        let allocate = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let handle = self
            .check_vk(unsafe { self.device.allocate_command_buffers(&allocate) })?
            .into_iter()
            .next()
            .ok_or(VulkanError::Invalid("no command buffer allocated"))?;
        let command = VulkanCommand {
            owner: self.clone(),
            handle,
        };
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        self.check_vk(unsafe { self.device.begin_command_buffer(handle, &begin) })?;
        Ok(command)
    }
}
impl Drop for VulkanDevice {
    fn drop(&mut self) {
        // All resources hold Rc<Self>. A submitted command without a
        // completion proof is deliberately quarantined, so it keeps the
        // device alive instead of destroying GPU-referenced storage.
        self.discard_idle_descriptor_pools();
        unsafe {
            self.device.destroy_command_pool(self.command_pool, None);
            self.device.destroy_device(None);
        }
    }
}

/// Raw command recording is private to this renderer. The allocation keeps
/// its owner alive and may be freed only before submission or after proof.
pub(crate) struct VulkanCommand {
    owner: Rc<VulkanDevice>,
    handle: vk::CommandBuffer,
}
impl VulkanCommand {
    pub(crate) fn device(&self) -> &Rc<VulkanDevice> {
        &self.owner
    }
    pub(crate) fn handle(&self) -> vk::CommandBuffer {
        self.handle
    }
    pub(crate) fn submit(self, retained: Vec<Rc<dyn Any>>) -> Result<VulkanSubmission> {
        // SAFETY: This submission has no foreign wait/signal handles; the
        // caller retains every resource referenced by our private command.
        unsafe { self.submit_with(&[], &[], retained) }
    }
    /// Submit real synchronization2 commands. All referenced resources and
    /// semaphore owners must be retained until this submission proves
    /// completion. External acquire/release ownership remains on the caller.
    ///
    /// # Safety
    /// Wait and signal semaphore handles belong to this logical device,
    /// have valid binary/timeline payloads and are lifetime-pinned in
    /// retained (or a longer-lived proven owner); all command resource and
    /// queue-family/layout requirements must be satisfied.
    pub(crate) unsafe fn submit_with(
        self,
        waits: &[vk::SemaphoreSubmitInfo<'_>],
        signals: &[vk::SemaphoreSubmitInfo<'_>],
        retained: Vec<Rc<dyn Any>>,
    ) -> Result<VulkanSubmission> {
        if self.owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        let device = self.owner.device();
        self.owner
            .check_vk(unsafe { device.end_command_buffer(self.handle) })?;
        let fence = self
            .owner
            .check_vk(unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) })?;
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(self.handle)];
        let info = [vk::SubmitInfo2::default()
            .wait_semaphore_infos(waits)
            .command_buffer_infos(&commands)
            .signal_semaphore_infos(signals)];
        if let Err(error) = unsafe { device.queue_submit2(self.owner.queue, &info, fence) } {
            // A failed/device-lost submission is not a completion proof.
            // Quarantine both the command and every referenced resource.
            self.owner.poison();
            std::mem::forget(self);
            std::mem::forget(retained);
            return Err(error.into());
        }
        #[cfg(test)]
        self.owner
            .accepted_submissions
            .set(self.owner.accepted_submissions.get() + 1);
        let proof = Rc::new(VulkanFenceProof {
            owner: self.owner.clone(),
            fence,
            complete: Cell::new(false),
        });
        Ok(VulkanSubmission {
            owner: self.owner.clone(),
            command: Some(self),
            proof,
            retained: Some(retained),
        })
    }
}
impl Drop for VulkanCommand {
    fn drop(&mut self) {
        unsafe {
            self.owner
                .device
                .free_command_buffers(self.owner.command_pool, &[self.handle])
        };
    }
}

/// Exact, independently retained proof of the actual accepted command's
/// VkFence. Capture handles may observe this receipt but never own the
/// in-flight command/resources; dropping a revoked capture does not retire
/// a GPU submission or mark it complete.
pub(crate) struct VulkanFenceProof {
    owner: Rc<VulkanDevice>,
    fence: vk::Fence,
    complete: Cell<bool>,
}
impl VulkanFenceProof {
    pub(crate) fn poll(&self) -> Result<bool> {
        if self.complete.get() {
            return Ok(true);
        }
        match unsafe { self.owner.device.get_fence_status(self.fence) } {
            Ok(complete) => {
                self.complete.set(complete);
                Ok(complete)
            }
            Err(error) => {
                self.owner.poison();
                Err(error.into())
            }
        }
    }
    pub(crate) fn wait(&self, timeout_ns: u64) -> Result<bool> {
        if self.complete.get() {
            return Ok(true);
        }
        #[cfg(test)]
        self.owner.fence_waits.set(self.owner.fence_waits.get() + 1);
        match unsafe {
            self.owner
                .device
                .wait_for_fences(&[self.fence], true, timeout_ns)
        } {
            Ok(()) => {
                self.complete.set(true);
                Ok(true)
            }
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(error) => {
                self.owner.poison();
                Err(error.into())
            }
        }
    }
}
impl Drop for VulkanFenceProof {
    fn drop(&mut self) {
        if self.complete.get() || self.poll().unwrap_or(false) {
            unsafe {
                self.owner.device.destroy_fence(self.fence, None);
            }
        } else {
            // Invariant defense: VulkanSubmission always retains or
            // quarantines this proof until actual completion. If the last
            // owner somehow reaches an unproved fence, never destroy it or
            // the live device under unknown GPU work.
            self.owner.poison();
            std::mem::forget(self.owner.clone());
        }
    }
}
/// Holds every command resource through exact real fence proof; independent
/// proof readers cannot force storage retirement, and no KMS flip or capture
/// revocation manufactures GPU success.
pub struct VulkanSubmission {
    owner: Rc<VulkanDevice>,
    command: Option<VulkanCommand>,
    proof: Rc<VulkanFenceProof>,
    retained: Option<Vec<Rc<dyn Any>>>,
}
impl VulkanSubmission {
    pub(crate) fn proof(&self) -> Rc<VulkanFenceProof> {
        self.proof.clone()
    }
    pub fn poll(&mut self) -> Result<bool> {
        self.proof.poll()
    }
    pub fn wait(&mut self, timeout_ns: u64) -> Result<bool> {
        self.proof.wait(timeout_ns)
    }
    #[cfg(test)]
    pub(crate) fn retained_resources(&self) -> &[Rc<dyn Any>] {
        self.retained.as_deref().unwrap_or(&[])
    }
    /// Synchronous qualification, exceptional bounded CPU-staging pressure
    /// or a private desk snapshot without an asynchronous submission owner.
    /// Ordinary native frame scheduling does not wait.
    pub(crate) fn wait_for_proof(&mut self) -> Result<()> {
        if self.wait(5_000_000_000)? {
            Ok(())
        } else {
            Err(VulkanError::Timeout)
        }
    }
}
impl Drop for VulkanSubmission {
    fn drop(&mut self) {
        if !self.proof.poll().unwrap_or(false) {
            // No positive actual GPU proof, even if a revocable client
            // handle was dropped or an output route disappeared. Preserve
            // the command, all dependent storage, device and exact fence.
            self.owner.poison();
            if let Some(command) = self.command.take() {
                std::mem::forget(command);
            }
            if let Some(retained) = self.retained.take() {
                std::mem::forget(retained);
            }
            std::mem::forget(self.proof.clone());
        }
    }
}

#[cfg(test)]
mod foreign_storage_tests {
    use super::*;
    #[test]
    fn actual_shared_capture_fence_proof_does_not_retire_submission_storage() {
        struct DropProbe(Rc<Cell<bool>>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan device");
        let released = Rc::new(Cell::new(false));
        let storage = Rc::new(DropProbe(released.clone()));
        use crate::render::{foreign_storage::ForeignPlaneRoute, scanout::ScanoutDeviceId};
        use std::os::fd::AsFd;
        // Actual GPU command retention uses the same shared arbiter that
        // installed native KMS controllers consult. A memfd supplies only
        // kernel-object identity, never a real foreign Vulkan image/KMS FB.
        let fd = rustix::fs::memfd_create("shared-storage-queue", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        assert!(ForeignStorageKey::validated_dma_buf(fd.as_fd()).is_err());
        let drm = ScanoutDeviceId::new();
        let route = ForeignPlaneRoute::new(drm, 7);
        let gem = ForeignGemKey::new(drm, 42).unwrap();
        let other_fd =
            rustix::fs::memfd_create("shared-storage-alias", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        let alias_key = ForeignStorageKey::from_fd(other_fd.as_fd()).unwrap();
        assert_ne!(key, alias_key);
        let claims = device.foreign_storage_claims().clone();
        // Controlled positive alias identity, actual Vk command/fence owner.
        // Neither memfd is admitted as physical DMA-BUF by this fixture.
        let graphics = device.claim_foreign_storage_with_gem(key, gem).unwrap();
        assert!(claims.acquire_plane(key, route).is_err());
        let gpu_busy = match device.claim_foreign_storage_with_gem(alias_key, gem) {
            Err(error) => error,
            Ok(_) => panic!("concurrent graphics claim entered the same GEM"),
        };
        assert!(matches!(gpu_busy, VulkanError::NotReady(_)));
        assert!(gpu_busy.is_retryable_gpu_dependency());
        let assert_alias_held = || {
            let mut plane = claims.acquire_plane(alias_key, route).unwrap();
            assert!(plane.bind_gem(gem).is_err());
        };
        assert_alias_held();
        let command = device.command().unwrap();
        let mut owner = command
            .submit(vec![storage.clone() as Rc<dyn Any>, Rc::new(graphics)])
            .unwrap();
        drop(storage);
        let revoked = owner.proof();
        drop(revoked);
        assert!(!device.is_poisoned());
        assert!(!released.get());
        let reader = owner.proof();
        assert!(reader.wait(5_000_000_000).unwrap(), "exact GPU proof");
        assert!(owner.poll().unwrap());
        assert!(!released.get(), "proof reader cannot retire owner storage");
        assert!(claims.acquire_plane(key, route).is_err());
        assert_alias_held();
        drop(owner);
        assert!(released.get(), "actual owner retirement after proof");
        let mut plane = claims.acquire_plane(alias_key, route).unwrap();
        plane.bind_gem(gem).unwrap();
        let plane_busy = match device.claim_foreign_storage_with_gem(key, gem) {
            Err(error) => error,
            Ok(_) => panic!("graphics entered an actually retained plane alias"),
        };
        assert!(matches!(plane_busy, VulkanError::ForeignPlaneOwned));
        assert!(!plane_busy.is_retryable_gpu_dependency());
        assert!(matches!(
            device.claim_foreign_storage(alias_key),
            Err(VulkanError::ForeignPlaneOwned)
        ));
        // Dual-key graphics admission was atomic: no partial inode charge
        // remains after the contained existing GEM alias refused it.
        assert!(device.claim_foreign_storage(key).is_ok());
        drop(plane);
        assert!(device.claim_foreign_storage_with_gem(key, gem).is_ok());
        assert!(
            reader.poll().unwrap(),
            "proved fence survives independent reader"
        );
        drop(reader);
        assert!(!device.is_poisoned());
    }
    #[test]
    fn actual_vulkan_observed_device_loss_blocks_subsequent_command_setup() {
        let device = VulkanDevice::open_offscreen().expect("real Vulkan ICD required");
        // Inject the actual VkResult at the common checked boundary; this
        // intentionally does not damage, reset or hang a live device.
        let allocation_error = device.check_vk::<()>(Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
        assert!(matches!(
            allocation_error,
            Err(VulkanError::Vk(vk::Result::ERROR_OUT_OF_HOST_MEMORY))
        ));
        assert!(!device.is_poisoned());
        let lost = device.check_vk::<()>(Err(vk::Result::ERROR_DEVICE_LOST));
        assert!(matches!(
            lost,
            Err(VulkanError::Vk(vk::Result::ERROR_DEVICE_LOST))
        ));
        assert!(device.is_poisoned());
        assert!(matches!(device.command(), Err(VulkanError::Poisoned)));
        let key = ForeignStorageKey {
            device: 3,
            inode: 8,
        };
        assert!(matches!(
            device.claim_foreign_storage(key),
            Err(VulkanError::Poisoned)
        ));
        // The same device's actual poison edge also closes future native
        // KMS admissions, not merely Vulkan command/sampling setup.
        let route = super::super::foreign_storage::ForeignPlaneRoute::new(
            super::super::scanout::ScanoutDeviceId::new(),
            1,
        );
        assert!(
            device
                .foreign_storage_claims()
                .acquire_plane(key, route)
                .is_err()
        );
    }
    #[test]
    fn descriptor_alias_identity_is_kernel_storage_not_raw_fd_number() {
        use std::os::fd::AsFd;
        // Actual inode identity test only, not fake DMA-BUF import: the
        // production importer rejects memfd at strict sync_file ioctl.
        let fd = rustix::fs::memfd_create("native-storage-key", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let dup = fd.try_clone().unwrap();
        let different =
            rustix::fs::memfd_create("native-storage-key", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        assert_eq!(key, ForeignStorageKey::from_fd(dup.as_fd()).unwrap());
        assert_ne!(key, ForeignStorageKey::from_fd(different.as_fd()).unwrap());
    }
    #[test]
    fn exclusive_storage_claim_survives_independent_owner_and_retires_exactly() {
        let claims = Rc::new(ForeignStorageClaims::default());
        let key = ForeignStorageKey {
            device: 3,
            inode: 7,
        };
        let alias = ForeignStorageKey {
            device: 3,
            inode: 7,
        };
        let independent = ForeignStorageKey {
            device: 3,
            inode: 8,
        };
        let actual_submission = Rc::new(claims.acquire(key).unwrap());
        let recording_owner = actual_submission.clone();
        assert!(claims.acquire(alias).is_err());
        assert!(claims.acquire(independent).is_ok());
        drop(recording_owner);
        assert!(claims.acquire(alias).is_err());
        drop(actual_submission);
        assert!(claims.acquire(alias).is_ok());
    }
}

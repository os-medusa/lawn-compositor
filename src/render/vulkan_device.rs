// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Experimental Vulkan device and submission owner. Smithay 0.7.1 supplies
//! its existing loader/instance/physical-device enumeration; all commands,
//! images, and synchronization in this backend belong to one logical device.
//! The offscreen constructor is not a native DRM-device fallback.
#![allow(unsafe_code)]
use ash::vk;
use smithay::backend::vulkan::{Instance, PhysicalDevice, version::Version};
use std::{any::Any, cell::Cell, ffi::CStr, fmt, rc::Rc};

#[derive(Clone, Debug)]
pub enum VulkanError {
    Vk(vk::Result),
    Instance(String),
    Unsupported(&'static str),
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
            Self::Invalid(reason) => write!(f, "Vulkan invalid operation: {reason}"),
            Self::Poisoned => f.write_str("Vulkan device has no trustworthy completion proof"),
            Self::Timeout => f.write_str("Vulkan submission completion timed out"),
        }
    }
}
impl std::error::Error for VulkanError {}
impl From<vk::Result> for VulkanError {
    fn from(value: vk::Result) -> Self {
        Self::Vk(value)
    }
}
pub type Result<T> = std::result::Result<T, VulkanError>;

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
        }))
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
        self.poisoned.set(true);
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
        let handle = unsafe { self.device.allocate_command_buffers(&allocate) }?
            .into_iter()
            .next()
            .ok_or(VulkanError::Invalid("no command buffer allocated"))?;
        let command = VulkanCommand {
            owner: self.clone(),
            handle,
        };
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe { self.device.begin_command_buffer(handle, &begin) }?;
        Ok(command)
    }
}
impl Drop for VulkanDevice {
    fn drop(&mut self) {
        // All resources hold Rc<Self>. A submitted command without a
        // completion proof is deliberately quarantined, so it keeps the
        // device alive instead of destroying GPU-referenced storage.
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
        unsafe { device.end_command_buffer(self.handle) }?;
        let fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }?;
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
        Ok(VulkanSubmission {
            owner: self.owner.clone(),
            command: Some(self),
            fence,
            retained: Some(retained),
            complete: false,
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

/// Holds every device resource used by the GPU until the real Vulkan fence
/// proves completion. Poll/wait never manufactures a signaled fence.
pub struct VulkanSubmission {
    owner: Rc<VulkanDevice>,
    command: Option<VulkanCommand>,
    fence: vk::Fence,
    retained: Option<Vec<Rc<dyn Any>>>,
    complete: bool,
}
impl VulkanSubmission {
    pub fn poll(&mut self) -> Result<bool> {
        if self.complete {
            return Ok(true);
        }
        match unsafe { self.owner.device.get_fence_status(self.fence) } {
            Ok(complete) => {
                self.complete = complete;
                Ok(complete)
            }
            Err(error) => {
                self.owner.poison();
                Err(error.into())
            }
        }
    }
    pub fn wait(&mut self, timeout_ns: u64) -> Result<bool> {
        if self.complete {
            return Ok(true);
        }
        match unsafe {
            self.owner
                .device
                .wait_for_fences(&[self.fence], true, timeout_ns)
        } {
            Ok(()) => {
                self.complete = true;
                Ok(true)
            }
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(error) => {
                self.owner.poison();
                Err(error.into())
            }
        }
    }
    /// Synchronous qualification/CPU transfer only. Native frame scheduling
    /// must use nonblocking completion and the existing output owner.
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
        if self.complete || self.poll().unwrap_or(false) {
            unsafe { self.owner.device.destroy_fence(self.fence, None) };
        } else {
            // No proof that GPU references ended. Never use queue/device
            // idle as a fake success, nor return these allocations to any
            // frame pool. Leak the quarantined owner until process teardown.
            self.owner.poison();
            if let Some(command) = self.command.take() {
                std::mem::forget(command);
            }
            if let Some(retained) = self.retained.take() {
                std::mem::forget(retained);
            }
        }
    }
}

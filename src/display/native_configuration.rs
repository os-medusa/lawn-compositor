//! Source DrmOutput::configure native orchestration. All targets and blob
//! owners are prepared before the grouped atomic test; ownership changes
//! only for acknowledged routes, before observations are dispatched.
use super::{
    display_types::DisplayId,
    native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
};
use crate::{
    backend::drm::{
        drm_commit_coordinator::DrmCommitStatus,
        drm_output_configuration::{
            ConfigurationChange, ConfigurationRoute, GroupedConfigurationResult,
            execute_configuration_with_forward, validate_configuration,
        },
        drm_output_frames::PreparedDriverConfiguration,
        gbm_surface::{DrmGbmSurface, GbmSurfaceOptions},
        modeset_buffer::{
            HdrModesetColor, ModesetBufferOptions, copy_sdr_scanout, fill_modeset_buffer,
        },
        page_flip_events::PageFlipAdmission,
        scene_output_host::{GbmCompositedTarget, PreparedCompositedTarget},
    },
    core::native_session_runtime::NativeBackendSession,
    render::{egl_render_target::EglGbmTarget, texture::Texture},
};
use lawn_toolkit::base::geometry::Size;
use smithay::reexports::drm::control::Mode;
use std::{cell::RefCell, rc::Rc};

#[derive(Clone)]
pub struct NativeModeChange {
    pub display: DisplayId,
    pub mode: Mode,
    pub enabled: bool,
    pub blanked: bool,
    pub hdr: bool,
    pub reference_white: i32,
}
#[derive(Clone, Copy, Default)]
pub struct NativeConfigurationOptions {
    pub test_only: bool,
    pub linear_buffers: bool,
    pub keep_carried_frame: bool,
    pub carry_over_while_secure: bool,
}
pub struct PreparedNativeMode {
    // Source candidate composited storage must drop before its GBM target.
    pub driver: Option<PreparedDriverConfiguration>,
    pub target: Option<PreparedCompositedTarget>,
    pub carried: Option<Box<dyn Texture>>,
    pub park: bool,
}
fn failed(status: DrmCommitStatus, detail: impl Into<String>) -> GroupedConfigurationResult {
    GroupedConfigurationResult {
        status,
        detail: detail.into(),
        failed_device: None,
        batches: Vec::new(),
    }
}

/// Snapshot the exact per-file admission handles without servicing outputs.
/// Re-check the entire participant set, not just the next head in the group.
fn required_readers(
    heads: &[Rc<NativeBoundHead>],
    changes: &[NativeModeChange],
) -> Result<Vec<PageFlipAdmission>, GroupedConfigurationResult> {
    use DrmCommitStatus::{InvalidRequest, Invalidated};
    let mut readers = Vec::new();
    for change in changes {
        let head = heads
            .iter()
            .find(|head| head.output.binding.model().display_id == change.display.value())
            .ok_or_else(|| failed(InvalidRequest, "unknown native configuration output"))?;
        readers.extend(
            head.output
                .runtime
                .configuration_reader(change.enabled, change.blanked)
                .map_err(|_| failed(Invalidated, "native output busy"))?,
        );
    }
    if readers.iter().any(|reader| !reader.available()) {
        return Err(failed(
            Invalidated,
            "ordinary configuration has no page-flip reader",
        ));
    }
    Ok(readers)
}

impl NativeBackendSession {
    fn prepare_native_change(
        &self,
        head: &NativeBoundHead,
        change: &NativeModeChange,
        route: ConfigurationRoute,
        park: bool,
        options: NativeConfigurationOptions,
    ) -> Result<PreparedNativeMode, DrmCommitStatus> {
        use DrmCommitStatus::PreparationFailed;
        let hdr = head.output.native_hdr.as_ref();
        let peak = change
            .hdr
            .then(|| hdr.map(|h| h.peak_luminance as u16))
            .flatten();
        let runtime = &head.output.runtime;
        let reservation = runtime
            .inspect(|driver| {
                driver.reserve_configuration(
                    change.mode,
                    change.enabled,
                    change.blanked,
                    change.reference_white,
                    peak,
                )
            })
            .ok()
            .flatten()
            .ok_or(PreparationFailed)?;
        if !change.enabled {
            let driver = runtime
                .inspect(|driver| driver.complete_configuration(reservation, None))
                .ok()
                .flatten()
                .ok_or(PreparationFailed)?;
            return Ok(PreparedNativeMode {
                driver: Some(driver),
                target: None,
                carried: None,
                park,
            });
        }
        let importer = reservation
            .framebuffer_importer()
            .ok_or(PreparationFailed)?;
        let mut config = head.config.borrow().clone();
        config.mode = change.mode;
        let (w, h) = change.mode.size();
        let size = Size::new(i32::from(w), i32::from(h));
        config.scanout.mode_size = size;
        #[cfg(feature = "vulkan")]
        if let crate::backend::drm::native_backend_startup::NativeRendererOwner::Vulkan(owner) =
            &self.backend.renderer
        {
            let device = &self.backend.primary;
            if change.hdr
                || head.device.foreign_renderer
                || device.path.to_string_lossy() != head.device.path
                || importer.device_id() != device.importer.device_id()
            {
                return Err(PreparationFailed);
            }
            let mut target = owner
                .create_target(device, &config, head.device.format, options.linear_buffers)
                .map_err(|_| PreparationFailed)?;
            let buffer = owner
                .fill_black(&mut target, &config.name, size)
                .map_err(|_| PreparationFailed)?;
            let driver = runtime
                .inspect(|driver| driver.complete_configuration(reservation, Some(buffer)))
                .ok()
                .flatten()
                .ok_or(PreparationFailed)?;
            return Ok(PreparedNativeMode {
                driver: Some(driver),
                target: Some(PreparedCompositedTarget::typed(
                    &owner.renderer,
                    Box::new(target),
                )),
                carried: None,
                park,
            });
        }
        let gbm = self.backend.primary.gbm.as_ref().ok_or(PreparationFailed)?;
        let formats = if change.hdr {
            hdr.ok_or(PreparationFailed)?.formats.clone()
        } else {
            vec![0]
        };
        let renderer = self.backend.renderer.egl().ok_or(PreparationFailed)?;
        let mut transfer_failed = false;
        for format in formats {
            let allocation = DrmGbmSurface::for_output(
                gbm,
                &config,
                head.device.format,
                format,
                GbmSurfaceOptions {
                    foreign_renderer: head.device.foreign_renderer,
                    linear_buffers: options.linear_buffers,
                },
            );
            let Ok(allocation) = allocation else {
                continue;
            };
            let egl = renderer
                .try_borrow()
                .map_err(|_| PreparationFailed)?
                .context()
                .clone();
            let Ok(target) = EglGbmTarget::create(&egl, Rc::new(allocation)) else {
                continue;
            };
            let mut target = GbmCompositedTarget::new(
                Rc::new(RefCell::new(target)),
                importer.clone(),
                config.primary_plane_id,
            );
            let old_hdr = runtime
                .inspect(|driver| driver.hdr_active())
                .map_err(|_| PreparationFailed)?;
            let filled = fill_modeset_buffer(
                &mut *renderer.try_borrow_mut().map_err(|_| PreparationFailed)?,
                &mut target,
                ModesetBufferOptions {
                    output_id: &config.name,
                    size,
                    copy_scanout: !change.hdr
                        && copy_sdr_scanout(
                            options.test_only,
                            change.blanked,
                            old_hdr,
                            route.inherited_hdr,
                        ),
                    secure_scanout: route.secure_scanout,
                    carry_over_while_secure: options.carry_over_while_secure,
                    keep_carried_frame: options.keep_carried_frame,
                    hdr: peak.map(|peak| HdrModesetColor {
                        peak_luminance: f32::from(peak),
                        reference_white: change.reference_white as f32,
                    }),
                },
                // GETFB2/PRIME only exports allocation handles, not the old
                // frame's GBM pool lock or client-buffer completion claim.
                // This configuration path does not yet have a clonable old
                // storage lease spanning the carry read. Use an owned black
                // candidate; the next scene frame will reveal current content.
                || None,
            );
            let Some(filled) = filled else {
                transfer_failed |= target.transfer_unavailable();
                continue;
            };
            if change.hdr
                && (filled.buffer.primary.format != format
                    || !config
                        .scanout
                        .planes
                        .iter()
                        .find(|plane| plane.id == config.primary_plane_id)
                        .is_some_and(|plane| {
                            plane.supports_format(format, filled.buffer.primary.modifier)
                        }))
            {
                continue; // filled owner goes before target
            }
            let driver = runtime
                .inspect(|driver| driver.complete_configuration(reservation, Some(filled.buffer)))
                .ok()
                .flatten()
                .ok_or(PreparationFailed)?;
            return Ok(PreparedNativeMode {
                driver: Some(driver),
                target: Some(PreparedCompositedTarget::typed(&renderer, Box::new(target))),
                carried: filled.carried_frame,
                park,
            });
        }
        Err(if transfer_failed && !change.hdr {
            DrmCommitStatus::TransferUnavailable
        } else {
            PreparationFailed
        })
    }

    /// Interconnect the source native target allocator with the grouped
    /// transaction and perform source invalidation after incomplete rollback.
    pub fn configure_native_modes(
        &self,
        changes: &[NativeModeChange],
        options: NativeConfigurationOptions,
    ) -> GroupedConfigurationResult {
        self.configure_native_modes_with_forward(changes, options, &|| true)
    }
    pub(crate) fn configure_native_modes_with_forward(
        &self,
        changes: &[NativeModeChange],
        options: NativeConfigurationOptions,
        admit: &dyn Fn() -> bool,
    ) -> GroupedConfigurationResult {
        if self.runtime.is_stopped() {
            return failed(
                DrmCommitStatus::PreparationFailed,
                "native renderer owner withdrawn",
            );
        }
        // Capture the issuing owners before capture cancellation, which
        // can synchronously deliver application or session notifications.
        let valid = self.runtime.configuration_authority();
        if !valid() || !admit() {
            return failed(
                DrmCommitStatus::Invalidated,
                "native configuration authority unavailable",
            );
        }
        if !options.test_only && !changes.is_empty() {
            // Withdraw pending/posted pixel requests before real KMS target
            // changes, not only when the resulting layout is published.
            if let Err(error) = required_readers(&self.runtime.outputs.heads(), changes) {
                return error;
            }
            self.runtime.invalidate_capture_outputs();
        }
        let result = configure_output_targets_with_forward(
            &self.runtime.outputs,
            changes,
            options,
            valid,
            admit,
            |head, change, route, park, options| {
                self.prepare_native_change(head, change, route, park, options)
            },
        );
        if result.status == DrmCommitStatus::RollbackFailed {
            self.runtime.invalidate_outputs();
        }
        result
    }
}

/// The source DrmOutput can inject a target/acquire factory for controlled
/// tests. Native execution supplies the actual GBM/EGL target allocator.
pub fn configure_output_targets(
    outputs: &NativeInitialOutputs,
    changes: &[NativeModeChange],
    options: NativeConfigurationOptions,
    valid: impl Fn() -> bool,
    prepare: impl FnMut(
        &NativeBoundHead,
        &NativeModeChange,
        ConfigurationRoute,
        bool,
        NativeConfigurationOptions,
    ) -> Result<PreparedNativeMode, DrmCommitStatus>,
) -> GroupedConfigurationResult {
    configure_output_targets_with_forward(outputs, changes, options, valid, || true, prepare)
}
pub(crate) fn configure_output_targets_with_forward(
    outputs: &NativeInitialOutputs,
    changes: &[NativeModeChange],
    options: NativeConfigurationOptions,
    valid: impl Fn() -> bool,
    admit: impl Fn() -> bool,
    mut prepare: impl FnMut(
        &NativeBoundHead,
        &NativeModeChange,
        ConfigurationRoute,
        bool,
        NativeConfigurationOptions,
    ) -> Result<PreparedNativeMode, DrmCommitStatus>,
) -> GroupedConfigurationResult {
    use DrmCommitStatus::*;
    if !valid() || !admit() {
        return failed(
            Invalidated,
            "native topology, session, or forward admission changed",
        );
    }
    let available_heads = outputs.heads();
    let readers = match required_readers(&available_heads, changes) {
        Ok(readers) => readers,
        Err(error) => return error,
    };
    let mut heads = Vec::with_capacity(changes.len());
    let mut routes = Vec::with_capacity(changes.len());
    for change in changes {
        let Some(head) = available_heads
            .iter()
            .find(|head| head.output.binding.model().display_id == change.display.value())
        else {
            return failed(InvalidRequest, "");
        };
        let Ok(route) = head
            .output
            .runtime
            .inspect(|driver| driver.configuration_route())
        else {
            return failed(Invalidated, "native output busy");
        };
        routes.push(ConfigurationChange {
            route,
            enabled: change.enabled,
            blanked: change.blanked,
            hdr: change.hdr,
            supports_hdr: head.output.native_hdr.as_ref().is_some_and(|h| h.supported),
            reference_white: change.reference_white,
        });
        heads.push(head);
    }
    let parks = match validate_configuration(&routes) {
        Ok(parks) => parks,
        Err(error) => return failed(error.status, error.detail),
    };
    let mut guards = Vec::new();
    for head in &heads {
        match head.output.runtime.configuration_guard() {
            Ok(guard) => guards.push(guard),
            Err(_) => return failed(Invalidated, "native configuration guard unavailable"),
        }
    }
    let mut prepared = Vec::new();
    for ((head, change), (route, park)) in heads.iter().zip(changes).zip(routes.iter().zip(parks)) {
        if !valid() || !admit() {
            return failed(
                Invalidated,
                "native topology, session, or forward admission changed",
            );
        }
        if readers.iter().any(|reader| !reader.available()) {
            return failed(
                Invalidated,
                "ordinary configuration has no page-flip reader",
            );
        }
        match prepare(head, change, route.route, park, options) {
            Ok(item) => prepared.push(item),
            Err(status) => {
                return failed(
                    status,
                    format!("could not prepare {}", change.display.value()),
                );
            }
        }
    }
    let mut requests = Vec::new();
    for (head, item) in heads.iter().zip(&prepared) {
        let req = head.output.runtime.inspect(|driver| {
            driver.prepared_configuration_requests(
                head.device.path.clone(),
                item.driver.as_ref().unwrap(),
                item.park,
            )
        });
        let Ok(req) = req else {
            return failed(Invalidated, "native output busy");
        };
        requests.push(req);
    }
    // Lock every driver's current target before KMS. No post-commit borrow
    // can fail and accidentally release a newly scanned framebuffer.
    let mut locked = Vec::new();
    for (head, item) in heads.iter().zip(&prepared) {
        let Ok(lock) = head.output.runtime.lock_configuration() else {
            return failed(Invalidated, "native output busy");
        };
        if !lock.can_adopt(
            item.driver.as_ref().unwrap().enabled(),
            item.target.as_ref(),
        ) {
            return failed(PreparationFailed, "target replacement unavailable");
        }
        locked.push(lock);
    }
    let mut result =
        execute_configuration_with_forward(requests, options.test_only, &valid, &admit);
    if !options.test_only {
        // Compensation uses its own acknowledged fixed atomic property
        // even when the overall transaction failed and old buffers remain
        // adopted. TEST_ONLY and a failed/untouched batch prove nothing.
        for (route, lock) in routes.iter().zip(&mut locked) {
            if result.batches.iter().any(|batch| {
                batch.device == route.route.device && batch.committed && batch.restored
            }) {
                lock.acknowledge_fixed_refresh();
            }
        }
    }
    if !options.test_only && (result.succeeded() || result.status == RollbackFailed) {
        for (((head, change), route), (item, lock)) in heads
            .iter()
            .zip(changes)
            .zip(&routes)
            .zip(prepared.iter_mut().zip(&mut locked))
        {
            let batch = result
                .batches
                .iter()
                .find(|batch| batch.device == route.route.device)
                .unwrap();
            if !result.succeeded() && (!batch.committed || (batch.restored && !item.park)) {
                continue;
            }
            let parked = !result.succeeded() && batch.restored && item.park;
            lock.adopt(
                item.driver.take().unwrap(),
                item.target.take(),
                result.succeeded(),
                parked,
                &valid,
            );
            if change.enabled && !parked {
                let mut config = head.config.borrow_mut();
                config.mode = change.mode;
                let (w, h) = change.mode.size();
                config.scanout.mode_size = Size::new(i32::from(w), i32::from(h));
                if item.carried.is_some() {
                    head.carried_frame.replace(item.carried.take());
                }
            }
        }
    }
    drop(locked);
    for head in &heads {
        head.output.runtime.publish_configuration_events();
    }
    drop(guards);
    // Native receipts remain true even if event delivery crossed an epoch.
    // They are not permission to publish the old logical configuration.
    if result.succeeded() && !valid() {
        result.status = if options.test_only {
            Invalidated
        } else {
            RollbackFailed
        };
        result.detail = "native configuration authority changed during adoption".into();
    }
    result
}

//! Projection of a newly bound, ordinary two-head reprobe onto its one
//! drawable head. A read-only receipt is neither a new native authority nor
//! an instruction to persist the temporary layout.
use super::{
    display_configuration_validator::validate_extended,
    display_manager::DisplayManager,
    display_types::*,
    native_display_delegate::{ConfigureMode, ConfigureOperation},
    native_exact_configuration::{NativeColorPowerPolicy, NativeExactPlan},
    native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
};
use crate::backend::drm::page_flip_events::PageFlipAdmission;
use std::rc::{Rc, Weak};

/// Exact result of a successful native bind. Snapshot-only/model probes
/// cannot construct this receipt through their public entry point.
#[derive(Clone)]
pub(crate) struct ReprobeReceipt {
    hardware: HardwareSnapshot,
    epoch: u64,
    owner: Weak<NativeInitialOutputs>,
    heads: Vec<Weak<NativeBoundHead>>,
}
impl ReprobeReceipt {
    pub(crate) fn bound(
        hardware: &HardwareSnapshot,
        outputs: &Rc<NativeInitialOutputs>,
        epoch: u64,
    ) -> Self {
        Self {
            hardware: hardware.clone(),
            epoch,
            owner: Rc::downgrade(outputs),
            heads: outputs.heads().iter().map(Rc::downgrade).collect(),
        }
    }
    fn owns_heads(&self, outputs: &NativeInitialOutputs) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|owner| std::ptr::eq(owner.as_ref(), outputs))
            && {
                let current = outputs.heads();
                current.len() == self.heads.len()
                    && current
                        .iter()
                        .zip(&self.heads)
                        .all(|(head, previous)| previous.ptr_eq(&Rc::downgrade(head)))
            }
    }
    fn current(
        &self,
        outputs: &NativeInitialOutputs,
        hardware: &HardwareSnapshot,
        epoch: u64,
    ) -> bool {
        self.epoch == epoch && self.hardware == *hardware && self.owns_heads(outputs)
    }
}

/// Captured after choosing the exact surviving head, kept across the posted
/// TEST/COMMIT boundary. The admission checks are FORWARD ONLY: they never
/// revoke compensation authority or rewrite a completed KMS receipt.
pub(crate) struct RescueReceipt {
    reprobe: ReprobeReceipt,
    selected: DisplayConfiguration,
    a: DisplayId,
    b: DisplayId,
    ready: PageFlipAdmission,
    terminal: PageFlipAdmission,
}
impl RescueReceipt {
    pub(crate) fn forward(&self, outputs: &NativeInitialOutputs) -> bool {
        self.reprobe.owns_heads(outputs) && self.ready.available() && self.terminal.terminal_loss()
    }
    fn empty_baseline(
        manager: &DisplayManager,
        hardware: &HardwareSnapshot,
        request: &DisplayConfiguration,
    ) -> bool {
        manager.applied().is_some_and(|applied| {
            applied.compositor_instance_id == hardware.compositor_instance_id
                && applied.topology_generation == hardware.topology_generation
                && applied.revision == request.base.applied_revision
                && applied.logical_displays.is_empty()
                && applied.physical_displays.len() == 2
                && applied.physical_displays.iter().all(|p| {
                    p.current_mode.is_none()
                        && hardware.displays.iter().any(|h| {
                            h.session_id == p.session_id && h.persistent_key == p.persistent_key
                        })
                })
        })
    }
    fn ordinary(
        policy: &NativeColorPowerPolicy,
        operation: &ConfigureOperation,
        hardware: &HardwareSnapshot,
        request: &DisplayConfiguration,
    ) -> bool {
        operation.ordinary_active()
            && !policy.secure_scanout
            && !policy.startup_cover_showing
            && policy.color_transform.is_identity()
            && !request.restoring_preview
            && hardware.displays.len() == 2
            && request.displays.len() == 2
            && request.displays.iter().all(|d| {
                !policy.is_powered_off(&d.display)
                    && hardware
                        .displays
                        .iter()
                        .any(|h| h.session_id == d.display && !d.color.unwrap_or(h.color).hdr)
            })
    }
    fn choose(
        reprobe: &ReprobeReceipt,
        outputs: &NativeInitialOutputs,
        epoch: u64,
        manager: &DisplayManager,
        policy: &NativeColorPowerPolicy,
        operation: &ConfigureOperation,
        request: &DisplayConfiguration,
    ) -> Option<Self> {
        let hardware = manager.hardware()?;
        if !request.allow_mode_fallback
            || !request.displays.iter().all(|d| d.enabled)
            || !reprobe.current(outputs, &hardware, epoch)
            || !Self::ordinary(policy, operation, &hardware, request)
            || !Self::empty_baseline(manager, &hardware, request)
            || !validate_extended(&hardware, request.base.applied_revision, request).succeeded
        {
            return None;
        }
        let heads = outputs.heads();
        let [first, second] = heads.as_slice() else {
            return None;
        };
        let sample = |head: &NativeBoundHead| {
            let id = DisplayId::new(head.output.binding.model().display_id);
            if !hardware
                .displays
                .iter()
                .any(|h| h.session_id == id && h.device_path == head.device.path)
            {
                return None;
            }
            let (route, reader) = head
                .output
                .runtime
                .disabled_reprobe_reader()
                .ok()
                .flatten()?;
            Some((id, route.device, reader))
        };
        let (a, ad, ar) = sample(first)?;
        let (b, bd, br) = sample(second)?;
        if a == b || ad == bd {
            return None;
        }
        let (a, b, ready, terminal) = if ar.available() && br.terminal_loss() {
            (a, b, ar, br)
        } else if br.available() && ar.terminal_loss() {
            (b, a, br, ar)
        } else {
            return None;
        };
        let mut selected = request.clone();
        selected.allow_mode_fallback = false;
        for entry in &mut selected.displays {
            entry.enabled = entry.display == a;
        }
        selected.primary = a.clone();
        selected.placements.clear();
        selected.mirror_groups.clear();
        let checked = validate_extended(&hardware, request.base.applied_revision, &selected);
        checked.succeeded.then_some(Self {
            reprobe: reprobe.clone(),
            selected: checked.normalized,
            a,
            b,
            ready,
            terminal,
        })
    }
    pub(crate) fn current(
        &self,
        outputs: &NativeInitialOutputs,
        epoch: u64,
        manager: &DisplayManager,
        policy: &NativeColorPowerPolicy,
        operation: &ConfigureOperation,
        request: &DisplayConfiguration,
    ) -> bool {
        let Some(hardware) = manager.hardware() else {
            return false;
        };
        if request != &self.selected
            || !self.reprobe.current(outputs, &hardware, epoch)
            || !Self::ordinary(policy, operation, &hardware, request)
            || !Self::empty_baseline(manager, &hardware, request)
            || !self.forward(outputs)
        {
            return false;
        }
        let heads = outputs.heads();
        for (id, expected) in [(&self.a, &self.ready), (&self.b, &self.terminal)] {
            let Some(head) = heads
                .iter()
                .find(|h| h.output.binding.model().display_id == id.value())
            else {
                return false;
            };
            let Ok(Some((_, reader))) = head.output.runtime.disabled_reprobe_reader() else {
                return false;
            };
            if !reader.same_source(expected) {
                return false;
            }
        }
        self.forward(outputs)
    }
    pub(crate) fn matches_plan(&self, plan: &NativeExactPlan) -> bool {
        // A must actually be enabled; B must be explicitly disabled by the
        // grouped native transaction, not omitted as already logically off.
        plan.changes.len() == 2
            && plan
                .changes
                .iter()
                .any(|c| c.display == self.a && c.enabled && !c.blanked && !c.hdr)
            && plan
                .changes
                .iter()
                .any(|c| c.display == self.b && !c.enabled && !c.blanked && !c.hdr)
    }
    fn stale() -> ConfigurationResult {
        ConfigurationResult {
            error: DisplayError {
                code: DisplayErrorCode::StaleConfiguration,
                message: "Native reprobe rescue admission changed before issue".into(),
                affected_displays: vec![],
            },
            ..Default::default()
        }
    }
}

/// None: ordinary configuration, unchanged. Some: exactly one bounded
/// projection attempt, not a fallback loop on arbitrary StaleConfiguration.
pub(crate) fn configure_reprobe_rescue(
    outputs: &NativeInitialOutputs,
    epoch: impl Fn() -> u64,
    manager: &DisplayManager,
    policy: &mut NativeColorPowerPolicy,
    operation: &ConfigureOperation,
    request: &DisplayConfiguration,
    mode: ConfigureMode,
    exact: impl FnOnce(
        &mut NativeColorPowerPolicy,
        &DisplayConfiguration,
        ConfigureMode,
        &RescueReceipt,
    ) -> ConfigurationResult,
) -> Option<ConfigurationResult> {
    if let Some(receipt) = operation.rescue() {
        if mode != ConfigureMode::Commit
            || !receipt.current(outputs, epoch(), manager, policy, operation, request)
        {
            return Some(RescueReceipt::stale());
        }
        return Some(exact(policy, request, mode, receipt));
    }
    if mode != ConfigureMode::TestOnly {
        return None;
    }
    let receipt = RescueReceipt::choose(
        operation.reprobe()?,
        outputs,
        epoch(),
        manager,
        policy,
        operation,
        request,
    )?;
    let mut result = exact(policy, &receipt.selected, mode, &receipt);
    if !result.succeeded {
        return Some(result);
    }
    if !receipt.current(
        outputs,
        epoch(),
        manager,
        policy,
        operation,
        &receipt.selected,
    ) {
        return Some(RescueReceipt::stale());
    }
    result.selected = Some(receipt.selected.clone());
    result.degraded = true;
    result.error = DisplayError {
        code: DisplayErrorCode::None,
        message: "Restored drawable output; peer DRM page-flip reader is terminal".into(),
        affected_displays: vec![receipt.b.clone()],
    };
    if !operation.record_rescue(receipt) {
        return Some(RescueReceipt::stale());
    }
    Some(result)
}

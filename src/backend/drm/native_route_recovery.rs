//! Source DrmBackend::tryNextConfigurationResources route alternatives.
//! The caller has already tried linear buffers and no native head is lit.
use super::native_reprobe::previous_output;
use crate::{
    compositor::output::Output,
    core::native_session_runtime::NativeBackendSession,
    display::{
        native_discovery::{NativeOutputDescription, populate_output_model},
        native_exact_configuration::native_output_states,
    },
    render::color_transform::ColorTransform,
};
use smithay::reexports::drm::control::Device as _;
use std::{collections::BTreeMap, rc::Rc};

pub fn next_route_alternative(current: i32) -> Option<i32> {
    (0..7).contains(&current).then(|| current + 1)
}
impl NativeBackendSession {
    /// Source retains the same public output list while trying alternative
    /// native CRTC/plane assignments. This is a startup/recovery operation,
    /// never a replacement of working lit outputs.
    pub fn try_next_route_alternative(
        &self,
        alternatives: &mut BTreeMap<String, i32>,
        experimental_hdr_enabled: bool,
        color: ColorTransform,
        operation_current: impl Fn() -> bool,
    ) -> bool {
        if !operation_current() {
            return false;
        }
        let Ok(states) = native_output_states(&self.runtime.outputs) else {
            return false;
        };
        if !operation_current()
            || states.is_empty()
            || states.iter().any(|output| output.enabled)
            || self.runtime.is_stopped()
            || !self.backend.session.is_active()
        {
            return false;
        }
        let epoch = self.runtime.topology_epoch();
        let current = || {
            operation_current()
                && !self.runtime.is_stopped()
                && self.backend.session.is_active()
                && self.runtime.topology_epoch() == epoch
        };
        let old = self.runtime.outputs.heads();
        let secondary = self.backend.secondary_devices();
        for (index, device) in std::iter::once(&self.backend.primary)
            .chain(secondary.iter().map(Rc::as_ref))
            .enumerate()
        {
            if !current() {
                return false;
            }
            let path = device.path.to_string_lossy().into_owned();
            let Some(alternative) =
                next_route_alternative(alternatives.get(&path).copied().unwrap_or(0))
            else {
                continue;
            };
            let group = old
                .iter()
                .filter(|head| head.device.path == path)
                .cloned()
                .collect::<Vec<_>>();
            if group.is_empty() {
                continue;
            }
            let Ok(previous) = group
                .iter()
                .map(|head| {
                    if !current() {
                        return Err(std::io::ErrorKind::Interrupted.into());
                    }
                    previous_output(head)
                })
                .collect::<std::io::Result<Vec<_>>>()
            else {
                return false;
            };
            if !current() {
                return false;
            }
            let Ok(discovery) =
                device.query_outputs(&previous, group[0].device.format, alternative, index == 0)
            else {
                continue;
            };
            if !discovery.succeeded {
                continue;
            }
            let Ok((_, heads)) = self.backend.renderer.prepare_reprobe(
                device,
                &self.backend.primary,
                discovery,
                index != 0,
            ) else {
                // Source initialization failed after discovering the route.
                self.invalidate_route_recovery();
                return false;
            };
            let names = heads
                .iter()
                .map(|head| {
                    let description = NativeOutputDescription {
                        config: head.config(),
                        device_key: &head.device().key,
                        device_path: &head.device().path,
                        driver_name: &head.device().driver,
                        foreign_renderer: head.device().foreign_renderer,
                        supports_hdr: head.hdr().supported,
                        hdr_active: false,
                        requested_reference_white: 203,
                    };
                    let mut model = Output::default();
                    populate_output_model(&description, &mut model);
                    model.name
                })
                .collect::<Vec<_>>();
            let models = group
                .iter()
                .map(|head| head.output.binding.model())
                .collect::<Vec<_>>();
            if names.iter().ne(models.iter().map(|model| &model.name)) {
                self.invalidate_route_recovery();
                return false;
            }
            if !current() {
                return false;
            }
            let Ok(replacements) =
                self.bind_alternative_heads(heads, &models, experimental_hdr_enabled, color)
            else {
                self.invalidate_route_recovery();
                return false;
            };
            if !current() {
                return false;
            }
            let Ok(resources) = device.fd().resource_handles() else {
                return false;
            };
            let connectors = resources
                .connectors()
                .iter()
                .map(|handle| u32::from(*handle))
                .collect::<Vec<_>>();
            // Compute the exact keep route policy before retiring old heads.
            let retirements = group
                .iter()
                .zip(&replacements)
                .map(|(old, replacement)| {
                    let Ok(old) = old.config.try_borrow() else {
                        return None;
                    };
                    let Ok(replacement) = replacement.config.try_borrow() else {
                        return None;
                    };
                    let survived = connectors.contains(&old.scanout.connector_id);
                    let keep = old.scanout.connector_id == replacement.scanout.connector_id
                        && old.scanout.crtc_id == replacement.scanout.crtc_id
                        && old.primary_plane_id == replacement.primary_plane_id;
                    Some((survived, keep))
                })
                .collect::<Option<Vec<_>>>();
            let Some(retirements) = retirements else {
                return false;
            };
            if !current() {
                return false;
            }
            for (head, (survived, keep)) in group.iter().zip(retirements) {
                if !current()
                    || !head
                        .output
                        .runtime
                        .retire_for_reprobe(survived, keep)
                        .unwrap_or(false)
                {
                    self.invalidate_route_recovery();
                    return false;
                }
            }
            if !current() {
                self.invalidate_route_recovery();
                return false;
            }
            let mut replacements = replacements.into_iter();
            let next = old
                .iter()
                .map(|head| {
                    if head.device.path == path {
                        replacements.next().expect("same output list")
                    } else {
                        head.clone()
                    }
                })
                .collect();
            // Source bindFrames rebinds the same models, so the existing
            // wl_output list and persistent display IDs are not changed.
            self.runtime.outputs.replace_heads(next);
            self.runtime.rebind_head_subscriptions();
            alternatives.insert(path, alternative);
            return true;
        }
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_route_alternative_bound() {
        for current in 0..7 {
            assert_eq!(next_route_alternative(current), Some(current + 1));
        }
        assert_eq!(next_route_alternative(7), None);
        assert_eq!(next_route_alternative(-1), None);
    }
}

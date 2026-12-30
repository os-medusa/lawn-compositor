// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DisplayRuntime::configure automatic recovery wrapper. Explicit
//! user previews and all commits use the exact request and never downgrade.
use super::{
    display_configuration_validator::validate_extended, display_types::*,
    native_display_delegate::ConfigureMode,
};
use crate::backend::drm::drm_mode_fallback_planner::{
    DrmFallbackHead, DrmFallbackPlan, DrmFallbackTestResult, DrmModeCandidate,
    DrmModeFallbackPlanner,
};

fn failure(code: DisplayErrorCode, message: impl Into<String>) -> ConfigurationResult {
    ConfigurationResult {
        error: DisplayError {
            code,
            message: message.into(),
            affected_displays: vec![],
        },
        ..Default::default()
    }
}
fn candidate(mode: &DisplayMode, preferred: bool) -> DrmModeCandidate {
    DrmModeCandidate {
        key: mode.stable_key(),
        width: mode.pixel_size.width,
        height: mode.pixel_size.height,
        refresh_millihz: mode.refresh_millihz,
        pixel_clock_khz: mode.pixel_clock_khz,
        preferred,
    }
}
fn key(display: &DisplaySnapshot) -> String {
    format!("{}:{}", display.device_path, display.base_connector_key)
}
/// Source DrmBackend::tryNextConfigurationResources first tries linear
/// buffers only before *any* native output is enabled. Alternate route
/// replacement is independent and follows this attempt.
pub fn can_try_linear_recovery(
    already_linear: bool,
    states: &[super::native_exact_configuration::NativeOutputState],
) -> bool {
    !already_linear && !states.is_empty() && states.iter().all(|output| !output.enabled)
}
fn hdr_retryable(code: DisplayErrorCode) -> bool {
    matches!(
        code,
        DisplayErrorCode::TestFailed
            | DisplayErrorCode::UnsupportedProperty
            | DisplayErrorCode::ResourceExhausted
    )
}
/// The backend callbacks retain the hardware epoch for the whole recovery
/// operation; resource retries and exact native candidate tests are bounded.
pub fn configure_with_fallback(
    hardware: &HardwareSnapshot,
    revision: u64,
    configuration: &DisplayConfiguration,
    phase: ConfigureMode,
    mut exact: impl FnMut(&DisplayConfiguration, ConfigureMode) -> ConfigurationResult,
    mut current: impl FnMut() -> bool,
    mut next_resources: impl FnMut() -> bool,
) -> ConfigurationResult {
    use DisplayErrorCode::*;
    if !configuration.allow_mode_fallback || phase != ConfigureMode::TestOnly {
        return exact(configuration, phase);
    }
    let validated = validate_extended(hardware, revision, configuration);
    if !validated.succeeded {
        return ConfigurationResult {
            error: validated.error,
            ..Default::default()
        };
    }
    let mut normalized = validated.normalized;
    if normalized
        .displays
        .iter()
        .any(|d| d.enabled && d.color.is_some_and(|c| c.hdr))
    {
        let mut request = normalized.clone();
        request.allow_mode_fallback = false;
        // TEST_ONLY can dispatch notifications before returning. A receipt
        // from a replaced topology can neither select nor downgrade a layout.
        let mut probe_color = |candidate: &DisplayConfiguration| {
            let stale = || {
                failure(
                    StaleConfiguration,
                    "Hardware invalidated during HDR recovery",
                )
            };
            if !current() {
                return stale();
            }
            let result = exact(candidate, ConfigureMode::TestOnly);
            if current() { result } else { stale() }
        };
        let mut probe = probe_color(&request);
        if probe.succeeded || !hdr_retryable(probe.error.code) {
            return probe;
        }
        let reason = probe.error.message.clone();
        for round in 0..2 {
            let mut changed = false;
            for display in &mut request.displays {
                let Some(color) = &mut display.color else {
                    continue;
                };
                if !color.hdr
                    || (round == 0
                        && !probe.error.affected_displays.is_empty()
                        && !probe.error.affected_displays.contains(&display.display))
                {
                    continue;
                }
                color.hdr = false;
                changed = true;
            }
            if !changed {
                continue;
            }
            probe = probe_color(&request);
            if probe.succeeded {
                probe.selected = Some(request);
                probe.degraded = true;
                probe.error.message = format!("Restored layout with SDR fallback: {reason}");
                return probe;
            }
            if !hdr_retryable(probe.error.code) {
                return probe;
            }
        }
        normalized.displays = request.displays;
    }
    let heads: Vec<_> = normalized
        .displays
        .iter()
        .map(|request| {
            let physical = hardware
                .displays
                .iter()
                .find(|item| item.session_id == request.display)
                .expect("validated physical output");
            let internal =
                !request.enabled || physical.connection_type != DisplayConnectionType::External;
            let mut modes = vec![candidate(&request.mode, true)];
            if !internal {
                modes.extend(
                    physical
                        .modes
                        .iter()
                        .filter(|mode| {
                            mode.pixel_clock_khz > 0
                                && mode.pixel_clock_khz < request.mode.pixel_clock_khz
                                && mode.pixel_size.width <= request.mode.pixel_size.width
                                && mode.pixel_size.height <= request.mode.pixel_size.height
                                && mode.refresh_millihz <= request.mode.refresh_millihz
                        })
                        .map(|mode| candidate(mode, false)),
                );
            }
            DrmFallbackHead {
                connector_name: physical.connector_name.clone(),
                base_connector_key: key(physical),
                internal,
                modes,
                ..Default::default()
            }
        })
        .collect();
    let mut last = ConfigurationResult::default();
    let mut selected = DisplayConfiguration::default();
    let mut test_rounds = 0;
    let mut diagnostics = Vec::new();
    let mut plan = DrmModeFallbackPlanner::choose(
        &heads,
        Some(&mut |modes| {
            let stop = |message: String| DrmFallbackTestResult {
                succeeded: false,
                message,
                retryable: false,
                ..Default::default()
            };
            if test_rounds >= 7 {
                return stop(last.error.message.clone());
            }
            if !current() {
                last = failure(
                    StaleConfiguration,
                    "Hardware invalidated during recovery testing",
                );
                return stop(last.error.message.clone());
            }
            selected = normalized.clone();
            selected.allow_mode_fallback = false;
            for (request, mode) in selected.displays.iter_mut().zip(modes) {
                if let Some(physical) = hardware
                    .displays
                    .iter()
                    .find(|physical| physical.session_id == request.display)
                {
                    if let Some(available) = physical
                        .modes
                        .iter()
                        .find(|available| available.stable_key() == mode.key)
                    {
                        request.mode = available.clone();
                    }
                }
            }
            let checked = validate_extended(hardware, revision, &selected);
            if !checked.succeeded {
                last = ConfigurationResult {
                    error: checked.error,
                    ..Default::default()
                };
                return DrmFallbackTestResult {
                    message: last.error.message.clone(),
                    ..Default::default()
                };
            }
            selected = checked.normalized;
            test_rounds += 1;
            last = exact(&selected, ConfigureMode::TestOnly);
            let mut resources = 0;
            while !last.succeeded
                && last.error.code == TestFailed
                && current()
                && test_rounds < 7
                && resources < 3
                && next_resources()
            {
                if !current() {
                    break;
                }
                resources += 1;
                test_rounds += 1;
                last = exact(&selected, ConfigureMode::TestOnly);
            }
            let keys = heads
                .iter()
                .zip(modes)
                .map(|(head, mode)| format!("{}={}", head.connector_name, mode.key))
                .collect::<Vec<_>>()
                .join(",");
            diagnostics.push(format!(
                "round {test_rounds} [{keys}]: {}",
                if last.succeeded {
                    "passed"
                } else {
                    &last.error.message
                }
            ));
            if !current() {
                last = failure(
                    StaleConfiguration,
                    "Hardware invalidated during recovery testing",
                );
            }
            let failed_groups = last
                .error
                .affected_displays
                .iter()
                .filter_map(|id| {
                    hardware
                        .displays
                        .iter()
                        .find(|physical| &physical.session_id == id)
                        .map(key)
                })
                .collect();
            DrmFallbackTestResult {
                succeeded: last.succeeded,
                failed_base_connector_keys: failed_groups,
                message: last.error.message.clone(),
                retryable: last.error.code == TestFailed,
            }
        }),
        7,
    );
    if plan.is_none()
        && last.error.code == TestFailed
        && test_rounds < 8
        && normalized.displays.len() > 1
        && current()
    {
        selected = normalized.clone();
        selected.allow_mode_fallback = false;
        let mut survivor = selected.primary.clone();
        for physical in &hardware.displays {
            if physical.connection_type == DisplayConnectionType::Internal
                && selected
                    .displays
                    .iter()
                    .any(|request| request.enabled && request.display == physical.session_id)
            {
                survivor = physical.session_id.clone();
            }
        }
        selected.primary = survivor.clone();
        selected.placements.clear();
        selected.mirror_groups.clear();
        let mut disabled = Vec::new();
        for request in &mut selected.displays {
            if request.display != survivor && request.enabled {
                disabled.push(request.display.value().to_owned());
            }
            request.enabled = request.display == survivor;
        }
        if !disabled.is_empty() {
            let checked = validate_extended(hardware, revision, &selected);
            if checked.succeeded {
                selected = checked.normalized;
                test_rounds += 1;
                last = exact(&selected, ConfigureMode::TestOnly);
                if !current() {
                    last = failure(
                        StaleConfiguration,
                        "Hardware invalidated during single-output rescue",
                    );
                }
                if last.succeeded {
                    plan = Some(DrmFallbackPlan {
                        modes: vec![],
                        downgraded_connectors: disabled,
                        diagnostic: "Single-output rescue".into(),
                        attempts: test_rounds,
                    });
                }
            }
        }
    }
    let Some(plan) = plan else {
        last.succeeded = false;
        last.error.message.push_str(&format!(
            "; recovery exhausted after {test_rounds} candidate rounds"
        ));
        return last;
    };
    last.degraded = !plan.downgraded_connectors.is_empty();
    last.error.code = None;
    last.error.affected_displays = selected
        .displays
        .iter()
        .zip(&normalized.displays)
        .filter(|(next, previous)| {
            next.mode.stable_key() != previous.mode.stable_key() || next.enabled != previous.enabled
        })
        .map(|(next, _)| next.display.clone())
        .collect();
    if last.degraded {
        last.error.message = format!(
            "Recovery selected a degraded configuration for {} after {test_rounds} test rounds. {}",
            plan.downgraded_connectors.join(","),
            diagnostics.join("; ")
        );
    }
    last.selected = Some(selected);
    last
}

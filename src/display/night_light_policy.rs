//! Ordinary-session Night Light preference and civil-time policy. The native
//! DisplayController owns this value; neither Settings nor IPC owns a timer
//! or output color path. Only validated intent is persisted.
use super::{
    night_light::NightLight,
    night_light_temperature::{self, KELVIN_STEP, MIN_KELVIN, NEUTRAL_KELVIN},
};
use crate::{
    core::preferences::lawn_preferences_directory, render::color_transform::ColorTransform,
};
use lawn_toolkit::base::{event_loop::EventLoop, file, json::Value, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

pub const STATUS_UNAVAILABLE: u32 = 0;
pub const STATUS_NEUTRAL: u32 = 1;
pub const STATUS_REQUESTED: u32 = 2;
pub const STATUS_DEFERRED: u32 = 3;
pub const STATUS_LEGACY: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NightLightChangeError {
    Stale,
    Unavailable,
    Invalid,
    Persistence,
}
const MINUTES_PER_DAY: u32 = 24 * 60;
const MAX_FILE_BYTES: u64 = 4096;
const SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightLightConfig {
    pub enabled: bool,
    pub mode: u32,
    pub kelvin: u32,
    pub start_minute: u32,
    pub end_minute: u32,
}
impl Default for NightLightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: 0,
            kelvin: 4500,
            start_minute: 21 * 60,
            end_minute: 7 * 60,
        }
    }
}
impl NightLightConfig {
    pub fn valid(self) -> bool {
        self.mode <= 1
            && (MIN_KELVIN..=NEUTRAL_KELVIN).contains(&self.kelvin)
            && self.kelvin.is_multiple_of(KELVIN_STEP)
            && self.start_minute < MINUTES_PER_DAY
            && self.end_minute < MINUTES_PER_DAY
            && self.start_minute != self.end_minute
    }
    /// Half-open local civil interval. Reevaluate the *current* local minute,
    /// not elapsed wall-clock duration; repeated/skipped DST hours follow
    /// their actual local clock display, including an overnight interval.
    pub fn active_at(self, minute: Option<u32>) -> Option<bool> {
        if !self.enabled {
            return Some(false);
        }
        if self.mode == 0 {
            return Some(true);
        }
        let minute = minute.filter(|m| *m < MINUTES_PER_DAY)?;
        Some(if self.start_minute < self.end_minute {
            (self.start_minute..self.end_minute).contains(&minute)
        } else {
            minute >= self.start_minute || minute < self.end_minute
        })
    }
    fn read(path: &Path) -> Option<Self> {
        let mut text = String::new();
        let input = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let meta = input.metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return None;
        }
        input
            .take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() as u64 > MAX_FILE_BYTES {
            return None;
        }
        let root = Value::parse(&text)?;
        let integer = |name: &str| match root[name] {
            Value::Number(value)
                if value.is_finite()
                    && value >= 0.
                    && value <= f64::from(u32::MAX)
                    && value.fract() == 0. =>
            {
                Some(value as u32)
            }
            _ => None,
        };
        if integer("version")? != SCHEMA {
            return None;
        }
        let Value::Bool(enabled) = root["enabled"] else {
            return None;
        };
        let config = Self {
            enabled,
            mode: integer("mode")?,
            kelvin: integer("kelvin")?,
            start_minute: integer("startMinute")?,
            end_minute: integer("endMinute")?,
        };
        config.valid().then_some(config)
    }
    fn write(self, path: &Path) -> io::Result<()> {
        if !self.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let number = |x| Value::Number(f64::from(x));
        let root = Value::object(vec![
            ("version".into(), number(SCHEMA)),
            ("enabled".into(), Value::Bool(self.enabled)),
            ("mode".into(), number(self.mode)),
            ("kelvin".into(), number(self.kelvin)),
            ("startMinute".into(), number(self.start_minute)),
            ("endMinute".into(), number(self.end_minute)),
        ]);
        let absolute = std::path::absolute(path)?;
        fs::create_dir_all(absolute.parent().unwrap_or(Path::new(".")))?;
        file::write_atomically(path, root.serialize(false))
    }
}

/// Additive DisplayConfig state, not frame/scanout proof. Status and counts
/// describe admitted/reconciled requests on current native SDR routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NightLightState {
    pub revision: u64,
    pub available: bool,
    pub can_configure: bool,
    pub config: NightLightConfig,
    pub active: bool,
    pub target_kelvin: u32,
    pub status: u32,
    pub supported_outputs: u32,
    pub requested_outputs: u32,
}
impl Default for NightLightState {
    fn default() -> Self {
        Self {
            revision: 0,
            available: false,
            can_configure: false,
            config: NightLightConfig::default(),
            active: false,
            target_kelvin: NEUTRAL_KELVIN,
            status: STATUS_UNAVAILABLE,
            supported_outputs: 0,
            requested_outputs: 0,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Intent {
    pub color: ColorTransform,
    pub active: bool,
    pub kelvin: u32,
    pub duration_ms: i64,
    pub legacy_strength: Option<f64>,
}
#[derive(Clone, Copy)]
pub(super) enum RefreshCause {
    Observation,
    ExplicitTransition,
}

impl Intent {
    pub(super) fn apply(self, light: &NightLight, cause: RefreshCause) {
        // Lifecycle and timer refreshes must not move the end of a ramp.
        // A new SetNightLight command, however, supplies its own duration.
        if light.target_color() == self.color
            && !(matches!(cause, RefreshCause::ExplicitTransition) && light.is_animating())
        {
            return;
        }
        match self.legacy_strength {
            Some(strength) => light.animate_to(strength, self.duration_ms),
            None => light.animate_color_to(self.color, self.duration_ms),
        }
    }
}
#[derive(Clone, Copy)]
struct Legacy {
    strength: f64,
    duration_ms: u32,
}

pub(super) struct NightLightPolicy {
    path: PathBuf,
    pub config: Cell<NightLightConfig>,
    pub revision: Cell<u64>,
    legacy: Cell<Option<Legacy>>,
    pub timer: Rc<Timer>,
    pub posted: Cell<bool>,
    pub startup_seen: Cell<bool>,
    pub requested: Cell<ColorTransform>,
    pub observed: RefCell<Option<NightLightState>>,
}
impl NightLightPolicy {
    pub fn new(ev: &Rc<EventLoop>, display_preferences: &Path) -> Self {
        // The existing display writer rebuilds its own JSON root; intentionally
        // keep Night Light's independent preference in the same config directory.
        let path = if display_preferences.as_os_str().is_empty() {
            lawn_preferences_directory().join("ru.medusium.lawn.NightLight.json")
        } else {
            display_preferences.with_file_name("ru.medusium.lawn.NightLight.json")
        };
        let config = NightLightConfig::read(&path).unwrap_or_default();
        let timer = Timer::new(ev);
        timer.set_interval(Duration::from_secs(30));
        Self {
            path,
            config: Cell::new(config),
            revision: Cell::new(1),
            legacy: Cell::new(None),
            timer,
            posted: Cell::new(false),
            startup_seen: Cell::new(false),
            requested: Cell::new(ColorTransform::default()),
            observed: RefCell::new(None),
        }
    }
    pub fn replace(&self, config: NightLightConfig) -> io::Result<u64> {
        if !config.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.config.get() != config {
            let revision = self
                .revision
                .get()
                .checked_add(1)
                .ok_or(io::ErrorKind::Other)?;
            config.write(&self.path)?;
            self.config.set(config);
            self.revision.set(revision);
        }
        // An explicit native configuration (including an idempotent one) is
        // the only way to leave a compatibility client's transient override.
        self.legacy.set(None);
        Ok(self.revision.get())
    }
    pub fn legacy(&self, strength: f64, duration_ms: u32) {
        self.legacy.set(Some(Legacy {
            strength: strength.clamp(0., 1.),
            duration_ms,
        }));
    }
    pub fn should_tick(&self) -> bool {
        self.legacy.get().is_none() && self.config.get().enabled && self.config.get().mode == 1
    }
    pub fn intent(&self) -> Option<Intent> {
        if let Some(legacy) = self.legacy.get() {
            return Some(Intent {
                color: NightLight::transform_for(legacy.strength),
                active: legacy.strength > 0.,
                kelvin: NEUTRAL_KELVIN
                    - ((NEUTRAL_KELVIN - MIN_KELVIN) as f64 * legacy.strength).round() as u32,
                duration_ms: i64::from(legacy.duration_ms),
                legacy_strength: Some(legacy.strength),
            });
        }
        let config = self.config.get();
        let active = config.active_at(if self.should_tick() {
            local_minute()
        } else {
            None
        })?;
        let kelvin = if active {
            config.kelvin
        } else {
            NEUTRAL_KELVIN
        };
        Some(Intent {
            color: night_light_temperature::transform(kelvin),
            active,
            kelvin,
            duration_ms: 500,
            legacy_strength: None,
        })
    }
}

#[allow(unsafe_code)]
fn local_minute() -> Option<u32> {
    // Match the existing wallpaper/auth clock's actual CLOCK_REALTIME and
    // local civil-time convention. Refresh libc's default timezone cache so
    // replacing /etc/localtime is observed without restarting Lawn.
    unsafe extern "C" {
        fn tzset();
    }
    // SAFETY: tzset takes no pointers, localtime_r receives a valid time_t and
    // initialized storage on success; this is the existing local-time ABI.
    unsafe {
        tzset();
    }
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Realtime);
    let time = libc::time_t::try_from(now.tv_sec).ok()?;
    let mut result = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::localtime_r(&time, result.as_mut_ptr()) }.is_null() {
        return None;
    }
    let local = unsafe { result.assume_init() };
    let hour = u32::try_from(local.tm_hour).ok()?;
    let minute = u32::try_from(local.tm_min).ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_legacy_duration_replaces_ramp_but_observation_keeps_its_deadline() {
        use std::time::Instant;
        let main = crate::core::main_loop::MainLoop::new().unwrap();
        let now = Rc::new(Cell::new(Instant::now()));
        let applied = Rc::new(Cell::new(ColorTransform::default()));
        let light = NightLight::with_clock(
            main.event_loop(),
            Rc::new({
                let applied = applied.clone();
                move |color| applied.set(color)
            }),
            Rc::new({
                let now = now.clone();
                move || now.get()
            }),
        );
        let storage = std::env::temp_dir().join(format!(
            "lawn-night-light-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        ));
        let policy = NightLightPolicy::new(main.event_loop(), &storage.join("display.json"));
        let advance = |ms| {
            now.set(now.get() + Duration::from_millis(ms));
            light.step_for_testing();
        };
        policy.legacy(1., 10_000);
        policy
            .intent()
            .unwrap()
            .apply(&light, RefreshCause::ExplicitTransition);
        advance(2_500);
        assert_eq!(light.strength(), 0.25);
        policy.legacy(1., 1_000);
        policy
            .intent()
            .unwrap()
            .apply(&light, RefreshCause::ExplicitTransition);
        advance(500);
        assert_eq!(light.strength(), 0.625);
        policy
            .intent()
            .unwrap()
            .apply(&light, RefreshCause::Observation);
        advance(500);
        assert!(!light.is_animating());
        assert_eq!(applied.get(), NightLight::transform_for(1.));

        policy.legacy(0., 10_000);
        policy
            .intent()
            .unwrap()
            .apply(&light, RefreshCause::ExplicitTransition);
        advance(2_500);
        policy.legacy(0., 0);
        policy
            .intent()
            .unwrap()
            .apply(&light, RefreshCause::ExplicitTransition);
        assert!(!light.is_animating());
        assert!(applied.get().is_identity());
    }
    #[test]
    fn local_intervals_wrap_and_include_only_start() {
        let mut c = NightLightConfig {
            enabled: true,
            mode: 1,
            ..Default::default()
        };
        assert_eq!(c.active_at(Some(21 * 60)), Some(true));
        assert_eq!(c.active_at(Some(0)), Some(true));
        assert_eq!(c.active_at(Some(7 * 60)), Some(false));
        assert_eq!(c.active_at(None), None);
        c.start_minute = 7 * 60;
        c.end_minute = 21 * 60;
        assert_eq!(c.active_at(Some(7 * 60)), Some(true));
        assert_eq!(c.active_at(Some(21 * 60)), Some(false));
        c.end_minute = c.start_minute;
        assert!(!c.valid());
        c.enabled = false;
        assert_eq!(c.active_at(None), Some(false));
    }
    #[test]
    fn nominal_white_is_identity_and_warmth_is_bounded() {
        assert!(night_light_temperature::transform(NEUTRAL_KELVIN).is_identity());
        let warm = night_light_temperature::transform(MIN_KELVIN);
        assert!(warm.red == 1. && warm.blue > 0. && warm.blue < warm.green && warm.green < 1.);
        let mut previous = warm;
        for kelvin in (MIN_KELVIN + KELVIN_STEP..=NEUTRAL_KELVIN).step_by(KELVIN_STEP as usize) {
            let color = night_light_temperature::transform(kelvin);
            assert!(color.green >= previous.green && color.blue >= previous.blue);
            previous = color;
        }
    }
}

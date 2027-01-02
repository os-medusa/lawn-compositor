//! Original EGL display/context/config selection. khronos-egl owns and
//! loads the native EGL API; glow provides GLES dispatch when drawing.
//! Smithay's automatic surface recreation and different context/config
//! selection would change the source behavior, so they are not used here.
#![allow(unsafe_code)]
use crate::backend::drm::gbm_surface::DrmGbmSurface;
use glow::HasContext;
use khronos_egl as egl;
use lawn_toolkit::base::geometry::Size;
use smithay::reexports::gbm::{self, AsRaw};
use std::{
    any::Any,
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    ffi::{CStr, c_void},
    fmt,
    os::fd::AsFd,
    ptr,
    rc::Rc,
    sync::Mutex,
};

pub type EglApi = egl::DynamicInstance<egl::EGL1_5>;
const PLATFORM_GBM_KHR: u32 = 0x31d7;
const PLATFORM_SURFACELESS_MESA: u32 = 0x31dd;

#[derive(Debug)]
pub enum EglError {
    Native(egl::Error),
    Load(String),
    MissingConfig,
    MissingExtension(&'static str),
    ExtensionCall(&'static str),
    WrongDisplay,
    WindowInUse,
    UnconsumedSwap,
    InvalidSize,
}
impl From<egl::Error> for EglError {
    fn from(error: egl::Error) -> Self {
        Self::Native(error)
    }
}
impl fmt::Display for EglError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Native(error) => write!(f, "{error}"),
            Self::Load(error) => write!(f, "EGL load: {error}"),
            Self::MissingConfig => write!(f, "no matching EGL config"),
            Self::MissingExtension(name) => write!(f, "missing EGL extension {name}"),
            Self::ExtensionCall(name) => write!(f, "EGL call failed: {name}"),
            Self::WrongDisplay => write!(f, "EGL surface belongs to a different display"),
            Self::WindowInUse => write!(f, "GBM window already has an EGL target"),
            Self::UnconsumedSwap => write!(f, "previous GBM swap is still unconsumed"),
            Self::InvalidSize => write!(f, "invalid EGL surface size"),
        }
    }
}
impl std::error::Error for EglError {}

/// Original token match: only ASCII spaces delimit extension names.
pub fn has_extension(list: &str, extension: &str) -> bool {
    if extension.is_empty() {
        return false;
    }
    list.as_bytes()
        .windows(extension.len())
        .enumerate()
        .any(|(start, found)| {
            if found != extension.as_bytes() {
                return false;
            }
            let end = start + found.len();
            (start == 0 || list.as_bytes()[start - 1] == b' ')
                && (end == list.len() || list.as_bytes()[end] == b' ')
        })
}

fn load_api() -> Result<Rc<EglApi>, EglError> {
    // SAFETY: load the system's native EGL implementation via established
    // khronos-egl, not code or driver libraries supplied by clients.
    unsafe { EglApi::load_required() }
        .map(Rc::new)
        .map_err(|e| EglError::Load(e.to_string()))
}

// EGL initialization is not refcounted by the native driver. Multiple
// contexts/surfaces sharing the same display must keep it initialized.
static DISPLAYS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
struct DisplayOwner {
    api: Rc<EglApi>,
    display: egl::Display,
    _native: Option<Rc<dyn Any>>,
}
impl DisplayOwner {
    fn acquire(
        api: Rc<EglApi>,
        display: egl::Display,
        native: Option<Rc<dyn Any>>,
    ) -> Result<Rc<Self>, EglError> {
        let mut users = DISPLAYS.lock().expect("EGL display registry");
        let key = display.as_ptr() as usize;
        if let Some(count) = users.get_mut(&key) {
            *count += 1;
        } else {
            api.initialize(display)?;
            users.insert(key, 1);
        }
        Ok(Rc::new(Self {
            api,
            display,
            _native: native,
        }))
    }
}
impl Drop for DisplayOwner {
    fn drop(&mut self) {
        let mut users = DISPLAYS.lock().expect("EGL display registry");
        let key = self.display.as_ptr() as usize;
        let count = users.get_mut(&key).expect("owned EGL display");
        *count -= 1;
        if *count == 0 {
            let _ = self.api.terminate(self.display);
            users.remove(&key);
        }
    }
}

fn egl_string(owner: &DisplayOwner, name: egl::Int) -> String {
    owner
        .api
        .query_string(Some(owner.display), name)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn select_config(owner: &DisplayOwner, format: u32, alpha: i32) -> Result<egl::Config, EglError> {
    let attrs = [
        egl::SURFACE_TYPE,
        if alpha < 0 {
            egl::WINDOW_BIT
        } else {
            egl::PBUFFER_BIT
        },
        egl::RENDERABLE_TYPE,
        egl::OPENGL_ES2_BIT,
        egl::RED_SIZE,
        8,
        egl::GREEN_SIZE,
        8,
        egl::BLUE_SIZE,
        8,
        egl::ALPHA_SIZE,
        alpha.max(0),
        egl::NONE,
    ];
    let mut configs = Vec::with_capacity(owner.api.matching_config_count(owner.display, &attrs)?);
    owner
        .api
        .choose_config(owner.display, &attrs, &mut configs)?;
    configs
        .into_iter()
        .find(|&config| {
            let query = if alpha < 0 {
                egl::NATIVE_VISUAL_ID
            } else {
                egl::ALPHA_SIZE
            };
            owner
                .api
                .get_config_attrib(owner.display, config, query)
                .is_ok_and(|v| {
                    if alpha < 0 {
                        v as u32 == format
                    } else {
                        v == alpha
                    }
                })
        })
        .ok_or(EglError::MissingConfig)
}

#[derive(Clone, Debug, Default)]
pub struct GlInfo {
    pub extensions: String,
    pub renderer: String,
    pub version: String,
}
fn gl_string(api: &EglApi, name: u32) -> String {
    type GetString = unsafe extern "system" fn(u32) -> *const u8;
    let Some(proc) = api.get_proc_address("glGetString") else {
        return String::new();
    };
    // SAFETY: official GLES function, called only with a current context.
    let get: GetString = unsafe { std::mem::transmute(proc) };
    let value = unsafe { get(name) };
    if value.is_null() {
        String::new()
    } else {
        // SAFETY: GL returns a terminated string owned by the current context.
        unsafe { CStr::from_ptr(value.cast()) }
            .to_string_lossy()
            .into_owned()
    }
}
fn gl_info(api: &EglApi) -> GlInfo {
    GlInfo {
        extensions: gl_string(api, glow::EXTENSIONS),
        renderer: gl_string(api, glow::RENDERER),
        version: gl_string(api, glow::VERSION),
    }
}

/// Owns the native EGLSurface and any GBM window it was created for. EGL
/// destruction runs before the native window or final display is released.
pub struct EglSurface {
    owner: Rc<DisplayOwner>,
    raw: egl::Surface,
    config: egl::Config,
    size: Size,
    _native: Option<Rc<dyn Any>>,
}
impl EglSurface {
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn ten_bit_color(&self) -> bool {
        [egl::RED_SIZE, egl::GREEN_SIZE, egl::BLUE_SIZE]
            .into_iter()
            .all(|channel| {
                self.owner
                    .api
                    .get_config_attrib(self.owner.display, self.config, channel)
                    .is_ok_and(|bits| bits >= 10)
            })
    }
    pub fn alpha_bits(&self) -> Option<i32> {
        self.owner
            .api
            .get_config_attrib(self.owner.display, self.config, egl::ALPHA_SIZE)
            .ok()
    }
    pub(super) fn raw(&self) -> egl::Surface {
        self.raw
    }
    pub(super) fn display(&self) -> egl::Display {
        self.owner.display
    }
    pub(super) fn api(&self) -> &EglApi {
        &self.owner.api
    }
}
impl Drop for EglSurface {
    fn drop(&mut self) {
        let api = &self.owner.api;
        let display = self.owner.display;
        // Original renderer::releaseTarget switches away before releasing
        // the GBM surface. Enforce that lifetime even if a safe Rust caller
        // drops a currently bound target without a separate release call.
        let current = api.get_current_surface(egl::DRAW) == Some(self.raw)
            || api.get_current_surface(egl::READ) == Some(self.raw);
        if current {
            let context = api.get_current_context();
            let detached = api.make_current(display, None, None, context).is_ok()
                || api.make_current(display, None, None, None).is_ok();
            if !detached {
                // A failing driver still owns the current native window;
                // never release the underlying GBM object prematurely.
                std::mem::forget(self.owner.clone());
                std::mem::forget(self._native.take());
                return;
            }
        }
        if api.destroy_surface(display, self.raw).is_err() {
            std::mem::forget(self.owner.clone());
            std::mem::forget(self._native.take());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CurrentBinding {
    display: Option<egl::Display>,
    context: Option<egl::Context>,
    draw: Option<egl::Surface>,
    read: Option<egl::Surface>,
}
impl CurrentBinding {
    fn capture(api: &EglApi) -> Self {
        Self {
            display: api.get_current_display(),
            context: api.get_current_context(),
            draw: api.get_current_surface(egl::DRAW),
            read: api.get_current_surface(egl::READ),
        }
    }
    fn restore(self, owner: &DisplayOwner) {
        if let Some(display) = self.display.filter(|_| self.context.is_some()) {
            let _ = owner
                .api
                .make_current(display, self.draw, self.read, self.context);
        } else {
            let _ = owner.api.make_current(owner.display, None, None, None);
        }
    }
}

type CaptureBoAllocator = dyn Fn(gbm::Format, bool) -> Option<gbm::BufferObject<()>>;

pub struct EglContext {
    owner: Rc<DisplayOwner>,
    context: egl::Context,
    config: egl::Config,
    window_format: u32,
    native_gbm: Option<*const gbm_sys::gbm_device>,
    capture_bo: Option<Box<CaptureBoAllocator>>,
    scanout_device: libc::dev_t,
    configless: bool,
    extensions: String,
    pub egl_vendor: String,
    pub egl_version: String,
    gl_info: RefCell<GlInfo>,
    gl: OnceCell<glow::Context>,
    observed_loss: Cell<bool>,
    // Shared by every timer pool on this exact GL context. The EXT disjoint
    // flag is destructive on observation, so a pool-local generation is unsafe.
    timer_epoch: Cell<u64>,
    window_configs: RefCell<BTreeMap<u32, Option<egl::Config>>>,
    retirement: RefCell<Option<EglSurface>>,
}
impl EglContext {
    pub fn create_surfaceless(alpha: i32) -> Result<Rc<Self>, EglError> {
        let api = load_api()?;
        // SAFETY: EGL_PLATFORM_SURFACELESS_MESA takes EGL_DEFAULT_DISPLAY.
        let display = unsafe {
            api.get_platform_display(
                PLATFORM_SURFACELESS_MESA,
                egl::DEFAULT_DISPLAY,
                &[egl::ATTRIB_NONE],
            )
        }?;
        let context = Self::initialize(api, display, None, None, 0, 0, alpha, false)?;
        context.make_current(None)?;
        Ok(context)
    }
    pub fn create_gbm<D: AsFd + 'static>(
        device: Rc<gbm::Device<D>>,
        format: u32,
        alternate_formats: bool,
    ) -> Result<Rc<Self>, EglError> {
        let api = load_api()?;
        let native = device.as_raw();
        let scanout_device =
            rustix::fs::fstat(device.as_fd()).map_or(0, |stat| stat.st_rdev as libc::dev_t);
        let proc = api
            .get_proc_address("eglGetPlatformDisplayEXT")
            .ok_or(EglError::MissingExtension("eglGetPlatformDisplayEXT"))?;
        type GetDisplay = unsafe extern "system" fn(u32, *mut c_void, *const i32) -> *mut c_void;
        // SAFETY: exact official EXT signature, live GBM device retained by owner.
        let get: GetDisplay = unsafe { std::mem::transmute(proc) };
        let raw = unsafe { get(PLATFORM_GBM_KHR, native.cast_mut().cast(), ptr::null()) };
        if raw.is_null() {
            return Err(EglError::ExtensionCall("eglGetPlatformDisplayEXT"));
        }
        let display = unsafe { egl::Display::from_ptr(raw) };
        let mut context = Self::initialize(
            api,
            display,
            Some(device.clone()),
            Some(native),
            scanout_device,
            format,
            -1,
            alternate_formats,
        )?;
        // The same typed GBM allocator as the renderer's display owner.
        // Only the source's 16x16 probe allocations, no second device.
        Rc::get_mut(&mut context).expect("new context").capture_bo =
            Some(Box::new(move |format, explicit| {
                if explicit {
                    device
                        .create_buffer_object_with_modifiers2(
                            16,
                            16,
                            format,
                            std::iter::once(gbm::Modifier::Linear),
                            gbm::BufferObjectFlags::RENDERING,
                        )
                        .ok()
                } else {
                    device
                        .create_buffer_object(
                            16,
                            16,
                            format,
                            gbm::BufferObjectFlags::RENDERING | gbm::BufferObjectFlags::LINEAR,
                        )
                        .ok()
                }
            }));
        Ok(context)
    }
    pub(super) fn has_capture_device(&self) -> bool {
        self.capture_bo.is_some()
    }
    pub(super) fn capture_probe_bo(
        &self,
        format: gbm::Format,
        explicit: bool,
    ) -> Option<gbm::BufferObject<()>> {
        self.capture_bo.as_ref()?(format, explicit)
    }
    fn initialize(
        api: Rc<EglApi>,
        display: egl::Display,
        native: Option<Rc<dyn Any>>,
        native_gbm: Option<*const gbm_sys::gbm_device>,
        scanout_device: libc::dev_t,
        format: u32,
        alpha: i32,
        alternate_formats: bool,
    ) -> Result<Rc<Self>, EglError> {
        let owner = DisplayOwner::acquire(api, display, native)?;
        owner.api.bind_api(egl::OPENGL_ES_API)?;
        let config = select_config(&owner, format, alpha)?;
        let extensions = egl_string(&owner, egl::EXTENSIONS);
        let mut context = None;
        let mut info = GlInfo::default();
        let mut configless = false;
        if alternate_formats
            && format != 0
            && has_extension(&extensions, "EGL_KHR_surfaceless_context")
            && (has_extension(&extensions, "EGL_KHR_no_config_context")
                || has_extension(&extensions, "EGL_MESA_configless_context"))
        {
            // EGL_NO_CONFIG_KHR is precisely a null EGLConfig, authorized
            // by the checked extension. Try ES3 then ES2 in source order.
            let no_config = unsafe { egl::Config::from_ptr(ptr::null_mut()) };
            for version in [3, 2] {
                let attrs = [egl::CONTEXT_CLIENT_VERSION, version, egl::NONE];
                if let Ok(candidate) = owner.api.create_context(display, no_config, None, &attrs) {
                    let previous = CurrentBinding::capture(&owner.api);
                    if owner
                        .api
                        .make_current(display, None, None, Some(candidate))
                        .is_ok()
                    {
                        info = gl_info(&owner.api);
                        previous.restore(&owner);
                        context = Some(candidate);
                        configless = true;
                        break;
                    }
                    let _ = owner.api.destroy_context(display, candidate);
                }
            }
        }
        let context = match context {
            Some(context) => context,
            None => owner.api.create_context(
                display,
                config,
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE],
            )?,
        };
        Ok(Rc::new(Self {
            egl_vendor: egl_string(&owner, egl::VENDOR),
            egl_version: egl_string(&owner, egl::VERSION),
            owner,
            context,
            config,
            window_format: format,
            native_gbm,
            capture_bo: None,
            scanout_device,
            configless,
            extensions,
            gl_info: RefCell::new(info),
            gl: OnceCell::new(),
            observed_loss: Cell::new(false),
            timer_epoch: Cell::new(0),
            window_configs: RefCell::default(),
            retirement: RefCell::default(),
        }))
    }
    pub fn supports(&self, extension: &str) -> bool {
        has_extension(&self.extensions, extension)
    }
    pub fn supports_gl(&self, extension: &str) -> bool {
        has_extension(&self.gl_info.borrow().extensions, extension)
    }
    pub fn info(&self) -> GlInfo {
        self.gl_info.borrow().clone()
    }
    pub fn is_current(&self) -> bool {
        self.owner.api.get_current_context() == Some(self.context)
    }
    pub fn is_current_on(&self, surface: &EglSurface) -> bool {
        self.is_current()
            && self.owner.api.get_current_surface(egl::DRAW) == Some(surface.raw)
            && self.owner.api.get_current_surface(egl::READ) == Some(surface.raw)
    }
    pub fn make_current(&self, surface: Option<&EglSurface>) -> Result<(), EglError> {
        if self.observed_loss.get() {
            return Err(egl::Error::ContextLost.into());
        }
        let display = self.owner.display;
        let raw = match surface {
            Some(surface) => {
                if surface.owner.display != display {
                    return Err(EglError::WrongDisplay);
                }
                Some(surface.raw)
            }
            None if !self.supports("EGL_KHR_surfaceless_context") => {
                let mut retirement = self.retirement.borrow_mut();
                if retirement.is_none() {
                    *retirement = Some(self.create_pbuffer(Size::new(1, 1))?);
                }
                retirement.as_ref().map(|s| s.raw)
            }
            None => None,
        };
        self.observe_egl_result(self.owner.api.make_current(
            display,
            raw,
            raw,
            Some(self.context),
        ))?;
        if self.gl_info.borrow().renderer.is_empty() {
            *self.gl_info.borrow_mut() = gl_info(&self.owner.api);
        }
        Ok(())
    }
    pub(super) fn current_binding(&self) -> CurrentBinding {
        CurrentBinding::capture(&self.owner.api)
    }
    pub(super) fn restore_binding(&self, binding: CurrentBinding) {
        if self.current_binding() != binding {
            binding.restore(&self.owner);
        }
    }
    pub fn scoped_current(&self) -> Result<ScopedEglCurrent<'_>, EglError> {
        let previous = CurrentBinding::capture(&self.owner.api);
        let changed = !self.is_current();
        if changed {
            self.make_current(None)?;
        }
        Ok(ScopedEglCurrent {
            owner: self,
            previous,
            changed,
        })
    }
    pub fn create_pbuffer(&self, size: Size) -> Result<EglSurface, EglError> {
        if size.is_empty() {
            return Err(EglError::InvalidSize);
        }
        let raw = self.owner.api.create_pbuffer_surface(
            self.owner.display,
            self.config,
            &[egl::WIDTH, size.width, egl::HEIGHT, size.height, egl::NONE],
        )?;
        Ok(EglSurface {
            owner: self.owner.clone(),
            raw,
            config: self.config,
            size,
            _native: None,
        })
    }
    fn window_config(&self, format: u32) -> Option<egl::Config> {
        if format == 0 || format == self.window_format {
            return Some(self.config);
        }
        if !self.configless || self.window_format == 0 {
            return None;
        }
        *self
            .window_configs
            .borrow_mut()
            .entry(format)
            .or_insert_with(|| select_config(&self.owner, format, -1).ok())
    }
    pub fn supports_target_format(&self, format: u32) -> bool {
        self.window_config(format).is_some()
    }
    pub fn supports_ten_bit_target_format(&self, format: u32) -> bool {
        self.window_config(format).is_some_and(|config| {
            [egl::RED_SIZE, egl::GREEN_SIZE, egl::BLUE_SIZE]
                .into_iter()
                .all(|channel| {
                    self.owner
                        .api
                        .get_config_attrib(self.owner.display, config, channel)
                        .is_ok_and(|bits| bits >= 10)
                })
        })
    }
    pub fn create_window<D: AsFd + 'static>(
        &self,
        surface: Rc<DrmGbmSurface<D>>,
    ) -> Result<EglSurface, EglError> {
        if self.native_gbm != Some(surface.native_device()) {
            return Err(EglError::WrongDisplay);
        }
        let config = self
            .window_config(surface.format() as u32)
            .ok_or(EglError::MissingConfig)?;
        let display = self.owner.display;
        let lease = surface.claim_window().ok_or(EglError::WindowInUse)?;
        let native = surface.native_window().cast_mut().cast();
        let raw = if let Some(proc) = self
            .owner
            .api
            .get_proc_address("eglCreatePlatformWindowSurfaceEXT")
        {
            type Create = unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *const i32,
            ) -> *mut c_void;
            // SAFETY: exact EXT signature, display/config belong to retained GBM device.
            let create: Create = unsafe { std::mem::transmute(proc) };
            let raw = unsafe { create(display.as_ptr(), config.as_ptr(), native, ptr::null()) };
            if raw.is_null() {
                return Err(EglError::ExtensionCall("eglCreatePlatformWindowSurfaceEXT"));
            }
            unsafe { egl::Surface::from_ptr(raw) }
        } else {
            // SAFETY: native window and EGL display platform matched above.
            unsafe {
                self.owner
                    .api
                    .create_window_surface(display, config, native, None)
            }?
        };
        Ok(EglSurface {
            owner: self.owner.clone(),
            raw,
            config,
            size: surface.size(),
            _native: Some(Rc::new(lease)),
        })
    }
    /// GLES dispatch is provided by glow, loaded once with a current context.
    /// The returned API's unsafe draw methods retain their upstream contract.
    pub fn gl(&self) -> Option<&glow::Context> {
        if !self.is_current() || self.gl_info.borrow().version.is_empty() {
            return None;
        }
        Some(self.gl.get_or_init(|| {
            // SAFETY: a valid GLES context is current; official EGL proc lookup.
            unsafe {
                glow::Context::from_loader_function(|name| {
                    self.owner
                        .api
                        .get_proc_address(name)
                        .map_or(ptr::null(), |p| p as *const c_void)
                })
            }
        }))
    }
    pub(super) fn scanout_device(&self) -> libc::dev_t {
        self.scanout_device
    }
    #[cfg(test)]
    pub(super) fn native_context(&self) -> *mut c_void {
        self.context.as_ptr()
    }
    pub(super) fn native_display(&self) -> *mut c_void {
        self.owner.display.as_ptr()
    }
    pub(super) fn proc_address(&self, name: &str) -> Option<extern "system" fn()> {
        self.owner.api.get_proc_address(name)
    }
    pub(super) fn set_swap_interval(&self, interval: i32) {
        let _ = self.owner.api.swap_interval(self.owner.display, interval);
    }
    pub(super) fn observe_egl_result<T>(
        &self,
        result: Result<T, egl::Error>,
    ) -> Result<T, egl::Error> {
        if matches!(&result, Err(egl::Error::ContextLost)) {
            self.observed_loss.set(true);
        }
        result
    }
    pub(super) fn observe_egl_error(&self) {
        if let Some(error) = self.owner.api.get_error() {
            let _ = self.observe_egl_result::<()>(Err(error));
        }
    }
    pub(super) fn observed_loss(&self) -> bool {
        self.observed_loss.get()
    }
    fn record_gl_error(&self, error: u32) -> u32 {
        if error == glow::CONTEXT_LOST {
            self.observed_loss.set(true);
        }
        error
    }
    /// A GL_CONTEXT_LOST can be consumed by another operation before the
    /// renderer asks for release proof. Remember it for the entire context.
    pub(super) fn checked_gl_error(&self) -> u32 {
        if self.observed_loss.get() {
            return glow::CONTEXT_LOST;
        }
        let Some(gl) = self.gl() else {
            return glow::INVALID_OPERATION;
        };
        self.record_gl_error(unsafe { gl.get_error() })
    }
    pub(super) fn timer_epoch(&self) -> u64 {
        self.timer_epoch.get()
    }
    pub(super) fn observe_timer_disjoint(&self, disjoint: bool) {
        let epoch = self.timer_epoch();
        if epoch == 0 || disjoint {
            self.timer_epoch.set(epoch.saturating_add(1));
        }
    }
    // Only the opt-in profiler needs affirmative robustness support.
    // Do not drain GL errors belonging to the renderer's normal operations.
    pub(super) fn profile_timer_healthy(&self) -> bool {
        self.reset_status_impl(true, false)
    }
    fn reset_status_clean(&self) -> bool {
        self.reset_status_impl(false, true)
    }
    fn reset_status_impl(&self, require_query: bool, check_gl_error: bool) -> bool {
        if self.observed_loss.get() || !self.is_current() {
            return false;
        }
        if !self.supports_gl("GL_KHR_robustness")
            && !self.supports_gl("GL_EXT_robustness")
            && !self.info().version.starts_with("OpenGL ES 3.2")
        {
            // No robustness query: known EGL/GL context loss is still sticky.
            return !require_query;
        }
        let query = [
            (
                self.supports_gl("GL_KHR_robustness"),
                "glGetGraphicsResetStatusKHR",
            ),
            (
                self.supports_gl("GL_EXT_robustness"),
                "glGetGraphicsResetStatusEXT",
            ),
            (
                self.info().version.starts_with("OpenGL ES 3.2"),
                "glGetGraphicsResetStatus",
            ),
        ]
        .into_iter()
        .filter(|(supported, _)| *supported)
        .find_map(|(_, name)| self.proc_address(name));
        let Some(query) = query else { return false };
        // SAFETY: exact GL robustness reset-status signature and current
        // issuing context. No driver-dependent payload or borrowed storage.
        let query: unsafe extern "system" fn() -> u32 = unsafe { std::mem::transmute(query) };
        if unsafe { query() } != glow::NO_ERROR {
            self.observed_loss.set(true);
            return false;
        }
        !check_gl_error || self.checked_gl_error() == glow::NO_ERROR
    }
    pub fn flush(&self) -> bool {
        if self.observed_loss.get() {
            return false;
        }
        let Some(gl) = self.gl() else { return false };
        // SAFETY: gl() checks the actual issuing context.
        unsafe {
            gl.flush();
        }
        self.checked_gl_error() == glow::NO_ERROR
    }
    pub fn finish(&self) -> bool {
        if !self.reset_status_clean() {
            return false;
        }
        let Some(gl) = self.gl() else { return false };
        // SAFETY: gl() checks the actual issuing context.
        unsafe {
            gl.finish();
        }
        self.checked_gl_error() == glow::NO_ERROR && self.reset_status_clean()
    }
}
impl Drop for EglContext {
    fn drop(&mut self) {
        self.gl.take();
        if self.is_current() {
            let _ = self
                .owner
                .api
                .make_current(self.owner.display, None, None, None);
        }
        let _ = self
            .owner
            .api
            .destroy_context(self.owner.display, self.context);
        self.retirement.get_mut().take();
    }
}

pub struct ScopedEglCurrent<'a> {
    owner: &'a EglContext,
    previous: CurrentBinding,
    changed: bool,
}
impl Drop for ScopedEglCurrent<'_> {
    fn drop(&mut self) {
        if self.changed {
            self.previous.restore(&self.owner.owner);
        }
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    #[test]
    fn observed_context_loss_is_sticky_even_after_native_error_was_consumed() {
        let context = EglContext::create_surfaceless(8).unwrap();
        assert!(context.finish());
        // Inject the result of a previous GL operation, not a fake GPU reset
        // or hardware result. Later completion cannot erase that observation.
        context.record_gl_error(glow::CONTEXT_LOST);
        assert_eq!(context.checked_gl_error(), glow::CONTEXT_LOST);
        assert!(!context.finish());
        assert!(!context.flush());
        assert!(matches!(
            context.make_current(None),
            Err(EglError::Native(egl::Error::ContextLost))
        ));
    }
}

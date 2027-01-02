//! Source main.cpp startup/teardown for native and virtual active sessions.
// glibc-specific source header, private to the actual compositor binary.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[path = "core/malloc_policy.rs"]
mod malloc_policy;
use lawn_compositor::{
    core::{
        compositor_options::CompositorOptions,
        logging::{LogLevel, cf_wayland, set_logging_rules},
        main_loop::MainLoop,
        preferences::{lawn_input_preferences_file, preferences_file},
        runtime::RuntimeBuilder,
        session_runtime::RuntimeDependencies,
        session_supervision::{self, SESSION_SOCKET},
    },
    display::display_preferences::DisplayPreferences,
    input::input_method_settings::InputMethodSettings,
    scene::motion::set_duration_scale,
};
use lawn_toolkit::base::{i18n, locale::Locale, uuid::Uuid};
use std::{
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixListener,
    },
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
};

// Source process-only Linux signal transport. No signal handler crosses the
// Rust object graph and no signal-triggered teardown runs outside the loop.
#[allow(unsafe_code)]
fn initialize_process() {
    // SAFETY: this runs at process entry before threads and before C locale
    // or environment readers are created; SIG_IGN is a valid signal action.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        Locale::set_process_locale();
    }
    i18n::set_domain("cutefish-compositor");
}
#[allow(unsafe_code)]
fn create_signal_fd() -> io::Result<OwnedFd> {
    // SAFETY: libc initializes the mask, and the initialized mask is used
    // only for the process/thread startup signal set and signalfd.
    unsafe {
        let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        if libc::sigemptyset(set.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut set = set.assume_init();
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            if libc::sigaddset(&mut set, sig) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = libc::signalfd(-1, &set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if fd < 0 {
            let error = io::Error::last_os_error();
            libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            return Err(error);
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}
#[allow(unsafe_code)]
fn drain_signal_fd(fd: &OwnedFd) {
    // SAFETY: the fd remains owned for the read, and the buffer is a valid
    // writeable signalfd_siginfo-sized region. Its contents are not used.
    unsafe {
        let mut info = std::mem::MaybeUninit::<libc::signalfd_siginfo>::uninit();
        loop {
            let n = libc::read(
                fd.as_raw_fd(),
                info.as_mut_ptr().cast(),
                std::mem::size_of::<libc::signalfd_siginfo>(),
            );
            if n == std::mem::size_of::<libc::signalfd_siginfo>() as isize
                || (n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted)
            {
                continue;
            }
            break;
        }
    }
}
#[allow(unsafe_code)]
fn adopt_ready_fd(fd: i32) -> Option<File> {
    // SAFETY: CompositorOptions validated the inherited descriptor and set
    // close-on-exec before any runtime objects were created. --ready-fd
    // transfers ownership to this process, exactly as in source notifyReady.
    (fd >= 3).then(|| unsafe { File::from_raw_fd(fd) })
}
fn notify_ready(ready: Option<File>) -> io::Result<()> {
    if let Some(mut ready) = ready {
        ready.write_all(b"R")?;
    }
    Ok(())
}
#[allow(unsafe_code)]
fn adopt_wayland_listener(options: &CompositorOptions) -> io::Result<Option<UnixListener>> {
    if options.wayland_fd < 3 {
        return Ok(None);
    }
    // Ownership is transferred exactly once by the launcher; the parser
    // already validated the open fd, exclusivity from ready, and CLOEXEC.
    let listener = unsafe { UnixListener::from_raw_fd(options.wayland_fd) };
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or(io::ErrorKind::NotFound)?;
    session_supervision::validate_runtime_dir(&runtime, rustix::process::getuid().as_raw())?;
    if options.socket_name != SESSION_SOCKET {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    session_supervision::validate_listener(&listener, &runtime.join(SESSION_SOCKET))?;
    Ok(Some(listener))
}
fn replace() -> io::Result<i32> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or(io::ErrorKind::NotFound)?;
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| {
        display != SESSION_SOCKET && Path::new(&display) != runtime.join(SESSION_SOCKET)
    }) {
        return Err(io::Error::other(
            "--replace must target the supervised Lawn session",
        ));
    }
    session_supervision::request_replace(&runtime)?;
    println!("Compositor restart requested");
    Ok(0)
}
fn run() -> io::Result<i32> {
    initialize_process();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|arg| arg == "--replace") && args.len() == 2 {
        return replace();
    }
    let options = CompositorOptions::parse(&args, true)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid compositor options"))?;
    let ready = adopt_ready_fd(options.ready_fd);
    let listener = adopt_wayland_listener(&options)?;
    // Unsupported renderer requests fail before bus/session/device ownership
    // or the Wayland listener, and the inherited ready fd is simply closed.
    options.validate_renderer()?;
    let signal = match create_signal_fd() {
        Ok(fd) => Some(Rc::new(fd)),
        Err(error) => {
            cf_wayland().log(LogLevel::Warning, |log| {
                log.append(&format!("Failed to create signalfd: {error}"));
            });
            None
        }
    };
    // Start after signal setup so the optional writer inherits the loop's signal mask.
    // Profiling is advisory: a bad path or full filesystem must not stop the desktop.
    let _profile = if options.login || options.recovery {
        None
    } else {
        lawn_compositor::core::frame_profile::from_environment().unwrap_or_else(|error| {
            eprintln!("compositor: frame profiling disabled: {error}");
            None
        })
    };
    let main = MainLoop::new()?;
    if !options.log_rules.is_empty() {
        set_logging_rules(&options.log_rules);
    }
    set_duration_scale(options.animation_duration_scale);
    let prefs = DisplayPreferences::new(PathBuf::new());
    let instance = Uuid::generate().to_string();
    // Source compile-time absolute paths; a packaged build may supply its
    // installation prefix. These are not taken from client requests.
    let bindir = Path::new(option_env!("CUTEFISH_DEPENDENCY_BINDIR").unwrap_or("/usr/bin"));
    let portal = Path::new(
        option_env!("CUTEFISH_PORTAL_BACKEND")
            .unwrap_or("/usr/libexec/xdg-desktop-portal-cutefish"),
    );
    let shell = Rc::new(
        RuntimeBuilder::new(RuntimeDependencies {
            options: &options,
            event_loop: main.event_loop(),
            input_method_settings: Rc::new(InputMethodSettings::new(None, vec![])),
            secure_settings: &preferences_file("services"),
            compositor_settings: &preferences_file("compositor"),
            keyboard_settings: &lawn_input_preferences_file("Keyboard"),
            shell_settings: &preferences_file("shell"),
            appearance_bus: lawn_toolkit::base::dbus::Connection::session().ok(),
            dependency_bindir: bindir,
            portal_backend: portal,
            instance: &instance,
            persistent_keys: &prefs.persistent_keys(),
        })
        .build()?,
    );
    if let Some(listener) = listener {
        shell.wayland.set_inherited_listener(listener)?;
    }
    shell.listen_and_start()?;
    let mut watch = None;
    if let Some(fd) = signal {
        let weak = Rc::downgrade(&shell);
        let drain = fd.clone();
        watch = Some(
            main.event_loop()
                .watch(&*fd, libc::EPOLLIN as u32, move |loop_, _| {
                    drain_signal_fd(&drain);
                    cf_wayland().log(LogLevel::Info, |log| {
                        log.append("Shutting down");
                    });
                    if let Some(shell) = weak.upgrade() {
                        if let Err(error) = shell.shutdown() {
                            cf_wayland().log(LogLevel::Warning, |log| {
                                log.append(&format!("Shutdown failed: {error}"));
                            });
                        }
                    }
                    loop_.quit(0);
                })?,
        );
    }
    cf_wayland().log(LogLevel::Info, |log| {
        log.append(&format!(
            "compositor started ({}), WAYLAND_DISPLAY={}",
            shell.backend_name(),
            shell.wayland.server.socket_name()
        ));
    });
    let result = notify_ready(ready).and_then(|_| main.event_loop().run());
    let stopped = shell.shutdown();
    if let Some(watch) = watch {
        main.event_loop().unwatch(watch);
    }
    let result = result?;
    stopped?;
    Ok(result)
}
fn main() -> ExitCode {
    #[cfg(all(target_os = "linux", target_env = "gnu", not(test)))]
    malloc_policy::apply_malloc_policy();
    match run() {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(error) => {
            eprintln!("compositor: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_ready_byte_and_eof() {
        use std::io::Read;
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        notify_ready(Some(File::from(writer))).unwrap();
        let mut result = vec![];
        File::from(reader).read_to_end(&mut result).unwrap();
        assert_eq!(&result, b"R");
        notify_ready(None).unwrap();
    }
}

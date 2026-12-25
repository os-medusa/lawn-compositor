// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source: Cutefish src/auth/auth_helper.cpp, e6f5c43. Password-only helper:
// fixed real UID and installed PAM service, no user/service command arguments.
use std::io::{self, Read};
#[cfg(not(test))]
use std::process::ExitCode;
use std::sync::atomic::{Ordering, compiler_fence};

const MAX_SECRET: usize = 4096;

#[allow(unsafe_code)]
fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: each byte is exclusively borrowed and writable; volatile
        // stores and the compiler fence prevent dead-store elimination.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

struct Credential {
    bytes: [u8; MAX_SECRET + 1],
    len: usize,
}
impl Credential {
    fn read(mut input: impl Read) -> io::Result<Self> {
        let mut value = Self {
            bytes: [0; MAX_SECRET + 1],
            len: 0,
        };
        loop {
            if value.len == value.bytes.len() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            match input.read(&mut value.bytes[value.len..]) {
                Ok(0) => break,
                Ok(n) => value.len += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        if value.len == 0 || value.bytes[..value.len].contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(value)
    }
    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}
impl Drop for Credential {
    fn drop(&mut self) {
        wipe(&mut self.bytes);
    }
}

// Native input bypasses Rust stdio's internal buffering: no additional
// untracked password copy in a BufReader or String.
#[cfg(not(test))]
struct PrivateStdin;
#[cfg(not(test))]
impl Read for PrivateStdin {
    #[allow(unsafe_code)]
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        // SAFETY: out is valid and writable for the length passed to read.
        let n = unsafe { libc::read(libc::STDIN_FILENO, out.as_mut_ptr().cast(), out.len()) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

#[allow(unsafe_code)]
mod pam {
    use super::Credential;
    #[cfg(test)]
    use super::wipe;
    use libc::{c_char, c_int, c_void};
    use std::{cell::Cell, ffi::CStr, ptr};

    // Linux-PAM ABI: security/_pam_types.h and security/pam_appl.h.
    const PAM_SUCCESS: c_int = 0;
    const PAM_BUF_ERR: c_int = 5;
    const PAM_AUTH_ERR: c_int = 7;
    const PAM_CONV_ERR: c_int = 19;
    const PAM_DISALLOW_NULL_AUTHTOK: c_int = 1;
    const PAM_PROMPT_ECHO_OFF: c_int = 1;
    const PAM_ERROR_MSG: c_int = 3;
    const PAM_TEXT_INFO: c_int = 4;
    #[cfg(not(test))]
    const PAM_USER: c_int = 2;

    #[repr(C)]
    struct PamMessage {
        style: c_int,
        text: *const c_char,
    }
    #[repr(C)]
    struct PamResponse {
        resp: *mut c_char,
        retcode: c_int,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PamConv {
        conv: unsafe extern "C" fn(
            c_int,
            *mut *const PamMessage,
            *mut *mut PamResponse,
            *mut c_void,
        ) -> c_int,
        data: *mut c_void,
    }
    struct ConversationState {
        credential: Credential,
        answered: Cell<bool>,
        allow_password: Cell<bool>,
    }

    unsafe extern "C" fn conversation(
        count: c_int,
        messages: *mut *const PamMessage,
        responses: *mut *mut PamResponse,
        data: *mut c_void,
    ) -> c_int {
        if responses.is_null() {
            return PAM_CONV_ERR;
        }
        // SAFETY: Linux-PAM provides writable pointer storage for the returned
        // array. A failure must never leave previously populated responses.
        unsafe { *responses = ptr::null_mut() };
        if !(1..=32).contains(&count) || messages.is_null() || data.is_null() {
            return PAM_CONV_ERR;
        }
        // SAFETY: our PamConv points to the live state for this synchronous
        // PAM transaction. Linux-PAM owns the counted array of message pointers.
        let state = unsafe { &*data.cast::<ConversationState>() };
        let messages = unsafe { std::slice::from_raw_parts(messages, count as usize) };
        let mut password_index = None;
        // Validate the complete batch before copying any credential. Never
        // respond to username/visible/unknown prompts or a second challenge.
        for (index, &message) in messages.iter().enumerate() {
            if message.is_null() {
                return PAM_CONV_ERR;
            }
            // SAFETY: PAM guarantees each non-null message is valid for this
            // conversation; we only read the ABI's integer style field.
            match unsafe { (*message).style } {
                PAM_PROMPT_ECHO_OFF
                    if state.allow_password.get()
                        && !state.answered.get()
                        && password_index.is_none() =>
                {
                    password_index = Some(index);
                }
                PAM_ERROR_MSG | PAM_TEXT_INFO => {
                    // Status notices are not sent to stdout/stderr. PAM
                    // modules must not be able to log credentials via this UI.
                }
                _ => return PAM_CONV_ERR,
            }
        }
        // PAM owns successful responses and expects C malloc/free allocation.
        // calloc initializes all response pointers and retcodes to zero.
        let result = unsafe {
            libc::calloc(count as usize, std::mem::size_of::<PamResponse>()).cast::<PamResponse>()
        };
        if result.is_null() {
            return PAM_BUF_ERR;
        }
        if let Some(index) = password_index {
            let bytes = state.credential.bytes();
            let copy = unsafe { libc::malloc(bytes.len() + 1).cast::<u8>() };
            if copy.is_null() {
                // No secret has been copied into the calloc-ed result.
                unsafe { libc::free(result.cast()) };
                return PAM_BUF_ERR;
            }
            // SAFETY: copy owns bytes.len()+1 writable bytes; our credential
            // contains no NUL. PAM takes ownership of exactly this C string.
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), copy, bytes.len());
                copy.add(bytes.len()).write(0);
                (*result.add(index)).resp = copy.cast();
            }
            state.answered.set(true);
        }
        unsafe { *responses = result };
        PAM_SUCCESS
    }

    trait PamApi {
        type Handle;
        fn start(&self, service: &CStr, user: &CStr, conv: &PamConv)
        -> Result<Self::Handle, c_int>;
        fn authenticate(&self, handle: &mut Self::Handle, flags: c_int) -> c_int;
        fn account(&self, handle: &mut Self::Handle) -> c_int;
        fn same_user(&self, handle: &Self::Handle, expected: &CStr) -> bool;
        fn end(&self, handle: Self::Handle, status: c_int) -> c_int;
    }

    fn verify(api: &impl PamApi, service: &CStr, user: &CStr, credential: Credential) -> bool {
        let state = ConversationState {
            credential,
            answered: Cell::new(false),
            allow_password: Cell::new(true),
        };
        // State remains at the same address until pam_end has completed.
        let conv = PamConv {
            conv: conversation,
            data: (&state as *const ConversationState).cast_mut().cast(),
        };
        let Ok(mut handle) = api.start(service, user, &conv) else {
            return false;
        };
        let mut result = api.authenticate(&mut handle, PAM_DISALLOW_NULL_AUTHTOK);
        // A PAM stack that returns success without a password prompt is NOT
        // a password verifier. Account policy cannot supply this missing proof.
        state.allow_password.set(false);
        if result == PAM_SUCCESS && (!state.answered.get() || !api.same_user(&handle, user)) {
            result = PAM_AUTH_ERR;
        }
        if result == PAM_SUCCESS {
            result = api.account(&mut handle);
            if result == PAM_SUCCESS && !api.same_user(&handle, user) {
                result = PAM_AUTH_ERR;
            }
        }
        let ended = api.end(handle, result);
        // Only our own retained source credential can be wiped here. The one
        // successful response was transferred to Linux-PAM's ownership.
        result == PAM_SUCCESS && ended == PAM_SUCCESS && state.answered.get()
    }

    #[cfg(not(test))]
    mod native {
        use super::*;
        #[repr(C)]
        struct PamHandle {
            _opaque: [u8; 0],
        }

        // Resolve system libpam at ELF startup (linked by the distribution).
        // No arbitrary runtime dlopen path or user/service argument.
        #[link(name = "pam")]
        unsafe extern "C" {
            fn pam_start(
                service: *const c_char,
                user: *const c_char,
                conv: *const PamConv,
                handle: *mut *mut PamHandle,
            ) -> c_int;
            fn pam_authenticate(handle: *mut PamHandle, flags: c_int) -> c_int;
            fn pam_acct_mgmt(handle: *mut PamHandle, flags: c_int) -> c_int;
            fn pam_get_item(
                handle: *const PamHandle,
                kind: c_int,
                item: *mut *const c_void,
            ) -> c_int;
            fn pam_end(handle: *mut PamHandle, status: c_int) -> c_int;
        }
        struct NativePam;
        impl PamApi for NativePam {
            type Handle = ptr::NonNull<PamHandle>;
            fn start(
                &self,
                service: &CStr,
                user: &CStr,
                conv: &PamConv,
            ) -> Result<Self::Handle, c_int> {
                let mut handle = ptr::null_mut();
                // SAFETY: both C strings and conv live through this synchronous
                // call and the conversation state remains valid until pam_end.
                let code = unsafe { pam_start(service.as_ptr(), user.as_ptr(), conv, &mut handle) };
                if code != PAM_SUCCESS {
                    return Err(code);
                }
                ptr::NonNull::new(handle).ok_or(PAM_AUTH_ERR)
            }
            fn authenticate(&self, handle: &mut Self::Handle, flags: c_int) -> c_int {
                // SAFETY: this handle belongs to the single live transaction.
                unsafe { pam_authenticate(handle.as_ptr(), flags) }
            }
            fn account(&self, handle: &mut Self::Handle) -> c_int {
                unsafe { pam_acct_mgmt(handle.as_ptr(), 0) }
            }
            fn same_user(&self, handle: &Self::Handle, expected: &CStr) -> bool {
                let mut item = ptr::null();
                let status = unsafe { pam_get_item(handle.as_ptr(), PAM_USER, &mut item) };
                if status != PAM_SUCCESS || item.is_null() {
                    return false;
                }
                // SAFETY: PAM_USER's lifetime belongs to the still-live handle.
                unsafe { CStr::from_ptr(item.cast::<c_char>()) == expected }
            }
            fn end(&self, handle: Self::Handle, status: c_int) -> c_int {
                // SAFETY: verify calls this once, consuming the live handle.
                unsafe { pam_end(handle.as_ptr(), status) }
            }
        }
        pub(super) fn authenticate(service: &CStr, user: &CStr, secret: Credential) -> bool {
            verify(&NativePam, service, user, secret)
        }
    }
    #[cfg(not(test))]
    pub(super) fn authenticate(service: &CStr, user: &CStr, secret: Credential) -> bool {
        native::authenticate(service, user, secret)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;
        const FIXTURE: &[u8] = b"synthetic fixture only";

        fn invoke(conv: &PamConv, styles: &[c_int]) -> (c_int, Option<Vec<u8>>) {
            let messages: Vec<_> = styles
                .iter()
                .map(|&style| PamMessage {
                    style,
                    text: ptr::null(),
                })
                .collect();
            let mut pointers: Vec<_> = messages.iter().map(|m| m as *const _).collect();
            let mut responses = ptr::null_mut();
            // SAFETY: these are only constructed fixture messages and the
            // live synthetic/owned conversation context, never a PAM service.
            let status = unsafe {
                (conv.conv)(
                    styles.len() as c_int,
                    pointers.as_mut_ptr(),
                    &mut responses,
                    conv.data,
                )
            };
            if status != PAM_SUCCESS {
                assert!(responses.is_null());
                return (status, None);
            }
            assert!(!responses.is_null());
            let mut password = None;
            for i in 0..styles.len() {
                let response = unsafe { &mut *responses.add(i) };
                assert_eq!(response.retcode, 0);
                if !response.resp.is_null() {
                    let bytes = unsafe { CStr::from_ptr(response.resp) }.to_bytes();
                    password = Some(bytes.to_vec());
                    let length = bytes.len() + 1;
                    // Simulate the C allocator consumer and erase its fixture response.
                    wipe(unsafe {
                        std::slice::from_raw_parts_mut(response.resp.cast::<u8>(), length)
                    });
                    unsafe { libc::free(response.resp.cast()) };
                }
            }
            unsafe { libc::free(responses.cast()) };
            (status, password)
        }
        #[derive(Clone, Copy)]
        enum AuthMode {
            Good,
            NoPrompt,
            RepeatPrompt,
            BadPassword,
        }
        struct FakePam {
            order: RefCell<Vec<(&'static str, c_int)>>,
            mode: AuthMode,
            account: c_int,
            end: c_int,
            matching_user: bool,
        }
        impl Default for FakePam {
            fn default() -> Self {
                Self {
                    order: Default::default(),
                    mode: AuthMode::Good,
                    account: PAM_SUCCESS,
                    end: PAM_SUCCESS,
                    matching_user: true,
                }
            }
        }
        impl PamApi for FakePam {
            type Handle = PamConv;
            fn start(&self, service: &CStr, user: &CStr, conv: &PamConv) -> Result<PamConv, c_int> {
                assert_eq!(service, c"lawn-auth");
                assert_eq!(user, c"fixture-account");
                self.order.borrow_mut().push(("start", 0));
                Ok(*conv)
            }
            fn authenticate(&self, conv: &mut PamConv, flags: c_int) -> c_int {
                self.order.borrow_mut().push(("authenticate", flags));
                match self.mode {
                    AuthMode::NoPrompt => PAM_SUCCESS,
                    AuthMode::BadPassword => PAM_AUTH_ERR,
                    AuthMode::RepeatPrompt => {
                        assert_eq!(
                            invoke(conv, &[PAM_PROMPT_ECHO_OFF, PAM_PROMPT_ECHO_OFF]),
                            (PAM_CONV_ERR, None)
                        );
                        // Even a broken PAM fixture returning success cannot bypass.
                        PAM_SUCCESS
                    }
                    AuthMode::Good => {
                        assert_eq!(
                            invoke(conv, &[PAM_TEXT_INFO, PAM_PROMPT_ECHO_OFF]),
                            (PAM_SUCCESS, Some(FIXTURE.to_vec()))
                        );
                        assert_eq!(invoke(conv, &[PAM_PROMPT_ECHO_OFF]), (PAM_CONV_ERR, None));
                        assert_eq!(invoke(conv, &[2]), (PAM_CONV_ERR, None)); // echo-on
                        PAM_SUCCESS
                    }
                }
            }
            fn account(&self, conv: &mut PamConv) -> c_int {
                self.order.borrow_mut().push(("account", 0));
                assert_eq!(invoke(conv, &[PAM_PROMPT_ECHO_OFF]), (PAM_CONV_ERR, None));
                assert_eq!(invoke(conv, &[PAM_ERROR_MSG]), (PAM_SUCCESS, None));
                self.account
            }
            fn same_user(&self, _: &PamConv, user: &CStr) -> bool {
                assert_eq!(user, c"fixture-account");
                self.matching_user
            }
            fn end(&self, _: PamConv, status: c_int) -> c_int {
                self.order.borrow_mut().push(("end", status));
                self.end
            }
        }
        fn test_verify(api: &FakePam) -> bool {
            verify(
                api,
                c"lawn-auth",
                c"fixture-account",
                Credential::read(FIXTURE).unwrap(),
            )
        }
        #[test]
        fn password_challenge_and_account_and_end_are_all_required() {
            let good = FakePam::default();
            assert!(test_verify(&good));
            assert_eq!(
                *good.order.borrow(),
                [
                    ("start", 0),
                    ("authenticate", PAM_DISALLOW_NULL_AUTHTOK),
                    ("account", 0),
                    ("end", PAM_SUCCESS),
                ]
            );
            for mode in [
                AuthMode::NoPrompt,
                AuthMode::RepeatPrompt,
                AuthMode::BadPassword,
            ] {
                let api = FakePam {
                    mode,
                    ..Default::default()
                };
                assert!(!test_verify(&api));
                assert_eq!(api.order.borrow().last(), Some(&("end", PAM_AUTH_ERR)));
                assert!(!api.order.borrow().iter().any(|x| x.0 == "account"));
            }
            for api in [
                FakePam {
                    account: 13,
                    ..Default::default()
                },
                FakePam {
                    end: 4,
                    ..Default::default()
                },
                FakePam {
                    matching_user: false,
                    ..Default::default()
                },
            ] {
                assert!(!test_verify(&api));
            }
        }
    }
}

#[cfg(not(test))]
mod system_identity {
    use super::wipe;
    use std::{
        ffi::{CStr, CString},
        fs, mem,
        os::unix::fs::MetadataExt,
        path::Path,
    };

    // By construction, values are compile-time allowlisted. Never select a
    // PAM service from argv, an environment variable, or a client.
    pub(super) fn service() -> Option<&'static CStr> {
        match option_env!("LAWN_PAM_SERVICE") {
            None | Some("cutefish-auth") => Some(c"cutefish-auth"),
            Some("lawn-auth") => Some(c"lawn-auth"),
            _ => None,
        }
    }
    pub(super) fn protected_service(service: &CStr) -> bool {
        let Some(name) = service.to_str().ok() else {
            return false;
        };
        let path = Path::new("/etc/pam.d").join(name);
        for dir in [Path::new("/"), Path::new("/etc"), Path::new("/etc/pam.d")] {
            let Ok(meta) = fs::symlink_metadata(dir) else {
                return false;
            };
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return false;
            }
        }
        fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0)
    }
    #[allow(unsafe_code)]
    pub(super) fn protect_process() -> bool {
        // Never use a setuid/setgid instance. The user's installed PAM stack
        // (including distro-owned unix_chkpwd when needed) owns its policy.
        if unsafe { libc::getuid() != libc::geteuid() || libc::getgid() != libc::getegid() } {
            return false;
        }
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: fixed resource and valid pointer, disable core dumps and
        // ptrace/dumpability before reading any secret.
        if unsafe {
            libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0
                || libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
        } {
            return false;
        }
        // An inherited ignored/blocked SIGALRM must not defeat the hard
        // deadline. The parent also kills/reaps this exact helper on timeout.
        unsafe {
            let mut action: libc::sigaction = mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            let mut signals: libc::sigset_t = mem::zeroed();
            if libc::sigemptyset(&mut action.sa_mask) != 0
                || libc::sigaction(libc::SIGALRM, &action, std::ptr::null_mut()) != 0
                || libc::sigemptyset(&mut signals) != 0
                || libc::sigaddset(&mut signals, libc::SIGALRM) != 0
                || libc::sigprocmask(libc::SIG_UNBLOCK, &signals, std::ptr::null_mut()) != 0
            {
                return false;
            }
            libc::alarm(35);
        }
        true
    }
    #[allow(unsafe_code)]
    pub(super) fn real_user() -> Option<CString> {
        let uid = unsafe { libc::getuid() };
        let mut buffer = vec![0u8; 1024];
        loop {
            let mut entry = mem::MaybeUninit::<libc::passwd>::uninit();
            let mut found = std::ptr::null_mut();
            // SAFETY: the NSS buffer and entry are writable and stable across
            // the call. Only the matched real account's name is copied.
            let result = unsafe {
                libc::getpwuid_r(
                    uid,
                    entry.as_mut_ptr(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    &mut found,
                )
            };
            if result == libc::ERANGE && buffer.len() < 1024 * 1024 {
                wipe(&mut buffer);
                buffer.resize(buffer.len() * 2, 0);
                continue;
            }
            let user = if result == 0 && !found.is_null() {
                unsafe {
                    let account = &*found;
                    if account.pw_uid == uid && !account.pw_name.is_null() {
                        let name = CStr::from_ptr(account.pw_name);
                        (!name.to_bytes().is_empty()).then(|| name.to_owned())
                    } else {
                        None
                    }
                }
            } else {
                None
            };
            wipe(&mut buffer);
            return user;
        }
    }
}

#[cfg(not(test))]
fn main() -> ExitCode {
    // No options, username, service, fingerprint mode, or secret from argv.
    if std::env::args_os().len() != 1 || !system_identity::protect_process() {
        return ExitCode::FAILURE;
    }
    let Some(service) = system_identity::service() else {
        return ExitCode::FAILURE;
    };
    if !system_identity::protected_service(service) {
        return ExitCode::FAILURE;
    }
    let Some(user) = system_identity::real_user() else {
        return ExitCode::FAILURE;
    };
    let Ok(secret) = Credential::read(PrivateStdin) else {
        return ExitCode::FAILURE;
    };
    if pam::authenticate(service, &user, secret) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod bounded_input_tests {
    use super::*;
    #[test]
    fn raw_credential_is_bounded_nonempty_and_nul_free() {
        for wrong in [vec![], vec![b'a', 0, b'b'], vec![b'x'; MAX_SECRET + 1]] {
            assert!(Credential::read(&wrong[..]).is_err());
        }
        let bytes = vec![b'x'; MAX_SECRET];
        assert_eq!(Credential::read(&bytes[..]).unwrap().bytes(), bytes);
        assert_eq!(
            Credential::read(&b"fixture\nraw"[..]).unwrap().bytes(),
            b"fixture\nraw"
        );
    }
}

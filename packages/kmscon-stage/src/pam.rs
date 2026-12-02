use libc::{c_char, c_int, c_void, gid_t, pid_t, uid_t};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

const PAM_SUCCESS: c_int = 0;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_BUF_ERR: c_int = 19;
const PAM_ESTABLISH_CRED: c_int = 0x0002;
const PAM_DELETE_CRED: c_int = 0x0004;
const PAM_TTY: c_int = 3;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = unsafe extern "C" fn(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<PamConvFn>,
    appdata_ptr: *mut c_void,
}

unsafe extern "C" {
    fn pam_start(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut c_void,
    ) -> c_int;
    fn pam_end(pamh: *mut c_void, pam_status: c_int) -> c_int;
    fn pam_strerror(pamh: *mut c_void, errnum: c_int) -> *const c_char;
    fn pam_set_item(pamh: *mut c_void, item_type: c_int, item: *const c_void) -> c_int;
    fn pam_authenticate(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_acct_mgmt(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_setcred(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_open_session(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_close_session(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_putenv(pamh: *mut c_void, name_value: *const c_char) -> c_int;
    fn pam_getenvlist(pamh: *mut c_void) -> *mut *mut c_char;
}

#[derive(Debug)]
pub struct PamAuthError {
    pub code: c_int,
    pub message: String,
}

impl std::fmt::Display for PamAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PAM error ({}): {}", self.code, self.message)
    }
}

unsafe extern "C" fn pam_conv_cb(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp_out: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 {
        return PAM_SUCCESS;
    }
    if msg.is_null() || resp_out.is_null() {
        return PAM_BUF_ERR;
    }
    let arr = unsafe {
        libc::calloc(num_msg as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse
    };
    if arr.is_null() {
        return PAM_BUF_ERR;
    }

    let pw_ptr = appdata_ptr as *const c_char;
    for i in 0..num_msg as usize {
        let m_ptr = unsafe { *msg.add(i) };
        let r_slot = unsafe { &mut *arr.add(i) };
        if !m_ptr.is_null()
            && unsafe { (*m_ptr).msg_style } == PAM_PROMPT_ECHO_OFF
            && !pw_ptr.is_null()
        {
            let dup = unsafe { libc::strdup(pw_ptr) };
            if dup.is_null() {
                for j in 0..i {
                    let prev = unsafe { (*arr.add(j)).resp };
                    if !prev.is_null() {
                        unsafe { libc::free(prev as *mut c_void) };
                    }
                }
                unsafe { libc::free(arr as *mut c_void) };
                return PAM_BUF_ERR;
            }
            r_slot.resp = dup;
            r_slot.resp_retcode = 0;
        } else {
            r_slot.resp = ptr::null_mut();
            r_slot.resp_retcode = 0;
        }
    }

    unsafe {
        *resp_out = arr;
    }
    PAM_SUCCESS
}

fn check_pam(pamh: *mut c_void, rc: c_int) -> Result<(), PamAuthError> {
    if rc == PAM_SUCCESS {
        return Ok(());
    }
    let msg = unsafe {
        let ptr = pam_strerror(pamh, rc);
        if ptr.is_null() {
            format!("code {rc}")
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };
    Err(PamAuthError {
        code: rc,
        message: msg,
    })
}

struct PwdInfo {
    name: String,
    uid: uid_t,
    gid: gid_t,
    dir: String,
    shell: String,
}

fn lookup_user(username: &str) -> Result<PwdInfo, PamAuthError> {
    let c_user = CString::new(username).map_err(|_| PamAuthError {
        code: -1,
        message: "invalid username".to_string(),
    })?;
    let pw = unsafe { libc::getpwnam(c_user.as_ptr()) };
    if pw.is_null() {
        return Err(PamAuthError {
            code: -1,
            message: format!("unknown user '{username}'"),
        });
    }
    unsafe {
        let p = &*pw;
        let name = CStr::from_ptr(p.pw_name).to_string_lossy().into_owned();
        let dir = if p.pw_dir.is_null() {
            "/".to_string()
        } else {
            CStr::from_ptr(p.pw_dir).to_string_lossy().into_owned()
        };
        let shell = if p.pw_shell.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p.pw_shell).to_string_lossy().into_owned()
        };
        Ok(PwdInfo {
            name,
            uid: p.pw_uid,
            gid: p.pw_gid,
            dir,
            shell,
        })
    }
}

/// Copy PAM environment variables cleanly via `CStr::from_ptr`, freeing every entry pointer
/// and the outer `char **` array with `libc::free` (never touching Rust heap pointers!).
pub unsafe fn drain_pam_envlist(env_list: *mut *mut c_char) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if env_list.is_null() {
        return map;
    }
    let mut idx = 0usize;
    loop {
        let item_ptr = unsafe { *env_list.add(idx) };
        if item_ptr.is_null() {
            break;
        }
        let s = unsafe { CStr::from_ptr(item_ptr) }.to_string_lossy().into_owned();
        unsafe { libc::free(item_ptr as *mut c_void) };
        if let Some((k, v)) = s.split_once('=') {
            if !k.is_empty() {
                map.insert(k.to_string(), v.to_string());
            }
        }
        idx += 1;
    }
    unsafe { libc::free(env_list as *mut c_void) };
    map
}

/// Build PAM environment variables before `pam_open_session`.
/// Crucial `systemd-logind` rule: when running inside a `kmscon` pseudo-terminal (`pts/*`),
/// `XDG_VTNR` and `XDG_SEAT` MUST NOT be passed alongside `PAM_TTY=pts/*` (otherwise `logind`
/// rejects `CreateSession` with `EINVAL` / `Specified TTY and VT number do not match` or
/// `VirtualTerminalAlreadyTaken` on `tty1`). Omitting `XDG_SEAT`/`XDG_VTNR` on `pts/*` lets
/// `pam_systemd.so` cleanly register a `tty` user session and mount `/run/user/<uid>`.
pub fn prepare_pam_env_vars(
    tty_dev: &str,
    vt_num: usize,
    seat_hint: Option<&str>,
    user: &str,
    home: &str,
    shell: &str,
    term: &str,
) -> Vec<String> {
    let is_pty = tty_dev.starts_with("pts/") || tty_dev == "pts" || tty_dev.contains("/pts/");
    let mut vars = Vec::with_capacity(11);
    if !is_pty {
        let eff_seat = seat_hint.filter(|s| !s.is_empty()).unwrap_or("seat0");
        vars.push(format!("XDG_SEAT={eff_seat}"));
        vars.push(format!("XDG_VTNR={vt_num}"));
    }
    vars.push("XDG_SESSION_TYPE=tty".to_string());
    vars.push("XDG_SESSION_CLASS=user".to_string());
    vars.push(format!("USER={user}"));
    vars.push(format!("LOGNAME={user}"));
    vars.push(format!("HOME={home}"));
    vars.push(format!("SHELL={shell}"));
    vars.push(format!("TERM={term}"));
    vars.push("COLORTERM=truecolor".to_string());
    vars.push("TERM_SESSION_TYPE=kms".to_string());
    vars
}

/// Scrub transient greeter variables and ensure `XDG_RUNTIME_DIR` (and `DBUS_SESSION_BUS_ADDRESS`
/// if its socket exists) is populated whenever `/run/user/<uid>` (or `runtime_dir_check`) exists.
pub fn finalize_child_env(
    mut child_env: BTreeMap<String, String>,
    user: &str,
    home: &str,
    shell: &str,
    term: &str,
    runtime_dir_check: &Path,
) -> BTreeMap<String, String> {
    child_env.remove("XDG_SESSION_CLASS");
    child_env.remove("GREETD_SOCK");

    let has_valid_xdg_runtime = child_env
        .get("XDG_RUNTIME_DIR")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    if !has_valid_xdg_runtime && runtime_dir_check.is_dir() {
        let rt_str = runtime_dir_check.to_string_lossy().into_owned();
        child_env.insert("XDG_RUNTIME_DIR".to_string(), rt_str.clone());
    }

    if let Some(rt) = child_env.get("XDG_RUNTIME_DIR").cloned() {
        let has_dbus = child_env
            .get("DBUS_SESSION_BUS_ADDRESS")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_dbus && Path::new(&rt).join("bus").exists() {
            child_env.insert(
                "DBUS_SESSION_BUS_ADDRESS".to_string(),
                format!("unix:path={rt}/bus"),
            );
        }
    }

    if child_env.get("PATH").map(|p| p.is_empty()).unwrap_or(true) {
        child_env.insert(
            "PATH".to_string(),
            "/run/wrappers/bin:/run/current-system/sw/bin".to_string(),
        );
    }
    child_env
        .entry("USER".to_string())
        .or_insert_with(|| user.to_string());
    child_env
        .entry("LOGNAME".to_string())
        .or_insert_with(|| user.to_string());
    child_env
        .entry("HOME".to_string())
        .or_insert_with(|| home.to_string());
    child_env
        .entry("SHELL".to_string())
        .or_insert_with(|| shell.to_string());
    child_env
        .entry("TERM".to_string())
        .or_insert_with(|| term.to_string());
    child_env
}

unsafe fn scrub_inherited_session_env() {
    const VARS: [&CStr; 10] = [
        c"XDG_SESSION_ID",
        c"XDG_RUNTIME_DIR",
        c"XDG_SEAT",
        c"XDG_VTNR",
        c"XDG_SESSION_CLASS",
        c"XDG_SESSION_TYPE",
        c"XDG_SESSION_DESKTOP",
        c"XDG_CURRENT_DESKTOP",
        c"DESKTOP_SESSION",
        c"GREETD_SOCK",
    ];
    for name in VARS {
        unsafe {
            let _ = libc::unsetenv(name.as_ptr());
        }
    }
}

static WRAPPER_PID: AtomicI32 = AtomicI32::new(0);
static CHILD_PGID: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_signal_to_wrapper(sig: c_int) {
    let pid = WRAPPER_PID.load(Ordering::SeqCst);
    if pid > 1 {
        unsafe {
            let _ = libc::kill(pid, sig);
        }
    }
}

extern "C" fn forward_signal_to_child(sig: c_int) {
    let pgid = CHILD_PGID.load(Ordering::SeqCst);
    if pgid > 1 {
        unsafe {
            let _ = libc::killpg(pgid, sig);
        }
    }
}

fn tty_short_name(fd: c_int, vt_num: usize) -> String {
    let mut buf = [0 as c_char; 128];
    if unsafe { libc::ttyname_r(fd, buf.as_mut_ptr(), buf.len()) } == 0 {
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
        return s.strip_prefix("/dev/").unwrap_or(&s).to_string();
    }
    format!("tty{vt_num}")
}

fn write_exact_fd(fd: c_int, mut buf: &[u8]) -> bool {
    while !buf.is_empty() {
        let n = unsafe { libc::write(fd, buf.as_ptr() as *const c_void, buf.len()) };
        if n > 0 {
            buf = &buf[n as usize..];
        } else {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            return false;
        }
    }
    true
}

fn read_exact_fd(fd: c_int, mut buf: &mut [u8]) -> bool {
    while !buf.is_empty() {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if n > 0 {
            buf = &mut buf[n as usize..];
        } else if n == 0 {
            return false;
        } else {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            return false;
        }
    }
    true
}

pub fn run_pam_shell_session<F>(
    pam_service: &str,
    username: &str,
    password: &str,
    tty_fd: c_int,
    vt_num: usize,
    shell_override: Option<&str>,
    before_exec: F,
) -> Result<i32, PamAuthError>
where
    F: FnOnce(),
{
    let pw_info = lookup_user(username)?;
    let c_service = CString::new(pam_service).map_err(|_| PamAuthError {
        code: -1,
        message: "invalid pam service".to_string(),
    })?;
    let c_username = CString::new(username).map_err(|_| PamAuthError {
        code: -1,
        message: "invalid username".to_string(),
    })?;
    let c_password = CString::new(password).map_err(|_| PamAuthError {
        code: -1,
        message: "invalid password".to_string(),
    })?;

    let seat_hint = std::env::var("XDG_SEAT").ok();
    let eff_shell = shell_override
        .filter(|s| !s.is_empty())
        .or_else(|| (!pw_info.shell.is_empty()).then_some(pw_info.shell.as_str()))
        .unwrap_or("/run/current-system/sw/bin/nu")
        .to_string();
    let eff_term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());
    let tty_dev = tty_short_name(tty_fd, vt_num);

    let mut auth_pipe = [-1 as c_int; 2];
    if unsafe { libc::pipe2(auth_pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(PamAuthError {
            code: -1,
            message: "pipe2(auth) failed".to_string(),
        });
    }
    let mut go_pipe = [-1 as c_int; 2];
    if unsafe { libc::pipe2(go_pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        unsafe {
            libc::close(auth_pipe[0]);
            libc::close(auth_pipe[1]);
        }
        return Err(PamAuthError {
            code: -1,
            message: "pipe2(go) failed".to_string(),
        });
    }

    let has_ctty = unsafe { libc::isatty(tty_fd) == 1 };
    let parent_pgrp = unsafe { libc::getpgrp() };

    let wrapper_pid: pid_t = unsafe { libc::fork() };
    if wrapper_pid < 0 {
        unsafe {
            libc::close(auth_pipe[0]);
            libc::close(auth_pipe[1]);
            libc::close(go_pipe[0]);
            libc::close(go_pipe[1]);
        }
        return Err(PamAuthError {
            code: -1,
            message: "fork(pam wrapper) failed".to_string(),
        });
    }

    if wrapper_pid == 0 {
        // Dedicated root PAM session leader child:
        // Scrubbing inherited XDG_* vars here is 100% thread-safe and keeps the outer
        // kmscon-stage daemon's cgroup, loginuid, and environment untouched across re-logins!
        unsafe {
            libc::close(auth_pipe[0]);
            libc::close(go_pipe[1]);
            scrub_inherited_session_env();
        }

        let conv = PamConv {
            conv: Some(pam_conv_cb),
            appdata_ptr: c_password.as_ptr() as *mut c_void,
        };

        let mut pamh: *mut c_void = ptr::null_mut();
        let rc_start = unsafe {
            pam_start(
                c_service.as_ptr(),
                c_username.as_ptr(),
                &conv,
                &mut pamh,
            )
        };
        if rc_start != PAM_SUCCESS {
            let err = check_pam(pamh, rc_start).unwrap_err();
            let _ = write_exact_fd(auth_pipe[1], &err.code.to_ne_bytes());
            if !pamh.is_null() {
                unsafe {
                    let _ = pam_end(pamh, rc_start);
                }
            }
            unsafe {
                libc::close(auth_pipe[1]);
                libc::close(go_pipe[0]);
                libc::_exit(1);
            }
        }

        let mut cred_established = false;
        let mut session_opened = false;

        let setup_res = (|| -> Result<BTreeMap<String, String>, PamAuthError> {
            if let Ok(c_tty) = CString::new(tty_dev.as_str()) {
                check_pam(pamh, unsafe {
                    pam_set_item(pamh, PAM_TTY, c_tty.as_ptr() as *const c_void)
                })?;
            }

            check_pam(pamh, unsafe { pam_authenticate(pamh, 0) })?;
            check_pam(pamh, unsafe { pam_acct_mgmt(pamh, 0) })?;
            check_pam(pamh, unsafe { pam_setcred(pamh, PAM_ESTABLISH_CRED) })?;
            cred_established = true;

            let prepared_env = prepare_pam_env_vars(
                &tty_dev,
                vt_num,
                seat_hint.as_deref(),
                &pw_info.name,
                &pw_info.dir,
                &eff_shell,
                &eff_term,
            );
            for kv in &prepared_env {
                if let Ok(c_kv) = CString::new(kv.as_str()) {
                    check_pam(pamh, unsafe { pam_putenv(pamh, c_kv.as_ptr()) })?;
                }
            }

            check_pam(pamh, unsafe { pam_open_session(pamh, 0) })?;
            session_opened = true;

            let raw_env = unsafe { drain_pam_envlist(pam_getenvlist(pamh)) };
            let rt_dir = std::path::PathBuf::from(format!("/run/user/{}", pw_info.uid));
            let has_xdg_rt = raw_env
                .get("XDG_RUNTIME_DIR")
                .map(|s| !s.trim().is_empty() && Path::new(s).is_dir())
                .unwrap_or(false);

            // Safety net for tty1 (greetd greeter scope -> AlreadySessionMember):
            // ask systemd to start `user-runtime-dir@<uid>.service` + `user@<uid>.service` if needed.
            if !has_xdg_rt && !rt_dir.is_dir() && unsafe { libc::geteuid() } == 0 {
                crate::sdbus::start_systemd_user_runtime(pw_info.uid);
                for _ in 0..20 {
                    if rt_dir.is_dir() {
                        break;
                    }
                    let req = libc::timespec {
                        tv_sec: 0,
                        tv_nsec: 15_000_000,
                    };
                    unsafe {
                        libc::nanosleep(&req, ptr::null_mut());
                    }
                }
            }

            Ok(finalize_child_env(
                raw_env,
                &pw_info.name,
                &pw_info.dir,
                &eff_shell,
                &eff_term,
                &rt_dir,
            ))
        })();

        let child_env = match setup_res {
            Ok(env) => env,
            Err(err) => {
                let code = if err.code == 0 { -1 } else { err.code };
                let _ = write_exact_fd(auth_pipe[1], &code.to_ne_bytes());
                unsafe {
                    if session_opened {
                        let _ = pam_close_session(pamh, 0);
                    }
                    if cred_established {
                        let _ = pam_setcred(pamh, PAM_DELETE_CRED);
                    }
                    let _ = pam_end(pamh, code);
                    libc::close(auth_pipe[1]);
                    libc::close(go_pipe[0]);
                    libc::_exit(1);
                }
            }
        };

        // Pre-allocate all CStrings before fork so the user shell child never touches the allocator!
        let Ok(c_shell) = CString::new(eff_shell.as_str()) else {
            let _ = write_exact_fd(auth_pipe[1], &(-1i32).to_ne_bytes());
            unsafe {
                let _ = pam_close_session(pamh, 0);
                let _ = pam_setcred(pamh, PAM_DELETE_CRED);
                let _ = pam_end(pamh, PAM_SUCCESS);
                libc::_exit(1);
            }
        };
        let c_flag_login = CString::new("-l").unwrap();
        let argv_ptrs: [*const c_char; 3] = [c_shell.as_ptr(), c_flag_login.as_ptr(), ptr::null()];

        let env_cstrings: Vec<CString> = child_env
            .iter()
            .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
            .collect();
        let mut envp_ptrs: Vec<*const c_char> = env_cstrings.iter().map(|s| s.as_ptr()).collect();
        envp_ptrs.push(ptr::null());

        let c_pw_name =
            CString::new(pw_info.name.as_str()).unwrap_or_else(|_| CString::new("root").unwrap());
        let c_home =
            CString::new(pw_info.dir.as_str()).unwrap_or_else(|_| CString::new("/").unwrap());

        // Signal parent that PAM auth + session open succeeded, then wait for `before_exec()` TTY prep!
        let ok_code: c_int = 0;
        let _ = write_exact_fd(auth_pipe[1], &ok_code.to_ne_bytes());
        unsafe {
            libc::close(auth_pipe[1]);
        }

        let mut dummy = [0u8; 1];
        let _ = read_exact_fd(go_pipe[0], &mut dummy);
        unsafe {
            libc::close(go_pipe[0]);
        }

        let exit_code = unsafe {
            let _ = libc::signal(libc::SIGINT, libc::SIG_IGN);
            let _ = libc::signal(libc::SIGQUIT, libc::SIG_IGN);
            let _ = libc::signal(libc::SIGTSTP, libc::SIG_IGN);
            let _ = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            let _ = libc::signal(libc::SIGTTIN, libc::SIG_IGN);

            let shell_pid: pid_t = libc::fork();
            if shell_pid < 0 {
                126
            } else if shell_pid == 0 {
                let _ = libc::setpgid(0, 0);
                if has_ctty {
                    let _ = libc::tcsetpgrp(tty_fd, libc::getpid());
                }

                let mut empty_mask: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut empty_mask);
                libc::pthread_sigmask(libc::SIG_SETMASK, &empty_mask, ptr::null_mut());

                for &sig in &[
                    libc::SIGINT,
                    libc::SIGQUIT,
                    libc::SIGTERM,
                    libc::SIGHUP,
                    libc::SIGTSTP,
                    libc::SIGTTOU,
                    libc::SIGTTIN,
                    libc::SIGWINCH,
                ] {
                    libc::signal(sig, libc::SIG_DFL);
                }

                if libc::initgroups(c_pw_name.as_ptr(), pw_info.gid) != 0 {
                    libc::_exit(126);
                }
                if libc::setgid(pw_info.gid) != 0 {
                    libc::_exit(126);
                }
                if libc::setuid(pw_info.uid) != 0 {
                    libc::_exit(126);
                }
                let _ = libc::chdir(c_home.as_ptr());

                libc::execve(c_shell.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
                let msg = b"kmscon-stage: failed to exec login shell\r\n";
                let _ = libc::write(2, msg.as_ptr() as *const c_void, msg.len());
                libc::_exit(127);
            } else {
                let _ = libc::setpgid(shell_pid, shell_pid);
                if has_ctty {
                    let _ = libc::tcsetpgrp(tty_fd, shell_pid);
                }
                CHILD_PGID.store(shell_pid, Ordering::SeqCst);

                let mut sa_fwd: libc::sigaction = std::mem::zeroed();
                sa_fwd.sa_sigaction = forward_signal_to_child as *const () as usize;
                libc::sigemptyset(&mut sa_fwd.sa_mask);
                sa_fwd.sa_flags = 0;
                libc::sigaction(libc::SIGHUP, &sa_fwd, ptr::null_mut());
                libc::sigaction(libc::SIGTERM, &sa_fwd, ptr::null_mut());

                let mut status: c_int = 0;
                loop {
                    let w = libc::waitpid(shell_pid, &mut status, 0);
                    if w == shell_pid {
                        break;
                    }
                    if w < 0 {
                        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                        if err == libc::EINTR {
                            continue;
                        }
                        break;
                    }
                }
                CHILD_PGID.store(0, Ordering::SeqCst);

                if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else if libc::WIFSIGNALED(status) {
                    128 + libc::WTERMSIG(status)
                } else {
                    0
                }
            }
        };

        unsafe {
            let rc_end = pam_close_session(pamh, 0);
            let _ = pam_setcred(pamh, PAM_DELETE_CRED);
            let _ = pam_end(pamh, rc_end);
            libc::_exit(exit_code);
        }
    }

    // Parent (`kmscon-stage`)
    unsafe {
        libc::close(auth_pipe[1]);
        libc::close(go_pipe[0]);
    }

    let mut code_bytes = [0u8; 4];
    let got_status = read_exact_fd(auth_pipe[0], &mut code_bytes);
    unsafe {
        libc::close(auth_pipe[0]);
    }
    let auth_code = if got_status {
        c_int::from_ne_bytes(code_bytes)
    } else {
        -1
    };

    if auth_code != 0 {
        unsafe {
            libc::close(go_pipe[1]);
            let mut st: c_int = 0;
            loop {
                let w = libc::waitpid(wrapper_pid, &mut st, 0);
                if w == wrapper_pid || (w < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)) {
                    break;
                }
            }
        }
        return Err(PamAuthError {
            code: auth_code,
            message: format!("authentication/session setup failed ({auth_code})"),
        });
    }

    before_exec();

    unsafe {
        let old_int = libc::signal(libc::SIGINT, libc::SIG_IGN);
        let old_quit = libc::signal(libc::SIGQUIT, libc::SIG_IGN);
        let old_tstp = libc::signal(libc::SIGTSTP, libc::SIG_IGN);
        let old_ttou = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        let old_ttin = libc::signal(libc::SIGTTIN, libc::SIG_IGN);

        WRAPPER_PID.store(wrapper_pid, Ordering::SeqCst);
        let mut sa_fwd: libc::sigaction = std::mem::zeroed();
        sa_fwd.sa_sigaction = forward_signal_to_wrapper as *const () as usize;
        libc::sigemptyset(&mut sa_fwd.sa_mask);
        sa_fwd.sa_flags = 0;
        let mut old_hup: libc::sigaction = std::mem::zeroed();
        let mut old_term: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, &sa_fwd, &mut old_hup);
        libc::sigaction(libc::SIGTERM, &sa_fwd, &mut old_term);

        // Release wrapper child to fork & exec the login shell now that TTY banner & termios are ready!
        libc::close(go_pipe[1]);

        let mut status: c_int = 0;
        loop {
            let w = libc::waitpid(wrapper_pid, &mut status, 0);
            if w == wrapper_pid {
                break;
            }
            if w < 0 {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if err == libc::EINTR {
                    continue;
                }
                break;
            }
        }

        WRAPPER_PID.store(0, Ordering::SeqCst);
        libc::sigaction(libc::SIGHUP, &old_hup, ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &old_term, ptr::null_mut());

        if has_ctty {
            let _ = libc::tcsetpgrp(tty_fd, parent_pgrp);
        }

        libc::signal(libc::SIGINT, old_int);
        libc::signal(libc::SIGQUIT, old_quit);
        libc::signal(libc::SIGTSTP, old_tstp);
        libc::signal(libc::SIGTTOU, old_ttou);
        libc::signal(libc::SIGTTIN, old_ttin);

        let exit_code = if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else if libc::WIFSIGNALED(status) {
            128 + libc::WTERMSIG(status)
        } else {
            0
        };
        Ok(exit_code)
    }
}

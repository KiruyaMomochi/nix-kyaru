use libc::{c_char, c_int, c_void, gid_t, pid_t, uid_t};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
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
        if !m_ptr.is_null() && unsafe { (*m_ptr).msg_style } == PAM_PROMPT_ECHO_OFF && !pw_ptr.is_null() {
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
    Err(PamAuthError { code: rc, message: msg })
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

static CHILD_PGID: AtomicI32 = AtomicI32::new(0);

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
        let err = check_pam(pamh, rc_start);
        if !pamh.is_null() {
            unsafe {
                let _ = pam_end(pamh, rc_start);
            }
        }
        return Err(err.unwrap_err());
    }

    let mut cred_established = false;
    let mut session_opened = false;

    let result = (|| -> Result<i32, PamAuthError> {
        let tty_dev = tty_short_name(tty_fd, vt_num);
        if let Ok(c_tty) = CString::new(tty_dev) {
            check_pam(pamh, unsafe {
                pam_set_item(pamh, PAM_TTY, c_tty.as_ptr() as *const c_void)
            })?;
        }

        check_pam(pamh, unsafe { pam_authenticate(pamh, 0) })?;
        check_pam(pamh, unsafe { pam_acct_mgmt(pamh, 0) })?;
        check_pam(pamh, unsafe { pam_setcred(pamh, PAM_ESTABLISH_CRED) })?;
        cred_established = true;

        let eff_seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".to_string());
        let eff_vt = vt_num.to_string();
        let eff_shell = shell_override
            .filter(|s| !s.is_empty())
            .or_else(|| (!pw_info.shell.is_empty()).then_some(pw_info.shell.as_str()))
            .unwrap_or("/run/current-system/sw/bin/nu");
        let eff_term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string());

        let prepared_env = [
            format!("XDG_SEAT={eff_seat}"),
            format!("XDG_VTNR={eff_vt}"),
            "XDG_SESSION_TYPE=tty".to_string(),
            "XDG_SESSION_CLASS=user".to_string(),
            format!("USER={}", pw_info.name),
            format!("LOGNAME={}", pw_info.name),
            format!("HOME={}", pw_info.dir),
            format!("SHELL={eff_shell}"),
            format!("TERM={eff_term}"),
            "COLORTERM=truecolor".to_string(),
            "TERM_SESSION_TYPE=kms".to_string(),
        ];
        for kv in &prepared_env {
            if let Ok(c_kv) = CString::new(kv.as_str()) {
                check_pam(pamh, unsafe { pam_putenv(pamh, c_kv.as_ptr()) })?;
            }
        }

        check_pam(pamh, unsafe { pam_open_session(pamh, 0) })?;
        session_opened = true;

        let mut child_env = unsafe { drain_pam_envlist(pam_getenvlist(pamh)) };
        child_env.remove("XDG_SESSION_CLASS");
        child_env.remove("GREETD_SOCK");
        if child_env.get("PATH").map(|p| p.is_empty()).unwrap_or(true) {
            child_env.insert(
                "PATH".to_string(),
                "/run/wrappers/bin:/run/current-system/sw/bin".to_string(),
            );
        }
        child_env.entry("USER".to_string()).or_insert_with(|| pw_info.name.clone());
        child_env.entry("LOGNAME".to_string()).or_insert_with(|| pw_info.name.clone());
        child_env.entry("HOME".to_string()).or_insert_with(|| pw_info.dir.clone());
        child_env.entry("SHELL".to_string()).or_insert_with(|| eff_shell.to_string());
        child_env.entry("TERM".to_string()).or_insert_with(|| eff_term);

        // Pre-allocate all CStrings before fork so the child never touches the allocator!
        let c_shell = CString::new(eff_shell).map_err(|_| PamAuthError {
            code: -1,
            message: "invalid shell path".to_string(),
        })?;
        let c_flag_login = CString::new("-l").unwrap();
        let argv_ptrs: [*const c_char; 3] = [
            c_shell.as_ptr(),
            c_flag_login.as_ptr(),
            ptr::null(),
        ];

        let env_cstrings: Vec<CString> = child_env
            .iter()
            .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
            .collect();
        let mut envp_ptrs: Vec<*const c_char> = env_cstrings.iter().map(|s| s.as_ptr()).collect();
        envp_ptrs.push(ptr::null());

        let c_pw_name = CString::new(pw_info.name.as_str()).map_err(|_| PamAuthError {
            code: -1,
            message: "invalid pw_name".to_string(),
        })?;
        let c_home = CString::new(pw_info.dir.as_str()).unwrap_or_else(|_| CString::new("/").unwrap());

        before_exec();

        let has_ctty = unsafe { libc::isatty(tty_fd) == 1 };
        let parent_pgrp = unsafe { libc::getpgrp() };

        unsafe {
            let old_int = libc::signal(libc::SIGINT, libc::SIG_IGN);
            let old_quit = libc::signal(libc::SIGQUIT, libc::SIG_IGN);
            let old_tstp = libc::signal(libc::SIGTSTP, libc::SIG_IGN);
            let old_ttou = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            let old_ttin = libc::signal(libc::SIGTTIN, libc::SIG_IGN);

            let pid: pid_t = libc::fork();
            if pid < 0 {
                libc::signal(libc::SIGINT, old_int);
                libc::signal(libc::SIGQUIT, old_quit);
                libc::signal(libc::SIGTSTP, old_tstp);
                libc::signal(libc::SIGTTOU, old_ttou);
                libc::signal(libc::SIGTTIN, old_ttin);
                return Err(PamAuthError {
                    code: -1,
                    message: "fork failed".to_string(),
                });
            }

            if pid == 0 {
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
            }

            let _ = libc::setpgid(pid, pid);
            if has_ctty {
                let _ = libc::tcsetpgrp(tty_fd, pid);
            }
            CHILD_PGID.store(pid, Ordering::SeqCst);

            let mut sa_fwd: libc::sigaction = std::mem::zeroed();
            sa_fwd.sa_sigaction = forward_signal_to_child as *const () as usize;
            libc::sigemptyset(&mut sa_fwd.sa_mask);
            sa_fwd.sa_flags = 0;
            let mut old_hup: libc::sigaction = std::mem::zeroed();
            let mut old_term: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGHUP, &sa_fwd, &mut old_hup);
            libc::sigaction(libc::SIGTERM, &sa_fwd, &mut old_term);

            let mut status: c_int = 0;
            loop {
                let w = libc::waitpid(pid, &mut status, 0);
                if w == pid {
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
            libc::sigaction(libc::SIGHUP, &old_hup, ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &old_term, ptr::null_mut());

            // Reclaim foreground PTY control before restoring SIGTTOU!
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
    })();

    unsafe {
        let mut rc_end = PAM_SUCCESS;
        if session_opened {
            rc_end = pam_close_session(pamh, 0);
        }
        if cred_established {
            let _ = pam_setcred(pamh, PAM_DELETE_CRED);
        }
        let _ = pam_end(pamh, rc_end);
    }

    result
}

use crate::common::monotonic_sec;
use libc::{c_char, c_int, c_void};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::ptr;

#[derive(Clone, Debug)]
pub struct TrackedUnit {
    pub name: String,
    pub description: String,
    pub active_state: String,
    pub sub_state: String,
    pub object_path: String,
    pub started_monotonic_usec: u64,
    pub changed_monotonic_usec: u64,
    pub result: String,
    pub exit_status: Option<i32>,
    pub wanted_by: Vec<String>,
}

impl TrackedUnit {
    pub fn elapsed_activating_sec(&self, now_monotonic_sec: Option<f64>) -> f64 {
        if self.active_state != "activating" || self.started_monotonic_usec == 0 {
            return 0.0;
        }
        let now = now_monotonic_sec.unwrap_or_else(monotonic_sec);
        (now - (self.started_monotonic_usec as f64 / 1_000_000.0)).max(0.0)
    }

    pub fn duration_sec(&self) -> f64 {
        if self.started_monotonic_usec > 0
            && self.changed_monotonic_usec >= self.started_monotonic_usec
        {
            (self.changed_monotonic_usec - self.started_monotonic_usec) as f64 / 1_000_000.0
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug)]
pub struct BootStateSnapshot {
    pub system_state: String,
    pub progress: f64,
    pub n_jobs: u32,
    pub boot_finished: bool,
    pub userspace_monotonic_usec: u64,
    pub finish_monotonic_usec: u64,
    pub activating: HashMap<String, TrackedUnit>,
    pub failed: HashMap<String, TrackedUnit>,
}

#[allow(non_camel_case_types)]
mod ffi {
    use libc::{c_char, c_int, c_void};

    pub enum sd_bus {}
    pub enum sd_bus_message {}
    pub enum sd_bus_slot {}

    #[repr(C)]
    pub struct sd_bus_error {
        pub name: *const c_char,
        pub message: *const c_char,
        pub _need_free: c_int,
    }

    pub type sd_bus_message_handler_t = Option<
        unsafe extern "C" fn(
            m: *mut sd_bus_message,
            userdata: *mut c_void,
            ret_error: *mut sd_bus_error,
        ) -> c_int,
    >;

    unsafe extern "C" {
        pub fn sd_bus_open_system(ret: *mut *mut sd_bus) -> c_int;
        pub fn sd_bus_flush_close_unref(bus: *mut sd_bus) -> *mut sd_bus;
        pub fn sd_bus_get_fd(bus: *mut sd_bus) -> c_int;
        pub fn sd_bus_process(bus: *mut sd_bus, ret: *mut *mut sd_bus_message) -> c_int;

        pub fn sd_bus_slot_unref(slot: *mut sd_bus_slot) -> *mut sd_bus_slot;
        pub fn sd_bus_add_match(
            bus: *mut sd_bus,
            ret_slot: *mut *mut sd_bus_slot,
            match_rule: *const c_char,
            callback: sd_bus_message_handler_t,
            userdata: *mut c_void,
        ) -> c_int;

        pub fn sd_bus_message_new_method_call(
            bus: *mut sd_bus,
            ret: *mut *mut sd_bus_message,
            destination: *const c_char,
            path: *const c_char,
            interface: *const c_char,
            member: *const c_char,
        ) -> c_int;
        pub fn sd_bus_message_unref(m: *mut sd_bus_message) -> *mut sd_bus_message;
        pub fn sd_bus_message_append_basic(
            m: *mut sd_bus_message,
            type_: c_char,
            p: *const c_void,
        ) -> c_int;
        pub fn sd_bus_message_append_strv(m: *mut sd_bus_message, l: *const *const c_char) -> c_int;
        pub fn sd_bus_call(
            bus: *mut sd_bus,
            m: *mut sd_bus_message,
            usec: u64,
            reterr_error: *mut sd_bus_error,
            ret_reply: *mut *mut sd_bus_message,
        ) -> c_int;

        pub fn sd_bus_message_get_path(m: *mut sd_bus_message) -> *const c_char;
        pub fn sd_bus_message_get_interface(m: *mut sd_bus_message) -> *const c_char;
        pub fn sd_bus_message_get_member(m: *mut sd_bus_message) -> *const c_char;
        pub fn sd_bus_message_enter_container(
            m: *mut sd_bus_message,
            type_: c_char,
            contents: *const c_char,
        ) -> c_int;
        pub fn sd_bus_message_exit_container(m: *mut sd_bus_message) -> c_int;
        pub fn sd_bus_message_read_basic(
            m: *mut sd_bus_message,
            type_: c_char,
            p: *mut c_void,
        ) -> c_int;

        pub fn sd_bus_get_property_string(
            bus: *mut sd_bus,
            destination: *const c_char,
            path: *const c_char,
            interface: *const c_char,
            member: *const c_char,
            reterr_error: *mut sd_bus_error,
            ret: *mut *mut c_char,
        ) -> c_int;
        pub fn sd_bus_get_property_trivial(
            bus: *mut sd_bus,
            destination: *const c_char,
            path: *const c_char,
            interface: *const c_char,
            member: *const c_char,
            reterr_error: *mut sd_bus_error,
            type_: c_char,
            ret: *mut c_void,
        ) -> c_int;
        pub fn sd_bus_get_property_strv(
            bus: *mut sd_bus,
            destination: *const c_char,
            path: *const c_char,
            interface: *const c_char,
            member: *const c_char,
            reterr_error: *mut sd_bus_error,
            ret: *mut *mut *mut c_char,
        ) -> c_int;

        pub fn sd_bus_error_free(e: *mut sd_bus_error);
    }
}

struct BusError(ffi::sd_bus_error);

impl BusError {
    fn new() -> Self {
        Self(ffi::sd_bus_error {
            name: ptr::null(),
            message: ptr::null(),
            _need_free: 0,
        })
    }
}

impl Drop for BusError {
    fn drop(&mut self) {
        unsafe {
            ffi::sd_bus_error_free(&mut self.0);
        }
    }
}

struct BusMsg(*mut ffi::sd_bus_message);

impl Drop for BusMsg {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::sd_bus_message_unref(self.0);
            }
        }
    }
}

struct SignalShared {
    needs_refresh: Cell<bool>,
    lock_event: Cell<Option<bool>>,
    last_changed_path: std::cell::RefCell<Option<String>>,
}

unsafe extern "C" fn on_dbus_signal(
    m: *mut ffi::sd_bus_message,
    userdata: *mut c_void,
    _ret_err: *mut ffi::sd_bus_error,
) -> c_int {
    if m.is_null() || userdata.is_null() {
        return 0;
    }
    let shared = unsafe { &*(userdata as *const SignalShared) };
    let iface = unsafe {
        let p = ffi::sd_bus_message_get_interface(m);
        if p.is_null() {
            ""
        } else {
            CStr::from_ptr(p).to_str().unwrap_or("")
        }
    };
    let member = unsafe {
        let p = ffi::sd_bus_message_get_member(m);
        if p.is_null() {
            ""
        } else {
            CStr::from_ptr(p).to_str().unwrap_or("")
        }
    };
    let path = unsafe {
        let p = ffi::sd_bus_message_get_path(m);
        if p.is_null() {
            ""
        } else {
            CStr::from_ptr(p).to_str().unwrap_or("")
        }
    };

    if iface == "org.freedesktop.login1.Session" {
        if member == "Lock" {
            shared.lock_event.set(Some(true));
        } else if member == "Unlock" {
            shared.lock_event.set(Some(false));
        }
        return 0;
    }

    if iface == "org.freedesktop.login1.Manager" && member == "PrepareForSleep" {
        let mut sleeping: c_int = 0;
        if unsafe {
            ffi::sd_bus_message_read_basic(m, b'b' as c_char, &mut sleeping as *mut _ as *mut c_void)
        } >= 0
            && sleeping != 0
        {
            shared.lock_event.set(Some(true));
        }
        return 0;
    }

    if matches!(member, "JobNew" | "JobRemoved" | "StartupFinished") {
        shared.needs_refresh.set(true);
    } else if member == "PropertiesChanged" {
        *shared.last_changed_path.borrow_mut() = Some(path.to_string());
        shared.needs_refresh.set(true);
    }
    0
}

const SYSTEMD_DEST: &CStr = c"org.freedesktop.systemd1";
const SYSTEMD_PATH: &CStr = c"/org/freedesktop/systemd1";
const MGR_IFACE: &CStr = c"org.freedesktop.systemd1.Manager";
const UNIT_IFACE: &CStr = c"org.freedesktop.systemd1.Unit";
const SVC_IFACE: &CStr = c"org.freedesktop.systemd1.Service";
const MNT_IFACE: &CStr = c"org.freedesktop.systemd1.Mount";

pub struct SystemdBootObserver {
    bus: *mut ffi::sd_bus,
    slots: Vec<*mut ffi::sd_bus_slot>,
    shared: Box<SignalShared>,
    tracked_paths: HashSet<String>,
}

impl Drop for SystemdBootObserver {
    fn drop(&mut self) {
        unsafe {
            for slot in self.slots.drain(..) {
                if !slot.is_null() {
                    ffi::sd_bus_slot_unref(slot);
                }
            }
            if !self.bus.is_null() {
                ffi::sd_bus_flush_close_unref(self.bus);
                self.bus = ptr::null_mut();
            }
        }
    }
}

impl SystemdBootObserver {
    pub fn connect() -> Result<(Self, BootStateSnapshot), String> {
        let mut bus: *mut ffi::sd_bus = ptr::null_mut();
        let rc = unsafe { ffi::sd_bus_open_system(&mut bus) };
        if rc < 0 || bus.is_null() {
            return Err(format!("sd_bus_open_system failed: {rc}"));
        }

        let shared = Box::new(SignalShared {
            needs_refresh: Cell::new(false),
            lock_event: Cell::new(None),
            last_changed_path: std::cell::RefCell::new(None),
        });

        let mut obs = Self {
            bus,
            slots: Vec::new(),
            shared,
            tracked_paths: HashSet::new(),
        };

        // Call Subscribe() on org.freedesktop.systemd1.Manager
        unsafe {
            let mut call: *mut ffi::sd_bus_message = ptr::null_mut();
            if ffi::sd_bus_message_new_method_call(
                obs.bus,
                &mut call,
                SYSTEMD_DEST.as_ptr(),
                SYSTEMD_PATH.as_ptr(),
                MGR_IFACE.as_ptr(),
                c"Subscribe".as_ptr(),
            ) >= 0
            {
                let _call_guard = BusMsg(call);
                let mut err = BusError::new();
                let mut reply: *mut ffi::sd_bus_message = ptr::null_mut();
                let _ = ffi::sd_bus_call(obs.bus, call, 0, &mut err.0, &mut reply);
                let _reply_guard = BusMsg(reply);
            }
        }

        let rules = [
            c"type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='JobNew'",
            c"type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='JobRemoved'",
            c"type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='StartupFinished'",
            c"type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
            c"type='signal',interface='org.freedesktop.login1.Session',member='Lock'",
            c"type='signal',interface='org.freedesktop.login1.Session',member='Unlock'",
            c"type='signal',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
        ];

        let userdata = (&*obs.shared) as *const SignalShared as *mut c_void;
        for rule in rules {
            let mut slot: *mut ffi::sd_bus_slot = ptr::null_mut();
            let r = unsafe {
                ffi::sd_bus_add_match(
                    obs.bus,
                    &mut slot,
                    rule.as_ptr(),
                    Some(on_dbus_signal),
                    userdata,
                )
            };
            if r >= 0 && !slot.is_null() {
                obs.slots.push(slot);
            }
        }

        let snap = obs.refresh()?;
        Ok((obs, snap))
    }

    pub fn fd(&self) -> c_int {
        if self.bus.is_null() {
            -1
        } else {
            unsafe { ffi::sd_bus_get_fd(self.bus) }
        }
    }

    pub fn poll_events(&mut self) -> (Option<BootStateSnapshot>, Option<bool>) {
        if self.bus.is_null() {
            return (None, None);
        }
        unsafe {
            while ffi::sd_bus_process(self.bus, ptr::null_mut()) > 0 {}
        }

        let lock_ev = self.shared.lock_event.take();
        let mut should_refresh = self.shared.needs_refresh.replace(false);
        if should_refresh {
            if let Some(p) = self.shared.last_changed_path.borrow_mut().take() {
                if !p.is_empty() && p != "/org/freedesktop/systemd1" && !self.tracked_paths.contains(&p)
                {
                    should_refresh = false;
                }
            }
        }

        let snap = if should_refresh {
            self.refresh().ok()
        } else {
            None
        };
        (snap, lock_ev)
    }

    fn get_prop_string(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<String> {
        let mut err = BusError::new();
        let mut ptr_str: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            ffi::sd_bus_get_property_string(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                &mut ptr_str,
            )
        };
        if rc < 0 || ptr_str.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr_str) }.to_string_lossy().into_owned();
        unsafe { libc::free(ptr_str as *mut c_void) };
        Some(s)
    }

    fn get_prop_u64(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<u64> {
        let mut err = BusError::new();
        let mut val: u64 = 0;
        let rc = unsafe {
            ffi::sd_bus_get_property_trivial(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                b't' as c_char,
                &mut val as *mut u64 as *mut c_void,
            )
        };
        (rc >= 0).then_some(val)
    }

    fn get_prop_u32(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<u32> {
        let mut err = BusError::new();
        let mut val: u32 = 0;
        let rc = unsafe {
            ffi::sd_bus_get_property_trivial(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                b'u' as c_char,
                &mut val as *mut u32 as *mut c_void,
            )
        };
        (rc >= 0).then_some(val)
    }

    fn get_prop_i32(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<i32> {
        let mut err = BusError::new();
        let mut val: i32 = 0;
        let rc = unsafe {
            ffi::sd_bus_get_property_trivial(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                b'i' as c_char,
                &mut val as *mut i32 as *mut c_void,
            )
        };
        (rc >= 0).then_some(val)
    }

    fn get_prop_f64(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<f64> {
        let mut err = BusError::new();
        let mut val: f64 = 0.0;
        let rc = unsafe {
            ffi::sd_bus_get_property_trivial(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                b'd' as c_char,
                &mut val as *mut f64 as *mut c_void,
            )
        };
        (rc >= 0).then_some(val)
    }

    fn get_prop_strv(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Vec<String> {
        let mut err = BusError::new();
        let mut strv: *mut *mut c_char = ptr::null_mut();
        let rc = unsafe {
            ffi::sd_bus_get_property_strv(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                &mut strv,
            )
        };
        if rc < 0 || strv.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0usize;
        unsafe {
            loop {
                let p = *strv.add(i);
                if p.is_null() {
                    break;
                }
                out.push(CStr::from_ptr(p).to_string_lossy().into_owned());
                libc::free(p as *mut c_void);
                i += 1;
            }
            libc::free(strv as *mut c_void);
        }
        out
    }

    fn enrich_unit(&self, u: &mut TrackedUnit) {
        let Ok(c_path) = CString::new(u.object_path.as_str()) else {
            return;
        };
        u.started_monotonic_usec = self
            .get_prop_u64(&c_path, UNIT_IFACE, c"InactiveExitTimestampMonotonic")
            .unwrap_or(0);
        u.changed_monotonic_usec = self
            .get_prop_u64(&c_path, UNIT_IFACE, c"StateChangeTimestampMonotonic")
            .unwrap_or(0);
        u.wanted_by = self.get_prop_strv(&c_path, UNIT_IFACE, c"WantedBy");

        if u.active_state == "failed" {
            if u.name.ends_with(".service") {
                u.result = self
                    .get_prop_string(&c_path, SVC_IFACE, c"Result")
                    .unwrap_or_default();
                let st = self
                    .get_prop_i32(&c_path, SVC_IFACE, c"ExecMainStatus")
                    .unwrap_or(0);
                u.exit_status = Some(if st != 0 {
                    st
                } else if u.result != "success" {
                    1
                } else {
                    0
                });
            } else if u.name.ends_with(".mount") {
                u.result = self
                    .get_prop_string(&c_path, MNT_IFACE, c"Result")
                    .unwrap_or_default();
                u.exit_status = Some(1);
            } else {
                u.exit_status = Some(1);
            }
        }
    }

    pub fn refresh(&mut self) -> Result<BootStateSnapshot, String> {
        let system_state = self
            .get_prop_string(SYSTEMD_PATH, MGR_IFACE, c"SystemState")
            .unwrap_or_else(|| "starting".to_string());
        let progress = self
            .get_prop_f64(SYSTEMD_PATH, MGR_IFACE, c"Progress")
            .unwrap_or(0.0);
        let n_jobs = self
            .get_prop_u32(SYSTEMD_PATH, MGR_IFACE, c"NJobs")
            .unwrap_or(0);
        let finish_usec = self
            .get_prop_u64(SYSTEMD_PATH, MGR_IFACE, c"FinishTimestampMonotonic")
            .unwrap_or(0);
        let userspace_usec = self
            .get_prop_u64(SYSTEMD_PATH, MGR_IFACE, c"UserspaceTimestampMonotonic")
            .unwrap_or(0);

        let mut activating = HashMap::new();
        let mut failed = HashMap::new();
        self.tracked_paths.clear();

        unsafe {
            let mut call: *mut ffi::sd_bus_message = ptr::null_mut();
            let rc = ffi::sd_bus_message_new_method_call(
                self.bus,
                &mut call,
                SYSTEMD_DEST.as_ptr(),
                SYSTEMD_PATH.as_ptr(),
                MGR_IFACE.as_ptr(),
                c"ListUnitsByPatterns".as_ptr(),
            );
            if rc >= 0 && !call.is_null() {
                let _call_guard = BusMsg(call);
                let states: [*const c_char; 3] = [
                    c"activating".as_ptr(),
                    c"failed".as_ptr(),
                    ptr::null(),
                ];
                let patterns: [*const c_char; 1] = [ptr::null()];
                let _ = ffi::sd_bus_message_append_strv(call, states.as_ptr());
                let _ = ffi::sd_bus_message_append_strv(call, patterns.as_ptr());

                let mut err = BusError::new();
                let mut reply: *mut ffi::sd_bus_message = ptr::null_mut();
                if ffi::sd_bus_call(self.bus, call, 0, &mut err.0, &mut reply) >= 0
                    && !reply.is_null()
                {
                    let _reply_guard = BusMsg(reply);
                    if ffi::sd_bus_message_enter_container(
                        reply,
                        b'a' as c_char,
                        c"(ssssssouso)".as_ptr(),
                    ) >= 0
                    {
                        while ffi::sd_bus_message_enter_container(
                            reply,
                            b'r' as c_char,
                            c"ssssssouso".as_ptr(),
                        ) > 0
                        {
                            let mut p_name: *const c_char = ptr::null();
                            let mut p_desc: *const c_char = ptr::null();
                            let mut p_load: *const c_char = ptr::null();
                            let mut p_active: *const c_char = ptr::null();
                            let mut p_sub: *const c_char = ptr::null();
                            let mut p_follow: *const c_char = ptr::null();
                            let mut p_obj: *const c_char = ptr::null();
                            let mut job_id: u32 = 0;
                            let mut p_jtype: *const c_char = ptr::null();
                            let mut p_jpath: *const c_char = ptr::null();

                            let ok = ffi::sd_bus_message_read_basic(
                                reply,
                                b's' as c_char,
                                &mut p_name as *mut _ as *mut c_void,
                            ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b's' as c_char,
                                    &mut p_desc as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b's' as c_char,
                                    &mut p_load as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b's' as c_char,
                                    &mut p_active as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b's' as c_char,
                                    &mut p_sub as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b's' as c_char,
                                    &mut p_follow as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b'o' as c_char,
                                    &mut p_obj as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b'u' as c_char,
                                    &mut job_id as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b's' as c_char,
                                    &mut p_jtype as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    reply,
                                    b'o' as c_char,
                                    &mut p_jpath as *mut _ as *mut c_void,
                                ) >= 0;

                            let _ = ffi::sd_bus_message_exit_container(reply);
                            if !ok || p_name.is_null() || p_active.is_null() || p_obj.is_null() {
                                continue;
                            }

                            let name = CStr::from_ptr(p_name).to_string_lossy().into_owned();
                            if name.starts_with("greetd")
                                || name.starts_with("kmsconvt@")
                                || name.starts_with("bgrt-dissolve")
                                || name.starts_with("kmscon-shutdown")
                            {
                                continue;
                            }
                            let desc = if p_desc.is_null() {
                                String::new()
                            } else {
                                CStr::from_ptr(p_desc).to_string_lossy().into_owned()
                            };
                            let active = CStr::from_ptr(p_active).to_string_lossy().into_owned();
                            let sub = if p_sub.is_null() {
                                String::new()
                            } else {
                                CStr::from_ptr(p_sub).to_string_lossy().into_owned()
                            };
                            let obj_path = CStr::from_ptr(p_obj).to_string_lossy().into_owned();

                            let mut tu = TrackedUnit {
                                name: name.clone(),
                                description: desc,
                                active_state: active.clone(),
                                sub_state: sub,
                                object_path: obj_path.clone(),
                                started_monotonic_usec: 0,
                                changed_monotonic_usec: 0,
                                result: String::new(),
                                exit_status: None,
                                wanted_by: Vec::new(),
                            };
                            self.enrich_unit(&mut tu);
                            self.tracked_paths.insert(obj_path);
                            if active == "activating" {
                                activating.insert(name, tu);
                            } else if active == "failed" {
                                failed.insert(name, tu);
                            }
                        }
                        let _ = ffi::sd_bus_message_exit_container(reply);
                    }
                }
            }
        }

        let boot_finished =
            finish_usec > 0 || system_state == "running" || system_state == "degraded";
        Ok(BootStateSnapshot {
            system_state,
            progress,
            n_jobs,
            boot_finished,
            userspace_monotonic_usec: userspace_usec,
            finish_monotonic_usec: finish_usec,
            activating,
            failed,
        })
    }
}

// ============================================================================
// Login1 Power Actions (Greeter top-right inline power strip)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Sleep,
    Reboot,
    PowerOff,
}

impl PowerAction {
    pub const ALL: [Self; 3] = [Self::Sleep, Self::Reboot, Self::PowerOff];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sleep => "sleep",
            Self::Reboot => "reboot",
            Self::PowerOff => "poweroff",
        }
    }

    pub fn icon(self) -> char {
        match self {
            Self::Sleep => '\u{23fe}',    // ⏾ IEC Power Sleep
            Self::Reboot => '\u{21bb}',   // ↻ Clockwise Open Circle Arrow
            Self::PowerOff => '\u{23fb}', // ⏻ IEC Power
        }
    }

    pub fn login1_method(self) -> &'static CStr {
        match self {
            Self::Sleep => c"Suspend",
            Self::Reboot => c"Reboot",
            Self::PowerOff => c"PowerOff",
        }
    }
}

pub fn trigger_login1_power_action(action: PowerAction) -> Result<(), String> {
    let mut bus: *mut ffi::sd_bus = ptr::null_mut();
    let rc = unsafe { ffi::sd_bus_open_system(&mut bus) };
    if rc < 0 || bus.is_null() {
        return Err(format!("sd_bus_open_system failed: {rc}"));
    }

    let res = unsafe {
        let mut call: *mut ffi::sd_bus_message = ptr::null_mut();
        let rc_new = ffi::sd_bus_message_new_method_call(
            bus,
            &mut call,
            c"org.freedesktop.login1".as_ptr(),
            c"/org/freedesktop/login1".as_ptr(),
            c"org.freedesktop.login1.Manager".as_ptr(),
            action.login1_method().as_ptr(),
        );
        if rc_new < 0 || call.is_null() {
            Err(format!("sd_bus_message_new_method_call failed: {rc_new}"))
        } else {
            let _call_guard = BusMsg(call);
            let interactive: c_int = 1;
            let _ = ffi::sd_bus_message_append_basic(
                call,
                b'b' as c_char,
                &interactive as *const c_int as *const c_void,
            );
            let mut err = BusError::new();
            let mut reply: *mut ffi::sd_bus_message = ptr::null_mut();
            let rc_call = ffi::sd_bus_call(bus, call, 3_000_000, &mut err.0, &mut reply);
            let _reply_guard = BusMsg(reply);
            if rc_call < 0 {
                Err(format!("login1 {:?} call failed: {rc_call}", action))
            } else {
                Ok(())
            }
        }
    };

    unsafe {
        ffi::sd_bus_flush_close_unref(bus);
    }
    res
}

/// Ensure `user-runtime-dir@{uid}.service` and `user@{uid}.service` are started via systemd D-Bus.
/// Used as a safety net when `kmscon-stage` runs inside a `greetd` greeter session scope where
/// `pam_systemd.so` may skip `CreateSession` with `AlreadySessionMember`.
pub fn start_systemd_user_runtime(uid: u32) {
    let mut bus: *mut ffi::sd_bus = ptr::null_mut();
    if unsafe { ffi::sd_bus_open_system(&mut bus) } < 0 || bus.is_null() {
        return;
    }

    unsafe {
        for unit in [
            format!("user-runtime-dir@{uid}.service"),
            format!("user@{uid}.service"),
        ] {
            let Ok(c_unit) = CString::new(unit) else {
                continue;
            };
            let mut call: *mut ffi::sd_bus_message = ptr::null_mut();
            if ffi::sd_bus_message_new_method_call(
                bus,
                &mut call,
                SYSTEMD_DEST.as_ptr(),
                SYSTEMD_PATH.as_ptr(),
                MGR_IFACE.as_ptr(),
                c"StartUnit".as_ptr(),
            ) >= 0
                && !call.is_null()
            {
                let _call_guard = BusMsg(call);
                let c_mode = c"replace";
                let _ = ffi::sd_bus_message_append_basic(
                    call,
                    b's' as c_char,
                    c_unit.as_ptr() as *const c_void,
                );
                let _ = ffi::sd_bus_message_append_basic(
                    call,
                    b's' as c_char,
                    c_mode.as_ptr() as *const c_void,
                );
                let mut err = BusError::new();
                let mut reply: *mut ffi::sd_bus_message = ptr::null_mut();
                let _ = ffi::sd_bus_call(bus, call, 1_500_000, &mut err.0, &mut reply);
                let _reply_guard = BusMsg(reply);
            }
        }
        ffi::sd_bus_flush_close_unref(bus);
    }
}

// ============================================================================
// Shutdown Stop-Job Watcher & Unit / FUSE / Mount Force-Kill
// ============================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct StoppingUnitInfo {
    pub name: String,
    pub elapsed_sec: f64,
    pub where_mount: Option<String>,
}

pub fn is_ignored_shutdown_unit(name: &str) -> bool {
    let n = name.trim();
    if n.is_empty() {
        return true;
    }
    if n.ends_with(".target")
        || n.ends_with(".slice")
        || n.ends_with(".device")
        || n.ends_with(".timer")
        || n.ends_with(".path")
        || n.ends_with(".socket")
    {
        return true;
    }
    if n.starts_with("systemd-")
        || n.starts_with("kmsconvt@")
        || n.starts_with("getty@")
        || n.starts_with("autovt@")
    {
        return true;
    }
    matches!(
        n,
        "kmscon-shutdown.service"
            | "bgrt-dissolve.service"
            | "greetd.service"
            | "display-manager.service"
            | "dbus.service"
            | "dbus-broker.service"
    )
}

pub fn unescape_systemd_mount_unit(unit_name: &str) -> Option<String> {
    let stem = unit_name.strip_suffix(".mount")?;
    if stem.is_empty() || stem == "-" {
        return Some("/".to_string());
    }
    let mut bytes = Vec::with_capacity(stem.len() + 1);
    bytes.push(b'/');
    let raw = stem.as_bytes();
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == b'-' {
            bytes.push(b'/');
            i += 1;
        } else if raw[i] == b'\\' && i + 3 < raw.len() && raw[i + 1] == b'x' {
            if let Ok(hex_str) = std::str::from_utf8(&raw[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(val);
                    i += 4;
                    continue;
                }
            }
            bytes.push(raw[i]);
            i += 1;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

pub fn is_protected_mount_path(path: &str) -> bool {
    let p = path.trim_end_matches('/');
    matches!(
        p,
        "" | "/" | "/nix" | "/nix/store" | "/proc" | "/sys" | "/dev" | "/run" | "/boot"
    )
}

pub fn abort_fuse_and_detach_mount(unit_name: &str, where_mount: Option<&str>) {
    if let Ok(entries) = std::fs::read_dir("/sys/fs/fuse/connections") {
        for entry in entries.flatten() {
            let abort_file = entry.path().join("abort");
            let _ = std::fs::write(abort_file, b"1\n");
        }
    }

    let resolved = where_mount
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| unescape_systemd_mount_unit(unit_name));

    if let Some(mpath) = resolved {
        if !is_protected_mount_path(&mpath) {
            if let Ok(c_path) = CString::new(mpath) {
                unsafe {
                    let _ = libc::umount2(c_path.as_ptr(), libc::MNT_DETACH);
                }
            }
        }
    }
}

pub struct ShutdownJobWatcher {
    bus: *mut ffi::sd_bus,
    created_usec: u64,
    first_seen_usec: HashMap<String, u64>,
}

impl Drop for ShutdownJobWatcher {
    fn drop(&mut self) {
        if !self.bus.is_null() {
            unsafe {
                ffi::sd_bus_flush_close_unref(self.bus);
            }
            self.bus = ptr::null_mut();
        }
    }
}

impl ShutdownJobWatcher {
    pub fn connect(now_usec: u64) -> Option<Self> {
        let mut bus: *mut ffi::sd_bus = ptr::null_mut();
        let rc = unsafe { ffi::sd_bus_open_system(&mut bus) };
        if rc < 0 || bus.is_null() {
            return None;
        }
        Some(Self {
            bus,
            created_usec: now_usec,
            first_seen_usec: HashMap::new(),
        })
    }

    fn get_prop_string(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<String> {
        let mut err = BusError::new();
        let mut ptr_str: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            ffi::sd_bus_get_property_string(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                &mut ptr_str,
            )
        };
        if rc < 0 || ptr_str.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr_str) }.to_string_lossy().into_owned();
        unsafe { libc::free(ptr_str as *mut c_void) };
        Some(s)
    }

    fn get_prop_u64(&self, path: &CStr, iface: &CStr, prop: &CStr) -> Option<u64> {
        let mut err = BusError::new();
        let mut val: u64 = 0;
        let rc = unsafe {
            ffi::sd_bus_get_property_trivial(
                self.bus,
                SYSTEMD_DEST.as_ptr(),
                path.as_ptr(),
                iface.as_ptr(),
                prop.as_ptr(),
                &mut err.0,
                b't' as c_char,
                &mut val as *mut u64 as *mut c_void,
            )
        };
        (rc >= 0).then_some(val)
    }

    /// Poll currently stopping units (`ListJobs` running `stop` jobs + `deactivating` units).
    /// Returns `None` if D-Bus has disconnected/exited, or `Some(sorted_stopping_units)`.
    pub fn poll_stopping_units(&mut self, now_usec: u64) -> Option<Vec<StoppingUnitInfo>> {
        if self.bus.is_null() {
            return None;
        }

        // Map of unit_name -> (unit_object_path, known_deactivating)
        let mut candidates: HashMap<String, (String, bool)> = HashMap::new();

        unsafe {
            // 1) Query running `stop` jobs via Manager.ListJobs -> a(usssoo)
            let mut call: *mut ffi::sd_bus_message = ptr::null_mut();
            if ffi::sd_bus_message_new_method_call(
                self.bus,
                &mut call,
                SYSTEMD_DEST.as_ptr(),
                SYSTEMD_PATH.as_ptr(),
                MGR_IFACE.as_ptr(),
                c"ListJobs".as_ptr(),
            ) < 0
                || call.is_null()
            {
                ffi::sd_bus_flush_close_unref(self.bus);
                self.bus = ptr::null_mut();
                return None;
            }
            {
                let _call_guard = BusMsg(call);
                let mut err = BusError::new();
                let mut reply: *mut ffi::sd_bus_message = ptr::null_mut();
                if ffi::sd_bus_call(self.bus, call, 400_000, &mut err.0, &mut reply) < 0
                    || reply.is_null()
                {
                    ffi::sd_bus_flush_close_unref(self.bus);
                    self.bus = ptr::null_mut();
                    return None;
                }
                let _reply_guard = BusMsg(reply);
                if ffi::sd_bus_message_enter_container(
                    reply,
                    b'a' as c_char,
                    c"(usssoo)".as_ptr(),
                ) >= 0
                {
                    while ffi::sd_bus_message_enter_container(
                        reply,
                        b'r' as c_char,
                        c"usssoo".as_ptr(),
                    ) > 0
                    {
                        let mut job_id: u32 = 0;
                        let mut p_uname: *const c_char = ptr::null();
                        let mut p_jtype: *const c_char = ptr::null();
                        let mut p_state: *const c_char = ptr::null();
                        let mut p_jpath: *const c_char = ptr::null();
                        let mut p_upath: *const c_char = ptr::null();

                        let ok = ffi::sd_bus_message_read_basic(
                            reply,
                            b'u' as c_char,
                            &mut job_id as *mut _ as *mut c_void,
                        ) >= 0
                            && ffi::sd_bus_message_read_basic(
                                reply,
                                b's' as c_char,
                                &mut p_uname as *mut _ as *mut c_void,
                            ) >= 0
                            && ffi::sd_bus_message_read_basic(
                                reply,
                                b's' as c_char,
                                &mut p_jtype as *mut _ as *mut c_void,
                            ) >= 0
                            && ffi::sd_bus_message_read_basic(
                                reply,
                                b's' as c_char,
                                &mut p_state as *mut _ as *mut c_void,
                            ) >= 0
                            && ffi::sd_bus_message_read_basic(
                                reply,
                                b'o' as c_char,
                                &mut p_jpath as *mut _ as *mut c_void,
                            ) >= 0
                            && ffi::sd_bus_message_read_basic(
                                reply,
                                b'o' as c_char,
                                &mut p_upath as *mut _ as *mut c_void,
                            ) >= 0;

                        let _ = ffi::sd_bus_message_exit_container(reply);
                        if !ok
                            || p_uname.is_null()
                            || p_jtype.is_null()
                            || p_state.is_null()
                            || p_upath.is_null()
                        {
                            continue;
                        }
                        let jtype = CStr::from_ptr(p_jtype).to_str().unwrap_or("");
                        let state = CStr::from_ptr(p_state).to_str().unwrap_or("");
                        if jtype == "stop" && state == "running" {
                            let uname = CStr::from_ptr(p_uname).to_string_lossy().into_owned();
                            if !is_ignored_shutdown_unit(&uname) {
                                let upath = CStr::from_ptr(p_upath).to_string_lossy().into_owned();
                                candidates.insert(uname, (upath, false));
                            }
                        }
                    }
                    let _ = ffi::sd_bus_message_exit_container(reply);
                }
            }

            // 2) Also include any `deactivating` units via Manager.ListUnitsByPatterns
            let mut ucall: *mut ffi::sd_bus_message = ptr::null_mut();
            if ffi::sd_bus_message_new_method_call(
                self.bus,
                &mut ucall,
                SYSTEMD_DEST.as_ptr(),
                SYSTEMD_PATH.as_ptr(),
                MGR_IFACE.as_ptr(),
                c"ListUnitsByPatterns".as_ptr(),
            ) >= 0
                && !ucall.is_null()
            {
                let _ucall_guard = BusMsg(ucall);
                let states: [*const c_char; 2] = [c"deactivating".as_ptr(), ptr::null()];
                let patterns: [*const c_char; 1] = [ptr::null()];
                let _ = ffi::sd_bus_message_append_strv(ucall, states.as_ptr());
                let _ = ffi::sd_bus_message_append_strv(ucall, patterns.as_ptr());

                let mut err = BusError::new();
                let mut ureply: *mut ffi::sd_bus_message = ptr::null_mut();
                if ffi::sd_bus_call(self.bus, ucall, 400_000, &mut err.0, &mut ureply) >= 0
                    && !ureply.is_null()
                {
                    let _ureply_guard = BusMsg(ureply);
                    if ffi::sd_bus_message_enter_container(
                        ureply,
                        b'a' as c_char,
                        c"(ssssssouso)".as_ptr(),
                    ) >= 0
                    {
                        while ffi::sd_bus_message_enter_container(
                            ureply,
                            b'r' as c_char,
                            c"ssssssouso".as_ptr(),
                        ) > 0
                        {
                            let mut p_name: *const c_char = ptr::null();
                            let mut p_desc: *const c_char = ptr::null();
                            let mut p_load: *const c_char = ptr::null();
                            let mut p_active: *const c_char = ptr::null();
                            let mut p_sub: *const c_char = ptr::null();
                            let mut p_follow: *const c_char = ptr::null();
                            let mut p_obj: *const c_char = ptr::null();
                            let mut job_id: u32 = 0;
                            let mut p_jtype: *const c_char = ptr::null();
                            let mut p_jpath: *const c_char = ptr::null();

                            let ok = ffi::sd_bus_message_read_basic(
                                ureply,
                                b's' as c_char,
                                &mut p_name as *mut _ as *mut c_void,
                            ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b's' as c_char,
                                    &mut p_desc as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b's' as c_char,
                                    &mut p_load as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b's' as c_char,
                                    &mut p_active as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b's' as c_char,
                                    &mut p_sub as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b's' as c_char,
                                    &mut p_follow as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b'o' as c_char,
                                    &mut p_obj as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b'u' as c_char,
                                    &mut job_id as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b's' as c_char,
                                    &mut p_jtype as *mut _ as *mut c_void,
                                ) >= 0
                                && ffi::sd_bus_message_read_basic(
                                    ureply,
                                    b'o' as c_char,
                                    &mut p_jpath as *mut _ as *mut c_void,
                                ) >= 0;

                            let _ = ffi::sd_bus_message_exit_container(ureply);
                            if !ok || p_name.is_null() || p_obj.is_null() {
                                continue;
                            }
                            let uname = CStr::from_ptr(p_name).to_string_lossy().into_owned();
                            if !is_ignored_shutdown_unit(&uname) {
                                let upath = CStr::from_ptr(p_obj).to_string_lossy().into_owned();
                                candidates.insert(uname, (upath, true));
                            }
                        }
                        let _ = ffi::sd_bus_message_exit_container(ureply);
                    }
                }
            }
        }

        self.first_seen_usec
            .retain(|k, _| candidates.contains_key(k));

        let mut out = Vec::with_capacity(candidates.len());
        let min_allowed_start = self.created_usec.saturating_sub(1_800_000);

        for (uname, (upath, is_deactivating)) in candidates {
            let c_path = CString::new(upath.as_str()).ok();
            let start_usec = if let Some(&seen) = self.first_seen_usec.get(&uname) {
                seen
            } else {
                let mut init_ts = now_usec;
                if is_deactivating {
                    if let Some(cp) = &c_path {
                        if let Some(ts) =
                            self.get_prop_u64(cp, UNIT_IFACE, c"StateChangeTimestampMonotonic")
                        {
                            if ts > 0 && ts <= now_usec {
                                init_ts = ts.max(min_allowed_start);
                            }
                        }
                    }
                }
                self.first_seen_usec.insert(uname.clone(), init_ts);
                init_ts
            };

            let where_mount = if uname.ends_with(".mount") {
                c_path
                    .as_ref()
                    .and_then(|cp| self.get_prop_string(cp, MNT_IFACE, c"Where"))
            } else {
                None
            };

            let elapsed_sec = now_usec.saturating_sub(start_usec) as f64 / 1_000_000.0;
            out.push(StoppingUnitInfo {
                name: uname,
                elapsed_sec,
                where_mount,
            });
        }

        out.sort_by(|a, b| {
            b.elapsed_sec
                .total_cmp(&a.elapsed_sec)
                .then_with(|| a.name.cmp(&b.name))
        });
        Some(out)
    }

    pub fn kill_unit(&mut self, unit: &StoppingUnitInfo) {
        if !self.bus.is_null() {
            if let Ok(c_name) = CString::new(unit.name.as_str()) {
                unsafe {
                    let mut call: *mut ffi::sd_bus_message = ptr::null_mut();
                    if ffi::sd_bus_message_new_method_call(
                        self.bus,
                        &mut call,
                        SYSTEMD_DEST.as_ptr(),
                        SYSTEMD_PATH.as_ptr(),
                        MGR_IFACE.as_ptr(),
                        c"KillUnit".as_ptr(),
                    ) >= 0
                        && !call.is_null()
                    {
                        let _call_guard = BusMsg(call);
                        let c_whom = c"all";
                        let sig: i32 = 9;
                        let _ = ffi::sd_bus_message_append_basic(
                            call,
                            b's' as c_char,
                            c_name.as_ptr() as *const c_void,
                        );
                        let _ = ffi::sd_bus_message_append_basic(
                            call,
                            b's' as c_char,
                            c_whom.as_ptr() as *const c_void,
                        );
                        let _ = ffi::sd_bus_message_append_basic(
                            call,
                            b'i' as c_char,
                            &sig as *const i32 as *const c_void,
                        );
                        let mut err = BusError::new();
                        let mut reply: *mut ffi::sd_bus_message = ptr::null_mut();
                        let _ = ffi::sd_bus_call(self.bus, call, 400_000, &mut err.0, &mut reply);
                        let _reply_guard = BusMsg(reply);
                    }
                }
            }
        }

        if unit.name.ends_with(".mount") {
            abort_fuse_and_detach_mount(&unit.name, unit.where_mount.as_deref());
        }
    }
}

#!/usr/bin/env python3
"""
greetd_ipc.py — Session handoff, in-place PAM TTY login (with full POSIX job-control
foreground handoff), logind Lock listener, and systemd D-Bus boot observer for kmscon-stage.
"""

from __future__ import annotations

import asyncio
import configparser
import ctypes
import ctypes.util
import dataclasses
import json
import os
import pwd
import signal
import socket
import struct
import time
from pathlib import Path
from typing import Any, Callable, Iterable

# ============================================================================
# 1. Desktop Entry Resolution & Session Targets
# ============================================================================


@dataclasses.dataclass(frozen=True)
class SessionTarget:
    """A selectable target in kmscon-stage (`plasma`, `hyprland`, `nushell`)."""

    key: str
    label: str
    kind: str  # "wayland" | "tty-shell"
    cmd: list[str]
    env: list[str]
    desktop_entry: str | None = None


def _unescape_desktop_string(val: str) -> str:
    if "\\" not in val:
        return val
    out: list[str] = []
    escaped = False
    escape_map = {"s": " ", "n": "\n", "t": "\t", "r": "\r", "\\": "\\"}
    for ch in val:
        if escaped:
            out.append(escape_map.get(ch, ch))
            escaped = False
        elif ch == "\\":
            escaped = True
        else:
            out.append(ch)
    return "".join(out)


def tokenize_desktop_exec(exec_value: str) -> list[str]:
    expanded = _unescape_desktop_string(exec_value).strip()
    tokens: list[str] = []
    cur: list[str] = []
    in_quotes = False
    in_space = True
    escaped = False

    for ch in expanded:
        if in_quotes:
            if escaped:
                cur.append(ch)
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_quotes = False
            else:
                cur.append(ch)
            continue

        if ch.isspace():
            if not in_space:
                tokens.append("".join(cur))
                cur = []
                in_space = True
            continue

        in_space = False
        if ch == '"':
            in_quotes = True
        else:
            cur.append(ch)

    if cur or not in_space:
        tokens.append("".join(cur))

    cleaned: list[str] = []
    for tok in tokens:
        if tok.startswith("%") and len(tok) == 2 and tok[1] in "fFuUdDnNickvm":
            continue
        cleaned.append(tok.replace("%%", "%"))
    return cleaned


def load_wayland_desktop_session(
    desktop_file: str | Path,
    *,
    key: str | None = None,
    label: str | None = None,
) -> SessionTarget:
    path = Path(desktop_file)
    session_name = path.stem

    cp = configparser.ConfigParser(interpolation=None)
    cp.optionxform = str
    cp.read(path, encoding="utf-8")
    if "Desktop Entry" not in cp:
        raise ValueError(f"Missing [Desktop Entry] in {path}")

    sec = cp["Desktop Entry"]
    raw_exec = sec.get("Exec", "").strip()
    if not raw_exec:
        raise ValueError(f"Missing Exec= in {path}")

    cmd = tokenize_desktop_exec(raw_exec)
    raw_desktop_names = sec.get("DesktopNames", "").strip(";")
    desktop_names = ":".join(p for p in raw_desktop_names.split(";") if p)

    xdg_session_desktop = (
        "KDE" if session_name == "plasma" and desktop_names == "KDE" else session_name
    )
    env = [
        "XDG_SESSION_TYPE=wayland",
        f"XDG_SESSION_DESKTOP={xdg_session_desktop}",
        f"DESKTOP_SESSION={session_name}",
    ]
    if desktop_names:
        env.append(f"XDG_CURRENT_DESKTOP={desktop_names}")

    return SessionTarget(
        key=key or session_name,
        label=label or key or session_name,
        kind="wayland",
        cmd=cmd,
        env=env,
        desktop_entry=str(path),
    )


def make_nushell_target(shell_path: str = "/run/current-system/sw/bin/nu") -> SessionTarget:
    return SessionTarget(
        key="nushell",
        label="nushell",
        kind="tty-shell",
        cmd=[shell_path, "-l"],
        env=["XDG_SESSION_TYPE=tty"],
    )


# ============================================================================
# 2. greetd IPC Protocol Client (`GREETD_SOCK`)
# ============================================================================


class GreetdError(RuntimeError):
    def __init__(self, error_type: str, description: str) -> None:
        super().__init__(f"{error_type}: {description}")
        self.error_type = error_type
        self.description = description


class GreetdAuthError(GreetdError):
    """Raised on `error_type == 'auth_error'` (wrong password / locked account)."""


class GreetdClient:
    def __init__(self, sock_path: str | None = None, timeout: float = 15.0) -> None:
        self.sock_path = sock_path or os.environ.get("GREETD_SOCK", "")
        if not self.sock_path:
            raise ValueError("GREETD_SOCK is not set")
        self.timeout = timeout
        self._sock: socket.socket | None = None

    def connect(self) -> None:
        if self._sock is not None:
            return
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(self.timeout)
        s.connect(self.sock_path)
        self._sock = s

    def close(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            finally:
                self._sock = None

    def __enter__(self) -> GreetdClient:
        self.connect()
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def _recv_exact(self, n: int) -> bytes:
        assert self._sock is not None
        chunks: list[bytes] = []
        remaining = n
        while remaining > 0:
            chunk = self._sock.recv(remaining)
            if not chunk:
                raise EOFError("Unexpected EOF from greetd socket")
            chunks.append(chunk)
            remaining -= len(chunk)
        return b"".join(chunks)

    def request(self, payload: dict[str, Any]) -> dict[str, Any]:
        self.connect()
        assert self._sock is not None
        raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        header = struct.pack("=I", len(raw))
        self._sock.sendall(header + raw)

        (resp_len,) = struct.unpack("=I", self._recv_exact(4))
        resp_raw = self._recv_exact(resp_len)
        resp: dict[str, Any] = json.loads(resp_raw.decode("utf-8"))

        if resp.get("type") == "error":
            err_type = resp.get("error_type", "error")
            desc = resp.get("description", "unknown greetd error")
            if err_type == "auth_error":
                raise GreetdAuthError(err_type, desc)
            raise GreetdError(err_type, desc)
        return resp

    def create_session(self, username: str) -> dict[str, Any]:
        return self.request({"type": "create_session", "username": username})

    def post_auth_message_response(self, response: str | None = None) -> dict[str, Any]:
        payload: dict[str, Any] = {"type": "post_auth_message_response"}
        if response is not None:
            payload["response"] = response
        return self.request(payload)

    def start_session(self, cmd: list[str], env: list[str] | None = None) -> dict[str, Any]:
        return self.request({"type": "start_session", "cmd": cmd, "env": env or []})

    def cancel_session(self) -> dict[str, Any]:
        return self.request({"type": "cancel_session"})

    def authenticate_and_schedule(
        self,
        username: str,
        password: str,
        target: SessionTarget,
        *,
        on_info: Callable[[str, str], None] | None = None,
    ) -> None:
        password_used = False
        try:
            resp = self.create_session(username)
            while resp.get("type") == "auth_message":
                msg_type = resp.get("auth_message_type", "")
                msg_text = resp.get("auth_message", "")
                if msg_type == "secret":
                    if password_used:
                        raise GreetdAuthError("auth_error", "PAM requested secret twice")
                    password_used = True
                    resp = self.post_auth_message_response(password)
                elif msg_type in ("info", "error"):
                    if on_info is not None:
                        on_info(msg_type, msg_text)
                    resp = self.post_auth_message_response(None)
                elif msg_type == "visible":
                    raise GreetdAuthError("auth_error", f"Unsupported visible prompt: {msg_text}")
                else:
                    raise GreetdError("error", f"Unknown auth_message_type: {msg_type}")

            if resp.get("type") != "success":
                raise GreetdError("error", f"Unexpected greetd state: {resp!r}")

            start_resp = self.start_session(target.cmd, target.env)
            if start_resp.get("type") != "success":
                raise GreetdError("error", f"start_session failed: {start_resp!r}")
        except Exception:
            try:
                self.cancel_session()
            except Exception:
                pass
            raise


def handoff_exit_outer_kmscon(*, oneshot_kmscon: bool = False) -> None:
    if not oneshot_kmscon:
        ppid = os.getppid()
        if ppid > 1:
            os.kill(ppid, signal.SIGTERM)
    os._exit(0)


# ============================================================================
# 3. Zero-Flicker In-Place PAM Login (`nushell` inside current `kmscon`)
# ============================================================================

PAM_SUCCESS = 0
PAM_PROMPT_ECHO_OFF = 1
PAM_PROMPT_ECHO_ON = 2
PAM_ERROR_MSG = 3
PAM_TEXT_INFO = 4
PAM_ESTABLISH_CRED = 0x0002
PAM_DELETE_CRED = 0x0004
PAM_TTY = 3


class _PamMessage(ctypes.Structure):
    _fields_ = [
        ("msg_style", ctypes.c_int),
        ("msg", ctypes.c_char_p),
    ]


class _PamResponse(ctypes.Structure):
    _fields_ = [
        ("resp", ctypes.c_char_p),
        ("resp_retcode", ctypes.c_int),
    ]


_PAM_CONV_FUNC = ctypes.CFUNCTYPE(
    ctypes.c_int,
    ctypes.c_int,
    ctypes.POINTER(ctypes.POINTER(_PamMessage)),
    ctypes.POINTER(ctypes.POINTER(_PamResponse)),
    ctypes.c_void_p,
)


class _PamConv(ctypes.Structure):
    _fields_ = [
        ("conv", _PAM_CONV_FUNC),
        ("appdata_ptr", ctypes.c_void_p),
    ]


class PamAuthError(RuntimeError):
    def __init__(self, code: int, message: str) -> None:
        super().__init__(f"PAM error ({code}): {message}")
        self.code = code


class InPlacePamSession:
    """Authenticate and run an interactive login shell inside the existing `kmscon` PTY,
    with full POSIX job-control (`setpgid` + `tcsetpgrp` + `SIGTTOU`/`SIGTTIN` handling).
    """

    def __init__(
        self,
        *,
        pam_service: str = "login",
        libpam_path: str | None = None,
        libc_path: str | None = None,
    ) -> None:
        self.pam_service = pam_service
        pam_so = libpam_path or ctypes.util.find_library("pam") or "libpam.so.0"
        libc_so = libc_path or ctypes.util.find_library("c") or "libc.so.6"
        self._pam = ctypes.CDLL(pam_so)
        self._libc = ctypes.CDLL(libc_so)
        self._bind_signatures()

    def _bind_signatures(self) -> None:
        p = self._pam
        p.pam_start.argtypes = [
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.POINTER(_PamConv),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        p.pam_start.restype = ctypes.c_int
        p.pam_end.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_end.restype = ctypes.c_int
        p.pam_strerror.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_strerror.restype = ctypes.c_char_p
        p.pam_set_item.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p]
        p.pam_set_item.restype = ctypes.c_int
        p.pam_authenticate.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_authenticate.restype = ctypes.c_int
        p.pam_acct_mgmt.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_acct_mgmt.restype = ctypes.c_int
        p.pam_setcred.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_setcred.restype = ctypes.c_int
        p.pam_open_session.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_open_session.restype = ctypes.c_int
        p.pam_close_session.argtypes = [ctypes.c_void_p, ctypes.c_int]
        p.pam_close_session.restype = ctypes.c_int
        p.pam_putenv.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
        p.pam_putenv.restype = ctypes.c_int
        p.pam_getenvlist.argtypes = [ctypes.c_void_p]
        p.pam_getenvlist.restype = ctypes.POINTER(ctypes.c_char_p)

        c = self._libc
        c.calloc.argtypes = [ctypes.c_size_t, ctypes.c_size_t]
        c.calloc.restype = ctypes.c_void_p
        c.strdup.argtypes = [ctypes.c_char_p]
        c.strdup.restype = ctypes.c_void_p
        c.free.argtypes = [ctypes.c_void_p]
        c.free.restype = None
        c.initgroups.argtypes = [ctypes.c_char_p, ctypes.c_uint]
        c.initgroups.restype = ctypes.c_int

    def _check(self, pamh: ctypes.c_void_p, rc: int) -> None:
        if rc != PAM_SUCCESS:
            err_b = self._pam.pam_strerror(pamh, rc)
            msg = err_b.decode("utf-8", "replace") if err_b else f"code {rc}"
            raise PamAuthError(rc, msg)

    def run_shell_session(
        self,
        username: str,
        password: str,
        *,
        vt_num: int | None = None,
        seat: str | None = None,
        shell_override: str | None = None,
        before_exec: Callable[[], None] | None = None,
    ) -> int:
        pw_entry = pwd.getpwnam(username)
        pw_bytes = password.encode("utf-8")

        @_PAM_CONV_FUNC
        def _conv_cb(
            num_msg: int,
            msg_arr: Any,
            resp_out: Any,
            _appdata: ctypes.c_void_p,
        ) -> int:
            if num_msg <= 0:
                return PAM_SUCCESS
            arr_ptr = self._libc.calloc(num_msg, ctypes.sizeof(_PamResponse))
            if not arr_ptr:
                return 19  # PAM_BUF_ERR
            responses = ctypes.cast(arr_ptr, ctypes.POINTER(_PamResponse))
            for i in range(num_msg):
                m = msg_arr[i].contents
                if m.msg_style == PAM_PROMPT_ECHO_OFF:
                    dup = self._libc.strdup(pw_bytes)
                    responses[i].resp = ctypes.cast(dup, ctypes.c_char_p)
                    responses[i].resp_retcode = 0
                else:
                    responses[i].resp = None
                    responses[i].resp_retcode = 0
            resp_out[0] = responses
            return PAM_SUCCESS

        conv = _PamConv(_conv_cb, None)
        pamh = ctypes.c_void_p()
        rc = self._pam.pam_start(
            self.pam_service.encode("utf-8"),
            username.encode("utf-8"),
            ctypes.byref(conv),
            ctypes.byref(pamh),
        )
        self._check(pamh, rc)

        session_opened = False
        cred_established = False
        try:
            try:
                tty_dev = os.ttyname(0).removeprefix("/dev/")
            except OSError:
                tty_dev = f"tty{vt_num or 1}"
            c_tty = ctypes.create_string_buffer(tty_dev.encode("utf-8"))
            self._check(
                pamh,
                self._pam.pam_set_item(pamh, PAM_TTY, ctypes.cast(c_tty, ctypes.c_void_p)),
            )

            self._check(pamh, self._pam.pam_authenticate(pamh, 0))
            self._check(pamh, self._pam.pam_acct_mgmt(pamh, 0))
            self._check(pamh, self._pam.pam_setcred(pamh, PAM_ESTABLISH_CRED))
            cred_established = True

            eff_seat = seat or os.environ.get("XDG_SEAT", "seat0")
            eff_vt = str(vt_num) if vt_num is not None else os.environ.get("XDG_VTNR", "1")
            eff_shell = shell_override or pw_entry.pw_shell or "/run/current-system/sw/bin/nu"
            eff_term = os.environ.get("TERM", "xterm-256color")

            prepared_env = [
                f"XDG_SEAT={eff_seat}",
                f"XDG_VTNR={eff_vt}",
                "XDG_SESSION_TYPE=tty",
                "XDG_SESSION_CLASS=user",
                f"USER={pw_entry.pw_name}",
                f"LOGNAME={pw_entry.pw_name}",
                f"HOME={pw_entry.pw_dir}",
                f"SHELL={eff_shell}",
                f"TERM={eff_term}",
                "COLORTERM=truecolor",
                "TERM_SESSION_TYPE=kms",
            ]
            for kv in prepared_env:
                self._check(pamh, self._pam.pam_putenv(pamh, kv.encode("utf-8")))

            self._check(pamh, self._pam.pam_open_session(pamh, 0))
            session_opened = True

            raw_env_list = self._pam.pam_getenvlist(pamh)
            child_env: dict[str, str] = {}
            if raw_env_list:
                idx = 0
                while raw_env_list[idx] is not None:
                    entry = raw_env_list[idx].decode("utf-8", "surrogateescape")
                    self._libc.free(ctypes.cast(raw_env_list[idx], ctypes.c_void_p))
                    if "=" in entry:
                        k, v = entry.split("=", 1)
                        child_env[k] = v
                    idx += 1
                self._libc.free(ctypes.cast(raw_env_list, ctypes.c_void_p))

            child_env.pop("XDG_SESSION_CLASS", None)
            child_env.pop("GREETD_SOCK", None)

            if before_exec is not None:
                before_exec()

            # Ignore job-control & interactive signals in parent BEFORE fork so
            # `tcsetpgrp` handoff and child exit recovery never suspend with SIGTTOU!
            has_ctty = os.isatty(0)
            parent_pgrp = os.getpgrp()
            old_int = signal.signal(signal.SIGINT, signal.SIG_IGN)
            old_quit = signal.signal(signal.SIGQUIT, signal.SIG_IGN)
            old_tstp = signal.signal(signal.SIGTSTP, signal.SIG_IGN)
            old_ttou = signal.signal(signal.SIGTTOU, signal.SIG_IGN)
            old_ttin = signal.signal(signal.SIGTTIN, signal.SIG_IGN)

            try:
                pid = os.fork()
                if pid == 0:
                    try:
                        # Put shell in its own process group and make it PTY foreground group
                        os.setpgid(0, 0)
                        if has_ctty:
                            try:
                                os.tcsetpgrp(0, os.getpid())
                            except OSError:
                                pass

                        signal.pthread_sigmask(signal.SIG_SETMASK, set())
                        for sig in (
                            signal.SIGINT,
                            signal.SIGQUIT,
                            signal.SIGTERM,
                            signal.SIGHUP,
                            signal.SIGTSTP,
                            signal.SIGTTOU,
                            signal.SIGTTIN,
                        ):
                            signal.signal(sig, signal.SIG_DFL)

                        if self._libc.initgroups(pw_entry.pw_name.encode("utf-8"), pw_entry.pw_gid) != 0:
                            os._exit(126)
                        os.setgid(pw_entry.pw_gid)
                        os.setuid(pw_entry.pw_uid)
                        os.chdir(pw_entry.pw_dir)

                        login_argv0 = "-" + os.path.basename(eff_shell)
                        os.execve(eff_shell, [login_argv0], child_env)
                    except Exception as exc:
                        os.write(2, f"kmscon-stage: failed to exec {eff_shell}: {exc}\r\n".encode())
                        os._exit(127)

                # Also set child pgid + foreground from parent side to eliminate fork race
                try:
                    os.setpgid(pid, pid)
                except OSError:
                    pass
                if has_ctty:
                    try:
                        os.tcsetpgrp(0, pid)
                    except OSError:
                        pass

                def _forward_term(signum: int, _frame: Any) -> None:
                    try:
                        os.killpg(pid, signum)
                    except OSError:
                        pass

                old_hup = signal.signal(signal.SIGHUP, _forward_term)
                old_term = signal.signal(signal.SIGTERM, _forward_term)
                try:
                    while True:
                        try:
                            _, status = os.waitpid(pid, 0)
                            return os.waitstatus_to_exitcode(status)
                        except InterruptedError:
                            continue
                finally:
                    signal.signal(signal.SIGHUP, old_hup)
                    signal.signal(signal.SIGTERM, old_term)
                    # Reclaim foreground PTY control for kmscon-stage before restoring SIGTTOU!
                    if has_ctty:
                        try:
                            os.tcsetpgrp(0, parent_pgrp)
                        except OSError:
                            pass
            finally:
                signal.signal(signal.SIGINT, old_int)
                signal.signal(signal.SIGQUIT, old_quit)
                signal.signal(signal.SIGTSTP, old_tstp)
                signal.signal(signal.SIGTTOU, old_ttou)
                signal.signal(signal.SIGTTIN, old_ttin)
        finally:
            rc_end = PAM_SUCCESS
            if session_opened:
                rc_end = self._pam.pam_close_session(pamh, 0)
            if cred_established:
                self._pam.pam_setcred(pamh, PAM_DELETE_CRED)
            self._pam.pam_end(pamh, rc_end)


# ============================================================================
# 4. Unprivileged Zero-Polling systemd1 & login1 D-Bus Observer
# ============================================================================


@dataclasses.dataclass
class TrackedUnit:
    name: str
    description: str
    active_state: str
    sub_state: str
    object_path: str
    started_monotonic_usec: int = 0
    changed_monotonic_usec: int = 0
    result: str = ""
    exit_status: int | None = None
    wanted_by: list[str] = dataclasses.field(default_factory=list)

    def elapsed_activating_sec(self, now_monotonic_sec: float | None = None) -> float:
        if self.active_state != "activating" or self.started_monotonic_usec <= 0:
            return 0.0
        now = time.monotonic() if now_monotonic_sec is None else now_monotonic_sec
        return max(0.0, now - (self.started_monotonic_usec / 1_000_000.0))

    def duration_sec(self) -> float:
        if self.started_monotonic_usec > 0 and self.changed_monotonic_usec >= self.started_monotonic_usec:
            return (self.changed_monotonic_usec - self.started_monotonic_usec) / 1_000_000.0
        return 0.0


@dataclasses.dataclass
class BootStateSnapshot:
    system_state: str
    progress: float
    n_jobs: int
    boot_finished: bool
    userspace_monotonic_usec: int
    finish_monotonic_usec: int
    activating: dict[str, TrackedUnit]
    failed: dict[str, TrackedUnit]


class SystemdBootObserver:
    """Zero-polling observer for `org.freedesktop.systemd1` boot progress/exceptions
    plus `org.freedesktop.login1` `Lock`/`Unlock`/`PrepareForSleep` signals!
    """

    DBUS_NAME = "org.freedesktop.systemd1"
    DBUS_PATH = "/org/freedesktop/systemd1"
    MGR_IFACE = "org.freedesktop.systemd1.Manager"
    UNIT_IFACE = "org.freedesktop.systemd1.Unit"
    SVC_IFACE = "org.freedesktop.systemd1.Service"
    MNT_IFACE = "org.freedesktop.systemd1.Mount"
    PROPS_IFACE = "org.freedesktop.DBus.Properties"

    LOGIN1_NAME = "org.freedesktop.login1"
    LOGIN1_SESS_IFACE = "org.freedesktop.login1.Session"
    LOGIN1_MGR_IFACE = "org.freedesktop.login1.Manager"

    def __init__(
        self,
        *,
        on_change: Callable[[BootStateSnapshot], None] | None = None,
        on_lock_event: Callable[[bool], None] | None = None,
        ignore_units: Iterable[str] = (),
    ) -> None:
        self.on_change = on_change
        self.on_lock_event = on_lock_event
        self.ignore_units = set(ignore_units)
        self._bus: Any = None
        self._state: BootStateSnapshot | None = None
        self._path_to_unit: dict[str, str] = {}

    @staticmethod
    def _unwrap(val: Any) -> Any:
        if hasattr(val, "value"):
            return SystemdBootObserver._unwrap(val.value)
        if isinstance(val, list):
            return [SystemdBootObserver._unwrap(x) for x in val]
        if isinstance(val, dict):
            return {k: SystemdBootObserver._unwrap(v) for k, v in val.items()}
        return val

    async def connect(self) -> BootStateSnapshot:
        from dbus_fast import BusType, Message, MessageType  # type: ignore[import-not-found]
        from dbus_fast.aio import MessageBus  # type: ignore[import-not-found]

        self._Message = Message
        self._MessageType = MessageType
        self._bus = await MessageBus(bus_type=BusType.SYSTEM).connect()

        await self._call(self.DBUS_PATH, self.MGR_IFACE, "Subscribe", "", [])

        match_rules = [
            f"type='signal',sender='{self.DBUS_NAME}',interface='{self.MGR_IFACE}',member='JobNew'",
            f"type='signal',sender='{self.DBUS_NAME}',interface='{self.MGR_IFACE}',member='JobRemoved'",
            f"type='signal',sender='{self.DBUS_NAME}',interface='{self.MGR_IFACE}',member='StartupFinished'",
            f"type='signal',sender='{self.DBUS_NAME}',interface='{self.PROPS_IFACE}',member='PropertiesChanged'",
            f"type='signal',interface='{self.LOGIN1_SESS_IFACE}',member='Lock'",
            f"type='signal',interface='{self.LOGIN1_SESS_IFACE}',member='Unlock'",
            f"type='signal',interface='{self.LOGIN1_MGR_IFACE}',member='PrepareForSleep'",
        ]
        for rule in match_rules:
            await self._bus.call(
                Message(
                    destination="org.freedesktop.DBus",
                    path="/org/freedesktop/DBus",
                    interface="org.freedesktop.DBus",
                    member="AddMatch",
                    signature="s",
                    body=[rule],
                )
            )

        self._bus.add_message_handler(self._on_dbus_message)
        return await self.refresh()

    async def close(self) -> None:
        if self._bus is not None:
            self._bus.disconnect()
            self._bus = None

    async def _call(
        self, path: str, iface: str, member: str, signature: str = "", body: list[Any] | None = None
    ) -> list[Any]:
        reply = await self._bus.call(
            self._Message(
                destination=self.DBUS_NAME,
                path=path,
                interface=iface,
                member=member,
                signature=signature,
                body=body or [],
            )
        )
        if reply.message_type == self._MessageType.ERROR:
            raise RuntimeError(f"D-Bus {iface}.{member} error: {reply.body}")
        return [self._unwrap(x) for x in reply.body]

    async def _get_prop(self, path: str, iface: str, prop: str) -> Any:
        res = await self._call(path, self.PROPS_IFACE, "Get", "ss", [iface, prop])
        return res[0] if res else None

    async def _enrich_unit(self, u: TrackedUnit) -> TrackedUnit:
        try:
            u.started_monotonic_usec = int(
                await self._get_prop(u.object_path, self.UNIT_IFACE, "InactiveExitTimestampMonotonic") or 0
            )
            u.changed_monotonic_usec = int(
                await self._get_prop(u.object_path, self.UNIT_IFACE, "StateChangeTimestampMonotonic") or 0
            )
            wb = await self._get_prop(u.object_path, self.UNIT_IFACE, "WantedBy") or []
            u.wanted_by = [str(x) for x in wb]
        except Exception:
            pass

        if u.active_state == "failed":
            if u.name.endswith(".service"):
                try:
                    u.result = str(await self._get_prop(u.object_path, self.SVC_IFACE, "Result") or "")
                    status = int(await self._get_prop(u.object_path, self.SVC_IFACE, "ExecMainStatus") or 0)
                    u.exit_status = status if status != 0 else (1 if u.result != "success" else 0)
                except Exception:
                    u.exit_status = 1
            elif u.name.endswith(".mount"):
                try:
                    u.result = str(await self._get_prop(u.object_path, self.MNT_IFACE, "Result") or "")
                    exec_mnt = await self._get_prop(u.object_path, self.MNT_IFACE, "ExecMount") or []
                    if exec_mnt:
                        status = int(exec_mnt[-1][-1])
                        u.exit_status = status if status != 0 else 1
                    else:
                        u.exit_status = 1
                except Exception:
                    u.exit_status = 1
            else:
                u.exit_status = 1
        return u

    async def refresh(self) -> BootStateSnapshot:
        mgr_props_raw = (
            await self._call(self.DBUS_PATH, self.PROPS_IFACE, "GetAll", "s", [self.MGR_IFACE])
        )[0]
        system_state = str(mgr_props_raw.get("SystemState", "starting"))
        progress = float(mgr_props_raw.get("Progress", 0.0))
        n_jobs = int(mgr_props_raw.get("NJobs", 0))
        finish_usec = int(mgr_props_raw.get("FinishTimestampMonotonic", 0))
        userspace_usec = int(mgr_props_raw.get("UserspaceTimestampMonotonic", 0))

        units_raw = (
            await self._call(
                self.DBUS_PATH,
                self.MGR_IFACE,
                "ListUnitsByPatterns",
                "asas",
                [["activating", "failed"], []],
            )
        )[0]

        activating: dict[str, TrackedUnit] = {}
        failed: dict[str, TrackedUnit] = {}
        self._path_to_unit.clear()

        for row in units_raw:
            name, desc, _load, active, sub, _following, obj_path, _job_id, _job_type, _job_path = row
            if (
                name in self.ignore_units
                or name.startswith("greetd")
                or name.startswith("kmsconvt@")
                or name.startswith("bgrt-dissolve")
            ):
                continue
            tu = TrackedUnit(
                name=name,
                description=desc,
                active_state=active,
                sub_state=sub,
                object_path=obj_path,
            )
            await self._enrich_unit(tu)
            self._path_to_unit[obj_path] = name
            if active == "activating":
                activating[name] = tu
            elif active == "failed":
                failed[name] = tu

        snap = BootStateSnapshot(
            system_state=system_state,
            progress=progress,
            n_jobs=n_jobs,
            boot_finished=(finish_usec > 0 or system_state in ("running", "degraded")),
            userspace_monotonic_usec=userspace_usec,
            finish_monotonic_usec=finish_usec,
            activating=activating,
            failed=failed,
        )
        self._state = snap
        if self.on_change is not None:
            self.on_change(snap)
        return snap

    def _on_dbus_message(self, msg: Any) -> None:
        if msg.message_type != self._MessageType.SIGNAL:
            return
        if msg.interface == self.LOGIN1_SESS_IFACE:
            if msg.member == "Lock" and self.on_lock_event is not None:
                self.on_lock_event(True)
            elif msg.member == "Unlock" and self.on_lock_event is not None:
                self.on_lock_event(False)
            return
        if msg.interface == self.LOGIN1_MGR_IFACE and msg.member == "PrepareForSleep":
            if msg.body and bool(self._unwrap(msg.body[0])) and self.on_lock_event is not None:
                self.on_lock_event(True)
            return
        if msg.member in ("JobNew", "JobRemoved", "StartupFinished"):
            asyncio.get_running_loop().create_task(self._safe_refresh())
        elif msg.member == "PropertiesChanged" and (
            msg.path == self.DBUS_PATH or msg.path in self._path_to_unit
        ):
            asyncio.get_running_loop().create_task(self._safe_refresh())

    async def _safe_refresh(self) -> None:
        try:
            await self.refresh()
        except Exception:
            pass

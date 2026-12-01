#!/usr/bin/env python3
"""
stage.py — Unified kmscon boot & login stage across tty1..tty6.

Features:
- Differential double-buffered Truecolor + Braille cell renderer (`TIOCGWINSZ` / `SIGWINCH`).
- Automatic OLED zero-glow `#000000` starlight mode when running on battery power.
- Sway-style top bar (`1..6` clickable VT pills via `VT_ACTIVATE` + boot timer + hostname).
- Live systemd D-Bus boot river (`rows H-12..H-3`), 68 lingering right-sky stardust embers,
  connected upper-right exception tree (`│`, `├─`, `╰─`), and 15% coral/amber rim-light
  reflection on right-edge hair wisps (`c >= 76`).
- Full 12-pose reactive choreography (`closed`, `exhale_close`, `flinch`, `half`, `sleepy`,
  `open`, `peek`, `smile`, `worry`, `glance_right`, `jito`, `wide_alert`, `root_peek`).
- Live non-freezing login prompt (`kyaru` default, `Backspace` into username, `root` easter
  egg, `Tab`/tap session target switcher, stardust handoff dissolve, in-place `nushell`).
- Full-width SGR touch `hotaru` on-screen keyboard (QWERTY/`#+=` + 3x4 numpad, drag-to-key,
  slide-out cancel, auto-hide on physical keypress).
"""

from __future__ import annotations

import argparse
import asyncio
import dataclasses
import fcntl
import json
import math
import os
import re
import signal
import socket
import struct
import subprocess
import sys
import termios
import time
import tty
from pathlib import Path
from typing import Any

from greetd_ipc import (
    BootStateSnapshot,
    GreetdAuthError,
    GreetdClient,
    GreetdError,
    InPlacePamSession,
    PamAuthError,
    SessionTarget,
    SystemdBootObserver,
    handoff_exit_outer_kmscon,
    load_wayland_desktop_session,
    make_nushell_target,
)

RGB = tuple[int, int, int]
VT_ACTIVATE = 0x5606


# ============================================================================
# Color & Math Helpers
# ============================================================================


def clamp(x: float, lo: float, hi: float) -> float:
    return lo if x < lo else (hi if x > hi else x)


def smoothstep(e0: float, e1: float, x: float) -> float:
    if e1 <= e0:
        return 1.0 if x >= e1 else 0.0
    u = clamp((x - e0) / (e1 - e0), 0.0, 1.0)
    return u * u * (3.0 - 2.0 * u)


def lerp(a: float, b: float, u: float) -> float:
    return a + (b - a) * u


def lerp_rgb(c1: RGB, c2: RGB, u: float) -> RGB:
    u = clamp(u, 0.0, 1.0)
    return (
        int(round(c1[0] + (c2[0] - c1[0]) * u)),
        int(round(c1[1] + (c2[1] - c1[1]) * u)),
        int(round(c1[2] + (c2[2] - c1[2]) * u)),
    )


def rgb_tuple(seq: Any, fallback: RGB = (23, 16, 24)) -> RGB:
    if isinstance(seq, (list, tuple)) and len(seq) >= 3:
        return (int(seq[0]), int(seq[1]), int(seq[2]))
    if isinstance(seq, str) and len(seq) == 7 and seq.startswith("#"):
        return (int(seq[1:3], 16), int(seq[3:5], 16), int(seq[5:7], 16))
    return fallback


def chord_color(room: dict[str, RGB], col_frac: float, shift: float = 0.0) -> RGB:
    tm = clamp(col_frac + shift, 0.0, 1.0)
    if tm < 0.48:
        return lerp_rgb(room["c_left"], room["c_mid"], tm / 0.48)
    return lerp_rgb(room["c_mid"], room["c_right"], (tm - 0.48) / 0.52)


# ============================================================================
# Power Supply / OLED Battery Pure-Black Detector
# ============================================================================


def is_on_battery_power(sysfs_root: Path = Path("/sys/class/power_supply")) -> bool:
    """Return True when the machine is running purely on battery (all Mains offline
    or a Battery explicitly reporting Discharging). Safe no-op (False) on desktops.
    """
    if not sysfs_root.is_dir():
        return False
    mains_online: list[int] = []
    discharging = False
    has_battery = False
    try:
        for entry in sysfs_root.iterdir():
            ptype_file = entry / "type"
            if not ptype_file.is_file():
                continue
            ptype = ptype_file.read_text(encoding="utf-8", errors="ignore").strip()
            if ptype in ("Mains", "USB"):
                online_file = entry / "online"
                if online_file.is_file():
                    raw = online_file.read_text(encoding="utf-8", errors="ignore").strip()
                    if raw in ("0", "1"):
                        mains_online.append(int(raw))
            elif ptype == "Battery":
                has_battery = True
                status_file = entry / "status"
                if status_file.is_file():
                    st = status_file.read_text(encoding="utf-8", errors="ignore").strip()
                    if st == "Discharging":
                        discharging = True
    except OSError:
        return False

    if not has_battery:
        return False
    if discharging:
        return True
    if mains_online and all(v == 0 for v in mains_online):
        return True
    return False


# ============================================================================
# Differential Double-Buffered Cell Canvas
# ============================================================================

Cell = tuple[str, RGB, RGB, bool]  # (char, fg, bg, bold)


class CellCanvas:
    """Differential Truecolor ANSI double-buffer that only emits changed spans."""

    def __init__(self, cols: int, rows: int, default_bg: RGB) -> None:
        self.cols = max(40, cols)
        self.rows = max(16, rows)
        self.default_bg = default_bg
        blank: Cell = (" ", (220, 220, 220), default_bg, False)
        self._cur: list[list[Cell]] = [[blank] * self.cols for _ in range(self.rows)]
        self._prev: list[list[Cell | None]] = [[None] * self.cols for _ in range(self.rows)]
        self._last_osc_bg: RGB | None = None

    def resize(self, cols: int, rows: int, default_bg: RGB) -> None:
        self.cols = max(40, cols)
        self.rows = max(16, rows)
        self.default_bg = default_bg
        blank: Cell = (" ", (220, 220, 220), default_bg, False)
        self._cur = [[blank] * self.cols for _ in range(self.rows)]
        self._prev = [[None] * self.cols for _ in range(self.rows)]
        self._last_osc_bg = None

    def invalidate(self) -> None:
        for r in range(self.rows):
            row_prev = self._prev[r]
            for c in range(self.cols):
                row_prev[c] = None
        self._last_osc_bg = None

    def clear(self, bg: RGB) -> None:
        self.default_bg = bg
        blank: Cell = (" ", bg, bg, False)
        for r in range(self.rows):
            self._cur[r] = [blank] * self.cols

    def put_char(
        self,
        col: int,
        row: int,
        ch: str,
        fg: RGB,
        bg: RGB | None = None,
        *,
        bold: bool = False,
    ) -> None:
        if 0 <= row < self.rows and 0 <= col < self.cols and ch:
            self._cur[row][col] = (ch[0], fg, bg if bg is not None else self.default_bg, bold)

    def put_text(
        self,
        col: int,
        row: int,
        text: str,
        fg: RGB,
        bg: RGB | None = None,
        *,
        bold: bool = False,
    ) -> None:
        if not (0 <= row < self.rows):
            return
        eff_bg = bg if bg is not None else self.default_bg
        row_arr = self._cur[row]
        for i, ch in enumerate(text):
            c = col + i
            if c < 0:
                continue
            if c >= self.cols:
                break
            row_arr[c] = (ch, fg, eff_bg, bold)

    def fill_rect(
        self,
        col: int,
        row: int,
        w: int,
        h: int,
        bg: RGB,
        fg: RGB | None = None,
        ch: str = " ",
    ) -> None:
        eff_fg = fg if fg is not None else bg
        c0 = max(0, col)
        c1 = min(self.cols, col + w)
        r0 = max(0, row)
        r1 = min(self.rows, row + h)
        if c0 >= c1 or r0 >= r1:
            return
        cell: Cell = (ch[0], eff_fg, bg, False)
        for r in range(r0, r1):
            row_arr = self._cur[r]
            for c in range(c0, c1):
                row_arr[c] = cell

    def put_braille(
        self,
        col: int,
        row: int,
        bits: int,
        color: RGB,
        alpha: float = 1.0,
        bg: RGB | None = None,
    ) -> None:
        if not bits or alpha <= 0.015:
            return
        if not (0 <= row < self.rows and 0 <= col < self.cols):
            return
        eff_bg = bg if bg is not None else self.default_bg
        fg = lerp_rgb(eff_bg, color, alpha) if alpha < 0.999 else color
        # Merge braille dots if another braille char was already placed on the same bg
        old_ch, old_fg, old_bg, _ = self._cur[row][col]
        code = ord(old_ch)
        if 0x2800 <= code <= 0x28FF and old_bg == eff_bg and code != 0x2800:
            bits |= code - 0x2800
            fg = lerp_rgb(old_fg, fg, 0.65)
        self._cur[row][col] = (chr(0x2800 + (bits & 0xFF)), fg, eff_bg, False)

    def render_diff(self) -> bytes:
        out: list[str] = []
        if self._last_osc_bg != self.default_bg:
            r0, g0, b0 = self.default_bg
            out.append(f"\x1b]11;#{r0:02x}{g0:02x}{b0:02x}\x07")
            self._last_osc_bg = self.default_bg

        cur_fg: RGB | None = None
        cur_bg: RGB | None = None
        cur_bold: bool | None = None

        for r in range(self.rows):
            row_cur = self._cur[r]
            row_prev = self._prev[r]
            c = 0
            while c < self.cols:
                if row_prev[c] == row_cur[c]:
                    c += 1
                    continue
                # Avoid writing the very bottom-right corner cell unless wraparound is off;
                # we disable DECAWM (`\x1b[?7l`), so all cells including `(cols-1, rows-1)` are safe!
                start_c = c
                out.append(f"\x1b[{r + 1};{start_c + 1}H")
                while c < self.cols and row_prev[c] != row_cur[c]:
                    ch, fg, bg, bold = row_cur[c]
                    row_prev[c] = row_cur[c]
                    sgr: list[str] = []
                    if bold != cur_bold:
                        sgr.append("1" if bold else "22")
                        cur_bold = bold
                    if fg != cur_fg:
                        sgr.append(f"38;2;{fg[0]};{fg[1]};{fg[2]}")
                        cur_fg = fg
                    if bg != cur_bg:
                        sgr.append(f"48;2;{bg[0]};{bg[1]};{bg[2]}")
                        cur_bg = bg
                    if sgr:
                        out.append(f"\x1b[{';'.join(sgr)}m")
                    out.append(ch)
                    c += 1

        if not out:
            return b""
        return "".join(out).encode("utf-8")


# ============================================================================
# Input Stream Parser (Keys + SGR Mouse `\x1b[<btn;x;yM/m`)
# ============================================================================


@dataclasses.dataclass
class KeyEvent:
    kind: str  # "char" | "enter" | "bksp" | "tab" | "esc" | "left" | "right"
    text: str = ""


@dataclasses.dataclass
class PointerEvent:
    action: str  # "press" | "drag" | "release"
    button: int
    col: int  # 0-based cell col
    row: int  # 0-based cell row


_SGR_RE = re.compile(r"^\x1b\[<(\d+);(\d+);(\d+)([Mm])")


def parse_ansi_input(buf: str) -> tuple[list[KeyEvent | PointerEvent], str]:
    """Parse raw UTF-8 terminal input into discrete KeyEvents and SGR PointerEvents.

    Returns `(events, leftover_incomplete_escape_suffix)`.
    """
    events: list[KeyEvent | PointerEvent] = []
    i = 0
    n = len(buf)

    while i < n:
        ch = buf[i]
        if ch == "\x1b":
            rem = buf[i:]
            if len(rem) == 1:
                return events, rem
            if rem.startswith("\x1b[<"):
                m = _SGR_RE.match(rem)
                if m:
                    raw_btn = int(m.group(1))
                    col = max(0, int(m.group(2)) - 1)
                    row = max(0, int(m.group(3)) - 1)
                    suffix = m.group(4)
                    is_motion = bool(raw_btn & 32)
                    base_btn = raw_btn & ~32
                    if base_btn in (64, 65):  # ignore wheel
                        i += m.end()
                        continue
                    if suffix == "m":
                        action = "release"
                    elif is_motion:
                        action = "drag"
                    else:
                        action = "press"
                    events.append(PointerEvent(action=action, button=base_btn, col=col, row=row))
                    i += m.end()
                    continue
                if len(rem) < 24 and not any(c in rem[3:] for c in ("M", "m")):
                    return events, rem
                i += 3
                continue

            if rem.startswith("\x1b["):
                if len(rem) == 2:
                    return events, rem
                code = rem[2]
                if code == "D":
                    events.append(KeyEvent("left"))
                    i += 3
                    continue
                if code == "C":
                    events.append(KeyEvent("right"))
                    i += 3
                    continue
                if code == "Z":  # Shift+Tab
                    events.append(KeyEvent("tab"))
                    i += 3
                    continue
                # Skip generic CSI sequence
                j = 2
                while j < len(rem) and not (0x40 <= ord(rem[j]) <= 0x7E):
                    j += 1
                if j >= len(rem):
                    return events, rem
                i += j + 1
                continue

            # Standalone Escape or Alt-chord
            events.append(KeyEvent("esc"))
            i += 1
            continue

        if ch in ("\r", "\n"):
            events.append(KeyEvent("enter"))
        elif ch in ("\x7f", "\x08"):
            events.append(KeyEvent("bksp"))
        elif ch == "\t":
            events.append(KeyEvent("tab"))
        elif ch == "\x15":  # Ctrl+U clears field
            events.append(KeyEvent("clear"))
        elif ord(ch) >= 32:
            events.append(KeyEvent("char", ch))
        i += 1

    return events, ""


# ============================================================================
# Lingering Sky Embers & Hotaru On-Screen Keyboard Layout
# ============================================================================


@dataclasses.dataclass(frozen=True)
class SkyEmber:
    nx: float  # 0..1 across right-sky band
    row: int
    bits: int
    phase: float
    col_frac: float
    vanish_start: float
    vanish_end: float


def build_sky_embers(count: int = 68) -> list[SkyEmber]:
    dot_choices = (0x02, 0x10, 0x04, 0x20, 0x12)
    embers: list[SkyEmber] = []
    for i in range(count):
        s1 = math.sin(i * 19.13 + 7.7) * 43758.54
        r1 = s1 - math.floor(s1)
        s2 = math.sin(i * 47.89 + 3.1) * 29183.17
        r2 = s2 - math.floor(s2)
        s3 = math.sin(i * 91.37 + 1.9) * 15823.91
        r3 = s3 - math.floor(s3)
        vanish_start = 2.6 + r3 * 4.8
        vanish_end = vanish_start + 1.8 + r1 * 1.6
        embers.append(
            SkyEmber(
                nx=r1,
                row=int(3 + r2 * 22),
                bits=dot_choices[i % len(dot_choices)],
                phase=r2 * math.pi * 2.0,
                col_frac=r1,
                vanish_start=vanish_start,
                vanish_end=vanish_end,
            )
        )
    return embers


@dataclasses.dataclass
class KeyButton:
    id: str
    label: str
    val: str
    col: int
    row: int
    w: int
    h: int
    kind: str  # "char" | "num" | "mod" | "func" | "space" | "enter" | "chevron"
    active: bool = False

    def contains(self, c: int, r: int) -> bool:
        return self.col <= c < self.col + self.w and self.row <= r < self.row + self.h


def layout_hotaru_keys(
    cols: int, rows: int, *, sym_mode: bool, shift_on: bool
) -> tuple[int, list[KeyButton]]:
    """Build full-width cell-grid `hotaru` keyboard across the bottom of the terminal."""
    kbd_h = 9 if rows < 34 else 11
    y0 = max(4, rows - kbd_h)
    pad_x = 2
    inner_w = max(36, cols - pad_x * 2)
    split_gap = 3
    left_w = max(24, int((inner_w - split_gap) * 0.72))
    right_w = max(12, inner_w - split_gap - left_w)

    row_h = 2
    row_ys = [y0 + 1 + i * row_h for i in range(4)]

    alpha_rows = [
        ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"],
        ["a", "s", "d", "f", "g", "h", "j", "k", "l"],
        ["SHIFT", "z", "x", "c", "v", "b", "n", "m", "BKSP"],
        ["SYM", "TAB", "SPACE", "-", "/"],
    ]
    sym_rows = [
        ["!", "@", "#", "$", "%", "^", "&", "*", "(", ")"],
        ["~", "`", "-", "_", "=", "+", "[", "]", "\\"],
        ["SHIFT", ";", ":", "'", '"', ",", ".", "?", "BKSP"],
        ["SYM", "TAB", "SPACE", "|", "/"],
    ]
    grid = sym_rows if sym_mode else alpha_rows
    keys: list[KeyButton] = []

    step10 = max(2, left_w // 10)
    kw10 = max(2, step10 - 1)

    # Row 0 (10 keys)
    for i, k in enumerate(grid[0]):
        lbl = k.upper() if (not sym_mode and shift_on) else k
        keys.append(KeyButton(f"L0_{i}", lbl, lbl, pad_x + i * step10, row_ys[0], kw10, row_h, "char"))

    # Row 1 (9 keys centered)
    indent1 = max(0, (left_w - (9 * step10 - 1)) // 2)
    for i, k in enumerate(grid[1]):
        lbl = k.upper() if (not sym_mode and shift_on) else k
        keys.append(
            KeyButton(f"L1_{i}", lbl, lbl, pad_x + indent1 + i * step10, row_ys[1], kw10, row_h, "char")
        )

    # Row 2 (SHIFT + 7 chars + BKSP)
    mid_span = 7 * step10 - 1
    side_w = max(3, (left_w - mid_span - 2) // 2)
    cx = pad_x
    keys.append(KeyButton("SHIFT", "⇧", "SHIFT", cx, row_ys[2], side_w, row_h, "mod", active=shift_on))
    cx += side_w + 1
    for i in range(1, 8):
        raw_k = grid[2][i]
        lbl = raw_k.upper() if (not sym_mode and shift_on) else raw_k
        keys.append(KeyButton(f"L2_{i}", lbl, lbl, cx, row_ys[2], kw10, row_h, "char"))
        cx += step10
    keys.append(KeyButton("BKSP_L", "⌫", "BKSP", cx, row_ys[2], max(3, pad_x + left_w - cx), row_h, "func"))

    # Row 3 (SYM, TAB, SPACE, P1, P2)
    fw = max(4, int(step10 * 1.15))
    space_w = max(6, left_w - fw * 4 - 4)
    bx = pad_x
    keys.append(
        KeyButton("SYM", "ABC" if sym_mode else "#+=", "SYM", bx, row_ys[3], fw, row_h, "mod", active=sym_mode)
    )
    bx += fw + 1
    keys.append(KeyButton("TAB", "Tab", "TAB", bx, row_ys[3], fw, row_h, "func"))
    bx += fw + 1
    keys.append(KeyButton("SPACE", "space", " ", bx, row_ys[3], space_w, row_h, "space"))
    bx += space_w + 1
    keys.append(KeyButton("P1", grid[3][3], grid[3][3], bx, row_ys[3], fw, row_h, "char"))
    bx += fw + 1
    keys.append(
        KeyButton("P2", grid[3][4], grid[3][4], bx, row_ys[3], max(3, pad_x + left_w - bx), row_h, "char")
    )

    # Right 3x4 Numpad
    rx0 = pad_x + left_w + split_gap
    num_step = max(3, right_w // 3)
    num_w = max(2, num_step - 1)
    numpad = [
        ["7", "8", "9"],
        ["4", "5", "6"],
        ["1", "2", "3"],
        ["BKSP", "0", "ENTER"],
    ]
    for r_idx, nrow in enumerate(numpad):
        for c_idx, val in enumerate(nrow):
            if val == "ENTER":
                kind, lbl = "enter", "⏎"
            elif val == "BKSP":
                kind, lbl = "func", "⌫"
            else:
                kind, lbl = "num", val
            w_cur = max(2, rx0 + right_w - (rx0 + c_idx * num_step)) if c_idx == 2 else num_w
            keys.append(
                KeyButton(
                    f"N_{r_idx}_{c_idx}",
                    lbl,
                    val,
                    rx0 + c_idx * num_step,
                    row_ys[r_idx],
                    w_cur,
                    row_h,
                    kind,
                )
            )

    # Top-right collapse chevron `⌄`
    keys.append(KeyButton("HIDE", "⌄", "HIDE", max(2, cols - 7), max(1, y0 - 1), 5, 1, "chevron"))
    return y0, keys


# ============================================================================
# Main Stage Controller
# ============================================================================


@dataclasses.dataclass
class RiverItem:
    name: str
    parent_target: str
    started_at: float
    finished_at: float | None = None
    failed: bool = False
    exit_status: int | None = None
    stalling: bool = False


class KmsconStageApp:
    def __init__(
        self,
        *,
        vt_name: str,
        config_data: dict[str, Any],
        theme_dir: Path = Path("/run/machine-theme"),
        sysfs_power: Path = Path("/sys/class/power_supply"),
        tty_in_fd: int = 0,
        tty_out_fd: int = 1,
        enable_dbus: bool = True,
    ) -> None:
        self.vt_name = vt_name
        m = re.search(r"(\d+)$", vt_name)
        self.vt_num = int(m.group(1)) if m else 1
        self.cfg = config_data
        self.theme_dir = theme_dir
        self.sysfs_power = sysfs_power
        self.in_fd = tty_in_fd
        self.out_fd = tty_out_fd
        self.enable_dbus = enable_dbus

        self.hostname: str = str(config_data.get("hostName") or socket.gethostname())
        self.default_user: str = str(config_data.get("user") or "kyaru")
        self.vt_count: int = int(config_data.get("vtCount") or 6)
        self.oled_battery_black: bool = bool(config_data.get("oledBatteryBlack", False))
        self.libpam_path: str | None = config_data.get("libpamPath")
        self.nushell_path: str = str(config_data.get("nushellPath") or "/run/current-system/sw/bin/nu")

        # Build selectable session targets (`tty1` offers Wayland desktops + nushell; `tty2..6` nushell)
        self.targets: list[SessionTarget] = []
        has_greetd = bool(os.environ.get("GREETD_SOCK"))
        if self.vt_num == 1 and has_greetd:
            for item in config_data.get("sessions", []):
                dfile = item.get("desktopFile", "")
                if dfile and os.path.isfile(dfile):
                    try:
                        self.targets.append(
                            load_wayland_desktop_session(
                                dfile, key=item.get("key"), label=item.get("label")
                            )
                        )
                    except Exception:
                        pass
        self.targets.append(make_nushell_target(self.nushell_path))
        self.session_idx: int = 0

        # Login & UI state
        self.mode: str = "login"  # "login" | "locked" | "desktop_handoff"
        self.username: str = self.default_user
        self.password: str = ""
        self.focus_field: str = "password"  # "username" | "password"
        self.touch_kbd_open: bool = False
        self.sym_mode: bool = False
        self.shift_on: bool = False
        self.pressed_key_id: str | None = None

        # Timing & reactive expression choreography timestamps
        self.t0: float = time.monotonic()
        self.boot_finished: bool = False
        self.boot_finish_elapsed: float = 0.0
        self.handoff_start_t: float = 0.0
        self.auth_shake_until: float = 0.0
        self.flinch_until: float = 0.0
        self.jito_until: float = 0.0
        self.exhale_until: float = 0.0
        self.relief_smile_until: float = 0.0
        self._was_stalling: bool = False
        self._seen_failed_names: set[str] = set()

        # Boot river & exceptions state
        self.river_items: dict[str, RiverItem] = {}
        self.failed_items: dict[str, tuple[int, str]] = {}  # name -> (exit_code, result)
        self.slow_items: dict[str, float] = {}  # name -> elapsed_sec
        self.sky_embers: list[SkyEmber] = build_sky_embers(68)

        # Theme & poses
        self.rooms: dict[str, dict[str, RGB]] = {}
        self.accent: RGB = (242, 150, 182)
        self.warn_amber: RGB = (232, 186, 136)
        self.err_coral: RGB = (246, 174, 176)
        self.poses: dict[str, Any] | None = None
        self.pose_cols: int = 96
        self.pose_rows: int = 21
        self._last_pose_check: float = 0.0
        self._last_power_check: float = 0.0
        self.on_battery_black: bool = False
        self._bg_anim_from: float = 0.0
        self._bg_anim_to: float = 1.0
        self._bg_anim_start: float = self.t0
        self._bg_anim_dur: float = 0.90

        self._load_theme_and_poses()
        cols, rows = self._query_winsize()
        self.canvas = CellCanvas(cols, rows, self.current_bg())
        self._vt_pill_hitboxes: list[tuple[int, int, int]] = []  # (vt, c0, c1)
        self._target_hitbox: tuple[int, int, int] | None = None  # (row, c0, c1)
        self._user_hitbox: tuple[int, int, int] | None = None
        self._pw_hitbox: tuple[int, int, int] | None = None
        self._hotaru_keys: list[KeyButton] = []
        self._hotaru_y0: int = rows
        self._bgrt_signaled: bool = False
        self._stop: bool = False

    # ------------------------------------------------------------------------
    # Theme, Poses & Geometry
    # ------------------------------------------------------------------------

    def _load_theme_and_poses(self) -> None:
        cur_file = self.theme_dir / "current.json"
        if cur_file.is_file():
            try:
                data = json.loads(cur_file.read_text(encoding="utf-8"))
                self.hostname = str(data.get("hostName") or self.hostname)
                if "accent" in data:
                    self.accent = rgb_tuple(data["accent"], self.accent)
                pal = data.get("palette", {})
                if "light-yellow" in pal:
                    self.warn_amber = rgb_tuple(pal["light-yellow"], self.warn_amber)
                if "light-red" in pal:
                    self.err_coral = rgb_tuple(pal["light-red"], self.err_coral)
                for k, rdata in data.get("rooms", {}).items():
                    self.rooms[k] = {
                        "bg": rgb_tuple(rdata.get("bg"), (23, 16, 24)),
                        "fg": rgb_tuple(rdata.get("fg"), (234, 214, 206)),
                        "c_left": rgb_tuple(rdata.get("c_left"), (205, 156, 245)),
                        "c_mid": rgb_tuple(rdata.get("c_mid"), (234, 155, 224)),
                        "c_right": rgb_tuple(rdata.get("c_right"), (243, 139, 181)),
                        "vt_col": rgb_tuple(rdata.get("vt_col"), (219, 144, 210)),
                        "dim_col": rgb_tuple(rdata.get("dim_col"), (124, 83, 118)),
                        "login_col": rgb_tuple(rdata.get("login_col"), (207, 170, 201)),
                    }
            except Exception:
                pass

        if not self.rooms:
            default_room: dict[str, RGB] = {
                "bg": (23, 16, 24),
                "fg": (234, 214, 206),
                "c_left": (205, 156, 245),
                "c_mid": (234, 155, 224),
                "c_right": (243, 139, 181),
                "vt_col": (219, 144, 210),
                "dim_col": (124, 83, 118),
                "login_col": (207, 170, 201),
            }
            for i in range(1, 13):
                self.rooms[f"tty{i}"] = dict(default_room)

        self._try_load_poses()
        self._init_bg_glow()

    def _try_load_poses(self) -> None:
        if self.poses is not None:
            return
        pose_file = self.theme_dir / "stage-poses.json"
        if pose_file.is_file():
            try:
                raw = json.loads(pose_file.read_text(encoding="utf-8"))
                self.pose_cols = int(raw.get("cols", 96))
                self.pose_rows = int(raw.get("rows", 21))
                self.poses = raw
            except Exception:
                pass

    def _init_bg_glow(self) -> None:
        """Initialize the unified `#000000 <-> room['bg']` glow state at startup.

        - Battery boot with `oledBatteryBlack`: starts at 0.0 (`#000000`) and stays at 0.0.
        - AC boot after `bgrt-dissolve` already melted to `room['bg']`: starts seamlessly at 1.0.
        - AC boot from raw `#000000` firmware / fresh VT: smoothly breathes `0.0 -> 1.0` over 0.9s!
        """
        now = self.t0
        self._last_power_check = now
        self.on_battery_black = (
            is_on_battery_power(self.sysfs_power) if self.oled_battery_black else False
        )
        target = 0.0 if self.on_battery_black else 1.0
        bgrt_held = Path("/run/bgrt-dissolve.pid").is_file() and self.vt_num == 1
        start_val = target if (target == 0.0 or bgrt_held) else 0.0
        self._bg_anim_from = start_val
        self._bg_anim_to = target
        self._bg_anim_start = now

    def _eval_bg_glow(self, now: float) -> float:
        if abs(self._bg_anim_to - self._bg_anim_from) < 1e-4:
            return self._bg_anim_to
        u = smoothstep(0.0, self._bg_anim_dur, now - self._bg_anim_start)
        return lerp(self._bg_anim_from, self._bg_anim_to, u)

    def _refresh_power_mode(self, now: float | None = None, *, force: bool = False) -> None:
        if now is None:
            now = time.monotonic()
        if not force and now - self._last_power_check < 0.25:
            return
        self._last_power_check = now
        new_bat_black = (
            is_on_battery_power(self.sysfs_power) if self.oled_battery_black else False
        )
        new_target = 0.0 if new_bat_black else 1.0
        self.on_battery_black = new_bat_black
        if abs(new_target - self._bg_anim_to) > 1e-4:
            cur_glow = self._eval_bg_glow(now)
            self._bg_anim_from = cur_glow
            self._bg_anim_to = new_target
            self._bg_anim_start = now

    def room_for_vt(self, vt: int) -> dict[str, RGB]:
        return self.rooms.get(f"tty{vt}") or next(iter(self.rooms.values()))

    def current_bg(self, now: float | None = None) -> RGB:
        t_now = time.monotonic() if now is None else now
        glow = self._eval_bg_glow(t_now)
        if glow <= 0.001:
            return (0, 0, 0)
        if glow >= 0.999:
            return self.room_for_vt(self.vt_num)["bg"]
        return lerp_rgb((0, 0, 0), self.room_for_vt(self.vt_num)["bg"], glow)

    def _query_winsize(self) -> tuple[int, int]:
        try:
            packed = fcntl.ioctl(self.out_fd, termios.TIOCGWINSZ, struct.pack("HHHH", 0, 0, 0, 0))
            rows, cols, _, _ = struct.unpack("HHHH", packed)
            if cols > 0 and rows > 0:
                return cols, rows
        except OSError:
            pass
        return 136, 40

    def handle_sigwinch(self) -> None:
        cols, rows = self._query_winsize()
        self.canvas.resize(cols, rows, self.current_bg())

    # ------------------------------------------------------------------------
    # Boot State & Reactive Choreography
    # ------------------------------------------------------------------------

    def apply_boot_snapshot(self, snap: BootStateSnapshot) -> None:
        now = time.monotonic()
        rel_now = now - self.t0

        if snap.boot_finished and not self.boot_finished:
            self.boot_finished = True
            if snap.finish_monotonic_usec > snap.userspace_monotonic_usec > 0:
                self.boot_finish_elapsed = (
                    snap.finish_monotonic_usec - snap.userspace_monotonic_usec
                ) / 1e6
            else:
                self.boot_finish_elapsed = rel_now

        # Track activating units & detect slow (> 1.5s) stalls
        any_stalling = False
        for name, u in snap.activating.items():
            short = name.removesuffix(".service")
            el = u.elapsed_activating_sec(now)
            stalling = el > 1.5
            if stalling:
                any_stalling = True
                self.slow_items[short] = el
            if short not in self.river_items:
                parent = "sysinit.target" if "sysinit.target" in u.wanted_by else "multi-user.target"
                self.river_items[short] = RiverItem(
                    name=short,
                    parent_target=parent,
                    started_at=max(0.0, rel_now - el),
                    stalling=stalling,
                )
            else:
                self.river_items[short].stalling = stalling

        # Mark previously activating river items that just finished
        active_shorts = {n.removesuffix(".service") for n in snap.activating}
        failed_shorts = {n.removesuffix(".service") for n in snap.failed}
        for short, ritem in self.river_items.items():
            if ritem.finished_at is None and short not in active_shorts:
                ritem.finished_at = rel_now
                ritem.stalling = False

        # Transition out of stall -> long relieved exhale (`exhale_close` dip 1 row) -> `smile`!
        if self._was_stalling and not any_stalling:
            self.exhale_until = now + 0.45
            self.relief_smile_until = now + 0.45 + 1.45
        self._was_stalling = any_stalling

        # Track failed units & trigger `flinch` (1st failure) or `jito` (>= 2 failures!)
        new_failures = 0
        self.failed_items.clear()
        for name, u in snap.failed.items():
            short = name.removesuffix(".service")
            code = u.exit_status if u.exit_status is not None else 1
            self.failed_items[short] = (code, u.result)
            if short in self.river_items:
                self.river_items[short].failed = True
                self.river_items[short].exit_status = code
                if self.river_items[short].finished_at is None:
                    self.river_items[short].finished_at = rel_now
            else:
                self.river_items[short] = RiverItem(
                    name=short,
                    parent_target="multi-user.target",
                    started_at=max(0.0, rel_now - 0.5),
                    finished_at=rel_now,
                    failed=True,
                    exit_status=code,
                )
            if short not in self._seen_failed_names:
                self._seen_failed_names.add(short)
                new_failures += 1

        if new_failures > 0:
            if len(self.failed_items) >= 2:
                self.jito_until = now + 2.20
                self.exhale_until = now + 2.20 + 0.45
            else:
                self.flinch_until = now + 0.35

    def pick_pose_and_offset(self, now: float) -> tuple[str, int, bool]:
        """Return `(pose_name, row_offset, show_thought_dots)`."""
        if self.mode == "locked":
            return "closed", 0, False
        if self.mode == "desktop_handoff":
            return "smile", 0, False
        if now < self.auth_shake_until:
            return "flinch", 0, False

        # `root` easter egg!
        if self.username == "root":
            if len(self.password) > 0:
                return "root_peek", 0, False
            return "wide_alert", 0, False

        # Polite eyes-closed when typing normal user's password ("no peeking!")
        if len(self.password) > 0:
            return "closed", 0, False

        # Immediate error / recovery reactions
        if now < self.jito_until:
            return "jito", 0, False
        if now < self.flinch_until:
            return "flinch", 0, False
        if now < self.exhale_until:
            return "exhale_close", 1, False  # Sinks 1 row during relieved/tired sigh!
        if self._was_stalling:
            return "worry", 0, False
        if now < self.relief_smile_until:
            return "smile", 0, False

        rel_t = now - self.t0
        if not self.boot_finished and rel_t < 2.5:
            return "closed", 0, False
        if rel_t < 0.22:
            return "half", 0, False

        cyc = (rel_t + self.vt_num * 1.1) % 6.8
        if 4.60 < cyc < 4.73:
            return "closed", 0, False
        if 4.73 <= cyc < 4.85:
            return "half", 0, False

        has_issues = bool(self.failed_items or self.slow_items)
        if has_issues:
            if 0.90 < cyc < 2.05:
                return "glance_right", 0, False
            if 2.05 <= cyc < 3.35:
                return "worry", 0, True

        if self.vt_num == 3 and 1.8 < cyc < 3.2:
            return "peek", 0, False
        if self.vt_num == 4 and 1.5 < cyc < 3.6:
            return "smile", 0, False
        if self.vt_num in (5, 6) and cyc < 3.6:
            return "sleepy", 0, False
        return "open", 0, False

    # ------------------------------------------------------------------------
    # Rendering Pipeline
    # ------------------------------------------------------------------------

    def render_frame(self, now: float | None = None) -> bytes:
        if now is None:
            now = time.monotonic()
        if self.poses is None and now - self._last_pose_check > 0.5:
            self._last_pose_check = now
            self._try_load_poses()
        self._refresh_power_mode(now)

        room = self.room_for_vt(self.vt_num)
        bg = self.current_bg(now)
        self.canvas.clear(bg)
        rel_t = now - self.t0

        # 1. Sway-style top bar (Row 0)
        self._draw_top_bar(room, rel_t)

        # 2. Desktop handoff stardust dissolve
        if self.mode == "desktop_handoff":
            self._draw_handoff_dissolve(room, now)
            return self.canvas.render_diff()

        # Determine rim-light tint if right-side exception tree is active
        rim_color: RGB | None = None
        if self.failed_items:
            rim_color = self.err_coral
        elif self.slow_items:
            rim_color = self.warn_amber

        # 3. Lingering right-sky stardust embers (with rim-light reflection on nearby motes)
        self._draw_sky_embers(room, rel_t, rim_color)

        # 4. Upper-left organic portrait + reactive pose + 15% rim-light on right hair wisps (`c >= 76`)
        pose_name, row_dip, thought_dots = self.pick_pose_and_offset(now)
        self._draw_portrait(room, pose_name, start_col=2, start_row=2 + row_dip, rel_t=rel_t, rim_color=rim_color)

        # 5. Upper-right connected exception tree (`│`, `├─`, `╰─`) + pondering dots
        self._draw_exception_tree(room, rel_t, thought_dots)

        # 6. Lower boot river during startup (`rows H-12 .. H-3`)
        river_fade = 1.0
        if self.boot_finished:
            since_fin = max(0.0, rel_t - self.boot_finish_elapsed)
            river_fade = 1.0 - smoothstep(0.15, 0.75, since_fin)
        if river_fade > 0.02 and self.river_items and not self.touch_kbd_open:
            self._draw_boot_river(room, rel_t, river_fade)

        # 7. Live login prompt
        login_row = min(self.canvas.rows - 3, max(16, 2 + self.pose_rows - 2))
        if self.touch_kbd_open:
            login_row = min(login_row, max(4, self.canvas.rows - 13))
        self._draw_login_prompt(room, now, start_col=3, row=login_row)

        # 8. Full-width SGR touch `hotaru` keyboard
        if self.touch_kbd_open and self.mode == "login":
            self._draw_hotaru_keyboard(room)
        else:
            self._hotaru_keys = []

        return self.canvas.render_diff()

    def _draw_top_bar(self, room: dict[str, RGB], rel_t: float) -> None:
        self._vt_pill_hitboxes.clear()
        for i in range(1, self.vt_count + 1):
            c = 2 + (i - 1) * 3
            r_i = self.room_for_vt(i)
            if i == self.vt_num:
                self.canvas.put_char(c - 1, 0, "·", r_i["vt_col"], bold=True)
                self.canvas.put_char(c, 0, str(i), room["fg"], bold=True)
            else:
                self.canvas.put_char(c, 0, str(i), room["dim_col"])
            self._vt_pill_hitboxes.append((i, max(0, c - 1), c + 1))

        cols = self.canvas.cols
        host_col = max(24, cols - 2 - len(self.hostname))
        self.canvas.put_text(host_col, 0, self.hostname, room["dim_col"], bold=True)

        show_timer = not self.boot_finished or (rel_t - self.boot_finish_elapsed < 4.0)
        if show_timer:
            disp_t = self.boot_finish_elapsed if self.boot_finished else rel_t
            t_str = f"{disp_t:.2f}s"
            t_col = host_col - len(t_str) - 2
            if t_col > 2 + self.vt_count * 3:
                self.canvas.put_text(t_col, 0, t_str, room["vt_col"])

    def _draw_sky_embers(
        self, room: dict[str, RGB], rel_t: float, rim_color: RGB | None
    ) -> None:
        cols = self.canvas.cols
        sky_c0 = min(cols - 6, max(48, int(cols * 0.60)))
        sky_span = max(4, cols - 3 - sky_c0)
        fade_in = smoothstep(0.10, 0.65, rel_t)
        for e in self.sky_embers:
            if rel_t >= e.vanish_end or e.row >= self.canvas.rows - 2:
                continue
            life_out = 1.0 - smoothstep(e.vanish_start, e.vanish_end, rel_t)
            twinkle = 0.45 + 0.55 * math.sin(rel_t * 2.4 + e.phase)
            alpha = fade_in * life_out * twinkle * 0.58
            if alpha <= 0.02:
                continue
            col = sky_c0 + int(e.nx * sky_span)
            c_rgb = chord_color(room, e.col_frac, 0.0)
            if rim_color is not None:
                c_rgb = lerp_rgb(c_rgb, rim_color, 0.15)
            self.canvas.put_braille(col, e.row, e.bits, c_rgb, alpha)

    def _draw_portrait(
        self,
        room: dict[str, RGB],
        pose_name: str,
        *,
        start_col: int,
        start_row: int,
        rel_t: float,
        rim_color: RGB | None,
    ) -> None:
        if not self.poses:
            return
        grid = self.poses.get(pose_name) or self.poses.get("open")
        if not grid:
            return

        breath_phase = rel_t * 1.25
        shift = 0.045 * math.sin(breath_phase)
        reveal = smoothstep(0.0, 0.45, rel_t)
        max_r = min(self.pose_rows, self.canvas.rows - start_row - 1)
        max_c = min(self.pose_cols, self.canvas.cols - start_col - 1)

        for r in range(max(0, max_r)):
            row_cells = grid[r]
            for c in range(max(0, max_c)):
                # Keep bottom-left login pocket clean around rows 18..20
                if r >= 18 and c < 46:
                    continue
                bits, br = row_cells[c]
                if not bits:
                    continue
                t_frac = c / max(1, self.pose_cols - 1)
                hue = chord_color(room, t_frac, shift)
                # 15% physical rim-light diffuse reflection ONLY on outer-right hair wisps (`c >= 76`)!
                if rim_color is not None and c >= 76:
                    rim_k = smoothstep(76.0, 95.0, float(c)) * 0.15
                    hue = lerp_rgb(hue, rim_color, rim_k)
                breath = 1.0 + 0.09 * math.sin(breath_phase - t_frac * 2.2)
                bright = clamp((br / 255.0) * breath * reveal, 0.0, 1.0)
                self.canvas.put_braille(start_col + c, start_row + r, bits, hue, bright)

    def _draw_exception_tree(
        self, room: dict[str, RGB], rel_t: float, thought_dots: bool
    ) -> None:
        issues: list[tuple[str, bool, str]] = []
        for name, (code, _res) in sorted(self.failed_items.items()):
            issues.append((name, True, f"[{code}]"))
        for name, el in sorted(self.slow_items.items()):
            if name not in self.failed_items:
                issues.append((name, False, f"{el:.1f}s"))

        if not issues:
            return

        cols = self.canvas.cols
        c0 = max(56, min(cols - 28, 100 if cols >= 128 else cols - 32))
        r = 9
        if c0 < cols - 10 and r < self.canvas.rows - 4:
            self.canvas.put_text(c0, r, "multi-user.target", room["dim_col"])
            for idx, (uname, is_fail, suffix) in enumerate(issues[:6]):
                is_last = idx == min(len(issues), 6) - 1
                r += 1
                if r >= self.canvas.rows - 3:
                    break
                self.canvas.put_text(c0, r, "│", room["dim_col"])
                r += 1
                if r >= self.canvas.rows - 3:
                    break
                self.canvas.put_text(c0, r, "╰─" if is_last else "├─", room["dim_col"])
                col_txt = self.err_coral if is_fail else self.warn_amber
                max_name_w = max(6, cols - c0 - len(suffix) - 6)
                disp_name = uname[:max_name_w]
                self.canvas.put_text(c0 + 3, r, disp_name, col_txt)
                self.canvas.put_text(
                    c0 + 3 + len(disp_name) + 1,
                    r,
                    suffix,
                    col_txt,
                    bold=is_fail,
                )

        # Three ascending braille pondering motes (`⠄` -> `⠂` -> `⠁`) beside right temple
        if thought_dots and cols >= 96:
            cyc = (rel_t + self.vt_num * 1.1) % 6.8
            u_t = clamp((cyc - 2.05) / 1.30, 0.0, 1.0)
            a_t = math.sin(u_t * math.pi) * 0.85
            if u_t > 0.05:
                self.canvas.put_braille(min(cols - 4, 86), 8, 0x04, room["vt_col"], a_t * 0.75)
            if u_t > 0.22:
                self.canvas.put_braille(min(cols - 3, 88), 7, 0x02, room["vt_col"], a_t * 0.85)
            if u_t > 0.40:
                self.canvas.put_braille(min(cols - 2, 91), 6, 0x01, self.accent, a_t * 0.92)

    def _draw_boot_river(self, room: dict[str, RGB], rel_t: float, alpha: float) -> None:
        rows = self.canvas.rows
        cols = self.canvas.cols
        band_top = max(14, rows - 12)
        max_slots = max(2, min(10, rows - 2 - band_top))
        items = list(self.river_items.values())[-max_slots:]

        river_c0 = min(cols - 12, 30)
        river_w = max(10, cols - 3 - river_c0)
        span_t = max(2.5, rel_t)

        for idx, item in enumerate(items):
            r = band_top + idx
            if r >= rows - 2:
                break
            is_last = idx == len(items) - 1
            pfx = "╰─ " if is_last else "├─ "
            done = item.finished_at is not None
            end_t = item.finished_at if item.finished_at is not None else rel_t
            dur = max(0.12, end_t - item.started_at)

            dim_c = lerp_rgb(self.canvas.default_bg, room["dim_col"], alpha * 0.75)
            self.canvas.put_text(2, r, pfx, dim_c)

            if item.failed:
                txt_c = lerp_rgb(self.canvas.default_bg, self.err_coral, alpha)
            elif item.stalling:
                txt_c = lerp_rgb(self.canvas.default_bg, self.warn_amber, alpha)
            elif done:
                txt_c = lerp_rgb(self.canvas.default_bg, room["dim_col"], alpha * 0.65)
            else:
                txt_c = lerp_rgb(self.canvas.default_bg, room["fg"], alpha * 0.95)

            disp_name = item.name[: max(6, river_c0 - 7)]
            self.canvas.put_text(5, r, disp_name, txt_c)
            if item.failed and item.exit_status is not None:
                self.canvas.put_text(5 + len(disp_name) + 1, r, f"[{item.exit_status}]", txt_c, bold=True)

            c_start = river_c0 + int(clamp(item.started_at / span_t, 0.0, 0.85) * river_w)
            c_span = max(4, int(clamp(dur / span_t, 0.05, 1.0) * river_w))
            for s in range(c_span):
                c = c_start + s
                if c >= cols - 2:
                    break
                frac = 0.5 if c_span <= 1 else s / (c_span - 1)
                if s == 0:
                    bits = 0x10
                elif s == 1:
                    bits = 0x12
                elif not done and s == c_span - 1:
                    bits = 0xFF
                elif done and s == c_span - 1:
                    bits = 0x02
                else:
                    bits = 0x36

                if item.failed:
                    b_col = self.err_coral
                elif item.stalling:
                    b_col = self.warn_amber
                elif done:
                    b_col = chord_color(room, (c - river_c0) / max(1, river_w))
                else:
                    b_col = self.accent

                cell_a = alpha * (0.55 if (done and not item.failed) else 0.95) * (
                    0.55 + 0.45 * math.sin(frac * math.pi)
                )
                self.canvas.put_braille(c, r, bits, b_col, max(0.18 * alpha, cell_a))

    def _draw_login_prompt(
        self, room: dict[str, RGB], now: float, *, start_col: int, row: int
    ) -> None:
        bg = self.canvas.default_bg
        rel_t = now - self.t0
        breath = 0.56 + 0.44 * math.sin(rel_t * 5.2)
        cursor_bg = lerp_rgb(bg, self.accent, breath)

        if self.mode == "locked":
            self._target_hitbox = None
            self._user_hitbox = None
            self._pw_hitbox = None
            for i in range(len(self.password)):
                self.canvas.put_braille(start_col + i, row, 0x36, room["c_mid"], 0.95)
            self.canvas.put_char(start_col + len(self.password), row, " ", bg, lerp_rgb(bg, room["dim_col"], 0.65))
            return

        # Username field (`root` gets highlighted in coral/accent!)
        user_disp = self.username if self.username else ""
        user_col = self.err_coral if self.username == "root" else room["fg"]
        if user_disp:
            self.canvas.put_text(start_col, row, user_disp, user_col, bold=True)
        elif self.focus_field != "username":
            self.canvas.put_text(start_col, row, "user", room["dim_col"])

        u_end = start_col + max(len(user_disp), 1)
        self._user_hitbox = (row, start_col, u_end + 1)

        if self.focus_field == "username":
            cur_u = start_col + len(user_disp)
            self.canvas.put_char(cur_u, row, " ", bg, cursor_bg)

        # Password braille dots (gentle horizontal shake when wrong password was entered!)
        shake_dx = 0
        if now < self.auth_shake_until:
            rem = self.auth_shake_until - now
            shake_dx = int(round(math.sin(rem * 45.0) * 1.4))

        pw_col = start_col + max(len(user_disp), 4) + 3 + shake_dx
        pw_dot_col = self.err_coral if now < self.auth_shake_until else room["c_mid"]
        for i in range(len(self.password)):
            self.canvas.put_braille(pw_col + i, row, 0x36, pw_dot_col, 0.96)

        cur_pw = pw_col + len(self.password)
        if self.focus_field == "password":
            self.canvas.put_char(cur_pw, row, " ", bg, cursor_bg)
        self._pw_hitbox = (row, pw_col - 1, max(cur_pw + 2, pw_col + 8))

        # Target session pill (`↳ hyprland` / `↳ plasma` / `↳ nushell`)
        cur_target = self.targets[self.session_idx]
        dest_col = max(cur_pw + 4, start_col + 22)
        if dest_col + len(cur_target.label) + 3 < self.canvas.cols:
            t_col = room["vt_col"] if cur_target.kind == "wayland" else room["login_col"]
            self.canvas.put_text(dest_col, row, "↳", room["dim_col"])
            self.canvas.put_text(dest_col + 2, row, cur_target.label, t_col)
            self._target_hitbox = (row, dest_col - 1, dest_col + 2 + len(cur_target.label) + 1)
        else:
            self._target_hitbox = None

    def _draw_hotaru_keyboard(self, room: dict[str, RGB]) -> None:
        bg = self.canvas.default_bg
        panel_bg = lerp_rgb(bg, (255, 255, 255), 0.05)
        y0, keys = layout_hotaru_keys(
            self.canvas.cols,
            self.canvas.rows,
            sym_mode=self.sym_mode,
            shift_on=self.shift_on,
        )
        self._hotaru_y0 = y0
        self._hotaru_keys = keys

        # Subtle panel surface + thin top separator
        self.canvas.fill_rect(1, y0, self.canvas.cols - 2, self.canvas.rows - y0, panel_bg)
        sep_fg = lerp_rgb(panel_bg, room["vt_col"], 0.25)
        self.canvas.put_text(2, y0, "─" * max(1, self.canvas.cols - 4), sep_fg, panel_bg)

        for k in keys:
            pressed = self.pressed_key_id == k.id
            if k.kind == "chevron":
                k_bg = lerp_rgb(panel_bg, self.accent, 0.25) if pressed else panel_bg
                self.canvas.fill_rect(k.col, k.row, k.w, k.h, k_bg)
                lx = k.col + max(0, (k.w - len(k.label)) // 2)
                self.canvas.put_text(lx, k.row, k.label, room["fg"], k_bg)
                continue

            if k.kind == "enter":
                # Harmonious room-chord tint instead of jarring solid green
                k_bg = lerp_rgb(panel_bg, room["vt_col"], 0.42 if pressed else 0.22)
                fg = room["fg"]
            elif pressed or k.active:
                k_bg = lerp_rgb(panel_bg, self.accent, 0.34 if pressed else 0.18)
                fg = room["fg"]
            elif k.kind in ("char", "num", "space"):
                k_bg = lerp_rgb(panel_bg, room["fg"], 0.075)
                fg = lerp_rgb(k_bg, room["fg"], 0.45 if k.kind == "space" else 0.92)
            else:
                k_bg = lerp_rgb(panel_bg, bg, 0.38)
                fg = lerp_rgb(k_bg, room["fg"], 0.85)

            self.canvas.fill_rect(k.col, k.row, k.w, k.h, k_bg)
            ly = k.row + (k.h - 1) // 2
            lx = k.col + max(0, (k.w - len(k.label)) // 2)
            self.canvas.put_text(lx, ly, k.label[: k.w], fg, k_bg, bold=(k.kind in ("enter", "num")))

    def _draw_handoff_dissolve(self, room: dict[str, RGB], now: float) -> None:
        dt = max(0.0, now - self.handoff_start_t)
        cur_target = self.targets[self.session_idx]
        if not self.poses:
            return
        smile_grid = self.poses.get("smile") or self.poses.get("open")
        if not smile_grid:
            return

        if dt < 0.28:
            # Warm smile nod
            dip = 1 if 0.08 < dt < 0.22 else 0
            self._draw_portrait(
                room, "smile", start_col=2, start_row=2 + dip, rel_t=now - self.t0, rim_color=None
            )
        else:
            u = clamp((dt - 0.28) / 0.62, 0.0, 1.0)
            ease = u * u * (3.0 - 2.0 * u)
            for r in range(min(self.pose_rows, self.canvas.rows - 4)):
                for c in range(min(self.pose_cols, self.canvas.cols - 4)):
                    bits, br = smile_grid[r][c]
                    if not bits:
                        continue
                    seed = math.sin((r * 97 + c * 31) * 12.9898) * 43758.54
                    rnd = seed - math.floor(seed)
                    local_u = clamp((ease - rnd * 0.28) / 0.72, 0.0, 1.0)
                    if local_u >= 0.98:
                        continue
                    hue = chord_color(room, c / max(1, self.pose_cols - 1), 0.0)
                    drift_c = int(round((rnd - 0.35) * 6.0 * local_u))
                    drift_r = -int(round((1.0 + rnd * 3.5) * local_u))
                    alpha = (1.0 - local_u) * (br / 255.0) * 0.95
                    self.canvas.put_braille(2 + c + drift_c, 2 + r + drift_r, bits, hue, alpha)

        txt_fade = 1.0 - smoothstep(0.35, 0.85, dt)
        if txt_fade > 0.05:
            login_row = min(self.canvas.rows - 3, max(16, 2 + self.pose_rows - 2))
            col_t = lerp_rgb(self.canvas.default_bg, room["vt_col"], txt_fade)
            self.canvas.put_text(3, login_row, f"↳ {cur_target.label}", col_t, bold=True)

    # ------------------------------------------------------------------------
    # Interaction & Authentication Handlers
    # ------------------------------------------------------------------------

    def switch_vt(self, next_vt: int) -> None:
        wrapped = ((next_vt - 1) % self.vt_count) + 1
        if wrapped == self.vt_num:
            return
        try:
            fcntl.ioctl(self.in_fd, VT_ACTIVATE, wrapped)
            return
        except OSError:
            pass
        try:
            with open("/dev/tty0", "rb") as f0:
                fcntl.ioctl(f0.fileno(), VT_ACTIVATE, wrapped)
                return
        except OSError:
            pass
        subprocess.run(["chvt", str(wrapped)], check=False)

    def handle_event(self, ev: KeyEvent | PointerEvent) -> str | None:
        """Process an input event. Returns `'submit'` when Enter triggers auth."""
        if self.mode == "desktop_handoff":
            return None

        if isinstance(ev, KeyEvent):
            # Physical keypress automatically dismisses the on-screen touch keyboard
            if self.touch_kbd_open:
                self.touch_kbd_open = False
                self.pressed_key_id = None
            if self.mode == "locked":
                self.mode = "login"
                return None
            return self._apply_logical_key(ev.kind, ev.text)

        # Pointer / Touch SGR event
        if ev.action == "press":
            for vt_i, c0, c1 in self._vt_pill_hitboxes:
                if ev.row == 0 and c0 <= ev.col <= c1:
                    self.switch_vt(vt_i)
                    return None

            if self.mode == "locked":
                self.mode = "login"
                self.touch_kbd_open = True
                return None

            if self._target_hitbox and ev.row == self._target_hitbox[0]:
                if self._target_hitbox[1] <= ev.col <= self._target_hitbox[2]:
                    self.session_idx = (self.session_idx + 1) % len(self.targets)
                    return None

            if self._user_hitbox and ev.row == self._user_hitbox[0]:
                if self._user_hitbox[1] <= ev.col <= self._user_hitbox[2]:
                    self.focus_field = "username"
                    self.touch_kbd_open = True
                    return None

            if self._pw_hitbox and ev.row == self._pw_hitbox[0]:
                if self._pw_hitbox[1] <= ev.col <= self._pw_hitbox[2]:
                    self.focus_field = "password"
                    self.touch_kbd_open = True
                    return None

            if not self.touch_kbd_open:
                self.touch_kbd_open = True
                return None

            hit = next((k for k in self._hotaru_keys if k.contains(ev.col, ev.row)), None)
            self.pressed_key_id = hit.id if hit else None
            return None

        if ev.action == "drag":
            if self.touch_kbd_open and self.pressed_key_id is not None:
                # Drag-to-key & slide-out cancel!
                hit = next((k for k in self._hotaru_keys if k.contains(ev.col, ev.row)), None)
                self.pressed_key_id = hit.id if hit else None
            return None

        if ev.action == "release":
            if self.touch_kbd_open and self.pressed_key_id is not None:
                hit = next((k for k in self._hotaru_keys if k.id == self.pressed_key_id), None)
                self.pressed_key_id = None
                if hit is not None and hit.contains(ev.col, ev.row):
                    return self._trigger_hotaru_val(hit.val)
            return None

        return None

    def _trigger_hotaru_val(self, val: str) -> str | None:
        if val == "HIDE":
            self.touch_kbd_open = False
            return None
        if val == "SYM":
            self.sym_mode = not self.sym_mode
            return None
        if val == "SHIFT":
            self.shift_on = not self.shift_on
            return None
        if val == "TAB":
            return self._apply_logical_key("tab", "")
        if val == "BKSP":
            return self._apply_logical_key("bksp", "")
        if val == "ENTER":
            return self._apply_logical_key("enter", "")
        res = self._apply_logical_key("char", val)
        if self.shift_on:
            self.shift_on = False
        return res

    def _apply_logical_key(self, kind: str, text: str) -> str | None:
        if kind == "tab":
            self.session_idx = (self.session_idx + 1) % len(self.targets)
            return None

        if kind == "clear":
            if self.focus_field == "password":
                self.password = ""
            else:
                self.username = ""
            return None

        if kind == "bksp":
            if self.focus_field == "password":
                if self.password:
                    self.password = self.password[:-1]
                else:
                    # Empty password + Backspace steps back into username!
                    self.focus_field = "username"
            else:
                self.username = self.username[:-1]
            return None

        if kind == "enter":
            if self.focus_field == "username":
                if not self.username.strip():
                    self.username = self.default_user
                self.focus_field = "password"
                return None
            return "submit"

        if kind == "char" and text:
            if self.focus_field == "username":
                if text == " ":
                    if self.username.strip():
                        self.focus_field = "password"
                elif len(self.username) < 32:
                    self.username += text
            else:
                if len(self.password) < 128:
                    self.password += text
        return None

    def trigger_auth_failure(self) -> None:
        self.auth_shake_until = time.monotonic() + 0.45
        self.password = ""

    # ------------------------------------------------------------------------
    # Terminal Lifecycle & Async Main Loop
    # ------------------------------------------------------------------------

    def _enter_stage_tty_mode(self) -> termios.error | list[Any] | None:
        saved = None
        if os.isatty(self.in_fd):
            saved = termios.tcgetattr(self.in_fd)
            tty.setraw(self.in_fd, when=termios.TCSANOW)
        os.write(self.out_fd, b"\x1b[?25l\x1b[?7l\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[2J\x1b[H")
        self.canvas.invalidate()
        return saved

    def _leave_stage_tty_mode(self, saved_termios: Any, *, clear_lower_from_row: int | None = None) -> None:
        if clear_lower_from_row is not None:
            seq = (
                f"\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?7h\x1b[?25h\x1b[0m"
                f"\x1b[{clear_lower_from_row};1H\x1b[J"
            ).encode("utf-8")
        else:
            seq = b"\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?7h\x1b[?25h\x1b[0m\x1b[2J\x1b[H"
        os.write(self.out_fd, seq)
        if saved_termios is not None and os.isatty(self.in_fd):
            try:
                termios.tcsetattr(self.in_fd, termios.TCSANOW, saved_termios)
            except termios.error:
                pass

    def _signal_bgrt_handoff_once(self) -> None:
        if self._bgrt_signaled:
            return
        self._bgrt_signaled = True
        pid_file = Path("/run/bgrt-dissolve.pid")
        if pid_file.is_file():
            try:
                pid = int(pid_file.read_text(encoding="utf-8").strip())
                if pid > 1:
                    os.kill(pid, signal.SIGTERM)
            except Exception:
                pass

    async def run(self) -> int:
        return await _run_app_loop(self)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="kmscon-stage unified boot & login TUI")
    parser.add_argument("--vt", default=os.environ.get("XDG_VTNR", "tty1"))
    parser.add_argument(
        "--config",
        type=Path,
        default=Path(os.environ.get("KMSCON_STAGE_CONFIG", "/etc/kmscon-stage.json")),
    )
    parser.add_argument("--theme-dir", type=Path, default=Path("/run/machine-theme"))
    parser.add_argument("--no-dbus", action="store_true")
    args = parser.parse_args(argv)

    cfg_data: dict[str, Any] = {}
    if args.config.is_file():
        try:
            cfg_data = json.loads(args.config.read_text(encoding="utf-8"))
        except Exception:
            pass

    vt_str = str(args.vt)
    if vt_str.isdigit():
        vt_str = f"tty{vt_str}"

    app = KmsconStageApp(
        vt_name=vt_str,
        config_data=cfg_data,
        theme_dir=args.theme_dir,
        enable_dbus=not args.no_dbus,
    )

    # Fix reader re-attachment after in-place shell returns by running clean session loop
    return asyncio.run(_run_app_loop(app))


async def _run_app_loop(app: KmsconStageApp) -> int:
    loop = asyncio.get_running_loop()
    saved_termios = app._enter_stage_tty_mode()

    try:
        loop.add_signal_handler(signal.SIGWINCH, app.handle_sigwinch)
    except (NotImplementedError, RuntimeError):
        pass

    observer: SystemdBootObserver | None = None
    if app.enable_dbus:
        def _on_lock(locked: bool) -> None:
            app.mode = "locked" if locked else "login"
            app.password = ""
            app.touch_kbd_open = False

        observer = SystemdBootObserver(
            on_change=app.apply_boot_snapshot,
            on_lock_event=_on_lock,
        )
        try:
            await observer.connect()
        except Exception:
            observer = None
            app.boot_finished = True
    else:
        app.boot_finished = True

    in_queue: asyncio.Queue[bytes] = asyncio.Queue()

    def _on_stdin() -> None:
        try:
            data = os.read(app.in_fd, 1024)
            if data:
                in_queue.put_nowait(data)
        except BlockingIOError:
            pass
        except OSError:
            app._stop = True

    loop.add_reader(app.in_fd, _on_stdin)
    leftover = ""

    try:
        while not app._stop:
            frame = app.render_frame()
            if frame:
                os.write(app.out_fd, frame)
            app._signal_bgrt_handoff_once()

            try:
                chunk = await asyncio.wait_for(in_queue.get(), timeout=1.0 / 30.0)
                text = leftover + chunk.decode("utf-8", errors="ignore")
                events, leftover = parse_ansi_input(text)
                for ev in events:
                    if app.handle_event(ev) == "submit":
                        loop.remove_reader(app.in_fd)
                        try:
                            await _handle_submit_clean(app, saved_termios)
                        finally:
                            if not app._stop:
                                loop.add_reader(app.in_fd, _on_stdin)
                        if app._stop:
                            break
            except asyncio.TimeoutError:
                pass
    finally:
        try:
            loop.remove_reader(app.in_fd)
        except Exception:
            pass
        if observer is not None:
            await observer.close()
        if not app._stop:
            app._leave_stage_tty_mode(saved_termios)
    return 0


async def _handle_submit_clean(app: KmsconStageApp, saved_termios: Any) -> None:
    user = app.username.strip() or app.default_user
    pw = app.password
    target = app.targets[app.session_idx]
    app.touch_kbd_open = False

    if target.kind == "wayland":
        try:
            with GreetdClient() as cli:
                await asyncio.to_thread(cli.authenticate_and_schedule, user, pw, target)
        except (GreetdAuthError, GreetdError):
            app.trigger_auth_failure()
            return

        app.password = ""
        app.mode = "desktop_handoff"
        app.handoff_start_t = time.monotonic()
        while True:
            now = time.monotonic()
            if now - app.handoff_start_t >= 0.90:
                break
            frame = app.render_frame(now)
            if frame:
                os.write(app.out_fd, frame)
            await asyncio.sleep(1.0 / 45.0)

        bg = app.current_bg()
        app.canvas.clear(bg)
        diff = app.canvas.render_diff()
        if diff:
            os.write(app.out_fd, diff)
        os.write(app.out_fd, b"\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?7h\x1b[0m")
        app._stop = True
        handoff_exit_outer_kmscon(oneshot_kmscon=False)
        return

    pam = InPlacePamSession(libpam_path=app.libpam_path)
    shell_row = min(app.canvas.rows - 2, max(16, 2 + app.pose_rows - 1))

    def _prepare_tty() -> None:
        app.password = ""
        top_frame = app.render_frame()
        if top_frame:
            os.write(app.out_fd, top_frame)
        app._leave_stage_tty_mode(saved_termios, clear_lower_from_row=shell_row)

    try:
        pam.run_shell_session(
            user,
            pw,
            vt_num=app.vt_num,
            shell_override=app.nushell_path,
            before_exec=_prepare_tty,
        )
    except PamAuthError:
        app.trigger_auth_failure()
        return

    app.password = ""
    app.focus_field = "password"
    app._enter_stage_tty_mode()


if __name__ == "__main__":
    raise SystemExit(main())

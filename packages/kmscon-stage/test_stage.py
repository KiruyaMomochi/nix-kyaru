#!/usr/bin/env python3
"""Automated unit & PTY integration tests for kmscon-stage (runs in Nix `doCheck`)."""

from __future__ import annotations

import asyncio
import fcntl
import json
import os
import pty
import socket
import struct
import tempfile
import termios
import threading
import time
import unittest
from pathlib import Path

import greetd_ipc as g
import stage as s


def _make_dummy_poses(cols: int = 96, rows: int = 21) -> dict:
    pose_names = [
        "closed",
        "exhale_close",
        "flinch",
        "half",
        "sleepy",
        "open",
        "peek",
        "smile",
        "worry",
        "glance_right",
        "jito",
        "wide_alert",
        "root_peek",
    ]
    data: dict = {"cols": cols, "rows": rows}
    for idx, name in enumerate(pose_names):
        grid = []
        for r in range(rows):
            row = []
            for c in range(cols):
                # Populate both center face and outer-right hair wisps (c >= 76)
                bits = ((idx + r + c) % 7) + 1 if (10 <= c <= 90 and 1 <= r <= 17) else 0
                row.append([bits, 200 if bits else 0])
            grid.append(row)
        data[name] = grid
    return data


class KmsconStageTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.theme_dir = self.root / "machine-theme"
        self.theme_dir.mkdir(parents=True)
        (self.theme_dir / "stage-poses.json").write_text(
            json.dumps(_make_dummy_poses()), encoding="utf-8"
        )
        (self.theme_dir / "current.json").write_text(
            json.dumps(
                {
                    "hostName": "lucent",
                    "primary": "#C6B3FF",
                    "accent": "#7EC4FC",
                    "palette": {
                        "light-yellow": [236, 184, 139],
                        "light-red": [245, 174, 184],
                    },
                    "rooms": {
                        f"tty{i}": {
                            "vtIndex": i,
                            "bg": [13 + i, 18, 27],
                            "fg": [220, 216, 234],
                            "c_left": [43, 203, 211],
                            "c_mid": [82, 203, 240],
                            "c_right": [105, 184, 250],
                            "vt_col": [75, 190, 225],
                            "dim_col": [49, 108, 127],
                            "login_col": [144, 192, 209],
                        }
                        for i in range(1, 7)
                    },
                }
            ),
            encoding="utf-8",
        )

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_pty_render_and_oled_battery_black(self) -> None:
        master_fd, slave_fd = pty.openpty()
        try:
            fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 136, 0, 0))

            # Fake sysfs power_supply: initially on Mains (AC online = 1)
            pwr = self.root / "power_supply"
            (pwr / "AC").mkdir(parents=True)
            (pwr / "AC" / "type").write_text("Mains\n")
            (pwr / "AC" / "online").write_text("1\n")
            (pwr / "BAT0").mkdir(parents=True)
            (pwr / "BAT0" / "type").write_text("Battery\n")
            (pwr / "BAT0" / "status").write_text("Charging\n")

            app = s.KmsconStageApp(
                vt_name="tty1",
                config_data={"hostName": "lucent", "user": "kyaru", "oledBatteryBlack": True},
                theme_dir=self.theme_dir,
                sysfs_power=pwr,
                tty_in_fd=slave_fd,
                tty_out_fd=slave_fd,
                enable_dbus=False,
            )
            app.boot_finished = True

            # Cold start on AC (without bgrt-dissolve hold): starts at `#000000`,
            # breathes halfway at t0 + 0.45s, and settles at `#0e121b` by t0 + 1.0s!
            f0 = app.render_frame(app.t0 + 0.0).decode("utf-8")
            self.assertIn("\x1b]11;#000000\x07", f0)
            f_half = app.render_frame(app.t0 + 0.45).decode("utf-8")
            mid_up = app.current_bg(app.t0 + 0.45)
            self.assertTrue(0 < mid_up[0] < 14 and 0 < mid_up[1] < 18 and 0 < mid_up[2] < 27)
            self.assertIn(f"\x1b]11;#{mid_up[0]:02x}{mid_up[1]:02x}{mid_up[2]:02x}\x07", f_half)

            f1 = app.render_frame(app.t0 + 1.0)
            decoded1 = f1.decode("utf-8")
            self.assertIn("\x1b]11;#0e121b\x07", decoded1)
            self.assertIn("lucent", decoded1)
            self.assertIn("kyaru", decoded1)

            # Identical timestamp/state: differential buffer emits 0 bytes!
            f2 = app.render_frame(app.t0 + 1.0)
            self.assertEqual(f2, b"")

            # Unplug AC at t_unplug -> frame at t_unplug detects unplug & starts 0.9s curve,
            # halfway at t_unplug + 0.45s hits mid-fade, and settles at `#000000` by +0.95s!
            t_unplug = app.t0 + 2.0
            (pwr / "AC" / "online").write_text("0\n")
            (pwr / "BAT0" / "status").write_text("Discharging\n")
            app.render_frame(t_unplug)
            f_dim_mid = app.render_frame(t_unplug + 0.45).decode("utf-8")
            mid_dn = app.current_bg(t_unplug + 0.45)
            self.assertTrue(0 < mid_dn[0] < 14 and 0 < mid_dn[1] < 18 and 0 < mid_dn[2] < 27)
            self.assertIn(f"\x1b]11;#{mid_dn[0]:02x}{mid_dn[1]:02x}{mid_dn[2]:02x}\x07", f_dim_mid)

            f_dim_done = app.render_frame(t_unplug + 0.95).decode("utf-8")
            self.assertEqual(app.current_bg(t_unplug + 0.95), (0, 0, 0))
            self.assertIn("\x1b]11;#000000\x07", f_dim_done)
            self.assertIn("48;2;0;0;0", f_dim_done)
        finally:
            os.close(master_fd)
            os.close(slave_fd)

    def test_root_easter_egg_and_password_eyes(self) -> None:
        app = s.KmsconStageApp(
            vt_name="tty1",
            config_data={"user": "kyaru"},
            theme_dir=self.theme_dir,
            enable_dbus=False,
        )
        app.boot_finished = True
        t_awake = app.t0 + 1.0

        # Awake idle -> open eyes
        pose, dip, _ = app.pick_pose_and_offset(t_awake)
        self.assertEqual((pose, dip), ("open", 0))

        # Typing kyaru's password -> polite closed eyes ("no peeking!")
        for ev in s.parse_ansi_input("s")[0]:
            app.handle_event(ev)
        self.assertEqual(app.password, "s")
        self.assertEqual(app.pick_pose_and_offset(t_awake)[0], "closed")

        # Backspace clears password -> eyes open again; second Backspace steps into username!
        for ev in s.parse_ansi_input("\x7f\x7f")[0]:
            app.handle_event(ev)
        self.assertEqual(app.password, "")
        self.assertEqual(app.focus_field, "username")

        # Clear `kyaru` and type `root` -> `wide_alert`!
        for ev in s.parse_ansi_input("\x15root")[0]:
            app.handle_event(ev)
        self.assertEqual(app.username, "root")
        self.assertEqual(app.pick_pose_and_offset(t_awake)[0], "wide_alert")

        # Press Enter to focus password, then type char -> `root_peek`!
        for ev in s.parse_ansi_input("\rx")[0]:
            app.handle_event(ev)
        self.assertEqual(app.focus_field, "password")
        self.assertEqual(app.password, "x")
        self.assertEqual(app.pick_pose_and_offset(t_awake)[0], "root_peek")

    def test_boot_stall_exhale_and_jito_rim_light(self) -> None:
        app = s.KmsconStageApp(
            vt_name="tty1",
            config_data={"user": "kyaru"},
            theme_dir=self.theme_dir,
            enable_dbus=False,
        )
        now = time.monotonic()

        # 1. Slow activating service (`iwd` stalling 2.3s) -> `worry`
        u_iwd = g.TrackedUnit(
            name="iwd.service",
            description="Wireless service",
            active_state="activating",
            sub_state="start",
            object_path="/org/freedesktop/systemd1/unit/iwd",
            started_monotonic_usec=int((now - 2.3) * 1_000_000),
        )
        snap_stall = g.BootStateSnapshot(
            system_state="starting",
            progress=0.6,
            n_jobs=3,
            boot_finished=False,
            userspace_monotonic_usec=int((now - 3.0) * 1_000_000),
            finish_monotonic_usec=0,
            activating={"iwd.service": u_iwd},
            failed={},
        )
        app.apply_boot_snapshot(snap_stall)
        self.assertEqual(app.pick_pose_and_offset(time.monotonic())[0], "worry")

        # 2. `iwd` finishes -> `exhale_close` with 1-row downward sigh dip, followed by `smile`!
        snap_ok = g.BootStateSnapshot(
            system_state="running",
            progress=1.0,
            n_jobs=0,
            boot_finished=True,
            userspace_monotonic_usec=int((now - 3.5) * 1_000_000),
            finish_monotonic_usec=int(now * 1_000_000),
            activating={},
            failed={},
        )
        app.apply_boot_snapshot(snap_ok)
        pose_sigh, dip_sigh, _ = app.pick_pose_and_offset(time.monotonic() + 0.1)
        self.assertEqual((pose_sigh, dip_sigh), ("exhale_close", 1))
        pose_smile, dip_smile, _ = app.pick_pose_and_offset(time.monotonic() + 0.65)
        self.assertEqual((pose_smile, dip_smile), ("smile", 0))

        # 3. Two services fail -> `jito` + connected exception tree + rim light!
        f1 = g.TrackedUnit(
            name="onedrive.mount",
            description="OneDrive",
            active_state="failed",
            sub_state="failed",
            object_path="/unit/1",
            result="exit-code",
            exit_status=1,
        )
        f2 = g.TrackedUnit(
            name="backup.service",
            description="Backup",
            active_state="failed",
            sub_state="failed",
            object_path="/unit/2",
            result="exit-code",
            exit_status=2,
        )
        snap_fail2 = g.BootStateSnapshot(
            system_state="degraded",
            progress=1.0,
            n_jobs=0,
            boot_finished=True,
            userspace_monotonic_usec=1000,
            finish_monotonic_usec=2000,
            activating={},
            failed={"onedrive.mount": f1, "backup.service": f2},
        )
        app.apply_boot_snapshot(snap_fail2)
        self.assertEqual(app.pick_pose_and_offset(time.monotonic() + 0.2)[0], "jito")

        rendered = app.render_frame(time.monotonic() + 0.2).decode("utf-8")
        self.assertIn("multi-user.target", rendered)
        self.assertIn("├─", rendered)
        self.assertIn("╰─", rendered)
        self.assertIn("[1]", rendered)
        self.assertIn("[2]", rendered)

    def test_sgr_hotaru_drag_and_slide_cancel(self) -> None:
        app = s.KmsconStageApp(
            vt_name="tty2",
            config_data={"user": "kyaru"},
            theme_dir=self.theme_dir,
            enable_dbus=False,
        )
        app.boot_finished = True
        app.render_frame(app.t0 + 1.0)
        self.assertFalse(app.touch_kbd_open)

        # Tap empty screen -> opens full-width hotaru keyboard
        for ev in s.parse_ansi_input("\x1b[<0;20;10M\x1b[<0;20;10m")[0]:
            app.handle_event(ev)
        self.assertTrue(app.touch_kbd_open)
        app.render_frame(app.t0 + 1.1)

        q_key = next(k for k in app._hotaru_keys if k.val == "q")
        w_key = next(k for k in app._hotaru_keys if k.val == "w")

        # 1) Press on 'q', drag onto 'w', release on 'w' -> types 'w'!
        seq_drag = (
            f"\x1b[<0;{q_key.col + 1};{q_key.row + 1}M"
            f"\x1b[<32;{w_key.col + 1};{w_key.row + 1}M"
            f"\x1b[<0;{w_key.col + 1};{w_key.row + 1}m"
        )
        for ev in s.parse_ansi_input(seq_drag)[0]:
            app.handle_event(ev)
        self.assertEqual(app.password, "w")

        # 2) Press on 'q', drag outside keyboard (row 3), release -> cancels input!
        seq_cancel = (
            f"\x1b[<0;{q_key.col + 1};{q_key.row + 1}M"
            f"\x1b[<32;10;3M"
            f"\x1b[<0;10;3m"
        )
        for ev in s.parse_ansi_input(seq_cancel)[0]:
            app.handle_event(ev)
        self.assertEqual(app.password, "w")

        # 3) Physical keypress dismisses touch keyboard automatically!
        for ev in s.parse_ansi_input("k")[0]:
            app.handle_event(ev)
        self.assertFalse(app.touch_kbd_open)
        self.assertEqual(app.password, "wk")

    def test_greetd_ipc_mock_handshake(self) -> None:
        desktop = self.root / "hyprland-uwsm.desktop"
        desktop.write_text(
            "[Desktop Entry]\n"
            "Name=Hyprland (uwsm)\n"
            "Exec=/run/current-system/sw/bin/uwsm start -e -D Hyprland hyprland.desktop\n"
            "DesktopNames=Hyprland\n",
            encoding="utf-8",
        )
        target = g.load_wayland_desktop_session(desktop, key="hyprland")
        self.assertIn("XDG_SESSION_TYPE=wayland", target.env)
        self.assertIn("XDG_CURRENT_DESKTOP=Hyprland", target.env)

        sock_path = str(self.root / "greetd.sock")
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(sock_path)
        srv.listen(1)
        seen = []

        def _srv() -> None:
            conn, _ = srv.accept()
            with conn:
                for reply in (
                    {"type": "auth_message", "auth_message_type": "secret", "auth_message": "Password:"},
                    {"type": "success"},
                    {"type": "success"},
                ):
                    (ln,) = struct.unpack("=I", conn.recv(4))
                    seen.append(json.loads(conn.recv(ln).decode()))
                    raw = json.dumps(reply).encode()
                    conn.sendall(struct.pack("=I", len(raw)) + raw)

        th = threading.Thread(target=_srv, daemon=True)
        th.start()
        with g.GreetdClient(sock_path) as cli:
            cli.authenticate_and_schedule("kyaru", "pw123", target)
        th.join(timeout=2)
        srv.close()
        self.assertEqual(seen[0], {"type": "create_session", "username": "kyaru"})
        self.assertEqual(seen[1], {"type": "post_auth_message_response", "response": "pw123"})
        self.assertEqual(seen[2]["type"], "start_session")


if __name__ == "__main__":
    unittest.main(verbosity=2)

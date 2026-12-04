pub mod common;
pub mod constellation;
pub mod dissolve;
pub mod greetd;
pub mod pam;
pub mod sdbus;
pub mod stage;

#[cfg(test)]
mod tests {
    use crate::common::{compute_kmscon_geom, lerp_rgb, parse_kmscon_conf, Rgb};
    use crate::dissolve::{
        blit_to_drm_fb, build_boot_particles, build_dest_dots, build_shutdown_particles,
        extract_fb_logo, load_bmp_from_bytes, load_captured_splash, map_touch_to_logical,
        pack_xrgb, render_boot_frame, render_shutdown_frame, render_shutdown_wait_frame,
        resolve_bgrt_logical_offsets, resolve_boot_bgrt_source, run_cli, save_captured_splash,
        BmpImage, DissolveConfig, PanelOrient, ShutdownWaitVisual,
    };
    use crate::greetd::{load_wayland_desktop_session, GreetdClient};
    use crate::pam::{drain_pam_envlist, finalize_child_env, prepare_pam_env_vars};
    use crate::sdbus::{
        is_ignored_shutdown_unit, is_protected_mount_path, unescape_systemd_mount_unit,
        BootStateSnapshot, PowerAction, TrackedUnit,
    };
    use crate::stage::{
        parse_ansi_input, FocusField, KmsconStageApp, StageConfig, StageMode,
    };
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::fs;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "kmscon_stage_test_{}_{}_{}",
                prefix,
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_dummy_theme_and_poses(theme_dir: &Path) {
        fs::create_dir_all(theme_dir.join("kmscon/tty1")).unwrap();
        fs::write(
            theme_dir.join("kmscon/tty1/kmscon.conf"),
            "font-size=24\npadding=12\n",
        )
        .unwrap();

        let pose_names = [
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
        ];
        let cols = 96usize;
        let rows = 21usize;
        let mut poses_map = serde_json::Map::new();
        poses_map.insert("cols".to_string(), json!(cols));
        poses_map.insert("rows".to_string(), json!(rows));

        for (idx, name) in pose_names.iter().enumerate() {
            let mut grid = Vec::with_capacity(rows);
            for r in 0..rows {
                let mut row_arr = Vec::with_capacity(cols);
                for c in 0..cols {
                    let bits = if (10..=90).contains(&c) && (1..=17).contains(&r) {
                        (((idx + r + c) % 7) + 1) as u8
                    } else {
                        0
                    };
                    let br = if bits > 0 { 200u8 } else { 0u8 };
                    row_arr.push(json!([bits, br]));
                }
                grid.push(Value::Array(row_arr));
            }
            poses_map.insert((*name).to_string(), Value::Array(grid));
        }
        fs::write(
            theme_dir.join("stage-poses.json"),
            serde_json::to_vec(&Value::Object(poses_map)).unwrap(),
        )
        .unwrap();

        let mut rooms = serde_json::Map::new();
        for i in 1..=6 {
            rooms.insert(
                format!("tty{i}"),
                json!({
                    "vtIndex": i,
                    "bg": [13 + i, 18, 27],
                    "fg": [220, 216, 234],
                    "c_left": [43, 203, 211],
                    "c_mid": [82, 203, 240],
                    "c_right": [105, 184, 250],
                    "vt_col": [75, 190, 225],
                    "dim_col": [49, 108, 127],
                    "login_col": [144, 192, 209],
                }),
            );
        }

        let current = json!({
            "hostName": "lucent",
            "primary": "#C6B3FF",
            "accent": "#7EC4FC",
            "palette": {
                "light-yellow": [236, 184, 139],
                "light-red": [245, 174, 184],
            },
            "rooms": rooms,
        });
        fs::write(
            theme_dir.join("current.json"),
            serde_json::to_vec(&current).unwrap(),
        )
        .unwrap();
    }

    fn make_24bpp_bmp(w: u32, h: u32, px_fn: impl Fn(u32, u32) -> Rgb) -> Vec<u8> {
        let stride = ((w as usize * 3 + 3) / 4) * 4;
        let data_size = stride * h as usize;
        let file_size = 54 + data_size;
        let mut out = vec![0u8; file_size];
        out[0] = b'B';
        out[1] = b'M';
        out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
        out[10..14].copy_from_slice(&54u32.to_le_bytes());
        out[14..18].copy_from_slice(&40u32.to_le_bytes());
        out[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        out[22..26].copy_from_slice(&(h as i32).to_le_bytes());
        out[26..28].copy_from_slice(&1u16.to_le_bytes());
        out[28..30].copy_from_slice(&24u16.to_le_bytes());
        for y in 0..h {
            let bmp_row = (h - 1 - y) as usize;
            let row_off = 54 + bmp_row * stride;
            for x in 0..w {
                let (r, g, b) = px_fn(x, y);
                let off = row_off + x as usize * 3;
                out[off] = b;
                out[off + 1] = g;
                out[off + 2] = r;
            }
        }
        out
    }

    #[test]
    fn test_pty_render_battery_indicator_and_oled_black() {
        let tmp = TempDir::new("pty");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);

        let pwr = tmp.path().join("power_supply");
        fs::create_dir_all(pwr.join("AC")).unwrap();
        fs::write(pwr.join("AC/type"), "Mains\n").unwrap();
        fs::write(pwr.join("AC/online"), "1\n").unwrap();
        fs::create_dir_all(pwr.join("BAT0")).unwrap();
        fs::write(pwr.join("BAT0/type"), "Battery\n").unwrap();
        fs::write(pwr.join("BAT0/status"), "Charging\n").unwrap();
        fs::write(pwr.join("BAT0/capacity"), "91\n").unwrap();

        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        unsafe {
            #[repr(C)]
            struct Winsize {
                ws_row: u16,
                ws_col: u16,
                ws_xpixel: u16,
                ws_ypixel: u16,
            }
            let mut ws = Winsize {
                ws_row: 40,
                ws_col: 136,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            assert_eq!(
                libc::openpty(
                    &mut master_fd,
                    &mut slave_fd,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut ws as *mut Winsize as *mut libc::winsize
                ),
                0
            );
        }

        let no_bgrt_pid = tmp.path().join("nonexistent.pid");
        let mut app = KmsconStageApp::new_with_bgrt_pid(
            "tty1",
            StageConfig {
                host_name: Some("lucent".to_string()),
                user: Some("kyaru".to_string()),
                oled_battery_black: true,
                ..Default::default()
            },
            theme_dir,
            pwr.clone(),
            no_bgrt_pid,
            slave_fd,
            slave_fd,
            false,
        );
        app.boot_finished = true;

        // Cold AC start: begins at #000000 + emits OSC 777 chord + shows +91% charging indicator, NO middle dot!
        let f0 = String::from_utf8(app.render_frame(Some(app.t0))).unwrap();
        assert!(f0.contains("\x1b]11;#000000\x07"));
        assert!(f0.contains("\x1b]777;chord=#2bcbd3,#52cbf0,#69b8fa\x07"));
        assert!(f0.contains("+91%"));
        assert!(!f0.contains('·'), "VT bar must not render middle dot");

        let f_half = String::from_utf8(app.render_frame(Some(app.t0 + 0.45))).unwrap();
        let mid_up = app.current_bg(Some(app.t0 + 0.45));
        assert!(mid_up.0 > 0 && mid_up.0 < 14 && mid_up.1 > 0 && mid_up.1 < 18);
        assert!(f_half.contains(&format!(
            "\x1b]11;#{:02x}{:02x}{:02x}\x07",
            mid_up.0, mid_up.1, mid_up.2
        )));

        let f1 = String::from_utf8(app.render_frame(Some(app.t0 + 1.0))).unwrap();
        assert!(f1.contains("\x1b]11;#0e121b\x07"));
        assert!(f1.contains("lucent"));
        assert!(f1.contains("kyaru"));

        // Identical timestamp/state -> differential buffer emits 0 bytes!
        let f2 = app.render_frame(Some(app.t0 + 1.0));
        assert!(f2.is_empty());

        // Unplug AC & drop battery to 18% -> fades to #000000 and renders `18%` in err_coral!
        let t_unplug = app.t0 + 2.0;
        fs::write(pwr.join("AC/online"), "0\n").unwrap();
        fs::write(pwr.join("BAT0/status"), "Discharging\n").unwrap();
        fs::write(pwr.join("BAT0/capacity"), "18\n").unwrap();
        app.render_frame(Some(t_unplug));
        let f_done = String::from_utf8(app.render_frame(Some(t_unplug + 0.95))).unwrap();
        assert_eq!(app.current_bg(Some(t_unplug + 0.95)), (0, 0, 0));
        assert!(f_done.contains("\x1b]11;#000000\x07"));
        assert!(f_done.contains("18%"));
        assert!(!f_done.contains("+18%"));
        // err_coral from current.json is (245, 174, 184)
        assert!(f_done.contains("38;2;245;174;184"));

        unsafe {
            libc::close(master_fd);
            libc::close(slave_fd);
        }
    }

    #[test]
    fn test_vtlock_theater_dimming_and_osc777_keyboard() {
        let tmp = TempDir::new("vtlock");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);

        // Empty power_supply -> desktop host with no battery indicator
        let empty_pwr = tmp.path().join("empty_pwr");
        fs::create_dir_all(&empty_pwr).unwrap();

        let mut app = KmsconStageApp::new_with_bgrt_pid(
            "tty1",
            StageConfig {
                user: Some("kyaru".to_string()),
                ..Default::default()
            },
            theme_dir,
            empty_pwr,
            tmp.path().join("no.pid"),
            -1,
            -1,
            false,
        );
        app.boot_finished = true;
        let t_ready = app.t0 + 1.2;

        let init_frame = String::from_utf8(app.render_frame(Some(t_ready))).unwrap();
        assert!(!init_frame.contains('%'), "No battery indicator on desktop host");

        // Tapping Row 0 VT 2 pill switches VT when unlocked and does NOT emit kbd=on
        let (vt_tap, _) = parse_ansi_input("\x1b[<0;6;1M\x1b[<0;6;1m");
        for ev in &vt_tap {
            app.handle_event(ev);
        }
        assert_eq!(app.last_switched_vt, Some(2));
        let after_vt_tap = String::from_utf8(app.render_frame(Some(t_ready))).unwrap();
        assert!(!after_vt_tap.contains("kbd=on"));

        // Tapping open stage emits `\x1b]777;kbd=on\x07`!
        let (stage_tap, _) = parse_ansi_input("\x1b[<0;20;10M\x1b[<0;20;10m");
        for ev in &stage_tap {
            app.handle_event(ev);
        }
        let after_stage_tap = String::from_utf8(app.render_frame(Some(t_ready))).unwrap();
        assert!(after_stage_tap.contains("\x1b]777;kbd=on\x07"));

        // Typing password char -> locks VT switching (`vtlock=1`), dims inactive VTs to 22%, closes eyes!
        let (key_s, _) = parse_ansi_input("s");
        for ev in &key_s {
            app.handle_event(ev);
        }
        assert!(app.is_vt_locked());
        // Tapping Row 0 VT 3 pill while locked MUST be ignored!
        let (vt3_tap, _) = parse_ansi_input("\x1b[<0;9;1M\x1b[<0;9;1m");
        for ev in &vt3_tap {
            app.handle_event(ev);
        }
        assert_eq!(app.last_switched_vt, Some(2));
        assert_eq!(app.pick_pose_and_offset(t_ready).0, "closed");
        let locked_frame = String::from_utf8(app.render_frame(Some(t_ready))).unwrap();
        assert!(locked_frame.contains("\x1b]777;vtlock=1\x07"));
        let room = app.room_for_vt(1);
        let dimmed = lerp_rgb(room.bg, room.dim_col, 0.22);
        assert!(locked_frame.contains(&format!("38;2;{};{};{}", dimmed.0, dimmed.1, dimmed.2)));

        // Backspace clears password -> immediately emits `vtlock=0` and restores normal dim_col!
        let (bksp, _) = parse_ansi_input("\x7f\x7f");
        for ev in &bksp {
            app.handle_event(ev);
        }
        assert!(!app.is_vt_locked());
        assert_eq!(app.focus_field, FocusField::Username);
        let unlocked_frame = String::from_utf8(app.render_frame(Some(t_ready))).unwrap();
        assert!(unlocked_frame.contains("\x1b]777;vtlock=0\x07"));

        // `root` easter egg: `wide_alert` on username `root`, `root_peek` when typing root's password!
        let (root_seq, _) = parse_ansi_input("\x15root");
        for ev in &root_seq {
            app.handle_event(ev);
        }
        assert_eq!(app.username, "root");
        assert_eq!(app.pick_pose_and_offset(t_ready).0, "wide_alert");

        let (root_pw, _) = parse_ansi_input("\rx");
        for ev in &root_pw {
            app.handle_event(ev);
        }
        assert_eq!(app.focus_field, FocusField::Password);
        assert_eq!(app.password, "x");
        assert_eq!(app.pick_pose_and_offset(t_ready).0, "root_peek");

        // Logind lock mode -> `vtlock=1` + `kbd=off`
        app.password.clear();
        app.render_frame(Some(t_ready));
        app.set_lock_mode(true);
        assert_eq!(app.mode, StageMode::Locked);
        assert!(app.is_vt_locked());
        let lock_screen = String::from_utf8(app.render_frame(Some(t_ready))).unwrap();
        assert!(lock_screen.contains("\x1b]777;kbd=off\x07"));
        assert!(lock_screen.contains("\x1b]777;vtlock=1\x07"));
    }

    #[test]
    fn test_boot_stall_exhale_and_jito_exception_tree() {
        let tmp = TempDir::new("choreo");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);

        let mut app = KmsconStageApp::new_with_bgrt_pid(
            "tty1",
            StageConfig::default(),
            theme_dir,
            tmp.path().join("no_pwr"),
            tmp.path().join("no.pid"),
            -1,
            -1,
            false,
        );
        let now = crate::common::monotonic_sec();

        let mut act = HashMap::new();
        act.insert(
            "iwd.service".to_string(),
            TrackedUnit {
                name: "iwd.service".to_string(),
                description: "Wireless".to_string(),
                active_state: "activating".to_string(),
                sub_state: "start".to_string(),
                object_path: "/unit/iwd".to_string(),
                started_monotonic_usec: ((now - 2.3) * 1_000_000.0) as u64,
                changed_monotonic_usec: 0,
                result: String::new(),
                exit_status: None,
                wanted_by: vec!["multi-user.target".to_string()],
            },
        );
        app.apply_boot_snapshot(&BootStateSnapshot {
            system_state: "starting".to_string(),
            progress: 0.6,
            n_jobs: 2,
            boot_finished: false,
            userspace_monotonic_usec: ((now - 3.0) * 1_000_000.0) as u64,
            finish_monotonic_usec: 0,
            activating: act,
            failed: HashMap::new(),
        });
        assert_eq!(
            app.pick_pose_and_offset(crate::common::monotonic_sec()).0,
            "worry"
        );

        // Stall resolves -> `exhale_close` with 1-row dip, then `smile`!
        app.apply_boot_snapshot(&BootStateSnapshot {
            system_state: "running".to_string(),
            progress: 1.0,
            n_jobs: 0,
            boot_finished: true,
            userspace_monotonic_usec: ((now - 3.5) * 1_000_000.0) as u64,
            finish_monotonic_usec: (now * 1_000_000.0) as u64,
            activating: HashMap::new(),
            failed: HashMap::new(),
        });
        let t_after = crate::common::monotonic_sec();
        assert_eq!(
            app.pick_pose_and_offset(t_after + 0.1),
            ("exhale_close", 1, false)
        );
        assert_eq!(app.pick_pose_and_offset(t_after + 0.65), ("smile", 0, false));

        // Two failures -> `jito` + connected exception tree (`│`, `├─`, `╰─`)
        let mut failed = HashMap::new();
        for (n, code) in [("onedrive.mount", 1), ("backup.service", 2)] {
            failed.insert(
                n.to_string(),
                TrackedUnit {
                    name: n.to_string(),
                    description: n.to_string(),
                    active_state: "failed".to_string(),
                    sub_state: "failed".to_string(),
                    object_path: format!("/unit/{n}"),
                    started_monotonic_usec: 0,
                    changed_monotonic_usec: 0,
                    result: "exit-code".to_string(),
                    exit_status: Some(code),
                    wanted_by: Vec::new(),
                },
            );
        }
        app.apply_boot_snapshot(&BootStateSnapshot {
            system_state: "degraded".to_string(),
            progress: 1.0,
            n_jobs: 0,
            boot_finished: true,
            userspace_monotonic_usec: 1000,
            finish_monotonic_usec: 2000,
            activating: HashMap::new(),
            failed,
        });
        let t_fail = crate::common::monotonic_sec() + 0.2;
        assert_eq!(app.pick_pose_and_offset(t_fail).0, "jito");
        let rendered = String::from_utf8(app.render_frame(Some(t_fail))).unwrap();
        assert!(rendered.contains("multi-user.target"));
        assert!(rendered.contains("│"));
        assert!(rendered.contains("├─"));
        assert!(rendered.contains("╰─"));
        assert!(rendered.contains("[1]"));
        assert!(rendered.contains("[2]"));
    }

    #[test]
    fn test_pam_getenvlist_c_heap_free_no_crash() {
        unsafe {
            let arr =
                libc::calloc(4, std::mem::size_of::<*mut libc::c_char>()) as *mut *mut libc::c_char;
            assert!(!arr.is_null());
            *arr.add(0) = libc::strdup(c"USER=kyaru".as_ptr());
            *arr.add(1) = libc::strdup(c"XDG_VTNR=2".as_ptr());
            *arr.add(2) = libc::strdup(c"SHELL=/run/current-system/sw/bin/nu".as_ptr());
            *arr.add(3) = ptr::null_mut();

            let map = drain_pam_envlist(arr);
            assert_eq!(map.get("USER").map(|s| s.as_str()), Some("kyaru"));
            assert_eq!(map.get("XDG_VTNR").map(|s| s.as_str()), Some("2"));
            assert_eq!(
                map.get("SHELL").map(|s| s.as_str()),
                Some("/run/current-system/sw/bin/nu")
            );
        }
    }

    #[test]
    fn test_greetd_ipc_mock_handshake() {
        let tmp = TempDir::new("greetd");
        let desktop = tmp.path().join("hyprland-uwsm.desktop");
        fs::write(
            &desktop,
            "[Desktop Entry]\n\
             Name=Hyprland (uwsm)\n\
             Exec=/run/current-system/sw/bin/uwsm start -e -D Hyprland hyprland.desktop %f\n\
             DesktopNames=Hyprland;\n",
        )
        .unwrap();
        let target = load_wayland_desktop_session(&desktop, Some("hyprland"), None).unwrap();
        assert!(target.env.contains(&"XDG_SESSION_TYPE=wayland".to_string()));
        assert!(target.env.contains(&"XDG_CURRENT_DESKTOP=Hyprland".to_string()));
        assert!(target.cmd.iter().any(|s| s == "hyprland.desktop"));
        assert!(
            target.cmd.first().map(|s| s.ends_with("systemd-cat")).unwrap_or(false)
                || target.cmd.iter().any(|s| s == ">/dev/null"),
            "Wayland session must redirect stdout/stderr via systemd-cat or /dev/null: {:?}",
            target.cmd
        );

        // Verify greetd's unquoted `cmd.join(" ")` inside `/bin/sh -c "exec ..."` parses cleanly
        for cmd in [
            crate::greetd::wrap_wayland_quiet_cmd_with(
                vec![
                    "/nix/store/x/plasma-dbus-run-session-if-needed".to_string(),
                    "/nix/store/x/startplasma-wayland".to_string(),
                    "arg with space & 'quote'".to_string(),
                ],
                Some("/run/current-system/sw/bin/systemd-cat"),
            ),
            crate::greetd::wrap_wayland_quiet_cmd_with(
                vec!["/nix/store/x/startplasma-wayland".to_string()],
                None,
            ),
        ] {
            let joined = format!("exec {}", cmd.join(" "));
            let status = std::process::Command::new("/bin/sh")
                .args(["-n", "-c", &joined])
                .status()
                .expect("spawn /bin/sh -n");
            assert!(status.success(), "greetd shell command failed syntax check: {joined}");
        }

        let sock_path = tmp.path().join("greetd.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            for reply in [
                json!({"type": "auth_message", "auth_message_type": "secret", "auth_message": "Password:"}),
                json!({"type": "success"}),
                json!({"type": "success"}),
            ] {
                let mut hdr = [0u8; 4];
                conn.read_exact(&mut hdr).unwrap();
                let ln = u32::from_ne_bytes(hdr) as usize;
                let mut buf = vec![0u8; ln];
                conn.read_exact(&mut buf).unwrap();
                let req: Value = serde_json::from_slice(&buf).unwrap();
                seen.push(req);

                let out = serde_json::to_vec(&reply).unwrap();
                conn.write_all(&(out.len() as u32).to_ne_bytes()).unwrap();
                conn.write_all(&out).unwrap();
            }
            seen
        });

        let mut cli = GreetdClient::connect(sock_path.to_str()).unwrap();
        cli.authenticate_and_schedule("kyaru", "pw123", &target)
            .unwrap();
        let seen = srv.join().unwrap();
        assert_eq!(seen[0], json!({"type": "create_session", "username": "kyaru"}));
        assert_eq!(
            seen[1],
            json!({"type": "post_auth_message_response", "response": "pw123"})
        );
        assert_eq!(seen[2]["type"], json!("start_session"));
    }

    #[test]
    fn test_bgrt_zero_pixel_jump_all_orientations_and_bezier_dissolve() {
        let tmp = TempDir::new("dissolve");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);

        // Verify cell geometry matches saren (font-size=32 -> 14x32) and lucent (font-size=24 -> 11x24)
        let hints_lucent = parse_kmscon_conf(&theme_dir.join("kmscon/tty1/kmscon.conf"));
        let geom_lucent = compute_kmscon_geom(1600, 1000, hints_lucent);
        assert_eq!((geom_lucent.fw, geom_lucent.fh), (11, 24));

        fs::write(
            theme_dir.join("kmscon/tty1/kmscon.conf"),
            "font-size=32\npadding=4\n",
        )
        .unwrap();
        let hints_saren = parse_kmscon_conf(&theme_dir.join("kmscon/tty1/kmscon.conf"));
        let geom_saren = compute_kmscon_geom(2560, 1600, hints_saren);
        assert_eq!((geom_saren.fw, geom_saren.fh), (14, 32));

        // 1) Prove upright BGRT 0-pixel jump at p=0.0 across Normal, UpsideDown, Right, Left
        //    for both logical-offset firmwares (like GPD Pocket 4 `saren`) and physical-offset firmwares!
        let up_bmp_bytes = make_24bpp_bmp(36, 24, |x, y| {
            ((x * 6 + 40) as u8, (y * 9 + 20) as u8, ((x + y) * 4 + 15) as u8)
        });
        let up_bmp = load_bmp_from_bytes(&up_bmp_bytes).unwrap();

        for (orient, pw, ph, bgrt_status) in [
            (PanelOrient::Normal, 256u32, 160u32, 1i32),
            (PanelOrient::UpsideDown, 256u32, 160u32, 5i32),
            (PanelOrient::Right, 160u32, 256u32, 7i32),
            (PanelOrient::Left, 160u32, 256u32, 3i32),
        ] {
            let (lw, lh) = if orient.is_rotated_90() {
                (ph, pw)
            } else {
                (pw, ph)
            };
            let true_lx = (lw as i32 - up_bmp.width as i32) / 2; // 110 in 256
            let true_ly = 49i32; // upper-half golden ratio in 160

            // Expected physical framebuffer when firmware blits upright `up_bmp` at `(true_lx, true_ly)` rotated by `orient`
            let mut expected_gop = vec![0u8; (pw * ph * 4) as usize];
            for by in 0..up_bmp.height {
                for bx in 0..up_bmp.width {
                    let lx = (true_lx as u32 + bx) as usize;
                    let ly = (true_ly as u32 + by) as usize;
                    let (px, py) = match orient {
                        PanelOrient::Normal | PanelOrient::Auto => (lx, ly),
                        PanelOrient::UpsideDown => {
                            (pw as usize - 1 - lx, ph as usize - 1 - ly)
                        }
                        PanelOrient::Right => (pw as usize - 1 - ly, lx),
                        PanelOrient::Left => (ly, ph as usize - 1 - lx),
                    };
                    let c = up_bmp.pixels[(by * up_bmp.width + bx) as usize];
                    let off = (py * pw as usize + px) * 4;
                    expected_gop[off..off + 4]
                        .copy_from_slice(&pack_xrgb(c.0, c.1, c.2).to_ne_bytes());
                }
            }

            // Case A: Firmware reports logical upright offsets (like GPD Pocket 4)
            let (lx_a, ly_a) = resolve_bgrt_logical_offsets(
                up_bmp.width,
                up_bmp.height,
                Some(true_lx),
                Some(true_ly),
                pw,
                ph,
                orient,
                bgrt_status,
            );
            assert_eq!((lx_a, ly_a), (true_lx, true_ly), "logical offset detection failed for {orient:?}");

            // Case B: Firmware reports rotated physical framebuffer top-left offsets
            let (phys_x, phys_y) = match orient {
                PanelOrient::Normal | PanelOrient::Auto => (true_lx, true_ly),
                PanelOrient::UpsideDown => (
                    pw as i32 - true_lx - up_bmp.width as i32,
                    ph as i32 - true_ly - up_bmp.height as i32,
                ),
                PanelOrient::Right => (pw as i32 - true_ly - up_bmp.height as i32, true_lx),
                PanelOrient::Left => (true_ly, ph as i32 - true_lx - up_bmp.width as i32),
            };
            let (lx_b, ly_b) = resolve_bgrt_logical_offsets(
                up_bmp.width,
                up_bmp.height,
                Some(phys_x),
                Some(phys_y),
                pw,
                ph,
                orient,
                bgrt_status,
            );
            assert_eq!((lx_b, ly_b), (true_lx, true_ly), "physical offset detection failed for {orient:?}");

            let mut canvas = vec![0u32; (lw * lh) as usize];
            render_boot_frame(
                &mut canvas,
                lw,
                lh,
                &crate::common::RoomPalette::default(),
                2.0,
                Some(&up_bmp),
                lx_a,
                ly_a,
                &[],
                0.0,
            );
            let mut hw_fb = vec![0u8; (pw * ph * 4) as usize];
            blit_to_drm_fb(&mut hw_fb, (pw * 4) as usize, pw, ph, &canvas, lw, lh, orient);
            assert_eq!(hw_fb, expected_gop, "0-pixel jump failed for {orient:?}");
        }

        // 2) Verify 2-stage Bezier dissolve assembles closed portrait + sky embers at p=1.0
        let poses = crate::common::load_poses(&theme_dir.join("stage-poses.json"));
        let dest_dots = build_dest_dots(1600, 1000, &geom_lucent, poses.as_ref());
        assert!(dest_dots.len() > 1500);
        let logo_img = BmpImage {
            width: 80,
            height: 40,
            pixels: vec![(255, 255, 255); 80 * 40],
        };
        let boot_stars = build_boot_particles(Some(&logo_img), 760, 360, 1600, 1000, &dest_dots);
        assert!(boot_stars.len() >= dest_dots.len());

        let room = crate::common::load_theme(&theme_dir).room_for_vt(1);
        let mut canvas = vec![0u32; 1600 * 1000];
        render_boot_frame(
            &mut canvas,
            1600,
            1000,
            &room,
            geom_lucent.dot_radius,
            Some(&logo_img),
            760,
            360,
            &boot_stars,
            1.0,
        );
        let bg_px = pack_xrgb(room.bg.0, room.bg.1, room.bg.2);
        let lit_portrait_px = canvas.iter().filter(|&&px| px != bg_px).count();
        assert!(
            lit_portrait_px > 2000,
            "Final p=1.0 frame must hold assembled sleeping portrait + sky embers (got {lit_portrait_px} lit px)"
        );

        // 3) Verify --shutdown converges inward and fades to pure #000000 at p=1.0
        let shut_stars = build_shutdown_particles(800, 500, &dest_dots, 900);
        let mut shut_canvas = vec![0u32; 800 * 500];
        render_shutdown_frame(&mut shut_canvas, 800, 500, &room, 2.1, &shut_stars, 0.65);
        assert!(shut_canvas[250 * 800 + 400] != 0, "Center star should glow at p=0.65");
        render_shutdown_frame(&mut shut_canvas, 800, 500, &room, 2.1, &shut_stars, 1.0);
        assert!(
            shut_canvas.iter().all(|&px| px == 0),
            "Shutdown final frame must be pure #000000"
        );

        // 4) Offline CLI smoke test (--dump-ppm-dir)
        let ppm_dir = tmp.path().join("ppm_out");
        let bmp_file = tmp.path().join("logo.bmp");
        fs::write(&bmp_file, &up_bmp_bytes).unwrap();
        let rc = run_cli(&[
            "bgrt-dissolve".to_string(),
            "--bmp".to_string(),
            bmp_file.to_string_lossy().into_owned(),
            "--theme-dir".to_string(),
            theme_dir.to_string_lossy().into_owned(),
            "--dump-ppm-dir".to_string(),
            ppm_dir.to_string_lossy().into_owned(),
            "--dump-frames".to_string(),
            "3".to_string(),
            "--width".to_string(),
            "320".to_string(),
            "--height".to_string(),
            "200".to_string(),
        ]);
        assert_eq!(rc, 0);
        assert!(ppm_dir.join("frame_00.ppm").is_file());
        assert!(ppm_dir.join("frame_02.ppm").is_file());
    }

    #[test]
    fn test_constellation_continuity_and_wide_cjk() {
        use crate::constellation::parse_proc_net_route_gateways;
        use crate::stage::{str_display_width, CellCanvas, InputEvent, PointerAction};
        use std::net::TcpListener;
        use std::time::Duration;

        // 1) Wide CJK / Katakana cell layout & clean erase
        assert_eq!(str_display_width("夜櫻"), 4);
        assert_eq!(str_display_width("プラナ 84%"), 10);
        let mut cv = CellCanvas::new(40, 16, (16, 12, 20));
        cv.put_text(4, 2, "夜櫻abc", (217, 136, 161), None, false);
        // '夜' at 4..5, '櫻' at 6..7, 'a' at 8
        let diff1 = String::from_utf8(cv.render_diff(((1, 2, 3), (4, 5, 6), (7, 8, 9)), false, ""))
            .unwrap();
        assert!(diff1.contains("夜櫻abc"));
        // Overwrite with ASCII and ensure right-half continuation cells are wiped cleanly
        cv.clear((16, 12, 20));
        cv.put_text(4, 2, "x", (220, 220, 220), None, false);
        let diff2 = String::from_utf8(cv.render_diff(((1, 2, 3), (4, 5, 6), (7, 8, 9)), false, ""))
            .unwrap();
        assert!(diff2.contains('x'));

        // 2) Linux /proc/net/route hotspot gateway parser
        let sample_route = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
tailscale0\t00000000\t01004064\t0003\t0\t0\t0\t00000000\t0\t0\t0
wlan0\t00000000\t2B5CA8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
wlan0\t005CA8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
        let gws = parse_proc_net_route_gateways(sample_route);
        assert_eq!(gws.len(), 1);
        assert_eq!(gws[0].0, "wlan0");
        // On little-endian x86_64/aarch64, 0x2B5CA8C0.to_ne_bytes() == [192, 168, 92, 43]
        #[cfg(target_endian = "little")]
        assert_eq!(gws[0].1.to_string(), "192.168.92.43");

        // 3) Live loopback TCP Continuity node mock + Stage companion star & whisper
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop_srv = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv_bg = std::sync::Arc::clone(&stop_srv);
        let server = thread::spawn(move || {
            while !stop_srv_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
                        let mut len_b = [0u8; 4];
                        if sock.read_exact(&mut len_b).is_ok() {
                            let n = u32::from_be_bytes(len_b) as usize;
                            let mut buf = vec![0u8; n];
                            sock.read_exact(&mut buf).unwrap();
                            let req: Value = serde_json::from_slice(&buf).unwrap();
                            assert_eq!(req["op"], "ping");
                            assert_eq!(req["token"], "secret_tok_prana");
                            let rep = serde_json::to_vec(&json!({
                                "ok": true,
                                "peer_id": "pixel10",
                                "label": "プラナ",
                                "battery_pct": 84,
                                "user_active": true
                            }))
                            .unwrap();
                            sock.write_all(&(rep.len() as u32).to_be_bytes()).unwrap();
                            sock.write_all(&rep).unwrap();
                            sock.flush().unwrap();
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let tmp = TempDir::new("constellation");
        let theme_dir = tmp.path().join("theme");
        write_dummy_theme_and_poses(&theme_dir);
        let power_dir = tmp.path().join("power");
        fs::create_dir_all(&power_dir).unwrap();

        let peers_path = tmp.path().join("peers.json");
        fs::write(
            &peers_path,
            serde_json::to_vec(&json!({
                "self_id": "saren",
                "self_label": "Saren",
                "peers": {
                    "pixel10": {
                        "label": "プラナ",
                        "kind": "phone",
                        "color": "#F2A7C3",
                        "tailscale_ip": "127.0.0.1",
                        "lan_ips": ["127.0.0.1"],
                        "tx_token": "secret_tok_prana"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let cfg = StageConfig {
            host_name: Some("sarendia-orphanage".to_string()),
            peers_file: Some(peers_path.to_string_lossy().into_owned()),
            peers_port: Some(port),
            ..StageConfig::default()
        };

        let mut app = KmsconStageApp::new_with_bgrt_pid(
            "tty1",
            cfg,
            theme_dir,
            power_dir,
            tmp.path().join("none.pid"),
            -1,
            -1,
            false,
        );
        let t_base = app.t0 + 1.0;
        let _ = app.request_constellation_probe(t_base, 0.0);

        // Wait for worker mutex handoff while mock server stays alive for any repeat probes
        for _ in 0..80 {
            app.poll_constellation(t_base + 0.5);
            if app.companion_stars.iter().any(|s| s.online) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(app.companion_stars.len(), 1);
        assert!(app.companion_stars[0].online);
        assert_eq!(app.companion_stars[0].battery_pct, Some(84));

        // Render while whisper is active -> must contain companion label & battery, zero middle dots
        let rendered = String::from_utf8(app.render_frame(Some(t_base + 1.2))).unwrap();
        assert!(rendered.contains("プラナ"));
        assert!(rendered.contains("84%"));
        assert!(!rendered.contains('·'));

        // Tapping top-right status toggles whisper without opening soft keyboard
        app.touch_kbd_open = false;
        let submit = app.handle_event(&InputEvent::Pointer {
            action: PointerAction::Press,
            button: 0,
            col: app.canvas.cols - 4,
            row: 0,
        });
        assert!(!submit);
        assert!(!app.touch_kbd_open);

        drop(app);
        stop_srv.store(true, Ordering::SeqCst);
        server.join().unwrap();
    }

    #[test]
    fn test_saren_gpd_pocket4_bgrt_upright_no_double_rotation() {
        // Exact real hardware numbers from `sarendia-orphanage` (GPD Pocket 4):
        // physical panel `1600x2560`, DRM `Right Side Up` -> `PanelOrient::Right`,
        // `/sys/firmware/acpi/bgrt`: `status=7`, `xoffset=1054`, `yoffset=516`, `bmp=452x191` upright!
        let pw = 1600u32;
        let ph = 2560u32;
        let lw = 2560u32;
        let lh = 1600u32;
        let orient = PanelOrient::Right;
        let status = 7i32;
        let sys_xoff = 1054i32;
        let sys_yoff = 516i32;

        let bmp_bytes = make_24bpp_bmp(452, 191, |x, y| {
            (
                ((x * 3 + 17) & 0xff).max(8) as u8,
                ((y * 5 + 31) & 0xff).max(8) as u8,
                (((x ^ y) + 63) & 0xff).max(8) as u8,
            )
        });
        let bmp = load_bmp_from_bytes(&bmp_bytes).unwrap();
        assert_eq!((bmp.width, bmp.height), (452, 191));

        let (lx, ly) = resolve_bgrt_logical_offsets(
            bmp.width,
            bmp.height,
            Some(sys_xoff),
            Some(sys_yoff),
            pw,
            ph,
            orient,
            status,
        );
        assert_eq!(
            (lx, ly),
            (1054, 516),
            "saren BGRT offsets are already logical upright (1054 + 452/2 = 1280 = lw/2)"
        );

        let mut canvas = vec![0u32; (lw * lh) as usize];
        render_boot_frame(
            &mut canvas,
            lw,
            lh,
            &crate::common::RoomPalette::default(),
            2.4,
            Some(&bmp),
            lx,
            ly,
            &[],
            0.0,
        );

        // Verify upright 452x191 logo sits cleanly at (lx=1054, ly=516) on logical 2560x1600 canvas
        let top_left = bmp.pixels[0];
        let bot_right = bmp.pixels[(190 * 452 + 451) as usize];
        assert_eq!(
            canvas[516 * lw as usize + 1054],
            pack_xrgb(top_left.0, top_left.1, top_left.2)
        );
        assert_eq!(
            canvas[(516 + 190) * lw as usize + (1054 + 451)],
            pack_xrgb(bot_right.0, bot_right.1, bot_right.2)
        );
        // Old bug placed rotated 191x452 at (516, 94) — verify that region is pure #000000!
        assert_eq!(canvas[94 * lw as usize + 516], 0);

        // Blit onto physical 1600x2560 DRM framebuffer and verify rotated center placement
        let mut phys_fb = vec![0u8; (pw * ph * 4) as usize];
        blit_to_drm_fb(&mut phys_fb, (pw * 4) as usize, pw, ph, &canvas, lw, lh, orient);

        // Under PanelOrient::Right: px = (pw - 1) - ly, py = lx
        for &(bx, by) in &[(0u32, 0u32), (226, 95), (451, 0), (0, 190), (451, 190)] {
            let expected_c = bmp.pixels[(by * 452 + bx) as usize];
            let px = (pw - 1 - (516 + by)) as usize;
            let py = (1054 + bx) as usize;
            let off = (py * pw as usize + px) * 4;
            let got = u32::from_ne_bytes([
                phys_fb[off],
                phys_fb[off + 1],
                phys_fb[off + 2],
                phys_fb[off + 3],
            ]);
            assert_eq!(got, pack_xrgb(expected_c.0, expected_c.1, expected_c.2));
        }
    }

    #[test]
    fn test_pam_pts_env_xdg_runtime_dir_and_shell_banner() {
        use std::collections::BTreeMap;

        // 1) Pseudo-terminal `pts/0` must omit XDG_SEAT and XDG_VTNR so systemd-logind succeeds
        let pts_vars = prepare_pam_env_vars(
            "pts/0",
            1,
            Some("seat0"),
            "kyaru",
            "/home/kyaru",
            "/run/current-system/sw/bin/nu",
            "xterm-256color",
        );
        assert!(!pts_vars.iter().any(|kv| kv.starts_with("XDG_VTNR=")));
        assert!(!pts_vars.iter().any(|kv| kv.starts_with("XDG_SEAT=")));
        assert!(pts_vars.contains(&"XDG_SESSION_TYPE=tty".to_string()));
        assert!(pts_vars.contains(&"XDG_SESSION_CLASS=user".to_string()));

        // Real kernel VT `tty2` keeps XDG_SEAT and XDG_VTNR
        let vt_vars = prepare_pam_env_vars(
            "tty2",
            2,
            Some("seat0"),
            "kyaru",
            "/home/kyaru",
            "/run/current-system/sw/bin/nu",
            "xterm-256color",
        );
        assert!(vt_vars.contains(&"XDG_SEAT=seat0".to_string()));
        assert!(vt_vars.contains(&"XDG_VTNR=2".to_string()));

        // 2) Safety net populates XDG_RUNTIME_DIR & DBUS_SESSION_BUS_ADDRESS when /run/user/<uid> exists
        let tmp = TempDir::new("pam_rt");
        let fake_rt = tmp.path().join("run_user_1000");
        fs::create_dir_all(&fake_rt).unwrap();
        fs::write(fake_rt.join("bus"), b"").unwrap();

        let mut raw_pam = BTreeMap::new();
        raw_pam.insert("XDG_SESSION_CLASS".to_string(), "user".to_string());
        raw_pam.insert("GREETD_SOCK".to_string(), "/run/greetd.sock".to_string());

        let env = finalize_child_env(
            raw_pam,
            "kyaru",
            "/home/kyaru",
            "/run/current-system/sw/bin/nu",
            "xterm-256color",
            &fake_rt,
        );
        assert_eq!(
            env.get("XDG_RUNTIME_DIR").map(|s| s.as_str()),
            Some(fake_rt.to_str().unwrap())
        );
        assert_eq!(
            env.get("DBUS_SESSION_BUS_ADDRESS").map(|s| s.as_str()),
            Some(format!("unix:path={}/bus", fake_rt.display()).as_str())
        );
        assert!(!env.contains_key("XDG_SESSION_CLASS"));
        assert!(!env.contains_key("GREETD_SOCK"));

        // 3) Shell banner frame omits login prompt / fake block cursor
        let theme_dir = tmp.path().join("theme");
        write_dummy_theme_and_poses(&theme_dir);
        let mut app = KmsconStageApp::new_with_bgrt_pid(
            "tty1",
            StageConfig {
                host_name: Some("sarendia".to_string()),
                user: Some("kyaru".to_string()),
                ..Default::default()
            },
            theme_dir,
            tmp.path().join("no_pwr"),
            tmp.path().join("no.pid"),
            -1,
            -1,
            false,
        );
        let banner = String::from_utf8(app.render_shell_banner_frame(Some(app.t0 + 1.0))).unwrap();
        assert!(banner.contains("lucent"));
        assert!(
            !banner.contains("nushell"),
            "Shell top banner must not draw login prompt row"
        );
    }

    #[test]
    fn test_vertical_wind_chime_power_menu_and_forgiving_touchpad_hitbox() {
        use crate::stage::{InputEvent, KeyKind, PointerAction};

        let tmp = TempDir::new("wind_chime");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);
        let mut cur: Value =
            serde_json::from_slice(&fs::read(theme_dir.join("current.json")).unwrap()).unwrap();
        cur.as_object_mut().unwrap().remove("hostName");
        fs::write(theme_dir.join("current.json"), serde_json::to_vec(&cur).unwrap()).unwrap();

        let mut app = KmsconStageApp::new_with_bgrt_pid(
            "tty1",
            StageConfig {
                host_name: Some("lucent-academy".to_string()),
                user: Some("kyaru".to_string()),
                ..Default::default()
            },
            theme_dir,
            tmp.path().join("no_pwr"),
            tmp.path().join("no.pid"),
            -1,
            -1,
            false,
        );
        app.boot_finished = true;
        let t = app.t0 + 5.0;

        // 1) Closed by default: pure night sky, zero chime icons, no 1003 motion tracking
        let closed_frame = String::from_utf8(app.render_frame(Some(t))).unwrap();
        assert!(closed_frame.contains("lucent-academy"));
        assert!(!closed_frame.contains("\x1b[?1003h"));
        assert!(!closed_frame.contains('\u{23fe}'));
        assert!(!closed_frame.contains('\u{21bb}'));
        assert!(!closed_frame.contains('\u{23fb}'));

        // 2) Forgiving touchpad click at `row == 1` under `<hostname>` opens wind-chime even while password is non-empty!
        app.password = "secret".to_string();
        let host_col = app.canvas.cols - 3;
        app.handle_event(&InputEvent::Pointer {
            action: PointerAction::Press,
            button: 0,
            col: host_col,
            row: 1,
        });
        assert!(app.power_menu_open);
        assert!(!app.touch_kbd_open);

        let open_frame = String::from_utf8(app.render_frame(Some(t))).unwrap();
        assert!(open_frame.contains("\x1b[?1003h"));
        assert!(!open_frame.contains("\x1b[?1003l"));
        assert!(open_frame.contains('\u{2802}'));
        assert!(open_frame.contains('\u{23fe}'));
        assert!(open_frame.contains('\u{21bb}'));
        assert!(open_frame.contains('\u{23fb}'));
        assert!(!open_frame.contains("kbd=on"));
        app.password.clear();

        // 3) SGR hover motion `\x1b[<35;col;rowM` updates `power_menu_idx` and lights hovered icon in `theme.accent`!
        let sgr_col1 = app.canvas.cols - 2; // 1-based column over chime_col (`cols - 3`)
        let (hover_ev, rem) = parse_ansi_input(&format!("\x1b[<35;{sgr_col1};6M"));
        assert!(rem.is_empty());
        assert_eq!(
            hover_ev,
            vec![InputEvent::Pointer {
                action: PointerAction::Move,
                button: 3,
                col: sgr_col1 - 1,
                row: 5,
            }]
        );
        for ev in &hover_ev {
            app.handle_event(ev);
        }
        assert_eq!(app.power_menu_idx, 1); // `row == 5` highlights Reboot (`draw_row 4`, hitbox `4..=5`)!
        let hover_frame = String::from_utf8(app.render_frame(Some(t))).unwrap();
        // `theme.accent` is `#7EC4FC` -> `(126, 196, 252)` on `'↻'`
        assert!(hover_frame.contains("38;2;126;196;252"));
        assert!(hover_frame.contains('\u{21bb}'));

        // Hover over `row == 7` (1-based `8`) -> highlights PowerOff (`idx == 2`), then back to `row == 3` (`Sleep`, `idx == 0`)
        let (hover_seq2, _) =
            parse_ansi_input(&format!("\x1b[<35;{sgr_col1};8M\x1b[<35;{sgr_col1};4M"));
        app.handle_event(&hover_seq2[0]);
        assert_eq!(app.power_menu_idx, 2);
        app.handle_event(&hover_seq2[1]);
        assert_eq!(app.power_menu_idx, 0);

        // 4) Clicking `row == 1` right below `<hostname>` again dismisses wind-chime cleanly and disables `\x1b[?1003l`!
        app.handle_event(&InputEvent::Pointer {
            action: PointerAction::Press,
            button: 0,
            col: host_col,
            row: 1,
        });
        assert!(!app.power_menu_open);
        assert_eq!(app.last_power_action, None);
        let dismiss_frame = String::from_utf8(app.render_frame(Some(t))).unwrap();
        assert!(dismiss_frame.contains("\x1b[?1003l"));

        // 5) F12 (`\x1b[24~`) + Down/Up (`\x1b[B`/`\x1b[A`) navigation + Escape
        let (seq, _) = parse_ansi_input("\x1b[24~\x1b[B\x1b[B\x1b[A");
        assert_eq!(
            seq,
            vec![
                InputEvent::Key(KeyKind::F12),
                InputEvent::Key(KeyKind::Down),
                InputEvent::Key(KeyKind::Down),
                InputEvent::Key(KeyKind::Up),
            ]
        );
        for ev in &seq {
            app.handle_event(ev);
        }
        assert!(app.power_menu_open);
        assert_eq!(app.power_menu_idx, 1); // Reboot

        app.handle_event(&InputEvent::Key(KeyKind::Escape));
        assert!(!app.power_menu_open);

        // 6) F12 + Enter executes `Sleep` -> enters Locked ("closed") posture
        app.handle_event(&InputEvent::Key(KeyKind::F12));
        app.handle_event(&InputEvent::Key(KeyKind::Enter));
        assert!(!app.power_menu_open);
        assert_eq!(app.last_power_action, Some(PowerAction::Sleep));
        assert_eq!(app.mode, StageMode::Locked);
        assert_eq!(app.pick_pose_and_offset(t).0, "closed");

        // 7) Top-tip of 24px I-beam aimed at `'↻'` (`row 4`) reports `row == 5` (1-based `6`) -> MUST trigger `Reboot` (NOT `PowerOff`!)
        app.handle_event(&InputEvent::Pointer {
            action: PointerAction::Press,
            button: 0,
            col: app.canvas.cols - 4,
            row: 1,
        });
        assert!(app.power_menu_open);
        let _ = app.render_frame(Some(t));
        let (click_row5, _) =
            parse_ansi_input(&format!("\x1b[<0;{sgr_col1};6M\x1b[<0;{sgr_col1};6m"));
        for ev in &click_row5 {
            app.handle_event(ev);
        }
        assert!(!app.power_menu_open);
        assert_eq!(app.last_power_action, Some(PowerAction::Reboot));
        assert_eq!(app.mode, StageMode::PoweringDown);
        let after_reboot_click = String::from_utf8(app.render_frame(Some(t))).unwrap();
        assert!(after_reboot_click.contains("\x1b[?1003l"));

        // 8) Reset mode and verify `PowerOff` hitbox (`6..=7`) triggers `PowerOff` at `row == 7`
        app.mode = StageMode::Login;
        app.last_power_action = None;
        app.handle_event(&InputEvent::Pointer {
            action: PointerAction::Press,
            button: 0,
            col: app.canvas.cols - 4,
            row: 0,
        });
        assert!(app.power_menu_open);
        let _ = app.render_frame(Some(t));
        app.handle_event(&InputEvent::Pointer {
            action: PointerAction::Press,
            button: 0,
            col: app.canvas.cols - 5,
            row: 7,
        });
        assert!(!app.power_menu_open);
        assert_eq!(app.last_power_action, Some(PowerAction::PowerOff));
        assert_eq!(app.mode, StageMode::PoweringDown);
        assert_eq!(app.pick_pose_and_offset(t).0, "closed");
    }

    #[test]
    fn test_interactive_shutdown_slow_jobs_touch_mapping_and_angry_kill() {
        let tmp = TempDir::new("shutdown_interactive");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);

        // 1) Unit filter & systemd .mount unescaping
        assert!(is_ignored_shutdown_unit("kmscon-shutdown.service"));
        assert!(is_ignored_shutdown_unit("shutdown.target"));
        assert!(is_ignored_shutdown_unit("systemd-udevd.service"));
        assert!(!is_ignored_shutdown_unit("podman.service"));
        assert!(!is_ignored_shutdown_unit("mnt-my\\x2dnas.mount"));
        assert_eq!(
            unescape_systemd_mount_unit("mnt-my\\x2dnas.mount").as_deref(),
            Some("/mnt/my-nas")
        );
        assert!(is_protected_mount_path("/"));
        assert!(is_protected_mount_path("/nix/store"));
        assert!(!is_protected_mount_path("/mnt/my-nas"));

        // 2) Touch orientation mapping matches blit_to_drm_fb on GPD Pocket 4 (`Right`: 1600x2560 -> 2560x1600)
        // On Right: physical px = (pw - 1) - ly, py = lx -> u = px/(pw-1), v = py/(ph-1)
        let (lx_t, ly_t) = map_touch_to_logical(0.25, 0.50, 2560, 1600, PanelOrient::Right);
        assert!((lx_t - 0.50 * 2559.0).abs() < 1.0);
        assert!((ly_t - 0.75 * 1599.0).abs() < 1.0);

        // 3) Render CalmSleep (<2s) -> JitoStuck (>=2s) -> AngryKill (💢) -> ExhaleRelief
        let theme = crate::common::load_theme(&theme_dir);
        let room = theme.room_for_vt(1);
        let poses = crate::common::load_poses(&theme_dir.join("stage-poses.json"));
        let hints = parse_kmscon_conf(&theme_dir.join("kmscon/tty1/kmscon.conf"));
        let lw = 1280u32;
        let lh = 800u32;
        let geom = compute_kmscon_geom(lw, lh, hints);

        let mut calm_cv = vec![0u32; (lw * lh) as usize];
        let hb_calm = render_shutdown_wait_frame(
            &mut calm_cv,
            lw,
            lh,
            &geom,
            &room,
            theme.warn_amber,
            theme.err_coral,
            geom.dot_radius,
            poses.as_ref(),
            &ShutdownWaitVisual::CalmSleep,
            0.8,
        );
        assert!(hb_calm.is_none());

        let mut jito_cv = vec![0u32; (lw * lh) as usize];
        let hb_jito = render_shutdown_wait_frame(
            &mut jito_cv,
            lw,
            lh,
            &geom,
            &room,
            theme.warn_amber,
            theme.err_coral,
            geom.dot_radius,
            poses.as_ref(),
            &ShutdownWaitVisual::JitoStuck {
                unit_name: "podman.service",
                elapsed_sec: 4.3,
            },
            2.5,
        );
        let (hx0, hy0, hx1, hy1) = hb_jito.expect("JitoStuck must return interactive touch hitbox");
        assert!(hx1 > hx0 + 100 && hy1 > hy0 + 20);
        assert_ne!(calm_cv, jito_cv, "JitoStuck must switch pose and draw amber status line");

        let mut angry_cv = vec![0u32; (lw * lh) as usize];
        let _ = render_shutdown_wait_frame(
            &mut angry_cv,
            lw,
            lh,
            &geom,
            &room,
            theme.warn_amber,
            theme.err_coral,
            geom.dot_radius,
            poses.as_ref(),
            &ShutdownWaitVisual::AngryKill {
                unit_name: "podman.service",
            },
            12.1,
        );
        // Verify coral `💢` mark lit pixels near right temple `(pad_x + 68*fw, pad_y + 6*fh)`
        let temple_x = (geom.pad_x + 68 * geom.fw) as usize;
        let temple_y = (geom.pad_y + 6 * geom.fh) as usize;
        let bg_px = pack_xrgb(room.bg.0, room.bg.1, room.bg.2);
        let mut coral_hits = 0usize;
        for y in temple_y.saturating_sub(28)..=(temple_y + 28).min(lh as usize - 1) {
            for x in temple_x.saturating_sub(28)..=(temple_x + 28).min(lw as usize - 1) {
                let px = angry_cv[y * lw as usize + x];
                if px != bg_px && ((px >> 16) & 0xff) >= 200 {
                    coral_hits += 1;
                }
            }
        }
        assert!(coral_hits > 10, "Expected coral anger mark near right temple, got {coral_hits} px");

        let mut exhale_cv = vec![0u32; (lw * lh) as usize];
        let _ = render_shutdown_wait_frame(
            &mut exhale_cv,
            lw,
            lh,
            &geom,
            &room,
            theme.warn_amber,
            theme.err_coral,
            geom.dot_radius,
            poses.as_ref(),
            &ShutdownWaitVisual::ExhaleRelief,
            12.6,
        );
        assert_ne!(exhale_cv, angry_cv);
    }

    #[test]
    fn test_fbdev_early_splash_capture_roundtrip_and_tiled_blit_equivalence() {
        let tmp = TempDir::new("fb_capture_and_tile");
        let theme_dir = tmp.path().join("machine-theme");
        write_dummy_theme_and_poses(&theme_dir);

        // 1) Simulate a 32bpp XRGB8888 simpledrm `/dev/fb0` (320x200) holding a 48x28 ASUS splash at (136, 62)
        let fb_w = 320u32;
        let fb_h = 200u32;
        let fb_stride = (fb_w as usize) * 4 + 16;
        let mut raw_fb = vec![0u8; fb_stride * fb_h as usize];
        for ly in 0..28u32 {
            for lx in 0..48u32 {
                let r = (80 + lx * 3) as u8;
                let g = (110 + ly * 4) as u8;
                let b = 225u8;
                let px = pack_xrgb(r, g, b).to_le_bytes();
                let off = (62 + ly as usize) * fb_stride + (136 + lx as usize) * 4;
                raw_fb[off..off + 4].copy_from_slice(&px);
            }
        }

        let (cropped, xoff, yoff) =
            extract_fb_logo(&raw_fb, fb_w, fb_h, fb_stride, 32, 16, 8, 8, 8, 0, 8)
                .expect("Should extract centered 48x28 logo");
        assert_eq!((cropped.width, cropped.height), (48, 28));
        assert_eq!((xoff, yoff), (136, 62));

        let prefix = tmp.path().join("bgrt-captured");
        save_captured_splash(&prefix, &cropped, xoff, yoff).unwrap();
        let (loaded, lx, ly, st) = load_captured_splash(&prefix).unwrap();
        assert_eq!((lx, ly, st), (136, 62, 1));
        assert_eq!(loaded.width, 48);
        assert_eq!(loaded.height, 28);
        assert_eq!(loaded.pixels, cropped.pixels);

        // Full-screen non-black pattern (>50% screen area) MUST be rejected!
        let noisy_fb = vec![120u8; fb_stride * fb_h as usize];
        assert!(extract_fb_logo(&noisy_fb, fb_w, fb_h, fb_stride, 32, 16, 8, 8, 8, 0, 8).is_none());

        // Verify default fallback order: `/efi/EFI/el2/bgrt`, `/boot/EFI/el2/bgrt`, `/run/bgrt-captured`
        let def_cfg = DissolveConfig::default();
        assert_eq!(
            def_cfg.captured_prefixes,
            vec![
                PathBuf::from("/efi/EFI/el2/bgrt"),
                PathBuf::from("/boot/EFI/el2/bgrt"),
                PathBuf::from("/run/bgrt-captured"),
            ]
        );
        let efi_pfx = tmp.path().join("efi/EFI/el2/bgrt");
        let boot_pfx = tmp.path().join("boot/EFI/el2/bgrt");
        save_captured_splash(&boot_pfx, &cropped, 200, 90).unwrap();
        let chain = vec![efi_pfx.clone(), boot_pfx.clone(), prefix.clone()];
        let (_, rx1, ry1, _) =
            resolve_boot_bgrt_source(&tmp.path().join("no_sysfs"), &chain).unwrap();
        assert_eq!((rx1, ry1), (Some(200), Some(90))); // picks `/boot/EFI/el2/bgrt` before `/run/bgrt-captured`

        // Once `/efi/EFI/el2/bgrt.{bmp,json}` exists (written by `el2/launcher.c`), it wins priority!
        fs::create_dir_all(efi_pfx.parent().unwrap()).unwrap();
        fs::write(efi_pfx.with_extension("bmp"), make_24bpp_bmp(32, 20, |_, _| (9, 88, 210)))
            .unwrap();
        fs::write(
            efi_pfx.with_extension("json"),
            "{\"xoffset\":1080,\"yoffset\":512,\"status\":5}\n",
        )
        .unwrap();
        let (efi_img, rx2, ry2, rst2) =
            resolve_boot_bgrt_source(&tmp.path().join("no_sysfs"), &chain).unwrap();
        assert_eq!((efi_img.width, efi_img.height), (32, 20));
        assert_eq!((rx2, ry2, rst2), (Some(1080), Some(512), 5));

        // Verify `bgrt-dissolve` automatically picks up `--captured-prefix` when `/sys/firmware/acpi/bgrt` is absent
        let ppm_dir = tmp.path().join("captured_ppm");
        let missing_bgrt = tmp.path().join("no_acpi_bgrt");
        let rc = run_cli(&[
            "bgrt-dissolve".to_string(),
            "--sysfs-bgrt".to_string(),
            missing_bgrt.to_string_lossy().into_owned(),
            "--captured-prefix".to_string(),
            prefix.to_string_lossy().into_owned(),
            "--theme-dir".to_string(),
            theme_dir.to_string_lossy().into_owned(),
            "--dump-ppm-dir".to_string(),
            ppm_dir.to_string_lossy().into_owned(),
            "--dump-frames".to_string(),
            "3".to_string(),
            "--width".to_string(),
            "320".to_string(),
            "--height".to_string(),
            "200".to_string(),
        ]);
        assert_eq!(rc, 0);
        let f0_bytes = fs::read(ppm_dir.join("frame_00.ppm")).unwrap();
        let hdr_end = f0_bytes
            .windows(5)
            .position(|w| w == b"\n255\n")
            .unwrap()
            + 5;
        let rgb_body = &f0_bytes[hdr_end..];
        // Pixel `(136, 62)` must match top-left of captured logo `(80, 110, 225)`!
        let p_idx = (62 * 320 + 136) * 3;
        assert_eq!(&rgb_body[p_idx..p_idx + 3], &[80, 110, 225]);

        // 2) Verify 32x32 tiled `blit_to_drm_fb` is 100% bit-exact against scalar reference on odd non-multiple dimensions!
        let pw = 173u32;
        let ph = 269u32;
        let dst_stride = (pw as usize) * 4 + 28; // non-trivial padded pitch!
        for orient in [
            PanelOrient::Normal,
            PanelOrient::UpsideDown,
            PanelOrient::Right,
            PanelOrient::Left,
        ] {
            let (lw, lh) = if orient.is_rotated_90() {
                (ph, pw)
            } else {
                (pw, ph)
            };
            let canvas: Vec<u32> = (0..(lw * lh))
                .map(|i| i.wrapping_mul(0x9e37_79b9) ^ 0x00a5_5a3c)
                .collect();

            let mut actual = vec![0xcd_u8; dst_stride * ph as usize];
            blit_to_drm_fb(&mut actual, dst_stride, pw, ph, &canvas, lw, lh, orient);

            let mut expected = vec![0xcd_u8; dst_stride * ph as usize];
            let pw_u = pw as usize;
            let ph_u = ph as usize;
            let lw_u = lw as usize;
            for py in 0..ph_u {
                for px in 0..pw_u {
                    let val = match orient {
                        PanelOrient::Normal | PanelOrient::Auto => canvas[py * lw_u + px],
                        PanelOrient::UpsideDown => {
                            canvas[(ph_u - 1 - py) * lw_u + (pw_u - 1 - px)]
                        }
                        PanelOrient::Right => canvas[(pw_u - 1 - px) * lw_u + py],
                        PanelOrient::Left => canvas[px * lw_u + (ph_u - 1 - py)],
                    };
                    let off = py * dst_stride + px * 4;
                    expected[off..off + 4].copy_from_slice(&val.to_ne_bytes());
                }
            }
            assert_eq!(actual, expected, "Tiled blit mismatch for {orient:?}");
        }
    }
}

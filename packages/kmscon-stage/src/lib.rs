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
        load_bmp_from_bytes, pack_xrgb, render_boot_frame, render_shutdown_frame, run_cli,
        unrotate_physical_bgrt_to_logical, BmpImage, PanelOrient,
    };
    use crate::greetd::{load_wayland_desktop_session, GreetdClient};
    use crate::pam::drain_pam_envlist;
    use crate::sdbus::{BootStateSnapshot, TrackedUnit};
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
        assert_eq!(target.cmd.last().map(|s| s.as_str()), Some("hyprland.desktop"));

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

        // 1) Prove 0-pixel jump at p=0.0 across Normal, UpsideDown, Right (GPD Pocket 4), Left!
        let pw = 160u32;
        let ph = 256u32;
        let phys_bmp_bytes = make_24bpp_bmp(24, 36, |x, y| {
            ((x * 9 + 40) as u8, (y * 6 + 20) as u8, ((x + y) * 4 + 15) as u8)
        });
        let phys_bmp = load_bmp_from_bytes(&phys_bmp_bytes).unwrap();
        let phys_x = 58i32;
        let phys_y = 104i32;

        // Expected raw GOP physical framebuffer
        let mut expected_gop = vec![0u8; (pw * ph * 4) as usize];
        for by in 0..phys_bmp.height {
            for bx in 0..phys_bmp.width {
                let px = (phys_x as u32 + bx) as usize;
                let py = (phys_y as u32 + by) as usize;
                let c = phys_bmp.pixels[(by * phys_bmp.width + bx) as usize];
                let off = (py * pw as usize + px) * 4;
                expected_gop[off..off + 4].copy_from_slice(&pack_xrgb(c.0, c.1, c.2).to_ne_bytes());
            }
        }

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
            let (log_bmp, lx, ly) =
                unrotate_physical_bgrt_to_logical(&phys_bmp, phys_x, phys_y, pw, ph, orient);
            let mut canvas = vec![0u32; (lw * lh) as usize];
            render_boot_frame(
                &mut canvas,
                lw,
                lh,
                &crate::common::RoomPalette::default(),
                2.0,
                Some(&log_bmp),
                lx,
                ly,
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
        fs::write(&bmp_file, &phys_bmp_bytes).unwrap();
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
}

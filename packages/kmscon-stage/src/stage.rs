use crate::common::{
    build_sky_embers, chord_color, clampd, clampf, lerp_rgb, lerpd, load_poses, load_theme,
    monotonic_sec, read_power_status, smoothstepd, smoothstepf, PoseSet, PowerStatus, Rgb,
    RoomPalette, SkyEmber, ThemeData,
};
use crate::constellation::{
    apply_probe_results, is_vt_active_on_console, CompanionStar, ConstellationBook,
    ConstellationWatcher, PeerVia, DEFAULT_DROP_PORT,
};
use crate::greetd::{
    handoff_exit_outer_kmscon, load_wayland_desktop_session, make_nushell_target, GreetdClient,
    SessionKind, SessionTarget,
};
use crate::pam::run_pam_shell_session;
use crate::sdbus::{
    trigger_login1_power_action, BootStateSnapshot, PowerAction, SystemdBootObserver,
};
use libc::{c_int, c_ulong, c_ushort, c_void};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

const VT_ACTIVATE: c_ulong = 0x5606;

static GOT_SIGWINCH: AtomicBool = AtomicBool::new(false);
static GOT_SIGTERM: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigwinch(_sig: c_int) {
    GOT_SIGWINCH.store(true, Ordering::SeqCst);
}

extern "C" fn on_sigterm(_sig: c_int) {
    GOT_SIGTERM.store(true, Ordering::SeqCst);
}

#[inline]
pub fn char_display_width(ch: char) -> usize {
    let u = ch as u32;
    if u == 0 {
        return 0;
    }
    if (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0x303E).contains(&u)
        || (0x3040..=0x33BF).contains(&u)
        || (0x3400..=0x4DBF).contains(&u)
        || (0x4E00..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE30..=0xFE6F).contains(&u)
        || (0xFF01..=0xFF60).contains(&u)
        || (0xFFE0..=0xFFE6).contains(&u)
        || (0x1F300..=0x1FAFF).contains(&u)
    {
        2
    } else {
        1
    }
}

#[inline]
pub fn str_display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
}

pub struct CellCanvas {
    pub cols: usize,
    pub rows: usize,
    pub default_bg: Rgb,
    cur: Vec<Vec<Cell>>,
    prev: Vec<Vec<Option<Cell>>>,
    last_osc_bg: Option<Rgb>,
    last_osc_chord: Option<(Rgb, Rgb, Rgb)>,
    last_osc_vtlock: Option<bool>,
}

impl CellCanvas {
    pub fn new(cols: usize, rows: usize, default_bg: Rgb) -> Self {
        let cols = cols.max(40);
        let rows = rows.max(16);
        let blank = Cell {
            ch: ' ',
            fg: (220, 220, 220),
            bg: default_bg,
            bold: false,
        };
        Self {
            cols,
            rows,
            default_bg,
            cur: vec![vec![blank; cols]; rows],
            prev: vec![vec![None; cols]; rows],
            last_osc_bg: None,
            last_osc_chord: None,
            last_osc_vtlock: Some(false),
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize, default_bg: Rgb) {
        self.cols = cols.max(40);
        self.rows = rows.max(16);
        self.default_bg = default_bg;
        let blank = Cell {
            ch: ' ',
            fg: (220, 220, 220),
            bg: default_bg,
            bold: false,
        };
        self.cur = vec![vec![blank; self.cols]; self.rows];
        self.prev = vec![vec![None; self.cols]; self.rows];
        self.last_osc_bg = None;
        self.last_osc_chord = None;
    }

    pub fn invalidate(&mut self) {
        for row in &mut self.prev {
            row.fill(None);
        }
        self.last_osc_bg = None;
        self.last_osc_chord = None;
    }

    pub fn clear(&mut self, bg: Rgb) {
        self.default_bg = bg;
        let blank = Cell {
            ch: ' ',
            fg: bg,
            bg,
            bold: false,
        };
        for row in &mut self.cur {
            row.fill(blank);
        }
    }

    fn clear_split_wide(row_arr: &mut [Cell], idx: usize, default_bg: Rgb) {
        let cols = row_arr.len();
        if idx >= cols {
            return;
        }
        if row_arr[idx].ch == '\0' && idx > 0 {
            row_arr[idx - 1] = Cell {
                ch: ' ',
                fg: row_arr[idx - 1].fg,
                bg: default_bg,
                bold: false,
            };
        }
        if char_display_width(row_arr[idx].ch) == 2 && idx + 1 < cols && row_arr[idx + 1].ch == '\0'
        {
            row_arr[idx + 1] = Cell {
                ch: ' ',
                fg: row_arr[idx + 1].fg,
                bg: default_bg,
                bold: false,
            };
        }
    }

    pub fn put_char(
        &mut self,
        col: isize,
        row: isize,
        ch: char,
        fg: Rgb,
        bg: Option<Rgb>,
        bold: bool,
    ) {
        if row < 0 || (row as usize) >= self.rows || col < 0 || (col as usize) >= self.cols {
            return;
        }
        let eff_bg = bg.unwrap_or(self.default_bg);
        let row_arr = &mut self.cur[row as usize];
        let ucol = col as usize;
        let w = char_display_width(ch);
        if w == 2 {
            if ucol + 1 >= self.cols {
                return;
            }
            Self::clear_split_wide(row_arr, ucol, self.default_bg);
            Self::clear_split_wide(row_arr, ucol + 1, self.default_bg);
            row_arr[ucol] = Cell {
                ch,
                fg,
                bg: eff_bg,
                bold,
            };
            row_arr[ucol + 1] = Cell {
                ch: '\0',
                fg,
                bg: eff_bg,
                bold,
            };
        } else if w == 1 {
            Self::clear_split_wide(row_arr, ucol, self.default_bg);
            row_arr[ucol] = Cell {
                ch,
                fg,
                bg: eff_bg,
                bold,
            };
        }
    }

    pub fn put_text(
        &mut self,
        col: isize,
        row: isize,
        text: &str,
        fg: Rgb,
        bg: Option<Rgb>,
        bold: bool,
    ) {
        if row < 0 || (row as usize) >= self.rows {
            return;
        }
        let mut cur_col = col;
        for ch in text.chars() {
            let w = char_display_width(ch);
            if w == 0 {
                continue;
            }
            if cur_col >= self.cols as isize {
                break;
            }
            if cur_col >= 0 {
                self.put_char(cur_col, row, ch, fg, bg, bold);
            }
            cur_col += w as isize;
        }
    }

    pub fn put_braille(
        &mut self,
        col: isize,
        row: isize,
        mut bits: u8,
        color: Rgb,
        alpha: f32,
        bg: Option<Rgb>,
    ) {
        if bits == 0 || alpha <= 0.015 {
            return;
        }
        if row < 0 || (row as usize) >= self.rows || col < 0 || (col as usize) >= self.cols {
            return;
        }
        let eff_bg = bg.unwrap_or(self.default_bg);
        let mut fg = if alpha < 0.999 {
            lerp_rgb(eff_bg, color, alpha)
        } else {
            color
        };

        let ucol = col as usize;
        let existing = self.cur[row as usize][ucol];
        let code = existing.ch as u32;
        if (0x2801..=0x28ff).contains(&code) && existing.bg == eff_bg {
            bits |= (code - 0x2800) as u8;
            fg = lerp_rgb(existing.fg, fg, 0.65);
        }
        if let Some(ch) = char::from_u32(0x2800 + (bits as u32)) {
            Self::clear_split_wide(&mut self.cur[row as usize], ucol, self.default_bg);
            self.cur[row as usize][ucol] = Cell {
                ch,
                fg,
                bg: eff_bg,
                bold: false,
            };
        }
    }

    pub fn render_diff(
        &mut self,
        chord: (Rgb, Rgb, Rgb),
        vt_locked: bool,
        prefix_osc: &str,
    ) -> Vec<u8> {
        let mut out = String::new();
        if !prefix_osc.is_empty() {
            out.push_str(prefix_osc);
        }

        if self.last_osc_bg != Some(self.default_bg) {
            let (r, g, b) = self.default_bg;
            out.push_str(&format!("\x1b]11;#{r:02x}{g:02x}{b:02x}\x07"));
            self.last_osc_bg = Some(self.default_bg);
        }

        if self.last_osc_chord != Some(chord) {
            let (cl, cm, cr) = chord;
            out.push_str(&format!(
                "\x1b]777;chord=#{:02x}{:02x}{:02x},#{:02x}{:02x}{:02x},#{:02x}{:02x}{:02x}\x07",
                cl.0, cl.1, cl.2, cm.0, cm.1, cm.2, cr.0, cr.1, cr.2
            ));
            self.last_osc_chord = Some(chord);
        }

        if self.last_osc_vtlock != Some(vt_locked) {
            out.push_str(if vt_locked {
                "\x1b]777;vtlock=1\x07"
            } else {
                "\x1b]777;vtlock=0\x07"
            });
            self.last_osc_vtlock = Some(vt_locked);
        }

        let mut cur_fg: Option<Rgb> = None;
        let mut cur_bg: Option<Rgb> = None;
        let mut cur_bold: Option<bool> = None;

        for r in 0..self.rows {
            let mut c = 0usize;
            while c < self.cols {
                if self.prev[r][c] == Some(self.cur[r][c]) {
                    c += 1;
                    continue;
                }
                if self.cur[r][c].ch == '\0' && c > 0 {
                    c -= 1;
                    self.prev[r][c] = None;
                }
                out.push_str(&format!("\x1b[{};{}H", r + 1, c + 1));
                while c < self.cols
                    && (self.prev[r][c] != Some(self.cur[r][c]) || self.cur[r][c].ch == '\0')
                {
                    let cell = self.cur[r][c];
                    self.prev[r][c] = Some(cell);
                    if cell.ch == '\0' {
                        c += 1;
                        continue;
                    }

                    let mut need_semi = false;
                    let change_bold = cur_bold != Some(cell.bold);
                    let change_fg = cur_fg != Some(cell.fg);
                    let change_bg = cur_bg != Some(cell.bg);

                    if change_bold || change_fg || change_bg {
                        out.push_str("\x1b[");
                        if change_bold {
                            out.push_str(if cell.bold { "1" } else { "22" });
                            cur_bold = Some(cell.bold);
                            need_semi = true;
                        }
                        if change_fg {
                            if need_semi {
                                out.push(';');
                            }
                            out.push_str(&format!(
                                "38;2;{};{};{}",
                                cell.fg.0, cell.fg.1, cell.fg.2
                            ));
                            cur_fg = Some(cell.fg);
                            need_semi = true;
                        }
                        if change_bg {
                            if need_semi {
                                out.push(';');
                            }
                            out.push_str(&format!(
                                "48;2;{};{};{}",
                                cell.bg.0, cell.bg.1, cell.bg.2
                            ));
                            cur_bg = Some(cell.bg);
                        }
                        out.push('m');
                    }
                    out.push(cell.ch);
                    c += 1;
                }
            }
        }

        out.into_bytes()
    }
}

// ============================================================================
// ANSI Input Stream Parser (UTF-8 Keys + SGR Mouse `\x1b[<btn;x;yM/m`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Clear,
    Escape,
    Up,
    Down,
    Left,
    Right,
    F12,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    Press,
    Move,
    Drag,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Key(KeyKind),
    Pointer {
        action: PointerAction,
        button: u32,
        col: usize,
        row: usize,
    },
}

fn parse_sgr_mouse(rem: &str) -> Option<(Option<InputEvent>, usize)> {
    // Matches `^\x1b\[<(\d+);(\d+);(\d+)([Mm])`
    let body = rem.strip_prefix("\x1b[<")?;
    let bytes = body.as_bytes();
    let mut idx = 0usize;

    let parse_num = |pos: &mut usize| -> Option<u32> {
        let start = *pos;
        let mut val: u32 = 0;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            val = val.saturating_mul(10).saturating_add((bytes[*pos] - b'0') as u32);
            *pos += 1;
        }
        (*pos > start).then_some(val)
    };

    let raw_btn = parse_num(&mut idx)?;
    if idx >= bytes.len() || bytes[idx] != b';' {
        return None;
    }
    idx += 1;
    let x1 = parse_num(&mut idx)?;
    if idx >= bytes.len() || bytes[idx] != b';' {
        return None;
    }
    idx += 1;
    let y1 = parse_num(&mut idx)?;
    if idx >= bytes.len() || (bytes[idx] != b'M' && bytes[idx] != b'm') {
        return None;
    }
    let suffix = bytes[idx];
    let consumed = 3 + idx + 1;

    let is_motion = (raw_btn & 32) != 0;
    let base_btn = raw_btn & !32;
    if (base_btn & 64) != 0 {
        return Some((None, consumed));
    }
    let action = if is_motion {
        if (base_btn & 3) == 3 {
            PointerAction::Move
        } else {
            PointerAction::Drag
        }
    } else if suffix == b'm' {
        PointerAction::Release
    } else {
        PointerAction::Press
    };
    let ev = InputEvent::Pointer {
        action,
        button: base_btn,
        col: x1.saturating_sub(1) as usize,
        row: y1.saturating_sub(1) as usize,
    };
    Some((Some(ev), consumed))
}

pub fn parse_ansi_input(buf: &str) -> (Vec<InputEvent>, String) {
    let mut events = Vec::new();
    let mut i = 0usize;
    let n = buf.len();

    while i < n {
        let rem = &buf[i..];
        let ch = rem.chars().next().unwrap();
        let ch_len = ch.len_utf8();

        if ch == '\x1b' {
            if rem.len() == 1 {
                return (events, rem.to_string());
            }
            if rem.starts_with("\x1b[<") {
                if let Some((maybe_ev, used)) = parse_sgr_mouse(rem) {
                    if let Some(ev) = maybe_ev {
                        events.push(ev);
                    }
                    i += used;
                    continue;
                }
                if rem.len() < 24 && !rem[3..].contains(['M', 'm']) {
                    return (events, rem.to_string());
                }
                i += 3;
                continue;
            }
            if rem.starts_with("\x1b[") {
                if rem.len() == 2 {
                    return (events, rem.to_string());
                }
                let b2 = rem.as_bytes()[2];
                match b2 {
                    b'A' => {
                        events.push(InputEvent::Key(KeyKind::Up));
                        i += 3;
                        continue;
                    }
                    b'B' => {
                        events.push(InputEvent::Key(KeyKind::Down));
                        i += 3;
                        continue;
                    }
                    b'D' => {
                        events.push(InputEvent::Key(KeyKind::Left));
                        i += 3;
                        continue;
                    }
                    b'C' => {
                        events.push(InputEvent::Key(KeyKind::Right));
                        i += 3;
                        continue;
                    }
                    b'Z' => {
                        events.push(InputEvent::Key(KeyKind::Tab));
                        i += 3;
                        continue;
                    }
                    _ => {
                        let bytes = rem.as_bytes();
                        let mut j = 2usize;
                        while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                            j += 1;
                        }
                        if j >= bytes.len() {
                            return (events, rem.to_string());
                        }
                        if bytes[j] == b'~' {
                            let param = &rem[2..j];
                            if param == "24" || param.starts_with("24;") {
                                events.push(InputEvent::Key(KeyKind::F12));
                            }
                        }
                        i += j + 1;
                        continue;
                    }
                }
            }
            events.push(InputEvent::Key(KeyKind::Escape));
            i += 1;
            continue;
        }

        match ch {
            '\r' | '\n' => events.push(InputEvent::Key(KeyKind::Enter)),
            '\x7f' | '\x08' => events.push(InputEvent::Key(KeyKind::Backspace)),
            '\t' => events.push(InputEvent::Key(KeyKind::Tab)),
            '\x15' => events.push(InputEvent::Key(KeyKind::Clear)),
            c if (c as u32) >= 32 => events.push(InputEvent::Key(KeyKind::Char(c))),
            _ => {}
        }
        i += ch_len;
    }

    (events, String::new())
}

// ============================================================================
// Stage Configuration & Controller
// ============================================================================

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSessionEntry {
    pub key: Option<String>,
    pub label: Option<String>,
    #[serde(default)]
    pub desktop_file: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageConfig {
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub vt_count: Option<usize>,
    #[serde(default)]
    pub oled_battery_black: bool,
    pub libpam_path: Option<String>,
    pub nushell_path: Option<String>,
    pub peers_file: Option<String>,
    pub peers_port: Option<u16>,
    #[serde(default)]
    pub sessions: Vec<GuiSessionEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageMode {
    Login,
    Locked,
    DesktopHandoff,
    PoweringDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusField {
    Username,
    Password,
}

#[derive(Clone, Debug)]
pub struct RiverItem {
    pub name: String,
    pub parent_target: String,
    pub started_at: f64,
    pub finished_at: Option<f64>,
    pub failed: bool,
    pub exit_status: Option<i32>,
    pub stalling: bool,
}

pub struct KmsconStageApp {
    pub vt_name: String,
    pub vt_num: usize,
    pub hostname: String,
    pub default_user: String,
    pub vt_count: usize,
    pub oled_battery_black: bool,
    pub nushell_path: String,
    pub theme_dir: PathBuf,
    pub sysfs_power: PathBuf,
    pub bgrt_pid_path: PathBuf,
    pub in_fd: c_int,
    pub out_fd: c_int,
    pub enable_dbus: bool,

    pub targets: Vec<SessionTarget>,
    pub session_idx: usize,
    pub mode: StageMode,
    pub username: String,
    pub password: String,
    pub focus_field: FocusField,
    pub touch_kbd_open: bool,

    pub t0: f64,
    pub boot_finished: bool,
    pub boot_finish_elapsed: f64,
    pub handoff_start_t: f64,
    pub auth_shake_until: f64,
    pub flinch_until: f64,
    pub jito_until: f64,
    pub exhale_until: f64,
    pub relief_smile_until: f64,
    was_stalling: bool,
    seen_failed_names: HashSet<String>,

    pub river_order: Vec<String>,
    pub river_items: HashMap<String, RiverItem>,
    pub failed_items: BTreeMap<String, (i32, String)>,
    pub slow_items: BTreeMap<String, f64>,
    pub sky_embers: Vec<SkyEmber>,
    pub companion_stars: Vec<CompanionStar>,
    constellation_watcher: Option<ConstellationWatcher>,
    pub star_whisper_started: f64,
    pub star_whisper_until: f64,
    was_vt_foreground: bool,
    last_vt_fg_check: f64,

    pub theme: ThemeData,
    pub poses: Option<PoseSet>,
    pub pose_cols: usize,
    pub pose_rows: usize,
    last_pose_check: f64,
    last_power_check: f64,
    pub power_status: PowerStatus,
    pub on_battery_black: bool,
    bg_anim_from: f64,
    bg_anim_to: f64,
    bg_anim_start: f64,
    bg_anim_dur: f64,
    bgrt_held_at_start: bool,

    pub canvas: CellCanvas,
    vt_pill_hitboxes: Vec<(usize, usize, usize)>,
    hostname_hitbox: Option<(usize, usize)>,
    power_item_hitboxes: Vec<(PowerAction, usize, usize, usize, usize)>,
    pub power_menu_open: bool,
    pub power_menu_idx: usize,
    pub last_power_action: Option<PowerAction>,
    target_hitbox: Option<(usize, usize, usize)>,
    user_hitbox: Option<(usize, usize, usize)>,
    pw_hitbox: Option<(usize, usize, usize)>,
    constellation_hitbox: Option<(usize, usize, usize, usize)>,
    pending_osc: String,
    pub last_switched_vt: Option<usize>,
    bgrt_signaled: bool,
    pub stop: bool,
}

fn system_hostname() -> String {
    let mut buf = [0u8; 128];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len() - 1) };
    if rc == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = String::from_utf8_lossy(&buf[..end]).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "nixos".to_string()
}

fn parse_vt_number(vt_name: &str) -> usize {
    let digits: String = vt_name
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse::<usize>().ok().filter(|&n| n >= 1).unwrap_or(1)
}

impl KmsconStageApp {
    pub fn new(
        vt_name: &str,
        cfg: StageConfig,
        theme_dir: PathBuf,
        sysfs_power: PathBuf,
        in_fd: c_int,
        out_fd: c_int,
        enable_dbus: bool,
    ) -> Self {
        Self::new_with_bgrt_pid(
            vt_name,
            cfg,
            theme_dir,
            sysfs_power,
            PathBuf::from("/run/bgrt-dissolve.pid"),
            in_fd,
            out_fd,
            enable_dbus,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_bgrt_pid(
        vt_name: &str,
        cfg: StageConfig,
        theme_dir: PathBuf,
        sysfs_power: PathBuf,
        bgrt_pid_path: PathBuf,
        in_fd: c_int,
        out_fd: c_int,
        enable_dbus: bool,
    ) -> Self {
        let vt_num = parse_vt_number(vt_name);
        let default_user = cfg
            .user
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "kyaru".to_string());
        let vt_count = cfg.vt_count.unwrap_or(6).clamp(1, 12);
        let nushell_path = cfg
            .nushell_path
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/run/current-system/sw/bin/nu".to_string());

        let mut targets = Vec::new();
        let has_greetd = std::env::var("GREETD_SOCK")
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if vt_num == 1 && has_greetd {
            for item in &cfg.sessions {
                if !item.desktop_file.is_empty() && Path::new(&item.desktop_file).is_file() {
                    if let Ok(t) = load_wayland_desktop_session(
                        Path::new(&item.desktop_file),
                        item.key.as_deref(),
                        item.label.as_deref(),
                    ) {
                        targets.push(t);
                    }
                }
            }
        }
        targets.push(make_nushell_target(&nushell_path));

        let theme = load_theme(&theme_dir);
        let hostname = theme
            .host_name
            .clone()
            .or(cfg.host_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(system_hostname);

        let poses = load_poses(&theme_dir.join("stage-poses.json"));
        let pose_cols = poses.as_ref().map(|p| p.cols).unwrap_or(96);
        let pose_rows = poses.as_ref().map(|p| p.rows).unwrap_or(21);

        let t0 = monotonic_sec();
        let power_status = read_power_status(&sysfs_power);
        let on_battery_black = cfg.oled_battery_black && power_status.on_battery;
        let target_glow = if on_battery_black { 0.0 } else { 1.0 };
        let bgrt_held = vt_num == 1 && bgrt_pid_path.is_file();
        let start_glow = if target_glow == 0.0 || bgrt_held {
            target_glow
        } else {
            0.0
        };

        let (cols, rows) = query_winsize(out_fd);
        let init_bg = if start_glow <= 0.001 {
            (0, 0, 0)
        } else if start_glow >= 0.999 {
            theme.room_for_vt(vt_num).bg
        } else {
            lerp_rgb((0, 0, 0), theme.room_for_vt(vt_num).bg, start_glow as f32)
        };

        let peers_port = cfg.peers_port.unwrap_or(DEFAULT_DROP_PORT);
        let vt_fg_now = is_vt_active_on_console(vt_name);
        let (companion_stars, mut constellation_watcher) = cfg
            .peers_file
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .and_then(|p| ConstellationBook::load(Path::new(p)).ok())
            .filter(|book| !book.peers.is_empty())
            .map(|book| {
                let stars = CompanionStar::from_specs(&book.peers);
                let watcher = ConstellationWatcher::spawn(book, peers_port);
                (stars, Some(watcher))
            })
            .unwrap_or_else(|| (Vec::new(), None));

        if vt_fg_now {
            if let Some(w) = &mut constellation_watcher {
                w.request_probe(t0, 0.0);
            }
        }

        Self {
            vt_name: vt_name.to_string(),
            vt_num,
            hostname,
            username: default_user.clone(),
            default_user,
            vt_count,
            oled_battery_black: cfg.oled_battery_black,
            nushell_path,
            theme_dir,
            sysfs_power,
            bgrt_pid_path,
            in_fd,
            out_fd,
            enable_dbus,
            targets,
            session_idx: 0,
            mode: StageMode::Login,
            password: String::new(),
            focus_field: FocusField::Password,
            touch_kbd_open: false,
            t0,
            boot_finished: false,
            boot_finish_elapsed: 0.0,
            handoff_start_t: 0.0,
            auth_shake_until: 0.0,
            flinch_until: 0.0,
            jito_until: 0.0,
            exhale_until: 0.0,
            relief_smile_until: 0.0,
            was_stalling: false,
            seen_failed_names: HashSet::new(),
            river_order: Vec::new(),
            river_items: HashMap::new(),
            failed_items: BTreeMap::new(),
            slow_items: BTreeMap::new(),
            sky_embers: build_sky_embers(68),
            companion_stars,
            constellation_watcher,
            star_whisper_started: 0.0,
            star_whisper_until: 0.0,
            was_vt_foreground: vt_fg_now,
            last_vt_fg_check: t0,
            theme,
            poses,
            pose_cols,
            pose_rows,
            last_pose_check: t0,
            last_power_check: t0,
            power_status,
            on_battery_black,
            bg_anim_from: start_glow,
            bg_anim_to: target_glow,
            bg_anim_start: t0,
            bg_anim_dur: 0.90,
            bgrt_held_at_start: bgrt_held,
            canvas: CellCanvas::new(cols, rows, init_bg),
            vt_pill_hitboxes: Vec::new(),
            hostname_hitbox: None,
            power_item_hitboxes: Vec::new(),
            power_menu_open: false,
            power_menu_idx: 0,
            last_power_action: None,
            target_hitbox: None,
            user_hitbox: None,
            pw_hitbox: None,
            constellation_hitbox: None,
            pending_osc: String::new(),
            last_switched_vt: None,
            bgrt_signaled: false,
            stop: false,
        }
    }

    #[inline]
    pub fn is_vt_locked(&self) -> bool {
        self.mode == StageMode::Locked
            || self.mode == StageMode::PoweringDown
            || !self.password.is_empty()
    }

    fn eval_bg_glow(&self, now: f64) -> f64 {
        if (self.bg_anim_to - self.bg_anim_from).abs() < 1e-4 {
            return self.bg_anim_to;
        }
        let u = smoothstepd(0.0, self.bg_anim_dur, now - self.bg_anim_start);
        lerpd(self.bg_anim_from, self.bg_anim_to, u)
    }

    pub fn refresh_power_mode(&mut self, now: f64, force: bool) {
        if !force && (now - self.last_power_check).abs() < 0.25 {
            return;
        }
        self.last_power_check = now;
        self.power_status = read_power_status(&self.sysfs_power);
        let new_bat_black = self.oled_battery_black && self.power_status.on_battery;
        let new_target = if new_bat_black { 0.0 } else { 1.0 };
        self.on_battery_black = new_bat_black;
        if (new_target - self.bg_anim_to).abs() > 1e-4 {
            let cur_glow = self.eval_bg_glow(now);
            self.bg_anim_from = cur_glow;
            self.bg_anim_to = new_target;
            self.bg_anim_start = now;
        }
    }

    pub fn room_for_vt(&self, vt: usize) -> RoomPalette {
        self.theme.room_for_vt(vt)
    }

    pub fn current_bg(&self, now: Option<f64>) -> Rgb {
        let t_now = now.unwrap_or_else(monotonic_sec);
        let glow = self.eval_bg_glow(t_now);
        if glow <= 0.001 {
            (0, 0, 0)
        } else if glow >= 0.999 {
            self.room_for_vt(self.vt_num).bg
        } else {
            lerp_rgb((0, 0, 0), self.room_for_vt(self.vt_num).bg, glow as f32)
        }
    }

    pub fn handle_sigwinch(&mut self) {
        let (cols, rows) = query_winsize(self.out_fd);
        let bg = self.current_bg(None);
        self.canvas.resize(cols, rows, bg);
    }

    pub fn set_power_menu_open(&mut self, open: bool) {
        if self.power_menu_open == open {
            return;
        }
        self.power_menu_open = open;
        if open {
            self.pending_osc.push_str("\x1b[?1003h");
        } else {
            self.pending_osc.push_str("\x1b[?1003l\x1b[?1002h");
        }
    }

    pub fn set_lock_mode(&mut self, locked: bool) {
        if locked {
            self.mode = StageMode::Locked;
            self.set_power_menu_open(false);
            self.password.clear();
            self.touch_kbd_open = false;
            self.pending_osc.push_str("\x1b]777;kbd=off\x07");
        } else if self.mode == StageMode::Locked {
            self.mode = StageMode::Login;
            self.password.clear();
        }
    }

    pub fn execute_power_action(&mut self, action: PowerAction) {
        self.set_power_menu_open(false);
        self.last_power_action = Some(action);
        match action {
            PowerAction::Sleep => {
                self.set_lock_mode(true);
            }
            PowerAction::Reboot | PowerAction::PowerOff => {
                self.mode = StageMode::PoweringDown;
                self.password.clear();
                self.touch_kbd_open = false;
                self.pending_osc.push_str("\x1b]777;kbd=off\x07");
            }
        }
        if self.enable_dbus {
            let _ = trigger_login1_power_action(action);
        }
    }

    // ------------------------------------------------------------------------
    // Boot State & 13-Pose Reactive Choreography
    // ------------------------------------------------------------------------

    pub fn apply_boot_snapshot(&mut self, snap: &BootStateSnapshot) {
        let now = monotonic_sec();
        let rel_now = (now - self.t0).max(0.0);

        if snap.boot_finished && !self.boot_finished {
            self.boot_finished = true;
            if snap.finish_monotonic_usec > snap.userspace_monotonic_usec
                && snap.userspace_monotonic_usec > 0
            {
                self.boot_finish_elapsed = (snap.finish_monotonic_usec
                    - snap.userspace_monotonic_usec)
                    as f64
                    / 1_000_000.0;
            } else {
                self.boot_finish_elapsed = rel_now;
            }
        }

        let mut any_stalling = false;
        let mut active_shorts = HashSet::new();

        for (name, u) in &snap.activating {
            let short = name.strip_suffix(".service").unwrap_or(name).to_string();
            active_shorts.insert(short.clone());
            let el = u.elapsed_activating_sec(Some(now));
            let stalling = el > 1.5;
            if stalling {
                any_stalling = true;
                self.slow_items.insert(short.clone(), el);
            }
            if let Some(ritem) = self.river_items.get_mut(&short) {
                ritem.stalling = stalling;
            } else {
                let parent = if u.wanted_by.iter().any(|w| w == "sysinit.target") {
                    "sysinit.target"
                } else {
                    "multi-user.target"
                };
                self.river_order.push(short.clone());
                self.river_items.insert(
                    short.clone(),
                    RiverItem {
                        name: short,
                        parent_target: parent.to_string(),
                        started_at: (rel_now - el).max(0.0),
                        finished_at: None,
                        failed: false,
                        exit_status: None,
                        stalling,
                    },
                );
            }
        }

        for (short, ritem) in &mut self.river_items {
            if ritem.finished_at.is_none() && !active_shorts.contains(short) {
                ritem.finished_at = Some(rel_now);
                ritem.stalling = false;
            }
        }

        if self.was_stalling && !any_stalling {
            self.exhale_until = now + 0.45;
            self.relief_smile_until = now + 0.45 + 1.45;
        }
        self.was_stalling = any_stalling;

        let mut new_failures = 0usize;
        self.failed_items.clear();
        for (name, u) in &snap.failed {
            let short = name.strip_suffix(".service").unwrap_or(name).to_string();
            let code = u.exit_status.unwrap_or(1);
            self.failed_items
                .insert(short.clone(), (code, u.result.clone()));
            if let Some(ritem) = self.river_items.get_mut(&short) {
                ritem.failed = true;
                ritem.exit_status = Some(code);
                if ritem.finished_at.is_none() {
                    ritem.finished_at = Some(rel_now);
                }
            } else {
                self.river_order.push(short.clone());
                self.river_items.insert(
                    short.clone(),
                    RiverItem {
                        name: short.clone(),
                        parent_target: "multi-user.target".to_string(),
                        started_at: (rel_now - 0.5).max(0.0),
                        finished_at: Some(rel_now),
                        failed: true,
                        exit_status: Some(code),
                        stalling: false,
                    },
                );
            }
            if self.seen_failed_names.insert(short) {
                new_failures += 1;
            }
        }

        if new_failures > 0 {
            if self.failed_items.len() >= 2 {
                self.jito_until = now + 2.20;
                self.exhale_until = now + 2.20 + 0.45;
            } else {
                self.flinch_until = now + 0.35;
            }
        }
    }

    pub fn pick_pose_and_offset(&self, now: f64) -> (&'static str, isize, bool) {
        if self.mode == StageMode::Locked || self.mode == StageMode::PoweringDown {
            return ("closed", 0, false);
        }
        if self.mode == StageMode::DesktopHandoff {
            return ("smile", 0, false);
        }
        if now < self.auth_shake_until {
            return ("flinch", 0, false);
        }

        if self.username == "root" {
            if !self.password.is_empty() {
                return ("root_peek", 0, false);
            }
            return ("wide_alert", 0, false);
        }

        if !self.password.is_empty() {
            return ("closed", 0, false);
        }

        if now < self.jito_until {
            return ("jito", 0, false);
        }
        if now < self.flinch_until {
            return ("flinch", 0, false);
        }
        if now < self.exhale_until {
            return ("exhale_close", 1, false);
        }
        if self.was_stalling {
            return ("worry", 0, false);
        }
        if now < self.relief_smile_until {
            return ("smile", 0, false);
        }

        let rel_t = now - self.t0;
        if !self.boot_finished && rel_t < 2.5 {
            return ("closed", 0, false);
        }
        if rel_t < 0.22 {
            return ("half", 0, false);
        }

        let cyc = (rel_t + self.vt_num as f64 * 1.1).rem_euclid(6.8);
        if (4.60..4.73).contains(&cyc) {
            return ("closed", 0, false);
        }
        if (4.73..4.85).contains(&cyc) {
            return ("half", 0, false);
        }

        let has_issues = !self.failed_items.is_empty() || !self.slow_items.is_empty();
        if has_issues {
            if (0.90..2.05).contains(&cyc) {
                return ("glance_right", 0, false);
            }
            if (2.05..3.35).contains(&cyc) {
                return ("worry", 0, true);
            }
        }

        if self.vt_num == 3 && (1.8..3.2).contains(&cyc) {
            return ("peek", 0, false);
        }
        if self.vt_num == 4 && (1.5..3.6).contains(&cyc) {
            return ("smile", 0, false);
        }
        if (self.vt_num == 5 || self.vt_num == 6) && cyc < 3.6 {
            return ("sleepy", 0, false);
        }
        ("open", 0, false)
    }

    // ------------------------------------------------------------------------
    // Rendering Pipeline
    // ------------------------------------------------------------------------

    pub fn request_constellation_probe(&mut self, now: f64, min_interval_sec: f64) -> bool {
        if let Some(w) = &mut self.constellation_watcher {
            return w.request_probe(now, min_interval_sec);
        }
        false
    }

    pub fn poll_constellation(&mut self, now: f64) {
        if self.constellation_watcher.is_none() {
            return;
        }
        if (now - self.last_vt_fg_check).abs() >= 0.50 {
            self.last_vt_fg_check = now;
            let fg = is_vt_active_on_console(&self.vt_name);
            if fg && !self.was_vt_foreground {
                let _ = self.request_constellation_probe(now, 3.0);
            }
            self.was_vt_foreground = fg;
        }

        let latest = self
            .constellation_watcher
            .as_ref()
            .and_then(|w| w.drain_latest());
        if let Some(results) = latest {
            if apply_probe_results(&mut self.companion_stars, &results, now) {
                self.star_whisper_started = now;
                self.star_whisper_until = now + 3.8;
                if self.failed_items.is_empty() && self.password.is_empty() {
                    self.relief_smile_until = self.relief_smile_until.max(now + 1.45);
                }
            }
        }
    }

    pub fn render_frame(&mut self, now_opt: Option<f64>) -> Vec<u8> {
        let now = now_opt.unwrap_or_else(monotonic_sec);
        if self.poses.is_none() && (now - self.last_pose_check) > 0.5 {
            self.last_pose_check = now;
            if let Some(pset) = load_poses(&self.theme_dir.join("stage-poses.json")) {
                self.pose_cols = pset.cols;
                self.pose_rows = pset.rows;
                self.poses = Some(pset);
            }
        }
        self.refresh_power_mode(now, false);
        self.poll_constellation(now);

        let room = self.room_for_vt(self.vt_num);
        let bg = self.current_bg(Some(now));
        self.canvas.clear(bg);
        let rel_t = (now - self.t0).max(0.0);

        self.draw_top_bar(&room, bg, rel_t);

        let chord = (room.c_left, room.c_mid, room.c_right);
        let vt_locked = self.is_vt_locked();
        let prefix = std::mem::take(&mut self.pending_osc);

        if self.mode == StageMode::DesktopHandoff {
            self.draw_handoff_dissolve(&room, now);
            return self.canvas.render_diff(chord, vt_locked, &prefix);
        }

        let rim_color = if !self.failed_items.is_empty() {
            Some(self.theme.err_coral)
        } else if !self.slow_items.is_empty() {
            Some(self.theme.warn_amber)
        } else {
            None
        };

        self.draw_sky_embers(&room, rel_t as f32, rim_color);

        let (pose_name, row_dip, thought_dots) = self.pick_pose_and_offset(now);
        self.draw_portrait(
            &room,
            pose_name,
            2,
            2 + row_dip,
            rel_t as f32,
            rim_color,
        );

        self.draw_constellation(&room, bg, now, rel_t as f32);

        self.draw_exception_tree(&room, rel_t, thought_dots);

        let river_fade = if self.boot_finished {
            let since_fin = (rel_t - self.boot_finish_elapsed).max(0.0);
            1.0 - smoothstepd(0.15, 0.75, since_fin)
        } else {
            1.0
        };
        if river_fade > 0.02 && !self.river_items.is_empty() {
            self.draw_boot_river(&room, rel_t, river_fade as f32);
        }

        self.draw_wind_chime_menu(&room, bg);

        if self.mode != StageMode::PoweringDown {
            let login_row =
                (self.canvas.rows.saturating_sub(3)).min(16.max(2 + self.pose_rows - 2));
            self.draw_login_prompt(&room, now, 3, login_row as isize);
        } else {
            self.target_hitbox = None;
            self.user_hitbox = None;
            self.pw_hitbox = None;
        }

        self.canvas.render_diff(chord, vt_locked, &prefix)
    }

    pub fn render_shell_banner_frame(&mut self, now_opt: Option<f64>) -> Vec<u8> {
        let now = now_opt.unwrap_or_else(monotonic_sec);
        self.set_power_menu_open(false);
        self.refresh_power_mode(now, false);
        let room = self.room_for_vt(self.vt_num);
        let bg = self.current_bg(Some(now));
        self.canvas.clear(bg);
        let rel_t = (now - self.t0).max(0.0);

        self.draw_top_bar(&room, bg, rel_t);
        self.draw_sky_embers(&room, rel_t as f32, None);
        self.draw_portrait(&room, "smile", 2, 2, rel_t as f32, None);

        let chord = (room.c_left, room.c_mid, room.c_right);
        let prefix = std::mem::take(&mut self.pending_osc);
        self.canvas.render_diff(chord, false, &prefix)
    }

    fn draw_top_bar(&mut self, room: &RoomPalette, bg: Rgb, rel_t: f64) {
        self.vt_pill_hitboxes.clear();
        let vt_locked = self.is_vt_locked();
        let inactive_vt_fg = if vt_locked {
            lerp_rgb(bg, room.dim_col, 0.22)
        } else {
            room.dim_col
        };

        let active_vt_fg = lerp_rgb(room.fg, room.c_left, 0.58);
        for i in 1..=self.vt_count {
            let c = 2 + (i - 1) * 3;
            let fg = if i == self.vt_num {
                active_vt_fg
            } else {
                inactive_vt_fg
            };
            // Clean number without middle dot or bold
            if let Some(ch) = char::from_digit(i as u32, 10) {
                self.canvas.put_char(c as isize, 0, ch, fg, None, false);
            } else {
                self.canvas
                    .put_text(c as isize, 0, &i.to_string(), fg, None, false);
            }
            self.vt_pill_hitboxes
                .push((i, c.saturating_sub(1), c + 1));
        }

        let cols = self.canvas.cols;
        let host_w = str_display_width(&self.hostname);
        let host_col = cols.saturating_sub(2 + host_w).max(24);
        let host_fg = if self.power_menu_open {
            lerp_rgb(room.dim_col, room.fg, 0.38)
        } else {
            room.dim_col
        };
        self.canvas
            .put_text(host_col as isize, 0, &self.hostname, host_fg, None, false);
        self.hostname_hitbox = Some((host_col.saturating_sub(2), cols.saturating_sub(1)));

        let mut right_anchor = host_col;
        let min_left_bound = 2 + self.vt_count * 3;

        let show_timer = !self.boot_finished || (rel_t - self.boot_finish_elapsed < 4.0);
        if show_timer {
            let disp_t = if self.boot_finished {
                self.boot_finish_elapsed
            } else {
                rel_t
            };
            let t_str = format!("{disp_t:.2}s");
            if right_anchor > t_str.len() + 2 {
                let t_col = right_anchor - t_str.len() - 2;
                if t_col > min_left_bound {
                    self.canvas
                        .put_text(t_col as isize, 0, &t_str, room.vt_col, None, false);
                    right_anchor = t_col;
                }
            }
        }

        if self.power_status.has_battery {
            if let Some(cap) = self.power_status.capacity {
                let bat_str = if self.power_status.charging_or_ac {
                    format!("+{cap}%")
                } else {
                    format!("{cap}%")
                };
                let bat_col_rgb = if !self.power_status.charging_or_ac && cap <= 20 {
                    self.theme.err_coral
                } else if self.power_status.charging_or_ac {
                    lerp_rgb(room.dim_col, room.fg, 0.42)
                } else {
                    room.dim_col
                };
                if right_anchor > bat_str.len() + 2 {
                    let b_col = right_anchor - bat_str.len() - 2;
                    if b_col > min_left_bound {
                        self.canvas
                            .put_text(b_col as isize, 0, &bat_str, bat_col_rgb, None, false);
                    }
                }
            }
        }
    }

    fn wind_chime_slots(
        &self,
    ) -> Option<[(usize, PowerAction, usize, usize, usize, usize, usize); 3]> {
        if self.canvas.cols < 28 || self.canvas.rows < 8 {
            return None;
        }
        let cols = self.canvas.cols;
        let chime_col = cols.saturating_sub(3);
        let hit_c0 = chime_col.saturating_sub(3);
        let hit_c1 = cols.saturating_sub(1);
        let max_r = self.canvas.rows.saturating_sub(1);
        // Shift each slot hitbox to `draw_row ..= draw_row + 1` so aiming the top tip
        // of kmscon's center-hotspot I-beam cursor at `draw_row` always hits that icon.
        Some([
            (0, PowerAction::Sleep, 2, 2, 3, hit_c0, hit_c1),
            (1, PowerAction::Reboot, 4, 4, 5, hit_c0, hit_c1),
            (2, PowerAction::PowerOff, 6, 6, 7.min(max_r), hit_c0, hit_c1),
        ])
    }

    fn draw_wind_chime_menu(&mut self, room: &RoomPalette, bg: Rgb) {
        self.power_item_hitboxes.clear();
        if !self.power_menu_open {
            return;
        }
        let Some(slots) = self.wind_chime_slots() else {
            return;
        };

        let cols = self.canvas.cols;
        let chime_col = cols.saturating_sub(3);
        let thread_fg = lerp_rgb(bg, room.dim_col, 0.45);
        let unfocused_fg = lerp_rgb(room.dim_col, room.fg, 0.30);

        // Keep a narrow 3-column breathing corridor around the hanging wind-chime free of sky dots
        for r in 1..=6usize {
            for c in chime_col.saturating_sub(1)..cols {
                self.canvas.put_char(c as isize, r as isize, ' ', bg, None, false);
            }
        }

        // Faint Braille chime threads (`⠂`, U+2802) at rows 1, 3, 5
        for &r in &[1isize, 3, 5] {
            self.canvas
                .put_char(chime_col as isize, r, '\u{2802}', thread_fg, None, false);
        }

        for &(idx, act, draw_row, r0, r1, hit_c0, hit_c1) in &slots {
            let focused = idx == self.power_menu_idx;
            let fg = if focused {
                self.theme.accent
            } else {
                unfocused_fg
            };
            self.canvas.put_char(
                chime_col as isize,
                draw_row as isize,
                act.icon(),
                fg,
                None,
                focused,
            );
            self.power_item_hitboxes.push((act, r0, r1, hit_c0, hit_c1));
        }
    }

    fn draw_constellation(&mut self, room: &RoomPalette, bg: Rgb, now: f64, rel_t: f32) {
        self.constellation_hitbox = None;
        if self.companion_stars.is_empty() || self.canvas.cols < 72 || self.canvas.rows < 12 {
            return;
        }

        let cols = self.canvas.cols;
        let portrait_right_soft = (2 + self.pose_cols).saturating_sub(10);
        let sky_c0 = (cols.saturating_sub(20)).min(portrait_right_soft.max((cols * 62) / 100));
        let sky_span = 8.max(cols.saturating_sub(4 + sky_c0));
        let place_span = 4.max(sky_span.saturating_sub(14));
        let max_row = if !self.failed_items.is_empty() || !self.slow_items.is_empty() {
            8.min(self.canvas.rows.saturating_sub(4))
        } else {
            12.min(self.canvas.rows.saturating_sub(4))
        };

        let whisper_alpha = if now < self.star_whisper_until {
            let fade_in = smoothstepd(0.0, 0.32, now - self.star_whisper_started) as f32;
            let fade_out = smoothstepd(0.0, 0.72, self.star_whisper_until - now) as f32;
            fade_in * fade_out
        } else {
            0.0
        };

        let mut min_r = usize::MAX;
        let mut max_r = 0usize;
        let mut min_c = usize::MAX;
        let mut any_online = false;

        for idx in 0..self.companion_stars.len() {
            let star = self.companion_stars[idx].clone();
            if !star.online {
                continue;
            }
            let row = star.row.clamp(2, max_row);
            let col = (sky_c0 + (star.nx * place_span as f32) as usize).min(cols.saturating_sub(3));
            let since_seen = (now - star.first_seen_at.unwrap_or(now)).max(0.0);
            let appear = smoothstepd(0.0, 0.65, since_seen) as f32;
            if appear <= 0.02 {
                continue;
            }

            any_online = true;
            min_r = min_r.min(row);
            max_r = max_r.max(row);
            min_c = min_c.min(col);

            let twinkle = 0.74 + 0.26 * (rel_t * 1.85 + star.phase).sin();
            let nearby = star.via.map(PeerVia::is_nearby).unwrap_or(false);
            // Glaze companion star color slightly toward the room's night atmosphere
            let s_col = lerp_rgb(star.color, room.c_mid, 0.22);

            if nearby {
                self.canvas.put_braille(
                    col as isize,
                    row as isize,
                    0x36,
                    s_col,
                    appear * twinkle * 0.92,
                    None,
                );
                if col > 0 {
                    self.canvas.put_braille(
                        (col - 1) as isize,
                        row as isize,
                        0x10,
                        s_col,
                        appear * twinkle * 0.38,
                        None,
                    );
                }
                if col + 1 < cols {
                    self.canvas.put_braille(
                        (col + 1) as isize,
                        row as isize,
                        0x02,
                        s_col,
                        appear * twinkle * 0.38,
                        None,
                    );
                }
            } else {
                let core_bits = if (rel_t * 1.15 + star.phase).sin() > -0.35 {
                    0x36
                } else {
                    0x12
                };
                self.canvas.put_braille(
                    col as isize,
                    row as isize,
                    core_bits,
                    s_col,
                    appear * twinkle * 0.80,
                    None,
                );
                if col > 0 {
                    self.canvas.put_braille(
                        (col - 1) as isize,
                        row as isize,
                        0x10,
                        s_col,
                        appear * twinkle * 0.22,
                        None,
                    );
                }
            }

            if whisper_alpha > 0.03 {
                let txt_col = col + 2;
                let name_w = str_display_width(&star.label);
                if txt_col + name_w < cols {
                    let k = whisper_alpha * appear;
                    let name_rgb = lerp_rgb(bg, s_col, k * 0.84);
                    self.canvas.put_text(
                        txt_col as isize,
                        row as isize,
                        &star.label,
                        name_rgb,
                        None,
                        false,
                    );

                    let mut suffix = String::new();
                    if let Some(pct) = star.battery_pct {
                        suffix.push_str(&format!(" {pct}%"));
                    }
                    if let Some(vtag) = star.via.and_then(PeerVia::short_tag) {
                        suffix.push_str(&format!(" {vtag}"));
                    }
                    if !suffix.is_empty() {
                        let suf_col = txt_col + name_w;
                        let suf_w = str_display_width(&suffix);
                        if suf_col + suf_w < cols {
                            let suf_rgb = match star.battery_pct {
                                Some(pct) if pct <= 20 => lerp_rgb(bg, self.theme.err_coral, k * 0.88),
                                _ => lerp_rgb(bg, room.dim_col, k * 0.78),
                            };
                            self.canvas.put_text(
                                suf_col as isize,
                                row as isize,
                                &suffix,
                                suf_rgb,
                                None,
                                false,
                            );
                        }
                    }
                }
            }
        }

        if any_online {
            self.constellation_hitbox = Some((
                min_r.saturating_sub(1),
                (max_r + 1).min(self.canvas.rows.saturating_sub(1)),
                min_c.saturating_sub(2),
                cols.saturating_sub(1),
            ));
        }
    }

    fn draw_sky_embers(&mut self, room: &RoomPalette, rel_t: f32, rim_color: Option<Rgb>) {
        let cols = self.canvas.cols;
        let sky_c0 = (cols.saturating_sub(6)).min(48.max((cols as f32 * 0.60) as usize));
        let sky_span = 4.max(cols.saturating_sub(3 + sky_c0));
        let fade_in = if self.bgrt_held_at_start {
            1.0
        } else {
            smoothstepf(0.10, 0.65, rel_t)
        };

        for e in &self.sky_embers {
            if rel_t >= e.vanish_end || e.row >= self.canvas.rows.saturating_sub(2) {
                continue;
            }
            let life_out = 1.0 - smoothstepf(e.vanish_start, e.vanish_end, rel_t);
            let twinkle = 0.45 + 0.55 * (rel_t * 2.4 + e.phase).sin();
            let alpha = fade_in * life_out * twinkle * 0.58;
            if alpha <= 0.02 {
                continue;
            }
            let col = sky_c0 + (e.nx * sky_span as f32) as usize;
            let mut c_rgb = chord_color(room, e.col_frac, 0.0);
            if let Some(rim) = rim_color {
                c_rgb = lerp_rgb(c_rgb, rim, 0.15);
            }
            self.canvas
                .put_braille(col as isize, e.row as isize, e.bits, c_rgb, alpha, None);
        }
    }

    fn draw_portrait(
        &mut self,
        room: &RoomPalette,
        pose_name: &str,
        start_col: isize,
        start_row: isize,
        rel_t: f32,
        rim_color: Option<Rgb>,
    ) {
        let Some(poses) = &self.poses else {
            return;
        };
        let Some(grid) = poses.get(pose_name) else {
            return;
        };

        let breath_phase = rel_t * 1.25;
        let shift = 0.045 * breath_phase.sin();
        let reveal = if self.bgrt_held_at_start {
            1.0
        } else {
            smoothstepf(0.0, 0.45, rel_t)
        };

        let max_r = self
            .pose_rows
            .min((self.canvas.rows as isize - start_row - 1).max(0) as usize);
        let max_c = self
            .pose_cols
            .min((self.canvas.cols as isize - start_col - 1).max(0) as usize);
        let denom = self.pose_cols.saturating_sub(1).max(1) as f32;

        for (r, row_cells) in grid.iter().enumerate().take(max_r) {
            for (c, &(bits, br)) in row_cells.iter().enumerate().take(max_c) {
                if r >= 18 && c < 46 {
                    continue;
                }
                if bits == 0 {
                    continue;
                }
                let t_frac = c as f32 / denom;
                let mut hue = chord_color(room, t_frac, shift);
                if let Some(rim) = rim_color {
                    if c >= 76 {
                        let rim_k = smoothstepf(76.0, 95.0, c as f32) * 0.15;
                        hue = lerp_rgb(hue, rim, rim_k);
                    }
                }
                let breath = 1.0 + 0.09 * (breath_phase - t_frac * 2.2).sin();
                let bright = clampf((br as f32 / 255.0) * breath * reveal, 0.0, 1.0);
                self.canvas.put_braille(
                    start_col + c as isize,
                    start_row + r as isize,
                    bits,
                    hue,
                    bright,
                    None,
                );
            }
        }
    }

    fn draw_exception_tree(&mut self, room: &RoomPalette, rel_t: f64, thought_dots: bool) {
        let mut issues: Vec<(String, bool, String)> = Vec::new();
        for (name, &(code, _)) in &self.failed_items {
            issues.push((name.clone(), true, format!("[{code}]")));
        }
        for (name, &el) in &self.slow_items {
            if !self.failed_items.contains_key(name) {
                issues.push((name.clone(), false, format!("{el:.1}s")));
            }
        }
        if issues.is_empty() {
            return;
        }

        let cols = self.canvas.cols;
        let pref_c0 = if cols >= 128 {
            100
        } else {
            cols.saturating_sub(32)
        };
        let c0 = 56.max(cols.saturating_sub(28).min(pref_c0));
        let mut r = 9usize;

        if c0 + 10 < cols && r + 4 < self.canvas.rows {
            self.canvas
                .put_text(c0 as isize, r as isize, "multi-user.target", room.dim_col, None, false);
            let limit = issues.len().min(6);
            for (idx, (uname, is_fail, suffix)) in issues.into_iter().take(limit).enumerate() {
                let is_last = idx + 1 == limit;
                r += 1;
                if r + 3 >= self.canvas.rows {
                    break;
                }
                self.canvas
                    .put_text(c0 as isize, r as isize, "│", room.dim_col, None, false);
                r += 1;
                if r + 3 >= self.canvas.rows {
                    break;
                }
                self.canvas.put_text(
                    c0 as isize,
                    r as isize,
                    if is_last { "╰─" } else { "├─" },
                    room.dim_col,
                    None,
                    false,
                );
                let col_txt = if is_fail {
                    self.theme.err_coral
                } else {
                    self.theme.warn_amber
                };
                let max_name_w = 6.max(cols.saturating_sub(c0 + suffix.len() + 6));
                let disp_name: String = uname.chars().take(max_name_w).collect();
                let disp_len = disp_name.chars().count();
                self.canvas
                    .put_text((c0 + 3) as isize, r as isize, &disp_name, col_txt, None, false);
                self.canvas.put_text(
                    (c0 + 3 + disp_len + 1) as isize,
                    r as isize,
                    &suffix,
                    col_txt,
                    None,
                    is_fail,
                );
            }
        }

        if thought_dots && cols >= 96 {
            let cyc = (rel_t + self.vt_num as f64 * 1.1).rem_euclid(6.8);
            let u_t = clampd((cyc - 2.05) / 1.30, 0.0, 1.0) as f32;
            let a_t = (u_t * std::f32::consts::PI).sin() * 0.85;
            if u_t > 0.05 {
                self.canvas.put_braille(
                    (cols - 4).min(86) as isize,
                    8,
                    0x04,
                    room.vt_col,
                    a_t * 0.75,
                    None,
                );
            }
            if u_t > 0.22 {
                self.canvas.put_braille(
                    (cols - 3).min(88) as isize,
                    7,
                    0x02,
                    room.vt_col,
                    a_t * 0.85,
                    None,
                );
            }
            if u_t > 0.40 {
                self.canvas.put_braille(
                    (cols - 2).min(91) as isize,
                    6,
                    0x01,
                    self.theme.accent,
                    a_t * 0.92,
                    None,
                );
            }
        }
    }

    fn draw_boot_river(&mut self, room: &RoomPalette, rel_t: f64, alpha: f32) {
        let rows = self.canvas.rows;
        let cols = self.canvas.cols;
        let band_top = 14.max(rows.saturating_sub(12));
        let max_slots = 2.max(10.min(rows.saturating_sub(2 + band_top)));
        let skip = self.river_order.len().saturating_sub(max_slots);
        let visible_keys = &self.river_order[skip..];

        let river_c0 = (cols.saturating_sub(12)).min(30);
        let river_w = 10.max(cols.saturating_sub(3 + river_c0));
        let span_t = rel_t.max(2.5);
        let bg = self.canvas.default_bg;

        for (idx, key) in visible_keys.iter().enumerate() {
            let r = band_top + idx;
            if r + 2 >= rows {
                break;
            }
            let Some(item) = self.river_items.get(key) else {
                continue;
            };
            let is_last = idx + 1 == visible_keys.len();
            let pfx = if is_last { "╰─ " } else { "├─ " };
            let done = item.finished_at.is_some();
            let end_t = item.finished_at.unwrap_or(rel_t);
            let dur = (end_t - item.started_at).max(0.12);

            let dim_c = lerp_rgb(bg, room.dim_col, alpha * 0.75);
            self.canvas.put_text(2, r as isize, pfx, dim_c, None, false);

            let txt_c = if item.failed {
                lerp_rgb(bg, self.theme.err_coral, alpha)
            } else if item.stalling {
                lerp_rgb(bg, self.theme.warn_amber, alpha)
            } else if done {
                lerp_rgb(bg, room.dim_col, alpha * 0.65)
            } else {
                lerp_rgb(bg, room.fg, alpha * 0.95)
            };

            let disp_max = 6.max(river_c0.saturating_sub(7));
            let disp_name: String = item.name.chars().take(disp_max).collect();
            let disp_len = disp_name.chars().count();
            self.canvas
                .put_text(5, r as isize, &disp_name, txt_c, None, false);
            if item.failed {
                if let Some(code) = item.exit_status {
                    self.canvas.put_text(
                        (5 + disp_len + 1) as isize,
                        r as isize,
                        &format!("[{code}]"),
                        txt_c,
                        None,
                        true,
                    );
                }
            }

            let c_start =
                river_c0 + (clampd(item.started_at / span_t, 0.0, 0.85) * river_w as f64) as usize;
            let c_span = 4.max((clampd(dur / span_t, 0.05, 1.0) * river_w as f64) as usize);
            for s in 0..c_span {
                let c = c_start + s;
                if c + 2 >= cols {
                    break;
                }
                let frac = if c_span <= 1 {
                    0.5
                } else {
                    s as f32 / (c_span - 1) as f32
                };
                let bits = if s == 0 {
                    0x10
                } else if s == 1 {
                    0x12
                } else if !done && s + 1 == c_span {
                    0xff
                } else if done && s + 1 == c_span {
                    0x02
                } else {
                    0x36
                };

                let b_col = if item.failed {
                    self.theme.err_coral
                } else if item.stalling {
                    self.theme.warn_amber
                } else if done {
                    chord_color(room, (c - river_c0) as f32 / river_w.max(1) as f32, 0.0)
                } else {
                    self.theme.accent
                };

                let base_a = if done && !item.failed { 0.55 } else { 0.95 };
                let cell_a = alpha * base_a * (0.55 + 0.45 * (frac * std::f32::consts::PI).sin());
                self.canvas.put_braille(
                    c as isize,
                    r as isize,
                    bits,
                    b_col,
                    cell_a.max(0.18 * alpha),
                    None,
                );
            }
        }
    }

    fn draw_login_prompt(&mut self, room: &RoomPalette, now: f64, start_col: isize, row: isize) {
        let bg = self.canvas.default_bg;
        let rel_t = now - self.t0;
        let breath = (0.56 + 0.44 * (rel_t * 5.2).sin()) as f32;
        let cursor_bg = lerp_rgb(bg, room.c_left, breath);
        let row_u = row.max(0) as usize;

        if self.mode == StageMode::Locked {
            self.target_hitbox = None;
            self.user_hitbox = None;
            self.pw_hitbox = None;
            let pw_len = self.password.chars().count();
            for i in 0..pw_len {
                self.canvas.put_braille(
                    start_col + i as isize,
                    row,
                    0x36,
                    room.c_mid,
                    0.95,
                    None,
                );
            }
            self.canvas.put_char(
                start_col + pw_len as isize,
                row,
                ' ',
                bg,
                Some(lerp_rgb(bg, room.dim_col, 0.65)),
                false,
            );
            return;
        }

        let user_len = self.username.chars().count();
        let user_col = if self.username == "root" {
            self.theme.err_coral
        } else {
            lerp_rgb(room.fg, room.c_left, 0.25)
        };
        if !self.username.is_empty() {
            self.canvas
                .put_text(start_col, row, &self.username, user_col, None, true);
        } else if self.focus_field != FocusField::Username {
            self.canvas
                .put_text(start_col, row, "user", room.dim_col, None, false);
        }

        let u_end = start_col as usize + user_len.max(1);
        self.user_hitbox = Some((row_u, start_col as usize, u_end + 1));

        if self.focus_field == FocusField::Username {
            self.canvas.put_char(
                start_col + user_len as isize,
                row,
                ' ',
                bg,
                Some(cursor_bg),
                false,
            );
        }

        let shake_dx = if now < self.auth_shake_until {
            let rem = self.auth_shake_until - now;
            ((rem * 45.0).sin() * 1.4).round() as isize
        } else {
            0
        };

        let pw_col = start_col + (user_len.max(4) as isize) + 3 + shake_dx;
        let pw_dot_col = if now < self.auth_shake_until {
            self.theme.err_coral
        } else {
            room.c_mid
        };
        let pw_len = self.password.chars().count();
        for i in 0..pw_len {
            self.canvas
                .put_braille(pw_col + i as isize, row, 0x36, pw_dot_col, 0.96, None);
        }

        let cur_pw = pw_col + pw_len as isize;
        if self.focus_field == FocusField::Password {
            self.canvas
                .put_char(cur_pw, row, ' ', bg, Some(cursor_bg), false);
        }
        let pw_c0 = (pw_col - 1).max(0) as usize;
        let pw_c1 = ((cur_pw + 2).max(pw_col + 8)).max(0) as usize;
        self.pw_hitbox = Some((row_u, pw_c0, pw_c1));

        let cur_target = &self.targets[self.session_idx];
        let dest_col = (cur_pw + 4).max(start_col + 22) as usize;
        let label_len = cur_target.label.chars().count();
        if dest_col + label_len + 3 < self.canvas.cols {
            let t_col = if cur_target.kind == SessionKind::Wayland {
                lerp_rgb(room.c_left, room.c_mid, 0.55)
            } else {
                room.login_col
            };
            self.canvas
                .put_text(dest_col as isize, row, "↳", room.dim_col, None, false);
            self.canvas.put_text(
                (dest_col + 2) as isize,
                row,
                &cur_target.label,
                t_col,
                None,
                false,
            );
            self.target_hitbox = Some((row_u, dest_col.saturating_sub(1), dest_col + 2 + label_len + 1));
        } else {
            self.target_hitbox = None;
        }
    }

    fn draw_handoff_dissolve(&mut self, room: &RoomPalette, now: f64) {
        let dt = (now - self.handoff_start_t).max(0.0);
        let label = self.targets[self.session_idx].label.clone();

        if dt < 0.28 {
            let dip = if (0.08..0.22).contains(&dt) { 1 } else { 0 };
            self.draw_portrait(
                room,
                "smile",
                2,
                2 + dip,
                (now - self.t0) as f32,
                None,
            );
        } else if let Some(poses) = &self.poses {
            if let Some(smile_grid) = poses.get("smile") {
                let u = clampf(((dt - 0.28) / 0.62) as f32, 0.0, 1.0);
                let ease = u * u * (3.0 - 2.0 * u);
                let max_r = self.pose_rows.min(self.canvas.rows.saturating_sub(4));
                let max_c = self.pose_cols.min(self.canvas.cols.saturating_sub(4));
                let denom = self.pose_cols.saturating_sub(1).max(1) as f32;

                for (r, row_cells) in smile_grid.iter().enumerate().take(max_r) {
                    for (c, &(bits, br)) in row_cells.iter().enumerate().take(max_c) {
                        if bits == 0 {
                            continue;
                        }
                        let seed = (((r * 97 + c * 31) as f64) * 12.9898).sin() * 43_758.54;
                        let rnd = (seed - seed.floor()) as f32;
                        let local_u = clampf((ease - rnd * 0.28) / 0.72, 0.0, 1.0);
                        if local_u >= 0.98 {
                            continue;
                        }
                        let hue = chord_color(room, c as f32 / denom, 0.0);
                        let drift_c = ((rnd - 0.35) * 6.0 * local_u).round() as isize;
                        let drift_r = -(((1.0 + rnd * 3.5) * local_u).round() as isize);
                        let alpha = (1.0 - local_u) * (br as f32 / 255.0) * 0.95;
                        self.canvas.put_braille(
                            2 + c as isize + drift_c,
                            2 + r as isize + drift_r,
                            bits,
                            hue,
                            alpha,
                            None,
                        );
                    }
                }
            }
        }

        let txt_fade = (1.0 - smoothstepd(0.35, 0.85, dt)) as f32;
        if txt_fade > 0.05 {
            let login_row = (self.canvas.rows.saturating_sub(3)).min(16.max(2 + self.pose_rows - 2));
            let col_t = lerp_rgb(self.canvas.default_bg, room.vt_col, txt_fade);
            self.canvas.put_text(
                3,
                login_row as isize,
                &format!("↳ {label}"),
                col_t,
                None,
                true,
            );
        }
    }

    // ------------------------------------------------------------------------
    // Input Handling & OSC 777 Keyboard Protocol
    // ------------------------------------------------------------------------

    pub fn switch_vt(&mut self, next_vt: usize) {
        let wrapped = ((next_vt.saturating_sub(1)) % self.vt_count) + 1;
        if wrapped == self.vt_num {
            return;
        }
        self.last_switched_vt = Some(wrapped);
        if self.in_fd < 0 {
            return;
        }
        unsafe {
            if libc::ioctl(self.in_fd, VT_ACTIVATE, wrapped as c_int) == 0 {
                return;
            }
            let tty0 = libc::open(c"/dev/tty0".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if tty0 >= 0 {
                let rc = libc::ioctl(tty0, VT_ACTIVATE, wrapped as c_int);
                libc::close(tty0);
                if rc == 0 {
                    return;
                }
            }
        }
        let _ = std::process::Command::new("chvt")
            .arg(wrapped.to_string())
            .status();
    }

    pub fn toggle_star_whisper(&mut self, now: f64) {
        if now < self.star_whisper_until && now - self.star_whisper_started > 0.35 {
            self.star_whisper_until = now + 0.35;
        } else {
            self.star_whisper_started = now;
            self.star_whisper_until = now + 4.2;
            if self.failed_items.is_empty() && self.password.is_empty() {
                self.relief_smile_until = self.relief_smile_until.max(now + 1.45);
            }
        }
        if is_vt_active_on_console(&self.vt_name) {
            let _ = self.request_constellation_probe(now, 5.0);
        }
    }

    pub fn handle_event(&mut self, ev: &InputEvent) -> bool {
        if self.mode == StageMode::DesktopHandoff || self.mode == StageMode::PoweringDown {
            return false;
        }

        let now = monotonic_sec();
        if is_vt_active_on_console(&self.vt_name) {
            let _ = self.request_constellation_probe(now, 30.0);
        }

        match ev {
            InputEvent::Key(k) => {
                if self.touch_kbd_open {
                    self.touch_kbd_open = false;
                }
                if *k == KeyKind::F12 {
                    if self.mode == StageMode::Locked {
                        self.mode = StageMode::Login;
                    }
                    let next_open = !self.power_menu_open;
                    self.set_power_menu_open(next_open);
                    if next_open {
                        self.power_menu_idx = 0;
                    }
                    return false;
                }
                if self.power_menu_open {
                    match k {
                        KeyKind::Escape => {
                            self.set_power_menu_open(false);
                        }
                        KeyKind::Up | KeyKind::Left => {
                            let n = PowerAction::ALL.len();
                            self.power_menu_idx = (self.power_menu_idx + n - 1) % n;
                        }
                        KeyKind::Down | KeyKind::Right | KeyKind::Tab => {
                            let n = PowerAction::ALL.len();
                            self.power_menu_idx = (self.power_menu_idx + 1) % n;
                        }
                        KeyKind::Enter => {
                            let act = PowerAction::ALL
                                [self.power_menu_idx.min(PowerAction::ALL.len() - 1)];
                            self.execute_power_action(act);
                        }
                        _ => {
                            self.set_power_menu_open(false);
                        }
                    }
                    return false;
                }
                if self.mode == StageMode::Locked {
                    self.mode = StageMode::Login;
                    return false;
                }
                self.apply_logical_key(k)
            }
            InputEvent::Pointer {
                action, col, row, ..
            } => {
                let col = *col;
                let row = *row;

                if *action == PointerAction::Move || *action == PointerAction::Drag {
                    if self.power_menu_open {
                        if !self.power_item_hitboxes.is_empty() {
                            for (idx, &(_, r0, r1, c0, c1)) in
                                self.power_item_hitboxes.iter().enumerate()
                            {
                                if (r0..=r1).contains(&row) && (c0..=c1).contains(&col) {
                                    self.power_menu_idx = idx;
                                    break;
                                }
                            }
                        } else if let Some(slots) = self.wind_chime_slots() {
                            for &(idx, _, _, r0, r1, c0, c1) in &slots {
                                if (r0..=r1).contains(&row) && (c0..=c1).contains(&col) {
                                    self.power_menu_idx = idx;
                                    break;
                                }
                            }
                        }
                    }
                    return false;
                }

                if *action != PointerAction::Press {
                    return false;
                }

                let host_c0 = self
                    .hostname_hitbox
                    .map(|(c0, _)| c0)
                    .unwrap_or_else(|| {
                        let hw = str_display_width(&self.hostname);
                        self.canvas.cols.saturating_sub(2 + hw).max(24).saturating_sub(2)
                    });

                // While vertical wind-chime menu is open:
                // - Tapping any wind-chime icon slot executes it immediately
                // - Tapping `<hostname>` again or anywhere outside dismisses cleanly
                if self.power_menu_open {
                    if !self.power_item_hitboxes.is_empty() {
                        for (idx, &(act, r0, r1, c0, c1)) in
                            self.power_item_hitboxes.iter().enumerate()
                        {
                            if (r0..=r1).contains(&row) && (c0..=c1).contains(&col) {
                                self.power_menu_idx = idx;
                                self.execute_power_action(act);
                                return false;
                            }
                        }
                    } else if let Some(slots) = self.wind_chime_slots() {
                        for &(idx, act, _, r0, r1, c0, c1) in &slots {
                            if (r0..=r1).contains(&row) && (c0..=c1).contains(&col) {
                                self.power_menu_idx = idx;
                                self.execute_power_action(act);
                                return false;
                            }
                        }
                    }
                    self.set_power_menu_open(false);
                    return false;
                }

                // Forgiving `<hostname>` touchpad/touch hitbox (`row <= 1 && col >= host_c0`):
                // works anytime in Login or Locked even when password/username is non-empty!
                if row <= 1 && col >= host_c0 {
                    if self.mode == StageMode::Locked {
                        self.mode = StageMode::Login;
                    }
                    self.set_power_menu_open(true);
                    self.power_menu_idx = 0;
                    return false;
                }

                // Row 0 VT numbers: switch VT only when unlocked, never open touch keyboard
                for &(vt_i, c0, c1) in &self.vt_pill_hitboxes {
                    if row == 0 && (c0..=c1).contains(&col) {
                        if !self.is_vt_locked() {
                            self.switch_vt(vt_i);
                        }
                        return false;
                    }
                }

                // Tapping top-right battery/timer status or companion stars reveals/toggles constellation whisper
                if self.mode != StageMode::Locked {
                    if let Some((r0, r1, c0, c1)) = self.constellation_hitbox {
                        let on_stars = (r0..=r1).contains(&row) && (c0..=c1).contains(&col);
                        let on_top_right = row == 0
                            && col >= self.canvas.cols.saturating_sub(28)
                            && col < host_c0;
                        if on_stars || on_top_right {
                            self.toggle_star_whisper(now);
                            return false;
                        }
                    }
                }

                if self.mode == StageMode::Locked {
                    self.mode = StageMode::Login;
                    self.touch_kbd_open = true;
                    self.pending_osc.push_str("\x1b]777;kbd=on\x07");
                    return false;
                }

                // Target session switcher (`↳ hyprland` / `↳ nushell`) cycles without opening keyboard
                if let Some((t_row, c0, c1)) = self.target_hitbox {
                    if row == t_row && (c0..=c1).contains(&col) {
                        self.session_idx = (self.session_idx + 1) % self.targets.len();
                        return false;
                    }
                }

                if let Some((u_row, c0, c1)) = self.user_hitbox {
                    if row == u_row && (c0..=c1).contains(&col) {
                        self.focus_field = FocusField::Username;
                        self.touch_kbd_open = true;
                        self.pending_osc.push_str("\x1b]777;kbd=on\x07");
                        return false;
                    }
                }

                if let Some((p_row, c0, c1)) = self.pw_hitbox {
                    if row == p_row && (c0..=c1).contains(&col) {
                        self.focus_field = FocusField::Password;
                        self.touch_kbd_open = true;
                        self.pending_osc.push_str("\x1b]777;kbd=on\x07");
                        return false;
                    }
                }

                // Tapping anywhere else on the open stage summons kmscon-rime's pixel keyboard
                self.touch_kbd_open = true;
                self.pending_osc.push_str("\x1b]777;kbd=on\x07");
                false
            }
        }
    }

    fn apply_logical_key(&mut self, kind: &KeyKind) -> bool {
        match kind {
            KeyKind::Tab => {
                self.session_idx = (self.session_idx + 1) % self.targets.len();
                false
            }
            KeyKind::Clear => {
                match self.focus_field {
                    FocusField::Password => self.password.clear(),
                    FocusField::Username => self.username.clear(),
                }
                false
            }
            KeyKind::Backspace => {
                match self.focus_field {
                    FocusField::Password => {
                        if !self.password.is_empty() {
                            self.password.pop();
                        } else {
                            self.focus_field = FocusField::Username;
                        }
                    }
                    FocusField::Username => {
                        self.username.pop();
                    }
                }
                false
            }
            KeyKind::Enter => {
                if self.focus_field == FocusField::Username {
                    if self.username.trim().is_empty() {
                        self.username = self.default_user.clone();
                    }
                    self.focus_field = FocusField::Password;
                    false
                } else {
                    true
                }
            }
            KeyKind::Char(ch) => {
                match self.focus_field {
                    FocusField::Username => {
                        if *ch == ' ' {
                            if !self.username.trim().is_empty() {
                                self.focus_field = FocusField::Password;
                            }
                        } else if self.username.chars().count() < 32 {
                            self.username.push(*ch);
                        }
                    }
                    FocusField::Password => {
                        if self.password.chars().count() < 128 {
                            self.password.push(*ch);
                        }
                    }
                }
                false
            }
            KeyKind::Escape
            | KeyKind::Up
            | KeyKind::Down
            | KeyKind::Left
            | KeyKind::Right
            | KeyKind::F12 => false,
        }
    }

    pub fn trigger_auth_failure(&mut self) {
        self.auth_shake_until = monotonic_sec() + 0.45;
        self.password.clear();
    }

    // ------------------------------------------------------------------------
    // Terminal Mode & Event Loop
    // ------------------------------------------------------------------------

    fn enter_stage_tty_mode(&mut self) -> Option<libc::termios> {
        let mut saved = None;
        unsafe {
            if libc::isatty(self.in_fd) == 1 {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(self.in_fd, &mut t) == 0 {
                    saved = Some(t);
                    let mut raw = t;
                    libc::cfmakeraw(&mut raw);
                    let _ = libc::tcsetattr(self.in_fd, libc::TCSANOW, &raw);
                }
            }
        }
        write_all_fd(
            self.out_fd,
            b"\x1b[?25l\x1b[0 q\x1b[r\x1b[?7l\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[2J\x1b[H",
        );
        self.canvas.invalidate();
        self.canvas.last_osc_vtlock = None;
        saved
    }

    fn leave_stage_tty_mode(
        &mut self,
        saved_termios: Option<&libc::termios>,
        clear_lower_from_row: Option<usize>,
    ) {
        let seq = if let Some(row) = clear_lower_from_row {
            format!(
                "\x1b]777;vtlock=0\x07\x1b]777;kbd=off\x07\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[r\x1b[?7h\x1b[0m\x1b[{row};1H\x1b[J\x1b[0 q\x1b[?25h"
            )
        } else {
            "\x1b]777;vtlock=0\x07\x1b]777;kbd=off\x07\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[r\x1b[?7h\x1b[0m\x1b[2J\x1b[H\x1b[0 q\x1b[?25h"
                .to_string()
        };
        write_all_fd(self.out_fd, seq.as_bytes());
        self.canvas.last_osc_vtlock = Some(false);

        if let Some(orig) = saved_termios {
            unsafe {
                if libc::isatty(self.in_fd) == 1 {
                    let _ = libc::tcsetattr(self.in_fd, libc::TCSANOW, orig);
                }
            }
        }
    }

    fn signal_bgrt_handoff_once(&mut self) {
        if self.bgrt_signaled {
            return;
        }
        self.bgrt_signaled = true;
        if let Ok(raw) = fs::read_to_string(&self.bgrt_pid_path) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                if pid > 1 {
                    unsafe {
                        let _ = libc::kill(pid, libc::SIGTERM);
                    }
                }
            }
        }
    }

    fn handle_submit(&mut self, saved_termios: Option<&libc::termios>) {
        let user = {
            let trimmed = self.username.trim();
            if trimmed.is_empty() {
                self.default_user.clone()
            } else {
                trimmed.to_string()
            }
        };
        let pw = self.password.clone();
        let target = self.targets[self.session_idx].clone();
        self.touch_kbd_open = false;

        if target.kind == SessionKind::Wayland {
            let auth_res = GreetdClient::connect(None)
                .and_then(|mut cli| cli.authenticate_and_schedule(&user, &pw, &target));
            if auth_res.is_err() {
                self.trigger_auth_failure();
                return;
            }

            self.password.clear();
            self.pending_osc
                .push_str("\x1b]777;vtlock=0\x07\x1b]777;kbd=off\x07");
            self.mode = StageMode::DesktopHandoff;
            self.handoff_start_t = monotonic_sec();

            loop {
                let now = monotonic_sec();
                if now - self.handoff_start_t >= 0.90 {
                    break;
                }
                let frame = self.render_frame(Some(now));
                if !frame.is_empty() {
                    write_all_fd(self.out_fd, &frame);
                }
                let req = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 22_000_000,
                };
                unsafe {
                    libc::nanosleep(&req, ptr::null_mut());
                }
            }

            let bg = self.current_bg(None);
            self.canvas.clear(bg);
            let room = self.room_for_vt(self.vt_num);
            let diff = self
                .canvas
                .render_diff((room.c_left, room.c_mid, room.c_right), false, "");
            if !diff.is_empty() {
                write_all_fd(self.out_fd, &diff);
            }
            write_all_fd(
                self.out_fd,
                b"\x1b]777;vtlock=0\x07\x1b]777;kbd=off\x07\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?7h\x1b[0m",
            );
            self.stop = true;
            handoff_exit_outer_kmscon(false);
        }

        // Portrait occupies 1-based rows 3..=(2 + pose_rows); place shell prompt cleanly below it
        let shell_row = (4 + self.pose_rows)
            .min(self.canvas.rows.saturating_sub(2))
            .max(2);
        let nushell = self.nushell_path.clone();
        let in_fd = self.in_fd;
        let vt_num = self.vt_num;

        // Pre-prepare clean top portrait banner (without login prompt cursor block) once PAM auth succeeds
        let pam_res = run_pam_shell_session(
            "login",
            &user,
            &pw,
            in_fd,
            vt_num,
            Some(nushell.as_str()),
            || {
                self.password.clear();
                let top_frame = self.render_shell_banner_frame(None);
                if !top_frame.is_empty() {
                    write_all_fd(self.out_fd, &top_frame);
                }
                self.leave_stage_tty_mode(saved_termios, Some(shell_row));
            },
        );

        if pam_res.is_err() {
            self.trigger_auth_failure();
            return;
        }

        self.password.clear();
        self.focus_field = FocusField::Password;
        self.touch_kbd_open = false;
        let _ = self.enter_stage_tty_mode();
    }

    pub fn run(&mut self) -> i32 {
        GOT_SIGWINCH.store(false, Ordering::SeqCst);
        GOT_SIGTERM.store(false, Ordering::SeqCst);

        unsafe {
            let mut sa_winch: libc::sigaction = std::mem::zeroed();
            sa_winch.sa_sigaction = on_sigwinch as *const () as usize;
            libc::sigemptyset(&mut sa_winch.sa_mask);
            sa_winch.sa_flags = 0;
            libc::sigaction(libc::SIGWINCH, &sa_winch, ptr::null_mut());

            let mut sa_term: libc::sigaction = std::mem::zeroed();
            sa_term.sa_sigaction = on_sigterm as *const () as usize;
            libc::sigemptyset(&mut sa_term.sa_mask);
            sa_term.sa_flags = 0;
            libc::sigaction(libc::SIGTERM, &sa_term, ptr::null_mut());
        }

        let saved_termios = self.enter_stage_tty_mode();

        let mut observer = if self.enable_dbus {
            match SystemdBootObserver::connect() {
                Ok((obs, init_snap)) => {
                    self.apply_boot_snapshot(&init_snap);
                    Some(obs)
                }
                Err(_) => {
                    self.boot_finished = true;
                    None
                }
            }
        } else {
            self.boot_finished = true;
            None
        };

        let mut leftover = String::new();
        let mut raw_bytes: Vec<u8> = Vec::with_capacity(1024);
        let mut painted_once = false;

        while !self.stop && !GOT_SIGTERM.load(Ordering::SeqCst) {
            if GOT_SIGWINCH.swap(false, Ordering::SeqCst) {
                self.handle_sigwinch();
                painted_once = false;
            }

            if let Some(obs) = &mut observer {
                let (maybe_snap, maybe_lock) = obs.poll_events();
                if let Some(locked) = maybe_lock {
                    self.set_lock_mode(locked);
                    painted_once = false;
                }
                if let Some(snap) = maybe_snap {
                    self.apply_boot_snapshot(&snap);
                }
            }

            let vt_fg = is_vt_active_on_console(&self.vt_name);
            if vt_fg && !self.was_vt_foreground {
                let _ = self.request_constellation_probe(monotonic_sec(), 3.0);
            }
            self.was_vt_foreground = vt_fg;

            // Paint at least one frame so VT switch lands on a pre-drawn canvas,
            // then hibernate at 0% CPU whenever this VT is in the background.
            if vt_fg || !painted_once {
                let frame = self.render_frame(None);
                if !frame.is_empty() {
                    write_all_fd(self.out_fd, &frame);
                }
                painted_once = true;
            }
            if vt_fg {
                self.signal_bgrt_handoff_once();
            }

            let mut pfds = [
                libc::pollfd {
                    fd: self.in_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: observer.as_ref().map(|o| o.fd()).unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = if pfds[1].fd >= 0 { 2 } else { 1 };
            let poll_ms = if vt_fg { 33 } else { 350 };
            let prc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, poll_ms) };
            if prc <= 0 {
                continue;
            }

            if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR)) != 0
                && (pfds[0].revents & libc::POLLIN) == 0
            {
                break;
            }

            if (pfds[0].revents & libc::POLLIN) != 0 {
                let mut chunk = [0u8; 1024];
                let n = unsafe {
                    libc::read(self.in_fd, chunk.as_mut_ptr() as *mut c_void, chunk.len())
                };
                if n <= 0 {
                    if n == 0 {
                        break;
                    }
                    continue;
                }
                raw_bytes.extend_from_slice(&chunk[..n as usize]);
                // Keep trailing incomplete UTF-8 sequence intact across reads
                let valid_len = match std::str::from_utf8(&raw_bytes) {
                    Ok(_) => raw_bytes.len(),
                    Err(e) => {
                        if e.error_len().is_none() {
                            e.valid_up_to()
                        } else {
                            raw_bytes.len()
                        }
                    }
                };
                if valid_len > 0 {
                    let decoded = String::from_utf8_lossy(&raw_bytes[..valid_len]);
                    leftover.push_str(&decoded);
                    raw_bytes.drain(..valid_len);

                    let (events, rem) = parse_ansi_input(&leftover);
                    leftover = rem;

                    for ev in &events {
                        if self.handle_event(ev) {
                            self.handle_submit(saved_termios.as_ref());
                            if self.stop {
                                break;
                            }
                        }
                    }
                }
            }
        }

        if !self.stop {
            self.leave_stage_tty_mode(saved_termios.as_ref(), None);
        }
        0
    }
}

fn query_winsize(fd: c_int) -> (usize, usize) {
    #[repr(C)]
    struct Winsize {
        ws_row: c_ushort,
        ws_col: c_ushort,
        ws_xpixel: c_ushort,
        ws_ypixel: c_ushort,
    }
    let mut ws = Winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        (ws.ws_col as usize, ws.ws_row as usize)
    } else {
        (136, 40)
    }
}

fn write_all_fd(fd: c_int, mut data: &[u8]) {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr() as *const c_void, data.len()) };
        if n > 0 {
            data = &data[n as usize..];
        } else {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            break;
        }
    }
}

pub fn run_cli(args: &[String]) -> i32 {
    let mut vt = std::env::var("XDG_VTNR").unwrap_or_else(|_| "tty1".to_string());
    let mut config_path = PathBuf::from(
        std::env::var("KMSCON_STAGE_CONFIG")
            .unwrap_or_else(|_| "/etc/kmscon-stage.json".to_string()),
    );
    let mut theme_dir = PathBuf::from("/run/machine-theme");
    let mut enable_dbus = true;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: kmscon-stage [--vt ttyN] [--config path] [--theme-dir dir] [--no-dbus]"
                );
                return 0;
            }
            "--no-dbus" => {
                enable_dbus = false;
            }
            "--vt" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("kmscon-stage: missing value for --vt");
                    return 2;
                };
                vt = v.clone();
            }
            "--config" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("kmscon-stage: missing value for --config");
                    return 2;
                };
                config_path = PathBuf::from(v);
            }
            "--theme-dir" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("kmscon-stage: missing value for --theme-dir");
                    return 2;
                };
                theme_dir = PathBuf::from(v);
            }
            other => {
                if let Some(v) = other.strip_prefix("--vt=") {
                    vt = v.to_string();
                } else if let Some(v) = other.strip_prefix("--config=") {
                    config_path = PathBuf::from(v);
                } else if let Some(v) = other.strip_prefix("--theme-dir=") {
                    theme_dir = PathBuf::from(v);
                } else {
                    eprintln!("kmscon-stage: unknown argument '{other}'");
                    return 2;
                }
            }
        }
        i += 1;
    }

    if vt.chars().all(|c| c.is_ascii_digit()) && !vt.is_empty() {
        vt = format!("tty{vt}");
    }

    let cfg: StageConfig = fs::read_to_string(&config_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    let mut app = KmsconStageApp::new(
        &vt,
        cfg,
        theme_dir,
        PathBuf::from("/sys/class/power_supply"),
        0,
        1,
        enable_dbus,
    );
    app.run()
}

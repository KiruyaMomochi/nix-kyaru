use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub type Rgb = (u8, u8, u8);

pub const DOT_POS: [(u8, u8); 8] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (1, 0),
    (1, 1),
    (1, 2),
    (0, 3),
    (1, 3),
];

#[inline]
pub fn clampf(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

#[inline]
pub fn clampd(x: f64, lo: f64, hi: f64) -> f64 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

#[inline]
pub fn lerpf(a: f32, b: f32, u: f32) -> f32 {
    a + (b - a) * u
}

#[inline]
pub fn lerpd(a: f64, b: f64, u: f64) -> f64 {
    a + (b - a) * u
}

#[inline]
pub fn smoothstepf(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let u = clampf((x - e0) / (e1 - e0), 0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

#[inline]
pub fn smoothstepd(e0: f64, e1: f64, x: f64) -> f64 {
    if e1 <= e0 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let u = clampd((x - e0) / (e1 - e0), 0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

#[inline]
pub fn ease_out_cubic(u: f32) -> f32 {
    let inv = 1.0 - clampf(u, 0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
pub fn lerp_rgb(c1: Rgb, c2: Rgb, u: f32) -> Rgb {
    let u = clampf(u, 0.0, 1.0);
    (
        (c1.0 as f32 + (c2.0 as f32 - c1.0 as f32) * u).round() as u8,
        (c1.1 as f32 + (c2.1 as f32 - c1.1 as f32) * u).round() as u8,
        (c1.2 as f32 + (c2.2 as f32 - c1.2 as f32) * u).round() as u8,
    )
}

#[inline]
pub fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

#[inline]
pub fn hash_unit(seed: u32) -> f32 {
    (hash_u32(seed) & 0x00ff_ffff) as f32 * (1.0 / 16_777_216.0)
}

pub fn monotonic_usec() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add((ts.tv_nsec as u64) / 1_000)
}

pub fn monotonic_sec() -> f64 {
    monotonic_usec() as f64 / 1_000_000.0
}

pub fn parse_rgb(s: &str) -> Option<Rgb> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() == 6 && !hex.contains(',') {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    let mut parts = s.split(',');
    let r: u8 = parts.next()?.trim().parse().ok()?;
    let g: u8 = parts.next()?.trim().parse().ok()?;
    let b: u8 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((r, g, b))
}

pub fn rgb_from_json(val: Option<&Value>, fallback: Rgb) -> Rgb {
    let Some(v) = val else {
        return fallback;
    };
    if let Some(arr) = v.as_array() {
        if arr.len() >= 3 {
            if let (Some(r), Some(g), Some(b)) = (arr[0].as_u64(), arr[1].as_u64(), arr[2].as_u64())
            {
                return (r.min(255) as u8, g.min(255) as u8, b.min(255) as u8);
            }
        }
    }
    if let Some(s) = v.as_str() {
        if let Some(rgb) = parse_rgb(s) {
            return rgb;
        }
    }
    fallback
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomPalette {
    pub bg: Rgb,
    pub fg: Rgb,
    pub c_left: Rgb,
    pub c_mid: Rgb,
    pub c_right: Rgb,
    pub vt_col: Rgb,
    pub dim_col: Rgb,
    pub login_col: Rgb,
}

impl Default for RoomPalette {
    fn default() -> Self {
        Self {
            bg: (23, 16, 24),
            fg: (234, 214, 206),
            c_left: (205, 156, 245),
            c_mid: (234, 155, 224),
            c_right: (243, 139, 181),
            vt_col: (219, 144, 210),
            dim_col: (124, 83, 118),
            login_col: (207, 170, 201),
        }
    }
}

#[inline]
pub fn chord_color(room: &RoomPalette, col_frac: f32, shift: f32) -> Rgb {
    let tm = clampf(col_frac + shift, 0.0, 1.0);
    if tm < 0.48 {
        lerp_rgb(room.c_left, room.c_mid, tm / 0.48)
    } else {
        lerp_rgb(room.c_mid, room.c_right, (tm - 0.48) / 0.52)
    }
}

#[derive(Clone, Debug)]
pub struct ThemeData {
    pub host_name: Option<String>,
    pub accent: Rgb,
    pub warn_amber: Rgb,
    pub err_coral: Rgb,
    pub rooms: HashMap<String, RoomPalette>,
}

impl Default for ThemeData {
    fn default() -> Self {
        let mut rooms = HashMap::new();
        for i in 1..=12 {
            rooms.insert(format!("tty{i}"), RoomPalette::default());
        }
        Self {
            host_name: None,
            accent: (242, 150, 182),
            warn_amber: (232, 186, 136),
            err_coral: (246, 174, 176),
            rooms,
        }
    }
}

impl ThemeData {
    pub fn room_for_vt(&self, vt: usize) -> RoomPalette {
        self.rooms
            .get(&format!("tty{vt}"))
            .copied()
            .or_else(|| self.rooms.get("tty1").copied())
            .or_else(|| self.rooms.values().next().copied())
            .unwrap_or_default()
    }
}

pub fn load_theme(theme_dir: &Path) -> ThemeData {
    let mut out = ThemeData::default();
    let cur_file = theme_dir.join("current.json");
    let Ok(raw) = fs::read_to_string(&cur_file) else {
        return out;
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return out;
    };

    if let Some(h) = data.get("hostName").and_then(|v| v.as_str()) {
        if !h.is_empty() {
            out.host_name = Some(h.to_string());
        }
    }
    out.accent = rgb_from_json(data.get("accent"), out.accent);
    if let Some(pal) = data.get("palette").and_then(|v| v.as_object()) {
        out.warn_amber = rgb_from_json(pal.get("light-yellow"), out.warn_amber);
        out.err_coral = rgb_from_json(pal.get("light-red"), out.err_coral);
    }
    if let Some(rooms_obj) = data.get("rooms").and_then(|v| v.as_object()) {
        let def = RoomPalette::default();
        let mut parsed = HashMap::new();
        for (k, rdata) in rooms_obj {
            parsed.insert(
                k.clone(),
                RoomPalette {
                    bg: rgb_from_json(rdata.get("bg"), def.bg),
                    fg: rgb_from_json(rdata.get("fg"), def.fg),
                    c_left: rgb_from_json(rdata.get("c_left"), def.c_left),
                    c_mid: rgb_from_json(rdata.get("c_mid"), def.c_mid),
                    c_right: rgb_from_json(rdata.get("c_right"), def.c_right),
                    vt_col: rgb_from_json(rdata.get("vt_col"), def.vt_col),
                    dim_col: rgb_from_json(rdata.get("dim_col"), def.dim_col),
                    login_col: rgb_from_json(rdata.get("login_col"), def.login_col),
                },
            );
        }
        if !parsed.is_empty() {
            out.rooms = parsed;
        }
    }
    out
}

#[derive(Clone, Debug)]
pub struct PoseSet {
    pub cols: usize,
    pub rows: usize,
    pub grids: HashMap<String, Vec<Vec<(u8, u8)>>>,
}

impl PoseSet {
    pub fn get(&self, name: &str) -> Option<&Vec<Vec<(u8, u8)>>> {
        self.grids.get(name).or_else(|| self.grids.get("open"))
    }
}

pub fn load_poses(pose_file: &Path) -> Option<PoseSet> {
    let raw = fs::read_to_string(pose_file).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    let cols = obj.get("cols").and_then(|v| v.as_u64()).unwrap_or(96) as usize;
    let rows = obj.get("rows").and_then(|v| v.as_u64()).unwrap_or(21) as usize;

    let mut grids = HashMap::new();
    for (k, v) in obj {
        if k == "cols" || k == "rows" {
            continue;
        }
        let Some(row_arr) = v.as_array() else {
            continue;
        };
        let mut grid = Vec::with_capacity(row_arr.len());
        for r_val in row_arr {
            let Some(col_arr) = r_val.as_array() else {
                continue;
            };
            let mut row_cells = Vec::with_capacity(col_arr.len());
            for cell_val in col_arr {
                if let Some(pair) = cell_val.as_array() {
                    let bits = pair.first().and_then(|x| x.as_u64()).unwrap_or(0) as u8;
                    let br = pair.get(1).and_then(|x| x.as_u64()).unwrap_or(0) as u8;
                    row_cells.push((bits, br));
                } else {
                    row_cells.push((0, 0));
                }
            }
            grid.push(row_cells);
        }
        if !grid.is_empty() {
            grids.insert(k.clone(), grid);
        }
    }

    if grids.is_empty() {
        None
    } else {
        Some(PoseSet { cols, rows, grids })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerStatus {
    pub has_battery: bool,
    pub on_battery: bool,
    pub charging_or_ac: bool,
    pub capacity: Option<u8>,
}

pub fn read_power_status(sysfs_root: &Path) -> PowerStatus {
    let Ok(entries) = fs::read_dir(sysfs_root) else {
        return PowerStatus::default();
    };

    let mut mains_online: Vec<u8> = Vec::new();
    let mut discharging = false;
    let mut charging = false;
    let mut has_battery = false;
    let mut capacities: Vec<u32> = Vec::new();

    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(ptype_raw) = fs::read_to_string(dir.join("type")) else {
            continue;
        };
        let ptype = ptype_raw.trim();
        if ptype == "Mains" || ptype == "USB" {
            if let Ok(on_raw) = fs::read_to_string(dir.join("online")) {
                match on_raw.trim() {
                    "0" => mains_online.push(0),
                    "1" => mains_online.push(1),
                    _ => {}
                }
            }
        } else if ptype == "Battery" {
            has_battery = true;
            if let Ok(st_raw) = fs::read_to_string(dir.join("status")) {
                match st_raw.trim() {
                    "Discharging" => discharging = true,
                    "Charging" | "Full" | "Not charging" => charging = true,
                    _ => {}
                }
            }
            if let Ok(cap_raw) = fs::read_to_string(dir.join("capacity")) {
                if let Ok(cap) = cap_raw.trim().parse::<u32>() {
                    capacities.push(cap.min(100));
                }
            }
        }
    }

    if !has_battery {
        return PowerStatus::default();
    }

    let on_battery = if discharging {
        true
    } else if !mains_online.is_empty() && mains_online.iter().all(|&v| v == 0) && !charging {
        true
    } else {
        false
    };

    let charging_or_ac = !on_battery && (charging || mains_online.contains(&1));
    let capacity = if capacities.is_empty() {
        None
    } else {
        let sum: u32 = capacities.iter().sum();
        Some(((sum + (capacities.len() as u32 / 2)) / capacities.len() as u32).min(100) as u8)
    };

    PowerStatus {
        has_battery: true,
        on_battery,
        charging_or_ac,
        capacity,
    }
}

pub fn is_on_battery_power(sysfs_root: &Path) -> bool {
    read_power_status(sysfs_root).on_battery
}

#[derive(Clone, Copy, Debug)]
pub struct SkyEmber {
    pub nx: f32,
    pub row: usize,
    pub bits: u8,
    pub phase: f32,
    pub col_frac: f32,
    pub vanish_start: f32,
    pub vanish_end: f32,
}

pub fn build_sky_embers(count: usize) -> Vec<SkyEmber> {
    const DOT_CHOICES: [u8; 5] = [0x02, 0x10, 0x04, 0x20, 0x12];
    let mut embers = Vec::with_capacity(count);
    for i in 0..count {
        let fi = i as f64;
        let s1 = (fi * 19.13 + 7.7).sin() * 43_758.54;
        let r1 = (s1 - s1.floor()) as f32;
        let s2 = (fi * 47.89 + 3.1).sin() * 29_183.17;
        let r2 = (s2 - s2.floor()) as f32;
        let s3 = (fi * 91.37 + 1.9).sin() * 15_823.91;
        let r3 = (s3 - s3.floor()) as f32;
        let vanish_start = 2.6 + r3 * 4.8;
        let vanish_end = vanish_start + 1.8 + r1 * 1.6;
        embers.push(SkyEmber {
            nx: r1,
            row: (3.0 + r2 * 22.0) as usize,
            bits: DOT_CHOICES[i % DOT_CHOICES.len()],
            phase: r2 * std::f32::consts::TAU,
            col_frac: r1,
            vanish_start,
            vanish_end,
        });
    }
    embers
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KmsconConfHints {
    pub font_size: Option<u32>,
    pub padding: Option<u32>,
}

pub fn parse_kmscon_conf(conf_path: &Path) -> KmsconConfHints {
    let mut hints = KmsconConfHints::default();
    let Ok(raw) = fs::read_to_string(conf_path) else {
        return hints;
    };
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(v) = line.strip_prefix("font-size=") {
            if let Ok(sz) = v.trim().parse::<u32>() {
                if sz > 0 {
                    hints.font_size = Some(sz);
                }
            }
        } else if let Some(v) = line.strip_prefix("padding=") {
            if let Ok(p) = v.trim().parse::<u32>() {
                hints.padding = Some(p);
            }
        }
    }
    hints
}

#[inline]
pub fn padded_cells(size: u32, cell: u32, padding: u32) -> u32 {
    if cell == 0 || size < cell {
        return 1;
    }
    let p = padding.min((size - cell) / 2);
    ((size - 2 * p) / cell).max(1)
}

#[derive(Clone, Copy, Debug)]
pub struct KmsconCellGeom {
    pub fw: u32,
    pub fh: u32,
    pub padding: u32,
    pub cols: u32,
    pub rows: u32,
    pub pad_x: u32,
    pub pad_y: u32,
    pub dot_radius: f32,
}

pub fn compute_kmscon_geom(lw: u32, lh: u32, hints: KmsconConfHints) -> KmsconCellGeom {
    let default_fh = ((lw.saturating_mul(2) / 120).min(lh / 40)).max(16);
    let fh = hints.font_size.filter(|&s| s >= 8).unwrap_or(default_fh);
    let fw = ((fh as f32 * 0.45).round() as u32).max(6);
    let padding = hints.padding.unwrap_or(4);
    let cols = padded_cells(lw, fw, padding);
    let rows = padded_cells(lh, fh, padding);
    let pad_x = lw.saturating_sub(cols * fw) / 2;
    let pad_y = lh.saturating_sub(rows * fh) / 2;
    let pmin = (fw as f32 * 0.5).min(fh as f32 * 0.25);
    let dot_radius = (pmin * 0.38).max(0.65);

    KmsconCellGeom {
        fw,
        fh,
        padding,
        cols,
        rows,
        pad_x,
        pad_y,
        dot_radius,
    }
}

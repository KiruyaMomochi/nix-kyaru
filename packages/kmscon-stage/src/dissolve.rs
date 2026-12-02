use crate::common::{
    build_sky_embers, chord_color, clampf, compute_kmscon_geom, ease_out_cubic, hash_unit,
    is_on_battery_power, lerp_rgb, lerpf, load_poses, load_theme, monotonic_usec, parse_kmscon_conf,
    parse_rgb, smoothstepf, KmsconCellGeom, PoseSet, Rgb, RoomPalette, ThemeData, DOT_POS,
};
use crate::sdbus::{ShutdownJobWatcher, StoppingUnitInfo};
use libc::{c_int, c_uint, c_ulong, c_void};
use std::collections::HashSet;
use std::ffi::CStr;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

static G_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: c_int) {
    G_STOP.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    G_STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, ptr::null_mut());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelOrient {
    Auto,
    Normal,
    UpsideDown,
    Right,
    Left,
}

impl PanelOrient {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "auto" => Some(Self::Auto),
            "normal" => Some(Self::Normal),
            "right" => Some(Self::Right),
            "left" => Some(Self::Left),
            "upside-down" | "upside_down" => Some(Self::UpsideDown),
            _ => None,
        }
    }

    pub fn from_bgrt_status(status: i32) -> Self {
        match (status >> 1) & 3 {
            1 => Self::Left,
            2 => Self::UpsideDown,
            3 => Self::Right,
            _ => Self::Normal,
        }
    }

    pub fn is_rotated_90(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

#[derive(Clone, Debug)]
pub struct BmpImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<Rgb>,
}

#[inline]
fn rd_le16(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}

#[inline]
fn rd_le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

#[inline]
fn rd_le32s(p: &[u8]) -> i32 {
    i32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

fn extract_masked_u8(val: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let m = mask >> shift;
    let v = (val & mask) >> shift;
    if m == 0xff {
        v as u8
    } else {
        ((v.saturating_mul(255) + (m >> 1)) / m).min(255) as u8
    }
}

pub fn load_bmp_from_bytes(data: &[u8]) -> Option<BmpImage> {
    if data.len() < 54 || &data[0..2] != b"BM" {
        return None;
    }
    let bf_off_bits = rd_le32(&data[10..14]) as usize;
    let bi_size = rd_le32(&data[14..18]) as usize;
    if bi_size < 40 || 14 + bi_size > data.len() {
        return None;
    }
    let bi_width = rd_le32s(&data[18..22]);
    let bi_height = rd_le32s(&data[22..26]);
    let bi_planes = rd_le16(&data[26..28]);
    let bi_bpp = rd_le16(&data[28..30]);
    let bi_comp = rd_le32(&data[30..34]);
    let bi_clr_used = rd_le32(&data[46..50]);

    if bi_planes != 1 || bi_width <= 0 || bi_width > 16384 || bi_height == 0 || bi_height == i32::MIN
    {
        return None;
    }
    let top_down = bi_height < 0;
    let width = bi_width as u32;
    let height = if top_down {
        (-bi_height) as u32
    } else {
        bi_height as u32
    };
    if height > 16384 {
        return None;
    }
    if bi_comp != 0 && bi_comp != 3 {
        return None;
    }
    if bi_comp == 3 && bi_bpp != 16 && bi_bpp != 32 {
        return None;
    }
    if !matches!(bi_bpp, 1 | 4 | 8 | 16 | 24 | 32) || bf_off_bits >= data.len() {
        return None;
    }

    let mut palette = [(0u8, 0u8, 0u8); 256];
    if bi_bpp <= 8 {
        let max_entries = 1u32 << bi_bpp;
        let entries = if bi_clr_used > 0 && bi_clr_used < max_entries {
            bi_clr_used
        } else {
            max_entries
        } as usize;
        let pal_off = 14 + bi_size;
        for (i, slot) in palette.iter_mut().enumerate().take(entries) {
            let off = pal_off + i * 4;
            if off + 3 >= data.len() {
                break;
            }
            *slot = (data[off + 2], data[off + 1], data[off]);
        }
    }

    let (mut r_mask, mut g_mask, mut b_mask) = if bi_bpp == 16 {
        (0x7c00u32, 0x03e0u32, 0x001fu32)
    } else {
        (0x00ff_0000u32, 0x0000_ff00u32, 0x0000_00ffu32)
    };
    if bi_comp == 3 {
        let mask_off = if bi_size >= 52 { 54 } else { 14 + bi_size };
        if mask_off + 12 <= data.len() {
            r_mask = rd_le32(&data[mask_off..mask_off + 4]);
            g_mask = rd_le32(&data[mask_off + 4..mask_off + 8]);
            b_mask = rd_le32(&data[mask_off + 8..mask_off + 12]);
        }
    }

    let w_usz = width as usize;
    let h_usz = height as usize;
    let bpp_usz = bi_bpp as usize;
    let row_stride = ((w_usz * bpp_usz + 31) / 32) * 4;
    let raw_row_bytes = (w_usz * bpp_usz + 7) / 8;

    let mut pixels = vec![(0u8, 0u8, 0u8); w_usz * h_usz];
    for row in 0..h_usz {
        let dst_y = if top_down { row } else { h_usz - 1 - row };
        let src_off = bf_off_bits + row * row_stride;
        if src_off + raw_row_bytes > data.len() {
            break;
        }
        let src = &data[src_off..src_off + raw_row_bytes];
        let dst = &mut pixels[dst_y * w_usz..(dst_y + 1) * w_usz];
        for (x, out_px) in dst.iter_mut().enumerate() {
            *out_px = match bi_bpp {
                24 => (src[x * 3 + 2], src[x * 3 + 1], src[x * 3]),
                32 => {
                    let px = rd_le32(&src[x * 4..x * 4 + 4]);
                    (
                        extract_masked_u8(px, r_mask),
                        extract_masked_u8(px, g_mask),
                        extract_masked_u8(px, b_mask),
                    )
                }
                16 => {
                    let px = rd_le16(&src[x * 2..x * 2 + 2]) as u32;
                    (
                        extract_masked_u8(px, r_mask),
                        extract_masked_u8(px, g_mask),
                        extract_masked_u8(px, b_mask),
                    )
                }
                8 => palette[src[x] as usize],
                4 => {
                    let byte = src[x >> 1];
                    let idx = if (x & 1) != 0 { byte & 0x0f } else { byte >> 4 };
                    palette[idx as usize]
                }
                1 => {
                    let byte = src[x >> 3];
                    let idx = (byte >> (7 - (x & 7))) & 1;
                    palette[idx as usize]
                }
                _ => (0, 0, 0),
            };
        }
    }

    Some(BmpImage {
        width,
        height,
        pixels,
    })
}

pub fn load_bmp_file(path: &Path) -> Option<BmpImage> {
    let data = fs::read(path).ok()?;
    load_bmp_from_bytes(&data)
}

pub fn encode_bmp_24bpp(img: &BmpImage) -> Vec<u8> {
    let w = img.width as usize;
    let h = img.height as usize;
    let stride = (w * 3 + 3) & !3;
    let data_size = stride * h;
    let file_size = 54 + data_size;
    let mut out = vec![0u8; file_size];
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(img.width as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(img.height as i32).to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&24u16.to_le_bytes());
    out[34..38].copy_from_slice(&(data_size as u32).to_le_bytes());

    for y in 0..h {
        let bmp_row = h - 1 - y;
        let dst_off = 54 + bmp_row * stride;
        let src_row = &img.pixels[y * w..(y + 1) * w];
        for (x, &(r, g, b)) in src_row.iter().enumerate() {
            let off = dst_off + x * 3;
            out[off] = b;
            out[off + 1] = g;
            out[off + 2] = r;
        }
    }
    out
}

#[inline]
fn decode_fb_chan(val: u32, offset: u32, length: u32) -> u8 {
    if length == 0 || offset >= 32 {
        return 0;
    }
    let len = length.min(32 - offset);
    let mask = if len == 32 {
        u32::MAX
    } else {
        (1u32 << len) - 1
    };
    let v = (val >> offset) & mask;
    if len == 8 {
        v as u8
    } else {
        ((v.saturating_mul(255) + (mask >> 1)) / mask).min(255) as u8
    }
}

/// Scan a raw 32bpp or 24bpp Linux `fbdev` framebuffer (`simpledrm` `/dev/fb0`) for a centered
/// UEFI GOP boot splash (`r.max(g).max(b) >= 20`), validate `box_w >= 16 && box_h >= 16` and
/// bounding-box area `<= 50%` of the screen, and crop it into an upright `BmpImage` + `(xoff, yoff)`.
#[allow(clippy::too_many_arguments)]
pub fn extract_fb_logo(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    bpp: u32,
    r_off: u32,
    r_len: u32,
    g_off: u32,
    g_len: u32,
    b_off: u32,
    b_len: u32,
) -> Option<(BmpImage, i32, i32)> {
    if width < 16 || height < 16 || !matches!(bpp, 24 | 32) {
        return None;
    }
    let bytes_pp = (bpp / 8) as usize;
    let min_stride = width as usize * bytes_pp;
    if stride < min_stride || raw.len() < (height as usize - 1) * stride + min_stride {
        return None;
    }

    let (ro, rl, go, gl, bo, bl) = if r_len == 0 && g_len == 0 && b_len == 0 {
        (16, 8, 8, 8, 0, 8)
    } else {
        (r_off, r_len, g_off, g_len, b_off, b_len)
    };

    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any_lit = false;

    for y in 0..height {
        let row = &raw[y as usize * stride..y as usize * stride + min_stride];
        for x in 0..width {
            let off = x as usize * bytes_pp;
            let px_val = if bpp == 32 {
                u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]])
            } else {
                (row[off] as u32) | ((row[off + 1] as u32) << 8) | ((row[off + 2] as u32) << 16)
            };
            let r = decode_fb_chan(px_val, ro, rl);
            let g = decode_fb_chan(px_val, go, gl);
            let b = decode_fb_chan(px_val, bo, bl);
            if r.max(g).max(b) >= 20 {
                any_lit = true;
                if x < min_x {
                    min_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if x > max_x {
                    max_x = x;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }

    if !any_lit || max_x < min_x || max_y < min_y {
        return None;
    }

    let box_w = max_x - min_x + 1;
    let box_h = max_y - min_y + 1;
    let screen_area = (width as u64) * (height as u64);
    let box_area = (box_w as u64) * (box_h as u64);
    if box_w < 16 || box_h < 16 || box_area.saturating_mul(2) > screen_area {
        return None;
    }

    let mut pixels = Vec::with_capacity((box_w * box_h) as usize);
    for y in min_y..=max_y {
        let row = &raw[y as usize * stride..y as usize * stride + min_stride];
        for x in min_x..=max_x {
            let off = x as usize * bytes_pp;
            let px_val = if bpp == 32 {
                u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]])
            } else {
                (row[off] as u32) | ((row[off + 1] as u32) << 8) | ((row[off + 2] as u32) << 16)
            };
            pixels.push((
                decode_fb_chan(px_val, ro, rl),
                decode_fb_chan(px_val, go, gl),
                decode_fb_chan(px_val, bo, bl),
            ));
        }
    }

    Some((
        BmpImage {
            width: box_w,
            height: box_h,
            pixels,
        },
        min_x as i32,
        min_y as i32,
    ))
}

pub fn save_captured_splash(
    prefix: &Path,
    img: &BmpImage,
    xoff: i32,
    yoff: i32,
) -> Result<(), String> {
    let bmp_path = PathBuf::from(format!("{}.bmp", prefix.display()));
    let json_path = PathBuf::from(format!("{}.json", prefix.display()));
    if let Some(parent) = bmp_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
    }
    let bmp_bytes = encode_bmp_24bpp(img);
    fs::write(&bmp_path, bmp_bytes).map_err(|e| format!("write {}: {e}", bmp_path.display()))?;
    let meta = serde_json::json!({
        "xoffset": xoff,
        "yoffset": yoff,
        "status": 1,
    });
    fs::write(&json_path, format!("{meta}\n"))
        .map_err(|e| format!("write {}: {e}", json_path.display()))?;
    Ok(())
}

pub fn load_captured_splash(prefix: &Path) -> Option<(BmpImage, i32, i32, i32)> {
    let bmp_path = PathBuf::from(format!("{}.bmp", prefix.display()));
    let json_path = PathBuf::from(format!("{}.json", prefix.display()));
    let img = load_bmp_file(&bmp_path)?;
    let raw_json = fs::read_to_string(&json_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw_json).ok()?;
    let xoff = val.get("xoffset")?.as_i64()? as i32;
    let yoff = val.get("yoffset")?.as_i64()? as i32;
    let status = val.get("status").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
    Some((img, xoff, yoff, status))
}

pub fn resolve_boot_bgrt_source(
    sysfs_bgrt: &Path,
    fallback_prefixes: &[PathBuf],
) -> Option<(BmpImage, Option<i32>, Option<i32>, i32)> {
    if let Some(img) = load_bmp_file(&sysfs_bgrt.join("image")) {
        let status = read_sysfs_int(sysfs_bgrt, "status").unwrap_or(1);
        let xoff = read_sysfs_int(sysfs_bgrt, "xoffset");
        let yoff = read_sysfs_int(sysfs_bgrt, "yoffset");
        return Some((img, xoff, yoff, status));
    }
    for prefix in fallback_prefixes {
        if let Some((img, cx, cy, cst)) = load_captured_splash(prefix) {
            return Some((img, Some(cx), Some(cy), cst));
        }
    }
    None
}

const FBIOGET_VSCREENINFO: c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: c_ulong = 0x4602;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

pub fn capture_early_fbdev(fb_dev: &Path, out_prefix: &Path) -> i32 {
    let Ok(c_dev) = std::ffi::CString::new(fb_dev.to_string_lossy().as_bytes()) else {
        return 0;
    };
    let fd = unsafe { libc::open(c_dev.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return 0;
    }

    let mut finfo: FbFixScreeninfo = unsafe { std::mem::zeroed() };
    let mut vinfo = FbVarScreeninfo::default();
    let ok_ioctl = unsafe {
        libc::ioctl(fd, FBIOGET_FSCREENINFO, &mut finfo) == 0
            && libc::ioctl(fd, FBIOGET_VSCREENINFO, &mut vinfo) == 0
    };
    if !ok_ioctl || finfo.smem_len == 0 || vinfo.xres < 16 || vinfo.yres < 16 {
        unsafe {
            libc::close(fd);
        }
        return 0;
    }

    let bytes_pp = (vinfo.bits_per_pixel / 8) as usize;
    let stride = if finfo.line_length > 0 {
        finfo.line_length as usize
    } else {
        vinfo.xres as usize * bytes_pp
    };
    let map_len = finfo.smem_len as usize;
    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            map_len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if ptr == libc::MAP_FAILED || ptr.is_null() {
        unsafe {
            libc::close(fd);
        }
        return 0;
    }

    let pan_off = (vinfo.yoffset as usize)
        .saturating_mul(stride)
        .saturating_add((vinfo.xoffset as usize).saturating_mul(bytes_pp));
    if pan_off < map_len {
        let slice =
            unsafe { std::slice::from_raw_parts((ptr as *const u8).add(pan_off), map_len - pan_off) };
        if let Some((logo, xoff, yoff)) = extract_fb_logo(
            slice,
            vinfo.xres,
            vinfo.yres,
            stride,
            vinfo.bits_per_pixel,
            vinfo.red.offset,
            vinfo.red.length,
            vinfo.green.offset,
            vinfo.green.length,
            vinfo.blue.offset,
            vinfo.blue.length,
        ) {
            if let Err(e) = save_captured_splash(out_prefix, &logo, xoff, yoff) {
                eprintln!("bgrt-dissolve: capture-early save failed: {e}");
            }
        }
    }

    unsafe {
        libc::munmap(ptr, map_len);
        libc::close(fd);
    }
    0
}

/// Resolve logical `(lx, ly)` placement on the upright `(lw, lh)` canvas for an ACPI BGRT image.
///
/// Per ACPI 6.5 §5.2.22, `/sys/firmware/acpi/bgrt/image` is *always* stored in its upright
/// human-readable orientation (never 90°-rotated in memory; `status` bits `[2:1]` only record
/// the rotation applied by firmware when blitting to the physical panel).
///
/// Firmware implementations on portrait-panel devices differ in what they write to
/// `xoffset`/`yoffset`:
/// - Logical upright coordinates `(lx, ly)` (e.g. GPD Pocket 4 `saren`: `pw=1600, ph=2560,
///   orient=Right, status=7, bmp=452x191, xoffset=1054, yoffset=516` where `1054 + 452/2 = 1280 = lw/2`).
/// - Physical framebuffer coordinates `(phys_x, phys_y)` of the rotated `(bh × bw)` rectangle on `(pw, ph)`.
///
/// We distinguish both cleanly by checking bounds and horizontal centering against `lw`, so
/// `blit_to_drm_fb` reproduces the upright firmware logo at `p = 0.0` without double-rotation.
pub fn resolve_bgrt_logical_offsets(
    bmp_w: u32,
    bmp_h: u32,
    sys_xoff: Option<i32>,
    sys_yoff: Option<i32>,
    pw: u32,
    ph: u32,
    orient: PanelOrient,
    bgrt_status: i32,
) -> (i32, i32) {
    let (lw, lh) = if orient.is_rotated_90() {
        (ph, pw)
    } else {
        (pw, ph)
    };
    let bw = bmp_w as i32;
    let bh = bmp_h as i32;
    let lw_i = lw as i32;
    let lh_i = lh as i32;
    let pw_i = pw as i32;
    let ph_i = ph as i32;

    let def_lx = (lw_i - bw) / 2;
    let def_ly = (lh_i * 382) / 1000 - bh / 2;

    let (Some(sx), Some(sy)) = (sys_xoff, sys_yoff) else {
        return (sys_xoff.unwrap_or(def_lx), sys_yoff.unwrap_or(def_ly));
    };

    match orient {
        PanelOrient::Normal | PanelOrient::Auto => (sx, sy),
        PanelOrient::Right | PanelOrient::Left => {
            let fits_logical = sx >= 0 && sy >= 0 && sx + bw <= lw_i && sy + bh <= lh_i;
            let fits_phys = sx >= 0 && sy >= 0 && sx + bh <= pw_i && sy + bw <= ph_i;

            // Inverse of `blit_to_drm_fb` for the rotated `(bh × bw)` bounding box on `(pw, ph)`:
            // - Right (`px = pw - 1 - ly, py = lx`): `phys_x = pw - ly - bh, phys_y = lx`
            // - Left  (`px = ly, py = ph - 1 - lx`): `phys_x = ly, phys_y = ph - lx - bw`
            let (cand_lx, cand_ly) = if orient == PanelOrient::Right {
                (sy, pw_i - sx - bh)
            } else {
                (ph_i - sy - bw, sx)
            };

            let err_logical = ((sx * 2 + bw) - lw_i).abs();
            let err_phys = ((cand_lx * 2 + bw) - lw_i).abs();

            if fits_logical && !fits_phys {
                (sx, sy)
            } else if fits_phys && !fits_logical {
                (cand_lx, cand_ly)
            } else if err_logical < err_phys {
                (sx, sy)
            } else if err_phys < err_logical {
                (cand_lx, cand_ly)
            } else if ((bgrt_status >> 1) & 3) != 0 {
                (sx, sy)
            } else {
                (cand_lx, cand_ly)
            }
        }
        PanelOrient::UpsideDown => {
            let cand_lx = pw_i - sx - bw;
            let cand_ly = ph_i - sy - bh;
            let err_logical = ((sx * 2 + bw) - lw_i).abs();
            let err_phys = ((cand_lx * 2 + bw) - lw_i).abs();
            if err_logical < err_phys {
                (sx, sy)
            } else if err_phys < err_logical {
                (cand_lx, cand_ly)
            } else if sy * 2 + bh <= lh_i + 4 {
                // Standard UEFI BGRT logos sit in the upper half (~38.2%) or dead center in upright coords
                (sx, sy)
            } else {
                (cand_lx, cand_ly)
            }
        }
    }
}

/// Map normalized `[0.0, 1.0]` touchscreen hardware coordinates `(norm_x, norm_y)` on the physical
/// panel to upright logical `(lx, ly)` canvas coordinates matching `blit_to_drm_fb`.
pub fn map_touch_to_logical(
    norm_x: f32,
    norm_y: f32,
    lw: u32,
    lh: u32,
    orient: PanelOrient,
) -> (f32, f32) {
    let u = clampf(norm_x, 0.0, 1.0);
    let v = clampf(norm_y, 0.0, 1.0);
    let max_lx = lw.saturating_sub(1) as f32;
    let max_ly = lh.saturating_sub(1) as f32;
    match orient {
        PanelOrient::Normal | PanelOrient::Auto => (u * max_lx, v * max_ly),
        PanelOrient::UpsideDown => ((1.0 - u) * max_lx, (1.0 - v) * max_ly),
        PanelOrient::Right => (v * max_lx, (1.0 - u) * max_ly),
        PanelOrient::Left => ((1.0 - v) * max_lx, u * max_ly),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DestDot {
    pub x: f32,
    pub y: f32,
    pub col_frac: f32,
    pub final_alpha: f32,
}

fn select_pose_grid<'a>(poses: &'a PoseSet, pose_name: &str) -> Option<&'a Vec<Vec<(u8, u8)>>> {
    let g = &poses.grids;
    match pose_name {
        "jito" => g
            .get("jito")
            .or_else(|| g.get("half"))
            .or_else(|| g.get("closed"))
            .or_else(|| poses.get("open")),
        "angry" => g
            .get("angry")
            .or_else(|| g.get("flinch"))
            .or_else(|| g.get("jito"))
            .or_else(|| g.get("closed"))
            .or_else(|| poses.get("open")),
        "exhale_close" => g
            .get("exhale_close")
            .or_else(|| g.get("closed"))
            .or_else(|| poses.get("open")),
        other => g
            .get(other)
            .or_else(|| g.get("closed"))
            .or_else(|| poses.get("open")),
    }
}

pub fn build_portrait_pose_dots(
    geom: &KmsconCellGeom,
    poses: Option<&PoseSet>,
    pose_name: &str,
    row_dip: i32,
) -> Vec<DestDot> {
    let mut dots = Vec::with_capacity(2300);

    if let Some(pset) = poses {
        if let Some(grid) = select_pose_grid(pset, pose_name) {
            let max_r = pset.rows.min(geom.rows.saturating_sub(3) as usize);
            let max_c = pset.cols.min(geom.cols.saturating_sub(3) as usize);
            let denom = pset.cols.saturating_sub(1).max(1) as f32;

            for (r, row_cells) in grid.iter().enumerate().take(max_r) {
                let eff_r = (2 + r as i32 + row_dip).max(0) as u32;
                if eff_r >= geom.rows {
                    continue;
                }
                for (c, &(bits, br)) in row_cells.iter().enumerate().take(max_c) {
                    if r >= 18 && c < 46 {
                        continue;
                    }
                    if bits == 0 || br == 0 {
                        continue;
                    }
                    let t_frac = c as f32 / denom;
                    let breath = 1.0 + 0.09 * (-t_frac * 2.2_f32).sin();
                    let bright = ((br as f32 / 255.0) * breath).clamp(0.02, 1.0);
                    let cell_x0 = geom.pad_x as f32 + (2 + c as u32) as f32 * geom.fw as f32;
                    let cell_y0 = geom.pad_y as f32 + eff_r as f32 * geom.fh as f32;

                    for (bit_idx, &(dx, dy)) in DOT_POS.iter().enumerate() {
                        if (bits & (1u8 << bit_idx)) != 0 {
                            let cx = cell_x0 + (2 * dx + 1) as f32 * geom.fw as f32 * 0.25;
                            let cy = cell_y0 + (2 * dy + 1) as f32 * geom.fh as f32 * 0.125;
                            dots.push(DestDot {
                                x: cx,
                                y: cy,
                                col_frac: t_frac,
                                final_alpha: bright,
                            });
                        }
                    }
                }
            }
        }
    }

    // Fallback procedural portrait arcs if stage-poses.json wasn't generated yet
    if dots.is_empty() {
        let p_cols = 96u32.min(geom.cols.saturating_sub(4));
        let p_rows = 21u32.min(geom.rows.saturating_sub(4));
        let denom = p_cols.saturating_sub(1).max(1) as f32;
        for r in 1..p_rows {
            let eff_r = (2 + r as i32 + row_dip).max(0) as u32;
            for c in 8..p_cols {
                if r >= 18 && c < 46 {
                    continue;
                }
                let nx = (c as f32 - 46.0) / 36.0;
                let ny = (r as f32 - 10.0) / 9.0;
                let ring = (nx * nx + ny * ny).sqrt();
                let left_lash = (r == 10 || r == 11) && (26..=38).contains(&c);
                let right_lash = (r == 10 || r == 11) && (52..=64).contains(&c);
                let jito_pupil = pose_name == "jito" && r == 11 && (c == 34 || c == 60);
                let hair_arc = (0.72..=1.08).contains(&ring) && ny < 0.78;
                if !(left_lash || right_lash || hair_arc || jito_pupil) {
                    continue;
                }
                let bits: u8 = if jito_pupil {
                    0xff
                } else if left_lash || right_lash {
                    0x36
                } else {
                    0x55
                };
                let t_frac = c as f32 / denom;
                let cell_x0 = geom.pad_x as f32 + (2 + c) as f32 * geom.fw as f32;
                let cell_y0 = geom.pad_y as f32 + eff_r as f32 * geom.fh as f32;
                for (bit_idx, &(dx, dy)) in DOT_POS.iter().enumerate() {
                    if (bits & (1u8 << bit_idx)) != 0 {
                        dots.push(DestDot {
                            x: cell_x0 + (2 * dx + 1) as f32 * geom.fw as f32 * 0.25,
                            y: cell_y0 + (2 * dy + 1) as f32 * geom.fh as f32 * 0.125,
                            col_frac: t_frac,
                            final_alpha: if left_lash || right_lash { 0.88 } else { 0.62 },
                        });
                    }
                }
            }
        }
    }

    dots
}

pub fn build_sky_ember_dots(geom: &KmsconCellGeom, phase_shift: f32) -> Vec<DestDot> {
    let mut dots = Vec::with_capacity(160);
    let cols_i = geom.cols as i32;
    let rows_i = geom.rows as i32;
    let sky_c0 = (cols_i - 6).min(48.max((cols_i as f32 * 0.60) as i32));
    let sky_span = 4.max(cols_i - 3 - sky_c0);
    for e in build_sky_embers(68) {
        if (e.row as i32) >= rows_i - 2 {
            continue;
        }
        let col = sky_c0 + (e.nx * sky_span as f32) as i32;
        if col < 0 || col >= cols_i {
            continue;
        }
        let twinkle = 0.45 + 0.55 * (e.phase + phase_shift).sin();
        let alpha = (twinkle * 0.58).clamp(0.03, 1.0);
        let cell_x0 = geom.pad_x as f32 + col as f32 * geom.fw as f32;
        let cell_y0 = geom.pad_y as f32 + e.row as f32 * geom.fh as f32;
        for (bit_idx, &(dx, dy)) in DOT_POS.iter().enumerate() {
            if (e.bits & (1u8 << bit_idx)) != 0 {
                dots.push(DestDot {
                    x: cell_x0 + (2 * dx + 1) as f32 * geom.fw as f32 * 0.25,
                    y: cell_y0 + (2 * dy + 1) as f32 * geom.fh as f32 * 0.125,
                    col_frac: e.col_frac,
                    final_alpha: alpha,
                });
            }
        }
    }
    dots
}

pub fn build_dest_dots(
    lw: u32,
    lh: u32,
    geom: &KmsconCellGeom,
    poses: Option<&PoseSet>,
) -> Vec<DestDot> {
    let _ = (lw, lh);
    let mut dots = build_portrait_pose_dots(geom, poses, "closed", 0);
    dots.extend(build_sky_ember_dots(geom, 0.0));
    dots
}

#[derive(Clone, Copy, Debug)]
pub struct BootStar {
    pub sx: f32,
    pub sy: f32,
    pub mx: f32,
    pub my: f32,
    pub tx: f32,
    pub ty: f32,
    pub col_frac: f32,
    pub dist_norm: f32,
    pub stagger: f32,
    pub swirl_amp: f32,
    pub swirl_phase: f32,
    pub size_scale: f32,
    pub r1: f32,
    pub r2: f32,
    pub orig_col: Rgb,
    pub final_alpha: f32,
    pub ephemeral: bool,
}

pub fn build_boot_particles(
    bmp: Option<&BmpImage>,
    xoff: i32,
    yoff: i32,
    lw: u32,
    lh: u32,
    dest_dots: &[DestDot],
) -> Vec<BootStar> {
    let scx = lw as f32 * 0.5;
    let scy = lh as f32 * 0.5;

    // Collect bright foreground pixels from BGRT logo if present
    let mut logo_samples: Vec<(f32, f32, f32, f32, Rgb)> = Vec::new();
    if let Some(img) = bmp {
        if img.width > 0 && img.height > 0 && !img.pixels.is_empty() {
            let mut fg_total = 0usize;
            for &(r, g, b) in &img.pixels {
                if r.max(g).max(b) >= 36 {
                    fg_total += 1;
                }
            }
            if fg_total > 0 {
                let desired = dest_dots.len().max(2000);
                let stride = if fg_total > desired {
                    (((fg_total as f32) / (desired as f32)).sqrt().floor() as u32).max(1)
                } else {
                    1
                };
                let lcx = xoff as f32 + img.width as f32 * 0.5;
                let lcy = yoff as f32 + img.height as f32 * 0.5;
                let logo_rad = (img.width as f32 * 0.5)
                    .hypot(img.height as f32 * 0.5)
                    .max(1.0);

                let mut y = stride / 2;
                let mut seed = 0u32;
                while y < img.height {
                    let row = &img.pixels[(y * img.width) as usize..((y + 1) * img.width) as usize];
                    let mut x = if ((y / stride) & 1) != 0 {
                        stride / 2
                    } else {
                        0
                    };
                    while x < img.width {
                        let px = row[x as usize];
                        if px.0.max(px.1).max(px.2) >= 36 {
                            let sx = xoff as f32 + x as f32;
                            let sy = yoff as f32 + y as f32;
                            let dx = sx - lcx;
                            let dy = sy - lcy;
                            let jitter = (hash_unit(seed.wrapping_mul(5).wrapping_add(7)) - 0.5) * 0.16;
                            let theta = dy.atan2(dx) + jitter;
                            let dnorm = clampf(dx.hypot(dy) / logo_rad, 0.0, 1.0);
                            logo_samples.push((sx, sy, theta, dnorm, px));
                            seed = seed.wrapping_add(1);
                        }
                        x += stride;
                    }
                    y += stride;
                }
            }
        }
    }

    logo_samples.sort_by(|a, b| a.2.total_cmp(&b.2));

    let mut sorted_dests: Vec<(f32, DestDot)> = dest_dots
        .iter()
        .enumerate()
        .map(|(i, &d)| {
            let jitter = (hash_unit(i as u32 * 13 + 3) - 0.5) * 0.14;
            let ang = (d.y - scy).atan2(d.x - scx) + jitter;
            (ang, d)
        })
        .collect();
    sorted_dests.sort_by(|a, b| a.0.total_cmp(&b.0));

    let total_particles = sorted_dests.len().max(logo_samples.len().min(2400));
    if total_particles == 0 {
        return Vec::new();
    }

    let min_dim = lw.min(lh).max(1) as f32;
    let max_swirl = (0.042 * min_dim).clamp(14.0, 66.0);
    let nebula_rad_max = (0.078 * min_dim).clamp(36.0, 112.0);
    let margin_x = 14.0_f32.min(lw as f32 * 0.05);
    let margin_y = 14.0_f32.min(lh as f32 * 0.05);
    let mut stars = Vec::with_capacity(total_particles);

    for i in 0..total_particles {
        let iu = i as u32;
        let r1 = hash_unit(iu.wrapping_mul(3).wrapping_add(1));
        let r2 = hash_unit(iu.wrapping_mul(3).wrapping_add(2));
        let r3 = hash_unit(iu.wrapping_mul(11).wrapping_add(5));
        let r4 = hash_unit(iu.wrapping_mul(17).wrapping_add(9));

        let (sx, sy, theta0, dist_norm, orig_col) = if !logo_samples.is_empty() {
            let src_idx = (i * logo_samples.len()) / total_particles;
            logo_samples[src_idx.min(logo_samples.len() - 1)]
        } else {
            // Filled golden-angle phyllotaxis nebula cluster (zero hollow ring!)
            let golden_ang = (i as f32) * 2.399_963_1 + (r2 - 0.5) * 0.42;
            let dnorm = r1.sqrt();
            let rad = dnorm * nebula_rad_max;
            let ell_x = rad * 1.18;
            let ell_y = rad * 0.86;
            (
                scx + golden_ang.cos() * ell_x,
                lh as f32 * 0.40 + golden_ang.sin() * ell_y,
                golden_ang,
                dnorm,
                (255, 255, 255),
            )
        };

        // Outer edge particles (`dist_norm ~ 1.0`) peel off first (`0.00..0.06`),
        // inner core particles peel slightly later (`0.08..0.20`) with organic jitter
        let stagger = clampf((1.0 - dist_norm) * 0.12 + r3 * 0.08, 0.0, 0.20);
        let swirl_amp = (r4 - 0.5) * 2.0 * max_swirl * (0.45 + 0.55 * r2);
        let swirl_phase = r3 * std::f32::consts::TAU;
        let size_scale = 0.78 + r4 * 0.40;

        // Stage 1 waypoint: 360° filled organic nebula bloom across the screen
        let bloom_angle = theta0 + (r1 - 0.5) * 1.52;
        let spread = (0.08 + 0.92 * r2.sqrt()) * 0.46;
        let bloom_rx = spread * lw as f32;
        let bloom_ry = spread * lh as f32;
        let mx = clampf(
            scx + bloom_angle.cos() * bloom_rx,
            margin_x,
            (lw as f32 - margin_x).max(margin_x),
        );
        let my = clampf(
            scy + bloom_angle.sin() * bloom_ry,
            margin_y,
            (lh as f32 - margin_y).max(margin_y),
        );

        let (dest, ephemeral) = if i < sorted_dests.len() {
            (sorted_dests[i].1, false)
        } else if !sorted_dests.is_empty() {
            (sorted_dests[i % sorted_dests.len()].1, true)
        } else {
            (
                DestDot {
                    x: mx,
                    y: my,
                    col_frac: clampf(mx / (lw.max(1) as f32), 0.0, 1.0),
                    final_alpha: 0.0,
                },
                true,
            )
        };

        stars.push(BootStar {
            sx,
            sy,
            mx,
            my,
            tx: dest.x,
            ty: dest.y,
            col_frac: dest.col_frac,
            dist_norm,
            stagger,
            swirl_amp,
            swirl_phase,
            size_scale,
            r1,
            r2,
            orig_col,
            final_alpha: dest.final_alpha,
            ephemeral,
        });
    }

    stars
}

#[derive(Clone, Copy, Debug)]
pub struct ShutdownStar {
    pub sx: f32,
    pub sy: f32,
    pub r0: f32,
    pub theta0: f32,
    pub col_frac: f32,
    pub init_alpha: f32,
    pub r1: f32,
    pub r2: f32,
}

pub fn build_shutdown_particles(lw: u32, lh: u32, dest_dots: &[DestDot], count: usize) -> Vec<ShutdownStar> {
    let cx = lw as f32 * 0.5;
    let cy = lh as f32 * 0.5;
    let mut out = Vec::with_capacity(count);

    for i in 0..count {
        let r1 = hash_unit(i as u32 * 7 + 11);
        let r2 = hash_unit(i as u32 * 7 + 23);
        let (sx, sy, col_frac, init_alpha) = if !dest_dots.is_empty() && i % 5 != 4 {
            let d = dest_dots[(i * 37) % dest_dots.len()];
            (d.x, d.y, d.col_frac, d.final_alpha.clamp(0.28, 0.95))
        } else {
            let x = (0.06 + r1 * 0.88) * lw as f32;
            let y = (0.06 + r2 * 0.88) * lh as f32;
            (x, y, clampf(x / lw.max(1) as f32, 0.0, 1.0), 0.52)
        };
        let dx = sx - cx;
        let dy = sy - cy;
        out.push(ShutdownStar {
            sx,
            sy,
            r0: dx.hypot(dy),
            theta0: dy.atan2(dx),
            col_frac,
            init_alpha,
            r1,
            r2,
        });
    }
    out
}

#[inline]
pub fn pack_xrgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
fn blend_pixel(dst: &mut u32, fg: Rgb, alpha_256: u32) {
    if alpha_256 == 0 {
        return;
    }
    if alpha_256 >= 256 {
        *dst = pack_xrgb(fg.0, fg.1, fg.2);
        return;
    }
    let cur = *dst;
    let br = (cur >> 16) & 0xff;
    let bg = (cur >> 8) & 0xff;
    let bb = cur & 0xff;
    let inv = 256 - alpha_256;
    let r = ((fg.0 as u32 * alpha_256 + br * inv) >> 8) as u8;
    let g = ((fg.1 as u32 * alpha_256 + bg * inv) >> 8) as u8;
    let b = ((fg.2 as u32 * alpha_256 + bb * inv) >> 8) as u8;
    *dst = pack_xrgb(r, g, b);
}

pub fn draw_star_disc(
    canvas: &mut [u32],
    lw: u32,
    lh: u32,
    cx: f32,
    cy: f32,
    radius: f32,
    col: Rgb,
    opacity: f32,
) {
    if opacity <= 0.004 || lw == 0 || lh == 0 {
        return;
    }
    let outer = radius + 0.65;
    let inner = (radius - 0.65).max(0.0);
    let x0 = (cx - outer).floor().max(0.0) as i32;
    let x1 = (cx + outer).ceil().min(lw as f32 - 1.0) as i32;
    let y0 = (cy - outer).floor().max(0.0) as i32;
    let y1 = (cy + outer).ceil().min(lh as f32 - 1.0) as i32;
    if x0 > x1 || y0 > y1 {
        return;
    }

    // Sqrt-free squared-distance feathering (~5x faster rasterization!)
    let outer2 = outer * outer;
    let inner2 = inner * inner;
    let inv_feather2 = 1.0 / (outer2 - inner2).max(0.001);
    let op256 = opacity * 256.0;
    let full_a256 = (op256 + 0.5) as u32;
    let lw_usz = lw as usize;

    for py in y0..=y1 {
        let dy = py as f32 - cy;
        let dy2 = dy * dy;
        let row = &mut canvas[py as usize * lw_usz..(py as usize + 1) * lw_usz];
        for px in x0..=x1 {
            let dx = px as f32 - cx;
            let d2 = dx * dx + dy2;
            if d2 >= outer2 {
                continue;
            }
            let a256 = if d2 <= inner2 {
                full_a256
            } else {
                let cov = (outer2 - d2) * inv_feather2;
                (op256 * cov + 0.5) as u32
            };
            blend_pixel(&mut row[px as usize], col, a256);
        }
    }
}

pub fn render_boot_frame(
    canvas: &mut [u32],
    lw: u32,
    lh: u32,
    room: &RoomPalette,
    dot_radius: f32,
    bmp: Option<&BmpImage>,
    xoff: i32,
    yoff: i32,
    stars: &[BootStar],
    progress: f32,
) {
    let p = clampf(progress, 0.0, 1.0);
    let bg_mix = if p <= 0.0 {
        0.0
    } else {
        smoothstepf(0.06, 0.84, p)
    };
    let cur_bg = if p >= 1.0 {
        room.bg
    } else {
        lerp_rgb((0, 0, 0), room.bg, bg_mix)
    };
    canvas.fill(pack_xrgb(cur_bg.0, cur_bg.1, cur_bg.2));

    // Frame 0 exact pixel-for-pixel BGRT paste onto #000000, melting smoothly across the staggered peel window
    let bmp_opacity = if p <= 0.0 {
        1.0
    } else {
        1.0 - smoothstepf(0.02, 0.25, p)
    };
    if let Some(img) = bmp {
        if !img.pixels.is_empty() && bmp_opacity > 0.002 {
            let bmp_a256 = if p <= 0.0 {
                256
            } else {
                (bmp_opacity * 256.0 + 0.5) as u32
            };
            let lw_i = lw as i32;
            let lh_i = lh as i32;
            let lw_usz = lw as usize;
            let bw_usz = img.width as usize;

            for by in 0..img.height as i32 {
                let dy = yoff + by;
                if dy < 0 || dy >= lh_i {
                    continue;
                }
                let src_row = &img.pixels[by as usize * bw_usz..(by as usize + 1) * bw_usz];
                let dst_row = &mut canvas[dy as usize * lw_usz..(dy as usize + 1) * lw_usz];
                for bx in 0..img.width as i32 {
                    let dx = xoff + bx;
                    if dx < 0 || dx >= lw_i {
                        continue;
                    }
                    let sp = src_row[bx as usize];
                    if p <= 0.0 {
                        dst_row[dx as usize] = pack_xrgb(sp.0, sp.1, sp.2);
                    } else {
                        if sp.0.max(sp.1).max(sp.2) == 0 {
                            continue;
                        }
                        blend_pixel(&mut dst_row[dx as usize], sp, bmp_a256);
                    }
                }
            }
        }
    }

    if p <= 0.0 || stars.is_empty() {
        return;
    }

    let has_bmp = bmp.is_some();

    for st in stars {
        let local_p = clampf((p - st.stagger) / (1.0 - st.stagger).max(0.05), 0.0, 1.0);
        let star_in = if has_bmp {
            smoothstepf(0.0, 0.12, p - st.stagger * 0.72)
        } else {
            smoothstepf(0.01, 0.26, local_p)
        };
        if star_in <= 0.004 && p < 1.0 {
            continue;
        }

        // 2-stage Bezier bloom with staggered peel-off + organic tangential curl-wave lateral flow
        let u_expand = ease_out_cubic(smoothstepf(0.0, 0.52 + st.r1 * 0.12, local_p));
        let u_settle = smoothstepf(0.36 + st.r2 * 0.14, 1.0, local_p);

        let wx = lerpf(st.sx, st.mx, u_expand);
        let wy = lerpf(st.sy, st.my, u_expand);
        let mut x = lerpf(wx, st.tx, u_settle);
        let mut y = lerpf(wy, st.ty, u_settle);

        if local_p > 0.0 && local_p < 1.0 {
            let cdx = st.tx - st.sx;
            let cdy = st.ty - st.sy;
            let clen_inv = 1.0 / (cdx * cdx + cdy * cdy).max(1.0).sqrt();
            let nx = -cdy * clen_inv;
            let ny = cdx * clen_inv;
            // Zero at local_p = 0.0 and local_p = 1.0, peaking mid-flight!
            let env = (local_p * std::f32::consts::PI).sin();
            let wave = env * (local_p * std::f32::consts::TAU * 0.85 + st.swirl_phase).sin();
            let offset = st.swirl_amp * wave;
            x += nx * offset;
            y += ny * offset;
        }

        let tint_u = smoothstepf(0.06, 0.50, u_expand);
        let target_c = chord_color(room, st.col_frac, 0.0);
        let col = if p >= 1.0 {
            target_c
        } else {
            lerp_rgb(st.orig_col, target_c, tint_u)
        };

        let alpha = if st.ephemeral {
            let fade_out = 1.0 - smoothstepf(0.52 + st.r1 * 0.18, 0.94, local_p);
            star_in * fade_out * 0.78
        } else if p >= 1.0 {
            st.final_alpha
        } else {
            let twinkle = 0.82 + 0.18 * (local_p * 11.5 + st.swirl_phase).sin();
            let fly_a = star_in * twinkle * 0.94;
            lerpf(fly_a, st.final_alpha, smoothstepf(0.74, 0.99, local_p))
        };

        let rad = if p >= 1.0 {
            dot_radius
        } else {
            lerpf(
                dot_radius * st.size_scale,
                dot_radius,
                smoothstepf(0.72, 0.99, local_p),
            )
        };
        draw_star_disc(canvas, lw, lh, x, y, rad, col, alpha);
    }
}

pub fn render_shutdown_frame(
    canvas: &mut [u32],
    lw: u32,
    lh: u32,
    room: &RoomPalette,
    dot_radius: f32,
    stars: &[ShutdownStar],
    progress: f32,
) {
    let p = clampf(progress, 0.0, 1.0);
    if p >= 1.0 {
        canvas.fill(0);
        return;
    }

    let bg_fade = 1.0 - smoothstepf(0.02, 0.68, p);
    let cur_bg = lerp_rgb((0, 0, 0), room.bg, bg_fade);
    canvas.fill(pack_xrgb(cur_bg.0, cur_bg.1, cur_bg.2));

    let cx = lw as f32 * 0.5;
    let cy = lh as f32 * 0.5;
    let warm_core: Rgb = (255, 245, 250);

    for st in stars {
        let u_in = smoothstepf(st.r1 * 0.10, 0.76 + st.r2 * 0.08, p);
        if u_in >= 0.998 {
            continue;
        }
        let r = st.r0 * (1.0 - u_in).powf(1.65);
        let theta = st.theta0 + u_in * (1.25 + st.r2 * 0.70);
        let x = cx + theta.cos() * r;
        let y = cy + theta.sin() * r;

        let base_c = chord_color(room, st.col_frac, 0.0);
        let col = lerp_rgb(base_c, warm_core, u_in * 0.82);
        let alpha = st.init_alpha * (1.0 - smoothstepf(0.72, 0.96, u_in));
        let rad = lerpf(dot_radius, (dot_radius * 0.55).max(0.85), u_in);
        draw_star_disc(canvas, lw, lh, x, y, rad, col, alpha);
    }

    // Converged central warm pinpoint star that shrinks and fades to pure #000000
    let core_in = smoothstepf(0.32, 0.72, p);
    let core_out = 1.0 - smoothstepf(0.76, 0.995, p);
    let core_a = core_in * core_out;
    if core_a > 0.005 {
        let shrink = smoothstepf(0.68, 0.995, p);
        let halo_r = lerpf(dot_radius * 2.4, 1.2, shrink);
        let pin_r = lerpf(dot_radius * 1.15, 0.75, shrink);
        draw_star_disc(canvas, lw, lh, cx, cy, halo_r, room.c_mid, core_a * 0.38);
        draw_star_disc(canvas, lw, lh, cx, cy, pin_r, warm_core, core_a * 0.98);
    }
}

// ============================================================================
// Interactive Shutdown Wait Stage (5x7 Dot-Matrix Glyphs, Anger Mark & Poses)
// ============================================================================

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'B' => [0x1e, 0x11, 0x11, 0x1e, 0x11, 0x11, 0x1e],
        'C' => [0x0e, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0e],
        'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'G' => [0x0e, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0f],
        'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0c],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
        'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'Q' => [0x0e, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0d],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1b, 0x11],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1f],
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1f],
        '3' => [0x1e, 0x01, 0x01, 0x0e, 0x01, 0x01, 0x1e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c],
        ':' => [0x00, 0x0c, 0x0c, 0x00, 0x0c, 0x0c, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1f, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '\\' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        '@' => [0x0e, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0e],
        '[' | '(' => [0x0e, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0e],
        ']' | ')' => [0x0e, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0e],
        '+' => [0x00, 0x04, 0x04, 0x1f, 0x04, 0x04, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        ' ' => [0; 7],
        _ => [0x00, 0x0e, 0x0a, 0x0e, 0x00, 0x00, 0x00],
    }
}

pub fn draw_dot_text(
    canvas: &mut [u32],
    lw: u32,
    lh: u32,
    x0: f32,
    y0: f32,
    step: f32,
    dot_r: f32,
    text: &str,
    col: Rgb,
    opacity: f32,
) -> f32 {
    let mut cur_x = x0;
    let adv = step * 6.2;
    for ch in text.chars() {
        if cur_x + step * 5.0 >= lw as f32 {
            break;
        }
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            if bits == 0 {
                continue;
            }
            let py = y0 + ry as f32 * step;
            for rx in 0..5 {
                if (bits & (1u8 << (4 - rx))) != 0 {
                    let px = cur_x + rx as f32 * step;
                    draw_star_disc(canvas, lw, lh, px, py, dot_r, col, opacity);
                }
            }
        }
        cur_x += adv;
    }
    cur_x - x0
}

/// Draw a tiny coral Braille/dot-matrix anger vein mark (`💢`) near the portrait's right temple.
pub fn draw_coral_anger_mark(
    canvas: &mut [u32],
    lw: u32,
    lh: u32,
    cx: f32,
    cy: f32,
    scale: f32,
    col: Rgb,
    opacity: f32,
) {
    // Four curved right-angle vein ticks arranged symmetrically around `(cx, cy)`
    const QUAD_PTS: [(f32, f32); 5] = [
        (0.32, 0.95),
        (0.34, 0.56),
        (0.42, 0.42),
        (0.56, 0.34),
        (0.95, 0.32),
    ];
    let rad = (scale * 0.16).max(1.1);
    for &(sx, sy) in &[(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        for &(ox, oy) in &QUAD_PTS {
            let px = cx + sx * ox * scale;
            let py = cy + sy * oy * scale;
            draw_star_disc(canvas, lw, lh, px, py, rad, col, opacity);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShutdownWaitVisual<'a> {
    CalmSleep,
    JitoStuck {
        unit_name: &'a str,
        elapsed_sec: f64,
    },
    AngryKill {
        unit_name: &'a str,
    },
    ExhaleRelief,
}

/// Render an interactive shutdown waiting frame (portrait pose + twinkling sky + optional stuck
/// unit amber status line / coral `💢` mark). Returns the logical `(x0, y0, x1, y1)` hit-box for
/// touch-to-kill when `JitoStuck` is displayed.
#[allow(clippy::too_many_arguments)]
pub fn render_shutdown_wait_frame(
    canvas: &mut [u32],
    lw: u32,
    lh: u32,
    geom: &KmsconCellGeom,
    room: &RoomPalette,
    warn_amber: Rgb,
    err_coral: Rgb,
    dot_radius: f32,
    poses: Option<&PoseSet>,
    visual: &ShutdownWaitVisual<'_>,
    anim_sec: f32,
) -> Option<(i32, i32, i32, i32)> {
    canvas.fill(pack_xrgb(room.bg.0, room.bg.1, room.bg.2));

    let (pose_name, row_dip, rim_tint): (&str, i32, Option<(Rgb, f32)>) = match visual {
        ShutdownWaitVisual::CalmSleep => ("closed", 0, None),
        ShutdownWaitVisual::JitoStuck { .. } => ("jito", 0, Some((warn_amber, 0.18))),
        ShutdownWaitVisual::AngryKill { .. } => ("angry", 0, Some((err_coral, 0.28))),
        ShutdownWaitVisual::ExhaleRelief => ("exhale_close", 1, None),
    };

    let portrait_dots = build_portrait_pose_dots(geom, poses, pose_name, row_dip);
    let breath_shift = 0.04 * (anim_sec * 1.35).sin();
    for d in &portrait_dots {
        let mut col = chord_color(room, d.col_frac, breath_shift);
        if let Some((rim_c, strength)) = rim_tint {
            if d.col_frac > 0.72 {
                let k = smoothstepf(0.72, 1.0, d.col_frac) * strength;
                col = lerp_rgb(col, rim_c, k);
            }
        }
        let pulse = 0.94 + 0.06 * (anim_sec * 1.6 - d.col_frac * 2.2).sin();
        draw_star_disc(
            canvas,
            lw,
            lh,
            d.x,
            d.y,
            dot_radius,
            col,
            (d.final_alpha * pulse).clamp(0.02, 1.0),
        );
    }

    for e in build_sky_ember_dots(geom, anim_sec * 2.1) {
        let mut col = chord_color(room, e.col_frac, 0.0);
        if let Some((rim_c, strength)) = rim_tint {
            col = lerp_rgb(col, rim_c, strength * 0.7);
        }
        draw_star_disc(canvas, lw, lh, e.x, e.y, dot_radius, col, e.final_alpha);
    }

    let step = (geom.fh as f32 / 9.2).clamp(2.0, 5.2);
    let txt_r = (dot_radius * 0.78).max(step * 0.34).max(0.85);
    let status_x = (geom.pad_x + 3 * geom.fw) as f32;
    let status_y = ((geom.pad_y + (2 + 21 + 2) * geom.fh) as f32)
        .min((lh as f32 - step * 11.0).max(step * 4.0));

    match visual {
        ShutdownWaitVisual::CalmSleep | ShutdownWaitVisual::ExhaleRelief => None,
        ShutdownWaitVisual::JitoStuck {
            unit_name,
            elapsed_sec,
        } => {
            let max_chars = ((lw as f32 - status_x - step * 12.0) / (step * 6.2))
                .floor()
                .max(16.0) as usize;
            let short_unit: String = unit_name
                .chars()
                .take(max_chars.saturating_sub(8).max(8))
                .collect();
            let main_txt = format!("{short_unit}  {elapsed_sec:.1}s");
            let w_main = draw_dot_text(
                canvas,
                lw,
                lh,
                status_x,
                status_y,
                step,
                txt_r,
                &main_txt,
                warn_amber,
                0.95,
            );

            let pad_x = (geom.fw as i32 * 4).max(36);
            let pad_y = (geom.fh as i32 * 2).max(36);
            let hx0 = (status_x as i32 - pad_x).max(0);
            let hy0 = (status_y as i32 - pad_y).max(0);
            let hx1 = ((status_x + w_main) as i32 + pad_x).min(lw as i32 - 1);
            let hy1 = ((status_y + step * 7.0) as i32 + pad_y).min(lh as i32 - 1);
            Some((hx0, hy0, hx1, hy1))
        }
        ShutdownWaitVisual::AngryKill { unit_name } => {
            // Right temple coordinates on the 96x21 portrait grid (`col ~ 66`, `row ~ 4`)
            let has_dedicated_angry = poses
                .map(|p| p.grids.contains_key("angry"))
                .unwrap_or(false);
            let temple_x = geom.pad_x as f32 + (2 + 66) as f32 * geom.fw as f32;
            let temple_y = geom.pad_y as f32 + (2 + 4) as f32 * geom.fh as f32;
            let mark_scale = (geom.fh as f32 * 0.72).max(11.0);
            let pop = 0.92 + 0.12 * (anim_sec * 18.0).sin().abs();
            let coral_vein: Rgb = (
                err_coral.0.max(242),
                err_coral.1.min(116),
                err_coral.2.min(132),
            );
            if !has_dedicated_angry {
                draw_coral_anger_mark(
                    canvas,
                    lw,
                    lh,
                    temple_x,
                    temple_y,
                    mark_scale * pop,
                    coral_vein,
                    0.98,
                );
            } else {
                draw_coral_anger_mark(
                    canvas,
                    lw,
                    lh,
                    temple_x,
                    temple_y,
                    mark_scale * 0.85 * pop,
                    coral_vein,
                    0.90,
                );
            }

            let kill_txt = format!("{unit_name}  [9]");
            let _ = draw_dot_text(
                canvas,
                lw,
                lh,
                status_x,
                status_y,
                step,
                txt_r,
                &kill_txt,
                err_coral,
                0.96,
            );
            None
        }
    }
}

pub fn blit_to_drm_fb(
    dst_map: &mut [u8],
    dst_stride: usize,
    pw: u32,
    ph: u32,
    canvas: &[u32],
    lw: u32,
    _lh: u32,
    orient: PanelOrient,
) {
    const TILE: usize = 32;
    let pw_usz = pw as usize;
    let ph_usz = ph as usize;
    let lw_usz = lw as usize;

    match orient {
        PanelOrient::Normal | PanelOrient::Auto => {
            for y in 0..ph_usz {
                let src = &canvas[y * lw_usz..y * lw_usz + pw_usz];
                let dst = &mut dst_map[y * dst_stride..y * dst_stride + pw_usz * 4];
                // SAFETY: u32 slice to native-endian bytes in XRGB8888
                let src_bytes =
                    unsafe { std::slice::from_raw_parts(src.as_ptr() as *const u8, pw_usz * 4) };
                dst.copy_from_slice(src_bytes);
            }
        }
        PanelOrient::UpsideDown => {
            let mut row_buf = [0u32; 512];
            for py in 0..ph_usz {
                let srow = &canvas[(ph_usz - 1 - py) * lw_usz..];
                let mut px0 = 0usize;
                while px0 < pw_usz {
                    let bw = (pw_usz - px0).min(row_buf.len());
                    for dx in 0..bw {
                        row_buf[dx] = srow[pw_usz - 1 - (px0 + dx)];
                    }
                    let dst_off = py * dst_stride + px0 * 4;
                    let dslice = unsafe {
                        std::slice::from_raw_parts_mut(dst_map[dst_off..].as_mut_ptr() as *mut u32, bw)
                    };
                    dslice.copy_from_slice(&row_buf[..bw]);
                    px0 += bw;
                }
            }
        }
        PanelOrient::Right => {
            // 32x32 L1-resident stack tile transpose + contiguous Write-Combining burst copies!
            // Exact mapping: `drow[px] = canvas[(pw_usz - 1 - px) * lw_usz + py]`
            let mut tile = [0u32; TILE * TILE];
            for py0 in (0..ph_usz).step_by(TILE) {
                let bh = (ph_usz - py0).min(TILE);
                for px0 in (0..pw_usz).step_by(TILE) {
                    let bw = (pw_usz - px0).min(TILE);
                    for dx in 0..bw {
                        let ly = pw_usz - 1 - (px0 + dx);
                        let srow = &canvas[ly * lw_usz + py0..ly * lw_usz + py0 + bh];
                        for (dy, &val) in srow.iter().enumerate() {
                            tile[dy * TILE + dx] = val;
                        }
                    }
                    for dy in 0..bh {
                        let dst_off = (py0 + dy) * dst_stride + px0 * 4;
                        let drow = unsafe {
                            std::slice::from_raw_parts_mut(
                                dst_map[dst_off..].as_mut_ptr() as *mut u32,
                                bw,
                            )
                        };
                        drow.copy_from_slice(&tile[dy * TILE..dy * TILE + bw]);
                    }
                }
            }
        }
        PanelOrient::Left => {
            // 32x32 L1-resident stack tile transpose + contiguous Write-Combining burst copies!
            // Exact mapping: `drow[px] = canvas[px * lw_usz + (ph_usz - 1 - py)]`
            let mut tile = [0u32; TILE * TILE];
            for py0 in (0..ph_usz).step_by(TILE) {
                let bh = (ph_usz - py0).min(TILE);
                let lx_base = ph_usz - py0 - bh;
                for px0 in (0..pw_usz).step_by(TILE) {
                    let bw = (pw_usz - px0).min(TILE);
                    for dx in 0..bw {
                        let ly = px0 + dx;
                        let srow = &canvas[ly * lw_usz + lx_base..ly * lw_usz + lx_base + bh];
                        for dy in 0..bh {
                            tile[dy * TILE + dx] = srow[bh - 1 - dy];
                        }
                    }
                    for dy in 0..bh {
                        let dst_off = (py0 + dy) * dst_stride + px0 * 4;
                        let drow = unsafe {
                            std::slice::from_raw_parts_mut(
                                dst_map[dst_off..].as_mut_ptr() as *mut u32,
                                bw,
                            )
                        };
                        drow.copy_from_slice(&tile[dy * TILE..dy * TILE + bw]);
                    }
                }
            }
        }
    }
}

fn write_ppm_frame(
    dir: &Path,
    frame_idx: u32,
    canvas: &[u32],
    lw: u32,
    lh: u32,
    rgb_scratch: &mut [u8],
) -> std::io::Result<()> {
    let path = dir.join(format!("frame_{frame_idx:02}.ppm"));
    let mut f = File::create(path)?;
    write!(f, "P6\n{lw} {lh}\n255\n")?;
    for (i, &px) in canvas.iter().enumerate() {
        rgb_scratch[i * 3] = ((px >> 16) & 0xff) as u8;
        rgb_scratch[i * 3 + 1] = ((px >> 8) & 0xff) as u8;
        rgb_scratch[i * 3 + 2] = (px & 0xff) as u8;
    }
    f.write_all(rgb_scratch)
}

// ============================================================================
// Direct libdrm & libsystemd FFI
// ============================================================================

#[allow(non_camel_case_types, dead_code)]
mod drm_ffi {
    use libc::{c_char, c_int, c_uint, c_void};

    pub const DRM_CAP_DUMB_BUFFER: u64 = 0x1;
    pub const DRM_MODE_CONNECTED: u32 = 1;
    pub const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;
    pub const DRM_MODE_PROP_ENUM: u32 = 1 << 3;
    pub const DRM_MODE_PAGE_FLIP_EVENT: u32 = 0x01;
    pub const DRM_FORMAT_XRGB8888: u32 =
        (b'X' as u32) | ((b'R' as u32) << 8) | ((b'2' as u32) << 16) | ((b'4' as u32) << 24);

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct drmModeModeInfo {
        pub clock: u32,
        pub hdisplay: u16,
        pub hsync_start: u16,
        pub hsync_end: u16,
        pub htotal: u16,
        pub hskew: u16,
        pub vdisplay: u16,
        pub vsync_start: u16,
        pub vsync_end: u16,
        pub vtotal: u16,
        pub vscan: u16,
        pub vrefresh: u32,
        pub flags: u32,
        pub type_: u32,
        pub name: [c_char; 32],
    }

    #[repr(C)]
    pub struct drmModeRes {
        pub count_fbs: c_int,
        pub fbs: *mut u32,
        pub count_crtcs: c_int,
        pub crtcs: *mut u32,
        pub count_connectors: c_int,
        pub connectors: *mut u32,
        pub count_encoders: c_int,
        pub encoders: *mut u32,
        pub min_width: u32,
        pub max_width: u32,
        pub min_height: u32,
        pub max_height: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct drm_mode_property_enum {
        pub value: u64,
        pub name: [c_char; 32],
    }

    #[repr(C)]
    pub struct drmModePropertyRes {
        pub prop_id: u32,
        pub flags: u32,
        pub name: [c_char; 32],
        pub count_values: c_int,
        pub values: *mut u64,
        pub count_enums: c_int,
        pub enums: *mut drm_mode_property_enum,
        pub count_blobs: c_int,
        pub blob_ids: *mut u32,
    }

    #[repr(C)]
    pub struct drmModeCrtc {
        pub crtc_id: u32,
        pub buffer_id: u32,
        pub x: u32,
        pub y: u32,
        pub width: u32,
        pub height: u32,
        pub mode_valid: c_int,
        pub mode: drmModeModeInfo,
        pub gamma_size: c_int,
    }

    #[repr(C)]
    pub struct drmModeEncoder {
        pub encoder_id: u32,
        pub encoder_type: u32,
        pub crtc_id: u32,
        pub possible_crtcs: u32,
        pub possible_clones: u32,
    }

    #[repr(C)]
    pub struct drmModeConnector {
        pub connector_id: u32,
        pub encoder_id: u32,
        pub connector_type: u32,
        pub connector_type_id: u32,
        pub connection: u32,
        pub mm_width: u32,
        pub mm_height: u32,
        pub subpixel: u32,
        pub count_modes: c_int,
        pub modes: *mut drmModeModeInfo,
        pub count_props: c_int,
        pub props: *mut u32,
        pub prop_values: *mut u64,
        pub count_encoders: c_int,
        pub encoders: *mut u32,
    }

    #[repr(C)]
    pub struct drmEventContext {
        pub version: c_int,
        pub vblank_handler: Option<
            unsafe extern "C" fn(c_int, c_uint, c_uint, c_uint, *mut c_void),
        >,
        pub page_flip_handler: Option<
            unsafe extern "C" fn(c_int, c_uint, c_uint, c_uint, *mut c_void),
        >,
        pub page_flip_handler2: Option<
            unsafe extern "C" fn(c_int, c_uint, c_uint, c_uint, c_uint, *mut c_void),
        >,
        pub sequence_handler: Option<unsafe extern "C" fn(c_int, u64, u64, u64)>,
    }

    unsafe extern "C" {
        pub fn drmGetCap(fd: c_int, capability: u64, value: *mut u64) -> c_int;
        pub fn drmSetMaster(fd: c_int) -> c_int;
        pub fn drmDropMaster(fd: c_int) -> c_int;
        pub fn drmHandleEvent(fd: c_int, evctx: *mut drmEventContext) -> c_int;

        pub fn drmModeGetResources(fd: c_int) -> *mut drmModeRes;
        pub fn drmModeFreeResources(ptr: *mut drmModeRes);
        pub fn drmModeGetConnector(fd: c_int, connector_id: u32) -> *mut drmModeConnector;
        pub fn drmModeFreeConnector(ptr: *mut drmModeConnector);
        pub fn drmModeGetEncoder(fd: c_int, encoder_id: u32) -> *mut drmModeEncoder;
        pub fn drmModeFreeEncoder(ptr: *mut drmModeEncoder);
        pub fn drmModeGetCrtc(fd: c_int, crtc_id: u32) -> *mut drmModeCrtc;
        pub fn drmModeFreeCrtc(ptr: *mut drmModeCrtc);
        pub fn drmModeGetProperty(fd: c_int, property_id: u32) -> *mut drmModePropertyRes;
        pub fn drmModeFreeProperty(ptr: *mut drmModePropertyRes);

        pub fn drmModeCreateDumbBuffer(
            fd: c_int,
            width: u32,
            height: u32,
            bpp: u32,
            flags: u32,
            handle: *mut u32,
            pitch: *mut u32,
            size: *mut u64,
        ) -> c_int;
        pub fn drmModeDestroyDumbBuffer(fd: c_int, handle: u32) -> c_int;
        pub fn drmModeMapDumbBuffer(fd: c_int, handle: u32, offset: *mut u64) -> c_int;

        pub fn drmModeAddFB(
            fd: c_int,
            width: u32,
            height: u32,
            depth: u8,
            bpp: u8,
            pitch: u32,
            bo_handle: u32,
            buf_id: *mut u32,
        ) -> c_int;
        pub fn drmModeAddFB2(
            fd: c_int,
            width: u32,
            height: u32,
            pixel_format: u32,
            bo_handles: *const u32,
            pitches: *const u32,
            offsets: *const u32,
            buf_id: *mut u32,
            flags: u32,
        ) -> c_int;
        pub fn drmModeRmFB(fd: c_int, buffer_id: u32) -> c_int;

        pub fn drmModeSetCursor(
            fd: c_int,
            crtc_id: u32,
            bo_handle: u32,
            width: u32,
            height: u32,
        ) -> c_int;
        pub fn drmModeSetCrtc(
            fd: c_int,
            crtc_id: u32,
            buffer_id: u32,
            x: u32,
            y: u32,
            connectors: *mut u32,
            count: c_int,
            mode: *mut drmModeModeInfo,
        ) -> c_int;
        pub fn drmModePageFlip(
            fd: c_int,
            crtc_id: u32,
            fb_id: u32,
            flags: u32,
            user_data: *mut c_void,
        ) -> c_int;
        pub fn drmModeDirtyFB(
            fd: c_int,
            buffer_id: u32,
            clips: *mut c_void,
            num_clips: u32,
        ) -> c_int;

        pub fn sd_notify(unset_environment: c_int, state: *const c_char) -> c_int;
    }
}

fn notify_systemd_ready(ready_fd: Option<i32>) {
    unsafe {
        let _ = drm_ffi::sd_notify(0, c"READY=1".as_ptr());
    }
    if let Some(fd) = ready_fd {
        if fd >= 0 {
            unsafe {
                let msg = b"1\n";
                let _ = libc::write(fd, msg.as_ptr() as *const c_void, msg.len());
                let _ = libc::close(fd);
            }
        }
    }
}

struct DumbFb {
    handle: u32,
    stride: u32,
    size: u64,
    fb_id: u32,
    map: *mut u8,
}

impl Default for DumbFb {
    fn default() -> Self {
        Self {
            handle: 0,
            stride: 0,
            size: 0,
            fb_id: 0,
            map: ptr::null_mut(),
        }
    }
}

struct KmsDisplay {
    fd: c_int,
    is_master: bool,
    retain_on_exit: bool,
    conn_id: u32,
    crtc_id: u32,
    mode: drm_ffi::drmModeModeInfo,
    orient: PanelOrient,
    fb: [DumbFb; 2],
    front: usize,
}

impl Drop for KmsDisplay {
    fn drop(&mut self) {
        if self.fd < 0 {
            return;
        }
        unsafe {
            for slot in &mut self.fb {
                if slot.size > 0 {
                    if !slot.map.is_null() && slot.map != libc::MAP_FAILED as *mut u8 {
                        libc::munmap(slot.map as *mut c_void, slot.size as usize);
                    }
                    if !self.retain_on_exit {
                        if slot.fb_id != 0 {
                            drm_ffi::drmModeRmFB(self.fd, slot.fb_id);
                        }
                        if slot.handle != 0 {
                            drm_ffi::drmModeDestroyDumbBuffer(self.fd, slot.handle);
                        }
                    }
                    *slot = DumbFb::default();
                }
            }
            if self.is_master && !self.retain_on_exit {
                drm_ffi::drmDropMaster(self.fd);
                self.is_master = false;
            }
            libc::close(self.fd);
            self.fd = -1;
        }
    }
}

unsafe fn query_connector_orientation(
    fd: c_int,
    conn: *const drm_ffi::drmModeConnector,
) -> PanelOrient {
    let conn_ref = unsafe { &*conn };
    for i in 0..conn_ref.count_props as usize {
        let prop_id = unsafe { *conn_ref.props.add(i) };
        let prop = unsafe { drm_ffi::drmModeGetProperty(fd, prop_id) };
        if prop.is_null() {
            continue;
        }
        let p_ref = unsafe { &*prop };
        let pname = unsafe { CStr::from_ptr(p_ref.name.as_ptr()) }.to_string_lossy();
        if pname == "panel orientation" && (p_ref.flags & drm_ffi::DRM_MODE_PROP_ENUM) != 0 {
            let val = unsafe { *conn_ref.prop_values.add(i) };
            let mut out = PanelOrient::Auto;
            for e in 0..p_ref.count_enums as usize {
                let entry = unsafe { &*p_ref.enums.add(e) };
                if entry.value == val {
                    let ename = unsafe { CStr::from_ptr(entry.name.as_ptr()) }.to_string_lossy();
                    out = match ename.as_ref() {
                        "Normal" => PanelOrient::Normal,
                        "Upside Down" => PanelOrient::UpsideDown,
                        "Right Side Up" => PanelOrient::Right,
                        "Left Side Up" => PanelOrient::Left,
                        _ => PanelOrient::Auto,
                    };
                    break;
                }
            }
            unsafe { drm_ffi::drmModeFreeProperty(prop) };
            return out;
        }
        unsafe { drm_ffi::drmModeFreeProperty(prop) };
    }
    PanelOrient::Auto
}

unsafe fn create_dumb_fb(fd: c_int, w: u32, h: u32) -> Option<DumbFb> {
    let mut fb = DumbFb::default();
    if unsafe {
        drm_ffi::drmModeCreateDumbBuffer(
            fd,
            w,
            h,
            32,
            0,
            &mut fb.handle,
            &mut fb.stride,
            &mut fb.size,
        )
    } != 0
    {
        return None;
    }

    let handles = [fb.handle, 0, 0, 0];
    let pitches = [fb.stride, 0, 0, 0];
    let offsets = [0u32, 0, 0, 0];
    let added = unsafe {
        drm_ffi::drmModeAddFB2(
            fd,
            w,
            h,
            drm_ffi::DRM_FORMAT_XRGB8888,
            handles.as_ptr(),
            pitches.as_ptr(),
            offsets.as_ptr(),
            &mut fb.fb_id,
            0,
        ) == 0
            || drm_ffi::drmModeAddFB(fd, w, h, 24, 32, fb.stride, fb.handle, &mut fb.fb_id) == 0
    };
    if !added {
        unsafe { drm_ffi::drmModeDestroyDumbBuffer(fd, fb.handle) };
        return None;
    }

    let mut map_off = 0u64;
    if unsafe { drm_ffi::drmModeMapDumbBuffer(fd, fb.handle, &mut map_off) } != 0 {
        unsafe {
            drm_ffi::drmModeRmFB(fd, fb.fb_id);
            drm_ffi::drmModeDestroyDumbBuffer(fd, fb.handle);
        }
        return None;
    }

    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            fb.size as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            map_off as libc::off_t,
        )
    };
    if ptr == libc::MAP_FAILED {
        unsafe {
            drm_ffi::drmModeRmFB(fd, fb.fb_id);
            drm_ffi::drmModeDestroyDumbBuffer(fd, fb.handle);
        }
        return None;
    }
    fb.map = ptr as *mut u8;
    unsafe {
        ptr::write_bytes(fb.map, 0, fb.size as usize);
    }
    Some(fb)
}

unsafe fn select_connector_and_crtc(
    fd: c_int,
) -> Option<(u32, u32, drm_ffi::drmModeModeInfo, PanelOrient)> {
    let mut has_dumb = 0u64;
    if unsafe { drm_ffi::drmGetCap(fd, drm_ffi::DRM_CAP_DUMB_BUFFER, &mut has_dumb) } < 0
        || has_dumb == 0
    {
        return None;
    }

    let res = unsafe { drm_ffi::drmModeGetResources(fd) };
    if res.is_null() {
        return None;
    }
    let res_ref = unsafe { &*res };
    let mut found = None;

    for pass in 0..2 {
        if found.is_some() {
            break;
        }
        for i in 0..res_ref.count_connectors as usize {
            let conn_id = unsafe { *res_ref.connectors.add(i) };
            let conn = unsafe { drm_ffi::drmModeGetConnector(fd, conn_id) };
            if conn.is_null() {
                continue;
            }
            let conn_ref = unsafe { &*conn };
            if conn_ref.connection != drm_ffi::DRM_MODE_CONNECTED || conn_ref.count_modes <= 0 {
                unsafe { drm_ffi::drmModeFreeConnector(conn) };
                continue;
            }

            let mut chosen_crtc = 0u32;
            let mut chosen_mode = unsafe { *conn_ref.modes };
            let mut active_lit = false;

            for m in 0..conn_ref.count_modes as usize {
                let m_info = unsafe { *conn_ref.modes.add(m) };
                if (m_info.type_ & drm_ffi::DRM_MODE_TYPE_PREFERRED) != 0 {
                    chosen_mode = m_info;
                    break;
                }
            }

            if conn_ref.encoder_id != 0 {
                let enc = unsafe { drm_ffi::drmModeGetEncoder(fd, conn_ref.encoder_id) };
                if !enc.is_null() {
                    let enc_ref = unsafe { &*enc };
                    if enc_ref.crtc_id != 0 {
                        chosen_crtc = enc_ref.crtc_id;
                        let crtc = unsafe { drm_ffi::drmModeGetCrtc(fd, chosen_crtc) };
                        if !crtc.is_null() {
                            let crtc_ref = unsafe { &*crtc };
                            if crtc_ref.mode_valid != 0 && crtc_ref.mode.hdisplay > 0 {
                                chosen_mode = crtc_ref.mode;
                                active_lit = true;
                            }
                            unsafe { drm_ffi::drmModeFreeCrtc(crtc) };
                        }
                    }
                    unsafe { drm_ffi::drmModeFreeEncoder(enc) };
                }
            }

            if pass == 0 && !active_lit {
                unsafe { drm_ffi::drmModeFreeConnector(conn) };
                continue;
            }

            if chosen_crtc == 0 {
                for e in 0..conn_ref.count_encoders as usize {
                    let enc_id = unsafe { *conn_ref.encoders.add(e) };
                    let enc = unsafe { drm_ffi::drmModeGetEncoder(fd, enc_id) };
                    if enc.is_null() {
                        continue;
                    }
                    let enc_ref = unsafe { &*enc };
                    for c in 0..res_ref.count_crtcs as usize {
                        if (enc_ref.possible_crtcs & (1u32 << c)) != 0 {
                            chosen_crtc = unsafe { *res_ref.crtcs.add(c) };
                            break;
                        }
                    }
                    unsafe { drm_ffi::drmModeFreeEncoder(enc) };
                    if chosen_crtc != 0 {
                        break;
                    }
                }
            }

            if chosen_crtc != 0 {
                let orient = unsafe { query_connector_orientation(fd, conn) };
                found = Some((conn_ref.connector_id, chosen_crtc, chosen_mode, orient));
                unsafe { drm_ffi::drmModeFreeConnector(conn) };
                break;
            }
            unsafe { drm_ffi::drmModeFreeConnector(conn) };
        }
    }

    unsafe { drm_ffi::drmModeFreeResources(res) };
    found
}

fn read_sysfs_int(dir: &Path, name: &str) -> Option<i32> {
    let raw = fs::read_to_string(dir.join(name)).ok()?;
    raw.trim().parse::<i32>().ok()
}

fn is_boot_vga_card(card_num: u32) -> bool {
    let p = PathBuf::from(format!("/sys/class/drm/card{card_num}/device"));
    read_sysfs_int(&p, "boot_vga") == Some(1)
}

fn sleep_ms(ms: u32) {
    let req = libc::timespec {
        tv_sec: (ms / 1000) as libc::time_t,
        tv_nsec: ((ms % 1000) as libc::c_long) * 1_000_000,
    };
    unsafe {
        libc::nanosleep(&req, ptr::null_mut());
    }
}

fn open_drm_display(card_path: Option<&Path>, wait_master: bool) -> Option<KmsDisplay> {
    let mut picked = None;

    if let Some(p) = card_path {
        let c_path = std::ffi::CString::new(p.to_string_lossy().as_bytes()).ok()?;
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            eprintln!("bgrt-dissolve: cannot open '{}'", p.display());
            return None;
        }
        if let Some((conn_id, crtc_id, mode, orient)) = unsafe { select_connector_and_crtc(fd) } {
            picked = Some((fd, conn_id, crtc_id, mode, orient));
        } else {
            unsafe { libc::close(fd) };
            eprintln!("bgrt-dissolve: no connected dumb-buffer display on '{}'", p.display());
            return None;
        }
    } else {
        for attempt in 0..30 {
            if G_STOP.load(Ordering::SeqCst) || picked.is_some() {
                break;
            }
            for pass in 0..2 {
                if picked.is_some() {
                    break;
                }
                for c in 0..16 {
                    if pass == 0 && !is_boot_vga_card(c) {
                        continue;
                    }
                    let Ok(c_path) = std::ffi::CString::new(format!("/dev/dri/card{c}")) else {
                        continue;
                    };
                    let fd =
                        unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
                    if fd < 0 {
                        continue;
                    }
                    if let Some((conn_id, crtc_id, mode, orient)) =
                        unsafe { select_connector_and_crtc(fd) }
                    {
                        picked = Some((fd, conn_id, crtc_id, mode, orient));
                        break;
                    }
                    unsafe { libc::close(fd) };
                }
            }
            if picked.is_none() && attempt + 1 < 30 {
                sleep_ms(25);
            }
        }
    }

    let (fd, conn_id, crtc_id, mode, orient) = picked?;
    let mut is_master = false;
    let master_tries = if wait_master { 25 } else { 3 };
    for t in 0..master_tries {
        if unsafe { drm_ffi::drmSetMaster(fd) } == 0 {
            is_master = true;
            break;
        }
        if t + 1 < master_tries {
            sleep_ms(20);
        }
    }

    let pw = mode.hdisplay as u32;
    let ph = mode.vdisplay as u32;
    let (Some(fb0), Some(fb1)) = (
        unsafe { create_dumb_fb(fd, pw, ph) },
        unsafe { create_dumb_fb(fd, pw, ph) },
    ) else {
        if is_master {
            unsafe { drm_ffi::drmDropMaster(fd) };
        }
        unsafe { libc::close(fd) };
        eprintln!("bgrt-dissolve: failed to allocate DRM dumb buffers");
        return None;
    };

    Some(KmsDisplay {
        fd,
        is_master,
        retain_on_exit: false,
        conn_id,
        crtc_id,
        mode,
        orient,
        fb: [fb0, fb1],
        front: 0,
    })
}

unsafe extern "C" fn on_page_flip(
    _fd: c_int,
    _seq: c_uint,
    _tv_sec: c_uint,
    _tv_usec: c_uint,
    user_data: *mut c_void,
) {
    if !user_data.is_null() {
        unsafe {
            *(user_data as *mut bool) = false;
        }
    }
}

fn wait_page_flip(fd: c_int, pending: &mut bool, timeout_ms: c_int) -> bool {
    let mut ev = drm_ffi::drmEventContext {
        version: 2,
        vblank_handler: None,
        page_flip_handler: Some(on_page_flip),
        page_flip_handler2: None,
        sequence_handler: None,
    };
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    while *pending {
        pfd.revents = 0;
        let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if r < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                if G_STOP.load(Ordering::SeqCst) {
                    return false;
                }
                continue;
            }
            return false;
        }
        if r == 0 {
            return false;
        }
        if (pfd.revents & libc::POLLIN) != 0 {
            if unsafe { drm_ffi::drmHandleEvent(fd, &mut ev) } != 0 {
                return false;
            }
        }
    }
    true
}

// ============================================================================
// CLI & Orchestration
// ============================================================================

#[derive(Clone, Debug)]
pub struct DissolveConfig {
    pub bmp_path: Option<PathBuf>,
    pub sysfs_bgrt: PathBuf,
    pub captured_prefixes: Vec<PathBuf>,
    pub capture_early_prefix: Option<PathBuf>,
    pub fbdev_path: PathBuf,
    pub sysfs_power: PathBuf,
    pub theme_dir: PathBuf,
    pub poses_path: Option<PathBuf>,
    pub card_path: Option<PathBuf>,
    pub pid_file: Option<PathBuf>,
    pub dump_ppm_dir: Option<PathBuf>,
    pub dump_frames: u32,
    pub offline_width: u32,
    pub offline_height: u32,
    pub xoffset: Option<i32>,
    pub yoffset: Option<i32>,
    pub duration_ms: u32,
    pub hold_timeout_ms: u32,
    pub dot_radius_override: Option<f32>,
    pub orient: PanelOrient,
    pub oled_battery_black: bool,
    pub hold_until_signal: bool,
    pub shutdown_mode: bool,
    pub ready_fd: Option<i32>,
    pub bg_override: Option<Rgb>,
    pub c_left_override: Option<Rgb>,
    pub c_mid_override: Option<Rgb>,
    pub c_right_override: Option<Rgb>,
}

impl Default for DissolveConfig {
    fn default() -> Self {
        Self {
            bmp_path: None,
            sysfs_bgrt: PathBuf::from("/sys/firmware/acpi/bgrt"),
            captured_prefixes: vec![
                PathBuf::from("/efi/EFI/el2/bgrt"),
                PathBuf::from("/boot/EFI/el2/bgrt"),
                PathBuf::from("/run/bgrt-captured"),
            ],
            capture_early_prefix: None,
            fbdev_path: PathBuf::from("/dev/fb0"),
            sysfs_power: PathBuf::from("/sys/class/power_supply"),
            theme_dir: PathBuf::from("/run/machine-theme"),
            poses_path: None,
            card_path: None,
            pid_file: None,
            dump_ppm_dir: None,
            dump_frames: 36,
            offline_width: 1600,
            offline_height: 1000,
            xoffset: None,
            yoffset: None,
            duration_ms: 1150,
            hold_timeout_ms: 8000,
            dot_radius_override: None,
            orient: PanelOrient::Auto,
            oled_battery_black: false,
            hold_until_signal: false,
            shutdown_mode: false,
            ready_fd: None,
            bg_override: None,
            c_left_override: None,
            c_mid_override: None,
            c_right_override: None,
        }
    }
}

impl DissolveConfig {
    pub fn resolve_theme_room_and_poses(&self) -> (ThemeData, RoomPalette, Option<PoseSet>) {
        let theme = load_theme(&self.theme_dir);
        let mut room = theme.room_for_vt(1);
        if self.oled_battery_black && is_on_battery_power(&self.sysfs_power) {
            room.bg = (0, 0, 0);
        }
        if let Some(bg) = self.bg_override {
            room.bg = bg;
        }
        if let Some(cl) = self.c_left_override {
            room.c_left = cl;
        }
        if let Some(cm) = self.c_mid_override {
            room.c_mid = cm;
        }
        if let Some(cr) = self.c_right_override {
            room.c_right = cr;
        }

        let pose_file = self
            .poses_path
            .clone()
            .unwrap_or_else(|| self.theme_dir.join("stage-poses.json"));
        let poses = load_poses(&pose_file);
        (theme, room, poses)
    }

    pub fn resolve_room_and_poses(&self) -> (RoomPalette, Option<PoseSet>) {
        let (_, room, poses) = self.resolve_theme_room_and_poses();
        (room, poses)
    }
}

// ============================================================================
// Non-blocking /dev/input/event* Reader (EVIOCGRAB=0, Keyboard + Rotated Touch)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawInputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawInputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    type_: u16,
    code: u16,
    value: i32,
}

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;

const KEY_BACKSPACE: u16 = 14;
const KEY_ENTER: u16 = 28;
const KEY_LEFTCTRL: u16 = 29;
const KEY_C: u16 = 46;
const KEY_KPENTER: u16 = 96;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_DELETE: u16 = 111;
const BTN_TOUCH: u16 = 0x14a;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

#[inline]
fn eviocgabs_req(abs_code: u16) -> c_ulong {
    let dir_read = 2u64 << 30;
    let sz = (std::mem::size_of::<RawInputAbsInfo>() as u64) << 16;
    let ty = (b'E' as u64) << 8;
    (dir_read | sz | ty | (0x40 + abs_code as u64)) as c_ulong
}

fn query_abs_range(fd: c_int, mt_code: u16, legacy_code: u16) -> Option<(i32, i32)> {
    for code in [mt_code, legacy_code] {
        let mut info = RawInputAbsInfo::default();
        let rc = unsafe { libc::ioctl(fd, eviocgabs_req(code), &mut info) };
        if rc >= 0 && info.maximum > info.minimum {
            return Some((info.minimum, info.maximum));
        }
    }
    None
}

struct EvdevNode {
    fd: c_int,
    x_range: Option<(i32, i32)>,
    y_range: Option<(i32, i32)>,
    cur_x: i32,
    cur_y: i32,
    saw_x: bool,
    saw_y: bool,
    touch_just_pressed: bool,
    ctrl_down: bool,
}

struct EvdevKillListener {
    nodes: Vec<EvdevNode>,
}

impl Drop for EvdevKillListener {
    fn drop(&mut self) {
        for n in self.nodes.drain(..) {
            if n.fd >= 0 {
                unsafe {
                    libc::close(n.fd);
                }
            }
        }
    }
}

impl EvdevKillListener {
    fn open_all() -> Self {
        let mut nodes = Vec::new();
        let Ok(entries) = fs::read_dir("/dev/input") else {
            return Self { nodes };
        };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if !s.starts_with("event") {
                continue;
            }
            let Ok(c_path) = std::ffi::CString::new(entry.path().to_string_lossy().as_bytes())
            else {
                continue;
            };
            // Non-blocking read-only open with EVIOCGRAB=0 (never grab devices!)
            let fd = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                continue;
            }
            let x_range = query_abs_range(fd, ABS_MT_POSITION_X, ABS_X);
            let y_range = query_abs_range(fd, ABS_MT_POSITION_Y, ABS_Y);
            nodes.push(EvdevNode {
                fd,
                x_range,
                y_range,
                cur_x: 0,
                cur_y: 0,
                saw_x: false,
                saw_y: false,
                touch_just_pressed: false,
                ctrl_down: false,
            });
        }
        Self { nodes }
    }

    fn poll_kill_trigger(
        &mut self,
        lw: u32,
        lh: u32,
        orient: PanelOrient,
        hitbox: Option<(i32, i32, i32, i32)>,
        allow_trigger: bool,
    ) -> bool {
        let ev_sz = std::mem::size_of::<RawInputEvent>();
        let mut triggered = false;

        for node in &mut self.nodes {
            let mut buf = [RawInputEvent {
                tv_sec: 0,
                tv_usec: 0,
                type_: 0,
                code: 0,
                value: 0,
            }; 32];

            loop {
                let n = unsafe {
                    libc::read(
                        node.fd,
                        buf.as_mut_ptr() as *mut c_void,
                        buf.len() * ev_sz,
                    )
                };
                if n < ev_sz as isize {
                    break;
                }
                let count = (n as usize) / ev_sz;
                for ev in &buf[..count] {
                    match ev.type_ {
                        EV_KEY => {
                            if ev.code == KEY_LEFTCTRL || ev.code == KEY_RIGHTCTRL {
                                node.ctrl_down = ev.value != 0;
                            } else if ev.code == BTN_TOUCH {
                                if ev.value == 1 {
                                    node.touch_just_pressed = true;
                                }
                            } else if ev.value == 1 && allow_trigger {
                                let is_kill_key = matches!(
                                    ev.code,
                                    KEY_ENTER | KEY_KPENTER | KEY_DELETE | KEY_BACKSPACE
                                ) || (node.ctrl_down && ev.code == KEY_C);
                                if is_kill_key {
                                    triggered = true;
                                }
                            }
                        }
                        EV_ABS => match ev.code {
                            ABS_X | ABS_MT_POSITION_X => {
                                node.cur_x = ev.value;
                                node.saw_x = true;
                            }
                            ABS_Y | ABS_MT_POSITION_Y => {
                                node.cur_y = ev.value;
                                node.saw_y = true;
                            }
                            ABS_MT_TRACKING_ID => {
                                if ev.value >= 0 {
                                    node.touch_just_pressed = true;
                                }
                            }
                            _ => {}
                        },
                        EV_SYN if ev.code == SYN_REPORT => {
                            if node.touch_just_pressed {
                                node.touch_just_pressed = false;
                                if allow_trigger && node.saw_x && node.saw_y {
                                    if let (Some((xmin, xmax)), Some((ymin, ymax)), Some((hx0, hy0, hx1, hy1))) =
                                        (node.x_range, node.y_range, hitbox)
                                    {
                                        let u = (node.cur_x - xmin) as f32
                                            / (xmax - xmin).max(1) as f32;
                                        let v = (node.cur_y - ymin) as f32
                                            / (ymax - ymin).max(1) as f32;
                                        let (lx, ly) = map_touch_to_logical(u, v, lw, lh, orient);
                                        let lxi = lx.round() as i32;
                                        let lyi = ly.round() as i32;
                                        if lxi >= hx0 && lxi <= hx1 && lyi >= hy0 && lyi <= hy1 {
                                            triggered = true;
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        triggered
    }
}

struct PidFileGuard(Option<PathBuf>);

impl PidFileGuard {
    fn create(path: Option<&Path>) -> Self {
        let Some(p) = path else {
            return Self(None);
        };
        let _ = fs::write(p, format!("{}\n", std::process::id()));
        Self(Some(p.to_path_buf()))
    }
}

impl Drop for PidFileGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

pub fn run_offline_ppm(
    cfg: &DissolveConfig,
    bmp: Option<&BmpImage>,
    sys_xoff: Option<i32>,
    sys_yoff: Option<i32>,
) -> i32 {
    let Some(out_dir) = &cfg.dump_ppm_dir else {
        return 1;
    };
    if let Err(e) = fs::create_dir_all(out_dir) {
        eprintln!("bgrt-dissolve: mkdir '{}' failed: {e}", out_dir.display());
        return 1;
    }

    let lw = cfg.offline_width;
    let lh = cfg.offline_height;
    let (room, poses) = cfg.resolve_room_and_poses();
    let hints = parse_kmscon_conf(&cfg.theme_dir.join("kmscon/tty1/kmscon.conf"));
    let geom = compute_kmscon_geom(lw, lh, hints);
    let dot_radius = cfg.dot_radius_override.unwrap_or(geom.dot_radius);
    let dest_dots = build_dest_dots(lw, lh, &geom, poses.as_ref());

    let (xoff, yoff) = if let Some(img) = bmp {
        (
            cfg.xoffset
                .or(sys_xoff)
                .unwrap_or((lw as i32 - img.width as i32) / 2),
            cfg.yoffset
                .or(sys_yoff)
                .unwrap_or((lh as i32 * 382) / 1000 - img.height as i32 / 2),
        )
    } else {
        (0, 0)
    };

    let frames = cfg.dump_frames.max(2);
    let mut canvas = vec![0u32; (lw * lh) as usize];
    let mut scratch = vec![0u8; (lw * lh * 3) as usize];

    if cfg.shutdown_mode {
        let stars = build_shutdown_particles(lw, lh, &dest_dots, 900);
        for f in 0..frames {
            if G_STOP.load(Ordering::SeqCst) {
                break;
            }
            let p = f as f32 / (frames - 1) as f32;
            render_shutdown_frame(&mut canvas, lw, lh, &room, dot_radius, &stars, p);
            if let Err(e) = write_ppm_frame(out_dir, f, &canvas, lw, lh, &mut scratch) {
                eprintln!("bgrt-dissolve: write ppm failed: {e}");
                return 1;
            }
        }
    } else {
        let stars = build_boot_particles(bmp, xoff, yoff, lw, lh, &dest_dots);
        for f in 0..frames {
            if G_STOP.load(Ordering::SeqCst) {
                break;
            }
            let p = f as f32 / (frames - 1) as f32;
            render_boot_frame(&mut canvas, lw, lh, &room, dot_radius, bmp, xoff, yoff, &stars, p);
            if let Err(e) = write_ppm_frame(out_dir, f, &canvas, lw, lh, &mut scratch) {
                eprintln!("bgrt-dissolve: write ppm failed: {e}");
                return 1;
            }
        }
    }
    0
}

fn sleep_us(us: u64) {
    if us == 0 {
        return;
    }
    let req = libc::timespec {
        tv_sec: (us / 1_000_000) as libc::time_t,
        tv_nsec: ((us % 1_000_000) * 1_000) as libc::c_long,
    };
    unsafe {
        libc::nanosleep(&req, ptr::null_mut());
    }
}

#[allow(clippy::too_many_arguments)]
fn present_drm_frame(
    dctx: &mut KmsDisplay,
    can_pageflip: &mut bool,
    frame_start_us: u64,
    canvas: &[u32],
    lw: u32,
    lh: u32,
    pw: u32,
    ph: u32,
    orient: PanelOrient,
) {
    let back = dctx.front ^ 1;
    {
        let back_slice = unsafe {
            std::slice::from_raw_parts_mut(dctx.fb[back].map, dctx.fb[back].size as usize)
        };
        blit_to_drm_fb(
            back_slice,
            dctx.fb[back].stride as usize,
            pw,
            ph,
            canvas,
            lw,
            lh,
            orient,
        );
    }

    if *can_pageflip {
        let mut pending = true;
        let r = unsafe {
            drm_ffi::drmModePageFlip(
                dctx.fd,
                dctx.crtc_id,
                dctx.fb[back].fb_id,
                drm_ffi::DRM_MODE_PAGE_FLIP_EVENT,
                &mut pending as *mut bool as *mut c_void,
            )
        };
        if r == 0 {
            if wait_page_flip(dctx.fd, &mut pending, 200) {
                dctx.front = back;
            } else if G_STOP.load(Ordering::SeqCst) {
                let _ = wait_page_flip(dctx.fd, &mut pending, 40);
            }
            return;
        }
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if err == libc::EBUSY {
            sleep_us(800);
            return;
        }
        *can_pageflip = false;
    }

    if unsafe {
        drm_ffi::drmModeSetCrtc(
            dctx.fd,
            dctx.crtc_id,
            dctx.fb[back].fb_id,
            0,
            0,
            &mut dctx.conn_id,
            1,
            &mut dctx.mode,
        )
    } == 0
    {
        unsafe {
            let _ = drm_ffi::drmModeDirtyFB(dctx.fd, dctx.fb[back].fb_id, ptr::null_mut(), 0);
        }
        dctx.front = back;
    }

    // Pace fallback SetCrtc to native panel refresh (e.g. 8333us @ 120Hz, 6944us @ 144Hz)
    // without adding an unconditional 16ms sleep on top of vblank!
    let hz = dctx.mode.vrefresh.clamp(60, 165) as u64;
    let frame_budget_us = 1_000_000 / hz;
    let elapsed_us = monotonic_usec().saturating_sub(frame_start_us);
    if elapsed_us + 300 < frame_budget_us {
        sleep_us(frame_budget_us - elapsed_us);
    }
}

enum ShutdownKillAnim {
    None,
    Angry { unit_name: String, until_us: u64 },
    Exhale { until_us: u64 },
}

pub fn run_drm_transition(
    cfg: &DissolveConfig,
    raw_bmp: Option<&BmpImage>,
    from_sysfs_bgrt: bool,
    sys_xoff: Option<i32>,
    sys_yoff: Option<i32>,
    bgrt_status: i32,
) -> i32 {
    let _pid_guard = PidFileGuard::create(cfg.pid_file.as_deref());

    let Some(mut dctx) = open_drm_display(cfg.card_path.as_deref(), cfg.shutdown_mode) else {
        if cfg.card_path.is_some() {
            return 1;
        }
        // Never block boot/shutdown if no dumb-buffer display is attached
        notify_systemd_ready(cfg.ready_fd);
        return 0;
    };

    let mut orient = cfg.orient;
    if orient == PanelOrient::Auto {
        orient = dctx.orient;
        if orient == PanelOrient::Auto {
            orient = PanelOrient::from_bgrt_status(bgrt_status);
        }
    }

    let pw = dctx.mode.hdisplay as u32;
    let ph = dctx.mode.vdisplay as u32;
    let (lw, lh) = if orient.is_rotated_90() {
        (ph, pw)
    } else {
        (pw, ph)
    };

    let (theme, room, poses) = cfg.resolve_theme_room_and_poses();
    let hints = parse_kmscon_conf(&cfg.theme_dir.join("kmscon/tty1/kmscon.conf"));
    let geom = compute_kmscon_geom(lw, lh, hints);
    let dot_radius = cfg.dot_radius_override.unwrap_or(geom.dot_radius);
    let mut dest_dots = build_dest_dots(lw, lh, &geom, poses.as_ref());

    let mut owned_log_bmp: Option<BmpImage> = None;
    let mut log_xoff = 0i32;
    let mut log_yoff = 0i32;

    if !cfg.shutdown_mode {
        if let Some(img) = raw_bmp {
            // Keep the ACPI BGRT BMP upright (never 90°-rotate an upright BGRT image!)
            owned_log_bmp = Some(img.clone());
            if from_sysfs_bgrt && cfg.xoffset.is_none() && cfg.yoffset.is_none() {
                let (lx, ly) = resolve_bgrt_logical_offsets(
                    img.width,
                    img.height,
                    sys_xoff,
                    sys_yoff,
                    pw,
                    ph,
                    orient,
                    bgrt_status,
                );
                log_xoff = lx;
                log_yoff = ly;
            } else {
                log_xoff = cfg
                    .xoffset
                    .or(sys_xoff)
                    .unwrap_or((lw as i32 - img.width as i32) / 2);
                log_yoff = cfg
                    .yoffset
                    .or(sys_yoff)
                    .unwrap_or((lh as i32 * 382) / 1000 - img.height as i32 / 2);
            }
        }
    }

    let mut canvas = vec![0u32; (lw * lh) as usize];

    unsafe {
        let _ = drm_ffi::drmModeSetCursor(dctx.fd, dctx.crtc_id, 0, 0, 0);
    }

    let mut notified_ready = false;
    let mut can_pageflip = true;

    if cfg.shutdown_mode {
        let init_us = monotonic_usec();
        let mut job_watcher = ShutdownJobWatcher::connect(init_us);
        let mut cur_stopping: Vec<StoppingUnitInfo> = job_watcher
            .as_mut()
            .and_then(|w| w.poll_stopping_units(init_us))
            .unwrap_or_default();

        // Present initial frame immediately via SetCrtc
        dctx.front = 0;
        if cur_stopping.is_empty() {
            let init_stars = build_shutdown_particles(lw, lh, &dest_dots, 920);
            render_shutdown_frame(&mut canvas, lw, lh, &room, dot_radius, &init_stars, 0.0);
        } else {
            let _ = render_shutdown_wait_frame(
                &mut canvas,
                lw,
                lh,
                &geom,
                &room,
                theme.warn_amber,
                theme.err_coral,
                dot_radius,
                poses.as_ref(),
                &ShutdownWaitVisual::CalmSleep,
                0.0,
            );
        }

        {
            let fb0_slice = unsafe {
                std::slice::from_raw_parts_mut(dctx.fb[0].map, dctx.fb[0].size as usize)
            };
            blit_to_drm_fb(
                fb0_slice,
                dctx.fb[0].stride as usize,
                pw,
                ph,
                &canvas,
                lw,
                lh,
                orient,
            );
        }
        if unsafe {
            drm_ffi::drmModeSetCrtc(
                dctx.fd,
                dctx.crtc_id,
                dctx.fb[0].fb_id,
                0,
                0,
                &mut dctx.conn_id,
                1,
                &mut dctx.mode,
            )
        } != 0
        {
            eprintln!("bgrt-dissolve: drmModeSetCrtc failed");
            notify_systemd_ready(cfg.ready_fd);
            return if cfg.card_path.is_some() { 1 } else { 0 };
        }

        notify_systemd_ready(cfg.ready_fd);
        notified_ready = true;

        // Interactive Shutdown Waiting Path while slow stop jobs are active (hard cap 18.0s)
        if !cur_stopping.is_empty() {
            let wait_start_us = monotonic_usec();
            let hard_cap_us: u64 = 18_000_000;
            let mut last_poll_us = wait_start_us;
            let mut evdev: Option<EvdevKillListener> = None;
            let mut killed_units: HashSet<String> = HashSet::new();
            let mut kill_anim = ShutdownKillAnim::None;
            let mut end_pose = ("closed", 0i32);

            while !G_STOP.load(Ordering::SeqCst) {
                let now_us = monotonic_usec();
                let wait_elapsed_us = now_us.saturating_sub(wait_start_us);
                if wait_elapsed_us >= hard_cap_us {
                    break;
                }
                let anim_sec = wait_elapsed_us as f32 / 1_000_000.0;

                if now_us.saturating_sub(last_poll_us) >= 90_000 {
                    last_poll_us = now_us;
                    match job_watcher.as_mut().and_then(|w| w.poll_stopping_units(now_us)) {
                        Some(list) => cur_stopping = list,
                        None => {
                            job_watcher = None;
                            cur_stopping.clear();
                        }
                    }
                }

                match &kill_anim {
                    ShutdownKillAnim::Angry {
                        unit_name,
                        until_us,
                    } => {
                        let uname_copy = unit_name.clone();
                        let until = *until_us;
                        let _ = render_shutdown_wait_frame(
                            &mut canvas,
                            lw,
                            lh,
                            &geom,
                            &room,
                            theme.warn_amber,
                            theme.err_coral,
                            dot_radius,
                            poses.as_ref(),
                            &ShutdownWaitVisual::AngryKill {
                                unit_name: &uname_copy,
                            },
                            anim_sec,
                        );
                        if let Some(ev) = &mut evdev {
                            let _ = ev.poll_kill_trigger(lw, lh, orient, None, false);
                        }
                        present_drm_frame(
                            &mut dctx,
                            &mut can_pageflip,
                            now_us,
                            &canvas,
                            lw,
                            lh,
                            pw,
                            ph,
                            orient,
                        );
                        if monotonic_usec() >= until {
                            kill_anim = ShutdownKillAnim::Exhale {
                                until_us: monotonic_usec() + 350_000,
                            };
                        }
                        continue;
                    }
                    ShutdownKillAnim::Exhale { until_us } => {
                        let until = *until_us;
                        end_pose = ("exhale_close", 1);
                        let _ = render_shutdown_wait_frame(
                            &mut canvas,
                            lw,
                            lh,
                            &geom,
                            &room,
                            theme.warn_amber,
                            theme.err_coral,
                            dot_radius,
                            poses.as_ref(),
                            &ShutdownWaitVisual::ExhaleRelief,
                            anim_sec,
                        );
                        if let Some(ev) = &mut evdev {
                            let _ = ev.poll_kill_trigger(lw, lh, orient, None, false);
                        }
                        present_drm_frame(
                            &mut dctx,
                            &mut can_pageflip,
                            now_us,
                            &canvas,
                            lw,
                            lh,
                            pw,
                            ph,
                            orient,
                        );
                        if monotonic_usec() >= until {
                            kill_anim = ShutdownKillAnim::None;
                            if let Some(w) = &mut job_watcher {
                                cur_stopping =
                                    w.poll_stopping_units(monotonic_usec()).unwrap_or_default();
                            }
                            if cur_stopping.is_empty() {
                                break;
                            }
                        }
                        continue;
                    }
                    ShutdownKillAnim::None => {}
                }

                if cur_stopping.is_empty() {
                    break;
                }

                let top = cur_stopping[0].clone();
                let show_jito = top.elapsed_sec >= 2.0 || wait_elapsed_us >= 2_000_000;

                if !show_jito {
                    end_pose = ("closed", 0);
                    let _ = render_shutdown_wait_frame(
                        &mut canvas,
                        lw,
                        lh,
                        &geom,
                        &room,
                        theme.warn_amber,
                        theme.err_coral,
                        dot_radius,
                        poses.as_ref(),
                        &ShutdownWaitVisual::CalmSleep,
                        anim_sec,
                    );
                } else {
                    end_pose = ("jito", 0);
                    if evdev.is_none() {
                        evdev = Some(EvdevKillListener::open_all());
                    }
                    let hitbox = render_shutdown_wait_frame(
                        &mut canvas,
                        lw,
                        lh,
                        &geom,
                        &room,
                        theme.warn_amber,
                        theme.err_coral,
                        dot_radius,
                        poses.as_ref(),
                        &ShutdownWaitVisual::JitoStuck {
                            unit_name: &top.name,
                            elapsed_sec: top.elapsed_sec,
                        },
                        anim_sec,
                    );

                    let manual_kill = evdev
                        .as_mut()
                        .map(|ev| ev.poll_kill_trigger(lw, lh, orient, hitbox, true))
                        .unwrap_or(false);
                    let timeout_kill =
                        top.elapsed_sec >= 12.0 && !killed_units.contains(&top.name);

                    if manual_kill || timeout_kill {
                        if let Some(w) = &mut job_watcher {
                            if timeout_kill {
                                for u in &cur_stopping {
                                    if u.elapsed_sec >= 12.0 || u.name == top.name {
                                        w.kill_unit(u);
                                        killed_units.insert(u.name.clone());
                                    }
                                }
                            } else {
                                w.kill_unit(&top);
                                killed_units.insert(top.name.clone());
                            }
                        } else if top.name.ends_with(".mount") {
                            crate::sdbus::abort_fuse_and_detach_mount(
                                &top.name,
                                top.where_mount.as_deref(),
                            );
                            killed_units.insert(top.name.clone());
                        }
                        kill_anim = ShutdownKillAnim::Angry {
                            unit_name: top.name.clone(),
                            until_us: monotonic_usec() + 450_000,
                        };
                    }
                }

                present_drm_frame(
                    &mut dctx,
                    &mut can_pageflip,
                    now_us,
                    &canvas,
                    lw,
                    lh,
                    pw,
                    ph,
                    orient,
                );
            }

            // Build convergence particles from whichever pose just finished on screen
            let mut final_dots =
                build_portrait_pose_dots(&geom, poses.as_ref(), end_pose.0, end_pose.1);
            final_dots.extend(build_sky_ember_dots(&geom, 0.0));
            if !final_dots.is_empty() {
                dest_dots = final_dots;
            }
        }

        // Play the smooth 650ms inward star-convergence animation to pure #000000
        let shutdown_stars = build_shutdown_particles(lw, lh, &dest_dots, 920);
        let t_conv_start = monotonic_usec();
        let dur_us = (cfg.duration_ms.max(1) as u64) * 1_000;
        let mut finished_final = false;

        while !G_STOP.load(Ordering::SeqCst) && !finished_final {
            let f_start_us = monotonic_usec();
            let elapsed_us = f_start_us.saturating_sub(t_conv_start);
            let progress = if elapsed_us >= dur_us {
                finished_final = true;
                1.0
            } else {
                (elapsed_us as f32) / (dur_us as f32)
            };
            render_shutdown_frame(
                &mut canvas,
                lw,
                lh,
                &room,
                dot_radius,
                &shutdown_stars,
                progress,
            );
            present_drm_frame(
                &mut dctx,
                &mut can_pageflip,
                f_start_us,
                &canvas,
                lw,
                lh,
                pw,
                ph,
                orient,
            );
        }

        // Guarantee pure #000000 is committed on the active DRM framebuffer before returning,
        // and do NOT call drmDropMaster/drmModeRmFB so the kernel never flashes fbcon on exit!
        if !finished_final {
            let f_start_us = monotonic_usec();
            canvas.fill(0);
            present_drm_frame(
                &mut dctx,
                &mut can_pageflip,
                f_start_us,
                &canvas,
                lw,
                lh,
                pw,
                ph,
                orient,
            );
        }

        dctx.retain_on_exit = true;
        if !notified_ready {
            notify_systemd_ready(cfg.ready_fd);
        }
        return 0;
    }

    // Boot transition path
    let boot_stars = build_boot_particles(
        owned_log_bmp.as_ref(),
        log_xoff,
        log_yoff,
        lw,
        lh,
        &dest_dots,
    );

    // Frame 0 presented via SetCrtc before starting clock
    dctx.front = 0;
    render_boot_frame(
        &mut canvas,
        lw,
        lh,
        &room,
        dot_radius,
        owned_log_bmp.as_ref(),
        log_xoff,
        log_yoff,
        &boot_stars,
        0.0,
    );

    {
        let fb0_slice =
            unsafe { std::slice::from_raw_parts_mut(dctx.fb[0].map, dctx.fb[0].size as usize) };
        blit_to_drm_fb(
            fb0_slice,
            dctx.fb[0].stride as usize,
            pw,
            ph,
            &canvas,
            lw,
            lh,
            orient,
        );
    }

    if unsafe {
        drm_ffi::drmModeSetCrtc(
            dctx.fd,
            dctx.crtc_id,
            dctx.fb[0].fb_id,
            0,
            0,
            &mut dctx.conn_id,
            1,
            &mut dctx.mode,
        )
    } != 0
    {
        eprintln!("bgrt-dissolve: drmModeSetCrtc failed");
        notify_systemd_ready(cfg.ready_fd);
        return if cfg.card_path.is_some() { 1 } else { 0 };
    }

    let t_start_us = monotonic_usec();
    let dur_us = (cfg.duration_ms.max(1) as u64) * 1_000;
    let mut finished_final = false;

    while !G_STOP.load(Ordering::SeqCst) && !finished_final {
        let f_start_us = monotonic_usec();
        let elapsed_us = f_start_us.saturating_sub(t_start_us);
        let progress = if elapsed_us >= dur_us {
            finished_final = true;
            1.0
        } else {
            (elapsed_us as f32) / (dur_us as f32)
        };

        render_boot_frame(
            &mut canvas,
            lw,
            lh,
            &room,
            dot_radius,
            owned_log_bmp.as_ref(),
            log_xoff,
            log_yoff,
            &boot_stars,
            progress,
        );

        present_drm_frame(
            &mut dctx,
            &mut can_pageflip,
            f_start_us,
            &canvas,
            lw,
            lh,
            pw,
            ph,
            orient,
        );
    }

    if dctx.is_master {
        unsafe {
            drm_ffi::drmDropMaster(dctx.fd);
        }
        dctx.is_master = false;
    }

    if !notified_ready {
        notify_systemd_ready(cfg.ready_fd);
    }

    if cfg.hold_until_signal && !cfg.shutdown_mode && !G_STOP.load(Ordering::SeqCst) {
        let hold_start_us = monotonic_usec();
        let max_hold_us = (cfg.hold_timeout_ms as u64) * 1_000;
        while !G_STOP.load(Ordering::SeqCst) {
            if max_hold_us > 0 && monotonic_usec().saturating_sub(hold_start_us) >= max_hold_us {
                break;
            }
            sleep_ms(25);
        }
    }

    0
}

fn print_usage(prog: &str) {
    println!(
        "Usage: {prog} [options]\n\n\
         Options:\n\
         \x20 --capture-early <prefix>  Capture UEFI GOP splash from /dev/fb0 to <prefix>.bmp/.json\n\
         \x20 --captured-prefix <pfx>   Fallback splash prefix (default: /efi/EFI/el2/bgrt, /boot/EFI/el2/bgrt, /run/bgrt-captured)\n\
         \x20 --fbdev <path>            Framebuffer device for --capture-early (default: /dev/fb0)\n\
         \x20 --shutdown                Play 650ms inward star-convergence to #000000\n\
         \x20 --oled-battery-black      Sink target bg to #000000 when running on battery\n\
         \x20 --theme-dir <dir>         Theme directory (default: /run/machine-theme)\n\
         \x20 --poses <path>            Override stage-poses.json path\n\
         \x20 --sysfs-power <dir>       Power supply sysfs path (default: /sys/class/power_supply)\n\
         \x20 --pid-file <path>         Write PID file while active and remove on exit\n\
         \x20 --ready-fd <fd>           Write '1\\n' to fd right after drmDropMaster\n\
         \x20 --bmp <path>              Override BGRT BMP path (default: /sys/firmware/acpi/bgrt/image)\n\
         \x20 --x <px>                  Override BGRT X offset\n\
         \x20 --y <px>                  Override BGRT Y offset\n\
         \x20 --sysfs-bgrt <dir>        Sysfs BGRT directory (default: /sys/firmware/acpi/bgrt)\n\
         \x20 --card <path>             DRM device path (default: auto-detect /dev/dri/card*)\n\
         \x20 --orientation <mode>      auto | normal | right | left | upside-down\n\
         \x20 --duration-ms <ms>        Transition duration in ms (default: 1150 boot, 650 shutdown)\n\
         \x20 --hold-until-signal       Drop DRM master at p=1.0 and hold FB until SIGTERM\n\
         \x20 --hold-timeout-ms <ms>    Safety timeout for --hold-until-signal (default: 8000)\n\
         \x20 --bg <R,G,B|#RRGGBB>      Override target background color\n\
         \x20 --c-left <color>          Override left chord color\n\
         \x20 --c-mid <color>           Override mid chord color\n\
         \x20 --c-right <color>         Override right chord color\n\
         \x20 --radius <px>             Override braille dot radius\n\
         \x20 --dump-ppm-dir <dir>      Offline mode: render frames as PPM without DRM\n\
         \x20 --dump-frames <count>     Number of PPM frames (default: 36)\n\
         \x20 --width <px>              Offline canvas width (default: 1600)\n\
         \x20 --height <px>             Offline canvas height (default: 1000)\n\
         \x20 -h, --help                Show help"
    );
}

pub fn run_cli(args: &[String]) -> i32 {
    let prog = args.first().map(|s| s.as_str()).unwrap_or("bgrt-dissolve");
    let mut cfg = DissolveConfig::default();
    let mut explicit_duration = false;

    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut next_val = |flag: &str| -> Result<&str, i32> {
            i += 1;
            args.get(i).map(|s| s.as_str()).ok_or_else(|| {
                eprintln!("bgrt-dissolve: missing value for {flag}");
                2
            })
        };

        match arg {
            "-h" | "--help" => {
                print_usage(prog);
                return 0;
            }
            "--capture-early" => match next_val(arg) {
                Ok(v) => cfg.capture_early_prefix = Some(PathBuf::from(v)),
                Err(rc) => return rc,
            },
            "--captured-prefix" => match next_val(arg) {
                Ok(v) => cfg.captured_prefixes = vec![PathBuf::from(v)],
                Err(rc) => return rc,
            },
            "--fbdev" => match next_val(arg) {
                Ok(v) => cfg.fbdev_path = PathBuf::from(v),
                Err(rc) => return rc,
            },
            "--shutdown" => {
                cfg.shutdown_mode = true;
            }
            "--oled-battery-black" => {
                cfg.oled_battery_black = true;
            }
            "--hold-until-signal" => {
                cfg.hold_until_signal = true;
            }
            "--theme-dir" => match next_val(arg) {
                Ok(v) => cfg.theme_dir = PathBuf::from(v),
                Err(rc) => return rc,
            },
            "--poses" => match next_val(arg) {
                Ok(v) => cfg.poses_path = Some(PathBuf::from(v)),
                Err(rc) => return rc,
            },
            "--sysfs-power" => match next_val(arg) {
                Ok(v) => cfg.sysfs_power = PathBuf::from(v),
                Err(rc) => return rc,
            },
            "--pid-file" => match next_val(arg) {
                Ok(v) => cfg.pid_file = Some(PathBuf::from(v)),
                Err(rc) => return rc,
            },
            "--ready-fd" => match next_val(arg) {
                Ok(v) => match v.parse::<i32>() {
                    Ok(fd) if fd >= 0 => cfg.ready_fd = Some(fd),
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --ready-fd '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--bmp" => match next_val(arg) {
                Ok(v) => cfg.bmp_path = Some(PathBuf::from(v)),
                Err(rc) => return rc,
            },
            "--x" => match next_val(arg) {
                Ok(v) => match v.parse::<i32>() {
                    Ok(n) => cfg.xoffset = Some(n),
                    Err(_) => {
                        eprintln!("bgrt-dissolve: invalid --x '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--y" => match next_val(arg) {
                Ok(v) => match v.parse::<i32>() {
                    Ok(n) => cfg.yoffset = Some(n),
                    Err(_) => {
                        eprintln!("bgrt-dissolve: invalid --y '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--sysfs-bgrt" => match next_val(arg) {
                Ok(v) => cfg.sysfs_bgrt = PathBuf::from(v),
                Err(rc) => return rc,
            },
            "--card" => match next_val(arg) {
                Ok(v) => cfg.card_path = Some(PathBuf::from(v)),
                Err(rc) => return rc,
            },
            "--orientation" => match next_val(arg) {
                Ok(v) => match PanelOrient::parse(v) {
                    Some(o) => cfg.orient = o,
                    None => {
                        eprintln!("bgrt-dissolve: invalid --orientation '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--duration-ms" => match next_val(arg) {
                Ok(v) => match v.parse::<u32>() {
                    Ok(ms) if (1..=60_000).contains(&ms) => {
                        cfg.duration_ms = ms;
                        explicit_duration = true;
                    }
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --duration-ms '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--hold-timeout-ms" => match next_val(arg) {
                Ok(v) => match v.parse::<u32>() {
                    Ok(ms) if ms <= 120_000 => cfg.hold_timeout_ms = ms,
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --hold-timeout-ms '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--bg" => match next_val(arg) {
                Ok(v) => match parse_rgb(v) {
                    Some(c) => cfg.bg_override = Some(c),
                    None => {
                        eprintln!("bgrt-dissolve: invalid --bg '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--c-left" => match next_val(arg) {
                Ok(v) => match parse_rgb(v) {
                    Some(c) => cfg.c_left_override = Some(c),
                    None => {
                        eprintln!("bgrt-dissolve: invalid --c-left '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--c-mid" => match next_val(arg) {
                Ok(v) => match parse_rgb(v) {
                    Some(c) => cfg.c_mid_override = Some(c),
                    None => {
                        eprintln!("bgrt-dissolve: invalid --c-mid '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--c-right" => match next_val(arg) {
                Ok(v) => match parse_rgb(v) {
                    Some(c) => cfg.c_right_override = Some(c),
                    None => {
                        eprintln!("bgrt-dissolve: invalid --c-right '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--radius" => match next_val(arg) {
                Ok(v) => match v.parse::<f32>() {
                    Ok(r) if (0.5..=16.0).contains(&r) => cfg.dot_radius_override = Some(r),
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --radius '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--dump-ppm-dir" => match next_val(arg) {
                Ok(v) => cfg.dump_ppm_dir = Some(PathBuf::from(v)),
                Err(rc) => return rc,
            },
            "--dump-frames" => match next_val(arg) {
                Ok(v) => match v.parse::<u32>() {
                    Ok(n) if (2..=1000).contains(&n) => cfg.dump_frames = n,
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --dump-frames '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--width" => match next_val(arg) {
                Ok(v) => match v.parse::<u32>() {
                    Ok(w) if (64..=16384).contains(&w) => cfg.offline_width = w,
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --width '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            "--height" => match next_val(arg) {
                Ok(v) => match v.parse::<u32>() {
                    Ok(h) if (64..=16384).contains(&h) => cfg.offline_height = h,
                    _ => {
                        eprintln!("bgrt-dissolve: invalid --height '{v}'");
                        return 2;
                    }
                },
                Err(rc) => return rc,
            },
            other => {
                eprintln!("bgrt-dissolve: unknown argument '{other}'");
                print_usage(prog);
                return 2;
            }
        }
        i += 1;
    }

    if let Some(prefix) = &cfg.capture_early_prefix {
        return capture_early_fbdev(&cfg.fbdev_path, prefix);
    }

    if cfg.shutdown_mode && !explicit_duration {
        cfg.duration_ms = 650;
    }

    install_signal_handlers();

    let mut bgrt_status = 1i32;
    let mut sys_xoff = None;
    let mut sys_yoff = None;
    let from_sysfs = cfg.bmp_path.is_none();

    let bmp = if cfg.shutdown_mode {
        None
    } else if let Some(p) = &cfg.bmp_path {
        match load_bmp_file(p) {
            Some(img) => Some(img),
            None => {
                eprintln!("bgrt-dissolve: failed to load BMP '{}'", p.display());
                return 1;
            }
        }
    } else if let Some((img, cx, cy, cst)) =
        resolve_boot_bgrt_source(&cfg.sysfs_bgrt, &cfg.captured_prefixes)
    {
        sys_xoff = cx;
        sys_yoff = cy;
        bgrt_status = cst;
        Some(img)
    } else {
        None
    };

    if cfg.dump_ppm_dir.is_some() {
        run_offline_ppm(&cfg, bmp.as_ref(), sys_xoff, sys_yoff)
    } else {
        run_drm_transition(
            &cfg,
            bmp.as_ref(),
            from_sysfs,
            sys_xoff,
            sys_yoff,
            bgrt_status,
        )
    }
}

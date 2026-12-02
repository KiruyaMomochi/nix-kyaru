use crate::common::{clampf, hash_unit, parse_rgb, Rgb};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const DEFAULT_DROP_PORT: u16 = 53319;
const MAX_FRAME_BYTES: usize = 64 * 1024;
const HOTSPOT_TIMEOUT: Duration = Duration::from_millis(80);
const LAN_TIMEOUT: Duration = Duration::from_millis(200);
const TS_TIMEOUT: Duration = Duration::from_millis(850);
const IO_TIMEOUT: Duration = Duration::from_millis(450);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerKind {
    Phone,
    Desktop,
}

impl Default for PeerKind {
    fn default() -> Self {
        Self::Desktop
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerVia {
    Hotspot,
    Lan,
    Tailscale,
}

impl PeerVia {
    pub fn wire_tag(self) -> &'static str {
        match self {
            Self::Hotspot => "HOTSPOT",
            Self::Lan => "LAN",
            Self::Tailscale => "TS",
        }
    }

    pub fn short_tag(self) -> Option<&'static str> {
        match self {
            Self::Hotspot => Some("hotspot"),
            Self::Lan => Some("lan"),
            Self::Tailscale => None,
        }
    }

    pub fn is_nearby(self) -> bool {
        matches!(self, Self::Hotspot | Self::Lan)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RawPeerEntry {
    pub label: String,
    #[serde(default)]
    pub kind: PeerKind,
    #[serde(default)]
    pub color: String,
    pub tailscale_ip: IpAddr,
    #[serde(default)]
    pub lan_ips: Vec<Ipv4Addr>,
    #[serde(default)]
    pub tx_token: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RawPeerBook {
    pub self_id: String,
    #[serde(default)]
    pub peers: BTreeMap<String, RawPeerEntry>,
}

#[derive(Debug, Clone)]
pub struct PeerSpec {
    pub id: String,
    pub label: String,
    pub kind: PeerKind,
    pub color: Rgb,
    pub tailscale_ip: IpAddr,
    pub lan_ips: Vec<Ipv4Addr>,
    pub tx_token: String,
}

#[derive(Debug, Clone)]
pub struct ConstellationBook {
    pub self_id: String,
    pub peers: Vec<PeerSpec>,
}

impl ConstellationBook {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: RawPeerBook =
            serde_json::from_str(raw).map_err(|e| format!("invalid peers json: {e}"))?;
        if parsed.self_id.trim().is_empty() {
            return Err("empty self_id".to_string());
        }
        let fallbacks: [Rgb; 4] = [
            (217, 136, 161),
            (242, 167, 195),
            (124, 200, 248),
            (198, 179, 255),
        ];
        let mut peers = Vec::with_capacity(parsed.peers.len());
        for (idx, (id, entry)) in parsed.peers.into_iter().enumerate() {
            if entry.tx_token.trim().is_empty() {
                continue;
            }
            let color = parse_rgb(&entry.color).unwrap_or(fallbacks[idx % fallbacks.len()]);
            let label = if entry.label.trim().is_empty() {
                id.clone()
            } else {
                entry.label.trim().to_string()
            };
            peers.push(PeerSpec {
                id,
                label,
                kind: entry.kind,
                color,
                tailscale_ip: entry.tailscale_ip,
                lan_ips: entry.lan_ips,
                tx_token: entry.tx_token,
            });
        }
        // Sort phones and primary nodes into a stable, natural order:
        // desktop core nodes higher/closer to portrait, phones slightly to the right
        peers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            self_id: parsed.self_id,
            peers,
        })
    }
}

#[derive(Debug, Serialize)]
struct PingRequest<'a> {
    op: &'static str,
    from: &'a str,
    token: &'a str,
    lan_ips: &'a [Ipv4Addr],
    via: &'static str,
}

#[derive(Debug, Default, Deserialize)]
struct PingReply {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    lan_ips: Vec<Ipv4Addr>,
    #[serde(default)]
    battery_pct: Option<u8>,
    #[serde(default)]
    user_active: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct PeerProbeStatus {
    pub id: String,
    pub online: bool,
    pub via: Option<PeerVia>,
    pub battery_pct: Option<u8>,
    pub user_active: Option<bool>,
    pub learned_lan_ips: Vec<Ipv4Addr>,
}

#[derive(Debug, Clone)]
pub struct CompanionStar {
    pub id: String,
    pub label: String,
    pub kind: PeerKind,
    pub color: Rgb,
    pub nx: f32,
    pub row: usize,
    pub phase: f32,
    pub online: bool,
    pub via: Option<PeerVia>,
    pub battery_pct: Option<u8>,
    pub user_active: Option<bool>,
    pub first_seen_at: Option<f64>,
}

impl CompanionStar {
    pub fn from_specs(specs: &[PeerSpec]) -> Vec<Self> {
        // Curated sky anchor slots spaced >= 2 rows apart (nx across right sky [0..1], row in 3..=11)
        const SLOTS: [(f32, usize); 6] = [
            (0.08, 5),
            (0.48, 3),
            (0.36, 7),
            (0.18, 9),
            (0.52, 11),
            (0.10, 12),
        ];
        specs
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (nx, row) = if i < SLOTS.len() {
                    SLOTS[i]
                } else {
                    let seed = (i as u32).wrapping_mul(7919);
                    let nx = clampf(0.14 + hash_unit(seed) * 0.56, 0.10, 0.72);
                    let row = 3 + ((seed as usize) % 6);
                    (nx, row)
                };
                let phase = hash_unit((i as u32).wrapping_mul(104_729) ^ 0x5a17) * 6.283_185;
                Self {
                    id: s.id.clone(),
                    label: s.label.clone(),
                    kind: s.kind,
                    color: s.color,
                    nx,
                    row,
                    phase,
                    online: false,
                    via: None,
                    battery_pct: None,
                    user_active: None,
                    first_seen_at: None,
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct LocalNic {
    addr: Ipv4Addr,
    netmask: Ipv4Addr,
}

impl LocalNic {
    fn same_subnet(&self, peer_ip: Ipv4Addr) -> bool {
        let mask = u32::from(self.netmask);
        mask != 0 && (u32::from(self.addr) & mask) == (u32::from(peer_ip) & mask)
    }
}

fn is_virtual_ifname(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "lo",
        "tun",
        "tap",
        "tailscale",
        "utun",
        "wg",
        "docker",
        "veth",
        "br-",
        "virbr",
        "podman",
        "cni",
        "dummy",
        "rmnet",
        "ccmni",
        "clat",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

fn detect_physical_nics() -> Vec<LocalNic> {
    let mut out = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return out;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let up = (flags & libc::IFF_UP) != 0;
            let loopback = (flags & libc::IFF_LOOPBACK) != 0;
            let p2p = (flags & libc::IFF_POINTOPOINT) != 0;
            if up
                && !loopback
                && !p2p
                && !ifa.ifa_addr.is_null()
                && !ifa.ifa_netmask.is_null()
                && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET
            {
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy();
                if !is_virtual_ifname(&name) {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let mask = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                    let addr = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    let netmask = Ipv4Addr::from(u32::from_be(mask.sin_addr.s_addr));
                    if !addr.is_loopback() && !addr.is_link_local() && !addr.is_unspecified() {
                        out.push(LocalNic { addr, netmask });
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    out
}

pub fn parse_proc_net_route_gateways(route_text: &str) -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    for line in route_text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let Some(ifname) = cols.next() else { continue };
        let Some(dest_hex) = cols.next() else { continue };
        let Some(gw_hex) = cols.next() else { continue };
        let Some(flags_hex) = cols.next() else { continue };
        if dest_hex != "00000000" || is_virtual_ifname(ifname) {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if (flags & 0x3) != 0x3 {
            continue;
        }
        let Ok(raw_gw) = u32::from_str_radix(gw_hex, 16) else {
            continue;
        };
        let ip = Ipv4Addr::from(raw_gw.to_ne_bytes());
        if !ip.is_unspecified() && !ip.is_loopback() && !out.iter().any(|(_, g)| *g == ip) {
            out.push((ifname.to_string(), ip));
        }
    }
    out
}

fn detect_default_gateways() -> Vec<(String, Ipv4Addr)> {
    fs::read_to_string("/proc/net/route")
        .map(|s| parse_proc_net_route_gateways(&s))
        .unwrap_or_default()
}

fn connect_bound_ipv4(
    ifname: Option<&str>,
    ip: Ipv4Addr,
    port: u16,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let addr = SocketAddr::V4(SocketAddrV4::new(ip, port));
    if let Some(dev) = ifname.filter(|s| !s.is_empty()) {
        unsafe {
            let fd = libc::socket(
                libc::AF_INET,
                libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            );
            if fd >= 0 {
                if let Ok(cdev) = CString::new(dev) {
                    let _ = libc::setsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        libc::SO_BINDTODEVICE,
                        cdev.as_ptr() as *const libc::c_void,
                        cdev.as_bytes_with_nul().len() as libc::socklen_t,
                    );
                }
                let mut sin: libc::sockaddr_in = std::mem::zeroed();
                sin.sin_family = libc::AF_INET as libc::sa_family_t;
                sin.sin_port = port.to_be();
                sin.sin_addr.s_addr = u32::from(ip).to_be();
                let rc = libc::connect(
                    fd,
                    &sin as *const libc::sockaddr_in as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                );
                let connected = if rc == 0 {
                    true
                } else {
                    let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if err == libc::EINPROGRESS {
                        let mut pfd = libc::pollfd {
                            fd,
                            events: libc::POLLOUT,
                            revents: 0,
                        };
                        let ms = timeout.as_millis().min(5000) as libc::c_int;
                        if libc::poll(&mut pfd, 1, ms) > 0
                            && (pfd.revents & (libc::POLLERR | libc::POLLHUP)) == 0
                        {
                            let mut so_err: libc::c_int = 0;
                            let mut slen = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                            libc::getsockopt(
                                fd,
                                libc::SOL_SOCKET,
                                libc::SO_ERROR,
                                &mut so_err as *mut libc::c_int as *mut libc::c_void,
                                &mut slen,
                            ) == 0
                                && so_err == 0
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if connected {
                    let flags = libc::fcntl(fd, libc::F_GETFL);
                    if flags >= 0 {
                        let _ = libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
                    }
                    use std::os::fd::FromRawFd;
                    let stream = TcpStream::from_raw_fd(fd);
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                    return Ok(stream);
                }
                libc::close(fd);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "bound gateway connect timed out",
                ));
            }
        }
    }
    let stream = TcpStream::connect_timeout(&addr, timeout)?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    Ok(stream)
}

fn exchange_ping(
    mut stream: TcpStream,
    self_id: &str,
    token: &str,
    local_ips: &[Ipv4Addr],
    via: PeerVia,
) -> io::Result<PingReply> {
    let req = PingRequest {
        op: "ping",
        from: self_id,
        token,
        lan_ips: local_ips,
        via: via.wire_tag(),
    };
    let payload =
        serde_json::to_vec(&req).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    stream.write_all(&(payload.len() as u32).to_be_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()?;

    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if !(1..=MAX_FRAME_BYTES).contains(&len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ping reply out of bounds",
        ));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    let reply: PingReply =
        serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if !reply.ok {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "ping rejected",
        ));
    }
    Ok(reply)
}

pub fn probe_single_peer(
    self_id: &str,
    peer: &PeerSpec,
    extra_lan: &[Ipv4Addr],
    local_nics: &[LocalNic],
    gateways: &[(String, Ipv4Addr)],
    port: u16,
) -> PeerProbeStatus {
    let local_ips: Vec<Ipv4Addr> = local_nics.iter().map(|n| n.addr).collect();

    let mut candidates = Vec::new();
    for &ip in extra_lan.iter().chain(peer.lan_ips.iter()) {
        if !candidates.contains(&ip) {
            candidates.push(ip);
        }
    }

    let has_same_subnet = candidates
        .iter()
        .any(|&ip| ip.is_loopback() || local_nics.iter().any(|nic| nic.same_subnet(ip)));

    // 1. Hotspot default-gateway probe for tethered phones (80ms)
    if peer.kind == PeerKind::Phone && !has_same_subnet && !peer.tailscale_ip.is_loopback() {
        for (ifname, gw_ip) in gateways {
            if !gw_ip.is_private() {
                continue;
            }
            if let Ok(sock) = connect_bound_ipv4(Some(ifname.as_str()), *gw_ip, port, HOTSPOT_TIMEOUT)
            {
                if let Ok(rep) = exchange_ping(sock, self_id, &peer.tx_token, &local_ips, PeerVia::Hotspot)
                {
                    let mut learned = vec![*gw_ip];
                    for ip in rep.lan_ips {
                        if !learned.contains(&ip) {
                            learned.push(ip);
                        }
                    }
                    return PeerProbeStatus {
                        id: peer.id.clone(),
                        online: true,
                        via: Some(PeerVia::Hotspot),
                        battery_pct: rep.battery_pct,
                        user_active: rep.user_active,
                        learned_lan_ips: learned,
                    };
                }
            }
        }
    }

    // 2. Direct same-subnet LAN (or loopback test) probe (200ms)
    for &lan_ip in &candidates {
        if !lan_ip.is_loopback() && !local_nics.iter().any(|nic| nic.same_subnet(lan_ip)) {
            continue;
        }
        if let Ok(sock) = connect_bound_ipv4(None, lan_ip, port, LAN_TIMEOUT) {
            if let Ok(rep) = exchange_ping(sock, self_id, &peer.tx_token, &local_ips, PeerVia::Lan) {
                let mut learned = vec![lan_ip];
                for ip in rep.lan_ips {
                    if !learned.contains(&ip) {
                        learned.push(ip);
                    }
                }
                return PeerProbeStatus {
                    id: peer.id.clone(),
                    online: true,
                    via: Some(PeerVia::Lan),
                    battery_pct: rep.battery_pct,
                    user_active: rep.user_active,
                    learned_lan_ips: learned,
                };
            }
        }
    }

    // 3. Tailscale IP fallback (850ms)
    let ts_addr = SocketAddr::new(peer.tailscale_ip, port);
    if let Ok(sock) = TcpStream::connect_timeout(&ts_addr, TS_TIMEOUT) {
        let _ = sock.set_nodelay(true);
        let _ = sock.set_read_timeout(Some(IO_TIMEOUT));
        let _ = sock.set_write_timeout(Some(IO_TIMEOUT));
        if let Ok(rep) = exchange_ping(sock, self_id, &peer.tx_token, &local_ips, PeerVia::Tailscale)
        {
            return PeerProbeStatus {
                id: peer.id.clone(),
                online: true,
                via: Some(PeerVia::Tailscale),
                battery_pct: rep.battery_pct,
                user_active: rep.user_active,
                learned_lan_ips: rep.lan_ips,
            };
        }
    }

    PeerProbeStatus {
        id: peer.id.clone(),
        online: false,
        via: None,
        battery_pct: None,
        user_active: None,
        learned_lan_ips: Vec::new(),
    }
}

pub fn probe_all_peers(
    book: &ConstellationBook,
    learned_cache: &BTreeMap<String, Vec<Ipv4Addr>>,
    port: u16,
) -> Vec<PeerProbeStatus> {
    let nics = detect_physical_nics();
    let gateways = detect_default_gateways();
    thread::scope(|s| {
        let mut handles = Vec::with_capacity(book.peers.len());
        for peer in &book.peers {
            let extra = learned_cache
                .get(&peer.id)
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            let nics_ref = &nics;
            let gw_ref = &gateways;
            let self_id = book.self_id.as_str();
            handles.push(s.spawn(move || {
                probe_single_peer(self_id, peer, extra, nics_ref, gw_ref, port)
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    })
}

struct WorkerCtrl {
    pending: bool,
    stop: bool,
}

pub struct ConstellationWatcher {
    ctrl: Arc<(Mutex<WorkerCtrl>, Condvar)>,
    latest: Arc<Mutex<Option<Vec<PeerProbeStatus>>>>,
    handle: Option<JoinHandle<()>>,
    last_probe_at: f64,
}

impl ConstellationWatcher {
    pub fn spawn(book: ConstellationBook, port: u16) -> Self {
        let ctrl = Arc::new((
            Mutex::new(WorkerCtrl {
                pending: false,
                stop: false,
            }),
            Condvar::new(),
        ));
        let latest = Arc::new(Mutex::new(None));

        let ctrl_bg = Arc::clone(&ctrl);
        let latest_bg = Arc::clone(&latest);
        let handle = thread::spawn(move || {
            let mut learned: BTreeMap<String, Vec<Ipv4Addr>> = BTreeMap::new();
            loop {
                let (lock, cvar) = &*ctrl_bg;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                while !guard.pending && !guard.stop {
                    guard = match cvar.wait(guard) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
                if guard.stop {
                    return;
                }
                guard.pending = false;
                drop(guard);

                let results = probe_all_peers(&book, &learned, port);
                for st in &results {
                    if !st.learned_lan_ips.is_empty() {
                        learned.insert(st.id.clone(), st.learned_lan_ips.clone());
                    }
                }
                if let Ok(mut out) = latest_bg.lock() {
                    *out = Some(results);
                }
            }
        });

        Self {
            ctrl,
            latest,
            handle: Some(handle),
            last_probe_at: -1_000.0,
        }
    }

    pub fn request_probe(&mut self, now: f64, min_interval_sec: f64) -> bool {
        if now - self.last_probe_at < min_interval_sec {
            return false;
        }
        self.last_probe_at = now;
        let (lock, cvar) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.pending = true;
            cvar.notify_one();
            return true;
        }
        false
    }

    pub fn drain_latest(&self) -> Option<Vec<PeerProbeStatus>> {
        if let Ok(mut g) = self.latest.try_lock() {
            return g.take();
        }
        None
    }
}

impl Drop for ConstellationWatcher {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.stop = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn is_vt_active_on_console(vt_name: &str) -> bool {
    match fs::read_to_string("/sys/class/tty/tty0/active") {
        Ok(s) => s.trim() == vt_name,
        Err(_) => true,
    }
}

/// Apply probe statuses onto `stars`, returning `true` if at least one star newly came online.
pub fn apply_probe_results(stars: &mut [CompanionStar], results: &[PeerProbeStatus], now: f64) -> bool {
    let mut newly_online = false;
    for st in results {
        if let Some(star) = stars.iter_mut().find(|s| s.id == st.id) {
            if st.online && !star.online {
                newly_online = true;
                star.first_seen_at = Some(now);
            } else if !st.online {
                star.first_seen_at = None;
            }
            star.online = st.online;
            star.via = st.via;
            star.battery_pct = st.battery_pct;
            star.user_active = st.user_active;
        }
    }
    newly_online
}

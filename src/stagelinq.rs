//! Minimal StageLinQ client: finds Denon / Engine DJ players (e.g. SC6000) on
//! the local network and reads each deck's BPM, play state, sync master and
//! live beat position, to beatmatch Syndicate against them.
//!
//! Protocol (as implemented by go-stagelinq, chrisle/StageLinq, PyStageLinQ):
//! - Integers and floats are big-endian; strings are a u32 byte length followed
//!   by UTF-16BE text.
//! - Discovery: UDP port 51337, "airD" + token + name + action + software name
//!   + version + service port. Clients announce themselves (port 0) every second.
//! - Main TCP connection: id 2 = services request, id 0 = service announcement,
//!   id 1 = reference/keepalive (sent every 250 ms).
//! - StateMap / BeatInfo services: a handshake (id 0 + token + service name +
//!   port), then u32-length-framed messages.

use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use socket2::{Domain, Protocol, Socket, Type};

use crate::beatmatch::Reference;

const PORT: u16 = 51337;
const MAGIC: &[u8; 4] = b"airD";
const HOWDY: &str = "DISCOVERER_HOWDY_";
const EXIT: &str = "DISCOVERER_EXIT_";
const OUR_NAME: &str = "X1 Syndicate";
const IGNORED_SOFTWARE: [&str; 5] = ["OfflineAnalyzer", "SoundSwitch", "Resolume", "SSS0", "JM08"];
const DECKS: usize = 4;

type Token = [u8; 16];

/// What we know about one deck of one player.
#[derive(Clone, Default, Debug)]
struct Deck {
    playing: bool,
    master: bool,
    bpm: f64,                 // live BPM (BeatInfo, else StateMap CurrentBPM)
    beat: Option<(f64, Instant)>, // beat position and when it was measured
}

#[derive(Clone, Default, Debug)]
struct Player {
    name: String,   // device name, or "P<n>" once the player number is known
    decks: [Deck; DECKS],
}

/// Players found on the network, shared with the bridge and tray.
#[derive(Default)]
pub struct Players {
    players: Mutex<HashMap<IpAddr, Player>>,
}

impl Players {
    pub fn count(&self) -> usize {
        self.players.lock().unwrap().len()
    }

    /// The deck to beatmatch against: a playing sync-master deck if any,
    /// otherwise the first playing deck.
    pub fn reference(&self) -> Option<Reference> {
        let players = self.players.lock().unwrap();
        let mut best: Option<(bool, Reference)> = None;
        let mut ips: Vec<_> = players.keys().copied().collect();
        ips.sort();
        for ip in ips {
            let p = &players[&ip];
            for (i, d) in p.decks.iter().enumerate() {
                let Some((beat, at)) = d.beat else { continue };
                if !d.playing || d.bpm <= 0.0 {
                    continue;
                }
                let candidate = Reference { label: format!("{} D{}", p.name, i + 1), bpm: d.bpm, beat, at };
                if best.as_ref().is_none_or(|(master, _)| !master && d.master) {
                    best = Some((d.master, candidate));
                }
            }
        }
        best.map(|(_, r)| r)
    }

    /// The deck Syndicate follows over Link: a playing deck set to MASTER.
    /// None (Syndicate keeps its own tempo) while no player deck is master and playing,
    /// e.g. when a track is only loaded and its tempo is being matched by hand.
    pub fn master_reference(&self) -> Option<Reference> {
        self.reference().filter(|_| self.master_playing())
    }

    fn master_playing(&self) -> bool {
        let players = self.players.lock().unwrap();
        players.values().any(|p| p.decks.iter().any(|d| d.playing && d.master && d.beat.is_some() && d.bpm > 0.0))
    }

    fn update(&self, ip: IpAddr, f: impl FnOnce(&mut Player)) {
        if let Some(p) = self.players.lock().unwrap().get_mut(&ip) {
            f(p);
        }
    }
}

// ── wire helpers ─────────────────────────────────────────────────────────────
fn put_string(out: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    out.extend_from_slice(&((units.len() * 2) as u32).to_be_bytes());
    for u in units {
        out.extend_from_slice(&u.to_be_bytes());
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Cursor { data, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.data.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(s)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn token(&mut self) -> Option<Token> {
        self.take(16)?.try_into().ok()
    }
    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        Some(String::from_utf16_lossy(&units))
    }
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn read_exact_vec(r: &mut impl Read, n: usize) -> io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    r.read_exact(&mut v)?;
    Ok(v)
}

fn read_string(r: &mut impl Read) -> io::Result<String> {
    let len = read_u32(r)? as usize;
    if len > 4096 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "string too long"));
    }
    let bytes = read_exact_vec(r, len)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    Ok(String::from_utf16_lossy(&units))
}

/// A random token with the bits devices reject cleared (as PyStageLinQ does).
fn new_token() -> Token {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ^ ((std::process::id() as u128) << 64);
    let mut x = seed as u64 | 1;
    let mut t = [0u8; 16];
    for b in t.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    t[0] &= 0x7F;
    t[8] &= 0x3F;
    t
}

fn announcement(token: &Token, action: &str) -> Vec<u8> {
    let mut m = MAGIC.to_vec();
    m.extend_from_slice(token);
    put_string(&mut m, OUR_NAME);
    put_string(&mut m, action);
    put_string(&mut m, OUR_NAME);
    put_string(&mut m, env!("CARGO_PKG_VERSION"));
    m.extend_from_slice(&0u16.to_be_bytes());
    m
}

fn broadcast_addrs() -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::from((Ipv4Addr::BROADCAST, PORT))];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if let if_addrs::IfAddr::V4(v4) = iface.addr {
                if v4.ip.is_loopback() {
                    continue;
                }
                let bcast = v4.broadcast.unwrap_or_else(|| {
                    Ipv4Addr::from(u32::from(v4.ip) | !u32::from(v4.netmask))
                });
                out.push(SocketAddr::from((bcast, PORT)));
            }
        }
    }
    out.dedup();
    out
}

// ── discovery ────────────────────────────────────────────────────────────────
struct Announcement {
    token: Token,
    name: String,
    action: String,
    software: String,
    port: u16,
}

fn parse_announcement(data: &[u8]) -> Option<Announcement> {
    let mut c = Cursor::new(data);
    if c.take(4)? != MAGIC {
        return None;
    }
    Some(Announcement {
        token: c.token()?,
        name: c.string()?,
        action: c.string()?,
        software: c.string()?,
        port: {
            let _version = c.string()?;
            c.u16()?
        },
    })
}

fn discovery_socket() -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    let s: UdpSocket = s.into();
    s.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(s)
}

/// Run the StageLinQ client in background threads until `stop` is set.
/// `reference`: the deck to compare against on screen (any playing deck, master
/// preferred). `link_reference`: the deck Syndicate follows (playing and MASTER).
pub fn start(
    players: Arc<Players>,
    reference: Arc<Mutex<Option<Reference>>>,
    link_reference: Arc<Mutex<Option<Reference>>>,
    stop: Arc<AtomicBool>,
) {
    let token = new_token();
    // announce ourselves every second (and say goodbye on exit)
    {
        let stop = stop.clone();
        thread::Builder::new()
            .name("stagelinq-announce".into())
            .spawn(move || {
                let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return };
                let _ = sock.set_broadcast(true);
                let howdy = announcement(&token, HOWDY);
                while !stop.load(Ordering::Relaxed) {
                    for addr in broadcast_addrs() {
                        let _ = sock.send_to(&howdy, addr);
                    }
                    thread::sleep(Duration::from_secs(1));
                }
                let bye = announcement(&token, EXIT);
                for addr in broadcast_addrs() {
                    let _ = sock.send_to(&bye, addr);
                }
            })
            .ok();
    }
    // keep the shared beatmatch reference fresh for the screens
    {
        let (players, stop) = (players.clone(), stop.clone());
        thread::spawn(move || {
            let mut following = String::new();
            while !stop.load(Ordering::Relaxed) {
                let now = players.reference();
                let label = now.as_ref().map(|r| r.label.clone()).unwrap_or_default();
                if label != following {
                    match &now {
                        Some(r) => info!("StageLinQ: beatmatching against {} at {:.2} BPM", r.label, r.bpm),
                        None => info!("StageLinQ: no playing deck to beatmatch against"),
                    }
                    following = label;
                }
                *reference.lock().unwrap() = now;
                *link_reference.lock().unwrap() = players.master_reference();
                thread::sleep(Duration::from_millis(20));
            }
            *reference.lock().unwrap() = None;
            *link_reference.lock().unwrap() = None;
        });
    }
    // listen for players
    thread::Builder::new()
        .name("stagelinq-discovery".into())
        .spawn(move || {
            let sock = match discovery_socket() {
                Ok(s) => s,
                Err(e) => {
                    warn!("StageLinQ: cannot listen on UDP {PORT}: {e}");
                    return;
                }
            };
            let mut buf = [0u8; 2048];
            while !stop.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                let Some(a) = parse_announcement(&buf[..n]) else { continue };
                if a.token == token || a.port == 0 || IGNORED_SOFTWARE.iter().any(|s| a.software.starts_with(s)) {
                    continue;
                }
                let ip = from.ip();
                if a.action == EXIT {
                    if players.players.lock().unwrap().remove(&ip).is_some() {
                        info!("StageLinQ: {} ({ip}) left", a.name);
                    }
                    continue;
                }
                let is_new = {
                    let mut map = players.players.lock().unwrap();
                    if map.contains_key(&ip) {
                        false
                    } else {
                        map.insert(ip, Player { name: a.name.clone(), ..Default::default() });
                        true
                    }
                };
                if is_new {
                    info!("StageLinQ: found {} ({}) at {ip}:{}", a.name, a.software, a.port);
                    let (players, stop) = (players.clone(), stop.clone());
                    thread::spawn(move || {
                        if let Err(e) = run_device(ip, a.port, a.token, token, &players, &stop) {
                            warn!("StageLinQ: {ip} disconnected: {e}");
                        }
                        players.players.lock().unwrap().remove(&ip);
                    });
                }
            }
        })
        .ok();
}

// ── one player ───────────────────────────────────────────────────────────────
fn run_device(ip: IpAddr, port: u16, device: Token, me: Token, players: &Arc<Players>, stop: &Arc<AtomicBool>) -> io::Result<()> {
    let conn = TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(3))?;
    conn.set_nodelay(true)?;
    let mut writer = conn.try_clone()?;
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut services: HashMap<String, u16> = HashMap::new();
    let mut asked = false;
    let mut started = false;
    let mut last_keepalive = Instant::now();
    conn.set_read_timeout(Some(Duration::from_millis(250)))?;

    let mut request = 2u32.to_be_bytes().to_vec();
    request.extend_from_slice(&me);
    let mut keepalive = 1u32.to_be_bytes().to_vec();
    keepalive.extend_from_slice(&me);
    keepalive.extend_from_slice(&device);
    keepalive.extend_from_slice(&0i64.to_be_bytes());

    let started_at = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if last_keepalive.elapsed() >= Duration::from_millis(250) {
            writer.write_all(&keepalive)?;
            last_keepalive = Instant::now();
        }
        // some firmware never asks first: ask anyway after a second
        if !asked && started_at.elapsed() > Duration::from_secs(1) {
            writer.write_all(&request)?;
            asked = true;
        }
        let id = match read_u32(&mut reader) {
            Ok(id) => id,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        conn.set_read_timeout(Some(Duration::from_secs(5)))?;
        match id {
            0 => {
                read_exact_vec(&mut reader, 16)?;
                let name = read_string(&mut reader)?;
                let mut p = [0u8; 2];
                reader.read_exact(&mut p)?;
                debug!("StageLinQ: {ip} offers {name} on {}", u16::from_be_bytes(p));
                services.insert(name, u16::from_be_bytes(p));
            }
            1 => {
                read_exact_vec(&mut reader, 16 + 16 + 8)?;
            }
            2 => {
                read_exact_vec(&mut reader, 16)?;
                if !asked {
                    writer.write_all(&request)?;
                    asked = true;
                }
            }
            other => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown message {other}"))),
        }
        conn.set_read_timeout(Some(Duration::from_millis(250)))?;
        if !started && services.contains_key("StateMap") && services.contains_key("BeatInfo") {
            started = true;
            for (service, port) in [("StateMap", services["StateMap"]), ("BeatInfo", services["BeatInfo"])] {
                let (players, stop) = (players.clone(), stop.clone());
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(500));
                    let result = if service == "StateMap" {
                        run_state_map(ip, port, me, &players, &stop)
                    } else {
                        run_beat_info(ip, port, me, &players, &stop)
                    };
                    if let Err(e) = result {
                        warn!("StageLinQ: {ip} {service} ended: {e}");
                    }
                });
            }
        }
    }
    Ok(())
}

fn connect_service(ip: IpAddr, port: u16, me: Token, name: &str) -> io::Result<TcpStream> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(3))?;
    s.set_nodelay(true)?;
    let mut hello = 0u32.to_be_bytes().to_vec();
    hello.extend_from_slice(&me);
    put_string(&mut hello, name);
    hello.extend_from_slice(&0u16.to_be_bytes());
    s.write_all(&hello)?;
    s.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(s)
}

fn framed(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

/// Read one u32-length-framed message; None on read timeout.
fn read_frame(r: &mut impl Read, stop: &AtomicBool) -> io::Result<Option<Vec<u8>>> {
    let len = match read_u32(r) {
        Ok(n) => n as usize,
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(None),
        Err(e) => return Err(e),
    };
    if len > 1 << 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut buf = vec![0u8; len];
    let mut got = 0;
    while got < len {
        match r.read(&mut buf[got..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some(buf))
}

fn run_state_map(ip: IpAddr, port: u16, me: Token, players: &Players, stop: &AtomicBool) -> io::Result<()> {
    let mut s = connect_service(ip, port, me, "StateMap")?;
    let mut paths = vec!["/Client/Preferences/Player".to_string(), "/Engine/Master/MasterTempo".to_string()];
    for d in 1..=DECKS {
        for leaf in ["CurrentBPM", "Play", "PlayState", "DeckIsMaster"] {
            paths.push(format!("/Engine/Deck{d}/{leaf}"));
        }
    }
    for path in &paths {
        let mut m = b"smaa".to_vec();
        m.extend_from_slice(&0x0000_07d2u32.to_be_bytes());
        put_string(&mut m, path);
        m.extend_from_slice(&0u32.to_be_bytes());
        s.write_all(&framed(&m))?;
    }
    info!("StageLinQ: {ip} StateMap connected");
    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = read_frame(&mut s, stop)? else { continue };
        let mut c = Cursor::new(&frame);
        if c.take(4) != Some(b"smaa") || c.u32() != Some(0) {
            continue; // subscription replies and other messages
        }
        let (Some(name), Some(json)) = (c.string(), c.string()) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else { continue };
        let number = v["value"].as_f64();
        let state = v["state"].as_bool();
        if name == "/Client/Preferences/Player" {
            let n = v["string"].as_str().map(String::from).or_else(|| number.map(|n| (n as i64).to_string()));
            if let Some(n) = n {
                players.update(ip, |p| p.name = format!("P{n}"));
            }
            continue;
        }
        let Some(rest) = name.strip_prefix("/Engine/Deck") else { continue };
        let Some((num, leaf)) = rest.split_once('/') else { continue };
        let Some(i) = num.parse::<usize>().ok().filter(|i| (1..=DECKS).contains(i)) else { continue };
        players.update(ip, |p| {
            let d = &mut p.decks[i - 1];
            match leaf {
                "CurrentBPM" => {
                    if let Some(b) = number {
                        d.bpm = b;
                    }
                }
                "Play" | "PlayState" => {
                    if let Some(b) = state {
                        d.playing = b;
                    }
                }
                "DeckIsMaster" => {
                    if let Some(b) = state {
                        d.master = b;
                    }
                }
                _ => {}
            }
        });
    }
    Ok(())
}

fn run_beat_info(ip: IpAddr, port: u16, me: Token, players: &Players, stop: &AtomicBool) -> io::Result<()> {
    let mut s = connect_service(ip, port, me, "BeatInfo")?;
    s.write_all(&framed(&0u32.to_be_bytes()))?; // start streaming
    info!("StageLinQ: {ip} BeatInfo connected");
    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = read_frame(&mut s, stop)? else { continue };
        let now = Instant::now();
        let mut c = Cursor::new(&frame);
        if c.u32() != Some(2) {
            continue;
        }
        let _clock = c.u64();
        let Some(count) = c.u32() else { continue };
        let mut decks = Vec::new();
        for _ in 0..count.min(DECKS as u32) {
            let (Some(beat), Some(_total), Some(bpm)) = (c.f64(), c.f64(), c.f64()) else { break };
            decks.push((beat, bpm));
        }
        players.update(ip, |p| {
            for (i, (beat, bpm)) in decks.into_iter().enumerate() {
                let d = &mut p.decks[i];
                d.beat = Some((beat, now));
                if bpm > 0.0 {
                    d.bpm = bpm;
                }
            }
        });
    }
    let _ = s.write_all(&framed(&1u32.to_be_bytes())); // stop streaming
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcement_round_trip() {
        let token = new_token();
        assert_eq!(token[0] & 0x80, 0);
        let m = announcement(&token, HOWDY);
        let a = parse_announcement(&m).unwrap();
        assert_eq!(a.token, token);
        assert_eq!(a.name, OUR_NAME);
        assert_eq!(a.action, HOWDY);
        assert_eq!(a.port, 0);
    }

    #[test]
    fn reference_prefers_the_sync_master() {
        let players = Players::default();
        let now = Instant::now();
        let mut p = Player { name: "P1".into(), ..Default::default() };
        p.decks[0] = Deck { playing: true, master: false, bpm: 124.0, beat: Some((10.0, now)) };
        p.decks[1] = Deck { playing: true, master: true, bpm: 126.5, beat: Some((3.0, now)) };
        players.players.lock().unwrap().insert(IpAddr::from([10, 0, 0, 2]), p);
        let r = players.reference().unwrap();
        assert_eq!(r.label, "P1 D2");
        assert_eq!(r.bpm, 126.5);
        assert_eq!(players.master_reference().unwrap().label, "P1 D2");
    }

    #[test]
    fn syndicate_leads_without_a_playing_master() {
        let players = Players::default();
        let now = Instant::now();
        let mut p = Player { name: "P1".into(), ..Default::default() };
        // master deck stopped, another deck playing (e.g. being matched by hand)
        p.decks[0] = Deck { playing: false, master: true, bpm: 124.0, beat: Some((10.0, now)) };
        p.decks[1] = Deck { playing: true, master: false, bpm: 126.5, beat: Some((3.0, now)) };
        players.players.lock().unwrap().insert(IpAddr::from([10, 0, 0, 2]), p);
        assert!(players.reference().is_some(), "still shown on screen");
        assert!(players.master_reference().is_none(), "but Syndicate is not made to follow it");
    }
}

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

pub const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
pub const GATEWAY_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x02];
pub const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub const DNS_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
const SUBNET_MASK: [u8; 4] = [255, 255, 255, 0];

const ETH_HDR_LEN: usize = 14;
const ETH_TYPE_IPV4: u16 = 0x0800;
const ETH_TYPE_ARP: u16 = 0x0806;

const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_TCP: u8 = 6;
const IP_PROTO_UDP: u8 = 17;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

use std::sync::OnceLock;

const TCP_MSS: usize = 1460;
const MAX_UDP_RX_PAYLOAD: usize = 1472;
const TCP_HOST_BUF_CAP: usize = 256 * 1024;
const MAX_UDP_FLOWS: usize = 256;
const MAX_TCP_CONNS: usize = 512;
const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TCP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const TCP_FIN_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_RX_FRAMES: usize = 1024;

fn trace_net_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("COWSH_TRACE_NET").is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TcpKey {
    guest_port: u16,
    remote_ip: Ipv4Addr,
    remote_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct UdpKey {
    guest_port: u16,
    remote_ip: Ipv4Addr,
    remote_port: u16,
}

struct UdpFlow {
    socket: UdpSocket,
    last_active: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcpPhase {
    Connecting,
    InboundSynSent,
    Established,
    FinWaitGuest,
    CloseWaitGuest,
}

struct TcpConn {
    key: TcpKey,
    fd: OwnedFd,
    phase: TcpPhase,
    guest_next_seq: u32,
    host_seq: u32,
    guest_acked_seq: u32,
    guest_window: u32,
    host_eof: bool,
    fin_sent_to_guest: bool,
    to_host: VecDeque<u8>,
    last_active: Instant,
}

struct ForwardListener {
    listener: TcpListener,
    guest_port: u16,
}

pub struct NetNat {
    host_dns: Ipv4Addr,
    rx_frames: VecDeque<Vec<u8>>,
    tcp_conns: HashMap<TcpKey, TcpConn>,
    udp_flows: HashMap<UdpKey, UdpFlow>,
    forwards: Vec<ForwardListener>,
    next_inbound_port: u16,
    seq_seed: u32,
    ip_ident: u16,
}

impl NetNat {
    pub fn new(port_forwards: &[(u16, u16)]) -> io::Result<Self> {
        let mut forwards = Vec::with_capacity(port_forwards.len());
        for &(host_port, guest_port) in port_forwards {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, host_port))?;
            listener.set_nonblocking(true)?;
            forwards.push(ForwardListener {
                listener,
                guest_port,
            });
        }
        Ok(Self {
            host_dns: discover_host_dns(),
            rx_frames: VecDeque::new(),
            tcp_conns: HashMap::with_capacity(16),
            udp_flows: HashMap::with_capacity(16),
            forwards,
            next_inbound_port: 40_000,
            seq_seed: 0x1020_3040,
            ip_ident: 1,
        })
    }

    pub fn push_poll_fds(&self, out: &mut Vec<libc::pollfd>) {
        for f in &self.forwards {
            out.push(libc::pollfd {
                fd: f.listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        for flow in self.udp_flows.values() {
            out.push(libc::pollfd {
                fd: flow.socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let rx_room = self.rx_frames.len() < MAX_RX_FRAMES;
        for conn in self.tcp_conns.values() {
            let mut events = 0i16;
            match conn.phase {
                TcpPhase::Connecting => {
                    events |= libc::POLLOUT | libc::POLLERR | libc::POLLHUP;
                }
                TcpPhase::InboundSynSent => {
                    events |= libc::POLLERR | libc::POLLHUP;
                }
                TcpPhase::Established | TcpPhase::CloseWaitGuest => {
                    if rx_room && !conn.host_eof && conn.can_send_to_guest() > 0 {
                        events |= libc::POLLIN;
                    }
                    if !conn.to_host.is_empty() {
                        events |= libc::POLLOUT;
                    }
                }
                TcpPhase::FinWaitGuest => {
                    if !conn.to_host.is_empty() {
                        events |= libc::POLLOUT;
                    }
                }
            }
            if events != 0 {
                out.push(libc::pollfd {
                    fd: conn.fd.as_raw_fd(),
                    events,
                    revents: 0,
                });
            }
        }
    }

    pub fn handle_guest_tx(&mut self, frame: &[u8]) {
        if frame.len() < ETH_HDR_LEN {
            return;
        }
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        let payload = &frame[ETH_HDR_LEN..];
        match ethertype {
            ETH_TYPE_ARP => self.handle_arp(payload),
            ETH_TYPE_IPV4 => self.handle_ipv4(payload),
            _ => {}
        }
    }

    pub fn pop_rx_frame(&mut self) -> Option<Vec<u8>> {
        self.rx_frames.pop_front()
    }

    pub fn has_rx_frames(&self) -> bool {
        !self.rx_frames.is_empty()
    }

    pub fn poll_sockets(&mut self) -> bool {
        let before = self.rx_frames.len();
        self.accept_forwards();
        self.poll_udp();
        self.poll_tcp();
        self.rx_frames.len() > before
    }

    fn push_rx(&mut self, frame: Vec<u8>) {
        if self.rx_frames.len() < MAX_RX_FRAMES {
            self.rx_frames.push_back(frame);
        }
    }

    fn handle_arp(&mut self, arp: &[u8]) {
        if arp.len() < 28 {
            return;
        }
        let htype = u16::from_be_bytes([arp[0], arp[1]]);
        let ptype = u16::from_be_bytes([arp[2], arp[3]]);
        let hlen = arp[4];
        let plen = arp[5];
        let oper = u16::from_be_bytes([arp[6], arp[7]]);
        if htype != 1 || ptype != ETH_TYPE_IPV4 || hlen != 6 || plen != 4 || oper != 1 {
            return;
        }
        let sha: [u8; 6] = arp[8..14].try_into().unwrap();
        let spa: [u8; 4] = arp[14..18].try_into().unwrap();
        let tpa: [u8; 4] = arp[24..28].try_into().unwrap();
        let target_ip = Ipv4Addr::from(tpa);
        if target_ip == GUEST_IP {
            return;
        }
        let mut pkt = Vec::with_capacity(ETH_HDR_LEN + 28);
        pkt.extend_from_slice(&sha);
        pkt.extend_from_slice(&GATEWAY_MAC);
        pkt.extend_from_slice(&ETH_TYPE_ARP.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        pkt.push(6);
        pkt.push(4);
        pkt.extend_from_slice(&2u16.to_be_bytes()); // ARP reply
        pkt.extend_from_slice(&GATEWAY_MAC);
        pkt.extend_from_slice(&tpa);
        pkt.extend_from_slice(&sha);
        pkt.extend_from_slice(&spa);
        self.push_rx(pkt);
    }

    fn handle_ipv4(&mut self, ip: &[u8]) {
        if ip.len() < 20 || (ip[0] >> 4) != 4 {
            return;
        }
        let ihl = usize::from(ip[0] & 0x0f) * 4;
        let total_len = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
        if ihl < 20 || total_len < ihl || total_len > ip.len() {
            return;
        }
        let proto = ip[9];
        let src_ip = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let dst_ip = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        let body = &ip[ihl..total_len];

        match proto {
            IP_PROTO_ICMP => self.handle_icmp(src_ip, dst_ip, body),
            IP_PROTO_UDP => self.handle_udp_tx(src_ip, dst_ip, body),
            IP_PROTO_TCP => self.handle_tcp_tx(src_ip, dst_ip, body),
            _ => {}
        }
    }

    fn handle_icmp(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, icmp: &[u8]) {
        if icmp.len() < 8 || icmp[0] != 8 || icmp[1] != 0 {
            return;
        }
        if dst_ip != GATEWAY_IP && dst_ip != DNS_IP {
            return;
        }
        let mut reply = icmp.to_vec();
        reply[0] = 0; // Echo reply
        reply[2] = 0;
        reply[3] = 0;
        let csum = internet_checksum(&reply);
        reply[2..4].copy_from_slice(&csum.to_be_bytes());
        let frame = self.build_ipv4_frame(dst_ip, src_ip, IP_PROTO_ICMP, &reply);
        self.push_rx(frame);
    }

    fn handle_udp_tx(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, udp: &[u8]) {
        if udp.len() < 8 {
            return;
        }
        let src_port = u16::from_be_bytes([udp[0], udp[1]]);
        let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
        let udp_len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
        if udp_len < 8 || udp_len > udp.len() {
            return;
        }
        let data = &udp[8..udp_len];

        if src_port == 68 && dst_port == 67 {
            self.handle_dhcp(data);
            return;
        }
        if src_ip != GUEST_IP || dst_ip.is_broadcast() || dst_ip.is_multicast() {
            return;
        }

        let key = UdpKey {
            guest_port: src_port,
            remote_ip: dst_ip,
            remote_port: dst_port,
        };
        if !self.udp_flows.contains_key(&key) {
            if self.udp_flows.len() >= MAX_UDP_FLOWS {
                self.evict_oldest_udp();
            }
            let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
                return;
            };
            if socket.set_nonblocking(true).is_err() {
                return;
            }
            self.udp_flows.insert(
                key,
                UdpFlow {
                    socket,
                    last_active: Instant::now(),
                },
            );
        }
        let target_ip = self.map_target_ip(dst_ip, dst_port);
        if let Some(flow) = self.udp_flows.get_mut(&key) {
            flow.last_active = Instant::now();
            let _ = flow
                .socket
                .send_to(data, SocketAddrV4::new(target_ip, dst_port));
        }
    }

    fn handle_dhcp(&mut self, bootp: &[u8]) {
        if bootp.len() < 244 || bootp[0] != 1 {
            return;
        }
        if bootp[236..240] != [99, 130, 83, 99] {
            return;
        }
        let mut msg_type = None;
        let mut idx = 240;
        while idx < bootp.len() {
            let opt = bootp[idx];
            idx += 1;
            if opt == 255 {
                break;
            }
            if opt == 0 {
                continue;
            }
            if idx >= bootp.len() {
                break;
            }
            let len = usize::from(bootp[idx]);
            idx += 1;
            if idx + len > bootp.len() {
                break;
            }
            if opt == 53 && len == 1 {
                msg_type = Some(bootp[idx]);
            }
            idx += len;
        }
        let reply_kind = match msg_type {
            Some(1) => 2u8, // DHCPOFFER
            Some(3) => 5u8, // DHCPACK
            _ => return,
        };

        let mut resp = vec![0u8; 300];
        resp[0] = 2; // BOOTREPLY
        resp[1] = 1;
        resp[2] = 6;
        resp[4..8].copy_from_slice(&bootp[4..8]); // xid
        resp[16..20].copy_from_slice(&GUEST_IP.octets());
        resp[20..24].copy_from_slice(&GATEWAY_IP.octets());
        resp[28..34].copy_from_slice(&bootp[28..34]); // chaddr
        resp[236..240].copy_from_slice(&[99, 130, 83, 99]);
        let mut o = 240;
        let opts: &[(u8, &[u8])] = &[
            (53, &[reply_kind]),
            (54, &GATEWAY_IP.octets()),
            (51, &86400u32.to_be_bytes()),
            (1, &SUBNET_MASK),
            (3, &GATEWAY_IP.octets()),
            (6, &DNS_IP.octets()),
        ];
        for (code, val) in opts {
            resp[o] = *code;
            resp[o + 1] = val.len() as u8;
            resp[o + 2..o + 2 + val.len()].copy_from_slice(val);
            o += 2 + val.len();
        }
        resp[o] = 255;
        resp.truncate(o + 1);
        let udp = build_udp_segment(GATEWAY_IP, Ipv4Addr::BROADCAST, 67, 68, &resp);
        let frame = self.build_ipv4_frame(GATEWAY_IP, Ipv4Addr::BROADCAST, IP_PROTO_UDP, &udp);
        self.push_rx(frame);
    }

    fn evict_oldest_udp(&mut self) {
        if let Some(oldest_key) = self
            .udp_flows
            .iter()
            .min_by_key(|(_, flow)| flow.last_active)
            .map(|(k, _)| *k)
        {
            self.udp_flows.remove(&oldest_key);
        }
    }

    fn poll_udp(&mut self) {
        let now = Instant::now();
        self.udp_flows
            .retain(|_, flow| now.saturating_duration_since(flow.last_active) < UDP_IDLE_TIMEOUT);
        let keys: Vec<UdpKey> = self.udp_flows.keys().copied().collect();
        let mut buf = [0u8; MAX_UDP_RX_PAYLOAD + 1];
        for key in keys {
            let mut responses = Vec::new();
            if let Some(flow) = self.udp_flows.get_mut(&key) {
                while self.rx_frames.len() + responses.len() < MAX_RX_FRAMES {
                    match flow.socket.recv_from(&mut buf) {
                        Ok((n, _)) => {
                            flow.last_active = now;
                            if n <= MAX_UDP_RX_PAYLOAD {
                                responses.push(buf[..n].to_vec());
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
            }
            for payload in responses {
                let udp = build_udp_segment(
                    key.remote_ip,
                    GUEST_IP,
                    key.remote_port,
                    key.guest_port,
                    &payload,
                );
                let frame = self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_UDP, &udp);
                self.push_rx(frame);
            }
        }
    }

    fn accept_forwards(&mut self) {
        for idx in 0..self.forwards.len() {
            loop {
                if self.tcp_conns.len() >= MAX_TCP_CONNS {
                    break;
                }
                let accept_res = self.forwards[idx].listener.accept();
                let (stream, _) = match accept_res {
                    Ok(pair) => pair,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                };
                let guest_port = self.forwards[idx].guest_port;
                let fd: OwnedFd = stream.into();
                if configure_nonblock_tcp_fd(fd.as_raw_fd()).is_err() {
                    continue;
                }
                let remote_port = loop {
                    let p = self.next_inbound_port;
                    self.next_inbound_port = if p == 64_999 { 40_000 } else { p + 1 };
                    let candidate = TcpKey {
                        guest_port,
                        remote_ip: GATEWAY_IP,
                        remote_port: p,
                    };
                    if !self.tcp_conns.contains_key(&candidate) {
                        break p;
                    }
                };
                let key = TcpKey {
                    guest_port,
                    remote_ip: GATEWAY_IP,
                    remote_port,
                };
                let isn = self.alloc_seq();
                self.tcp_conns.insert(
                    key,
                    TcpConn {
                        key,
                        fd,
                        phase: TcpPhase::InboundSynSent,
                        guest_next_seq: 0,
                        host_seq: isn.wrapping_add(1),
                        guest_acked_seq: isn,
                        guest_window: 65535,
                        host_eof: false,
                        fin_sent_to_guest: false,
                        to_host: VecDeque::new(),
                        last_active: Instant::now(),
                    },
                );
                let seg = build_tcp_segment(
                    key.remote_ip,
                    GUEST_IP,
                    key.remote_port,
                    key.guest_port,
                    isn,
                    0,
                    TCP_SYN,
                    65535,
                    Some(TCP_MSS as u16),
                    &[],
                );
                let frame = self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                self.push_rx(frame);
            }
        }
    }

    fn handle_tcp_tx(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, tcp: &[u8]) {
        if src_ip != GUEST_IP || tcp.len() < 20 {
            return;
        }
        let data_off = usize::from(tcp[12] >> 4) * 4;
        if data_off < 20 || data_off > tcp.len() {
            return;
        }
        let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
        let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
        let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
        let flags = tcp[13];
        let window = u32::from(u16::from_be_bytes([tcp[14], tcp[15]]));
        let payload = &tcp[data_off..];
        let key = TcpKey {
            guest_port: src_port,
            remote_ip: dst_ip,
            remote_port: dst_port,
        };

        if flags & TCP_RST != 0 {
            self.tcp_conns.remove(&key);
            return;
        }

        if let Some(conn) = self.tcp_conns.get_mut(&key) {
            conn.last_active = Instant::now();
            match conn.phase {
                TcpPhase::Connecting => {
                    if flags & TCP_SYN != 0 && seq.wrapping_add(1) == conn.guest_next_seq {
                        return;
                    }
                    self.send_tcp_rst(key, ack, seq);
                    self.tcp_conns.remove(&key);
                }
                TcpPhase::InboundSynSent => {
                    if (flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK) && ack == conn.host_seq
                    {
                        conn.guest_next_seq = seq.wrapping_add(1);
                        conn.guest_acked_seq = ack;
                        conn.guest_window = window.max(1024);
                        conn.phase = TcpPhase::Established;
                        let host_seq = conn.host_seq;
                        let gnext = conn.guest_next_seq;
                        let rx_win = conn.host_rx_window();
                        let seg = build_tcp_segment(
                            key.remote_ip,
                            GUEST_IP,
                            key.remote_port,
                            key.guest_port,
                            host_seq,
                            gnext,
                            TCP_ACK,
                            rx_win,
                            None,
                            &[],
                        );
                        let frame =
                            self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                        self.push_rx(frame);
                    }
                }
                TcpPhase::Established | TcpPhase::FinWaitGuest | TcpPhase::CloseWaitGuest => {
                    if flags & TCP_ACK != 0
                        && seq_gt(ack, conn.guest_acked_seq)
                        && !seq_gt(ack, conn.host_seq)
                    {
                        conn.guest_acked_seq = ack;
                    }
                    conn.guest_window = window;

                    let mut need_ack = false;
                    if !payload.is_empty() {
                        if seq == conn.guest_next_seq {
                            let room = TCP_HOST_BUF_CAP.saturating_sub(conn.to_host.len());
                            let take = payload.len().min(room);
                            conn.to_host.extend(&payload[..take]);
                            conn.guest_next_seq = conn.guest_next_seq.wrapping_add(take as u32);
                            need_ack = true;
                        } else {
                            need_ack = true;
                        }
                    }

                    let mut close_now = false;
                    if flags & TCP_FIN != 0 {
                        let fin_seq = seq.wrapping_add(payload.len() as u32);
                        if fin_seq == conn.guest_next_seq {
                            conn.guest_next_seq = conn.guest_next_seq.wrapping_add(1);
                            need_ack = true;
                            if conn.phase == TcpPhase::FinWaitGuest {
                                close_now = true;
                            } else {
                                conn.phase = TcpPhase::CloseWaitGuest;
                            }
                        }
                    }

                    let _ = flush_tcp_to_host(conn);
                    if close_now {
                        let host_seq = conn.host_seq;
                        let gnext = conn.guest_next_seq;
                        let rx_win = conn.host_rx_window();
                        let seg = build_tcp_segment(
                            key.remote_ip,
                            GUEST_IP,
                            key.remote_port,
                            key.guest_port,
                            host_seq,
                            gnext,
                            TCP_ACK,
                            rx_win,
                            None,
                            &[],
                        );
                        let frame =
                            self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                        self.push_rx(frame);
                        self.tcp_conns.remove(&key);
                        return;
                    }
                    if conn.phase == TcpPhase::CloseWaitGuest && conn.to_host.is_empty() {
                        unsafe {
                            let _ = libc::shutdown(conn.fd.as_raw_fd(), libc::SHUT_WR);
                        }
                    }

                    if need_ack {
                        let host_seq = conn.host_seq;
                        let gnext = conn.guest_next_seq;
                        let rx_win = conn.host_rx_window();
                        let seg = build_tcp_segment(
                            key.remote_ip,
                            GUEST_IP,
                            key.remote_port,
                            key.guest_port,
                            host_seq,
                            gnext,
                            TCP_ACK,
                            rx_win,
                            None,
                            &[],
                        );
                        let frame =
                            self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                        self.push_rx(frame);
                    }
                }
            }
            return;
        }

        if (flags & TCP_SYN) == 0 || (flags & TCP_ACK) != 0 {
            self.send_tcp_rst(key, ack, seq.wrapping_add(payload.len() as u32));
            return;
        }
        if self.tcp_conns.len() >= MAX_TCP_CONNS || dst_ip.is_multicast() || dst_ip.is_broadcast() {
            if trace_net_enabled() {
                eprintln!(
                    "[cowsh-net] tcp reject {}:{} -> {}:{} (active={})",
                    GUEST_IP,
                    src_port,
                    dst_ip,
                    dst_port,
                    self.tcp_conns.len()
                );
            }
            self.send_tcp_rst(key, 0, seq.wrapping_add(1));
            return;
        }

        let target_ip = self.map_target_ip(dst_ip, dst_port);
        if trace_net_enabled() {
            eprintln!(
                "[cowsh-net] tcp syn {}:{} -> {}:{} (target {}:{})",
                GUEST_IP, src_port, dst_ip, dst_port, target_ip, dst_port
            );
        }
        match connect_nonblock_tcp(target_ip, dst_port) {
            Ok((fd, connected_now)) => {
                let isn = self.alloc_seq();
                let mut conn = TcpConn {
                    key,
                    fd,
                    phase: if connected_now {
                        TcpPhase::Established
                    } else {
                        TcpPhase::Connecting
                    },
                    guest_next_seq: seq.wrapping_add(1),
                    host_seq: isn.wrapping_add(1),
                    guest_acked_seq: isn,
                    guest_window: window.max(1024),
                    host_eof: false,
                    fin_sent_to_guest: false,
                    to_host: VecDeque::new(),
                    last_active: Instant::now(),
                };
                if connected_now {
                    conn.host_seq = isn.wrapping_add(1);
                    let gnext = conn.guest_next_seq;
                    let rx_win = conn.host_rx_window();
                    self.tcp_conns.insert(key, conn);
                    let seg = build_tcp_segment(
                        key.remote_ip,
                        GUEST_IP,
                        key.remote_port,
                        key.guest_port,
                        isn,
                        gnext,
                        TCP_SYN | TCP_ACK,
                        rx_win,
                        Some(TCP_MSS as u16),
                        &[],
                    );
                    let frame = self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                    self.push_rx(frame);
                } else {
                    self.tcp_conns.insert(key, conn);
                }
            }
            Err(_) => {
                self.send_tcp_rst(key, 0, seq.wrapping_add(1));
            }
        }
    }

    fn poll_tcp(&mut self) {
        let now = Instant::now();
        let keys: Vec<TcpKey> = self.tcp_conns.keys().copied().collect();
        for key in keys {
            let Some(mut conn) = self.tcp_conns.remove(&key) else {
                continue;
            };
            let idle = now.saturating_duration_since(conn.last_active);
            let timeout = match conn.phase {
                TcpPhase::Connecting | TcpPhase::InboundSynSent => TCP_HANDSHAKE_TIMEOUT,
                TcpPhase::FinWaitGuest => TCP_FIN_WAIT_TIMEOUT,
                TcpPhase::Established | TcpPhase::CloseWaitGuest => TCP_IDLE_TIMEOUT,
            };
            if idle >= timeout {
                self.send_tcp_rst(key, conn.host_seq, conn.guest_next_seq);
                continue;
            }
            let mut keep = true;
            match conn.phase {
                TcpPhase::Connecting => {
                    let mut pfd = libc::pollfd {
                        fd: conn.fd.as_raw_fd(),
                        events: libc::POLLOUT | libc::POLLERR | libc::POLLHUP,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&raw mut pfd, 1, 0) };
                    if rc > 0 && pfd.revents != 0 {
                        let mut so_err: libc::c_int = 0;
                        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                        let grc = unsafe {
                            libc::getsockopt(
                                conn.fd.as_raw_fd(),
                                libc::SOL_SOCKET,
                                libc::SO_ERROR,
                                (&raw mut so_err).cast(),
                                &raw mut len,
                            )
                        };
                        if grc == 0 && so_err == 0 {
                            conn.phase = TcpPhase::Established;
                            conn.last_active = now;
                            let isn = conn.host_seq.wrapping_sub(1);
                            let seg = build_tcp_segment(
                                key.remote_ip,
                                GUEST_IP,
                                key.remote_port,
                                key.guest_port,
                                isn,
                                conn.guest_next_seq,
                                TCP_SYN | TCP_ACK,
                                conn.host_rx_window(),
                                Some(TCP_MSS as u16),
                                &[],
                            );
                            let frame =
                                self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                            self.push_rx(frame);
                        } else {
                            self.send_tcp_rst(key, 0, conn.guest_next_seq);
                            keep = false;
                        }
                    }
                }
                TcpPhase::InboundSynSent => {}
                TcpPhase::Established | TcpPhase::CloseWaitGuest | TcpPhase::FinWaitGuest => {
                    let prev_len = conn.to_host.len();
                    if !conn.to_host.is_empty() && flush_tcp_to_host(&mut conn).is_err() {
                        self.send_tcp_rst(key, conn.host_seq, conn.guest_next_seq);
                        keep = false;
                    } else if conn.to_host.len() < prev_len {
                        conn.last_active = now;
                    }
                    if keep && conn.phase == TcpPhase::CloseWaitGuest && conn.to_host.is_empty() {
                        unsafe {
                            let _ = libc::shutdown(conn.fd.as_raw_fd(), libc::SHUT_WR);
                        }
                    }
                    if keep
                        && !conn.host_eof
                        && matches!(conn.phase, TcpPhase::Established | TcpPhase::CloseWaitGuest)
                    {
                        self.drain_tcp_from_host(&mut conn, &mut keep);
                    }
                }
            }
            if keep {
                self.tcp_conns.insert(key, conn);
            }
        }
    }

    fn drain_tcp_from_host(&mut self, conn: &mut TcpConn, keep: &mut bool) {
        let mut buf = [0u8; TCP_MSS];
        for _ in 0..32 {
            if self.rx_frames.len() >= MAX_RX_FRAMES {
                break;
            }
            let avail = conn.can_send_to_guest();
            if avail == 0 {
                break;
            }
            let want = avail.min(TCP_MSS);
            let n = unsafe { libc::recv(conn.fd.as_raw_fd(), buf.as_mut_ptr().cast(), want, 0) };
            if n > 0 {
                let slice = &buf[..n as usize];
                let seq = conn.host_seq;
                conn.host_seq = conn.host_seq.wrapping_add(slice.len() as u32);
                conn.last_active = Instant::now();
                let seg = build_tcp_segment(
                    conn.key.remote_ip,
                    GUEST_IP,
                    conn.key.remote_port,
                    conn.key.guest_port,
                    seq,
                    conn.guest_next_seq,
                    TCP_ACK | TCP_PSH,
                    conn.host_rx_window(),
                    None,
                    slice,
                );
                let frame = self.build_ipv4_frame(conn.key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                self.push_rx(frame);
            } else if n == 0 {
                conn.host_eof = true;
                if !conn.fin_sent_to_guest {
                    conn.fin_sent_to_guest = true;
                    let seq = conn.host_seq;
                    conn.host_seq = conn.host_seq.wrapping_add(1);
                    let seg = build_tcp_segment(
                        conn.key.remote_ip,
                        GUEST_IP,
                        conn.key.remote_port,
                        conn.key.guest_port,
                        seq,
                        conn.guest_next_seq,
                        TCP_FIN | TCP_ACK,
                        conn.host_rx_window(),
                        None,
                        &[],
                    );
                    let frame =
                        self.build_ipv4_frame(conn.key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                    self.push_rx(frame);
                    if conn.phase == TcpPhase::CloseWaitGuest {
                        *keep = false;
                    } else {
                        conn.phase = TcpPhase::FinWaitGuest;
                    }
                }
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                self.send_tcp_rst(conn.key, conn.host_seq, conn.guest_next_seq);
                *keep = false;
                break;
            }
        }
    }

    fn send_tcp_rst(&mut self, key: TcpKey, seq: u32, ack: u32) {
        let seg = build_tcp_segment(
            key.remote_ip,
            GUEST_IP,
            key.remote_port,
            key.guest_port,
            seq,
            ack,
            TCP_RST | TCP_ACK,
            0,
            None,
            &[],
        );
        let frame = self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
        self.push_rx(frame);
    }

    fn map_target_ip(&self, dst_ip: Ipv4Addr, dst_port: u16) -> Ipv4Addr {
        if dst_ip == DNS_IP && dst_port == 53 {
            self.host_dns
        } else if dst_ip == GATEWAY_IP || dst_ip == DNS_IP {
            Ipv4Addr::LOCALHOST
        } else {
            dst_ip
        }
    }

    fn alloc_seq(&mut self) -> u32 {
        self.seq_seed = self.seq_seed.wrapping_add(64_001);
        self.seq_seed
    }

    fn build_ipv4_frame(
        &mut self,
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        proto: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let total_len = (20 + payload.len()) as u16;
        let ident = self.ip_ident;
        self.ip_ident = self.ip_ident.wrapping_add(1);

        let mut out = Vec::with_capacity(ETH_HDR_LEN + usize::from(total_len));
        out.extend_from_slice(&GUEST_MAC);
        out.extend_from_slice(&GATEWAY_MAC);
        out.extend_from_slice(&ETH_TYPE_IPV4.to_be_bytes());

        let ip_start = out.len();
        out.extend_from_slice(&[
            0x45,
            0,
            (total_len >> 8) as u8,
            total_len as u8,
            (ident >> 8) as u8,
            ident as u8,
            0x40,
            0x00,
            64,
            proto,
            0,
            0,
        ]);
        out.extend_from_slice(&src_ip.octets());
        out.extend_from_slice(&dst_ip.octets());
        let csum = internet_checksum(&out[ip_start..ip_start + 20]);
        out[ip_start + 10..ip_start + 12].copy_from_slice(&csum.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }
}

impl TcpConn {
    fn host_rx_window(&self) -> u16 {
        TCP_HOST_BUF_CAP
            .saturating_sub(self.to_host.len())
            .min(65535) as u16
    }

    fn can_send_to_guest(&self) -> usize {
        let in_flight = self.host_seq.wrapping_sub(self.guest_acked_seq);
        self.guest_window.saturating_sub(in_flight) as usize
    }
}

fn seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

fn flush_tcp_to_host(conn: &mut TcpConn) -> io::Result<()> {
    while !conn.to_host.is_empty() {
        let slice = conn.to_host.as_slices().0;
        let n = unsafe { libc::send(conn.fd.as_raw_fd(), slice.as_ptr().cast(), slice.len(), 0) };
        if n > 0 {
            conn.to_host.drain(..n as usize);
        } else if n < 0 {
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => break,
                _ => return Err(err),
            }
        } else {
            break;
        }
    }
    Ok(())
}

fn configure_nonblock_tcp_fd(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    let one: libc::c_int = 1;
    unsafe {
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        let _ = libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            (&raw const one).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    Ok(())
}

fn connect_nonblock_tcp(ip: Ipv4Addr, port: u16) -> io::Result<(OwnedFd, bool)> {
    let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    configure_nonblock_tcp_fd(fd.as_raw_fd())?;
    let sa = libc::sockaddr_in {
        sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(ip.octets()),
        },
        sin_zero: [0; 8],
    };
    let rc = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&raw const sa).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok((fd, true))
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINPROGRESS) || err.kind() == io::ErrorKind::WouldBlock
        {
            Ok((fd, false))
        } else {
            Err(err)
        }
    }
}

fn discover_host_dns() -> Ipv4Addr {
    if let Ok(text) = fs::read_to_string("/etc/resolv.conf") {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("nameserver")
                && let Ok(ip) = rest.trim().parse::<Ipv4Addr>()
            {
                return ip;
            }
        }
    }
    Ipv4Addr::new(1, 1, 1, 1)
}

fn sum_16bit_words(data: &[u8]) -> u32 {
    let (chunks, remainder) = data.as_chunks::<2>();
    let mut sum: u32 = chunks
        .iter()
        .map(|c| u32::from(u16::from_be_bytes(*c)))
        .sum();
    if let Some(&b) = remainder.first() {
        sum += u32::from(u16::from_be_bytes([b, 0]));
    }
    sum
}

fn fold_checksum(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn internet_checksum(data: &[u8]) -> u16 {
    fold_checksum(sum_16bit_words(data))
}

fn transport_checksum(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, segment: &[u8]) -> u16 {
    let mut sum = sum_16bit_words(&src.octets()) + sum_16bit_words(&dst.octets());
    sum += u32::from(proto);
    sum += segment.len() as u32;
    sum += sum_16bit_words(segment);
    fold_checksum(sum)
}

fn build_udp_segment(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let len = (8 + payload.len()) as u16;
    let mut seg = Vec::with_capacity(usize::from(len));
    seg.extend_from_slice(&src_port.to_be_bytes());
    seg.extend_from_slice(&dst_port.to_be_bytes());
    seg.extend_from_slice(&len.to_be_bytes());
    seg.extend_from_slice(&0u16.to_be_bytes());
    seg.extend_from_slice(payload);
    let csum = transport_checksum(src_ip, dst_ip, IP_PROTO_UDP, &seg);
    let final_csum = if csum == 0 { 0xffff } else { csum };
    seg[6..8].copy_from_slice(&final_csum.to_be_bytes());
    seg
}

#[allow(clippy::too_many_arguments)]
fn build_tcp_segment(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    mss: Option<u16>,
    payload: &[u8],
) -> Vec<u8> {
    let hdr_len = if mss.is_some() { 24 } else { 20 };
    let mut seg = Vec::with_capacity(hdr_len + payload.len());
    seg.extend_from_slice(&src_port.to_be_bytes());
    seg.extend_from_slice(&dst_port.to_be_bytes());
    seg.extend_from_slice(&seq.to_be_bytes());
    seg.extend_from_slice(&ack.to_be_bytes());
    seg.push(((hdr_len / 4) as u8) << 4);
    seg.push(flags);
    seg.extend_from_slice(&window.to_be_bytes());
    seg.extend_from_slice(&0u16.to_be_bytes()); // checksum
    seg.extend_from_slice(&0u16.to_be_bytes()); // urgent
    if let Some(m) = mss {
        seg.extend_from_slice(&[2, 4, (m >> 8) as u8, m as u8]);
    }
    seg.extend_from_slice(payload);
    let csum = transport_checksum(src_ip, dst_ip, IP_PROTO_TCP, &seg);
    seg[16..18].copy_from_slice(&csum.to_be_bytes());
    seg
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn nat_answers_arp_and_icmp_echo() {
        let mut nat = NetNat::new(&[]).unwrap();

        // ARP request for gateway 10.0.2.2
        let mut arp = Vec::with_capacity(42);
        arp.extend_from_slice(&[0xff; 6]);
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&ETH_TYPE_ARP.to_be_bytes());
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        arp.push(6);
        arp.push(4);
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&GUEST_IP.octets());
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&GATEWAY_IP.octets());

        nat.handle_guest_tx(&arp);
        let reply = nat.pop_rx_frame().expect("expected ARP reply");
        assert_eq!(&reply[0..6], &GUEST_MAC);
        assert_eq!(&reply[6..12], &GATEWAY_MAC);
        assert_eq!(&reply[20..22], &2u16.to_be_bytes());
        assert_eq!(&reply[22..28], &GATEWAY_MAC);
        assert_eq!(&reply[28..32], &GATEWAY_IP.octets());

        // ICMP Echo request to 10.0.2.2
        let mut icmp = vec![8u8, 0, 0, 0, 0x12, 0x34, 0x00, 0x01, b'h', b'i'];
        let ic = internet_checksum(&icmp);
        icmp[2..4].copy_from_slice(&ic.to_be_bytes());
        let ping_frame = nat.build_ipv4_frame(GUEST_IP, GATEWAY_IP, IP_PROTO_ICMP, &icmp);
        nat.handle_guest_tx(&ping_frame);
        let pong = nat.pop_rx_frame().expect("expected ICMP echo reply");
        assert_eq!(pong[ETH_HDR_LEN + 20], 0); // Echo reply type
        assert_eq!(&pong[ETH_HDR_LEN + 28..ETH_HDR_LEN + 30], b"hi");
    }

    #[test]
    fn nat_proxies_udp_and_tcp_against_local_sockets() {
        let udp_srv = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let udp_port = udp_srv.local_addr().unwrap().port();
        udp_srv
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let tcp_srv = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let tcp_port = tcp_srv.local_addr().unwrap().port();

        let mut nat = NetNat::new(&[]).unwrap();

        // UDP TX to 10.0.2.2:udp_port -> host 127.0.0.1:udp_port
        let udp_seg = build_udp_segment(GUEST_IP, GATEWAY_IP, 4444, udp_port, b"ping-udp");
        let udp_frame = nat.build_ipv4_frame(GUEST_IP, GATEWAY_IP, IP_PROTO_UDP, &udp_seg);
        nat.handle_guest_tx(&udp_frame);

        let mut rbuf = [0u8; 64];
        let (n, peer) = udp_srv.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..n], b"ping-udp");
        udp_srv.send_to(b"pong-udp", peer).unwrap();
        let mut udp_rx = None;
        for _ in 0..50 {
            nat.poll_sockets();
            if let Some(frame) = nat.pop_rx_frame() {
                udp_rx = Some(frame);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(udp_rx.unwrap().windows(8).any(|w| w == b"pong-udp"));

        // TCP SYN -> SYN-ACK -> PSH/ACK -> response
        let guest_isn = 1000u32;
        let syn = build_tcp_segment(
            GUEST_IP,
            GATEWAY_IP,
            5555,
            tcp_port,
            guest_isn,
            0,
            TCP_SYN,
            65535,
            Some(1460),
            &[],
        );
        let syn_frame = nat.build_ipv4_frame(GUEST_IP, GATEWAY_IP, IP_PROTO_TCP, &syn);
        nat.handle_guest_tx(&syn_frame);
        let mut synack = None;
        for _ in 0..50 {
            nat.poll_sockets();
            if let Some(frame) = nat.pop_rx_frame() {
                synack = Some(frame);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let synack = synack.expect("expected SYN-ACK");
        let host_isn = u32::from_be_bytes(
            synack[ETH_HDR_LEN + 24..ETH_HDR_LEN + 28]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            synack[ETH_HDR_LEN + 33] & (TCP_SYN | TCP_ACK),
            TCP_SYN | TCP_ACK
        );

        let data_seg = build_tcp_segment(
            GUEST_IP,
            GATEWAY_IP,
            5555,
            tcp_port,
            guest_isn + 1,
            host_isn + 1,
            TCP_ACK | TCP_PSH,
            65535,
            None,
            b"hello-tcp",
        );
        let data_frame = nat.build_ipv4_frame(GUEST_IP, GATEWAY_IP, IP_PROTO_TCP, &data_seg);
        nat.handle_guest_tx(&data_frame);
        let _ack_rx = nat.pop_rx_frame();

        let (mut srv_conn, _) = tcp_srv.accept().unwrap();
        srv_conn
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut sbuf = [0u8; 16];
        assert_eq!(srv_conn.read(&mut sbuf).unwrap(), 9);
        assert_eq!(&sbuf[..9], b"hello-tcp");
        srv_conn.write_all(b"world-tcp").unwrap();

        let mut tcp_rx = None;
        for _ in 0..50 {
            nat.poll_sockets();
            if let Some(frame) = nat.pop_rx_frame() {
                tcp_rx = Some(frame);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let rx = tcp_rx.expect("expected TCP reply frame");
        assert!(rx.windows(9).any(|w| w == b"world-tcp"));
    }

    #[test]
    fn dhcp_reply_uses_broadcast_udp_checksum_matching_ipv4_dst() {
        let mut nat = NetNat::new(&[]).unwrap();
        let mut bootp = vec![0u8; 250];
        bootp[0] = 1;
        bootp[4..8].copy_from_slice(&[1, 2, 3, 4]);
        bootp[28..34].copy_from_slice(&GUEST_MAC);
        bootp[236..240].copy_from_slice(&[99, 130, 83, 99]);
        bootp[240..244].copy_from_slice(&[53, 1, 1, 255]);

        let udp = build_udp_segment(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, &bootp);
        let frame = nat.build_ipv4_frame(
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            IP_PROTO_UDP,
            &udp,
        );
        nat.handle_guest_tx(&frame);
        let reply = nat.pop_rx_frame().expect("expected DHCP OFFER");
        let ip = &reply[ETH_HDR_LEN..];
        let src = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let dst = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        assert_eq!(dst, Ipv4Addr::BROADCAST);
        let udp_reply = &ip[20..];
        assert_eq!(transport_checksum(src, dst, IP_PROTO_UDP, udp_reply), 0);
    }

    #[test]
    fn tcp_ignores_future_ack_and_expires_idle_connections() {
        let mut nat = NetNat::new(&[]).unwrap();
        let mut pipe_fds = [-1i32; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let fd = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let _peer_wr = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

        let key = TcpKey {
            guest_port: 40000,
            remote_ip: GATEWAY_IP,
            remote_port: 80,
        };
        nat.tcp_conns.insert(
            key,
            TcpConn {
                key,
                fd,
                phase: TcpPhase::Established,
                guest_next_seq: 100,
                host_seq: 500,
                guest_acked_seq: 400,
                guest_window: 65535,
                host_eof: false,
                fin_sent_to_guest: false,
                to_host: VecDeque::new(),
                last_active: Instant::now(),
            },
        );

        let bogus_ack = build_tcp_segment(
            GUEST_IP,
            GATEWAY_IP,
            key.guest_port,
            key.remote_port,
            100,
            9999,
            TCP_ACK,
            65535,
            None,
            &[],
        );
        let frame = nat.build_ipv4_frame(GUEST_IP, GATEWAY_IP, IP_PROTO_TCP, &bogus_ack);
        nat.handle_guest_tx(&frame);
        let conn = nat.tcp_conns.get_mut(&key).unwrap();
        assert_eq!(conn.guest_acked_seq, 400);
        assert!(conn.can_send_to_guest() > 0);

        conn.last_active = Instant::now() - TCP_IDLE_TIMEOUT - Duration::from_secs(1);
        nat.poll_tcp();
        assert!(!nat.tcp_conns.contains_key(&key));
        let rst = nat.pop_rx_frame().expect("expected RST on timeout");
        assert_ne!(rst[ETH_HDR_LEN + 33] & TCP_RST, 0);
    }
}

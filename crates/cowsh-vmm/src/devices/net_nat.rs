use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, UdpSocket};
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

struct PendingDnsQuery {
    txid: u16,
    qname: String,
    expires_at: Instant,
}

struct UdpFlow {
    socket: UdpSocket,
    last_active: Instant,
    pending_dns: VecDeque<PendingDnsQuery>,
}

const MAX_PENDING_DNS_QUERIES: usize = 64;
const PENDING_DNS_TTL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcpPhase {
    Connecting,
    SynReceived,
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
    guest_fin_seen: bool,
    wr_shutdown_sent: bool,
    to_host: VecDeque<u8>,
    last_active: Instant,
}

struct ForwardListener {
    listener: TcpListener,
    guest_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetAllowRule {
    Ip(Ipv4Addr),
    Cidr { network: u32, mask: u32 },
    Domain(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetPolicy {
    pub allow: Vec<NetAllowRule>,
    pub block_private_lan: bool,
}

impl NetPolicy {
    pub fn from_allowlist(entries: &[String]) -> io::Result<Self> {
        if entries.is_empty() {
            return Ok(Self::default());
        }
        let mut allow = Vec::with_capacity(entries.len());
        for raw in entries {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--net-allow entry cannot be empty",
                ));
            }
            if let Some((ip_str, prefix_str)) = trimmed.split_once('/') {
                let ip: Ipv4Addr = ip_str.parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid CIDR IPv4 address '{trimmed}'"),
                    )
                })?;
                let prefix: u32 = prefix_str.parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid CIDR prefix length '{trimmed}'"),
                    )
                })?;
                if prefix > 32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("CIDR prefix length out of range (0..=32): '{trimmed}'"),
                    ));
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u32 << (32 - prefix)
                };
                let network = u32::from(ip) & mask;
                allow.push(NetAllowRule::Cidr { network, mask });
            } else if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
                allow.push(NetAllowRule::Ip(ip));
            } else {
                let normalized = trimmed.trim_end_matches('.').to_ascii_lowercase();
                let host_part = normalized.strip_prefix("*.").unwrap_or(&normalized);
                if host_part.is_empty()
                    || host_part.starts_with('.')
                    || host_part.ends_with('.')
                    || host_part.contains("..")
                    || !host_part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid --net-allow rule '{trimmed}'"),
                    ));
                }
                allow.push(NetAllowRule::Domain(normalized));
            }
        }
        Ok(Self {
            allow,
            block_private_lan: true,
        })
    }

    pub fn is_restricted(&self) -> bool {
        !self.allow.is_empty() || self.block_private_lan
    }

    fn matches_explicit_ip(&self, ip: Ipv4Addr, is_private: bool) -> bool {
        let bits = u32::from(ip);
        self.allow.iter().any(|rule| match rule {
            NetAllowRule::Ip(allowed) => *allowed == ip,
            // Broad wildcards like `0.0.0.0/0` (prefix < 8) must never silently disable
            // `block_private_lan` protection for private LAN or cloud metadata ranges.
            NetAllowRule::Cidr { network, mask } => {
                if is_private && mask.count_ones() < 8 {
                    false
                } else {
                    (bits & *mask) == *network
                }
            }
            NetAllowRule::Domain(_) => false,
        })
    }

    fn matches_domain(&self, name: &str) -> bool {
        let lowered = name.trim_end_matches('.').to_ascii_lowercase();
        if lowered.is_empty() {
            return false;
        }
        self.allow.iter().any(|rule| match rule {
            NetAllowRule::Domain(pattern) => domain_matches(pattern, &lowered),
            _ => false,
        })
    }
}

fn domain_matches(pattern: &str, host: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        host == suffix
            || (host.len() > suffix.len()
                && host.ends_with(suffix)
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
    } else {
        host == pattern
    }
}

pub fn is_private_or_metadata_ip(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_link_local()
        || a == 0
        || a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..=19).contains(&b))
        || (a == 100 && (64..=127).contains(&b))
        || a >= 240
}

const MAX_RESOLVED_ALLOW_IPS: usize = 1024;
const RESOLVED_ALLOW_TTL: Duration = Duration::from_secs(600);

pub struct NetNat {
    host_dns: Ipv4Addr,
    policy: NetPolicy,
    allowed_resolved_ips: HashMap<Ipv4Addr, Instant>,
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
        Self::with_policy(port_forwards, NetPolicy::default())
    }

    pub fn with_policy(port_forwards: &[(u16, u16)], policy: NetPolicy) -> io::Result<Self> {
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
            policy,
            allowed_resolved_ips: HashMap::new(),
            rx_frames: VecDeque::new(),
            tcp_conns: HashMap::with_capacity(16),
            udp_flows: HashMap::with_capacity(16),
            forwards,
            next_inbound_port: 40_000,
            seq_seed: random_seq_seed(),
            ip_ident: 1,
        })
    }

    #[cfg(test)]
    fn is_egress_allowed(&self, dst_ip: Ipv4Addr, dst_port: u16) -> bool {
        self.is_egress_allowed_proto(dst_ip, dst_port, false)
    }

    fn is_egress_allowed_proto(&self, dst_ip: Ipv4Addr, dst_port: u16, is_tcp: bool) -> bool {
        if !self.policy.is_restricted() {
            return true;
        }
        if dst_ip == DNS_IP && dst_port == 53 {
            // When an allowlist is active, only filtered UDP:53 DNS queries are permitted;
            // TCP:53 is blocked unless DNS_IP is explicitly allowlisted to prevent bypass/exfil.
            if !is_tcp {
                return true;
            }
            return self.policy.matches_explicit_ip(dst_ip, true);
        }
        let is_priv = is_private_or_metadata_ip(dst_ip) || dst_ip == GATEWAY_IP || dst_ip == DNS_IP;
        if self.policy.matches_explicit_ip(dst_ip, is_priv) {
            return true;
        }
        if self.policy.block_private_lan && is_priv {
            return false;
        }
        if self.policy.allow.is_empty() {
            return true;
        }
        let now = Instant::now();
        self.allowed_resolved_ips
            .get(&dst_ip)
            .is_some_and(|&exp| exp > now)
    }

    fn snoop_dns_response(&mut self, payload: &[u8], pending: &mut VecDeque<PendingDnsQuery>) {
        if self.policy.allow.is_empty() {
            return;
        }
        let now = Instant::now();
        pending.retain(|q| q.expires_at > now);
        let Some((txid, qname, records)) = parse_dns_a_records(payload) else {
            return;
        };
        let Some(pos) = pending
            .iter()
            .position(|q| q.txid == txid && q.qname == qname)
        else {
            return;
        };
        pending.remove(pos);
        if !self.policy.matches_domain(&qname) {
            return;
        }
        if self.allowed_resolved_ips.len() >= MAX_RESOLVED_ALLOW_IPS {
            self.allowed_resolved_ips.retain(|_, exp| *exp > now);
        }
        for (ip, rr_ttl_secs) in records {
            if self.policy.block_private_lan && is_private_or_metadata_ip(ip) {
                continue;
            }
            let ttl = Duration::from_secs(u64::from(rr_ttl_secs)).min(RESOLVED_ALLOW_TTL);
            if ttl.is_zero() {
                continue;
            }
            let expiry = now + ttl;
            if self.allowed_resolved_ips.len() < MAX_RESOLVED_ALLOW_IPS
                || self.allowed_resolved_ips.contains_key(&ip)
            {
                self.allowed_resolved_ips.insert(ip, expiry);
            }
        }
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
                TcpPhase::Connecting | TcpPhase::SynReceived => {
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
        // Drop fragmented IPv4 packets (MF flag or non-zero fragment offset).
        let flags_frag = u16::from_be_bytes([ip[6], ip[7]]);
        if (flags_frag & 0x3fff) != 0 {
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
        if src_ip != GUEST_IP || icmp.len() < 8 || icmp[0] != 8 || icmp[1] != 0 {
            return;
        }
        if dst_ip != GATEWAY_IP && dst_ip != DNS_IP {
            return;
        }
        if internet_checksum(icmp) != 0 {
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
        if src_ip != GUEST_IP
            || dst_ip.is_unspecified()
            || dst_ip.is_broadcast()
            || dst_ip.is_multicast()
        {
            return;
        }
        if !self.is_egress_allowed_proto(dst_ip, dst_port, false) {
            if trace_net_enabled() {
                eprintln!(
                    "[cowsh-net] udp policy reject {}:{} -> {}:{}",
                    GUEST_IP, src_port, dst_ip, dst_port
                );
            }
            return;
        }

        let dns_query_info = if dst_ip == DNS_IP && dst_port == 53 && !self.policy.allow.is_empty()
        {
            match parse_dns_query(data) {
                Some((txid, qname)) if self.policy.matches_domain(&qname) => Some((txid, qname)),
                _ => {
                    if let Some(refused) = build_dns_refused_response(data)
                        && let Some(udp) =
                            build_udp_segment_opt(DNS_IP, GUEST_IP, 53, src_port, &refused)
                        && let Some(frame) =
                            self.build_ipv4_frame_opt(DNS_IP, GUEST_IP, IP_PROTO_UDP, &udp)
                    {
                        self.push_rx(frame);
                    }
                    return;
                }
            }
        } else {
            None
        };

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
                    pending_dns: VecDeque::new(),
                },
            );
        }
        let target_ip = self.map_target_ip(dst_ip, dst_port);
        if let Some(flow) = self.udp_flows.get_mut(&key) {
            let now = Instant::now();
            flow.last_active = now;
            if let Some((txid, qname)) = dns_query_info {
                flow.pending_dns.retain(|q| q.expires_at > now);
                if flow.pending_dns.len() >= MAX_PENDING_DNS_QUERIES {
                    flow.pending_dns.pop_front();
                }
                flow.pending_dns.push_back(PendingDnsQuery {
                    txid,
                    qname,
                    expires_at: now + PENDING_DNS_TTL,
                });
            }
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
        // Prefer evicting non-DNS flows before DNS flows so packet floods cannot starve DNS.
        let oldest_non_dns = self
            .udp_flows
            .iter()
            .filter(|(k, _)| !(k.remote_ip == DNS_IP && k.remote_port == 53))
            .min_by_key(|(_, flow)| flow.last_active)
            .map(|(k, _)| *k);
        let victim = oldest_non_dns.or_else(|| {
            self.udp_flows
                .iter()
                .min_by_key(|(_, flow)| flow.last_active)
                .map(|(k, _)| *k)
        });
        if let Some(key) = victim {
            self.udp_flows.remove(&key);
        }
    }

    fn poll_udp(&mut self) {
        let now = Instant::now();
        self.udp_flows
            .retain(|_, flow| now.saturating_duration_since(flow.last_active) < UDP_IDLE_TIMEOUT);
        if self.udp_flows.is_empty() {
            return;
        }
        let entries: Vec<(UdpKey, RawFd)> = self
            .udp_flows
            .iter()
            .map(|(k, f)| (*k, f.socket.as_raw_fd()))
            .collect();
        let mut pfds: Vec<libc::pollfd> = entries
            .iter()
            .map(|&(_, fd)| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 0) };
        if ready <= 0 {
            return;
        }
        let mut buf = [0u8; MAX_UDP_RX_PAYLOAD + 1];
        for ((key, _), pfd) in entries.into_iter().zip(pfds) {
            if (pfd.revents & libc::POLLIN) == 0 {
                continue;
            }
            let expected_peer = SocketAddr::V4(SocketAddrV4::new(
                self.map_target_ip(key.remote_ip, key.remote_port),
                key.remote_port,
            ));
            let mut responses = Vec::new();
            let mut pending_dns = VecDeque::new();
            if let Some(flow) = self.udp_flows.get_mut(&key) {
                while self.rx_frames.len() + responses.len() < MAX_RX_FRAMES {
                    match flow.socket.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            // Drop forged datagrams not originating from the expected remote endpoint.
                            if peer != expected_peer {
                                continue;
                            }
                            flow.last_active = now;
                            if n <= MAX_UDP_RX_PAYLOAD {
                                responses.push(buf[..n].to_vec());
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
                if key.remote_ip == DNS_IP && key.remote_port == 53 && !responses.is_empty() {
                    pending_dns = std::mem::take(&mut flow.pending_dns);
                }
            }
            let is_dns = key.remote_ip == DNS_IP && key.remote_port == 53;
            for payload in responses {
                if is_dns {
                    self.snoop_dns_response(&payload, &mut pending_dns);
                }
                if let Some(udp) = build_udp_segment_opt(
                    key.remote_ip,
                    GUEST_IP,
                    key.remote_port,
                    key.guest_port,
                    &payload,
                ) && let Some(frame) =
                    self.build_ipv4_frame_opt(key.remote_ip, GUEST_IP, IP_PROTO_UDP, &udp)
                {
                    self.push_rx(frame);
                }
            }
            if is_dns
                && !pending_dns.is_empty()
                && let Some(flow) = self.udp_flows.get_mut(&key)
            {
                flow.pending_dns = pending_dns;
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
                        guest_fin_seen: false,
                        wr_shutdown_sent: false,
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
            if let Some(conn) = self.tcp_conns.get(&key) {
                let valid_rst = conn.guest_next_seq == 0 || seq == conn.guest_next_seq;
                if valid_rst {
                    self.tcp_conns.remove(&key);
                }
            }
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
                TcpPhase::SynReceived => {
                    if flags & TCP_SYN != 0 && seq.wrapping_add(1) == conn.guest_next_seq {
                        return;
                    }
                    if flags & TCP_ACK != 0 && ack == conn.host_seq {
                        conn.guest_acked_seq = ack;
                        conn.guest_window = window;
                        conn.phase = TcpPhase::Established;
                        // Fall through to handle optional piggybacked payload/FIN.
                    } else {
                        return;
                    }
                    let mut need_ack = false;
                    if !payload.is_empty() && seq == conn.guest_next_seq {
                        let room = TCP_HOST_BUF_CAP.saturating_sub(conn.to_host.len());
                        let take = payload.len().min(room);
                        conn.to_host.extend(&payload[..take]);
                        conn.guest_next_seq = conn.guest_next_seq.wrapping_add(take as u32);
                        need_ack = true;
                    }
                    if flags & TCP_FIN != 0
                        && !conn.guest_fin_seen
                        && seq.wrapping_add(payload.len() as u32) == conn.guest_next_seq
                    {
                        conn.guest_fin_seen = true;
                        conn.guest_next_seq = conn.guest_next_seq.wrapping_add(1);
                        conn.phase = TcpPhase::CloseWaitGuest;
                        need_ack = true;
                    }
                    let _ = flush_tcp_to_host(conn);
                    if conn.phase == TcpPhase::CloseWaitGuest
                        && conn.to_host.is_empty()
                        && !conn.wr_shutdown_sent
                    {
                        conn.wr_shutdown_sent = true;
                        unsafe {
                            let _ = libc::shutdown(conn.fd.as_raw_fd(), libc::SHUT_WR);
                        }
                    }
                    if need_ack {
                        let seg = build_tcp_segment(
                            key.remote_ip,
                            GUEST_IP,
                            key.remote_port,
                            key.guest_port,
                            conn.host_seq,
                            conn.guest_next_seq,
                            TCP_ACK,
                            conn.host_rx_window(),
                            None,
                            &[],
                        );
                        let frame =
                            self.build_ipv4_frame(key.remote_ip, GUEST_IP, IP_PROTO_TCP, &seg);
                        self.push_rx(frame);
                    }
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
                    if flags & TCP_ACK != 0 && !seq_gt(ack, conn.host_seq) {
                        if seq_gt(ack, conn.guest_acked_seq) {
                            conn.guest_acked_seq = ack;
                        }
                        conn.guest_window = window;
                    }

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
                    if flags & TCP_FIN != 0 && !conn.guest_fin_seen {
                        let fin_seq = seq.wrapping_add(payload.len() as u32);
                        if fin_seq == conn.guest_next_seq {
                            conn.guest_fin_seen = true;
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
                    if conn.phase == TcpPhase::CloseWaitGuest
                        && conn.to_host.is_empty()
                        && !conn.wr_shutdown_sent
                    {
                        conn.wr_shutdown_sent = true;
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

        if (flags & TCP_SYN) == 0 || (flags & (TCP_ACK | TCP_FIN)) != 0 {
            self.send_tcp_rst(key, ack, seq.wrapping_add(payload.len() as u32));
            return;
        }
        if self.tcp_conns.len() >= MAX_TCP_CONNS
            || dst_ip.is_unspecified()
            || dst_ip.is_multicast()
            || dst_ip.is_broadcast()
            || !self.is_egress_allowed_proto(dst_ip, dst_port, true)
        {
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
                        TcpPhase::SynReceived
                    } else {
                        TcpPhase::Connecting
                    },
                    guest_next_seq: seq.wrapping_add(1),
                    host_seq: isn.wrapping_add(1),
                    guest_acked_seq: isn,
                    guest_window: window.max(1024),
                    host_eof: false,
                    fin_sent_to_guest: false,
                    guest_fin_seen: false,
                    wr_shutdown_sent: false,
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
        if self.tcp_conns.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut tcp_conns = std::mem::take(&mut self.tcp_conns);

        // Batch poll Connecting / InboundSynSent sockets in a single syscall.
        let mut pfds: Vec<libc::pollfd> = Vec::new();
        let mut pfd_keys: Vec<TcpKey> = Vec::new();
        for (&key, conn) in &tcp_conns {
            match conn.phase {
                TcpPhase::Connecting => {
                    pfds.push(libc::pollfd {
                        fd: conn.fd.as_raw_fd(),
                        events: libc::POLLOUT | libc::POLLERR | libc::POLLHUP,
                        revents: 0,
                    });
                    pfd_keys.push(key);
                }
                TcpPhase::InboundSynSent => {
                    pfds.push(libc::pollfd {
                        fd: conn.fd.as_raw_fd(),
                        events: libc::POLLERR | libc::POLLHUP,
                        revents: 0,
                    });
                    pfd_keys.push(key);
                }
                _ => {}
            }
        }
        let mut ready_revents: Vec<(TcpKey, i16)> = Vec::new();
        if !pfds.is_empty() {
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 0) };
            if rc > 0 {
                for (pfd, key) in pfds.iter().zip(pfd_keys.iter()) {
                    if pfd.revents != 0 {
                        ready_revents.push((*key, pfd.revents));
                    }
                }
            }
        }

        tcp_conns.retain(|&key, conn| {
            let idle = now.saturating_duration_since(conn.last_active);
            let timeout = match conn.phase {
                TcpPhase::Connecting | TcpPhase::SynReceived | TcpPhase::InboundSynSent => {
                    TCP_HANDSHAKE_TIMEOUT
                }
                TcpPhase::FinWaitGuest => TCP_FIN_WAIT_TIMEOUT,
                TcpPhase::Established | TcpPhase::CloseWaitGuest => TCP_IDLE_TIMEOUT,
            };
            if idle >= timeout {
                self.send_tcp_rst(key, conn.host_seq, conn.guest_next_seq);
                return false;
            }
            let mut keep = true;
            match conn.phase {
                TcpPhase::Connecting => {
                    let rev = ready_revents
                        .iter()
                        .find_map(|&(k, r)| (k == key).then_some(r))
                        .unwrap_or(0);
                    if rev != 0 {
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
                            conn.phase = TcpPhase::SynReceived;
                            conn.last_active = now;
                            let isn = conn.host_seq.wrapping_sub(1);
                            if let Some(frame) = self.build_tcp_ipv4_frame(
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
                            ) {
                                self.push_rx(frame);
                            }
                        } else {
                            self.send_tcp_rst(key, 0, conn.guest_next_seq);
                            keep = false;
                        }
                    }
                }
                TcpPhase::SynReceived => {}
                TcpPhase::InboundSynSent => {
                    let rev = ready_revents
                        .iter()
                        .find_map(|&(k, r)| (k == key).then_some(r))
                        .unwrap_or(0);
                    if (rev & (libc::POLLERR | libc::POLLHUP)) != 0 {
                        self.send_tcp_rst(key, conn.host_seq, conn.guest_next_seq);
                        keep = false;
                    }
                }
                TcpPhase::Established | TcpPhase::CloseWaitGuest | TcpPhase::FinWaitGuest => {
                    let prev_len = conn.to_host.len();
                    if !conn.to_host.is_empty() && flush_tcp_to_host(conn).is_err() {
                        self.send_tcp_rst(key, conn.host_seq, conn.guest_next_seq);
                        keep = false;
                    } else if conn.to_host.len() < prev_len {
                        conn.last_active = now;
                    }
                    if keep
                        && conn.phase == TcpPhase::CloseWaitGuest
                        && conn.to_host.is_empty()
                        && !conn.wr_shutdown_sent
                    {
                        conn.wr_shutdown_sent = true;
                        unsafe {
                            let _ = libc::shutdown(conn.fd.as_raw_fd(), libc::SHUT_WR);
                        }
                    }
                    if keep
                        && !conn.host_eof
                        && matches!(conn.phase, TcpPhase::Established | TcpPhase::CloseWaitGuest)
                    {
                        self.drain_tcp_from_host(conn, &mut keep);
                    }
                }
            }
            keep
        });
        self.tcp_conns = tcp_conns;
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
                if let Some(frame) = self.build_tcp_ipv4_frame(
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
                ) {
                    self.push_rx(frame);
                }
            } else if n == 0 {
                if self.rx_frames.len() >= MAX_RX_FRAMES {
                    break;
                }
                conn.host_eof = true;
                if !conn.fin_sent_to_guest {
                    conn.fin_sent_to_guest = true;
                    let seq = conn.host_seq;
                    conn.host_seq = conn.host_seq.wrapping_add(1);
                    if let Some(frame) = self.build_tcp_ipv4_frame(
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
                    ) {
                        self.push_rx(frame);
                    }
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
        if let Some(frame) = self.build_tcp_ipv4_frame(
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
        ) {
            self.push_rx(frame);
        }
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
        self.build_ipv4_frame_opt(src_ip, dst_ip, proto, payload)
            .unwrap_or_default()
    }

    fn build_ipv4_frame_opt(
        &mut self,
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        proto: u8,
        payload: &[u8],
    ) -> Option<Vec<u8>> {
        let total_len = u16::try_from(20usize.checked_add(payload.len())?).ok()?;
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
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_tcp_ipv4_frame(
        &mut self,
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
    ) -> Option<Vec<u8>> {
        let tcp_hdr_len: usize = if mss.is_some() { 24 } else { 20 };
        let tcp_len = tcp_hdr_len.checked_add(payload.len())?;
        let total_len = u16::try_from(20usize.checked_add(tcp_len)?).ok()?;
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
            IP_PROTO_TCP,
            0,
            0,
        ]);
        out.extend_from_slice(&src_ip.octets());
        out.extend_from_slice(&dst_ip.octets());
        let ip_csum = internet_checksum(&out[ip_start..ip_start + 20]);
        out[ip_start + 10..ip_start + 12].copy_from_slice(&ip_csum.to_be_bytes());

        let tcp_start = out.len();
        out.extend_from_slice(&src_port.to_be_bytes());
        out.extend_from_slice(&dst_port.to_be_bytes());
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&ack.to_be_bytes());
        out.push(((tcp_hdr_len / 4) as u8) << 4);
        out.push(flags);
        out.extend_from_slice(&window.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes()); // checksum
        out.extend_from_slice(&0u16.to_be_bytes()); // urgent
        if let Some(m) = mss {
            out.extend_from_slice(&[2, 4, (m >> 8) as u8, m as u8]);
        }
        out.extend_from_slice(payload);
        let tcp_csum = transport_checksum(src_ip, dst_ip, IP_PROTO_TCP, &out[tcp_start..]);
        out[tcp_start + 16..tcp_start + 18].copy_from_slice(&tcp_csum.to_be_bytes());
        Some(out)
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

fn random_seq_seed() -> u32 {
    let mut bytes = [0u8; 4];
    let rc = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) };
    if rc == 0 {
        u32::from_ne_bytes(bytes)
    } else {
        0x1020_3040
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
    const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
    const DNS_FALLBACK_TTL: Duration = Duration::from_secs(5);
    static CACHED_HOST_DNS: std::sync::Mutex<Option<(Ipv4Addr, Instant, bool)>> =
        std::sync::Mutex::new(None);

    let now = Instant::now();
    if let Ok(guard) = CACHED_HOST_DNS.lock()
        && let Some((ip, at, is_fallback)) = *guard
    {
        let ttl = if is_fallback {
            DNS_FALLBACK_TTL
        } else {
            DNS_CACHE_TTL
        };
        if now.saturating_duration_since(at) < ttl {
            return ip;
        }
    }

    let mut loopback_fallback = None;
    let mut resolved = None;
    if let Ok(text) = fs::read_to_string("/etc/resolv.conf")
        && let Some(ip) = parse_resolv_conf_dns(&text)
    {
        if !ip.is_loopback() {
            resolved = Some(ip);
        } else {
            loopback_fallback = Some(ip);
        }
    }
    if resolved.is_none()
        && let Ok(output) = std::process::Command::new("/usr/sbin/scutil")
            .arg("--dns")
            .output()
        && output.status.success()
        && let Ok(text) = std::str::from_utf8(&output.stdout)
        && let Some(ip) = parse_scutil_dns(text)
    {
        resolved = Some(ip);
    }
    let (ip, is_fallback) = match resolved.or(loopback_fallback) {
        Some(ip) => (ip, false),
        None => (Ipv4Addr::new(1, 1, 1, 1), true),
    };
    if let Ok(mut guard) = CACHED_HOST_DNS.lock() {
        *guard = Some((ip, now, is_fallback));
    }
    ip
}

fn parse_resolv_conf_dns(text: &str) -> Option<Ipv4Addr> {
    let mut loopback = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("nameserver")
            && rest.starts_with(char::is_whitespace)
            && let Some(token) = rest.split_whitespace().next()
            && let Ok(ip) = token.parse::<Ipv4Addr>()
            && !ip.is_unspecified()
        {
            if !ip.is_loopback() {
                return Some(ip);
            }
            if loopback.is_none() {
                loopback = Some(ip);
            }
        }
    }
    loopback
}

fn parse_scutil_dns(text: &str) -> Option<Ipv4Addr> {
    let mut loopback = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("nameserver[")
            && let Some((_, addr)) = rest.split_once(':')
            && let Ok(ip) = addr.trim().parse::<Ipv4Addr>()
            && !ip.is_unspecified()
        {
            if !ip.is_loopback() {
                return Some(ip);
            }
            if loopback.is_none() {
                loopback = Some(ip);
            }
        }
    }
    loopback
}

fn decode_dns_name(pkt: &[u8], offset: &mut usize) -> Option<String> {
    let mut name = String::new();
    let mut cur = *offset;
    let mut jumped = false;
    let mut jumps = 0usize;
    loop {
        let &len = pkt.get(cur)?;
        if len == 0 {
            if !jumped {
                *offset = cur + 1;
            }
            break;
        }
        if (len & 0xc0) == 0xc0 {
            let &next = pkt.get(cur + 1)?;
            let ptr = (usize::from(len & 0x3f) << 8) | usize::from(next);
            if ptr >= pkt.len() || jumps >= 8 {
                return None;
            }
            if !jumped {
                *offset = cur + 2;
                jumped = true;
            }
            cur = ptr;
            jumps += 1;
            continue;
        }
        if (len & 0xc0) != 0 {
            return None;
        }
        let label_len = usize::from(len);
        let start = cur + 1;
        let end = start.checked_add(label_len)?;
        let label_bytes = pkt.get(start..end)?;
        if !label_bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        let label = std::str::from_utf8(label_bytes).ok()?;
        let added = if name.is_empty() {
            label.len()
        } else {
            label.len() + 1
        };
        if name.len().checked_add(added)? > 255 {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&label.to_ascii_lowercase());
        cur = end;
        if !jumped {
            *offset = cur;
        }
    }
    Some(name)
}

fn parse_dns_query(pkt: &[u8]) -> Option<(u16, String)> {
    if pkt.len() < 12 {
        return None;
    }
    // QR=0 (query), OPCODE=0 (standard query)
    if (pkt[2] & 0x80) != 0 || ((pkt[2] >> 3) & 0x0f) != 0 {
        return None;
    }
    let txid = u16::from_be_bytes([pkt[0], pkt[1]]);
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    if qdcount != 1 {
        return None;
    }
    let mut off = 12usize;
    let qname = decode_dns_name(pkt, &mut off)?;
    if off.checked_add(4)? > pkt.len() {
        return None;
    }
    let qclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
    if qclass != 1 {
        return None;
    }
    Some((txid, qname))
}

fn build_dns_refused_response(query: &[u8]) -> Option<Vec<u8>> {
    if query.len() < 12 {
        return None;
    }
    let mut resp = query.to_vec();
    resp[2] = (resp[2] & 0x79) | 0x80; // QR=1, keep RD, clear TC/AA
    resp[3] = 0x85; // RA=1, RCODE=5 (REFUSED)
    resp[6..12].fill(0); // zero an/ns/ar counts
    Some(resp)
}

type ParsedDnsARecords = (u16, String, Vec<(Ipv4Addr, u32)>);

fn parse_dns_a_records(pkt: &[u8]) -> Option<ParsedDnsARecords> {
    if pkt.len() < 12 {
        return None;
    }
    // QR=1 (response), OPCODE=0 (standard), TC=0 (not truncated), RCODE=0 (NOERROR)
    if (pkt[2] & 0x80) == 0
        || ((pkt[2] >> 3) & 0x0f) != 0
        || (pkt[2] & 0x02) != 0
        || (pkt[3] & 0x0f) != 0
    {
        return None;
    }
    let txid = u16::from_be_bytes([pkt[0], pkt[1]]);
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]);
    if qdcount != 1 || ancount == 0 {
        return None;
    }
    let mut off = 12usize;
    let qname = decode_dns_name(pkt, &mut off)?;
    off = off.checked_add(4)?; // qtype + qclass
    if off > pkt.len() {
        return None;
    }
    let mut allowed_owners: HashSet<String> = HashSet::new();
    allowed_owners.insert(qname.clone());
    let mut records = Vec::new();
    for _ in 0..ancount {
        let owner = decode_dns_name(pkt, &mut off)?;
        if off.checked_add(10)? > pkt.len() {
            break;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let ttl = u32::from_be_bytes([pkt[off + 4], pkt[off + 5], pkt[off + 6], pkt[off + 7]]);
        let rdlen = usize::from(u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]));
        off += 10;
        let rdata_end = off.checked_add(rdlen)?;
        if rdata_end > pkt.len() {
            break;
        }
        if rclass == 1 && allowed_owners.contains(&owner) {
            if rtype == 5 {
                let mut cname_off = off;
                if let Some(target) = decode_dns_name(pkt, &mut cname_off) {
                    allowed_owners.insert(target);
                }
            } else if rtype == 1 && rdlen == 4 {
                records.push((
                    Ipv4Addr::new(pkt[off], pkt[off + 1], pkt[off + 2], pkt[off + 3]),
                    ttl,
                ));
            }
        }
        off = rdata_end;
    }
    Some((txid, qname, records))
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
    build_udp_segment_opt(src_ip, dst_ip, src_port, dst_port, payload).unwrap_or_default()
}

fn build_udp_segment_opt(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let len = u16::try_from(8usize.checked_add(payload.len())?).ok()?;
    let mut seg = Vec::with_capacity(usize::from(len));
    seg.extend_from_slice(&src_port.to_be_bytes());
    seg.extend_from_slice(&dst_port.to_be_bytes());
    seg.extend_from_slice(&len.to_be_bytes());
    seg.extend_from_slice(&0u16.to_be_bytes());
    seg.extend_from_slice(payload);
    let csum = transport_checksum(src_ip, dst_ip, IP_PROTO_UDP, &seg);
    let final_csum = if csum == 0 { 0xffff } else { csum };
    seg[6..8].copy_from_slice(&final_csum.to_be_bytes());
    Some(seg)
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
                guest_fin_seen: false,
                wr_shutdown_sent: false,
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

    #[test]
    fn dns_parsers_prefer_non_loopback_ipv4_and_handle_scutil() {
        let resolv =
            "# comment\nnameserver ::1\nnameserver 127.0.0.1\nnameserver 8.8.8.8 # google\n";
        assert_eq!(
            parse_resolv_conf_dns(resolv),
            Some(Ipv4Addr::new(8, 8, 8, 8))
        );

        let resolv_loopback_only = "nameserver 127.0.0.53\n";
        assert_eq!(
            parse_resolv_conf_dns(resolv_loopback_only),
            Some(Ipv4Addr::new(127, 0, 0, 53))
        );

        let scutil = "DNS configuration\nresolver #1\n  nameserver[0] : fe80::1\n  nameserver[1] : 192.168.1.1\n";
        assert_eq!(
            parse_scutil_dns(scutil),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
    }

    #[test]
    fn net_policy_blocks_lan_metadata_and_allows_dns_snooped_domain() {
        let policy = NetPolicy::from_allowlist(&[
            "*.github.com".to_owned(),
            "1.1.1.1".to_owned(),
            "203.0.113.0/24".to_owned(),
        ])
        .unwrap();
        assert!(policy.block_private_lan);

        let mut nat = NetNat::with_policy(&[], policy).unwrap();
        // UDP:53 is allowed for filtered queries; TCP:53 is blocked unless DNS_IP is explicit.
        assert!(nat.is_egress_allowed_proto(DNS_IP, 53, false));
        assert!(!nat.is_egress_allowed_proto(DNS_IP, 53, true));
        // Explicit IP and CIDR allowed.
        assert!(nat.is_egress_allowed(Ipv4Addr::new(1, 1, 1, 1), 443));
        assert!(nat.is_egress_allowed(Ipv4Addr::new(203, 0, 113, 42), 80));
        // Private LAN, benchmarking, reserved, and cloud metadata blocked.
        assert!(!nat.is_egress_allowed(Ipv4Addr::new(169, 254, 169, 254), 80));
        assert!(!nat.is_egress_allowed(Ipv4Addr::new(192, 168, 1, 10), 80));
        assert!(!nat.is_egress_allowed(Ipv4Addr::new(198, 18, 0, 1), 80));
        assert!(!nat.is_egress_allowed(Ipv4Addr::new(240, 0, 0, 1), 80));
        assert!(!nat.is_egress_allowed(Ipv4Addr::new(127, 0, 0, 1), 8080));
        assert!(!nat.is_egress_allowed(GATEWAY_IP, 8080));
        // Unlisted public IP blocked until DNS resolves an allowed domain to it.
        let gh_ip = Ipv4Addr::new(140, 82, 114, 4);
        let spoof_ip = Ipv4Addr::new(198, 51, 100, 9);
        assert!(!nat.is_egress_allowed(gh_ip, 443));

        // 0.0.0.0/0 must not bypass private/metadata protection.
        let broad = NetPolicy::from_allowlist(&["0.0.0.0/0".to_owned()]).unwrap();
        let nat_broad = NetNat::with_policy(&[], broad).unwrap();
        assert!(!nat_broad.is_egress_allowed(Ipv4Addr::new(169, 254, 169, 254), 80));
        assert!(nat_broad.is_egress_allowed(Ipv4Addr::new(8, 8, 8, 8), 53));

        // Synthesize DNS A response for api.github.com -> 140.82.114.4 + rebinding attempt 169.254.169.254
        // + piggybacked unrelated owner evil.example -> 198.51.100.9 (must be ignored).
        let mut dns = vec![
            0x12, 0x34, 0x81, 0x80, // id, QR=1, NOERROR
            0x00, 0x01, 0x00, 0x03, // qdcount=1, ancount=3
            0x00, 0x00, 0x00, 0x00,
        ];
        // question: api.github.com
        dns.extend_from_slice(&[
            3, b'a', b'p', b'i', 6, b'g', b'i', b't', b'h', b'u', b'b', 3, b'c', b'o', b'm', 0,
        ]);
        dns.extend_from_slice(&[0, 1, 0, 1]); // A IN
        // answer 1: pointer 0xc00c -> 140.82.114.4
        dns.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 140, 82, 114, 4]);
        // answer 2: pointer 0xc00c -> 169.254.169.254 (must be ignored by private/metadata filter)
        dns.extend_from_slice(&[
            0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 169, 254, 169, 254,
        ]);
        // answer 3: unrelated owner evil.example -> 198.51.100.9
        dns.extend_from_slice(&[
            4, b'e', b'v', b'i', b'l', 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0, 0, 1, 0, 1,
            0, 0, 0, 60, 0, 4, 198, 51, 100, 9,
        ]);

        // Without a matching pending query, response must be ignored.
        let mut pending = VecDeque::new();
        nat.snoop_dns_response(&dns, &mut pending);
        assert!(!nat.is_egress_allowed(gh_ip, 443));

        pending.push_back(PendingDnsQuery {
            txid: 0x1234,
            qname: "api.github.com".to_owned(),
            expires_at: Instant::now() + PENDING_DNS_TTL,
        });
        nat.snoop_dns_response(&dns, &mut pending);
        assert!(nat.is_egress_allowed(gh_ip, 443));
        assert!(!nat.is_egress_allowed(spoof_ip, 443));
        assert!(!nat.is_egress_allowed(Ipv4Addr::new(169, 254, 169, 254), 80));
        assert!(pending.is_empty());
    }
}

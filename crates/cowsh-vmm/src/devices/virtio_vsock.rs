use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::devices::MmioDevice;
use crate::devices::virtio_queue::{Virtqueue, VirtqueueState};
use crate::layout::{VIRTIO_VSOCK_GUEST_CID, VIRTIO_VSOCK_HOST_CID};
use crate::memory::GuestMemory;
use crate::protocol::{
    VS_FRAME_EXIT, VS_FRAME_GUI_C2H, VS_FRAME_MAX_PAYLOAD, VS_FRAME_STDERR, VS_FRAME_STDOUT,
    VsockStreamDecoder,
};

const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_MMIO_VERSION: u32 = 2;
const VIRTIO_ID_VSOCK: u32 = 19;
const COWSH_VENDOR_ID: u32 = 0x4357_5348; // "CWSH"

const VIRTIO_F_VERSION_1: u64 = 1u64 << 32;
const VIRTIO_MMIO_INT_VRING: u32 = 1;

const VIRTIO_VSOCK_TYPE_STREAM: u16 = 1;
const VIRTIO_VSOCK_OP_REQUEST: u16 = 1;
const VIRTIO_VSOCK_OP_RESPONSE: u16 = 2;
const VIRTIO_VSOCK_OP_RST: u16 = 3;
const VIRTIO_VSOCK_OP_SHUTDOWN: u16 = 4;
const VIRTIO_VSOCK_OP_RW: u16 = 5;
const VIRTIO_VSOCK_OP_CREDIT_UPDATE: u16 = 6;
const VIRTIO_VSOCK_OP_CREDIT_REQUEST: u16 = 7;

const VIRTIO_VSOCK_HDR_LEN: usize = 44;
const HOST_BUF_ALLOC: u32 = 1024 * 1024;
const CREDIT_UPDATE_THRESHOLD: u32 = 128 * 1024;
const MAX_RX_CHUNK: usize = 32 * 1024;
const MAX_VSOCK_TX_BYTES: usize = VIRTIO_VSOCK_HDR_LEN + 256 * 1024;
const MAX_PENDING_CTRL: usize = 256;
const MAX_OUTBOUND_STREAM_BYTES: usize = 16 * 1024 * 1024;
const GUI_C2H_WINDOW: Duration = Duration::from_secs(1);
const MAX_GUI_C2H_FRAMES_PER_WINDOW: usize = 4096;
const MAX_GUI_C2H_BYTES_PER_WINDOW: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Idle,
    Connecting,
    Connected,
    Closed,
}

#[derive(Debug, Clone, Copy)]
struct VsockHdr {
    src_cid: u64,
    dst_cid: u64,
    src_port: u32,
    dst_port: u32,
    len: u32,
    type_: u16,
    op: u16,
    flags: u32,
    buf_alloc: u32,
    fwd_cnt: u32,
}

impl VsockHdr {
    fn encode(self) -> [u8; VIRTIO_VSOCK_HDR_LEN] {
        let mut out = [0u8; VIRTIO_VSOCK_HDR_LEN];
        out[0..8].copy_from_slice(&self.src_cid.to_le_bytes());
        out[8..16].copy_from_slice(&self.dst_cid.to_le_bytes());
        out[16..20].copy_from_slice(&self.src_port.to_le_bytes());
        out[20..24].copy_from_slice(&self.dst_port.to_le_bytes());
        out[24..28].copy_from_slice(&self.len.to_le_bytes());
        out[28..30].copy_from_slice(&self.type_.to_le_bytes());
        out[30..32].copy_from_slice(&self.op.to_le_bytes());
        out[32..36].copy_from_slice(&self.flags.to_le_bytes());
        out[36..40].copy_from_slice(&self.buf_alloc.to_le_bytes());
        out[40..44].copy_from_slice(&self.fwd_cnt.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < VIRTIO_VSOCK_HDR_LEN {
            return None;
        }
        Some(Self {
            src_cid: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            dst_cid: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            src_port: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            dst_port: u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
            len: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            type_: u16::from_le_bytes(bytes[28..30].try_into().unwrap()),
            op: u16::from_le_bytes(bytes[30..32].try_into().unwrap()),
            flags: u32::from_le_bytes(bytes[32..36].try_into().unwrap()),
            buf_alloc: u32::from_le_bytes(bytes[36..40].try_into().unwrap()),
            fwd_cnt: u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtioVsockSnapshot {
    pub device_features_sel: u32,
    pub driver_features: u64,
    pub driver_features_sel: u32,
    pub queue_sel: u32,
    pub interrupt_status: u32,
    pub status: u32,
    pub queues: [VirtqueueState; 3],
}

pub struct VirtioVsock {
    guest_cid: u64,
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    interrupt_status: u32,
    status: u32,
    queues: [Virtqueue; 3], // 0=RX, 1=TX, 2=Event

    // Active host-guest session state (ephemeral, reset on each run).
    conn_state: ConnState,
    host_port: u32,
    guest_port: u32,
    pending_ctrl: VecDeque<VsockHdr>,
    outbound_stream: VecDeque<u8>,
    inbound_decoder: VsockStreamDecoder,
    host_fwd_cnt: u32,
    last_advertised_fwd_cnt: u32,
    host_tx_cnt: u32,
    guest_buf_alloc: u32,
    guest_fwd_cnt: u32,
    stdout: Box<dyn Write + Send>,
    stderr: Box<dyn Write + Send>,
    gui_c2h_tx: Option<mpsc::Sender<Vec<u8>>>,
    gui_c2h_sync_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    gui_c2h_window_start: Instant,
    gui_c2h_window_frames: usize,
    gui_c2h_window_bytes: usize,
    exit_code: Option<i32>,
    work_pending: bool,
    scratch_tx: Vec<u8>,
}

impl VirtioVsock {
    pub fn new(stdout: Box<dyn Write + Send>, stderr: Box<dyn Write + Send>) -> Self {
        Self {
            guest_cid: VIRTIO_VSOCK_GUEST_CID,
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            interrupt_status: 0,
            status: 0,
            queues: [Virtqueue::new(128), Virtqueue::new(128), Virtqueue::new(32)],
            conn_state: ConnState::Idle,
            host_port: 50_000,
            guest_port: 1024,
            pending_ctrl: VecDeque::new(),
            outbound_stream: VecDeque::new(),
            inbound_decoder: VsockStreamDecoder::new(),
            host_fwd_cnt: 0,
            last_advertised_fwd_cnt: 0,
            host_tx_cnt: 0,
            guest_buf_alloc: 0,
            guest_fwd_cnt: 0,
            stdout,
            stderr,
            gui_c2h_tx: None,
            gui_c2h_sync_tx: None,
            gui_c2h_window_start: Instant::now(),
            gui_c2h_window_frames: 0,
            gui_c2h_window_bytes: 0,
            exit_code: None,
            work_pending: false,
            scratch_tx: Vec::new(),
        }
    }

    pub fn set_sinks(&mut self, stdout: Box<dyn Write + Send>, stderr: Box<dyn Write + Send>) {
        self.stdout = stdout;
        self.stderr = stderr;
    }

    pub fn set_gui_sink(&mut self, gui_c2h_tx: Option<mpsc::Sender<Vec<u8>>>) {
        self.gui_c2h_tx = gui_c2h_tx;
        if self.gui_c2h_tx.is_some() {
            self.gui_c2h_sync_tx = None;
        }
    }

    /// Installs a bounded GUI client-to-host channel whose overflow drops frames via `try_send`.
    pub fn set_gui_sync_sink(&mut self, gui_c2h_tx: Option<mpsc::SyncSender<Vec<u8>>>) {
        self.gui_c2h_sync_tx = gui_c2h_tx;
        if self.gui_c2h_sync_tx.is_some() {
            self.gui_c2h_tx = None;
        }
    }

    pub fn set_stdout(&mut self, stdout: Box<dyn Write + Send>) {
        self.stdout = stdout;
    }

    pub fn outbound_len(&self) -> usize {
        self.outbound_stream.len()
    }

    pub fn flush_outputs(&mut self) {
        let _ = self.stdout.flush();
        let _ = self.stderr.flush();
    }

    pub fn reset_device(&mut self) {
        self.device_features_sel = 0;
        self.driver_features = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.interrupt_status = 0;
        self.status = 0;
        for q in &mut self.queues {
            q.reset();
        }
        self.reset_session();
    }

    pub fn reset_session(&mut self) {
        self.conn_state = ConnState::Idle;
        self.pending_ctrl.clear();
        self.outbound_stream.clear();
        self.inbound_decoder = VsockStreamDecoder::new();
        self.host_fwd_cnt = 0;
        self.last_advertised_fwd_cnt = 0;
        self.host_tx_cnt = 0;
        self.guest_buf_alloc = 0;
        self.guest_fwd_cnt = 0;
        self.gui_c2h_window_start = Instant::now();
        self.gui_c2h_window_frames = 0;
        self.gui_c2h_window_bytes = 0;
        self.exit_code = None;
        self.work_pending = false;
    }

    fn push_ctrl(&mut self, pkt: VsockHdr) -> io::Result<()> {
        if pkt.op == VIRTIO_VSOCK_OP_CREDIT_UPDATE {
            self.last_advertised_fwd_cnt = pkt.fwd_cnt;
            if let Some(existing) = self
                .pending_ctrl
                .iter_mut()
                .find(|p| p.op == VIRTIO_VSOCK_OP_CREDIT_UPDATE && p.dst_port == pkt.dst_port)
            {
                existing.fwd_cnt = pkt.fwd_cnt;
                existing.buf_alloc = pkt.buf_alloc;
                return Ok(());
            }
        }
        if self.pending_ctrl.len() >= MAX_PENDING_CTRL {
            if pkt.op == VIRTIO_VSOCK_OP_RST {
                return Ok(());
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "vsock pending control queue exceeded limit",
            ));
        }
        self.pending_ctrl.push_back(pkt);
        Ok(())
    }

    pub fn start_session(&mut self, host_port: u32, guest_port: u32) {
        self.reset_session();
        self.host_port = host_port;
        self.guest_port = guest_port;
        self.conn_state = ConnState::Connecting;
        let _ = self.push_ctrl(self.ctrl_hdr(VIRTIO_VSOCK_OP_REQUEST, 0));
        self.work_pending = true;
    }

    pub fn send_frame(&mut self, kind: u8, payload: &[u8]) {
        if payload.len() > VS_FRAME_MAX_PAYLOAD {
            return;
        }
        let Ok(payload_len) = u32::try_from(payload.len()) else {
            return;
        };
        let Some(frame_len) = 5usize.checked_add(payload.len()) else {
            return;
        };
        if self
            .outbound_stream
            .len()
            .checked_add(frame_len)
            .is_some_and(|total| total <= MAX_OUTBOUND_STREAM_BYTES)
        {
            let mut hdr = [0u8; 5];
            hdr[0] = kind;
            hdr[1..5].copy_from_slice(&payload_len.to_le_bytes());
            self.outbound_stream.reserve(frame_len);
            self.outbound_stream.extend(hdr);
            self.outbound_stream.extend(payload.iter().copied());
            self.work_pending = true;
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    pub fn clear_exit_code(&mut self) {
        self.exit_code = None;
    }

    pub fn is_ready(&self) -> bool {
        self.status & 0x04 != 0
    }

    pub fn irq_pending(&self) -> bool {
        self.interrupt_status != 0
    }

    pub fn has_pending_work(&self) -> bool {
        if self.work_pending {
            return true;
        }
        if !self.queues[0].ready {
            return false;
        }
        if !self.pending_ctrl.is_empty() {
            return true;
        }
        if self.conn_state == ConnState::Connected && !self.outbound_stream.is_empty() {
            let inflight = self.host_tx_cnt.wrapping_sub(self.guest_fwd_cnt);
            return self.guest_buf_alloc.saturating_sub(inflight) > 0;
        }
        false
    }

    pub fn snapshot(&self) -> VirtioVsockSnapshot {
        VirtioVsockSnapshot {
            device_features_sel: self.device_features_sel,
            driver_features: self.driver_features,
            driver_features_sel: self.driver_features_sel,
            queue_sel: self.queue_sel,
            interrupt_status: self.interrupt_status,
            status: self.status,
            queues: [
                self.queues[0].snapshot(),
                self.queues[1].snapshot(),
                self.queues[2].snapshot(),
            ],
        }
    }

    pub fn restore(&mut self, snap: &VirtioVsockSnapshot) {
        self.reset_session();
        self.device_features_sel = snap.device_features_sel;
        self.driver_features = snap.driver_features;
        self.driver_features_sel = snap.driver_features_sel;
        self.queue_sel = snap.queue_sel;
        self.interrupt_status = 0;
        self.status = snap.status;
        for (q, &state) in self.queues.iter_mut().zip(&snap.queues) {
            q.restore(state);
        }
    }

    fn ctrl_hdr(&self, op: u16, flags: u32) -> VsockHdr {
        VsockHdr {
            src_cid: VIRTIO_VSOCK_HOST_CID,
            dst_cid: self.guest_cid,
            src_port: self.host_port,
            dst_port: self.guest_port,
            len: 0,
            type_: VIRTIO_VSOCK_TYPE_STREAM,
            op,
            flags,
            buf_alloc: HOST_BUF_ALLOC,
            fwd_cnt: self.host_fwd_cnt,
        }
    }

    fn update_guest_credit(&mut self, buf_alloc: u32, fwd_cnt: u32) {
        self.guest_buf_alloc = buf_alloc;
        let delta = fwd_cnt.wrapping_sub(self.guest_fwd_cnt);
        let max_delta = self.host_tx_cnt.wrapping_sub(self.guest_fwd_cnt);
        if delta <= max_delta {
            self.guest_fwd_cnt = fwd_cnt;
        }
    }

    pub fn process(&mut self, mem: &GuestMemory) -> io::Result<()> {
        self.work_pending = false;
        let mut need_irq = false;

        // 1. Drain guest TX queue (queue 1).
        let prev_stdout_bytes = self.host_fwd_cnt;
        if self.queues[1].ready {
            let tx_budget = usize::from(self.queues[1].num.max(1));
            let mut tx_done = 0usize;
            while tx_done < tx_budget
                && let Some(chain) = self.queues[1].pop_avail(mem)?
            {
                let mut scratch = std::mem::take(&mut self.scratch_tx);
                scratch.clear();
                let read_res = chain.read_all_bounded(mem, &mut scratch, MAX_VSOCK_TX_BYTES);
                if let Err(err) = read_res {
                    self.scratch_tx = scratch;
                    self.flush_outputs();
                    return Err(err);
                }
                if self.queues[1].push_used(mem, chain.head_index, 0)? {
                    need_irq = true;
                }
                let Some(hdr) = VsockHdr::decode(&scratch) else {
                    self.scratch_tx = scratch;
                    tx_done += 1;
                    continue;
                };
                let payload_len = hdr.len as usize;
                let Some(payload_end) = VIRTIO_VSOCK_HDR_LEN.checked_add(payload_len) else {
                    self.scratch_tx = scratch;
                    tx_done += 1;
                    continue;
                };
                if payload_end > scratch.len() {
                    self.scratch_tx = scratch;
                    tx_done += 1;
                    continue;
                }
                let handle_res =
                    self.handle_guest_packet(hdr, &scratch[VIRTIO_VSOCK_HDR_LEN..payload_end]);
                self.scratch_tx = scratch;
                if let Err(err) = handle_res {
                    self.flush_outputs();
                    return Err(err);
                }
                tx_done += 1;
            }
            if tx_done == tx_budget {
                self.work_pending = true;
            }
        }
        if self.host_fwd_cnt != prev_stdout_bytes {
            self.flush_outputs();
        }

        // 2. Deliver pending control packets to guest RX queue (queue 0).
        if self.queues[0].ready {
            let rx_budget = usize::from(self.queues[0].num.max(1));
            let mut rx_done = 0usize;
            while rx_done < rx_budget
                && let Some(mut pkt) = self.pending_ctrl.front().copied()
            {
                let Some(chain) = self.queues[0].pop_avail(mem)? else {
                    break;
                };
                if chain.checked_total_writable()? < VIRTIO_VSOCK_HDR_LEN {
                    if self.queues[0].push_used(mem, chain.head_index, 0)? {
                        need_irq = true;
                    }
                    break;
                }
                if pkt.op == VIRTIO_VSOCK_OP_CREDIT_UPDATE {
                    pkt.fwd_cnt = self.host_fwd_cnt;
                }
                let raw = pkt.encode();
                let written = chain.write_slices(mem, &[&raw])?;
                self.pending_ctrl.pop_front();
                self.last_advertised_fwd_cnt = pkt.fwd_cnt;
                if self.queues[0].push_used(mem, chain.head_index, written as u32)? {
                    need_irq = true;
                }
                rx_done += 1;
            }

            // 3. Stream queued outbound data (Wake, stdin, signals, resize) into RX queue 0.
            while rx_done < rx_budget
                && self.conn_state == ConnState::Connected
                && !self.outbound_stream.is_empty()
            {
                let inflight = self.host_tx_cnt.wrapping_sub(self.guest_fwd_cnt);
                let avail_credit = self.guest_buf_alloc.saturating_sub(inflight) as usize;
                if avail_credit == 0 {
                    break;
                }
                let Some(chain) = self.queues[0].pop_avail(mem)? else {
                    break;
                };
                let cap = chain.checked_total_writable()?;
                if cap <= VIRTIO_VSOCK_HDR_LEN {
                    if self.queues[0].push_used(mem, chain.head_index, 0)? {
                        need_irq = true;
                    }
                    break;
                }
                let max_chunk = (cap - VIRTIO_VSOCK_HDR_LEN)
                    .min(avail_credit)
                    .min(MAX_RX_CHUNK)
                    .min(self.outbound_stream.len());
                if max_chunk == 0 {
                    if self.queues[0].push_used(mem, chain.head_index, 0)? {
                        need_irq = true;
                    }
                    break;
                }
                let (s1, s2) = self.outbound_stream.as_slices();
                let take1 = s1.len().min(max_chunk);
                let take2 = (max_chunk - take1).min(s2.len());
                let actual = take1 + take2;
                let hdr = VsockHdr {
                    src_cid: VIRTIO_VSOCK_HOST_CID,
                    dst_cid: self.guest_cid,
                    src_port: self.host_port,
                    dst_port: self.guest_port,
                    len: actual as u32,
                    type_: VIRTIO_VSOCK_TYPE_STREAM,
                    op: VIRTIO_VSOCK_OP_RW,
                    flags: 0,
                    buf_alloc: HOST_BUF_ALLOC,
                    fwd_cnt: self.host_fwd_cnt,
                };
                let raw_hdr = hdr.encode();
                let written = if take2 == 0 {
                    chain.write_slices(mem, &[&raw_hdr, &s1[..take1]])?
                } else {
                    chain.write_slices(mem, &[&raw_hdr, &s1[..take1], &s2[..take2]])?
                };
                self.outbound_stream.drain(..actual);
                self.host_tx_cnt = self.host_tx_cnt.wrapping_add(actual as u32);
                self.last_advertised_fwd_cnt = self.host_fwd_cnt;
                if self.queues[0].push_used(mem, chain.head_index, written as u32)? {
                    need_irq = true;
                }
                rx_done += 1;
            }
            if rx_done == rx_budget
                && (!self.pending_ctrl.is_empty()
                    || (self.conn_state == ConnState::Connected
                        && !self.outbound_stream.is_empty()))
            {
                self.work_pending = true;
            }
        }

        if need_irq {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }

    fn handle_guest_packet(&mut self, hdr: VsockHdr, payload: &[u8]) -> io::Result<()> {
        if hdr.dst_cid != VIRTIO_VSOCK_HOST_CID || hdr.src_cid != self.guest_cid {
            return Ok(());
        }
        if hdr.src_port != self.guest_port
            || hdr.dst_port != self.host_port
            || hdr.type_ != VIRTIO_VSOCK_TYPE_STREAM
        {
            if hdr.op == VIRTIO_VSOCK_OP_REQUEST && hdr.type_ == VIRTIO_VSOCK_TYPE_STREAM {
                let rst = VsockHdr {
                    src_cid: VIRTIO_VSOCK_HOST_CID,
                    dst_cid: hdr.src_cid,
                    src_port: hdr.dst_port,
                    dst_port: hdr.src_port,
                    len: 0,
                    type_: hdr.type_,
                    op: VIRTIO_VSOCK_OP_RST,
                    flags: 0,
                    buf_alloc: 0,
                    fwd_cnt: 0,
                };
                self.push_ctrl(rst)?;
            }
            return Ok(());
        }

        match hdr.op {
            VIRTIO_VSOCK_OP_RESPONSE => {
                if self.conn_state == ConnState::Connecting {
                    self.guest_buf_alloc = hdr.buf_alloc;
                    self.guest_fwd_cnt = 0;
                    self.conn_state = ConnState::Connected;
                }
            }
            VIRTIO_VSOCK_OP_RW => {
                if self.conn_state == ConnState::Connected {
                    self.update_guest_credit(hdr.buf_alloc, hdr.fwd_cnt);
                }
                if self.conn_state == ConnState::Connected && !payload.is_empty() {
                    self.host_fwd_cnt = self.host_fwd_cnt.wrapping_add(payload.len() as u32);
                    let stdout = &mut self.stdout;
                    let stderr = &mut self.stderr;
                    let gui_c2h_tx = &self.gui_c2h_tx;
                    let gui_c2h_sync_tx = &self.gui_c2h_sync_tx;
                    let win_start = &mut self.gui_c2h_window_start;
                    let win_frames = &mut self.gui_c2h_window_frames;
                    let win_bytes = &mut self.gui_c2h_window_bytes;
                    let exit_code = &mut self.exit_code;
                    self.inbound_decoder
                        .feed(payload, |kind, frame| match kind {
                            VS_FRAME_STDOUT => stdout.write_all(&frame),
                            VS_FRAME_STDERR => stderr.write_all(&frame),
                            VS_FRAME_GUI_C2H => {
                                if let Some(tx) = gui_c2h_sync_tx {
                                    let _ = tx.try_send(frame);
                                } else if let Some(tx) = gui_c2h_tx {
                                    if win_start.elapsed() >= GUI_C2H_WINDOW {
                                        *win_start = Instant::now();
                                        *win_frames = 0;
                                        *win_bytes = 0;
                                    }
                                    if *win_frames < MAX_GUI_C2H_FRAMES_PER_WINDOW
                                        && win_bytes
                                            .checked_add(frame.len())
                                            .is_some_and(|n| n <= MAX_GUI_C2H_BYTES_PER_WINDOW)
                                    {
                                        *win_frames += 1;
                                        *win_bytes += frame.len();
                                        let _ = tx.send(frame);
                                    }
                                }
                                Ok(())
                            }
                            VS_FRAME_EXIT => {
                                if frame.len() != 4 {
                                    return Err(io::Error::new(
                                        io::ErrorKind::InvalidData,
                                        "invalid vsock exit frame length",
                                    ));
                                }
                                if exit_code.is_none() {
                                    let code = i32::from_le_bytes(frame[0..4].try_into().unwrap());
                                    *exit_code = Some(code);
                                }
                                let _ = stdout.flush();
                                let _ = stderr.flush();
                                Ok(())
                            }
                            _ => Ok(()),
                        })?;
                    if self.host_fwd_cnt.wrapping_sub(self.last_advertised_fwd_cnt)
                        >= CREDIT_UPDATE_THRESHOLD
                    {
                        self.push_ctrl(self.ctrl_hdr(VIRTIO_VSOCK_OP_CREDIT_UPDATE, 0))?;
                    }
                }
            }
            VIRTIO_VSOCK_OP_CREDIT_UPDATE => {
                if self.conn_state == ConnState::Connected {
                    self.update_guest_credit(hdr.buf_alloc, hdr.fwd_cnt);
                }
            }
            VIRTIO_VSOCK_OP_CREDIT_REQUEST => {
                if self.conn_state == ConnState::Connected {
                    self.update_guest_credit(hdr.buf_alloc, hdr.fwd_cnt);
                    self.push_ctrl(self.ctrl_hdr(VIRTIO_VSOCK_OP_CREDIT_UPDATE, 0))?;
                }
            }
            VIRTIO_VSOCK_OP_SHUTDOWN => {
                if self.conn_state == ConnState::Connected {
                    self.push_ctrl(self.ctrl_hdr(VIRTIO_VSOCK_OP_RST, 0))?;
                    self.conn_state = ConnState::Closed;
                }
            }
            VIRTIO_VSOCK_OP_RST => {
                self.conn_state = ConnState::Closed;
            }
            _ => {}
        }
        Ok(())
    }

    fn current_queue(&self) -> Option<&Virtqueue> {
        self.queues.get(self.queue_sel as usize)
    }

    fn current_queue_mut(&mut self) -> Option<&mut Virtqueue> {
        self.queues.get_mut(self.queue_sel as usize)
    }

    fn read_config(&self, off: u64, size: usize) -> u64 {
        let cfg = self.guest_cid.to_le_bytes();
        let Ok(start) = usize::try_from(off) else {
            return 0;
        };
        let mut out = 0u64;
        for i in 0..size.min(8) {
            if let Some(&b) = start.checked_add(i).and_then(|idx| cfg.get(idx)) {
                out |= u64::from(b) << (i * 8);
            }
        }
        out
    }
}

impl MmioDevice for VirtioVsock {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        if offset >= 0x100 {
            return self.read_config(offset - 0x100, size);
        }
        let val = match offset {
            0x000 => VIRTIO_MMIO_MAGIC,
            0x004 => VIRTIO_MMIO_VERSION,
            0x008 => VIRTIO_ID_VSOCK,
            0x00c => COWSH_VENDOR_ID,
            0x010 => {
                if self.device_features_sel == 0 {
                    VIRTIO_F_VERSION_1 as u32
                } else if self.device_features_sel == 1 {
                    (VIRTIO_F_VERSION_1 >> 32) as u32
                } else {
                    0
                }
            }
            0x034 => self.current_queue().map_or(0, |q| u32::from(q.num_max)),
            0x044 => self.current_queue().map_or(0, |q| u32::from(q.ready)),
            0x060 => self.interrupt_status,
            0x070 => self.status,
            0x0fc => 0,
            _ => 0,
        };
        u64::from(val)
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        let val = value as u32;
        match offset {
            0x014 => self.device_features_sel = val,
            0x020 => {
                if self.driver_features_sel == 0 {
                    self.driver_features = (self.driver_features & !0xffff_ffff) | u64::from(val);
                } else if self.driver_features_sel == 1 {
                    self.driver_features =
                        (self.driver_features & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x024 => self.driver_features_sel = val,
            0x030 => self.queue_sel = val,
            0x038 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    let v = (val as u16).min(q.num_max);
                    if v > 0 && v.is_power_of_two() {
                        q.num = v;
                    }
                }
            }
            0x044 => {
                if let Some(q) = self.current_queue_mut() {
                    q.ready = val != 0;
                }
            }
            0x050 => {
                if (val as usize) < self.queues.len() {
                    self.work_pending = true;
                }
            }
            0x064 => {
                self.interrupt_status &= !val;
            }
            0x070 => {
                if val == 0 {
                    self.reset_device();
                } else {
                    self.status = val;
                }
            }
            0x080 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x084 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x090 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x094 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x0a0 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x0a4 => {
                if let Some(q) = self.current_queue_mut()
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::RAM_BASE;
    use crate::protocol::encode_vsock_frame;
    use crate::protocol::{
        VS_FRAME_HDR_SIZE, VS_FRAME_MAX_PAYLOAD, VS_FRAME_WAKE, WakeMode, WakePacket,
    };
    use std::sync::{Arc, Mutex};

    struct SharedBuf(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn setup_ring(mem: &mut GuestMemory, dev: &mut VirtioVsock, q_idx: u32, base: u64, num: u16) {
        dev.write(0x030, 4, q_idx as u64);
        dev.write(0x038, 4, num as u64);
        dev.write(0x080, 4, base);
        dev.write(0x084, 4, base >> 32);
        let drv = base + 0x1000;
        let device = base + 0x2000;
        dev.write(0x090, 4, drv);
        dev.write(0x094, 4, drv >> 32);
        dev.write(0x0a0, 4, device);
        dev.write(0x0a4, 4, device >> 32);
        dev.write(0x044, 4, 1);
        let _ = mem;
    }

    fn post_rx_desc(mem: &mut GuestMemory, base: u64, slot: u16, buf_addr: u64, buf_len: u32) {
        let mut desc = [0u8; 16];
        desc[0..8].copy_from_slice(&buf_addr.to_le_bytes());
        desc[8..12].copy_from_slice(&buf_len.to_le_bytes());
        desc[12..14]
            .copy_from_slice(&crate::devices::virtio_queue::VRING_DESC_F_WRITE.to_le_bytes());
        mem.write_at_ipa(base + u64::from(slot) * 16, &desc)
            .unwrap();
        let drv = base + 0x1000;
        mem.write_at_ipa(drv + 4 + u64::from(slot) * 2, &slot.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(drv + 2, &(slot + 1).to_le_bytes())
            .unwrap();
    }

    fn post_tx_pkt(mem: &mut GuestMemory, base: u64, slot: u16, buf_addr: u64, bytes: &[u8]) {
        mem.write_at_ipa(buf_addr, bytes).unwrap();
        let mut desc = [0u8; 16];
        desc[0..8].copy_from_slice(&buf_addr.to_le_bytes());
        desc[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        mem.write_at_ipa(base + u64::from(slot) * 16, &desc)
            .unwrap();
        let drv = base + 0x1000;
        mem.write_at_ipa(drv + 4 + u64::from(slot) * 2, &slot.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(drv + 2, &(slot + 1).to_le_bytes())
            .unwrap();
    }

    #[test]
    fn virtio_vsock_connects_exchanges_wake_stdout_stderr_and_exit() {
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 2 * 1024 * 1024).unwrap();
        let out_buf = Arc::new(Mutex::new(Vec::new()));
        let err_buf = Arc::new(Mutex::new(Vec::new()));
        let mut vsock = VirtioVsock::new(
            Box::new(SharedBuf(Arc::clone(&out_buf))),
            Box::new(SharedBuf(Arc::clone(&err_buf))),
        );

        assert_eq!(vsock.read(0x000, 4), u64::from(VIRTIO_MMIO_MAGIC));
        assert_eq!(vsock.read(0x008, 4), u64::from(VIRTIO_ID_VSOCK));
        assert_eq!(vsock.read(0x100, 8), VIRTIO_VSOCK_GUEST_CID);

        let rx_ring = RAM_BASE + 0x1_0000;
        let tx_ring = RAM_BASE + 0x2_0000;
        setup_ring(&mut mem, &mut vsock, 0, rx_ring, 8);
        setup_ring(&mut mem, &mut vsock, 1, tx_ring, 8);
        post_rx_desc(&mut mem, rx_ring, 0, RAM_BASE + 0x3_0000, 4096);
        post_rx_desc(&mut mem, rx_ring, 1, RAM_BASE + 0x3_2000, 4096);

        let wake = WakePacket {
            entropy: [1u8; 64],
            unix_sec: 123,
            unix_nsec: 456,
            mode: WakeMode::Exec,
            net: false,
            gui: false,
            rows: 24,
            cols: 80,
            command: "echo hi; echo err >&2".into(),
            env: Vec::new(),
        };
        vsock.start_session(50_000, 1024);
        vsock.send_frame(VS_FRAME_WAKE, &wake.encode());
        vsock.process(&mem).unwrap();
        assert!(vsock.irq_pending());

        // Guest reads OP_REQUEST from RX descriptor 0.
        let mut req_raw = [0u8; VIRTIO_VSOCK_HDR_LEN];
        mem.read_at_ipa(RAM_BASE + 0x3_0000, &mut req_raw).unwrap();
        let req = VsockHdr::decode(&req_raw).unwrap();
        assert_eq!(req.op, VIRTIO_VSOCK_OP_REQUEST);

        // Guest sends OP_RESPONSE on TX queue 1.
        let resp = VsockHdr {
            src_cid: VIRTIO_VSOCK_GUEST_CID,
            dst_cid: VIRTIO_VSOCK_HOST_CID,
            src_port: 1024,
            dst_port: 50_000,
            len: 0,
            type_: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RESPONSE,
            flags: 0,
            buf_alloc: 65536,
            fwd_cnt: 0,
        };
        post_tx_pkt(&mut mem, tx_ring, 0, RAM_BASE + 0x4_0000, &resp.encode());
        vsock.write(0x050, 4, 1);
        vsock.process(&mem).unwrap();

        // Host automatically queued VS_FRAME_WAKE in RX descriptor 1.
        let mut rx_wake_hdr = [0u8; VIRTIO_VSOCK_HDR_LEN];
        mem.read_at_ipa(RAM_BASE + 0x3_2000, &mut rx_wake_hdr)
            .unwrap();
        let rx_hdr = VsockHdr::decode(&rx_wake_hdr).unwrap();
        assert_eq!(rx_hdr.op, VIRTIO_VSOCK_OP_RW);
        let mut wake_frame = vec![0u8; rx_hdr.len as usize];
        mem.read_at_ipa(
            RAM_BASE + 0x3_2000 + VIRTIO_VSOCK_HDR_LEN as u64,
            &mut wake_frame,
        )
        .unwrap();
        let mut dec = VsockStreamDecoder::new();
        dec.push(&wake_frame);
        assert_eq!(
            dec.next_frame().unwrap(),
            Some((VS_FRAME_WAKE, wake.encode()))
        );

        // Guest streams stdout, stderr, and exit packet back over TX queue 1.
        let mut guest_stream = encode_vsock_frame(VS_FRAME_STDOUT, b"hi\n");
        guest_stream.extend_from_slice(&encode_vsock_frame(VS_FRAME_STDERR, b"err\n"));
        guest_stream.extend_from_slice(&encode_vsock_frame(VS_FRAME_EXIT, &3i32.to_le_bytes()));
        let rw = VsockHdr {
            src_cid: VIRTIO_VSOCK_GUEST_CID,
            dst_cid: VIRTIO_VSOCK_HOST_CID,
            src_port: 1024,
            dst_port: 50_000,
            len: guest_stream.len() as u32,
            type_: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RW,
            flags: 0,
            buf_alloc: 65536,
            fwd_cnt: wake_frame.len() as u32,
        };
        let mut tx_pkt = rw.encode().to_vec();
        tx_pkt.extend_from_slice(&guest_stream);
        post_tx_pkt(&mut mem, tx_ring, 1, RAM_BASE + 0x4_1000, &tx_pkt);
        vsock.write(0x050, 4, 1);
        vsock.process(&mem).unwrap();

        assert_eq!(&*out_buf.lock().unwrap(), b"hi\n");
        assert_eq!(&*err_buf.lock().unwrap(), b"err\n");
        assert_eq!(vsock.exit_code(), Some(3));
    }

    #[test]
    fn vsock_coalesces_credit_updates_and_caps_tx_and_ctrl_queues() {
        let out_buf = Arc::new(Mutex::new(Vec::new()));
        let err_buf = Arc::new(Mutex::new(Vec::new()));
        let mut vsock = VirtioVsock::new(
            Box::new(SharedBuf(Arc::clone(&out_buf))),
            Box::new(SharedBuf(Arc::clone(&err_buf))),
        );
        vsock.start_session(50_000, 1024);
        vsock
            .handle_guest_packet(
                VsockHdr {
                    src_cid: VIRTIO_VSOCK_GUEST_CID,
                    dst_cid: VIRTIO_VSOCK_HOST_CID,
                    src_port: 1024,
                    dst_port: 50_000,
                    len: 0,
                    type_: VIRTIO_VSOCK_TYPE_STREAM,
                    op: VIRTIO_VSOCK_OP_RESPONSE,
                    flags: 0,
                    buf_alloc: 65536,
                    fwd_cnt: 0,
                },
                &[],
            )
            .unwrap();

        // Repeated credit requests collapse instead of flooding pending_ctrl.
        for fwd in 0..10 {
            vsock
                .handle_guest_packet(
                    VsockHdr {
                        src_cid: VIRTIO_VSOCK_GUEST_CID,
                        dst_cid: VIRTIO_VSOCK_HOST_CID,
                        src_port: 1024,
                        dst_port: 50_000,
                        len: 0,
                        type_: VIRTIO_VSOCK_TYPE_STREAM,
                        op: VIRTIO_VSOCK_OP_CREDIT_REQUEST,
                        flags: 0,
                        buf_alloc: 65536,
                        fwd_cnt: fwd,
                    },
                    &[],
                )
                .unwrap();
        }
        let credit_updates = vsock
            .pending_ctrl
            .iter()
            .filter(|p| p.op == VIRTIO_VSOCK_OP_CREDIT_UPDATE)
            .count();
        assert_eq!(credit_updates, 1);

        // Oversized TX chain above MAX_VSOCK_TX_BYTES must fail cleanly before allocation.
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let tx_ring = RAM_BASE + 0x2_0000;
        vsock.queues[1].num = 8;
        vsock.queues[1].ready = true;
        vsock.queues[1].desc_addr = tx_ring;
        vsock.queues[1].driver_addr = tx_ring + 0x1000;
        vsock.queues[1].device_addr = tx_ring + 0x2000;
        let big_buf = RAM_BASE + 0x4_0000;
        let bogus_len = (MAX_VSOCK_TX_BYTES + 1024) as u32;
        let mut desc = [0u8; 16];
        desc[0..8].copy_from_slice(&big_buf.to_le_bytes());
        desc[8..12].copy_from_slice(&bogus_len.to_le_bytes());
        mem.write_at_ipa(tx_ring, &desc).unwrap();
        mem.write_at_ipa(tx_ring + 0x1002, &1u16.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(tx_ring + 0x1004, &0u16.to_le_bytes())
            .unwrap();

        let err = vsock.process(&mem).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Flooding unmatched connection requests must drop excess RSTs and stay capped at MAX_PENDING_CTRL.
        for port in 2000..(2000 + MAX_PENDING_CTRL as u32 + 16) {
            vsock
                .handle_guest_packet(
                    VsockHdr {
                        src_cid: VIRTIO_VSOCK_GUEST_CID,
                        dst_cid: VIRTIO_VSOCK_HOST_CID,
                        src_port: port,
                        dst_port: 9999,
                        len: 0,
                        type_: VIRTIO_VSOCK_TYPE_STREAM,
                        op: VIRTIO_VSOCK_OP_REQUEST,
                        flags: 0,
                        buf_alloc: 65536,
                        fwd_cnt: 0,
                    },
                    &[],
                )
                .unwrap();
        }
        assert_eq!(vsock.pending_ctrl.len(), MAX_PENDING_CTRL);

        // Spoofed src_cid must be ignored without emitting RST.
        vsock.pending_ctrl.clear();
        vsock
            .handle_guest_packet(
                VsockHdr {
                    src_cid: VIRTIO_VSOCK_GUEST_CID + 99,
                    dst_cid: VIRTIO_VSOCK_HOST_CID,
                    src_port: 7777,
                    dst_port: 9999,
                    len: 0,
                    type_: VIRTIO_VSOCK_TYPE_STREAM,
                    op: VIRTIO_VSOCK_OP_REQUEST,
                    flags: 0,
                    buf_alloc: 65536,
                    fwd_cnt: 0,
                },
                &[],
            )
            .unwrap();
        assert!(vsock.pending_ctrl.is_empty());
    }

    #[test]
    fn vsock_handles_max_frame_completing_before_coalesced_next_frame() {
        let out_buf = Arc::new(Mutex::new(Vec::new()));
        let err_buf = Arc::new(Mutex::new(Vec::new()));
        let mut vsock = VirtioVsock::new(
            Box::new(SharedBuf(Arc::clone(&out_buf))),
            Box::new(SharedBuf(Arc::clone(&err_buf))),
        );
        vsock.start_session(50_000, 1024);
        vsock
            .handle_guest_packet(
                VsockHdr {
                    src_cid: VIRTIO_VSOCK_GUEST_CID,
                    dst_cid: VIRTIO_VSOCK_HOST_CID,
                    src_port: 1024,
                    dst_port: 50_000,
                    len: 0,
                    type_: VIRTIO_VSOCK_TYPE_STREAM,
                    op: VIRTIO_VSOCK_OP_RESPONSE,
                    flags: 0,
                    buf_alloc: 65536,
                    fwd_cnt: 0,
                },
                &[],
            )
            .unwrap();

        let big_payload = vec![0x42u8; VS_FRAME_MAX_PAYLOAD];
        let mut stream = encode_vsock_frame(VS_FRAME_STDOUT, &big_payload);
        stream.extend_from_slice(&encode_vsock_frame(VS_FRAME_STDERR, b"after-max\n"));
        stream.extend_from_slice(&encode_vsock_frame(VS_FRAME_EXIT, &5i32.to_le_bytes()));

        // Send all but the last 3 bytes of the 4 MiB frame across 64 KiB RW chunks, then send a single
        // RW packet containing those final 3 bytes plus the coalesced STDERR and EXIT frames.
        let tail_split = VS_FRAME_HDR_SIZE + VS_FRAME_MAX_PAYLOAD - 3;
        for chunk in stream[..tail_split]
            .chunks(64 * 1024)
            .chain(std::iter::once(&stream[tail_split..]))
        {
            vsock
                .handle_guest_packet(
                    VsockHdr {
                        src_cid: VIRTIO_VSOCK_GUEST_CID,
                        dst_cid: VIRTIO_VSOCK_HOST_CID,
                        src_port: 1024,
                        dst_port: 50_000,
                        len: chunk.len() as u32,
                        type_: VIRTIO_VSOCK_TYPE_STREAM,
                        op: VIRTIO_VSOCK_OP_RW,
                        flags: 0,
                        buf_alloc: 65536,
                        fwd_cnt: 0,
                    },
                    chunk,
                )
                .unwrap();
        }
        assert_eq!(out_buf.lock().unwrap().len(), VS_FRAME_MAX_PAYLOAD);
        assert_eq!(&*err_buf.lock().unwrap(), b"after-max\n");
        assert_eq!(vsock.exit_code(), Some(5));
    }

    #[test]
    fn vsock_handles_undersized_rx_descriptor_for_control_packet() {
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let mut vsock = VirtioVsock::new(Box::new(io::sink()), Box::new(io::sink()));
        let rx_ring = RAM_BASE + 0x1_0000;
        setup_ring(&mut mem, &mut vsock, 0, rx_ring, 8);
        post_rx_desc(&mut mem, rx_ring, 0, RAM_BASE + 0x3_0000, 16);
        vsock.start_session(50_000, 1024);

        vsock.process(&mem).unwrap();
        assert_eq!(vsock.pending_ctrl.len(), 1);

        post_rx_desc(&mut mem, rx_ring, 1, RAM_BASE + 0x3_1000, 128);
        vsock.process(&mem).unwrap();
        assert!(vsock.pending_ctrl.is_empty());
    }
}

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use crate::devices::MmioDevice;
use crate::devices::virtio_queue::{VirtqChain, Virtqueue, VirtqueueState};
use crate::memory::GuestMemory;

const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_MMIO_VERSION: u32 = 2;
const VIRTIO_ID_SND: u32 = 25;
const COWSH_VENDOR_ID: u32 = 0x4357_5348; // "CWSH"

const VIRTIO_F_VERSION_1: u64 = 1 << 32;
const VIRTIO_MMIO_INT_VRING: u32 = 1;

const QUEUE_CONTROL: usize = 0;
const QUEUE_EVENT: usize = 1;
const QUEUE_TX: usize = 2;
const QUEUE_RX: usize = 3;
const QUEUE_MAX_SIZE: u16 = 128;

// VirtIO 1.2 Sound control request codes.
const VIRTIO_SND_R_PCM_INFO: u32 = 0x0100;
const VIRTIO_SND_R_PCM_SET_PARAMS: u32 = 0x0101;
const VIRTIO_SND_R_PCM_PREPARE: u32 = 0x0102;
const VIRTIO_SND_R_PCM_RELEASE: u32 = 0x0103;
const VIRTIO_SND_R_PCM_START: u32 = 0x0104;
const VIRTIO_SND_R_PCM_STOP: u32 = 0x0105;
const VIRTIO_SND_R_CHMAP_INFO: u32 = 0x0200;

// VirtIO 1.2 Sound status codes.
const VIRTIO_SND_S_OK: u32 = 0x8000;
const VIRTIO_SND_S_BAD_MSG: u32 = 0x8001;
const VIRTIO_SND_S_NOT_SUPP: u32 = 0x8002;
const VIRTIO_SND_S_IO_ERR: u32 = 0x8003;

// Supported PCM parameters (S16LE, 44.1 kHz or 48 kHz, 1-2 channels, output).
const VIRTIO_SND_D_OUTPUT: u8 = 0;
const VIRTIO_SND_PCM_FMT_S16: u8 = 5;
const VIRTIO_SND_PCM_RATE_44100: u8 = 6;
const VIRTIO_SND_PCM_RATE_48000: u8 = 7;

// Channel map positions (FL, FR).
const VIRTIO_SND_CHMAP_FL: u8 = 3;
const VIRTIO_SND_CHMAP_FR: u8 = 4;

const SND_CONFIG_BYTES: usize = 12;
const PCM_INFO_BYTES: usize = 32;
const CHMAP_INFO_BYTES: usize = 24;
const MAX_CTL_REQ_BYTES: usize = 4096;
const MAX_TX_PCM_BYTES: usize = 1024 * 1024;
const STREAM_GEN_MASK: u64 = 0x0000_ffff_ffff_ffff;
const AUDIO_CMD_QUEUE_CAP: usize = 64;
const MAX_AUDIO_COMPLETIONS: usize = 256;

#[derive(Debug, Clone)]
pub struct VirtioSndSnapshot {
    pub device_features_sel: u32,
    pub driver_features: u64,
    pub driver_features_sel: u32,
    pub queue_sel: u32,
    pub interrupt_status: u32,
    pub status: u32,
    pub queues: [VirtqueueState; 4],
}

#[derive(Debug, Clone, Copy)]
struct StreamParams {
    sample_rate: u32,
    channels: u8,
}

impl Default for StreamParams {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
        }
    }
}

struct AudioCallbackState {
    completions: Mutex<VecDeque<(u64, u16)>>,
    notify_fd: Mutex<Option<RawFd>>,
    current_gen: AtomicU64,
}

impl AudioCallbackState {
    fn push_completion(&self, generation: u64, head_index: u16) {
        if let Ok(mut q) = self.completions.lock() {
            if q.len() >= MAX_AUDIO_COMPLETIONS {
                let active = self.current_gen.load(Ordering::Acquire);
                q.retain(|&(g, _)| g == active);
            }
            if q.len() < MAX_AUDIO_COMPLETIONS {
                q.push_back((generation, head_index));
            }
        }
        if let Ok(guard) = self.notify_fd.lock()
            && let Some(fd) = *guard
        {
            let byte = [1u8];
            unsafe {
                let _ = libc::write(fd, byte.as_ptr().cast(), 1);
            }
        }
    }
}

enum AudioCmd {
    Prepare {
        generation: u64,
        sample_rate: u32,
        channels: u8,
    },
    Enqueue {
        generation: u64,
        head_index: u16,
        sample_rate: u32,
        channels: u8,
        pcm: Vec<u8>,
    },
    Start {
        generation: u64,
        sample_rate: u32,
        channels: u8,
    },
    Stop,
    Shutdown,
}

struct AudioWorker {
    tx: mpsc::SyncSender<AudioCmd>,
    handle: Option<JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
mod macos_audio {
    use super::{AudioCallbackState, STREAM_GEN_MASK};
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{Arc, Mutex, OnceLock};

    const MAX_RECYCLED_BUFS: usize = 128;

    type OSStatus = i32;
    type AudioQueueRef = *mut c_void;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;
    type AudioQueueOutputCallback =
        unsafe extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);

    const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    const K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;

    #[repr(C)]
    struct AudioStreamBasicDescription {
        m_sample_rate: f64,
        m_format_id: u32,
        m_format_flags: u32,
        m_bytes_per_packet: u32,
        m_frames_per_packet: u32,
        m_bytes_per_frame: u32,
        m_channels_per_frame: u32,
        m_bits_per_channel: u32,
        m_reserved: u32,
    }

    #[repr(C)]
    struct AudioQueueBuffer {
        m_audio_data_bytes_capacity: u32,
        m_audio_data: *mut c_void,
        m_audio_data_byte_size: u32,
        m_user_data: *mut c_void,
        m_packet_description_capacity: u32,
        m_packet_descriptions: *mut c_void,
        m_packet_description_count: u32,
    }

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> OSStatus;
        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> OSStatus;
        fn AudioQueueFreeBuffer(in_aq: AudioQueueRef, in_buffer: AudioQueueBufferRef) -> OSStatus;
        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> OSStatus;
        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OSStatus;
        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
    }

    struct CallbackContext {
        state: Arc<AudioCallbackState>,
        free_bufs: Mutex<Vec<(usize, u32)>>,
    }

    fn carbon_core_available() -> bool {
        static AVAILABLE: OnceLock<bool> = OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            // Preflight CarbonCore before touching AudioQueueNewOutput. On some macOS
            // versions AudioToolboxCore's CAAppWorkArounds::CSCheckFix jumps through a
            // -1 sentinel function pointer (SIGBUS) if dlopen(CarbonCore) returns NULL.
            let handle = unsafe {
                libc::dlopen(
                    c"/System/Library/Frameworks/CoreServices.framework/Frameworks/CarbonCore.framework/CarbonCore"
                        .as_ptr(),
                    libc::RTLD_LAZY,
                )
            };
            !handle.is_null()
        })
    }

    unsafe extern "C" fn output_callback(
        in_user_data: *mut c_void,
        _in_aq: AudioQueueRef,
        in_buf: AudioQueueBufferRef,
    ) {
        if in_user_data.is_null() || in_buf.is_null() {
            return;
        }
        let packed = unsafe { (*in_buf).m_user_data as usize as u64 };
        let cap = unsafe { (*in_buf).m_audio_data_bytes_capacity };
        let generation = packed >> 16;
        let head_index = (packed & 0xffff) as u16;
        let ctx = unsafe { &*(in_user_data as *const CallbackContext) };
        // Recycle buffer on the worker thread instead of freeing inside the CoreAudio callback.
        if let Ok(mut pool) = ctx.free_bufs.lock()
            && pool.len() < MAX_RECYCLED_BUFS
        {
            pool.push((in_buf as usize, cap));
        }
        ctx.state.push_completion(generation, head_index);
    }

    pub struct AudioBackend {
        queue: AudioQueueRef,
        callback_ctx_raw: *const CallbackContext,
        started: bool,
    }

    impl AudioBackend {
        pub fn new(sample_rate: u32, channels: u8, state: Arc<AudioCallbackState>) -> Option<Self> {
            if !carbon_core_available() {
                return None;
            }
            let ch = u32::from(channels.clamp(1, 2));
            let bytes_per_frame = ch * 2;
            let asbd = AudioStreamBasicDescription {
                m_sample_rate: f64::from(sample_rate),
                m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                m_format_flags: K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER
                    | K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED,
                m_bytes_per_packet: bytes_per_frame,
                m_frames_per_packet: 1,
                m_bytes_per_frame: bytes_per_frame,
                m_channels_per_frame: ch,
                m_bits_per_channel: 16,
                m_reserved: 0,
            };
            let ctx = Arc::new(CallbackContext {
                state,
                free_bufs: Mutex::new(Vec::new()),
            });
            let raw = Arc::into_raw(ctx);
            let mut queue: AudioQueueRef = ptr::null_mut();
            let rc = unsafe {
                AudioQueueNewOutput(
                    &asbd,
                    output_callback,
                    raw as *mut c_void,
                    ptr::null_mut(),
                    ptr::null(),
                    0,
                    &mut queue,
                )
            };
            if rc != 0 || queue.is_null() {
                unsafe {
                    drop(Arc::from_raw(raw));
                }
                return None;
            }
            Some(Self {
                queue,
                callback_ctx_raw: raw,
                started: false,
            })
        }

        fn acquire_buffer(&mut self, byte_len: u32) -> AudioQueueBufferRef {
            let mut small_to_free = Vec::new();
            let mut recycled: AudioQueueBufferRef = ptr::null_mut();
            if !self.callback_ctx_raw.is_null() {
                let ctx = unsafe { &*self.callback_ctx_raw };
                if let Ok(mut pool) = ctx.free_bufs.lock() {
                    if let Some(pos) = pool.iter().position(|&(_, cap)| cap >= byte_len) {
                        recycled = pool.swap_remove(pos).0 as AudioQueueBufferRef;
                    }
                    while pool.len() > 32 {
                        small_to_free.push(pool.pop().unwrap().0 as AudioQueueBufferRef);
                    }
                }
            }
            for stale in small_to_free {
                unsafe {
                    let _ = AudioQueueFreeBuffer(self.queue, stale);
                }
            }
            if !recycled.is_null() {
                return recycled;
            }
            let mut buf: AudioQueueBufferRef = ptr::null_mut();
            let rc = unsafe { AudioQueueAllocateBuffer(self.queue, byte_len, &mut buf) };
            if rc != 0 { ptr::null_mut() } else { buf }
        }

        pub fn enqueue(&mut self, generation: u64, head_index: u16, pcm: &[u8]) -> bool {
            if pcm.is_empty() || self.queue.is_null() {
                return false;
            }
            let Ok(byte_len) = u32::try_from(pcm.len()) else {
                return false;
            };
            let buf = self.acquire_buffer(byte_len);
            if buf.is_null() {
                return false;
            }
            let packed = ((generation & STREAM_GEN_MASK) << 16) | u64::from(head_index);
            unsafe {
                if (*buf).m_audio_data.is_null()
                    || ((*buf).m_audio_data_bytes_capacity as usize) < pcm.len()
                {
                    let _ = AudioQueueFreeBuffer(self.queue, buf);
                    return false;
                }
                ptr::copy_nonoverlapping(pcm.as_ptr(), (*buf).m_audio_data.cast::<u8>(), pcm.len());
                (*buf).m_audio_data_byte_size = byte_len;
                (*buf).m_user_data = (packed as usize) as *mut c_void;
            }
            let rc = unsafe { AudioQueueEnqueueBuffer(self.queue, buf, 0, ptr::null()) };
            if rc != 0 {
                unsafe {
                    let _ = AudioQueueFreeBuffer(self.queue, buf);
                }
                return false;
            }
            true
        }

        pub fn start(&mut self) {
            if !self.started && !self.queue.is_null() {
                let rc = unsafe { AudioQueueStart(self.queue, ptr::null()) };
                if rc == 0 {
                    self.started = true;
                }
            }
        }

        pub fn stop_and_dispose(&mut self) {
            let mut disposed_ok = true;
            if !self.queue.is_null() {
                unsafe {
                    let _ = AudioQueueStop(self.queue, 1);
                    disposed_ok = AudioQueueDispose(self.queue, 1) == 0;
                }
                self.queue = ptr::null_mut();
                self.started = false;
            }
            if !self.callback_ctx_raw.is_null() {
                if disposed_ok {
                    unsafe {
                        drop(Arc::from_raw(self.callback_ctx_raw));
                    }
                }
                self.callback_ctx_raw = ptr::null();
            }
        }
    }

    impl Drop for AudioBackend {
        fn drop(&mut self) {
            self.stop_and_dispose();
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod macos_audio {
    use super::AudioCallbackState;
    use std::sync::Arc;

    pub struct AudioBackend;

    impl AudioBackend {
        pub fn new(
            _sample_rate: u32,
            _channels: u8,
            _state: Arc<AudioCallbackState>,
        ) -> Option<Self> {
            None
        }

        pub fn enqueue(&mut self, _generation: u64, _head_index: u16, _pcm: &[u8]) -> bool {
            false
        }

        pub fn start(&mut self) {}

        pub fn stop_and_dispose(&mut self) {}
    }
}

use macos_audio::AudioBackend;

fn run_audio_worker(rx: mpsc::Receiver<AudioCmd>, state: Arc<AudioCallbackState>) {
    let mut backend: Option<AudioBackend> = None;
    let mut active_gen: u64 = 0;
    let mut active_params: (u32, u8) = (0, 0);

    while let Ok(cmd) = rx.recv() {
        match cmd {
            AudioCmd::Prepare {
                generation,
                sample_rate,
                channels,
            } => {
                if generation != state.current_gen.load(Ordering::Acquire) {
                    continue;
                }
                if let Some(mut be) = backend.take() {
                    be.stop_and_dispose();
                }
                active_gen = generation;
                active_params = (sample_rate, channels);
                backend = AudioBackend::new(sample_rate, channels, Arc::clone(&state));
            }
            AudioCmd::Start {
                generation,
                sample_rate,
                channels,
            } => {
                if generation != state.current_gen.load(Ordering::Acquire) {
                    continue;
                }
                let params = (sample_rate, channels);
                if backend.is_none() || active_gen != generation || active_params != params {
                    if let Some(mut be) = backend.take() {
                        be.stop_and_dispose();
                    }
                    active_gen = generation;
                    active_params = params;
                    backend = AudioBackend::new(sample_rate, channels, Arc::clone(&state));
                }
                if let Some(ref mut be) = backend {
                    be.start();
                }
            }
            AudioCmd::Enqueue {
                generation,
                head_index,
                sample_rate,
                channels,
                pcm,
            } => {
                if generation != state.current_gen.load(Ordering::Acquire) {
                    continue;
                }
                let params = (sample_rate, channels);
                if backend.is_none() || active_gen != generation || active_params != params {
                    if let Some(mut be) = backend.take() {
                        be.stop_and_dispose();
                    }
                    active_gen = generation;
                    active_params = params;
                    backend = AudioBackend::new(sample_rate, channels, Arc::clone(&state));
                }
                let enqueued = backend
                    .as_mut()
                    .is_some_and(|be| be.enqueue(generation, head_index, &pcm));
                if !enqueued {
                    state.push_completion(generation, head_index);
                }
            }
            AudioCmd::Stop => {
                if let Some(mut be) = backend.take() {
                    be.stop_and_dispose();
                }
            }
            AudioCmd::Shutdown => {
                if let Some(mut be) = backend.take() {
                    be.stop_and_dispose();
                }
                break;
            }
        }
    }

    if let Some(mut be) = backend.take() {
        be.stop_and_dispose();
    }
}

/// VirtIO-MMIO v2 Sound device (device ID 25) exposing one stereo S16LE playback stream.
///
/// AudioToolbox is initialized lazily on a dedicated `cowsh-audio` thread only when
/// `audio_enabled` is true (`--gui`), so non-GUI runs never spawn audio threads or touch
/// macOS audio services, and vCPU threads never block on AudioQueue XPC.
pub struct VirtioSnd {
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    interrupt_status: u32,
    status: u32,
    queues: [Virtqueue; 4],
    notify_pending: bool,
    config: [u8; SND_CONFIG_BYTES],
    present: bool,
    audio_enabled: bool,
    params: StreamParams,
    stream_gen: u64,
    callback_state: Arc<AudioCallbackState>,
    worker: Option<AudioWorker>,
    in_flight_tx: HashMap<u16, VirtqChain>,
}

impl Default for VirtioSnd {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VirtioSnd {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl VirtioSnd {
    pub fn new() -> Self {
        let mut config = [0u8; SND_CONFIG_BYTES];
        config[0..4].copy_from_slice(&0u32.to_le_bytes()); // jacks = 0
        config[4..8].copy_from_slice(&1u32.to_le_bytes()); // streams = 1
        config[8..12].copy_from_slice(&1u32.to_le_bytes()); // chmaps = 1
        Self {
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            interrupt_status: 0,
            status: 0,
            queues: [
                Virtqueue::new(QUEUE_MAX_SIZE),
                Virtqueue::new(QUEUE_MAX_SIZE),
                Virtqueue::new(QUEUE_MAX_SIZE),
                Virtqueue::new(QUEUE_MAX_SIZE),
            ],
            notify_pending: false,
            config,
            present: false,
            audio_enabled: false,
            params: StreamParams::default(),
            stream_gen: 0,
            callback_state: Arc::new(AudioCallbackState {
                completions: Mutex::new(VecDeque::new()),
                notify_fd: Mutex::new(None),
                current_gen: AtomicU64::new(0),
            }),
            worker: None,
            in_flight_tx: HashMap::new(),
        }
    }

    /// Exposes the VirtIO-snd MMIO device without enabling macOS audio output, so Linux can
    /// probe the ALSA driver during snapshot freeze and activate playback on `--gui` thaw.
    pub fn advertise_idle(&mut self) {
        self.present = true;
    }

    /// Enables live macOS AudioToolbox playback for `--gui` sessions.
    pub fn enable_audio(&mut self) {
        self.audio_enabled = true;
    }

    pub fn set_notify_fd(&mut self, fd: Option<RawFd>) {
        if let Ok(mut guard) = self.callback_state.notify_fd.lock() {
            *guard = fd;
        }
    }

    fn bump_generation(&mut self) -> u64 {
        self.stream_gen = self.stream_gen.wrapping_add(1) & STREAM_GEN_MASK;
        self.callback_state
            .current_gen
            .store(self.stream_gen, Ordering::Release);
        self.stream_gen
    }

    fn ensure_worker(&mut self) -> Option<mpsc::SyncSender<AudioCmd>> {
        if self.worker.is_none() {
            let (tx, rx) = mpsc::sync_channel(AUDIO_CMD_QUEUE_CAP);
            let state = Arc::clone(&self.callback_state);
            let handle = thread::Builder::new()
                .name("cowsh-audio".to_string())
                .spawn(move || run_audio_worker(rx, state))
                .ok()?;
            self.worker = Some(AudioWorker {
                tx,
                handle: Some(handle),
            });
        }
        self.worker.as_ref().map(|w| w.tx.clone())
    }

    fn stop_worker(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            let _ = worker.tx.try_send(AudioCmd::Shutdown);
            drop(worker.tx);
            if let Some(handle) = worker.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn stop_worker_detached(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.tx.try_send(AudioCmd::Shutdown);
            drop(worker.tx);
            drop(worker.handle);
        }
    }

    pub fn detach(&mut self) {
        self.audio_enabled = false;
        self.bump_generation();
        self.stop_worker();
        self.in_flight_tx.clear();
        if let Ok(mut q) = self.callback_state.completions.lock() {
            q.clear();
        }
    }

    pub fn disable(&mut self) {
        self.detach();
        self.present = false;
        self.reset_device();
    }

    pub fn is_present(&self) -> bool {
        self.present
    }

    pub fn is_ready(&self) -> bool {
        self.present && self.queues[QUEUE_CONTROL].ready && (self.status & 0x04) != 0
    }

    pub fn irq_pending(&self) -> bool {
        self.present && self.interrupt_status != 0
    }

    pub fn has_pending_work(&self) -> bool {
        self.present && self.notify_pending
    }

    pub fn has_in_flight_tx(&self) -> bool {
        self.present && !self.in_flight_tx.is_empty()
    }

    pub fn reset_device(&mut self) {
        self.bump_generation();
        self.stop_worker_detached();
        self.in_flight_tx.clear();
        if let Ok(mut q) = self.callback_state.completions.lock() {
            q.clear();
        }
        self.params = StreamParams::default();
        self.device_features_sel = 0;
        self.driver_features = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.interrupt_status = 0;
        self.status = 0;
        self.notify_pending = false;
        for q in &mut self.queues {
            q.reset();
        }
    }

    pub fn snapshot(&self) -> VirtioSndSnapshot {
        VirtioSndSnapshot {
            device_features_sel: self.device_features_sel,
            driver_features: self.driver_features,
            driver_features_sel: self.driver_features_sel,
            queue_sel: self.queue_sel,
            interrupt_status: self.interrupt_status,
            status: self.status,
            queues: [
                self.queues[QUEUE_CONTROL].snapshot(),
                self.queues[QUEUE_EVENT].snapshot(),
                self.queues[QUEUE_TX].snapshot(),
                self.queues[QUEUE_RX].snapshot(),
            ],
        }
    }

    pub fn restore(&mut self, snap: &VirtioSndSnapshot) {
        self.detach();
        self.present = true;
        self.params = StreamParams::default();
        self.device_features_sel = snap.device_features_sel;
        self.driver_features = snap.driver_features;
        self.driver_features_sel = snap.driver_features_sel;
        self.queue_sel = snap.queue_sel;
        self.interrupt_status = 0;
        self.status = snap.status;
        for (dst, src) in self.queues.iter_mut().zip(snap.queues) {
            dst.restore(src);
        }
        self.notify_pending = false;
    }

    pub fn process(&mut self, mem: &GuestMemory) -> io::Result<()> {
        if !self.present {
            self.notify_pending = false;
            return Ok(());
        }
        self.notify_pending = false;
        let mut raised = false;

        if self.queues[QUEUE_CONTROL].ready {
            let budget = usize::from(self.queues[QUEUE_CONTROL].num.max(1));
            let mut done = 0usize;
            while done < budget
                && let Some(chain) = self.queues[QUEUE_CONTROL].pop_avail(mem)?
            {
                let written = self.handle_control_chain(mem, &chain)?;
                if self.queues[QUEUE_CONTROL].push_used(mem, chain.head_index, written)? {
                    raised = true;
                }
                done += 1;
            }
            if done == budget {
                self.notify_pending = true;
            }
        }

        if self.queues[QUEUE_TX].ready {
            let budget = usize::from(self.queues[QUEUE_TX].num.max(1));
            let mut done = 0usize;
            while done < budget
                && let Some(chain) = self.queues[QUEUE_TX].pop_avail(mem)?
            {
                if self.handle_tx_chain(mem, chain)? {
                    raised = true;
                }
                done += 1;
            }
            if done == budget {
                self.notify_pending = true;
            }
        }

        if self.queues[QUEUE_RX].ready {
            let budget = usize::from(self.queues[QUEUE_RX].num.max(1));
            let mut done = 0usize;
            while done < budget
                && let Some(chain) = self.queues[QUEUE_RX].pop_avail(mem)?
            {
                let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_NOT_SUPP, 0)?;
                if self.queues[QUEUE_RX].push_used(mem, chain.head_index, written)? {
                    raised = true;
                }
                done += 1;
            }
            if done == budget {
                self.notify_pending = true;
            }
        }

        if self.drain_tx_completions(mem)? {
            raised = true;
        }

        if raised {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }

    /// Drains completed AudioQueue buffers into `txq`'s used ring and raises the virtio IRQ.
    pub fn poll_completions(&mut self, mem: &GuestMemory) -> io::Result<()> {
        if !self.present || !self.queues[QUEUE_TX].ready {
            return Ok(());
        }
        if self.drain_tx_completions(mem)? {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }

    fn drain_tx_completions(&mut self, mem: &GuestMemory) -> io::Result<bool> {
        let mut ready = Vec::new();
        if let Ok(mut q) = self.callback_state.completions.lock() {
            while let Some(item) = q.pop_front() {
                ready.push(item);
            }
        }
        let mut raised = false;
        for (generation, head) in ready {
            if generation != self.stream_gen {
                continue;
            }
            if let Some(chain) = self.in_flight_tx.remove(&head) {
                let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_OK, 0)?;
                if self.queues[QUEUE_TX].push_used(mem, chain.head_index, written)? {
                    raised = true;
                }
            }
        }
        Ok(raised)
    }

    fn flush_all_in_flight_tx(&mut self, mem: &GuestMemory) -> io::Result<bool> {
        let mut raised = self.drain_tx_completions(mem)?;
        let remaining: Vec<VirtqChain> = self.in_flight_tx.drain().map(|(_, c)| c).collect();
        for chain in remaining {
            if self.queues[QUEUE_TX].ready {
                let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_OK, 0)?;
                if self.queues[QUEUE_TX].push_used(mem, chain.head_index, written)? {
                    raised = true;
                }
            }
        }
        Ok(raised)
    }

    fn handle_control_chain(&mut self, mem: &GuestMemory, chain: &VirtqChain) -> io::Result<u32> {
        let mut req = Vec::new();
        if let Err(err) = chain.read_all_bounded(mem, &mut req, MAX_CTL_REQ_BYTES) {
            return if err.kind() == io::ErrorKind::InvalidData {
                write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG)
            } else {
                Err(err)
            };
        }
        if req.len() < 4 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let code = read_u32(&req, 0);
        match code {
            VIRTIO_SND_R_PCM_INFO => self.handle_pcm_info(mem, chain, &req),
            VIRTIO_SND_R_CHMAP_INFO => self.handle_chmap_info(mem, chain, &req),
            VIRTIO_SND_R_PCM_SET_PARAMS => self.handle_pcm_set_params(mem, chain, &req),
            VIRTIO_SND_R_PCM_PREPARE => self.handle_pcm_prepare(mem, chain, &req),
            VIRTIO_SND_R_PCM_START => self.handle_pcm_start(mem, chain, &req),
            VIRTIO_SND_R_PCM_STOP => self.handle_pcm_stop(mem, chain, &req),
            VIRTIO_SND_R_PCM_RELEASE => self.handle_pcm_release(mem, chain, &req),
            _ => write_ctl_status(mem, chain, VIRTIO_SND_S_NOT_SUPP),
        }
    }

    fn handle_pcm_info(
        &self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 16 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let start_id = read_u32(req, 4);
        let count = read_u32(req, 8);
        let size = read_u32(req, 12) as usize;
        if start_id != 0
            || count != 1
            || !(PCM_INFO_BYTES..=256).contains(&size)
            || chain.checked_total_writable()? < 4 + size
        {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let mut resp = vec![0u8; 4 + size];
        write_u32(&mut resp, 0, VIRTIO_SND_S_OK);
        let info = &mut resp[4..];
        write_u32(info, 0, 0); // hda_fn_nid
        write_u32(info, 4, 0); // features
        write_u64(info, 8, 1u64 << VIRTIO_SND_PCM_FMT_S16); // formats: S16
        write_u64(
            info,
            16,
            (1u64 << VIRTIO_SND_PCM_RATE_44100) | (1u64 << VIRTIO_SND_PCM_RATE_48000),
        ); // rates: 44.1 kHz, 48 kHz
        info[24] = VIRTIO_SND_D_OUTPUT;
        info[25] = 1; // channels_min
        info[26] = 2; // channels_max
        let written = chain.write_slices(mem, &[&resp])?;
        Ok(written as u32)
    }

    fn handle_chmap_info(
        &self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 16 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let start_id = read_u32(req, 4);
        let count = read_u32(req, 8);
        let size = read_u32(req, 12) as usize;
        if start_id != 0
            || count != 1
            || !(CHMAP_INFO_BYTES..=256).contains(&size)
            || chain.checked_total_writable()? < 4 + size
        {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let mut resp = vec![0u8; 4 + size];
        write_u32(&mut resp, 0, VIRTIO_SND_S_OK);
        let info = &mut resp[4..];
        write_u32(info, 0, 0); // hda_fn_nid
        info[4] = VIRTIO_SND_D_OUTPUT;
        info[5] = 2; // channels
        info[6] = VIRTIO_SND_CHMAP_FL;
        info[7] = VIRTIO_SND_CHMAP_FR;
        let written = chain.write_slices(mem, &[&resp])?;
        Ok(written as u32)
    }

    fn handle_pcm_set_params(
        &mut self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 24 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let stream_id = read_u32(req, 4);
        let channels = req[20];
        let format = req[21];
        let rate = req[22];
        if stream_id != 0 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let sample_rate = match rate {
            VIRTIO_SND_PCM_RATE_44100 => 44_100,
            VIRTIO_SND_PCM_RATE_48000 => 48_000,
            _ => return write_ctl_status(mem, chain, VIRTIO_SND_S_NOT_SUPP),
        };
        if !(1..=2).contains(&channels) || format != VIRTIO_SND_PCM_FMT_S16 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_NOT_SUPP);
        }
        self.params = StreamParams {
            sample_rate,
            channels,
        };
        write_ctl_status(mem, chain, VIRTIO_SND_S_OK)
    }

    fn handle_pcm_prepare(
        &mut self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 8 || read_u32(req, 4) != 0 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        let generation = self.bump_generation();
        if self.flush_all_in_flight_tx(mem)? {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        if self.audio_enabled {
            let sample_rate = self.params.sample_rate;
            let channels = self.params.channels;
            if let Some(tx) = self.ensure_worker() {
                match tx.try_send(AudioCmd::Prepare {
                    generation,
                    sample_rate,
                    channels,
                }) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        self.worker = None;
                        return write_ctl_status(mem, chain, VIRTIO_SND_S_IO_ERR);
                    }
                    Err(mpsc::TrySendError::Full(_)) => {
                        return write_ctl_status(mem, chain, VIRTIO_SND_S_IO_ERR);
                    }
                }
            }
        }
        write_ctl_status(mem, chain, VIRTIO_SND_S_OK)
    }

    fn handle_pcm_start(
        &mut self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 8 || read_u32(req, 4) != 0 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        if self.audio_enabled {
            let generation = self.stream_gen;
            let sample_rate = self.params.sample_rate;
            let channels = self.params.channels;
            if let Some(tx) = self.ensure_worker() {
                match tx.try_send(AudioCmd::Start {
                    generation,
                    sample_rate,
                    channels,
                }) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        self.worker = None;
                        return write_ctl_status(mem, chain, VIRTIO_SND_S_IO_ERR);
                    }
                    Err(mpsc::TrySendError::Full(_)) => {
                        return write_ctl_status(mem, chain, VIRTIO_SND_S_IO_ERR);
                    }
                }
            }
        }
        write_ctl_status(mem, chain, VIRTIO_SND_S_OK)
    }

    fn handle_pcm_stop(
        &mut self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 8 || read_u32(req, 4) != 0 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        self.bump_generation();
        if let Some(ref worker) = self.worker
            && matches!(
                worker.tx.try_send(AudioCmd::Stop),
                Err(mpsc::TrySendError::Disconnected(_))
            )
        {
            self.worker = None;
        }
        if self.flush_all_in_flight_tx(mem)? {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        write_ctl_status(mem, chain, VIRTIO_SND_S_OK)
    }

    fn handle_pcm_release(
        &mut self,
        mem: &GuestMemory,
        chain: &VirtqChain,
        req: &[u8],
    ) -> io::Result<u32> {
        if req.len() < 8 || read_u32(req, 4) != 0 {
            return write_ctl_status(mem, chain, VIRTIO_SND_S_BAD_MSG);
        }
        self.bump_generation();
        if let Some(ref worker) = self.worker
            && matches!(
                worker.tx.try_send(AudioCmd::Stop),
                Err(mpsc::TrySendError::Disconnected(_))
            )
        {
            self.worker = None;
        }
        if self.flush_all_in_flight_tx(mem)? {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        write_ctl_status(mem, chain, VIRTIO_SND_S_OK)
    }

    fn handle_tx_chain(&mut self, mem: &GuestMemory, chain: VirtqChain) -> io::Result<bool> {
        if self.in_flight_tx.contains_key(&chain.head_index) {
            let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_BAD_MSG, 0)?;
            return self.queues[QUEUE_TX].push_used(mem, chain.head_index, written);
        }
        let mut buf = Vec::new();
        if let Err(err) = chain.read_all_bounded(mem, &mut buf, MAX_TX_PCM_BYTES) {
            return if err.kind() == io::ErrorKind::InvalidData {
                let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_BAD_MSG, 0)?;
                self.queues[QUEUE_TX].push_used(mem, chain.head_index, written)
            } else {
                Err(err)
            };
        }
        let frame_bytes = usize::from(self.params.channels) * 2;
        if buf.len() < 4 || read_u32(&buf, 0) != 0 || !(buf.len() - 4).is_multiple_of(frame_bytes) {
            let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_BAD_MSG, 0)?;
            return self.queues[QUEUE_TX].push_used(mem, chain.head_index, written);
        }
        if self.audio_enabled && buf.len() > 4 {
            let generation = self.stream_gen;
            let sample_rate = self.params.sample_rate;
            let channels = self.params.channels;
            let head_index = chain.head_index;
            buf.drain(..4);
            if let Some(tx) = self.ensure_worker() {
                match tx.try_send(AudioCmd::Enqueue {
                    generation,
                    head_index,
                    sample_rate,
                    channels,
                    pcm: buf,
                }) {
                    Ok(()) => {
                        self.in_flight_tx.insert(head_index, chain);
                        return Ok(false);
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        self.worker = None;
                        let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_IO_ERR, 0)?;
                        return self.queues[QUEUE_TX].push_used(mem, chain.head_index, written);
                    }
                    Err(mpsc::TrySendError::Full(_)) => {
                        let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_IO_ERR, 0)?;
                        return self.queues[QUEUE_TX].push_used(mem, chain.head_index, written);
                    }
                }
            }
        }
        let written = write_pcm_status(mem, &chain, VIRTIO_SND_S_OK, 0)?;
        self.queues[QUEUE_TX].push_used(mem, chain.head_index, written)
    }

    fn read_config(&self, offset: u64, size: usize) -> u64 {
        let Ok(off) = usize::try_from(offset) else {
            return 0;
        };
        let len = size.min(8);
        let mut buf = [0u8; 8];
        for (i, dst) in buf.iter_mut().take(len).enumerate() {
            if let Some(&b) = off.checked_add(i).and_then(|idx| self.config.get(idx)) {
                *dst = b;
            }
        }
        u64::from_le_bytes(buf)
    }
}

impl MmioDevice for VirtioSnd {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        if !self.present {
            return if offset == 0x000 {
                u64::from(VIRTIO_MMIO_MAGIC)
            } else {
                0
            };
        }
        if offset >= 0x100 {
            return self.read_config(offset - 0x100, size);
        }
        match offset {
            0x000 => u64::from(VIRTIO_MMIO_MAGIC),
            0x004 => u64::from(VIRTIO_MMIO_VERSION),
            0x008 => u64::from(VIRTIO_ID_SND),
            0x00c => u64::from(COWSH_VENDOR_ID),
            0x010 => {
                let feats = VIRTIO_F_VERSION_1;
                match self.device_features_sel {
                    0 => feats & 0xffff_ffff,
                    1 => feats >> 32,
                    _ => 0,
                }
            }
            0x034 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u64::from(q.num_max)),
            0x044 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u64::from(q.ready)),
            0x060 => u64::from(self.interrupt_status),
            0x070 => u64::from(self.status),
            0x0fc => 0,
            _ => 0,
        }
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        if !self.present {
            return;
        }
        let val = value as u32;
        match offset {
            0x014 => self.device_features_sel = val,
            0x020 => match self.driver_features_sel {
                0 => {
                    self.driver_features =
                        (self.driver_features & 0xffff_ffff_0000_0000) | u64::from(val);
                }
                1 => {
                    self.driver_features =
                        (self.driver_features & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
                _ => {}
            },
            0x024 => self.driver_features_sel = val,
            0x030 => self.queue_sel = val,
            0x038 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                    && val > 0
                    && val <= u32::from(q.num_max)
                    && val.is_power_of_two()
                {
                    q.num = val as u16;
                }
            }
            0x044 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.ready = val != 0;
                }
            }
            0x050 => {
                if (val as usize) < self.queues.len() {
                    self.notify_pending = true;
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
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x084 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x090 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x094 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.driver_addr =
                        (q.driver_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x0a0 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x0a4 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.device_addr =
                        (q.device_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }
}

fn write_ctl_status(mem: &GuestMemory, chain: &VirtqChain, status: u32) -> io::Result<u32> {
    if chain.checked_total_writable()? < 4 {
        return Ok(0);
    }
    let written = chain.write_slices(mem, &[&status.to_le_bytes()])?;
    Ok(written as u32)
}

fn write_pcm_status(
    mem: &GuestMemory,
    chain: &VirtqChain,
    status: u32,
    latency_bytes: u32,
) -> io::Result<u32> {
    if chain.checked_total_writable()? < 8 {
        return Ok(0);
    }
    let mut out = [0u8; 8];
    write_u32(&mut out, 0, status);
    write_u32(&mut out, 4, latency_bytes);
    let written = chain.write_slices(mem, &[&out])?;
    Ok(written as u32)
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn write_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::virtio_queue::SegList;
    use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};

    fn single_chain(head_index: u16, r: (u64, u32), w: (u64, u32)) -> VirtqChain {
        let mut readable = SegList::new();
        readable.push(r);
        let mut writable = SegList::new();
        writable.push(w);
        VirtqChain {
            head_index,
            readable,
            writable,
        }
    }

    #[test]
    fn mmio_config_exposes_one_stream_and_chmap_when_present() {
        let mut dev = VirtioSnd::new();
        assert_eq!(dev.read(0x008, 4), 0);

        dev.advertise_idle();
        assert_eq!(dev.read(0x000, 4), u64::from(VIRTIO_MMIO_MAGIC));
        assert_eq!(dev.read(0x004, 4), u64::from(VIRTIO_MMIO_VERSION));
        assert_eq!(dev.read(0x008, 4), u64::from(VIRTIO_ID_SND));
        assert_eq!(dev.read(0x100, 4), 0); // jacks
        assert_eq!(dev.read(0x104, 4), 1); // streams
        assert_eq!(dev.read(0x108, 4), 1); // chmaps
    }

    #[test]
    fn control_pcm_info_chmap_info_and_set_params_roundtrip() {
        let mem = GuestMemory::allocate_anonymous(RAM_BASE, HOST_PAGE_SIZE * 2).unwrap();
        let req_ipa = RAM_BASE;
        let resp_ipa = RAM_BASE + 256;
        let mut dev = VirtioSnd::new();
        dev.advertise_idle();

        // PCM_INFO query
        let mut req = [0u8; 16];
        write_u32(&mut req, 0, VIRTIO_SND_R_PCM_INFO);
        write_u32(&mut req, 4, 0);
        write_u32(&mut req, 8, 1);
        write_u32(&mut req, 12, PCM_INFO_BYTES as u32);
        mem.write_dma_at_ipa(req_ipa, &req).unwrap();
        let chain = single_chain(0, (req_ipa, 16), (resp_ipa, 4 + PCM_INFO_BYTES as u32));
        let written = dev.handle_control_chain(&mem, &chain).unwrap();
        assert_eq!(written as usize, 4 + PCM_INFO_BYTES);
        let mut resp = [0u8; 4 + PCM_INFO_BYTES];
        mem.read_at_ipa(resp_ipa, &mut resp).unwrap();
        assert_eq!(read_u32(&resp, 0), VIRTIO_SND_S_OK);
        assert_eq!(resp[4 + 24], VIRTIO_SND_D_OUTPUT);
        assert_eq!(resp[4 + 25], 1);
        assert_eq!(resp[4 + 26], 2);

        // CHMAP_INFO query
        write_u32(&mut req, 0, VIRTIO_SND_R_CHMAP_INFO);
        write_u32(&mut req, 12, CHMAP_INFO_BYTES as u32);
        mem.write_dma_at_ipa(req_ipa, &req).unwrap();
        let chain = single_chain(1, (req_ipa, 16), (resp_ipa, 4 + CHMAP_INFO_BYTES as u32));
        let written = dev.handle_control_chain(&mem, &chain).unwrap();
        assert_eq!(written as usize, 4 + CHMAP_INFO_BYTES);
        let mut ch_resp = [0u8; 4 + CHMAP_INFO_BYTES];
        mem.read_at_ipa(resp_ipa, &mut ch_resp).unwrap();
        assert_eq!(read_u32(&ch_resp, 0), VIRTIO_SND_S_OK);
        assert_eq!(ch_resp[4 + 5], 2);
        assert_eq!(ch_resp[4 + 6], VIRTIO_SND_CHMAP_FL);
        assert_eq!(ch_resp[4 + 7], VIRTIO_SND_CHMAP_FR);

        // PCM_SET_PARAMS (44.1 kHz, 2 ch, S16)
        let mut set_req = [0u8; 24];
        write_u32(&mut set_req, 0, VIRTIO_SND_R_PCM_SET_PARAMS);
        write_u32(&mut set_req, 4, 0);
        set_req[20] = 2;
        set_req[21] = VIRTIO_SND_PCM_FMT_S16;
        set_req[22] = VIRTIO_SND_PCM_RATE_44100;
        mem.write_dma_at_ipa(req_ipa, &set_req).unwrap();
        let chain = single_chain(2, (req_ipa, 24), (resp_ipa, 4));
        assert_eq!(dev.handle_control_chain(&mem, &chain).unwrap(), 4);
        let mut st = [0u8; 4];
        mem.read_at_ipa(resp_ipa, &mut st).unwrap();
        assert_eq!(read_u32(&st, 0), VIRTIO_SND_S_OK);
        assert_eq!(dev.params.sample_rate, 44_100);
        assert_eq!(dev.params.channels, 2);
    }

    #[test]
    fn stale_generation_completions_are_ignored_and_current_gen_completes() {
        let mem = GuestMemory::allocate_anonymous(RAM_BASE, HOST_PAGE_SIZE * 2).unwrap();
        let desc_ipa = RAM_BASE;
        let avail_ipa = RAM_BASE + 512;
        let used_ipa = RAM_BASE + 1024;
        let req_ipa = RAM_BASE + 2048;
        let resp_ipa = RAM_BASE + 2304;

        let mut dev = VirtioSnd::new();
        dev.advertise_idle();
        dev.queues[QUEUE_TX].num = 8;
        dev.queues[QUEUE_TX].desc_addr = desc_ipa;
        dev.queues[QUEUE_TX].driver_addr = avail_ipa;
        dev.queues[QUEUE_TX].device_addr = used_ipa;
        dev.queues[QUEUE_TX].ready = true;
        dev.stream_gen = 2;

        let chain = single_chain(3, (req_ipa, 16), (resp_ipa, 8));
        dev.in_flight_tx.insert(3, chain);

        // Stale generation completion must be ignored without completing the in-flight chain.
        dev.callback_state.push_completion(1, 3);
        assert!(!dev.drain_tx_completions(&mem).unwrap());
        assert!(dev.in_flight_tx.contains_key(&3));

        // Current generation completion must complete the chain and write VIRTIO_SND_S_OK.
        dev.callback_state.push_completion(2, 3);
        assert!(dev.drain_tx_completions(&mem).unwrap());
        assert!(dev.in_flight_tx.is_empty());

        let mut st = [0u8; 8];
        mem.read_at_ipa(resp_ipa, &mut st).unwrap();
        assert_eq!(read_u32(&st, 0), VIRTIO_SND_S_OK);
        assert_eq!(read_u32(&st, 4), 0);
    }

    #[test]
    fn rejects_duplicate_head_misaligned_pcm_and_short_writable_chain() {
        let mem = GuestMemory::allocate_anonymous(RAM_BASE, HOST_PAGE_SIZE * 2).unwrap();
        let req_ipa = RAM_BASE + 2048;
        let resp_ipa = RAM_BASE + 2304;
        let mut dev = VirtioSnd::new();
        dev.advertise_idle();
        dev.queues[QUEUE_TX].num = 8;
        dev.queues[QUEUE_TX].desc_addr = RAM_BASE;
        dev.queues[QUEUE_TX].driver_addr = RAM_BASE + 512;
        dev.queues[QUEUE_TX].device_addr = RAM_BASE + 1024;
        dev.queues[QUEUE_TX].ready = true;
        dev.callback_state.current_gen.store(2, Ordering::Release);
        dev.stream_gen = 2;

        // 1. Short writable buffer on PCM_INFO returns BAD_MSG cleanly instead of Err.
        let mut req = [0u8; 16];
        write_u32(&mut req, 0, VIRTIO_SND_R_PCM_INFO);
        write_u32(&mut req, 8, 1);
        write_u32(&mut req, 12, PCM_INFO_BYTES as u32);
        mem.write_dma_at_ipa(req_ipa, &req).unwrap();
        let short_chain = single_chain(0, (req_ipa, 16), (resp_ipa, 4));
        assert_eq!(dev.handle_control_chain(&mem, &short_chain).unwrap(), 4);
        let mut ctl_st = [0u8; 4];
        mem.read_at_ipa(resp_ipa, &mut ctl_st).unwrap();
        assert_eq!(read_u32(&ctl_st, 0), VIRTIO_SND_S_BAD_MSG);

        // 2. Duplicate in-flight head_index on TX returns BAD_MSG without overwriting.
        let existing = single_chain(3, (req_ipa, 16), (resp_ipa, 8));
        dev.in_flight_tx.insert(3, existing);
        let dup = single_chain(3, (req_ipa, 16), (resp_ipa + 32, 8));
        let _ = dev.handle_tx_chain(&mem, dup).unwrap();
        let mut pcm_st = [0u8; 8];
        mem.read_at_ipa(resp_ipa + 32, &mut pcm_st).unwrap();
        assert_eq!(read_u32(&pcm_st, 0), VIRTIO_SND_S_BAD_MSG);
        assert!(dev.in_flight_tx.contains_key(&3));

        // 3. Unaligned PCM payload (3 bytes instead of multiple of 4 for stereo S16) returns BAD_MSG.
        mem.write_dma_at_ipa(req_ipa, &[0, 0, 0, 0, 1, 2, 3])
            .unwrap();
        let bad_pcm = single_chain(4, (req_ipa, 7), (resp_ipa + 64, 8));
        let _ = dev.handle_tx_chain(&mem, bad_pcm).unwrap();
        mem.read_at_ipa(resp_ipa + 64, &mut pcm_st).unwrap();
        assert_eq!(read_u32(&pcm_st, 0), VIRTIO_SND_S_BAD_MSG);

        // 4. Ready queue ignores QueueNum and ring address writes.
        dev.write(0x030, 4, QUEUE_TX as u64);
        dev.write(0x038, 4, 4);
        dev.write(0x080, 4, RAM_BASE + 4096);
        assert_eq!(dev.queues[QUEUE_TX].num, 8);
        assert_eq!(dev.queues[QUEUE_TX].desc_addr, RAM_BASE);
    }
}

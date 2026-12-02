//! FFmpeg demuxing and decoding for the video player.
//!
//! Video is decoded on the GPU when possible (CUDA/VAAPI/Vulkan on Linux,
//! D3D11VA/DXVA2 on Windows). Each frame is then downloaded to system memory
//! as NV12 and handed to the renderer, which uploads it and converts it to
//! RGB in a shader. Audio is decoded, converted to interleaved f32 and pushed
//! into an [`AudioStream`], so it plays through the normal audio engine
//! (output + monitor device, volumes, stop-all).

use std::collections::VecDeque;
use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use ffmpeg::ffi;
use ffmpeg::format::Pixel;
use ffmpeg::software::{resampling, scaling};
use ffmpeg::{ChannelLayout, codec, decoder, frame, media};
use ffmpeg_next as ffmpeg;

use crate::audio::AudioStream;

/// Decoded frames the decoder may queue ahead of the renderer.
const QUEUE_FRAMES: usize = 12;
/// Upper bound while waiting for audio that lags far behind in the file.
const QUEUE_FRAMES_MAX: usize = 48;
/// Audio (seconds) the decoder keeps buffered ahead of playback.
const AUDIO_AHEAD: f64 = 0.5;
const AUDIO_AHEAD_MAX: f64 = 4.0;
/// Packets the hardware decoder gets to produce the first picture.
const HW_FIRST_FRAME_PACKETS: usize = 200;
/// Unplayed soundtrack beyond this is dropped: its output stopped playing
/// (the clock then runs on wall time), so it would only pile up in memory.
const AUDIO_DROP: f64 = 30.0;

/// A decoded picture in system memory: NV12, or YUV 4:2:0 planar.
pub struct VideoFrame {
    /// Presentation time in seconds since the start of playback.
    pub pts: f64,
    pub frame: frame::Video,
    /// How to turn the decoded picture upright (phone videos).
    pub orientation: Orientation,
}

/// Maps display coordinates to picture coordinates: `(u, v)` on screen
/// shows the picture at `swap ? (v, u) : (u, v)`, then mirrored per axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Orientation {
    pub swap: bool,
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Orientation {
    /// Derived like the `ffmpeg` tool's autorotate does it, from a display
    /// matrix (row-major 3x3, 16.16 fixed point).
    pub fn from_display_matrix(m: &[i32; 9]) -> Orientation {
        // SAFETY: reads 9 values from a valid matrix.
        let ccw = unsafe { ffi::av_display_rotation_get(m.as_ptr()) };
        let theta = if ccw.is_nan() {
            0.0
        } else {
            (-ccw).rem_euclid(360.0)
        };
        let near = |deg: f64| (theta - deg).abs() < 1.0 || (theta - deg - 360.0).abs() < 1.0;
        let o = |swap, flip_x, flip_y| Orientation {
            swap,
            flip_x,
            flip_y,
        };
        if near(90.0) {
            // "cclock_flip" (a plain transpose) when mirrored, else "clock".
            if m[3] > 0 {
                o(true, false, false)
            } else {
                o(true, false, true)
            }
        } else if near(180.0) {
            o(false, m[0] < 0, m[4] < 0)
        } else if near(270.0) {
            // "cclock", or "clock_flip" when mirrored.
            if m[3] < 0 {
                o(true, true, true)
            } else {
                o(true, true, false)
            }
        } else {
            Orientation::default()
        }
    }

    /// The display matrix stored with a stream, if any.
    fn of_stream(stream: &ffmpeg::format::stream::Stream) -> Orientation {
        // SAFETY: reading the stream's own side data; the matrix is 9 i32s.
        unsafe {
            let par = (*stream.as_ptr()).codecpar;
            let sd = ffi::av_packet_side_data_get(
                (*par).coded_side_data,
                (*par).nb_coded_side_data,
                ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            );
            if sd.is_null() || (*sd).size < 36 {
                return Orientation::default();
            }
            let m = &*((*sd).data as *const [i32; 9]);
            Orientation::from_display_matrix(m)
        }
    }
}

impl VideoFrame {
    pub fn is_nv12(&self) -> bool {
        self.frame.format() == Pixel::NV12
    }

    /// Whether the samples use the full 0–255 range (JPEG) instead of 16–235.
    pub fn full_range(&self) -> bool {
        self.frame.color_range() == ffmpeg::color::Range::JPEG
            || self.frame.format() == Pixel::YUVJ420P
    }

    /// Whether to use the BT.709 matrix (else BT.601).
    pub fn bt709(&self) -> bool {
        use ffmpeg::color::Space;
        match self.frame.color_space() {
            Space::BT709 => true,
            Space::BT470BG | Space::SMPTE170M | Space::FCC | Space::SMPTE240M => false,
            // Unspecified: HD content is almost always BT.709.
            _ => self.frame.height() >= 720,
        }
    }
}

// ---------------------------------------------------------------------------
// Hardware decoding
// ---------------------------------------------------------------------------

struct HwDevice {
    kind: ffi::AVHWDeviceType,
    ctx: *mut ffi::AVBufferRef,
    name: &'static str,
}

// SAFETY: hardware device contexts are reference counted and thread safe;
// we only ever hand out new references to it.
unsafe impl Send for HwDevice {}
unsafe impl Sync for HwDevice {}

#[cfg(target_os = "linux")]
const HW_CANDIDATES: &[(&str, ffi::AVHWDeviceType)] = &[
    // NVIDIA first: on other GPUs it fails right away (no libcuda).
    ("cuda", ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA),
    ("vaapi", ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI),
    ("vulkan", ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN),
];
#[cfg(windows)]
const HW_CANDIDATES: &[(&str, ffi::AVHWDeviceType)] = &[
    ("d3d11va", ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA),
    ("cuda", ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA),
    ("dxva2", ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_DXVA2),
];
#[cfg(not(any(target_os = "linux", windows)))]
const HW_CANDIDATES: &[(&str, ffi::AVHWDeviceType)] = &[];

/// The hardware decoding device, created once. `SOUNDBOARD_HWDEC` picks one
/// (`cuda`, `vaapi`, `vulkan`, `d3d11va`, `dxva2`) or turns it off (`none`).
fn hw_device() -> Option<&'static HwDevice> {
    static DEVICE: OnceLock<Option<HwDevice>> = OnceLock::new();
    DEVICE
        .get_or_init(|| {
            let wanted = std::env::var("SOUNDBOARD_HWDEC")
                .ok()
                .filter(|v| !v.is_empty() && v != "auto");
            if wanted.as_deref() == Some("none") {
                log::info!("hardware video decoding disabled (SOUNDBOARD_HWDEC=none)");
                return None;
            }
            for &(name, kind) in HW_CANDIDATES {
                if wanted.as_deref().is_some_and(|w| w != name) {
                    continue;
                }
                let mut ctx = std::ptr::null_mut();
                // SAFETY: plain FFI call; `ctx` receives a new reference on success.
                let ret = unsafe {
                    ffi::av_hwdevice_ctx_create(
                        &mut ctx,
                        kind,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        0,
                    )
                };
                if ret >= 0 {
                    log::info!("hardware video decoding: {name}");
                    return Some(HwDevice { kind, ctx, name });
                }
                log::info!(
                    "hardware video decoding: {name} unavailable ({})",
                    ffmpeg::Error::from(ret)
                );
            }
            log::warn!("no hardware video decoder available, decoding on the CPU");
            None
        })
        .as_ref()
}

/// The pixel format `codec` produces on `device`, if it supports it.
fn hw_pix_fmt(codec: &ffmpeg::Codec, device: &HwDevice) -> Option<ffi::AVPixelFormat> {
    for i in 0.. {
        // SAFETY: returns NULL past the last config.
        let cfg = unsafe { ffi::avcodec_get_hw_config(codec.as_ptr(), i) };
        if cfg.is_null() {
            return None;
        }
        // SAFETY: non-null config owned by the codec.
        let cfg = unsafe { &*cfg };
        if cfg.methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
            && cfg.device_type == device.kind
        {
            return Some(cfg.pix_fmt);
        }
    }
    None
}

/// Chooses the hardware format stored in `opaque` if offered, otherwise the
/// first software format (FFmpeg also lands here when the hardware decoder
/// can't handle the stream, e.g. an unsupported profile).
unsafe extern "C" fn get_format(
    ctx: *mut ffi::AVCodecContext,
    fmts: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: called by FFmpeg with a valid context and a NONE-terminated list.
    unsafe {
        let wanted = (*ctx).opaque as usize as i32;
        let mut p = fmts;
        while *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p as i32 == wanted {
                return *p;
            }
            p = p.add(1);
        }
        let mut p = fmts;
        while *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            let desc = ffi::av_pix_fmt_desc_get(*p);
            if !desc.is_null() && (*desc).flags & ffi::AV_PIX_FMT_FLAG_HWACCEL as u64 == 0 {
                log::warn!(
                    "hardware decoding not possible for this video, using {}",
                    CStr::from_ptr((*desc).name).to_string_lossy()
                );
                return *p;
            }
            p = p.add(1);
        }
        ffi::AVPixelFormat::AV_PIX_FMT_NONE
    }
}

/// The decoder for `id`, with the hardware format to use if any. FFmpeg's
/// default can be a software-only library (libdav1d for AV1) while its own
/// decoder of the same name supports the hardware: prefer that one then.
fn pick_decoder(
    id: codec::Id,
    allow_hw: bool,
) -> anyhow::Result<(
    ffmpeg::Codec,
    Option<(&'static HwDevice, ffi::AVPixelFormat)>,
)> {
    let default = decoder::find(id).ok_or_else(|| anyhow!("no decoder for {id:?}"))?;
    let Some(dev) = hw_device().filter(|_| allow_hw) else {
        return Ok((default, None));
    };
    if let Some(fmt) = hw_pix_fmt(&default, dev) {
        return Ok((default, Some((dev, fmt))));
    }
    // SAFETY: returns a static string for any id.
    let name = unsafe { CStr::from_ptr(ffi::avcodec_get_name(id.into())) };
    let native = decoder::find_by_name(&name.to_string_lossy());
    if let Some(native) = native
        && let Some(fmt) = hw_pix_fmt(&native, dev)
    {
        return Ok((native, Some((dev, fmt))));
    }
    Ok((default, None))
}

fn open_video_decoder(
    stream: &ffmpeg::format::stream::Stream,
    allow_hw: bool,
) -> anyhow::Result<(decoder::Video, Option<&'static str>)> {
    let mut ctx = codec::context::Context::from_parameters(stream.parameters())?;
    let (codec, hw) = pick_decoder(ctx.id(), allow_hw)?;
    match hw {
        Some((dev, fmt)) => {
            // SAFETY: the context isn't opened yet; it takes its own device reference.
            unsafe {
                let raw = ctx.as_mut_ptr();
                (*raw).hw_device_ctx = ffi::av_buffer_ref(dev.ctx);
                (*raw).opaque = fmt as i32 as usize as *mut c_void;
                (*raw).get_format = Some(get_format);
            }
            // Frame threading adds latency and buys nothing on the GPU.
            ctx.set_threading(codec::threading::Config {
                kind: codec::threading::Type::Slice,
                count: 1,
            });
        }
        // A few threads are plenty for clips; every thread holds its own
        // frame buffers, which adds up with several preloaded videos.
        None => ctx.set_threading(codec::threading::Config {
            kind: codec::threading::Type::Frame,
            count: std::thread::available_parallelism().map_or(2, |n| n.get().min(4)),
        }),
    }
    let dec = ctx.decoder().open_as(codec)?.video()?;
    Ok((dec, hw.map(|(d, _)| d.name)))
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

struct AudioDec {
    index: usize,
    dec: decoder::Audio,
    resampler: Option<(resampling::Context, (ffmpeg::format::Sample, u16, u32))>,
    channels: u16,
    rate: u32,
    /// Samples to drop (negative) or silence to insert (positive) before the
    /// first decoded sample, so audio lines up with the first video frame.
    align: i64,
    /// `align` at the start of the file, restored on every loop.
    start_align: i64,
}

/// An opened file with decoders, positioned so the first video frame is
/// already decoded. Built ahead of time for preloaded videos.
pub struct Prepared {
    pub path: PathBuf,
    pub hw: Option<&'static str>,
    input: ffmpeg::format::context::Input,
    video_index: usize,
    video_tb: f64,
    /// Nominal frame duration (seconds), for frames without a usable pts.
    frame_dur: f64,
    /// Video start time in stream seconds; pts are reported relative to it.
    origin: f64,
    orientation: Orientation,
    vdec: decoder::Video,
    audio: Option<AudioDec>,
    scaler: Option<(scaling::Context, (Pixel, u32, u32))>,
    frames: VecDeque<VideoFrame>,
    samples: Vec<f32>,
    /// Added to pts (seconds) after each loop.
    loop_base: f64,
    /// End of the last video frame in this iteration (relative seconds).
    video_end: f64,
    /// Audio samples pushed in total (for loop alignment).
    samples_out: u64,
    /// `samples_out` when the current loop iteration started.
    iteration_start: u64,
    eof: bool,
}

// SAFETY: a `Prepared` is only ever used by one thread at a time; it is
// moved from the preload thread to the renderer and on to a decoder thread.
// (The swscale context lacks a `Send` impl, though it has no thread affinity.)
unsafe impl Send for Prepared {}

impl Prepared {
    pub fn open(path: &Path) -> anyhow::Result<Prepared> {
        match Self::open_with(path, true) {
            Err(e) if hw_device().is_some() => {
                // E.g. a GPU without AV1 decoding, where FFmpeg's AV1
                // decoder has no software fallback of its own.
                log::warn!("{e:#}; retrying with software decoding");
                Self::open_with(path, false)
            }
            r => r,
        }
    }

    fn open_with(path: &Path, allow_hw: bool) -> anyhow::Result<Prepared> {
        let input =
            ffmpeg::format::input(path).with_context(|| format!("opening {}", path.display()))?;
        let vstream = input
            .streams()
            .best(media::Type::Video)
            .ok_or_else(|| anyhow!("{} has no video stream", path.display()))?;
        let video_index = vstream.index();
        let video_tb = f64::from(vstream.time_base());
        let rate = vstream.avg_frame_rate();
        let frame_dur = if rate.numerator() > 0 && rate.denominator() > 0 {
            1.0 / f64::from(rate)
        } else {
            1.0 / 30.0
        };
        let orientation = Orientation::of_stream(&vstream);
        let origin = match vstream.start_time() {
            ffi::AV_NOPTS_VALUE => 0.0,
            t => t as f64 * video_tb,
        };
        let (vdec, hw) = open_video_decoder(&vstream, allow_hw)
            .with_context(|| format!("video decoder for {}", path.display()))?;

        let audio = match input.streams().best(media::Type::Audio) {
            None => None,
            Some(st) => {
                let start = match st.start_time() {
                    ffi::AV_NOPTS_VALUE => origin,
                    t => t as f64 * f64::from(st.time_base()),
                };
                let opened = codec::context::Context::from_parameters(st.parameters())
                    .and_then(|c| c.decoder().audio());
                match opened {
                    Ok(dec) => {
                        let channels = dec.channels().clamp(1, 2);
                        let rate = dec.rate().max(1);
                        // Keep whole sample frames when aligning.
                        let align =
                            ((start - origin) * rate as f64).round() as i64 * channels as i64;
                        Some(AudioDec {
                            index: st.index(),
                            dec,
                            resampler: None,
                            channels,
                            rate,
                            align,
                            start_align: align,
                        })
                    }
                    Err(e) => {
                        log::warn!("{}: cannot decode audio: {e}", path.display());
                        None
                    }
                }
            }
        };

        let mut p = Prepared {
            path: path.to_path_buf(),
            hw,
            input,
            video_index,
            video_tb,
            frame_dur,
            origin,
            orientation,
            vdec,
            audio,
            scaler: None,
            frames: VecDeque::new(),
            samples: Vec::new(),
            loop_base: 0.0,
            video_end: 0.0,
            samples_out: 0,
            iteration_start: 0,
            eof: false,
        };
        let mut packets = 0;
        while p.frames.is_empty() && !p.eof {
            p.step(false)?;
            packets += 1;
            // A hardware decoder that can't handle the stream fails on every
            // packet; don't read the whole file before falling back.
            if p.hw.is_some() && packets > HW_FIRST_FRAME_PACKETS {
                bail!("{}: hardware decoder produced no picture", path.display());
            }
        }
        if p.frames.is_empty() {
            bail!("{}: no video frames could be decoded", path.display());
        }
        Ok(p)
    }

    /// The audio format, if the file has a decodable audio track.
    pub fn audio_format(&self) -> Option<(u16, u32)> {
        self.audio.as_ref().map(|a| (a.channels, a.rate))
    }

    /// Reads and decodes one packet (or handles the end of the file).
    fn step(&mut self, looped: bool) -> anyhow::Result<()> {
        let mut packet = ffmpeg::Packet::empty();
        match packet.read(&mut self.input) {
            Ok(()) => {
                let index = packet.stream();
                if index == self.video_index {
                    // Errors on single packets (corrupt data) are not fatal.
                    if let Err(e) = self.vdec.send_packet(&packet) {
                        log::debug!("video packet: {e}");
                    }
                    self.receive_video()?;
                } else if let Some(a) = &mut self.audio
                    && a.index == index
                {
                    if let Err(e) = a.dec.send_packet(&packet) {
                        log::debug!("audio packet: {e}");
                    }
                    self.receive_audio()?;
                }
                Ok(())
            }
            Err(ffmpeg::Error::Eof) => {
                let _ = self.vdec.send_eof();
                self.receive_video()?;
                if let Some(a) = &mut self.audio {
                    let _ = a.dec.send_eof();
                    self.receive_audio()?;
                }
                if looped {
                    self.rewind()
                } else {
                    self.eof = true;
                    Ok(())
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    fn rewind(&mut self) -> anyhow::Result<()> {
        self.input.seek(0, ..0)?;
        self.vdec.flush();
        match &mut self.audio {
            Some(a) => {
                a.dec.flush();
                a.align = a.start_align;
                // An iteration lasts as long as its longer track: pad the
                // audio with silence to the end of the video, so the next
                // iteration starts on both at the same time.
                let ch = a.channels as u64;
                let video = (self.video_end * a.rate as f64).ceil() as u64 * ch;
                let audio = self.samples_out - self.iteration_start;
                if video > audio {
                    let pad = (video - audio) as usize;
                    self.samples.extend(std::iter::repeat_n(0.0, pad));
                    self.samples_out += pad as u64;
                }
                self.iteration_start = self.samples_out;
                // The audio clock decides when the next iteration starts.
                self.loop_base = self.samples_out as f64 / (a.rate as f64 * ch as f64);
            }
            None => self.loop_base += self.video_end,
        }
        self.video_end = 0.0;
        Ok(())
    }

    fn receive_video(&mut self) -> anyhow::Result<()> {
        loop {
            let mut decoded = frame::Video::empty();
            if self.vdec.receive_frame(&mut decoded).is_err() {
                return Ok(());
            }
            let pts = decoded.timestamp().or(decoded.pts());
            // SAFETY: reading a plain field of a valid frame.
            let on_gpu = unsafe { !(*decoded.as_ptr()).hw_frames_ctx.is_null() };
            if !on_gpu {
                self.hw = None; // the hardware decoder declined this stream
            }
            let mut sw = download(decoded)?;
            if !matches!(sw.format(), Pixel::NV12 | Pixel::YUV420P | Pixel::YUVJ420P) {
                sw = self.convert_to_nv12(&sw)?;
            }
            let rel = pts.map_or(self.video_end, |t| t as f64 * self.video_tb - self.origin);
            self.video_end = self.video_end.max(rel + self.frame_dur);
            self.frames.push_back(VideoFrame {
                pts: self.loop_base + rel,
                frame: sw,
                orientation: self.orientation,
            });
        }
    }

    fn convert_to_nv12(&mut self, src: &frame::Video) -> anyhow::Result<frame::Video> {
        let key = (src.format(), src.width(), src.height());
        if self.scaler.as_ref().is_none_or(|(_, k)| *k != key) {
            let ctx = scaling::Context::get(
                key.0,
                key.1,
                key.2,
                Pixel::NV12,
                key.1,
                key.2,
                scaling::Flags::BILINEAR,
            )?;
            self.scaler = Some((ctx, key));
        }
        let mut out = frame::Video::empty();
        self.scaler.as_mut().unwrap().0.run(src, &mut out)?;
        out.set_color_space(src.color_space());
        out.set_color_range(src.color_range());
        Ok(out)
    }

    fn receive_audio(&mut self) -> anyhow::Result<()> {
        let Some(a) = &mut self.audio else {
            return Ok(());
        };
        loop {
            let mut decoded = frame::Audio::empty();
            if a.dec.receive_frame(&mut decoded).is_err() {
                return Ok(());
            }
            if decoded.samples() == 0 {
                continue;
            }
            // An unspecified layout (e.g. PCM in AVI) is replaced by the
            // default one inside swresample, which then rejects every frame
            // as changed input: use the default layout up front.
            // SAFETY: reading a plain field of a valid frame.
            let unspec = unsafe {
                (*decoded.as_ptr()).ch_layout.order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
            };
            let src_layout =
                if !unspec && decoded.channel_layout().channels() == decoded.channels() as i32 {
                    decoded.channel_layout()
                } else {
                    ChannelLayout::default(decoded.channels() as i32)
                };
            decoded.set_channel_layout(src_layout);
            let key = (decoded.format(), decoded.channels(), decoded.rate());
            if a.resampler.as_ref().is_none_or(|(_, k)| *k != key) {
                let ctx = resampling::Context::get(
                    decoded.format(),
                    src_layout,
                    decoded.rate(),
                    ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                    ChannelLayout::default(a.channels as i32),
                    a.rate,
                )?;
                a.resampler = Some((ctx, key));
            }
            let mut out = frame::Audio::empty();
            a.resampler.as_mut().unwrap().0.run(&decoded, &mut out)?;
            let n = out.samples() * a.channels as usize;
            // SAFETY: packed f32 output; plane 0 holds `n` interleaved samples.
            let data: &[f32] =
                unsafe { std::slice::from_raw_parts(out.data(0).as_ptr().cast(), n) };
            let mut data = data;
            if a.align < 0 {
                let drop = (-a.align as usize).min(data.len());
                data = &data[drop..];
                a.align += drop as i64;
            } else if a.align > 0 {
                self.samples
                    .extend(std::iter::repeat_n(0.0, a.align as usize));
                self.samples_out += a.align as u64;
                a.align = 0;
            }
            self.samples.extend_from_slice(data);
            self.samples_out += data.len() as u64;
        }
    }
}

/// Copies a hardware frame to system memory (no-op for software frames).
fn download(hw: frame::Video) -> anyhow::Result<frame::Video> {
    // SAFETY: `hw_frames_ctx` is only set on frames living in GPU memory.
    if unsafe { (*hw.as_ptr()).hw_frames_ctx.is_null() } {
        return Ok(hw);
    }
    let mut sw = frame::Video::empty();
    // SAFETY: both frames are valid; FFmpeg allocates `sw`'s buffers.
    unsafe {
        let ret = ffi::av_hwframe_transfer_data(sw.as_mut_ptr(), hw.as_ptr(), 0);
        if ret < 0 {
            bail!("copying frame from GPU: {}", ffmpeg::Error::from(ret));
        }
        ffi::av_frame_copy_props(sw.as_mut_ptr(), hw.as_ptr());
    }
    Ok(sw)
}

pub fn init() {
    if let Err(e) = ffmpeg::init() {
        log::error!("FFmpeg init failed: {e}");
    }
    // FFmpeg is chatty; only show real problems.
    ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Error);
}

// ---------------------------------------------------------------------------
// Playback thread
// ---------------------------------------------------------------------------

/// Frames handed from the decoder thread to the renderer.
#[derive(Default)]
pub struct FrameQueue {
    state: Mutex<QueueState>,
    cond: Condvar,
    stop: AtomicBool,
}

#[derive(Default)]
struct QueueState {
    frames: VecDeque<VideoFrame>,
    eof: bool,
    error: Option<String>,
}

impl FrameQueue {
    /// Returns the frame to show at `clock`, dropping late ones. `None` if
    /// the current frame should stay.
    pub fn take_due(&self, clock: f64) -> Option<VideoFrame> {
        let mut st = self.state.lock().unwrap();
        let mut due = None;
        while st.frames.front().is_some_and(|f| f.pts <= clock) {
            due = st.frames.pop_front();
        }
        if due.is_some() {
            self.cond.notify_all();
        }
        due
    }

    /// Takes the first frame regardless of time (to show before starting).
    pub fn take_first(&self) -> Option<VideoFrame> {
        let f = self.state.lock().unwrap().frames.pop_front();
        self.cond.notify_all();
        f
    }

    pub fn has_frames(&self) -> bool {
        !self.state.lock().unwrap().frames.is_empty()
    }

    /// True once the decoder finished and every frame was taken.
    pub fn finished(&self) -> bool {
        let st = self.state.lock().unwrap();
        st.eof && st.frames.is_empty()
    }

    pub fn take_error(&self) -> Option<String> {
        self.state.lock().unwrap().error.take()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.cond.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Ends the queue with an error (nothing more will come).
    pub fn fail(&self, error: String) {
        let mut st = self.state.lock().unwrap();
        st.error = Some(error);
        st.eof = true;
    }
}

/// Decodes `p` into `queue` and `audio` until the end (or forever when
/// looped), or until the queue is stopped.
pub fn run(mut p: Prepared, queue: Arc<FrameQueue>, audio: Option<AudioStream>, looped: bool) {
    let flush = |p: &mut Prepared| {
        if !p.frames.is_empty() {
            queue
                .state
                .lock()
                .unwrap()
                .frames
                .extend(p.frames.drain(..));
        }
        if let Some(a) = &audio
            && !p.samples.is_empty()
        {
            let samples = std::mem::take(&mut p.samples);
            if a.buffered() < AUDIO_DROP {
                a.push(samples);
            }
        }
    };
    flush(&mut p);

    while !queue.is_stopped() {
        // Back-pressure: wait while enough is buffered. Keep decoding past
        // the frame limit if audio runs dry (audio far behind in the file).
        {
            let mut st = queue.state.lock().unwrap();
            loop {
                if queue.is_stopped() {
                    return;
                }
                let n = st.frames.len();
                let buffered = audio.as_ref().map_or(f64::INFINITY, AudioStream::buffered);
                let full = (n >= QUEUE_FRAMES && buffered >= AUDIO_AHEAD)
                    || n >= QUEUE_FRAMES_MAX
                    || (n > 0 && buffered >= AUDIO_AHEAD_MAX);
                if !full {
                    break;
                }
                st = queue
                    .cond
                    .wait_timeout(st, Duration::from_millis(20))
                    .unwrap()
                    .0;
            }
        }
        if let Err(e) = p.step(looped) {
            log::error!("{}: {e:#}", p.path.display());
            queue.state.lock().unwrap().error = Some(format!("{e:#}"));
            p.eof = true;
        }
        flush(&mut p);
        if p.eof {
            if let Some(a) = &audio {
                a.finish();
            }
            queue.state.lock().unwrap().eof = true;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Orientation, ffi};

    fn matrix(ccw: f64, hflip: bool) -> [i32; 9] {
        let mut m = [0i32; 9];
        // SAFETY: writes 9 values into a local matrix.
        unsafe {
            // `set` takes a clockwise angle, `get` returns a counter-clockwise one.
            ffi::av_display_rotation_set(m.as_mut_ptr(), -ccw);
            ffi::av_display_matrix_flip(m.as_mut_ptr(), hflip as i32, 0);
        }
        m
    }

    fn o(swap: bool, flip_x: bool, flip_y: bool) -> Orientation {
        Orientation {
            swap,
            flip_x,
            flip_y,
        }
    }

    #[test]
    fn rotations() {
        // Phones store portrait video as "rotate 90° clockwise to display",
        // i.e. a counter-clockwise matrix angle of -90.
        assert_eq!(
            Orientation::from_display_matrix(&matrix(0.0, false)),
            o(false, false, false)
        );
        assert_eq!(
            Orientation::from_display_matrix(&matrix(-90.0, false)),
            o(true, false, true)
        );
        assert_eq!(
            Orientation::from_display_matrix(&matrix(90.0, false)),
            o(true, true, false)
        );
        assert_eq!(
            Orientation::from_display_matrix(&matrix(180.0, false)),
            o(false, true, true)
        );
    }
}

/// Decodes every file in `$SOUNDBOARD_TEST_MEDIA` and prints a report:
///
///   SOUNDBOARD_TEST_MEDIA=/path/to/clips cargo test --manifest-path \
///     src-tauri/Cargo.toml media_matrix -- --ignored --nocapture
///
/// Set `SOUNDBOARD_HWDEC` to test a particular (or no) hardware decoder.
#[cfg(test)]
mod media_matrix {
    use super::{Prepared, ffmpeg};

    struct Report {
        hw: &'static str,
        frames: usize,
        video_secs: f64,
        audio_secs: Option<f64>,
        problems: Vec<String>,
    }

    fn decode(path: &std::path::Path, looped: bool) -> anyhow::Result<Report> {
        let mut p = Prepared::open(path)?;
        let fmt = p.audio_format();
        let mut r = Report {
            hw: "",
            frames: 0,
            video_secs: 0.0,
            audio_secs: None,
            problems: vec![],
        };
        let mut last = f64::NEG_INFINITY;
        let mut samples = 0usize;
        let mut loops = 0;
        let mut base = p.loop_base;
        loop {
            for f in p.frames.drain(..) {
                if f.pts <= last {
                    r.problems
                        .push(format!("pts {:.3} after {:.3}", f.pts, last));
                }
                last = f.pts;
                r.frames += 1;
            }
            samples += std::mem::take(&mut p.samples).len();
            if p.eof || loops == 2 {
                break;
            }
            if r.frames > 100_000 {
                anyhow::bail!("runaway decode");
            }
            p.step(looped)?;
            if p.loop_base != base {
                base = p.loop_base;
                loops += 1;
            }
        }
        r.hw = p.hw.unwrap_or("cpu");
        r.video_secs = last.max(0.0) + p.frame_dur;
        r.audio_secs = fmt.map(|(ch, rate)| samples as f64 / (ch as f64 * rate as f64));
        r.problems.truncate(3);
        Ok(r)
    }

    #[test]
    #[ignore]
    fn media_matrix() {
        super::init();
        let _ = &ffmpeg::init;
        let dir = std::env::var("SOUNDBOARD_TEST_MEDIA").expect("SOUNDBOARD_TEST_MEDIA");
        let mut paths: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            for looped in [false, true] {
                let mode = if looped { "loop" } else { "once" };
                match std::panic::catch_unwind(|| decode(&path, looped)) {
                    Ok(Ok(r)) => println!(
                        "MATRIX {name:20} {mode} {:7} {:5} frames  video {:6.2}s  audio {:>7}  {}",
                        r.hw,
                        r.frames,
                        r.video_secs,
                        r.audio_secs.map_or("-".into(), |a| format!("{a:.2}s")),
                        r.problems.join("; ")
                    ),
                    Ok(Err(e)) => println!("MATRIX {name:20} {mode} ERROR {e:#}"),
                    Err(_) => println!("MATRIX {name:20} {mode} PANIC"),
                }
            }
        }
    }
}

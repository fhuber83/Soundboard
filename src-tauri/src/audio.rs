//! Audio engine: a dedicated thread owns the output streams (they are not
//! `Send` on every platform) and receives commands over a channel.
//!
//! Every sound is played on the main output and, optionally, mirrored to a
//! "monitor" output so you can hear what you're sending to a virtual mic.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::num::NonZero;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use rodio::buffer::SamplesBuffer;
use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use serde::Serialize;

use crate::config::PlayMode;
use crate::core::{Event, Events};

pub enum AudioCmd {
    Play {
        id: String,
        path: PathBuf,
        volume: f32,
        mode: PlayMode,
        looped: bool,
    },
    /// Plays live PCM produced elsewhere (a video's soundtrack) on every
    /// output, like a sound button.
    PlayStream {
        id: String,
        volume: f32,
        stream: AudioStream,
    },
    StopAll,
    /// The set of files to keep decoded in memory. Files not listed are
    /// evicted; new ones are decoded on a background thread.
    SetCached(Vec<PathBuf>),
    /// Internal: a background decode finished.
    Loaded {
        path: PathBuf,
        result: Result<SamplesBuffer, String>,
    },
    Configure {
        output: Option<String>,
        monitor: Option<String>,
        master: f32,
        monitor_volume: f32,
    },
}

#[expect(dead_code, reason = "used by the settings/editor UI (egui phase 3)")]
#[derive(Serialize, Clone)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
}

#[expect(dead_code, reason = "used by the settings/editor UI (egui phase 3)")]
/// Lists output devices of the default host (PulseAudio/PipeWire on Linux
/// when available, otherwise ALSA; WASAPI on Windows).
pub fn list_devices() -> Vec<AudioDevice> {
    let host = rodio::cpal::default_host();
    let Ok(devices) = host.output_devices() else {
        return vec![];
    };
    devices
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let name = d
                .description()
                .map(|desc| desc.name().to_string())
                .unwrap_or_else(|_| d.to_string());
            Some(AudioDevice { id, name })
        })
        .collect()
}

fn open_output(device_id: Option<&str>) -> anyhow::Result<MixerDeviceSink> {
    let mut sink = match device_id {
        None => DeviceSinkBuilder::open_default_sink()?,
        Some(id) => {
            let host = rodio::cpal::default_host();
            let parsed = id
                .parse()
                .map_err(|e| anyhow!("invalid device id {id}: {e}"))?;
            let device = host
                .device_by_id(&parsed)
                .with_context(|| format!("audio device {id} not found"))?;
            DeviceSinkBuilder::from_device(device)?.open_sink_or_fallback()?
        }
    };
    sink.log_on_drop(false);
    Ok(sink)
}

struct Output {
    sink: MixerDeviceSink,
    gain: f32,
}

struct Instance {
    id: String,
    base_volume: f32,
    /// One player per output, index-aligned with `Engine::outputs`.
    players: Vec<Player>,
}

impl Instance {
    fn finished(&self) -> bool {
        self.players.iter().all(Player::empty)
    }
    fn stop(&self) {
        self.players.iter().for_each(Player::stop);
    }
}

fn open_decoder(path: &std::path::Path) -> anyhow::Result<Decoder<std::io::BufReader<File>>> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Decoder::try_from(f).with_context(|| format!("decoding {}", path.display()))
}

struct Engine {
    events: Events,
    tx: Sender<AudioCmd>,
    /// Fully decoded files; cloning a `SamplesBuffer` only bumps an `Arc`.
    cache: HashMap<PathBuf, SamplesBuffer>,
    /// Files that should be cached (loaded or still loading).
    wanted: HashSet<PathBuf>,
    loading: HashSet<PathBuf>,
    outputs: Vec<Output>,
    master: f32,
    playing: Vec<Instance>,
    last_reported: BTreeSet<String>,
}

impl Engine {
    fn error(&self, msg: impl Into<String>) {
        self.events.error(msg);
    }

    fn configure(
        &mut self,
        output: Option<String>,
        monitor: Option<String>,
        master: f32,
        monitor_volume: f32,
    ) {
        self.master = master;
        // Stop everything: players are bound to the old mixers.
        self.playing.iter().for_each(Instance::stop);
        self.playing.clear();
        self.outputs.clear();

        match open_output(output.as_deref()) {
            Ok(sink) => self.outputs.push(Output { sink, gain: 1.0 }),
            Err(e) => {
                self.error(format!(
                    "Could not open output device: {e:#}. Falling back to default."
                ));
                match open_output(None) {
                    Ok(sink) => self.outputs.push(Output { sink, gain: 1.0 }),
                    Err(e) => self.error(format!("Could not open default audio device: {e:#}")),
                }
            }
        }
        if let Some(mon) = monitor.filter(|m| Some(m) != output.as_ref()) {
            match open_output(Some(&mon)) {
                Ok(sink) => self.outputs.push(Output {
                    sink,
                    gain: monitor_volume,
                }),
                Err(e) => self.error(format!("Could not open monitor device: {e:#}")),
            }
        }
    }

    fn play(&mut self, id: String, path: PathBuf, volume: f32, mode: PlayMode, looped: bool) {
        let running = self.playing.iter().any(|i| i.id == id && !i.finished());
        match mode {
            PlayMode::Overlap => {}
            PlayMode::Restart => self.stop_id(&id),
            PlayMode::Toggle if running => {
                self.stop_id(&id);
                return;
            }
            PlayMode::Toggle => {}
        }

        let cached = self.cache.get(&path);
        let mut players = Vec::with_capacity(self.outputs.len());
        for out in &self.outputs {
            let player = Player::connect_new(out.sink.mixer());
            player.set_volume(volume * self.master * out.gain);
            if let Some(buf) = cached {
                append(&player, buf.clone(), looped);
            } else {
                // Each output needs its own decoder.
                match open_decoder(&path) {
                    Ok(d) => append(&player, d, looped),
                    Err(e) => {
                        self.error(format!("{e:#}"));
                        return;
                    }
                }
            }
            players.push(player);
        }
        self.playing.push(Instance {
            id,
            base_volume: volume,
            players,
        });
    }

    fn play_stream(&mut self, id: String, volume: f32, stream: AudioStream) {
        let players: Vec<Player> = self
            .outputs
            .iter()
            .enumerate()
            .map(|(i, out)| {
                let player = Player::connect_new(out.sink.mixer());
                player.set_volume(volume * self.master * out.gain);
                player.append(stream.reader(i));
                player
            })
            .collect();
        stream.attached(players.len());
        self.playing.push(Instance {
            id,
            base_volume: volume,
            players,
        });
    }

    fn set_cached(&mut self, paths: Vec<PathBuf>) {
        self.wanted = paths.into_iter().collect();
        self.cache.retain(|p, _| self.wanted.contains(p));
        let new: Vec<PathBuf> = self
            .wanted
            .iter()
            .filter(|p| !self.cache.contains_key(*p) && !self.loading.contains(*p))
            .cloned()
            .collect();
        if new.is_empty() {
            return;
        }
        self.loading.extend(new.iter().cloned());
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("audio-cache".into())
            .spawn(move || {
                for path in new {
                    let result = open_decoder(&path)
                        .map(|d| d.record())
                        .map_err(|e| format!("{e:#}"));
                    if tx.send(AudioCmd::Loaded { path, result }).is_err() {
                        break;
                    }
                }
            });
        if let Err(e) = spawned {
            self.loading.clear();
            self.error(format!("Could not start audio cache loader: {e}"));
        }
    }

    fn loaded(&mut self, path: PathBuf, result: Result<SamplesBuffer, String>) {
        self.loading.remove(&path);
        if !self.wanted.contains(&path) {
            return; // evicted while loading
        }
        match result {
            Ok(buf) => {
                let bytes = buf.len() * std::mem::size_of::<rodio::Sample>();
                log::info!(
                    "cached {} ({:.1} MiB, total {:.1} MiB)",
                    path.display(),
                    bytes as f64 / 1048576.0,
                    (self.cache_bytes() + bytes) as f64 / 1048576.0
                );
                self.cache.insert(path, buf);
            }
            Err(e) => self.error(format!("Could not cache audio: {e}")),
        }
    }

    fn cache_bytes(&self) -> usize {
        self.cache
            .values()
            .map(|b| b.len() * std::mem::size_of::<rodio::Sample>())
            .sum()
    }

    fn stop_id(&mut self, id: &str) {
        self.playing.retain(|i| {
            if i.id == id {
                i.stop();
                false
            } else {
                true
            }
        });
    }

    fn report(&mut self) {
        self.playing.retain(|i| !i.finished());
        let now: BTreeSet<String> = self.playing.iter().map(|i| i.id.clone()).collect();
        if now != self.last_reported {
            self.events
                .send(Event::AudioPlaying(now.iter().cloned().collect()));
            self.last_reported = now;
        }
    }

    fn set_master(&mut self, master: f32) {
        self.master = master;
        for inst in &self.playing {
            for (player, out) in inst.players.iter().zip(&self.outputs) {
                player.set_volume(inst.base_volume * master * out.gain);
            }
        }
    }
}

fn append<S: Source + Send + 'static>(player: &Player, source: S, looped: bool) {
    if looped {
        player.append(source.repeat_infinite());
    } else {
        player.append(source);
    }
}

pub fn spawn(events: Events) -> Sender<AudioCmd> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let tx2 = tx.clone();
    std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || run(events, tx2, rx))
        .expect("spawning audio thread");
    tx
}

fn run(events: Events, tx: Sender<AudioCmd>, rx: Receiver<AudioCmd>) {
    let mut engine = Engine {
        events,
        tx,
        cache: HashMap::new(),
        wanted: HashSet::new(),
        loading: HashSet::new(),
        outputs: Vec::new(),
        master: 1.0,
        playing: Vec::new(),
        last_reported: BTreeSet::new(),
    };
    // Remember the last device config so pure volume changes don't reopen devices.
    let mut current_devices: Option<(Option<String>, Option<String>, u32)> = None;

    loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(AudioCmd::Play {
                id,
                path,
                volume,
                mode,
                looped,
            }) => engine.play(id, path, volume, mode, looped),
            Ok(AudioCmd::PlayStream { id, volume, stream }) => {
                engine.play_stream(id, volume, stream)
            }
            Ok(AudioCmd::SetCached(paths)) => engine.set_cached(paths),
            Ok(AudioCmd::Loaded { path, result }) => engine.loaded(path, result),
            Ok(AudioCmd::StopAll) => {
                engine.playing.iter().for_each(Instance::stop);
                engine.playing.clear();
            }
            Ok(AudioCmd::Configure {
                output,
                monitor,
                master,
                monitor_volume,
            }) => {
                let key = (output.clone(), monitor.clone(), monitor_volume.to_bits());
                if current_devices.as_ref() == Some(&key) {
                    engine.set_master(master);
                } else {
                    engine.configure(output, monitor, master, monitor_volume);
                    current_devices = Some(key);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        engine.report();
    }
}

// ---------------------------------------------------------------------------
// Live streams (video soundtracks)
// ---------------------------------------------------------------------------

/// Interleaved f32 PCM pushed by a producer thread and played on every
/// output. Output 0 is the primary one: the samples it has played are the
/// stream's clock, which the video renderer syncs to.
///
/// Readers output silence until [`AudioStream::start`] is called, so sound
/// and the first video frame start together.
#[derive(Clone)]
pub struct AudioStream {
    shared: Arc<StreamShared>,
}

struct StreamShared {
    channels: NonZero<u16>,
    rate: NonZero<u32>,
    state: Mutex<StreamState>,
    /// Samples (not frames) the primary output has played.
    played: AtomicU64,
    started: AtomicBool,
    stopped: AtomicBool,
    /// Number of outputs the engine attached; `None` until it did.
    outputs: Mutex<Option<usize>>,
}

#[derive(Default)]
struct StreamState {
    chunks: std::collections::VecDeque<Arc<[f32]>>,
    /// Sample index of `chunks[0][0]`.
    base: u64,
    /// Sample index one past the last pushed sample.
    end: u64,
    /// Read position per output.
    readers: Vec<u64>,
    eof: bool,
}

/// How far a slow (monitor) output may lag before it skips ahead.
const MAX_LAG_SECS: u64 = 3;

impl AudioStream {
    pub fn new(channels: u16, rate: u32) -> Self {
        AudioStream {
            shared: Arc::new(StreamShared {
                channels: NonZero::new(channels.max(1)).unwrap(),
                rate: NonZero::new(rate.max(1)).unwrap(),
                state: Mutex::new(StreamState::default()),
                played: AtomicU64::new(0),
                started: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                outputs: Mutex::new(None),
            }),
        }
    }

    pub fn push(&self, samples: Vec<f32>) {
        if samples.is_empty() {
            return;
        }
        let mut st = self.shared.state.lock().unwrap();
        st.end += samples.len() as u64;
        st.chunks.push_back(samples.into());
        // Let a lagging secondary output skip ahead instead of buffering forever.
        let limit = st.end.saturating_sub(MAX_LAG_SECS * self.samples_per_sec());
        for r in st.readers.iter_mut().skip(1) {
            *r = (*r).max(limit);
        }
        st.trim();
    }

    pub fn finish(&self) {
        self.shared.state.lock().unwrap().eof = true;
    }

    /// Ends playback on all outputs right away.
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
    }

    /// Starts the clock: readers stop padding with silence.
    pub fn start(&self) {
        self.shared.started.store(true, Ordering::Relaxed);
    }

    /// Seconds played on the primary output.
    pub fn clock(&self) -> f64 {
        self.shared.played.load(Ordering::Relaxed) as f64 / self.samples_per_sec() as f64
    }

    /// Seconds pushed but not yet played on the primary output.
    pub fn buffered(&self) -> f64 {
        let end = self.shared.state.lock().unwrap().end;
        let played = self.shared.played.load(Ordering::Relaxed);
        end.saturating_sub(played) as f64 / self.samples_per_sec() as f64
    }

    /// Whether everything pushed was played and no more will come.
    pub fn drained(&self) -> bool {
        let st = self.shared.state.lock().unwrap();
        st.eof && self.shared.played.load(Ordering::Relaxed) >= st.end
    }

    /// The number of outputs playing this stream, once the audio engine
    /// picked it up (0 = no audio device; the caller needs another clock).
    pub fn outputs(&self) -> Option<usize> {
        *self.shared.outputs.lock().unwrap()
    }

    fn samples_per_sec(&self) -> u64 {
        self.shared.rate.get() as u64 * self.shared.channels.get() as u64
    }

    fn reader(&self, index: usize) -> StreamSource {
        let mut st = self.shared.state.lock().unwrap();
        if st.readers.len() <= index {
            let base = st.base;
            st.readers.resize(index + 1, base);
        }
        StreamSource {
            stream: self.clone(),
            index,
            chunk: None,
            offset: 0,
        }
    }

    fn attached(&self, outputs: usize) {
        *self.shared.outputs.lock().unwrap() = Some(outputs);
    }
}

impl StreamState {
    /// Drops chunks every reader has passed (none before a reader exists:
    /// the producer may start before the audio engine attaches).
    fn trim(&mut self) {
        let Some(min) = self.readers.iter().copied().min() else {
            return;
        };
        while let Some(c) = self.chunks.front() {
            if self.base + c.len() as u64 > min {
                break;
            }
            self.base += c.len() as u64;
            self.chunks.pop_front();
        }
    }
}

struct StreamSource {
    stream: AudioStream,
    index: usize,
    chunk: Option<Arc<[f32]>>,
    offset: usize,
}

impl StreamSource {
    /// Takes the next chunk for this reader; `None` when there is nothing
    /// buffered, `Some(None)` at the end of the stream.
    fn next_chunk(&mut self) -> Option<Option<(Arc<[f32]>, usize)>> {
        let mut st = self.stream.shared.state.lock().unwrap();
        let pos = st.readers[self.index].max(st.base);
        if pos >= st.end {
            return st.eof.then_some(None);
        }
        let mut start = st.base;
        for c in &st.chunks {
            let len = c.len() as u64;
            if pos < start + len {
                let (c, off) = (c.clone(), (pos - start) as usize);
                st.readers[self.index] = start + len;
                st.trim();
                return Some(Some((c, off)));
            }
            start += len;
        }
        None
    }
}

impl Iterator for StreamSource {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        if self.stream.shared.stopped.load(Ordering::Relaxed) {
            return None;
        }
        if !self.stream.shared.started.load(Ordering::Relaxed) {
            return Some(0.0);
        }
        loop {
            if let Some(c) = &self.chunk
                && self.offset < c.len()
            {
                let s = c[self.offset];
                self.offset += 1;
                if self.index == 0 {
                    self.stream.shared.played.fetch_add(1, Ordering::Relaxed);
                }
                return Some(s as rodio::Sample);
            }
            match self.next_chunk() {
                Some(Some((c, off))) => {
                    self.chunk = Some(c);
                    self.offset = off;
                }
                Some(None) => return None,
                // Underrun: pad with silence; the clock doesn't advance.
                None => return Some(0.0),
            }
        }
    }
}

impl Source for StreamSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.stream.shared.channels
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.stream.shared.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::AudioStream;

    #[test]
    fn stream_keeps_samples_pushed_before_attach() {
        let s = AudioStream::new(1, 48000);
        s.push(vec![0.5; 100]); // before the engine attached a reader
        let mut r = s.reader(0);
        s.attached(1);
        s.push(vec![0.25; 50]);
        s.finish();
        // Silence (not counted) until started.
        assert_eq!(r.next(), Some(0.0));
        assert_eq!(s.clock(), 0.0);
        s.start();
        let got: Vec<f32> = r.by_ref().collect();
        assert_eq!(got.len(), 150);
        assert!(s.drained());
    }

    #[test]
    fn lagging_monitor_skips_ahead() {
        let s = AudioStream::new(1, 10); // 10 samples per second
        let mut main = s.reader(0);
        let mut monitor = s.reader(1);
        s.start();
        for _ in 0..10 {
            s.push(vec![1.0; 10]);
            main.by_ref().take(10).for_each(drop);
        }
        s.finish();
        // The monitor never read; it may lag at most MAX_LAG_SECS.
        let n = monitor.by_ref().count();
        assert_eq!(n as u64, super::MAX_LAG_SECS * 10);
    }
}

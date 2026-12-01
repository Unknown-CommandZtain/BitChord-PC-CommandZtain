//! Audio engine: one thread owns the output device and a rodio `Player`.
//!
//! The UI talks to it through `AudioHandle`; status flows back through `AudioStatus`
//! (lock-free reads for the progress bar) plus a `Finished` event for auto-advance.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::mixer::{Mixer, MixerSource};
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};

use crate::stream::{self, Shared};

pub use crate::stream::TrackDecoder;

pub enum AudioCmd {
    /// A decoder is ready for playback generation `generation`; stale generations are dropped.
    /// A decoder started mid-song (`at` > 0) is the seekable kind.
    Start {
        generation: u64,
        decoder: TrackDecoder,
        shared: Arc<Shared>,
        at: Duration,
    },
    /// A decoder positioned at `at`, replacing the current one; only the latest seek's lands.
    Replace {
        generation: u64,
        seek: u64,
        decoder: TrackDecoder,
        at: Duration,
        seekable: bool,
    },
    Pause,
    Resume,
    /// Keep Windows awake while music is active, without keeping the display on.
    KeepAwakeDuringPlayback(bool),
    Stop,
    /// Another song is on its way: with crossfade on, fade this one out instead of
    /// stopping it, and fade the next one in when it starts.
    Handoff,
    Seek(Duration),
    /// Seek to where `pos` will have moved on to by the time the seek lands (`pos` was
    /// current at `at`): following someone else's playback (listen together).
    SeekLive {
        pos: Duration,
        at: std::time::Instant,
    },
    Volume(f32),
    /// Prepare default DSP for the next song without seeking the outgoing one.
    ResetEffectsForNextSong,
    /// Independent playback tempo and pitch. Reopen the current decoder at its
    /// current song-time position when these effects change.
    Effects {
        speed: f32,
        semitones: i32,
    },
    /// The output device failed (unplugged, headphones disconnected): sent by the
    /// device's error callback so the audio thread reopens one.
    DeviceLost,
    /// Play through this device (cpal's id) whenever it's connected; None follows the
    /// system default.
    SetDevice(Option<String>),
    /// Analyse the buffered song in a worker, without blocking playback.
    AnalyzeWaveform {
        generation: u64,
    },
}

pub enum AudioEvent {
    Finished {
        generation: u64,
    },
    /// Close enough to the end that the next song should start, to crossfade into it.
    Ending {
        generation: u64,
    },
    /// The song's download failed, so playback stopped at `at` (or a seek to `at`
    /// couldn't be served). Reopening the song there resolves a fresh stream.
    Interrupted {
        generation: u64,
        at: Duration,
        reason: String,
    },
    Error(String),
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_ms() -> u64 {
    EPOCH.elapsed().as_millis() as u64
}

#[derive(Default)]
pub struct AudioStatus {
    pub position_ms: AtomicU64,
    /// When `position_ms` was sampled (ms since EPOCH), for smooth extrapolation.
    sampled_at: AtomicU64,
    pub duration_ms: AtomicU64,
    pub playing: AtomicBool,
    pub playing_gen: AtomicU64,
    /// Source seconds per second of playback, for lyrics/progress extrapolation.
    applied_speed: AtomicU32,
    /// Generation the UI most recently asked for; the engine ignores older decoders.
    pub wanted_gen: AtomicU64,
    /// f32 bits
    volume: AtomicU32,

    // COMMANDZTAIN_PARITY_BUILD3_SLEEP_GAIN
    // Zero attenuation means normal volume.
    sleep_attenuation: AtomicU32,
    /// Turn loud tracks down to YouTube's loudness target.
    pub normalize: AtomicBool,
    /// The volume slider follows loudness (cubic) rather than amplitude.
    log_volume: AtomicBool,
    /// Smoothed output loudness 0..1 (f32 bits), for audio-reactive visuals.
    level: AtomicU32,
    /// Recent real RMS readings (~23 ms each), published without locking the audio thread.
    live_wave: [AtomicU32; 32],
    live_wave_write: AtomicU64,
    /// Only one full-song analysis request per playback generation.
    waveform_requested: AtomicU64,
    /// Decoded, time-spaced RMS values. Never written from the audio callback.
    waveform: std::sync::Mutex<Option<(u64, Arc<Vec<f32>>)>>,
    /// How far the output device runs behind the position (its buffer), in ms.
    latency_ms: AtomicU32,
    /// Crossfade length in ms; 0 = off.
    crossfade_ms: AtomicU32,
    /// DJ-style handoff rather than a straight-line crossfade (see `Ramp`).
    automix: AtomicBool,
    /// Tempo estimate of the playing song in BPM (f32 bits); 0 until one is heard.
    bpm: AtomicU32,
    mix_generation: AtomicU64,
    mix_duration_ms: AtomicU32,
    mix_active: AtomicBool,
    outgoing_position_ms: AtomicU64,
    outgoing_sampled_at: AtomicU64,
    outgoing_speed: AtomicU32,
    outgoing_playing: AtomicBool,
}

impl AudioStatus {
    pub fn applied_playback_speed(&self) -> f32 {
        let speed = f32::from_bits(self.applied_speed.load(Ordering::Relaxed));
        if speed.is_finite() && speed > 0.0 {
            speed.clamp(0.5, 2.0)
        } else {
            1.0
        }
    }

    pub fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms.load(Ordering::Relaxed))
    }

    /// Position extrapolated to now while playing, so progress moves smoothly between
    /// the engine's 100 ms updates.
    pub fn position_smooth(&self) -> Duration {
        let pos = self.position_ms.load(Ordering::Relaxed);
        if !self.playing.load(Ordering::Relaxed) {
            return Duration::from_millis(pos);
        }
        let age = now_ms()
            .saturating_sub(self.sampled_at.load(Ordering::Relaxed))
            .min(250);
        let speed = f32::from_bits(self.applied_speed.load(Ordering::Relaxed)).clamp(0.5, 2.0);
        Duration::from_millis(pos + (age as f32 * speed) as u64)
    }

    pub fn outgoing_position(&self) -> Duration {
        let pos = self.outgoing_position_ms.load(Ordering::Relaxed);
        let age = if self.outgoing_playing() {
            now_ms()
                .saturating_sub(self.outgoing_sampled_at.load(Ordering::Relaxed))
                .min(250)
        } else {
            0
        };
        let speed = f32::from_bits(self.outgoing_speed.load(Ordering::Relaxed)).clamp(0.5, 2.0);
        Duration::from_millis(pos + (age as f32 * speed) as u64)
    }

    pub fn outgoing_playing(&self) -> bool {
        self.outgoing_playing.load(Ordering::Relaxed)
    }

    fn sample_outgoing(&self, pos: Duration, playing: bool, speed: f32) {
        self.outgoing_position_ms
            .store(pos.as_millis() as u64, Ordering::Relaxed);
        self.outgoing_sampled_at.store(now_ms(), Ordering::Relaxed);
        self.outgoing_speed
            .store(speed.to_bits(), Ordering::Relaxed);
        self.outgoing_playing.store(playing, Ordering::Relaxed);
    }

    pub fn duration(&self) -> Option<Duration> {
        let d = self.duration_ms.load(Ordering::Relaxed);
        (d > 0).then(|| Duration::from_millis(d))
    }

    /// Automix's handoff window for a song of this length, in seconds: how much of the
    /// end is given to the next song coming in. 0 when Automix is off.
    pub fn mix_secs(&self, length: Option<Duration>) -> f32 {
        if !self.automix.load(Ordering::Relaxed) {
            return 0.0;
        }
        mix_ms(self, length) as f32 / 1000.0
    }

    pub fn mix_duration(&self, generation: u64) -> Option<f32> {
        (self.mix_generation.load(Ordering::Acquire) == generation)
            .then(|| self.mix_duration_ms.load(Ordering::Relaxed) as f32 / 1000.0)
    }

    pub fn mixing(&self) -> bool {
        self.mix_active.load(Ordering::Relaxed)
    }

    pub fn latency(&self) -> Duration {
        Duration::from_millis(self.latency_ms.load(Ordering::Relaxed) as u64)
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    fn record_wave_level(&self, rms: f32) {
        let at = self.live_wave_write.load(Ordering::Relaxed);
        self.live_wave[at as usize % self.live_wave.len()]
            .store(rms.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        self.live_wave_write
            .store(at.wrapping_add(1), Ordering::Release);
    }

    /// Oldest to newest; the zeroed beginning is intentional, not fake waveform data.
    pub fn live_wave(&self) -> [f32; 32] {
        let end = self.live_wave_write.load(Ordering::Acquire);
        std::array::from_fn(|i| {
            let index = (end as usize).wrapping_add(i) % 32;
            f32::from_bits(self.live_wave[index].load(Ordering::Relaxed)).clamp(0.0, 1.0)
        })
    }

    pub fn request_waveform(&self, generation: u64) -> bool {
        generation != 0 && self.waveform_requested.swap(generation, Ordering::Relaxed) != generation
    }

    pub fn waveform_for(&self, generation: u64) -> Option<Arc<Vec<f32>>> {
        self.waveform
            .lock()
            .ok()?
            .as_ref()
            .filter(|(g, _)| *g == generation)
            .map(|(_, v)| Arc::clone(v))
    }

    fn reset_live_wave(&self) {
        for slot in &self.live_wave {
            slot.store(0, Ordering::Relaxed);
        }
        self.live_wave_write.store(0, Ordering::Release);
    }

    fn set_position(&self, ms: u64) {
        self.position_ms.store(ms, Ordering::Relaxed);
        self.sampled_at.store(now_ms(), Ordering::Relaxed);
    }
}

/// Independent tempo and pitch over decoded f32 samples. Default 1.0x/0st
/// is a true pass-through: no samples are copied, DSP-processed, or altered.
/// Modified playback intentionally isn't bit-perfect, even for FLAC input.
struct TimePitch<S> {
    inner: S,
    fx: Option<soundtouch::SoundTouch>,
    channels: usize,
    output: Vec<f32>,
    input: Vec<f32>,
    out_at: usize,
    out_len: usize,
    ended: bool,
    flushed: bool,
    exhausted: bool,
    tempo: f32,
}

impl<S: rodio::Source> TimePitch<S> {
    fn new(inner: S, speed: f32, semitones: i32) -> (Self, f32) {
        let channels = inner.channels().get() as usize;

        let speed = speed.clamp(0.5, 2.0);
        let semitones = semitones.clamp(-12, 12);
        // SoundTouch accepts mono/stereo PCM only. Unsupported layouts fall back
        // to the original, unmodified stream rather than downmixing silently.
        let enabled =
            (1..=2).contains(&channels) && ((speed - 1.0).abs() > 0.001 || semitones != 0);
        if !enabled && ((speed - 1.0).abs() > 0.001 || semitones != 0) {
            log::warn!(
                "audio effects unavailable for {channels}-channel audio; playing unmodified"
            );
        }
        let fx = enabled.then(|| {
            let mut dsp = soundtouch::SoundTouch::new();
            dsp.set_channels(channels as u32)
                .set_sample_rate(inner.sample_rate().get())
                .set_tempo(speed as f64)
                .set_pitch_semitones(semitones);
            dsp
        });
        log::info!("audio: tempo={speed:.2}x pitch={semitones:+}st dsp={enabled}");
        (
            Self {
                inner,
                fx,
                channels,
                output: vec![0.0; 4096 * channels],
                input: Vec::with_capacity(2048 * channels),
                out_at: 0,
                out_len: 0,
                ended: false,
                flushed: false,
                exhausted: false,
                tempo: if enabled { speed } else { 1.0 },
            },
            if enabled { speed } else { 1.0 },
        )
    }
}

impl<S: rodio::Source> Iterator for TimePitch<S> {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        if self.fx.is_none() {
            return self.inner.next();
        }
        loop {
            if self.out_at < self.out_len {
                let sample = self.output[self.out_at];
                self.out_at += 1;
                return Some(sample);
            }
            self.out_at = 0;
            self.out_len = 0;
            let fx = self.fx.as_mut().expect("DSP mode");
            let frames = fx.receive_samples(&mut self.output, 4096);
            if frames > 0 {
                self.out_len = frames * self.channels;
                continue;
            }
            if self.ended {
                if self.flushed {
                    self.exhausted = true;
                    return None;
                }
                fx.flush();
                self.flushed = true;
                continue;
            }
            // Bounded input push, then drain before the next push. SoundTouch's
            // internal FIFO has limited capacity; this avoids unbounded queues.
            self.input.clear();
            for _ in 0..(2048 * self.channels) {
                match self.inner.next() {
                    Some(sample) => self.input.push(sample),
                    None => {
                        self.ended = true;
                        break;
                    }
                }
            }
            let frames = self.input.len() / self.channels;
            if frames > 0 {
                fx.put_samples(&self.input[..frames * self.channels], frames);
            }
            // Source must emit complete interleaved frames. Any incomplete
            // final frame is discarded instead of feeding a malformed buffer.
        }
    }
}

impl<S: rodio::Source> rodio::Source for TimePitch<S> {
    fn current_span_len(&self) -> Option<usize> {
        if self.fx.is_some() {
            if self.exhausted {
                Some(0)
            } else {
                // A bounded, frame-aligned hint; the actual iterator may end sooner.
                Some((self.out_len.saturating_sub(self.out_at)).max(self.channels))
            }
        } else {
            self.inner.current_span_len()
        }
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration().map(|d| d.div_f32(self.tempo))
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        if self.fx.is_some() {
            return Err(rodio::source::SeekError::NotSupported {
                underlying_source: "TimePitch (speed/pitch effects active)",
            });
        }
        self.inner.try_seek(pos)
    }
}

/// For an effects-processed source, rodio reports the *output* timeline. The
/// song and lyric clocks must track the *input* timeline (tempo * output time).
fn track_position(offset: Duration, player: &Player, applied_speed: f32) -> Duration {
    offset + player.get_pos().mul_f32(applied_speed)
}

/// Sample-counted envelopes; Automix exchanges the lead at 65% of the blend.
#[derive(Clone, Copy)]
enum Ramp {
    In {
        at: u32,
        len: u32,
    },
    /// Down from `from` (a fade-in may have been cut short) to silence, then the source ends.
    Out {
        from: f32,
        at: u32,
        len: u32,
    },
    MixIn {
        at: u32,
        len: u32,
    },
    /// Same `from` as `Out`: the song may still be easing in when it's mixed out.
    MixOut {
        from: f32,
        at: u32,
        len: u32,
    },
}

/// A smoothstep from 0 to 1, slow at both ends.
fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

impl Ramp {
    fn gain(self) -> f32 {
        match self {
            Ramp::In { at, len } => at as f32 / len as f32,
            Ramp::Out { from, at, len } => from * (1.0 - at as f32 / len as f32),
            Ramp::MixIn { at, len } => mix_handoff(at as f32 / len as f32),
            Ramp::MixOut { from, at, len } => from * (1.0 - mix_handoff(at as f32 / len as f32)),
        }
    }
}

/// How far through an Automix handoff the songs are: nothing for its first 30% (the
/// outgoing song keeps the floor), then a smooth swap over the rest.
fn mix_handoff(x: f32) -> f32 {
    smoothstep((x - 0.3) / 0.7)
}

const AUTOMIX_FADE: u32 = 1 << 31;
const FX_MAX_FRAMES: usize = 48_000;

struct MixFx {
    ring: Vec<f32>,
    channels: usize,
    frame: usize,
    channel: usize,
    rate: f32,
    low: [f32; 8],
    body: [f32; 8],
    low_k: f32,
    body_k: f32,
    beat: f32,
    rhythmic: bool,
    bass: f32,
    treble: f32,
    wet: f32,
    flange: f32,
    tail: Option<(f32, bool)>,
    ticks: u64,
}

impl MixFx {
    fn new(rate: u32, channels: u16) -> Option<Self> {
        if channels > 8 {
            return None;
        }
        let frames = ((rate as usize * 3) / 4).clamp(2, FX_MAX_FRAMES);
        Some(Self {
            ring: vec![0.0; frames * channels as usize],
            channels: channels as usize,
            frame: 0,
            channel: 0,
            rate: rate as f32,
            low: [0.0; 8],
            body: [0.0; 8],
            low_k: 1.0 - (-std::f32::consts::TAU * 180.0 / rate as f32).exp(),
            body_k: 1.0 - (-std::f32::consts::TAU * 4000.0 / rate as f32).exp(),
            beat: 0.5 * rate as f32,
            rhythmic: false,
            bass: 1.0,
            treble: 1.0,
            wet: 0.0,
            flange: 0.0,
            tail: None,
            ticks: 0,
        })
    }

    fn begin(&mut self, bpm: f32) {
        self.rhythmic = (70.0..=180.0).contains(&bpm);
        self.beat = self.rate * if self.rhythmic { 60.0 / bpm } else { 0.5 };
        while self.beat > (self.ring.len() / self.channels - 1) as f32 {
            self.beat *= 0.5;
        }
        self.beat = self.beat.max(1.0);
        self.ticks = 0;
    }

    fn tap(&self, delay: f32) -> f32 {
        let frames = self.ring.len() / self.channels;
        let delay = delay.clamp(1.0, (frames - 1) as f32);
        let whole = delay as usize;
        let frac = delay - whole as f32;
        let a = (self.frame + frames - whole) % frames;
        let b = (a + frames - 1) % frames;
        self.ring[a * self.channels + self.channel] * (1.0 - frac)
            + self.ring[b * self.channels + self.channel] * frac
    }

    fn process(&mut self, input: f32, ramp: Option<Ramp>) -> f32 {
        let c = self.channel;
        self.low[c] += self.low_k * (input - self.low[c]);
        self.body[c] += self.body_k * (input - self.body[c]);
        let blend = match ramp {
            Some(Ramp::MixIn { at, len }) => Some((at as f32 / len as f32, false)),
            Some(Ramp::MixOut { at, len, .. }) => Some((at as f32 / len as f32, true)),
            Some(Ramp::Out { .. }) => self.tail,
            _ => None,
        };
        self.tail = blend;
        let mut result = input;
        let mut history = input;
        if let Some((x, outgoing)) = blend {
            if c == 0 && self.ticks % 32 == 0 {
                let handoff = mix_handoff(x);
                self.bass = if outgoing {
                    1.0 - 0.85 * smoothstep((x - 0.35) / 0.3)
                } else {
                    0.15 + 0.85 * smoothstep((x - 0.58) / 0.25)
                };
                self.treble = if outgoing {
                    1.0 - 0.5 * handoff
                } else {
                    0.7 + 0.3 * handoff
                };
                self.wet = if outgoing {
                    0.4 * smoothstep((x - 0.3) / 0.35)
                } else {
                    0.0
                };
                // The comb sweeps over two beats, fast enough to hear as a flanger.
                let phase = self.ticks as f32 / (self.beat * 2.0) * std::f32::consts::TAU;
                self.flange = self.rate * (0.0006 + 0.0026 * (0.5 + 0.5 * phase.sin()));
            }
            result = input
                + (self.bass - 1.0) * self.low[c]
                + (self.treble - 1.0) * (input - self.body[c]);
            if outgoing {
                // Dry plus its own delayed copy: the swept comb is the flanger.
                let flanged = 0.5 * (input + self.tap(self.flange));
                let tail = if self.rhythmic {
                    // A half-beat repeat stutters the last bar under the flanged comb.
                    0.45 * self.tap(self.beat * 0.5) + 0.55 * flanged
                } else {
                    let reverb = (self.tap(self.rate * 0.071)
                        + self.tap(self.rate * 0.113)
                        + self.tap(self.rate * 0.173))
                        / 3.0;
                    0.4 * reverb + 0.6 * flanged
                };
                history = input * 0.7 + tail * 0.3;
                result = result * (1.0 - self.wet) + tail * self.wet;
            }
        }
        self.ring[self.frame * self.channels + c] = history;
        self.channel += 1;
        if self.channel == self.channels {
            self.channel = 0;
            self.frame = (self.frame + 1) % (self.ring.len() / self.channels);
            self.ticks += 1;
        }
        result
    }

    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.low.fill(0.0);
        self.body.fill(0.0);
        self.frame = 0;
        self.channel = 0;
        self.tail = None;
        self.ticks = 0;
    }
}

/// Pass-through source that tracks loudness (RMS over ~23 ms windows, smoothed) and
/// applies crossfade ramps. `fade_out` is set by the audio thread to the fade-out
/// length in ms (0 = keep playing); a new value restarts it from the current gain.
struct Meter<S> {
    inner: S,
    status: Arc<AudioStatus>,
    fade_out: Arc<AtomicU32>,
    seen_out: u32,
    ramp: Option<Ramp>,
    /// Automix's handoff curves rather than the straight-line fade.
    mix: bool,
    acc: f32,
    n: u32,
    smooth: f32,
    tempo: Tempo,
    analysis: Arc<OnceLock<Option<f32>>>,
    analysis_acc: f32,
    fx: Option<MixFx>,
}

/// Rough tempo tracking for Automix's phrase length: the spacing that repeats most in
/// the music's loudness impulses over the last few seconds.
struct Tempo {
    prev: f32,
    hist: [f32; 300],
    count: usize,
    /// The song's tempo is settled; nothing more to analyse in it.
    done: bool,
    /// How many ms one loudness reading covers.
    hop_ms: f32,
}

impl Tempo {
    fn new(hop_ms: f32) -> Self {
        Self {
            prev: 0.0,
            hist: [0.0; 300],
            count: 0,
            done: false,
            hop_ms,
        }
    }

    // One bounded analysis pass, including when no reliable beat is found.
    fn push(&mut self, e: f32) -> Option<f32> {
        if self.done {
            return None;
        }
        let flux = (e - self.prev).max(0.0);
        self.prev = e;
        self.hist[self.count] = flux;
        self.count += 1;
        if self.count < self.hist.len() {
            return None;
        }
        self.done = true;
        self.estimate()
    }

    fn estimate(&self) -> Option<f32> {
        let n = self.hist.len();
        let mean = self.hist.iter().sum::<f32>() / n as f32;
        let power = self.hist.iter().map(|e| (e - mean).powi(2)).sum::<f32>() / n as f32;
        if power <= 1e-12 {
            return None;
        }
        // Beats of 0.30–1.20 s, with the middle of that range preferred so half- and
        // double-time patterns land on the tempo people would tap.
        let lo = ((0.30 * 1000.0 / self.hop_ms) as usize).max(4);
        let hi = ((1.20 * 1000.0 / self.hop_ms) as usize).min(n / 2);
        let mut best = (0.0f32, 0usize);
        for lag in lo..=hi {
            let c: f32 = (lag..n)
                .map(|i| (self.hist[i] - mean) * (self.hist[i - lag] - mean))
                .sum::<f32>()
                / (n - lag) as f32;
            let secs = lag as f32 * self.hop_ms / 1000.0;
            let prior = (-(secs / 0.5).ln().powi(2) / (2.0 * 0.4 * 0.4)).exp();
            let score = c / power * prior;
            if score > best.0 {
                best = (score, lag);
            }
        }
        if best.0 < 0.08 {
            return None;
        }
        let mut bpm = 60_000.0 / (best.1 as f32 * self.hop_ms);
        while bpm < 70.0 {
            bpm *= 2.0;
        }
        while bpm > 180.0 {
            bpm /= 2.0;
        }
        Some(bpm)
    }
}

impl<S: rodio::Source> Meter<S> {
    fn new(
        inner: S,
        status: Arc<AudioStatus>,
        fade_in_ms: u32,
        fade_out: Arc<AtomicU32>,
        mix: bool,
        analysis: Arc<OnceLock<Option<f32>>>,
    ) -> Self {
        let hop_ms =
            2048.0 / (inner.sample_rate().get() as f32 * inner.channels().get() as f32) * 1000.0;
        let mut tempo = Tempo::new(hop_ms);
        tempo.done = analysis.get().is_some();
        let mut fx = if status.automix.load(Ordering::Relaxed) {
            MixFx::new(inner.sample_rate().get(), inner.channels().get())
        } else {
            None
        };
        if let Some(fx) = &mut fx {
            fx.begin(analysis.get().copied().flatten().unwrap_or(0.0));
        }
        let mut m = Self {
            inner,
            status,
            fade_out,
            seen_out: 0,
            ramp: None,
            mix,
            acc: 0.0,
            n: 0,
            smooth: 0.0,
            tempo,
            analysis,
            analysis_acc: 0.0,
            fx,
        };
        if fade_in_ms > 0 {
            m.ramp = Some(if mix {
                Ramp::MixIn {
                    at: 0,
                    len: m.samples(fade_in_ms),
                }
            } else {
                Ramp::In {
                    at: 0,
                    len: m.samples(fade_in_ms),
                }
            });
        }
        m
    }

    fn samples(&self, ms: u32) -> u32 {
        let per_sec = self.inner.sample_rate().get() as u64 * self.inner.channels().get() as u64;
        (per_sec * ms as u64 / 1000).max(1) as u32
    }
}

impl<S: rodio::Source> Iterator for Meter<S> {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        let out = self.fade_out.load(Ordering::Relaxed);
        if out != self.seen_out {
            self.seen_out = out;
            let from = self.ramp.map_or(1.0, Ramp::gain);
            let len = self.samples(out & !AUTOMIX_FADE);
            self.mix = out & AUTOMIX_FADE != 0;
            if self.mix
                && let Some(fx) = &mut self.fx
            {
                fx.begin(self.analysis.get().copied().flatten().unwrap_or(0.0));
            }
            self.ramp = Some(if self.mix {
                Ramp::MixOut { from, at: 0, len }
            } else {
                Ramp::Out { from, at: 0, len }
            });
        }
        if let Some(Ramp::Out { at, len, .. } | Ramp::MixOut { at, len, .. }) = self.ramp
            && at >= len
        {
            return None;
        }
        let mut s = self.inner.next()?;
        if !self.tempo.done {
            self.analysis_acc += s * s;
        }
        if let Some(fx) = &mut self.fx {
            s = fx.process(s, self.ramp);
        }
        if let Some(ramp) = &mut self.ramp {
            s *= ramp.gain();
            match ramp {
                Ramp::In { at, len } | Ramp::MixIn { at, len } => {
                    *at += 1;
                    if *at >= *len {
                        self.ramp = None;
                    }
                }
                Ramp::Out { at, .. } | Ramp::MixOut { at, .. } => *at += 1,
            }
        }
        self.acc += s * s;
        self.n += 1;
        if self.n == 2048 {
            let rms = (self.acc / 2048.0).sqrt();
            // Fast attack, slow release, like a VU meter.
            let k = if rms > self.smooth { 0.6 } else { 0.08 };
            self.smooth += (rms - self.smooth) * k;
            // A song fading out is no longer the one the visuals follow.
            if self.seen_out == 0 {
                self.status
                    .level
                    .store(self.smooth.min(1.0).to_bits(), Ordering::Relaxed);
                self.status.record_wave_level(rms);
                if self.status.automix.load(Ordering::Relaxed) && !self.tempo.done {
                    let bpm = self.tempo.push((self.analysis_acc / 2048.0).sqrt());
                    if self.tempo.done {
                        let _ = self.analysis.set(bpm);
                        self.status
                            .bpm
                            .store(bpm.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
                        log::debug!("audio: tempo analysis complete: {bpm:?}");
                    }
                }
            }
            self.acc = 0.0;
            self.analysis_acc = 0.0;
            self.n = 0;
        }
        Some(s)
    }
}

impl<S: rodio::Source> rodio::Source for Meter<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)?;
        self.ramp = None;
        self.acc = 0.0;
        self.analysis_acc = 0.0;
        self.n = 0;
        if let Some(fx) = &mut self.fx {
            fx.reset();
        }
        Ok(())
    }
}

/// Decode an already-buffered stream in a background worker into 320 RMS bins.
/// Bins cover the song duration, not the portion already played. Source audio and
/// the live output pipeline are unchanged. This is optional and never blocks UI.
fn analyse_waveform(
    shared: Arc<Shared>,
    status: &AudioStatus,
    generation: u64,
) -> Option<Vec<f32>> {
    const BINS: usize = 320;
    let decoder = stream::decoder(Arc::clone(&shared), false).ok()?;
    let rate = rodio::Source::sample_rate(&decoder).get() as u64;
    let channels = rodio::Source::channels(&decoder).get() as u64;
    let total_samples = (shared.duration_ms * rate / 1000)
        .saturating_mul(channels)
        .max(1);
    let samples_per_bin = total_samples.div_ceil(BINS as u64).max(1);
    let mut power = [0.0f64; BINS];
    let mut counts = [0u32; BINS];
    for (i, sample) in decoder.enumerate() {
        if i % (128 * 1024) == 0 {
            if status.playing_gen.load(Ordering::Relaxed) != generation {
                return None;
            }
            std::thread::yield_now();
        }
        let bin = ((i as u64) / samples_per_bin) as usize;
        if bin >= BINS {
            break;
        }
        let s = sample.clamp(-1.0, 1.0) as f64;
        power[bin] += s * s;
        counts[bin] = counts[bin].saturating_add(1);
    }
    if counts.iter().all(|n| *n == 0) {
        return None;
    }
    Some(
        (0..BINS)
            .map(|i| {
                if counts[i] == 0 {
                    0.0
                } else {
                    (power[i] / counts[i] as f64).sqrt() as f32
                }
            })
            .collect(),
    )
}

#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<AudioCmd>,
    pub status: Arc<AudioStatus>,
}

impl AudioHandle {
    pub fn send(&self, cmd: AudioCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.status.volume.load(Ordering::Relaxed))
    }

    pub fn set_normalize(&self, on: bool) {
        self.status.normalize.store(on, Ordering::Relaxed);
        self.send(AudioCmd::Volume(self.volume()));
    }

    /// Switches the slider's curve, moving it so the music stays as loud as it was.
    pub fn set_log_volume(&self, on: bool) {
        if self.status.log_volume.swap(on, Ordering::Relaxed) != on {
            let v = self.volume();
            self.status.volume.store(
                if on { v.cbrt() } else { v.powi(3) }.to_bits(),
                Ordering::Relaxed,
            );
        }
        self.send(AudioCmd::Volume(self.volume()));
    }

    pub fn set_crossfade(&self, secs: u32) {
        self.status
            .crossfade_ms
            .store(secs * 1000, Ordering::Relaxed);
    }

    /// Automix's handoff shape for the crossfade (see `Ramp::MixIn`).
    pub fn set_automix(&self, on: bool) {
        self.status.automix.store(on, Ordering::Relaxed);
    }

    pub fn set_effects(&self, speed: f32, semitones: i32) {
        let speed = speed.clamp(0.5, 2.0);
        self.send(AudioCmd::Effects {
            speed,
            semitones: semitones.clamp(-12, 12),
        });
    }

    /// Reset the requested effects for an incoming song.
    /// The currently playing decoder remains untouched.
    pub fn reset_effects_for_next_song(&self) {
        self.send(AudioCmd::ResetEffectsForNextSong);
    }

    /// Temporary gain for sleep fading.
    /// Never changes the user's stored volume.
    pub fn set_sleep_gain(&self, gain: f32) {
        let attenuation = (1.0 - gain.clamp(0.0, 1.0)).to_bits();

        let previous = self
            .status
            .sleep_attenuation
            .swap(attenuation, Ordering::Relaxed);

        if previous != attenuation {
            self.send(AudioCmd::Volume(self.volume()));
        }
    }

    pub fn set_volume(&self, v: f32) {
        self.status.volume.store(v.to_bits(), Ordering::Relaxed);
        self.send(AudioCmd::Volume(v));
    }
}

/// Volume normalization the way YouTube Music does it: tracks mastered louder than
/// the -14 LUFS target are turned down by the difference; quieter ones are left alone
/// (boosting would clip).
/// A seek that needs a new decoder built over the stream buffer (off the audio thread).
struct SeekJob {
    shared: Arc<Shared>,
    pos: Duration,
    /// For a live seek (a jam): the host position and when it was, to catch up after the build.
    live: Option<(Duration, std::time::Instant)>,
    generation: u64,
    seek: u64,
}

/// Build a decoder for `j` (it may wait for the download) and hand it to the audio thread.
fn build_seek(j: SeekJob, tx: &Sender<AudioCmd>, events: &Sender<AudioEvent>) {
    let SeekJob {
        shared,
        pos,
        live,
        generation,
        seek,
    } = j;
    let seekable = !pos.is_zero();
    let res = stream::decoder(shared.clone(), seekable)
        .map_err(|e| e.to_string())
        .and_then(|mut d| {
            // Building it may have waited for the download: catch up.
            let pos = live.map_or(pos, |(p, at)| p + at.elapsed());
            if seekable {
                rodio::Source::try_seek(&mut d, pos).map_err(|e| e.to_string())?;
            }
            Ok((d, pos))
        });
    match res {
        Ok((decoder, pos)) => {
            let _ = tx.send(AudioCmd::Replace {
                generation,
                seek,
                decoder,
                at: pos,
                seekable,
            });
        }
        Err(e) => match shared.error() {
            Some(reason) => {
                let _ = events.send(AudioEvent::Interrupted {
                    generation,
                    at: pos,
                    reason,
                });
            }
            None => {
                let _ = events.send(AudioEvent::Error(format!("Seek failed: {e}")));
            }
        },
    }
}

/// A song fading out under the next one, kept until it's silent.
struct Fading {
    player: Player,
    offset: Duration,
    speed: f32,
    shared: Option<Arc<Shared>>,
    out: Arc<AtomicU32>,
    /// Still at full volume, waiting for the next song to start (as Morphe does): when
    /// that was asked for, and how much of this song was left then.
    waiting: Option<(Instant, Option<Duration>)>,
    /// The song ended on its own rather than being skipped: this handoff gets the whole
    /// musical phrase.
    natural: bool,
}

impl Fading {
    fn position(&self) -> Duration {
        track_position(self.offset, &self.player, self.speed)
    }
    /// Start the fade-out, over what's left of the song if that's shorter. Returns its length.
    fn start(&mut self, crossfade: u32, automix: bool) -> u32 {
        // COMMANDZTAIN_BUILD61_ADAPTIVE_FADE
        //
        // The waiting state now stores the track's
        // total duration instead of its initial
        // remaining wall-clock time.
        let waiting = self.waiting.take();

        let left = waiting.and_then(|(_, end)| end).map(|end| {
            end.saturating_sub(self.position())
                .div_f32(self.speed.max(0.01))
        });

        let len = adaptive_fade_length(crossfade, left);

        log::debug!(
            "audio: adaptive fade, requested={crossfade}ms, remaining={left:?}, actual={len}ms"
        );
        self.out.store(
            len | if automix { AUTOMIX_FADE } else { 0 },
            Ordering::Relaxed,
        );
        len
    }
}

impl Drop for Fading {
    fn drop(&mut self) {
        if let Some(s) = &self.shared {
            s.cancel();
        }
    }
}

/// Fade-outs shorter than this would click: a crossfade cut short by another skip, or
/// one too close to the end of the song.
const QUICK_FADE_MS: u32 = 40;

/// How long a song keeps playing at full volume for the next one to load before it
/// fades out anyway.
const HANDOFF_WAIT: Duration = Duration::from_secs(3);

/// Automix counts its mix in bars of four beats: eight bars normally, sixteen on a song
/// long enough to hold them, and never more than 32 — nor longer than this, or than a
/// third of the song.
const AUTOMIX_BARS: f32 = 8.0;
const AUTOMIX_BARS_LONG: f32 = 16.0;
const AUTOMIX_MAX_BARS: f32 = 32.0;
const AUTOMIX_MAX_MS: u32 = 45_000;
const AUTOMIX_MIN_MS: u32 = 4_000;

/// How long the mix runs, in ms. Automix works it out from the bars and the tempo it
/// hears in the outgoing song; a plain crossfade uses its setting.
fn mix_ms(status: &AudioStatus, length: Option<Duration>) -> u32 {
    let crossfade = status.crossfade_ms.load(Ordering::Relaxed);
    if !status.automix.load(Ordering::Relaxed) {
        return crossfade;
    }
    let bpm = f32::from_bits(status.bpm.load(Ordering::Relaxed));
    if !(40.0..=240.0).contains(&bpm) {
        // Nothing to count bars with yet: the crossfade length stands in.
        return crossfade;
    }
    let bars = if length.is_some_and(|d| d >= Duration::from_secs(240)) {
        AUTOMIX_BARS_LONG
    } else {
        AUTOMIX_BARS
    };
    let ms = (bars.min(AUTOMIX_MAX_BARS) * 4.0 * 60_000.0 / bpm) as u32;
    let ms = ms.clamp(AUTOMIX_MIN_MS, AUTOMIX_MAX_MS);
    // A short song saves room for its own mix: a third of it at most.
    length.map_or(ms, |d| {
        ms.min((d.as_millis() as u32 / 3).max(QUICK_FADE_MS))
    })
}

/// Gain for a volume slider position. Ears hear amplitude roughly logarithmically,
/// so on a linear slider nearly all the change is in its bottom few pixels; the cubic
/// curve (PulseAudio's) spreads it out: half way is -18 dB.
fn slider_gain(status: &AudioStatus, v: f32) -> f32 {
    let normal_gain = if status.log_volume.load(Ordering::Relaxed) {
        v.powi(3)
    } else {
        v
    };

    let attenuation =
        f32::from_bits(status.sleep_attenuation.load(Ordering::Relaxed)).clamp(0.0, 1.0);

    normal_gain * (1.0 - attenuation)
}

fn norm_gain(status: &AudioStatus, shared: Option<&Shared>) -> f32 {
    match shared.and_then(|s| s.loudness_db) {
        Some(db) if db > 0.0 && status.normalize.load(Ordering::Relaxed) => 10f32.powf(-db / 20.0),
        _ => 1.0,
    }
}

/// The output device. Players play into a mixer of our own that the device pulls
/// from, so when the device goes away (Bluetooth headphones disconnecting) or the
/// default changes (them reconnecting), a new one carries on from the same samples
/// without touching the players or the songs in them.
struct Output {
    mixer: Mixer,
    /// Our mixer's output while no device has it; the device's `Bridge` holds it.
    slot: Arc<std::sync::Mutex<Option<MixerSource>>>,
    sink: Option<MixerDeviceSink>,
    /// The device in use (cpal's id), to notice the default changing.
    device: Option<String>,
    /// The device the user picked; the default stands in while it's not connected.
    preferred: Option<String>,
    /// Set by the device's error callback.
    lost: Arc<AtomicBool>,
    checked: Instant,
}

impl Output {
    fn new(tx: Sender<AudioCmd>, status: &AudioStatus, preferred: Option<String>) -> Self {
        // Mix at the device's own format, so the usual case needs no conversion.
        let config = target(preferred.as_deref()).and_then(|d| d.default_output_config().ok());
        let channels = config
            .as_ref()
            .and_then(|c| std::num::NonZero::new(c.channels()))
            .unwrap_or(std::num::NonZero::new(2).unwrap());
        let rate = config
            .as_ref()
            .and_then(|c| std::num::NonZero::new(c.sample_rate()))
            .unwrap_or(std::num::NonZero::new(48_000).unwrap());
        let (mixer, source) = rodio::mixer::mixer(channels, rate);
        let lost = Arc::new(AtomicBool::new(false));
        let mut out = Self {
            mixer,
            slot: Arc::new(std::sync::Mutex::new(Some(source))),
            sink: None,
            device: None,
            preferred,
            lost,
            checked: Instant::now(),
        };
        out.open(tx, status);
        out
    }

    /// Opens the picked device, or the default one. False if there's none to open.
    fn open(&mut self, tx: Sender<AudioCmd>, status: &AudioStatus) -> bool {
        // The old device's stream gives our mixer back when it's dropped.
        self.sink = None;
        self.device = None;
        self.checked = Instant::now();
        let Some(device) = target(self.preferred.as_deref()) else {
            return false;
        };
        let id = device.id().map(|i| i.to_string()).ok();
        let lost = self.lost.clone();
        lost.store(false, Ordering::Relaxed);
        let on_error = move |e: rodio::cpal::StreamError| {
            log::warn!("audio: output device error: {e}");
            if !lost.swap(true, Ordering::Relaxed) {
                let _ = tx.send(AudioCmd::DeviceLost);
            }
        };
        let sink = match DeviceSinkBuilder::from_device(device)
            .and_then(|b| b.with_error_callback(on_error).open_sink_or_fallback())
        {
            Ok(s) => s,
            Err(e) => {
                log::warn!("audio: couldn't open the output device: {e}");
                return false;
            }
        };
        // A stream that failed on its own hands the mixer back as its thread exits,
        // which can be just after it reported the error.
        let waited = Instant::now();
        let source = loop {
            if let Some(source) = self.slot.lock().unwrap().take() {
                break source;
            }
            if waited.elapsed() > Duration::from_secs(1) {
                log::warn!("audio: mixer still held by the old device");
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut sink = sink;
        sink.log_on_drop(false);
        let channels = rodio::Source::channels(&source).get();
        sink.mixer().add(Bridge {
            inner: Some(source),
            slot: self.slot.clone(),
            channels,
            n: 0,
        });
        // The position counts samples handed to the device; it plays them a buffer later
        // (rodio asks for ~50 ms), plus the shared-mode device period (~10 ms).
        let rate = sink.config().sample_rate().get().max(1);
        let buffer_ms = match sink.config().buffer_size() {
            rodio::cpal::BufferSize::Fixed(n) => *n as u64 * 1000 / rate as u64,
            rodio::cpal::BufferSize::Default => 0,
        };
        status
            .latency_ms
            .store((buffer_ms + 10) as u32, Ordering::Relaxed);
        log::info!("audio: output device {:?} at {} Hz", id, rate);
        self.sink = Some(sink);
        self.device = id;
        true
    }

    /// Whether the device to play through (the picked one if it's connected, else the
    /// default) differs from the one in use.
    fn default_changed(&mut self) -> bool {
        self.checked = Instant::now();
        let want = target(self.preferred.as_deref())
            .and_then(|d| d.id().ok())
            .map(|i| i.to_string());
        want.is_some() && want != self.device
    }
}

/// The picked device if it's connected, else the system default.
fn target(preferred: Option<&str>) -> Option<rodio::cpal::Device> {
    let host = rodio::cpal::default_host();
    if let Some(want) = preferred
        && let Some(d) = host
            .output_devices()
            .ok()
            .and_then(|mut all| all.find(|d| d.id().is_ok_and(|i| i.to_string() == want)))
    {
        return Some(d);
    }
    host.default_output_device()
}

/// An output device to offer in settings.
#[derive(Clone, PartialEq)]
pub struct OutputDevice {
    /// cpal's id: stable across reconnects.
    pub id: String,
    pub name: String,
}

/// The connected output devices, by the names Windows' sound settings show.
pub fn output_devices() -> Vec<OutputDevice> {
    let Ok(all) = rodio::cpal::default_host().output_devices() else {
        return Vec::new();
    };
    let mut out: Vec<OutputDevice> = all
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let desc = d.description().ok()?;
            // "Speakers (Realtek(R) Audio)" rather than just "Speakers".
            let name = desc
                .extended()
                .first()
                .cloned()
                .unwrap_or_else(|| desc.name().to_owned());
            Some(OutputDevice { id, name })
        })
        .collect();
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Our mixer's output, as a source in the device's mixer. Never ends, so the device
/// keeps it; gives the mixer back when the device's stream drops it.
struct Bridge {
    inner: Option<MixerSource>,
    slot: Arc<std::sync::Mutex<Option<MixerSource>>>,
    channels: u16,
    /// Samples handed out, to give the mixer back on a frame boundary (else the next
    /// device would get the channels swapped).
    n: u64,
}

impl Iterator for Bridge {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        self.n += 1;
        Some(self.inner.as_mut().and_then(Iterator::next).unwrap_or(0.0))
    }
}

impl rodio::Source for Bridge {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner
            .as_ref()
            .map_or(std::num::NonZero::new(self.channels.max(1)).unwrap(), |s| {
                s.channels()
            })
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner
            .as_ref()
            .map_or(std::num::NonZero::new(48_000).unwrap(), |s| s.sample_rate())
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(mut source) = self.inner.take() {
            while !self.n.is_multiple_of(self.channels.max(1) as u64) {
                source.next();
                self.n += 1;
            }
            *self.slot.lock().unwrap() = Some(source);
        }
    }
}

/// How often to look for a new default device while playing.
const DEVICE_CHECK: Duration = Duration::from_secs(1);

pub fn spawn(
    volume: f32,
    log_volume: bool,
    device: Option<String>,
    events: Sender<AudioEvent>,
    wake: impl Fn() + Send + 'static,
) -> AudioHandle {
    let (tx, rx) = unbounded();
    let status = Arc::new(AudioStatus::default());
    status.volume.store(volume.to_bits(), Ordering::Relaxed);
    status.log_volume.store(log_volume, Ordering::Relaxed);
    status
        .applied_speed
        .store(1.0f32.to_bits(), Ordering::Relaxed);
    let st = status.clone();
    std::thread::Builder::new()
        .name("audio".into())
        .spawn({
            let tx = tx.clone();
            move || run(rx, tx, st, volume, device, events, wake)
        })
        .expect("spawn audio thread");
    AudioHandle { tx, status }
}

// COMMANDZTAIN_BUILD4_SCREEN_OFF: this guard belongs to the audio worker, not
// the UI event loop. Windows execution-state requests are thread-scoped.
#[derive(Default)]
struct PlaybackPowerGuard {
    held: bool,
    #[cfg(windows)]
    last_attempt: Option<(bool, Instant)>,
}

impl PlaybackPowerGuard {
    fn set(&mut self, needed: bool) {
        #[cfg(not(windows))]
        let _ = needed;
        #[cfg(windows)]
        {
            use windows::Win32::System::Power::{
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            if self.held == needed {
                return;
            }
            // A failure should not flood logs on the 100 ms audio poll.
            if self
                .last_attempt
                .is_some_and(|(want, at)| want == needed && at.elapsed() < Duration::from_secs(2))
            {
                return;
            }
            self.last_attempt = Some((needed, Instant::now()));
            let flags = if needed {
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            // No ES_DISPLAY_REQUIRED or away mode: the screen may turn off, and
            // Windows still handles explicitly requested sleep and hibernation.
            if unsafe { SetThreadExecutionState(flags) }.0 != 0 {
                self.held = needed;
                log::info!(
                    "screen-off playback: system sleep request {}",
                    if needed { "acquired" } else { "released" }
                );
            } else {
                log::warn!(
                    "screen-off playback: Windows rejected execution state request (active={needed})"
                );
            }
        }
    }
}

impl Drop for PlaybackPowerGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            self.last_attempt = None;
        }
        self.set(false);
    }
}

fn run(
    rx: Receiver<AudioCmd>,
    tx: Sender<AudioCmd>,
    status: Arc<AudioStatus>,
    volume: f32,
    device: Option<String>,
    events: Sender<AudioEvent>,
    wake: impl Fn(),
) {
    let mut output = Output::new(tx.clone(), &status, device);
    if output.sink.is_none() {
        let _ = events.send(AudioEvent::Error("No audio output device".into()));
        wake();
    }
    let mut player = Player::connect_new(&output.mixer);
    player.set_volume(slider_gain(&status, volume));
    // The playing source's fade-out control (see `Meter`).
    let mut fade_out = Arc::new(AtomicU32::new(0));
    // Songs fading out under the current one (more than one only for a moment).
    let mut fading: Vec<Fading> = Vec::new();
    // Whether `Ending` went out for this generation.
    let mut ending_sent = false;
    // The playing song's length. Not `status.duration()` at a handoff: the UI has
    // already put the next song's there.
    let mut length: Option<Duration> = None;

    // Generation of the source currently in the player (0 = nothing loaded).
    let mut current: u64 = 0;
    let mut shared: Option<Arc<Shared>> = None;
    // The player counts position from when a source was appended; a swapped-in
    // seeked decoder starts at `offset`.
    let mut offset = Duration::ZERO;
    // Whether the playing decoder can seek in place (it indexed the whole file).
    let mut seekable = false;
    // Settings requested by the UI; keep audio rate fixed per decoder so progress
    // and seeks remain on the song's original timeline even after changes.
    let (mut requested_speed, mut requested_pitch) = (1.0f32, 0i32);
    let mut active_speed = 1.0f32;
    // Latest seek; a slower, older seek's decoder must not land after a newer one.
    let mut seek_seq: u64 = 0;
    let seek_job: Arc<std::sync::Mutex<Option<SeekJob>>> = Default::default();
    let seek_busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Dev hook: YTM_DEVICE_LOST=<secs> acts as if the output device disconnected that
    // long into the first song (the error callback firing for a device that's gone).
    let mut dev_lost = std::env::var("YTM_DEVICE_LOST")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .map(Duration::from_secs_f32);
    let mut keep_awake = false;
    let mut power = PlaybackPowerGuard::default();
    loop {
        // Include the outgoing song during a handoff. Paused sources do not hold
        // a power request, and the setting never changes the Windows power plan.
        let active = (current != 0 && !player.is_paused() && !player.empty())
            || fading
                .iter()
                .any(|f| !f.player.is_paused() && !f.player.empty());
        power.set(keep_awake && active && output.sink.is_some());
        // Poll while playing so the position stays fresh and the end is noticed; idle otherwise.
        let timeout = if (current != 0 || !fading.is_empty()) && !player.is_paused() {
            Duration::from_millis(100)
        } else if power.held {
            // If releasing the request failed, retry even while idle.
            Duration::from_secs(2)
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(timeout) {
            Ok(AudioCmd::Start {
                generation,
                decoder,
                shared: s,
                at,
            }) => {
                if generation != status.wanted_gen.load(Ordering::Relaxed) {
                    log::debug!("audio: dropping stale generation {generation}");
                    continue;
                }
                log::debug!("audio: start generation {generation}");
                status.reset_live_wave();
                if let Ok(mut waveform) = status.waveform.lock() {
                    *waveform = None;
                }
                if output.sink.is_none() || output.default_changed() {
                    output.open(tx.clone(), &status);
                }
                player.clear();
                let gain = norm_gain(&status, Some(&s));
                log::info!(
                    "audio: loudness {:?} dB, normalization gain {gain:.3}",
                    s.loudness_db
                );
                player.set_volume(
                    slider_gain(
                        &status,
                        f32::from_bits(status.volume.load(Ordering::Relaxed)),
                    ) * gain,
                );
                // Fade in only over a song still playing, both over the same length.
                fading.retain(|f| {
                    if f.player.empty() {
                        if let Some(s) = &f.shared {
                            s.cancel();
                        }
                        false
                    } else {
                        true
                    }
                });
                let skip_len = status.crossfade_ms.load(Ordering::Relaxed);
                let natural_len = mix_ms(&status, length);
                let mut fade_in = 0;
                for f in fading.iter_mut().filter(|f| f.waiting.is_some()) {
                    // A song that ended on its own gets the full phrase; a skip stays quick.
                    fade_in = f.start(
                        if f.natural { natural_len } else { skip_len },
                        status.automix.load(Ordering::Relaxed),
                    );
                    log::debug!("audio: crossfade into generation {generation} over {fade_in} ms");
                }
                fade_out = Arc::new(AtomicU32::new(0));
                let mix = fade_in > 0 && status.automix.load(Ordering::Relaxed);
                status.bpm.store(
                    s.tempo.get().copied().flatten().unwrap_or(0.0).to_bits(),
                    Ordering::Relaxed,
                );
                status.mix_duration_ms.store(fade_in, Ordering::Relaxed);
                status.mix_active.store(mix, Ordering::Relaxed);
                status.mix_generation.store(generation, Ordering::Release);
                let (processed, speed) = TimePitch::new(decoder, requested_speed, requested_pitch);
                active_speed = speed;
                status
                    .applied_speed
                    .store(speed.to_bits(), Ordering::Relaxed);
                player.append(Meter::new(
                    processed,
                    status.clone(),
                    fade_in,
                    fade_out.clone(),
                    mix,
                    s.tempo.clone(),
                ));
                player.play();
                // 0 means the stream didn't say; keep the length the UI already knows.
                if s.duration_ms > 0 {
                    status.duration_ms.store(s.duration_ms, Ordering::Relaxed);
                }
                length = status.duration();
                if let Some(old) = shared.replace(s.clone())
                    && !Arc::ptr_eq(&old, &s)
                {
                    old.cancel();
                }
                current = generation;
                status.playing_gen.store(generation, Ordering::Relaxed);
                status.set_position(at.as_millis() as u64);
                offset = at;
                seekable = !at.is_zero();
                ending_sent = false;
                status.playing.store(true, Ordering::Relaxed);
            }
            Ok(AudioCmd::Replace {
                generation,
                seek,
                decoder,
                at,
                seekable: s,
            }) => {
                if generation != current || seek != seek_seq {
                    continue;
                }
                log::debug!("audio: seek to {at:?} via new decoder (seekable: {s})");
                seekable = s;
                let paused = player.is_paused();
                player.clear();
                fade_out = Arc::new(AtomicU32::new(0));
                let analysis = shared
                    .as_ref()
                    .expect("a current generation has a stream")
                    .tempo
                    .clone();
                let (processed, speed) = TimePitch::new(decoder, requested_speed, requested_pitch);
                active_speed = speed;
                status
                    .applied_speed
                    .store(speed.to_bits(), Ordering::Relaxed);
                player.append(Meter::new(
                    processed,
                    status.clone(),
                    0,
                    fade_out.clone(),
                    false,
                    analysis,
                ));
                if !paused {
                    player.play();
                }
                offset = at;
            }
            Ok(AudioCmd::AnalyzeWaveform { generation }) => {
                if generation != current || generation == 0 {
                    continue;
                }
                if let Some(s) = shared.as_ref() {
                    // Analysing a file in use would delay the playback decoder's reads.
                    // Only analyse completely buffered, modest-sized songs; do not
                    // download duplicate audio, or retain very long streams.
                    if s.total > 0
                        && s.total <= 30 * 1024 * 1024
                        && s.duration_ms > 0
                        && s.duration_ms <= 12 * 60 * 1000
                    {
                        let weak = Arc::downgrade(s);
                        let status = Arc::clone(&status);
                        let _ = std::thread::Builder::new()
                            .name("commandztain-waveform".to_owned())
                            .spawn(move || {
                                for _ in 0..400 {
                                    if status.playing_gen.load(Ordering::Relaxed) != generation {
                                        return;
                                    }
                                    let Some(buffer) = weak.upgrade() else {
                                        return;
                                    };
                                    if buffer.is_complete() {
                                        if let Some(peaks) =
                                            analyse_waveform(buffer, &status, generation)
                                            && status.playing_gen.load(Ordering::Relaxed)
                                                == generation
                                        {
                                            if let Ok(mut saved) = status.waveform.lock() {
                                                *saved = Some((generation, Arc::new(peaks)));
                                            }
                                        }
                                        return;
                                    }
                                    drop(buffer);
                                    std::thread::sleep(Duration::from_millis(350));
                                }
                            });
                    }
                }
            }
            Ok(AudioCmd::KeepAwakeDuringPlayback(on)) => {
                keep_awake = on;
            }
            Ok(AudioCmd::Pause) => {
                log::debug!(
                    "audio: pause at {:?}",
                    track_position(offset, &player, active_speed)
                );
                player.pause();
                fading.iter().for_each(|f| f.player.pause());
                status.playing.store(false, Ordering::Relaxed);
                // So the UI (and the system media controls it syncs) see it even when idle.
                wake();
            }
            Ok(AudioCmd::Resume) => {
                log::debug!("audio: resume (generation {current})");
                if current != 0 {
                    // Headphones may have come back (or gone) while paused.
                    if output.sink.is_none() || output.default_changed() {
                        output.open(tx.clone(), &status);
                    }
                    player.play();
                    fading.iter().for_each(|f| f.player.play());
                    status.playing.store(true, Ordering::Relaxed);
                    wake();
                }
            }
            // One crossfade at a time: skipping again mid-fade cuts over (below) instead
            // of piling a third song on.
            Ok(AudioCmd::Handoff)
                if mix_ms(&status, length) > 0
                    && current != 0
                    && !player.is_paused()
                    && !player.empty()
                    && fading.iter().all(|f| f.player.empty()) =>
            {
                // Keeps playing at full volume until the next song starts (see `Start`).
                let left = length.map(|d| {
                    d.saturating_sub(track_position(offset, &player, active_speed))
                        .div_f32(active_speed)
                });
                log::debug!("audio: handing off from generation {current}, {left:?} left");
                let old = std::mem::replace(&mut player, Player::connect_new(&output.mixer));
                fading.push(Fading {
                    player: old,
                    offset,
                    speed: active_speed,
                    shared: shared.take(),
                    out: fade_out.clone(),
                    waiting: Some((Instant::now(), length)),
                    natural: ending_sent,
                });
                current = 0;
                status.playing_gen.store(0, Ordering::Relaxed);
                status.playing.store(false, Ordering::Relaxed);
                status.set_position(0);
            }
            Ok(cmd @ (AudioCmd::Stop | AudioCmd::Handoff)) => {
                if matches!(cmd, AudioCmd::Handoff) {
                    // Skipping again mid-crossfade: everything playing goes, quickly enough
                    // to sound like a cut but without a click, and the next song comes in
                    // at full volume.
                    for f in fading.iter_mut() {
                        f.waiting = None;
                        f.out.store(QUICK_FADE_MS, Ordering::Relaxed);
                    }
                    log::debug!("audio: skipped mid-crossfade, cutting over");
                    if current != 0 && !player.is_paused() && !player.empty() {
                        fade_out.store(QUICK_FADE_MS, Ordering::Relaxed);
                        let old =
                            std::mem::replace(&mut player, Player::connect_new(&output.mixer));
                        fading.push(Fading {
                            player: old,
                            offset,
                            speed: active_speed,
                            shared: shared.take(),
                            out: fade_out.clone(),
                            waiting: None,
                            natural: false,
                        });
                    } else {
                        player.clear();
                    }
                } else {
                    player.clear();
                    fading.clear();
                }
                current = 0;
                status.playing_gen.store(0, Ordering::Relaxed);
                status.mix_active.store(false, Ordering::Relaxed);
                status.mix_generation.store(0, Ordering::Release);
                // Also stops a seek still waiting on this download.
                if let Some(old) = shared.take() {
                    old.cancel();
                }
                status.playing.store(false, Ordering::Relaxed);
                status.set_position(0);
            }
            Ok(cmd @ (AudioCmd::Seek(_) | AudioCmd::SeekLive { .. })) => {
                let (pos, live) = match cmd {
                    AudioCmd::SeekLive { pos, at } => (pos + at.elapsed(), Some((pos, at))),
                    AudioCmd::Seek(pos) => (pos, None),
                    _ => unreachable!(),
                };
                seek_seq += 1;
                if current == 0 {
                    continue;
                }
                // Seeking ends a crossfade: the new song alone from here.
                for f in &fading {
                    f.out.store(QUICK_FADE_MS, Ordering::Relaxed);
                }
                // A seekable decoder already indexed the (fully downloaded) file.
                if seekable
                    && (active_speed - 1.0).abs() < 0.001
                    && requested_pitch == 0
                    && (requested_speed - 1.0).abs() < 0.001
                    && player.try_seek(pos).is_ok()
                {
                    log::debug!("audio: seek to {pos:?} in place");
                    offset = Duration::ZERO;
                    status.set_position(pos.as_millis() as u64);
                    continue;
                }
                // The playing decoder was opened non-seekable for a fast start. Build a
                // seekable one over the same buffer off-thread (it needs every fragment
                // header, so it may wait for the download) and swap it in. Back to the
                // start, a fresh non-seekable decoder is enough and opens at once.
                if let Some(s) = shared.clone() {
                    // One builder at a time, always for the latest seek: a burst of seeks
                    // (a jam catching up) mustn't pile up threads waiting on the download.
                    *seek_job.lock().unwrap() = Some(SeekJob {
                        shared: s,
                        pos,
                        live,
                        generation: current,
                        seek: seek_seq,
                    });
                    if !seek_busy.swap(true, Ordering::AcqRel) {
                        let (job, busy, tx, events) = (
                            seek_job.clone(),
                            seek_busy.clone(),
                            tx.clone(),
                            events.clone(),
                        );
                        std::thread::spawn(move || {
                            loop {
                                let next = job.lock().unwrap().take();
                                match next {
                                    Some(j) => build_seek(j, &tx, &events),
                                    None => {
                                        busy.store(false, Ordering::Release);
                                        // A seek that came in just now finds `busy` already false, or is taken here.
                                        if job.lock().unwrap().is_none()
                                            || busy.swap(true, Ordering::AcqRel)
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }
            Ok(AudioCmd::DeviceLost) => {
                let was = output.device.clone();
                output.open(tx.clone(), &status);
                // The device itself went away, not a hiccup on the same one: pause, as
                // unplugging headphones does, rather than carry on out of the speakers.
                if output.device != was
                    && !player.is_paused()
                    && (current != 0 || !fading.is_empty())
                {
                    log::info!("audio: output device gone, pausing");
                    player.pause();
                    fading.iter().for_each(|f| f.player.pause());
                    status.playing.store(false, Ordering::Relaxed);
                    wake();
                }
            }
            Ok(AudioCmd::SetDevice(id)) => {
                log::info!("audio: output device set to {id:?}");
                output.preferred = id;
                if output.default_changed() || output.sink.is_none() {
                    output.open(tx.clone(), &status);
                }
            }
            Ok(AudioCmd::ResetEffectsForNextSong) => {
                requested_speed = 1.0;
                requested_pitch = 0;
                log::debug!("audio: effects reset for incoming song (1.00x, 0 st)");
            }
            Ok(AudioCmd::Effects { speed, semitones }) => {
                if (requested_speed - speed).abs() >= 0.001 || requested_pitch != semitones {
                    requested_speed = speed;
                    requested_pitch = semitones;
                    // Rebuild the decoder asynchronously at its current song-time
                    // position. Never reinterpret the existing audio stream in place.
                    if current != 0 {
                        let pos = track_position(offset, &player, active_speed);
                        let _ = tx.send(AudioCmd::Seek(pos));
                    }
                    log::info!("audio: effects requested speed={speed:.2} pitch={semitones:+}st");
                }
            }
            Ok(AudioCmd::Volume(v)) => {
                let v = slider_gain(&status, v);
                player.set_volume(v * norm_gain(&status, shared.as_deref()));
                for f in &fading {
                    f.player
                        .set_volume(v * norm_gain(&status, f.shared.as_deref()));
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
        }

        if current != 0
            && dev_lost.is_some_and(|at| track_position(offset, &player, active_speed) >= at)
        {
            dev_lost = None;
            log::info!("audio: dev hook: output device lost");
            output.sink = None;
            output.device = Some("dev-hook-gone".into());
            output.lost.store(true, Ordering::Relaxed);
            let _ = tx.send(AudioCmd::DeviceLost);
        }
        // Follow the default device while playing (headphones connecting take over).
        // A failed device is `DeviceLost`'s to handle (it decides whether to pause).
        if (current != 0 || !fading.is_empty())
            && !player.is_paused()
            && output.checked.elapsed() >= DEVICE_CHECK
            && !output.lost.load(Ordering::Relaxed)
            && (output.sink.is_none() || output.default_changed())
        {
            output.open(tx.clone(), &status);
        }
        if !fading.is_empty() {
            if let Some(f) = fading.iter().find(|f| f.natural) {
                status.sample_outgoing(
                    f.position(),
                    !f.player.is_paused() && !f.player.empty(),
                    f.speed,
                );
            }
            // The next song is taking too long: don't hold this one up any longer.
            for f in fading.iter_mut().filter(|f| {
                !f.natural
                    && !status.automix.load(Ordering::Relaxed)
                    && f.waiting.is_some_and(|(at, _)| at.elapsed() > HANDOFF_WAIT)
            }) {
                let len = if f.natural {
                    mix_ms(&status, length)
                } else {
                    status.crossfade_ms.load(Ordering::Relaxed)
                };
                log::debug!(
                    "audio: next song not ready, fading out over {} ms",
                    f.start(len, status.automix.load(Ordering::Relaxed))
                );
            }
            fading.retain(|f| {
                if f.player.empty() {
                    if let Some(s) = &f.shared {
                        s.cancel();
                    }
                    false
                } else {
                    true
                }
            });
            if fading.is_empty() {
                status.mix_active.store(false, Ordering::Relaxed);
                wake();
                log::debug!("audio: crossfade done");
            }
        }
        if current != 0 {
            let pos = track_position(offset, &player, active_speed);
            status.set_position(pos.as_millis() as u64);
            // Start the next song early, to crossfade into it. Not for songs barely
            // longer than the fade.
            let crossfade = Duration::from_millis(mix_ms(&status, length) as u64);
            if !ending_sent
                && !player.is_paused()
                && !player.empty()
                && !crossfade.is_zero()
                && let Some(d) = length
                && d > crossfade * 2
                && pos + crossfade.mul_f32(active_speed) >= d
                && shared.as_ref().is_some_and(|s| s.error().is_none())
            {
                ending_sent = true;
                status.sample_outgoing(pos, !player.is_paused(), active_speed);
                let _ = events.send(AudioEvent::Ending {
                    generation: current,
                });
                wake();
            }
            if player.empty() {
                let at = track_position(offset, &player, active_speed);
                let error = shared.as_ref().and_then(|s| s.error());
                // CZ_SKIP_GUARD_V2: a decoder may exhaust its samples before a
                // truncated addon stream reports an error. Only queue-advance
                // when the audio finished near its expected end. Track position
                // is source time, including tempo/pitch processing and seeks.
                let prematurely_ended = length.is_some_and(|duration| {
                    duration >= Duration::from_secs(30)
                        && duration.saturating_sub(at) > Duration::from_secs(8)
                        && at.as_secs_f64() < duration.as_secs_f64() * 0.95
                });
                let event = match error {
                    Some(reason) => AudioEvent::Interrupted {
                        generation: current,
                        at,
                        reason,
                    },
                    None if prematurely_ended => {
                        log::warn!(
                            "audio: decoder ended unexpectedly at {:?} of {:?}; recovering current track",
                            at,
                            length
                        );
                        AudioEvent::Interrupted {
                            generation: current,
                            at,
                            reason: "decoder reached end before expected track duration".into(),
                        }
                    }
                    None => AudioEvent::Finished {
                        generation: current,
                    },
                };
                let _ = events.send(event);
                current = 0;
                status.playing_gen.store(0, Ordering::Relaxed);
                shared = None;
                status.playing.store(false, Ordering::Relaxed);
                wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_waveform_records_real_recent_levels() {
        let status = AudioStatus::default();
        status.record_wave_level(0.25);
        status.record_wave_level(0.8);
        let history = status.live_wave();
        assert_eq!(history[30], 0.25);
        assert_eq!(history[31], 0.8);
        assert!(history[..30].iter().all(|&value| value == 0.0));
        for _ in 0..33 {
            status.record_wave_level(0.5);
        }
        assert!(status.live_wave().iter().all(|&v| v == 0.5));
        status.reset_live_wave();
        assert!(status.live_wave().iter().all(|&v| v == 0.0));
    }

    #[test]
    fn seekable_waveform_requests_once_per_generation() {
        let status = AudioStatus::default();
        assert!(!status.request_waveform(0));
        assert!(status.request_waveform(12));
        assert!(!status.request_waveform(12));
        assert!(status.request_waveform(13));
    }

    #[test]
    fn unity_effects_passthrough_preserves_samples() {
        use std::num::NonZeroU16;
        use std::num::NonZeroU32;
        let original = vec![0.0, -0.25, 0.25, 0.125, 1.0, -1.0];
        let decoder = rodio::buffer::SamplesBuffer::new(
            NonZeroU16::new(2).unwrap(),
            NonZeroU32::new(48_000).unwrap(),
            original.clone(),
        );
        let (source, speed) = TimePitch::new(decoder, 1.0, 0);
        assert_eq!(speed, 1.0);
        assert_eq!(source.collect::<Vec<_>>(), original);
    }

    #[test]
    fn outgoing_clock_survives_incoming_position_reset() {
        let status = AudioStatus::default();
        status.sample_outgoing(Duration::from_secs(180), false, 1.0);
        status.set_position(0);
        assert_eq!(status.outgoing_position(), Duration::from_secs(180));
        status.set_position(2500);
        assert_eq!(status.outgoing_position(), Duration::from_secs(180));
    }

    #[test]
    fn paused_outgoing_clock_does_not_extrapolate() {
        let status = AudioStatus::default();
        status.sample_outgoing(Duration::from_secs(42), false, 1.0);
        status.outgoing_sampled_at.store(0, Ordering::Relaxed);
        assert!(!status.outgoing_playing());
        assert_eq!(status.outgoing_position(), Duration::from_secs(42));
    }

    #[test]
    fn crossfade_ramps_mirror_each_other_and_end_the_fading_song() {
        use std::num::NonZero;
        // 1 kHz mono of full-scale samples: 1 ms = 1 sample.
        let ones = || {
            rodio::buffer::SamplesBuffer::new(
                NonZero::new(1).unwrap(),
                NonZero::new(1000).unwrap(),
                vec![1.0; 1000],
            )
        };
        let status = Arc::new(AudioStatus::default());
        let out = Arc::new(AtomicU32::new(0));
        let mut incoming = Meter::new(
            ones(),
            status.clone(),
            100,
            Arc::new(AtomicU32::new(0)),
            false,
            Default::default(),
        );
        let mut outgoing = Meter::new(ones(), status, 0, out.clone(), false, Default::default());
        assert_eq!(outgoing.next(), Some(1.0));
        out.store(100, Ordering::Relaxed);
        let (a, b): (Vec<f32>, Vec<f32>) = (0..100)
            .map(|_| (incoming.next().unwrap(), outgoing.next().unwrap()))
            .unzip();
        assert_eq!(a[0], 0.0);
        assert_eq!(b[0], 1.0);
        // One comes up exactly as the other goes down.
        for (x, y) in a.iter().zip(&b) {
            assert!((x + y - 1.0).abs() < 1e-4);
        }
        assert!((b[50] - 0.5).abs() < 1e-4);
        assert_eq!(incoming.next(), Some(1.0));
        assert_eq!(outgoing.next(), None);
    }

    #[test]
    fn automix_envelopes_hold_then_exchange_at_sixty_five_percent() {
        use std::num::NonZero;
        let ones = || {
            rodio::buffer::SamplesBuffer::new(
                NonZero::new(1).unwrap(),
                NonZero::new(1000).unwrap(),
                vec![1.0; 1000],
            )
        };
        let status = Arc::new(AudioStatus::default());
        let out = Arc::new(AtomicU32::new(0));
        let mut incoming = Meter::new(
            ones(),
            status.clone(),
            100,
            Arc::new(AtomicU32::new(0)),
            true,
            Default::default(),
        );
        let mut outgoing = Meter::new(ones(), status, 0, out.clone(), false, Default::default());
        assert_eq!(outgoing.next(), Some(1.0));
        out.store(100 | AUTOMIX_FADE, Ordering::Relaxed);
        let (a, b): (Vec<f32>, Vec<f32>) = (0..100)
            .map(|_| (incoming.next().unwrap(), outgoing.next().unwrap()))
            .unzip();
        // The outgoing song keeps the floor through the first third of the overlap.
        assert_eq!(a[25], 0.0);
        assert_eq!(b[25], 1.0);
        // Then one mirrored swap, with no gap and no step at either end.
        for (x, y) in a.iter().zip(&b) {
            assert!((x + y - 1.0).abs() < 1e-4);
        }
        assert!((a[65] - 0.5).abs() < 1e-4);
        assert_eq!(incoming.next(), Some(1.0));
        assert_eq!(outgoing.next(), None);
    }

    #[test]
    fn transition_fx_are_dry_outside_the_blend_and_keep_channels_separate() {
        let mut fx = MixFx::new(48_000, 2).unwrap();
        for i in 0..48_000 {
            let input = (i as f32 * 0.03).sin() * 0.5;
            assert_eq!(fx.process(input, None), input);
            assert_eq!(fx.process(0.0, None), 0.0);
        }
        fx.begin(120.0);
        let mut difference = 0.0;
        for frame in 0..48_000 {
            let input = (frame as f32 * 0.03).sin() * 0.5;
            let ramp = Some(Ramp::MixOut {
                from: 1.0,
                at: frame * 2,
                len: 96_000,
            });
            let left = fx.process(input, ramp);
            let right = fx.process(0.0, ramp);
            assert!(left.is_finite() && left.abs() < 1.0);
            assert_eq!(right, 0.0);
            difference += (left - input).abs();
        }
        assert!(difference > 10.0);
        assert_eq!(fx.process(0.25, None), 0.25);
        assert_eq!(fx.process(-0.25, None), -0.25);
    }

    #[test]
    fn automix_repeat_and_flanger_are_audible() {
        let mut fx = MixFx::new(48_000, 1).unwrap();
        fx.begin(120.0);
        // Two thirds through the blend: the wet path is up.
        let ramp = Some(Ramp::MixOut {
            from: 1.0,
            at: 60_000,
            len: 100_000,
        });
        let out: Vec<f32> = (0..30_000)
            .map(|i| fx.process(if i == 0 { 1.0 } else { 0.0 }, ramp))
            .collect();
        // The flanger's short comb copy sits a few dozen frames behind the impulse.
        let comb: f32 = out[20..200].iter().map(|x| x.abs()).sum();
        assert!(comb > 0.01, "no flanged comb after the impulse: {comb}");
        // The beat repeat brings the impulse back a half beat later (12,000 frames).
        let echo: f32 = out[11_950..12_060].iter().map(|x| x.abs()).sum();
        assert!(echo > 0.01, "no half-beat repeat: {echo}");
    }

    #[test]
    fn enabled_effects_finish_without_changing_the_incoming_position() {
        use std::num::NonZero;
        let rate = 48_000;
        let source = |step: f32| {
            rodio::buffer::SamplesBuffer::new(
                NonZero::new(1).unwrap(),
                NonZero::new(rate).unwrap(),
                (0..rate * 2)
                    .map(|i| (i as f32 * step).sin() * 0.3)
                    .collect::<Vec<_>>(),
            )
        };
        let status = Arc::new(AudioStatus::default());
        status.automix.store(true, Ordering::Relaxed);
        let out = Arc::new(AtomicU32::new(0));
        let mut incoming = Meter::new(
            source(0.04),
            status.clone(),
            1000,
            Default::default(),
            true,
            Default::default(),
        );
        let mut outgoing = Meter::new(
            source(0.03),
            status,
            0,
            out.clone(),
            false,
            Arc::new(OnceLock::from(Some(120.0))),
        );
        assert!(incoming.fx.is_some() && outgoing.fx.is_some());
        assert_eq!(outgoing.by_ref().take(12_000).count(), 12_000);
        out.store(1000 | AUTOMIX_FADE, Ordering::Relaxed);
        for _ in 0..rate {
            let mixed = incoming.next().unwrap() + outgoing.next().unwrap();
            assert!(mixed.is_finite() && mixed.abs() < 1.0);
        }
        assert_eq!(outgoing.next(), None);
        assert_eq!(incoming.next(), Some((rate as f32 * 0.04).sin() * 0.3));
        assert!(incoming.ramp.is_none());
    }

    #[test]
    fn a_quick_fade_retains_the_effect_instead_of_jumping_to_dry() {
        let mut fx = MixFx::new(48_000, 1).unwrap();
        fx.begin(120.0);
        let mut before = 0.0;
        for at in 0..36_000 {
            before = fx.process(
                0.4,
                Some(Ramp::MixOut {
                    from: 1.0,
                    at,
                    len: 48_000,
                }),
            );
        }
        let after = fx.process(
            0.4,
            Some(Ramp::Out {
                from: 0.3,
                at: 0,
                len: 1920,
            }),
        );
        assert!((after - before).abs() < 0.01);
        assert!((after - 0.4).abs() > 0.05);
    }

    #[test]
    fn transition_buffers_are_bounded_and_do_not_grow() {
        for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
            let mut fx = MixFx::new(rate, 2).unwrap();
            let bytes = fx.ring.capacity() * std::mem::size_of::<f32>();
            assert!(bytes <= FX_MAX_FRAMES * 2 * 4);
            let address = fx.ring.as_ptr();
            fx.begin(70.0);
            assert!(fx.beat <= (fx.ring.len() / fx.channels - 1) as f32);
            for at in 0..rate * 2 {
                fx.process(
                    0.1,
                    Some(Ramp::MixOut {
                        from: 1.0,
                        at,
                        len: rate * 2,
                    }),
                );
            }
            assert_eq!(fx.ring.as_ptr(), address);
            assert_eq!(fx.ring.capacity() * 4, bytes);
        }
        assert!(MixFx::new(48_000, 9).is_none());
    }

    #[test]
    fn unknown_tempo_uses_a_finite_tail_and_seek_clears_history() {
        let mut fx = MixFx::new(48_000, 1).unwrap();
        fx.begin(0.0);
        assert!(!fx.rhythmic);
        let mut tail = 0.0;
        for at in 0..48_000 {
            let input = if at == 24_000 { 0.5 } else { 0.0 };
            let sample = fx.process(
                input,
                Some(Ramp::MixOut {
                    from: 1.0,
                    at,
                    len: 48_000,
                }),
            );
            assert!(sample.is_finite() && sample.abs() <= 0.5);
            if at > 24_001 {
                tail += sample.abs();
            }
        }
        assert!(tail > 0.001);
        fx.reset();
        assert!(fx.ring.iter().all(|v| *v == 0.0));
        assert_eq!(fx.process(0.0, None), 0.0);
    }

    #[test]
    fn tempo_analysis_finishes_once_even_for_silence() {
        for silence in [false, true] {
            let mut tempo = Tempo::new(20.0);
            let mut result = None;
            for i in 0..300 {
                result = tempo.push(if !silence && i % 25 == 0 { 1.0 } else { 0.0 });
            }
            assert!(tempo.done);
            if silence {
                assert!(result.is_none());
            } else {
                assert!((result.unwrap() - 120.0).abs() < 1.0);
            }
            let history = tempo.hist;
            for _ in 0..1000 {
                assert!(tempo.push(0.8).is_none());
            }
            assert_eq!(tempo.hist, history);
            assert_eq!(tempo.count, 300);
        }
    }

    #[test]
    fn replacing_a_decoder_reuses_its_completed_analysis() {
        use std::num::NonZero;
        for result in [Some(120.0), None] {
            let analysis = Arc::new(OnceLock::from(result));
            let source = rodio::buffer::SamplesBuffer::new(
                NonZero::new(2).unwrap(),
                NonZero::new(48_000).unwrap(),
                vec![0.0; 4096],
            );
            let status = Arc::new(AudioStatus::default());
            status.automix.store(true, Ordering::Relaxed);
            let mut meter = Meter::new(
                source,
                status,
                0,
                Default::default(),
                false,
                analysis.clone(),
            );
            assert!(meter.tempo.done);
            assert_eq!(meter.by_ref().count(), 4096);
            assert_eq!(meter.tempo.count, 0);
            assert_eq!(analysis.get(), Some(&result));
        }
    }

    #[test]
    fn mix_status_is_bound_to_the_started_generation() {
        let status = AudioStatus::default();
        status.mix_duration_ms.store(12_345, Ordering::Relaxed);
        status.mix_active.store(true, Ordering::Relaxed);
        status.mix_generation.store(7, Ordering::Release);
        assert_eq!(status.mix_duration(6), None);
        assert_eq!(status.mix_duration(7), Some(12.345));
        assert!(status.mixing());
        status.mix_active.store(false, Ordering::Relaxed);
        assert!(!status.mixing());
    }

    #[test]
    fn normalization_only_turns_loud_tracks_down() {
        let status = AudioStatus::default();
        let loud = Shared::new(1, 0, Some(7.29), crate::stream::Format::Aac, None, false);
        let quiet = Shared::new(1, 0, Some(-4.0), crate::stream::Format::Aac, None, false);
        let unknown = Shared::new(1, 0, None, crate::stream::Format::Aac, None, false);
        status.normalize.store(true, Ordering::Relaxed);
        assert!((norm_gain(&status, Some(&loud)) - 0.432).abs() < 0.001);
        assert_eq!(norm_gain(&status, Some(&quiet)), 1.0);
        assert_eq!(norm_gain(&status, Some(&unknown)), 1.0);
        assert_eq!(norm_gain(&status, None), 1.0);
        status.normalize.store(false, Ordering::Relaxed);
        assert_eq!(norm_gain(&status, Some(&loud)), 1.0);
    }

    #[test]
    fn log_volume_keeps_loudness_when_switched() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let audio = AudioHandle {
            tx,
            status: Arc::new(AudioStatus::default()),
        };
        audio.set_volume(0.125);
        audio.set_log_volume(true);
        assert!((audio.volume() - 0.5).abs() < 1e-6);
        assert!((slider_gain(&audio.status, audio.volume()) - 0.125).abs() < 1e-6);
        audio.set_log_volume(true);
        assert!((audio.volume() - 0.5).abs() < 1e-6);
        audio.set_log_volume(false);
        assert!((audio.volume() - 0.125).abs() < 1e-6);
    }
}

#[cfg(test)]
mod beta63_tests {
    use rodio::Source;
    #[test]
    fn processed_48k_then_44k_uses_next_tracks_rate() {
        let ch = std::num::NonZeroU16::new(2).unwrap();
        let rate = std::num::NonZeroU32::new(48_000).unwrap();
        for (speed, pitch) in [(1.25, 0), (1.0, 2)] {
            let source = rodio::buffer::SamplesBuffer::new(ch, rate, vec![0.0; 48_000 * 2]);
            let (processed, _) = super::TimePitch::new(source, speed, pitch);
            assert!(processed.current_span_len().is_some());
            let (tx, rx) = rodio::queue::queue(false);
            tx.append(processed);
            tx.append(rodio::buffer::SamplesBuffer::new(
                ch,
                std::num::NonZeroU32::new(44_100).unwrap(),
                vec![1.0; 44_100 * 2],
            ));
            let frames = rodio::source::UniformSourceIterator::new(rx, ch, rate)
                .filter(|x| (*x - 1.0).abs() < 1e-3)
                .count()
                / 2;
            assert!(
                (frames as i64 - 48_000).abs() < 200,
                "speed={speed}, pitch={pitch}: next track produced {frames} frames"
            );
        }
    }
}

/// Match the overlap to the actual outgoing tail.
/// Preserve the existing short anti-click ramp.
fn adaptive_fade_length(requested_ms: u32, remaining: Option<Duration>) -> u32 {
    let available = remaining.map_or(u32::MAX, |duration| {
        duration.as_millis().min(u32::MAX as u128) as u32
    });

    requested_ms.min(available).max(QUICK_FADE_MS)
}

#[cfg(test)]
mod commandztain_build61_tests {
    use super::*;

    #[test]
    fn full_crossfade_when_enough_time_remains() {
        assert_eq!(
            adaptive_fade_length(6000, Some(Duration::from_secs(10))),
            6000
        );
    }

    #[test]
    fn late_decoder_shortens_crossfade() {
        assert_eq!(
            adaptive_fade_length(6000, Some(Duration::from_secs(3))),
            3000
        );
    }

    #[test]
    fn short_tail_keeps_anti_click_ramp() {
        assert_eq!(
            adaptive_fade_length(6000, Some(Duration::from_millis(10))),
            QUICK_FADE_MS
        );
    }

    #[test]
    fn unknown_duration_keeps_requested_fade() {
        assert_eq!(adaptive_fade_length(6000, None), 6000);
    }
}

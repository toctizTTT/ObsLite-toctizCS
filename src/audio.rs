//! Audio inputs and a clock-driven mixer.
//!
//! Each input runs on its own thread; the platform code (`platform::audio`) captures 48 kHz
//! stereo f32 and hands it over with `InputShared::deliver`. Loopback capture delivers nothing
//! while the system is silent, so the mixer is driven by the recording clock and pads gaps
//! with silence; this keeps the audio track aligned with the video timestamps. A limiter keeps
//! the sum of the inputs from clipping.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nnnoiseless::DenoiseState;

use crate::media::Clock;
use crate::i18n::tr;

pub use crate::platform::audio::list_devices;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Upper bound on buffered samples per input, so idle inputs never grow unbounded.
const MAX_BUFFERED: usize = SAMPLE_RATE as usize * CHANNELS / 2; // 500 ms
/// Peak below which a meter shows -inf (−60 dB): silence, as far as the UI is concerned.
pub const METER_FLOOR: f32 = 0.001;
/// How often the window draws while a meter moves (15 fps).
pub const METER_FRAME: Duration = Duration::from_millis(66);
/// Latency above which the mixer drops the oldest input samples.
const MAX_LATENCY: usize = SAMPLE_RATE as usize * CHANNELS / 10; // 100 ms
/// The most sound an input hands over at once: 10 ms on Windows, 20 ms with PulseAudio, PipeWire
/// and ScreenCaptureKit.
const BURST: usize = SAMPLE_RATE as usize * CHANNELS / 100 * if cfg!(windows) { 1 } else { 2 };
/// What an input keeps buffered beyond the least it needed in the last second, against jitter. In
/// bursts of 20 ms the next one can be 30 ms away.
const CUSHION: usize = SAMPLE_RATE as usize * CHANNELS / 100 * if cfg!(windows) { 1 } else { 3 };
/// How long the limiter keeps a reduction before giving it back; longer than a cycle of the
/// lowest sounds, so the gain does not wobble within a sustained sound (which distorts it).
const HOLD: f32 = 0.05;
/// How long the limiter then takes to give back most of the volume it took (time constant).
const RELEASE: f32 = 0.2;
/// How long an input that failed while recorded waits before it is opened again, and how long it
/// must then have worked to count as back.
const RETRY: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });
const WORKING: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 1000 });
/// How long the mixer reports limiting after it last happened, so the UI can show it.
const LIMITING_HOLD: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputKind {
    System,
    /// Desktop audio without one process (and its children), by process id: the application
    /// captured on its own, which desktop audio would otherwise repeat.
    SystemExcept(u32),
    Microphone,
    /// The audio of one process (and its children), by process id.
    Application(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// State shared between an input's capture thread, the mixer and the UI.
pub struct InputShared {
    gain: AtomicU32,
    peak: AtomicU32,
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    denoise: AtomicBool,
    /// Whether the meters are on screen: when not, sound starting does not wake the window.
    shown: AtomicBool,
    stop: AtomicBool,
    /// A mixer reads it: opened again if it fails (see `Input::start_with`).
    recorded: AtomicBool,
    buffer: Mutex<VecDeque<f32>>,
    failure: Mutex<Failure>,
    /// Only used by the capture thread; kept while noise suppression is on.
    denoiser: Mutex<Option<Denoiser>>,
    /// Woken when the input starts to make sound, so a silent, idle UI can repaint rarely.
    repaint: Option<eframe::egui::Context>,
}

/// Why an input failed, until it works again.
#[derive(Default)]
struct Failure {
    why: Option<String>,
    /// When its stream was last opened, unless it failed since.
    opened: Option<Instant>,
}

impl InputShared {
    fn new(gain: f32, repaint: Option<eframe::egui::Context>) -> Self {
        Self {
            gain: AtomicU32::new(gain.to_bits()),
            peak: AtomicU32::new(0),
            peak_l: AtomicU32::new(0),
            peak_r: AtomicU32::new(0),
            denoise: AtomicBool::new(false),
            shown: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            recorded: AtomicBool::new(false),
            buffer: Mutex::new(VecDeque::with_capacity(MAX_BUFFERED)),
            failure: Mutex::default(),
            denoiser: Mutex::new(None),
            repaint,
        }
    }

    pub fn set_gain(&self, gain: f32) {
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub fn set_denoise(&self, on: bool) {
        self.denoise.store(on, Ordering::Relaxed);
    }

    pub fn set_shown(&self, shown: bool) {
        self.shown.store(shown, Ordering::Relaxed);
    }

    pub(crate) fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    /// Stereo L/R peak amplitudes (0..1) of the most recent captured block, before gain.
    pub fn stereo_peaks(&self) -> (f32, f32) {
        (f32::from_bits(self.peak_l.load(Ordering::Relaxed)), f32::from_bits(self.peak_r.load(Ordering::Relaxed)))
    }

    /// Why it does not work now. One opened again must have worked for a moment: a device that
    /// opens and fails at once would otherwise be told as back, and as failed, over and over.
    pub fn error(&self) -> Option<String> {
        let mut failure = self.failure.lock().unwrap();
        if failure.opened.is_some_and(|at| at.elapsed() >= WORKING) {
            failure.why = None;
        }
        failure.why.clone()
    }

    /// The capture's stream runs.
    pub(crate) fn opened(&self) {
        self.failure.lock().unwrap().opened = Some(Instant::now());
    }

    /// Whether the capture thread should stop.
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Whether samples from this input are currently recorded or drawn on meters.
    pub(crate) fn is_active(&self) -> bool {
        self.recorded.load(Ordering::Relaxed) || self.shown.load(Ordering::Relaxed)
    }

    /// Captured interleaved stereo samples, for the meter and the mixer (denoised if asked).
    #[allow(dead_code)]
    pub(crate) fn deliver(&self, mut samples: Vec<f32>) {
        self.deliver_slice(&mut samples);
    }

    /// Zero-allocation version of [`Self::deliver`] for backends that reuse a capture scratch buffer.
    pub(crate) fn deliver_slice(&self, samples: &mut [f32]) {
        // A NaN or infinite sample would silence the whole mix in the limiter. Written without a
        // branch, so the compiler can check several samples at once.
        for s in samples.iter_mut() {
            *s = if s.is_finite() { *s } else { 0.0 };
        }
        let active = self.is_active();
        let gain = self.gain();
        let want_denoise = self.denoise.load(Ordering::Relaxed);
        let mut denoiser = self.denoiser.lock().unwrap();
        let denoised = if want_denoise && active && gain > 0.0 {
            Some(denoiser.get_or_insert_with(Denoiser::new).process(samples))
        } else {
            if !want_denoise {
                *denoiser = None;
            }
            None
        };
        drop(denoiser);
        let out_samples: &[f32] = denoised.as_deref().unwrap_or(samples);
        let (peak_l, peak_r) =
            out_samples.as_chunks::<2>().0.iter().fold((0f32, 0f32), |(pl, pr), &[l, r]| (pl.max(l.abs()), pr.max(r.abs())));
        let peak = peak_l.max(peak_r);
        let mut buf = self.buffer.lock().unwrap();
        buf.extend(out_samples.iter().copied());
        let excess = buf.len().saturating_sub(MAX_BUFFERED);
        buf.drain(..excess);
        drop(buf);
        self.peak_l.store(peak_l.to_bits(), Ordering::Relaxed);
        self.peak_r.store(peak_r.to_bits(), Ordering::Relaxed);
        let before = f32::from_bits(self.peak.swap(peak.to_bits(), Ordering::Relaxed));
        // Not `request_repaint`: egui answers an immediate request with two passes.
        if self.shown.load(Ordering::Relaxed)
            && wakes(before, peak, gain)
            && let Some(ctx) = &self.repaint
        {
            ctx.request_repaint_after(Duration::from_millis(1));
        }
    }

    /// Nothing was captured this time: the meter drops to zero.
    pub(crate) fn silent(&self) {
        self.peak.store(0, Ordering::Relaxed);
        self.peak_l.store(0, Ordering::Relaxed);
        self.peak_r.store(0, Ordering::Relaxed);
    }
}

pub struct Input {
    pub kind: InputKind,
    /// The device it was started on; `None` follows the default one.
    pub device: Option<String>,
    pub shared: Arc<InputShared>,
    thread: Option<JoinHandle<()>>,
}

impl Input {
    /// Starts capturing from `device_id`, or the system default device when `None`. `repaint` is
    /// woken when the input goes from silence to sound.
    pub fn start(kind: InputKind, device_id: Option<String>, gain: f32, repaint: Option<eframe::egui::Context>) -> Self {
        let device = device_id.clone();
        Self::start_with(kind, device_id, gain, repaint, move |shared| {
            crate::platform::audio::capture(kind, device.as_deref(), shared).map_err(|e| e.to_string())
        })
    }

    /// Runs the capture on its own thread; tests supply an input without opening a device. One that
    /// fails while it is recorded is started again every `RETRY`: a microphone plugged back in is
    /// heard again in the same recording. Otherwise the next recording starts it again. One that
    /// ends without an error is not: the user stopped it.
    fn start_with(
        kind: InputKind,
        device_id: Option<String>,
        gain: f32,
        repaint: Option<eframe::egui::Context>,
        capture: impl Fn(&InputShared) -> Result<(), String> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(InputShared::new(gain, repaint));
        let thread = thread::Builder::new()
            .name(format!("audio-{kind:?}"))
            .spawn({
                let shared = shared.clone();
                move || {
                    loop {
                        let result = capture(&shared);
                        shared.silent();
                        if shared.stopped() {
                            break;
                        }
                        let ended = result.is_ok();
                        let why = result.err().unwrap_or_else(|| {
                            tr!("la entrada de audio dejó de enviar sonido", "the audio input stopped sending sound").to_owned()
                        });
                        *shared.failure.lock().unwrap() = Failure { why: Some(why), opened: None };
                        // Dropping the input wakes it.
                        let failed = Instant::now();
                        while !shared.stopped() && (ended || failed.elapsed() < RETRY || !shared.recorded.load(Ordering::Relaxed)) {
                            thread::park_timeout(RETRY);
                        }
                        if shared.stopped() {
                            break;
                        }
                    }
                }
            })
            .expect("spawn audio thread");
        Self { kind, device: device_id, shared, thread: Some(thread) }
    }
}

#[cfg(test)]
impl Input {
    /// An input with no device behind it, for tests elsewhere. It runs until stopped, as a
    /// working one does: ending by itself would count as a failed input.
    pub(crate) fn idle(kind: InputKind) -> Self {
        Self::start_with(kind, None, 1.0, None, |shared| {
            while !shared.stopped() {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        })
    }

    /// An input whose capture fails at once.
    #[cfg(windows)]
    pub(crate) fn broken(kind: InputKind, error: &str) -> Self {
        let error = error.to_owned();
        Self::start_with(kind, None, 1.0, None, move |_| Err(error.clone()))
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

/// RNNoise noise suppression (as in OBS's filter). It works on mono 10 ms frames at 48 kHz,
/// so stereo input is downmixed and the result duplicated to both channels.
struct Denoiser {
    state: Box<DenoiseState<'static>>,
    pending: Vec<f32>,
    /// RNNoise's first frame contains artifacts; it is replaced by silence.
    first: bool,
}

impl Denoiser {
    fn new() -> Self {
        Self { state: DenoiseState::new(), pending: Vec::new(), first: true }
    }

    /// Interleaved stereo in, interleaved stereo out, delayed by under one frame.
    fn process(&mut self, stereo: &[f32]) -> Vec<f32> {
        // RNNoise expects 16-bit sample values.
        self.pending.extend(stereo.as_chunks::<2>().0.iter().map(|[l, r]| (l + r) * 0.5 * 32768.0));
        let mut out = Vec::with_capacity(stereo.len() + DenoiseState::FRAME_SIZE * 2);
        let mut frame = [0f32; DenoiseState::FRAME_SIZE];
        for input in self.pending.as_chunks::<{ DenoiseState::FRAME_SIZE }>().0 {
            self.state.process_frame(&mut frame, input);
            if std::mem::take(&mut self.first) {
                frame.fill(0.0);
            }
            out.extend(frame.iter().flat_map(|s| [s / 32768.0; 2]));
        }
        let done = self.pending.len() / DenoiseState::FRAME_SIZE * DenoiseState::FRAME_SIZE;
        self.pending.drain(..done);
        out
    }
}

/// Mixes the given inputs into 16-bit PCM following the recording clock.
pub struct Mixer {
    stop: Arc<AtomicBool>,
    inputs: Vec<Arc<InputShared>>,
    /// When the inputs last added up to more than full scale.
    limited_at: Arc<Mutex<Option<Instant>>>,
    thread: Option<JoinHandle<()>>,
}

impl Mixer {
    /// Starts mixing once `ready` becomes true (the encoder has restarted `clock`), delivering
    /// PCM blocks to `sink` with their audio track: with `separate`, each input on its own at its
    /// volume (0, 1...) and then the mix; otherwise only the mix, as track 0.
    pub fn start(
        inputs: Vec<Arc<InputShared>>,
        separate: bool,
        ready: Arc<AtomicBool>,
        clock: Arc<Clock>,
        mut sink: impl FnMut(u8, Vec<u8>) + Send + 'static,
    ) -> Self {
        let recorded: Vec<_> = inputs.clone();
        recorded.iter().for_each(|i| i.recorded.store(true, Ordering::Relaxed));
        let stop = Arc::new(AtomicBool::new(false));
        let limited_at: Arc<Mutex<Option<Instant>>> = Arc::default();
        let thread = thread::Builder::new()
            .name("audio-mixer".into())
            .spawn({
                let (stop, limited_at) = (stop.clone(), limited_at.clone());
                move || {
                    while !ready.load(Ordering::Acquire) {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    let clear = || inputs.iter().for_each(|i| i.buffer.lock().unwrap().clear());
                    clear();
                    let mut produced: u64 = 0;
                    let mut mix = Vec::new();
                    let mut sources = vec![Vec::new(); if separate { inputs.len() } else { 0 }];
                    let mut backlogs = vec![Backlog::dry(); inputs.len()];
                    let mut limiter = Limiter::new();
                    // Each track recorded apart is kept within full scale too: an input turned up
                    // past 100 % would be clipped flat on its own track.
                    let mut source_limiters: Vec<Limiter> = sources.iter().map(|_| Limiter::new()).collect();
                    while !stop.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(10));
                        let due = (clock.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as u64;
                        let frames = due.saturating_sub(produced) as usize;
                        if frames == 0 {
                            continue;
                        }
                        produced += frames as u64;
                        mix_block(&inputs, frames * CHANNELS, &mut mix, &mut sources, &mut backlogs);
                        if limiter.process(&mut mix) {
                            *limited_at.lock().unwrap() = Some(Instant::now());
                        }
                        for ((track, source), limiter) in (0..).zip(&mut sources).zip(&mut source_limiters) {
                            limiter.process(source);
                            sink(track, pcm(source));
                        }
                        sink(sources.len() as u8, pcm(&mix));
                    }
                }
            })
            .expect("spawn mixer thread");
        Self { stop, inputs: recorded, limited_at, thread: Some(thread) }
    }

    /// Whether the inputs went over full scale in the last moments, so the limiter is lowering
    /// the volume: a sign that some volume should come down.
    pub fn limiting(&self) -> bool {
        self.limited_at.lock().unwrap().is_some_and(|t| t.elapsed() < LIMITING_HOLD)
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.inputs.iter().for_each(|i| i.recorded.store(false, Ordering::Relaxed));
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 16-bit PCM of `samples`, clipped to full scale.
fn pcm(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes());
    }
    out
}

/// Whether a peak going from `before` to `now` is sound starting after silence, on a meter that
/// shows the input at `gain` (none while muted, more when turned up).
fn wakes(before: f32, now: f32, gain: f32) -> bool {
    before * gain <= METER_FLOOR && now * gain > METER_FLOOR
}

/// Keeps the mix within full scale. Each input is at most full scale, but together they can
/// add up to more, which used to be clipped flat. When that would happen the gain drops at once
/// to just fit, stays there for `HOLD` and recovers over about `RELEASE`; a mix that fits
/// passes unchanged.
struct Limiter {
    gain: f32,
    /// Frames left before the gain starts to recover.
    hold: u32,
    /// Share of the way back to the wanted gain covered per frame.
    release: f32,
}

impl Limiter {
    fn new() -> Self {
        Self { gain: 1.0, hold: 0, release: 1.0 - (-1.0 / (RELEASE * SAMPLE_RATE as f32)).exp() }
    }

    /// Limits interleaved stereo in place; returns whether the mix went over full scale.
    fn process(&mut self, mix: &mut [f32]) -> bool {
        let mut over = false;
        for frame in mix.as_chunks_mut::<CHANNELS>().0 {
            let peak = frame.iter().fold(0f32, |p, s| p.max(s.abs()));
            // Both channels share the gain, so the stereo image does not shift.
            let fit = if peak > 1.0 { 1.0 / peak } else { 1.0 };
            over |= peak > 1.0;
            if fit <= self.gain {
                // Also when a held reduction is just enough: keep holding it.
                if fit < 1.0 {
                    self.hold = (HOLD * SAMPLE_RATE as f32) as u32;
                }
                self.gain = fit;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.gain += (fit - self.gain) * self.release;
            }
            if self.gain < 1.0 {
                frame.iter_mut().for_each(|s| *s *= self.gain);
            }
        }
        over
    }
}

/// The least an input had left buffered after a block, over about a second of audio: what it
/// holds beyond that is delay it does not need, left by a stall (the gap was filled with silence
/// and the late sound then played after it) or by a device a little faster than the clock.
#[derive(Clone)]
struct Backlog {
    least: usize,
    mixed: usize,
    /// Whether the input has sound waiting to go on with. One that ran dry (its first block, sound
    /// after silence, a device opened again) waits for a block and a cushion before it is mixed
    /// again: its sound comes in packets of 10 ms while the mixer takes blocks a little longer
    /// (its 10 ms sleeps last 10.1 to 10.5), so mixed as it came, each block fell a little short
    /// and the sound had a gap of silence in nearly every block until it was ahead by chance.
    primed: bool,
    /// What the input had left after the last block, to tell when nothing more came, and for how
    /// many samples nothing has: a packet can be a block late.
    left: usize,
    waited: usize,
    /// Frames taken fewer (or more) than a block has, stretched (or squeezed) to fill it, for a
    /// device whose clock is a little slower or faster than the PC's: see `mix_block`.
    stretch: isize,
}

impl Backlog {
    /// For an input whose buffer was just emptied, as when the mixer starts.
    fn dry() -> Self {
        Self { primed: false, ..Self::default() }
    }
}

impl Default for Backlog {
    fn default() -> Self {
        Self { least: usize::MAX, mixed: 0, primed: true, left: 0, waited: 0, stretch: 0 }
    }
}

fn mix_block(inputs: &[Arc<InputShared>], samples: usize, out: &mut Vec<f32>, sources: &mut [Vec<f32>], backlogs: &mut [Backlog]) {
    out.clear();
    out.resize(samples, 0.0);
    for (i, (input, backlog)) in inputs.iter().zip(backlogs).enumerate() {
        let gain = input.gain();
        let mut buf = input.buffer.lock().unwrap();
        // Bound latency at once if a device delivers far faster than the clock.
        let excess = buf.len().saturating_sub(samples + MAX_LATENCY);
        buf.drain(..excess);
        // A short sound that never fills a block and a cushion is mixed once nothing more comes.
        if !backlog.primed {
            let waiting = !buf.is_empty() && buf.len() == backlog.left;
            backlog.waited = if waiting { backlog.waited + samples } else { 0 };
            backlog.primed = buf.len() >= samples + CUSHION || backlog.waited >= samples + CUSHION;
        }
        if backlog.stretch != 0 && backlog.primed && buf.len() >= samples + 2 * CHANNELS {
            stretch_block(&mut buf, samples / CHANNELS, backlog.stretch);
        }
        let take = if backlog.primed { buf.len().min(samples) } else { 0 };
        // Ran dry: it waits for a cushion again before going on.
        backlog.primed &= take == samples;
        // Each input on its own too, when they are recorded apart; silence where it fell short.
        let mut source = sources.get_mut(i);
        if let Some(source) = &mut source {
            source.clear();
            source.resize(samples, 0.0);
        }
        // A block longer than an input can hold follows a stall of the mixer (a disk that did not
        // answer): what is left is the newest sound, which goes at the block's end, in its time.
        let at = if samples > MAX_BUFFERED { samples - take } else { 0 };
        for (j, s) in (at..).zip(buf.drain(..take)) {
            out[j] += s * gain;
            if let Some(source) = &mut source {
                source[j] = s * gain;
            }
        }
        // Once a second, give back the delay that was never needed, keeping a cushion. Only a real
        // delay, as each time cuts a piece out of the sound: a little more than a cushion and a
        // burst, what one that has just started can have in hand, is squeezed in below.
        backlog.least = backlog.least.min(buf.len());
        backlog.mixed += samples;
        if !backlog.primed {
            // Nothing in hand between two sounds says nothing of the clock.
            (backlog.least, backlog.mixed, backlog.stretch) = (usize::MAX, 0, 0);
        }
        if backlog.mixed >= SAMPLE_RATE as usize * CHANNELS {
            let extra = if backlog.least > CUSHION + 2 * BURST { backlog.least - CUSHION } else { 0 };
            buf.drain(..extra - extra % CHANNELS);
            // The clocks of the device and the PC are never quite the same: what is in hand slowly
            // runs out (a gap) or grows (a cut). One frame a block is 0.2 %, which is not heard.
            backlog.stretch = match backlog.least {
                least if least < CUSHION / 2 => 1,
                least if extra == 0 && least > CUSHION + BURST / 2 => -1,
                _ => 0,
            };
            (backlog.least, backlog.mixed) = (usize::MAX, 0);
        }
        backlog.left = buf.len();
    }
}

/// Makes the first `frames - stretch` frames of `buf` be `frames`.
fn stretch_block(buf: &mut VecDeque<f32>, frames: usize, stretch: isize) {
    let from = frames.saturating_add_signed(-stretch);
    let at = |i: usize| {
        let (frame, channel) = (i / CHANNELS, i % CHANNELS);
        let place = frame as f32 * from as f32 / frames as f32;
        let sample = |frame: usize| buf[frame * CHANNELS + channel];
        sample(place as usize) + (sample(place as usize + 1) - sample(place as usize)) * place.fract()
    };
    let block: Vec<f32> = (0..frames * CHANNELS).map(at).collect();
    buf.drain(..from * CHANNELS);
    block.into_iter().rev().for_each(|s| buf.push_front(s));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input_with(samples: &[f32], gain: f32) -> Arc<InputShared> {
        let input = InputShared::new(gain, None);
        input.buffer.lock().unwrap().extend(samples);
        Arc::new(input)
    }

    /// Waits up to a second for `done`.
    fn wait_for(done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() && start.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_ended_input_leaves_both_meters_silent() {
        for fails in [false, true] {
            let input = Input::start_with(InputKind::Microphone, None, 1.0, None, move |shared| {
                shared.deliver(vec![0.5, -0.75]);
                assert_eq!(shared.stereo_peaks(), (0.5, 0.75));
                if fails { Err("device disconnected".into()) } else { Ok(()) }
            });
            wait_for(|| input.shared.error().is_some());
            assert_eq!(input.shared.stereo_peaks(), (0.0, 0.0), "frozen meters after capture ended (error: {fails})");
            if fails {
                assert_eq!(input.shared.error().as_deref(), Some("device disconnected"));
            } else {
                assert!(input.shared.error().is_some(), "a clean but unexpected exit was not reported");
            }
        }
    }

    #[test]
    fn an_input_that_fails_comes_back_while_it_is_recorded() {
        // Unplugged at first; from the third time on it works.
        let times = Arc::new(AtomicU32::new(0));
        let input = Input::start_with(InputKind::Microphone, None, 1.0, None, {
            let times = times.clone();
            move |shared| {
                if times.fetch_add(1, Ordering::Relaxed) < 2 {
                    return Err("unplugged".into());
                }
                shared.opened();
                while !shared.stopped() {
                    thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            }
        });
        thread::sleep(RETRY * 3);
        assert_eq!(times.load(Ordering::Relaxed), 1, "opened again with nothing recording it");
        let (ready, clock) = (Arc::new(AtomicBool::new(false)), Arc::new(Clock::new()));
        let mixer = Mixer::start(vec![input.shared.clone()], false, ready, clock, |_, _| {});
        assert_eq!(input.shared.error().as_deref(), Some("unplugged"));
        wait_for(|| input.shared.error().is_none());
        assert_eq!((input.shared.error(), times.load(Ordering::Relaxed)), (None, 3));
        drop(mixer);
        // Removing it, working or waiting to try again, takes no time.
        for input in [input, Input::start_with(InputKind::Microphone, None, 1.0, None, |_| Err("gone".into()))] {
            let removed = Instant::now();
            drop(input);
            assert!(removed.elapsed() < Duration::from_millis(40));
        }
    }

    #[test]
    fn an_input_that_opens_and_fails_at_once_is_not_told_as_back() {
        let input = Input::start_with(InputKind::Microphone, None, 1.0, None, |shared| {
            shared.opened();
            Err("busy".into())
        });
        let _mixer = Mixer::start(vec![input.shared.clone()], false, Arc::default(), Arc::new(Clock::new()), |_, _| {});
        wait_for(|| input.shared.error().is_some());
        for _ in 0..60 {
            assert!(input.shared.error().is_some());
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_unexpected_clean_audio_exit_is_reported_for_retry() {
        let input = Input::start_with(InputKind::Microphone, None, 1.0, None, |_| Ok(()));
        wait_for(|| input.shared.error().is_some());
        assert!(input.shared.error().is_some(), "Settings and the next recording would never retry this input");
    }

    #[test]
    fn stopping_an_audio_input_does_not_report_a_failure() {
        for fails in [false, true] {
            let input = Input::start_with(InputKind::Microphone, None, 1.0, None, move |shared| {
                while !shared.stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                if fails { Err("device closed".into()) } else { Ok(()) }
            });
            let shared = input.shared.clone();
            drop(input);
            assert!(shared.error().is_none(), "the requested stop was reported as an input failure");
        }
    }

    #[test]
    fn a_sleep_of_the_computer_is_not_mixed_as_one_block() {
        let clock = Arc::new(Clock::new());
        let blocks = Arc::new(Mutex::new(Vec::new()));
        let mixer = Mixer::start(vec![input_with(&[], 1.0)], false, Arc::new(AtomicBool::new(true)), clock.clone(), {
            let blocks = blocks.clone();
            move |_, pcm| blocks.lock().unwrap().push(pcm.len())
        });
        thread::sleep(Duration::from_millis(50));
        // Ten minutes asleep: they were allocated, encoded and written at once (and an
        // overnight sleep ran out of memory).
        clock.move_on(Duration::from_secs(600));
        thread::sleep(Duration::from_millis(100));
        drop(mixer);
        let largest = blocks.lock().unwrap().iter().copied().max().unwrap();
        assert!(largest <= SAMPLE_RATE as usize * CHANNELS * 2, "a block of {largest} bytes");
    }

    #[test]
    fn mixes_with_gain_and_pads_silence() {
        let a = input_with(&[0.5, 0.5], 1.0);
        let b = input_with(&[0.2, 0.2, 0.2, 0.2], 0.5);
        let mut out = Vec::new();
        mix_block(&[a.clone(), b], 4, &mut out, &mut [], &mut [Backlog::default(), Backlog::default()]);
        assert_eq!(out, vec![0.6, 0.6, 0.1, 0.1]);
        assert!(a.buffer.lock().unwrap().is_empty());
    }

    #[test]
    fn each_input_is_also_kept_on_its_own_at_its_volume() {
        let a = input_with(&[0.5, 0.5], 1.0);
        let b = input_with(&[0.2, 0.2, 0.2, 0.2], 0.5);
        let (mut out, mut sources) = (Vec::new(), vec![Vec::new(); 2]);
        mix_block(&[a, b], 4, &mut out, &mut sources, &mut [Backlog::default(), Backlog::default()]);
        assert_eq!(out, vec![0.6, 0.6, 0.1, 0.1]);
        assert_eq!(sources, [vec![0.5, 0.5, 0.0, 0.0], vec![0.1, 0.1, 0.1, 0.1]]);
    }

    #[test]
    fn a_track_recorded_apart_turned_up_past_full_scale_is_limited_not_clipped() {
        // Mic/Aux at +12 dB (a gain of 4) with peaks at 0.5: 2.0 on its own track.
        let samples = sine(0.5, 0.5).len();
        let inputs = [input_with(&sine(0.5, 0.5), 4.0), input_with(&sine(0.1, 0.5), 1.0)];
        let (mut mix, mut sources) = (Vec::new(), vec![Vec::new(); 2]);
        mix_block(&inputs, samples, &mut mix, &mut sources, &mut [Backlog::default(), Backlog::default()]);
        let summed = sources[0].clone();
        Limiter::new().process(&mut sources[0]);
        assert!(sources[0].iter().all(|s| s.abs() <= 1.0));
        // Past the first cycle the wave keeps its shape, where clipping would flatten its peaks.
        let ratios: Vec<f32> =
            summed.iter().zip(&sources[0]).skip(SAMPLE_RATE as usize * CHANNELS / 50).filter(|(s, _)| s.abs() > 0.1).map(|(s, o)| o / s).collect();
        let (low, high) = ratios.iter().fold((f32::MAX, 0f32), |(l, h), r| (l.min(*r), h.max(*r)));
        assert!(high - low < 0.01, "gain varied from {low} to {high}");
    }

    /// A 50 Hz tone: low sounds are where a limiter's gain would wobble from cycle to cycle.
    fn sine(amplitude: f32, seconds: f32) -> Vec<f32> {
        let frames = (SAMPLE_RATE as f32 * seconds) as usize;
        (0..frames)
            .flat_map(|i| [amplitude * (i as f32 * 50.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin(); 2])
            .collect()
    }

    #[test]
    fn inputs_adding_up_past_full_scale_are_limited_not_clipped() {
        // Two inputs at 0.7 add up to 1.4.
        let samples = sine(0.7, 0.5).len();
        let inputs = [input_with(&sine(0.7, 0.5), 1.0), input_with(&sine(0.7, 0.5), 1.0)];
        let mut mix = Vec::new();
        mix_block(&inputs, samples, &mut mix, &mut [], &mut [Backlog::default(), Backlog::default()]);
        let summed = mix.clone();
        let limited = Limiter::new().process(&mut mix);
        assert!(mix.iter().all(|s| s.abs() <= 1.0), "nothing left over full scale");
        // Past the first cycle (20 ms) the wave keeps its shape: every sample is scaled by about the
        // same gain, where clipping would leave the peaks at 1/1.4 of the rest.
        let ratios: Vec<f32> =
            summed.iter().zip(&mix).skip(SAMPLE_RATE as usize * CHANNELS / 50).filter(|(s, _)| s.abs() > 0.1).map(|(s, o)| o / s).collect();
        let (low, high) = ratios.iter().fold((f32::MAX, 0f32), |(l, h), r| (l.min(*r), h.max(*r)));
        assert!(high / low < 1.001, "gain varied from {low} to {high}");
        assert!((0.70..0.73).contains(&low), "gain {low} is about 1/1.4");
        assert!(limited);
    }

    #[test]
    fn a_mix_within_full_scale_is_untouched() {
        let mut mix = [sine(0.6, 0.1), sine(-0.4, 0.1)].concat();
        let before = mix.clone();
        let mut limiter = Limiter::new();
        assert!(!limiter.process(&mut mix));
        assert_eq!(mix, before);
    }

    #[test]
    fn only_sound_after_silence_wakes_the_ui() {
        assert!(wakes(0.0, 0.5, 1.0));
        assert!(wakes(METER_FLOOR, 0.01, 1.0));
        assert!(!wakes(0.5, 0.6, 1.0), "already sounding: the UI is repainting anyway");
        assert!(!wakes(0.0, 0.0005, 1.0), "below the floor the meter still shows -inf");
        assert!(!wakes(0.5, 0.0, 1.0));
        assert!(!wakes(0.0, 0.5, 0.0), "muted: the meter shows nothing");
        assert!(!wakes(0.0, 0.003, 0.25), "turned down below the floor");
        assert!(wakes(0.0, 0.0005, 4.0), "turned up above the floor");
    }

    #[test]
    fn denoiser_keeps_the_stream_length_in_whole_frames() {
        let mut d = Denoiser::new();
        let frame = DenoiseState::FRAME_SIZE;
        assert_eq!(d.process(&vec![0.0; 300 * 2]).len(), 0); // under one frame: held back
        assert_eq!(d.process(&vec![0.0; 700 * 2]).len(), 2 * frame * 2); // 1000 mono samples: two frames
        assert_eq!(d.pending.len(), 1000 - 2 * frame);
    }

    #[test]
    fn denoiser_keeps_silence_silent() {
        let output = Denoiser::new().process(&vec![0.0; SAMPLE_RATE as usize * 2]);
        assert!(!output.is_empty());
        assert!(output.iter().all(|s| s.abs() < 1e-4));
    }

    #[test]
    fn a_stall_does_not_leave_the_input_late_for_good() {
        let input = input_with(&[], 1.0);
        let (mut out, mut backlog) = (Vec::new(), [Backlog::default()]);
        let block = SAMPLE_RATE as usize * CHANNELS / 100; // 10 ms, as the mixer runs
        let deliver = |blocks: usize| input.buffer.lock().unwrap().extend(vec![0.5f32; block * blocks]);
        // Steady, then the input's thread stalls for 80 ms and catches up all at once: from then
        // on it has 80 ms waiting at every block, 80 ms of delay against the video.
        for tick in 0..300 {
            match tick {
                100..108 => {}
                108 => deliver(9),
                _ => deliver(1),
            }
            mix_block(std::slice::from_ref(&input), block, &mut out, &mut [], &mut backlog);
        }
        let left = input.buffer.lock().unwrap().len();
        assert!(left <= CUSHION, "{left} samples still waiting: the delay stayed");
    }

    #[test]
    fn after_a_stall_of_the_mixer_the_sound_kept_goes_where_it_was_made() {
        // The mixer was stopped for 2 s, and the input kept the last half second.
        let kept = vec![0.5; MAX_BUFFERED];
        let samples = SAMPLE_RATE as usize * CHANNELS * 2;
        let (mut out, mut sources) = (Vec::new(), [Vec::new()]);
        mix_block(&[input_with(&kept, 1.0)], samples, &mut out, &mut sources, &mut [Backlog::default()]);
        let expected = [vec![0.0; samples - MAX_BUFFERED], kept].concat();
        assert!(out == expected, "in the mix");
        assert!(sources[0] == expected, "on its own track");
    }

    /// Blocks as the mixer takes them, from 10 ms sleeps that last `tick_us`, of an input that
    /// gets a 10 ms packet every 10 ms, so many µs late as `late(packet)` says (`None`: no sound
    /// then), for `ms` milliseconds. Its samples are numbered from 1: 0 is silence, and one cut out
    /// leaves a jump.
    fn mixed_as_it_runs(tick_us: u64, ms: u64, late: impl Fn(u64) -> Option<i64>) -> Vec<f32> {
        let input = input_with(&[], 1.0);
        let mut backlog = [Backlog::dry()];
        let (mut out, mut all, mut produced, mut packets) = (Vec::new(), Vec::new(), 0, 0u64);
        let packet = SAMPLE_RATE as usize * CHANNELS / 100;
        let mut sample = 0;
        for tick in 1..=ms * 1000 / tick_us {
            let now = tick * tick_us;
            while ((packets + 1) * 10_000).saturating_add_signed(late(packets).unwrap_or(0)) <= now {
                if late(packets).is_some() {
                    input.buffer.lock().unwrap().extend((sample + 1..=sample + packet).map(|n| n as f32));
                    sample += packet;
                }
                packets += 1;
            }
            let due = now * SAMPLE_RATE as u64 / 1_000_000;
            let frames = due - produced;
            produced = due;
            mix_block(std::slice::from_ref(&input), frames as usize * CHANNELS, &mut out, &mut [], &mut backlog);
            all.extend_from_slice(&out);
        }
        all
    }

    /// How many silences there are between sounds, and how many places where samples are missing (one
    /// stretched or squeezed by a frame a block has steps of nearly 1).
    fn silences_and_cuts(mixed: &[f32]) -> (usize, usize) {
        let sound: Vec<usize> = (0..mixed.len()).filter(|&i| mixed[i] != 0.0).collect();
        let pairs = || sound.windows(2);
        (pairs().filter(|w| w[1] - w[0] > 1).count(), pairs().filter(|w| (mixed[w[1]] - mixed[w[0]] - 1.0).abs() > 0.6).count())
    }

    #[test]
    fn sound_starting_from_nothing_has_no_gaps_inside() {
        // Recording start, and sound after silence (desktop audio sends nothing while nothing
        // plays): sleeps of 10.1 to 10.5 ms, as measured on Windows. Each sound may start a little
        // late, but once it started it goes on unbroken, with nothing cut out of it later either.
        for tick_us in [10_100, 10_300, 10_500] {
            for start in 20..40 {
                let mixed = mixed_as_it_runs(tick_us, 4000, |p| ((start..start + 130).contains(&p) || p >= start + 140).then_some(0));
                assert_eq!(silences_and_cuts(&mixed), (1, 0), "{tick_us} µs ticks, from packet {start} (one silence, between the two sounds)");
            }
        }
    }

    #[test]
    fn a_late_packet_as_sound_starts_leaves_no_gap() {
        // Now and then a packet up to 5 ms late, also the second one of the sound: a block with
        // nothing new is not yet the end of it.
        for tick_us in [10_100, 10_300, 10_500] {
            for start in 20..40 {
                let mixed = mixed_as_it_runs(tick_us, 3000, |p| (p >= start).then(|| if (p - start) % 3 == 1 { 5_000 } else { 0 }));
                assert_eq!(silences_and_cuts(&mixed), (0, 0), "{tick_us} µs ticks, from packet {start}");
            }
        }
    }

    /// As measured with PulseAudio and PipeWire: 20 ms at once, now and then up to 9 ms late.
    #[cfg(not(windows))]
    #[test]
    fn sound_that_comes_in_bursts_has_no_gaps_as_it_starts() {
        for tick_us in [10_050, 10_200, 10_500] {
            for start in 20..40 {
                let mixed = mixed_as_it_runs(tick_us, 4000, |p| (p >= start).then(|| (1 - p as i64 % 2) * 10_000 + if p / 2 % 3 == 1 { 9_000 } else { 0 }));
                assert_eq!(silences_and_cuts(&mixed), (0, 0), "{tick_us} µs ticks, from packet {start}");
            }
        }
    }

    #[test]
    fn a_device_clock_a_little_off_leaves_no_gaps_and_no_cuts() {
        // Half a thousandth slow or fast, several times what devices are, for a minute.
        for ppm in [500, -500] {
            let mixed = mixed_as_it_runs(10_300, 60_000, |p| Some(p as i64 * ppm / 100));
            assert_eq!(silences_and_cuts(&mixed), (0, 0), "{ppm} millionths late");
        }
    }

    #[test]
    fn a_sound_shorter_than_a_cushion_is_still_mixed() {
        // One 10 ms packet after silence, then nothing more.
        let mixed = mixed_as_it_runs(10_300, 200, |p| (p == 5).then_some(0));
        let sound = mixed.iter().filter(|s| **s != 0.0).count();
        assert_eq!(sound, SAMPLE_RATE as usize * CHANNELS / 100, "all of it, once");
    }

    #[test]
    fn drops_oldest_samples_beyond_latency_bound() {
        let data: Vec<f32> = (0..(MAX_LATENCY + 10)).map(|i| i as f32).collect();
        let a = input_with(&data, 1.0);
        let mut out = Vec::new();
        mix_block(std::slice::from_ref(&a), 4, &mut out, &mut [], &mut [Backlog::default()]);
        // Six oldest samples dropped, then four consumed.
        assert_eq!(out[0], 6.0);
        assert_eq!(a.buffer.lock().unwrap().len(), MAX_LATENCY);
    }

    #[test]
    fn non_finite_samples_are_sanitized_to_silence() {
        let shared = InputShared::new(1.0, None);
        shared.deliver(vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25]);
        assert_eq!(shared.stereo_peaks(), (0.0, 0.25));
        let buf: Vec<f32> = shared.buffer.lock().unwrap().iter().copied().collect();
        assert_eq!(buf, vec![0.0, 0.0, 0.0, 0.25]);
    }

    #[test]
    fn non_finite_input_does_not_silence_or_poison_the_mix() {
        let shared = Arc::new(InputShared::new(1.0, None));
        shared.deliver(vec![f32::INFINITY, 0.5, 0.5, 0.5]);
        let mut out = Vec::new();
        mix_block(&[shared], 4, &mut out, &mut [], &mut [Backlog::default()]);
        let mut limiter = Limiter::new();
        limiter.process(&mut out);
        assert_eq!(out, [0.0, 0.5, 0.5, 0.5]);
    }

    #[test]
    fn rnnoise_is_skipped_while_muted_and_resumes_when_unmuted() {
        let shared = InputShared::new(0.0, None);
        shared.set_denoise(true);
        shared.deliver(vec![0.25; 960]);
        assert!(
            shared.denoiser.lock().unwrap().is_none(),
            "muted channel (gain == 0.0) must not instantiate or run RNNoise"
        );

        shared.set_gain(1.0);
        shared.deliver(vec![0.25; 960]);
        assert!(
            shared.denoiser.lock().unwrap().is_some(),
            "unmuted active channel must resume RNNoise processing"
        );
    }
}

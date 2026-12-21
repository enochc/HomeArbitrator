//! Desktop speech: microphone, Whisper and the system voice.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use super::{model, SpeechEvent, VoiceChoice};
use crate::voice::tidy_transcript;

/// Whisper wants 16 kHz mono.
const RATE: u32 = 16_000;
/// How often the recording loop looks at new audio.
const TICK: Duration = Duration::from_millis(50);

enum Cmd {
    Listen(String),
    Download,
}

/// Records one command at a time and turns it into text. The Whisper model
/// is loaded on first use and kept, so later commands start fast.
pub struct Listener {
    tx: Sender<Cmd>,
    stop: Arc<AtomicBool>,
}

impl Listener {
    pub fn spawn(emit: impl Fn(SpeechEvent) + Send + 'static) -> Self {
        let (tx, rx) = channel::<Cmd>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        whisper_rs::install_logging_hooks();
        thread::Builder::new()
            .name("arbitrator-speech".into())
            .spawn(move || {
                let mut whisper: Option<WhisperContext> = None;
                for cmd in rx {
                    match cmd {
                        Cmd::Download => match model::download(|done, total| emit(SpeechEvent::Download { done, total })) {
                            Ok(_) => {
                                whisper = None;
                                emit(SpeechEvent::ModelReady);
                            }
                            Err(e) => {
                                log::warn!("model download failed: {e}");
                                emit(SpeechEvent::Error("download_failed".into()));
                            }
                        },
                        Cmd::Listen(prompt) => match listen_once(&mut whisper, &stop_t, &prompt, &emit) {
                            Ok(text) => emit(SpeechEvent::Heard(text)),
                            Err(code) => emit(SpeechEvent::Error(code.into())),
                        },
                    }
                }
            })
            .expect("spawn speech thread");
        Listener { tx, stop }
    }

    /// Start recording. Stops by itself after a pause in speech, or when
    /// [`stop`](Self::stop) is called. `prompt` (device and room names) nudges
    /// Whisper toward the words this home uses.
    pub fn listen(&self, prompt: String) {
        self.stop.store(false, Ordering::Release);
        let _ = self.tx.send(Cmd::Listen(prompt));
    }

    /// Stop recording now and transcribe what was heard so far.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub fn download_model(&self) {
        let _ = self.tx.send(Cmd::Download);
    }

    pub fn model_ready(&self) -> bool {
        model::ready()
    }
}

fn listen_once(
    whisper: &mut Option<WhisperContext>,
    stop: &AtomicBool,
    prompt: &str,
    emit: &impl Fn(SpeechEvent),
) -> Result<String, &'static str> {
    let path = model::path().filter(|p| p.is_file()).ok_or("no_model")?;
    // Load before recording, so a broken model fails before the person talks.
    if whisper.is_none() {
        let ctx = WhisperContext::new_with_params(&path, WhisperContextParameters::default()).map_err(|e| {
            log::warn!("could not load {}: {e}", path.display());
            "model_failed"
        })?;
        *whisper = Some(ctx);
    }
    let audio = record(stop, emit)?;
    let Some(audio) = audio else { return Ok(String::new()) };
    emit(SpeechEvent::Transcribing);
    let started = Instant::now();
    let text = transcribe(whisper.as_ref().expect("loaded above"), &audio, prompt)?;
    log::info!("whisper: {:.1} s of audio in {} ms: {text:?}", audio.len() as f32 / RATE as f32, started.elapsed().as_millis());
    Ok(text)
}

/// Record until the speaker pauses (or `stop`), as 16 kHz mono. `None` when
/// nobody spoke.
fn record(stop: &AtomicBool, emit: &impl Fn(SpeechEvent)) -> Result<Option<Vec<f32>>, &'static str> {
    let device = cpal::default_host().default_input_device().ok_or("no_microphone")?;
    let config = device.default_input_config().map_err(|e| {
        log::warn!("microphone config: {e}");
        "mic_failed"
    })?;
    let rate = config.sample_rate();
    let channels = config.channels() as usize;
    let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(rate as usize * 10)));
    let stream = match config.sample_format() {
        SampleFormat::F32 => input::<f32>(&device, &config.into(), channels, rate, buf.clone()),
        SampleFormat::I16 => input::<i16>(&device, &config.into(), channels, rate, buf.clone()),
        SampleFormat::I32 => input::<i32>(&device, &config.into(), channels, rate, buf.clone()),
        SampleFormat::U16 => input::<u16>(&device, &config.into(), channels, rate, buf.clone()),
        other => {
            log::warn!("microphone sample format {other} isn't handled");
            return Err("mic_failed");
        }
    }
    .map_err(|e| {
        log::warn!("microphone stream: {e}");
        "mic_failed"
    })?;
    stream.play().map_err(|e| {
        log::warn!("microphone start: {e}");
        "mic_failed"
    })?;
    emit(SpeechEvent::Listening);

    let mut vad = Vad::default();
    let mut seen = 0usize;
    let outcome = loop {
        thread::sleep(TICK);
        let chunk_rms = {
            let b = buf.lock().unwrap_or_else(|p| p.into_inner());
            let r = rms(&b[seen.min(b.len())..]);
            seen = b.len();
            r
        };
        emit(SpeechEvent::Level((chunk_rms * 8.0).min(1.0)));
        if stop.load(Ordering::Acquire) {
            break Turn::Done;
        }
        match vad.feed(chunk_rms, TICK.as_secs_f32()) {
            Turn::Go => {}
            t => break t,
        }
    };
    drop(stream);
    let samples = std::mem::take(&mut *buf.lock().unwrap_or_else(|p| p.into_inner()));
    match outcome {
        Turn::Nothing => Ok(None),
        _ if samples.is_empty() => Ok(None),
        _ => Ok(Some(resample(&samples, rate, RATE))),
    }
}

fn input<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    rate: u32,
    buf: Arc<Mutex<Vec<f32>>>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = channels.max(1);
    let max_samples = 30 * (rate.max(RATE) as usize);
    device.build_input_stream::<T, _, _>(
        *config,
        move |data: &[T], _| {
            let mut b = buf.lock().unwrap_or_else(|p| p.into_inner());
            // Cap at 30 s so a stuck stop can never grow without bound.
            if b.len() > max_samples {
                return;
            }
            for frame in data.chunks(channels) {
                let sum: f32 = frame.iter().map(|s| f32::from_sample_(*s)).sum();
                b.push(sum / frame.len() as f32);
            }
        },
        |e| log::warn!("microphone: {e}"),
        None,
    )
}

fn transcribe(ctx: &WhisperContext, audio: &[f32], prompt: &str) -> Result<String, &'static str> {
    let mut state = ctx.create_state().map_err(|e| {
        log::warn!("whisper state: {e}");
        "transcribe_failed"
    })?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some("en"));
    params.set_n_threads(thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4) as i32);
    params.set_no_timestamps(true);
    params.set_single_segment(true);
    params.set_suppress_blank(true);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    if !prompt.is_empty() {
        params.set_initial_prompt(prompt);
    }
    // whisper.cpp wants at least a second of audio; pad short commands.
    let mut padded;
    let audio = if audio.len() < RATE as usize + RATE as usize / 10 {
        padded = audio.to_vec();
        padded.resize(RATE as usize + RATE as usize / 10, 0.0);
        &padded[..]
    } else {
        audio
    };
    state.full(params, audio).map_err(|e| {
        log::warn!("whisper: {e}");
        "transcribe_failed"
    })?;
    let raw: String = state.as_iter().filter_map(|s| s.to_str_lossy().ok().map(|t| t.into_owned())).collect::<Vec<_>>().join(" ");
    Ok(tidy_transcript(&raw))
}

/// What the recording loop does next.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Turn {
    Go,
    /// Speech then a pause: transcribe.
    Done,
    /// Nobody spoke.
    Nothing,
}

/// A small energy-based voice detector. The first moments set the room's
/// noise floor; speech is anything well above it; a second of quiet after
/// speech ends the command.
#[derive(Debug, Default)]
struct Vad {
    elapsed: f32,
    floor_sum: f32,
    floor_n: u32,
    heard: bool,
    quiet_for: f32,
}

impl Vad {
    const CALIBRATE_S: f32 = 0.3;
    const PAUSE_S: f32 = 1.0;
    const NO_SPEECH_S: f32 = 7.0;
    const MAX_S: f32 = 15.0;

    fn threshold(&self) -> f32 {
        let floor = if self.floor_n > 0 { self.floor_sum / self.floor_n as f32 } else { 0.0 };
        (floor * 2.5).max(0.012)
    }

    fn feed(&mut self, rms: f32, dt: f32) -> Turn {
        self.elapsed += dt;
        if self.elapsed <= Self::CALIBRATE_S && !self.heard {
            self.floor_sum += rms;
            self.floor_n += 1;
        }
        if rms > self.threshold() && self.elapsed > Self::CALIBRATE_S.min(0.1) {
            self.heard = true;
            self.quiet_for = 0.0;
        } else if self.heard {
            self.quiet_for += dt;
        }
        if self.heard && self.quiet_for >= Self::PAUSE_S {
            return Turn::Done;
        }
        if !self.heard && self.elapsed >= Self::NO_SPEECH_S {
            return Turn::Nothing;
        }
        if self.elapsed >= Self::MAX_S {
            return if self.heard { Turn::Done } else { Turn::Nothing };
        }
        Turn::Go
    }
}

fn rms(s: &[f32]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
}

/// Linear resampling. Plenty for speech headed to Whisper.
fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let n = ((input.len() as f64) / ratio).floor() as usize;
    (0..n)
        .map(|i| {
            let pos = i as f64 * ratio;
            let j = pos as usize;
            let frac = (pos - j as f64) as f32;
            let a = input[j];
            let b = *input.get(j + 1).unwrap_or(&a);
            a + (b - a) * frac
        })
        .collect()
}

/// The system voice. Not `Send` on every platform, so it stays on the UI
/// thread; speaking returns at once.
pub struct Speaker {
    tts: Option<tts::Tts>,
    default_voice: Option<tts::Voice>,
    last_voice: String,
}

impl Default for Speaker {
    fn default() -> Self {
        Self::new()
    }
}

impl Speaker {
    pub fn new() -> Self {
        let tts = tts::Tts::default().map_err(|e| log::warn!("no system voice: {e}")).ok();
        let default_voice = tts.as_ref().and_then(|t| t.voice().ok().flatten());
        Speaker { tts, default_voice, last_voice: String::new() }
    }

    pub fn available(&self) -> bool {
        self.tts.is_some()
    }

    /// English voices first (the server answers in English), then the rest.
    pub fn voices(&self) -> Vec<VoiceChoice> {
        let Some(tts) = &self.tts else { return Vec::new() };
        let mut v: Vec<(bool, VoiceChoice)> = tts
            .voices()
            .unwrap_or_default()
            .into_iter()
            .map(|v| {
                let lang = v.language().to_string();
                (!lang.starts_with("en"), VoiceChoice { id: v.id(), label: format!("{} ({lang})", v.name()) })
            })
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
        v.into_iter().map(|(_, c)| c).collect()
    }

    /// Say `text` in `voice` (an id from [`voices`](Self::voices), empty for
    /// the default) at `volume` percent, cutting off anything still playing.
    pub fn speak(&mut self, text: &str, voice: &str, volume: u8) {
        let Some(tts) = &mut self.tts else { return };
        if voice != self.last_voice {
            if voice.is_empty() {
                if let Some(v) = &self.default_voice {
                    let _ = tts.set_voice(v);
                }
            } else if let Some(v) = tts.voices().unwrap_or_default().into_iter().find(|v| v.id() == voice) {
                let _ = tts.set_voice(&v);
            }
            self.last_voice = voice.to_string();
        }
        if tts.supported_features().volume {
            let (lo, hi) = (tts.min_volume(), tts.max_volume());
            let _ = tts.set_volume(lo + (hi - lo) * volume.min(100) as f32 / 100.0);
        }
        if let Err(e) = tts.speak(text, true) {
            log::warn!("speak: {e}");
        }
    }

    pub fn stop(&mut self) {
        if let Some(tts) = &mut self.tts {
            let _ = tts.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(vad: &mut Vad, rms: f32, secs: f32) -> Turn {
        let mut t = Turn::Go;
        for _ in 0..(secs / 0.05).round() as usize {
            t = vad.feed(rms, 0.05);
            if t != Turn::Go {
                break;
            }
        }
        t
    }

    #[test]
    fn speech_then_a_pause_ends_the_turn() {
        let mut v = Vad::default();
        assert_eq!(run(&mut v, 0.004, 0.5), Turn::Go);
        assert_eq!(run(&mut v, 0.2, 1.5), Turn::Go);
        assert_eq!(run(&mut v, 0.004, 0.5), Turn::Go);
        assert_eq!(run(&mut v, 0.004, 0.6), Turn::Done);
    }

    #[test]
    fn silence_gives_up_and_noise_floor_is_learned() {
        let mut v = Vad::default();
        assert_eq!(run(&mut v, 0.004, 8.0), Turn::Nothing);
        // A loud room: its hum is the floor, not speech.
        let mut v = Vad::default();
        assert_eq!(run(&mut v, 0.03, 8.0), Turn::Nothing);
    }

    #[test]
    fn endless_speech_is_cut_off() {
        let mut v = Vad::default();
        assert_eq!(run(&mut v, 0.0, 0.3), Turn::Go);
        assert_eq!(run(&mut v, 0.3, 20.0), Turn::Done);
        assert!(v.elapsed <= Vad::MAX_S + 0.01);
    }

    #[test]
    fn resamples_to_16k() {
        let input: Vec<f32> = (0..48_000).map(|i| i as f32).collect();
        let out = resample(&input, 48_000, 16_000);
        assert_eq!(out.len(), 16_000);
        assert_eq!(out[1], 3.0);
        assert_eq!(resample(&input[..10], 16_000, 16_000).len(), 10);
    }
}

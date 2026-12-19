//! Speech in and out for push-to-talk.
//!
//! - Desktop: the microphone through `cpal`, speech-to-text with Whisper on
//!   this computer (`whisper-rs`, GPU on Macs), and the system voice through
//!   `tts`. The Whisper model is downloaded once, from Settings.
//! - Android: the phone's own recognizer and voice, through the Kotlin shell
//!   (M5). Until that lands, [`Listener`] and [`Speaker`] say speech isn't
//!   available and the typed box still works.
//!
//! [`Listener`] runs on its own thread and reports through a callback that
//! must hop to the UI thread, like the network worker. [`Speaker`] lives on
//! the UI thread: some system voices need the main thread's run loop.

#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(not(target_os = "android"))]
pub mod model;

#[cfg(not(target_os = "android"))]
pub use desktop::{Listener, Speaker};

#[cfg(target_os = "android")]
pub use android::{Listener, Speaker};

/// What the listener reports.
#[derive(Debug, Clone, PartialEq)]
pub enum SpeechEvent {
    /// Recording started.
    Listening,
    /// Microphone level, 0 to 1, about ten times a second while recording.
    Level(f32),
    /// Recording ended; Whisper is working.
    Transcribing,
    /// What was heard, tidied. Empty when nothing was said.
    Heard(String),
    /// A machine code: `no_model`, `no_microphone`, `mic_failed`,
    /// `model_failed`, `transcribe_failed`, `download_failed`,
    /// `unsupported`.
    Error(String),
    /// Model download progress in bytes; `total` is 0 when unknown.
    Download { done: u64, total: u64 },
    /// The model is on disk and ready.
    ModelReady,
}

/// A system voice the person can pick.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceChoice {
    pub id: String,
    pub label: String,
}

#[cfg(target_os = "android")]
mod android {
    use super::{SpeechEvent, VoiceChoice};

    pub struct Listener {
        emit: Box<dyn Fn(SpeechEvent) + Send>,
    }

    impl Listener {
        pub fn spawn(emit: impl Fn(SpeechEvent) + Send + 'static) -> Self {
            Listener { emit: Box::new(emit) }
        }
        pub fn listen(&self, _prompt: String) {
            (self.emit)(SpeechEvent::Error("unsupported".into()));
        }
        pub fn stop(&self) {}
        pub fn download_model(&self) {
            (self.emit)(SpeechEvent::Error("unsupported".into()));
        }
        pub fn model_ready(&self) -> bool {
            false
        }
    }

    pub struct Speaker;

    impl Speaker {
        pub fn new() -> Self {
            Speaker
        }
        pub fn available(&self) -> bool {
            false
        }
        pub fn voices(&self) -> Vec<VoiceChoice> {
            Vec::new()
        }
        pub fn speak(&mut self, _text: &str, _voice: &str, _volume: u8) {}
        pub fn stop(&mut self) {}
    }
}

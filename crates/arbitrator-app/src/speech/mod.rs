//! Speech in and out for push-to-talk.
//!
//! - Desktop: the microphone through `cpal`, speech-to-text with Whisper on
//!   this computer (`whisper-rs`, GPU on Macs), and the system voice through
//!   `tts`. The Whisper model is downloaded once, from Settings.
//! - Android: the phone's own recognizer and voice, through the Kotlin shell
//!   (`android/`, see android.rs). No model to download.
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
    /// Words heard so far (Android's recognizer shows them live).
    Partial(String),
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
    /// The system voices can be listed now (Android's engine starts late).
    VoicesReady,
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
    use crate::android as shell;

    /// Android's SpeechRecognizer, run by the Kotlin shell on the main
    /// thread. Its news arrives through `MainActivity.nativeSpeech`.
    pub struct Listener;

    impl Listener {
        pub fn spawn(emit: impl Fn(SpeechEvent) + Send + 'static) -> Self {
            shell::set_speech_sink(Box::new(emit));
            Listener
        }
        pub fn listen(&self, prompt: String) {
            if !shell::listen(&prompt) {
                log::warn!("could not reach the activity to listen");
            }
        }
        pub fn stop(&self) {
            shell::stop_listening();
        }
        pub fn download_model(&self) {}
        /// The phone's recognizer needs no download.
        pub fn model_ready(&self) -> bool {
            true
        }
    }

    /// Android's TextToSpeech, through the shell.
    pub struct Speaker;

    impl Default for Speaker {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Speaker {
        pub fn new() -> Self {
            Speaker
        }
        pub fn available(&self) -> bool {
            true
        }
        pub fn voices(&self) -> Vec<VoiceChoice> {
            shell::voices().into_iter().map(|(id, label)| VoiceChoice { id, label }).collect()
        }
        pub fn speak(&mut self, text: &str, voice: &str, volume: u8) {
            shell::speak(text, voice, volume);
        }
        pub fn stop(&mut self) {
            shell::stop_speaking();
        }
    }
}

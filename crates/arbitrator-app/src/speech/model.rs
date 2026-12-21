//! The Whisper model file: where it lives and how it gets there.
//!
//! `base.en` (about 148 MB) is quick on any recent computer and good with
//! short commands. It is downloaded once, when the person asks in Settings,
//! into `<OS data folder>/home-arbitrator/models/`. `ARB_WHISPER_MODEL` points
//! at a model file somewhere else instead (any ggml Whisper model works).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

pub const FILE: &str = "ggml-base.en.bin";
pub const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin";
/// Shown before the download starts.
pub const SIZE_MB: u32 = 148;

/// Where the model is, or would be once downloaded.
pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ARB_WHISPER_MODEL").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    dirs::data_dir().map(|d| d.join("home-arbitrator").join("models").join(FILE))
}

pub fn ready() -> bool {
    path().is_some_and(|p| p.is_file())
}

/// Download the model, reporting `(done, total)` bytes about every megabyte.
/// Writes to a `.part` file first, so a broken download is never mistaken
/// for a model.
pub fn download(progress: impl Fn(u64, u64)) -> Result<PathBuf, String> {
    let path = path().ok_or("no data folder on this system")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(30)).build();
    let res = agent.get(URL).call().map_err(|e| format!("GET {URL}: {e}"))?;
    let total: u64 = res.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let part = path.with_extension("bin.part");
    let download_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&part).map_err(|e| format!("create {}: {e}", part.display()))?;
        let mut reader = res.into_reader();
        let mut buf = vec![0u8; 64 * 1024];
        let (mut done, mut reported) = (0u64, 0u64);
        progress(0, total);
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("download: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| format!("write: {e}"))?;
            done += n as u64;
            if done - reported >= 1 << 20 {
                reported = done;
                progress(done, total);
            }
        }
        file.flush().map_err(|e| format!("write: {e}"))?;
        drop(file);
        if total > 0 && done != total {
            return Err(format!("download stopped at {done} of {total} bytes"));
        }
        std::fs::rename(&part, &path).map_err(|e| format!("rename: {e}"))?;
        progress(done, total);
        Ok(())
    })();
    if download_result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    download_result?;
    Ok(path)
}

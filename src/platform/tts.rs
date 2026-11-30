//! Optional spoken announcement of the applied entry (SAPI `SpVoice`, async). **Owner: Agent D.**
//!
//! One long-lived speech thread owns the COM object (COM is initialised on that thread only).
//! `speak` just queues text on a channel, so it never blocks the caller. A new announcement
//! interrupts the previous one. Any failure (no voice installed, COM error) is logged and ignored.

use std::sync::{OnceLock, mpsc};

use windows::{
    Win32::{
        Media::Speech::{ISpVoice, SPF_ASYNC, SPF_PURGEBEFORESPEAK, SpVoice},
        System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
    },
    core::PCWSTR,
};

/// Longest text we hand to the voice. Entries are short names; this guards against garbage.
const MAX_CHARS: usize = 200;

/// Clean up text for speech: collapse control characters/whitespace, trim, cap the length.
/// `None` if nothing speakable is left.
pub fn speakable(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.chars().take(MAX_CHARS).collect())
}

fn sender() -> &'static mpsc::Sender<String> {
    static SENDER: OnceLock<mpsc::Sender<String>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        let spawned = std::thread::Builder::new()
            .name("tts".into())
            .spawn(move || speech_thread(rx));
        if let Err(e) = spawned {
            tracing::warn!("cannot start the speech thread: {e}");
        }
        tx
    })
}

fn speech_thread(rx: mpsc::Receiver<String>) {
    // SAFETY: COM is initialised once on this thread and never torn down; the voice object
    // never leaves it.
    let voice: Option<ISpVoice> = unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            tracing::warn!("speech unavailable: CoInitializeEx failed ({hr:?})");
            None
        } else {
            match CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL) {
                Ok(v) => Some(v),
                Err(e) => {
                    tracing::warn!("speech unavailable: cannot create SpVoice ({e})");
                    None
                }
            }
        }
    };
    for text in rx {
        let Some(voice) = &voice else { continue };
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32;
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        if let Err(e) = unsafe { voice.Speak(PCWSTR(wide.as_ptr()), flags, None) } {
            tracing::debug!("speak failed: {e}");
        }
    }
}

/// Speak `text` without blocking. No-op if speech is unavailable.
pub fn speak(text: &str) {
    if let Some(text) = speakable(text) {
        let _ = sender().send(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speakable_cleans_text() {
        assert_eq!(speakable("  GT3\tSprint \n"), Some("GT3 Sprint".into()));
        assert_eq!(speakable(""), None);
        assert_eq!(speakable(" \n\t "), None);
        assert_eq!(
            speakable(&"a".repeat(500)).unwrap().chars().count(),
            MAX_CHARS
        );
    }
}

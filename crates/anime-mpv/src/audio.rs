//! Reading a stretch of a file's audio as samples, for audio matching: a second, hidden libmpv
//! with no video, no window and no sound, whose audio output writes raw PCM to a file as fast
//! as it decodes (`ao=pcm` with `untimed`), about 0.2 s for five minutes of audio.

use crate::ffi::{self, Api, Value};
use crate::state::Chapter;
use std::ffi::{CString, c_char};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A stretch of a file's audio, mono 16-bit at the asked rate, and what the file says of itself.
#[derive(Debug, Clone, Default)]
pub struct AudioRead {
    pub samples: Vec<i16>,
    /// Where the samples start in the file, seconds.
    pub from: f64,
    /// The file's length, seconds (0 when mpv didn't say).
    pub duration: f64,
    pub chapters: Vec<Chapter>,
}

fn api(dll: &Path) -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| Api::load(dll)).as_ref().map_err(|e| e.clone())
}

/// Reads `length` seconds of `file`'s audio from `from` seconds (negative: that far before its
/// end), resampled to mono at `rate` Hz. A `length` of 0 reads no audio, only the duration and
/// chapters. `scratch` is a folder for the PCM file mpv writes (removed after). Gives up after
/// `timeout`.
pub fn read_audio(dll: &Path, file: &Path, from: f64, length: f64, rate: u32, scratch: &Path, timeout: Duration) -> Result<AudioRead, String> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let api = api(dll)?;
    let pcm: PathBuf = scratch.join(format!("audio-{}-{}.pcm", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed)));
    let file_c = CString::new(file.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let pcm_s = pcm.to_string_lossy().into_owned();
    let read = length > 0.0;
    // SAFETY: the documented libmpv sequence: create → options → initialize → observe → command,
    // events until the file ends, then destroy. The handle never leaves this function, and every
    // pointer passed lives until the call returns.
    let out = unsafe {
        let h = (api.create)();
        if h.is_null() {
            return Err("mpv_create failed".into());
        }
        let set = |k: &str, v: &str| {
            if let (Ok(kc), Ok(vc)) = (CString::new(k), CString::new(v)) {
                (api.set_option_string)(h, kc.as_ptr(), vc.as_ptr());
            }
        };
        // a probe still plays a moment (to null): some decoders (Opus) give nothing for the first
        // tens of milliseconds, and mpv calls a file that plays nothing an error
        let (start, len, rate_s) = (format!("{from:.3}"), format!("{:.3}", if read { length } else { 2.0 }), rate.to_string());
        for (k, v) in [
            // nothing of the user's mpv setup, no window, no sound card
            ("config", "no"),
            ("terminal", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
            ("input-default-bindings", "no"),
            ("resume-playback", "no"),
            ("save-position-on-quit", "no"),
            ("vid", "no"),
            ("sid", "no"),
            ("video", "no"),
            ("audio-display", "no"),
            ("cache", "no"),
            ("ao", if read { "pcm" } else { "null" }),
            ("ao-pcm-file", pcm_s.as_str()),
            ("ao-pcm-waveheader", "no"),
            ("audio-channels", "mono"),
            ("audio-samplerate", rate_s.as_str()),
            ("audio-format", "s16"),
            ("untimed", "yes"),
            // the null output (a probe) otherwise plays in real time
            ("ao-null-untimed", "yes"),
            ("start", start.as_str()),
            ("length", len.as_str()),
        ] {
            set(k, v);
        }
        if (api.initialize)(h) < 0 {
            (api.terminate_destroy)(h);
            return Err("mpv_initialize failed".into());
        }
        let duration_c = c"duration";
        let chapters_c = c"chapter-list";
        (api.observe_property)(h, 1, duration_c.as_ptr(), ffi::FORMAT_NODE);
        (api.observe_property)(h, 2, chapters_c.as_ptr(), ffi::FORMAT_NODE);
        let loadfile = c"loadfile";
        let args: [*const c_char; 3] = [loadfile.as_ptr(), file_c.as_ptr(), std::ptr::null()];
        let mut result = AudioRead::default();
        let mut failed: Option<String> = None;
        if (api.command_async)(h, 0, args.as_ptr()) < 0 {
            failed = Some("loadfile failed".into());
        }
        let began = Instant::now();
        while failed.is_none() {
            if began.elapsed() > timeout {
                failed = Some("timed out".into());
                break;
            }
            let ev = &*(api.wait_event)(h, 0.5);
            match ev.event_id {
                ffi::EVENT_PROPERTY_CHANGE if !ev.data.is_null() => {
                    let p = &*(ev.data as *const ffi::EventProperty);
                    if p.format == ffi::FORMAT_NODE {
                        let v = Value::from_node(p.data as *const ffi::Node);
                        match ev.reply_userdata {
                            1 => {
                                if let Value::Double(d) = v {
                                    result.duration = d;
                                }
                            }
                            _ => result.chapters = Chapter::list_from(&v),
                        }
                    }
                }
                ffi::EVENT_END_FILE => {
                    if !ev.data.is_null() {
                        let e = &*(ev.data as *const ffi::EventEndFile);
                        // MPV_END_FILE_REASON_ERROR (a probe that got the length has what it needs)
                        if e.reason == 4 && (read || result.duration <= 0.0) {
                            failed = Some(api.err(e.error));
                        }
                    }
                    break;
                }
                ffi::EVENT_SHUTDOWN => break,
                _ => {}
            }
        }
        (api.terminate_destroy)(h);
        match failed {
            Some(e) => Err(e),
            None => Ok(result),
        }
    };
    let bytes = if read && out.is_ok() { std::fs::read(&pcm).unwrap_or_default() } else { Vec::new() };
    let _ = std::fs::remove_file(&pcm);
    let mut out = out?;
    out.samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    out.from = if from < 0.0 { (out.duration + from).max(0.0) } else { from };
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// Reads a real file when `ANIMERUNE_AUDIO_TEST` names one (with libmpv beside the repo).
    #[test]
    fn reads_audio_and_chapters_from_a_real_file() {
        let Ok(file) = std::env::var("ANIMERUNE_AUDIO_TEST") else { return };
        let Some(dll) = crate::find_dll() else { return };
        let scratch = std::env::temp_dir();
        let t = std::time::Instant::now();
        let a = super::read_audio(&dll, file.as_ref(), -300.0, 300.0, 11025, &scratch, std::time::Duration::from_secs(60)).unwrap();
        eprintln!("{:.2}s: {} samples from {:.1}, duration {:.1}, {} chapters", t.elapsed().as_secs_f64(), a.samples.len(), a.from, a.duration, a.chapters.len());
        assert!(a.samples.len() > 11025 * 290);
        let probe = super::read_audio(&dll, file.as_ref(), 0.0, 0.0, 11025, &scratch, std::time::Duration::from_secs(60)).unwrap();
        assert!(probe.samples.is_empty() && (probe.duration - a.duration).abs() < 0.5);
    }
}

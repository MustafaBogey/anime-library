//! What the UI reads: the state snapshot, tracks, chapters and events.

use crate::ffi::Value;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
    Sub,
}

impl TrackKind {
    /// mpv's selection property for this kind (`vid`, `aid`, `sid`).
    pub fn property(self) -> &'static str {
        match self {
            TrackKind::Video => "vid",
            TrackKind::Audio => "aid",
            TrackKind::Sub => "sid",
        }
    }
    fn parse(s: &str) -> Option<TrackKind> {
        match s {
            "video" => Some(TrackKind::Video),
            "audio" => Some(TrackKind::Audio),
            "sub" => Some(TrackKind::Sub),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// mpv's track id (per kind, starts at 1); pass it to `Player::set_track`.
    pub id: i64,
    pub kind: TrackKind,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub selected: bool,
    pub default: bool,
    pub forced: bool,
    pub external: bool,
    /// Audio channel count, when known.
    pub channels: Option<i64>,
}

impl Track {
    /// A short menu label: "Japanese · 5.1 · AAC" style, from whatever metadata exists.
    pub fn label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(t) = self.title.as_deref().filter(|t| !t.is_empty()) {
            parts.push(t.to_string());
        }
        if let Some(l) = self.lang.as_deref().filter(|l| !l.is_empty()) {
            parts.push(l.to_string());
        }
        if let Some(c) = self.channels.filter(|_| self.kind == TrackKind::Audio) {
            parts.push(match c {
                1 => "mono".into(),
                2 => "stereo".into(),
                6 => "5.1".into(),
                8 => "7.1".into(),
                n => format!("{n}ch"),
            });
        }
        if parts.is_empty() {
            parts.push(format!("#{}", self.id));
        }
        if let Some(c) = &self.codec {
            parts.push(c.to_uppercase());
        }
        parts.join(" · ")
    }

    pub(crate) fn list_from(v: &Value) -> Vec<Track> {
        let Value::Array(items) = v else { return Vec::new() };
        items
            .iter()
            .filter_map(|t| {
                Some(Track {
                    id: t.int("id")?,
                    kind: TrackKind::parse(&t.str("type")?)?,
                    title: t.str("title"),
                    lang: t.str("lang"),
                    codec: t.str("codec"),
                    selected: t.flag("selected"),
                    default: t.flag("default"),
                    forced: t.flag("forced"),
                    external: t.flag("external"),
                    channels: t.int("demux-channel-count"),
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub title: Option<String>,
    /// Start, in seconds.
    pub time: f64,
}

impl Chapter {
    pub(crate) fn list_from(v: &Value) -> Vec<Chapter> {
        let Value::Array(items) = v else { return Vec::new() };
        items.iter().map(|c| Chapter { title: c.str("title"), time: c.double("time").unwrap_or(0.0) }).collect()
    }
}

/// Why a file stopped playing.
#[derive(Clone, Debug, PartialEq)]
pub enum EndReason {
    /// Genuine end of file. With keep-open the last frame stays on screen, paused; this is the
    /// auto-advance signal.
    Eof,
    /// `stop`, or another `load` replaced the file. Not a reason to auto-advance.
    Stopped,
    /// The file couldn't be opened or decoding failed.
    Error(String),
    /// mpv shut down.
    Quit,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// The file opened; tracks and duration follow in the snapshot (and `TracksChanged`).
    FileLoaded { path: Arc<str> },
    /// Playback is (again) producing frames after a load or seek.
    PlaybackRestart,
    Ended(EndReason),
    /// About once a second while the clock moves (playing, or seeking).
    Progress { time: f64, duration: f64 },
    TracksChanged(Arc<[Track]>),
    /// An async command failed, or mpv reported an error.
    Error(String),
}

/// A consistent copy of the player's state, published by the event thread. Cloning the `Arc`
/// returned by `Player::state` is the whole cost of reading it.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Increments on every publication.
    pub rev: u64,
    /// No file is open (`idle-active`).
    pub idle: bool,
    /// Between `load` and the first frame (or failure).
    pub loading: bool,
    pub seeking: bool,
    /// Paused waiting for the demuxer cache.
    pub buffering: bool,
    pub path: Option<Arc<str>>,
    pub media_title: Option<Arc<str>>,
    /// Seconds.
    pub time: f64,
    /// Seconds; 0 until known.
    pub duration: f64,
    pub paused: bool,
    /// 0..=130 (mpv's volume scale).
    pub volume: f64,
    pub muted: bool,
    /// The file is at its end (keep-open holds the last frame).
    pub eof: bool,
    /// Set when the current file ended (see `EndReason`); cleared by `load`.
    pub ended: Option<EndReason>,
    /// Display size of the video (`dwidth`×`dheight`).
    pub video_size: Option<(u32, u32)>,
    /// Container frame rate.
    pub fps: f64,
    /// Frames the VO dropped (late) / the decoder dropped.
    pub vo_drops: i64,
    pub decoder_drops: i64,
    /// Selected audio and subtitle track ids (`None` = off).
    pub aid: Option<i64>,
    pub sid: Option<i64>,
    pub tracks: Arc<[Track]>,
    /// Current chapter index, if the file has chapters.
    pub chapter: Option<i64>,
    pub chapters: Arc<[Chapter]>,
}

impl Snapshot {
    pub fn time_ms(&self) -> i64 {
        (self.time.max(0.0) * 1000.0) as i64
    }
    pub fn duration_ms(&self) -> i64 {
        (self.duration.max(0.0) * 1000.0) as i64
    }
    pub fn tracks_of(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(move |t| t.kind == kind)
    }
    pub fn current(&self, kind: TrackKind) -> Option<&Track> {
        let id = match kind {
            TrackKind::Audio => self.aid,
            TrackKind::Sub => self.sid,
            TrackKind::Video => return self.tracks_of(kind).find(|t| t.selected),
        }?;
        self.tracks_of(kind).find(|t| t.id == id)
    }
}

/// Render-thread counters, for diagnostics.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Frames pushed to the surface since `Player::new`.
    pub frames: u64,
    /// Wall time of `mpv_render_context_render`, last frame and running average. mpv blocks
    /// in it until the frame is due, so while playing this is about one frame period; it is
    /// not CPU time.
    pub render_ms_last: f64,
    pub render_ms_avg: f64,
    /// Time after mpv returns, average: software, the alpha fix and the hand-off to the surface;
    /// GPU, waiting for the GPU to finish the frame and the hand-off.
    pub copy_ms_avg: f64,
    /// Size of the last rendered frame.
    pub render_size: (u32, u32),
    pub push_errors: u64,
    /// Frames come from mpv's GPU renderer through shared textures (false: its software one).
    pub gpu: bool,
}

//! # anime-core — the AnimeRune engine
//!
//! UI-free library engine shared by the Rune app, the mpv player crate and
//! the intro crate. It owns the SQLite library (Legacy schema), the folder
//! scanner and filename parser, the file-system watcher, the ffmpeg
//! thumbnail worker, AniList/Kitsu art backfill, and the library side of
//! playback (resume positions, 1 Hz progress, 95 % completion, playlist
//! navigation, persisted volume).
//!
//! Entry point: [`Library::open`] (see [`library`] for the threading
//! contract), events through [`Library::subscribe`] / [`Library::on_event`],
//! playback through [`Library::start_playback`] → [`PlaybackSession`].
//!
//! Data lives in [`default_data_dir`] (`%LOCALAPPDATA%\AnimeRune`, or
//! `ANIMERUNE_DATA_DIR`). Legacy migration exists as an explicit call only
//! and never runs automatically.

pub mod about;
pub mod audio_marks;
pub mod artfinder;
pub mod backfill;
pub mod db;
pub mod episode_kinds;
pub mod episode_title;
pub mod events;
pub mod fix_match;
pub mod library;
pub mod migrate;
pub mod online_titles;
pub mod parser;
pub mod playback;
pub mod scanner;
pub mod skip_times;
pub mod thumbs;
pub mod types;
pub mod watcher;

pub use episode_title::{clean_title, display_title, display_title_or, fallback_title};
pub use events::{CoreEvent, EventBus, ListenerId};
pub use library::{Library, OpenOptions};
pub use playback::{LoadedEpisode, PlaybackSession, PlaylistEntry, ProgressOutcome};
pub use types::*;

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Engine version reported in `ScanInfo.app_version` / `AppInfo.version`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Callback type used by the scanner's full-scan-complete hook.
pub type AppHandleFn = Arc<dyn Fn() + Send + Sync>;

/// Engine error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The requested title/episode does not exist.
    NotFound(String),
    /// The episode's file is flagged missing or is not on disk.
    FileMissing(String),
    /// A caller-supplied value was rejected (e.g. an unknown setting value).
    Invalid(String),
    /// Refused because the path belongs to the user's live (non-AnimeRune) app.
    Protected(String),
    /// SQLite / filesystem failure.
    Storage(String),
    /// Refused because something else is in progress: another playback
    /// session ("already-running"), another process owning this data dir,
    /// or running background workers.
    Busy(String),
    /// anime-core: an online service (AniList) didn't answer, or answered with an error.
    Network(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound(s) => write!(f, "{}", s),
            Error::FileMissing(s) => write!(f, "{}", s),
            Error::Invalid(s) => write!(f, "{}", s),
            Error::Protected(s) => write!(f, "{}", s),
            Error::Storage(s) => write!(f, "{}", s),
            Error::Busy(s) => write!(f, "{}", s),
            Error::Network(s) => write!(f, "{}", s),
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Storage(s)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Storage(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn local_app_data() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("LOCALAPPDATA") {
        return Some(PathBuf::from(d));
    }
    std::env::var("USERPROFILE")
        .ok()
        .map(|p| PathBuf::from(p).join("AppData").join("Local"))
}

/// Where apps keep their data on this system: `%LOCALAPPDATA%` on Windows,
/// `~/Library/Application Support` on macOS, `$XDG_DATA_HOME` (else `~/.local/share`) on Linux.
fn user_data_base() -> Option<PathBuf> {
    if cfg!(windows) {
        return local_app_data();
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library").join("Application Support"));
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".local").join("share")))
}

/// `AnimeRune` in the system's app-data folder ([`user_data_base`]), overridable with
/// `ANIMERUNE_DATA_DIR`. Does not create the directory.
pub fn default_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("ANIMERUNE_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    user_data_base()
        .unwrap_or_else(std::env::temp_dir)
        .join("AnimeRune")
}

// ---------------------------------------------------------------------------
// Protected directories
// ---------------------------------------------------------------------------
//
// The earlier, Tauri-based Anime Library apps keep their data in
// `%LOCALAPPDATA%\AnimeLibrary` and `%LOCALAPPDATA%\AnimeLibraryNext`. More
// folders can be listed in `protected_paths.txt` in the data dir (one per
// line) or in `ANIMERUNE_PROTECTED` (separated like `PATH`).
// AnimeRune must never read or write inside them. The guard works on
// *keys*: absolute, lower-case, forward-slash paths with `..` folded.
//
// A candidate path is compared twice:
// 1. lexically (`std::path::absolute`, then the prefix is normalised:
//    `\\?\C:\`, `\\.\C:\`, `\\localhost\c$\`, `\\127.0.0.1\C$\`,
//    `\\?\UNC\<this machine>\c$\` all become `c:`), with no file-system
//    access at all;
// 2. only if the lexical form is clean, by its canonical form
//    (`std::fs::canonicalize` of the path, or of its nearest existing
//    ancestor plus the remaining components). That resolves 8.3 short
//    names, junctions, directory symlinks and `subst` drives.
//
// Components ending in a dot or a space, or containing `:` (alternate data
// streams) or wildcard / reserved characters, are rejected outright:
// Win32 silently strips trailing dots and spaces, so `AnimeLibrary.` would
// open `AnimeLibrary`.
//
// The protected directories themselves are never opened: their keys are
// the lexical form plus the canonical form of their *parent* joined with
// their own name, so a junction or subst on an ancestor is still caught.
//
// Known limits: a share on another host name that maps back to this
// machine (other than localhost, loopback addresses or `COMPUTERNAME`), or
// a protected directory that is itself a junction to somewhere else, is
// not recognised as an alias.

static EXTRA_PROTECTED: once_cell::sync::Lazy<parking_lot::RwLock<Vec<PathBuf>>> =
    once_cell::sync::Lazy::new(|| parking_lot::RwLock::new(Vec::new()));

/// Add a directory to the protected set for the rest of the process.
/// Additive only: the built-in directories can never be removed. Useful for
/// embedders with other live data to protect, and for tests, which use it to
/// stand in for the real directories they must never touch.
pub fn add_protected_dir(dir: impl Into<PathBuf>) {
    EXTRA_PROTECTED.write().push(dir.into());
}

/// The file in the data dir ([`default_data_dir`]) that lists more folders to protect: one
/// absolute path per line; blank lines, `#` comments and relative paths are ignored.
pub const PROTECTED_PATHS_FILE: &str = "protected_paths.txt";

/// Environment variable listing more folders to protect, separated like `PATH`
/// (`;` on Windows, `:` elsewhere).
pub const PROTECTED_PATHS_ENV: &str = "ANIMERUNE_PROTECTED";

/// The absolute paths in a [`PROTECTED_PATHS_FILE`]'s text.
fn parse_protected_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(|l| l.trim_start_matches('\u{feff}').trim().trim_matches('"').trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .collect()
}

/// The folders listed in `data_dir`'s [`PROTECTED_PATHS_FILE`] and in `env`
/// (a [`PROTECTED_PATHS_ENV`] value).
fn configured_protected_dirs(data_dir: &Path, env: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut v = std::fs::read_to_string(data_dir.join(PROTECTED_PATHS_FILE))
        .map(|t| parse_protected_list(&t))
        .unwrap_or_default();
    if let Some(list) = env {
        v.extend(std::env::split_paths(list).filter(|p| p.is_absolute()));
    }
    v
}

fn builtin_protected_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(base) = local_app_data() {
        v.push(base.join("AnimeLibrary"));
        v.push(base.join("AnimeLibraryNext"));
    }
    let env = std::env::var_os(PROTECTED_PATHS_ENV);
    v.extend(configured_protected_dirs(&default_data_dir(), env.as_deref()));
    v
}

/// Directories that belong to the earlier Anime Library apps and must never be read
/// or written by AnimeRune: `%LOCALAPPDATA%\AnimeLibrary` and
/// `%LOCALAPPDATA%\AnimeLibraryNext`, the folders listed in [`PROTECTED_PATHS_FILE`] and
/// [`PROTECTED_PATHS_ENV`] (the guard reads them once, at its first check), plus anything registered with
/// [`add_protected_dir`].
pub fn protected_dirs() -> Vec<PathBuf> {
    let mut v = builtin_protected_dirs();
    v.extend(EXTRA_PROTECTED.read().iter().cloned());
    v
}

/// True for a component Win32 would silently rewrite or treat specially.
fn suspicious_component(name: &str) -> bool {
    if !cfg!(windows) {
        // macOS and Linux store these names as they are (a name Finder shows as "AC/DC" is stored as "AC:DC")
        return name.chars().any(|c| (c as u32) < 0x20);
    }
    name.ends_with('.')
        || name.ends_with(' ')
        || name
            .chars()
            .any(|c| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 0x20)
}

fn has_suspicious_component(p: &Path) -> bool {
    p.components().any(|c| match c {
        Component::Normal(n) => suspicious_component(&n.to_string_lossy()),
        _ => false,
    })
}

fn is_local_host(server: &str) -> bool {
    let s = server.trim_end_matches('.');
    if matches!(
        s,
        "localhost" | "::1" | "[::1]" | "0:0:0:0:0:0:0:1" | "--1.ipv6-literal.net" | "" | "?"
    ) || s.starts_with("127.")
        || s.starts_with("localhost.")
    {
        return true;
    }
    match std::env::var("COMPUTERNAME") {
        Ok(name) if !name.is_empty() => {
            let name = name.to_lowercase();
            s == name || s.starts_with(&format!("{}.", name))
        }
        _ => false,
    }
}

/// `None` when the prefix kind is not something a library path should use.
fn prefix_key(kind: std::path::Prefix<'_>) -> Option<String> {
    use std::path::Prefix;
    let drive = |d: u8| format!("{}:", (d as char).to_ascii_lowercase());
    match kind {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(drive(d)),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            let server = server.to_string_lossy().to_lowercase();
            let share = share.to_string_lossy().to_lowercase();
            let b = share.as_bytes();
            if is_local_host(&server) && b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b'$'
            {
                // administrative share of a local drive: \\localhost\c$ == C:\
                return Some(drive(b[0]));
            }
            Some(format!("//{}/{}", server, share))
        }
        Prefix::DeviceNS(name) => {
            let n = name.to_string_lossy();
            let b = n.as_bytes();
            if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                Some(drive(b[0]))
            } else {
                None // \\.\pipe, \\.\PhysicalDrive0, …
            }
        }
        // \\?\Volume{…}, \\?\GLOBALROOT\…: not a library path
        Prefix::Verbatim(_) => None,
    }
}

/// Lexical key, or `None` when the path is malformed / suspicious.
/// Never touches the file system.
fn lexical_key(p: &Path) -> Option<String> {
    if p.as_os_str().is_empty() || has_suspicious_component(p) {
        return None;
    }
    let abs = std::path::absolute(p).ok()?;
    if has_suspicious_component(&abs) {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for c in abs.components() {
        match c {
            Component::Prefix(pre) => out.push(prefix_key(pre.kind())?),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                if out.len() > 1 {
                    out.pop();
                }
            }
            Component::Normal(n) => out.push(n.to_string_lossy().to_lowercase()),
        }
    }
    if out.is_empty() {
        return None;
    }
    Some(out.join("/"))
}

/// Canonical key of `p`, or of its nearest existing ancestor with the
/// remaining components appended. `None` when nothing resolves.
fn canonical_key(p: &Path) -> Option<String> {
    let abs = std::path::absolute(p).ok()?;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur: &Path = &abs;
    for _ in 0..128 {
        if let Ok(mut c) = std::fs::canonicalize(cur) {
            for t in tail.iter().rev() {
                c.push(t);
            }
            return lexical_key(&c);
        }
        tail.push(cur.file_name()?.to_owned());
        cur = cur.parent()?;
    }
    None
}

fn keys_for_protected(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(k) = lexical_key(dir) {
        out.push(k);
    }
    // canonicalise the PARENT only: the protected directory itself is
    // never opened
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) {
        if let Some(pk) = canonical_key(parent) {
            let k = format!("{}/{}", pk, name.to_string_lossy().to_lowercase());
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

fn protected_keys() -> Vec<String> {
    static BUILTIN: once_cell::sync::Lazy<Vec<String>> = once_cell::sync::Lazy::new(|| {
        builtin_protected_dirs()
            .iter()
            .flat_map(|d| keys_for_protected(d))
            .collect()
    });
    let mut keys = BUILTIN.clone();
    for d in EXTRA_PROTECTED.read().iter() {
        keys.extend(keys_for_protected(d));
    }
    keys
}

fn key_within(child: &str, parent: &str) -> bool {
    child == parent
        || (child.len() > parent.len()
            && child.starts_with(parent)
            && child.as_bytes()[parent.len()] == b'/')
}

/// Shared check: `contains` also refuses paths that are ancestors of a
/// protected directory.
fn protected_check(p: &Path, contains: bool) -> bool {
    let Some(lex) = lexical_key(p) else {
        return true; // malformed or aliasing shape: refuse
    };
    let keys = protected_keys();
    let hit = |cand: &str| {
        keys.iter()
            .any(|k| key_within(cand, k) || (contains && key_within(k, cand)))
    };
    // lexical first: a plainly protected path is refused without any
    // file-system access
    if hit(&lex) {
        return true;
    }
    match canonical_key(p) {
        Some(c) => c != lex && hit(&c),
        None => false,
    }
}

/// True when `p` is, or is inside, one of [`protected_dirs`] — including
/// through 8.3 names, junctions, symlinks, `subst` drives and
/// `\\localhost\c$`-style aliases — or when `p` has a shape that could
/// alias one (trailing dots or spaces, `:` streams, device prefixes).
///
/// When the lexical form is clean this canonicalises `p` (or its nearest
/// existing ancestor), which opens a handle to that directory but never
/// reads anything inside it.
pub fn is_protected_path(p: &Path) -> bool {
    protected_check(p, false)
}

/// [`is_protected_path`], and also true when `p` *contains* a protected
/// directory (`C:\`, `%LOCALAPPDATA%`, `%USERPROFILE%`, …). Used for
/// library roots and other directories AnimeRune would walk.
pub fn overlaps_protected_path(p: &Path) -> bool {
    protected_check(p, true)
}

/// Validate a library root: refused with [`Error::Protected`] when it is,
/// is inside, or contains a protected directory.
pub fn check_library_root(p: &Path) -> Result<()> {
    if overlaps_protected_path(p) {
        return Err(Error::Protected(format!(
            "{} is, contains or is inside another app's data; AnimeRune will not scan it",
            p.display()
        )));
    }
    Ok(())
}

/// Split stored roots into (usable, rejected-by-the-guard).
pub(crate) fn partition_roots(roots: Vec<String>) -> (Vec<String>, Vec<String>) {
    roots
        .into_iter()
        .partition(|r| check_library_root(Path::new(r)).is_ok())
}

/// Memoising wrapper for hot loops (one canonicalisation per directory).
#[derive(Default)]
pub(crate) struct GuardCache(std::collections::HashMap<PathBuf, bool>);

impl GuardCache {
    pub(crate) fn dir_protected(&mut self, dir: &Path) -> bool {
        if let Some(v) = self.0.get(dir) {
            return *v;
        }
        let v = is_protected_path(dir);
        self.0.insert(dir.to_path_buf(), v);
        v
    }

    /// True when the file's parent directory is protected.
    pub(crate) fn file_protected(&mut self, file: &Path) -> bool {
        match file.parent() {
            Some(p) => self.dir_protected(p),
            None => true,
        }
    }
}

// Windows paths, drive letters and junctions throughout
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::Command;

    // Every lexical check below is decided without file-system access. The
    // built-in dirs live under %LOCALAPPDATA%; `LEGACY` is an invented folder
    // (never created) registered with `add_protected_dir`, standing in for
    // one listed in protected_paths.txt. Bypasses that need real directories
    // (8.3 names, junctions, subst) use a fake protected dir in a temp folder.

    const LEGACY: &str = r"C:\Workshop\LegacyApp";

    fn guard_legacy() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| add_protected_dir(LEGACY));
    }

    #[test]
    fn protected_paths_are_detected_without_touching_them() {
        guard_legacy();
        let base = local_app_data().unwrap();
        assert!(is_protected_path(&base.join("AnimeLibrary")));
        assert!(is_protected_path(&base.join("AnimeLibrary").join("library.db")));
        assert!(is_protected_path(&base.join("animelibrarynext").join("thumbs")));
        assert!(is_protected_path(Path::new(r"c:\workshop\LegacyApp\src")));
        assert!(is_protected_path(&base.join("AnimeRuneGuardTest").join("..").join("AnimeLibrary")));
        assert!(!is_protected_path(&base.join("AnimeRuneGuardTestSibling")));
        assert!(!is_protected_path(&base.join("AnimeLibraryX")));
        assert!(!is_protected_path(Path::new(r"C:\Workshop\NewApp")));
    }

    #[test]
    fn roots_that_contain_a_protected_dir_are_refused() {
        guard_legacy();
        let base = local_app_data().unwrap();
        let mut containing = vec![
            PathBuf::from(r"C:\Workshop"),
            PathBuf::from(r"C:\"),
            PathBuf::from(r"c:/WORKSHOP/"),
            base.clone(),
        ];
        if let Some(profile) = base.parent().and_then(|p| p.parent()) {
            containing.push(profile.to_path_buf()); // the user's profile folder
        }
        for p in &containing {
            assert!(overlaps_protected_path(p), "{}", p.display());
            assert!(!is_protected_path(p), "containing is not inside: {}", p.display());
            assert!(
                matches!(check_library_root(p), Err(Error::Protected(_))),
                "{}",
                p.display()
            );
        }
        // inside still refused; siblings fine
        assert!(check_library_root(Path::new(r"C:\Workshop\LegacyApp\media")).is_err());
        assert!(check_library_root(&base.join("AnimeLibraryNext")).is_err());
        assert!(!overlaps_protected_path(Path::new(r"C:\Workshop\NewApp")));
        assert!(!overlaps_protected_path(&base.join("AnimeLibraryX")));
    }

    #[test]
    fn trailing_dots_spaces_and_streams_are_refused() {
        guard_legacy();
        for p in [
            r"C:\Workshop\LegacyApp.",
            r"C:\Workshop\LegacyApp...\src",
            r"C:\Workshop\LegacyApp \src",
            r"C:\Workshop\LegacyApp. . \x",
            r"C:\Workshop\LegacyApp::$INDEX_ALLOCATION",
            r"C:\Workshop\LegacyApp:stream",
            r"C:\Workshop\Legacy*",
            r"C:\Workshop\LegacyAp?",
        ] {
            assert!(is_protected_path(Path::new(p)), "{}", p);
            assert!(check_library_root(Path::new(p)).is_err(), "{}", p);
        }
        // case-insensitive, separators and `..` normalised
        assert!(is_protected_path(Path::new(r"C:/WORKSHOP/legacyapp/")));
        assert!(is_protected_path(Path::new(r"C:\Workshop\x\..\.\LegacyApp")));
    }

    #[test]
    fn admin_shares_and_device_prefixes_are_normalised() {
        guard_legacy();
        let mut paths = vec![
            r"\\localhost\c$\Workshop\LegacyApp".to_string(),
            r"\\LOCALHOST\C$\Workshop\LegacyApp\src".to_string(),
            r"\\127.0.0.1\c$\Workshop\LegacyApp".to_string(),
            r"\\[::1]\c$\Workshop\LegacyApp".to_string(),
            r"\\?\C:\Workshop\LegacyApp".to_string(),
            r"\\?\UNC\localhost\c$\Workshop\LegacyApp".to_string(),
            r"\\.\C:\Workshop\LegacyApp".to_string(),
        ];
        if let Ok(host) = std::env::var("COMPUTERNAME") {
            paths.push(format!(r"\\{}\c$\Workshop\LegacyApp", host));
        }
        for p in &paths {
            assert!(is_protected_path(Path::new(p)), "{}", p);
        }
        // containing via an admin share
        assert!(overlaps_protected_path(Path::new(r"\\localhost\c$\Workshop")));
        // device / volume namespaces are never valid library paths
        assert!(is_protected_path(Path::new(
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\media"
        )));
        assert!(is_protected_path(Path::new(r"\\.\pipe\x")));
    }

    #[test]
    fn protected_paths_file_and_env_list_more_folders() {
        let parsed = parse_protected_list(
            "\u{feff}# folders of another app\r\n\r\n  D:\\Archive\\OldApp  \r\n\"E:\\Spare Room\\Data\"\nrelative\\skipped\n#C:\\commented\n",
        );
        assert_eq!(
            parsed,
            vec![PathBuf::from(r"D:\Archive\OldApp"), PathBuf::from(r"E:\Spare Room\Data")]
        );
        let t = Temp::new("listfile");
        assert!(configured_protected_dirs(&t.0, None).is_empty(), "no file, no env: nothing extra");
        std::fs::write(t.0.join(PROTECTED_PATHS_FILE), "D:\\Archive\\OldApp\n").unwrap();
        let env = std::ffi::OsString::from(r"F:\Vault;;relative;G:\Keep");
        assert_eq!(
            configured_protected_dirs(&t.0, Some(&env)),
            vec![PathBuf::from(r"D:\Archive\OldApp"), PathBuf::from(r"F:\Vault"), PathBuf::from(r"G:\Keep")]
        );
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Temp {
            let d = std::env::temp_dir().join(format!(
                "anime_core_guard_{}_{}_{}",
                tag,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&d).unwrap();
            Temp(std::fs::canonicalize(&d).map(strip_verbatim).unwrap_or(d))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn strip_verbatim(p: PathBuf) -> PathBuf {
        let s = p.to_string_lossy().into_owned();
        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
    }

    fn junction(link: &Path, target: &Path) -> bool {
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn junctions_to_or_above_a_protected_dir_are_resolved() {
        let t = Temp::new("junction");
        let prot = t.0.join("Outer").join("GuardedJ");
        std::fs::create_dir_all(prot.join("Show")).unwrap();
        add_protected_dir(&prot);
        let into = t.0.join("link_into");
        let above = t.0.join("link_above");
        assert!(junction(&into, &prot), "mklink /J failed");
        assert!(junction(&above, &t.0.join("Outer")), "mklink /J failed");
        assert!(is_protected_path(&into));
        assert!(is_protected_path(&into.join("Show")));
        assert!(is_protected_path(&into.join("not-yet-created")));
        assert!(!is_protected_path(&above));
        assert!(overlaps_protected_path(&above), "junction to an ancestor contains it");
        assert!(is_protected_path(&above.join("GuardedJ")));
        assert!(!overlaps_protected_path(&t.0.join("unrelated")));
    }

    #[test]
    fn short_8dot3_names_are_resolved() {
        extern "system" {
            fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
        }
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let t = Temp::new("short");
        let prot = t.0.join("GuardedLongDirectoryName");
        std::fs::create_dir_all(prot.join("Show")).unwrap();
        add_protected_dir(&prot);
        let wide: Vec<u16> = prot.as_os_str().encode_wide().chain([0]).collect();
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        let short = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize]));
        if n == 0 || short.file_name() == prot.file_name() {
            eprintln!("8.3 names are disabled on this volume; short-name bypass not exercised");
            return;
        }
        assert_ne!(short, prot);
        assert!(is_protected_path(&short), "{}", short.display());
        assert!(is_protected_path(&short.join("Show")));
    }

    #[test]
    fn subst_drives_are_resolved() {
        let t = Temp::new("subst");
        let prot = t.0.join("GuardedS");
        std::fs::create_dir_all(prot.join("Show")).unwrap();
        add_protected_dir(&prot);
        let Some(letter) = ('M'..='Y')
            .rev()
            .find(|l| !Path::new(&format!("{}:\\", l)).exists())
        else {
            eprintln!("no free drive letter; subst bypass not exercised");
            return;
        };
        let drive = format!("{}:", letter);
        let ok = Command::new("subst")
            .arg(&drive)
            .arg(&t.0)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("subst unavailable; subst bypass not exercised");
            return;
        }
        struct Unsubst(String);
        impl Drop for Unsubst {
            fn drop(&mut self) {
                let _ = Command::new("subst").arg(&self.0).arg("/D").output();
            }
        }
        let _undo = Unsubst(drive.clone());
        let root = PathBuf::from(format!("{}\\", drive));
        assert!(is_protected_path(&root.join("GuardedS")));
        assert!(is_protected_path(&root.join("GuardedS").join("Show")));
        assert!(overlaps_protected_path(&root), "the subst drive contains it");
        assert!(!overlaps_protected_path(&root.join("other")));
    }

    #[test]
    fn default_data_dir_honours_env_override() {
        // read-only check of the fallback shape; the override itself is
        // covered by the integration tests (env is process-global)
        let d = default_data_dir();
        if std::env::var("ANIMERUNE_DATA_DIR").is_err() {
            assert!(d.ends_with("AnimeRune"));
        }
    }
}

# Third-party parts

Anime Library's own code is MIT-licensed (see `LICENSE`). It stands on these:

| Part | Licence | Where |
| --- | --- | --- |
| [Rune](https://github.com/anomalyco/rune), the UI framework | MIT | compiled in |
| [mpv](https://mpv.io) (libmpv), the video engine | GPL-2.0-or-later (the Windows build) | `libmpv-2.dll` beside the exe in the Windows download; the system's mpv on macOS and Linux |
| [FFmpeg](https://ffmpeg.org) and the libraries mpv is built with | LGPL/GPL | inside `libmpv-2.dll` |
| [Montserrat](https://github.com/JulietaUla/Montserrat), [Zen Dots](https://github.com/googlefonts/zen-dots), [Zen Kaku Gothic New](https://github.com/googlefonts/zen-kakugothic) | SIL Open Font License 1.1 | compiled in; licence texts in `app/assets/fonts/` |
| [rusty-chromaprint](https://github.com/darksv/rusty-chromaprint), a Rust port of [Chromaprint](https://acoustid.org/chromaprint): the audio fingerprints that find openings and endings by listening | MIT | compiled in |
| Rust crates from crates.io (rusqlite/SQLite, serde, image, notify, reqwest, regex, …) | MIT, Apache-2.0 or similar | compiled in; see each crate |

**libmpv in the Windows download.** `libmpv-2.dll` is an unmodified Windows build of mpv
(`v0.41.0-1224-g6a262d11f`), distributed under the GPL. Its source is at
<https://github.com/mpv-player/mpv> (commit `6a262d11f`), and the source of the libraries it
includes is linked from <https://mpv.io/installation/>. Anime Library loads it at run time and
does not modify it; you can replace it with any other libmpv build.

**Online data.** Posters, banners and episode titles come from [AniList](https://anilist.co)
and [Kitsu](https://kitsu.io); opening and ending times for "Skip intro" and
"Skip ending" come from [AniSkip](https://aniskip.com) when the file's chapters and its audio
don't tell. Settings has one switch for the artwork and one for the episode
titles, which also covers AniSkip. All of it belongs to its owners.

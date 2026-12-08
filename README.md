<div align="center">

<img src="docs/icon.png" width="112" alt="The eclipse mark" />

# Anime Library

**A native anime library and player for the folders you already have.**<br>
Violet and black, drawn on the GPU, and alive with motion. No Electron, no browser, no web view.

[![Download for Windows](https://img.shields.io/github/v/release/MustafaBogey/anime-library?label=Download%20for%20Windows&style=for-the-badge&color=8b5cf6&labelColor=110d1f)](https://github.com/MustafaBogey/anime-library/releases/latest)

![Built with Rust](https://img.shields.io/badge/Rust-native-8b5cf6?style=flat-square&labelColor=110d1f)
[![UI: Rune](https://img.shields.io/badge/UI-Rune-8b5cf6?style=flat-square&labelColor=110d1f)](https://github.com/anomalyco/rune)
[![Player: mpv](https://img.shields.io/badge/player-mpv-8b5cf6?style=flat-square&labelColor=110d1f)](https://mpv.io)
![Windows · macOS · Linux](https://img.shields.io/badge/Windows%20·%20macOS%20·%20Linux-8b5cf6?style=flat-square&labelColor=110d1f)
[![MIT](https://img.shields.io/badge/license-MIT-8b5cf6?style=flat-square&labelColor=110d1f)](LICENSE)

<img src="docs/demo.webp" alt="Anime Library: the launch intro, a poster flying into its page, and the player skipping ahead" width="100%" />

<sub>The launch intro, a poster flying into its page, and the player skipping ahead, all recorded live from a demo library. <a href="docs/demo.mp4"><b>Watch the full one-minute tour ▶</b></a></sub>

</div>

---

Point it at your anime folders. It sorts out what's what (series, seasons, specials, movies,
openings and endings, even from messy release file names), finds the posters, banners and real
episode titles, and gives you a player that remembers exactly where you stopped.

Everything you see is drawn by [Rune](https://github.com/anomalyco/rune), a native GPU UI
framework for Rust, and the video is played by [mpv](https://mpv.io). It's about 30,000 lines of
Rust, and every screen was designed to feel like a streaming service you'd actually want to use.

<table>
  <tr>
    <td width="50%"><img src="docs/home.jpg" alt="Home: continue watching and the poster wall" /></td>
    <td width="50%"><img src="docs/details.jpg" alt="A series page with seasons and episodes" /></td>
  </tr>
  <tr>
    <td colspan="2"><img src="docs/player.jpg" alt="The player: title card, chapter-split seek bar and the +30 skip bubble" /></td>
  </tr>
</table>

## The little things

- **The intro is not a video.** The 7-second "Violet Eclipse" launch is drawn live, frame by
  frame, by the GPU. Even its soundtrack is code: [a 175-line script](crates/anime-intro/tools/make_score.py)
  synthesizes it with no samples, byte for byte.
- **Posters fly.** Open a series and its poster flies into place on the next screen, then flies
  back when you return.
- **The page takes the poster's colours.** Hover a poster and the background, glow and nav pill
  shift into its palette.
- **Skips that count.** Tap ±10 and a frosted bubble counts the run: +10, +20, +30.
- **A seek bar in chapters.** The bar splits into the episode's own parts (Opening, Part A,
  Part B, Ending), and hovering one names it.
- **Skip intro, Skip ending, Up next.** Skip the opening and the ending song, found from the
  file's chapters, else by listening: the song a season's episodes share is the opening or the
  ending, so files without chapters get them too (AniSkip fills in the rest). Up next comes up
  with the ending song, and a countdown ring rolls you into the next episode.
- **Its own title bar.** The window is chrome-free; the top bar is the title bar.
- **Spring motion everywhere,** and it respects your system's reduced-motion setting.

## What it does

| | |
| --- | --- |
| **Library** | Scans your folders into series, seasons, specials, movies and OP/ED. It understands release-style names (`[Group] Show - 58v2 [720p].mkv`, `S11E58`, absolute numbering, season folders) and watches the folders, so new episodes just appear. |
| **Artwork and titles** | Posters and banners from AniList, real episode titles from AniList and Kitsu, matched automatically. Wrong match? Pin the right one in *Match & folders*. |
| **Home** | A hero for what you're watching, a Continue watching row, and your whole wall of posters. Watched and Favorites have their own tabs, and search filters live as you type. |
| **Player** | mpv with ASS subtitles, audio and subtitle menus, chapters, volume, fullscreen and resume. Progress saves as you watch; an episode counts as watched at 95%. |
| **Yours** | Local-first. No account, no tracking, no cloud. The only network calls fetch artwork and episode info, and Settings can switch them off. |

## Install

### Windows

1. Download the latest zip from [**Releases**](https://github.com/MustafaBogey/anime-library/releases/latest) and unzip it anywhere.
2. Run `AnimeRune.exe`, then add your anime folders in **Settings**.

That's it; no installer, and mpv comes bundled. For episode thumbnails, put `ffmpeg.exe` and
`ffprobe.exe` in a `bin` folder next to the exe or anywhere on your `PATH`
([builds here](https://www.gyan.dev/ffmpeg/builds/)).

### macOS (Apple Silicon)

Build from source for now. You'll need [Rust](https://rustup.rs) and [Homebrew](https://brew.sh):

```sh
brew install mpv ffmpeg
git clone https://github.com/MustafaBogey/anime-library && cd anime-library
sh app/tools/package-macos.sh --install      # installs "Anime Library.app" in Applications
```

### Linux

Build from source. You'll need [Rust](https://rustup.rs) and your distribution's `mpv`
(for `libmpv.so.2`) and `ffmpeg` packages:

```sh
git clone https://github.com/MustafaBogey/anime-library && cd anime-library
app/tools/package.sh && app/tools/install.sh  # adds "Anime Library" to your app launcher
```

`install.sh --uninstall` removes it again. Your library is never touched.

## Keyboard

| Key | In the player |
| --- | --- |
| `Space` / `K` | Play or pause |
| `J` / `L` | Back or forward 10 seconds |
| `←` / `→` | 5 seconds (hold `Shift` for 30) |
| `↑` / `↓` | Volume |
| `N` / `P` | Next or previous episode |
| `F` | Fullscreen |
| `M` | Mute |
| `A` / `S` | Cycle audio or subtitle track |
| `Esc` | Close a menu, leave fullscreen, then go back |

Anywhere else, `/` jumps to search and `Esc` goes back.

## Platforms

| | Status |
| --- | --- |
| **Windows** (x64) | The main platform. Video is drawn straight on the GPU. |
| **macOS** (Apple Silicon) | Works. Video renders in software for now, which keeps up with 1080p at 24 fps with little headroom; a GPU path is next. No menu-bar icon yet. |
| **Linux** (x64; tested on Arch with Hyprland) | Works. Software video, with hardware decoding off by default (`ANIMERUNE_HWDEC` turns it on). |

## Build from source

The Rust toolchain is pinned in `rust-toolchain.toml`; `rustup` fetches it for you.

```sh
cd app
cargo run --release
```

On Windows, put `libmpv-2.dll` in `bin/` at the repository root first
([libmpv builds](https://github.com/shinchiro/mpv-winbuild-cmake/releases): the `mpv-dev` zip).
`app/tools/package.ps1` assembles the portable folder in `dist\AnimeRune`.

Your library lives in `%LOCALAPPDATA%\AnimeRune`, `~/Library/Application Support/AnimeRune` or
`~/.local/share/AnimeRune`. Set `ANIMERUNE_DATA_DIR` to use another folder.

| Path | What's inside |
| --- | --- |
| `app/` | The app: screens, components and the playback controller. [`DESIGN.md`](app/DESIGN.md) is its design language. |
| `crates/anime-core/` | The library engine: SQLite, scanner, file-name parser, folder watcher, thumbnails, artwork and online titles. |
| `crates/anime-mpv/` | The libmpv bridge, with a GPU render path and a software fallback. |
| `crates/anime-intro/` | The launch intro, drawn live. |

## FAQ

**Does it download or stream anime?** No. It organizes and plays video files you already have
on your own drives.

**Why is it called AnimeRune in the code?** It's the Anime Library, rebuilt natively in
[Rune](https://github.com/anomalyco/rune). The name stuck.

**Can I help?** Yes, please. Issues and pull requests are welcome, especially a GPU video path
for macOS and Linux, and testing on more setups.

## Credits

Built on [Rune](https://github.com/anomalyco/rune) and [mpv](https://mpv.io), with data from
[AniList](https://anilist.co), [Kitsu](https://kitsu.io) and [AniSkip](https://aniskip.com).
Type: Montserrat, Zen Dots and Zen Kaku Gothic New. See [THIRD-PARTY.md](THIRD-PARTY.md).

Made with 💜 by [MustafaBogey](https://github.com/MustafaBogey), together with Claude.

## License

[MIT](LICENSE). The bundled mpv in the Windows download is GPL; see [THIRD-PARTY.md](THIRD-PARTY.md).

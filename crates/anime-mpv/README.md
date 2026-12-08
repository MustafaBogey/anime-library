# anime-mpv

The AnimeRune video player. libmpv (loaded dynamically from `libmpv-2.dll`) decodes, and its
OpenGL renderer draws video, ASS subtitles and OSD into shared D3D11 textures that Rune reads on
its own GPU (`src/gpu.rs`). If any GPU step fails it falls back once to mpv's software renderer
(`ANIME_MPV_RENDER=sw|gpu` overrides). Frames go to a `rune::NativeSurface`. The crate doesn't depend on `anime-core` or the app,
and has no database access.

Standalone crate: its own `[workspace]`, target dir and `rust-toolchain.toml` (1.99.1), with Rune
pinned at `cfcbb9c` and the same `[patch.crates-io]` table. An app that depends on it by path must
repeat that patch table at the same revision.

## Use

```rust
let player = anime_mpv::Player::new(anime_mpv::find_dll().unwrap())?;   // Arc<Player>
// setup(state, waker):
surface.set_waker(waker.clone());
player.set_waker(waker);               // state changes and events wake the UI
player.attach(surface.clone());        // el().native_surface(&surface, SurfaceFit::Fit)
player.load(path, resume_ms)?;
// poll: never blocks, never calls into mpv (≈40 ns)
let s = player.state();                // Arc<Snapshot>
for e in player.poll_events() { /* FileLoaded, Ended(Eof) → auto-advance, Progress, … */ }
// on_layout of the video element (physical px):
player.set_render_size(RenderSize::Fit { width, height });
// on close:
let last = player.shutdown();          // final position for the progress save
```

### API

| | |
|---|---|
| `Player::new(dll)`, `with_options(dll, Options)` | One mpv core per app; reuse it across files. `Options`: volume, mute, `alang`/`slang` (default `jpn,ja,jp` / `eng,en`), `hwdec` (default `auto-copy`), log file, extra mpv options. |
| `attach(surface)`, `detach()` | Where frames go. |
| `set_waker(rune::Waker)` | Called when the snapshot or the event queue changes. Clock-only changes wake at most every 250 ms (`set_time_wake_interval`). |
| `set_event_callback(Fn(&Event))` | Runs on the event thread. Don't capture a strong `Arc<Player>` (that's a cycle); use `Weak`. |
| `poll_events() -> Vec<Event>` | `FileLoaded`, `PlaybackRestart`, `Ended(Eof \| Stopped \| Error(msg) \| Quit)`, `Progress{time,duration}` (~1 s), `TracksChanged`, `Error(msg)` (failed async commands). |
| `state() -> Arc<Snapshot>` | `time`, `duration`, `paused`, `volume`, `muted`, `eof`, `ended`, `idle`, `loading`, `seeking`, `buffering`, `path`, `media_title`, `video_size`, `fps`, `vo_drops`, `decoder_drops`, `aid`, `sid`, `tracks`, `chapter`, `chapters`, and `rev`. Helpers: `time_ms`, `duration_ms`, `tracks_of(kind)`, `current(kind)`. |
| `tracks()` | `Track { id, kind, title, lang, codec, selected, default, forced, external, channels }`, `label()` gives the menu text. |
| `load(path, start_ms)` | Replaces the current file, starts at `start_ms` (per-file `start`, so the first frame shown is the resume point), unpaused, with `aid`/`sid` reset to the language preferences. |
| `load_with(path, start_ms, Start)` | `load` choosing how the start is reached: `Start::Exact` (what `load` does) or `Start::Keyframe` (the keyframe at or before it, per-file `hr-seek=no`: the first frame sooner on long-GOP encodes, resuming up to a GOP early; later seeks stay exact). |
| `preload(path, start_ms)` | `load`, paused: the file opens at the exact start, its first frame is drawn once into the attached surface, then nothing renders and no audio plays until `set_pause(false)`. For warming a file the user is about to play (AnimeRune preloads on hover). |
| `set_pause`, `toggle_pause`, `seek_abs(ms)`, `seek_rel(ms)` (exact), `set_volume(0..=130)`, `add_volume`, `set_mute`, `toggle_mute` | |
| `set_track(kind, Some(id) \| None)`, `cycle_track(kind)` | `None` turns subtitles off; cycling subtitles passes through "off". |
| `add_chapter`, `set_chapter`, `show_text`, `command(&[..])`, `set_property` | Escape hatches. All are `mpv_command_async`: they return at once, and failures arrive as `Event::Error`. |
| `set_render_size(RenderSize)` | `Native` (default), `Fit{w,h}` (fit the box, never above native size), `FitUpscale{w,h}` (above native too, capped at 4K worth of pixels, for sharper subtitles on a big window). |
| `stats()` | Frames pushed, render size, render wall time and copy time. |
| `stop()`, `close()`, `shutdown()` | `stop` clears the surface and leaves the player ready; `close` also detaches; `shutdown` is final, idempotent and also runs on drop. |

## Threads

- **mpv-events** blocks in `mpv_wait_event(-1)` (no polling), drains everything queued, copies
  it out (properties come from `mpv_observe_property`; `track-list` and `chapter-list` as
  `mpv_node` trees), applies the batch to the working snapshot under one short lock, publishes a
  new `Arc<Snapshot>`, queues events, runs the callback, then calls the waker. It never calls
  into mpv.
- **mpv-render** sleeps on a condvar that mpv's render-update callback signals (and that
  attach, resize and size changes signal). A new file's first frame renders at once, at the
  last file's size (1080p for the first file) while `dwidth`/`dheight` are still unknown: mpv
  publishes those only after the VO has shown that frame, and the VO waits up to 200 ms for the
  render thread, so skipping it stalled every load by 200 ms. The real size then asks for a
  redraw at the right shape (mpv letterboxes inside the buffer meanwhile). It calls `mpv_render_context_render` (`sw`, `bgr0`)
  into a buffer of the target size, sets alpha to 255 (a 32-bit OR per pixel, ~0.1–0.5 ms),
  pushes it with `NativeSurface::push_bytes`, and reports the swap. A frame rendered while the
  surface was cleared (`stop`) is dropped, so the old picture can't come back.
- **Callers** only enqueue `mpv_command_async`; `state()` is a mutex and an `Arc` clone.
- **Teardown** (`shutdown`): async pause → render thread joined → `alive=false` (waits for
  commands in flight) → update callback unset → render context freed → `mpv_wakeup` → event
  thread joined → `mpv_terminate_destroy` → surface cleared. It takes about 230 ms, almost all of
  it in `mpv_terminate_destroy`; call it on close, not per episode.

## Measured (Windows 11, a desktop GPU, `hwdec` → `d3d11va-copy`, release)

Files: a TV episode (1080p HEVC 10-bit, stereo audio, several SubRip tracks) and a film
(1080p HEVC 10-bit, 5.1 audio, ASS subtitles, chapters).

- Frame rate: 23.84–24.00 fps against 23.976 container; 0 VO drops and 0 decoder drops while
  playing, 1 drop at file start.
- CPU, one core = 100 %. Headless soak (no window), 6–10 s windows: native 1920×1080
  12–21 %, `Fit` 1280×720 4–12 %, `FitUpscale` 2560×1440 20–30 %. Rune window, 1280×760,
  40 s average with the frosted bar: native 26 %, `Fit` (1280×720) 13 %. Per-second samples
  swing (3–60 %) in bursts every few seconds; the averages are the figures to use.
- `state()` from the UI thread: 38 ns average, 22 µs worst over 200 000 calls; the example's
  `poll` peaks under 0.5 ms (the spike's blocking `poll` took 73 ms).
- Track switching: every subtitle (including off) and audio track confirmed in the snapshot in
  0–27 ms. Seeks: absolute 52–57 ms, relative 89–91 ms to playback restart; a paused seek
  redraws within 37 ms.
- Load → stop → load: 30 cycles, alternating files, a third of them replacing while playing:
  private bytes after stop stay at 134–146 MiB (flat after the first three cycles); no crashes.
- EOF: `Ended(Eof)` fires with keep-open holding the last frame.

## Run

```sh
cd crates/anime-mpv
cargo build --release --examples
# libmpv: $ANIMERUNE_MPV, else next to the exe, else ../../bin/libmpv-2.dll
target/release/examples/play.exe "D:\Videos\episode.mkv" ["next.mkv" ...]
target/release/examples/play.exe --mode native|fit|upscale --quit-after 40 file.mkv
tools/auto-run.sh fileA.mkv fileB.mkv   # scripted window check + screenshots in shots/
target/release/examples/soak.exe fileA.mkv fileB.mkv 30   # headless checks, no window
```

`play` keys: space pause · ←/→ seek 5 s (shift 30 s) · ↑/↓ volume · m mute · a audio · s
subtitles · f fullscreen · Esc fullscreen off · n next file · x stop · r render size mode ·
[ ] chapter. `ANIME_MPV_DEBUG=1` (or `info`, `v`) prints mpv's log and failed commands.

## Limits

- Software rendering costs CPU in proportion to the pixels rendered: use `Fit` with the video
  element's physical size, and `FitUpscale` only when sharper subtitles on a large window are
  worth the cost. A GPU path (mpv's `gpu` render API into a D3D11 shared texture, then
  `NativeSurface::push_shared`) would remove most of it; not done here.
- `push_bytes` takes an owned `Vec` and gives no way to recycle it, so each frame allocates
  one (zeroed) buffer; the copy-side cost is 0.1–0.8 ms a frame.
- `render_ms` in `stats()` is wall time: mpv blocks in render until the frame is due.
- Track selections are reset per file by `load`; the app re-applies a remembered per-title
  choice after `FileLoaded`.
- mpv's own OSD overlay (`osd-overlay`) isn't wrapped: overlays belong in Rune now.
  `show_text` and `command` remain for anything else.
- Windows-only in practice (the examples' CPU/memory meter uses kernel32); the library itself
  has no Windows-specific code beyond the DLL name in `find_dll`.

# anime-intro — Violet Eclipse, live in Rune

AnimeRune's 7-second launch intro, ported from a rendered film (made with fframes) to native
Rune code. Every frame is drawn live by Rune's GPU renderer from the film's own timings and
geometry; no video file is played. The score (`assets/eclipse-score.wav`) plays through
`rune::Player::audio`. It is synthesized, with no samples, by `tools/make_score.py`, which
rebuilds it byte for byte.

![comparison](docs/comparison-board.png)

## Using it

```rust
use anime_intro::Intro;

struct App { intro: Intro, /* … */ }

fn view(s: &App, cx: &mut rune::Cx<App>) -> rune::El {
    if !s.intro.is_finished() {
        return s.intro.view();          // fills its parent: film fitted and centred on black
    }
    library_view(s, cx)
}

fn poll(s: &mut App, clock: f64, tx: &mut rune::Tx) -> bool {
    s.intro.tick(clock, tx)             // true while the intro needs frames
}

let spec = rune::AppSpec {
    fonts: &[/* the app's faces */, anime_intro::ZEN_DOTS,
             anime_intro::ZEN_KAKU_GOTHIC_NEW_BOLD, anime_intro::MONTSERRAT],
    setup: Some(|s: &mut App, waker| s.intro.start(Some(waker))),
    poll: Some(poll),
    ..rune::AppSpec::new("AnimeRune", (1280.0, 800.0), App::new, view)
};
```

| API | |
| --- | --- |
| `Intro::new()` / `Intro::with_score(Option<PathBuf>)` | Builds the intro; the score starts opening at once. `new` uses `SCORE_PATH` (this crate's `assets/`); a shipped app passes its own copy, or `None` for silence. |
| `.muted(bool)`, `set_muted`, `is_muted` | Picture only, or mute mid-intro. |
| `start(Option<Waker>)` | Arms the intro; the next `tick` anchors the clock and starts the score. Calling it again restarts. |
| `tick(clock, &mut Tx) -> bool` | Call from `poll` with its clock. Advances the film, lands the frame's changes at once, returns whether more frames are needed. |
| `view() -> El` | The current moment, filling its parent (key `anime-intro`). Black before `start` and after the end. |
| `skip()` | Graceful exit: picture and score fade to black over `SKIP_FADE` (0.45 s), then `is_finished`. |
| `restart()`, `is_running()`, `is_finished()`, `time()` | Control and state. |
| `view_at(t, w, h)` | Any moment at any size, for stills and tests. |
| `FONTS`, `ZEN_DOTS`, `ZEN_KAKU_GOTHIC_NEW_BOLD`, `MONTSERRAT` | The three faces to register in `AppSpec::fonts`. |

**Audio sync.** `tick` holds the picture at t = 0 (still black) until the score reports
`Playing`, then anchors the film clock to the score's position, so both start together. If the
score fails, is missing or takes more than 0.4 s, the picture runs on its own. Muted or silent
intros start immediately. In headless tooling runs (`--snap`, `--frames`) there is no sound and
the film clock is Rune's virtual clock, so `--at 5.6` shows the film at 5.6 s.

## Preview

```sh
cd crates/anime-intro
cargo run --release --example preview                # Space restarts, Esc skips, M mutes
cargo run --release --example preview -- --snap still.png --at 5.6 --size 1920x1080 --scale 1
sh tools/snap-all.sh release                         # 11 moments + docs/comparison-board.png
powershell -NoProfile -ExecutionPolicy Bypass -File tools/live-check.ps1   # live timing, CPU, captures
```

Environment switches for the preview: `ANIME_INTRO_MUTE=1`, `ANIME_INTRO_LOG=1` (score state,
drift and frame intervals on stderr), `ANIME_INTRO_SIZE=1920x1080`, `ANIME_INTRO_QUIT=1`.

## How each element is drawn

The scene (`src/draw.rs`) mirrors the film's SVG tree element for element and in the same paint
order. `src/film.rs` holds the film's maths verbatim: `env`, the fframes timelines (CSS
cubic-béziers `ease-out` 0,0,.58,1 and `ease-in-out` .42,0,.58,1, holding between keys), the
flare envelope and the LCG that seeds the 72 motes.

| Film element (SVG) | Rune |
| --- | --- |
| Stage, radial `bgGrad` | Full-stage element with an elliptical `radial_gradient` (0.75 W × 0.75 H) |
| 72 dust motes, three depths, parallax, twinkle, flare wave | One small element each with the `mote` radial gradient; positions/opacity from the film's formula every frame |
| Point of light (`coreGlow` + core) | Radial-gradient disc + filled round box |
| Halo (`haloGrad`), breathing | Radial-gradient disc, radius and opacity from the film's timelines |
| Two arcs with fading comet trails | One `canvas` `Shape`: a round-capped stroke per 3° segment, each with the film's width and opacity (the film also drew one path per segment) |
| Arc heads (`headGlow` + core) | Radial-gradient discs + dots |
| Ghost echoes, disc edge, corona hairline, pulse | Round boxes with a `border` centred on the radius (a stroked circle) |
| Dark disc (`discGrad`, off-centre) | Round box, `radial_gradient` centred at (0.5, 0.42) |
| Completed ring, `stroke="url(#ringGrad)"` | A disc filled with the 3-stop horizontal `linear_gradient`, with `cutout_circle` punching out the inside: an exact gradient-stroked ring |
| Corona bloom (`feGaussianBlur` σ 11 on the ring) | The ring as a bordered box with layer `blur(11)` |
| Diamond-ring bead and jewel (`beadGlow`) | Radial-gradient discs |
| Anamorphic streak and four-point glint (`<ellipse>` with linear gradients) | Round-ended bars with the same lengthwise `linear_gradient`; the glint pair sits in a container turned with `rotate` |
| Hero highlight across the ring | Seven 8° arcs as chord strokes in a `canvas` |
| Slow push-in camera, exit contraction | One container with `scale` about (960, 585) and `opacity` for the exit |
| Wordmark "Anime Library", Zen Dots 92, tracking settling 0.30 → 0.05 em | Two text runs (`Family::Named("Zen Dots")`, `tracking` per frame), centred as a unit |
| Two-tone vertical ink gradients (`animeGrad`, `libraryGrad`) | Each word in its bottom colour, with a copy in its top colour clipped to the gradient box by `clip_fade_linear` (alpha ramps linearly to 0 at the bottom): source-over of that ramp is the gradient |
| Centre-out wipe (`mask` with 12 % feathers) | A container with `clip_fade_linear` feathers of 12 % of its width, growing from the centre |
| Blur-to-sharp reveal (`feGaussianBlur` 9 → 0) | Layer `blur(σ)` on the ink group, removed at 0 |
| Title glow (`feGaussianBlur` σ 16, `#8B5CF6`) | A violet copy of the lockup with layer `blur(16)` and the film's opacity curve |
| Sheen (`sheenGrad` 0 → 0.85 → 0) | White copies clipped to a moving band with linear feathers on both sides: a triangular 0.85 peak, as the gradient |
| Katakana アニメライブラリー, Zen Kaku Gothic New Bold, trailing 0.30 s | Text run with its own settle clock, `#B8A4FF` |
| Tagline written by the comet, Montserrat 38, tracking 4 | One text element per letter, placed from prefix widths measured once (as the film did with `text_width`), each with its ignition alpha, flash colour and lift |
| Tagline halo (`tagGlow` σ 6) | Violet per-letter copies in a layer `blur(6)` group (only while a letter glows) |
| Comet head and trail | Radial-gradient disc + dot; trail as 34 round-capped strokes in a `canvas` |
| Hold shimmer, staggered exit | The film's formulas on letter colour, glow and group opacities |

Everything is rebuilt from the clock each frame; the root sets `instant_changes()` and
`motion(Spring::NONE)` and `tick` calls `tx.instant()`, so nothing springs between frames.

### Where Rune differs from SVG, and what was done

- **Gradient interpolation.** Rune interpolates gradient stops premultiplied; SVG/Skia
  unpremultiplied, which matters where a glow fades and changes hue at once (the flare bead
  looked firmer-edged). The large glows (halo, bead, jewel, heads, core) are resampled to 12
  stops with SVG's rule (`svg_stops`); the mid-radius error went from about 20 to under 6 levels.
- **Text centring.** Rune's measured width includes the tracking after the last letter; SVG's
  `text-anchor="middle"` doesn't. Lines are centred on the width less one tracking, which puts
  every line on the film's ink bounds to the pixel (wordmark 529–1386, katakana 784–1136,
  tagline 669–1248 at 1080p).
- **Text gradients** are not a Rune primitive; the two-copy faded clip reproduces them (the
  gradient box was measured from the film: baseline −0.941 em to +0.315 em). The overlap adds
  a hair of extra coverage on glyph edges, not visible at normal size.
- **Thin ellipses** (streak, glint) are round-ended bars: at 2.6–3.2 px thick the ellipse's
  taper and the bar's round end differ by less than a pixel, inside a gradient that is already
  near zero there.
- **The haze streak** (18 px tall) is also a round-ended bar rather than an ellipse; its ends sit
  where `streakGrad` has faded out.

## Verification

- `docs/comparison-board.png`: film (left) and Rune (right) at 0.47, 1.40, 2.33, 2.53, 2.80,
  3.72, 4.18, 4.85, 5.60, 6.52 and 6.98 s (`tools/snap-all.sh`, `tools/board.py`).
- Against the MP4, mean |diff| is 0.3–1.7/255 per frame. Most of that is the H.264 encode,
  which crushes the near-black background by about 2 levels: against the film's lossless Skia
  stills (`Video/animelibrary-eclipse/frames/4.85s.png`, `5.6s.png`) Rune differs by 0.31 and
  0.38/255, and by 0.32/255 when rendered at 200 % and downsampled.
- `docs/live/`: captures of the real window at about 2.6 s and 5.7 s (`tools/live-check.ps1`).

### Measured live (release build, Windows 11, RX 7900 XTX, 144 Hz display, 1920×1080 window at 100 %)

| | |
| --- | --- |
| Frames over the 7 s intro | 954 (the display's rate; frame interval p50 6.95 ms, p95 7.41 ms, p99 17.2 ms, one frame over 25 ms) |
| CPU while playing | 9–15 % of one core (≈ 1 % of the 16-thread CPU) |
| View rebuild + layout + encode per frame (headless timing) | mean 0.7 ms, p50 0.34 ms at 1080p; 1.1 ms mean at 200 % |
| Window on screen after launch | 0.31–0.39 s |
| Score | Loading → Playing at t = 0, plays to 7.0 s; speaker endpoint peak meter (`tools/audio-meter.ps1`): silent baseline 0.0000, then 0.13 / 0.38 / 0.53 / 0.43 / 0.37 / 0.26 per second from 1–7 s, matching the score's swell into the ring chime and title bloom |
| Picture vs score | the film clock is anchored to the player's position when it reports Playing; `ANIME_INTRO_LOG` measured 0.0 ms drift over 905 frames (Rune's Windows player reports a position that follows its playback clock) |

Rebuilding the whole view every frame costs well under a millisecond, so the Live-values path
(binding opacities and offsets without re-running the view) wasn't needed. `tick` asks for each
next frame with `wake_after(0)` only while the intro plays, so the window rests once it ends.

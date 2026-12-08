# AnimeRune design language: Violet Eclipse

The app continues the intro film. The same night, the same light, the same type. Every motif
has a reason from the film. Nothing is decoration for its own sake.

## Palette (`src/theme.rs`)

| Token | Hex | Use |
| --- | --- | --- |
| bg | `#07060D` | midnight base |
| surface / surface_hi | `#110F1F` / `#1A1630` | cards, fields, glass tints |
| line | `#C8BCF0` @ 10 % | hairline borders |
| text / text_2 / text_3 | `#F4F0FF` / `#B6ADD6` / `#7C739E` | primary, secondary, meta |
| violet / violet_hi | `#8B5CF6` / `#B8A4FF` | accent, glow, active state |
| lavender | `#E2DAFB` | soft highlights |
| indigo | `#2A1F66` | atmosphere |
| sakura | `#FF85DD` | the accent from the Anime Library logo, only at bright ends: where progress light has reached, comet heads, the bead's glow, hearts |
| violet_lit (orchid) | `#D45AF7` | a primary button's gradient end, violet warming toward sakura |
| rose | `#FF7AB8` | errors and missing files |

Sakura is never a surface, a fill or a background: the night stays violet and black, and pink
is the light at the end of things.

## Type

- **Zen Dots:** the wordmark and rare display moments only. Inked as the intro inks it: one
  continuous sweep across "Anime Library", the original logo's light (`#FF8ADF` → `#E97AF5` →
  `#C46CFF` → `#8B55F8`). Pink and violet are neighbours on the wheel; they read as one family
  only when the orchid between them carries the eye and both stay saturated.
- **Screen titles** (Watched, Favorites, Settings): Zen Dots caps at 38, leaning (the face's
  oblique), in the same ink sweep over a soft violet glow (`components/ink.rs`, `title`). The old
  app's italic WATCHED, given the logo's light. Only screen titles; section heads stay
  Montserrat, with a sakura→violet bar.
- **Montserrat:** all UI (Regular 400, SemiBold 600). Titles 44 / 21 / 14, meta 12–13.
- **Zen Kaku Gothic New:** Japanese and CJK title fallback, and katakana accents.
- **Kickers:** 11.5 pt SemiBold caps tracked 2.4, violet_hi, led by a glowing violet dot.

## Motifs

- **The eclipse mark:** a violet ring around a black disc, with the diamond-ring bead at its
  base. Used for the logo, the watched badge and progress rings.
- **Light as feedback:** progress is a violet-to-lavender bar or ring that glows. Completion is
  the bead lighting up.
- **The comet:** a small bright head with a fading trail. It "writes" or "draws" new things
  (the tagline in the intro, toasts, a newly scanned title).
- **Atmosphere:** the current hero picture, blurred huge behind the page and fading into
  midnight. Violet and indigo radial light at the corners.
- **Glass:** nav, search, secondary buttons and player chrome use backdrop blur over a
  surface tint with a hairline border.

## Motion

- Springs everywhere (Rune `motion::SNAPPY` for controls, default for layout, `CALM` for
  atmosphere). Nothing linear.
- Hover lifts a poster (scale 1.045, violet border, violet glow shadow). Press scales 0.95–0.97.
- The nav pill flies between tabs (`matched("nav-pill")`).
- Shared-element flights: a poster flies into the details hero (`matched("poster-<id>")`), and
  an episode thumbnail expands into the player. The player's title card docks into the header
  on live values (`Live` scale, offset and fade), aimed by both ends' `on_layout`.
- Episode titles everywhere are anime-core's `display_title`: no series, number or release
  tags; "Episode N" when the file name carries no title.
- **Flow, with a cause.** Motion plays when something happened, and nothing redraws while you
  sit still:
  - The poster wall rises in as a wave from the top left whenever a wall opens or a search
    reflows it (rows a virtual list remounts on scroll never replay it). Wall to wall, posters
    don't fly across the window; they fly only to and from the details page.
  - Hovering a poster sends one band of light across it (the intro's sheen, sakura at its
    edges); the next hover sends it back the other way.
  - The hero's art sits back under the scroll (parallax, 0.22 of the page's speed) and, each
    time Home shows it, drifts slowly in over 14 s and rests. A looping drift cost a sixth of a
    core for as long as the hero showed; a single drift costs nothing once it lands.
  - Season lists push past each other the way the strip reads: the new one in from the side its
    tab sits on, the old one out the other way.
- Respect reduced motion: flights become fades, and none of the above plays.

## Moving between tabs

Tab to tab, the pages push past each other the way the nav pill moves (Home is leftmost): the
old page clears out fast (0.16 s) as the new one glides in (0.42 s), and a wall rides in with
its page rather than cascading (the cascade is for launch). Anything else (details, the
player, back) crossfades with its flights. Reduced motion crossfades everything.

## Screens

- **Intro (launch):** the native Violet Eclipse film (crates/anime-intro). Click, key or Esc
  skips with a quick fade. It hands off to Home with the atmosphere already lit.
- **Home:** topbar (wordmark, glass nav, search), a Continue spotlight hero (the series'
  AniList banner, full bleed under a violet-night grade: deep on the left where the words sit,
  an indigo wash, a soft violet light low on the right, fading into the page; with no banner,
  the poster blurred into a wash with the poster itself as key art, upright, full height and flush right, its left edge melting into the wash (a tilted card read as misaligned beside the banners); never an episode
  frame), series, "S2 · E23" and the episode's own title, Resume and Details. The page's
  atmosphere is the same art, a Continue carousel holding everything after the
  hero; its count is an orchid badge beside the title (as is the library's), which springs in when Home appears and rolls to its new number when it changes (`widgets::count_badge`). Its cards share the width when they fit at 270–360 wide.
  Otherwise they scroll at 304 with glass arrows on the side that has more, a mouse wheel
  turned sideways, and drag with a fling (`components/strip.rs`, shared with the season tabs
  and the open dock), and the poster wall (responsive columns that fill the width,
  virtualized rows, watched badge, favorite heart, partial-progress bar). Once the hero and
  the carousel have both scrolled away, the Continue dock springs down under the topbar: a full-width band, the topbar's second
  line, that the wall scrolls under rather than a card floating over it. Closed it is one slim
  line (the kicker and count, the latest episode's still, series and "S1 · E3 · title", time left,
  Resume, a thread of progress light along its foot); a press on it or its chevron opens it into
  a row of every episode in progress (still, progress, time left; a press plays, resting warms).
  The chevron, Esc or Continue Watching coming back closes it; the "Sticky Continue Watching" setting turns
  it off. It is dense tinted glass, not a backdrop blur: Home already spends Rune's four blurs a
  frame.
- **Details:** the poster flies in. The ambient backdrop becomes that series' art. Season tabs
  (including OP/ED) with a flying pill, on a full-width glass band that sticks to the top of
  the page as the episodes scroll under it (hairline and shadow only while stuck). The strip
  scrolls every way a hand expects: trackpad and tilt wheel, a plain wheel turned sideways,
  click-and-drag with a fling (a drag never presses a tab), and small arrows that page it; the
  arrows and the veils under them show only on the side with more tabs. Episode rows with thumbnails, progress, watched toggles
  and hearts. Bulk season actions in a glass menu.
- **Watched / Favorites:** the same wall, filtered, with an empty state drawn around the
  eclipse mark.
- **Search:** live filter as you type. Results reflow with layout springs and non-matches fade.
- **Player:** mpv video under a frosted violet control bar that
  auto-hides with the cursor: the bar sinks below the bottom edge on an ease-in (its glass and
  controls fading in the last third, the controls blurring as they go) while the header lifts
  away in step, a curtain clearing the frame; both spring back with a touch of overshoot, from
  wherever they are. Subtitles (ASS dialogue too, through `sub-pos`) ride above the bar and follow
  it down and up. Glass track menus for audio and subtitles. The
  title card (series kicker, "S2 · E23", the episode's title, the comet) opens each file on a
  soft pool of shadow; when its time is up the kicker and episode line dissolve and the title
  alone shrinks and glides onto its own words in the compact header beside Back, which stays
  up a moment, then hides with the chrome. Intent warms the file: resting the pointer or
  keyboard focus 150 ms on a Resume or Play button, a Continue card or an episode row preloads it
  in mpv (paused at the resume point, first frame drawn, no session, no progress), so the press
  cuts straight to the playing video on the next frame: no still, no crossfade (a crossfade drew
  the page fading out over the video), and two pixels of the warm file stay drawn under the
  atmosphere, because a native surface draws nothing on the frame its element first mounts. A cold press starts mpv on the press; the episode's still flies
  in pushing slowly in, and dissolves into the first real frame as soon as it arrives (the
  eclipse ring only when that takes over 300 ms). A next-episode card with a countdown ring near the end. A
  seek bar with a hover time bubble.
- **Settings:** library folders (native folder picker), rescan with live progress on an
  eclipse ring, watcher cadence, volume, skipping filler and recap episodes, intro on/off, and
  an About page with the eclipse.
- **Toasts:** glass pills that slide in, written by the comet.
- **Tray:** Open Library / Quit (tray-icon crate). Single instance via `rune::single_instance`.

## Data rule

AnimeRune reads and writes only its own data folder (`%LOCALAPPDATA%\AnimeRune` on Windows,
`~/Library/Application Support/AnimeRune` on macOS, `~/.local/share/AnimeRune` on Linux;
override with `ANIMERUNE_DATA_DIR`). Your video files are only ever read.

# Builds AnimeRune in release and assembles the portable folder:
#
#   dist\AnimeRune\  (at the repository root)
#     AnimeRune.exe            the app (eclipse icon and version info embedded)
#     libmpv-2.dll             the video engine (from bin\)
#     assets\eclipse-score.wav the intro's score
#     README.txt               how to run it, and where ffmpeg goes
#     LICENSE.txt, THIRD-PARTY.txt   the app's licence and its bundled parts'
#
# Run from anywhere:  powershell -NoProfile -ExecutionPolicy Bypass -File app\tools\package.ps1
# Fonts are compiled into the exe; nothing else is needed at run time. ffmpeg/ffprobe (for
# thumbnails) are NOT bundled: the engine looks in bin\ next to the exe, then on PATH.
param([switch]$NoBuild)
$ErrorActionPreference = "Stop"

$app  = Split-Path -Parent $PSScriptRoot           # ...\AnimeRune\app
$root = Split-Path -Parent $app                    # ...\AnimeRune
$dist = Join-Path $root "dist\AnimeRune"

# A release for others: the compiler's own paths (your user folder, this checkout) are rewritten
# so the exe doesn't carry them. Its own target folder keeps these flags from rebuilding the
# everyday `cargo run --release` build, and its own CARGO_HOME (crates downloaded once, inside
# that folder) keeps the user folder out of paths that dependencies bake in with env!().
$env:CARGO_TARGET_DIR = Join-Path $app "target\package"
$cargoHome = Join-Path $app "target\package\cargo-home"
$env:CARGO_HOME = $cargoHome
# CARGO_ENCODED_RUSTFLAGS separates flags with 0x1F, so a path with a space stays one flag.
# The last matching remap wins, so the cargo home (inside the checkout) comes after the root.
$env:RUSTFLAGS = $null
# and no symbol table: its names (build folders among them) escape the remap
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$HOME=~" + [char]0x1F + "--remap-path-prefix=$root=anime-library" + [char]0x1F + "--remap-path-prefix=$cargoHome=cargo" + [char]0x1F + "-Cstrip=symbols"
# The remap doesn't reach env!("CARGO_MANIFEST_DIR") strings. Our own crates use theirs only in
# debug builds; link-time optimisation drops the dependencies' unused ones (test helpers).
$env:CARGO_PROFILE_RELEASE_LTO = "thin"

if (-not $NoBuild) {
    Push-Location $app
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" }
    } finally { Pop-Location }
}

$exe   = Join-Path $app "target\package\release\animerune.exe"
$dll   = Join-Path $root "bin\libmpv-2.dll"
$score = Join-Path $app "assets\eclipse-score.wav"
foreach ($f in @($exe, $dll, $score)) {
    if (-not (Test-Path $f)) { throw "missing: $f" }
}

# Refuse to ship an exe that still names this machine: the checkout, the home folder, the user.
$text = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($exe))
$wide = [System.Text.Encoding]::Unicode.GetString([System.IO.File]::ReadAllBytes($exe))
$needles = @($root, $root.Replace('\', '/'), $HOME, $HOME.Replace('\', '/'), "\$env:USERNAME\", "/$env:USERNAME/") |
    Where-Object { $_ -and $_.Trim('\', '/').Length -ge 3 } | Select-Object -Unique
foreach ($n in $needles) {
    foreach ($t in @($text, $wide)) {
        $at = $t.IndexOf($n, [System.StringComparison]::OrdinalIgnoreCase)
        if ($at -ge 0) {
            $end = [Math]::Min($t.Length, $at + 120)
            throw "the exe still contains a build path: $($t.Substring($at, $end - $at))"
        }
    }
}

if (Get-Process AnimeRune -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dist*" }) {
    throw "AnimeRune is running from $dist; quit it (tray > Quit) first"
}

New-Item -ItemType Directory -Force -Path (Join-Path $dist "assets") | Out-Null
Copy-Item $exe   (Join-Path $dist "AnimeRune.exe") -Force
Copy-Item $dll   (Join-Path $dist "libmpv-2.dll") -Force
Copy-Item $score (Join-Path $dist "assets\eclipse-score.wav") -Force

$readme = @"
Anime Library (AnimeRune)
=========================
https://github.com/MustafaBogey/anime-library

Double-click AnimeRune.exe. No install needed.

What's here
- AnimeRune.exe             the app
- libmpv-2.dll              the video engine (keep it next to the exe)
- assets\eclipse-score.wav  the launch intro's score

Your library lives in %LOCALAPPDATA%\AnimeRune (set ANIMERUNE_DATA_DIR to use another folder).

Thumbnails need ffmpeg.exe and ffprobe.exe. They are not included: put them in a bin\ folder
next to AnimeRune.exe, or anywhere on PATH (for example https://www.gyan.dev/ffmpeg/builds/).
Without them the library still works; episode pictures just don't get made.

Only one copy runs at a time: launching it again brings the open window forward. Closing the
window quits (your place in the episode is saved first); the tray icon has Open Library / Quit.
"@
Set-Content -Path (Join-Path $dist "README.txt") -Value $readme -Encoding UTF8
Copy-Item (Join-Path $root "LICENSE") (Join-Path $dist "LICENSE.txt") -Force
Copy-Item (Join-Path $root "THIRD-PARTY.md") (Join-Path $dist "THIRD-PARTY.txt") -Force

Get-ChildItem -Recurse $dist | Where-Object { -not $_.PSIsContainer } |
    Select-Object @{n="File";e={$_.FullName.Substring($dist.Length + 1)}}, @{n="MB";e={[math]::Round($_.Length / 1MB, 2)}} |
    Format-Table -AutoSize | Out-String | Write-Host
Write-Host "dist ready: $dist"

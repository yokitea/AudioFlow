# AudioFlow

**Put one album on. Listen to it all the way through.**

AudioFlow is a desktop music player for people who listen to albums, not playlists. Line up a few
records on the shelf, drop one on the deck, and it plays from the first track to the last -
gapless, with no queue to build. An optional library can index a huge collection into a
catalogue you pick from, but the deck still plays one album at a time - the library never steers
playback on its own.

It plays lossless files without colouring them: no EQ, no loudness normalisation, no hidden mixer.
The output runs at the file's own sample rate whenever the hardware allows it, and a true-peak
guard catches overshoot *between* samples before it reaches your DAC. It runs on Linux, Windows and
macOS.

```
   decode ──▶ [SRC] ──▶ [TRIM] ──▶ [VOLUME] ──▶ true-peak guard ──▶ ring ──▶ device
```

Every bracketed stage is off by default. When a stage is off, the samples passing through it are
bit-identical to the ones that went in - and the deck shows which stages actually acted, so the
BIT-PERFECT lamp is a reading, not a promise. When the OS mixer is still in the path the lamp reads
SHARED instead, because exact samples through a mixer are not the same promise.

## What you get

- **The album is the unit.** A folder is a record. Add albums, pick one, listen. No track-by-track
  queue, no shuffle, no "play this one first" - that is the point, not a missing feature.
- **Gapless joins.** Track boundaries are sample boundaries: the last sample of one track is
  followed directly by the first of the next. Live albums, DJ mixes and concept records play as one
  continuous side.
- **Nothing between you and the file.** No EQ, no loudness normalisation, no dither, no hidden sum
  stage. When nothing is adjusted, what leaves the machine is what was in the file.
- **A guard that listens ahead.** The true-peak guard catches inter-sample peaks a DAC would turn
  into crackle, and pulls gain down only for the moment that needs it - 3 ms look-ahead, smooth
  120 ms release, no pumping. Material that never gets close is untouched.
- **Honest instruments.** The VU needles are modelled like real moving-coil meters - amplitude, not
  decibels, with the right ~300 ms integration - and the BIT-PERFECT lamp reflects what the signal
  path actually did: BIT PERFECT only when the device is held directly, SHARED when the samples
  are exact but the OS mixer is in the path, off when a stage processed them.
- **Your DAC, not the OS mixer.** The volume knob is the deck's own attenuator inside the engine;
  the system volume is left alone. It only turns down, so it can never make the guard's ceiling a
  lie.
- **A real deck, not a form.** Spinning reels, a tape counter, chunky keys, cover art on the sleeve.
  It stays a two-column deck down to 1024×600 and gives up meter size last.
- **A library only if you ask for one.** Off by default: a folder is an album; ten folders is a
  shelf. Turn the library on and AudioFlow indexes big collections into a private SQLite catalogue
  - artists, formats, cover art - and lets you pick albums onto the shelf by clicking a cover. It
  is a catalogue, not a player: picking never starts playback and never reorders the shelf.
  Settings are remembered in one small JSON file.
- **Media keys and exclusive output, where the platform has them.** Keyboard / Now Playing widget
  controls on Linux (MPRIS) and macOS (MPRemoteCommandCenter), and EXCL for direct hardware access
  (ALSA `hw:` on Linux, CoreAudio hog mode on macOS, WASAPI exclusive mode on Windows) - that
  direct access is what lets the lamp read BIT PERFECT instead of SHARED.
- **Exclusive is a loan of the device.** While a tape plays in EXCL, the deck owns that output:
  other apps (a browser, a game, a call) go silent on it or report it as in use. Turn EXCL off
  to share it again, or point them at another output. The device is released as soon as the
  transport stops - EXCL only exists while a stream does.
- **A mini player for the desk beside you.** The MINI button opens a compact window with only the
  shelf and the transport: pick an album, play, pause, stop, skip, scrub, and set the volume.
  It replaces the deck while it is up, and closing it brings the deck back. The engine keeps
  playing either way - the mini window never owns a second stream.

## Using it

1. **Add albums…** - or drag folders onto the window. Each folder becomes a reel on the shelf.
2. Click a reel, press **PLAY**. It runs to the end of the reel and stops there.
3. **NEXT / PREV** move inside the album, **REW** restarts the track (or steps back near its start),
   and **REV** makes the deck continue with the next album when this one runs out.
4. At the end, **END OF REEL** offers **Replay** or **Clear shelf**, so the next record has room.

Trim, guard, ring depth, volume, output device and the shelf are all remembered between launches.

## Library (optional)

Press **LIBRARY** on the deck to open the library window, add one or more music folders as roots,
and AudioFlow indexes them in the background - tens of thousands of files are fine (it was built
and verified against a 1.9 TiB, 93,517-file collection). Albums are grouped per artist and per
format: lossless by sample rate and bit depth, MP3 by rate and kbps (a VBR album whose tracks
disagree becomes *Mixed*), DSD by DSD64/128/256. Click a cover to put that album on the shelf;
playback stays exactly as manual as before. Closing the library window hides it - the deck keeps
playing - and the switch, roots and index survive restarts. Full details in
[docs/LIBRARY.md](docs/LIBRARY.md).

## Formats

- **Lossless:** FLAC, WAV, AIFF, ALAC - plus CUE sheets that carve an image into tracks.
- **Also plays:** MP3, AAC/M4A, Ogg Vorbis.
- **DSD:** `.dsf` and uncompressed DSDIFF (`.dff`) are converted to PCM on the fly. That conversion
  is filtering, so DSD is never bit-perfect - and the deck says so instead of pretending.
- **Not supported:** WavPack, Monkey's Audio, Opus, CAF, DST-compressed DSD and SACD `.iso`. The
  shelf explains why instead of failing on the first click.

## Download and install

Grab the package for your platform from the GitHub releases page:

- **macOS:** `.dmg` for Intel and Apple Silicon. The build is not notarised yet, so the first launch
  needs right-click → Open.
- **Windows:** `.msi` or the NSIS `.exe`. SmartScreen warns until the installer is code-signed.
- **Linux:** `.deb`, `.rpm` or `.AppImage` (the AppImage needs `chmod +x` and `libfuse2`).

## Run from source

```bash
./scripts/dev.sh                      # engine tests, then the deck
AUDIOFLOW_LIBRARY=/path/to/an/album ./scripts/dev.sh
./scripts/verify.sh                   # the engine's own claims, checked
./scripts/build.sh                    # release build (+ bundle if tauri-cli is installed)
```

Requirements: Rust stable (1.85+), and on Linux `libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev
libasound2-dev libxdo-dev cmake nasm`. No Node, no `node_modules`: the UI is plain HTML/CSS/JS.

The deck also opens in a plain browser: `ui/index.html` (or `?demo=1`) runs its demo mode, which is
how the layout is checked without an engine or a DAC.

## Under the hood

The engine is a Rust library with no idea that a UI exists. It decodes with Symphonia, trims encoder
delay/padding, resamples only when the device cannot run the file's rate, applies trim and volume,
runs the true-peak guard, and feeds a lock-free ring that the audio callback drains. Every stage
that touches a sample reports itself - that is what the BIT-PERFECT lamp reads.

The full engineering story (signal path, measurements, resampler response, DSD decimator,
verification tables, design notes) lives in [docs/DSP.md](docs/DSP.md).

## Known limits

- No playlists, shuffle, repeat or crossfade. One reel at a time, by design.
- The shelf has no sorting or search; ten folders is the design point.
- DSD reaches the DAC as PCM (no DoP or native DSD).
- Bundles are ad-hoc signed at best and not notarised yet.

## Docs

- [docs/DSP.md](docs/DSP.md) - the DSP and engineering detail.
- [docs/HANDOFF.md](docs/HANDOFF.md) - hand-off notes for working on the code.
- [docs/ANDROID_PORT.md](docs/ANDROID_PORT.md) - the Android 0.1.1 port plan and status.
- [docs/BITPERFECT_ANDROID.md](docs/BITPERFECT_ANDROID.md) - Android bit-perfect research and probe results.
- [docs/BITPERFECT_PLAN.md](docs/BITPERFECT_PLAN.md) - Android bit-perfect 0.4.0 plan (M0–M5).

## License

MIT.

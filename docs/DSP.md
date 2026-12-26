# AudioFlow - the engineering detail

This is the technical companion to the README: what the signal path does, why each stage exists,
and the measurements behind the claims. The deck's own design notes and the repository layout are
here as well, because they are implementation detail rather than a user benefit.

## Signal path

```
   decode ──▶ [SRC] ──▶ [TRIM] ──▶ [VOLUME] ──▶ true-peak guard ──▶ ring ──▶ device
   FLAC/WAV   only if   only if    only if      catches only
   delay+pad  the DAC   TRIM was   the knob     material above
   trimmed    can't do  moved      was turned   the ceiling
              the rate
```

Every bracketed stage is *off by default*, and when a stage is off the samples that pass through it
are bit-identical to the ones that went in. The deck shows which stages actually acted, so the
"bit perfect" lamp is a reading, not a promise.

## Bit transparency

The internal representation is `f32`, which is not a compromise: every 16, 20 and 24-bit integer
PCM value is exactly representable in an IEEE-754 binary32 significand, so nothing is rounded on
decode. There is no EQ, no loudness normalisation, no dither, no hidden sum stage. The device is
asked to run at the file's rate, so a 96 kHz FLAC leaves the machine at 96 kHz.

32-bit integer material takes a separate passthrough path for exactly that reason.

## Gapless

Symphonia trims encoder delay and padding natively, and the feeder never stops between tracks: the
ring buffer, the limiter's delay line and (when needed) the resampler's filter history all stay
running across a boundary. A Pink Floyd side is one continuous stream of samples, not ten files
with ten silences glued between them.

## True-peak guard

Inter-sample overshoot is real: a waveform that reads exactly 1.0 at every sample can peak 1.6 dB
higher between samples, and the DAC reproduces that, so a player that only watches sample peaks can
still produce the crackle people call "suara pecah". The guard estimates the intersample peak with a
12-tap polyphase FIR (4 phases, ~-80 dB stopband), looks 3 ms ahead, and pulls gain down only for
the material that would exceed the ceiling - with the release tail long enough (120 ms) that it
never pumps. When it is not engaged it is a wire.

## The volume knob

The knob is the deck's own gain, not the system's. It sits on the output plate and scales samples
inside the engine, before the true-peak guard - the only place a level change can be honest,
because the guard then protects the level that actually leaves the machine and the meters read
after it. It attenuates only: 0 dB is the loudest the deck will play, so turning it cannot make the
ceiling a lie. The OS mixer is left alone, which also means another app changing the system volume
cannot silently move the deck's level mid-side. Moving the knob *is* a change to samples, so the
BIT-PERFECT lamp goes out while it is off unity, exactly as it does for TRIM.

## The deck and its meters

Two ballistic VU meters, spinning reels, a tape counter, chunky keys. The VU movement is modelled
honestly: a real moving-coil meter integrates ~300 ms and deflects in proportion to *amplitude*, not
decibels, which is why the dial has -20 and -10 far apart and -3, -2, -1, 0 crowded near the top.
0 VU is the alignment level (`vu_reference_db`, default -18 dBFS), so a tape op reads +3 VU and sees
+3 VU.

The deck is furniture with a priority order, and the meters are at the top of it. On a 1024x600
second panel it stays two columns - the shelf narrows to 340 px rather than sliding underneath - and
a short window gives up tape-bay height, padding and key size before it touches a dial. Only below
~900 px wide does the shelf move under the deck, and only below ~560 px tall does the page scroll
instead of squeezing the meters toward nothing. Scrollbars are drawn, not native: the platform's are
white in light mode, which looks like a strip of plastic laid across the walnut.

## Cue sheets

If the folder has a `.cue`, the sheet decides what the album is - it is not treated as one more
file. Tracks become frame windows inside the image file (CUE times are `mm:ss:ff` at 75 frames per
second), so the joins are sectors inside one file rather than file boundaries, which is how a real
CD rip is gapless. Multi-file sheets, `REM DATE`/`GENRE`, hidden-track `INDEX 00`, quoted titles with
spaces, and UTF-8 or cp1252 bytes are handled. A sheet pointing at a missing file falls back to the
folder's own files rather than showing an empty album.

The property the test checks: concatenating the windows is **bit-identical** to decoding the image
once, and every track ends exactly where the next begins.

## DSD

`.dsf` and uncompressed DSDIFF (`.dff`) play. The path is: container -> 1-bit stream at 2.8224 MHz
(DSD64) -> **5-stage CIC decimator, R = 8** -> the same verified polyphase resampler -> device.

The CIC is there because a 29.4:1 decimation with a windowed sinc would need thousands of taps per
phase; five cascaded integrator-comb stages do the first 8:1 with five integer adds per input sample.

Measured, from the impulse response against the closed form
`((sin(pi R f / fs)) / (R sin(pi f / fs)))^5`:

```
   1000 Hz  |H| =   0.9999  theory   0.9999  diff -0.000 dB
   5000 Hz  |H| =   0.9984  theory   0.9984  diff -0.000 dB
  10000 Hz  |H| =   0.9935  theory   0.9935  diff -0.000 dB
  15000 Hz  |H| =   0.9855  theory   0.9855  diff -0.000 dB
  20000 Hz  |H| =   0.9743  theory   0.9743  diff -0.000 dB     (-0.23 dB droop)
```

and end-to-end, a 1 kHz tone encoded as density into a real `.dsf`: **-6.19 dBFS** against a -6.02
target (peak exactly ±0.500, 129 k frames/second consumed at 96 kHz device clock, `resampled=true`).

So: DSD is **not** bit-transparent - it is being filtered, and the deck's transparency lamp stays off
and the path strip reads `DSD -> PCM · CIC5` whatever the device rate. The -0.23 dB passband droop at
20 kHz for DSD64 is inherent to a single CIC stage; DSD128 gives -0.06 dB. A droop-compensating stage
is on the list, not implemented.

**Not supported, and said out loud instead of guessed at:**

- **DST compression** (`CMPR DST `, most SACD rips). Needs a lossless DSD entropy decoder. Opening
  one returns an error naming the chunk.
- **SACD `.iso`** images: usually DST. `album()` on such a folder returns the explanation, and
  `sacd_extract -s2 -fDSF` produces a folder this player can read.
- **DVD-Audio MLP**. Needs a Meridian Lossless Packing decoder.

## Resampler

Response (192-tap per phase, Kaiser β=10, passband edge 0.95·Nyquist):

```
96k → 48k : 0.0 dB to 20 kHz, -0.5 dB at 22 kHz, -47 dB at 24 kHz, -111 dB above
44.1k → 48k: 0.0 dB to 20 kHz, images at 22.05 kHz and above suppressed by 108 dB
```

The resampler is prefilled with one filter span of silence. Otherwise it cannot produce output
until it has seen 192 samples, which silently drops the first ~4 ms of every stream and breaks the
`output == input × L/M` identity gapless accounting depends on.

Fallback rates are chosen, not inherited. If the device can't do the file's rate, the engine
prefers an exact integer ratio (192 -> 96 is 2:1) over the nearest rate (192 -> 44.1 is 640:147). An
earlier version used the OS default, which turned every hi-res file into the ugly ratio.

## Shelf scanning

The unit is **a folder = an album**. "Add albums…" takes a handful of folders (up to whatever you
line up for this sitting), each becomes a reel on the shelf, click one to play it. A box-set folder
(`CD 1` … `CD 6`) becomes one reel per disc, labelled. Dragging a folder onto the window does the
same thing without the dialog: the album joins the shelf and opens.

Taking records off is equally direct: `×` on a shelf row drops that album, `Clear` empties the
shelf, and both ask once ("Sure?") because the next click re-reads the library. The tape stops at
the end of the last track of the reel - the scrub row gives way to **END OF REEL**, which offers
`Replay` (back to track one, handled by the engine, not by a UI counter) and `Clear shelf` (make
room for the next record). Nothing plays on after the last sample.

Measured on real folders:

```
Pink Floyd - The Dark Side Of The Moon [50-Anniversary][2023]   1 reel  /  10 tracks  in 0.48 s
Frank Zappa - 200 Motels (50th Anniversary Edition)             6 reels / 173 tracks  in 0.26 s
```

An earlier revision walked the whole archive recursively, grouped 24 468 files by tag, and took
**845 seconds** - and the output was worse than slow: single files became "albums", catalogue numbers
became album titles, and `max_albums` returned an arbitrary slice of the mess. A player that wants
ten records does not need an index of 24 000.

Settings (config, output device, shelf, exclusive mode) persist to the platform config directory:

```
~/Library/Application Support/app.audioflow.deck/audioflow.json      macOS
%APPDATA%\app.audioflow.deck\audioflow.json                          Windows
~/.config/app.audioflow.deck/audioflow.json                           Linux
```

Written as a temp file then renamed, because a half-written prefs file that fails to parse would
silently forget which output device you chose.

The engine's own tests need no audio device - `--no-default-features` drops cpal entirely.

## Library index (0.2.0)

The library is a **catalogue, not a player**: it indexes big collections into SQLite and lets the
user pick albums onto the existing shelf. It never decodes audio for playback purposes and never
steers the transport.

**Storage.** Desktop-only, `rusqlite` with the bundled SQLite (no system dependency). The database
lives at `app_config_dir()/library.db` in WAL mode with `user_version = 1`; three tables:
`roots` (path, status), `albums` (path, artist, title, year, `format_key`, `format_label`),
`tracks` (path, position, title, duration). Albums are indexed by
`(album_artist COLLATE NOCASE, format_label COLLATE NOCASE)` so the UI groups without re-sorting.

**Metadata.** Tag headers are read with `lofty` - no full decode. DSD files carry a custom ID3v2
block at the **end** of the `.dsf` stream, parsed by hand, so DSD albums are catalogued too.
Folder semantics: a folder with a CUE sheet is one album; a folder with direct audio is one album
(no recursion into artwork/scan subfolders); a parent without audio recurses into disc subfolders,
each becoming its own album.

**Grouping.** Lossless/PCM grouped by sample rate + bit depth; MP3 by rate + kbps; DSD by
DSD64/128/256. Any album whose tracks disagree on those properties - including VBR MP3 with
varying kbps - gets `format_label = "Mixed"`. Six unit tests cover the grouping and fingerprint
logic.

**Incremental rescan + watcher.** Every folder is fingerprinted from dir/file mtimes; a rescan
re-reads only changed albums (the UI distinguishes *Checking folders…* from *Indexing N changed
albums…*). A recursive `notify` watcher applies live changes. A root that disappears (unplugged
drive) is marked `unavailable` and its albums are retained, not deleted.

**Shelf ownership moved to Rust.** The shelf and `library_enabled` are no longer editable from the
main window: `save_prefs` preserves the stored `shelf` and `library_enabled`, while `set_shelf`
and `pickup_album` write under `prefs_lock`. `pickup_album` checks duplicates and the 15-album
cap in Rust, persists the shelf, and emits `audioflow://shelf` with `origin: "library"`; the deck
refreshes via `scan_shelf` **without** `load_reel`, so playback keeps rolling.

**`library_enabled`** (`#[serde(default)]`, default false) gates the feature: when off, the
scanner worker is stopped and joined, the window hidden, but the database and roots are kept.
Re-enabling via `library_open` restarts the scan without re-reading unchanged folders.

**Linux window chrome (0.2.0).** The native menu bar is now built only on macOS
(`#[cfg(target_os = "macos")]` around the `Submenu "AudioFlow"`), which removes the GTK white
strip under the custom titlebar. Both windows run undecorated and draw a dark titlebar: dragging
is driven from JS via `win.startDragging()` (`-webkit-app-region: drag` is a no-op on WebKitGTK),
deferring the drag 260 ms so a double-click is never eaten as a drag. The double-click handler is
the **sole** caller of `toggleMaximize` - an earlier revision toggled twice per gesture (once from
`mousedown` with `detail >= 2`, once from `dblclick` fallback), and the first toggle's async state
update landed before the second ran, so restoring from maximized instantly re-maximized. Verified
empirically with XTEST: drag moves the window, double-click maximizes and restores, the □ button
toggles, − minimizes, and the library's ✕ hides its window while the app keeps running.

## Build and packaging

`cargo tauri build` on the host produces that host's bundle: `.app` + `.dmg` on macOS, `.msi` +
NSIS `.exe` on Windows, `.deb` + `.rpm` + `.AppImage` on Linux. CI does the same on its runners
when a `v*` tag is pushed, uploads every installer as a run artifact, and assembles them into a
draft release; a manual `workflow_dispatch` builds the installers without tagging, for a check
first.

The window is embedded in the binary at compile time, by a proc macro that reads `ui/`. Cargo
cannot see those files, so `crates/app/build.rs` stamps their contents into the build environment:
editing only the HTML/CSS/JS still relinks the shell, instead of quietly shipping the previous copy.

No bundle is signed with an identity. On Apple Silicon the Mach-O still carries the linker's
ad-hoc signature (`flags=adhoc,linker-signed`), which is what macOS requires before it will run a
binary at all, but it is not notarised: the first launch of a downloaded copy needs
**right-click → Open** (or `xattr -dr com.apple.quarantine /Applications/AudioFlow.app`). Windows
shows SmartScreen until a code-signing certificate exists, and Linux just needs `chmod +x` on the
AppImage plus `libfuse2`. Signing is a certificate problem, not a build problem: add a Developer ID
with `APPLE_SIGNING_IDENTITY` (and notarisation) or a Windows certificate, and the same jobs sign
without changes.

## Layout

```
crates/engine/   the DSP: decoder, resampler, limiter, meters, gapless feeder, device planner
crates/app/      Tauri 2 shell: commands, the engine thread, the IPC contract,
                 library_index.rs (SQLite catalogue: roots/albums/tracks, scanner, watcher)
ui/              the deck: index.html, style.css, vu.js (dial), deck.js (controller)
ui/              the library window: library.html, library.css, library.js (desktop only)
crates/app/icons/ the app icon set, generated from ICON_AF.png at the repo root
scripts/         dev / build / verify
```

The engine is a library with no idea that a UI exists. `crates/app` owns one thread that owns the
`Player`, because `cpal::Stream` is `!Send` on macOS - commands go over a request/reply channel
instead of sharing the stream. See `crates/app/src/engine_thread.rs`.

## What is verified, and how

`cargo test -p audioflow-engine` (the unit and integration suites) plus three ignored tests that
run against a real folder.

| claim | check |
|---|---|
| intersample peak is found, not guessed | `true_peak_finds_the_intersample_overhoot` |
| nothing exits above the ceiling | `hot_signal_never_exits_the_ceiling`, `guard_off_output_is_bit_identical…` |
| a quiet file is untouched, bit for bit | `quiet_material_is_bit_identical_after_the_delay_line` |
| one transient doesn't duck the whole track | `single_transient_is_caught_without_ruining_the_tail` |
| a transparent path is bit-identical end to end | `guard_off_output_is_bit_identical_to_the_decode` (16-bit) and `twenty_four_bit_material_survives_untouched` (24-bit/96k) |
| an album joins with no lost or duplicated frame | `album_seam_has_no_click`, `album_feeds_the_ring_with_exact_gapless_accounting` |
| the ring cannot write a torn frame | `ring_never_writes_a_torn_frame`, `ring_wraps_without_swapping_channels` |
| the resampler is transparent, not merely loud | `tone_survives_44_to_48_at_the_predicted_delay`, `downsampling_rejects_alias_products`, `upsampling_makes_no_images`, `frame_count_is_exact_ratio_with_no_dropped_head` |
| VU ballistics read the right value | `vu_reads_a_full_scale_sine_at_its_rms_value`, `needles_fall_when_the_signal_stops` |
| the volume knob is a wire at unity and an exact multiply below it | `unity_volume_leaves_every_sample_alone`, `the_knob_scales_every_sample_by_exactly_its_db` |
| **real FLAC decodes bit-exactly** | `decoded_pcm_matches_the_steaminfo_md5` - recomputes each file's STREAMINFO MD5 from the decoded samples |

Measured, on this machine, against a 192 kHz / 24-bit rip of *The Dark Side Of The Moon*:

```
01.Speak to Me.flac        — 13 672 444 frames — MD5 MATCH
02.Breathe in the Air.flac — 31 570 427 frames — MD5 MATCH
03.On the Run.flac        — 41 280 000 frames — MD5 MATCH
gapless OK: 86 522 871 frames across 3 tracks, bit-identical
```

Real time is a separate claim from bit transparency, and it was wrong here for a while: the feed
loop compared its frame count against a ring capacity measured in samples, so past a full ring the
rest of each block was discarded. Position counters kept advancing by exactly the frames that made
it, so every meter in the deck read healthy while the music had holes in it. Two things now make
that visible instead of plausible:

| claim | check |
|---|---|
| a device pulling in hardware-sized bites costs no frames | `backpressure.rs`: two tracks, five rate combinations, sample-for-sample against a single-pass reference |
| a slow device that keeps the ring full still gets every frame | `a_slow_device_never_has_a_block_thrown_away`: 64-frame pulls, so the ring really fills - the fast-draining test could never reach that state |
| the DAC's clock and the feed rate agree | the deck says so - a device that reports one rate and runs another is replanned at the clock it actually uses |
| nothing was silently padded with silence | `underrun_frames` in the deck state; the path strip names the seconds lost, if any |

Fixing the samples-versus-frames bug exposed its twin. Keeping the refused tail in a queue was
right, but the loop then went on to read the next block while that tail still waited for room, and
discarded the block it had just decoded. The producer is far faster than the DAC, so the ring is
full almost all the time: nearly every block after the first partial push was thrown away. A
20-second track was decoded end to end in about three seconds, and the deck played a handful of
fragments from the start before declaring end-of-file - which sounds exactly like a deck running at
the wrong speed through a broken radio. The hand-over is now one-way: a block is either accepted by
the ring or parked, and no new block is read until the parked one is in. Nothing is ever dropped
because the DAC was momentarily busy.

Run the real-library checks yourself:

```bash
AUDIOFLOW_TEST_DIR="/path/to/an/album" \
  cargo test -p audioflow-engine --test flac_library --release -- --ignored --nocapture --test-threads=1
```

## Design notes worth knowing

**The guard's latency is accounted, not hidden.** Look-ahead (3 ms) plus the release-settle span is
delay in samples, and delay that isn't tracked is a transport position that lies. The ring carries
frame counts, and the position the UI reads is derived from what the callback actually consumed.

**The limiter's gain slew needs margin.** Applying gain changes creates new intersample overshoot,
so while engaged the guard aims a little *below* the ceiling (`SLEW_MARGIN_DB = 0.4`) instead of at
it. Without that margin the "never exceeds" test fails on its own transients.

**The BIT-PERFECT lamp is derived from facts, not from settings, and it has three states.**
`BIT PERFECT` requires both: no stage altered a sample (no resampler, TRIM moved, volume off unity,
guard engaged, channel fold, or a container width that can't survive the f32 round trip) **and** the
device is held directly (CoreAudio hog mode on macOS, WASAPI exclusive mode on Windows, a `hw:` PCM
on Linux). If the DSP is exact but the OS mixer is in the path - shared mode when exclusive was
refused or not asked for, a non-`hw:` ALSA device, shared AAudio on Android - the lamp reads `SHARED`:
same-rate shared output is necessary but not sufficient, since the system volume and other clients
can still mix. If exclusive access was requested and refused,
the deck keeps playing shared, says why in the path strip, and reports
`DeckState.exclusive_error`. Volume has its own fact, so the strip blames the knob and not the trim.

On Android, 0.3.0 M1 adds an AAudio exclusive backend with `OutputReality` readback (Galaxy A21s
can grant EXCLUSIVE MMAP at 48 kHz PCM16); the deck's three-state Android lamp (`BIT PERFECT` /
`MIXED` / `UNKNOWN`) lands with M2 in `docs/BITPERFECT_PLAN.md`, so until then the lamp still
reports shared output.

**Meters are published through atomics.** The audio callback writes; the UI polls. Nothing in the
metering path allocates, locks, or can block a 256-sample deadline.

**The meters are the last thing to give up space.** The rack is locked to the window height, so the
old 1080 px breakpoint - which moved the shelf under the deck - did not narrow the layout, it made
the deck shorter. The meter row was the one child with no `min-height`, so it collapsed to zero and
the dials vanished while the tape bay overflowed into the signal-path strip. Height is now spent in
a stated order: tape bay, padding, keys, page scroll; the dials keep their size.

## Known engineering limits

- Removing a folder from the shelf re-reads the rest (a few hundred milliseconds), which keeps the
  engine's reel list and the UI's indexes identical - `load_reel` addresses by index.
- Only the default output device can be opened on Linux under PipeWire when a session is already
  holding it; pick the device in the console.
- The bundle step needs `cargo install tauri-cli`; without it `scripts/build.sh` still produces a
  runnable binary.
- Cross-compiling is not set up: build on each OS (CI does exactly that, three platforms per push).
- The smallest window is 880x600 (`minWidth`/`minHeight` in `tauri.conf.json`). Between 900 and
  1150 px wide the shelf narrows to 340 px; below 900 it moves under the deck. The meter row never
  shrinks, so a window shorter than the deck scrolls rather than hiding the dials.

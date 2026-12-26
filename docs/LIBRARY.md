# AudioFlow Library

The library is an **catalogue, not a player**. It indexes large music collections into a private
SQLite database and lets you pick albums onto the shelf by clicking cover art. It never starts
playback on its own, never reorders the shelf while a tape is rolling, and never touches the
signal path - the deck stays exactly as manual as it was before the library existed.

Desktop only (Linux, Windows, macOS). The library switch is **off by default**; nothing is indexed
until you turn it on.

## Opening and closing

- Press **LIBRARY** on the deck (right column) to open the library window.
- Closing the library window with its ✕ **hides** it - the deck keeps playing, the scanner keeps
  running. Pressing LIBRARY again brings it back.
- The main window's ✕ quits the whole app, as before.

Both windows draw their own dark titlebar: drag it to move the window, double-click it to
maximize or restore, and the − / □ / ✕ buttons minimize, maximize-toggle and close/hide.

## Roots: what counts as an album

You add one or more **roots** (top-level music folders). Depth below a root is unlimited; artist
and album subfolders nest as deep as you like. The scanner's rules:

- **A folder containing a CUE sheet is one album.** The image plus the cue carve into tracks.
- **A folder containing audio files directly is one album** - no recursion into its artwork or
  scan subfolders.
- **A parent folder without audio of its own recurses** into CD / disc / box-set subfolders, and
  each subfolder becomes its own album.
- Nothing outside a root is ever touched, and nothing is renamed, moved or rewritten. Metadata is
  read, never written back.

## Grouping: artist and format

Albums are grouped per **artist** (album artist tag, falling back to sensible folder context) and
per **format**, so a 24-bit/96 FLAC pressing and its 16-bit/44.1 MP3 transfer never share a group:

- **Lossless / PCM** (FLAC, WAV, ALAC, AIFF): grouped by sample rate + bit depth.
- **Lossy** (MP3): grouped by sample rate + bitrate (kbps). An album whose tracks disagree -
  including a VBR rip with varying kbps - is labelled **Mixed**.
- **DSD**: grouped as DSD64 / DSD128 / DSD256 by the actual DSD rate.
- An album whose own tracks disagree on any of those properties is also **Mixed**.

## How indexing works

- **Metadata** comes from tag headers via `lofty` - no full audio decode. DSD files carry their
  tags in a custom ID3 block read from the **end** of the `.dsf` stream, so DSD albums are
  catalogued correctly too.
- **Incremental rescans.** Every folder is fingerprinted from directory and file mtimes. A rescan
  only re-reads albums whose fingerprint changed; the status line distinguishes *Checking
  folders…* from *Indexing N changed albums…*.
- **Live watching.** A recursive filesystem watcher picks up adds, removals and renames while the
  app runs.
- **Missing roots.** Unplug a drive or remove a root's folder and the root is marked
  **unavailable** - its albums stay in the catalogue instead of vanishing. Plug it back in and the
  root recovers on the next check.
- **Cover art** is read from tags or folder images, cached on disk, and loaded lazily (four-way
  queue + intersection observer) so a grid of thousands of covers stays smooth.

## Picking albums onto the shelf

- Click a cover in the library and the album goes to the **existing shelf** on the right of the
  deck. Albums already on the shelf are rejected as duplicates; the shelf caps at **15 albums**.
- Picked albums carry an **ON SHELF** badge in the library grid.
- A pickup emits `audioflow://shelf` with `origin: "library"`; the deck refreshes its shelf view
  **without** reloading the current reel - playback keeps rolling.
- The shelf is persisted by the Rust side (`set_shelf` / `pickup_album` under the prefs lock), so
  a stale save from the main window can never undo a pickup made in the library window.

## Storage and privacy

- The catalogue lives in `library.db` (SQLite, WAL mode, `user_version = 1`) inside the app's
  config directory - next to `audioflow.json`. Three tables: `roots`, `albums`, `tracks`.
- Disabling the library (the switch in the library window) **stops the scanner and hides the
  window but keeps the database and roots**; re-enabling restarts the scan without re-reading
  unchanged folders.
- Everything stays local. No network, no telemetry, no account.

## Known limits

- No track-level browsing or searching by track - the catalogue is album-granular by design.
- Format grouping is deliberately strict: two pressings that differ in any indexed property land
  in different groups, even when a human would call them "the same album".
- The library does not index playback history, ratings or play counts - those are not part of the
  catalogue schema.

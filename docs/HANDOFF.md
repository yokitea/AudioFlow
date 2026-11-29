# Handoff — AudioFlow

Catatan serah-terima buat siapa pun (termasuk aku sendiri enam bulan lagi) yang mau lanjut nambah
fitur. Isinya: di mana kodenya, aturan yang jangan dilanggar, cara verifikasi di deck beneran, dan
jebakan yang sudah makan waktu. Ditulis 29 Nov 2026, di commit `1935ade`, rilis `v0.1.0`.

## Status

- Aplikasi jalan: decode → [resample] → [trim] → [volume] → true-peak guard → ring → DAC, bit
  transparent di jalur default, gapless, macOS/Windows/Linux.
- Yang sudah ada: shelf album + queue lagu, play/pause/stop/next/prev, seek ke track, dobel klik
  nama lagu, drag & drop folder ke deck, hapus album, clear playlist, knob volume (gain di engine,
  bukan mixer OS), pilihan device, read-ahead 12 detik, dukungan CUE sheet dan DSD.
- Rilis: tag `v0.1.0`. DMG macOS dibangun lokal, `.deb`/`.rpm`/`.AppImage`/`.msi`/NSIS dari CI.

## Peta kode

```
crates/engine/          mesin audio, tanpa UI, bisa dites tanpa device (feature `output`)
  decoder.rs            symphonia: FLAC/WAV/ALAC/MP3, delay+padding, seek
  dsd.rs                DSF/DSDIFF → PCM (DoP tidak dipakai)
  resampler.rs          rubato, cuma dipasang kalau DAC gak bisa rate file
  limiter.rs            true-peak guard: FIR 12-tap 4 fase, look-ahead 3 ms, release 120 ms
  meter.rs              MeterCells: VU + true-peak meter, dibaca UI tiap frame
  model.rs              TrackInfo, DeckState, Meter, EngineConfig, PipelineFacts, Transport
  library.rs            scan folder → Reel (tag, cue, geometry, md5 streaminfo)
  pipeline.rs           feeder thread: decode → proses → ring; FeedStatus (counter, fakta)
  player.rs             pemilik stream cpal, transport, config, device switch
  device.rs             enumerasi cpal + pemilihan device/rate
crates/app/             shell Tauri 2
  main.rs               semua #[tauri::command] + Prefs (audioflow.json)
  engine_thread.rs      satu thread memiliki Player; Req/Resp lewat channel
ui/                     front end plain JS, TANPA build step
  index.html            layout deck
  style.css             walnut, dial, tombol
  vu.js                 fisika jarum VU
  deck.js               semua logika UI + polling snapshot 33 ms
scripts/                dev.sh, verify.sh, build.sh
.github/workflows/ci.yml  test 3 OS → build installer → draft release
```

## Aturan yang jangan dilanggar

1. **Satu thread memiliki `Player`.** `cpal::Stream` itu `!Send` di macOS. Jangan taruh `Player` di
   Tauri state. Semua lewat `EngineProxy::call(Req)` / `notify(Req)` di `engine_thread.rs`.
2. **Transport cuma digerakkan `Player`.** Feeder tidak boleh `set_transport`. Kalau feeder ikut
   menulis, STOP akan menyala lagi sebagai PLAY (pernah kejadian, lihat bagian jebakan).
3. **Feeder selalu balik ke atas loop.** Setiap iterasi harus sampai ke blok baca `Cmd` di awal
   `pipeline::run`. Kalau butuh menunggu, `sleep` lalu `continue` — jangan bikin loop dalam yang
   menunggu ruang ring, karena `Cmd::Quit`/`Seek` tidak akan pernah terbaca dan `load_reel` akan
   menggantung selamanya (itu bug freeze yang paling mahal sejauh ini).
4. **Klik lagu tidak boleh `load_reel` kalau reel-nya sudah di engine.** `playTrack` di `deck.js`
   hanya memanggil `seek_track`; `load_reel` membongkar stream dan membuka file lagi (di HDD NTFS
   itu setengah detik per klik).
5. **`Req::Load` memakai `reels` yang sudah discan.** Jangan tambah I/O direktori di jalur itu;
   scan berjalan di thread sendiri dan hasilnya dikirim lewat kanal yang sama.
6. **Bit perfect itu bacaan, bukan janji.** Setiap stage default transparan; `PipelineFacts`
   melaporkan stage mana yang benar-benar mengubah sampel, dan lampu BIT PERFECT membaca itu.
   Jangan tambah stage yang mengubah sampel tanpa melaporkannya.
7. **Volume itu gain di engine, sebelum guard.** Jangan pernah menyentuh mixer OS: guard harus
   melindungi level yang benar-benar keluar, dan meter membaca setelah knob.
8. **UI tidak di-build.** `crates/app/build.rs` men-stamp isi `ui/` ke build environment supaya
   mengubah HTML/CSS/JS memicu relink; tanpa itu `tauri::generate_context!` akan diam-diam
   mengirim salinan lama.

## Kontrak UI ↔ engine

`deck.js` memanggil `call('<nama>', args)` → command Tauri di `crates/app/src/main.rs`:

| command | guna |
| --- | --- |
| `snapshot` | DeckState + Meters, dipoll tiap 33 ms (`applySnapshot`) |
| `transport` | `"play"`/`"pause"`/`"stop"`/`"next"`/`"prev"` |
| `load_reel` | muat album `index` lalu langsung play |
| `seek_track` | lompat ke `{track, frame}` |
| `set_config` / `set_volume` | trim, guard, buffer, volume (dB, attenuasi saja) |
| `list_devices` / `set_device` | pilih DAC, dipersist di `audioflow.json` |
| `scan_shelf` / `album_folders` | baca folder album (thread terpisah) |
| `pick_album_folders` / `load_prefs` / `save_prefs` / `app_info` | dialog, preferensi, versi |

Preferensi disimpan di `app_config_dir()/audioflow.json` (tulis-lalu-rename, biar tidak truncated).

## Build, test, jalankan

```bash
./scripts/dev.sh                     # lib test engine lalu jalanin deck dari source
./scripts/verify.sh                  # klaim di README dicek
cargo test --workspace --features audioflow-engine/output
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings
npx --yes @tauri-apps/cli@2 build --bundles app,dmg   # installer host ini
```

Catatan lingkungan (mesin ini, Intel):

- Repo ada di `/Volumes/krupuk` (ExFAT/NTFS), jadi `CARGO_TARGET_DIR=$HOME/.cache/audioflow-target`.
  `scripts/dev.sh` sudah mengaturnya untuk path `/Volumes/*`.
- `rustc` yang dipakai PATH bisa jadi punya Homebrew (`/usr/local/bin/rustc`), yang **tidak** kenal
  `rustup target add`. Untuk cross-build ke `aarch64-apple-darwin` pakai
  `PATH="$HOME/.cargo/bin:$PATH"` supaya yang dipakai toolchain rustup.
- Test `flac_library` di-ignore kalau tidak ada `AUDIOFLOW_TEST_DIR` (folder FLAC asli).

## Verifikasi di deck beneran

Yang tidak boleh dilewat: fitur transport harus dicoba di aplikasi yang benar-benar bunyi.

```bash
# jalanin build debug, atur jendela, lihat UI
RUST_LOG=info $CARGO_TARGET_DIR/debug/audioflow-app 2>/tmp/af.log &
osascript -e 'tell application "System Events" to tell process "audioflow-app" to set position of window 1 to {0,25}'
screencapture -x -R0,25,1180,820 /tmp/shot.png
```

- **Klik**: pakai `osascript -e 'tell application "System Events" to click at {x,y}'` (AX click).
  `CGEventPost` sintetis **tidak** sampai ke WKWebView — kursor bergerak, tapi klik tidak terjadi.
  Itu sudah menghabiskan waktu lama, jangan diulang.
- **Kalau UI beku**: `sample audioflow-app 1 1 -file /tmp/s.txt`, cari `af-engine`, lihat stack-nya.
  Beku pada PLAY menyala = feeder macet + `load_reel` join, bukan masalah DAC.
- **Counter macet tapi audio jalan** = UI berhenti polling; cek jendela exception di devtools.

## Jebakan yang sudah pernah menggigit

- **Deadlock feeder→join.** Loop dalam yang menunggu ruang ring tidak pernah membaca `Cmd::Quit`;
  `Player::load_reel` lalu join selamanya di thread engine dan seluruh UI membeku. Sekarang:
  `sleep` + `continue`, plus `shutdown` join berbatas 1,5 detik. Dijaga test
  `read_ahead::a_full_ring_and_a_dead_device_do_not_trap_the_quit` (gagal di kode lama, hijau di
  kode sekarang — kalau test ini dilonggarkan, pastikan masih punya gigi).
- **STOP menyala jadi PLAY.** `stop()` sempat mengirim `Cmd::Seek{0,0}` dan handler seek menulis
  `Transport::Playing`. Sekarang transport hanya milik `Player`.
- **Dobel klik = dua `load_reel`.** Satu klik nama lagu dulu selalu membongkar stream. Sekarang
  `playTrack` melakukan dedupe 400 ms (per album + index) dan seek langsung kalau reel sudah ada.
- **CUE `MM:SS:FF` itu sektor CD (75/detik), bukan frame.** Versi pertama selalu memutar track 1.
- **Reserve read-ahead bisa lepas kendali** kalau menunggu ruang dilakukan setelah decode: decoder
  lari 20x lebih cepat dari device. Batasnya harus dicek dengan `queued >= ahead_frames`.
- **Label track bisa melompat 12 detik lebih awal** kalau batas track dihitung dari cursor decoder;
  sekarang dari posisi album.

## Yang masih terbuka

- **Jarum VU memegang nilai terakhir setelah STOP.** `reset_meters()` hanya membersihkan sel
  limiter; `Player::meters()` masih membaca sel VU. Calon perbaikan: kembalikan -144 dB kalau
  `transport == Stopped`.
- **Stall baca di `/Volumes/GUDANG`** (NTFS via Tuxera, HDD 2,7 TB, 92% penuh): 400–600 ms, pernah
  10,3 detik. Bukan bug kode; read-ahead 12 detik yang menutupinya. Di SSD internal nol.
- **Belum notarized.** DMG x64 tidak di-sign (`codesign` kosong), arm64 cuma linker-signed adhoc,
  jadi kalau didownload lewat browser perlu klik kanan → Open. Kalau mau rapi: Developer ID +
  notarization di CI.
- **DMG macOS dibangun lokal**, bukan di CI, karena butuh dua target. Kalau mau otomatis, tambah
  job macOS dengan `rustup target add` untuk keduanya.
- **Peringatan library**: `The Art of Tea.cue` menunjuk `01 Nightmoves.wav` yang tidak ada; parser
  memperingatkan dan jatuh ke file yang ada.
- Cakupan test UI: tidak ada. Semua verifikasi UI manual (lihat bagian di atas).

## Kalau mau nambah fitur

Titik sentuh yang biasanya cukup satu-dua file:

- **Shuffle / repeat / queue manual** → `player.rs` (next/prev, batas reel) + `deck.js` (tombol).
  Hati-hati: `starts` dan posisi album dihitung dari urutan reel, jadi queue harus terlihat oleh
  feeder, bukan hanya UI.
- **EQ / crossfeed** → stage baru di `pipeline.rs` sebelum guard, dan wajib melaporkan dirinya di
  `PipelineFacts` supaya lampu BIT PERFECT mati.
- **Dukungan format baru** → `decoder.rs` (symphonia codec) atau `dsd.rs`, plus test di
  `crates/engine/tests/`.
- **Tampilan album art** → `library.rs` (baca cover dari tag/folder) + `ui/index.html` + `deck.js`.
- **Tray / global hotkey / mini player** → `crates/app/src/main.rs` (Tauri plugin) dan command baru;
  jangan lupa `Req` di `engine_thread.rs` kalau perlu menyentuh player.

## Rilis

```bash
git tag -f v0.1.0 HEAD && git push -f origin v0.1.0      # CI: test 3 OS → installer → draft release
gh release upload v0.1.0 <kedua dmg> --clobber            # DMG macOS dari lokal
gh release edit v0.1.0 --notes-file notes.md --draft=false --latest
```

`gh` login: `yokitea`, remote `git@github.com:yokitea/AudioFlow.git`. Catatan rilis ditulis dalam
bahasa Indonesia, jujur soal penyebab dan batasannya.
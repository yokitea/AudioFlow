# Handoff — AudioFlow

Catatan serah-terima buat siapa pun (termasuk aku sendiri enam bulan lagi) yang mau lanjut nambah
fitur. Isinya: di mana kodenya, aturan yang jangan dilanggar, cara verifikasi di deck beneran, dan
jebakan yang sudah makan waktu. Ditulis 29 Nov 2026, diperbarui 30 Nov 2026 di checkout Windows
`D:\AudioFlow` (rilis `v0.1.0`; perubahan terakhir: perbaikan F64, build Windows, dan catatan Linux).

> **Update audit 29 Nov 2026:** seek tidak lagi membuang frame lama secara realtime. Feeder naikkan
> `flush_seq`, callback membuang seluruh isi ring dalam satu callback lalu meng-ack lewat
> `flushed_seq`; feeder baru menulis setelah ack. Jeda seek turun dari ~370 ms (satu ring) jadi satu
> perioda callback (~12 ms), dan tidak lagi tersembunyi dari counter. `seq_consumed` sekarang
> benar-benar cursor ring (maju sejumlah frame yang benar-benar di-pop). `read_slow` menghitung stall
> >80 ms walaupun log tetap hanya untuk >250 ms; `cb_late` dan `read_slow` juga tampil di deck.
> Ditambah histogram 8 bucket (<=2/2-5/5-10/10-20/20-50/50-100/100-250/>250 ms) untuk lateness
> callback **dan** durasi IO — lock-free, dua atomic add di audio path. Ringkasan histogram ke log
> maksimal sekali per detik kalau bucket di atas jitter normal bergerak, dan tampil sebagai
> `jitter`/`reads` di path strip. Jarum VU sudah balik ke -144 dB saat STOP.
>
> **Update 30 Nov 2026 (build Windows + F64):** checkout sekarang di `D:\AudioFlow` (NTFS, bukan
> `/Volumes/krupuk`). Build dan jalanin dari PowerShell pakai `cargo` langsung; script `.sh` butuh
> Git Bash. Endpoint WASAPI di runner Windows CI mengiklan format `F64`, yang dulu bikin `load_reel`
> gagal dengan `sample format F64 is not supported by the deck`. Sekarang `device.rs` membuang
> format yang tidak bisa di-arm dan `player.rs` meng-arm F64 (plus I64) lewat konversi dari f32;
> f32→f64 itu eksak, jadi lampu BIT PERFECT tetap jujur. Dijaga test
> `f64_is_a_real_endpoint_but_loses_to_f32` dan `f64_endpoint_keeps_the_bit_perfect_reading`.
>
> **Update 30 Nov 2026 (verifikasi Linux):** build dan playback sudah dibuktikan di Ubuntu 26.04
> native (bukan WSL). Engine: 26 test tanpa output + 34 unit & seluruh integration test release hijau;
> `cargo fmt` dan `cargo clippy -D warnings` hijau. App debug **dan** release build sukses, jendela
> 1180×820 ke-render (deck, VU, transport), dan `play` example jalan 8 detik lewat endpoint default
> `PipeWire Media Server` dengan `UNDERRUN_FRAMES=0`. Device ALSA hardware sibuk dipegang PipeWire,
> jadi verifikasi lewat endpoint virtual itu — bukan lewat `hw:0,0`. Repo ada di exFAT, jadi
> `CARGO_TARGET_DIR` wajib di ext4 (`$HOME/.cache/audioflow-target`); tidak ada sudo, jadi paket
> `-dev` GTK/WebKit di-download dan diekstrak ke sysroot lokal `/tmp/opencode/sysroot` dengan
> `PKG_CONFIG_PATH` di-set ke sana. Installer `.deb`/`.rpm`/`.AppImage` belum dibangun di mesin ini.

## Konsep AF

AudioFlow bukan jukebox, bukan playlist manager, dan bukan pengganti WinAmp/iTunes/Audirvana/Fidelia.
Alasan dibuatnya: di player-player itu **waktu habisnya di nyusun playlist**, bukan di dengerin musik.
Zaman digital bikin orang nyusun daftar per lagu; buat yang koleksinya kebanyakan **album** (plus
beberapa kompilasi, *the best*, various artist), itu jadi clutter. Metadata yang beda dari nama file
bikin makin capek memilih.

Yang dicari adalah **disiplin CD lagi**:

```
satu disc masuk → denger dari track 1 sampai habis → ganti disc
```

Koleksi CD di rak, dan di mobil ada changer 10 keping — tapi **yang masuk player tetap satu disc**.
Jadi prinsipnya:

> **Lo punya 10 CD atau 10 LP, tapi yang masuk player mah 1 disk.**

Terjemahan ke kode:

- **Shelf = rak/CD changer**, bukan queue. "Add albums…" = masukin disc; tombol × = keluarkan disc.
- **Satu reel, satu jalur linear.** Feeder jalan dari track 1 ke habis; `starts[]` dan posisi album
  dihitung dari urutan reel, bukan dari daftar lagu pilihan.
- **Gapless structur-al** — nggak berhenti antar track, persis kayak CD diputar terus.
- **Urutan dari folder (disc order)**, bukan dari tag yang kebetulan beda dengan nama file.
- **Nggak ada shuffle, repeat, queue manual, "play ini dulu karena mood aku"** — itu bukan fitur yang
  tertunda, itu memang bukan AF. Lihat batas versi di bawah: itu 0.3.0 kalau pernah dibuat, dan
  kalau dibuat pun bukan di sini.
- **Lampu BIT PERFECT baca fakta, bukan janji** — sama kayak CD: yang keluar harus yang ada di
  disc, dan kalau ada yang mengubah sampel, deck bilang jujur.

Kalau suatu hari ada yang minta "bikin playlist lagu", jawabannya: itu bukan AF. Itu player lain.

### JukeFlow = project terpisah (2 Des 2026)

Konsep jukebox untuk event (antrean, request, operator milih lagu, jalan berjam-jam) **bukan bagian
dari AF dan bukan 0.3.0**. Itu project sendiri bernama **JukeFlow**, yang boleh memakai
`audioflow-engine` sebagai pondasi bit-perfect yang sudah matang — tapi jangan pernah ditaruh di
repo/shell AF. AF tetap satu disc, satu jalur linear, satu keputusan yang diambil sekali.

Perubahan yang **boleh** masuk AF setelah ini cuma dua, dan keduanya nggak mengubah konsep:

1. **Cover art** — kosmetik. Baca dari tag/folder, tampilkan di deck; nggak boleh nyentuh jalur
   sampel atau `PipelineFacts`.
2. **Exclusive audio device** (mode seperti Audirvana: WASAPI exclusive / CoreAudio hog mode) —
   pilihan konektivitas ke DAC, bukan fitur player. Platform-specific (Linux umumnya nggak punya
   padanan yang sama), dan tetap tunduk pada aturan: kalau mode itu mengubah sampel, `PipelineFacts`
   harus bilang jujur.

**Dilarang** di AF: playlist, queue manual, shuffle, repeat, resume, sleep timer, atau antrean
multi-reel. Itu semua JukeFlow / 0.3.0, bukan AF.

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
7. **Volume itu gain di engine, bukan mixer OS.** Sejak 30 Nov 2026 gain knob diterapkan di audio
   callback (atomic `FeedStatus::volume_gain`) supaya drag langsung terdengar tanpa seek/flush;
   `trim_db` tetap diterapkan feeder sebelum guard. Karena knob hanya attenuasi, guard melihat level
   sebelum attenuasi dan ceiling-nya konservatif. Meter membaca setelah knob. Jangan kembalikan
   volume ke jalur dekode / pakai seek untuk perubahan level.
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

Di mesin ini (Windows, PowerShell, dari `D:\AudioFlow`):

```powershell
cargo test -p audioflow-engine --release       # 34 unit test + integration test, tanpa device
cargo fmt --all --check
cargo clippy -p audioflow-engine --all-targets -- -D warnings
cargo build -p audioflow-app                   # binary: target\debug\audioflow-app.exe
.\target\debug\audioflow-app.exe               # jalanin deck dari source

# installer Windows (butuh tauri-cli 2)
cargo install tauri-cli --version "^2" --locked
cargo tauri build --ci --bundles msi,nsis       # CI pakai perintah yang sama
```

`cargo test -p audioflow-engine --release` sudah hijau di sini; tiga test `flac_library` tetap
di-ignore kalau tidak ada `AUDIOFLOW_TEST_DIR` (folder FLAC asli). Cek endpoint/format yang
dilaporkan Windows dengan `cargo run -p audioflow-engine --example devices` — di situ kelihatan
kalau DAC/virtual device mengiklan `F64`.

Di mesin Linux native (Ubuntu 26.04, tanpa sudo, repo di exFAT) — pakai sysroot lokal dari atas:

```bash
export CARGO_TARGET_DIR="$HOME/.cache/audioflow-target"          # WAJIB, jangan di exFAT
export PKG_CONFIG_PATH=/tmp/opencode/sysroot/usr/lib/x86_64-linux-gnu/pkgconfig:\
/tmp/opencode/sysroot/usr/share/pkgconfig:/usr/share/pkgconfig
cargo test -p audioflow-engine --no-default-features --lib
cargo test -p audioflow-engine --release
cargo fmt --all -- --check && cargo clippy -p audioflow-engine --all-targets -- -D warnings
cargo build -p audioflow-app && cargo build --release -p audioflow-app
cargo run -p audioflow-engine --release --example play -- <file.wav> 8   # smoke test suara
```

Script bash masih ada dan tetap dipakai di macOS/Linux:

```bash
./scripts/dev.sh                     # lib test engine lalu jalanin deck dari source
./scripts/verify.sh                  # klaim di README dicek
cargo test --workspace --features audioflow-engine/output
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings
npx --yes @tauri-apps/cli@2 build --bundles app,dmg   # installer macOS
```

### Build DMG di Hackintosh Intel (sumber of truth untuk macOS)

Sejak 30 Nov 2026 job macOS **dihapus dari matrix CI** (`app` dan `bundle`). Runner hosted
`macos-latest` sering ngantr berpuluh menit atau di-cancel, dan karena `bundle` punya `needs: app`,
satu job macOS yang gagal bikin seluruh bundle + draft release ter-skip. Jadi kedua DMG dibangun
lokal di Hackintosh Intel dan di-upload manual ke release.

```bash
cd /Volumes/krupuk/AudioFlow
export PATH="$HOME/.cargo/bin:$PATH"                     # WAJIB: rustup, bukan rustc Homebrew
export CARGO_TARGET_DIR="$HOME/.cache/audioflow-target"  # repo di ExFAT, target jangan ikut
which rustc && rustc -vV | grep host                     # harus x86_64-apple-darwin
xcode-select -p                                          # sebaiknya Xcode penuh, bukan cuma CLT

git fetch --tags && git checkout v0.1.0-final

# 1) x64 native
cargo tauri build --ci --bundles dmg
#    -> $CARGO_TARGET_DIR/release/bundle/dmg/AudioFlow_0.1.0_x64.dmg

# 2) arm64 cross-compile dari Intel
rustup target add aarch64-apple-darwin
cargo tauri build --ci --bundles dmg --target aarch64-apple-darwin
#    -> $CARGO_TARGET_DIR/aarch64-apple-darwin/release/bundle/dmg/AudioFlow_0.1.0_aarch64.dmg

gh release upload v0.1.0-final \
  "$CARGO_TARGET_DIR/release/bundle/dmg/AudioFlow_0.1.0_x64.dmg" \
  "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/bundle/dmg/AudioFlow_0.1.0_aarch64.dmg" \
  --clobber
```

**Jebakan build DMG 1 Des 2026 (sudah dijalankan, dua DMG ter-upload):**
- Bundle lama di `~/.cache/audioflow-target/release/bundle/macos/AudioFlow.app` bisa ber-owner
  `root:wheel` (dari artifact/Installer sebelumnya), jadi bundler gagal
  `failed to remove old app bundle ... Permission denied` dan `chmod` biasa nggak menolong.
  Pakai `CARGO_TARGET_DIR` **baru** (mis. `~/.cache/audioflow-dmg-target`), jangan pakai sudo.
- `cargo tauri build --ci --bundles dmg` sukses meng-compile & meng-arm app, tapi **`bundle_dmg.sh`
  gagal** di mesin ini (x64 maupun arm64). Solusinya jalankan script itu manual dari direktori
  `bundle/dmg` dengan argumen `--volname AudioFlow --volicon icon.icns --format UDZO --filesystem
  HFS+ --skip-jenkins --app-drop-link 170 190 <output.dmg> <dir-yang-berisi-AudioFlow.app>`.
  `--skip-jenkins` penting: jalur AppleScript Finder butuh GUI session aktif.
- Sebelum menjalankan script, **hapus DMG output lama dan `rw.*.dmg`** — kalau tidak, langkah
  `hdiutil convert` berhenti dengan `File exists`.
- App di dalam staging di-tanda-tangani ad-hoc (`codesign --force --deep --sign - --timestamp=none`),
  DMG-nya juga di-ad-hoc-sign. Tetap **bukan notarized**.
- Hasil 1 Des 2026 dari tag `v0.1.0-final` (`5105ef3`): `AudioFlow_0.1.0_x64.dmg` (7,4 MB) dan
  `AudioFlow_0.1.0_aarch64.dmg` (7,1 MB), keduanya `hdiutil verify` VALID, di-upload dengan
  `--clobber`. Release `v0.1.0-final` sekarang 10 asset. DMG x64 di-mount dan dijalankan: jendela
  muncul, menu bar cuma `Apple, AudioFlow`, quit bersih. DMG arm64 **tidak** bisa diuji di Intel.

**Bisa kah arm64 dari Intel Hackintosh?** Bisa, tapi dengan batasan: Rust `rustup target add
aarch64-apple-darwin` + SDK macOS dari Xcode 12 ke atas cukup untuk meng-compile dan membundel;
tauri-bundler jalan di host x86_64 dan hanya menyalin binary arm64 ke `.app`/DMG. Yang **tidak** bisa:
menjalankan atau menguji DMG arm64 itu di Hackintosh — butuh mesin Apple Silicon beneran. Kalau
cross-build gagal (SDK terlalu tua / crate C tidak mau lintas-arsitektur), jangan dipaksa: pakai
runner `macos-latest` (arm64) atau mesin Apple Silicon, dan cuma upload DMG x64 dari Hackintosh.
`codesign` tetap adhoc / kosong seperti catatan notarization di bawah — jangan klaim notarized.

Catatan lingkungan:

- **Windows ini:** repo di `D:\AudioFlow` (NTFS). Git bisa menolak dengan `detected dubious
  ownership` karena filesystem tidak menyimpan ownership; pakai
  `git -c safe.directory=D:/AudioFlow <perintah>` (atau daftarkan sekali di config global). Target
  build default `D:\AudioFlow\target`, tidak perlu trik ExFAT seperti di bawah. Script `*.sh`
  butuh Git Bash; dari PowerShell pakai perintah `cargo` di atas.
- **Mesin macOS lama (Intel):** repo ada di `/Volumes/krupuk` (ExFAT/NTFS), jadi
  `CARGO_TARGET_DIR=$HOME/.cache/audioflow-target`. `scripts/dev.sh` sudah mengaturnya untuk path
  `/Volumes/*`. `rustc` di PATH bisa jadi punya Homebrew (`/usr/local/bin/rustc`), yang **tidak**
  kenal `rustup target add`; untuk cross-build ke `aarch64-apple-darwin` pakai
  `PATH="$HOME/.cargo/bin:$PATH"`.
- **Linux native (terverifikasi 30 Nov 2026):** Ubuntu 26.04 x86_64, `cargo`/`rustc` 1.99.1 sudah
  ada, user masuk grup `audio`, dan Ada monitor X11 + kartu HDA Intel. Dua jebakan lingkungan:
  (1) repo di exFAT (`/run/media/scanflow/krupuk`), jadi build script gagal dengan `Text file busy`
  kalau `target` ikut ke sana — pakai `CARGO_TARGET_DIR=$HOME/.cache/audioflow-target` (ext4);
  (2) `sudo` butuh password, jadi paket `-dev` GTK3/WebKit2GTK/libsoup/JSCore **tidak** bisa
  di-apt-install. Download `.deb`-nya tanpa root (`apt-get download`), `dpkg -x` ke
  `/tmp/opencode/sysroot`, patch baris `prefix=` di semua `.pc` ke prefix itu, lalu set
  `PKG_CONFIG_PATH` ke `<sysroot>/usr/lib/x86_64-linux-gnu/pkgconfig:<sysroot>/usr/share/pkgconfig`.
  Runtime lib-nya sudah terpasang, jadi symlink `.so` di sysroot tinggal di-bridge ke
  `/usr/lib/x86_64-linux-gnu`. Paket yang dipakai: CI list plus turunannya (atk, cairo, pango,
  gdk-pixbuf, gstreamer, fontconfig, freetype, xcb-*, glycin, datrie, atspi, dll). `rustfmt` dan
  `clippy` juga di-install ke `$HOME` lewat `rustup component add`. Endpoint ALSA hardware sibuk
  dipegang PipeWire; endpoint default `PipeWire Media Server` yang dipakai engine dan terbukti
  menghasilkan suara (posisi maju, VU naik, underrun 0).
- **WSL (masih belum diverifikasi):** WSL di mesin ini Ubuntu 26.04 tapi `cargo`/`rustc` belum ada
  dan `sudo` butuh password. Jalur ringan tanpa root: rustup di `$HOME`, lalu
  `cargo test -p audioflow-engine --no-default-features --lib`. WSL tidak punya DAC, jadi jangan
  klaim playback OK dari WSL — bukti Linux di atas berasal dari mesin native, bukan WSL.

## Verifikasi di deck beneran

Yang tidak boleh dilewat: fitur transport harus dicoba di aplikasi yang benar-benar bunyi.

Di Windows jalanin `.\target\debug\audioflow-app.exe` dengan `$env:RUST_LOG='info'`, atur jendela
dan klik manual — tidak ada `osascript`/`screencapture` di sini. Kalau UI beku, ambil dump lewat
Task Manager → Create dump file dan cari thread `af-engine` (download Symbols tidak diperlukan
untuk melihat apakah feeder macet).

**Terverifikasi 30 Nov 2026:** build debug Windows lokal dijalankan, album dimuat, dan playback
terdengar — jadi jalur F64 sudah terbukti di deck beneran, bukan cuma di test.

Di Linux native: jalankan release binary dengan `RUST_LOG=info` (set `CARGO_TARGET_DIR` seperti di
atas). Tanpa `xdotool`, pakai `xwininfo -root -tree` untuk memastikan jendela `AudioFlow` 1180×820
muncul, dan `xwd`/`xwdtopnm`/`pnmtopng` untuk screenshot. Untuk suara tanpa klik UI, pakai
`cargo run -p audioflow-engine --release --example play -- <file> 8`: itu membuka file, meng-arm
endpoint default, dan melaporkan `UNDERRUN_FRAMES`. Di mesin ini hardware ALSA sibuk dipegang
PipeWire, jadi yang dipakai endpoint `PipeWire Media Server`; `ALSA lib pcm_dmix... unable to open
slave` di log adalah suara dari percobaan endpoint hardware yang ditolak, bukan kegagalan playback.

**Terverifikasi 30 Nov 2026 (deck beneran, terpasang):** `.deb` dari draft/CI release di-install di
mesin ini dan aplikasinya dipakai normal: album 16 track dimuat, PLAY jalan sampai 1:07 dari 69:26,
VU bergerak, SIG menyala. Screenshot memperlihatkan `SOURCE 16 bit / 44100 Hz`, `RATE 48000 Hz · 2ch`,
`LATENCY 10 ms`, signal path `DECODE → SRC → TRIM → GUARD → DAC`, `reads 2-5 ms`, ring 250 ms.
Lampu BIT PERFECT mati karena SRC 44,1→48 k aktif — sesuai kontrak, bukan bug. Ini melengkapi bukti
Windows dan macOS: ketiga platform sudah pernah dipakai untuk playback nyata.

**Auto-adapt sample rate (30 Nov 2026):** dua hal yang harus beres supaya lampu BIT PERFECT nyala
untuk file 44,1 k tanpa mengorbankan file 48 k / 96 k:

1. PipeWire jangan dikunci di 48 k. Taruh file di
   `~/.config/pipewire/pipewire.conf.d/50-audioflow-rates.conf`:
   ```
   context.properties = {
       default.clock.rate          = 48000
       default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 ]
   }
   ```
   lalu `systemctl --user restart pipewire pipewire-pulse`. Tanpa ini ALSA `default` cuma
   mengiklankan rate graph saat ini, jadi file 44,1 k selalu kena SRC.
2. `Devices::current_rate()` jangan memperlakukan `default_output_config()` ALSA sebagai clock yang
   sedang berjalan — itu cuma permintaan/config default (di PipeWire = rate graph), bukan hasil
   baca stream yang baru dibuka. Sekarang fungsi itu balik `None` kalau host-nya `alsa`
   (case-insensitive: `HostId` cpal menampilkan `"alsa"`, bukan `"ALSA"`), jadi rencana yang sudah
   tepat tidak di-"koreksi" ke 48 k. Aman: ALSA baik membuka rate yang diminta maupun menolak di
   `build_stream`; tidak ada kasus pitch naik seperti di CoreAudio/WASAPI.

Terverifikasi dengan tiga tone buatan (ffmpeg, 44,1/48/96 k): `device == source`,
`resampled=false`, `UNDERRUN_FRAMES=0`, dan `play` melaporkan `BIT-PERFECT`. `cargo fmt`,
`cargo clippy -D warnings`, dan 69 test masih hijau. Asset Linux di release `v0.1.0-linux` sudah
di-refresh dari commit `17d4152` (`.deb`, `.rpm`, `.AppImage`, `.tar.gz`, `PKGBUILD`, `SRCINFO`),
jadi tidak ada lagi binary lama di sana.

**Knob volume: 12 detik baru terdengar, lalu putus-putus, lalu muter ulang (30 Nov 2026).** Tiga
iterasi, dua jalan buntu yang jangan diulang:

1. `set_volume` hanya mengirim `Cmd::Config`, sedangkan gain diterapkan feeder saat mendekode.
   Read-ahead 12 detik masih berisi audio dengan gain lama, jadi knob terasa mati sampai buffer habis.
2. Percobaan `Cmd::Relevel` (seek ke frame yang sedang didengar setelah config) memang mempercepat
   efek, tapi **salah arah**: tiap perubahan saat drag memicu flush + seek, jadi musik putus dan saat
   dilepas sempat memutar ulang dari awal. Jangan pakai seek untuk kontrol level.
3. Solusi final: volume tidak lagi diterapkan di feeder. `FeedStatus::volume_gain` adalah satu
   `AtomicU32` yang ditulis UI thread dan dibaca audio callback; `set_volume`/`set_config` hanya
   satu relaxed store plus `Cmd::Config` untuk facts. Callback mengalikannya ke frame tepat sebelum
   ditulis ke device dan sebelum `MeterBank`, jadi perubahan terdengar pada perioda berikutnya.
   Feeder tetap memakai `trim_db` saja. Karena knob hanya attenuasi, guard di feeder melihat level
   paling keras yang mungkin sampai ke DAC — ceiling-nya jadi konservatif, bukan bohong.

Diuji dengan lima perubahan berurutan 100 ms (−6 … −40 dB, simulasi drag): VU −24,1 → −59,4,
`transport == Playing`, posisi maju 53 248 → 93 184 frame (tidak ada restart), track tetap 0.
Tes `tests/volume.rs` sekarang menerapkan `status.volume_gain()` di helper drain ring supaya tetap
mengukur apa yang dikirim ke DAC.

Jebakan build AppImage lokal tanpa sudo: `linuxdeploy` plugin GTK membaca path dari `.pc`; kalau
prefix-nya masih di sysroot `/tmp/opencode/sysroot/usr`, plugin menghitung path relatif dari
`crates/app` dan gagal (`failed to run linuxdeploy`, `cp: cannot stat ...gtk-3.0`). Sebelum bundling,
patches sementara `prefix=` di semua `.pc` sysroot jadi `/usr`, dan set
`CPATH=$SYS/usr/include:$SYS/usr/lib/x86_64-linux-gnu/glib-2.0/include` serta
`LIBRARY_PATH=$SYS/usr/lib/x86_64-linux-gnu` supaya rebuild tetap menemukan header/library.
Setelah selesai, kembalikan prefix ke sysroot. Tanpa trik ini `cargo tauri build --bundles appimage`
selalu gagal di mesin ini (CI tidak kena karena paket `-dev` asli terpasang di `/usr`).

**Lampu BIT PERFECT vs LIMIT nyala bareng (30 Nov 2026):** dua sebab. (1) `build_for` menghitung
`bit_perfect` pakai `config.is_passive()` yang mensyaratkan guard **disabled**, sementara
`refresh_facts` (setelah seek/config) cuma mensyaratkan guard **tidak engaged** — jadi lampu
berubah sendiri untuk audio yang sama. Sekarang keduanya pakai definisi yang sama: tidak ada
resample / trim / volume / channel fold / gain reduction, dan guard yang armed tapi idle tidak
mengubah sampel. (2) `status.facts` di-refresh oleh feeder hanya saat config/seek/ganti track,
sedangkan limiter bisa engage di callback; `Player::live_facts()` sekarang menggabungkan flag
`limiter_engaged` yang live di `deck_state()`, `facts()`, dan `is_bit_perfect()`. Di `deck.js`,
lampu BIT PERFECT juga mensyaratkan `!guardLit` (`limiter_engaged || m.over`) dan path strip tidak
lagi bilang "bit-exact" saat guard menyala; mode demo ikut diselaraskan. Diuji dengan tone f32
amplitudo 2.0: `GR -4.41 dB` dan `play` bilang `processed`, bukan `BIT-PERFECT`.

Di macOS:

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
- **Read-ahead di Vec nggak nolong kalau IO nge-blok.** Hand-over Vec→ring dan `read_frames()` ada
  di thread yang sama. Read 611 ms menghentikan hand-over 611 ms, dan ring 250 ms kering sebelum
  decoder balik — jadi 12 detik audio di RAM sama sekali nggak bisa dijangkau DAC. Sekarang ring
  disesuai `AHEAD_MS`, jadi yang nunggu di RAM benar-benar ada di jalur DAC. Gejalanya: `lost 0.49 s`
  dengan `slow IO 3 (max 611 ms)`, bukan `device late`.
- **Seek menyisipkan diam satu ring penuh.** Barrier lama menguras ring mengikuti kecepatan DAC —
  ~370 ms pada buffer default 250 ms — tepat di setiap klik lagu/NEXT/PLAY-dari-STOP, dan counter
  underrun tidak pernah melihatnya (`return` terjadi sebelum akunting). Sekarang protokol flush
  generasi: callback membuang seluruh ring sekaligus, feeder menunggu ack sebelum menulis. Biaya
  seek = satu perioda callback. Dijaga test `a_seek_costs_one_callback_period_not_a_whole_ring`.
- **CUE `MM:SS:FF` itu sektor CD (75/detik), bukan frame.** Versi pertama selalu memutar track 1.
- **Reserve read-ahead bisa lepas kendali** kalau menunggu ruang dilakukan setelah decode: decoder
  lari 20x lebih cepat dari device. Batasnya harus dicek dengan `queued >= ahead_frames`.
- **Label track bisa melompat 12 detik lebih awal** kalau batas track dihitung dari cursor decoder;
  sekarang dari posisi album.
- **F64 di endpoint Windows.** Runner CI Windows mengiklan konfigurasi `F64`; planner dulu bisa
  memilihnya, sementara `build_stream` cuma punya arm F32/I16/I32 (I64 ada di ranking tapi juga
  tidak di-arm). Hasilnya `load_reel` gagal sebelum satu sampel pun keluar:
  `sample format F64 is not supported by the deck`. Sekarang satu daftar
  (`device::is_supported_output_format`) dipakai planner dan build_stream: format yang tak bisa
  di-arm dibuang, F64/I64 di-arm lewat `FromSample<f32>`, dan f32→f64 eksak jadi BIT PERFECT tidak
  berubah. `plan_pinned` juga tidak lagi mengambil range pertama secara buta. Dijaga test
  `f64_is_a_real_endpoint_but_loses_to_f32` dan `f64_endpoint_keeps_the_bit_perfect_reading`.

## Yang masih terbuka

- ~~**Jarum VU memegang nilai terakhir setelah STOP.**~~ **Fixed.** `Player::meters()` sekarang
  mengembalikan -144 dB untuk semua skala kalau `transport == Stopped`.
- **Stall baca di `/Volumes/GUDANG`** (NTFS via Tuxera, HDD 2,7 TB, 92% penuh): 400–600 ms, pernah
  10,3 detik. Read-ahead 12 detik menutupinya *setelah* penuh — jadi tidak menutup startup dan
  beberapa detik pertama setelah seek. Diagnosa lama juga buta: `read_slow` dulu hanya menghitung
  IO >250 ms dan `cb_late` hanya callback >50 ms terlambat, sementara keduanya tidak ditampilkan di
  deck. Sekarang stall >80 ms dihitung dan kedua counter kelihatan di path strip. Kalau keduanya
  nol tapi masih tersendat, lihat bucket `jitter`/`reads` di deck (atau baris `timing` di log):
  itu yang bakal nunjukin cluster 10–50 ms yang dulu nggak pernah tercatat. Bukan langsung
  menyalahkan disc.
- **Belum notarized.** DMG x64 tidak di-sign (`codesign` kosong), arm64 cuma linker-signed adhoc,
  jadi kalau didownload lewat browser perlu klik kanan → Open. Kalau mau rapi: Developer ID +
  notarization di CI.
  - Jalur lokal tanpa Developer ID: `dist/AudioFlow_0.1.0_installer.pkg` minta password lewat
    Installer, lalu `postinstall` (root) menghapus `com.apple.quarantine` dari `/Applications/AudioFlow.app`.
    `spctl --add` **sudah tidak didukung di macOS 15** (`no longer supported`), jadi jangan pakai itu.
    `dist/AudioFlow_0.1.0_x64.dmg` + `dist/README.txt` ada sebagai alternatif (nama di repo sekarang
    tanpa `_adhoc`).
- ~~**DMG macOS dibangun lokal**, bukan di CI, karena butuh dua target.~~ **Fixed 30 Nov 2026:**
  job macOS sekarang sengaja **dihapus** dari CI (runner hosted sering cancel → bundle/release
  ikut skip). Kedua DMG dibangun di Hackintosh Intel dari tag `v0.1.0-final` dengan resep di atas,
  lalu di-upload manual ke release. Ini sumber of truth untuk macOS, bukan fallback.
- **Installer Windows belum di-sign** (`.msi`/NSIS dari CI), jadi SmartScreen tetap muncul sampai
  ada code-signing certificate. Ini terpisah dari bug F64 yang sudah diperbaiki di atas.
- ~~**Verifikasi Linux belum dilakukan.**~~ **Fixed (native Ubuntu 26.04).** Engine & gate CI hijau,
  app debug/release jalan, jendela ke-render, playback 8 detik lewat endpoint PipeWire dengan
  underrun 0. Yang **belum**: bundel `.deb`/`.rpm`/`.AppImage` tidak dibangun di mesin ini (butuh
  tauri-cli + paket sistem yang tidak bisa di-install tanpa sudo), dan belum ada folder FLAC asli
  untuk menjalankan 3 test `flac_library` yang di-ignore. WSL masih belum diverifikasi.
- **Peringatan library**: `The Art of Tea.cue` menunjuk `01 Nightmoves.wav` yang tidak ada; parser
  memperingatkan dan jatuh ke file yang ada.
- **Codec yang belum ada**: WavPack (`.wv`), Monkey's Audio (`.ape`), Opus (`.opus`), CAF (`.caf`),
  FLAC-in-Ogg. `ACCEPTED` dulu mencantumkan `wv`/`opus`/`caf`, jadi file itu muncul sebagai reel
  lalu gagal di klik pertama. Sekarang dibuang dari `ACCEPTED`; folder yang isinya cuma format itu
  dapat penjelasan lewat error `audioflow://scan`, folder campuran dapat event `state: "skipped"`
  yang ditampilkan sebagai note di deck. Dijaga test `tests/scan_formats.rs`.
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

### Usulan audit 30 Nov 2026 (diurutkan value / risiko)

| Fitur | Sentuhan | Catatan |
| --- | --- | --- |
| **Resume playback** (simpan album+track+frame) | `Prefs` di `main.rs`, `current_position()` + `seek_track()` di `player.rs` | Paling murah & kerasa tiap hari. Jebakan: path album bisa hilang setelah rescan → fallback ke reel pertama. |
| **Tombol "Salin diagnostik"** | command baru di `main.rs`, tombol di panel kanan | Nyalin snapshot (`cb_hist`, `io_hist`, clock, facts) + ekor log. Berguna kalau ada laporan "putus-putus". |
| **Shortcut keyboard + media key** | `keydown` di `deck.js`, opsi Tauri global shortcut | Space play/pause, ←/→ next/prev, ↑/↓ volume. Aman, nggak nyentuh audio path. |
| **Sleep timer** | `player.rs` + UI | 15/30/60 menit → `stop()` (opsional quit). Kecil. |
| **Album art** | `library.rs`, `index.html`, `deck.js` | Baca cover dari tag/folder. Dampak visual gede, tapi menyentuh scanner & layout. |
| **Verifikasi bit-perfect sekali klik** | pakai ulang logika test `flac_library` (MD5 vs STREAMINFO) | Unik buat deck audiophile; hasilnya ditampilkan, bukan cuma janji lampu. |
| **Shuffle / repeat / queue manual** | `player.rs` + `deck.js` | **Paling hati-hati**: `starts[]` dan posisi dihitung dari urutan reel, queue harus kelihatan feeder. |

### Android / 0.2.0 (dimulai setelah 0.1.0 Final publish, 1 Des 2026)

**Aturan scope (2 Des 2026, jangan ditawar lagi):** 0.2.0 adalah **porting murni 0.1.0 ke Android** —
parity, bukan "Android edition plus fitur". Semua yang masuk harus punya padanan di desktop: SAF
document-tree + persistable grant = "Add albums…" + `audioflow.json`, `source::open` lewat
`content://` = `File::open`, drawer SHELF = panel kanan, foreground service + MediaSession = app
tetap bunyi saat jendela nggak focus. **Dilarang** menyelipkan EQ/crossfeed, shuffle/repeat/queue
manual, resume playback, sleep timer, album art, atau verifikasi bit-perfect sekali klik — itu
semua **0.3.0**. Versi di `Cargo.toml`/`tauri.conf.json` baru di-bump saat rilis 0.2.0, bukan sekarang:
0.1.0 sudah **close**, jangan sentuh CI/tag/release lagi.

Layak bro, tapi bukan sekadar build ulang. Yang sudah dicek:

- `cpal 0.18.2` punya backend Android: `src/platform/mod.rs` memilih `AAudioHost` untuk
  `target_os = "android"` (Cargo.toml memuat `ndk`, `ndk-context`, `jni`, `audio_thread_priority`).
  Jadi jalur output engine bisa tetap native low-latency, bukan lewat mixer Java.
- `symphonia`, `rubato`, `rtrb`, `lofty`, `parking_lot` adalah Rust murni → portabel.
- Tauri 2.12.7 mendukung `cargo tauri android init|dev|build`; UI `ui/` plain JS jalan di WebView.
- **Toolchain terpasang 1 Des 2026** (tanpa sudo): NDK `r30-beta3` diekstrak ke
  `$ANDROID_HOME/ndk/android-ndk-r30-beta3` (2,3 GB), Android command-line tools 23.0 di
  `$ANDROID_HOME/cmdline-tools/latest`, SDK platform 35 + 36, build-tools 35.0.0 + 36.0.0,
  platform-tools 37.0.3, dan target Rust `aarch64-linux-android` + `x86_64-linux-android`.
  Env `ANDROID_HOME`, `ANDROID_SDK_ROOT`, `ANDROID_NDK_HOME`, `NDK_HOME` ditulis ke
  `~/.config/environment.d/50-android-ndk.conf` dan `~/.profile`.
- Verifikasi awal **sudah hijau**: `cargo check -p audioflow-engine --no-default-features --target
  aarch64-linux-android` ✅ dan `cargo check -p audioflow-engine --target aarch64-linux-android` ✅
  (backend `ndk`/`jni`/AAudio ikut ter-compile). Ini baru check, belum build/run di emulator atau
  device. Gradle/Tauri butuh SDK + keystore; belum dicoba. NDK-nya beta — kalau Gradle komplain,
  ganti ke stable.

Yang harus diselesaikan, bukan bug kecil:

1. **Bit-perfect jujur.** AudioFlinger/AAudio umumnya meresample ke rate device (~48 kHz); tidak ada
   jalur exclusive seperti WASAPI/CoreAudio. Jangan klaim bit-exact di Android — lampu harus tetap
   dibaca dari `PipelineFacts`, dan kemungkinan besar mati. Ukur dulu sebelum berjanji.
2. **Storage / SAF.** *Playback: selesai 2 Des 2026* — `engine::source` + opener JNI membaca
   `content://` langsung (lihat "SAF playback selesai" di bawah). *Sisa:* grant persistable
   (`ACTION_OPEN_DOCUMENT`/`_TREE` + `takePersistableUriPermission`) supaya shelf awet setelah
   force-close, dan picking folder album, bukan sekadar daftar file.
3. **Foreground service + audio focus + MediaSession.** Tanpa ini playback mati saat layar mati /
   app background, dan tombol media headphone tidak jalan. Butuh kode Kotlin/plugin Tauri.
4. ~~**UI mobile.** Deck 1180×820 + drag knob perlu reflow; VU dan path strip bisa tetap, tapi
   panel kanan harus collapsible.~~ **Fixed 2 Des 2026.** Di bawah 700px shelf jadi drawer: tombol
   `SHELF` di brand row membuka `.rack.shelf-open`, `BACK` di sidehead menutupnya, dan memilih album
   otomatis menutup drawer. Reels + bayplate jadi satu kolom, center column (counter/guard/lamp)
   pindah ke atas, dua VU tetap bersebeluhan dengan aspect-ratio asli, keys transport wrap. Diuji di
   browser 430px: `scrollWidth == innerWidth`, drawer `display:none → flex`, posisi `fixed`, control
   Add albums tetap kelihatan. Belum diuji di emulator/device nyata.
5. **Toolchain & signing.** Android Studio SDK+NDK, `rustup target add aarch64-linux-android`,
   keystore untuk APK/AAB. Jangan campur dengan rilis 0.1.0.

Urutan kerja: scaffold Android → check compile engine → playback satu file dari SAF → foreground
service → UI mobile → metering jujur → tuning latency. Masuk **0.2.0**, jangan hotfix.

**Scaffold selesai 1 Des 2026:** `cargo tauri android init --ci --skip-targets-install` membuat
`crates/app/gen/android/`. Kode shell dipindah ke `crates/app/src/lib.rs` sebagai `pub fn run()`
dengan `#[cfg_attr(mobile, tauri::mobile_entry_point)]`; `main.rs` cuma wrapper. `Cargo.toml`
mendapat `[lib] crate-type = ["staticlib", "cdylib", "rlib"]` karena Tauri Android build dengan
`--lib`. Menu native di-gate `#[cfg(desktop)]`; `pick_album_folders` memakai `pick_folders` di desktop
dan `pick_files` + parent folder di mobile (SAF belum benar-benar teruji).

**SAF playback selesai 2 Des 2026.** Satu file `content://` sekarang bisa diputar tanpa
menyalin apa pun ke app:

- `engine::source` adalah satu-satunya pintu byte. Ia menyimpan `fn(&str) -> io::Result<Box<dyn
  ReadSeek>>` di `OnceLock`; default-nya `File::open`, jadi desktop dan test tidak butuh setup.
  Decoder, DSD reader, tag reader (`lofty::Probe` lewat `BufReader`), dan scanner semuanya
  memanggil `source::open` — bukan `File::open` — sehingga satu URI cukup didaftarkan sekali di
  `run()`.
- `crates/app/src/saf.rs` (cfg android) menyelesaikan URI lewat JNI:
  `ContentResolver.openFileDescriptor(uri, "r")` → `detachFd()` → `File::from_raw_fd`. Java tidak
  lagi memiliki fd itu, jadi tidak ada double close, dan sisanya `Read + Seek` biasa.
- **Exception JNI wajib dibersihkan.** `SecurityException` dari grant yang hilang dikembalikan jni
  sebagai error tetapi tetap *pending* di thread; saat thread detach, JVM mematikan seluruh proses.
  `saf::open` memanggil `env.exception_clear()` lalu melaporkannya sebagai error biasa.
- Picker Tauri mengembalikan file URI, bukan folder. Satu pilihan = satu album: shelf menyimpan satu
  entri opaque per pilihan (JSON array URI), `library::album_from_uris` menyusun reel-nya, dan
  `saf_shelf` menyalin entri shelf itu ke `Reel.dir` supaya identitas reel sama dengan identitas
  shelf (kalau tidak, tombol × tidak menemukan apa pun untuk dihapus).
- Fallback nama untuk URI: `file_stem`/`file_name` dari `Path` menghasilkan
  `primary%3AMusic%2F…` dan `document`. `album_from_uris` mengganti *hanya* fallback itu dengan
  segmen URI yang sudah di-percent-decode; tag asli selalu menang.

Verifikasi di emulator `af36` (API 36, x86_64): pilih 2 file → `1 album · 2 tracks` / CONTINUOUS,
track 1 berbunyi (posisi maju, VU −6 dB, TP −21.1), transisi ke track 2 mulus, lalu `END OF REEL`.
`SRC 44.1 → 48 kHz` aktif seperti yang diprediksi, jadi lampu BIT PERFECT memang mati di Android —
itu AAudio/AudioFlinger, bukan bug engine.

Catatan yang jujur untuk rilis: emulator melaporkan `late callback` (worst ~78 ms) dan `lost 0.06 s`
lewat SRC. Belum jelas itu HAL emulator (swiftshader, tanpa hardware audio) atau latensi
`content://` yang lewat FUSE. Ukur di device nyata sebelum menyimpulkan apa pun soal latency.

**Utang: shelf tidak selamat dari force-close.** `tauri-plugin-dialog` membuka picker dengan
`Intent.ACTION_GET_CONTENT`, yang grant bacanya hanya seumur task; setelah proses mati URI-nya
ditolak. Karena itu `load_prefs` mengosongkan shelf di Android (sebelum opener membersihkan
exception, ini bahkan mematikan proses). Arah perbaikannya sudah diputuskan dan **bukan** menyalin
file atau retry diam-diam: bikin helper JNI kecil sendiri (Kotlin/Java atau langsung JNI) yang
membuka `Intent.ACTION_OPEN_DOCUMENT` (dan `ACTION_OPEN_DOCUMENT_TREE` untuk "Add album folder"),
lalu memanggil `ContentResolver.takePersistableUriPermission(uri,
FLAG_GRANT_READ_URI_PERMISSION)`. Grant persistable itu yang membuat shelf awet setelah force-close
dan reboot, sekaligus jalan untuk picking folder — sesuatu yang plugin dialog sekarang tidak bisa.

Jebakan yang sudah teratasi saat build:

- `bundle.android.minSdkVersion = 26` di `tauri.conf.json` **dan** `minSdk = 26` di
  `gen/android/app/build.gradle.kts`. Default 24 bikin linker cari `libaaudio.so` yang baru ada
  sejak API 26 (`ld.lld: unable to find library -laaudio`).
- Cargo target harus di ext4 (`CARGO_TARGET_DIR=$HOME/.cache/audioflow-target`); kalau tidak,
  build script mati `Text file busy` di repo exFAT.
- Tauri/cargo-mobile men-symlink `.so` ke `jniLibs` — exFAT tidak bisa symlink. Pakai wrapper `ln`
  lokal yang fallback ke `cp` (`/tmp/opencode/bin/ln`, PATH-nya didahulukan saat build).
- Gradle butuh **JDK**, bukan JRE. Mesin ini cuma punya OpenJDK 25 JRE (tanpa `javac`); Temurin
  JDK 21 di-install ke `~/.local/jdk/jdk-21.0.13.1+2` dan `JAVA_HOME`-nya ditulis ke
  `~/.config/environment.d/50-android-ndk.conf`.

Hasil: `cargo tauri android build --debug -t aarch64` sukses menghasilkan
`gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk` (195 MB) dan
`app-universal-debug.aab` (53 MB). Ini build/debug dan belum dijalankan di device/emulator.
Desktop tetap hijau: fmt, 69 test engine, test app, dan release build.

Perubahan Android ini **tidak** masuk `v0.1.0-final` yang sudah published; itu rilis 0.1.0.

## Rilis

**Roadmap versi (2 Des 2026):** `0.1.0` = player lossless desktop, **closed** — jangan diubah lagi.
`0.2.0` = porting Android murni, tanpa fitur baru. `0.3.0` = kumpulan fitur tambahan (lihat tabel
usulan audit). Jangan campur ketiganya dalam satu commit/rilis.

**0.1.0 Final = satu-satunya tag & release: `v0.1.0-final`**, di-publish 1 Des 2026 dari commit
`5105ef3` setelah CI hijau tanpa job macOS. Isinya 10 asset yang di-upload manual — `.deb`, `.rpm`,
`.AppImage`, `.tar.gz`, `PKGBUILD`, `SRCINFO`, `.msi`, `.exe`, dan dua DMG dari Hackintosh — plus
dua `Source code` yang ditambahkan GitHub otomatis (total 12 di halaman release).
Release/tag lama `v0.1.0` (29 Nov) dan `v0.1.0-linux` (30 Nov) **sudah dihapus 1 Des 2026**
(`gh release delete --yes --cleanup-tag`) supaya nggak ada dua rilis yang bingung. Jangan buat
lagi tag `v0.1.0` — pakai `v0.1.0-final` untuk rilis, dan tag baru untuk rilis berikutnya.

```bash
git tag -f v0.1.0 HEAD && git push -f origin v0.1.0      # CI: test 3 OS → installer → draft release
gh release upload v0.1.0 <kedua dmg> --clobber            # DMG macOS dari lokal
gh release edit v0.1.0 --notes-file notes.md --draft=false --latest
```

Installer Windows juga bisa dibangun lokal dengan `cargo tauri build --ci --bundles msi,nsis`
(tauri-bundler otomatis mengunduh WiX 3.14 + NSIS 3.13 ke cache, tidak perlu admin). Hasil lokal
30 Nov 2026: `target\release\bundle\msi\AudioFlow_0.1.0_x64_en-US.msi` dan
`target\release\bundle\nsis\AudioFlow_0.1.0_x64-setup.exe` — ini yang dipakai kalau copy release
GitHub mau di-update dari build lokal, bukan artifact CI.

**Pacman / AUR (30 Nov 2026):** matrix `bundle` CI sekarang minta `deb,rpm,appimage,pacman`.
Hasil bundle pacman **bukan** `.pkg.tar.zst`, melainkan `AudioFlow_0.1.0_x86_64.tar.gz` +
`PKGBUILD` + `.SRCINFO` di `bundle/pacman/` — `makepkg` di Arch yang bikin paket finalnya. Upload
artifact butuh `include-hidden-files: true` kalau tidak `.SRCINFO` hilang. Dua jebakan versi:
`tauri-build` yang ter-pin (2.7.6) memakai `tauri-utils ~2.10.4`, yang belum punya field
`bundle.linux.pacman`; jangan tambahkan field itu ke `tauri.conf.json` tanpa meng-upgrade dependency
(build app langsung gagal: `unknown field pacman, expected appimage, deb, rpm`). CLI yang di-install
CI (`cargo install tauri-cli --version "^2" --locked`, saat ini 2.13.0) sudah membawa
`tauri-bundler 2.11.0` yang mendukung `--bundles pacman`, jadi target cukup diaktifkan lewat CI.
Smoke test 30 Nov 2026 dengan `cargo tauri build --ci --bundles pacman` sukses menghasilkan
`AudioFlow_0.1.0_x86_64.tar.gz` (4,78 MiB), `PKGBUILD`, dan `.SRCINFO`. PKGBUILD-nya otomatis
memakai `license=('MIT')` (diambil dari Cargo.toml) dan `depends=('webkit2gtk-4.1' 'gtk3')`, jadi
tidak perlu khawatir soal license. Yang **masih** perlu di-edit manual untuk AUR: `source_x86_64`
masih mengacu ke arsip lokal (bukan URL release), `url` kosong, dan `pkgname` turunan default
`audio-flow-bin`. Semua itu bisa diisi rapi kalau `tauri`/`tauri-build` di-upgrade ke versi dengan
`tauri-utils >= 2.11` lalu field `bundle.linux.pacman` ditambahkan ke `tauri.conf.json`.

Catatan historis (release & tag-nya sudah dihapus 1 Des 2026): draft `v0.1.0-linux` dibuat 30 Nov
2026 dari commit `68fbeb0` tanpa menyentuh release published `v0.1.0` (7 asset lama). Isinya 9
asset: `.deb`, `.rpm`, `.AppImage`, `.tar.gz`, `PKGBUILD`, `SRCINFO`, plus DMG/MSI/NSIS. Jebakan
GitHub: asset yang namanya diawali titik ditulis ulang jadi `default.SRCINFO`, jadi `.SRCINFO`
di-release sebagai `SRCINFO` (tanpa titik). AUR tidak benar-benar butuh file itu karena
`makepkg --printsrcinfo` bisa bikin ulang dari `PKGBUILD`. `gh release view v0.1.0-linux --json
...` memakai URL `untagged-...` sampai draft diterbitkan. Semua detail ini cuma buar catatan,
bukan rilis yang masih ada.

`gh` login: `yokitea`. Remote `origin` sekarang HTTPS (`https://github.com/yokitea/AudioFlow.git`),
`gh auth setup-git` sudah dipasang, dan `D:/AudioFlow` terdaftar di `safe.directory` global, jadi
`git push origin main` jalan biasa. Catatan rilis ditulis dalam bahasa Indonesia, jujur soal
penyebab dan batasannya.
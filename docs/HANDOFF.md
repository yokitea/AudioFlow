# Handoff — AudioFlow

Catatan serah-terima buat siapa pun (termasuk aku sendiri enam bulan lagi) yang mau lanjut nambah
fitur. Isinya: di mana kodenya, aturan yang jangan dilanggar, cara verifikasi di deck beneran, dan
jebakan yang sudah makan waktu. Ditulis 29 Nov 2026 (rilis `v0.1.0`).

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

> **Update 6 Des 2026 (v0.1.1, branch `v0.1.1`)**: UI dirombak mengikuti mockup - console
> OUTPUT/TRIM/GUARD/RING/APPLY pindah ke dalam tape bay di samping reel, knob Volume kuningan di ujung
> baris transport, sleeve cover album di panel kanan, plate lebih rapat. Fitur dan perbaikan:
>
> - **Cover art**: `library::cover(dir)` membaca embedded picture dari file audio pertama, lalu
>   fallback ke gambar apa pun di folder (nama berisi `cover`/`front`/`folder`/`album` diprioritaskan,
>   lalu file terbesar). Command `cover_art(dir)` mengembalikan data URL; UI menampilkannya di sleeve
>   dan menyembunyikan placeholder saat ada. On-demand, tidak ikut payload shelf.
> - **MPRIS** (`crates/app/src/mpris.rs`, **Linux saja**): media keys, widget panel, dan lock screen.
>   Metadata, PlaybackStatus, Play/Pause/PlayPause/Stop/Next/Previous/Seek/SetPosition, plus
>   PropertiesChanged. `Req::NowPlaying` di `engine_thread.rs` mengisi datanya.
> - **Auto-reverse** (tombol `REV`): saat reel habis, album berikutnya di shelf dimuat dan diputar.
>   Ia hanya bereaksi pada transisi transport ke `Eof`, jadi menyalakan saklar setelah reel selesai
>   tidak memulai apa pun.
> - **Mode EXCL** (Linux): memilih PCM `hw:` langsung, melewati mixer ALSA. Tombol hanya menyala kalau
>   device aktif memang `hw:`; device lain yang dipilih manual mematikannya.
> - **Period device dipatok 1024 frame** (`DEVICE_PERIOD_FRAMES` di `device.rs`,
>   `BufferSize::Fixed`): ALSA di mesin ini memberi buffer default 32768 frame ≈ 743 ms @44,1 kHz.
>   Meter membaca saat audio masuk ALSA, jadi jarum bisa mendahului suara ~0,7 s, dan seek masih
>   memutar audio lama dari buffer device. cpal memasang period = 1024 dan buffer = 2 period.
> - Poll snapshot UI 16 ms (dari 33) dan filter jarum display 10 ms (dari 40); ballistics engine tetap
>   VU asli (rise 20 ms, fall 300 ms).
> - **Waveform scrub dicoba lalu dibuang** atas permintaan. Klik-to-seek dan tombol skip ±15 detik
>   juga dibuang: playback linier, navigasi = prev/restart, next, klik track di daftar, dan `REV`.
> - **Fix seek**: handler seek dulu menimpa tabel `starts[track]` dengan target seek, sehingga seek
>   kedua dihitung relatif dari seek pertama (SetPosition 60 s mendarat di 106 s) dan identitas
>   track nyangkut di track pertama. Sekarang yang dicatat adalah start asli track.
> - **Fix satuan**: `DeckState.reel_rate` diganti `device_rate` (itu rate device, bukan rate file),
>   dan klik scrub / tombol FF memakai source frames dari `TrackInfo`, bukan device frames.
> - **Workaround crash WebKit + Mesa**: `WEBKIT_DISABLE_DMABUF_RENDERER=1` di-set di `run()` kalau
>   belum ada. Dengan renderer DMA-BUF, menutup window di mesin ini selalu berakhir
>   `free(): corrupted unsorted chunks` (terbukti juga tanpa playback sama sekali).
>
> ### v0.1.1 per platform: apa yang bisa dikerjakan di Windows / macOS
>
> Semua perubahan source ada di branch `v0.1.1`, tapi berikut ini **Linux-only** atau belum
> diverifikasi di tempat lain. Urutan yang disarankan: Windows dulu (ekosistem Rust-nya lebih siap),
> baru macOS.
>
> **Windows**
> - Build/test: `cargo test -p audioflow-engine --release`, `cargo build -p audioflow-app`, lalu
>   `cargo tauri build --ci --bundles msi,nsis`. Jebakan lama tetap: repo di `D:\AudioFlow`,
>   `safe.directory`, dan endpoint F64.
> - Cover art: ikut jalan, murni engine (tanpa D-Bus).
> - Media keys: **belum ada**. Padanan MPRIS di Windows adalah SMTC (System Media Transport
>   Controls) lewat crate `windows` (atau plugin Tauri yang membungkusnya). Jangan port `mpris.rs`;
>   file itu di-`cfg(target_os = "linux")` dan `zbus` sekarang dependency Linux-only.
> - Exclusive: **sudah ada** - WASAPI exclusive mode lewat backend sendiri
>   `crates/engine/src/wasapi.rs` (cpal tidak mendukung: `AUDCLNT_SHAREMODE_SHARED` di-hardcode
>   di `cpal/src/host/wasapi/device.rs`). Alurnya sama jujurnya dengan hog macOS: `probe`
>   (`IsFormatSupported` eksklusif) → `prepare` (`IAudioClient::Initialize` + EVENTCALLBACK,
>   render thread sendiri) → kalau endpoint menolak, jatuh ke shared + `exclusive_error`, load
>   tidak gagal. `PipelineFacts` dihitung **setelah** stream terbentuk dari format yang benar-
>   benar dinegosiasikan, dan readback clock (`Devices::current_rate`, mix format shared)
>   dilewati saat exclusive supaya deck tidak dibangun ulang dengan resampler.
> - `DEVICE_PERIOD_FRAMES` berlaku untuk semua platform (ia menulis `StreamConfig`), tapi baru
>   terbukti di ALSA. Jalur shared WASAPI tetap lewat `StreamConfig`; jalur exclusive memakai
>   duration/periodicity 100 ns milik `IAudioClient::Initialize` sendiri (`frames_to_hns`).
>
> **macOS**
> - Build/test dan resep DMG masih sama seperti bagian di bawah.
> - Cover art: ikut jalan.
> - Media keys: padanannya `MPRemoteCommandCenter` + `MPNowPlayingInfoCenter` (belum ada).
> - Exclusive: CoreAudio **hog mode** (sudah ada sejak 0.1.3).
> - Workaround `WEBKIT_DISABLE_DMABUF_RENDERER` hanya untuk Linux (DMA-BUF itu jalur GTK); jangan
>   dipasang di macOS.
>
> **Update 6 Des 2026 (macOS, v0.1.1)**: dua celah macOS dari daftar di atas sudah dikerjakan dan
> diverifikasi di Hackintosh Intel:
>
> - **Media keys / Now Playing**: `crates/app/src/now_playing.rs` (macOS saja) mendaftarkan handler
>   `MPRemoteCommandCenter` untuk play, pause, toggle, stop, next, previous, dan
>   changePlaybackPosition, lalu mempublikasikan title/artist/album/duration/elapsed/rate lewat
>   `MPNowPlayingInfoCenter`. Diverifikasi lewat widget Now Playing bawaan sistem (Control Center):
>   play/pause/next sampai ke engine, dan metadata yang dibaca balik lewat `MediaRemote` cocok dengan
>   deck. Media key `NSEvent` **sintetis** tidak dirutekan oleh macOS 15, jadi jalur HID-nya sendiri
>   belum diuji; sisi handler-nya sudah.
> - **EXCL = CoreAudio hog mode**: `crates/engine/src/coreaudio.rs` memegang
>   `kAudioDevicePropertyHogMode` di device terpilih (dicocokkan lewat UID, bukan nama) dan
>   melepasnya setelah stream di-drop. `EngineConfig.exclusive` menyimpan pilihan,
>   `DeckState.exclusive` melaporkan yang benar-benar dipegang, dan tombol EXCL di macOS mengubah
>   mode itu alih-alih mengganti ke device id `hw:` (jalur ALSA tidak berubah). On/off saat playing
>   dua-duanya jalan, dan tombol hanya menyala kalau hog benar-benar dipegang.
> - **Period device**: CoreAudio menghargai `BufferSize::Fixed(DEVICE_PERIOD_FRAMES)` - dibaca
>   balik 1024 frame di Built-in Output. Readback-nya di-log (`device period: N frames`) karena
>   device display-audio (RTD) ternyata menjepitnya ke 512; log sekarang jujur, bukan mengulang
>   angka yang diminta.
>
> Dua jebakan baru dicatat di bagian "Jebakan yang sudah pernah menggigit": `device_by_id` tidak
> boleh mengikuti default yang berpindah, dan token `addTargetWithHandler:` harus tetap hidup.
>
> Catatan verifikasi library: test `album_feeds_the_ring_with_exact_gapless_accounting`
> mengasumsikan album satu rate. Di album campuran 192k/44.1k ia gagal (output resampler 1128 frame
> lebih banyak dari jumlah frame sumber); pada album homogen (2 track 192k) ketiga test FLAC hijau.
> Itu batasan test lama, bukan regresi macOS.
>
> Artefak: `AudioFlow_0.1.1_x64.dmg` dan `AudioFlow_0.1.1_aarch64.dmg` dibangun lokal dari working
> tree ini (arm64 cross-compile dari Intel), keduanya `hdiutil verify` VALID, dan sudah di-upload ke
> rilis `v0.1.1` (`gh release upload v0.1.1 ... --clobber`); salinannya ada di `dist/`. DMG x64
> di-mount dan app-nya dijalankan dari image: jendela 1180×820 muncul. arm64 tidak bisa diuji di
> Intel. Catatan: body rilis `v0.1.1` masih menyebut media keys/exclusive "Linux-only" karena
> ditulis sebelum DMG macOS ini ada.
>
> **Update 7 Des 2026 (Android, Fase 0-1)**: environment Linux sudah dibersihkan (JDK 21,
> SDK tools di PATH, `CARGO_TARGET_DIR` di ext4, wrapper `ln`, NDK stable 30.0.16248370), Fase 0
> hijau (fmt, clippy -D warnings, engine test, `cargo check --target aarch64-linux-android`), dan
> **gerbang stereo Fase 1 LOLOS**. Probe ada di `spikes/stereo-probe/` (Activity Kotlin + JNI,
> **tanpa Tauri**). cpal AAudio memang butuh JavaVM + `ndk_context`, jadi binary `adb shell` tidak
> cukup — probe harus jadi APK minimal. Di device Redmi 23106RN0DA / Android 13 / arm64-v8a:
>
> | Mode | rms L | rms R | first callback sizes | Hasil |
> | --- | --- | --- | --- | --- |
> | L-only 440 Hz | 0.176779 | 0.000000 | 2048 × 4 | L saja, R diam |
> | R-only 440 Hz | 0.000000 | 0.176773 | 2048 × 4 | R saja, L diam |
> | L 440 / R 880 | 0.176773 | 0.176774 | 2048 × 4 | dua channel aktif |
>
> `2048` = 1024 frame × 2 channel; format F32, 48000 Hz, `BufferSize::Fixed(1024)`. Tidak ada
> channel swap atau mono collapse **di callback**. Ini bukan bukti akustik di speaker/headset —
> meter dibaca sebelum DAC, jadi uji dengar dan matriks device (headset/Bluetooth/USB DAC) masih
> harus dilakukan di Fase 6. Catatan build: `libaaudio.so` baru ada di NDK sysroot API >= 26,
> jadi linker wajib `aarch64-linux-android31-clang` (bukan `clang` biasa / API 21). Keputusan:
> **go** ke Fase 2.
>
> **Update 7 Des 2026 (Android, Fase 2)**: scaffold Tauri mobile ada di `crates/app/gen/android`.
> APK universal debug `app-universal-debug.apk` ter-build; manifest `0.1.1`/`10101`/`minSdk 31`,
> `libaudioflow_app.so` termuat di device, log `AudioFlow 0.1.1 — engine thread up`, dan UI deck
> tampil. `app_info.platform` = `android`. Jebakan baru: (1) `pick_folders` tidak ada di dialog
> plugin Android, jadi `pick_album_folders` di-gate desktop dan stub mobile jujur sampai SAF Fase 3;
> (2) wrapper `ln` harus menangani `ln -n -s -f` (fallback `cp` mengambil dua operand terakhir)
> supaya Tauri bisa menaruh `.so` di `jniLibs` atas exFAT; (3) scaffold memakai compileSdk 37,
> diturunkan ke 36 karena SDK mesin ini hanya punya `android-36`; (4) port lama `0.1.0`/`1000`
> dengan signature debug berbeda masih terpasang di device, jadi `adb install -r` ditolak - uninstall
> dulu. Ini mengubah cara uji upgrade di Fase 7.
>
> **Update 7 Des 2026 (Android, Fase 3 - SAF + playback)**: shelf SAF jalan dan playback dari
> `content://` sudah berbunyi benar di Redmi (Android 13, arm64). Yang terbukti: picker
> `ACTION_OPEN_DOCUMENT_TREE` + persistable grant, tree walker (DocumentsContract), opener
> `content://` dengan offset/length SAF, reel per folder, cover art (embedded FLAC art menang atas
> file sibling sesuai aturan desktop), dan pemutaran album 44.1k/16. Tiga bug nyata ditemukan dan
> diperbaiki:
>
> 1. **Label `document`**: track tanpa tag ALBUM memakai `path.parent().file_name()`; untuk URI
>    SAF parent-nya literal `document`. Fallback itu sekarang hanya untuk path filesystem, dan
>    nama folder tree dipakai sebagai label album.
> 2. **AAudio membohongi rate**: device mengklaim 192 kHz (bahkan `default_output_config` bilang
>    begitu) sementara clock hardware 48 kHz -> slow motion + underrun. `plan()` di Android sekarang
>    hanya mempertimbangkan range yang mencakup rate default device, dan `plan_pinned()` tidak
>    menimpa clock hasil pengukuran.
> 3. **Buffer + debug build**: period 1024 frame (~43 ms buffer) terlalu tipis; Android sekarang
>    `DEVICE_PERIOD_FRAMES = 4096` (~170 ms buffer), dan dependency + engine dioptimasi
>    (`opt-level = 2`) di profil dev. Redmi menghasilkan ~268 underrun/20 dtk sebelum, 0 setelah.
>
> Clock device kini diukur dari frame callback vs waktu dinding (`callback clock: N Hz measured`),
> bukan dari klaim backend. Belum diuji: 192k/24 setelah optimasi, headset/Bluetooth/USB DAC, dan
> reboot penuh (force-close + relaunch sudah lolos).
>
> **Update 7 Des 2026 (Android, Fase 4-5)**: foreground playback service jalan. `PlaybackService`
> (tipe `mediaPlayback`) memegang MediaSession + notifikasi MediaStyle (prev/play-pause/next),
> audio focus (loss -> pause; gain tidak auto-resume), dan partial wake lock saat playing. Kotlin
> meminta metadata tiap detik lewat `MediaBridge.requestNowPlaying()`; Rust menjawab dengan
> `onNowPlaying(json)` termasuk cover art dari cache per reel. Transport dari notifikasi masuk lewat
> `MediaBridge.onMediaAction()` -> engine thread yang sama; tidak ada JNI di audio callback.
> Terverifikasi di Redmi: notifikasi + cover tampil di lock screen, prev/next dari lock screen
> bekerja, playback tetap jalan saat layar mati (66 detik terukur: 33 sampel clock, 0 underrun),
> dan Bluetooth output ke komputer juga jalan. Fase 5: `enableEdgeToEdge()` dihapus dan CSS
> memakai `env(safe-area-inset-*)`, jadi header tidak lagi menabrak status bar; `EXCL`
> disembunyikan di Android. Sisa: durasi 10 menit formal, tombol headset fisik, tinggi 360x640
> (MIUI memblokir `wm size` dari adb), dan knob volume dengan jari.

> **Update 7 Des 2026 (Android, Fase 6 - fidelity matrix)**: library asli dari
> `/run/media/scanflow/GUDANG/MUSIC` dipilih per track (bukan seluruh album), dicopy ke HP lewat
> tree SAF yang sudah di-grant, lalu diputar otomatis lewat WebView devtools. Angka diambil dari
> `snapshot` engine (bukan telinga), volume 0 dB kecuali disebut lain:
>
> | Sumber | src Hz | device | resampled | BIT PERFECT | underrun |
> | --- | --- | --- | --- | --- | --- |
> | 44.1k/16 & 44.1k/24 (FLAC asli) | 44100 | 48000 | yes | no | 0 |
> | 48k/16 (FLAC asli) | 48000 | 48000 | **no** | **yes** (setelah volume 0 dB) | 0 |
> | 48k/24 (FLAC asli) | 48000 | 48000 | no | no (volume matrix bukan 0 dB) | 0 |
> | 88.2k/24, 96k/24, 176.4k/24, 192k/24 | 88200-192000 | 48000 | yes | no | 0 |
> | 352.8k/24 (Uriah Heep) | 352800 | 48000 | yes | no | 0 (111 frame hanya transien awal) |
> | MP3 320k (Anika) | 44100 | 48000 | yes | no | 0 |
> | CUE single-image (The Doors) + CUE sintetis | 44100 | 48000 | yes | no | 0 |
> | mixed-rate 44.1k -> 96k | 44100/96000 | 48000 | yes | no | 0, track kedua tetap penuh 8 detik |
> | DSD64 (DSF tone valid) | 2822400 | 48000 | yes | no | realtime; 1476 frame hanya di tail Eof |
> | DSD128 (2xHD asli) | 5644800 | 48000 | yes | no | realtime 30 dtk; 4917 frame startup lalu berhenti, ring 21k->135k |
>
> Catatan jujur:
> - Device selalu 48 kHz karena AAudio/AudioFlinger adalah mixer. Satu-satunya kombinasi yang
>   terbukti menyalakan BIT PERFECT adalah source 48k + volume 0 dB + limiter off.
> - Clock terukur dari callback vs waktu dinding: rata-rata ~48-49 kHz dengan jitter ±2 kHz;
>   cukup untuk mendeteksi kebohongan rate, bukan untuk kalibrasi ppm.
> - **DSD**: awalnya hanya ~0.05-0.08 detik audio per detik waktu. Akarnya bukan CIC/resampler,
>   melainkan `Vec::drain(..ch)` dari depan buffer `carry` di `DsdStream::read` - O(n^2) per block.
>   Setelah `carry` diganti `VecDeque` (pop front O(1)), DSD64 dan DSD128 main realtime di Redmi:
>   DSD128 30.45 detik audio dalam 30 detik, ring terisi stabil, underrun hanya 4917 frame saat
>   startup. Log AAudio tidak melaporkan underrun karena callback mengisi silence; counter
>   `underrun_frames` engine yang dipakai.
> - Bluetooth output HP -> komputer jalan (dites pemilik), tapi headset Bluetooth tidak tersedia
>   untuk uji media key fisik.
> - USB DAC belum diuji (tidak ada perangkatnya).
> - ANR di build release: poller metadata `PlaybackService` berjalan di main thread, lalu memanggil JNI
>   `requestNowPlaying` (menunggu engine sampai 1 dtk) dan cover art pertama (membaca file audio lewat
>   SAF). Dipindah ke `HandlerThread` sendiri. Release APK di rilis diganti setelah fix ini.
>
> **Update 7 Des 2026 (Android, Fase 7 - packaging)**: release APK sudah ditandatangani dan
> di-upload ke rilis `v0.1.1` sebagai `AudioFlow_0.1.1_arm64.apk` (13 MB, `apksigner verify`
> v2 scheme, cert `CN=AudioFlow`, `versionCode 10101`, minSdk 31, targetSdk 36). Release keystore
> baru dibuat di luar repo:
> `~/.android/audioflow-release.jks` + `~/.android/audioflow-release.properties`
> (SHA-256 `F6:B6:FB:33:C1:68:4E:79:9B:B2:78:89:0A:E2:D5:B7:55:A1:55:70:E3:93:75:4A:00:AC:3B:D1:AD:22:7E:D4`).
> Gradle membaca kredensial dari env `AUDIOFLOW_KEYSTORE`/`AUDIOFLOW_STORE_PASSWORD`/
> `AUDIOFLOW_KEY_ALIAS`/`AUDIOFLOW_KEY_PASSWORD`, jadi tidak ada rahasia di repo. **Backup keystore
> ini wajib**: tanpa file + password yang sama, APK baru tidak bisa menimpa instalasi lama. Prosedur
> backup ada di `docs/ANDROID_PORT.md`. Regression desktop hijau (fmt, clippy, seluruh engine test).
> Install bersih dan uji upgrade di device sudah lolos: APK release `10101` terpasang di Redmi,
> kandidat `10102` (key sama) di-install di atasnya tanpa uninstall, lalu dikembalikan ke `10101`
> dengan `adb install -r -d`.
> Setelah itu play bar dibuat konsisten per track (bukan album) di UI bersama; binary desktop
> Linux di-rebuild lokal, dan installer Windows di-rebuild lewat GitHub Actions lalu di-upload
> ulang ke rilis `v0.1.1`. DMG macOS menyusul saat mesin Mac dipakai.
> Jebakan release yang ditemukan: R8 membuang method Kotlin yang hanya dipanggil dari Rust lewat
> JNI (`SafBridge.pickTree/openFd/listTree/hasPermission`, `MediaBridge.onTransport/onNowPlaying`).
> Debug APK tidak terkena karena minify mati. `proguard-rules.pro` sekarang me-keep ketiga class
> (`SafBridge`, `MediaBridge`, `PlaybackService`) dan APK release sudah diverifikasi ulang dengan
> `apkanalyzer dex packages`. Asset rilis `AudioFlow_0.1.1_arm64.apk` sudah diganti dengan build
> yang benar.

> **Update 14 Des 2026 (Android, smoke test device — build 8 Des)**: APK release
> `AudioFlow_0.1.1_arm64.apk` (build 8 Des 2026 dari kode saat itu: ikon launcher baru, AAudio
> pinned ke device rate + buffer realtime, media keys) terpasang di device `thor` / 2203121C
> (Xiaomi 12S Ultra, Android 15, HyperOS OS3.0.6.0) dan berjalan nyata:
> - **Stereo hidup**: album Tracy Chapman 192k/24b dari SAF, `OUT 48000 Hz · 2ch`, VU L/R bergerak
>   dengan nilai beda (−2.8 / −3.8 VU) — bukti di device, bukan cuma probe callback Fase 1.
>   SHELF kebaca 11 track + artwork, `REEL CONTINUOUS`.
> - **Tidak ada toast `InvalidState`** saat PLAY; logcat bersih dari error AAudio — fix
>   double-`requestStart` terbukti di device.
> - MediaSession terbaca SystemUI: artwork, metadata, tombol play/pause/next/prev, state `PLAYING`.
> - Jebakan device: `adb install` diblokir `INSTALL_FAILED_USER_RESTRICTED` (toggle MIUI
>   "Instal via USB" mati; kuncinya di Security Center, tidak bisa di-set lewat `settings`), dan
>   `input keyevent` diblokir butuh "USB debugging (setelan keamanan)". Instalasi akhirnya lewat
>   File Manager di HP (jalur yang sama untuk uji berikutnya).
> - **Tombol lock screen/notifikasi lolos** (dibuktikan dari logcat): intent `ui:play`/`ui:next`/
>   `ui:stop` diterima `PlaybackService` dari widget lock screen. PLAY 4× berturut-turut saat
>   stream sudah jalan **tidak mengirim `requestStart` sama sekali** (no-op sesuai desain) dan
>   nol `InvalidState` di log; STOP → `requestPause` bersih (STARTED→PAUSED→STOPPED), PLAY lagi →
>   `requestStart` sekali `returned 0` → STARTED. Sebelum fix, tiap PLAY akan kirim `requestStart`
>   ke stream STARTED dan memunculkan toast.
> - **Route change ke Bluetooth lolos**: HP disambungkan ke komputer sebagai receiver A2DP
>   (`scanflow-X99`, `90:DE:80:10:4B:0A`); rute berpindah, stream AAudio tetap `state:started`,
>   playback lanjut (metadata + posisi jalan), nol error disconnect/`InvalidState`.
>   Dynamic Island (home) + widget lock screen menampilkan judul/artwork/progress.
> - Sinyal untuk Fase 6: `device late 3 (max 5475 ms)` di panel SIGNAL PATH (spike callback besar
>   saat app start/layar mati); histogra `timing over N callbacks` menunjukkan 4 callback >250 ms
>   dan 7 baca IO 20-50 ms — kecil tapi layak ditelusuri.
> - **Belum diuji di device ini**: USB DAC, headset kabel 3.5mm, uji dengar terkontrol kiri/kanan,
>   playback layar mati >1 jam. Uji dengar awal sudah dilakukan pemilik: speaker Wharfedale via
>   A2DP ke komputer, suara bagus (bukan tes kanal formal, tapi jalur akustik end-to-end hidup).
>
> **Update 14 Des 2026 (transport STOP/PLAY + shelf)**: dua perubahan perilaku atas permintaan
> pemilik, berlaku di semua platform (engine + UI bersama):
>
> - **STOP membekukan tape di posisinya; PLAY lanjut dari situ.** Sebelumnya STOP menyetel ulang
>   counter ke 0 dan PLAY selalu membuka track 1. Sekarang STOP kedua di deck yang sudah stopped =
>   **rewind** (counter ke 0, PLAY berikutnya mulai album dari atas). PLAY di akhir reel (Eof)
>   tetap memutar ulang dari track 1. Implementasi: flag `rewound` di `Player` (`player.rs`);
>   seek rewind-nya ikut PLAY berikutnya karena stream yang dipause tidak bisa meng-ack flush.
>   Kontraknya dikunci unit test `play_continues_a_stopped_tape_except_after_a_rewind`.
>   Ini **bukan** "resume" yang dilarang — tidak ada posisi yang disimpan antar-sesi.
> - **Shelf: memilih album tidak lagi menutup drawer di HP.** Pilih album → drawer tetap terbuka
>   (bisa pilih track dulu); drawer baru menutup saat track benar-benar diputar (`playTrack`).
> - Bonus gate: clippy 1.99 menegur kode lama `saf.rs`/`lib.rs` (`io::Error::other`,
>   `let_unit_value`, `needless_question_mark`, `redundant_closure`) — sudah diperbaiki;
>   clippy Android `-D warnings` hijau lagi.
> - APK release Android dibangun ulang dari kode ini (signed `CN=AudioFlow, OU=Mobile`), sha256
>   `a556aa8bf583261fa3d712a685f588abd85cdbe7718e844436f8580b94265568`, 13324476 byte (13 MiB).
>   `~/Downloads/AudioFlow-0.1.0-arm64-release.apk` (nama file warisan versi lama; isinya 0.1.1).
> - **Terpasang dan diverifikasi dua device, 14 Des 2026.** Hasilnya dikonfirmasi pemilik:
>   "sudah sesuai".
>   - **Xiaomi 12S Ultra** (`thor` / 2203121C, Android 15): `app.audioflow.deck` ternyata **tidak
>     terpasang** saat cek (bukan update, install baru). `adb install` diblokir lagi
>     `INSTALL_FAILED_USER_RESTRICTED` — sama seperti jebakan di atas — jadi APK dikirim lewat
>     `adb push` ke `/sdcard/Download/` lalu dipasang dari File Manager HP.
>   - **Redmi 13C** (`gale` / 23106RN0DA, Android 13 / SDK 33, HyperOS V140, arm64-v8a):
>     `adb install -r` **langsung `Success`** — toggle MIUI "Instal via USB" di HP ini sudah nyala,
>     jadi jebakan USER_RESTRICTED tidak universal ke semua device Xiaomi. Engine naik bersih
>     (`AudioFlow 0.1.1 — engine thread up`), nol error. `pm grant POST_NOTIFICATIONS` dari shell
>     ditolak (`GRANT_RUNTIME_PERMISSIONS` milik shell tidak ada), jadi izin notifikasi harus
>     di-Allow manual di dialog app.
> - **Belum diuji dengan build ini**: USB DAC, headset kabel, uji kanal kiri/kanan formal, playback
>   layar mati >1 jam, spike callback >250 ms (masih di Fase 6).

> **Update 17 Des 2026 (0.1.2):** beberapa perubahan di atas 0.1.1.
>
> - **Lateness callback di-reset saat stream di-start.** Counter `device late` bisa melaporkan
>   puluhan detik (pernah 81 s) padahal tidak ada suara yang putus: stream dijeda tanpa ada callback
>   yang sempat melihat transport `Paused`, jadi callback pertama setelah resume dihitung terhadap
>   jam lama. `FeedStatus::late_reset` dinaikkan oleh `Player::start_stream`, dan callback membuang
>   satu sampel itu sekaligus me-reset estimasi rate. Dijaga test
>   `a_stream_restart_is_not_a_late_callback`.
> - **Scrub bar bisa diklik/drag untuk seek** - keputusan 0.1.1 yang membuang klik-to-seek dibalik
>   untuk 0.1.2. Preview saat drag, satu `seek_track` saat pointer dilepas, tetap per-track.
> - **Tanpa tombol Apply.** Preset guard, field custom, TRIM, VU ALIGN, dan RING langsung dikirim ke
>   engine (debounce 150 ms supaya spinner/slider tidak membanjiri channel).
> - **Bubble waktu saat drag playhead**, karena waveform sengaja tidak dirender di playbar.
> - **0.1.3 (honesty fix)**: `DeckState.exclusive_error` + fallback otomatis saat hog ditolak
>   (load tidak gagal; `config.exclusive` dimatikan dan alasannya dikirim ke UI). Lampu BIT PERFECT
>   sekarang tiga status: **BIT PERFECT** (device direct), **SHARED** (DSP exact tapi OS mixer di
>   jalur), mati (ada processing). macOS mensyaratkan hog, Linux mensyaratkan `hw:`; Windows
>   mensyaratkan WASAPI exclusive (lihat Update 19 Des 2026), Android selalu SHARED karena belum
>   ada exclusive di engine. Versi 0.1.3, Android versionCode 10103.
> - **Android via CI**: job `android` di workflow `build` menghasilkan artifact
>   `audioflow-android-installers` (APK release signed kalau secrets keystore ada, debug kalau
>   belum). Langkah base64 keystore + nama secrets ada di `docs/ANDROID_PORT.md`.
>
> Versi sudah 0.1.3 di `Cargo.toml`/`tauri.conf.json` (Android `versionCode` 10103).
>
> **Rilis v0.1.3 (18 Des 2026):** tag dibuat setelah honesty fix (fallback hog + lampu tiga status)
> dan perbaikan read-ahead feeder (throttle sebelum decode). Verifikasi: `cargo fmt --check` bersih,
> `cargo clippy --workspace --all-targets -- -D warnings` tanpa lint (hanya warning manifest lama),
> `cargo test -p audioflow-engine --release` hijau, dan `cargo build -p audioflow-app` sukses.
>
> **Update 19 Des 2026 (WASAPI exclusive mode, Windows):** tombol EXCL di Windows sekarang
> benar-benar membuka endpoint, bukan cuma pindah device. cpal tidak bisa (shared mode
> di-hardcode di `cpal/src/host/wasapi/device.rs`), jadi backend sendiri:
> `crates/engine/src/wasapi.rs`.
>
> - **Alurnya sama jujurnya dengan hog macOS.** `probe` menawarkan format lewat
>   `IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE)` (F32 → I32 → I16, plain + extensible);
>   `prepare` mengikuti `Initialize` + EVENTCALLBACK dengan beberapa pasangan
>   duration/periodicity; render thread sendiri memanggil `callback::<T>()` yang sama dengan
>   jalur shared, jadi meter/facts/underrun membaca angka yang sama. Endpoint menolak →
>   fallback shared + `DeckState.exclusive_error`, `config.exclusive` dimatikan, load tidak
>   gagal (kalau shared ikut ditolak - Windows memblokir shared selama ada exclusive holder -
>   error gabungan seperti jalur hog macOS).
> - **Facts mengikuti stream, bukan rencana.** Blok perhitungan `PipelineFacts` dipindah ke
>   *setelah* stream terbentuk; kalau endpoint hanya menerima container sempit (di device
>   uji: I16 saat plan minta F32), `plan.sample_format` disesuaikan dulu sehingga
>   `carries_losslessly`/`bit_perfect` dihitung dari yang benar-benar keluar ke DAC.
> - **Readback clock dilewati saat exclusive.** `Devices::current_rate()` membaca mix format
>   shared (mis. 48 kHz); tanpa pengecualian itu, loop 2 percobaan `load_reel` akan
>   "mengoreksi" plan ke rate yang tidak dilihat DAC dan membangun ulang deck dengan
>   resampler - kebalikan dari tujuan EXCL.
> - **Verifikasi di device nyata (19 Des 2026):** `cargo test -p audioflow-engine` hijau
>   (45 unit + semua integrasi; 4 unit baru `wasapi::tests`), `cargo fmt --check` bersih,
>   `cargo clippy -p audioflow-engine --all-targets -- -D warnings` tanpa lint (3 lint
>   `audioflow-app` di `engine_thread.rs` sudah ada sebelum perubahan ini - terbukti dengan
>   stash). Test integrasi `tests/exclusive.rs` (`#[ignore]`, jalankan dengan
>   `-- --ignored --nocapture`) memegang WASAPI exclusive sungguhan di **Speakers (5- USB Audio
>   Device)** sebagai **I16 44100 Hz** dan tape berjalan; dua instance berjalan bersamaan
>   membuktikan jalur penolakan (loser dapat `AUDCLNT_E_BUFFER_SIZE_ERROR`/`DEVICE_IN_USE`,
>   lalu jatuh ke shared - yang di Windows ikut ditolak selama holder ada, jadi error gabungan);
>   kode HRESULT di pesan `exclusive_error` sudah diterjemahkan ke nama yang bisa dibaca.
> - **Dua perbaikan hasil uji di device nyata (19 Des 2026).** (1) *Pre-roll:* stream
>   event-driven tidak boleh di-`Start()` dengan buffer kosong - satu buffer senyapa (nol
>   byte sungguhan, bukan flag) ditulis sebelum start, non-fatal kalau driver menolak.
>   (2) *Padding driver berbohong:* di **Speakers (Realtek High Definition Audio)**
>   `GetCurrentPadding()` melaporkan buffer penuh terus-menerus sehingga
>   `max - padding = 0` selamanya dan audio tidak keluar sama sekali (event-nya sendiri
>   hidup normal - terlihat dari periode wake yang benar). Karena itu padding hanya *seeds*
>   ukuran request; buffer-nya sendiri yang menjawab: `GetBuffer` gagal dengan
>   `AUDCLNT_E_BUFFER_TOO_LARGE` persis kalau tidak ada ruang, lalu request dikecilkan
>   setengahnya sampai driver mengabulkan. Driver jujur tidak pernah sampai ke probe ini.
>   Terbukti di Realtek 44100/96000 Hz - kedua rate dulu menghasilkan sunyi total.

**Update 22 Des 2026 (Android bit-perfect, M0–M1):** probe AAudio di tiga device selesai
(12S Ultra dan Redmi 13C NO-GO exclusive MMAP; Galaxy A21s GO parsial EXCLUSIVE MMAP 48 kHz
PCM16) dan backend AAudio exclusive + readback sudah mendarat di engine
(`crates/engine/src/aaudio.rs`, `OutputReality` di `model.rs`, commit `07c25ba`). Rincian hasil
dan sisa milestone (M2 UI truth states, M3 USB DAC, M4 DoP, M5 rilis 0.3.0) ada di
`docs/BITPERFECT_ANDROID.md` dan `docs/BITPERFECT_PLAN.md`.

**Update 27 Des 2026 (v0.2.0, Library Database + titlebar custom):** library katalog SQLite mendarat
(desktop only) plus titlebar gelap custom di kedua jendela. Rilisku sendiri belum dibuat/tag -
kode sudah di-commit, CI belum jalan untuk versi ini.

- **Library = katalog, bukan player.** `crates/app/src/library_index.rs` (baru): SQLite bundled via
  `rusqlite` di `app_config_dir()/library.db`, WAL, `user_version=1`, tabel `roots`/`albums`/
  `tracks`. Metadata dari `lofty` (header saja, tanpa decode penuh); tag DSD dibaca dari blok ID3v2
  custom di **akhir** stream `.dsf`. Folder ber-CUE = satu album; folder berisi audio langsung =
  satu album (tanpa rekursi ke folder artwork); parent tanpa audio rekursi ke subfolder disc.
  Grouping: lossless/PCM per sample rate + bit depth, MP3 per rate + kbps, DSD per DSD64/128/256;
  track yang beda properti (termasuk VBR kbps beda) jadi `Mixed`. 6 unit test hijau.
- **Diuji ke musik nyata:** `/run/media/scanflow/GUDANG/MUSIC` 93.517 file / 1,9 TiB terindeks
  3.924 album / 39.720 track. Warning CUE "referenced by file: No such file" dari folder cue+image
  itu benign (file tidak ada di disk, cue diabaikan).
- **Rescan inkremental + watcher.** Fingerpring folder dari mtime dir/file; hanya album berubah yang
  dibaca ulang (UI memisahkan *Checking folders…* vs *Indexing N changed albums…*). Watcher
  recursive `notify`. Root hilang/unplugged → status `unavailable`, album tetap tersimpan.
- **UI library** (`ui/library.html` + `library.js` + `library.css`, jendela Tauri label `library`):
  artist/search di kiri, grup format + grid cover di kanan, cover lazy (queue 4 + IntersectionObserver),
  badge `ON SHELF`. Klik cover = pickup album ke shelf yang ada, bukan playback.
- **Shelf ownership pindah ke Rust.** `save_prefs` melestarikan `shelf` + `library_enabled` yang
  tersimpan; `set_shelf`/`pickup_album` tulis di bawah `prefs_lock`. `pickup_album` cek duplicate
  + cap **15** di Rust, persist shelf, emit `audioflow://shelf` dengan `origin: "library"`; deck
  refresh lewat `scan_shelf` **tanpa** `load_reel` - playback tidak ganggu.
- `library_enabled` (`#[serde(default)]`, default false): off = worker stop+join, window hidden,
  DB + roots tetap; `library_open` mengaktifkan lagi + restart scanner tanpa baca ulang yang sama.
  Close window library = **hide** (`CloseRequested` + `api.prevent_close()`), bukan quit.
- **Titlebar custom (Linux/semua OS).** Menu native macOS-only (`#[cfg(target_os = "macos")]` di
  `app_builder()`) - ini menghapus strip putih GTK di Linux. Kedua jendela undecorated, titlebar
  gelap sendiri + edge grip resize. Drag digerakkan dari JS `win.startDragging()` (`-webkit-app-region:
  drag` no-op di WebKitGTK), drag di-delay 260 ms supaya dblclick tidak tertelan jadi drag.
  **Bug double-toggle:** versi lama memanggil `toggleMaximize` dua kali per gestur (mousedown
  `detail>=2` DAN fallback `dblclick`); update state async toggle pertama sampai sebelum toggle
  kedua jalan, jadi restore dari maximized langsung re-maximize. Fix = **satu sumber toggle**: hanya
  handler `dblclick` yang toggle; `mousedown detail>=2` cuma membatalkan timer drag. Diterapkan di
  `ui/deck.js` + `ui/library.js`.
- **Wiring titlebar:** bundle Tauri global expose `getCurrentWindow` (bukan `getCurrent`); semua
  handler dibungkus safe-runner `run()` yang `console.warn` kalau reject. ACL: `core:default`
  TIDAK mencakup window setter - `core:window:allow-{close,minimize,toggle-maximize,start-dragging,
  start-resize-dragging}` ditambahkan eksplisit ke `crates/app/capabilities/default.json`.
- **Verifikasi empiris (XTEST via ctypes libX11+libXtst, Openbox/LXQt):** drag menggeser jendela
  (84 px); dblclick maximize → dblclick restore geometri persis (774,374 1180×820) di jendela main;
  tombol □ toggle dua arah, − minimize; di jendela library dblclick maximize→restore, □ toggle,
  − minimize, ✕ hide (app + main window tetap hidup), dan tombol LIBRARY membuka lagi. Harness di
  `/tmp/opencode/` (verify.py, libtest.py, btntest.py, closest.py, dragtest.py, openlib.py).
  Catatan harness: body deck punya padding 16px (titlebar center Y+31, tombol max W-68/min W-100),
  body library tanpa padding (titlebar center Y+15, tombol max W-52/min W-84/close W-20); koordinat
  harus direkomputasi tiap iterasi karena jendela pindah setelah maximize; `xev` di toplevel bukan
  indikator andal (event masuk child window); `map_state` di `XGetWindowAttributes` selalu 0 di
  server ini - pakai `xwininfo`.
- Versi di-bump 0.2.0 (workspace, app, tauri.conf.json, Android). Engine, `PipelineFacts`, dan lampu
  BIT PERFECT tidak disentuh. Scope commit: app crate + UI saja.

**Update 27 Des 2026 (v0.3.0, mini player):** jendela ketiga - mini player (shelf + transport
saja) mendarat di desktop dan rilis sebagai `v0.3.0`. Android bit-perfect M2-M5 bergeser ke
0.4.0+ (lihat `docs/BITPERFECT_PLAN.md`).

- **Mini player** (`ui/mini.html` + `ui/mini.js` + `ui/mini.css`, jendela Tauri label `mini`,
  400x620 undecorated dark): daftar shelf + transport (prev/play-pause/stop/next) + scrub + volume.
  Tombol MINI di sidehead deck (`ui/index.html` + `ui/deck.js`) memanggil `mini_open`; di
  Android tombol disembunyikan (tidak ada padanan AAudio yang setara).
- **Toggle satu jendela:** `mini_open` (command `crates/app/src/lib.rs`) menampilkan mini DAN
  menyembunyikan main; `CloseRequested` label `mini` hide mini + show main; main close tetap
  destroy library+mini. Engine tetap satu-satunya pemilik session - mini tidak punya stream sendiri.
- **`now_playing` command:** expose `Req::NowPlaying`; struct `NowPlaying` di `engine_thread.rs`
  sekarang `serde::Serialize`. `DeckState` tidak membawa identitas album, jadi engine satu-satunya
  saksi reel yang dimuat (`track` 0-based). Mini poll 250 ms.
- **`current_reels` cache:** `REEL_CACHE: Mutex<Vec<Reel>>` static di `engine_thread.rs` (desktop
  only), diisi tiap emit progresif `audioflow://reels`. Boot mini pakai cache dulu; baru jatuh ke
  `scan_shelf` kalau kosong. Menghindari scan penuh kedua karena deck boot juga scan.
- **Volume mini: DICABUT.** Versi slider volume mini sempat ikut rilis, lalu dilepas atas permintaan
  user - mini hanya shelf + transport, volume tetap di knob deck. Semua kode volume mini
  (taper kuadratik, throttle 60 ms, persist `load_prefs`-`save_prefs`) dihapus dari
  `ui/mini.{html,js,css}`; engine dan deck tidak tersentuh.
- **Titlebar mini:** pola sama dengan deck/library termasuk fix single-toggle (hanya `dblclick`
  toggle maximize; `mousedown detail>=2` batalkan timer drag 260 ms; `startDragging()` karena
  `-webkit-app-region: drag` no-op di WebKitGTK).
- **Verifikasi empiris (XTEST ctypes libX11+libXtst, Openbox/LXQt):** toggle dua arah terbukti via
  `Map State` `xwininfo` (main IsUnMapped + mini IsViewable, lalu sebaliknya setelah klik ✕);
  klik row shelf → `load_reel` + highlight pindah; stop/play glyph flip dengan posisi bertahan;
  scrub seek 0:30→1:47 (33% dari 5:26); drag volume → `volume_db -38.4` persist di
  `audioflow.json`. Jendela pindah posisi tiap show → koordinat klik WAJIB direkomputasi dari
  `xwininfo -root -tree` tiap iterasi; raise dulu (`XRaiseWindow`) karena Chrome di sesi ini
  menutupi seluruh app dan klik mendarat di Chrome kalau tidak di-raise.
- Versi di-bump 0.3.0 (workspace, app, tauri.conf.json, Android versionCode 10300). Engine tidak
  disentuh. Capability `default.json` kini `["main","library","mini"]`.

**Update 27 Des 2026 (v0.3.1, hotfix EXCL + VU):** dua bug dari laporan user ditambal. Engine yang
disentuh, UI tidak. Rilis desktop saja - asset sama kayak v0.3.0, APK Android belum di-rebuild.

- **Ganti device saat playback tidak lagi mematikan deck.** Tombol EXCL di Linux switch ke PCM `hw:`
  langsung. Buat tahu apa yang didukung device, cpal membuka targetnya, dan open itu bisa kena EBUSY:
  kartu masih dipegang PipeWire (selama ada client ter-connect, apalagi kalau app lain sedang
  muter) atau stream kita sendiri beberapa saat lalu. `device.rs` sekarang retry
  `supported_output_configs()` selama `ErrorKind::DeviceBusy` dengan bounded backoff (mulai 25 ms,
  doubling, cap 1.6 s - worst case sekitar 3 s), dipakai oleh `plan` dan `plan_pinned`. Hand-off
  yang lambat jadi tunggu beberapa ratus milidetik, bukan deck mati.
- **`set_device` fallback di `player.rs`:** kalau switch ditolak juga, deck dipasang ulang ke device
  sebelumnya dan stream di-establish di sana (`load_reel` + `seek_track`), jadi playback tetap
  jalan. Switch tetap mengembalikan error supaya UI membatalkan tombolnya (catch `chooseDevice` di
  deck.js sudah revert `prevDevice` + `renderDevices`). Sebelumnya engine menyimpan `device_id` yang
  mati dan stream tetap ter-drop, jadi PLAY berikutnya mengejar device yang tidak menjawab - deck
  "gagu" total setelah EXCL gagal.
- **Verifikasi empiris (XTEST ctypes libX11+libXtst, Chrome sedang streaming sehingga `hw:` EBUSY
  permanen):** PLAY lalu EXCL on mid-play, lalu EXCL off mid-play. Tape counter jalan terus
  (0003 -> 0005 -> 0008 -> 0009 -> 0012, tanpa reset), owner card1 tetap pipewire (= tetap di
  `default`, fallback bekerja), `callback clock` hidup sepanjang test. Di sistem tenang (tanpa app
  lain) switch ke `hw:` sukses lewat retry - jalur sukses tidak bisa diuji di mesin ini karena
  Chrome menahan kartu.
- **Default VU reference -18 dBFS.** `EngineConfig::default().vu_reference_db` tadinya 0.0, jadi
  prefs yang hilang atau reset bikin jarum VU jadi kecil (0 VU = 0 dBFS) - keluhan "VU kecil"
  dibandingkan v0.2.0. Default engine kini -18.0, konsisten dengan console UI (`#vuRef
  value="-18"`), fallback `cfgFromForm` ('-18'), dan dokumentasi `vu.js`. Test
  `a_hand_edited_config_is_sanitised` di-update (fallback non-finite kini -18). Prefs user yang
  sudah -18 tidak terpengaruh; wiring VU v0.2.0 -> v0.3.0 memang tidak berubah (engine + vu.js +
  deck.js identik), jadi "kecil" itu kondisi config (ref 0), bukan regresi kode.
- Versi di-bump 0.3.1 (workspace, app, tauri.conf.json, Android versionCode 10301). Engine test
  hijau (volume.rs 4/4). Bit-perfect Android (M2-M5) tetap jadwal 0.4.0+.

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
multi-reel. Itu semua JukeFlow / 0.3.0, bukan AF. (*Resume* di sini = menyimpan posisi antar-sesi/
antar-launch. STOP yang membekukan tape lalu PLAY meneruskannya adalah perilaku transport tape,
bukan resume — lihat update 14 Des 2026.)

## Status

- Aplikasi jalan: decode → [resample] → [trim] → [volume] → true-peak guard → ring → DAC, bit
  transparent di jalur default, gapless, macOS/Windows/Linux/Android.
- Yang sudah ada: shelf album + queue lagu, play/pause/stop/next/prev, seek ke track, dobel klik
  nama lagu, drag & drop folder ke deck, hapus album, clear playlist, knob volume (gain di engine,
  bukan mixer OS), pilihan device, read-ahead 12 detik, dukungan CUE sheet dan DSD.
- Rilis: tag terakhir `v0.1.3` (juga tersedia `v0.1.2`, `v0.1.1`, `v0.1.0-final`). DMG macOS
  dibangun lokal, `.deb`/`.rpm`/`.AppImage`/`.msi`/NSIS dari CI.
- Android: parity 0.1.1 selesai (SAF, foreground service, media keys/notifikasi, packaging);
  bit-perfect 0.3.0 M0 (probe 3 device) + M1 (backend AAudio exclusive + readback) selesai,
  M2–M5 terbuka - lihat `docs/BITPERFECT_PLAN.md`.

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
  source.rs             pintu byte (opener SAF di Android)
  coreaudio.rs          macOS saja: hog mode (EXCL) + readback period device
  wasapi.rs             Windows saja: WASAPI exclusive mode (EXCL)
  aaudio.rs             Android saja: backend AAudio exclusive + readback (0.3.0 M1)
  error.rs              tipe error engine
crates/app/             shell Tauri 2
  main.rs               semua #[tauri::command] + Prefs (audioflow.json)
  engine_thread.rs      satu thread memiliki Player; Req/Resp lewat channel
  saf.rs                Android saja: opener content:// lewat JNI
  album_folder.rs       Android saja: SAF tree walker -> album/reel (+ cover)
  media.rs              Android saja: jembatan Rust <-> Kotlin playback service
  mpris.rs              Linux saja: media keys / Now Playing lewat MPRIS (D-Bus)
  now_playing.rs        macOS saja: media keys / Now Playing lewat MPRemoteCommandCenter
ui/                     front end plain JS, TANPA build step
  index.html            layout deck
  style.css             walnut, dial, tombol
  vu.js                 fisika jarum VU
  deck.js               semua logika UI + polling snapshot 16 ms
spikes/                 probe Android: stereo-probe, aaudio-probe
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
cargo test -p audioflow-engine --release       # unit + integration test, tanpa device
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
./scripts/verify.sh                  # klaim di README/DSP dicek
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
- **Default device pindah saat hog mode diambil (macOS).** `Devices::device_by_id` dulu mengembalikan
  `default_output_device()` kalau id yang diminta sama dengan default yang tercatat saat scan. Begitu
  hog mode diambil di device default, macOS melempar default output ke device lain, jadi `load_reel`
  membuka DAC yang berbeda dari yang di-hog - dan plan 96 kHz ditolak device display-audio yang cuma
  punya 32/44,1/48 kHz. Sekarang id selalu di-resolve ke device-nya sendiri; fallback ke default hanya
  kalau id kosong atau tidak ketemu.
- **Token `addTargetWithHandler:` harus hidup terus (macOS).** Command center tidak me-retain target
  yang dikembalikan. Kalau `Retained<AnyObject>` itu di-drop, block handler ikut mati dan tombol media
  tidak pernah memanggil engine - gejalanya Now Playing info tampil normal tapi play/pause diam saja.
  Di `now_playing.rs` token sengaja di-`mem::forget` karena registrasinya memang seumur proses.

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

## Rilis

**Roadmap versi:** `0.1.0` = player lossless desktop, **closed** - jangan diubah lagi.
`0.2.0` = library katalog + titlebar custom, **published**. `0.3.0` = mini player desktop,
**published**; Android bit-perfect M2-M5 bergeser ke `0.4.0+`. Jangan campur versi dalam satu
commit/rilis.

**0.2.0 published 27 Des 2026** dari tag `v0.2.0` di commit `0aa369f` (9 asset: Linux
`.deb`/`.rpm`/`.AppImage`/sumber pacman, Windows `.msi`/`.exe`, **macOS `AudioFlow_0.2.0_universal.dmg`**).
DMG universal direncanakan via job `macos` baru di ci.yml (commit `19d601a`): `cargo tauri build
--target universal-apple-darwin` di macos-latest → satu DMG Intel + Apple Silicon, artifact
`audioflow-macos-installers` (pola release job otomatis collect), lalu `gh release upload v0.2.0
--clobber`. Runner macOS hosted KALI INI ter-acquire (18m52s, hijau) — jadi kegagalan acquire
sebelumnya kapasitas sesaat, bukan permanen; job sengaja jalan di semua event dulu buat observasi.
DMG **unsigned** (Gatekeeper warning, right-click → Open); notarization belum ada. Isi: library katalog
SQLite + titlebar custom (lihat blok update 27 Des di atas). Tag sempat dipindah dua kali karena
CI merah: (1) clippy Rust 1.101 error `field_reassign_with_default` di test engine `model.rs`
(fix `aac4bb2`), (2) `cargo fmt` dari fix itu (`f165c1c`), (3) job engine macOS di-cancel karena
kapasitas runner (`0aa369f` drop macos dari matrix engine — preseden: v0.1.0 juga hijau tanpa job
macos). Run hijau penuh 27 Des: engine ubuntu+windows, Android APK, shell build, bundle,
draft release → dipublish manual dengan `gh release edit --draft=false` + notes bahasa Indonesia.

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
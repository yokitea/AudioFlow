# Android port plan - AudioFlow 0.1.1

Status: **dieksekusi 7 Des 2026 — Fase 0–7 selesai untuk parity 0.1.1** (lihat tabel status tiap
fase; sisa verifikasi device: cover art SAF, reboot penuh, tinggi 640 dp, media key headset fisik).
Dokumen ini sengaja disimpan di repo supaya bisa dieksekusi dari mesin mana pun - terutama Linux.
Audit 7 Des 2026 menemukan blocker environment (JDK, PATH, target dir) yang sudah dibereskan sebelum
Fase 0 - lihat "Perbaikan environment sebelum Fase 0". Bit-perfect Android untuk 0.3.0 direncanakan
terpisah di `docs/BITPERFECT_PLAN.md`.

Aturan baca: plan ini memaku scope ke **parity 0.1.1**. Kalau suatu tugas tidak punya padanan di
desktop, itu bukan tugas porting - itu 0.3.0 atau JukeFlow.

## Keputusan yang sudah dikunci

| Hal | Keputusan |
| --- | --- |
| Versi | **0.1.1, sama dengan desktop** - satu nomor untuk semua platform, tanpa sufiks khusus Android. Naik versi hanya kalau ada fitur besar baru. |
| Distribusi | **Sideload APK saja** - tanpa AAB, Play Console, atau privacy policy. |
| minSdk | **31 (Android 12)** |
| Background playback | **Wajib**: foreground service + media keys + audio focus |
| Cover art notifikasi | **Wajib** - parity dengan sleeve 0.1.1 |
| Basis kode | **Build baru dari `main`**; porting lama hanya bahan bacaan |

## Kenapa build baru, bukan menghidupkan yang lama

Percobaan Android sebelumnya sempat berjalan jauh (Des 2026):

- `469d5e1` scaffold Tauri mobile, debug APK dan AAB terbangun, minSdk 26.
- `fa33f5c` grant SAF persistable + opener `content://` + picker folder album.
- `09971ca` UI reflow untuk layar HP (drawer shelf di bawah 700 px).
- lalu **di-drop** di `bf1b000` karena saat playback di HP **suara hanya keluar sebelah**, dan
  penyebabnya tidak pernah benar-benar jelas. Kemungkinan besar masalahnya ada di lapisan device /
  callback, bukan di DSP - engine sendiri punya test alignment channel.

Keputusan 7 Des 2026: khawatir menumpuk workaround di atas arsitektur yang salah, lebih baik mulai
bersih dari `main` sekarang - yang sudah berisi fitur 0.1.1 (cover art, media keys, auto-reverse,
perbaikan `device_by_id`) yang belum pernah diporting.

**Aturan: `bf1b000^` hanya untuk dibaca**, misalnya:

```bash
git worktree add /tmp/af-android-ref bf1b000^
# baca crates/app/src/saf.rs, album_folder.rs, gen/android/.../AlbumPlugin.kt
```

Jangan daur ulang template Gradle lama; versi Tauri/Gradle sudah bergerak.

## Prinsip arsitektur

1. **Fresh build** dari `main`, bukan cherry-pick commit Android lama.
2. **Jangan menumpuk workaround.** Kalau akar masalah ada di backend output, perbaiki di sana atau
   ganti jalur dengan desain yang jelas.
3. **Stereo adalah gerbang go/no-go.** Buktikan jalur audio bersih sebelum membangun service/UI.
4. **Parity 0.1.1**: album = folder, satu reel, gapless, cover art, auto-reverse, media keys.
   EXCL tidak punya padanan di Android dan tombolnya disembunyikan.
5. **Satu nomor versi** untuk desktop dan Android.

## Yang sudah terbukti (referensi, bukan jaminan)

- `cpal 0.18.2` punya backend Android: `src/host/aaudio` (`AAudioHost`), dengan dependency
  `ndk`, `ndk-context`, `jni`, `audio_thread_priority`. `libaaudio` baru ada sejak API 26.
- `engine::source` (opener `fn(&str) -> io::Result<Box<dyn ReadSeek>>`) **masih ada di `main`** -
  fondasi untuk membaca `content://` tanpa menyeret tipe platform ke engine.
- Percobaan lama pernah membuktikan di emulator API 36 (x86_64): pilih 2 file SAF -> album 2 track,
  playback jalan, transisi mulus, `SRC 44.1 -> 48 kHz`, lampu BIT PERFECT mati (AudioFlinger
  me-resample). Belum pernah dibuktikan di device nyata.
- Debug APK universal 195 MB dan AAB 53 MB pernah terbangun.

## Lingkungan build

### Linux (mesin utama - Ubuntu 26.04.1 LTS, x86_64)

Status awal dicek 7 Des 2026 secara read-only; perbaikan environment sudah diterapkan hari yang
sama. Ini fakta mesin terkini:

| Item | Status | Catatan |
| --- | --- | --- |
| OS | OK | Ubuntu 26.04.1 LTS (Resolute Raccoon), x86_64 |
| Android SDK | OK | `ANDROID_HOME=ANDROID_SDK_ROOT=/home/scanflow/Android/Sdk`; platform 35/36/37, build-tools 35/36/37 |
| NDK | **OK (fixed)** | `30.0.16248370` (r30 stable) aktif; NDK beta lama masih ada di disk dan bisa dihapus |
| Rust targets | OK | `aarch64-linux-android` dan `x86_64-linux-android` sudah terpasang |
| JDK | **OK (fixed)** | `JAVA_HOME=/home/scanflow/.local/jdk/jdk-21.0.13.1+2`; `JAVA_HOME/bin` sekarang di depan PATH, `java`/`javac` = 21.0.13.1 LTS |
| `sdkmanager` / `apksigner` / `zipalign` | **OK (fixed)** | sudah di PATH lewat `.profile` + environment.d |
| `CARGO_TARGET_DIR` | **OK (fixed)** | `/home/scanflow/.cache/audioflow-target`; `target/` lama (19 GB) di repo belum dihapus |
| Wrapper `ln` | **OK (fixed)** | `~/.local/bin/ln`, fallback ke `cp` saat symlink gagal |
| Linker NDK (`clang`, `llvm-ar`, `*-clang`) | **OK (fixed)** | symlink di `~/.local/bin` mengarah ke NDK aktif; `.cargo/config.toml` sudah ada di repo |
| Repo filesystem | perlu hati-hati | exFAT (`/dev/sda2`) - tidak bisa symlink |
| Node/npm | OK | Node 22.23.5, npm tersedia |
| Emulator / AVD | belum diverifikasi | `emulator` dan `system-images` ada, daftar AVD belum dicek |

### Perbaikan environment sebelum Fase 0 - STATUS

Semua sudah dikerjakan di mesin ini pada 7 Des 2026:

1. **Target dir keluar exFAT - SELESAI.** `CARGO_TARGET_DIR` diset permanen via environment.d dan
   `.profile`. `target/` lama (19 GB, exFAT) masih ada dan bisa dihapus setelah tidak dipakai.
2. **JDK 21 + `JAVA_HOME` - SELESAI.** JDK 21 sudah ada; `JAVA_HOME` diset dan `JAVA_HOME/bin`
   didahulukan di PATH supaya Gradle tidak memakai JDK 25 default.
3. **PATH tools SDK - SELESAI.** `cmdline-tools/latest/bin`, `platform-tools`, dan
   `build-tools/36.0.0` masuk PATH. `sdkmanager`, `apksigner`, `zipalign` sudah diverifikasi.
4. **Wrapper `ln` - SELESAI.** `~/.local/bin/ln` (bukan `/tmp`), fallback ke `cp` untuk exFAT.
5. **Pin NDK - SELESAI.** NDK stable `30.0.16248370` (r30) terpasang via sdkmanager.
   `ANDROID_NDK_HOME`/`NDK_HOME` dan symlink `~/.local/bin/clang*` sudah diarahkan ke stable.
   NDK beta lama masih ada di disk dan bisa dihapus/arsipkan.
6. **Linker cargo - SELESAI.** `.cargo/config.toml` dengan `linker = "clang"` dan env `CC_*`/`AR_*`
   sudah di-commit. Symlink `clang`, `clang++`, `llvm-ar`, `aarch64-linux-android21-clang`,
   `x86_64-linux-android21-clang` di `~/.local/bin` mengarah ke NDK aktif.
7. **Verifikasi - SELESAI.** `cargo check -p audioflow-engine --target
   aarch64-linux-android` hijau (8,16s awal, 0,11s inkremental setelah NDK stable) memakai target
   dir baru + config linker. `cargo tauri android init --ci` belum dijalankan (bagian Fase 2).

**Status akhir environment: siap memulai Fase 0.** Yang tersisa bukan blocker: `target/` lama di
repo (19 GB) bisa dihapus, NDK beta bisa diarsipkan, dan daftar AVD belum dicek (bagian Fase 2).

### macOS (belum siap)

Di Mac ini belum ada Android SDK/NDK, `JAVA_HOME` kosong dan `java` yang ada baru Java 8.
Kalau mau build Android di Mac nanti: install cmdline-tools, platform 36, build-tools, NDK r28+,
dan JDK 21 dulu. Target `aarch64-linux-android` sendiri sudah terpasang di rustup Mac.

## Arsitektur target

```
crates/engine/            desktop tidak berubah; Android: cpal AAudio + backend exclusive aaudio.rs (0.3.0 M1)
  source.rs               satu-satunya pintu byte; Android memasang opener SAF
  aaudio.rs               Android saja: backend AAudio exclusive + readback (M1, lihat BITPERFECT_PLAN.md)
crates/app/
  lib.rs                  #[cfg_attr(mobile, tauri::mobile_entry_point)] + mod saf/album_folder/media
  saf.rs                  opener content:// lewat JNI
  album_folder.rs         walker SAF tree -> album/reel (+ cover bytes)
  media.rs                (baru) jembatan Rust <-> Kotlin playback service
  gen/android/            scaffold Tauri + Kotlin: AlbumPlugin, PlaybackService, MainActivity
ui/                       UI yang sama; EXCL disembunyikan di Android; drawer shelf
```

- Output audio default lewat **cpal AAudio** (native, shared). Sejak 0.3.0 M1 ada jalur exclusive
  FFI AAudio di `crates/engine/src/aaudio.rs` yang hanya dipakai kalau readback lolos (Galaxy A21s:
  EXCLUSIVE MMAP 48 kHz PCM16); device/rate lain tetap fallback shared + SRC. Lampu BIT PERFECT di
  Android masih memakai reading lama sampai M2 (UI truth states) selesai - lihat
  `docs/BITPERFECT_PLAN.md`.
- Lifecycle playback ada di **Kotlin foreground service** (tipe `mediaPlayback`), bukan activity.
  Rust tetap pemilik `Player` di engine thread; service menjaga proses hidup dan mengirim transport
  lewat channel/JNI.
- Activity boleh pause/destroy tanpa mematikan stream - ini yang harus dibuktikan.

### Versi

- `Cargo.toml` dan `tauri.conf.json`: tetap `0.1.1`.
- `gen/android/app/build.gradle.kts`: `versionName "0.1.1"`, `versionCode 10101` (skema 1_01_01).
- Nama APK: `AudioFlow_0.1.1_arm64.apk`, di-upload sebagai asset tambahan ke rilis `v0.1.1`.

## Fase eksekusi

### Fase 0 - Toolchain & baseline - **SELESAI (7 Des 2026)**

- **Prasyarat:** semua blocker di "Perbaikan environment sebelum Fase 0" sudah beres (JDK 21,
  PATH SDK tools, `CARGO_TARGET_DIR`, wrapper `ln`, NDK stable, linker cargo).
- Pastikan `main` hijau: `cargo fmt --check`, clippy workspace, engine tests.
- Siapkan SDK/NDK/JDK (lihat bagian lingkungan), target Rust, `CARGO_TARGET_DIR`, wrapper `ln`.
- **DoD:** `cargo check -p audioflow-engine --target aarch64-linux-android` hijau dengan backend
  AAudio ter-compile.

Hasil aktual:

| Gate | Hasil |
| --- | --- |
| `cargo fmt --all --check` | hijau |
| `cargo clippy --workspace --all-targets -- -D warnings` | hijau setelah perbaikan `mpris.rs:72` (`Value::from(v)` redundant) - commit `eada189` |
| `cargo test -p audioflow-engine` | hijau: 12 unit + 9 integration passed; 3 FLAC-library test ignored (butuh `AUDIOFLOW_TEST_DIR`) |
| `cargo check -p audioflow-engine --target aarch64-linux-android` | hijau (NDK r30 stable, `CARGO_TARGET_DIR` baru) |
| Worktree referensi `bf1b000^` | `/tmp/opencode/af-android-ref` @ `72f2db6` |

Catatan: 3 test ignored memang butuh folder FLAC nyata lewat `AUDIOFLOW_TEST_DIR`; bukan blocker
Fase 0. Android check di atas tidak menjamin link APK - itu baru diuji Fase 2.

### Fase 1 - Spike audio & gerbang stereo - **GO (7 Des 2026)**

Ini fase terpenting. Sebelum Tauri disentuh, buktikan jalur output.

- Contoh minimal (`play` yang sudah ada, atau contoh probe khusus) yang membuka cpal AAudio,
  memakai `BufferSize::Fixed(1024)`, dan memutar:
  - nada hanya-L,
  - nada hanya-R,
  - L/R beda frekuensi (440/880 Hz).
- Cetak `StreamConfig` yang benar-benar dinegosiasikan (channels, rate, sample format), nama
  device, `device_rate`, dan meter L/R dari engine.
- Matriks uji di HP: source stereo/mono x device yang melaporkan 1 atau 2 channel x format
  (F32/I16) x built-in speaker, headset, Bluetooth, USB DAC.

**Gerbang:** kalau L tone tidak hanya di kiri / R tidak hanya di kanan, atau channel count yang
dilaporkan tidak masuk akal, **berhenti**. Dokumentasikan temuan, lalu pilih satu jalur:
patch backend AAudio di cpal, atau backend output Android sendiri di balik callback engine yang
sama. Jangan lanjut ke service/UI sebelum ini jelas.

**DoD:** tabel hasil matriks + keputusan go/no-go tertulis di HANDOFF.

Hasil aktual:

| Mode | rms L | rms R | first callback sizes | Hasil |
| --- | --- | --- | --- | --- |
| L-only 440 Hz | 0.176779 | 0.000000 | 2048 × 4 | ✅ L saja |
| R-only 440 Hz | 0.000000 | 0.176773 | 2048 × 4 | ✅ R saja |
| L 440 / R 880 | 0.176773 | 0.176774 | 2048 × 4 | ✅ dua channel aktif |

Device: Redmi 23106RN0DA, Android 13 (SDK 33), arm64-v8a. Format F32, 48000 Hz,
`BufferSize::Fixed(1024)`. `2048` sample per callback = 1024 frame × 2 channel. Probe:
`spikes/stereo-probe/` - Activity Kotlin + JNI, **Tauri belum disentuh**. cpal AAudio butuh
JavaVM + `ndk_context` (`android_context()` panic tanpa itu), jadi probe berupa APK minimal.

**Keputusan: GO ke Fase 2.** Batasan jujur: meter dibaca di callback cpal (sebelum DAC), jadi ini
membuktikan channel mapping di callback, bukan suara akustik. Uji dengar dan matriks
headset/Bluetooth/USB DAC + I16 tetap masuk Fase 6. Catatan linker: `libaaudio.so` baru ada di
NDK sysroot API >= 26, jadi wrapper `aarch64-linux-android31-clang` wajib dipakai.

### Fase 2 - Scaffold Tauri mobile - **SELESAI (7 Des 2026)**

- `crate-type = ["staticlib", "cdylib", "rlib"]`, `#[cfg_attr(mobile, tauri::mobile_entry_point)]`
  di `run()`, menu native digate `#[cfg(desktop)]`, `main.rs` tetap wrapper desktop.
- `cargo tauri android init --ci`, `minSdk 31` di `tauri.conf.json` dan Gradle, icon adaptive.
- **DoD:** APK debug ter-build dan UI deck tampil di emulator.

Hasil aktual:

| Gate | Hasil |
| --- | --- |
| `cargo fmt --all --check`, `cargo check -p audioflow-app` (host) | hijau |
| `cargo tauri android init --ci` | `crates/app/gen/android` ter-generate |
| `cargo tauri android build --debug --apk -t aarch64 --ci` | `app-universal-debug.apk` |
| Manifest APK | `versionName 0.1.1`, `versionCode 10101`, `minSdk 31`, `targetSdk 36` |
| Device Redmi / Android 13 | `libaudioflow_app.so` termuat, log `AudioFlow 0.1.1 — engine thread up`, UI deck tampil |
| `app_info.platform` | `android` (`std::env::consts::OS`) |

Perbaikan yang muncul saat build:

- `pick_folders` tidak ada di `tauri-plugin-dialog` Android → command `pick_album_folders` di-gate
  `#[cfg(desktop)]`; stub `#[cfg(mobile)]` mengembalikan error jujur sampai SAF masuk Fase 3.
- Wrapper `ln` di `~/.local/bin/ln` diperbaiki untuk argumen `ln -n -s -f`: fallback `cp` kini
  mengambil dua operand terakhir. Tanpa ini Tauri gagal men-symlink `.so` ke `jniLibs` di exFAT.
- `compileSdk`/`targetSdk` scaffold diturunkan 37 → 36 (SDK ini punya `android-36`, bukan `android-37`).

Catatan upgrade: device masih punya port lama `app.audioflow.deck` (`versionCode 1000`,
`versionName 0.1.0`, signature debug berbeda). `adb install -r` ditolak; harus uninstall dulu.
Ini harus diingat saat uji upgrade di Fase 7. Layout HP (header tabrakan status bar, area kosong)
diserahkan ke Fase 5.

### Fase 3 - SAF + shelf + cover art (3-4 hari)

- Opener `content://`: `ContentResolver.openFileDescriptor(uri, "r")` -> `detachFd()` ->
  `File::from_raw_fd`; **wajib** `exception_clear()` setelah JNI error (kalau tidak, JVM mematikan
  proses saat thread detach).
- Walker SAF tree -> album/reel; `ACTION_OPEN_DOCUMENT_TREE` + `takePersistableUriPermission`.
- Shelf disimpan sebagai array URI di prefs; divalidasi saat startup; grant dicabut -> item dibuang
  dengan pesan, bukan crash.
- Error ramah untuk provider cloud yang tidak bisa seek.
- **Cover art via SAF** (fitur 0.1.1, belum pernah diporting): walker mengumpulkan byte cover
  (embedded via lofty, atau file gambar sibling dengan prioritas sama seperti desktop), di-cache
  per reel, dipakai sleeve UI dan notifikasi.
- **DoD:** pilih folder -> putar -> force-close -> buka lagi: shelf utuh; reboot: utuh; cover tampil.

Status 7 Des 2026 - **kode selesai, verifikasi device sebagian**:

| Item | Status |
| --- | --- |
| Picker SAF + persistable grant | ✅ terbuka, `persisted permission` di log |
| Tree walker (DocumentsContract) | ✅ 12/14/13 dokumen untuk Dream Express 1/4/3 |
| Opener `content://` (detachFd + offset/length) | ✅ `SAF open ok` untuk FLAC |
| Reel dari SAF | ✅ `1 reel(s)` per album, shelf menampilkan Dream Express 1/4/3 (nama folder, bukan `document`) |
| Shelf saat startup (grant masih ada) | ✅ scan otomatis setelah relaunch |
| Playback dari SAF | ✅ Dream Express 4 (44.1k/16) bersih setelah fix rate/buffer/optimasi |
| Cover art SAF | ⏳ belum diuji (album uji belum punya cover) |
| Force-close/reboot | ⏳ belum diuji penuh |

Temuan penting saat implementasi:

- `crate-type` app sudah `staticlib,cdylib,rlib`; JNI Rust memakai `jni 0.22` dengan signature
  typed (`jni_str!`/`jni_sig!`).
- Class aplikasi **tidak bisa** di-resolve dari thread native (`FindClass`, TCCL, bahkan
  `LoaderContext::FromObject` gagal). Solusinya: Kotlin menyerahkan instance `SafBridge` lewat
  native method `registerBridge`, lalu Rust memanggil method static-nya lewat `get_object_class`.
- `@JvmStatic` membuat method Kotlin **static-only**; `call_method` pada instance akan gagal.
- `takePersistableUriPermission` hanya menerima flag READ/WRITE (`0x3`), **bukan**
  READ|PERSISTABLE (`0x41`) - flag salah ini yang membuat app crash setelah folder dipilih.
- `AssetFileDescriptor.detachFd()` tidak ada; fd diambil dari `parcelFileDescriptor.detachFd()`.
- `adb shell input` ditolak di device ini (`INJECT_EVENTS`), jadi langkah yang butuh tap harus
  manual.
- Album URI sempat muncul sebagai `document`: `TrackInfo` tanpa tag ALBUM mengisi
  `path.parent().file_name()`, dan parent URI SAF adalah literal `document`. Fallback itu sekarang
  hanya untuk path filesystem; nama folder SAF dipakai untuk album.
- Nama folder tree diambil dari segmen terakhir document id (`primary:Music/Artist/Album` ->
  `Album`), bukan seluruh id.
- **AAudio membohongi rate**: device mengklaim mendukung 192 kHz (dan `default_output_config`
  pun bisa bilang 192 kHz) tapi jam hardware jalan 48 kHz -> pitch turun dan underrun. Di Android,
  `plan()` sekarang menolak range yang tidak mencakup rate default device (bukan meng-clamp, karena
  skor menyukai rate tinggi) dan `plan_pinned()` tidak menimpa clock hasil ukur.
- **Buffer terlalu tipis**: period 1024 frame (~21 ms @48k, buffer ~43 ms) membuat Redmi underrun
  terus bahkan untuk 44.1k/16. Android memakai `DEVICE_PERIOD_FRAMES = 4096` (~85 ms period, ~170 ms
  buffer); desktop tetap 1024.
- **Debug build tidak sanggup realtime**: decode/resample tanpa optimasi menyebabkan ~268 underrun
  per 20 detik. `[profile.dev.package."*"]` dan `audioflow-engine` sekarang `opt-level = 2`.
- Clock device sekarang **diukur** dari frame callback vs waktu dinding (`callback clock: N Hz
  measured`), bukan dibaca dari klaim backend. Hasil akhir di Redmi: ~48.0 kHz terukur, 0 underrun.

### Fase 4 - Playback lifecycle (3-5 hari, terberat)

- `PlaybackService.kt`: foreground service `mediaPlayback`, `MediaSession`, notifikasi dengan
  play/pause/next/stop.
- Metadata: title/artist/album + **cover art** (byte dari Rust -> `BitmapFactory.decodeByteArray`
  dengan `inSampleSize` secukupnya -> `MediaMetadata`).
- Audio focus: pause saat loss, resume saat gain (kebijakan final ditentukan di fase ini);
  pertimbangkan ducking.
- Jembatan Rust <-> Kotlin untuk transport dan state; jangan menyentuh audio thread.
- Izin Android 13-16: `FOREGROUND_SERVICE_MEDIA_PLAYBACK`, notifikasi.
- **DoD:** layar mati 10 menit -> audio tetap jalan; headset/Bluetooth key berfungsi; notifikasi
  konsisten dengan deck; tidak ada ANR.

Status 7 Des 2026 - **slice pertama jalan di device**:

| Item | Status |
| --- | --- |
| `PlaybackService` foreground `mediaPlayback` | ✅ `isForeground=true foregroundId=41` |
| MediaSession + notifikasi MediaStyle | ✅ title/artist/album, state `PLAYING`, 3 aksi |
| App sebagai media button session | ✅ `Media button session is app.audioflow.deck/AudioFlow` |
| Transport notifikasi/headset -> Rust | ✅ `MediaBridge.onMediaAction` -> engine thread |
| Audio focus | ✅ request/abandon; loss -> pause; **gain tidak auto-resume** (keputusan sementara) |
| Wake lock saat playing | ✅ `PARTIAL_WAKE_LOCK`, dilepas saat pause/stop |
| Izin notifikasi Android 13+ | ✅ diminta saat Activity start |
| Layar mati | ✅ **10 menit PASS**: run kontinu 746 dtk (~12,4 menit), 524 sampel clock, 0 underrun, tanpa ANR |
| Tombol prev/next di lock screen | ✅ sampai ke engine (dites di Redmi) |
| Media key headset fisik | ⏭️ di-skip - tidak ada headset Bluetooth di perangkat uji |
| 192k/24 saat layar mati | ✅ 0 underrun pada uji 66 detik |
| Cover art notifikasi | ✅ bytes -> `BitmapFactory` (inSampleSize) -> `MediaMetadata`; terlihat di lock screen (15:05) bersama tombol prev/pause/next |
| ANR | ✅ tidak ada di uji awal; ⚠️ lalu muncul di build release karena poller metadata jalan di main thread. Sudah dipindah ke `HandlerThread` sendiri (`af-media-poll`) - JNI `requestNowPlaying` menunggu engine sampai 1 dtk dan cover pertama membaca file SAF, jadi tidak boleh di main thread. |

Arsitektur: Rust tetap pemilik `Player`. Kotlin memegang lifecycle Android dan memanggil
`MediaBridge.requestNowPlaying()` tiap 1 detik; Rust menjawab dengan `MediaBridge.onNowPlaying(json)`
(termasuk cover art dari cache per reel). Transport dari notifikasi masuk lewat
`MediaBridge.onMediaAction()` -> `MEDIA_TX` -> engine thread yang sama. Tidak ada JNI di audio
callback.

### Fase 5 - UI mobile (1-2 hari)

- Drawer shelf di bawah 700 px (rujukan `09971ca`), uji 360x640, 430x932, tablet, portrait +
  landscape, safe-area notch.
- `EXCL` disembunyikan di Android; `app_info` menampilkan platform `android`.
- Knob volume harus bisa dioperasikan dengan jari.

Status 7 Des 2026 - **sebagian selesai**:

| Item | Status |
| --- | --- |
| Safe-area / status bar | ✅ `enableEdgeToEdge()` dihapus, `viewport-fit=cover` + `env(safe-area-inset-*)`; header sekarang di bawah status bar |
| Lebar 360 dp | ✅ diuji di Redmi (720 px @ density 2 = 360 dp) |
| Tinggi 640 dp | ⏳ belum; `wm size` diblokir MIUI (butuh `WRITE_SECURE_SETTINGS`) jadi tidak bisa disimulasikan dari adb |
| Drawer shelf < 700 px | ✅ sudah ada dari 0.1.1; tombol SHELF tampil |
| `EXCL` disembunyikan | ✅ terverifikasi visual di drawer SHELF |
| `app_info` = `android` | ✅ |
| Knob volume dengan jari | ✅ angka berubah saat diputar dengan jari |
| Ikon launcher | ✅ artwork desktop (adaptive icon, background `#63594B`) |

Catatan: status bar tidak muncul di screenshot setelah `enableEdgeToEdge()` dihapus, tetapi header
tidak lagi bertabrakan dengan jam/baterai; padding CSS tetap menjaga notch di perangkat lain.

Play bar: sekarang konsisten **per track**. Dua bug diperbaiki: ticks batas antar-track album
dihapus, dan total bar memakai durasi track (bukan `DeckState.duration_secs` yang ternyata total
album). Fill = `track_elapsed_secs / TrackInfo.duration_secs`; putaran reel tetap memakai progres
album (`elapsed_secs / duration_secs`). Diverifikasi di Redmi: bar mulus hampir satu lagu penuh,
mentok di akhir, lalu reset di track berikutnya. Kalau nanti mau progress album, yang harus diganti
adalah sumber angka bar-nya, bukan hanya ticks.

### Fase 6 - Fidelity & latency - **matriks awal selesai (7 Des 2026)**

- Ukur rate source vs device (`device_rate`, `resampled`), buffer AAudio, underrun, late callback
  di HP nyata. Emulator tidak bisa dipercaya untuk latency.
- Uji 44.1/48/96/192, album campuran rate, DSD64, CUE, MP3.
- Coba USB DAC/Bluetooth seadanya; catat angka jujur. Jangan klaim bit-perfect yang belum terbukti.
- **DoD:** tabel angka di HANDOFF; lampu BIT PERFECT sesuai fakta.

Status: library asli (GUDANG/MUSIC) dipilih per track dan diputar otomatis lewat WebView
devtools; angka lengkap ada di HANDOFF. Ringkasnya:

| Temuan | Hasil |
| --- | --- |
| Device rate | selalu **48000 Hz** (AAudio mixer) |
| Source 48k | `resampled=false`; `bit_perfect=true` saat volume 0 dB (terbukti di 48k/16) |
| Source 44.1-352.8k | `resampled=true`, BIT PERFECT mati (jujur) |
| Underrun PCM/MP3/CUE/mixed | **0** semua rate 44.1k-352.8k |
| Clock terukur | ~48 kHz (jitter ±2 kHz dari 524 sampel) |
| Mixed-rate 44.1k -> 96k | transisi track penuh, tanpa putus |
| DSD64 & DSD128 | ✅ realtime setelah fix `carry` (DSD128: 30.45 s audio / 30 s; ring stabil) |
| Bluetooth output (HP -> PC) | jalan |
| BIT PERFECT saat DSD | mati |

DSD punya dua bug yang diperbaiki di `crates/engine/src/dsd.rs`: (1) header DSF asli tidak
terbaca - chunk size mencakup id+size, body `fmt ` 40 byte, sampling frequency = bit rate DSD;
(2) `Vec::drain(..ch)` dari depan buffer `carry` membuat decode O(n^2) per block. Setelah `carry`
jadi `VecDeque`, DSD64 dan DSD128 main realtime di Redmi (DSD128 30.45 s audio dalam 30 s, ring
stabil). Sisa underrun hanya startup singkat.

### Fase 7 - Packaging & docs (1-2 hari)

- Release keystore (dipegang pemilik project; jangan masuk repo), `apksigner verify`.
- Install APK signed di device bersih; uji upgrade dari versi lama (`versionCode 10101`).
- Upload `AudioFlow_0.1.1_arm64.apk` ke rilis `v0.1.1`; update catatan rilis.
- Regression desktop penuh: fmt, clippy, semua engine test, release build.
- **DoD:** APK terpasang bersih dan HANDOFF berisi status Android + angka + batasan.

Status 7 Des 2026 - **sebagian**:

- Regression desktop: ✅ fmt, clippy, seluruh engine test.
- Release keystore: ✅ dibuat baru (lihat di bawah).
- APK release signed: ✅ `AudioFlow_0.1.1_arm64.apk` (13 MB, v2 signature, cert CN=AudioFlow).
- Upload ke rilis `v0.1.1`: ✅ asset terpasang + catatan rilis diperbarui.
- Install/upgrade di device: ✅ upgrade resmi `10101 -> 10102` berhasil lewat `adb install -r` (signature sama, tanpa uninstall), lalu downgrade kembali ke `10101` dengan `adb install -r -d`. Data aplikasi tetap. Upgrade dari port debug lama `1000` tetap butuh uninstall karena beda signature.
- Smoke test release APK: ✅ di emulator API 36 x86_64, app jalan (UI penuh, `AFSaf registered`,
  engine thread up, tanpa crash). Ini yang membuktikan keep-rules R8 cukup saat runtime.
- R8/proguard: ✅ `SafBridge`, `MediaBridge`, dan `PlaybackService` di-keep utuh. Tanpa aturan ini
  R8 membuang method yang hanya dipanggil dari Rust lewat JNI (`pickTree`, `openFd`, `listTree`,
  `hasPermission`, `onTransport`, `onNowPlaying`), jadi release APK rusak diam-diam walau debug
  jalan. Diverifikasi ulang lewat `apkanalyzer dex packages` pada APK release.

### Release signing (jangan masuk repo)

Keystore release ada di luar repo:

```
~/.android/audioflow-release.jks          # kunci (RSA 4096, alias audioflow, valid s/d 2054)
~/.android/audioflow-release.properties   # password (chmod 600)
SHA-256: F6:B6:FB:33:C1:68:4E:79:9B:B2:78:89:0A:E2:D5:B7:55:A1:55:70:E3:93:75:4A:00:AC:3B:D1:AD:22:7E:D4
```

Gradle membaca lewat env (`AUDIOFLOW_KEYSTORE`, `AUDIOFLOW_STORE_PASSWORD`,
`AUDIOFLOW_KEY_ALIAS`, `AUDIOFLOW_KEY_PASSWORD`), bukan dari file di repo. Untuk build:

```bash
set -a; . ~/.android/audioflow-release.properties; set +a
export AUDIOFLOW_KEYSTORE=$storeFile AUDIOFLOW_STORE_PASSWORD=$storePassword
export AUDIOFLOW_KEY_ALIAS=$keyAlias AUDIOFLOW_KEY_PASSWORD=$keyPassword
cargo tauri android build --apk -t aarch64 --ci
```

**Backup wajib** - kalau keystore hilang, APK baru tidak bisa menimpa instalasi lama:

```bash
tar czf ~/audioflow-release-keystore-$(date +%F).tar.gz \
  -C ~/.android audioflow-release.jks audioflow-release.properties
gpg -c ~/audioflow-release-keystore-*.tar.gz     # passphrase disimpan di password manager
```

Simpan hasil `.gpg` di dua tempat (password manager + drive offline). Jangan pernah commit ke repo.

### Signing di CI (GitHub Actions)

Job `android` di `.github/workflows/ci.yml` menghasilkan APK release signed kalau secrets
tersedia, dan APK debug kalau belum. Empat secrets di Settings -> Secrets and variables -> Actions:

| Secret | Nilai |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64` | isi `audioflow-release.jks` dalam base64 satu baris |
| `ANDROID_STORE_PASSWORD` | `storePassword` |
| `ANDROID_KEY_ALIAS` | `keyAlias` (default `audioflow` kalau kosong) |
| `ANDROID_KEY_PASSWORD` | `keyPassword` |

Membuat base64 (jangan simpan hasilnya di repo):

```bash
# Linux
base64 -w0 ~/.android/audioflow-release.jks > /tmp/audioflow.jks.b64
# macOS
base64 -i ~/.android/audioflow-release.jks | pbcopy
```

Tempel isi itu ke `ANDROID_KEYSTORE_BASE64` (satu baris panjang), lalu isi tiga secret lain dari
`~/.android/audioflow-release.properties`. Hapus file sementara setelahnya.

Verifikasi cert APK sebelum upload - harus sama dengan keystore:

```bash
keytool -list -v -keystore ~/.android/audioflow-release.jks -alias audioflow | grep SHA256
apksigner verify --print-certs AudioFlow_x.y.z_arm64.apk | grep SHA-256
```

Kalau SHA-256-nya beda dari keystore di atas, Android akan menolak menimpa instalasi lama - jangan
upload APK itu.

Setelah secrets diisi: `gh workflow run build --ref main`, unduh artifact
`audioflow-android-installers`, lalu `gh release upload <tag> <apk> --clobber`.

Estimasi total: **13-23 hari kerja**, risiko terbesar di Fase 1 dan 4.

## Matriks uji

| Lingkungan | Dipakai untuk |
| --- | --- |
| Emulator x86_64 API 36 | UI, SAF picker, drawer, alur cepat |
| Device arm64 nyata (Android 12-16) | latency, underrun, layar mati, media key, batterai |
| USB DAC / Bluetooth | seberapa jujur path output-nya |
| Library nyata | FLAC 16/44.1, 24/96, 24/192, album mixed-rate, DSD, CUE, MP3 |
| Desktop (macOS/Linux) | regression gate setiap fase |

## Acceptance criteria 0.1.1 (Android)

1. APK signed terpasang di Android 12+, tanpa izin storage manual (SAF saja).
2. Folder SAF jadi album; gapless antar track; shelf selamat force-close + reboot.
3. Playback tetap jalan saat layar mati/background, dengan notifikasi MediaSession lengkap.
4. Media key headset/Bluetooth mengontrol play/pause/next/prev.
5. Audio focus ditangani (tidak rebutan dengan app lain).
6. **Stereo benar** di HP (L/R tone dan album stereo), termasuk di headset mono.
7. Cover art konsisten antara sleeve dan notifikasi.
8. UI tidak overflow di 360 dp; drawer shelf berfungsi.
9. Lampu BIT PERFECT jujur dan alasannya terdokumentasi.
10. Desktop tidak regresi: fmt, clippy, seluruh engine test hijau.

## Risiko & mitigasi

| Risiko | Dampak | Mitigasi |
| --- | --- | --- |
| Stereo rusak / arsitektur output salah | tinggi | Spike + gerbang go/no-go sebelum UI/service |
| Latency/underrun AAudio | tinggi | Ukur di device nyata, tuning buffer, jangan percaya emulator |
| Foreground service & izin Android 14+ | tinggi | Tipe `mediaPlayback`, deklarasi benar, uji 14/15/16 |
| SAF provider non-seekable | sedang | Deteksi pipe, error jelas |
| Drift Gradle/NDK/JDK | sedang | Pin versi di docs, regenerate scaffold |
| Repo exFAT | sedang | Target internal + wrapper `ln` |
| Scope creep ke JukeFlow | tinggi | Non-goals di dokumen ini |

## Yang masih terbuka (putuskan saat eksekusi)

- Kebijakan audio focus: auto-resume setelah gain, atau tetap paused?
- Universal APK vs split per ABI (sideload lebih sederhana dengan universal).
- Ukuran maksimum artwork notifikasi dan fallback kalau cover tidak ada.
- Apakah APK juga di-upload untuk x86_64 (emulator) selain arm64.

## Langkah pertama saat eksekusi dimulai

```bash
# 1. bereskan blocker environment dulu (lihat "Perbaikan environment sebelum Fase 0")
export CARGO_TARGET_DIR=$HOME/.cache/audioflow-target
# JDK 21 di JAVA_HOME, SDK tools di PATH, wrapper ln, NDK stable, linker cargo

# 2. baseline
git worktree add /tmp/af-android-ref bf1b000^    # referensi bacaan saja
cargo fmt --check && cargo clippy --workspace --all-targets && cargo test -p audioflow-engine
cargo check -p audioflow-engine --target aarch64-linux-android

# 3. baru Fase 1: spike stereo sebelum menyentuh Tauri
```

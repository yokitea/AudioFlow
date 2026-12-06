# Android port plan - AudioFlow 0.1.1

Status: **direncanakan, belum dimulai** (7 Des 2026). Dokumen ini sengaja disimpan di repo supaya
bisa dieksekusi dari mesin mana pun - terutama Linux, yang sudah punya Android SDK/NDK/JDK.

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

### Linux (mesin yang sudah siap - pakai ini dulu)

Dari kerja sebelumnya di Ubuntu 26.04:

- NDK pernah diekstrak ke `$ANDROID_HOME/ndk/android-ndk-r30-beta3`; **pakai NDK stable r28+**
  kalau bisa (dukungan 16 KB page size untuk perangkat/Play modern).
- command-line tools di `$ANDROID_HOME/cmdline-tools/latest`, platform 35/36, build-tools 35/36.
- JDK 21 di `~/.local/jdk/jdk-21.0.13.1+2` (Gradle butuh JDK, bukan JRE).
- Env `ANDROID_HOME`, `ANDROID_SDK_ROOT`, `ANDROID_NDK_HOME`, `NDK_HOME`, `JAVA_HOME` ada di
  `~/.config/environment.d/50-android-ndk.conf` dan `~/.profile`.
- Repo ada di exFAT (`/run/media/scanflow/krupuk/AudioFlow`), jadi:
  - `export CARGO_TARGET_DIR=$HOME/.cache/audioflow-target` (WAJIB, jangan di exFAT);
  - Tauri/Gradle men-symlink `.so` ke `jniLibs`, exFAT tidak bisa symlink - pakai wrapper `ln`
    yang fallback ke `cp` (`/tmp/opencode/bin/ln` di depan PATH).
- `rustup target add aarch64-linux-android x86_64-linux-android`.

### macOS (belum siap)

Di Mac ini belum ada Android SDK/NDK, `JAVA_HOME` kosong dan `java` yang ada baru Java 8.
Kalau mau build Android di Mac nanti: install cmdline-tools, platform 36, build-tools, NDK r28+,
dan JDK 21 dulu. Target `aarch64-linux-android` sendiri sudah terpasang di rustup Mac.

## Arsitektur target

```
crates/engine/            TIDAK berubah (cpal AAudio menangani output Android)
  source.rs               satu-satunya pintu byte; Android memasang opener SAF
crates/app/
  lib.rs                  #[cfg_attr(mobile, tauri::mobile_entry_point)] + mod saf/album_folder/media
  saf.rs                  opener content:// lewat JNI
  album_folder.rs         walker SAF tree -> album/reel (+ cover bytes)
  media.rs                (baru) jembatan Rust <-> Kotlin playback service
  gen/android/            scaffold Tauri + Kotlin: AlbumPlugin, PlaybackService, MainActivity
ui/                       UI yang sama; EXCL disembunyikan di Android; drawer shelf
```

- Output audio lewat **cpal AAudio** (native). Bit-perfect tidak dijamin: AudioFlinger umumnya
  me-resample ke rate device. Lampu BIT PERFECT tetap dibaca dari `PipelineFacts` dan kemungkinan
  besar mati di Android - itu jujur, bukan bug.
- Lifecycle playback ada di **Kotlin foreground service** (tipe `mediaPlayback`), bukan activity.
  Rust tetap pemilik `Player` di engine thread; service menjaga proses hidup dan mengirim transport
  lewat channel/JNI.
- Activity boleh pause/destroy tanpa mematikan stream - ini yang harus dibuktikan.

### Versi

- `Cargo.toml` dan `tauri.conf.json`: tetap `0.1.1`.
- `gen/android/app/build.gradle.kts`: `versionName "0.1.1"`, `versionCode 10101` (skema 1_01_01).
- Nama APK: `AudioFlow_0.1.1_arm64.apk`, di-upload sebagai asset tambahan ke rilis `v0.1.1`.

## Fase eksekusi

### Fase 0 - Toolchain & baseline (0,5-1 hari)

- Pastikan `main` hijau: `cargo fmt --check`, clippy workspace, engine tests.
- Siapkan SDK/NDK/JDK (lihat bagian lingkungan), target Rust, `CARGO_TARGET_DIR`, wrapper `ln`.
- **DoD:** `cargo check -p audioflow-engine --target aarch64-linux-android` hijau dengan backend
  AAudio ter-compile.

### Fase 1 - Spike audio & gerbang stereo (2-4 hari)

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

### Fase 2 - Scaffold Tauri mobile (1-2 hari)

- `crate-type = ["staticlib", "cdylib", "rlib"]`, `#[cfg_attr(mobile, tauri::mobile_entry_point)]`
  di `run()`, menu native digate `#[cfg(desktop)]`, `main.rs` tetap wrapper desktop.
- `cargo tauri android init --ci`, `minSdk 31` di `tauri.conf.json` dan Gradle, icon adaptive.
- **DoD:** APK debug ter-build dan UI deck tampil di emulator.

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

### Fase 5 - UI mobile (1-2 hari)

- Drawer shelf di bawah 700 px (rujukan `09971ca`), uji 360x640, 430x932, tablet, portrait +
  landscape, safe-area notch.
- `EXCL` disembunyikan di Android; `app_info` menampilkan platform `android`.
- Knob volume harus bisa dioperasikan dengan jari.

### Fase 6 - Fidelity & latency (2-3 hari)

- Ukur rate source vs device (`device_rate`, `resampled`), buffer AAudio, underrun, late callback
  di HP nyata. Emulator tidak bisa dipercaya untuk latency.
- Uji 44.1/48/96/192, album campuran rate, DSD64, CUE, MP3.
- Coba USB DAC/Bluetooth seadanya; catat angka jujur. Jangan klaim bit-perfect yang belum terbukti.
- **DoD:** tabel angka di HANDOFF; lampu BIT PERFECT sesuai fakta.

### Fase 7 - Packaging & docs (1-2 hari)

- Release keystore (dipegang pemilik project; jangan masuk repo), `apksigner verify`.
- Install APK signed di device bersih; uji upgrade dari versi lama (`versionCode 10101`).
- Upload `AudioFlow_0.1.1_arm64.apk` ke rilis `v0.1.1`; update catatan rilis.
- Regression desktop penuh: fmt, clippy, semua engine test, release build.
- **DoD:** APK terpasang bersih dan HANDOFF berisi status Android + angka + batasan.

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
git worktree add /tmp/af-android-ref bf1b000^    # referensi bacaan saja
rustup target add aarch64-linux-android x86_64-linux-android
export CARGO_TARGET_DIR=$HOME/.cache/audioflow-target
cargo check -p audioflow-engine --target aarch64-linux-android
# lalu Fase 1: spike stereo sebelum menyentuh Tauri
```

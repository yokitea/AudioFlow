# Plan - Android bit-perfect untuk 0.4.0

Dokumen perencanaan dan status kerja. **M0 (probe) dan M1 (backend AAudio + readback di engine)
sudah selesai**; M2-M5 masih terbuka. Dasar bukti dan sumbernya ada di
`docs/BITPERFECT_ANDROID.md`; plan ini menjabarkannya jadi langkah kerja.

> **Update 27 Des 2026:** `0.3.0` rilis di desktop (mini player, commit `552313f`) tanpa
> milestone Android. Semua milestone di bawah (M2-M5) kini bertarget **0.4.0+**.

## Approach

Bangun lapisan "truth" dulu, bukan janji: minta AAudio mode terbaik yang tersedia, baca balik apa
yang benar-benar didapat, dan hanya nyalakan BIT PERFECT kalau semua bukti cocok. Di Android 14+
tambahkan jalur USB bit-perfect lewat `AudioMixerAttributes`. Di semua langkah, kalau syarat tidak
terpenuhi, kembali ke perilaku stabil sekarang (pin rate device + SRC polyphase). DoP untuk DSD
masuk hanya setelah jalur PCM bit-perfect terbukti dengan DAC fisik.

## Scope

- In:
  - Probe AAudio readback dan pengukuran clock di Redmi 13C, 12S Ultra, Samsung Galaxy A21s.
  - Backend AAudio kecil di engine (FFI langsung, bukan cpal) untuk Android.
  - Readback: sharing mode, performance mode, stream rate, hardware rate, format/channel,
    MMapUsed, device id -> tampil jujur di UI (BIT PERFECT / MIXED / UNKNOWN + alasan).
  - Pemilihan device USB dan integrasi `AudioMixerAttributes` BIT_PERFECT (Android 14+, USB).
  - DoP (DSD over PCM) bila dan hanya bila jalur PCM bit-perfect sudah terbukti.
- Out:
  - Driver USB audio sendiri (UAPP-style) - backlog 0.4+.
  - Native DSD, Bluetooth bit-perfect (tidak mungkin), perubahan apa pun untuk desktop/iOS,
    publikasi rilis 0.4.0 saat plan ini ditulis.

## Milestone dan estimasi

| Milestone | Isi | Estimasi | Status |
| --- | --- | --- | --- |
| M0 | Probe & baseline di 3 device | 1-2 hari | **selesai** |
| M1 | Backend AAudio + readback di engine | 3-5 hari | **selesai** |
| M2 | UI truth states | 2-3 hari | |
| M3 | USB DAC + AudioMixerAttributes | 3-5 hari (butuh DAC) | |
| M4 | DoP (kondisional) | 2-4 hari | |
| M5 | Rilis 0.4.0 | 1 hari | |

Total: sekitar 12-20 hari kerja, tergantung ketersediaan DAC USB.

## Action Items

### M0 - Probe & baseline (selesai 22 Des 2026)

- [x] Buat spike probe AAudio `spikes/aaudio-probe` (Rust cdylib + Activity Kotlin minimal,
      pola sama seperti `spikes/stereo-probe`). Pakai FFI AAudio langsung lewat `ndk`/`ndk-sys`,
      bukan cpal (cpal tidak pernah meminta sharing mode).
- [x] Buka 4 kombinasi untuk tiap rate (44.1, 48, 96, 192): default; EXCLUSIVE; LOW_LATENCY;
      EXCLUSIVE+LOW_LATENCY.
- [x] Catat per kombinasi: requested vs actual sharing mode, performance mode,
      `AAudioStream_getSampleRate`, `AAudioStream_getHardwareSampleRate` (dlsym, API 34+),
      `AAudioStream_getFormat`, `getChannelCount`, `getDeviceId`, `AAudioStream_isMMapUsed`
      (dlsym, API 36), `getFramesPerBurst`, buffer size.
- [x] Mainkan nada 4 detik dan ukur clock callback vs waktu dinding untuk mendeteksi "slow
      motion" (kasus FLAC 192k di Redmi).
- [x] Tambah helper `dlsym` di spike dengan fallback `UNAVAILABLE` supaya aman di minSdk 31.
- [x] Jalankan di Redmi 13C (SDK 33), 12S Ultra (SDK 35), dan Samsung Galaxy A21s (SDK 31).
- [x] Tulis tabel hasil ke `docs/BITPERFECT_ANDROID.md` (bagian "Hasil probe perangkat").
- [x] Tentukan keputusan: apakah EXCLUSIVE MMAP layak dikejar untuk M1 di tiap device.
- [x] **DoD M0:** tabel hasil lengkap di dokumen + keputusan go/no-go tertulis.
  > Hasil: 12S Ultra & Redmi 13C NO-GO (exclusive tidak pernah granted); Galaxy A21s
  > **GO parsial** (EXCLUSIVE MMAP 48 kHz PCM16). Detail: `docs/BITPERFECT_ANDROID.md`.

### M1 - Backend AAudio + readback di engine (selesai 22 Des 2026)

- [x] Tambah dependency Android-only di `crates/engine/Cargo.toml` (`ndk-sys`/`libc`;
      bukan Oboe, supaya tanpa C++ dan mudah diaudit).
      > `libc` sebagai target-specific dep Android; `ndk-sys` tidak dibutuhkan karena semua
      > pemanggilan lewat `extern "C"` + `dlsym` langsung (pola spike).
- [x] Buat `crates/engine/src/aaudio.rs` (cfg Android) berisi wrapper AMAN untuk:
      builder (format, channel, rate, device id, sharing mode, performance mode), stream,
      dan readback (`AaudioReality`).
      > `probe()` (pertanyaan, stream ditutup lagi) + `AaudioStream` (playback nyata:
      open/start/measured_hz/reality/play/pause + Drop yang stop-close-free berurutan).
      Device id tidak di-set eksplisit: AAudio memilih device default, dan readback
      melaporkan `device_id` yang benar-benar dipakai.
- [x] Implementasikan `dlsym` untuk simbol API 34/36 (`getHardwareSampleRate`,
      `getHardwareFormat`, `getHardwareChannelCount`, `isMMapUsed`) dengan fallback aman.
      > `dlopen(libaaudio.so)` + `dlsym` per simbol; yang tidak ada dilaporkan `None`
      (jujur, bukan diam-diam nol).
- [x] Tambah `OutputReality` di `crates/engine/src/model.rs`:
      `requested_rate, stream_rate, hardware_rate, sharing, performance, mmap_used, format,
      channels, device_id, accepted`, semua dengan `#[serde(default)]` agar snapshot lama tetap
      terbaca.
      > Plus enum `Sharing`/`Performance`/`WireFormat`/`OutputState`, `grants_exclusive()`
      (gerbang terima) dan `verdict()` (lampu BIT PERFECT / MIXED / UNKNOWN), field `output`
      di `DeckState`, dan 12 unit test state machine.
- [x] Ubah `crates/engine/src/device.rs`: di Android, buka stream pada **rate source** dengan
      EXCLUSIVE+LOW_LATENCY; terima hanya bila readback lolos (rate sama, MMAP/EXCLUSIVE,
      format/channel tidak dikonversi, clock tidak slow motion).
      > `Plan.exclusive` baru: probe di `plan()` lolos semua gerbang -> plan exclusive di
      rate source (S16 carrier Int16 native temuan M0; sisanya F32). Gerbang slow-motion
      ukurannya di player (300 ms frames-vs-wall-time), bukan di plan.
- [x] Kalau readback gagal: tutup stream, buka lagi dengan perilaku sekarang (pin rate device,
      shared) - tanpa mengubah jalur desktop.
      > Attempt exclusive pakai ring+feeder sendiri; ditolak -> teardown, replan pinned ke
      clock device, jatuh ke jalur shared yang ada. Jalur desktop tidak tersentuh sama sekali
      (semua blok `#[cfg(target_os = "android")]`).
- [x] Pastikan `Plan` tetap membawa alasan SRC (source_rate != device_rate) sehingga
      `PipelineFacts::bit_perfect` tidak pernah bohong.
      > Plan exclusive selalu `source_rate == rate, needs_resample = false`; lampu menilai
      carrier yang benar-benar sampai DAC (`carries_losslessly` baca `plan.sample_format`).
- [x] Unit test: state machine accept/reject dengan readback palsu (exclusive+mmap+rate cocok ->
      diterima; shared -> ditolak; rate beda -> ditolak; hardware rate tidak diketahui -> unknown),
      plus test fallback tidak mengubah perilaku desktop.
      > 12 test di `model.rs` (termasuk mmap `None` toleran dan mmap `false` ditolak);
      fallback struktural: semua kode exclusive cfg-Android, desktop diverifikasi dengan
      `cargo check` + clippy + test suite penuh.
- [x] `cargo fmt --check`, `cargo clippy --target aarch64-linux-android -- -D warnings`,
      `cargo test -p audioflow-engine`.
      > Semuanya hijau (53 lib test + integration; clippy desktop & Android `-D warnings`).
- [x] **DoD M1:** engine memakai jalur exclusive hanya saat terbukti; semua test hijau; build
      desktop tidak berubah perilaku.
  > Hasil: commit `07c25ba`. A21s (satu-satunya GO) akan ambil jalur exclusive saat source
  > 48 kHz + S16; device lain dan source rate lain tetap shared seperti sebelumnya.

### M2 - UI truth states

- [ ] Update `ui/deck.js` (`paintPath`, lampu `lampBit`): tiga status -
      BIT PERFECT (semua syarat), MIXED (ada bukti mixer/konversi), UNKNOWN (API tidak menjawab).
- [ ] Tampilkan alasan singkat di `pathTail` (mis. "mixer 48 kHz", "MMAP tidak tersedia",
      "rate hardware tidak diketahui", "BT codec").
- [ ] Sembunyikan/disable kontrol yang tidak berlaku (mis. EXCL tetap hidden di Android).
- [ ] Update `docs/ANDROID_PORT.md` (matriks parity) dengan baris status output.
- [ ] Screenshot verifikasi di layout HP (Chrome headless 360x800) untuk ketiga status.
- [ ] **DoD M2:** lampu tidak pernah hijau tanpa bukti; alasan selalu terlihat.

### M3 - USB DAC + AudioMixerAttributes (butuh DAC fisik, Android 14+)

- [ ] Tambah `crates/app/gen/android/app/src/main/java/app/audioflow/deck/MixerAttributesBridge.kt`
      di samping `SafBridge.kt`/`MediaBridge.kt`: `getSupportedMixerAttributes(deviceId)`,
      `setPreferredMixerAttributes(...)`, `clearPreferredMixerAttributes()`.
- [ ] Gate `Build.VERSION.SDK_INT >= 34`; deklarasikan `MODIFY_AUDIO_SETTINGS` (normal) di
      manifest Android.
- [ ] Tambah wrapper JNI di Rust (pola `crates/app/src/saf.rs` -> `crates/app/src/mixer.rs`) dan
      command Tauri untuk query/set/clear.
- [ ] UI: tampilkan device USB di selector, aktifkan opsi bit-perfect hanya bila
      `getSupportedMixerAttributes` non-kosong dan BIT_PERFECT didukung; sertakan tombol matikan.
- [ ] Uji di device Android 14+ (12S Ultra dan/atau Galaxy A21s) + USB DAC:
      PCM 44.1/48/96/176.4/192/352.8, cek tidak ada SRC/volume scaling/mixing (readback + clock).
- [ ] Catat angka dan batasan per DAC di `docs/HANDOFF.md`.
- [ ] **DoD M3:** BIT PERFECT hijau hanya pada kombinasi USB DAC + HAL yang mendukung, dengan bukti
      readback; di device lain tetap MIXED/UNKNOWN.

### M4 - DoP (kondisional, hanya bila M3 terbukti)

- [ ] Tambah dukungan format 24-bit (I24/I32) di backend Android; DoP butuh 176,4/352,8 kHz.
- [ ] Implementasikan packing DoP di engine (`crates/engine/src/dop.rs`): marker 0x05/0xFA,
      pasangan 8-bit DSD -> 24-bit PCM, test unit untuk urutan marker dan bit.
- [ ] Integrasikan ke `dsd.rs`/pipeline sebagai mode alternatif saat DAC mendukung DoP.
- [ ] Volume hanya hardware (software volume mematikan DoP); UI menolak menyalakan DoP bila volume
      software aktif.
- [ ] Uji dengan DAC yang mendukung DoP; catat hasil. Kalau tidak ada DAC, tunda.
- [ ] **DoD M4:** DSD tereproduksi via DoP tanpa konversi ke PCM jika dan hanya jika rantai
      bit-perfect; selain itu tetap dikonversi dan lampu mati.

### M5 - Rilis 0.4.0

- [ ] Naikkan versi ke 0.4.0 (Cargo.toml workspace, tauri.conf.json, versionCode Android).
- [ ] Update `docs/HANDOFF.md` + `docs/BITPERFECT_ANDROID.md` dengan hasil akhir.
- [ ] Build APK signed, Linux lokal, Windows via GH Actions, macOS saat Mac tersedia.
- [ ] Buat rilis `v0.4.0` di GitHub dengan semua aset.
- [ ] **DoD M5:** rilis 0.4.0 berisi aset semua platform yang tersedia saat itu.

## Validation

- [ ] `cargo test -p audioflow-engine` (termasuk test baru untuk accept/reject dan DoP).
- [ ] `cargo fmt --check` dan clippy workspace + `--target aarch64-linux-android -D warnings`.
- [ ] Tabel probe 3 device (M0) tercatat di dokumen.
- [ ] Uji manual DAC USB pada Android 14+ (M3/M4) dengan angka di HANDOFF.
- [ ] Render UI ketiga status di 360x800 (headless) sebelum build APK.
- [ ] Upgrade test APK `0.1.2 -> 0.3.0` lewat `adb install -r` (signature sama).

## Risiko & mitigasi

| Risiko | Mitigasi |
| --- | --- |
| AAudio exclusive diam-diam fallback ke shared | Selalu baca balik sharing mode + MMapUsed; jangan percaya request |
| Rate hardware tidak bisa dibaca di API < 34 | Tampilkan UNKNOWN, jangan hijau |
| Vendor HAL beda-beda (Xiaomi vs Samsung) | Probe per device; matriks device di dokumen |
| Bit-perfect mixer attributes tidak didukung vendor | Gate by `getSupportedMixerAttributes`; fallback MIXED |
| DoP rusak karena volume software | Tolak DoP saat volume software aktif |
| Tidak ada DAC fisik saat ini | M3/M4 ditandai blocked sampai DAC tersedia |

## Open Questions

- ~~Apakah AAudio EXCLUSIVE di 12S Ultra/Galaxy A21s benar-benar membuka MMAP~~ **sudah dijawab
  M0**: 12S Ultra tidak pernah granted; Galaxy A21s GO parsial di 48 kHz PCM16 (lihat
  `BITPERFECT_ANDROID.md`).
- Apakah HAL USB Xiaomi/Samsung mendukung `AUDIO_OUTPUT_FLAG_BIT_PERFECT` (butuh USB DAC)?
- Kapan USB DAC tersedia untuk pengujian M3/M4?

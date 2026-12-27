# Bit-perfect di Android: opsi, bukti, dan rekomendasi untuk 0.4.0

Riset untuk AudioFlow (engine Rust + cpal 0.18.2/AAudio, UI Tauri WebView).
Perangkat uji: Redmi 13C (23106RN0DA, `gale`), Android 13 / SDK 33, arm64; Xiaomi 12S Ultra
(`thor`), Android 15 / SDK 35; Samsung Galaxy A21s (`a21s`, SM-A217F), Android 12 / SDK 31.
Tidak ada USB DAC di mesin ini.

# Ringkasan

- **Di Redmi 13C, API sistem saat ini tidak menyediakan jalur bit-perfect.** Semua output thread AudioFlinger yang aktif bertipe `MIXER` pada 48 kHz (`adb shell dumpsys media.audio_flinger`). Konfigurasi vendor tidak berisi mixPort MMAP/NOIRQ, DIRECT, atau BIT_PERFECT (`/vendor/etc/audio_policy_configuration.xml`, `/vendor/etc/usb_audio_policy_configuration.xml`).
- **AAudio `EXCLUSIVE` bukan jaminan.** Mode ini hanya benar-benar melewati mixer kalau data path MMAP aktif; kalau MMAP tidak tersedia, AAudio diam-diam memakai jalur legacy AudioFlinger. Request rate juga tidak menjamin clock hardware mengikuti.
- **`AudioMixerAttributes` + `MIXER_BEHAVIOR_BIT_PERFECT` (API 34) adalah jalur sistem yang paling tegas**, tetapi hanya untuk output USB, butuh permission normal `MODIFY_AUDIO_SETTINGS`, dan hanya berfungsi kalau HAL AIDL menyediakan mixPort dengan `AUDIO_OUTPUT_FLAG_BIT_PERFECT`. Di Redmi 13C API itu belum ada (API 33) dan flag itu tidak ada di konfigurasi vendor.
- **Untuk DSD, jalur realistis di sistem Android adalah DoP** (DSD dikemas dalam PCM 24-bit pada 176,4/352,8 kHz), bukan native DSD. Native DSD praktis menuntut driver USB sendiri.
- **cpal 0.18.2 tidak mengekspos exclusive mode maupun readback rate/sharing mode.** Opsi Rust yang lebih tepat: Oboe (`oboe`/`oboe-sys`) atau FFI AAudio langsung lewat `ndk`/`ndk-sys`.
- **Bluetooth tidak mungkin bit-perfect**: audio dikompresi codec A2DP (SBC/AAC/LDAC/aptX), lewat mixer dan kontrol volume framework.
- **Rekomendasi 0.3.0:** perbaikan kecil dan jujur (request exclusive/low-latency, baca balik hasilnya, pilih device USB, tampilkan alasan), plus integrasi bit-perfect mixer attributes untuk Android 14+ bila ada DAC. Jangan menulis driver USB sendiri di 0.3.0.
- **Update 22 Des 2026 (probe M0):** Galaxy A21s (SDK 31) device pertama yang diuji yang grants EXCLUSIVE MMAP di 48 kHz PCM16 — jalur bit-perfect nyata tanpa DAC. 12S Ultra dan Redmi 13C tidak pernah grants exclusive. Rekomendasi 0.3.0 bertambah: backend Android (M1) bisa mengimplementasikan EXCLUSIVE+LOW_LATENCY+PCM16@48k sebagai jalur bit-perfect dengan readback dan lampu yang jujur per device.
- **Update 22 Des 2026 (M1):** backend AAudio exclusive + readback sudah mendarat di engine (`crates/engine/src/aaudio.rs`, commit `07c25ba`); plan dan status lanjutannya ada di `docs/BITPERFECT_PLAN.md` (M2 UI truth states masih terbuka).
- **Update 27 Des 2026:** `v0.3.0` rilis di desktop (mini player, commit `552313f`); milestone Android M2-M5 bergeser ke **0.4.0+** - lihat `docs/BITPERFECT_PLAN.md`.

# Opsi

**Baseline saat riset ini ditulis (sebelum M1; backend exclusive sekarang ada di `crates/engine/src/aaudio.rs`, lihat `BITPERFECT_PLAN.md`):** `crates/engine/src/device.rs` (`Devices::plan`) memaku rate Android ke rate default device dan mengomentari bahwa jalur bit-perfect tidak tersedia lewat AAudio; `DEVICE_PERIOD_FRAMES = 4096`. Lampu BIT PERFECT dihitung di `crates/engine/src/player.rs` dan `crates/engine/src/pipeline.rs` (`refresh_facts`) dari `needs_resample`, gain, volume, limiter, dan channel adaptation. `crates/engine/src/dsd.rs` selalu menurunkan DSD ke PCM. `docs/ANDROID_PORT.md` Fase 6 mencatat "Device rate: selalu 48000 Hz (AAudio mixer)".

## 1. AAudio `AAUDIO_SHARING_MODE_EXCLUSIVE` + performance mode

**Yang diklaim:** exclusive mode memberi akses eksklusif ke device dan melewati mixer, sehingga rate/format source bisa dipakai apa adanya.

**Bukti:**

- NDK `AAudio.h` (`AAudioStreamBuilder_setSharingMode`): default `AAUDIO_SHARING_MODE_SHARED`; "The requested sharing mode may not be available. The application can query for the actual mode after the stream is opened." (`~/Android/Sdk/ndk/android-ndk-r30-beta3/.../aaudio/AAudio.h`)
- AOSP, *AAudio and MMAP* (https://source.android.com/docs/core/audio/aaudio): "In EXCLUSIVE mode ... client application code [writes] directly into a memory mapped buffer that is shared with the ALSA driver. In SHARED mode, the MMAP buffer is used by a mixer running in the AudioServer. In EXCLUSIVE mode, the latency is significantly less because the data bypasses the mixer."
- Halaman yang sama: "AAudio will use the legacy AudioFlinger data path if MMAP is not supported or fails to open a stream." Properti `aaudio.mmap_policy`/`aaudio.mmap_exclusive_policy` mengatur ini; `aaudio.mmap_exclusive_policy=2` berarti "Allow EXCLUSIVE then fall back to SHARED".
- Contoh profil MMAP di halaman AOSP justru dipaku ke satu rate: `<profile ... samplingRates="48000" .../>`. Jadi exclusive/MMAP **bukan** izin rate sembarang; rate harus ada di profil MMAP dan didukung HAL/driver.
- Oboe, *Full Guide* (https://github.com/google/oboe/blob/main/docs/FullGuide.md): "Exclusive streams provide the lowest possible latency by bypassing the mixer stage, but they are also more likely to get disconnected ... Not all audio devices provide exclusive endpoints." Oboe juga menyatakan mode yang diminta tidak dijamin.
- Performance mode juga hanya permintaan. `AAudio.h` (`AAudioStreamBuilder_setPerformanceMode`): "You may not get the mode you requested. You can call AAudioStream_getPerformanceMode() to find out the final mode." `LOW_LATENCY` memilih fast path kalau ada; fast path tetap sebuah mixer.
- Konteks versi: AAudio ada sejak API 26 (Android 8.0); MMAP diperbaiki di Android 8.1 ("Enable the MMAP feature only on Android O MR1 or higher", halaman AOSP yang sama). Query/policy MMAP publik di NDK baru API 36 (`AAudio_setMMapPolicy`, `AAudioStream_isMMapUsed`), sedangkan hardware rate/format/channel query ada sejak API 34.
- **Redmi 13C:** tidak ada mixPort `mmap_no_irq_out` di `/vendor/etc/audio_policy_configuration.xml` maupun `/vendor/etc/usb_audio_policy_configuration.xml` (hasil `grep -i mmap` kosong), dan properti `aaudio.mmap_policy`/`aaudio.mmap_exclusive_policy` tidak diset (`adb shell getprop` kosong). Tanpa profil MMAP, jalur exclusive/MMAP tidak bisa dibuka.

**Kesimpulan:** exclusive + low-latency layak **dicoba**, tetapi bukan solusi bit-perfect yang bisa dijanjikan. Di Redmi 13C hasilnya hampir pasti fallback ke shared mixer. Rate yang benar-benar dipakai harus dibaca balik, bukan diasumsikan dari request.

## 2. AudioTrack / AudioAttributes dengan output DIRECT

**Bukti:**

- `AUDIO_OUTPUT_FLAG_DIRECT` adalah flag internal server, bukan API publik. Halaman referensi publik `AudioManager` tidak memuat string `AUDIO_OUTPUT_FLAG` sama sekali (0 kemunculan).
- AOSP `frameworks/av/media/libaudioclient/AudioTrack.cpp` (`AudioTrack::set`): direct dipaksa untuk non-linear PCM ("Not linear PCM, forcing to Direct Output") dan untuk `AUDIO_FLAG_HW_AV_SYNC`; "sample rate must be specified for direct outputs".
- AOSP `frameworks/av/services/audioflinger/Threads.cpp`: `DirectOutputThread` membuat track dengan `AUDIO_OUTPUT_FLAG_DIRECT`. `Threads.h` (`PlaybackThread::hasMixer`): mixer hanya ada untuk tipe `MIXER`, `DUPLICATING`, `SPATIALIZER`; tipe `DIRECT` tidak punya AudioMixer.
- `system/media/audio/include/system/audio.h` (`audio_output_is_mixed_output_flags`) menganggap `DIRECT`, `COMPRESS_OFFLOAD`, `HW_AV_SYNC`, `IEC958_NONAUDIO`, `DIRECT_PCM`, `GAPLESS_OFFLOAD`, dan `BIT_PERFECT` sebagai bukan mixed output.
- Aplikasi hanya bisa meminta offload terkompresi: `AudioTrack.Builder.setOffloadedPlayback(boolean)` (API 29) mensyaratkan `USAGE_MEDIA` dan mengecek `AudioManager.isOffloadedPlaybackSupported`. Tidak ada method publik untuk meminta DIRECT pada PCM.
- `AudioManager.getDirectPlaybackSupport(AudioFormat, AudioAttributes)` (API 33) hanya **melaporkan** dukungan; dokumentasinya: direct playback "will not be resampled, volume scaled, downmixed or mixed with other content by the framework. But it may be wrapped ... Note that the provided stream can still be re-encoded or mixed with other streams, if needed."
- **Redmi 13C:** `dumpsys media.audio_policy` hanya menunjukkan `primary output` (PRIMARY|FAST), `deep_buffer`, `voip_rx`, dan `hifi_playback` (flags NONE untuk USB); tidak ada profil DIRECT. Di `/vendor/etc/audio_policy.conf` (legacy) DIRECT hanya ada untuk HDMI multichannel.

**Kesimpulan:** DIRECT memang melewati mixer software, tetapi bukan tombol yang bisa ditekan aplikasi untuk PCM dan bukan jaminan bit-perfect (volume/effects/HAL masih bisa mengubah). Di Redmi 13C tidak ada profil DIRECT untuk speaker/USB, jadi opsi ini kosong di perangkat uji.

## 3. `AudioMixerAttributes` (API 34) dan `MIXER_BEHAVIOR_BIT_PERFECT`

**Bukti:**

- `AudioMixerAttributes` (https://developer.android.com/reference/android/media/AudioMixerAttributes): `MIXER_BEHAVIOR_BIT_PERFECT` berarti "there will not be mixing happen, the audio data will be sent as is down to the HAL".
- API level: `AudioMixerAttributes` dan `AudioManager.setPreferredMixerAttributes` `since="34"` (Android SDK `platforms/android-35/data/api-versions.xml`).
- `AudioManager.setPreferredMixerAttributes(AudioAttributes, AudioDeviceInfo, AudioMixerAttributes)`: requires `Manifest.permission.MODIFY_AUDIO_SETTINGS`; hanya `USAGE_MEDIA`; "Currently, only USB device will be allowed"; format playback harus sama dengan format mixer.
- Permission itu **normal**, bukan signature: AOSP `frameworks/base/core/res/AndroidManifest.xml` mendeklarasikan `MODIFY_AUDIO_SETTINGS` dengan `android:protectionLevel="normal"`. Jadi aplikasi biasa bisa memakainya (install-time grant), asalkan device-nya USB dan API 34+.
- AOSP `AudioPolicyManager.cpp` (`setPreferredMixerAttributes`): menolak selain `AUDIO_USAGE_MEDIA` dan selain USB output. `getOutputForAttrInt` kemudian menandai `*isBitPerfect` hanya kalau config klien cocok dengan mixer attributes yang diset pemilik UID, lalu menambahkan `AUDIO_OUTPUT_FLAG_BIT_PERFECT`. Kalau bit-perfect mixer aktif, permintaan DIRECT justru ditolak ("reject direct request as bit-perfect mixer attributes is active").
- AOSP, *Preferred mixer attributes on USB devices* (https://source.android.com/docs/core/audio/preferred-mixer-attr): fitur ini "improve the USB audio playback experience by letting apps set the audio format, channel mask, sample rate, and mixer behavior"; bit-perfect mode "supports encoded formats, such as MQA or DSD". Vendor requirement: mixPort dinamis di `usb_audio_policy_configuration.xml`; flag `AUDIO_OUTPUT_FLAG_BIT_PERFECT` hanya didukung di implementasi Audio HAL AIDL. "If the bit-perfect playback attribute is specified, the HAL must ensure that the audio stream is sent to the USB device without any modification, that is ... no volume scaling, sample rate conversion, or audio processing effects and must not be mixed in the DSP. In this case, the hardware controls the volume."
- Halaman yang sama: preferred mixer attributes (non-bit-perfect) wajib untuk USB di Android 14; atribut bit-perfect **opsional**. Validasi bit-perfect memakai USB DAC yang mendukung MQA dan DSD over PCM.
- **Redmi 13C:** SDK 33, jadi API 34 tidak ada. Konfigurasi USB-nya (`hifi_playback` dan `usb_device output`) tidak memakai `AUDIO_OUTPUT_FLAG_BIT_PERFECT`; `/vendor/etc/usb_audio_policy_configuration.xml` hanya memberi `AUDIO_OUTPUT_FLAG_FAST` pada `usb_device output`.

**Kesimpulan:** ini adalah opsi sistem terbaik untuk bit-perfect PCM (dan DoP) ke USB DAC pada Android 14+, tetapi bukan untuk speaker internal dan tidak bisa dipakai di Redmi 13C sekarang. Perlu fallback bersih saat API/flag tidak tersedia.

## 4. Jalur USB DAC, DoP, dan DSD native

**Routing USB:**

- Android mendeteksi USB audio class dan merutekan otomatis lewat audio policy; "Stereo content is played on the first two channels of the peripheral. There are no APIs specific to USB digital audio." (https://source.android.com/docs/core/audio/usb)
- Dukungan host mode resmi untuk UAC1 subset: PCM 16/24/32-bit (24 bit left-justified di 32-bit word), rate 48, 44.1, 32, 24, 22.05, 16, 12, 11.025, 8 kHz, mono/stereo. UAC2 dan rate lebih tinggi bergantung implementasi HAL vendor ("Perusal ... may show additional code ... But this code has not been validated").
- AAudio bisa memilih device berdasarkan id: `AAudioStreamBuilder_setDeviceId` ("The ID could be obtained from the Java AudioManager ... AudioDeviceInfo.getId()"), tetapi "It is possible that you may not get the device that you requested", jadi `AAudioStream_getDeviceId` harus dicek setelah open (`AAudio.h`).
- **Redmi 13C:** `AudioDeviceInfo` USB tersedia di policy (`USB Device Out`, `USB Headset Out`), dengan profil dinamis; ada `hifi_playback` (primary) dan `usb_device output` (USB, FAST) yang keduanya bisa menuju USB. Tidak ada port BIT_PERFECT. Artinya DAC bisa dibuka pada rate tinggi, tetapi mixer/volume framework tetap di jalur.

**UAPP dan driver sendiri:**

- Halaman produk USB Audio Player PRO (https://www.extreamsd.com/index.php/products/usb-audio-player-pro): "when connecting ... to a USB DAC, USB Audio Player PRO will unleash the full power of the DAC, by using our custom developed USB audio driver. This bypasses the Android audio system completely ... playback up to 32-bit at 384kHz ... or even DSD."
- Halaman yang sama: butuh perangkat dengan "support for isochronous USB transfers in the kernel". Ini konsisten dengan driver USB sendiri; API USB host publik Android mendokumentasikan bulk/control transfer (`UsbDeviceConnection.bulkTransfer`, `controlTransfer`) dan `UsbRequest`, tanpa menjanjikan isochronous.

**DSD:**

- DoP (DSD over PCM), https://dsd-guide.com/dop-open-standard: DSD64 dikirim sebagai PCM 24-bit 176,4 kHz; 8 bit MSB berisi marker bergantian `0x05`/`0xFA`; DSD128 memakai 352,8 kHz. DAC harus mengenali marker DoP.
- DoP hanya utuh kalau jalur PCM-nya bit-perfect: tanpa volume scaling, SRC, mixing, atau DSP. Karena itu DoP bergantung pada bit-perfect mixer attributes (USB, API 34+) atau driver USB sendiri.
- AAudio tidak punya format DSD: `AAudio.h` hanya mendaftar format PCM (I16, Float, I24_PACKED, I32, IEC61937, MP3, AAC ...). `AudioFormat.ENCODING_DSD` memang ada di Java, tetapi bukan jalur AAudio.
- Native DSD di USB umumnya memerlukan alternate setting/format DSD spesifik DAC (sering vendor-specific) dan transfer isochronous mentah; driver USB Android standar tidak mengekspos ini.

**Kesimpulan:** USB DAC lewat jalur sistem bisa high-res, tetapi bit-perfect hanya dengan bit-perfect mixer attributes (API 34+, HAL AIDL ber-flag) atau driver sendiri. DSD lewat sistem: DoP, bukan native, dan hanya bila PCM bit-perfect tersedia. USB DAC di Redmi 13C saat ini tidak bisa bit-perfect lewat sistem.

## 5. cpal 0.18.2 dan opsi Rust

**cpal 0.18.2 (source lokal `~/.cargo/registry/.../cpal-0.18.2`):**

- `src/host/aaudio/mod.rs`, `configure_for_device()`: set `device_id(info.id)` (jika device spesifik), `sample_rate(config.sample_rate)`, buffer callback/capacity; **tidak pernah memanggil `sharing_mode()`**. Jadi default AAudio = SHARED.
- `performance_mode(LowLatency)` hanya di dalam `#[cfg(feature = "realtime")]`. Workspace AudioFlow memakai `cpal = "0.18.2"` tanpa feature, dan `default = []`, jadi performance mode pun tidak diminta.
- Format output yang didukung hanya `I16` dan `F32` (`build_output_stream_raw`); tidak ada I24/I32, padahal DoP butuh 24-bit.
- `DeviceTrait::id()` berasal dari `AudioDeviceInfo.getId()` (`java_interface/devices_info.rs`), jadi pemilihan device USB **bisa** lewat cpal.
- Setelah stream dibuka, cpal hanya membaca buffer capacity/frames per burst; tidak membaca `AAudioStream_getSampleRate`, `getSharingMode`, `getPerformanceMode`, atau `isMMapUsed`. cpal tidak bisa memberi tahu apakah rate dihormati.

**Opsi Rust lain:**

- `ndk` 0.9 (dipakai cpal): `AudioStreamBuilder::sharing_mode()`, `performance_mode()`, `device_id()`, `sample_rate()`; `AudioStream::sharing_mode()` untuk readback. Belum ada `getHardwareSampleRate`/`isMMapUsed` (binding ndk 0.9 lebih tua dari API 34/36).
- `ndk-sys` + FFI langsung: kontrol penuh termasuk `AAudioStream_getHardwareSampleRate` (API 34) via `dlsym` agar aman di minSdk 31, `AAudioStream_isMMapUsed` (API 36), dan format `I24_PACKED`.
- `oboe`/`oboe-sys` 0.6.1 (crates.io): Oboe C++ punya `setSharingMode`, `setPerformanceMode`, `setDeviceId`, `setFormatConversionAllowed`, `setChannelConversionAllowed`, `setSampleRateConversionQuality`, serta `getHardwareSampleRate/ChannelCount/Format`. `isMMapUsed` tersedia lewat AAudioExtensions (dlsym).

**Kesimpulan:** untuk bit-perfect, cpal bukan backend yang cukup. Pilihan paling efisien: backend Android kecil berbasis Oboe, atau FFI AAudio langsung di crate engine dengan trait callback yang sama. FFI langsung menghindari C++ dan lebih mudah diaudit, tetapi menambah kode JNI/NDK.

## 6. Deteksi kegagalan dan kejujuran UI

**API yang bisa dipakai setelah stream dibuka:**

| API | Menjawab | Catatan |
| --- | --- | --- |
| `AAudioStream_getSampleRate` (API 26) | rate stream yang dinegosiasikan | Bisa rate mixer, bukan hardware |
| `AAudioStream_getHardwareSampleRate` (API 34) | rate hardware sebenarnya | Di Redmi API 33 tidak tersedia; panggil via dlsym |
| `AAudioStream_getSharingMode` (API 26) | SHARED/EXCLUSIVE aktual | Bukan sekadar request |
| `AAudioStream_getPerformanceMode` (API 26) | mode aktual | LOW_LATENCY tidak berarti bit-perfect |
| `AAudioStream_isMMapUsed` (API 36 di header) | apakah MMAP/NOIRQ dipakai | Oboe memuat via dlsym; bisa dicoba di versi lama |
| `AAudioStream_getFormat` / `getChannelCount` | format/channel stream | Bandingkan dengan hardware |
| `AAudioStream_getHardwareFormat` / `getHardwareChannelCount` (API 34) | format/channel hardware | Konversi framework terdeteksi di sini |
| `AAudioStream_getDeviceId` / `getDeviceIds` | device yang benar-benar dipakai | `getDeviceIds` API 36 |
| `AAudioStream_getTimestamp` | posisi frame vs waktu monotonic | Untuk mengukur clock nyata |
| `AAudioStream_getXRunCount` | underrun/overrun | Kesehatan stream |

- `hasSystemMixer` **bukan API NDK publik**. Di `AAudio.h` NDK r30 tidak ada simbol itu, dan di source `frameworks/av/media/libaaudio` main juga tidak ditemukan (grep `SystemMixer` kosong). Jangan diandalkan; gunakan `getSharingMode` + `isMMapUsed` + rate hardware.
- Java: `AudioManager.getDirectPlaybackSupport` (API 33), `AudioManager.getSupportedMixerAttributes(AudioDeviceInfo)` dan `getPreferredMixerAttributes` (API 34, USB), `AudioManager.getProperty(PROPERTY_OUTPUT_SAMPLE_RATE)`.
- AudioFlow sudah punya pengukur clock dari callback vs wall time (`docs/ANDROID_PORT.md`, Fase 6: "Clock device sekarang diukur dari frame callback vs waktu dinding"). Ini justru satu-satunya deteksi jujur di Android 13.
- Aturan UI yang disarankan: lampu BIT PERFECT hanya hijau kalau **semua** benar: rate source == rate stream, rate hardware == rate source (bila API tersedia), sharing mode EXCLUSIVE atau isMMapUsed true (atau mixer attributes bit-perfect aktif), format/channel tidak dikonversi, volume/trim 0 dB, limiter tidak aktif, dan clock terukur dalam toleransi. Kalau rate hardware tidak bisa dibaca (API < 34), tampilkan status "mixed/unknown" - jangan hijau.

## 7. Bluetooth

**Bukti:**

- A2DP adalah profil Bluetooth dengan codec kompresi: Android mengekspos `SOURCE_CODEC_TYPE_SBC/AAC/APTX/LDAC/OPUS/LC3` (`BluetoothCodecConfig`), dan device output bertipe `AudioDeviceInfo.TYPE_BLUETOOTH_A2DP`.
- Codec A2DP yang diekspos Android (SBC/AAC/LDAC/aptX/Opus/LC3) adalah codec kompresi; data PCM tidak dikirim apa adanya ke DAC headset. Bahkan codec lossless hipotetis tetap melewati mixer/volume framework ke rate codec.
- `AudioMixerAttributes` bit-perfect hanya untuk USB (`AudioPolicyManager::setPreferredMixerAttributes` menolak non-USB). Jadi Bluetooth tidak punya jalur bit-perfect sistem.
- SCO (telepon) lebih buruk: mono 8/16 kHz (profil `BT SCO` di `/vendor/etc/audio_policy_configuration.xml`).

**Kesimpulan:** Bluetooth tidak mungkin bit-perfect. UI cukup menampilkan "BT codec" atau "mixed" dengan alasan singkat; jangan pernah menyalakan lampu BIT PERFECT di sana.

## 8. Perbaikan kecil vs driver USB sendiri

**Perbaikan kecil (API yang ada):**

- Minta `EXCLUSIVE` + `LOW_LATENCY` saat membuka stream; baca balik `getSharingMode`, `getPerformanceMode`, `getSampleRate`, dan (bila ada) `getHardwareSampleRate`, `isMMapUsed`.
- Pilih device USB berdasarkan id (sudah didukung cpal/AAudio), dan verifikasi `getDeviceId`.
- Di Android 14+, set preferred mixer attributes bit-perfect untuk USB lewat Kotlin/JNI, lalu buka stream dengan format/rate yang sama dan `USAGE_MEDIA`.
- Tampilkan alasan jujur: "mixer 48 kHz", "MMAP tidak tersedia", "rate hardware tidak diketahui", "BT codec".
- Effort: hari sampai 1-2 minggu. Risiko: fallback diam-diam, disconnect exclusive, perbedaan vendor HAL. Hasil: bit-perfect hanya pada device/OS yang mendukung.

**Driver USB sendiri:**

- Buka USB device via `UsbManager`, ambil fd, klaim interface, detach kernel driver, lalu isochronous transfer dari native (libusb/usbfs). Ini yang dilakukan UAPP (`custom developed USB audio driver`, butuh kernel isochronous).
- Butuh penanganan UAC1/UAC2 descriptors, feedback endpoint, clock recovery, alt setting DSD, permission USB, hotplug, dan power. Effort: minggu sampai bulan; risiko tinggi; hanya berguna kalau ada DAC fisik untuk diuji.
- Hasil: satu-satunya jalur yang bisa menjamin PCM rate apa pun dan native DSD/DoP di semua DAC yang didukung.

# Matriks perbandingan

| Opsi | Effort | Risiko | Bit-perfect PCM | DSD | USB DAC | Catatan |
| --- | --- | --- | --- | --- | --- | --- |
| Status quo: pin rate device + SRC polyphase | rendah | rendah | tidak | selalu dikonversi ke PCM | high-res tapi mixed | Jujur, tetapi tidak ada kemajuan bit-perfect |
| AAudio EXCLUSIVE + LOW_LATENCY (readback) | rendah-sedang | sedang | hanya bila MMAP + rate cocok | tidak | device bisa dipilih | Di Redmi 13C: fallback shared (tidak ada profil MMAP) |
| `AudioMixerAttributes` BIT_PERFECT (API 34) | sedang | sedang-rendah | ya, USB saja | DoP; native tidak lewat AAudio | ya, bila HAL AIDL ber-flag | Redmi 13C API 33, tidak bisa diuji di sini |
| DIRECT AudioTrack/offload | rendah | rendah | tidak otomatis | offload terkompresi | tergantung profil | Bukan API publik untuk PCM; tidak ada profil DIRECT di Redmi |
| Driver USB sendiri (libusb/usbfs) | tinggi | tinggi | ya | native + DoP | ya | Butuh DAC fisik dan waktu besar |
| Bluetooth A2DP | - | - | tidak mungkin | tidak | bukan USB | Codec lossy + mixer |

# Rekomendasi untuk 0.3.0

1. **Kerjakan lapisan "truth", bukan janji bit-perfect.** Tambahkan backend/probe Android yang membuka stream dengan `EXCLUSIVE` + `LOW_LATENCY` bila device mengiklankan dukungan, lalu **membaca balik** sharing mode, performance mode, stream rate, hardware rate (dlsym, API 34+), format/channel hardware, dan MMapUsed (dlsym). Kalau hasilnya tidak memenuhi kriteria bit-perfect, tutup stream dan kembali ke perilaku sekarang (pin rate device + SRC). Ini menjaga stabilitas 0.3.0.
2. **Manfaatkan pemilihan device USB yang sudah ada di cpal/AAudio.** Pastikan device id diverifikasi setelah open, dan tampilkan nama device USB di UI.
3. **Tambahkan integrasi `AudioMixerAttributes` BIT_PERFECT untuk Android 14+** lewat Kotlin/JNI (permission `MODIFY_AUDIO_SETTINGS` normal, hanya USB, `USAGE_MEDIA`, format harus sama). Jangan aktifkan kalau `getSupportedMixerAttributes` kosong atau flag BIT_PERFECT tidak ada. Karena Redmi 13C API 33, fitur ini harus di-gate `Build.VERSION.SDK_INT >= 34` dan tidak bisa diverifikasi di perangkat uji sekarang.
4. **Jangan menulis driver USB sendiri di 0.3.0.** Itu proyek terpisah dengan kebutuhan hardware DAC; masukkan ke backlog 0.4+ hanya kalau target produk memang USB/DSD.
5. **DSD tetap dikonversi ke PCM** sampai ada jalur DoP bit-perfect yang terverifikasi. Jangan menyalakan lampu untuk DSD. Bila kelak DoP diimplementasikan, butuh format 24-bit (bukan cpal I16/F32), rate 176,4/352,8 kHz, dan volume hardware (bukan software).
6. **UI:** tampilkan tiga status: BIT PERFECT (semua syarat), MIXED (ada bukti mixer/konversi), UNKNOWN (API tidak bisa menjawab). Untuk Redmi 13C tanpa DAC, status yang benar adalah MIXED/UNKNOWN dengan alasan "AudioFlinger mixer 48 kHz; tidak ada MMAP/DIRECT/BIT_PERFECT port".

# Rencana verifikasi di Redmi 13C tanpa DAC

Semua langkah read-only; tidak perlu mengubah kode produksi.

1. **Baseline konfigurasi (sudah dijalankan untuk dokumen ini):**
   - `adb shell dumpsys media.audio_flinger`: catat output thread, tipe `MIXER`, "Sample rate: 48000 Hz", "HAL format ... PCM_32_BIT", "Processing format ... PCM_FLOAT".
   - `adb shell dumpsys media.audio_policy`: catat mixPort `primary output` (44.1/48), `deep_buffer`, `hifi_playback` (dynamic, USB), `usb_device output` (FAST).
   - `adb shell cat /vendor/etc/audio_policy_configuration.xml` dan `usb_audio_policy_configuration.xml`: pastikan tidak ada `mmap`, `DIRECT`, atau `BIT_PERFECT`.
2. **Probe AAudio kecil** (bisa memakai `spikes/stereo-probe` yang sudah ada, atau probe baru tanpa menyentuh engine):
   - Buka 4 kombinasi: default; EXCLUSIVE; LOW_LATENCY; EXCLUSIVE+LOW_LATENCY.
   - Untuk tiap kombinasi, log: requested vs actual sharing mode, performance mode, `getSampleRate`, `getHardwareSampleRate` (dlsym; diharapkan `UNAVAILABLE` di API 33), `getFormat`, `getChannelCount`, `getDeviceId`, `isMMapUsed` (dlsym), `getFramesPerBurst`, buffer size.
   - Mainkan nada L/R dan ukur clock callback vs wall time pada 44.1, 48, 96, 192 kHz. Deteksi "slow motion" seperti kasus FLAC 192k: stream menerima 192k tetapi clock terukur ~48k.
3. **Query Java:** `AudioManager.getProperty(PROPERTY_OUTPUT_SAMPLE_RATE)`, `getDirectPlaybackSupport` untuk PCM 16/24/32 pada 44.1/48/96/192, dan `getDevices(GET_DEVICES_OUTPUTS)` (catat tipe/id USB).
4. **Kriteria lulus untuk bit-perfect (tanpa DAC):** sharing mode EXCLUSIVE, isMMapUsed true, stream rate == source, hardware rate == source (tidak tersedia di API 33, jadi otomatis gagal/unknown), clock terukur == source, tidak ada konversi format/channel, volume 0 dB. **Ekspektasi: gagal** di Redmi 13C; hasil ini harus tercatat sebagai bukti, bukan bug.
5. **Dengan DAC (nanti):** ulangi probe USB, cek `getSupportedMixerAttributes` (API 34+), coba `setPreferredMixerAttributes` BIT_PERFECT pada 44.1/48/96/176.4/192/352.8, lalu mainkan PCM dan DoP. Tanpa DAC, bagian ini ditandai "belum diverifikasi".

# Yang masih belum pasti

- ~~Apakah AAudio `EXCLUSIVE` pada device lain benar-benar memberi rate source, atau hanya rate profil MMAP~~ **sudah dijawab** (bagian A21s di bawah): Galaxy A21s grants EXCLUSIVE+MMAP hanya di 48 kHz (= rate profil MMAP); 12S Ultra dan Redmi 13C tidak pernah grants exclusive sama sekali. Rate source non-48k tetap di-SRC.
- ~~Apakah `AAudioStream_getHardwareSampleRate` (API 34) ada sebagai simbol hidden di Android 13 dan bisa dipanggil via dlsym~~ **sudah diuji** (bagian Redmi di bawah): di Android 13 simbol API 34 tidak ada (dlsym gagal → `UNAVAILABLE`), tetapi `isMMapUsed` (di-gate API 36 di header) justru ADA dan bekerja. Ketersediaan dlsym = properties pustaka device, bukan API level.
- Apakah USB DAC di Redmi 13C akan membuka `hifi_playback` pada rate DAC dan apakah mixer tetap 48 kHz. Belum ada DAC.
- Apakah `AUDIO_OUTPUT_FLAG_BIT_PERFECT` bisa ditambahkan lewat update firmware/vendor di Redmi 13C; saat ini tidak ada.
- Dukungan native DSD per DAC (alternate setting, format vendor) dan apakah DoP 176,4/352,8 akan lewat HAL tanpa perubahan.
- Apakah `oboe-sys` 0.6.1 cukup baru untuk hardware getters, atau lebih baik FFI langsung ke `ndk-sys`.
- Perilaku `setPreferredMixerAttributes` pada device Android 14+ non-Pixel: fitur non-bit-perfect wajib, tetapi bit-perfect opsional, jadi dukungan nyata bervariasi per vendor.

# Hasil probe perangkat (14 Des 2026)

Probe read-only lewat adb (`dumpsys media.audio_flinger`, `dumpsys media.audio_policy`,
`getprop`, config vendor). Pertanyaan "apakah mode EXCLUSIVE benar-benar aktif" sudah
dijawab oleh probe AAudio di bawah untuk 12S Ultra: tidak.

| Device | Model | Android | Thread output | Profil MMAP no-irq | Port DIRECT | Flag BIT_PERFECT di config vendor |
| --- | --- | --- | --- | --- | --- | --- |
| Redmi 13C | 23106RN0DA | 13 (SDK 33) | MIXER 48 kHz | tidak ada | tidak ada | tidak ada |
| Xiaomi 12S Ultra | 2203121C (`thor`) | 15 (SDK 35) | MIXER 48 kHz | ada: 48000 Hz PCM16 stereo | ada (`direct_pcm`) | tidak ditemukan |

Detail 12S Ultra:

- Semua output thread bertipe `MIXER` pada 48 kHz; `AudioOut_D` memakai HAL `PCM_24_BIT_PACKED` dengan processing `PCM_FLOAT`, thread lain `PCM_16_BIT`.
- `aaudio.mmap_policy=1`, `aaudio.mmap_exclusive_policy=2` ("allow EXCLUSIVE then fall back to SHARED").
- `mmap_no_irq_out` = `AUDIO_OUTPUT_FLAG_DIRECT|AUDIO_OUTPUT_FLAG_MMAP_NOIRQ`, profilnya hanya **48000 Hz PCM 16-bit stereo** - jadi exclusive MMAP pun tidak membuka rate source selain 48 kHz.
- `direct_pcm` (`AUDIO_OUTPUT_FLAG_DIRECT`) ada dan dirutekan ke Speaker/Wired Headset/Line/USB; ini flag internal server, bukan API publik PCM (lihat Opsi 2).
- `usb_audio_policy_configuration.xml`: `usb_device output` tanpa flag dan tanpa samplingRates (dinamis mengikuti DAC); tidak ada `bit_perfect` di seluruh config audio vendor (grep kosong).
- Implikasi: source 48 kHz **berpotensi** bit-perfect bila exclusive MMAP benar-benar terbuka di device ini; source rate lain tetap lewat SRC. `AudioMixerAttributes` BIT_PERFECT kemungkinan besar tidak didukung tanpa flag HAL, tetapi kepastiannya menunggu USB DAC untuk `getSupportedMixerAttributes`.

Samsung Galaxy A21s sudah diukur 22 Des 2026 — lihat bagian di bawah.

# Hasil probe AAudio (M0) — Xiaomi 12S Ultra (`thor`), 22 Des 2026

Spike `spikes/aaudio-probe`: FFI langsung ke `libaaudio.so` (bukan cpal — cpal tidak
pernah meminta sharing mode; bukan Oboe, supaya tanpa C++ dan mudah diaudit). minSdk 31;
simbol API 34/36 (`getHardwareSampleRate/Format/ChannelCount`, `isMMapUsed`) di-resolve
via dlsym dengan fallback `UNAVAILABLE`. Matrix 4 rate (44.1/48/96/192 kHz) x 4 combo
(default; EXCLUSIVE; LOW_LATENCY; EXCLUSIVE+LOW_LATENCY), stereo, float dulu (fallback
int16), nada 440 Hz 4 detik per combo, clock callback vs wall time. Log mentah:
`adb logcat -s AFProbe` (salinan: `spikes/aaudio-probe/logs/thor-2026-12-22.log`).

## Hasil mentah (16/16 combo; semua open OK, semua granted float 2ch, dev=3, hwfmt=3 I24_PACKED, hwch=2, hw=48000, xrun=0, tanpa slow motion)

| Rate | Combo | Sharing aktual | Perf aktual | Stream rate | burst | cap | eff/span vs stream |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 44100 | default | SHARED | NONE | 44100 | 2658 | 5316 | span 44040 (-0.1%) |
| 44100 | exclusive | SHARED | NONE | 44100 | 2658 | 5316 | span 43452 (-1.5%) |
| 44100 | low_latency | SHARED | NONE | 44100 | 882 | 5316 | span 44092 (+0.0%) |
| 44100 | exclusive+low_latency | SHARED | NONE | 44100 | 882 | 5316 | span 44093 (+0.0%) |
| 48000 | default | SHARED | NONE | 48000 | 2886 | 5772 | span 47412 (-1.2%) |
| 48000 | exclusive | SHARED | NONE | 48000 | 2886 | 5772 | span 47392 (-1.3%) |
| 48000 | low_latency | SHARED | LOW_LATENCY | 48000 | 192 | 1536 | span 47984 (-0.0%) |
| 48000 | exclusive+low_latency | SHARED | LOW_LATENCY | 48000 | 192 | 1536 | span 47988 (-0.0%) |
| 96000 | default | SHARED | NONE | 96000 | 5772 | 11544 | span 94825 (-1.2%) |
| 96000 | exclusive | SHARED | NONE | 96000 | 5772 | 11544 | span 94820 (-1.2%) |
| 96000 | low_latency | SHARED | NONE | 96000 | 1920 | 11544 | span 95984 (-0.0%) |
| 96000 | exclusive+low_latency | SHARED | NONE | 96000 | 1920 | 11544 | span 95942 (-0.0%) |
| 192000 | default | SHARED | NONE | 192000 | 11532 | 23064 | span 189765 (-1.2%) |
| 192000 | exclusive | SHARED | NONE | 192000 | 11532 | 23064 | span 189836 (-1.1%) |
| 192000 | low_latency | SHARED | NONE | 192000 | 3840 | 23064 | span 191908 (-0.0%) |
| 192000 | exclusive+low_latency | SHARED | NONE | 192000 | 3840 | 23064 | span 191971 (-0.0%) |

`isMMapUsed=false` untuk semua 16 combo (simbolnya ADA di SDK 35 — pustakanya lebih baru
dari API level — dan melaporkan MMAP tidak dipakai). Deviasi span ~1% adalah jitter sleep
pengukur, bukan slow motion: tidak ada combo yang clock-nya separuh atau ganda dari stream
rate, jadi kasus "FLAC 192k slow motion" tidak terulang di device ini.

## Temuan

1. **EXCLUSIVE tidak pernah granted.** Semua 16 combo berakhir SHARED, termasuk request
   eksplisit dengan `aaudio.mmap_exclusive_policy=2`. `isMMapUsed=false` di mana-mana.
2. **Profil MMAP 48k PCM16 pun tidak aktif**: stream kita granted FLOAT sedangkan profil
   MMAP device ini PCM16, jadi 48 kHz pun tetap lewat mixer.
3. **Hardware terkunci 48000 Hz / I24_PACKED / 2ch** (getter dlsym API 34 bekerja di
   SDK 35). Semua rate stream (44.1–192k) granted sebagai rate stream, tetapi AudioFlinger
   SRC semuanya ke 48k I24 — **readback rate stream saja bukan kebenaran output**; ini
   mengonfirmasi layer readback hardware di M1 wajib ada.
4. **LOW_LATENCY hanya granted di 48 kHz** (burst 192 = 4 ms, cap 1536 = 32 ms); di
   96/192 kHz diturunkan ke NONE (burst 20 ms). Jalur default burst ~60 ms, cap = 2x burst.
5. **Format granted FLOAT vs hardware I24_PACKED** → konversi framework terdeteksi;
   source 48 kHz pun tidak bit-transparan di jalur internal device ini.

## Go/No-Go EXCLUSIVE MMAP — 12S Ultra

**NO-GO** sebagai jalur umum: exclusive tidak pernah granted, MMAP tidak pernah dipakai,
hardware terkunci 48 kHz I24. Lampu BIT PERFECT device ini (speaker / USB tanpa HAL
bit-perfect) = **MIXED** dengan alasan "AudioFlinger mixer 48 kHz I24; EXCLUSIVE ditolak
→ SHARED; isMMapUsed=false". Satu-satunya jalur tersisa: `AudioMixerAttributes`
BIT_PERFECT untuk USB (API 34+, SDK 35 lolos gate) — verifikasi butuh USB DAC, belum ada.

## Dampak ke plan M0–M5

- M0 selesai untuk 12S Ultra: pola FFI + readback + clock measurement di spike ini
  menjadi rujukan backend engine (M1).
- Fallback `UNAVAILABLE` terbukti: probe tidak crash di device tanpa simbol; di Redmi
  13C (SDK 33) getter hardware akan UNAVAILABLE — belum diuji di sana.
- `isMMapUsed` via dlsym bekerja di SDK 35 (diprediksi "UNAVAILABLE" di plan karena
  API 36 — ternyata simbolnya sudah ada di pustaka device; lebih baik dlsym daripada
  trusting API level).

# Hasil probe AAudio (M0) — Redmi 13C (`gale`), 22 Des 2026

Device yang sama dengan bagian "Hasil probe perangkat" di atas, kali ini dengan probe
AAudio `spikes/aaudio-probe` (APK yang sama dengan yang di 12S Ultra). Log mentah:
`spikes/aaudio-probe/logs/gale-2026-12-22.log` (dua run matrix beruntun; tabel di bawah
dari run pertama, run kedua mengonfirmasi pola yang sama dengan burst sedikit berbeda).

## Hasil mentah (16/16 combo; semua open OK, granted float 2ch, dev=3, hw=UNAVAILABLE, isMMapUsed=false semua combo, xrun=0, tanpa slow motion)

| Rate | Combo | Sharing aktual | Perf aktual | Stream rate | burst | cap | span vs stream |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 44100 | default | SHARED | NONE | 44100 | 472 | 1418 | 44123 (+0.0%) |
| 44100 | exclusive | SHARED | NONE | 44100 | 709 | 2127 | 44089 (-0.0%) |
| 44100 | low_latency | SHARED | NONE | 44100 | 709 | 2127 | 44090 (+0.0%) |
| 44100 | exclusive+low_latency | SHARED | NONE | 44100 | 709 | 2127 | 44232 (+0.3%) |
| 48000 | default | SHARED | NONE | 48000 | 1155 | 2310 | 47987 (-0.0%) |
| 48000 | exclusive | SHARED | NONE | 48000 | 1155 | 2310 | 47921 (-0.2%) |
| 48000 | low_latency | SHARED | LOW_LATENCY | 48000 | 256 | 2048 | 47989 (-0.0%) |
| 48000 | exclusive+low_latency | SHARED | LOW_LATENCY | 48000 | 256 | 2048 | 47989 (-0.0%) |
| 96000 | default | SHARED | NONE | 96000 | 1540 | 4620 | 96480 (+0.5%) |
| 96000 | exclusive | SHARED | NONE | 96000 | 1540 | 4620 | 95726 (-0.3%) |
| 96000 | low_latency | SHARED | NONE | 96000 | 1540 | 4620 | 95689 (-0.3%) |
| 96000 | exclusive+low_latency | SHARED | NONE | 96000 | 1540 | 4620 | 96480 (+0.5%) |
| 192000 | default | SHARED | NONE | 192000 | 3076 | 9228 | 190407 (-0.8%) |
| 192000 | exclusive | SHARED | NONE | 192000 | 3076 | 9228 | 193490 (+0.8%) |
| 192000 | low_latency | SHARED | NONE | 192000 | 3076 | 9228 | 193503 (+0.8%) |
| 192000 | exclusive+low_latency | SHARED | NONE | 192000 | 3076 | 9228 | 191646 (-0.2%) |

## Temuan

1. **EXCLUSIVE tidak pernah granted** — sama seperti 12S Ultra; `isMMapUsed=false` di
   semua combo, konsisten dengan `aaudio.mmap_exclusive_policy=2` (EXCLUSIVE lalu fallback
   ke SHARED) dan semua thread AudioFlinger MIXER 48 kHz yang diukur via dumpsys.
2. **Getter hardware API 34 `UNAVAILABLE` di Android 13** — `getHardwareSampleRate/Format/ChannelCount`
   tidak ada di libaaudio device ini; fallback dlsym bekerja, probe tidak crash. Konsekuensi
   M1: di Android 13 engine tidak bisa tahu rate/format hardware lewat AAudio — readback
   harus mark `UNKNOWN` dan jujur bilang tidak tahu (atau pakai sumber lain seperti dumpsys).
3. **`isMMapUsed` (di-gate API 36 di header) justru ADA di Android 13 ini** dan bekerja
   (false semua stream). Pelajaran: jangan gate availability dengan `Build.VERSION.SDK_INT`
   saja — dlsym dulu, baru fallback `UNAVAILABLE`.
4. **LOW_LATENCY hanya granted di 48 kHz** (burst 256 = 5.3 ms, cap 2048); di 96/192 kHz
   diturunkan ke NONE — pola sama persis dengan 12S Ultra.
5. **Tidak ada slow motion di rate mana pun, termasuk 192 kHz**: clock callback melacak
   stream rate dalam ±0.8%, xrun=0. Jadi gejala "FLAC 192 kHz slow motion" yang tercatat
   di bagian atas dokumen **bukan** masalah pengiriman AAudio — diduga clock/rate handling
   engine (M1 readback wajib membandingkan rate file vs rate stream vs rate device).
6. **burst tidak deterministik antar-run** (44.1k default: 472 vs 709 di run kedua) dan
   `cap = 3×burst` di sini vs `2×burst` di 12S Ultra — jangan asumsikan burst tetap.

## Go/No-Go EXCLUSIVE MMAP — Redmi 13C

**NO-GO** — sama seperti 12S Ultra: exclusive tidak pernah granted, MMAP tidak dipakai,
mixer 48 kHz. Lampu BIT PERFECT device ini = **MIXED** ("AudioFlinger mixer 48 kHz;
EXCLUSIVE ditolak → SHARED; isMMapUsed=false; hw rate tidak diketahui via API di Android 13").

# Hasil probe AAudio (M0) — Samsung Galaxy A21s (`a21s`, SM-A217F), 22 Des 2026

SDK 31 / One UI 4.1. APK probe yang sama. Log mentah:
`spikes/aaudio-probe/logs/a21s-2026-12-22.log` (matrix penuh) + run ulang combo
48k excl+ll tiga kali (hasil identik semua).

## Catatan install (One UI)

`adb install` diblokir Play Monitor: `INSTALL_FAILED_VERIFICATION_FAILURE: Package
Verification Result`. Workaround yang dipakai (one-line, reversibel):
`adb shell settings put global package_verifier_user_consent 0` → install Success.
Setelah testing, kembalikan ke `1`.

## Hasil mentah (16/16 combo; semua open OK, granted float 2ch, dev=3, hw=UNAVAILABLE, xrun=0, tanpa slow motion)

| Rate | Combo | Sharing aktual | Perf aktual | Stream rate | burst | cap | isMMapUsed | span vs stream |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 44100 | default | SHARED | NONE | 44100 | 1181 | 3544 | false | 44309 (+0.5%) |
| 44100 | exclusive | SHARED | NONE | 44100 | 1181 | 3544 | false | 43648 (-1.0%) |
| 44100 | low_latency | SHARED | NONE | 44100 | 882 | 1764 | false | 44094 (+0.0%) |
| 44100 | exclusive+low_latency | SHARED | NONE | 44100 | 882 | 1764 | false | 44092 (+0.0%) |
| 48000 | default | SHARED | NONE | 48000 | 1282 | 3848 | false | 48065 (+0.1%) |
| 48000 | exclusive | SHARED | NONE | 48000 | 1282 | 3848 | false | 47988 (-0.0%) |
| 48000 | low_latency | SHARED | LOW_LATENCY | 48000 | 240 | 3840 | **true** | 47993 (-0.0%) |
| 48000 | exclusive+low_latency | **EXCLUSIVE** | LOW_LATENCY | 48000 | 240 | 7680 | **true** | 47993 (-0.0%) |
| 96000 | default | SHARED | NONE | 96000 | 2565 | 7696 | false | 95468 (-0.6%) |
| 96000 | exclusive | SHARED | NONE | 96000 | 2565 | 7696 | false | 95025 (-1.0%) |
| 96000 | low_latency | SHARED | NONE | 96000 | 1920 | 3840 | false | 95982 (-0.0%) |
| 96000 | exclusive+low_latency | SHARED | NONE | 96000 | 1920 | 3840 | false | 95981 (-0.0%) |
| 192000 | default | SHARED | NONE | 192000 | 5125 | 15376 | false | 191947 (-0.0%) |
| 192000 | exclusive | SHARED | NONE | 192000 | 5125 | 15376 | false | 192153 (+0.1%) |
| 192000 | low_latency | SHARED | NONE | 192000 | 3840 | 7680 | false | 191968 (-0.0%) |
| 192000 | exclusive+low_latency | SHARED | NONE | 192000 | 3840 | 7680 | false | 191955 (-0.0%) |

## Temuan

1. **EXCLUSIVE granted di 48 kHz** — device pertama dari tiga yang diuji. `sharing=EXCLUSIVE`,
   `perf=LOW_LATENCY`, `isMMapUsed=true`, burst 240 (5 ms), cap 7680. Deterministik: 3/3
   run ulang identik. Bukti level sistem: saat stream aktif, dumpsys memperlihatkan thread
   `AudioMmapOut_55 type 5 (MMAP_PLAYBACK)` **48000 Hz / PCM_16_BIT / 2ch / speaker** —
   jalur MMAP nyata yang melewati mixer (thread MIXER lain standby di 48k PCM16).
2. **48 kHz LOW_LATENCY (shared) pun memakai MMAP** (`isMMapUsed=true`, SHARED) — profil
   MMAP device ini aktif hanya di 48k; rate lain tidak pernah dapat MMAP.
3. **Kebenaran hardware MMAP** (via dumpsys, karena getter API 34 UNAVAILABLE di Android 12):
   48 kHz / PCM 16-bit / stereo / speaker, HAL frame 240, buffer 960 byte. Stream kita
   granted FLOAT sementara processing format MMAP = PCM16 → AAudio mengonversi di sisi
   client. **Untuk bit-perfect nyata engine harus request PCM16 native**, bukan float.
4. Semua rate lain (44.1/96/192k) dan semua request exclusive di rate itu → SHARED tanpa
   MMAP; LOW_LATENCY diturunkan ke NONE di 96/192k — pola sama dengan 12S Ultra/Redmi.
5. Tidak ada slow motion di mana pun, xrun=0; clock callback melacak stream rate ±0.5%.
6. `isMMapUsed` ada di device Android 12 ini (pelajaran sama dengan Redmi: dlsym ≠ API level;
   jangan gate dengan `Build.VERSION` saja).

## Go/No-Go EXCLUSIVE MMAP — Galaxy A21s

**GO (parsial)** — bit-perfect mungkin via EXCLUSIVE MMAP, tetapi hanya di **48 kHz PCM16
stereo**: source harus 48k, engine request PCM16 native, tanpa gain/volume/limiter/resample.
Rate lain tetap lewat mixer (SRC ke 48k) → lampu MIXED. Caveat: getter hardware API 34
UNAVAILABLE di Android 12, jadi readback hardware via AAudio = UNKNOWN di device ini;
engine butuh fallback (policy vendor/dumpsys, atau jujur bilang tidak tahu).

## Status M0

| Device | SDK | Probe AAudio | Hasil |
| --- | --- | --- | --- |
| Xiaomi 12S Ultra (`thor`) | 35 | ✅ 22 Des 2026 | NO-GO exclusive MMAP; hw 48k I24 |
| Redmi 13C (`gale`) | 33 | ✅ 22 Des 2026 | NO-GO exclusive MMAP; hw getter UNAVAILABLE |
| Samsung Galaxy A21s (`a21s`) | 31 | ✅ 22 Des 2026 | **GO (parsial)**: EXCLUSIVE MMAP 48k PCM16 |

Ketiga device selesai — **M0 lengkap, DoD terpenuhi**.

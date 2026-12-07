# AAudio stereo probe (Fase 1)

Probe minimal untuk membuktikan jalur output cpal/AAudio **sebelum Tauri disentuh**.
Activity Kotlin hanya jadi host JavaVM supaya `ndk_context` bisa diinisialisasi; semua
tone dan meter ada di `native/src/lib.rs`.

## Build

Environment: JDK 21, NDK 30.0.16248370, `CARGO_TARGET_DIR` di luar exFAT, `~/.local/bin`
berisi symlink `aarch64-linux-android31-clang` dan `llvm-ar`.

```bash
cd native
cargo build --release --target aarch64-linux-android
cd ..
mkdir -p app/src/main/jniLibs/arm64-v8a
cp ../target/aarch64-linux-android/release/libafprobe.so app/src/main/jniLibs/arm64-v8a/
./gradlew assembleDebug --no-daemon --rerun-tasks
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

(`../target/...` = `$CARGO_TARGET_DIR/aarch64-linux-android/release`.)

## Jalankan

Tombol UI, atau deterministik lewat intent:

```bash
adb logcat -c
adb shell am force-stop app.audioflow.probe
adb shell am start -n app.audioflow.probe/.MainActivity --ei mode 0   # L 440
adb shell am force-stop app.audioflow.probe
adb shell am start -n app.audioflow.probe/.MainActivity --ei mode 1   # R 440
adb shell am force-stop app.audioflow.probe
adb shell am start -n app.audioflow.probe/.MainActivity --ei mode 2   # L 440 / R 880
adb logcat -d -s AFProbe
```

Mode: `0` = L-only 440 Hz, `1` = R-only 440 Hz, `2` = L 440 Hz / R 880 Hz.

## Catatan

- `libaaudio.so` baru ada di NDK sysroot mulai API 26, jadi linker **harus** memakai wrapper
  API >= 26 (`aarch64-linux-android31-clang`). `minSdk 31` di dokumen port sudah tepat.
- `crate-type = "cdylib"` dipakai agar `System.loadLibrary` bisa memuat pustaka. Produk final
  Tauri tetap `staticlib` seperti rencana.
- Meter diukur di callback cpal (sebelum DAC), bukan di udara. Ini membuktikan channel mapping
  di callback, bukan suara akustik di speaker/headset.

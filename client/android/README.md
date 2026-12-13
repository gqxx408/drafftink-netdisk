# Android A 阶段：上传下载闭环

这是一个最小 Compose 壳，只验证 UniFFI facade 与 Rust `drive-core` 的闭环：

```
SAF 选文件 → Kotlin 复制到 cache → AndroidDrive.importFile → uploads 沙箱
          → AndroidDrive.upload（Rust 分片/SHA-256/L3+ 加密）
          → 进度回调 StateFlow → AndroidDrive.download → downloads 沙箱 → FileProvider 打开
```

业务编排、HTTP、SQLite、加解密全在 Rust；Kotlin 只做 SAF、Keystore、Compose 与系统分享。

## 构建前提

- Android SDK 34 + NDK
- `cargo install cargo-ndk`
- `rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android`

## 构建

```bash
cd client/android
gradle :app:assembleDebug
```

`preBuild` 会自动调用 Gradle task `buildRustAndroid`，用 cargo-ndk 构建 `libdrive_android_uniffi.so` 到 `app/src/main/jniLibs`。若已手工放好 JNI 库：

```bash
SKIP_RUST_BUILD=1 gradle :app:assembleDebug
```

## 绑定刷新

Kotlin 绑定已生成并提交在 `app/src/main/java/uniffi/drive_android_uniffi/`。修改 Rust facade 后需重新生成：

```bash
cd client
cargo build --release -p drive-android-uniffi
cargo run -p uniffi-bindgen-cli --release -- generate \
  --library ../target/release/drive_android_uniffi.dll \
  --language kotlin \
  --out-dir bindings/generated-kotlin
cp bindings/generated-kotlin/uniffi/drive_android_uniffi/*.kt \
  android/app/src/main/java/uniffi/drive_android_uniffi/
rm -rf bindings/generated-kotlin
```

Linux/WSL 下把 `.dll` 换成 `.so`。

## A 阶段范围外

- 真正的后台前台服务与 WorkManager 重放（facade 已预留 `replayPending`）
- 列表分页、分享卡券 UI、版本面板、L3+ 复核人 UI
- 原生 ODF 渲染；当前只通过 FileProvider 交给系统应用打开
- 深链到其他产品

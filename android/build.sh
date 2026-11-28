#!/usr/bin/env bash
set -euo pipefail

# Official Android Platform 35, Build Tools 35 and Android NDK r27c.
: "${ANDROID_PLATFORM:?Caminho da plataforma Android 35}"
: "${ANDROID_BUILD_TOOLS:?Caminho do Android Build Tools 35}"
: "${ANDROID_NDK_HOME:?Caminho do Android NDK r27c}"
: "${JANJINHA_ANDROID_KEYSTORE:?Caminho do keystore de assinatura}"
: "${JANJINHA_ANDROID_KEY_ALIAS:?Alias da chave do aplicativo}"
: "${JANJINHA_ANDROID_KEY_PASSWORD:?Senha do keystore e da chave}"
output=$(realpath -m "${1:?Informe o caminho do APK}")
project=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
build=$(mktemp -d "${TMPDIR:-/tmp}/janjinha-apk.XXXXXXXX")
trap 'rm -rf -- "$build"' EXIT
native_target=aarch64-linux-android
sdk="$ANDROID_PLATFORM/android.jar"
tools="$ANDROID_BUILD_TOOLS"
ndk="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/aarch64-linux-android29-clang"
export CC_aarch64_linux_android="$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
export AR_aarch64_linux_android="$ndk/llvm-ar"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$build/cargo"}

if [[ -n ${JANJINHA_WEBRTC_AAR:-} ]]; then
    webrtc=$(realpath "$JANJINHA_WEBRTC_AAR")
else
    webrtc="$build/webrtc.aar"
    curl --fail --silent --show-error --location --retry 2 -o "$webrtc" \
        https://repo.maven.apache.org/maven2/io/github/webrtc-sdk/android/144.7559.15/android-144.7559.15.aar
fi
checksum=fc7c8d027eb33860ccbb7847988f7f942d44a92d1f575348bba6c0250cde4071
printf '%s  %s\n' "$checksum" "$webrtc" | sha256sum --check --status

cargo rustc --manifest-path "$project/native/Cargo.toml" --locked --release --target "$native_target" \
    -- -C link-arg=-Wl,-z,max-page-size=16384
native_lib="$CARGO_TARGET_DIR/$native_target/release/libjanjinha_android.so"
src="$project/app/src/main"
mkdir -p "$build/generated" "$build/classes" "$build/dex" "$build/payload/lib/arm64-v8a"
unzip -p "$webrtc" classes.jar > "$build/webrtc.jar"
unzip -p "$webrtc" jni/arm64-v8a/libjingle_peerconnection_so.so > "$build/payload/lib/arm64-v8a/libjingle_peerconnection_so.so"
cp -- "$native_lib" "$build/payload/lib/arm64-v8a/"

"$tools/aapt2" compile --dir "$src/res" -o "$build/resources.zip"
"$tools/aapt2" link -I "$sdk" --manifest "$src/AndroidManifest.xml" \
    --java "$build/generated" -o "$build/resources.apk" "$build/resources.zip"
mapfile -d '' sources < <(find "$src/java" "$build/generated" -name '*.java' -print0)
"${JAVA_HOME:+$JAVA_HOME/bin/}javac" --release 11 -cp "$sdk:$build/webrtc.jar" \
    -d "$build/classes" "${sources[@]}"
"${JAVA_HOME:+$JAVA_HOME/bin/}jar" cf "$build/app.jar" -C "$build/classes" .
"$tools/d8" --min-api 29 --lib "$sdk" --output "$build/dex" "$build/app.jar" "$build/webrtc.jar"
cp "$build/dex/"*.dex "$build/payload/"
mkdir -p "$build/payload/assets/licenses"
cp "$project"/licenses/*.txt "$build/payload/assets/licenses/"

cp "$build/resources.apk" "$build/unsigned.apk"
(cd "$build/payload" && zip -q -0 -r "$build/unsigned.apk" .)
"$tools/zipalign" -P 16 -f 4 "$build/unsigned.apk" "$build/aligned.apk"
mkdir -p "$(dirname -- "$output")"
"$tools/apksigner" sign --ks "$JANJINHA_ANDROID_KEYSTORE" --ks-key-alias "$JANJINHA_ANDROID_KEY_ALIAS" \
    --ks-pass env:JANJINHA_ANDROID_KEY_PASSWORD --key-pass env:JANJINHA_ANDROID_KEY_PASSWORD \
    --out "$output" "$build/aligned.apk"
"$tools/apksigner" verify --verbose "$output"
"$tools/zipalign" -c -P 16 4 "$output"

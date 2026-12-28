#!/usr/bin/env bash
# Build the Android app for this Linux computer and test it, see test.py.
# Needs a C compiler and root rights to put a font where Android has it.
set -euo pipefail
cd "$(dirname "$0")/../../.."
OUT="${1:-$PWD/test-output/fake-android}"; mkdir -p "$OUT"; OUT="$(cd "$OUT" && pwd)"
DIR="$PWD/target/fake-android"; mkdir -p "$DIR/lib"
# `()` for "any parameters" is an error since C23, the default of newer compilers.
gcc -O2 -Wall -Wextra -Werror=strict-prototypes -Wno-cast-function-type -rdynamic -o "$DIR/phone" scripts/ci/fake-android/android.c -lpthread -ldl
# The app links to these names; `phone` itself provides the functions.
for lib in android EGL GLESv2 mediandk aaudio; do gcc -shared -o "$DIR/lib/lib$lib.so" -xc /dev/null; done
RUSTFLAGS="-L $DIR/lib -C link-arg=-Wl,--unresolved-symbols=ignore-all" \
    cargo build -q --release --locked -p sidescreen-android-client --target-dir "$DIR"
cargo build -q --release --locked -p sidescreen-session --example replay
cargo build -q --release --locked -p sidescreen-ui --example render
FONT=/system/fonts/Roboto-Regular.ttf
if [[ ! -e "$FONT" ]]; then
    SOURCE="$(fc-list : file family | grep -iE 'roboto|dejavu ?sans|liberation ?sans' | grep -iE 'Roboto-Regular|DejaVuSans\.ttf|LiberationSans-Regular' | sort -r | head -1 | cut -d: -f1)"
    $([[ $EUID == 0 ]] || echo sudo) install -D -m 644 "$SOURCE" "$FONT"
fi
python3 scripts/ci/fake-android/test.py "$DIR/phone" "$DIR/release/libsidescreen_android_client.so" \
    target/release/examples/replay target/release/examples/render "$FONT" "$OUT"

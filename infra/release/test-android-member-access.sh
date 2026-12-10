#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
checker="$root/infra/release/check-android-member-access.py"
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
android_jar="$sdk/platforms/android-35/android.jar"
d8="$(find "$sdk/build-tools" -name d8 -type f 2>/dev/null | sort -V | tail -n 1 || :)"
[ -n "$d8" ] || { echo "Android build tools with d8 are required" >&2; exit 1; }
javac="${JAVA_HOME:+$JAVA_HOME/bin/}javac"
test -f "$android_jar"
test -x "$d8"
command -v "$javac" >/dev/null
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/input/fixture" "$tmp/wide/fixture" "$tmp/direct/fixture" "$tmp/dex-wide" "$tmp/dex-direct"
cat >"$tmp/input/fixture/MirrorService.java" <<'EOF'
package fixture;
public class MirrorService extends android.service.notification.NotificationListenerService {
  private android.os.Handler getHandler() { return null; }
}
EOF
cat >"$tmp/input/fixture/Plain.java" <<'EOF'
package fixture;
public class Plain { private void widened() {} private static void staticMethod() {} }
EOF
echo 'package fixture; public class InputOnly {}' >"$tmp/input/fixture/InputOnly.java"
cat >"$tmp/wide/fixture/MirrorService.java" <<'EOF'
package fixture;
public class MirrorService extends android.service.notification.NotificationListenerService {
  public final android.os.Handler getHandler() { return null; }
}
EOF
cat >"$tmp/wide/fixture/Plain.java" <<'EOF'
package fixture;
public class Plain { public void widened() {} public static void staticMethod() {} }
EOF
echo 'package fixture; public class DexOnly {}' >"$tmp/wide/fixture/DexOnly.java"
cp "$tmp/input/fixture/MirrorService.java" "$tmp/direct/fixture/"
cat >"$tmp/direct/fixture/Plain.java" <<'EOF'
package fixture;
public class Plain { private void widened() {} public static void staticMethod() {} }
EOF
echo 'package fixture; public class DexOnly {}' >"$tmp/direct/fixture/DexOnly.java"
for variant in input wide direct; do
    mkdir -p "$tmp/$variant-classes"
    "$javac" --release 17 -cp "$android_jar" -d "$tmp/$variant-classes" "$tmp/$variant/fixture/"*.java
done
"$d8" --min-api 26 --lib "$android_jar" --output "$tmp/dex-wide" "$tmp/wide-classes/fixture/"*.class
"$d8" --min-api 26 --lib "$android_jar" --output "$tmp/dex-direct" "$tmp/direct-classes/fixture/"*.class
mkdir -p "$tmp/dex-one" "$tmp/dex-two"
"$d8" --min-api 26 --lib "$android_jar" --output "$tmp/dex-one" "$tmp/direct-classes/fixture/MirrorService.class"
"$d8" --min-api 26 --lib "$android_jar" --output "$tmp/dex-two" "$tmp/direct-classes/fixture/Plain.class"
python3 - "$tmp" <<'PY'
from pathlib import Path
import sys
import zipfile
p = Path(sys.argv[1])
with zipfile.ZipFile(p / "input.jar", "w") as z:
    for f in (p / "input-classes").rglob("*.class"):
        z.write(f, f.relative_to(p / "input-classes").as_posix())
with zipfile.ZipFile(p / "test.aab", "w") as z:
    z.write(p / "dex-direct/classes.dex", "base/dex/classes.dex")
with zipfile.ZipFile(p / "multi.apk", "w") as z:
    z.write(p / "dex-one/classes.dex", "classes.dex")
    z.write(p / "dex-two/classes.dex", "classes2.dex")
with zipfile.ZipFile(p / "duplicate.apk", "w") as z:
    z.write(p / "dex-one/classes.dex", "classes.dex")
    z.write(p / "dex-one/classes.dex", "classes2.dex")
with zipfile.ZipFile(p / "empty.apk", "w") as z:
    z.writestr("empty", "")
(p / "broken.dex").write_bytes(b"dex\n035\0")
PY

check() {
    local expected="$1" text="$2" status
    shift 2
    status=0
    python3 "$checker" "$@" >"$tmp/out" 2>&1 || status=$?
    if [[ "$status" != "$expected" ]] || ! grep -Fq -- "$text" "$tmp/out"; then
        printf 'expected status %s and %s; got %s:\n' "$expected" "$text" "$status" >&2
        cat "$tmp/out" >&2
        exit 1
    fi
}
check 1 'fixture.MirrorService.getHandler()Landroid/os/Handler;' --classes "$tmp/input-classes" "$tmp/dex-wide/classes.dex"
check 1 'fixture.Plain.widened()V' --classes "$tmp/input.jar" "$tmp/dex-wide/classes.dex"
if grep -Fq staticMethod "$tmp/out"; then
    printf 'static method reported as a violation:\n' >&2
    cat "$tmp/out" >&2
    exit 1
fi
if [[ "$(head -n 1 "$tmp/out")" != fixture.MirrorService.* ]]; then
    printf 'violations are not sorted:\n' >&2
    cat "$tmp/out" >&2
    exit 1
fi
check 0 'violations=0' --classes "$tmp/input-classes" "$tmp/dex-direct/classes.dex"
check 0 'dex_only=1 input_only=1' --classes "$tmp/input.jar" "$tmp/test.aab"
check 0 'dex_classes=2 input_classes=3 matched=2' --classes "$tmp/input.jar" "$tmp/multi.apk"
check 1 'archive contains no dex' --classes "$tmp/input.jar" "$tmp/empty.apk"
check 1 'duplicate dex classes' --classes "$tmp/input.jar" "$tmp/duplicate.apk"
check 1 'member access: dex_classes=0 input_classes=0 matched=0' --classes "$tmp/input.jar" "$tmp/duplicate.apk"
check 1 'unparseable dex' --classes "$tmp/input.jar" "$tmp/broken.dex"
check 1 'member access verification failed' --classes "$tmp/missing.jar" "$tmp/dex-direct/classes.dex"
check 1 'member access: dex_classes=' --classes "$tmp/missing.jar" "$tmp/dex-direct/classes.dex"
mkdir -p "$tmp/corrupt/fixture"
printf 'bad' >"$tmp/corrupt/fixture/MirrorService.class"
check 1 'unparseable class' --classes "$tmp/corrupt" "$tmp/dex-direct/classes.dex"
mkdir -p "$tmp/no-match/other"
cp "$tmp/input-classes/fixture/InputOnly.class" "$tmp/no-match/other/Other.class"
check 1 'zero matched classes' --classes "$tmp/no-match" "$tmp/dex-wide/classes.dex"
check 1 'missing from dex' --classes "$tmp/input.jar" --require-class fixture.InputOnly "$tmp/dex-direct/classes.dex"
check 1 'missing from inputs' --classes "$tmp/input.jar" --require-class fixture.DexOnly "$tmp/dex-direct/classes.dex"
check 2 'required' "$tmp/dex-direct/classes.dex"
check 2 'required' --classes "$tmp/input.jar"
printf 'android member access tests passed\n'

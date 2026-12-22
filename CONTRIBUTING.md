# Contributing to Peppy

Peppy is an in-progress developer foundation. Keep simulator evidence, native build evidence, carrier evidence, and production or store readiness separate. Use synthetic credentials only. Do not commit `.env`, generated credentials, passphrases, SQLCipher keys, device tokens, signing material, local databases, or build outputs.

## First run

Use Bash, Docker with Compose (version ≥2.24.4), Python 3.11+, and `just`. Container-only server work does not require host Rust, Node, or pnpm.

From WSL, keep the **current checkout** on a drive-letter NTFS path. Native Windows desktop actions reject ext4 and UNC paths. Install native Windows Node, pnpm, Rust, MSVC with the Windows SDK, and native Perl with `IPC::Cmd`; do not use Git/MSYS Perl. The desktop helper changes no global PATH or PowerShell profile.

```sh
bash infra/dev/dev.sh dev-setup
just dev-up
just dev-build
just dev-test
just dev-down
```

`dev-setup` creates a mode-`0600` `.env` with random synthetic local credentials only when `.env` is absent. It refuses a symlinked `.env` and preserves an existing file. It also installs or merges the tracked OpenChamber action template into ignored `.openchamber/project.json`, preserving existing local configuration. Run `just dev-actions` (or `bash infra/dev/dev.sh dev-actions`) to refresh actions without creating or changing `.env`. OpenChamber still asks you to trust shared commands; after refreshing, reopen or reselect the project if the actions do not appear. The action template and installer are `infra/dev/openchamber-project.json` and `infra/dev/install-actions.py`; use VS Code tasks from `.vscode/tasks.json`.

### Local development values

After copying the production `.env.example`, set `PEPPY_ENV=development`, `PUBLIC_API_URL=http://127.0.0.1:7000`, and `PEPPY_SERVER_IMAGE=peppy-server:local`. When working on the MCP worker with `infra/compose/compose.mcp-build.yml`, also set `PEPPY_MCP_IMAGE=peppy-mcp:local`.

`just dev-up` stops and removes obsolete `api` and `migrate` containers from the former development topology (without removing volumes), rebuilds the web assets into a named volume, then merges the development overlay with Compose and starts PostgreSQL, SeaweedFS, and the `dev` service. The `dev` service synchronizes the source, builds `cargo build --locked -p peppy-server`, runs pending migrations against PostgreSQL, and serves the browser UI and API on `127.0.0.1:7000` (internal binding `0.0.0.0:8080`). It waits for PostgreSQL, SeaweedFS, and successful asset population before starting, with a cold-startup timeout of 1800 seconds; cold-build compilation may take several minutes. Build or migration failure exits nonzero and never serves. `just dev-down` stops and removes the `dev`, web, PostgreSQL, and SeaweedFS containers and cleans up obsolete `api` and `migrate` containers without removing any database or cache volumes. Run it before base-stack checks such as `just smoke-infra` or `just storage-contract`, which share this project and host port. Production deployments retain a separate small release image with independent `api` and `migrate` services.

After first-run setup, OpenChamber and VS Code offer these eight everyday shortcuts. Run `just dev-actions` to refresh the ignored local OpenChamber configuration after pulling these actions.

| Shortcut | What it does |
| --- | --- |
| Dev: Start development | Preserves `.env`, starts and waits for the backend, readies the emulator, and opens the latest desktop build; it does not build Android. |
| Desktop: Develop (hot reload) | Runs the desktop development server with hot reload. |
| Desktop: Rebuild and open | Builds before opening a fresh desktop instance; it does not open a stale app after a build failure. |
| Android: Rebuild and open | Requires `PEPPY_ACCEPT_ANDROID_LICENSES=1` before any effect, then starts the backend, builds, readies the emulator, deploys, and opens the app. |
| Android: Rebuild and open (fast) | Requires `PEPPY_ACCEPT_ANDROID_LICENSES=1`, `.env`, a reachable existing backend, and one supported running emulator. It rebuilds, deploys, and opens without starting or rebuilding the backend or booting an emulator. |
| iOS: Rebuild and open | macOS only: starts the backend, boots an iPhone simulator, rebuilds the Debug Rust library and iOS app, then installs and launches it. Requires full Xcode and an iOS 26+ simulator runtime. |
| CI: Run all tests | macOS only: runs every locally executable CI test and check family, including disposable integration infrastructure, Android checks, and host Swift checks. It does not package or publish artifacts. |
| Dev: Stop backend | Stops backend containers while preserving data and caches; native apps and the emulator remain running. |

The shortcuts require a running Docker daemon, installed native desktop tools, and a configured Android SDK/AVD where applicable. They do not reload a healthy backend; restart it to apply backend source changes. SDK license approval is always explicit. Granular `just` commands remain available, including `just dev-actions`, `just dev-setup`, `just dev-demo`, testing commands, and `just android-sms`; SMS is CLI-only. Retired editor actions are removed only when their original released command is unchanged. A customized command on a managed action ID, including `peppy.desktop-dev`, blocks the refresh atomically; rename the local action to retain it, then refresh. Reselect the project to review OpenChamber trust prompts after refreshing actions.

### Worktree source selection

Editor build and run shortcuts enter `infra/dev/dev.sh`. For starts, server/web builds, and native desktop, Android, and iOS builds, it selects the current checkout by default and offers registered worktrees that are ahead of `origin/HEAD` or dirty, including untracked files. Enter keeps the current checkout. Set `PEPPY_SOURCE_TREE` to a registered worktree path or branch name to select it noninteractively; the helper normalizes and validates it before running any development command. In a noninteractive shell the current checkout is retained and the helper explains how to set the override. `dev-down`, tests, open/deploy actions, direct `just` recipes, CI, and release commands never prompt. Calling-checkout scripts, configuration, Compose project state, artifacts, and data remain owned by the calling checkout; the selected source path is only inherited by nested build commands. Do not set `PEPPY_SOURCE_ROOT` on the host: it is reserved for container-internal use.

### Development migration repair limits

`dev-up` may repair the local development migration history only when every required applied migration has an exact SHA-384 match for its original up SQL and a paired down SQL from the same worktree snapshot or commit. It rejects ambiguous duplicate versions, unsuccessful or duplicate applied rows, missing exact pairs, transaction-control or psql commands in down SQL, and non-transactional down migration options. It never uses a same-name fallback or mixes an up file from one provenance with a down file from another.

An unchanged older target up without a down SQL does not trigger a reversal; every new or changed forward migration must have a paired down SQL. Some historical downs intentionally remove queue cleanup intents that old schemas cannot represent, which can orphan development object-storage objects. The required backup preserves the metadata for manual recovery; do not rely on an automatic object cleanup after a lossy downgrade.

Before a rollback, development commands stop code writers, lock the complete transition, verify the local Docker endpoint and development Compose service, require PostgreSQL to be healthy, create a private `pg_dump -Fc` backup, and validate it with `pg_restore --list`. The backup is retained and is never automatically deleted. Rollback and metadata deletion run in one guarded transaction with a PostgreSQL advisory lock; a failed repair or forward migration leaves code stopped and retains the backup for manual recovery. The host lock protects maintained development commands only: manual SQL and other external writers are outside that guarantee. Nonsequential numeric migration versions alone are valid and are not repaired as corruption.

The browser UI and API listen on `127.0.0.1:7000` by default; set `API_HOST_PORT` before `dev-setup` to generate matching public URLs, or set a matching loopback `PUBLIC_API_URL`. Existing external public URLs are preserved. `just dev-up` rejects mismatched loopback URLs rather than silently advertising the wrong port. `WEB_UI_ENABLED=false` keeps the API development stack running without serving the browser UI. Run `just dev-smoke` after `dev-up` to check the root UI, one referenced asset, runtime config, and API readiness. Android emulator forwarding defaults to this same port; set `PEPPY_DEBUG_SERVER` explicitly to override it. Normal backend `BIND_ADDR` remains `0.0.0.0:8080` internally. PostgreSQL and SeaweedFS do not publish host ports. Run `bash infra/dev/dev.sh dev-demo` for an isolated synthetic gateway exercise. It runs its disposable API boundary at `https://127.0.0.1` with the local development CA trusted only by its controller and simulator; it does not install host trust. A successful run exercises private synthetic state, normal replay/sync of a new simulated message, and SQLCipher reopening. It is not carrier, keychain, password-dialog, store, or production evidence. The controller retains private synthetic credentials and logs under `.opencode/dev/artifacts/gateway-demo-*` for failure diagnosis; it does not retain the simulated vault passphrase on disk.

Browser enrollment requires HTTPS, including on loopback. Put a local TLS reverse proxy in front of the development server when testing browser setup; do not weaken the browser host's HTTPS policy.

`just dev-up`, `just dev-build`, and `just dev-test` create the private artifact directory and the externally named, UID/GID-keyed Docker cache volumes before use. The volumes persist across container removal. After `just dev-up`, you can invoke the container PATH helper directly while the `dev` service is running:

```sh
DEV_UID=$(id -u) DEV_GID=$(id -g) docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml exec dev run build server
DEV_UID=$(id -u) DEV_GID=$(id -g) docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml exec dev run test rust
```

The running `dev` service runs a container-local copy of the API binary, independent of helper rebuilds. Helper `exec dev run build server` commands rebuild Cargo output but do not replace the serving binary; restart with `just dev-down` followed by `just dev-up` to apply source changes, which reruns pending migrations without deleting data. Source changes do not reload the running API without an explicit restart.

`just dev-build` and `just dev-test` use one-off `compose run --rm --no-deps dev run ...` commands and work with the `dev` service stopped. They use the last-built image (rebuild the image by running `just dev-up`) and create fresh workspaces with a shared Cargo cache. They do not publish a service port or start PostgreSQL and SeaweedFS. To override `PEPPY_WORKSPACE_LOCK_TIMEOUT` in a one-off command, pass it through Compose:

```sh
DEV_UID=$(id -u) DEV_GID=$(id -g) docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml run --rm --no-deps -e PEPPY_WORKSPACE_LOCK_TIMEOUT=1800 dev run build server
```

Or with direct `exec`:

```sh
DEV_UID=$(id -u) DEV_GID=$(id -g) docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml exec -e PEPPY_WORKSPACE_LOCK_TIMEOUT=1800 dev run build server
```

Queued container `run` commands, including demo and development tests, share a target-volume lock. `PEPPY_WORKSPACE_LOCK_TIMEOUT` defaults to `600` seconds and accepts at most `86400`. A cold build or stalled migration holds the lock through the 1800-second startup allowance; startup itself can fail its 600-second lock timeout if another helper holds the shared lock, and queued helpers may also time out before startup completes. A timeout does not clear or reset any cache or user data. If `--wait` times out, containers remain running; inspect logs and service status before assuming startup failed:

```sh
DEV_UID=$(id -u) DEV_GID=$(id -g) docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml logs dev
DEV_UID=$(id -u) DEV_GID=$(id -g) docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml ps
```

Retry after startup completes, or override the timeout via `-e PEPPY_WORKSPACE_LOCK_TIMEOUT=<seconds>` in `run` or `exec` commands (see one-off build/test examples above).

## Choose a development surface

| Surface | Prerequisites | Commands |
| --- | --- | --- |
| Server Rust checks | Bash, Docker Compose, Python 3, just | `just dev-build`, `just dev-test` |
| Web PATH-helper checks | Running `dev` service | `docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml exec dev run build web`; `docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.dev.yml exec dev run test web` |
| Native macOS desktop | Node from `.node-version`, pnpm 12.30.1, Rust from `rust-toolchain.toml` | `just desktop-dev`, `just desktop-bundle`, `just desktop-run`, `just desktop-open` |
| Native Windows desktop from WSL | Current NTFS checkout plus native Windows Node, pnpm, Rust, MSVC/Windows SDK, WebView2, and native Perl | `just desktop-dev`, `just desktop-bundle`, `just desktop-run`, `just desktop-open` |
| Android builder | macOS: native host prerequisites below; Linux and Windows via WSL: Docker Compose and `.env`; explicit SDK license approval | `just android-build` |
| Android emulator operations | Host Android SDK with `platform-tools`, an AVD, and emulator tools | `just android-emulator`, `just android-forward`, `just android-deploy`, `just android-smoke`, `just android-sms` |
| iOS host checks | macOS Command Line Tools, Swift, and generated mobile bindings | `just ios-test` |

Use a stable Node 26 release (`.node-version` selects the major version), pnpm 12.30.1, and the pinned Rust toolchain. Node minor and patch updates within 26 are supported. On macOS, `desktop-dev`, `desktop-bundle`, and `desktop-run` keep a compatible Node on PATH; otherwise they look for already-installed Homebrew `node@26` or `node` and `rustup` kegs. The helpers do not install tools or change global environment configuration. For other commands, select the installed kegs in the current terminal:

```sh
export PATH="$(brew --prefix rustup)/bin:$(brew --prefix node)/bin:$PATH"
```

This example uses Homebrew's unversioned `node` formula; substitute `node@26` if that is the formula you installed.

## Android build backends

`just android-build`, `just android-test`, and the editor Android build action select a backend through `PEPPY_ANDROID_BUILD_BACKEND`. Leave it unset (or empty), or set it to `auto`, to use native on macOS and the existing Docker backend on Linux and Windows via WSL. Set `PEPPY_ANDROID_BUILD_BACKEND=native` to require the macOS backend or `PEPPY_ANDROID_BUILD_BACKEND=docker` to require Docker, including on macOS. Native is macOS-only; selecting it elsewhere fails with setup guidance rather than falling back to Docker.

The native `android-build` route does not need Docker or `.env`. `just android-run` still calls `just dev-up` before building, so the complete rebuild-and-open action requires Docker and `.env` even when its build uses the native backend. The Docker backend retains the linux/amd64 builder image, including on Apple Silicon; it can run slowly under emulation.

`just` reads optional Android overrides and the one-time license choice from ignored `.opencode/dev/android.env`. You can instead export them in the shell; a shell value, including `0` or empty, takes precedence. Direct `bash infra/dev/android.sh ...` calls do not read that file, so export the needed variables in that shell.

### Native macOS prerequisites

Install JDK 17, the repository-pinned Rust toolchain, `pkg-config`, and host `libsodium`. On macOS, install the host libraries with `brew install pkg-config libsodium`. Add both Android Rust targets explicitly:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
```

Install Android SDK command-line tools and make available `platforms;android-37.1`, `build-tools;36.0.0`, `platform-tools`, and `ndk;27.2.12479018`. The SDK resolves from `ANDROID_SDK_ROOT`, then `ANDROID_HOME`, then `~/Library/Android/sdk`; set either SDK variable to use another location.

#### JDK 17 discovery

Set `JAVA_HOME` to JDK 17, or let the native helper discover it automatically. If `JAVA_HOME` is not set, the helper checks for a registered JDK 17 using `/usr/libexec/java_home -F -v 17`, then falls back to an already-installed Homebrew `openjdk@17` package without requiring global registration. An explicit non-empty `JAVA_HOME` takes precedence and must point to a valid JDK; the helper reports an error if the path is invalid rather than silently using another JDK.

```sh
# Optional: set explicitly if needed
export JAVA_HOME="$(/usr/libexec/java_home -F -v 17)"
```

#### Cargo and Rustup shims

The native helper locates Cargo and Rustup using the current `PATH`. If not found on `PATH`, it appends fallback discovery directories to the builder process PATH without modifying your shell or global environment: `$CARGO_HOME/bin` (if `CARGO_HOME` is set), then `~/.cargo/bin`, then the installed Homebrew rustup prefix. Existing visible tools remain authoritative; fallback discovery only adds to the builder's PATH when still needed.

The native helper only discovers already-installed tools. It does not install Homebrew packages, register global symlinks, modify shell profiles, or change your environment outside the build process itself.

#### Building with automatic discovery

The native helper provisions the pinned SDK packages only after explicit license approval and does not install global packages, Rust toolchains, or Rust targets. After reviewing the SDK licenses, make the approval explicit before building:

```sh
PEPPY_ACCEPT_ANDROID_LICENSES=1 just android-build
```

Native host tooling avoids Linux QEMU. Some Android NDK tools can still require Rosetta on macOS.

### Android outputs and generated files

`just android-build` produces only `app-debug.apk`. `just android-test` routes through the Android helper and uses the same backend selector. It runs the native verifier and five Gradle tasks (`:jvm-smoke:run`, `:app:testDebugUnitTest`, `:app:lintDebug`, `:app:assembleDebug`, and `:app:assembleDebugAndroidTest`), then copies `app-debug.apk` and `app-debug-androidTest.apk` for `just android-smoke`.

Outputs default to `.opencode/dev/artifacts/android/`; set `PEPPY_ANDROID_ARTIFACTS` to override that path. The native backend uses the checkout's `target` directory by default (or an explicit `CARGO_TARGET_DIR`), separate from Docker's named volumes but shared with other native FFI builds. A native build regenerates tracked Rust-owned Kotlin and ignored JNI libraries in the checkout; inspect generated diffs afterwards. Docker generates these files in its private workspace.

### Fast Android rebuilds

Use `just android-run` for the full workflow: it starts the backend, readies an emulator, rebuilds the default two Android ABIs, deploys, and opens the app. Use `PEPPY_ACCEPT_ANDROID_LICENSES=1 just android-run-fast` only when `.env` exists, the backend is already reachable over its configured HTTP or HTTPS URL, and one supported Android emulator is already running. The fast command does not start, rebuild, or restart the backend and does not create or boot an emulator. It selects the running emulator ABI, rebuilds only that ABI, then deploys and opens it.

Normal builds keep their APK at `.opencode/dev/artifacts/android/app-debug.apk` by default. Fast builds use `.opencode/dev/artifacts/android/fast/<abi>/app-debug.apk`, so normal deploy and smoke commands cannot consume a fast APK. Set `PEPPY_ANDROID_ARTIFACTS` to an absolute alternate artifact root.

`PEPPY_ANDROID_ABI` accepts only `all`, `arm64-v8a`, or `x86_64`; unset or empty means `all`. `PEPPY_ANDROID_FORCE_NATIVE_CLEAN=1` requests targeted native recovery; unset, empty, or `0` uses normal validation. Other values fail before native tool effects. A fast selected-ABI build can leave unselected JNI libraries on disk stale until a full verifier run. Do not use a bare Gradle invocation as a replacement for the maintained Android helper: it bypasses required native verification and generated-binding checks.

On macOS the native Android path can reuse the Gradle daemon when `JAVA_HOME` remains stable, and Gradle's global build cache is enabled. Docker and test/CI invocations remain one-shot without daemon reuse, although the cache can still help. Healthy native caches are retained; cache validation and targeted recovery protect against incomplete native artifacts, but no measured benchmark is available.

## Android emulator workflow

Set `ANDROID_SDK_ROOT` or `ANDROID_HOME`. Create normal host AVDs with Android Studio or `avdmanager`: `~/.android/avd` on macOS/Linux, or Windows `%USERPROFILE%\.android\avd` when using WSL. Without overrides, `just android-emulator` reuses one running emulator, or starts the sole configured AVD when none runs; it refuses zero or ambiguous choices. Set `PEPPY_ANDROID_AVD` in the shell or ignored `.opencode/dev/android.env` to choose an existing AVD, and `PEPPY_ANDROID_SERIAL` to choose a running `emulator-*` serial; shell values take precedence. Physical devices are rejected. The command returns after the emulator is ready and leaves it running. Once ready, it also forwards the development server port into the emulator (`adb reverse`), so `just dev-start` leaves the emulator able to reach the local server. If the server is not reachable yet, it warns instead of failing. Forwarding is lost when the emulator or the adb server restarts; run `just android-forward` to restore it.

Android outputs default to `.opencode/dev/artifacts/android/`. `android-build` writes `app-debug.apk`; `android-test` also writes `app-debug-androidTest.apk`. Override the location with `PEPPY_ANDROID_ARTIFACTS`. `PEPPY_ANDROID_BOOT_TIMEOUT` defaults to `180`; an unset or empty `PEPPY_DEBUG_SERVER` uses the loopback URL derived from `.env` (defaulting to `http://127.0.0.1:7000`). In WSL, the helper uses Windows SDK `adb.exe` and `emulator.exe`, obtains the SDK from `ANDROID_SDK_ROOT`, `ANDROID_HOME`, or Windows `LOCALAPPDATA`, and checks `PEPPY_DEBUG_SERVER/healthz` from Windows before `adb reverse`. It supports SDK and APK paths with spaces.

```sh
PEPPY_ACCEPT_ANDROID_LICENSES=1 just android-build
just android-emulator
just android-deploy
PEPPY_ACCEPT_ANDROID_LICENSES=1 just android-test
just android-smoke # requires the test-built app and instrumentation APKs
just android-sms +15555550123 "synthetic test message"
```

`just android-test` routes through the Android helper with the selected backend, runs the verifier and five Gradle tasks, and produces both APKs for an explicit smoke run. `android-smoke` installs the debug and instrumentation APKs and accepts only an instrumentation result with `OK` for at least one test and `INSTRUMENTATION_CODE: -1`. It does not wipe or uninstall an app when signatures conflict. SMS remains configurable through `just android-sms <number> <message>`. On WSL, `android-emulator` uses the tracked Windows helper to start or stop only its owned process.

## iOS Simulator workflow

On macOS, `just ios-run` requires full Xcode with an iOS Simulator SDK and an iOS 26+ runtime installed. It checks Xcode, Rust, Python, and an available compatible iPhone simulator, starts the backend, boots and opens the simulator frontend, then builds, installs, and launches the Debug app. It builds the current Rust library and verifies the generated Swift bindings before the Xcode build; failed builds never deploy a stale app. The command respects `DEVELOPER_DIR`. Xcode 26 uses Simulator.app; Xcode 27+ uses Device Hub. When Command Line Tools are selected, it automatically uses `/Applications/Xcode.app` without changing `xcode-select`.

Without overrides, `just ios-run` reuses one booted compatible iPhone simulator, or selects a deterministic iPhone from the newest available compatible runtime when none is booted; multiple booted compatible iPhones require an explicit selection. Set `PEPPY_IOS_SIMULATOR` in the shell to an exact available device name or UDID to choose a specific device; ambiguous names are rejected. Physical devices are never targeted. The command does not download runtimes, accept licenses, create, or erase devices; missing runtime errors point to Xcode Settings > Components.

Build output and derived data default to `.opencode/dev/artifacts/ios/`. Override the location with `PEPPY_IOS_ARTIFACTS`; Rust output respects `CARGO_TARGET_DIR`. Temporary binding generation and compiler wrappers live in `.opencode/sessions/ios-simulator-actions/` (override with `PEPPY_IOS_SCRATCH`) and are removed after each build. The app bundle ID is `dev.peppy.mobile`. Simulator checks are not evidence of real-device carrier capabilities.

If the build reports Swift binding drift, regenerate only the Swift bindings from the repository root, then rerun `just ios-run`:

```sh
cargo run --locked -p peppy-mobile-bindings --features cli --bin uniffi-bindgen -- generate --no-format --library "${CARGO_TARGET_DIR:-target}/debug/libpeppy_mobile_bindings.dylib" --language swift --out-dir apps/ios/Generated
```

## Native desktop workflow

### Local HTTPS for native development

Set `DEBUG=true` in your local `.env` (or export it in the shell) to enable
development HTTPS on the configured `API_HOST_PORT`, defaulting to
`https://127.0.0.1:7000`. Restart the backend and rebuild both native apps after
changing this setting; opening an existing bundle does not update its certificate
trust.

Use `just dev-up`, `just desktop-bundle`, and `just android-build` to apply that
setting on macOS. The macOS and Android build helpers pass the resolved flag and
public certificate path to their build tools. A direct Android Gradle invocation does not read
`.env`; export `DEBUG=true` and `PEPPY_DEV_TLS_CERT` yourself in that case.

The development helpers generate a local certificate authority and a server
certificate under ignored `.opencode/dev/tls/`. Only the public CA certificate is
included in the Android debug app and the explicitly enabled `Peppy_dev` build.
They trust it only for local endpoints and still verify certificate hostnames.
Production trust is unchanged; `DEBUG=true` cannot enable this trust in an
already-built production app. No certificate is installed in the operating
system's trust store, so a browser visiting the development server may warn.

Use the same `https://127.0.0.1:7000` origin on the Mac and Android emulator.
Android deployment/open helpers reverse-forward the configured port through ADB.
Keep `.opencode/dev/tls/` private and preserve its CA across restarts. Replacing
the CA requires rebuilding the native apps. Unset `DEBUG` or set `DEBUG=false`
and restart/rebuild to return to the existing loopback HTTP workflow.

On macOS, `desktop-dev` runs Tauri's hot-reload development server using the `tauri.dev.conf.json` overlay with dev identity `org.peppy.desktop.dev`. `desktop-bundle` and `desktop-run` build release bundles with the same dev overlay; they generate only the `.app` bundle at `apps/desktop/src-tauri/target/release/bundle/macos/Peppy_dev.app` with no DMG installer created locally. `desktop-bundle` builds without opening; `desktop-run` builds then opens the app in place. `desktop-open` opens an existing `Peppy_dev.app` in place without installing it to `/Applications`. Set `CARGO_TARGET_DIR` to choose a different target directory. Native notification quick replies need no special build flag; use `desktop-run` so macOS opens the bundled app rather than hot reload.

`desktop-dev`, `desktop-bundle`, and `desktop-run` run `pnpm install --frozen-lockfile` before building to synchronize dependencies with the selected source tree's lockfile. An install failure stops the build; `desktop-run` does not open an older bundle. These commands do not upgrade packages beyond the lockfile.

To exercise quick replies without sending a real message, build and open the development app with `desktop-run` on macOS, or install the generated Windows bundle and launch it from the Start menu. Then open **Settings → Notification mirroring**, enable **Quick reply in notifications**, and choose **Send test notification**. With **Full content**, the synthetic notification offers Reply (macOS opens its system input; Windows shows an inline input). With **Sender or app only** or **Hidden**, choose **Show message** first. Submitting any test reply produces **Test reply received — No message was sent.** It never queues a phone message or changes your draft. With quick reply disabled, Peppy locked, or no supported native backend, the button sends the ordinary generic permission-test notification instead. System notification permission and Focus/Do Not Disturb still control display.

Development builds are not Developer ID signed or notarized; macOS may apply ad-hoc linker signing without a TeamIdentifier or sealed resources. Development uses a separate Keychain namespace. The first dev launch creates an empty profile. Any prior app data and Keychain records stored under the production identity `org.peppy.desktop` remain unchanged; there is no automatic migration. Legacy Keychain records copy only within the current namespace, never from production into dev.

Each ad-hoc rebuild has a new code identity, so macOS asks again before the dev app can read its Keychain record. To stop the prompts across rebuilds, set `PEPPY_MACOS_SIGNING_IDENTITY` to the exact name or SHA-1 of an Apple Development identity (Xcode, signed in with your Apple ID) or a Developer ID identity, then choose **Always Allow** once. This applies when building the bundle; `desktop-open` only opens the existing bundle, and `desktop-dev` does not use it. Switching development identities can require authorization again. Apple Development certificates expire after a year.

The base `tauri.conf.json` uses the development identity (`productName: Peppy_dev`, identifier: `org.peppy.desktop.dev`) so direct Tauri commands cannot collide with an installed release. The supported macOS helpers retain their explicit `tauri.dev.conf.json` overlay for compatibility. Trusted production installers explicitly override the base to `productName: Peppy`, identifier `org.peppy.desktop`; they are downloaded from [GitHub releases](https://github.com/mattv8/peppy/releases).

Switching from an ad-hoc or development identity to the release Developer ID identity can require per-item Keychain authorization again; choose **Always Allow** for the release item when appropriate, but do not assume an exact number of prompts.

From WSL, the same commands invoke PowerShell against the current Windows checkout. Windows builds write NSIS/MSI bundles below `$CARGO_TARGET_DIR/release/bundle/{nsis,msi}`. To test native notification replies, install the generated NSIS or MSI bundle and launch `Peppy_dev` from the Start menu. `desktop-open` starts the raw target executable, which lacks the installed app identity Windows needs for native notification actions. The helper uses process-scoped `-ExecutionPolicy Bypass` with `-NoProfile` and does not change machine or user policy. Neither platform path proves a signed, notarized, or production-distributable artifact. See [.agents/apps/desktop.md](.agents/apps/desktop.md) for details.

Windows native pnpm installs win32 dependencies into the shared NTFS checkout's `node_modules`. Reinstall dependencies before returning to Linux-side pnpm work in that checkout.

## Desktop plugins

Code locations:

- `crates/plugin-api`: contracts, validators and the generator for `packages/generated/src/plugins.ts`.
- `crates/plugin-package`: archive reading, staging, tree hashing and the registry.
- `crates/plugin-runtime`: the sandbox. Its guest is a Boa build for `wasm32-wasip1` (`crates/plugin-runtime/guest`).
- `crates/phone-rules`: the phone rule vocabulary, validator and matcher, shared by the desktop and the phone core.
- `crates/client-core/src/phone_rules/`: the phone's rule records, evaluation and gateway pass.
- `apps/desktop/src-tauri/src/plugins/`: bridge commands, DTOs and the data source.
- `apps/desktop/src/plugins/` and `apps/desktop/src/settings/PluginsSettings.tsx`: the renderer side.
- `packages/plugin-sdk`: the author kit (`peppy-plugin` CLI, harness and types). See its [README](packages/plugin-sdk/README.md).

Prerequisites. Add the guest target, and fetch the guest's locked dependencies once:

```sh
rustup target add wasm32-wasip1
just plugin-guest-fetch
```

Tests. `crates/plugin-runtime/tests/hello_example.rs` loads `packages/plugin-sdk/examples/hello` and renders each surface:

```sh
cargo test -p peppy-plugin-runtime --test hello_example --locked
```

Contract generation. `just contracts-check` runs `generate-plugin-contracts --check`, which fails when the Rust contracts and the generated TypeScript differ.

Phone rules tests. These cover the vocabulary, the phone core's rule records, sends and gateway pass, and the desktop's phone-rule plugin tests:

```sh
cargo test -p peppy-phone-rules --locked
cargo test -p peppy-client-core --lib phone_rules --locked
cargo test -p peppy-client-core --test phone_rules_records --test phone_rules_sends --test phone_rules_gateway --locked
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --locked plugins
```

## Network connectors

Code locations:

- `services/connector/`: the Rust worker (`peppy-connector`), its internal HTTP API and its tests. `tests/e2e_fake_network.rs` is the end-to-end test.
- `services/connector/bridge/`: the Go host (`peppy-connector-bridge`), its socket protocol, store and network registry. The fake network lives here.
- `crates/client-core/src/networks/`: the network record tables, apply path and send ledger.
- `infra/compose/compose.connector.yml` and `compose.connector-build.yml`; `infra/docker/connector.Dockerfile` and `test-connector-image.sh`.

Checks:

```sh
just connector-bridge-test         # go test -race, go vet, gofmt and the licence check in services/connector/bridge
just connector-image               # docker build of peppy-connector:local
just connector-image-test          # checks both binaries, UIDs, volume modes and a worker restart
```

Fake-network end to end. The test runs the real Go bridge built with the `peppy_fakecontrol` tag, against the integration database. Run it from the repository root, and build the bridge to a path outside the repository:

```sh
(cd services/connector/bridge && go build -tags peppy_fakecontrol -o "$TMPDIR/connector-bridge" ./cmd/peppy-connector-bridge)
source infra/compose/test-env.sh && peppy_test_infra_up
PEPPY_CONNECTOR_BRIDGE_BIN="$TMPDIR/connector-bridge" cargo test -p peppy-connector --test e2e_fake_network --locked
```

Without `PEPPY_CONNECTOR_BRIDGE_BIN` the test fails immediately with a message.

The `peppy_fakecontrol` tag is test-only. It enables a control hook that injects fake inbound messages, and only when `PEPPY_CONNECTOR_FAKE_CONTROL` is set. The default build ignores it. Never add the tag to a release build or a published image.

Third-party networks, such as WhatsApp, live in the companion repository `https://github.com/mattv8/peppy-plugins`, not here. Its bridge must keep the licence rules in `services/connector/bridge/check-licenses.sh`, and Peppy's own bridge must not link any GPL or AGPL module.

## Checks and audits

Run the full local CI-equivalent suite on macOS with full Xcode, Docker Compose, Python 3.11+, the pinned Rust/Node/pnpm tools, `shellcheck`, `gitleaks`, `git-cliff`, `cargo-deny` 0.20.2, `cargo-audit` 0.22.2, an `.env` created by `dev-setup`, Android SDK license consent, and Android builder prerequisites:

```sh
PEPPY_ACCEPT_ANDROID_LICENSES=1 just ci-test
```

It runs release and development tooling, source/dependency audits, Rust, browser, desktop, Tauri, disposable PostgreSQL/S3 integration, Android, and Swift binding checks. The integration fixtures are isolated and removed on exit. It does not publish, deploy, sign/package release artifacts, run instrumentation on an emulator, or replace the Linux/Windows/macOS CI matrix.

Run the smallest relevant check before relying on a change:

```sh
just cargo-fmt
just lint
just server-test
just contracts-check
just desktop-test
just android-test
just ios-test
just ffi-smoke
just connector-bridge-test
just connector-image-test
just audit-dependencies
just audit-secrets
```

Use `just integration-test` for Compose-backed persistence coverage. `just audit-dependencies` runs `cargo deny check licenses bans sources`, `cargo deny check advisories`, and validates upstream audit coverage for vendored crates via `infra/audit/check-vendored.py`. The vendored audit script invokes `cargo audit --deny warnings --file <lock>`, which fails on vulnerabilities, unmaintained packages, unsound packages, and yanked packages. Ensure `cargo-audit` version 0.22.2 is installed (`cargo install cargo-audit --version 0.22.2 --locked`); `just audit-dependencies` requires it. `just audit-secrets` uses `gitleaks` against current source, including untracked source while excluding ignored local credentials. In-memory protocol checks cover envelope/domain schemas; generated UniFFI bindings do not cover every REST adapter. Route changes need matching client changes and real-server integration checks.

Run final checks with `--locked`. Do not hand-edit `Cargo.lock`; only Cargo may resolve it. The root Cargo manifest and lockfile are shared integration files, so do not regenerate the root lockfile concurrently with another package change. Document verification precisely: name the command and platform, and mark unrun hardware, carrier, simulator, or native click-through steps. Keep reusable instructions in tracked documentation rather than session scratch files.

### CI timing

Rust and Android test job summaries show the slowest tests. The CI timing-report job summary shows job queue and run times. To inspect any run locally, authenticate `gh` and run `python3 .github/scripts/ci-timing-report.py run --repo mattv8/peppy-platform --run-id <id>`.

`preflight` collects the fast checks; heavy desktop, integration-test, Swift, container, and artifact jobs wait for it and skip when it fails. `gate` remains the only required check and stays red when a required job skips; workspace integration tests run in eight shards.

A `production` push reruns path-scoped validation unless verified reuse applies. Reuse requires all of these: the pushed tree equals the tree of a merged PR head whose PR CI passed `gate`; the production push does not change any gate-defining file (`ci.yml`, `ci-scope.sh`, `ci-gate.sh`, `ci-reuse.py`, or `ci-paths-filter.yml`); and the newest completed, non-cancelled nightly or dispatched full run on `production` passed `gate`. A red or missing full run disables reuse until a full run is green. The nightly scheduled full run on `production` refreshes that evidence. To force a full run now, dispatch CI on `production`. A dispatched run uses its own concurrency group, so it neither waits behind nor is displaced by production pushes. The `gate` job summary shows the decision: reused from a named run, or full validation with the reason. Pull-request runs skip the Intel macOS development bundle; staging, dispatched, and release builds include it.

## Dependency management

Declare shared JavaScript versions in the `catalog` in `pnpm-workspace.yaml` and use `catalog:` in package dependency declarations. Keep package-specific dependencies in their owning manifest and retain the root `pnpm-lock.yaml`. Catalog updates to React and react-dom change peer contracts; verify that `packages/desktop-ui/package.json` peer ranges remain compatible after catalog updates.

Declare shared Rust versions and paths in the root `[workspace.dependencies]` and inherit them with `workspace = true`. Keep package and target-specific feature flags local. The excluded Tauri workspace in `apps/desktop/src-tauri/` retains its separate manifest and `Cargo.lock`; Android and iOS retain their native dependency files. Shared Rust pins affect both the public-workspace consumers and the separate Tauri workspace and private peppy-platform repository; verify and refresh their lockfiles when core workspace dependency versions change.

## Security and recovery limits

The generated vault shared secret stays on clients. Enrollment supports manual proof of that secret and explicitly approved encrypted key transfer. The QR secret never reaches the server; the owner verifies the phone's authenticated claim before approval. React receives sanitized view models, not passwords, database keys or device credentials. Browser secret entry uses a dedicated bridge-owned form and worker; it is not equivalent to native OS secret isolation. SMS/MMS carrier transport is plaintext outside the application boundary. Keep transport acknowledgement, local durable receipt, application state, carrier submission, and delivery evidence separate. Do not automatically resend a carrier attempt with an uncertain outcome. Public attachment copies are explicit plaintext derivatives, separate from encrypted originals.

The optional same-server MCP worker uses a published image through `infra/compose/compose.mcp.yml`; use `infra/compose/compose.mcp-build.yml` after it for local builds. It has no public port. Keep its state and control volumes private; the API receives only a read-only control-token mount, while the worker alone receives the storage key and writable state. Do not replace those volumes with laptop-agent storage, pass worker secrets through environment variables, or use a worker URL supplied by a client. The runtime must initialize control and storage material safely in an owned empty volume, never overwrite existing key material, and fail closed when a durable binding is incomplete. `just contracts-check` verifies the generated MCP contract. `infra/docker/test-mcp-image.sh` verifies an already-built worker image with fresh disposable volumes, a read-only non-root startup, and a restart without exposing secret values; it does not start user services.

The optional connector worker (`infra/compose/compose.connector.yml`) runs the network bridge as a separate process with no published port and no egress except through the bridge container. The worker is `peppy-connector` (Rust), which holds the vault device, the bridge store key and the only server connection. `peppy-connector-bridge` (Go) is the only process with network egress, and keeps its store encrypted with a key that the Rust worker holds. The bridge receives that key and network message plaintext, so it must be trusted despite the socket UID and boot-token checks. Enabling the connector lets the worker decrypt the whole vault, so the desktop asks for confirmation first. Revoking the connector requests logout for the worker's recorded accounts. Independently verify provider logout before wiping the bridge store. For production pin independently verified `PEPPY_CONNECTOR_CORE_IMAGE` and `PEPPY_CONNECTOR_BRIDGE_IMAGE` digests; the core reference is required. See [services/connector/README.md](services/connector/README.md) for migration, cleanup, volumes, UIDs and limits.

Native clients enroll through first-run setup, the single Connect your phone QR, or shared-secret admission. Credential-file onboarding and the reversed computer-join flow are removed; credential serialization remains internal to protected storage. Snapshot history cannot execute carrier work. The Android shell remains companion-first: do not request the default-SMS role, `WRITE_SMS`, hidden APIs, or unverified RCS access. Do not claim store or carrier readiness from simulator or native-build results. Health routes must not disclose configuration, credentials, or dependency diagnostics. See [backup and restore guidance](.agents/ops/backup-restore.md) before backup, restore, key rotation, revocation, or recovery work. Do not use `docker compose down -v` as a recovery shortcut.

## Branches and pull requests

Branch from `production`, use Conventional Commit messages on each commit, and open a pull request to `production` (or use `staging` for prerelease integration). Pull requests are required for both `production` and `staging`. The `gate` check must pass and the branch must be up to date for everyone; use **Update branch** when needed. Production requires rebase merging because of linear history; staging also allows merge commits. Squash merges are disabled. Branches auto-delete after merging. PR CI runs only jobs affected by changed paths. A `production` push reuses the merged PR's validation only under the conditions in [CI timing](#ci-timing); otherwise it runs full validation. Pushes to `staging` publish prereleases after `gate`; production pushes advance the community edge image.

Review and merge rules for pull requests to `production` and `staging`:

- Every repository path has a code owner, `@mattv8`, from `.github/CODEOWNERS`. A code-owner approval is required before merge, and the approver must not be the last person who pushed to the branch. A new push dismisses earlier approvals, and changes without attribution need an extra approval.
- The `gate` CI check must pass, and the branch must be up to date. Use **Update branch** when needed.
- Allowed merge methods: production requires rebase merging because of linear history; staging also allows merge commits. Squash merges are disabled. Branches auto-delete after merging.
- Repository administrators have a pull-request-only review bypass. `@mattv8` is the sole current administrator. This exemption skips only the review rules above. It does not allow direct pushes, and the pull-request requirement and Required CI have no bypass.
- Force pushes to `production` are forbidden by its history ruleset unless a bypass applies. Deletion protection is a separate ruleset and remains unchanged.

### Maintainers: applying the rulesets

Ruleset baseline:

- Contribution review applies to `production` and `staging` and allows merge and rebase methods. It requires one code-owner approval, dismisses stale approvals after a push, requires an approver other than the last pusher, and requires an extra approval for unattributed changes. Its sole bypass actor is GitHub user `mattv8` (ID `9312603`) in `exempt` mode; this is not a repository-role bypass.
- The active Pull request required baseline also applies to `production` and `staging`. It requires pull requests with merge or rebase methods, has zero required approvals, does not require code-owner or last-push approval, and has no bypass actors. It prevents direct pushes even when `mattv8` is exempt from Contribution review.
- Existing history and deletion protections are separate rulesets. Do not remove or weaken them when applying the pull-request policy.

The payload files live in `.github/rulesets/`, including `pull-request-required.json` and `contribution-review.json`. An administrator activates them in GitHub repository settings or with the GitHub rulesets API. Apply them in this order so the mandatory no-bypass pull-request gate exists before the review exemption:

1. Create `.github/rulesets/pull-request-required.json` for both branches.
2. Update existing Contribution review ruleset `26088116` with `.github/rulesets/contribution-review.json`, replacing only its old repository-role bypass with the `mattv8` exemption.
3. Confirm Required CI and the separate history/deletion rulesets remain unchanged.

For API application, use the repository rulesets endpoint with each payload as its request body. Creation uses `repos/mattv8/peppy/rulesets`; the review update targets `repos/mattv8/peppy/rulesets/26088116`. The payload files do not change repository settings until an administrator applies them. Do not add a PR workflow or a personal-access-token workaround to apply them.

After activation, inspect the GitHub settings and API responses to confirm the exact refs, rule parameters, bypass actors, `gate` integration ID (app `15368`, strict mode), and active enforcement. Also verify that the separate history and deletion restrictions still exist. Test a pull request on each base branch before relying on the policy.

Required CI requires the `gate` check and has no bypass actors. A missing or failed `gate` freezes merges, including during an outage, unless an administrator makes an explicit, reviewed ruleset change. Do not replace it with path-filtered job contexts. Do not remove or weaken the history and deletion protections when applying the pull-request policy.

CODEOWNERS bootstrap: GitHub evaluates CODEOWNERS from the pull request's base branch. Code-owner enforcement cannot use this file for a target branch until `.github/CODEOWNERS` exists on that branch. Merge this bootstrap policy into each target base before treating code-owner review as active there.

After the `gate` and both production image publishers succeed, a production CI run dispatches the private `build-publish.yml` workflow with that run's source revision, run ID, attempt, and immutable image digests. An HTTP 204 only queues private verification and deployment; it is not deployment evidence. GitHub may coalesce pending private workflow runs, and duplicate delivery is safe because the private release pipeline is idempotent. To recover a failed dispatch, rerun the complete public CI workflow so the notifier and publisher evidence share one attempt, or manually dispatch the private workflow with the original successful evidence. Never use **Re-run failed jobs**: choose **Re-run all jobs**. Do not rerun only the notifier job. Configure the existing fine-grained PAT as the `PEPPY_AUTOMATION_TOKEN` repository secret in each repository; GitHub repository secrets are separate, so the same secret name does not share or prove equality of values. Public notifier steps inject that secret only as `GH_TOKEN`. Select both `mattv8/peppy` and `mattv8/peppy-platform` for the PAT, with Actions, Contents, Pull requests, and Commit statuses write permissions. Fine-grained repository permissions apply to every selected repository, not independently per repository: private dispatch needs Actions write, private pin automation needs Contents and Pull requests write, and public status writes need Commit statuses write. A leak can therefore grant these automation capabilities across both selected repositories. When you rotate the token before expiry, or revoke and replace it after exposure, update both repository secrets together. No periodic polling backs up a missed event.

## Commit messages and versioning

Use Conventional Commits (`type(scope): message`) to drive automatic version bumps. While major version is 0, the rules are: breaking changes bump minor; `feat`, `fix`, and `perf` bump patch; `docs`, `ci`, `build`, `refactor`, `test`, `chore`, and `style` do not bump. Mark breaking changes with `type!:` (for example `feat!:`) or a `BREAKING CHANGE:` footer; while the version is `0.x` they bump minor (from `1.0.0` onward, `feat` bumps minor and breaking changes bump major). Merge commits are ignored; unconventional non-merge subjects bump patch.

Moving to `1.0.0` is explicit: set the **Release** workflow's `version` input. After changing `infra/release/` or the release workflows, run `just release-test`.

## Troubleshooting

Run `just doctor` only when you need the full host-native prerequisite check; container-only server work can use the recipes above. If a command reports a missing output, build that surface first. If emulator selection is ambiguous, set `PEPPY_ANDROID_SERIAL`; if no AVD exists, create one explicitly in Android Studio or with SDK tooling. An isolated demo fails closed on credential or bootstrap validation and retains private per-run logs and `credential-metadata.json` under `.opencode/dev/artifacts/gateway-demo-*`; inspect those diagnostics privately. Do not dump, reuse, or edit authentication files or passphrases, and do not retry automatically. Do not reset volumes, credentials, or client stores automatically to recover from a failure.

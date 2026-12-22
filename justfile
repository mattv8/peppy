set shell := ["bash", "-euo", "pipefail", "-c"]
set positional-arguments
set dotenv-path := ".opencode/dev/android.env"
set dotenv-required := false

compose := "PEPPY_SERVER_IMAGE=${PEPPY_SERVER_IMAGE:-peppy-server:local} docker compose --env-file .env -f docker-compose.yml -f infra/compose/compose.build.yml"
dev_compose := "python3 infra/dev/dev_tls.py compose"
dev_prepare := "mkdir -p .opencode/dev/artifacts && chmod 700 .opencode/dev/artifacts && for cache in cargo pnpm target; do docker volume create peppy-dev-${cache}-$(id -u)-$(id -g) >/dev/null; done"
dev_prereq := "command -v docker >/dev/null || { echo 'docker is required for container development' >&2; exit 1; }; docker compose version >/dev/null || { echo 'docker compose is required for container development' >&2; exit 1; }; test -f .env || { echo '.env is required; run bash infra/dev/dev.sh dev-setup' >&2; exit 1; }"

default:
    @just --list

version *args:
    infra/release/compute-version.sh {{ args }}

release-test:
    infra/release/test-compute-version.sh
    infra/release/test-release-scripts.sh
    infra/release/test-elf-alignment.sh
    infra/release/test-android-signing.sh
    infra/release/test-android-distribution.sh
    infra/release/test-android-member-access.sh
    infra/release/test-android-smoke.sh
    infra/release/test-android-emulator-helpers.sh
    infra/release/linux-repository/test-linux-repository.sh
    bash infra/release/test-testflight.sh

release-testflight-test:
    bash infra/release/test-testflight.sh

doctor:
    @command -v cargo >/dev/null || { echo "cargo is required; install the pinned Rust toolchain" >&2; exit 1; }
    @command -v rustc >/dev/null || { echo "rustc is required; install the pinned Rust toolchain" >&2; exit 1; }
    @command -v node >/dev/null || { echo "node is required" >&2; exit 1; }
    @command -v pnpm >/dev/null || { echo "pnpm is required" >&2; exit 1; }
    @command -v docker >/dev/null || { echo "docker is required" >&2; exit 1; }
    @expected_rust=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml); actual_rust=$(rustc -V | awk '{print $2}'); test "$actual_rust" = "$expected_rust" || { echo "rustc $expected_rust is required (found $actual_rust)" >&2; exit 1; }
    @expected_node=$(tr -d '[:space:]' < .node-version); actual_node=$(node -p 'process.versions.node'); [[ "$actual_node" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && ".$actual_node." == ".$expected_node."* ]] || { echo "Node $expected_node is required (found $actual_node)" >&2; exit 1; }
    @test "$(pnpm --version)" = "12.30.1" || { echo "pnpm 12.30.1 is required" >&2; exit 1; }
    @cargo --version && pnpm --version && docker version && docker compose version
    @test -f .env || { echo ".env is required; copy .env.example and set synthetic development credentials" >&2; exit 1; }
    @{{ compose }} config --quiet
    @android_sdk="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"; if test -n "$android_sdk" && test -d "$android_sdk"; then echo "Android SDK: $android_sdk"; elif test -d "$HOME/Library/Android/sdk"; then echo "Android SDK: installed at $HOME/Library/Android/sdk but ANDROID_HOME/ANDROID_SDK_ROOT is not configured"; else echo "Android SDK: missing (required for just android-test)"; fi
    @if xcode-select -p >/dev/null 2>&1 && xcrun --sdk iphonesimulator --show-sdk-path >/dev/null 2>&1; then echo "iOS SDK: available"; else echo "iOS SDK: unavailable (full Xcode is required for an iOS simulator build)"; fi

dev-up:
    python3 infra/dev/migration_repair.py dev-up

_dev-up-build:
    {{ dev_prereq }}
    python3 infra/dev/dev_port.py validate .env
    python3 infra/dev/dev_tls.py prepare .env
    {{ dev_prepare }}
    {{ dev_compose }} build web dev

_dev-up-stop-writers:
    {{ compose }} rm --stop --force api migrate
    {{ dev_compose }} --teardown rm --stop --force web dev caddy

_dev-up-start:
    {{ dev_compose }} up --detach --wait --wait-timeout 1800 --force-recreate dev
    @echo "Development UI/API: $(python3 infra/dev/dev_port.py smoke-url .env)"

dev-down:
    python3 infra/dev/migration_repair.py dev-down

_dev-down-raw:
    {{ dev_prereq }}
    {{ compose }} rm --stop --force api migrate
    {{ dev_compose }} --teardown down

dev-setup:
    bash infra/dev/dev.sh dev-setup

dev-actions:
    bash infra/dev/dev.sh dev-actions

dev-start:
    bash infra/dev/dev.sh dev-setup
    just dev-up
    bash infra/dev/android.sh emulator
    just desktop-run

dev-build:
    {{ dev_prereq }}
    {{ dev_prepare }}
    {{ dev_compose }} run --rm --no-deps dev run build server

dev-test:
    {{ dev_prereq }}
    {{ dev_prepare }}
    {{ dev_compose }} run --rm --no-deps dev run test rust

dev-smoke:
    bash infra/dev/dev-smoke.sh

ci-test:
    bash infra/dev/ci-test.sh

dev-demo:
    bash infra/dev/dev.sh dev-demo

android-build *args:
    bash infra/dev/android.sh build "$@"

android-release-smoke *apks:
    bash infra/release/smoke-android-apk.sh "${PEPPY_ANDROID_SERIAL:?set PEPPY_ANDROID_SERIAL to an emulator serial}" "$@"

android-test:
    bash infra/dev/android.sh test

android-emulator:
    bash infra/dev/android.sh emulator

android-forward:
    bash infra/dev/android.sh forward

android-deploy:
    bash infra/dev/android.sh deploy

android-open:
    bash infra/dev/android.sh open

android-run:
    @test "${PEPPY_ACCEPT_ANDROID_LICENSES:-}" = 1 || { echo "PEPPY_ACCEPT_ANDROID_LICENSES=1 is required before Android build/deploy; review and accept Android SDK licenses first, then make the one-time setting in .opencode/dev/android.env" >&2; exit 1; }
    just dev-up
    bash infra/dev/android.sh build
    bash infra/dev/android.sh emulator
    bash infra/dev/android.sh deploy
    bash infra/dev/android.sh open

android-run-fast:
    @test "${PEPPY_ACCEPT_ANDROID_LICENSES:-}" = 1 || { echo "PEPPY_ACCEPT_ANDROID_LICENSES=1 is required before Android build/deploy; review and accept Android SDK licenses first, then make the one-time setting in .opencode/dev/android.env" >&2; exit 1; }
    bash infra/dev/android.sh run-fast

android-smoke:
    bash infra/dev/android.sh smoke

android-sms *args:
    bash infra/dev/android.sh sms "$@"

ios-run:
    bash infra/dev/ios.sh run

desktop-dev:
    bash infra/dev/desktop.sh dev

desktop-bundle:
    bash infra/dev/desktop.sh build

desktop-run:
    bash infra/dev/desktop.sh build && bash infra/dev/desktop.sh open

desktop-open:
    bash infra/dev/desktop.sh open

smoke-infra:
    @test -f .env || { echo ".env is required; copy .env.example and set synthetic development credentials" >&2; exit 1; }
    python3 infra/dev/dev_port.py validate .env
    {{ compose }} up --detach --wait
    @base_url=http://127.0.0.1:$(python3 infra/dev/dev_port.py port .env); curl --fail --silent --show-error "$base_url/healthz"; curl --fail --silent --show-error "$base_url/readyz"
    {{ compose }} run --rm api storage-check

cargo-fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace --locked

integration-test:
    just seaweedfs-entrypoint-test
    source infra/compose/test-env.sh; trap peppy_test_infra_down EXIT; peppy_test_infra_up; cargo test --workspace --locked

seaweedfs-entrypoint-test:
    bash infra/docker/test-seaweedfs-entrypoint.sh

server-test:
    cargo test -p peppy-server --locked

contracts-check:
    cargo run --locked -p peppy-plugin-api --bin generate-plugin-contracts -- --check
    cargo run --locked -p peppy-hosted-api --bin generate-connector-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-search-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-draft-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-conversation-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-attachment-retention-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-notification-dismissal-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-account-access-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-rcs-status-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-launch-progress-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-notification-activation-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-message-contracts -- --check
    cargo run --locked -p peppy-desktop-api --bin generate-gateway-contracts -- --check
    cargo run --locked -p peppy-tauri-command-manifest -- --check
    cargo run --locked -p peppy-hosted-api --bin generate-mcp-contracts -- --check
    cargo run --locked -p peppy-hosted-api --bin export-web-schema -- --check

desktop-build:
    pnpm --filter @peppy/desktop build
    node apps/desktop/scripts/check-no-fixtures.mjs

desktop-test:
    pnpm --filter @peppy/desktop-ui test & ui=$!; pnpm --filter @peppy/desktop test & app=$!; trap 'kill "$ui" "$app" 2>/dev/null' INT TERM; status=0; wait "$ui" || status=$?; wait "$app" || status=$?; exit "$status"

ffi-smoke:
    cargo build -p peppy-mobile-bindings --locked
    cargo run --locked -p peppy-mobile-bindings --features cli --bin uniffi-bindgen -- generate --no-format --library target/debug/libpeppy_mobile_bindings.dylib --language kotlin --out-dir apps/android/app/src/main/java
    cargo run --locked -p peppy-mobile-bindings --features cli --bin uniffi-bindgen -- generate --no-format --library target/debug/libpeppy_mobile_bindings.dylib --language swift --out-dir apps/ios/Generated
    cargo test -p peppy-mobile-bindings --locked
    cd apps/ios && DYLD_LIBRARY_PATH="$PWD/../../target/debug" swift run PeppyMobileSmoke

ios-test:
    cd apps/ios && DYLD_LIBRARY_PATH="$PWD/../../target/debug" swift test --no-parallel
    cd apps/ios && DYLD_LIBRARY_PATH="$PWD/../../target/debug" swift run PeppyMobileSmoke

ios-development-artifacts:
    bash infra/build/build-ios-artifacts.sh

storage-contract:
    @test -f .env || { echo ".env is required" >&2; exit 1; }
    {{ compose }} up --detach --wait
    {{ compose }} run --rm api storage-check

plugin-guest-fetch:
    cargo fetch --locked --manifest-path crates/plugin-runtime/guest/Cargo.toml

connector-image tag="peppy-connector:local":
    docker build -f infra/docker/connector.Dockerfile -t {{tag}} .

connector-image-test tag="peppy-connector:local":
    bash infra/docker/test-connector-image.sh {{tag}}

connector-bridge-test:
    cd services/connector/bridge && go test -race -count=1 ./... && go vet ./... && test -z "$(gofmt -l .)" && ./check-licenses.sh

audit-dependencies:
    cargo deny check licenses bans sources
    cargo deny check advisories
    cargo deny --manifest-path crates/plugin-runtime/guest/Cargo.toml --config deny.toml check licenses bans sources advisories
    cargo deny --manifest-path apps/desktop/src-tauri/Cargo.toml --config deny.toml check licenses bans sources advisories
    python3 infra/audit/check-vendored.py
    python3 infra/audit/check-advisory-exceptions.py

audit-secrets:
    @scan=$(mktemp -d); trap 'rm -rf "$scan"' EXIT; git ls-files -co --exclude-standard -z | tar --null -T - -cf - | tar -xf - -C "$scan"; gitleaks detect --source "$scan" --no-git --redact --exit-code 1 --config .gitleaks.toml

backup destination:
    ./infra/compose/backup.sh {{ quote(destination) }}

backup-restore-drill:
    bash infra/compose/test-fixtures.sh

restore archive project:
    PEPPY_RESTORE_MANIFEST_SHA256="${PEPPY_RESTORE_MANIFEST_SHA256:-}" ./infra/compose/restore.sh {{ quote(archive) }} {{ quote(project) }}

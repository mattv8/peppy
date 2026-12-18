#!/usr/bin/env ruby
# frozen_string_literal: true

require 'fileutils'
require 'open3'
require 'tmpdir'
require 'yaml'

root = File.expand_path('..', __dir__)
checker = File.join(root, 'scripts', 'check-ci-shards.rb')
workflow = File.join(root, 'workflows', 'ci.yml')
scope = File.join(root, 'scripts', 'ci-scope.sh')
gate = File.join(root, 'scripts', 'ci-gate.sh')
run = ->(workflow_path = workflow, scope_path = scope, gate_path = gate) { Open3.capture3('ruby', checker, '--workflow', workflow_path, '--scope', scope_path, '--gate', gate_path) }
_out, error, status = run.call
abort(error) unless status.success?
expected_errors = {
  'missing-root-shard' => 'root integration shards must be exactly 1..8',
  'unrestricted-reuse' => 'reuse must run only on production push',
  'shared-nightly-concurrency' => 'nightly and dispatched runs must use their own concurrency groups',
  'shared-dispatch-concurrency' => 'nightly and dispatched runs must use their own concurrency groups',
  'root-excludes-shard' => 'root integration matrix must have only shard coverage',
  'wrong-root-count' => 'root integration runner must use the literal eight-way matrix',
  'root-count-suffix' => 'root integration runner must use the literal eight-way matrix',
  'gate-evaluator-skipped' => 'gate evaluator must run and enforce its result',
  'gate-evaluator-tolerated' => 'gate evaluator must run and enforce its result',
  'preflight-evaluator-skipped' => 'preflight evaluator must run and enforce its result',
  'preflight-evaluator-tolerated' => 'preflight evaluator must run and enforce its result',
  'gate-job-tolerated' => 'gate evaluator must run and enforce its result',
  'direct-missing-preflight' => 'integration shards must require the build and integration scope',
  'direct-missing-result' => 'integration shards must require the build and integration scope',
  'gate-missing-preflight' => 'gate must need every validation job exactly once',
  'preflight-missing-job' => 'preflight needs are incorrect',
  'direct-missing-cancelled' => 'integration must use !cancelled()',
  'windows-scope-only' => 'desktop-windows must use !cancelled()',
  'gate-narrowed' => 'main gate must not be narrowed',
  'literal-desktop-runner' => 'desktop runner must bind each matrix leg index and count',
  'duplicate-windows-leg' => 'Windows shards must cover eight partitions',
  'duplicate-updater-windows' => 'full updater matrix must run once per desktop OS',
  'missing-gate-need' => 'gate must need every validation job exactly once',
  'timing-report-before-gate' => 'timing-report must follow gate',
  'missing-gate-env' => 'gate result is missing for frontend',
  'missing-gate-job' => 'ci-gate JOBS must match gate validation jobs',
  'frontend-overwrite' => 'frontend artifact must be SHA-bound and overwrite on reruns',
  'missing-shuffle' => 'frontend must run reproducibly seeded shuffled App tests',
  'missing-shuffle-seed' => 'frontend must run reproducibly seeded shuffled App tests',
  'missing-icon-test' => 'macOS tooling must run the icon generation test',
  'missing-testflight-test' => 'release tooling must run the TestFlight script tests',
  'skipped-required-frontend' => 'frontend must run whenever desktop validation is required',
  'missing-posix-installer' => 'desktop Linux/macOS legs must install verified cargo-nextest',
  'missing-windows-installer-test' => 'Windows build must test nextest installer',
  'updater-cache-saves' => 'desktop-updater Rust cache must be restore-only',
  'missing-updater-check' => 'desktop-updater must run cargo check before cargo test',
  'updater-without-bins' => 'desktop-updater must run cargo check before cargo test',
  'desktop-cache-saves-on-pr' => 'desktop Rust cache must save only from production',
  'mismatched-updater-shared-key' => 'desktop and desktop-updater must share the desktop Rust cache key',
  'missing-integration-archive-env' => 'integration shards must run the downloaded archive',
  'integration-shard-cache' => 'integration shards must not use rust-cache',
  'missing-integration-doctest' => 'integration-build must run workspace doctests',
  'integration-upload-no-overwrite' => 'integration-build must upload a short-lived SHA-bound archive',
  'rust-cache-without-cleanup' => 'rust must clean unpinned toolchains',
  'windows-archive-env' => 'Windows shards must run archive partitions',
  'windows-shard-cache' => 'every rust-cache job must be covered by toolchain cleanup checks',
  'windows-build-overwrite' => 'Windows archive must be short-lived and SHA-bound',
  'windows-build-cache-key' => 'Windows build must save its shared cache on production',
  'windows-shard-count' => 'Windows shards must run archive partitions',
  'desktop-deny-all-platforms' => 'desktop cargo-deny install and check must run only on Linux',
  'missing-windows-script-test' => 'Windows build must test tests/dev/windows-desktop.Tests.ps1',
  'missing-windows-expiry-diagnostic' => 'Windows shards must report archive download failure',
  'windows-check-saves-cache' => 'Windows check cache must be restore-only and match the build cache',
  'missing-windows-check' => 'Windows check must run cargo check instead of the build job',
  'missing-windows-updater-check' => 'Windows checks must run exactly once unconditionally and consecutively',
  'conditional-windows-updater-check' => 'Windows checks must run exactly once unconditionally and consecutively',
  'duplicate-windows-updater-check' => 'Windows checks must run exactly once unconditionally and consecutively',
  'reversed-windows-checks' => 'Windows checks must run exactly once unconditionally and consecutively',
  'conditional-updater-test' => 'desktop-updater must run cargo check before cargo test',
  'updater-check-excludes-macos' => 'desktop-updater must run cargo check before cargo test'
}.freeze
mutate = lambda do |name, workflow_change: nil, scope_change: nil, gate_change: nil|
  Dir.mktmpdir("ci-topology-#{name}") do |dir|
    workflow_copy = File.join(dir, 'ci.yml')
    scope_copy = File.join(dir, 'ci-scope.sh')
    gate_copy = File.join(dir, 'ci-gate.sh')
    FileUtils.cp(workflow, workflow_copy)
    FileUtils.cp(scope, scope_copy)
    FileUtils.cp(gate, gate_copy)
    [[workflow_copy, workflow_change], [scope_copy, scope_change], [gate_copy, gate_change]].each do |path, change|
      next unless change

      original = File.read(path)
      mutated = change.call(original)
      abort("topology mutation #{name} did not change #{path}") if mutated == original
      File.write(path, mutated)
    end
    YAML.safe_load(File.read(workflow_copy), aliases: true)
    _stdout, stderr, mutation_status = run.call(workflow_copy, scope_copy, gate_copy)
    abort("topology mutation #{name} unexpectedly passed") if mutation_status.success?
    abort("topology mutation #{name} produced unexpected stderr: #{stderr}") unless stderr.include?(expected_errors.fetch(name))
  end
end
mutate.call('missing-root-shard', workflow_change: ->(text) { text.sub('shard: [1, 2, 3, 4, 5, 6, 7, 8]', 'shard: [1, 2, 3, 4, 5, 6, 7]') })
mutate.call('unrestricted-reuse', workflow_change: ->(text) { text.sub("if: github.event_name == 'push' && github.ref == 'refs/heads/production'", 'if: true') })
mutate.call('shared-nightly-concurrency', workflow_change: ->(text) { text.sub("ci-${{ github.workflow }}-${{ github.event_name == 'schedule' && 'nightly' || github.event_name == 'workflow_dispatch' && format('dispatch-{0}', github.ref) || github.ref }}", 'ci-${{ github.workflow }}-${{ github.ref }}') })
mutate.call('shared-dispatch-concurrency', workflow_change: ->(text) { text.sub("ci-${{ github.workflow }}-${{ github.event_name == 'schedule' && 'nightly' || github.event_name == 'workflow_dispatch' && format('dispatch-{0}', github.ref) || github.ref }}", "ci-${{ github.workflow }}-${{ github.event_name == 'schedule' && 'nightly' || github.ref }}") })
mutate.call('root-excludes-shard', workflow_change: ->(text) { text.sub('shard: [1, 2, 3, 4, 5, 6, 7, 8]', "shard: [1, 2, 3, 4, 5, 6, 7, 8]\n        exclude:\n          - shard: 4") })
mutate.call('wrong-root-count', workflow_change: ->(text) { text.sub('workspace ${{ matrix.shard }} 8', 'workspace ${{ matrix.shard }} 3') })
mutate.call('root-count-suffix', workflow_change: ->(text) { text.sub('workspace ${{ matrix.shard }} 8', 'workspace ${{ matrix.shard }} 80') })
mutate.call('gate-evaluator-skipped', workflow_change: ->(text) { text.sub("      - name: Evaluate CI gate\n", "      - name: Evaluate CI gate\n        if: false\n") })
mutate.call('gate-evaluator-tolerated', workflow_change: ->(text) { text.sub("      - name: Evaluate CI gate\n", "      - name: Evaluate CI gate\n        continue-on-error: true\n") })
mutate.call('preflight-evaluator-skipped', workflow_change: ->(text) { text.sub("      - name: Evaluate preflight gate\n", "      - name: Evaluate preflight gate\n        if: false\n") })
mutate.call('preflight-evaluator-tolerated', workflow_change: ->(text) { text.sub("      - name: Evaluate preflight gate\n", "      - name: Evaluate preflight gate\n        continue-on-error: true\n") })
mutate.call('gate-job-tolerated', workflow_change: ->(text) { text.sub("  gate:\n", "  gate:\n    continue-on-error: true\n") })
mutate.call('direct-missing-preflight', workflow_change: ->(text) { text.sub('needs: [changes, integration-build, preflight]', 'needs: [changes, integration-build]') })
mutate.call('direct-missing-result', workflow_change: ->(text) { text.sub("needs.preflight.result == 'success' && needs.integration-build.result", "needs.integration-build.result") })
mutate.call('gate-missing-preflight', workflow_change: ->(text) { text.sub('container-image, development-artifacts, preflight]', 'container-image, development-artifacts]') })
mutate.call('preflight-missing-job', workflow_change: ->(text) { text.sub('needs: [changes, version, source-audit, development-tools, frontend, rust]', 'needs: [changes, version, source-audit, development-tools, frontend]') })
mutate.call('direct-missing-cancelled', workflow_change: ->(text) { text.sub('if: "!cancelled() && needs.preflight.result', 'if: "needs.preflight.result') })
mutate.call('windows-scope-only', workflow_change: ->(text) { text.sub(%q(if: "!cancelled() && needs.desktop-windows-build.result == 'success' && needs.changes.outputs.desktop_windows == 'true'"), %q(if: needs.changes.outputs.desktop_windows == 'true')) })
mutate.call('gate-narrowed', workflow_change: ->(text) { text.sub("      - name: Evaluate CI gate\n        env:\n", "      - name: Evaluate CI gate\n        env:\n          CI_GATE_JOBS: changes\n") })
mutate.call('literal-desktop-runner', workflow_change: ->(text) { text.sub('desktop ${{ matrix.index }} ${{ matrix.count }}', 'desktop 1 4') })
mutate.call('duplicate-windows-leg', workflow_change: ->(text) { text.sub('index: [1, 2, 3, 4, 5, 6, 7, 8]', 'index: [1, 2, 3, 4, 5, 6, 7, 7]') })
mutate.call('duplicate-updater-windows', scope_change: ->(text) { text.sub("DESKTOP_OS_MATRIX='[\"ubuntu-24.04\",\"macos-15\",\"windows-2025\"]'", "DESKTOP_OS_MATRIX='[\"ubuntu-24.04\",\"macos-15\",\"windows-2025\",\"windows-2025\"]'") })
mutate.call('missing-gate-need', workflow_change: ->(text) { text.sub(', frontend, desktop', ', desktop') })
mutate.call('timing-report-before-gate', workflow_change: ->(text) { text.sub("  timing-report:\n    needs: [gate]", "  timing-report:\n    needs: [changes]") })
mutate.call('missing-gate-env', workflow_change: ->(text) { text.sub("          FRONTEND_RESULT: ${{ needs.frontend.result }}\n          FRONTEND_REQUIRED: ${{ needs.changes.outputs.desktop }}\n          DESKTOP_RESULT:", "          FRONTEND_REQUIRED: ${{ needs.changes.outputs.desktop }}\n          DESKTOP_RESULT:") })
mutate.call('missing-gate-job', gate_change: ->(text) { text.sub(' frontend', '') })
mutate.call('frontend-overwrite', workflow_change: ->(text) { text.sub("          overwrite: true\n", '') })
mutate.call('missing-shuffle', workflow_change: ->(text) { text.sub('--sequence.shuffle', '--sequence.concurrent') })
mutate.call('missing-shuffle-seed', workflow_change: ->(text) { text.sub(' --sequence.seed="$GITHUB_RUN_ID"', '') })
mutate.call('missing-icon-test', workflow_change: ->(text) { text.sub('node --test packages/mobile-design/test/icon-generation.test.mjs', 'node --test missing-icon-test.mjs') })
mutate.call('missing-testflight-test', workflow_change: ->(text) { text.sub('infra/release/test-testflight.sh', 'infra/release/missing-testflight.sh') })
mutate.call('skipped-required-frontend', workflow_change: ->(text) { text.sub("    if: needs.changes.outputs.desktop == 'true'", '    if: false') })
mutate.call('missing-posix-installer', workflow_change: ->(text) { text.gsub('bash .github/scripts/install-cargo-nextest.sh', 'bash missing-cargo-nextest.sh') })
mutate.call('missing-windows-installer-test', workflow_change: ->(text) { text.sub('install-cargo-nextest.Tests.ps1', 'missing-cargo-nextest.Tests.ps1') })
updater_test_step = "      - run: 'bash .github/scripts/run-selected-tests.sh prefix updates:: -- cargo test --locked --no-default-features --manifest-path apps/desktop/src-tauri/Cargo.toml --lib --bins updates::'\n        shell: bash\n"
guest_fetch_steps = "      # After the cache restore: a restored registry index would otherwise hide the fetched guest crates.\n      - run: cargo fetch --locked --manifest-path crates/plugin-runtime/guest/Cargo.toml\n"
mutate.call('updater-cache-saves', workflow_change: ->(text) { text.sub("save-if: false\n          cache-on-failure: true\n#{guest_fetch_steps}      - if: runner.os != 'Windows'", "save-if: true\n          cache-on-failure: true\n#{guest_fetch_steps}      - if: runner.os != 'Windows'") })
mutate.call('missing-updater-check', workflow_change: ->(text) { text.sub("      - if: runner.os != 'Windows'\n        run: cargo check --locked --no-default-features --manifest-path apps/desktop/src-tauri/Cargo.toml\n", '') })
mutate.call('updater-without-bins', workflow_change: ->(text) { text.sub(updater_test_step, updater_test_step.sub(' --bins', '')) })
mutate.call('desktop-cache-saves-on-pr', workflow_change: ->(text) { text.sub("shared-key: ${{ matrix.os }}-desktop\n          workspaces: apps/desktop/src-tauri -> target\n          save-if: ${{ github.ref == 'refs/heads/production' }}", "shared-key: ${{ matrix.os }}-desktop\n          workspaces: apps/desktop/src-tauri -> target\n          save-if: true") })
mutate.call('mismatched-updater-shared-key', workflow_change: ->(text) { text.sub("shared-key: ${{ matrix.os }}-desktop\n          workspaces: apps/desktop/src-tauri -> target\n          save-if: false", "shared-key: ${{ matrix.os }}-updater\n          workspaces: apps/desktop/src-tauri -> target\n          save-if: false") })
mutate.call('missing-integration-archive-env', workflow_change: ->(text) { text.sub("          PEPPY_NEXTEST_ARCHIVE: ${{ runner.temp }}/workspace-tests.tar.zst\n", '') })
mutate.call('integration-shard-cache', workflow_change: ->(text) { text.sub("      - name: Run workspace integration tests\n", "      - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0\n      - name: Run workspace integration tests\n") })
mutate.call('missing-integration-doctest', workflow_change: ->(text) { text.sub("      - run: cargo test --workspace --locked --doc\n", '') })
mutate.call('integration-upload-no-overwrite', workflow_change: ->(text) { text.sub("          name: workspace-tests-${{ github.sha }}\n          path: ${{ runner.temp }}/workspace-tests.tar.zst\n          retention-days: 1\n          overwrite: true", "          name: workspace-tests-${{ github.sha }}\n          path: ${{ runner.temp }}/workspace-tests.tar.zst\n          retention-days: 1\n          overwrite: false") })
mutate.call('rust-cache-without-cleanup', workflow_change: ->(text) { text.sub("      - run: bash .github/scripts/remove-unpinned-rust-toolchains.sh 1.98.1\n        shell: bash\n", '') })
mutate.call('windows-archive-env', workflow_change: ->(text) { text.sub("          PEPPY_NEXTEST_ARCHIVE: ${{ runner.temp }}/desktop-tests.tar.zst\n", '') })
mutate.call('windows-shard-cache', workflow_change: ->(text) { text.sub("      - name: Run Windows desktop tests\n", "      - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0\n      - name: Run Windows desktop tests\n") })
mutate.call('windows-build-overwrite', workflow_change: ->(text) { text.sub("          name: desktop-tests-windows-${{ github.sha }}\n          path: ${{ runner.temp }}/desktop-tests.tar.zst\n          retention-days: 1\n          overwrite: true", "          name: desktop-tests-windows-${{ github.sha }}\n          path: ${{ runner.temp }}/desktop-tests.tar.zst\n          retention-days: 1\n          overwrite: false") })
mutate.call('windows-build-cache-key', workflow_change: ->(text) { text.sub('shared-key: windows-2025-desktop', 'shared-key: wrong') })
mutate.call('windows-shard-count', workflow_change: ->(text) { text.sub('desktop ${{ matrix.index }} 8', 'desktop ${{ matrix.index }} 7') })
mutate.call('desktop-deny-all-platforms', workflow_change: ->(text) { text.sub("      - if: runner.os == 'Linux'\n        run: cargo install cargo-deny", "      - run: cargo install cargo-deny") })
mutate.call('missing-windows-script-test', workflow_change: ->(text) { text.sub('tests/dev/windows-desktop.Tests.ps1', 'tests/dev/missing.Tests.ps1') })
mutate.call('missing-windows-expiry-diagnostic', workflow_change: ->(text) { text.sub('Desktop test archive unavailable; it expires after one day. Re-run all jobs.', 'Archive unavailable.') })
mutate.call('windows-check-saves-cache', workflow_change: ->(text) { text.sub("shared-key: windows-2025-desktop\n          workspaces: apps/desktop/src-tauri -> target\n          save-if: false", "shared-key: windows-2025-desktop\n          workspaces: apps/desktop/src-tauri -> target\n          save-if: true") })
windows_default_step = "      - run: cargo check --locked --manifest-path apps/desktop/src-tauri/Cargo.toml\n"
windows_updater_step = "      - run: cargo check --locked --no-default-features --manifest-path apps/desktop/src-tauri/Cargo.toml\n"
mutate.call('missing-windows-check', workflow_change: ->(text) { text.sub(windows_default_step + windows_updater_step, windows_updater_step) })
mutate.call('missing-windows-updater-check', workflow_change: ->(text) { text.sub(windows_default_step + windows_updater_step, windows_default_step) })
mutate.call('conditional-windows-updater-check', workflow_change: ->(text) { text.sub(windows_default_step + windows_updater_step, windows_default_step + windows_updater_step.sub('- run:', "- if: false\n        run:")) })
mutate.call('duplicate-windows-updater-check', workflow_change: ->(text) { text.sub(windows_default_step + windows_updater_step, windows_default_step + windows_updater_step * 2) })
mutate.call('reversed-windows-checks', workflow_change: ->(text) { text.sub(windows_default_step + windows_updater_step, windows_updater_step + windows_default_step) })
mutate.call('conditional-updater-test', workflow_change: ->(text) { text.sub(updater_test_step, updater_test_step.sub('- run:', "- if: runner.os != 'Windows'\n        run:")) })
mutate.call('updater-check-excludes-macos', workflow_change: ->(text) { text.sub("if: runner.os != 'Windows'\n        run: cargo check", "if: runner.os == 'Linux'\n        run: cargo check") })
puts 'CI topology mutation tests passed'

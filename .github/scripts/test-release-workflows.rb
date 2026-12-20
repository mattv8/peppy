#!/usr/bin/env ruby
# frozen_string_literal: true

require 'fileutils'
require 'json'
require 'open3'
require 'shellwords'
require 'tmpdir'
require 'yaml'

root = File.expand_path('..', __dir__)
load_workflow = ->(name) { YAML.load_file(File.join(root, 'workflows', name)) }
assert = ->(condition, message) { abort(message) unless condition }
immutable_action_ref = ->(uses, action) { uses.is_a?(String) && uses.match?(/\A#{Regexp.escape(action)}@[0-9a-f]{40}\z/) }

ci = load_workflow.call('ci.yml')
ci_jobs = ci.fetch('jobs')
assert.call(ci_jobs.key?('google-messages-go'), 'public CI must test the Google Messages Go module')
google_messages_go = ci_jobs.fetch('google-messages-go')
assert.call(google_messages_go.fetch('needs') == 'changes' && google_messages_go.fetch('if') == "needs.changes.outputs.android == 'true'", 'Google Messages Go checks must follow the Android path scope')
assert.call(google_messages_go.dig('defaults', 'run', 'working-directory') == 'apps/android/googlemessages', 'Google Messages Go commands must run in the module')
google_messages_steps = google_messages_go.fetch('steps')
google_messages_setup = google_messages_steps.find { |step| step['uses']&.start_with?('actions/setup-go@') }
assert.call(google_messages_setup && google_messages_setup.fetch('uses').match?(/@\h{40}\z/) && google_messages_setup.dig('with', 'go-version') == '1.27.3' && google_messages_setup.dig('with', 'cache') == false, 'Google Messages CI must pin setup-go and the Go toolchain without saving shared caches')
assert.call(google_messages_steps.map { |step| step['run'] }.compact == ['./prepare-libgm.sh', 'go test -race ./...', 'go test -race go.mau.fi/mautrix-gmessages/pkg/libgm', 'go vet ./...', 'go vet go.mau.fi/mautrix-gmessages/pkg/libgm', 'test -z "$(gofmt -l .)"'], 'Google Messages CI must test and vet the patched libgm package explicitly alongside the module-wide checks')
assert.call(ci_jobs.fetch('gate').fetch('needs').include?('google-messages-go'), 'the CI gate must wait for Google Messages Go checks')
gate_environment = ci_jobs.fetch('gate').fetch('steps').find { |step| step['name'] == 'Evaluate CI gate' }.fetch('env')
assert.call(gate_environment.fetch('GOOGLE_MESSAGES_GO_RESULT') == '${{ needs.google-messages-go.result }}' && gate_environment.fetch('GOOGLE_MESSAGES_GO_REQUIRED') == '${{ needs.changes.outputs.android }}', 'the Go result must be evaluated by the common required-job gate')
assert.call(ci_jobs.fetch('desktop').fetch('timeout-minutes') == 60, 'public CI desktop must allow 60 minutes uniformly for native cold-cache builds')
repository_root = File.expand_path('../..', __dir__)
desktop_linux_setup_steps = ci_jobs.fetch('desktop').fetch('steps').select { |step| step['run']&.include?('install-apt-packages.sh') }
assert.call(desktop_linux_setup_steps.length == 1, 'desktop must have exactly one Linux package installer call')
desktop_linux_setup_step = desktop_linux_setup_steps.first
assert.call(desktop_linux_setup_step['if'] == "runner.os == 'Linux'" && desktop_linux_setup_step['timeout-minutes'] == 30, 'desktop Linux package installation must stay Linux-only and bounded to 30 minutes')
desktop_linux_setup = desktop_linux_setup_step.fetch('run')
desktop_linux_packages = %w[build-essential pkg-config libsqlite3-dev libssl-dev libsodium-dev libsecret-1-dev libdbus-1-dev libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev]
apt_options = '-o Acquire::Retries=3 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 -o DPkg::Lock::Timeout=120'
Dir.mktmpdir('desktop-apt-index-refresh') do |fixture|
  bin = File.join(fixture, 'bin')
  FileUtils.mkdir_p(bin)
  File.write(File.join(bin, 'timeout'), <<~'RUBY')
    #!/usr/bin/env ruby
    require 'timeout'
    ARGV.shift if ARGV.first.start_with?('--kill-after=')
    seconds = ARGV.shift.to_f
    pid = Process.spawn(*ARGV, pgroup: true)
    begin
      Timeout.timeout(seconds) { Process.wait(pid) }
      exit $?.exitstatus
    rescue Timeout::Error
      Process.kill('KILL', -pid)
      Process.wait(pid)
      exit 124
    end
  RUBY
  File.chmod(0o755, File.join(bin, 'timeout'))
  File.write(File.join(bin, 'sudo'), <<~'SH')
    #!/bin/bash
    set -euo pipefail
    if [[ "$1" != du ]]; then printf '%s\n' "$*" >> "$PEPPY_TEST_SUDO_LOG"; fi
    exec "$@"
  SH
  File.write(File.join(bin, 'apt-get'), <<~'SH')
    #!/bin/bash
    set -euo pipefail
    printf '%s\n' "$*" >> "$PEPPY_TEST_APT_LOG"
    while [[ "${1:-}" == -o ]]; do shift 2; done
    case "$1" in
      update)
        # Modelled APT behaviour: without --error-on=any a failed index refresh only warns and succeeds.
        strict=false
        for argument in "$@"; do
          [[ "$argument" == --error-on=any ]] && strict=true
        done
        if [[ -n "${APT_UPDATE_FAILURE:-}" ]]; then
          echo 'E: Failed to fetch http://archive.ubuntu.com/ubuntu/dists/noble-updates/InRelease  503' >&2
          if [[ "$strict" == true ]]; then
            exit 100
          fi
          echo 'W: Some index files failed to download. They have been ignored, or old ones used instead.' >&2
        fi
        ;;
      install)
        # Only the final package install may fail; the download-only phase must still succeed.
        if [[ " $* " != *" --download-only "* && -n "${APT_INSTALL_FAILURE:-}" ]]; then
          exit 42
        fi
        ;;
      *)
        exit 97
        ;;
    esac
  SH
  File.write(File.join(bin, 'dpkg-query'), "#!/bin/bash\nprintf 'not-installed'\n")
  # A constant size means no attempt ever makes progress, so the stagnation rule decides every failure.
  File.write(File.join(bin, 'du'), "#!/bin/bash\nprintf '0\\t%s\\n' \"${*: -1}\"\n")
  [File.join(bin, 'sudo'), File.join(bin, 'apt-get'), File.join(bin, 'dpkg-query'), File.join(bin, 'du')].each { |path| File.chmod(0o755, path) }
  etc_apt = File.join(fixture, 'etc-apt')
  FileUtils.mkdir_p(File.join(etc_apt, 'sources.list.d'))
  File.write(File.join(etc_apt, 'sources.list.d', 'ubuntu.sources'), <<~'SOURCES')
    Types: deb
    URIs: http://archive.ubuntu.com/ubuntu/
    Suites: noble noble-updates
    Components: main universe
  SOURCES
  run_linux_setup = lambda do |environment|
    sudo_log = File.join(fixture, 'sudo.log')
    apt_log = File.join(fixture, 'apt.log')
    [sudo_log, apt_log].each { |path| File.write(path, '') }
    _, stderr, status = Open3.capture3(
      { 'PEPPY_APT_ETC_DIR' => etc_apt }.merge(environment).merge('PATH' => "#{bin}:#{ENV.fetch('PATH')}", 'PEPPY_APT_RETRY_PAUSE_SECONDS' => '0', 'PEPPY_TEST_SUDO_LOG' => sudo_log, 'PEPPY_TEST_APT_LOG' => apt_log),
      'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', desktop_linux_setup,
      chdir: repository_root
    )
    raw_sudo_calls = File.readlines(sudo_log, chomp: true)
    raw_apt_calls = File.readlines(apt_log, chomp: true)
    if raw_apt_calls.empty?
      [status, stderr, raw_sudo_calls, raw_apt_calls]
    else
      match = raw_apt_calls.first.match(/\A#{Regexp.escape(apt_options)} (-o Dir::Etc::sourcelist=(\/tmp\/peppy-apt-sources\.[^\/\s]+)\/sources\.list -o Dir::Etc::sourceparts=\2\/sources\.list\.d) /)
      assert.call(!match.nil?, "expected scoped APT source flags on apt-get call, got: #{raw_apt_calls.first}")
      scoped_flag = match[1]
      scoped_dir = match[2]
      assert.call(!File.exist?(scoped_dir), "expected temporary scoped APT source directory #{scoped_dir} to be cleaned up")
      assert.call(raw_apt_calls.all? { |call| call.start_with?("#{apt_options} #{scoped_flag} ") }, "every apt-get call must scope sources identically: #{raw_apt_calls.inspect}")
      assert.call(raw_sudo_calls.all? { |call| call.include?("apt-get #{apt_options} #{scoped_flag} ") }, "every sudo call must forward scoped APT sources: #{raw_sudo_calls.inspect}")
      stripped_prefix = "#{apt_options} #{scoped_flag} "
      apt_calls = raw_apt_calls.map { |call| call.sub(stripped_prefix, "#{apt_options} ") }
      sudo_calls = raw_sudo_calls.map { |call| call.sub("apt-get #{stripped_prefix}", "apt-get #{apt_options} ") }
      [status, stderr, sudo_calls, apt_calls]
    end
  end
  update_call = "#{apt_options} update --error-on=any"
  download_call = "#{apt_options} install --yes --download-only #{desktop_linux_packages.join(' ')}"
  install_call = "#{apt_options} install --yes #{desktop_linux_packages.join(' ')}"
  sudo_wraps_apt = ->(sudo_calls, apt_calls) { sudo_calls.length == apt_calls.length && sudo_calls.zip(apt_calls).all? { |sudo, apt| sudo.end_with?("apt-get #{apt}") } }

  status, stderr, sudo_calls, apt_calls = run_linux_setup.call('APT_UPDATE_FAILURE' => '1')
  assert.call(status.exitstatus == 100 && apt_calls == [update_call] * 3 && sudo_wraps_apt.call(sudo_calls, apt_calls) && apt_calls.none? { |call| call.include?(' install ') }, "Linux desktop setup must fail closed on every strict APT index refresh attempt before installing packages: #{stderr}")

  status, stderr, sudo_calls, apt_calls = run_linux_setup.call({})
  assert.call(status.success? && apt_calls == [update_call, download_call, install_call] && sudo_wraps_apt.call(sudo_calls, apt_calls) && sudo_calls[0..1].all? { |call| call.start_with?('timeout --kill-after=15s ') } && !sudo_calls[2].include?('timeout'), "healthy Linux desktop setup must refresh strictly, download within bounds, then install the existing package list unbounded: #{stderr}")

  status, stderr, _, apt_calls = run_linux_setup.call('APT_INSTALL_FAILURE' => '1')
  assert.call(status.exitstatus == 42 && apt_calls == [update_call, download_call, install_call], "Linux desktop package installation failure must propagate: #{stderr}")

  empty_etc = File.join(fixture, 'empty-etc-apt')
  FileUtils.mkdir_p(empty_etc)
  status, stderr, sudo_calls, apt_calls = run_linux_setup.call('PEPPY_APT_ETC_DIR' => empty_etc)
  assert.call(status.exitstatus == 2 && sudo_calls.empty? && apt_calls.empty? && stderr.include?('no official Ubuntu or Debian apt archive sources found'), "Linux desktop setup must fail closed before invoking apt-get when no official distro archive sources exist: #{stderr}")
end
installer_workflows = %w[ci.yml build-artifacts.yml test-android.yml].to_h { |name| [name, load_workflow.call(name)] }
installer_steps = installer_workflows.flat_map do |name, workflow|
  workflow.fetch('jobs').flat_map { |job_name, job| job.fetch('steps', []).map { |step| [name, job_name, step] } }
end
assert.call(installer_steps.none? { |_, _, step| step['run'].to_s.include?('apt-get') }, 'workflows must not invoke apt-get directly; they must use install-apt-packages.sh')
bounded_installer_steps = installer_steps.select { |_, _, step| step['run'].to_s.include?('install-apt-packages.sh') }
assert.call(bounded_installer_steps.length == 16, "every Linux apt call site must use install-apt-packages.sh; expected exactly one per Linux job that installs build dependencies (16 across ci, build-artifacts and test-android), found #{bounded_installer_steps.length}")
assert.call(bounded_installer_steps.all? { |_, _, step| step['timeout-minutes'].is_a?(Integer) && step['timeout-minutes'] <= 30 }, 'every install-apt-packages.sh step must have an integer timeout of at most 30 minutes')
%w[desktop-windows-build desktop-windows-check desktop-windows].each do |job|
  assert.call(ci_jobs[job]&.fetch('timeout-minutes') == 60, "#{job} must retain a 60-minute timeout")
end
android_ci = load_workflow.call('test-android.yml')
android_ci_jobs = android_ci.fetch('jobs')
android_call = ci_jobs.fetch('android')
assert.call(android_call.fetch('needs') == 'changes' && android_call.fetch('if') == "needs.changes.outputs.android == 'true'", 'public Android CI must retain the Android path scope')
assert.call(android_call.fetch('uses') == './.github/workflows/test-android.yml', 'public Android CI must call the reusable Android validator')
assert.call((android_call.keys & %w[runs-on timeout-minutes steps with secrets]).empty?, 'the Android reusable-workflow call must not declare invalid runner, timeout, step, input, or secret fields')
assert.call(android_ci.fetch(true).fetch('workflow_call').nil?, 'Android validation must expose a no-input, no-secret callable interface')
android_preparation = android_ci_jobs.fetch('android-native-preparation')
android_ci_steps = android_preparation.fetch('steps')
android_ci_go = android_ci_steps.find { |step| step['uses']&.start_with?('actions/setup-go@') }
android_rust_cache = android_ci_steps.find { |step| step['uses']&.start_with?('Swatinem/rust-cache@') }
android_rust_cache_ok = lambda do |workflow|
  step = workflow.fetch('jobs').fetch('android-native-preparation').fetch('steps').find { |candidate| candidate['uses']&.start_with?('Swatinem/rust-cache@') }
  with = step&.fetch('with', nil)
  with.is_a?(Hash) && with['shared-key'] == 'ubuntu-24.04-android-ndk-27.2.12479018-android' && !with.key?('key') && with['save-if'] == "${{ github.event_name == 'push' && github.ref == 'refs/heads/production' }}"
end
assert.call(android_rust_cache_ok.call(android_ci), 'Android producer Rust cache must use the shared key and production-push save guard that match the production Android cache')
android_ci_aar = android_ci_steps.find { |step| step['name'] == 'Build Google Messages AAR and licenses' }
assert.call(android_ci_go && android_ci_go.fetch('uses') == 'actions/setup-go@d8cbb8045d7f43706b9177cceb36c1f91a6644d5' && android_ci_go.fetch('with') == { 'go-version' => '1.27.3', 'cache' => false }, 'Android preparation must pin Go 1.27.3 without a shared cache')
assert.call(android_ci_aar && android_ci_aar.fetch('run').include?('export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"') && android_ci_aar.fetch('run').include?('apps/android/googlemessages/build-aar.sh') && android_ci_aar.fetch('run').include?('apps/android/googlemessages/check-licenses.sh') && android_ci_aar.fetch('run').include?('apps/android/googlemessages/check-licenses-test.sh'), 'Android preparation must build the Google Messages AAR and run its license checks with the pinned NDK')
android_gradle_preflight = android_ci_steps.find { |step| step['id'] == 'gradle-resolution-preflight' }
android_gradle_preflight_index = android_ci_steps.index(android_gradle_preflight)
android_gradle_diagnostic = android_ci_steps.find { |step| step['id'] == 'gradle-resolution-diagnostic' }
android_gradle_diagnostic_index = android_ci_steps.index(android_gradle_diagnostic)
android_sdk_index = android_ci_steps.index { |step| step['name'] == 'Install Android SDK and NDK' }
android_aar_index = android_ci_steps.index(android_ci_aar)
android_native_index = android_ci_steps.index { |step| step['name'] == 'Verify and build Android native libraries' }
assert.call(!android_gradle_preflight_index.nil? && !android_sdk_index.nil? && !android_aar_index.nil? && !android_native_index.nil? && android_sdk_index < android_gradle_preflight_index && android_gradle_preflight_index < android_aar_index && android_gradle_preflight_index < android_native_index, 'Android preparation must run strict Gradle resolution after SDK installation and before any native build')
assert.call(android_gradle_preflight && android_gradle_preflight.fetch('working-directory') == 'apps/android' && Shellwords.shellsplit(android_gradle_preflight.fetch('run')) == %w[./gradlew --no-daemon --console=plain --dependency-verification=strict --info buildEnvironment] && !android_gradle_preflight.key?('continue-on-error') && !android_gradle_preflight.key?('if'), 'Gradle resolution preflight must run strict buildEnvironment in apps/android without continue-on-error or a guard')
assert.call(!android_gradle_diagnostic_index.nil? && android_gradle_diagnostic_index == android_gradle_preflight_index + 1 && android_gradle_diagnostic.fetch('if') == "${{ failure() && steps.gradle-resolution-preflight.outcome == 'failure' }}" && android_gradle_diagnostic.fetch('working-directory') == 'apps/android' && !android_gradle_diagnostic.key?('continue-on-error'), 'Gradle resolution diagnostic must immediately follow the preflight and run only when that preflight fails')
gradle_diagnostic_script = android_gradle_diagnostic.fetch('run')
mutates_gradle_cache = ->(script) { script.match?(/\b(cp|rsync|rm)\b|--refresh(?:-dependencies)?\b/) }
assert.call(!mutates_gradle_cache.call(gradle_diagnostic_script), 'Gradle resolution diagnostic must not copy, delete, or refresh dependency metadata')
Dir.mktmpdir('peppy-android-gradle-diagnostic') do |fixture|
  project = File.join(fixture, 'apps', 'android')
  FileUtils.mkdir_p(project)
  gradlew = File.join(project, 'gradlew')
  File.write(gradlew, <<~'SH')
    #!/usr/bin/env bash
    set -euo pipefail
    printf 'home=%s\n' "$GRADLE_USER_HOME" >> "$PEPPY_TEST_GRADLE_CAPTURE"
    printf 'arg=%s\n' "$@" >> "$PEPPY_TEST_GRADLE_CAPTURE"
  SH
  File.chmod(0o755, gradlew)
  runner_temp = File.join(fixture, 'runner-temp')
  FileUtils.mkdir_p(runner_temp)
  source_home = File.join(fixture, 'home', '.gradle')
  source_wrapper = File.join(source_home, 'wrapper')
  FileUtils.mkdir_p(File.join(source_wrapper, 'dists', 'gradle-9.9.1'))
  File.write(File.join(source_wrapper, 'dists', 'gradle-9.9.1', 'marker'), "wrapper\n")
  FileUtils.mkdir_p(File.join(source_home, 'caches', 'modules-2'))
  File.write(File.join(source_home, 'caches', 'modules-2', 'metadata-marker'), "cache\n")
  snapshot = ->(directory) { Dir.glob(File.join(directory, '**', '*'), File::FNM_DOTMATCH).sort.map { |path| [path, File.lstat(path).ftype, File.file?(path) ? File.read(path) : nil] } }
  source_before = snapshot.call(source_home)
  run_diagnostic = lambda do |name, extra_environment|
    capture = File.join(fixture, "#{name}-capture.txt")
    environment = { 'GRADLE_USER_HOME' => nil, 'HOME' => File.join(fixture, 'home'), 'RUNNER_TEMP' => runner_temp, 'PATH' => ENV.fetch('PATH'), 'PEPPY_TEST_GRADLE_CAPTURE' => capture }.merge(extra_environment)
    _, stderr, status = Open3.capture3(environment, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', gradle_diagnostic_script, chdir: project)
    lines = status.success? && File.exist?(capture) ? File.readlines(capture, chomp: true) : []
    [status, stderr, lines]
  end
  fresh_home_of = ->(lines) { lines.find { |line| line.start_with?('home=') }&.delete_prefix('home=') }
  expected_arguments = lambda do |fresh_home|
    ['arg=--no-daemon', 'arg=--console=plain', 'arg=--dependency-verification=strict', 'arg=--info', 'arg=--project-cache-dir', "arg=#{File.join(fresh_home, 'project-cache')}", 'arg=buildEnvironment']
  end

  status, stderr, lines = run_diagnostic.call('default', {})
  assert.call(status.success?, "Gradle resolution diagnostic must run the fresh comparison: #{stderr}")
  fresh_home = fresh_home_of.call(lines)
  assert.call(!fresh_home.nil? && fresh_home.start_with?(runner_temp) && fresh_home != source_home, 'Gradle resolution diagnostic must use a fresh home under RUNNER_TEMP')
  assert.call(lines.select { |line| line.start_with?('arg=') } == expected_arguments.call(fresh_home), 'Gradle resolution diagnostic must repeat the strict buildEnvironment invocation with an isolated project cache')
  assert.call(Dir.children(fresh_home) == ['wrapper'] && File.symlink?(File.join(fresh_home, 'wrapper')) && File.readlink(File.join(fresh_home, 'wrapper')) == source_wrapper, 'Gradle resolution diagnostic must share only the downloaded wrapper and copy no dependency metadata')
  assert.call(snapshot.call(source_home) == source_before, 'Gradle resolution diagnostic must not mutate the original Gradle cache')

  custom_home = File.join(fixture, 'custom-gradle-home')
  FileUtils.mkdir_p(File.join(custom_home, 'wrapper'))
  status, stderr, lines = run_diagnostic.call('custom', 'GRADLE_USER_HOME' => custom_home)
  assert.call(status.success?, "Gradle resolution diagnostic must honor GRADLE_USER_HOME: #{stderr}")
  fresh_home = fresh_home_of.call(lines)
  assert.call(File.readlink(File.join(fresh_home, 'wrapper')) == File.join(custom_home, 'wrapper'), 'Gradle resolution diagnostic must share the wrapper from an existing GRADLE_USER_HOME before overriding it')

  empty_home = File.join(fixture, 'empty-gradle-home')
  FileUtils.mkdir_p(empty_home)
  status, stderr, lines = run_diagnostic.call('empty', 'GRADLE_USER_HOME' => empty_home)
  assert.call(status.success?, "Gradle resolution diagnostic must run without a wrapper to share: #{stderr}")
  assert.call(Dir.children(fresh_home_of.call(lines)).empty?, 'Gradle resolution diagnostic must not create a dangling wrapper link')
end
debug_steps = android_ci_jobs.fetch('android-debug-unit-tests').fetch('steps')
debug_preparation = debug_steps.find { |step| step['name'] == 'Compile debug unit tests and prepare Robolectric runtimes' }
Dir.mktmpdir('debug-preparation-failure') do |fixture|
  project = File.join(fixture, 'apps', 'android')
  FileUtils.mkdir_p(project)
  File.write(File.join(project, 'gradlew'), "#!/bin/bash\nprintf '%s\\n' \"$@\" > \"$RUNNER_TEMP/debug-args\"\necho debug-failure >&2\nexit 42\n")
  FileUtils.chmod(0o755, File.join(project, 'gradlew'))
  stdout, stderr, status = Open3.capture3({ 'RUNNER_TEMP' => fixture }, 'bash', '-e', '-o', 'pipefail', '-c', debug_preparation.fetch('run'), chdir: project)
  log = File.join(fixture, 'debug-preparation.log')
  assert.call(status.exitstatus == 42 && stdout.include?('debug-failure') && File.exist?(log) && File.read(log).include?('debug-failure'), "debug preparation must capture output without suppressing exit 42: #{stderr}")
  assert.call(File.readlines(File.join(fixture, 'debug-args'), chomp: true) == %w[--console=plain --dependency-verification=strict --info :app:compileDebugUnitTestKotlin :app:prepareRobolectricDependencies], 'debug preparation must keep its strict tasks and include INFO logging')
end
debug_diagnostic = debug_steps.find { |step| step['id'] == 'debug-resolution-diagnostic' }
assert.call(debug_preparation['id'] == 'debug-preparation' && debug_diagnostic && debug_steps.index(debug_diagnostic) == debug_steps.index(debug_preparation) + 1 && debug_diagnostic['if'] == "${{ failure() && steps.debug-preparation.outcome == 'failure' }}" && debug_diagnostic['timeout-minutes'].to_i.between?(1, 5) && !debug_preparation.key?('continue-on-error'), 'debug diagnostic must immediately follow and only run on failed preparation')
sideload_steps = android_ci_jobs.fetch('android-sideload-unit-tests').fetch('steps')
sideload_test = sideload_steps.find { |step| step['id'] == 'sideload-tests' }
sideload_diagnostic = sideload_steps.find { |step| step['id'] == 'sideload-resolution-diagnostic' }
assert.call(sideload_test && sideload_diagnostic, 'sideload tests and resolution diagnostic must have stable step IDs')
assert.call(sideload_steps.index(sideload_diagnostic) == sideload_steps.index(sideload_test) + 1 && sideload_diagnostic['if'] == "${{ failure() && steps.sideload-tests.outcome == 'failure' }}" && sideload_diagnostic['timeout-minutes'].to_i.between?(1, 5) && !sideload_test.key?('continue-on-error'), 'sideload diagnostic must be bounded and run only after the original test fails')
test_script = sideload_test.fetch('run')
assert.call(test_script.include?('set -o pipefail') && test_script.include?('2>&1 | tee') && test_script.scan('--info').length == 2 && test_script.scan('--dependency-verification=strict').length == 2, 'sideload test logging must preserve pipeline failure and strict informative Gradle invocations')
link_flag_count = ->(job) { job.fetch('steps').sum { |step| step.fetch('run', '').scan('-PpeppyGoogleMessagesLink=true').length } }
assert.call(link_flag_count.call(android_ci_jobs.fetch('android-sideload-unit-tests')) == 0 && link_flag_count.call(android_ci_jobs.fetch('android-debug-unit-tests')) == 0, 'the default sideload and debug unit-test jobs must stay link-off')
link_job = android_ci_jobs.fetch('android-sideload-link-unit-tests')
link_test = link_job.fetch('steps').find { |step| step['name'] == 'Run Android sideload unit tests with Google Messages link' }
link_argv = ['../../.github/scripts/run-with-jvm-watchdog.sh', '180', '1500', '--', './gradlew', '--console=plain', '--dependency-verification=strict', '-PpeppyGoogleMessagesLink=true', ':app:testSideloadUnitTest', '--rerun']
link_prep = link_job.fetch('steps').find { |step| step['id'] == 'sideload-link-preparation' }
link_prep_argv = ['./gradlew', '--console=plain', '--dependency-verification=strict', '--info', '-PpeppyGoogleMessagesLink=true', ':app:compileSideloadUnitTestKotlin', ':app:prepareRobolectricDependencies']
assert.call(link_prep && link_prep['working-directory'] == 'apps/android' && link_prep.fetch('run').include?("set -o pipefail\n") && link_prep.fetch('run').include?('2>&1 | tee "$RUNNER_TEMP/sideload-link-preparation.log"') && Shellwords.shellsplit(link_prep.fetch('run').lines.find { |line| line.include?('./gradlew') }.split('2>&1').first.strip) == link_prep_argv && link_job.fetch('steps').index(link_prep) == link_job.fetch('steps').index(link_test) - 1, 'the link job must compile link-on sideload tests and prepare Robolectric runtimes, unwatched and logged, immediately before the watched test step')
assert.call(link_test && Shellwords.shellsplit(link_test.fetch('run')) == link_argv && link_test['working-directory'] == 'apps/android' && link_job.fetch('timeout-minutes') == 35 && link_flag_count.call(link_job) == 2, 'the sideload link job must keep its watched link-on test with exact strict arguments, a 180 s stall / 1500 s cap, and a 35-minute job limit; the link flag appears exactly twice (prepare and test)')
assert.call(android_ci_jobs.fetch('android-native-preparation').fetch('steps').any? { |step| step.fetch('run', '').include?('apps/android/googlemessages/test-build-aar.sh') }, 'Android native preparation must test the AAR build script')
sideload_job = android_ci_jobs.fetch('android-sideload-unit-tests')
assert.call(sideload_job.fetch('timeout-minutes') == 35, 'the default sideload job must keep its 35-minute limit above its 1500 s cap and setup')
Dir.mktmpdir('sideload-test-failure') do |fixture|
  project = File.join(fixture, 'apps', 'android')
  scripts = File.join(fixture, '.github', 'scripts')
  FileUtils.mkdir_p([project, scripts])
  watchdog = File.join(scripts, 'run-with-jvm-watchdog.sh')
  File.write(watchdog, "#!/bin/bash\necho watchdog-failure >&2\nexit 42\n")
  FileUtils.chmod(0o755, watchdog)
  stdout, stderr, status = Open3.capture3({ 'RUNNER_TEMP' => fixture, 'PEPPY_NATIVE_RCS_KOTLIN_FIXTURE_DIR' => fixture }, 'bash', '-e', '-o', 'pipefail', '-c', test_script, chdir: project)
  assert.call(status.exitstatus == 42 && stdout.include?('watchdog-failure') && File.read(File.join(fixture, 'sideload-test.log')).include?('watchdog-failure'), "sideload logging must retain the original failing command status and output: #{stderr}")
end
[
  ['debug', debug_diagnostic, 'debugRuntimeClasspath', 'debug-preparation.log'],
  ['sideload', sideload_diagnostic, 'sideloadRuntimeClasspath', 'sideload-test.log']
].each do |name, diagnostic, configuration, log_name|
  Dir.mktmpdir("#{name}-diagnostic") do |fixture|
    project = File.join(fixture, 'apps', 'android')
    scripts = File.join(fixture, '.github', 'scripts')
    bin = File.join(fixture, 'bin')
    runner = File.join(fixture, 'runner')
    source = File.join(fixture, 'custom-home')
    FileUtils.mkdir_p([project, scripts, bin, runner, File.join(source, 'wrapper', 'dists'), File.join(source, 'init.d')])
    FileUtils.cp(File.join(__dir__, 'android-resolution-diagnostics.sh'), scripts)
    File.write(File.join(source, 'gradle.properties'), 'secret properties')
    File.write(File.join(source, 'init.d', 'example.gradle'), 'secret init')
    File.write(File.join(source, 'sentinel'), 'unchanged')
    File.write(File.join(runner, log_name), "https://repo.maven.apache.org/maven2/invalid.pom?secret=1\n" + (1..6).map { |n| "https://repo.maven.apache.org/maven2/org/example/lib/#{n}/lib-#{n}.pom" }.join("\n") + "\nhttps://evil.example/a.pom\n")
    File.write(File.join(project, 'gradlew'), <<~'SH')
      #!/bin/bash
      printf '%s\n' "$GRADLE_USER_HOME|$*" >> "$RUNNER_TEMP/calls"
      if [[ "$GRADLE_USER_HOME" == "$SOURCE_HOME" ]]; then
        echo '+--- example:original:1 FAILED'
        exit 0
      fi
      [[ -L "$GRADLE_USER_HOME/wrapper/dists" && ! -e "$GRADLE_USER_HOME/gradle.properties" && ! -e "$GRADLE_USER_HOME/init.d" ]] || exit 8
      echo '+--- example:fresh:1'
      exit 3
    SH
    FileUtils.chmod(0o755, File.join(project, 'gradlew'))
    File.write(File.join(bin, 'curl'), <<~'SH')
      #!/bin/bash
      printf '%s\n' "$*" >> "$RUNNER_TEMP/curl-calls"
      while [[ $# -gt 0 ]]; do
        if [[ "$1" == "--output" ]]; then shift; printf 'pom' > "$1"; fi
        shift
      done
      printf 200
    SH
    FileUtils.chmod(0o755, File.join(bin, 'curl'))
    env = { 'RUNNER_TEMP' => runner, 'GRADLE_USER_HOME' => source, 'SOURCE_HOME' => source, 'PATH' => "#{bin}:#{ENV.fetch('PATH')}" }
    before = Dir.glob(File.join(source, '**', '*'), File::FNM_DOTMATCH).sort.map { |path| [path, File.lstat(path).ftype, File.file?(path) ? File.read(path) : nil] }
    stdout, stderr, status = Open3.capture3(env, 'bash', '-e', '-o', 'pipefail', '-c', diagnostic.fetch('run'), chdir: project)
    assert.call(status.success?, "#{name} diagnostic fixture must finish: #{stderr}")
    calls = File.readlines(File.join(runner, 'calls'), chomp: true)
    assert.call(calls.length == 2 && calls[0] == "#{source}|--no-daemon --console=plain --dependency-verification=strict --info :app:dependencies --configuration #{configuration}" && calls[1].match?(%r{\A#{Regexp.escape(runner)}/[^|]+/home\|--no-daemon --console=plain --dependency-verification=strict --info --project-cache-dir #{Regexp.escape(runner)}/[^ ]+/project-cache :app:dependencies --configuration #{configuration}\z}), "#{name} graph comparison must use strict original then isolated fresh homes")
    fresh_home = calls[1].split('|', 2).first
    assert.call(File.readlink(File.join(fresh_home, 'wrapper', 'dists')) == File.join(source, 'wrapper', 'dists') && Dir.children(fresh_home) == ['wrapper'], 'fresh home must share only the downloaded wrapper')
    assert.call(stdout.match?(/original.*status=0.*FAILED.nodes=1/i) && stdout.match?(/fresh.*status=3.*FAILED.nodes=0/i), 'sideload graph results must distinguish process failures from FAILED nodes')
    curl_calls = File.readlines(File.join(runner, 'curl-calls'), chomp: true)
    expected_urls = (1..4).map { |n| "https://repo.maven.apache.org/maven2/org/example/lib/#{n}/lib-#{n}.pom" }
    assert.call(curl_calls.map { |call| call.split.last } == expected_urls && curl_calls.all? { |call| call.include?('--proto =https') && call.include?('--proto-redir =https') && call.include?('--connect-timeout 5') && call.include?('--max-time 15') }, 'Central probes must be limited and HTTPS-only with bounded timeouts, excluding URLs with query strings')
    after = Dir.glob(File.join(source, '**', '*'), File::FNM_DOTMATCH).sort.map { |path| [path, File.lstat(path).ftype, File.file?(path) ? File.read(path) : nil] }
    assert.call(after == before && stdout.include?('gradle.properties: present') && stdout.include?('init scripts present: true') && !stdout.include?('secret properties') && !stdout.include?('secret init'), 'diagnostic must preserve original files and report configuration presence only')
    _, _, invalid_status = Open3.capture3(env, 'bash', File.join(scripts, 'android-resolution-diagnostics.sh'), 'releaseRuntimeClasspath', File.join(runner, log_name), chdir: project)
    assert.call(!invalid_status.success? && File.readlines(File.join(runner, 'calls')).length == 2, 'diagnostic must reject unapproved configurations before running Gradle')
    File.write(File.join(bin, 'mktemp'), "#!/bin/bash\nprintf '%s\\n' \"$RUNNER_TEMP/failed-mktemp\"\nexit 17\n")
    FileUtils.chmod(0o755, File.join(bin, 'mktemp'))
    _, _, setup_status = Open3.capture3(env, 'bash', File.join(scripts, 'android-resolution-diagnostics.sh'), configuration, File.join(runner, log_name), chdir: project)
    assert.call(setup_status.exitstatus == 17 && File.readlines(File.join(runner, 'calls')).length == 2 && File.readlines(File.join(runner, 'curl-calls')).length == 4 && !File.exist?(File.join(runner, 'failed-mktemp')), 'diagnostic must stop immediately on failed temporary-directory setup')
  end
end
android_consumers = %w[android-debug-unit-tests android-sideload-unit-tests android-sideload-link-unit-tests android-release-unit-tests android-lint-and-assembly android-minified-smoke].map { |name| android_ci_jobs.fetch(name) }
preparation_steps = android_preparation.fetch('steps')
aar_index = preparation_steps.index { |step| step['name'] == 'Build Google Messages AAR and licenses' }
native_index = preparation_steps.index { |step| step['name'] == 'Verify and build Android native libraries' }
package_index = preparation_steps.index { |step| step.fetch('run', '').include?('android-ci-artifacts.sh package-artifact') }
assert.call(aar_index && native_index && package_index && aar_index < package_index && native_index < package_index, 'native artifacts must be packaged after both native producers')
assert.call(preparation_steps.none? { |step| step.fetch('run', '').include?(':app:testSideloadUnitTest') }, 'native preparation must not repeat the sideload unit tests')
assert.call(!link_test.key?('if') && !link_test.key?('continue-on-error'), 'the linked sideload suite must enforce the notices test on every Android run')
assert.call(android_consumers.all? { |job| job.fetch('needs') == 'android-native-preparation' }, 'every Android consumer must require native preparation')
assert.call(android_consumers.all? { |job| job.fetch('steps').any? { |step| step.dig('with', 'name') == 'android-native-${{ github.sha }}' } }, 'every Android consumer must download the SHA-bound native artifact')
android_packaging = android_ci_jobs.fetch('android-lint-and-assembly').fetch('steps').find { |step| step['name'] == 'Lint and assemble Android artifacts' }
android_info_command_steps = android_ci_jobs.fetch('android-lint-and-assembly').fetch('steps')
android_jvm_arguments = '-Dorg.gradle.jvmargs=-Xmx4096m -Dfile.encoding=UTF-8'
android_info_commands = {
  'Lint and assemble Android artifacts' => ['./gradlew', '--console=plain', '--dependency-verification=strict', '--info', '--stacktrace', android_jvm_arguments, '--max-workers=2', '-PpeppyGoogleMessagesLink=true', ':app:verifyReleaseManifestSecurity', ':app:lintDebug', ':app:lintSideload', ':app:assembleDebug', ':app:assembleDebugAndroidTest', ':app:assembleSideload', ':app:verifySideloadGoogleMessagesLink'],
  'Compile release with Google Messages link' => ['./gradlew', '--console=plain', '--dependency-verification=strict', '--info', '--stacktrace', android_jvm_arguments, '--max-workers=2', ':app:compileReleaseKotlin', '-PpeppyDistribution=play', '-PpeppyGoogleMessagesLink=true']
}
assert.call(android_ci_jobs.fetch('android-lint-and-assembly').fetch('steps').none? { |step| step.fetch('run', '').include?(':app:testReleaseUnitTest') }, 'the lint job must not run the release suite; it lives in android-release-unit-tests so the lint job stays within its 20-minute limit')
release_test = android_ci_jobs.fetch('android-release-unit-tests').fetch('steps').find { |step| step['name'] == 'Run Android release unit tests' }
assert.call(release_test && Shellwords.shellsplit(release_test.fetch('run')) == ['../../.github/scripts/run-with-jvm-watchdog.sh', '180', '1500', '--', './gradlew', '--console=plain', '--dependency-verification=strict', ':app:testReleaseUnitTest'] && release_test['working-directory'] == 'apps/android' && android_ci_jobs.fetch('android-release-unit-tests').fetch('timeout-minutes') == 40, 'the release unit-test job must run the default-off release suite with strict arguments under a 180 s stall / 1500 s cap in a 40-minute job')
Dir.mktmpdir('android-lint-assembly-info') do |fixture|
  project = File.join(fixture, 'apps', 'android')
  FileUtils.mkdir_p(project)
  File.write(File.join(project, 'gradlew'), <<~'SH')
    #!/usr/bin/env bash
    set -euo pipefail
    printf '%s\0' "$@" > "$PEPPY_TEST_GRADLE_ARGS"
    echo fake-gradle-stdout
    echo fake-gradle-stderr >&2
    exit "${PEPPY_TEST_GRADLE_STATUS:-0}"
  SH
  FileUtils.chmod(0o755, File.join(project, 'gradlew'))
  android_info_commands.each_with_index do |(name, expected_argv), index|
    step = android_info_command_steps.find { |candidate| candidate['name'] == name }
    assert.call(!step.nil? && Shellwords.shellsplit(step.fetch('run')) == expected_argv, "#{name} must keep its exact Gradle arguments and add --info")
    run = step.fetch('run')
    capture = File.join(fixture, "gradle-#{index}.args")
    env = { 'PATH' => ENV.fetch('PATH'), 'PEPPY_TEST_GRADLE_ARGS' => capture }
    stdout, stderr, status = Open3.capture3(env, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', run, chdir: project)
    assert.call(status.success? && stdout.include?('fake-gradle-stdout') && stderr.include?('fake-gradle-stderr'), "#{name} must succeed and keep Gradle output visible: #{stderr}")
    assert.call(File.binread(capture).split("\0") == expected_argv.drop(1), "#{name} must pass exactly the expected Gradle arguments")
    failed_stdout, failed_stderr, failed_status = Open3.capture3(env.merge('PEPPY_TEST_GRADLE_STATUS' => '42'), 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', run, chdir: project)
    assert.call(failed_status.exitstatus == 42 && failed_stdout.include?('fake-gradle-stdout') && failed_stderr.include?('fake-gradle-stderr'), "#{name} must keep Gradle failure status 42 fatal with visible output")
  end
end
assert.call(!android_packaging.nil?, 'Android validation must retain the lint and packaging step')
android_packaging_command = Shellwords.shellsplit(android_packaging.fetch('run'))
android_packaging_flags = android_packaging_command.reject { |token| token.start_with?(':') }
expected_android_packaging_flags = ['./gradlew', '--console=plain', '--dependency-verification=strict', '--info', '--stacktrace', '-Dorg.gradle.jvmargs=-Xmx4096m -Dfile.encoding=UTF-8', '--max-workers=2', '-PpeppyGoogleMessagesLink=true']
assert.call(android_packaging_flags == expected_android_packaging_flags, 'Android packaging must use strict dependency verification, the 4 GiB JVM override, two-worker bound, and diagnostic flags')
android_packaging_tasks = android_packaging_command.select { |token| token.start_with?(':') }
assert.call(android_packaging_tasks == %w[:app:verifyReleaseManifestSecurity :app:lintDebug :app:lintSideload :app:assembleDebug :app:assembleDebugAndroidTest :app:assembleSideload :app:verifySideloadGoogleMessagesLink], 'Android packaging must verify the merged release manifest, sideload link, linting, and debug artifacts')
# The immutable shared snapshot must contain app dependencies, not just build plugins.
gradle_restore_steps = android_ci_jobs.values.flat_map { |job| job.fetch('steps', []) }.select { |step| step['uses']&.start_with?('actions/cache/restore@') }
gradle_save_jobs = android_ci_jobs.select { |_name, job| job.fetch('steps', []).any? { |step| step['uses']&.start_with?('actions/cache/save@') } }
assert.call(gradle_save_jobs.keys == ['android-native-preparation'], 'only the dependency-warming producer may publish the immutable snapshot')
gradle_dependency_cache = gradle_restore_steps.first.fetch('with')
assert.call(gradle_restore_steps.length == 7 && gradle_restore_steps.all? { |step| step.fetch('with') == gradle_dependency_cache }, 'all Android lanes must restore the same dependency cache')
assert.call(gradle_dependency_cache.fetch('key').start_with?('gradle-dependencies-v1-') && gradle_dependency_cache.fetch('restore-keys') == 'gradle-dependencies-v1-${{ runner.os }}-', 'dependency cache must not fall back to the old incomplete build-plugin snapshot')
assert.call(gradle_dependency_cache.fetch('path').lines.map(&:strip) == %w[~/.gradle/caches/modules-2 ~/.gradle/wrapper], 'shared cache must contain dependencies and wrapper only; directory exclusions are not effective with recursive tar')
gradle_producer_steps = gradle_save_jobs.values.first.fetch('steps')
gradle_save = gradle_producer_steps.find { |step| step['uses']&.start_with?('actions/cache/save@') }
gradle_stop = gradle_producer_steps.find { |step| step['name'] == 'Stop Gradle before caching' }
gradle_restore = gradle_producer_steps.find { |step| step['id'] == 'gradle-cache' }
gradle_warm = gradle_producer_steps.find { |step| step['name'] == 'Resolve Android CI and release dependencies' }
assert.call(gradle_restore && gradle_warm && gradle_stop, 'producer must restore, warm, and stop before saving')
gradle_order = [gradle_restore, gradle_warm, gradle_stop, gradle_save].map { |step| gradle_producer_steps.index(step) }
assert.call(gradle_order.each_cons(2).all? { |before, after| before < after } && gradle_order.last < android_aar_index, 'a complete dependency snapshot must be saved before expensive native builds, independently of later lint/test outcomes')
warm_commands = gradle_warm.fetch('run').lines.reject { |line| line.strip.empty? }.map { |line| Shellwords.shellsplit(line) }
assert.call(warm_commands.length == 2 && warm_commands.all? { |command| command.include?('--dependency-verification=strict') && command.include?('resolveCiDependencies') && command[command.index('--init-script').to_i + 1] == '../../.github/scripts/gradle-dependency-cache.init.gradle' } && warm_commands.first.none? { |arg| arg.start_with?('-P') } && warm_commands.last.include?('-PpeppyGoogleMessagesLink=true') && warm_commands.last.include?('-PpeppyDistribution=play') && !gradle_warm.key?('continue-on-error'), 'warming must resolve all configurations for flag-off CI and flag-on Play/release modes, with strict verification and fatal errors')
assert.call(gradle_dependency_cache.fetch('key').include?("'.github/scripts/gradle-dependency-cache.init.gradle'"), 'cache completeness policy changes must invalidate the snapshot')
assert.call(gradle_producer_steps.any? { |step| step['run'] == 'bash ../../.github/scripts/test-gradle-dependency-cache.sh "$PWD/gradlew"' }, 'native preparation must exercise real Gradle resolution failure propagation')
assert.call(android_preparation.fetch('timeout-minutes') == 40, 'dependency producer must allow cold resolution overhead before native builds')

resolver_script = File.read(File.join(__dir__, 'gradle-dependency-cache.init.gradle'))
assert.call(resolver_script.include?('configuration.canBeResolved') && resolver_script.include?('isBuildInput(configuration.name)') && resolver_script.include?('ModuleComponentIdentifier') && resolver_script.include?('artifacts.files.files') && !resolver_script.match?(/lenient\s*(?:=|\()|catch\s*\(/), 'warming must filter build-input configurations, eagerly fetch external artifacts and propagate resolution failures, never use lenient reports')

assert.call(gradle_save.fetch('if') == "${{ success() && github.event_name == 'push' && github.ref == 'refs/heads/production' && steps.gradle-cache.outputs.cache-hit != 'true' }}" && gradle_stop.fetch('if') == gradle_save.fetch('if'), 'only successful production pushes with a missing exact snapshot may save')
assert.call(gradle_save.dig('with', 'path') == gradle_dependency_cache.fetch('path') && gradle_save.dig('with', 'key') == '${{ steps.gradle-cache.outputs.cache-primary-key }}', 'cache producer must save exactly the dependency paths under the requested primary key')
android_aggregate = android_ci_jobs.fetch('android-aggregate')
assert.call(android_aggregate.fetch('if') == '${{ always() }}' && android_aggregate.fetch('needs').sort == %w[android-debug-unit-tests android-lint-and-assembly android-minified-smoke android-native-preparation android-release-unit-tests android-sideload-link-unit-tests android-sideload-unit-tests], 'Android aggregate must always require preparation and every consumer, including the minified smoke')
ci_text = File.read(File.join(root, 'workflows', 'ci.yml'))
assert.call(ci_jobs.key?('notify-hosted-production'), 'public CI must dispatch verified hosted production evidence')
assert.call(!ci_text.include?('create-github-app-token'), 'public CI must not mint an App token')
assert.call(!ci_text.match?(/HOSTED_DISPATCH_APP_|HOSTED_DISPATCH_TOKEN/), 'public CI must not depend on hosted dispatch credentials')
assert.call(ci_text.include?('GH_TOKEN: ${{ secrets.PEPPY_AUTOMATION_TOKEN }}'), 'public CI must map the automation PAT to GH_TOKEN')
assert.call(!ci_text.match?(/PEPPY_PLATFORM_DISPATCH_TOKEN|SOURCE_PIN_PR_TOKEN/), 'public CI must not retain legacy automation token bindings')
handoff = ci_jobs.fetch('notify-hosted-production')
assert.call(handoff.fetch('if') == "!cancelled() && github.event_name == 'push' && github.ref == 'refs/heads/production' && needs.gate.result == 'success' && needs.publish-production-server.result == 'success' && needs.publish-production-relay.result == 'success' && needs.publish-production-mcp.result == 'success'", 'hosted dispatch must require a successful production push gate and all three publishers')
assert.call(handoff.fetch('needs').sort == %w[gate publish-production-mcp publish-production-relay publish-production-server], 'hosted dispatch must wait for the gate and all three publishers, because hosted builds require the MCP image')
publish_job_names = %w[
  publish-prerelease
  publish-prerelease-android
  publish-production-server
  publish-production-relay
  publish-production-mcp
  publish-production-connector
  stable-release
]

condition_allows = lambda do |condition, event:, ref:, cancelled:, implicit_success:, results:, outputs: {}, inputs: {}|
  has_status_guard = condition.match?(/(?:^|\s)(?:!cancelled|always|failure|success)\(\)/)
  next false if !has_status_guard && !implicit_success

  split_terms = lambda do |expression, operator|
    depth = 0
    terms = [String.new]
    index = 0
    while index < expression.length
      character = expression[index]
      depth += 1 if character == '('
      depth -= 1 if character == ')'
      if depth.zero? && expression[index, operator.length] == operator
        terms << String.new
        index += operator.length
      else
        terms.last << character
        index += 1
      end
    end
    terms.map(&:strip)
  end

  evaluate = nil
  evaluate = lambda do |expression|
    expression = expression.strip.sub(/\A\$\{\{\s*/, '').sub(/\s*\}\}\z/, '')
    expression = expression[1...-1].strip while expression.start_with?('(') && expression.end_with?(')')
    or_terms = split_terms.call(expression.dup, ' || ')
    next or_terms.any? { |term| evaluate.call(term) } if or_terms.length > 1

    and_terms = split_terms.call(expression.dup, ' && ')
    next and_terms.all? { |term| evaluate.call(term) } if and_terms.length > 1

    term = expression
    case term
    when '!cancelled()'
      !cancelled
    when '!inputs.dry_run'
      !inputs.fetch('dry_run', false)
    when "github.event_name == 'push'"
      event == 'push'
    when /\Agithub\.ref == '([^']+)'\z/
      ref == Regexp.last_match(1)
    when /\Aneeds\.([a-z0-9-]+)\.result == '([^']+)'\z/
      results.fetch(Regexp.last_match(1)) == Regexp.last_match(2)
    when /\Aneeds\.([a-z0-9-]+)\.result != 'failure'\z/
      results.fetch(Regexp.last_match(1)) != 'failure'
    when /\Aneeds\.([a-z0-9-]+)\.outputs\.([a-z0-9_]+) == 'true'\z/
      outputs.fetch("#{Regexp.last_match(1)}.#{Regexp.last_match(2)}", false)
    when /\Aneeds\.([a-z0-9-]+)\.outputs\.([a-z0-9_]+) != 'true'\z/
      !outputs.fetch("#{Regexp.last_match(1)}.#{Regexp.last_match(2)}", false)
    else
      abort("unsupported CI publish condition term: #{term}")
    end
  end

  evaluate.call(condition)
end

publish_conditions = publish_job_names.to_h do |job_name|
  [job_name, ci_jobs.fetch(job_name).fetch('if')]
end
publish_conditions.each do |job_name, condition|
  assert.call(condition.include?('!cancelled()'), "#{job_name} must override implicit success without running after cancellation")
  assert.call(!condition.include?('always()'), "#{job_name} must not use always() for publication")
end

successful_results = {
  'gate' => 'success',
  'version' => 'success',
  'development-artifacts' => 'success',
  'publish-prerelease' => 'success',
  'publish-production-server' => 'success',
  'publish-production-relay' => 'success',
  'publish-production-mcp' => 'success',
  'publish-production-connector' => 'success'
}.freeze
staging_context = {
  event: 'push', ref: 'refs/heads/staging', cancelled: false,
  implicit_success: false, results: successful_results,
  outputs: { 'version.android_changed' => true, 'version.android_budget_refresh' => false }
}.freeze
production_context = {
  event: 'push', ref: 'refs/heads/production', cancelled: false,
  implicit_success: false, results: successful_results,
  outputs: { 'version.android_changed' => true, 'version.android_budget_refresh' => false }
}.freeze

staging_publishers = %w[publish-prerelease publish-prerelease-android]
production_publishers = %w[publish-production-server publish-production-relay publish-production-mcp publish-production-connector stable-release]
staging_publishers.each do |job_name|
  condition = publish_conditions.fetch(job_name)
  assert.call(condition_allows.call(condition, **staging_context.merge(implicit_success: true)), "#{job_name} must run for an ordinary successful staging push")
  assert.call(condition_allows.call(condition, **staging_context), "#{job_name} must remain eligible after an optional prerequisite skips")
end
production_publishers.each do |job_name|
  condition = publish_conditions.fetch(job_name)
  assert.call(condition_allows.call(condition, **production_context.merge(implicit_success: true)), "#{job_name} must run for an ordinary successful production push")
  assert.call(condition_allows.call(condition, **production_context), "#{job_name} must remain eligible after an optional prerequisite skips")
end
pull_request_context = staging_context.merge(event: 'pull_request', ref: 'refs/pull/1/merge', implicit_success: true)
publish_conditions.each do |job_name, condition|
  assert.call(!condition_allows.call(condition, **pull_request_context), "#{job_name} must not run for a pull request")
end
%w[staging production].each do |branch|
  dispatch_context = production_context.merge(event: 'workflow_dispatch', ref: "refs/heads/#{branch}", implicit_success: true)
  publish_conditions.each do |job_name, condition|
    assert.call(!condition_allows.call(condition, **dispatch_context), "#{job_name} must not run for a manual #{branch} dispatch")
  end
end
staging_publishers.each do |job_name|
  assert.call(!condition_allows.call(publish_conditions.fetch(job_name), **production_context), "#{job_name} must not run on production")
end
production_publishers.each do |job_name|
  assert.call(!condition_allows.call(publish_conditions.fetch(job_name), **staging_context), "#{job_name} must not run on staging")
end
%w[publish-prerelease publish-prerelease-android].each do |job_name|
  context = staging_publishers.include?(job_name) ? staging_context : production_context
  output = job_name == 'publish-prerelease-android' ? 'android_head_released' : 'head_released'
  assert.call(!condition_allows.call(publish_conditions.fetch(job_name), **context.merge(outputs: context.fetch(:outputs).merge("version.#{output}" => true))), "#{job_name} must not republish an already released head")
end
publish_conditions.each do |job_name, condition|
  context = staging_publishers.include?(job_name) ? staging_context : production_context
  assert.call(!condition_allows.call(condition, **context.merge(cancelled: true)), "#{job_name} must not run after cancellation")
  %w[failure skipped cancelled].each do |gate_result|
    results = successful_results.merge('gate' => gate_result)
    assert.call(!condition_allows.call(condition, **context.merge(results: results)), "#{job_name} must require a successful gate, not #{gate_result}")
  end
end
%w[publish-prerelease publish-prerelease-android stable-release].each do |job_name|
  context = staging_publishers.include?(job_name) ? staging_context : production_context
  assert.call(condition_allows.call(publish_conditions.fetch(job_name), **context), "#{job_name} must run when version succeeds")
  %w[failure skipped cancelled].each do |version_result|
    results = successful_results.merge('version' => version_result)
    assert.call(!condition_allows.call(publish_conditions.fetch(job_name), **context.merge(results: results)), "#{job_name} must require a successful version job, not #{version_result}")
  end
end
%w[publish-production-server publish-production-relay publish-production-mcp publish-production-connector].each do |publisher|
  %w[failure skipped cancelled].each do |publisher_result|
    results = successful_results.merge(publisher => publisher_result)
    assert.call(!condition_allows.call(publish_conditions.fetch('stable-release'), **production_context.merge(results: results)), "stable release must require #{publisher} success, not #{publisher_result}")
  end
end

stable = ci_jobs.fetch('stable-release')
assert.call(stable.fetch('needs').sort == %w[gate publish-production-connector publish-production-mcp publish-production-relay publish-production-server version], 'stable release must wait for the gate and all four edge publishers')
assert.call(ci_jobs.fetch('notify-hosted-production').fetch('needs').sort == %w[gate publish-production-mcp publish-production-relay publish-production-server], 'hosted dispatch must keep its server and relay payload contract and wait for the MCP image')
assert.call(stable.fetch('permissions') == { 'contents' => 'write', 'actions' => 'write', 'attestations' => 'write', 'id-token' => 'write' }, 'stable release must grant its nested publisher provenance permissions and the TestFlight dispatch')
testflight_call = load_workflow.('release.yml').fetch('jobs')['publish-testflight']
assert.call(!testflight_call.nil?, 'release must call TestFlight directly')
assert.call(testflight_call.fetch('needs') == %w[prepare publish] && testflight_call.fetch('uses') == './.github/workflows/testflight.yml', 'TestFlight must follow desktop publication through a reusable workflow')
assert.call(testflight_call.fetch('permissions') == { 'contents' => 'read' } && !testflight_call.key?('continue-on-error'), 'TestFlight failures must fail the release with read-only permissions')
assert.call(testflight_call.fetch('if') == "${{ !inputs.dry_run && needs.publish.result == 'success' && needs.prepare.outputs.desktop_existing != 'true' }}", 'TestFlight must run only for a new non-dry-run desktop release')
assert.call(testflight_call.fetch('with') == { 'version' => '${{ needs.prepare.outputs.version }}', 'ref' => '${{ needs.prepare.outputs.sha }}' }, 'TestFlight must use the prepared version and SHA')
testflight = load_workflow.call('testflight.yml')
testflight_secrets = %w[APPLE_MAS_CERTIFICATE_P12 APPLE_MAS_CERTIFICATE_PASSWORD APPLE_MAS_INSTALLER_CERTIFICATE APPLE_MAS_PROVISIONING_PROFILE_BASE64 APPLE_MAS_SIGNING_IDENTITY APPLE_MAS_INSTALLER_IDENTITY APPLE_ASC_KEY_ID APPLE_ASC_ISSUER_ID APPLE_ASC_PRIVATE_KEY]
assert.call(testflight_call.fetch('secrets') == testflight_secrets.to_h { |name| [name, "${{ secrets.#{name} }}"] }, 'TestFlight call must forward its named environment secrets')
assert.call(testflight.fetch(true).fetch('workflow_call').fetch('secrets').keys.sort == testflight_secrets.sort, 'TestFlight callable interface must declare all forwarded secrets')
%w[version ref].each do |input|
  %w[workflow_call workflow_dispatch].each do |event|
    definition = testflight.fetch(true).fetch(event).fetch('inputs').fetch(input)
    assert.call(definition['required'] == true && definition['type'] == 'string', "TestFlight #{event} must require string #{input}")
  end
end
%w[publish-android publish-play publish-server-image publish-relay-image publish-mcp-image publish-connector-image].each do |name|
  assert.call(!Array(load_workflow.call('release.yml').fetch('jobs').fetch(name)['needs']).include?('publish-testflight'), "#{name} must not wait on TestFlight")
end
assert.call(stable.fetch('concurrency').fetch('group') == 'stable-release', 'automatic stable release must serialize with manual release')
assert.call(stable.fetch('with') == { 'bump' => 'auto', 'version' => '', 'dry_run' => false }, 'automatic release must use the safe automatic inputs')

release = load_workflow.call('release.yml')
play = load_workflow.call('play-publish.yml')
assert.call(play.fetch(true).key?('workflow_call'), 'Play publisher must be reusable by stable release')
play_call = release.fetch('jobs')['publish-play']
assert.call(!play_call.nil?, 'stable release must invoke Play after Android publication')
assert.call(play_call.fetch('needs').sort == %w[prepare publish-android signing], 'Play must wait for preparation, signing and Android publication')
assert.call(play_call.fetch('uses') == './.github/workflows/play-publish.yml', 'Play must use the verified publisher')
assert.call(play_call.fetch('permissions') == { 'contents' => 'read', 'attestations' => 'read' }, 'Play call must grant read-only permissions')
assert.call(play_call.fetch('secrets') == { 'PLAY_SERVICE_ACCOUNT_JSON' => '${{ secrets.PLAY_SERVICE_ACCOUNT_JSON }}' }, 'Play call must pass only the Play environment credential by name')
assert.call(play_call.fetch('with') == { 'release_tag' => 'android-v${{ needs.prepare.outputs.android_version }}', 'track' => 'alpha' }, 'Play must publish the prepared Android tag to alpha')
play_context = {
  event: 'push', ref: 'refs/heads/production', cancelled: false, implicit_success: false,
  results: { 'prepare' => 'success', 'signing' => 'success', 'publish-android' => 'success' },
  outputs: { 'signing.ready' => true }
}
play_condition = play_call.fetch('if')
%w[push workflow_dispatch].each do |event|
  assert.call(condition_allows.call(play_condition, **play_context.merge(event: event)), "Play must run after Android publication for #{event}")
end
%w[prepare signing publish-android].each do |job|
  %w[failure skipped cancelled].each do |result|
    assert.call(!condition_allows.call(play_condition, **play_context.merge(results: play_context.fetch(:results).merge(job => result))), "Play must block #{job} #{result}")
  end
end
assert.call(!condition_allows.call(play_condition, **play_context.merge(cancelled: true)), 'Play must block cancellation')
assert.call(!condition_allows.call(play_condition, **play_context.merge(inputs: { 'dry_run' => true })), 'Play must block dry runs')
assert.call(!condition_allows.call(play_condition, **play_context.merge(outputs: { 'signing.ready' => true, 'prepare.skip' => true })), 'Play must block skipped releases')
assert.call(!condition_allows.call(play_condition, **play_context.merge(outputs: {})), 'Play must require signing readiness')
assert.call(play.fetch('concurrency') == { 'group' => 'play-publish', 'cancel-in-progress' => false }, 'all Play edits must share a non-cancelling lock')
play_inputs = play.fetch(true).fetch('workflow_call').fetch('inputs')
assert.call(play_inputs.fetch('release_tag') == { 'required' => true, 'type' => 'string' } && play_inputs.fetch('track') == { 'required' => false, 'type' => 'string', 'default' => 'internal' }, 'reusable Play inputs must validate the tag and default to internal')
assert.call(play.fetch(true).fetch('workflow_call').fetch('secrets') == { 'PLAY_SERVICE_ACCOUNT_JSON' => { 'required' => false } }, 'reusable Play must declare only its environment credential')
dispatch_inputs = play.fetch(true).fetch('workflow_dispatch').fetch('inputs')
assert.call(dispatch_inputs.fetch('track').fetch('options') == %w[internal alpha] && dispatch_inputs.fetch('track').fetch('default') == 'internal', 'manual Play track options and default must remain unchanged')
play_prepare = play.fetch('jobs').fetch('prepare')
assert.call(play_prepare.fetch('permissions') == { 'contents' => 'read', 'attestations' => 'read' }, 'Play verification must have read-only provenance access')
play_steps = play_prepare.fetch('steps')
play_guard = play_steps.find { |step| step['name'] == 'Require production release event' }
assert.call(!play_guard.nil? && play_steps.index(play_guard) < play_steps.index { |step| step['uses']&.start_with?('actions/checkout@') }, 'Play context guard must precede checkout')
%w[push workflow_dispatch pull_request].product(%w[production staging]).each do |event, branch|
  _, _, status = Open3.capture3({ 'GITHUB_EVENT_NAME' => event, 'GITHUB_REF' => "refs/heads/#{branch}" }, 'bash', '-e', '-c', play_guard.fetch('run'))
  assert.call(status.success? == (%w[push workflow_dispatch].include?(event) && branch == 'production'), "Play context guard rejected or admitted #{event} on #{branch} incorrectly")
end
play_plan = play_steps.find { |step| step['id'] == 'plan' }.fetch('run')
Dir.mktmpdir('peppy-play-plan') do |fixture|
  %w[internal alpha invalid].each do |track|
    output = File.join(fixture, track)
    _, _, status = Open3.capture3({ 'RELEASE_TAG' => 'android-v1.2.3', 'TRACK' => track, 'GITHUB_OUTPUT' => output }, 'bash', '-e', '-c', play_plan)
    assert.call(status.success? == (track != 'invalid'), "Play must validate track #{track}")
    assert.call(File.read(output).include?("status=completed\n"), "Play track #{track} status changed") if status.success?
  end
end
verify_play = play_steps.find { |step| step['name'] == 'Download and verify the release AAB' }.fetch('run')
assert.call(verify_play.include?('gpg --batch --status-fd 1 --verify') && verify_play.include?('sha256sum -c -') && verify_play.include?('gh attestation verify') && verify_play.include?('--source-ref refs/heads/production'), 'Play must verify signed checksums, AAB digest and production build provenance')
play_publish = play.fetch('jobs').fetch('publish')
assert.call(play_publish.fetch('environment') == 'play-store' && !play_publish.key?('if'), 'Play upload must always use its protected environment')
assert.call(play_publish.fetch('steps').last.dig('with', 'serviceAccountJsonPlainText') == '${{ secrets.PLAY_SERVICE_ACCOUNT_JSON }}', 'Play credential must come from the protected environment')
play_credential_check = play_publish.fetch('steps')[-2]
assert.call(play_credential_check.fetch('name') == 'Require the Play service account credential', 'Play upload must be preceded by the credential check')
assert.call(play_credential_check.fetch('env') == { 'PLAY_SERVICE_ACCOUNT_JSON' => '${{ secrets.PLAY_SERVICE_ACCOUNT_JSON }}' }, 'Play credential check must read the environment credential')
{ '{"type":"service_account","sentinel":"play-credential-sentinel"}' => true, '' => false }.each do |credential, accepted|
  stdout, stderr, status = Open3.capture3({ 'PLAY_SERVICE_ACCOUNT_JSON' => credential }, 'bash', '-e', '-c', play_credential_check.fetch('run'))
  assert.call(status.success? == accepted, 'Play credential check must reject only an empty credential')
  assert.call(!"#{stdout}#{stderr}".include?('play-credential-sentinel'), 'Play credential check must never print the credential')
end
assert.call(release.fetch(true).key?('workflow_call'), 'release must be reusable')
assert.call(release.fetch('concurrency').fetch('cancel-in-progress') == false, 'release serialization must not cancel publication')
prepare = release.fetch('jobs').fetch('prepare')
assert.call(prepare.fetch('outputs').key?('skip'), 'duplicate and stale automatic releases must produce a no-op output')
assert.call(%w[android_existing desktop_existing].all? { |name| prepare.fetch('outputs').key?(name) }, 'prepare must keep candidate component state separate')
prepare_steps = prepare.fetch('steps')
checkout_index = prepare_steps.index { |step| step['uses']&.start_with?('actions/checkout@') }
guard_index = prepare_steps.index { |step| step['run']&.include?('release-context-guard.sh') }
assert.call(!checkout_index.nil? && !guard_index.nil? && checkout_index < guard_index, 'release context helper must run after checkout')
assert.call(prepare_steps.fetch(guard_index).fetch('run').include?('git rev-parse HEAD'), 'release context helper must compare the checked-out HEAD to GitHub SHA')
desktop_compute = prepare_steps.find { |step| step['id'] == 'compute' }
android_compute = prepare_steps.find { |step| step['id'] == 'android-compute' }
assert.call(desktop_compute.fetch('run').include?('release-component-state.sh discover desktop "$GITHUB_SHA" "$VERSION_INPUT"'), 'desktop compute collision must discover a candidate for both push and manual releases')
assert.call(android_compute.fetch('run').include?("release-component-state.sh discover android \"$GITHUB_SHA\" ''"), 'Android compute collision must discover a candidate independently')
Dir.mktmpdir('peppy-release-prepare') do |fixture|
  FileUtils.mkdir_p(File.join(fixture, '.github', 'scripts'))
  FileUtils.mkdir_p(File.join(fixture, 'infra', 'release'))
  FileUtils.cp(File.join(__dir__, 'release-component-state.sh'), File.join(fixture, '.github', 'scripts'))
  FileUtils.cp(File.join(root, '..', 'infra', 'release', 'lib.sh'), File.join(fixture, 'infra', 'release'))
  bin = File.join(fixture, 'bin')
  FileUtils.mkdir_p(bin)
  compute = File.join(fixture, 'infra', 'release', 'compute-version.sh')
  File.write(compute, "#!/usr/bin/env bash\nexit 4\n")
  File.chmod(0o755, compute)
  %w[user.email fixture@example.invalid user.name fixture].each_slice(2) do |key, value|
    _, stderr, status = Open3.capture3('git', '-C', fixture, 'init', '--quiet') if key == 'user.email'
    assert.call(status.success?, "prepare fixture git init failed: #{stderr}") if key == 'user.email'
    _, stderr, status = Open3.capture3('git', '-C', fixture, 'config', key, value)
    assert.call(status.success?, "prepare fixture git config failed: #{stderr}")
  end
  File.write(File.join(fixture, 'fixture'), "candidate\n")
  _, stderr, status = Open3.capture3('git', '-C', fixture, 'add', 'fixture')
  assert.call(status.success?, "prepare fixture git add failed: #{stderr}")
  _, stderr, status = Open3.capture3('git', '-C', fixture, 'commit', '--quiet', '-m', 'candidate')
  assert.call(status.success?, "prepare fixture git commit failed: #{stderr}")
  sha, stderr, status = Open3.capture3('git', '-C', fixture, 'rev-parse', 'HEAD')
  assert.call(status.success?, "prepare fixture SHA lookup failed: #{stderr}")
  sha = sha.strip
  _, stderr, status = Open3.capture3('git', '-C', fixture, 'tag', 'v1.2.3', sha)
  assert.call(status.success?, "prepare fixture tag failed: #{stderr}")
  output = File.join(fixture, 'github-output')
  environment = { 'PATH' => "#{bin}:#{ENV.fetch('PATH')}", 'GITHUB_OUTPUT' => output, 'GITHUB_SHA' => sha, 'GITHUB_EVENT_NAME' => 'workflow_dispatch', 'VERSION_INPUT' => '', 'BUMP' => 'auto' }
  _, stderr, status = Open3.capture3(environment, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', desktop_compute.fetch('run'), chdir: fixture)
  assert.call(status.success? && File.read(output).include?("version=1.2.3\nexisting=true\nskip=false\n"), "prepare collision recovery must execute the extracted manual-dispatch shell: #{stderr}")
end

build = load_workflow.call('build-artifacts.yml')
desktop_steps = build.fetch('jobs').fetch('desktop-development-artifacts').fetch('steps')
desktop_checkout_index = desktop_steps.index { |step| step['uses']&.start_with?('actions/checkout@') }
desktop_guard_index = desktop_steps.index { |step| step['run']&.include?('release-context-guard.sh') }
assert.call(!desktop_checkout_index.nil? && !desktop_guard_index.nil? && desktop_checkout_index < desktop_guard_index, 'artifact context helper must run after checkout')

publisher = load_workflow.call('publish-release.yml')
publisher_steps = publisher.fetch('jobs').fetch('publish').fetch('steps')
publisher_permissions = publisher.fetch('jobs').fetch('publish').fetch('permissions')
assert.call(publisher_permissions == { 'contents' => 'write', 'attestations' => 'write', 'id-token' => 'write' }, 'publisher must hold only release and provenance permissions')
publisher_checkout_index = publisher_steps.index { |step| step['uses']&.start_with?('actions/checkout@') }
publisher_guard_index = publisher_steps.index { |step| step['run'] == 'bash .github/scripts/release-context-guard.sh' }
assert.call(!publisher_checkout_index.nil? && !publisher_guard_index.nil? && publisher_checkout_index < publisher_guard_index, 'publish context helper must run after checkout')
attestation_index = publisher_steps.index { |step| step['uses']&.start_with?('actions/attest-build-provenance@') }
assert.call(!attestation_index.nil? && publisher_guard_index < attestation_index, 'release artifacts must be attested only after the trusted context guard')
assert.call(publisher_steps.fetch(attestation_index).fetch('if') == "steps.guard.outputs.skip != 'true'", 'skipped releases must not mint provenance credentials')
sbom_index = publisher_steps.index { |step| step['uses']&.start_with?('anchore/sbom-action@') }
sbom_attestation_index = publisher_steps.index { |step| step['uses']&.start_with?('actions/attest-sbom@') }
assert.call(!sbom_index.nil? && publisher_guard_index < sbom_index, 'SBOM generation must run only after the trusted context guard')
assert.call(!sbom_attestation_index.nil? && sbom_index < sbom_attestation_index, 'staged release artifacts must receive the generated SBOM attestation')
assert.call(publisher_steps.fetch(sbom_attestation_index).fetch('with').fetch('subject-checksums') == 'dist/STAGED-ARTIFACT-SHA256SUMS', 'SBOM attestation must bind the immutable staged-artifact digest list')
sbom_generator = publisher_steps.fetch(sbom_index)
assert.call(sbom_generator.fetch('with').fetch('path') == 'dist/release', 'SBOM generation must scan only staged release artifacts')
assert.call(sbom_generator.fetch('with').fetch('upload-artifact') == false && sbom_generator.fetch('with').fetch('upload-release-assets') == false, 'SBOM generation must not alter release assets or upload an unaudited artifact')
publisher_steps.each_with_index.select { |step, _index| step['uses']&.start_with?('anchore/sbom-action@') }.each do |step, index|
  output_file = step.fetch('with').fetch('output-file')
  output_directory_step = publisher_steps.fetch(index - 1)
  assert.call(output_directory_step.fetch('name') == 'Create staged release artifact SBOM directory', 'SBOM generation must create its output directory immediately before running')
  assert.call(output_directory_step.fetch('if') == step.fetch('if'), 'SBOM output directory creation must use the SBOM guard')
  assert.call(Shellwords.shellsplit(output_directory_step.fetch('run')) == ['mkdir', '-p', File.dirname(output_file)], 'SBOM output directory creation must make the parent of the configured output file')
end
desktop_download = publisher_steps.find { |step| step.dig('with', 'pattern') == 'desktop-*-release-artifacts' }
android_download = publisher_steps.find { |step| step.dig('with', 'name') == 'android-release-artifacts' }
assert.call(!desktop_download.nil? && desktop_download.fetch('if').include?("inputs.component == 'desktop'"), 'desktop publisher must download only desktop release artifacts')
assert.call(!desktop_download.dig('with', 'pattern').include?('android-release-artifacts'), 'desktop download pattern must never match Android release artifacts')
assert.call(!android_download.nil? && android_download.fetch('if').include?("inputs.component == 'android'"), 'Android publisher must download exactly Android release artifacts')
# A by-name download extracts straight into path; only pattern downloads add a per-artifact directory.
assert.call(android_download.dig('with', 'path') == 'dist/download/android-release-artifacts', 'Android download must land where stage-assets.sh reads android-release-artifacts')

publisher_call_permissions = { 'contents' => 'write', 'attestations' => 'write', 'id-token' => 'write' }
%w[publish-prerelease publish-prerelease-android].each do |job_name|
  assert.call(ci_jobs.fetch(job_name).fetch('permissions') == publisher_call_permissions, "#{job_name} must grant the reusable publisher provenance permissions")
end
%w[publish publish-android].each do |job_name|
  assert.call(release.fetch('jobs').fetch(job_name).fetch('permissions') == publisher_call_permissions, "#{job_name} must grant the nested publisher provenance permissions")
end

trusted_contexts = 'workflow_dispatch:refs/heads/production:stable|push:refs/heads/production:stable|push:refs/heads/staging:staging'
helper = File.read(File.join(__dir__, 'release-context-guard.sh'))
assert.call(helper.include?(trusted_contexts), 'context helper must define the trusted context matrix')
assert.call(helper.include?('actual_sha=$(git rev-parse HEAD)'), 'context helper must verify the checked-out revision before protected repository code runs')
assert.call(desktop_steps.fetch(desktop_guard_index - 2).fetch('run').include?(trusted_contexts), 'artifact pre-check must match the context helper matrix')
assert.call(publisher_steps.fetch(publisher_guard_index - 2).fetch('run').include?(trusted_contexts), 'publish pre-check must match the context helper matrix')
Dir.mktmpdir('peppy-release-context') do |fixture|
  Open3.capture3('git', 'init', '--quiet', fixture).then { |_, stderr, status| assert.call(status.success?, "release context fixture git init failed: #{stderr}") }
  File.write(File.join(fixture, 'fixture'), "trusted\n")
  %w[user.email fixture@example.invalid user.name fixture].each_slice(2) do |key, value|
    _, stderr, status = Open3.capture3('git', '-C', fixture, 'config', key, value)
    assert.call(status.success?, "release context fixture git config failed: #{stderr}")
  end
  _, stderr, status = Open3.capture3('git', '-C', fixture, 'add', 'fixture')
  assert.call(status.success?, "release context fixture git add failed: #{stderr}")
  _, stderr, status = Open3.capture3('git', '-C', fixture, 'commit', '--quiet', '-m', 'fixture')
  assert.call(status.success?, "release context fixture git commit failed: #{stderr}")
  trusted_sha, stderr, status = Open3.capture3('git', '-C', fixture, 'rev-parse', 'HEAD')
  assert.call(status.success?, "release context fixture SHA lookup failed: #{stderr}")
  trusted_env = {
    'CHANNEL' => 'stable', 'REQUESTED_SHA' => trusted_sha.strip, 'GITHUB_SHA' => trusted_sha.strip,
    'GITHUB_EVENT_NAME' => 'workflow_dispatch', 'GITHUB_REF' => 'refs/heads/production'
  }
  _, stderr, status = Open3.capture3(trusted_env, 'bash', File.join(__dir__, 'release-context-guard.sh'), chdir: fixture)
  assert.call(status.success?, "trusted release context must pass: #{stderr}")
  _, _, status = Open3.capture3(trusted_env.merge('REQUESTED_SHA' => 'arbitrary-ref'), 'bash', File.join(__dir__, 'release-context-guard.sh'), chdir: fixture)
  assert.call(!status.success?, 'arbitrary release refs must fail before protected checkout work')
end

image_needs = release.fetch('jobs').fetch('publish-server-image').fetch('needs')
assert.call(!release.fetch('jobs').key?('container'), 'release must not rebuild container images after the CI gate')
assert.call(image_needs.sort == %w[artifacts prepare signing], 'stable server image promotion must wait for trusted artifacts')
relay_needs = release.fetch('jobs').fetch('publish-relay-image').fetch('needs')
assert.call(relay_needs.sort == %w[artifacts prepare signing], 'stable relay image promotion must wait for trusted artifacts')
mcp_needs = release.fetch('jobs').fetch('publish-mcp-image').fetch('needs')
assert.call(mcp_needs.sort == %w[artifacts prepare signing], 'stable MCP image promotion must wait for trusted artifacts')
mcp_image = release.fetch('jobs').fetch('publish-mcp-image').fetch('with')
assert.call(mcp_image.fetch('image') == 'hub.docker.visnovsky.us/library/peppy-mcp' && mcp_image.fetch('dockerfile') == 'infra/docker/mcp.Dockerfile' && mcp_image.fetch('context') == '.', 'stable MCP image must publish peppy-mcp from its Dockerfile at the repository root')
connector_edge = ci_jobs.fetch('publish-production-connector')
connector_stable = release.fetch('jobs').fetch('publish-connector-image')
community_publish = load_workflow.call('publish-community-image.yml').fetch('jobs').fetch('publish')
assert.call(community_publish.fetch('concurrency') == { 'group' => 'community-image-${{ inputs.image }}-${{ inputs.sha }}', 'cancel-in-progress' => false }, 'community image publication must serialize by image and SHA without cancelling in-progress jobs')
assert.call(connector_edge == ci_jobs.fetch('publish-production-mcp').merge('with' => ci_jobs.fetch('publish-production-mcp').fetch('with').merge('image' => 'hub.docker.visnovsky.us/library/peppy-connector', 'dockerfile' => 'infra/docker/connector.Dockerfile')), 'connector edge publisher must match MCP with its own image and Dockerfile')
assert.call(connector_stable == release.fetch('jobs').fetch('publish-mcp-image').merge('with' => mcp_image.merge('image' => 'hub.docker.visnovsky.us/library/peppy-connector', 'dockerfile' => 'infra/docker/connector.Dockerfile')), 'connector stable publisher must match MCP with its own image and Dockerfile')

signing = release.fetch('jobs').fetch('signing')
assert.call(signing.fetch('environment') == 'updates-stable', 'signing readiness must resolve protected stable environment inputs')
signing_steps = signing.fetch('steps')
signing_checkout_index = signing_steps.index { |step| step['uses']&.start_with?('actions/checkout@') }
signing_helper_index = signing_steps.index { |step| step['run']&.include?('release-signing-readiness.sh') }
assert.call(!signing_checkout_index.nil? && !signing_helper_index.nil? && signing_checkout_index < signing_helper_index, 'signing readiness helper must run after checkout')
signing_env = signing_steps.fetch(signing_helper_index).fetch('env')
assert.call(signing_env.fetch('PEPPY_MACOS_SIGNING_MODE').include?("vars.PEPPY_MACOS_SIGNING_MODE || 'developer-id'"), 'stable readiness must default an absent macOS mode to strict')
assert.call(signing_env.fetch('PEPPY_WINDOWS_SIGNING_MODE').include?("vars.PEPPY_WINDOWS_SIGNING_MODE || 'authenticode'"), 'stable readiness must default an absent Windows mode to strict')
assert.call(signing.fetch('outputs').keys.sort == %w[android_verified desktop_verified ready], 'protected signing must expose only readiness and verified existing component state')
signing_checkout = signing_steps.fetch(signing_checkout_index)
assert.call(signing_checkout.dig('with', 'ref') == '${{ needs.prepare.outputs.sha }}', 'protected signing must pin checkout to the prepared SHA')
signing_context_guard_index = signing_steps.index { |step| step['name'] == 'Verify checked-out trusted signing context' }
signing_manifest_index = signing_steps.index { |step| step['run'] == 'cargo build --quiet --locked --manifest-path infra/release/manifest-verifier/Cargo.toml' }
signing_android_tools_index = signing_steps.index { |step| step['name'] == 'Prepare Android verification tools' }
assert.call(!signing_context_guard_index.nil? && signing_checkout_index < signing_context_guard_index && signing_context_guard_index < signing_manifest_index, 'signing must guard its pinned checkout before protected inputs')
assert.call(signing_steps.fetch(signing_context_guard_index).dig('env', 'CHANNEL') == 'stable' && signing_steps.fetch(signing_context_guard_index).dig('env', 'REQUESTED_SHA') == '${{ needs.prepare.outputs.sha }}', 'signing context guard must validate the prepared stable SHA')
assert.call(!signing_manifest_index.nil? && !signing_android_tools_index.nil? && signing_manifest_index < signing_helper_index && signing_android_tools_index < signing_helper_index, 'signing must prepare read-only desktop and Android verifiers before private key mapping')
existing_verification = signing_steps.find { |step| step['id'] == 'existing' }
assert.call(existing_verification&.fetch('run')&.include?('release-component-state.sh verify desktop') && existing_verification.fetch('run').include?('release-component-state.sh verify android'), 'signing must verify existing component candidates with the maintained helper')
assert.call(existing_verification.fetch('if').include?("steps.readiness.outputs.ready == 'true'") && existing_verification.dig('env', 'GH_TOKEN') == '${{ github.token }}', 'existing verification must wait for readiness and receive only its read-only GitHub token')

release_artifacts = release.fetch('jobs').fetch('artifacts')
assert.call(release_artifacts.fetch('needs').sort == %w[prepare signing], 'trusted artifacts must wait for signing readiness')
assert.call(release_artifacts.fetch('if').include?("needs.signing.outputs.ready == 'true'"), 'trusted artifacts must require ready signing inputs')
assert.call(release_artifacts.fetch('if').include?("needs.signing.outputs.desktop_verified == 'true'") && release_artifacts.fetch('if').include?("needs.signing.outputs.android_verified == 'true'"), 'artifact work must require a positive verification for every candidate')
assert.call(release_artifacts.fetch('if').include?("needs.prepare.outputs.desktop_existing != 'true' || (needs.prepare.outputs.android_skip != 'true' && needs.prepare.outputs.android_existing != 'true')"), 'both complete or Android-ineligible desktop recovery must not call an all-skipped artifact workflow')
assert.call(release_artifacts.fetch('if').include?('!cancelled()'), 'trusted artifacts must not begin after cancellation')
assert.call(release_artifacts.fetch('with').fetch('build_desktop') == "${{ needs.prepare.outputs.desktop_existing != 'true' }}", 'stable recovery must skip desktop artifacts only after a candidate is separately verified')
assert.call(release_artifacts.fetch('with').fetch('build_ios') == "${{ needs.prepare.outputs.desktop_existing != 'true' }}", 'stable recovery must skip iOS artifacts with verified desktop reuse')
assert.call(release_artifacts.fetch('with').fetch('build_android') == "${{ needs.prepare.outputs.android_skip != 'true' && needs.prepare.outputs.android_existing != 'true' }}", 'stable recovery must build only missing eligible Android artifacts')
assert.call(release.fetch('jobs').fetch('publish').fetch('if').include?("needs.prepare.outputs.desktop_existing != 'true'"), 'desktop publisher must skip verified existing desktop releases')
%w[publish-server-image publish-relay-image publish-mcp-image publish-connector-image].each do |job_name|
  assert.call(release.fetch('jobs').fetch(job_name).fetch('if').include?("needs.prepare.outputs.desktop_existing != 'true'"), "#{job_name} must skip during desktop recovery")
end
assert.call(!ci_jobs.fetch('stable-release').fetch('if').include?('head_released'), 'outer CI must not suppress a same-SHA component recovery')

publish_needs = release.fetch('jobs').fetch('publish').fetch('needs')
assert.call(publish_needs.sort == %w[artifacts prepare publish-connector-image publish-mcp-image publish-relay-image publish-server-image signing], 'stable publish must wait for trusted artifacts and all image publishers')
assert.call(release.fetch('jobs').fetch('publish').fetch('if').include?("needs.publish-connector-image.result == 'success'"), 'desktop publication must require connector promotion success')
assert.call(release.fetch('jobs').fetch('publish').fetch('if').include?('!cancelled()'), 'release publishing must not begin after cancellation')
%w[publish-server-image publish-relay-image publish-mcp-image publish-connector-image].each do |job_name|
  assert.call(release.fetch('jobs').fetch(job_name).fetch('if').include?('!cancelled()'), "#{job_name} must not begin after cancellation")
end

artifacts = load_workflow.call('build-artifacts.yml').fetch('jobs')
artifact_cache_steps = artifacts.flat_map { |name, job| job.fetch('steps', []).map { |step| [name, step] } }.select { |_name, step| step['uses']&.match?(%r{\A(actions/cache|Swatinem/rust-cache)}) }
assert.call(artifact_cache_steps.length == 1 && artifact_cache_steps.first.first == 'android-development-artifacts' && artifact_cache_steps.first.last['uses'].start_with?('actions/cache/restore@'), 'artifact builds may only read the existing Android dependency cache; never create competing release caches')
assert.call(artifact_cache_steps.first.last.fetch('with') == gradle_dependency_cache, 'release builds must reuse the same verified dependency snapshot as Android validation')
%w[android desktop ios].each do |component|
  job = artifacts.fetch("#{component}-development-artifacts")
  assert.call(job.fetch('if') == "inputs.build_#{component} != false", "#{component} artifact job must run unless explicitly disabled")
end
desktop_steps = artifacts.fetch('desktop-development-artifacts').fetch('steps')
desktop_precheck = desktop_steps.find { |step| step['name'] == 'Reject untrusted updater build context' }
desktop_checkout = desktop_steps.find { |step| step['uses']&.start_with?('actions/checkout@') }
desktop_guard = desktop_steps.find { |step| step['name'] == 'Verify checked-out trusted updater context' }
assert.call(desktop_precheck.fetch('if') == "inputs.trusted_update_build || inputs.macos_distribution == 'app-store'", 'App Store builds must validate trusted ref context before checkout')
assert.call(desktop_guard.fetch('if') == "inputs.trusted_update_build || inputs.macos_distribution == 'app-store'", 'App Store builds must verify checked-out HEAD before repository code receives secrets')
assert.call(desktop_steps.index(desktop_precheck) < desktop_steps.index(desktop_checkout) && desktop_steps.index(desktop_checkout) < desktop_steps.index(desktop_guard), 'trusted desktop context checks must bracket checkout')
desktop_matrix = artifacts.fetch('desktop-development-artifacts').dig('strategy', 'matrix')
assert.call(
  desktop_matrix.include?('fromJSON') &&
  desktop_matrix.include?('"target":"aarch64-apple-darwin"') &&
  desktop_matrix.include?('"target":"x86_64-apple-darwin"') &&
  desktop_matrix.include?('"path":"apps/desktop/src-tauri/target/universal-apple-darwin/release/bundle/macos/*.pkg'),
  'macOS artifact matrix must retain one universal App Store entry and both direct architectures'
)
matrix_entries = desktop_matrix.scan(/'(\{"include":[^']*)'/).map { |(literal)| JSON.parse(literal).fetch('include') }
assert.call(matrix_entries.length == 3, 'desktop artifact matrix must define the App Store, direct, and direct-without-Intel-macOS JSON literals')
matrix_names = ->(entries) { entries.map { |entry| entry.fetch('name') } }
app_store_matrix = matrix_entries.find { |entries| matrix_names.call(entries) == %w[macos] }
direct_matrix = matrix_entries.find { |entries| matrix_names.call(entries).include?('macos-x64') }
without_intel_matrix = matrix_entries.find { |entries| matrix_names.call(entries).include?('macos-arm64') && !matrix_names.call(entries).include?('macos-x64') }
assert.call(!app_store_matrix.nil? && !direct_matrix.nil? && !without_intel_matrix.nil?, 'desktop artifact matrix must include App Store, default direct, and no-Intel direct variants')
assert.call(matrix_names.call(direct_matrix) == %w[linux macos-arm64 macos-x64 windows], 'default desktop artifact matrix must build linux, macos-arm64, macos-x64, and windows')
assert.call(matrix_names.call(without_intel_matrix) == %w[linux macos-arm64 windows] && without_intel_matrix == direct_matrix.reject { |entry| entry['name'] == 'macos-x64' }, 'no-Intel desktop artifact matrix must equal the default matrix minus exactly the macos-x64 entry')
assert.call(matrix_names.call(app_store_matrix) == %w[macos], 'App Store desktop artifact matrix must keep its single universal macos entry')
build_artifacts_triggers = load_workflow.call('build-artifacts.yml').fetch(true)
%w[workflow_call workflow_dispatch].each do |event|
  definition = build_artifacts_triggers.fetch(event).fetch('inputs').fetch('build_macos_x64')
  assert.call(definition['type'] == 'boolean' && definition['default'] == true, "build-artifacts #{event} must declare build_macos_x64 as a boolean defaulting to true")
end
assert.call(ci_jobs.fetch('development-artifacts').fetch('with').fetch('build_macos_x64') == "${{ github.event_name != 'pull_request' }}", 'CI development artifacts must skip the Intel macOS bundle only for pull requests')
build_artifact_calls = %w[release.yml testflight.yml].flat_map { |name| load_workflow.call(name).fetch('jobs').values.select { |job| job['uses'] == './.github/workflows/build-artifacts.yml' } }
assert.call(build_artifact_calls.length == 2 && build_artifact_calls.none? { |job| job.fetch('with', {}).key?('build_macos_x64') }, 'release and TestFlight artifact builds must keep the default Intel macOS bundle without passing build_macos_x64')
mode_validation = desktop_steps.find { |step| step['run'] == 'bash .github/scripts/release-signing-readiness.sh --validate-modes' }
assert.call(!mode_validation.nil?, 'trusted builds must validate both signing modes before platform work')
mode_env = mode_validation.fetch('env')
assert.call(mode_env.fetch('PEPPY_MACOS_SIGNING_MODE').include?("vars.PEPPY_MACOS_SIGNING_MODE || 'developer-id'"), 'trusted build policy validation must default an absent macOS mode to strict')
assert.call(mode_env.fetch('PEPPY_WINDOWS_SIGNING_MODE').include?("vars.PEPPY_WINDOWS_SIGNING_MODE || 'authenticode'"), 'trusted build policy validation must default an absent Windows mode to strict')
bundle_step = desktop_steps.find { |step| step['run'] == 'infra/release/build-desktop-bundles.sh' }
bundle_env = bundle_step.fetch('env')
assert.call(bundle_env.fetch('PEPPY_MACOS_SIGNING_MODE').include?('vars.PEPPY_MACOS_SIGNING_MODE'), 'desktop bundling must receive the macOS mode')
assert.call(bundle_env.fetch('PEPPY_WINDOWS_SIGNING_MODE').include?('vars.PEPPY_WINDOWS_SIGNING_MODE'), 'desktop bundling must receive the Windows mode')
windows_import = desktop_steps.find { |step| step['name'] == 'Import protected Authenticode certificate' }
windows_cleanup = desktop_steps.find { |step| step['name'] == 'Remove protected Authenticode certificate' }
assert.call(windows_import.fetch('if').include?("vars.PEPPY_WINDOWS_SIGNING_MODE != 'none'"), 'Windows none mode must skip certificate import')
assert.call(windows_cleanup.fetch('if').include?("vars.PEPPY_WINDOWS_SIGNING_MODE != 'none'"), 'Windows none mode must skip certificate cleanup')
mode_validation_index = desktop_steps.index(mode_validation)
windows_import_index = desktop_steps.index(windows_import)
bundle_step_index = desktop_steps.index(bundle_step)
assert.call(mode_validation_index < windows_import_index && mode_validation_index < bundle_step_index, 'policy validation must precede Windows certificate import and desktop bundling')
android = artifacts.fetch('android-development-artifacts').fetch('steps').find { |step| step.dig('with', 'name') == 'android-release-artifacts' }
ios = artifacts.fetch('ios-development-artifacts').fetch('steps').find { |step| step.dig('with', 'name')&.start_with?('ios-') }
assert.call(android.dig('with', 'name') == 'android-release-artifacts', 'trusted Android artifacts must use the release namespace')
assert.call(ios.dig('with', 'name').include?("inputs.trusted_update_build && 'release' || 'development'"), 'iOS artifacts must separate release and development namespaces')

notes_step = publisher_steps.find { |step| step['run'] == 'infra/release/release-notes.sh "$VERSION" > dist/notes.md' }
notes_env = notes_step.fetch('env')
assert.call(notes_env.fetch('TRUSTED_UPDATE_BUILD') == '${{ inputs.trusted_update_build }}', 'release notes must receive trusted-build status')
assert.call(notes_env.fetch('PEPPY_MACOS_SIGNING_MODE').include?("vars.PEPPY_MACOS_SIGNING_MODE || 'developer-id'"), 'release notes must receive the strict-default macOS mode')
assert.call(notes_env.fetch('PEPPY_WINDOWS_SIGNING_MODE').include?("vars.PEPPY_WINDOWS_SIGNING_MODE || 'authenticode'"), 'release notes must receive the strict-default Windows mode')
android_notes_step = publisher_steps.find { |step| step['run'] == 'infra/release/release-notes.sh "$VERSION" --component android > dist/notes.md' }
assert.call(android_notes_step&.dig('env', 'TRUSTED_UPDATE_BUILD') == '${{ inputs.trusted_update_build }}', 'Android release notes must receive trusted-build status')
publisher_group = publisher.fetch('jobs').fetch('publish').fetch('concurrency').fetch('group')
assert.call(!publisher.fetch('jobs').fetch('publish').key?('needs'), 'attestation must run in the protected publisher job without a second environment approval')
assert.call(publisher_group == "${{ inputs.component == 'android' && 'release-publish-android' || 'release-publish' }}", 'desktop publishing must keep the release-publish group while Android queues separately')

dev_artifacts_with = ci_jobs.fetch('development-artifacts').fetch('with')
assert.call(dev_artifacts_with.fetch('build_android') == "${{ (github.event_name == 'push' && (needs.version.outputs.android_changed == 'true' || needs.version.outputs.android_budget_refresh == 'true')) || (github.event_name != 'push' && needs.changes.outputs.artifacts_android == 'true') }}", 'pushes must build Android only when its release inputs changed or its budget needs a refresh')
android_publish_secrets = [ci_jobs.fetch('publish-prerelease-android'), release.fetch('jobs').fetch('publish-android')].map { |job| job.fetch('secrets').keys.sort }
assert.call(android_publish_secrets.all? { |keys| keys == %w[PEPPY_RELEASE_GPG_KEY PEPPY_RELEASE_GPG_PASSPHRASE] }, 'Android publishers must receive only the checksum GPG secrets')

read_workflow = ->(name) { File.read(File.join(root, 'workflows', name)) }
declared_secrets = lambda do |workflow, name|
  declarations = workflow.fetch(true).fetch('workflow_call').fetch('secrets', {})
  assert.call(declarations.values.all? { |spec| spec == { 'required' => false } }, "#{name} secrets must be declared optional")
  declarations.keys.sort
end
referenced_secrets = ->(text) { text.scan(/secrets\.([A-Za-z0-9_]+)/).flatten.uniq.sort }
artifact_secret_names = %w[
  APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_MAS_CERTIFICATE_P12 APPLE_MAS_CERTIFICATE_PASSWORD APPLE_MAS_INSTALLER_CERTIFICATE
  APPLE_MAS_INSTALLER_IDENTITY APPLE_MAS_PROVISIONING_PROFILE_BASE64 APPLE_MAS_SIGNING_IDENTITY APPLE_PASSWORD APPLE_SIGNING_IDENTITY APPLE_TEAM_ID
  PEPPY_ANDROID_KEYSTORE_BASE64 PEPPY_ANDROID_KEYSTORE_PASSWORD PEPPY_ANDROID_KEY_ALIAS PEPPY_ANDROID_KEY_PASSWORD
  PEPPY_RELEASE_RPM_GPG_KEY PEPPY_UPDATER_PRIVATE_KEY PEPPY_UPDATER_PRIVATE_KEY_PASSWORD
  WINDOWS_CERTIFICATE WINDOWS_CERTIFICATE_PASSWORD
].freeze
publish_secret_names = %w[
  PEPPY_RELEASE_GPG_KEY PEPPY_RELEASE_GPG_PASSPHRASE PEPPY_UPDATER_PRIVATE_KEY PEPPY_UPDATER_PRIVATE_KEY_PASSWORD
].freeze
named_secret_map = lambda do |job, names, caller_name|
  secrets = job['secrets']
  assert.call(secrets.is_a?(Hash), "#{caller_name} must pass secrets by explicit name, not inherit")
  assert.call(secrets.keys.sort == names, "#{caller_name} must map exactly the callee's declared secrets")
  names.each do |name|
    assert.call(secrets.fetch(name) == "${{ secrets.#{name} }}", "#{caller_name} must map #{name} by identity")
  end
end

build_text = read_workflow.call('build-artifacts.yml')
publish_text = read_workflow.call('publish-release.yml')
build_workflow = YAML.load(build_text)
publish_workflow = YAML.load(publish_text)
assert.call(declared_secrets.call(build_workflow, 'build-artifacts') == artifact_secret_names, 'build-artifacts must declare exactly its signing secrets')
assert.call(referenced_secrets.call(build_text) == artifact_secret_names, 'build-artifacts must not reference undeclared secrets')
assert.call(declared_secrets.call(publish_workflow, 'publish-release') == publish_secret_names, 'publish-release must declare exactly its signing secrets')
assert.call(referenced_secrets.call(publish_text) == publish_secret_names, 'publish-release must not reference undeclared secrets')

named_secret_map.call(release.fetch('jobs').fetch('artifacts'), artifact_secret_names, 'release artifacts')
named_secret_map.call(ci_jobs.fetch('development-artifacts'), artifact_secret_names, 'CI development artifacts')
named_secret_map.call(release.fetch('jobs').fetch('publish'), publish_secret_names, 'release publish')
named_secret_map.call(ci_jobs.fetch('publish-prerelease'), publish_secret_names, 'CI prerelease publish')

assert.call(build_workflow.fetch('jobs').fetch('desktop-development-artifacts').fetch('environment') == "${{ inputs.macos_distribution == 'app-store' && 'mac-app-store' || inputs.trusted_update_build && format('updates-{0}', inputs.update_channel) || 'development-artifacts' }}", 'App Store artifacts must use their protected environment without changing direct builds')
assert.call(publish_workflow.fetch('jobs').fetch('publish').fetch('environment') == "${{ inputs.channel == 'stable' && 'updates-stable' || inputs.channel == 'staging' && 'updates-staging' || 'invalid-update-channel' }}", 'publish environment selection must stay unchanged')
assert.call(ci_jobs.fetch('development-artifacts').fetch('with').fetch('trusted_update_build') == "${{ github.event_name == 'push' && github.ref == 'refs/heads/staging' }}", 'CI artifact trust predicate must stay unchanged')
ci_artifacts_with = ci_jobs.fetch('development-artifacts').fetch('with')
assert.call(ci_artifacts_with.fetch('build_desktop').include?("github.event_name == 'push' && github.ref == 'refs/heads/staging'"), 'trusted staging artifacts must include desktop')

android_job = artifacts.fetch('android-development-artifacts')
assert.call(android_job.fetch('environment') == "${{ inputs.trusted_update_build && format('updates-{0}', inputs.update_channel) || 'development-artifacts' }}", 'Android artifacts must use the trusted update environment')
android_steps = android_job.fetch('steps')
android_precheck = android_steps.find { |step| step['name'] == 'Reject untrusted Android build context' }
android_guard = android_steps.find { |step| step['name'] == 'Verify checked-out trusted Android context' }
android_validation = android_steps.find { |step| step['name'] == 'Validate protected Android signing inputs' }
android_stop_gradle = android_steps.find { |step| step['name'] == 'Stop Android Gradle daemon before signing' }
android_checkout = android_steps.find { |step| step['uses']&.start_with?('actions/checkout@') }
assert.call(!android_precheck.nil? && !android_guard.nil?, 'trusted Android builds must check context before and after checkout')
assert.call(android_precheck.fetch('run').include?(trusted_contexts), 'Android pre-check must match the trusted context matrix')
assert.call(!android_precheck.fetch('run').include?('BUILD_DESKTOP'), 'trusted Android builds must not couple protected Android work to desktop artifacts')
android_sign = android_steps.find { |step| step['run'] == 'bash infra/release/sign-android-artifacts.sh dist/android-release/peppy-android-unsigned.apk dist/android-release/peppy-android-unsigned.aab dist/android-release' }
assert.call(!android_sign.nil?, 'trusted Android builds must sign release artifacts after building')
trusted_android_build = android_steps.find { |step| step['name'] == 'Build trusted Android release artifacts' }
android_artifacts_go = android_steps.find { |step| step['uses']&.start_with?('actions/setup-go@') }
android_artifacts_aar = android_steps.find { |step| step['name'] == 'Build Google Messages AAR' }
assert.call(android_artifacts_go && android_artifacts_go.fetch('uses') == 'actions/setup-go@d8cbb8045d7f43706b9177cceb36c1f91a6644d5' && android_artifacts_go.fetch('with') == { 'go-version' => '1.27.3', 'cache' => false }, 'Android artifact builds must pin Go 1.27.3 without a shared cache')
assert.call(android_artifacts_aar && android_artifacts_aar.fetch('if') == 'inputs.trusted_update_build' && android_artifacts_aar.fetch('run').include?('export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"') && android_artifacts_aar.fetch('run').include?('apps/android/googlemessages/build-aar.sh') && android_artifacts_aar.fetch('run').include?('apps/android/googlemessages/check-licenses.sh'), 'trusted Android artifact builds must build and check the Google Messages AAR')
android_artifacts_sideload_steps = android_steps.select { |step| step['run']&.match?(/:app:\w*Sideload/) }
assert.call(!android_artifacts_sideload_steps.empty? && android_steps.index(android_artifacts_go) < android_steps.index(android_artifacts_aar) && android_artifacts_sideload_steps.all? { |step| android_steps.index(android_artifacts_aar) < android_steps.index(step) }, 'Android artifact builds must provision Go and build the AAR before every sideload Gradle task')
assert.call(trusted_android_build.fetch('run').include?(':app:assembleSideload') && trusted_android_build.fetch('run').include?(':app:verifySideloadGoogleMessagesLink') && trusted_android_build.fetch('run').include?(':app:bundleRelease'), 'trusted Android builds must assemble and verify the sideload APK and clean release AAB')
assert.call(!trusted_android_build.fetch('env').key?('PEPPY_GOOGLE_MESSAGES_LICENSE_SIGNOFF') && !trusted_android_build.fetch('run').include?('PEPPY_GOOGLE_MESSAGES_LICENSE_SIGNOFF') && !trusted_android_build.fetch('run').include?('google_messages_link_args') && trusted_android_build.fetch('run').include?('-PpeppyGoogleMessagesLink=true'), 'trusted Android builds must enable the Google Messages link directly without a sign-off variable or conditional argument branch')
assert.call(trusted_android_build.fetch('run').include?('app/build/outputs/apk/sideload/app-sideload-unsigned.apk'), 'trusted Android builds must stage the unsigned sideload APK')
assert.call(trusted_android_build.fetch('run').include?(':app:bundleRelease :app:mergeReleaseNativeDebugMetadata -PpeppyDistribution=play'), 'trusted Android builds must produce release native debug symbols with the Play bundle')
assert.call(!android_validation.nil? && !android_stop_gradle.nil?, 'trusted Android builds must validate inputs and stop Gradle before signing')
assert.call(android_stop_gradle.fetch('working-directory') == 'apps/android' && android_stop_gradle.fetch('run') == './gradlew --stop', 'trusted Android builds must stop Gradle in the Android project before signing')
assert.call(android_steps.index(android_precheck) < android_steps.index(android_checkout) && android_steps.index(android_checkout) < android_steps.index(android_guard) && android_steps.index(android_guard) < android_steps.index(android_validation) && android_steps.index(android_validation) < android_steps.index(android_stop_gradle) && android_steps.index(android_stop_gradle) < android_steps.index(android_sign), 'Android trust validation and Gradle shutdown must precede secret-scoped signing')
android_distribution_verification = android_steps.find { |step| step['name'] == 'Verify trusted Android distribution metadata and symbols' }
assert.call(android_distribution_verification && android_distribution_verification.fetch('env').fetch('PEPPY_GOOGLE_MESSAGES_LINK_EXPECTED') == 'true' && android_distribution_verification.fetch('run').include?('verify-android-distribution.sh') && android_steps.index(android_sign) < android_steps.index(android_distribution_verification), 'trusted Android builds must expect the Google Messages link during final distribution verification after signing')
android_sign_env = android_sign.fetch('env')
%w[PEPPY_ANDROID_KEYSTORE_BASE64 PEPPY_ANDROID_KEYSTORE_PASSWORD PEPPY_ANDROID_KEY_ALIAS PEPPY_ANDROID_KEY_PASSWORD].each do |name|
  assert.call(android_sign_env.fetch(name) == "${{ inputs.trusted_update_build && secrets.#{name} || '' }}", "Android signer must receive #{name} only for trusted builds")
end
assert.call(android_sign_env.fetch('PEPPY_ANDROID_SIGNING_CERT_SHA256') == "${{ inputs.trusted_update_build && vars.PEPPY_ANDROID_SIGNING_CERT_SHA256 || '' }}", 'Android signer must receive the protected certificate fingerprint only for trusted builds')
assert.call(android_steps.any? { |step| step.dig('with', 'path') == 'dist/android-release/peppy-android-debug.apk' }, 'development Android artifact must contain only the debug APK')
assert.call(android_steps.any? { |step| step.dig('with', 'path') == "dist/android-release/peppy-android.apk\ndist/android-release/peppy-android.aab\ndist/android-release/peppy-android-arm64-v8a.apk\ndist/android-release/peppy-android-x86_64.apk\ndist/android-release/peppy-android-native-debug-symbols.zip\n" }, 'release Android artifact must contain only signed assets and native debug symbols')
android_development_build = android_steps.find { |step| step['name'] == 'Build development Android debug APK' }
assert.call(android_development_build.fetch('env').fetch('PEPPY_ANDROID_NATIVE_PROFILE') == 'release', 'development Android builds must retain release native compilation')
assert.call(android_development_build.fetch('run').include?(':app:verifyReleaseManifestSecurity :app:assembleDebug :app:assembleSideload :app:verifySideloadGoogleMessagesLink -PpeppyDistribution=direct'), 'development Android builds must verify the direct sideload link before producing artifacts')
assert.call(android_development_build.fetch('run').include?(':app:bundleRelease -PpeppyDistribution=play'), 'development Android builds must build the Play bundle only under the Play distribution')

stage_script = File.read(File.join(root, '..', 'infra', 'release', 'stage-assets.sh'))
assert.call(stage_script.include?("peppy-android.apk") && stage_script.include?("peppy-android.aab"), 'staging must require signed Android artifact names')
%w[arm64-v8a x86_64].each do |abi|
  assert.call(stage_script.include?(%Q[find_exact "$android" 'peppy-android-#{abi}.apk']) && stage_script.include?(%Q[peppy-$version-android-#{abi}.apk]), "staging must require and name the #{abi} APK")
end
assert.call(!stage_script.include?('peppy-android-unsigned'), 'staging must reject old unsigned Android artifact names')
verify_step = publisher_steps.find { |step| step['run'] == 'bash infra/release/verify-android-artifacts.sh "dist/release/peppy-$VERSION-android.apk" "dist/release/peppy-$VERSION-android.aab" "dist/release/peppy-$VERSION-android-arm64-v8a.apk" "dist/release/peppy-$VERSION-android-x86_64.apk"' }
assert.call(!verify_step.nil?, 'publisher must independently verify staged Android signatures')
assert.call(verify_step.fetch('env').fetch('PEPPY_ANDROID_SIGNING_CERT_SHA256') == "${{ inputs.trusted_update_build && vars.PEPPY_ANDROID_SIGNING_CERT_SHA256 || '' }}", 'publisher must use the protected certificate fingerprint')
assert.call(verify_step.fetch('env').fetch('VERSION') == '${{ inputs.version }}', 'publisher Android verification must receive the release version')
publisher_java = publisher_steps.find { |step| immutable_action_ref.call(step['uses'], 'actions/setup-java') }
assert.call(!publisher_java.nil?, 'publisher must select JDK 17 via an immutable setup-java commit SHA before Android signature verification')
assert.call(publisher_java.fetch('with') == { 'distribution' => 'temurin', 'java-version' => '17' }, 'publisher must use pinned Temurin JDK 17')
assert.call(publisher_steps.index(publisher_java) < publisher_steps.index(verify_step), 'publisher JDK setup must precede Android signature verification')
publisher_stage = publisher_steps.find { |step| step['run'] == 'infra/release/stage-assets.sh --group android "$VERSION" "$CHANNEL" dist/download dist/release' }
publisher_desktop_stage = publisher_steps.find { |step| step['run'] == 'infra/release/stage-assets.sh --group desktop "$VERSION" "$CHANNEL" dist/download dist/release' }
publisher_updater_sign = publisher_steps.find { |step| step['run'] == 'infra/release/sign-update-assets.sh "$VERSION" "$CHANNEL" dist/release' }
publisher_checksums = publisher_steps.find { |step| step['run'] == 'infra/release/write-checksums.sh dist/release' }
publisher_create = publisher_steps.find { |step| step['id'] == 'create-draft' }
publisher_finalize = publisher_steps.find { |step| step['id'] == 'finalize-release' }
publisher_staging_guard = publisher_steps.find { |step| step['run']&.include?('staging prerelease guard blocked finalization') }
publisher_context_guard = publisher_steps.find { |step| step['run'] == 'bash .github/scripts/release-context-guard.sh' }
publisher_existing_guard = publisher_steps.find { |step| step['id'] == 'guard' }
assert.call(!publisher_stage.nil? && !publisher_desktop_stage.nil? && !publisher_updater_sign.nil? && !publisher_checksums.nil? && !publisher_create.nil? && !publisher_finalize.nil?, 'publisher must retain component staging, desktop updater signing, checksums, and release creation')
assert.call(publisher_stage.fetch('if').include?("inputs.component == 'android'") && publisher_desktop_stage.fetch('if').include?("inputs.component == 'desktop'"), 'publisher must stage the selected component only')
assert.call([publisher_context_guard, publisher_stage, verify_step, publisher_checksums, publisher_create, publisher_finalize].map { |step| publisher_steps.index(step) }.each_cons(2).all? { |a, b| a < b }, 'Android verification and checksums must precede draft creation and finalization')
assert.call(publisher_steps.index(publisher_desktop_stage) < publisher_steps.index(publisher_updater_sign) && publisher_steps.index(publisher_updater_sign) < publisher_steps.index(publisher_create), 'desktop publisher must sign update assets before release creation')
assert.call(publisher_steps.index(publisher_create) < publisher_steps.index(publisher_staging_guard) && publisher_steps.index(publisher_staging_guard) < publisher_steps.index(publisher_finalize), 'staging guard must run between draft and finalization')
assert.call(publisher_staging_guard.fetch('run').include?('guard=$(infra/release/prerelease-guard.sh --prefix "$TAG_PREFIX" "$VERSION")') && publisher_staging_guard.fetch('run').include?(%q[if [ "$guard" != 'skip=false' ]; then]), 'staging guard must require explicit skip=false')
Dir.mktmpdir('peppy-prerelease-finalize-guard') do |fixture|
  FileUtils.mkdir_p(File.join(fixture, 'infra', 'release'))
  FileUtils.mkdir_p(File.join(fixture, 'bin'))
  File.write(File.join(fixture, 'infra', 'release', 'prerelease-guard.sh'), "#!/usr/bin/env bash\nexit 1\n")
  File.write(File.join(fixture, 'bin', 'git'), "#!/usr/bin/env bash\nexit 0\n")
  [File.join(fixture, 'infra', 'release', 'prerelease-guard.sh'), File.join(fixture, 'bin', 'git')].each { |path| File.chmod(0o755, path) }
  env = { 'PATH' => "#{fixture}/bin:#{ENV.fetch('PATH')}", 'TAG_PREFIX' => 'v', 'VERSION' => '1.2.3-staging.1' }
  _, _, status = Open3.capture3(env, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', publisher_staging_guard.fetch('run'), chdir: fixture)
  assert.call(!status.success?, 'staging guard must fail closed when prerelease guard exits with an error')
end
assert.call(publisher_create.fetch('run').include?('publish-github-release.sh create-draft') && publisher_finalize.fetch('run').include?('publish-github-release.sh finalize'), 'publisher must create and finalize by draft ID')
assert.call(publisher_steps.none? { |step| step['run']&.include?('gh release edit') }, 'publisher must not finalize by tag lookup')
assert.call(publisher.fetch('jobs').fetch('publish').dig('env', 'TAG_PREFIX') == "${{ inputs.component == 'android' && 'android-v' || 'v' }}", 'Android release commands must resolve to android-v tags')
assert.call(publisher_existing_guard.fetch('run').include?('release-component-state.sh verify "$COMPONENT" "$VERSION" "$SHA"'), 'serialized stable publisher must revalidate an existing component before skipping writes')
assert.call(publisher_existing_guard.fetch('run').include?('remote_tags=$(git ls-remote --tags origin') && publisher_existing_guard.fetch('run').include?('releases_json=$(gh api --paginate'), 'serialized stable publisher must distinguish absent remote state from an existing invocation before verification')
assert.call(publisher_existing_guard.fetch('run').include?('if [ "$CHANNEL" = staging ]; then') && publisher_existing_guard.fetch('run').include?('gh api -X DELETE'), 'staging draft recovery must remain isolated from stable existing-release handling')
staging_cleanup = publisher_steps.find { |step| step['if'] == "failure() && steps.guard.outputs.skip != 'true' && inputs.channel == 'staging' && steps.create-draft.outputs.release_id != ''" }
stable_failure = publisher_steps.find { |step| step['if'] == "failure() && steps.guard.outputs.skip != 'true' && inputs.channel == 'stable' && steps.create-draft.outputs.release_id != ''" }
assert.call(!staging_cleanup.nil? && staging_cleanup.fetch('run').include?('publish-github-release.sh cleanup-draft "$COMPONENT" "$VERSION" "$RELEASE_ID"') && staging_cleanup.dig('env', 'RELEASE_ID') == '${{ steps.create-draft.outputs.release_id }}', 'staging failure cleanup must use this run’s draft ID')
assert.call(!stable_failure.nil? && stable_failure.fetch('run').include?('::error::') && !stable_failure.fetch('run').include?('cleanup-draft') && stable_failure.dig('env', 'RELEASE_ID') == '${{ steps.create-draft.outputs.release_id }}', 'stable failure must report the draft without deletion')
assert.call(publisher_steps.count { |step| step['run']&.include?('publish-github-release.sh cleanup-draft') } == 1, 'only staging may invoke draft cleanup')
Dir.mktmpdir('peppy-stable-publish-guard') do |fixture|
  bin = File.join(fixture, 'bin')
  FileUtils.mkdir_p(bin)
  File.write(File.join(bin, 'git'), <<~'SH')
    #!/usr/bin/env bash
    set -euo pipefail
    [ "$1" = ls-remote ] || exit 97
    printf '%s\n' "$*" >> "$GIT_LOG"
    [ "${REMOTE_TAG:-false}" = false ] || echo 'abc refs/tags/v1.2.3'
  SH
  File.write(File.join(bin, 'gh'), <<~'SH')
    #!/usr/bin/env bash
    set -euo pipefail
    printf '%s\n' "$*" >> "$GH_LOG"
    if [ "$*" = 'api -X DELETE repos/example/peppy/releases/123' ]; then exit 0; fi
    [ "$1" = api ] && [ "$2" = --paginate ] && [ "$3" = "repos/example/peppy/releases?per_page=100" ] && [ "$#" -eq 3 ] || exit 98
    case "${GH_MODE:-fresh}" in
      fresh) echo '[]' ;;
      published) echo '[{"id":123,"tag_name":"v1.2.3","draft":false}]' ;;
      draft) echo '[{"id":123,"tag_name":"v1.2.3","draft":true}]' ;;
      multipage) echo '[{"id":123,"tag_name":"v1.2.3","draft":true}][{"id":124,"tag_name":"v1.2.3","draft":false}]' ;;
      empty) ;;
      *) exit 99 ;;
    esac
  SH
  [File.join(bin, 'git'), File.join(bin, 'gh')].each { |path| File.chmod(0o755, path) }
  FileUtils.mkdir_p(File.join(fixture, '.github', 'scripts'))
  File.write(File.join(fixture, '.github', 'scripts', 'release-component-state.sh'), "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"$VERIFY_LOG\"\n[ \"${VERIFY_FAIL:-false}\" = false ]\n")
  output = File.join(fixture, 'github-output')
  environment = {
    'PATH' => "#{bin}:#{ENV.fetch('PATH')}", 'GIT_LOG' => File.join(fixture, 'git.log'), 'GH_LOG' => File.join(fixture, 'gh.log'), 'VERIFY_LOG' => File.join(fixture, 'verify.log'),
    'GITHUB_OUTPUT' => output, 'GITHUB_REPOSITORY' => 'example/peppy', 'CHANNEL' => 'stable', 'VERSION' => '1.2.3', 'TAG_PREFIX' => 'v',
    'COMPONENT' => 'desktop', 'SHA' => 'a' * 40, 'GH_TOKEN' => 'fixture-token'
  }
  [['fresh', false, false, false, false], ['published', false, true, true, false], ['draft', true, true, true, false], ['multipage', false, true, true, false]].each do |mode, remote, skip, verify, delete|
    [output, environment['GH_LOG'], environment['VERIFY_LOG']].each { |path| FileUtils.rm_f(path) }
    _, stderr, status = Open3.capture3(environment.merge('GH_MODE' => mode, 'REMOTE_TAG' => remote.to_s), 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', publisher_existing_guard.fetch('run'), chdir: fixture)
    log = File.read(environment['GH_LOG'])
    assert.call(status.success? && File.read(output) == "skip=#{skip}\n", "stable guard #{mode}/#{remote}: status=#{status.exitstatus} output=#{File.exist?(output) ? File.read(output).inspect : 'missing'} #{stderr}")
    assert.call(File.exist?(environment['VERIFY_LOG']) == verify && log.include?('DELETE') == delete, "stable guard must verify/delete correctly for #{mode}/#{remote}")
    assert.call(!log.include?('--arg'), 'stable publisher guard must pass jq arguments only to standalone jq')
  end
  [output, environment['GH_LOG'], environment['VERIFY_LOG']].each { |path| FileUtils.rm_f(path) }
  _, stderr, status = Open3.capture3(environment.merge('GH_MODE' => 'draft'), 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', publisher_existing_guard.fetch('run'), chdir: fixture)
  assert.call(!status.success? && stderr.include?('123') && stderr.include?('v1.2.3') && !File.exist?(environment['VERIFY_LOG']) && !File.read(environment['GH_LOG']).include?('DELETE'), 'orphaned stable draft must fail closed without verification or deletion')
  [['published', false], ['draft', true]].each do |mode, remote|
    [output, environment['GH_LOG'], environment['VERIFY_LOG']].each { |path| FileUtils.rm_f(path) }
    _, _, status = Open3.capture3(environment.merge('GH_MODE' => mode, 'REMOTE_TAG' => remote.to_s, 'VERIFY_FAIL' => 'true'), 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', publisher_existing_guard.fetch('run'), chdir: fixture)
    assert.call(!status.success? && File.exist?(environment['VERIFY_LOG']) && !File.read(environment['GH_LOG']).include?('DELETE'), 'verification failure must fail closed without deletion')
  end
  %w[api-error empty].each do |mode|
    _, _, failed_status = Open3.capture3(environment.merge('GH_MODE' => mode), 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', publisher_existing_guard.fetch('run'), chdir: fixture)
    assert.call(!failed_status.success?, "stable publisher guard must fail closed on #{mode}")
  end
end
publisher_prune = publisher_steps.find { |step| step['run']&.include?('prune-prereleases.sh') }
assert.call(publisher_prune.fetch('run').include?('--prefix "$TAG_PREFIX"'), 'prerelease pruning must stay scoped to the component tag prefix')

android_prerelease = ci_jobs.fetch('publish-prerelease-android')
assert.call(android_prerelease.fetch('needs').sort == %w[development-artifacts gate publish-prerelease version], 'Android prerelease publishing must wait for desktop prerelease publication')
assert.call(android_prerelease.fetch('with').fetch('component') == 'android', 'Android prerelease publishing must select the Android component')
assert.call(android_prerelease.fetch('if').include?("needs.gate.result == 'success'"), 'Android prerelease publishing must require a successful CI gate')
android_stable = release.fetch('jobs').fetch('publish-android')
assert.call(android_stable.fetch('needs').sort == %w[android-release-smoke artifacts prepare publish signing], 'Android stable publishing must wait for desktop stable publication and smoke')
assert.call(android_stable.fetch('with').fetch('component') == 'android', 'Android stable publishing must select the Android component')
assert.call(prepare_steps.any? { |step| step['run']&.include?(".name == \"gate\" and .conclusion == \"success\"") }, 'stable Android publishing must inherit the successful CI gate requirement')
release_publish_android_condition = android_stable.fetch('if')
release_android_context = {
  event: 'workflow_dispatch', ref: 'refs/heads/production', cancelled: false, implicit_success: false,
  results: { 'prepare' => 'success', 'signing' => 'success', 'artifacts' => 'success', 'publish' => 'success', 'android-release-smoke' => 'success' },
  outputs: {
    'prepare.skip' => false, 'prepare.android_skip' => false, 'prepare.android_existing' => false,
    'prepare.desktop_existing' => false, 'signing.ready' => true, 'signing.desktop_verified' => false
  }, inputs: { 'dry_run' => false }
}.freeze
assert.call(condition_allows.call(release_publish_android_condition, **release_android_context), 'publish-android must run for an ordinary successful stable release')
recovery_context = release_android_context.merge(results: release_android_context.fetch(:results).merge('publish' => 'skipped'), outputs: release_android_context.fetch(:outputs).merge('prepare.desktop_existing' => true, 'signing.desktop_verified' => true))
assert.call(condition_allows.call(release_publish_android_condition, **recovery_context), 'publish-android must follow a positively verified skipped desktop publisher')
%w[failure cancelled skipped].each do |result|
  assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(results: release_android_context.fetch(:results).merge('prepare' => result))), "publish-android must require successful preparation, not #{result}")
  assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(results: release_android_context.fetch(:results).merge('signing' => result))), "publish-android must require successful signing, not #{result}")
  assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(results: release_android_context.fetch(:results).merge('artifacts' => result))), "publish-android must require successful artifacts, not #{result}")
  assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(results: release_android_context.fetch(:results).merge('android-release-smoke' => result))), "publish-android must require successful release smoke, not #{result}")
end
assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(inputs: { 'dry_run' => true })), 'publish-android must not run during dry runs')
assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(outputs: release_android_context.fetch(:outputs).merge('prepare.android_skip' => true))), 'publish-android must not run when Android is ineligible')
assert.call(!condition_allows.call(release_publish_android_condition, **release_android_context.merge(results: release_android_context.fetch(:results).merge('publish' => 'skipped'))), 'publish-android must not accept an unverified skipped desktop publisher')

workflow_text = Dir[File.join(root, 'workflows', '*.{yml,yaml}')].sort.map { |path| File.read(path) }.join("\n")
assert.call(!workflow_text.include?('peppyGoogleMessagesLink=false'), 'workflows must not disable the Google Messages link with a default-off flag')
assert.call(!workflow_text.include?('PEPPY_GOOGLE_MESSAGES_LICENSE_SIGNOFF'), 'workflows must not retain the obsolete Google Messages licensing sign-off variable')
android_build_script = File.read(File.join(root, '..', 'apps', 'android', 'app', 'build.gradle.kts'))
assert.call(android_build_script.include?('tasks.register("verifyReleaseGoogleMessagesLink")'), 'release builds must verify Google Messages link presence or absence')
workflow_text.each_line.select { |line| line.include?(':app:bundleRelease') }.each do |line|
  assert.call(line.include?('-PpeppyDistribution=play'), 'every Play bundle invocation must explicitly select the Play distribution')
end
assert.call(!workflow_text.match?(/PEPPY_ANDROID_SKIP|skip_unchanged|SKIP_UNCHANGED/i), 'workflows must not expose an Android skip override')
workflow_documents = Dir[File.join(root, 'workflows', '*.{yml,yaml}')].map { |path| YAML.load_file(path) }
workflow_documents.each do |workflow|
  dispatch_inputs = workflow.dig(true, 'workflow_dispatch', 'inputs') || {}
  assert.call(dispatch_inputs.keys.none? { |name| name.match?(/(?:force|skip).*android|android.*(?:force|skip)/i) }, 'workflows must not expose a force/skip Android dispatch input')
end

release_tooling = ci_jobs.fetch('release-tooling')
assert.call(release_tooling.fetch('timeout-minutes') == 20, 'release tooling needs Android fixture installation headroom')
release_tooling_steps = release_tooling.fetch('steps')
release_tooling_java = release_tooling_steps.find { |step| immutable_action_ref.call(step['uses'], 'actions/setup-java') }
release_tooling_sdk = release_tooling_steps.find { |step| step['name'] == 'Install Android signing test SDK tools' }
assert.call(!release_tooling_java.nil? && release_tooling_java.fetch('with') == { 'distribution' => 'temurin', 'java-version' => '17' }, 'release tooling must install Temurin JDK 17')
assert.call(!release_tooling_sdk.nil? && release_tooling_sdk.fetch('run').include?('platforms;android-35') && release_tooling_sdk.fetch('run').include?('build-tools;35.0.0'), 'release tooling must install the Android signing test SDK platform and build tools')
assert.call(release_tooling_steps.index(release_tooling_java) < release_tooling_steps.index(release_tooling_sdk) && release_tooling_steps.index(release_tooling_sdk) < release_tooling_steps.index(release_tooling_steps.find { |step| step['run'] == 'infra/release/test-android-signing.sh' }), 'release tooling must set up JDK and SDK before real Android signing tests')
tooling_runs = release_tooling_steps.map { |step| step['run'] }
distribution_index = tooling_runs.index('infra/release/test-android-distribution.sh')
assert.call(tooling_runs[(distribution_index + 1), 3] == %w[infra/release/test-android-member-access.sh infra/release/test-android-smoke.sh infra/release/test-android-emulator-helpers.sh], 'release tooling must run Android smoke and member access fixtures after distribution')
minified = android_ci_jobs.fetch('android-minified-smoke')
assert.call(minified.fetch('needs') == 'android-native-preparation' && minified.fetch('runs-on') == 'ubuntu-24.04' && minified.fetch('timeout-minutes') == 45, 'minified smoke must run after native preparation on Ubuntu')
minified_steps = minified.fetch('steps')
minified_runs = minified_steps.map { |step| step['run'] }.compact.join("\n")
assert.call(minified_runs.include?(':app:assembleSideload -PpeppyDistribution=direct -PpeppyGoogleMessagesLink=true -PpeppySideloadDebugSigning=true') && minified_runs.include?(':app:bundleRelease -PpeppyDistribution=play -PpeppyGoogleMessagesLink=true'), 'minified smoke must build both distributions with their required properties')
assert.call(minified_runs.include?('infra/release/universal-apk-from-aab.sh apps/android/app/build/outputs/bundle/release/app-release.aab') && minified_runs.include?('apps/android/app/build/outputs/apk/sideload/app-sideload.apk'), 'minified smoke must use the signed sideload and Play bundle outputs')
minified_smoke_step = minified_steps.find { |step| step['run']&.include?('infra/release/smoke-android-apk.sh') }
assert.call(minified_smoke_step && minified_smoke_step['run'].include?('serial=$(infra/release/start-smoke-emulator.sh)') && !minified_smoke_step.key?('if') && !minified_smoke_step.key?('continue-on-error'), 'minified smoke must run unconditionally without tolerating errors')
minified_build_indexes = minified_steps.each_index.select { |index| minified_steps[index]['name'].to_s.start_with?('Build minified') }
minified_stop_index = minified_steps.index { |step| step['name'] == 'Stop Gradle daemons' }
assert.call(minified_build_indexes.length == 2 && minified_stop_index && minified_stop_index > minified_build_indexes.max && minified_stop_index < minified_steps.index(minified_smoke_step) && minified_steps.fetch(minified_stop_index)['working-directory'] == 'apps/android' && minified_steps.fetch(minified_stop_index)['run'] == './gradlew --stop', 'minified smoke must stop Gradle daemons after both builds and before the emulator smoke')
aggregate_step = android_aggregate.fetch('steps').first
assert.call(aggregate_step.fetch('env')['MINIFIED_SMOKE_RESULT'] == '${{ needs.android-minified-smoke.result }}' && aggregate_step.fetch('run').include?('"$MINIFIED_SMOKE_RESULT"'), 'Android aggregate must evaluate the minified smoke result')
release_smoke = release.fetch('jobs').fetch('android-release-smoke')
assert.call(release_smoke.fetch('needs').sort == %w[artifacts prepare signing] && release_smoke.fetch('runs-on') == 'ubuntu-24.04' && release_smoke.fetch('timeout-minutes') == 30 && release_smoke.fetch('permissions') == { 'contents' => 'read' }, 'release smoke must use the required prerequisites and least privilege')
release_smoke_steps = release_smoke.fetch('steps')
assert.call(release_smoke_steps.any? { |step| step.dig('with', 'name') == 'android-release-artifacts' }, 'release smoke must download the release artifacts')
assert.call(release_smoke_steps.any? { |step| step['uses']&.start_with?('actions/checkout@') && step.dig('with', 'ref') == '${{ needs.prepare.outputs.sha }}' }, 'release smoke must check out the release SHA')
release_smoke_runs = release_smoke_steps.map { |step| step['run'] }.compact.join("\n")
assert.call(release_smoke_runs.include?('infra/release/universal-apk-from-aab.sh dist/download/android-release-artifacts/peppy-android.aab') && release_smoke_runs.include?('serial=$(infra/release/start-smoke-emulator.sh)') && release_smoke_runs.include?('infra/release/smoke-android-apk.sh "$serial" "$RUNNER_TEMP/peppy-play-universal.apk" dist/download/android-release-artifacts/peppy-android-x86_64.apk'), 'release smoke must test the universal and x86_64 APKs')
release_smoke_step = release_smoke_steps.find { |step| step['run']&.include?('infra/release/smoke-android-apk.sh') }
assert.call(!release_smoke_step.key?('if') && !release_smoke_step.key?('continue-on-error'), 'release smoke must run unconditionally without tolerating errors')
assert.call(android_stable.fetch('if').include?("needs.android-release-smoke.result == 'success'"), 'Android publishing must require successful release smoke')
release_smoke_condition = release_smoke.fetch('if')
release_smoke_context = {
  event: 'workflow_dispatch', ref: 'refs/heads/production', cancelled: false, implicit_success: false,
  results: { 'prepare' => 'success', 'signing' => 'success', 'artifacts' => 'success' },
  outputs: {
    'prepare.skip' => false, 'prepare.android_skip' => false, 'prepare.android_existing' => false,
    'signing.ready' => true
  }, inputs: { 'dry_run' => false }
}.freeze
assert.call(condition_allows.call(release_smoke_condition, **release_smoke_context), 'release smoke must run for an ordinary trusted Android release')
assert.call(!condition_allows.call(release_smoke_condition, **release_smoke_context.merge(inputs: { 'dry_run' => true })), 'release smoke must not run during dry runs')
assert.call(!condition_allows.call(release_smoke_condition, **release_smoke_context.merge(outputs: release_smoke_context.fetch(:outputs).merge('prepare.skip' => true))), 'release smoke must not run when the release is skipped')
assert.call(!condition_allows.call(release_smoke_condition, **release_smoke_context.merge(outputs: release_smoke_context.fetch(:outputs).merge('prepare.android_skip' => true))), 'release smoke must not run when Android is ineligible')
assert.call(!condition_allows.call(release_smoke_condition, **release_smoke_context.merge(outputs: release_smoke_context.fetch(:outputs).merge('prepare.android_existing' => true))), 'release smoke must not run for an existing Android release')
assert.call(!condition_allows.call(release_smoke_condition, **release_smoke_context.merge(outputs: release_smoke_context.fetch(:outputs).merge('signing.ready' => false))), 'release smoke must not run without ready signing')
%w[failure cancelled skipped].each do |result|
  %w[prepare signing artifacts].each do |needed|
    assert.call(!condition_allows.call(release_smoke_condition, **release_smoke_context.merge(results: release_smoke_context.fetch(:results).merge(needed => result))), "release smoke must require successful #{needed}, not #{result}")
  end
end
bundletool_installs = workflow_documents.flat_map { |workflow| workflow.fetch('jobs', {}).values.flat_map { |job| job.fetch('steps', []).select { |step| step['name'] == 'Install verified bundletool' } } }
bundletool_pins = bundletool_installs.map { |step| [step.fetch('run')[%r{https://github.com/google/bundletool/releases/download/\S+}], step.fetch('run')[/\b[0-9a-f]{64}\b/]] }
assert.call(bundletool_pins.length == 3 && bundletool_pins.all? { |pins| pins.none?(&:nil?) } && bundletool_pins.uniq.length == 1, 'all bundletool workflows must use the same download URL and SHA-256')
assert.call(release_tooling_steps.none? { |step| step['run'] == 'infra/release/test-desktop-bundles.sh' }, 'Ubuntu release tooling must not run the native macOS plutil fixture')
release_macos_tooling = ci_jobs.fetch('release-macos-tooling')
assert.call(release_macos_tooling.fetch('runs-on') == 'macos-15' && release_macos_tooling.fetch('timeout-minutes') == 10, 'native release tooling must run on macOS')
release_macos_steps = release_macos_tooling.fetch('steps')
release_macos_node = release_macos_steps.find { |step| immutable_action_ref.call(step['uses'], 'actions/setup-node') }
assert.call(release_macos_node && release_macos_node.fetch('with') == { 'node-version-file' => '.node-version' }, 'native release tooling must provision the existing Node prerequisite without installing dependencies')
assert.call(release_macos_steps.any? { |step| step['run'] == 'infra/release/test-desktop-bundles.sh' }, 'native release tooling must run the real plutil desktop-bundle fixture')
gate = ci_jobs.fetch('gate')
assert.call(gate.fetch('needs').include?('release-macos-tooling'), 'the required CI gate must wait for native macOS release tooling')
gate_env = gate.fetch('steps').find { |step| step['name'] == 'Evaluate CI gate' }.fetch('env')
assert.call(gate_env == gate_env.merge('RELEASE_MACOS_TOOLING_RESULT' => '${{ needs.release-macos-tooling.result }}', 'RELEASE_MACOS_TOOLING_REQUIRED' => 'true'), 'the CI gate must require macOS native release tooling for every change, including infra/release paths')
trusted_android_build_steps = android_steps.select { |step| step['name'] == 'Build trusted Android release artifacts' }
assert.call(trusted_android_build_steps.length == 1, 'trusted Android builds must have exactly one release build step')
Dir.mktmpdir('peppy-android-release-test') do |fixture|
  FileUtils.mkdir_p(File.join(fixture, 'infra', 'compose'))
  FileUtils.mkdir_p(File.join(fixture, 'apps', 'android'))
  verifier = File.join(fixture, 'infra', 'compose', 'verify-android-native.sh')
  gradlew = File.join(fixture, 'apps', 'android', 'gradlew')
  capture = File.join(fixture, 'gradle-arguments.bin')
  File.write(verifier, "#!/usr/bin/env bash\nexit 0\n")
  File.write(gradlew, <<~'SH')
    #!/usr/bin/env bash
    set -euo pipefail
    { printf '%s\0' "$0"; for argument in "$@"; do printf '%s\0' "$argument"; done; } >> "$PEPPY_TEST_GRADLE_CAPTURE"
    printf 'END\0' >> "$PEPPY_TEST_GRADLE_CAPTURE"
    mkdir -p app/build/outputs/apk/sideload app/build/outputs/bundle/release app/build/outputs/native-debug-symbols/release
    : > app/build/outputs/apk/sideload/app-sideload-unsigned.apk
    : > app/build/outputs/bundle/release/app-release.aab
    : > app/build/outputs/native-debug-symbols/release/native-debug-symbols.zip
  SH
  [verifier, gradlew].each { |path| File.chmod(0o755, path) }

  step_env = ENV.to_h.merge(
    'ANDROID_HOME' => File.join(fixture, 'sdk'),
    'VERSION' => '1.2.3',
    'ANDROID_VERSION_CODE' => '45',
    'PEPPY_GOOGLE_NATIVE_SERVER_CLIENT_ID' => 'test-server-client-id',
    'PEPPY_ANDROID_NATIVE_PROFILE' => 'release',
    'PEPPY_TEST_GRADLE_CAPTURE' => capture
  )
  stdout, stderr, status = Open3.capture3(
    step_env, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', trusted_android_build_steps.first.fetch('run'),
    chdir: fixture
  )
  assert.call(status.success?, "trusted Android release step must succeed against the fake checkout: #{stdout}#{stderr}")

  tokens = File.binread(capture).force_encoding(Encoding::UTF_8).split("\0")
  invocations = [[]]
  tokens.each { |token| token == 'END' ? invocations << [] : invocations.last << token }
  invocations.pop
  assert.call(invocations.length == 2, 'trusted Android release build must invoke Gradle exactly twice')

  expected_options = [
    '--console=plain', '--dependency-verification=strict', '--stacktrace',
    '-Dorg.gradle.jvmargs=-Xmx4096m -Dfile.encoding=UTF-8', '--max-workers=2'
  ].sort
  direct_invocation, play_invocation = invocations
  [
    [direct_invocation, 'direct', %w[:app:verifyReleaseManifestSecurity :app:lintSideload :app:assembleSideload :app:verifySideloadGoogleMessagesLink]],
    [play_invocation, 'play', %w[:app:verifyReleaseManifestSecurity :app:lintRelease :app:bundleRelease :app:mergeReleaseNativeDebugMetadata :app:verifyReleaseGoogleMessagesLink]]
  ].each do |arguments, distribution, expected_tasks|
    assert.call(arguments.first == './gradlew', "trusted Android #{distribution} build must run the project gradlew")
    options = arguments.drop(1).reject { |token| token.start_with?(':', '-P') }
    assert.call(options.sort == expected_options, "trusted Android #{distribution} build must use strict verification, one 4 GiB UTF-8 JVM argument, two workers, and stacktraces")
    assert.call(arguments.select { |token| token.start_with?(':') } == expected_tasks, "trusted Android #{distribution} build must run exactly its release tasks")
    assert.call(arguments.count { |token| token.start_with?('-PpeppyDistribution=') } == 1 && arguments.include?("-PpeppyDistribution=#{distribution}"), "trusted Android #{distribution} build must select the #{distribution} distribution")
    assert.call(arguments.include?('-PpeppyVersionName=1.2.3') && arguments.include?('-PpeppyVersionCode=45'), "trusted Android #{distribution} build must receive the release version arguments")
  end
  assert.call(direct_invocation.count('-PpeppyGoogleMessagesLink=true') == 1, 'trusted direct Android build must enable the Google Messages link exactly once without a sign-off variable')
  assert.call(play_invocation.count('-PpeppyGoogleMessagesLink=true') == 1, 'trusted Play Android build must enable the Google Messages link exactly once')
end

dependabot = YAML.load_file(File.join(root, 'dependabot.yml'))
dependabot_updates = dependabot.fetch('updates')
cargo_updates = dependabot_updates.select { |update| update['package-ecosystem'] == 'cargo' }
assert.call(cargo_updates.length == 1, 'Dependabot must configure exactly one Cargo update')
assert.call(cargo_updates.first['directories'] == %w[/ /apps/desktop/src-tauri /infra/release/manifest-verifier], 'Dependabot Cargo update must cover the root, desktop Tauri, and release manifest-verifier directories exactly')
assert.call(!cargo_updates.first.key?('directory'), 'Dependabot Cargo update must use directories rather than a single directory')
{ 'gomod' => '/apps/android/googlemessages', 'docker' => '/infra/docker' }.each do |ecosystem, directory|
  assert.call(dependabot_updates.count { |update| update['package-ecosystem'] == ecosystem && update['directory'] == directory } == 1, "Dependabot must configure #{ecosystem} updates for #{directory}")
end
android_gradle_updates = dependabot_updates.select { |update| update['package-ecosystem'] == 'gradle' && update['directory'] == '/apps/android' }
assert.call(android_gradle_updates.length == 1, 'Dependabot must configure exactly one Android Gradle update')
android_gradle_ignore = android_gradle_updates.first.fetch('ignore', nil)
assert.call(android_gradle_ignore == [{ 'dependency-name' => 'org.robolectric:android-all-instrumented' }], 'Android Gradle Dependabot must ignore only the exact android-all-instrumented SDK fixture dependency, without version or update-type filters')
npm_updates = dependabot_updates.select { |update| update['package-ecosystem'] == 'npm' && update['directory'] == '/' }
assert.call(npm_updates.length == 1, 'Dependabot must configure exactly one root npm update')
assert.call(npm_updates.first.fetch('ignore', nil) == [{ 'dependency-name' => 'typescript', 'versions' => ['>=7.0.0'] }], 'Root npm Dependabot must ignore only typescript >=7.0.0')
typescript_ast_manifest = JSON.parse(File.read(File.join(root, '..', 'packages', 'typescript-ast', 'package.json')))
typescript_ast_pin = (typescript_ast_manifest.fetch('dependencies', {})['typescript'] || typescript_ast_manifest.fetch('devDependencies', {})['typescript']).to_s
assert.call(typescript_ast_pin.match?(/\A\d+\.\d+\.\d+\z/) && typescript_ast_pin.split('.').first.to_i < 7, 'packages/typescript-ast must pin a TypeScript version below 7 for the JavaScript compiler API')
assert.call(File.read(File.join(root, '..', 'pnpm-workspace.yaml')).match?(/^\s*typescript:\s*\^7\./), 'pnpm-workspace.yaml catalog must keep tracking TypeScript 7')
assert.call(dependabot_updates.all? { |update| (update['package-ecosystem'] == 'gradle' && update['directory'] == '/apps/android') || (update['package-ecosystem'] == 'npm' && update['directory'] == '/') || !update.key?('ignore') }, 'Dependabot must not add ignore rules outside the Android Gradle and root npm updates')
assert.call(android_gradle_ignore.none? { |entry| File.fnmatch?(entry.fetch('dependency-name'), 'org.robolectric:robolectric') }, 'Dependabot must keep automatic updates for the Robolectric library')
android_build_text = File.read(File.join(root, '..', 'apps', 'android', 'app', 'build.gradle.kts'))
robolectric_sdk_fixtures = android_build_text.scan(/"org\.robolectric:android-all-instrumented:([^"]+)"/).flatten
assert.call(robolectric_sdk_fixtures.length == 5 && robolectric_sdk_fixtures.uniq.length == 5, 'Robolectric SDK fixtures must remain five distinct android-all-instrumented images')
android_gradle_properties = File.readlines(File.join(root, '..', 'apps', 'android', 'gradle.properties'), chomp: true).map(&:strip).reject { |line| line.empty? || line.start_with?('#') }.to_h { |line| line.split('=', 2) }
repository_backoff_key = 'org.gradle.internal.repository.initial.backoff'
repository_tentatives_key = 'org.gradle.internal.repository.max.tentatives'
assert.call(android_gradle_properties['systemProp.' + repository_backoff_key].to_s.match?(/\A\d+\z/) && android_gradle_properties['systemProp.' + repository_backoff_key] == '30000', 'Android Gradle repository backoff must be the exact systemProp 30000 ms initial backoff')
assert.call(android_gradle_properties['systemProp.' + repository_tentatives_key] == '3', 'Android Gradle repository retries must be the exact systemProp three total attempts')
assert.call(!android_gradle_properties.key?(repository_backoff_key) && !android_gradle_properties.key?(repository_tentatives_key), 'Gradle repository tuning must use the systemProp prefix; unprefixed keys are ignored')

component_state_test = File.join(__dir__, 'test-release-component-state.sh')
_, stderr, status = Open3.capture3('bash', component_state_test)
assert.call(status.success?, "component-state fixtures must pass through the maintained helper: #{stderr}")
_, stderr, status = Open3.capture3('bash', File.join(__dir__, 'test-publish-github-release.sh'))
assert.call(status.success?, "release publishing fixtures must pass: #{stderr}")

puts 'release workflow tests passed'

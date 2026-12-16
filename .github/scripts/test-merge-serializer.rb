#!/usr/bin/env ruby
# frozen_string_literal: true

require 'json'
require 'fileutils'
require 'minitest/autorun'
require 'open3'
require 'tmpdir'
require 'yaml'

class MergeSerializerTest < Minitest::Test
  WORKFLOW = File.expand_path('../workflows/merge-serializer.yml', __dir__)
  REQUIRED_APP_ID = 15_368
  PROTECTED_REFS = '["production", "staging", "main", "beta"]'
  FAKE_GH = <<~'SH'
    #!/bin/sh
    printf '%s\0' "$@" >> "$CALLS"
    printf '\0' >> "$CALLS"
    printf '%s %s\n' "${GH_TOKEN:-}" "$*" >> "$TOKENS"
    endpoint= number=0
    for arg do
      case "$arg" in
        /*) endpoint=${arg%%\?*} ;;
        id=NODE*) number=${arg#id=NODE} ;;
      esac
    done
    if [ "$1" = api ] && [ "$2" = graphql ]; then
      key=graphql
      file="$FIXTURE/mutation"
      fallback="{\"data\":{\"updatePullRequestBranch\":{\"pullRequest\":{\"number\":$number}}}}"
    else
      case "$endpoint" in
        */pulls) key=list; file="$FIXTURE/list"; fallback='[[]]' ;;
        */pulls/*) key=detail; file="$FIXTURE/detail/${endpoint##*/}"; fallback='{}' ;;
        */branches/*) key=branch; file="$FIXTURE/branch"; fallback='{"commit":{"sha":"base"}}' ;;
        */compare/*) key=compare; file="$FIXTURE/compare/${endpoint##*...}"; fallback='{"behind_by":1}' ;;
        */check-runs) key=checks; sha=${endpoint%/check-runs}; file="$FIXTURE/checks/${sha##*/}"; fallback='[{"check_runs":[]}]' ;;
        *) echo "unexpected gh call: $*" >&2; exit 2 ;;
      esac
    fi
    [ ! -f "$FIXTURE/fail-$key" ] || exit 1
    if [ -d "$file" ]; then
      index=0
      [ ! -f "$file/state" ] || read -r index < "$file/state"
      if [ -f "$file/$index" ]; then
        printf '%s\n' "$((index + 1))" > "$file/state"
      else
        index=$((index - 1))
      fi
      file="$file/$index"
    fi
    if [ -f "$file" ]; then IFS= read -r value < "$file" || :; printf '%s\n' "$value"; else printf '%s\n' "$fallback"; fi
  SH

  def workflow
    YAML.load_file(WORKFLOW)
  end

  def script
    workflow.fetch('jobs').fetch('advance-queue').fetch('steps').first.fetch('run')
  end

  def rendered_header
    File.readlines(WORKFLOW, chomp: true).first
  end

  def pr(number, state = 'behind')
    { 'number' => number, 'node_id' => "NODE#{number}", 'auto_merge' => {}, 'draft' => false,
      'created_at' => format('2024-01-%02dT00:00:00Z', number), 'mergeable_state' => state,
      'base' => { 'ref' => 'production' },
      'head' => { 'sha' => "sha#{number}", 'ref' => "feature-#{number}", 'repo' => { 'full_name' => 'org/repo' } } }
  end

  def fixture(*prs)
    { 'pages' => [prs], 'details' => prs.to_h { |item| [item.fetch('number').to_s, [item]] } }
  end

  def check(id: 1, name: 'gate', status: 'completed', conclusion: 'success', app: REQUIRED_APP_ID)
    { 'id' => id, 'name' => name, 'status' => status, 'conclusion' => conclusion, 'app' => { 'id' => app } }
  end

  # data keys: pages, details, compare, checks, branch, mutation, fail (list of boundary keys).
  def run_workflow(data, write_token: true, read_token: true, required: 'gate')
    Dir.mktmpdir('merge-serializer') do |dir|
      File.write("#{dir}/gh", FAKE_GH)
      File.write("#{dir}/sleep", "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$SLEEPS\"\n")
      %w[gh sleep].each { |name| File.chmod(0o755, "#{dir}/#{name}") }
      fixture_dir = "#{dir}/fixture"
      FileUtils.mkdir_p(fixture_dir)
      write_value = ->(path, value) { FileUtils.mkdir_p(File.dirname(path)); File.write(path, JSON.generate(value)) }
      write_sequence = lambda do |path, values|
        FileUtils.mkdir_p(path)
        values.each_with_index { |value, index| write_value.call("#{path}/#{index}", value) }
      end
      write_value.call("#{fixture_dir}/list", data.fetch('pages', [[]]))
      %w[branch mutation].each { |key| write_value.call("#{fixture_dir}/#{key}", data[key]) if data.key?(key) }
      data.fetch('fail', []).each { |key| FileUtils.touch("#{fixture_dir}/fail-#{key}") }
      data.fetch('details', {}).each { |key, values| write_sequence.call("#{fixture_dir}/detail/#{key}", values) }
      data.fetch('compare', {}).each do |key, value|
        path = "#{fixture_dir}/compare/#{key}"
        value.is_a?(Array) ? write_sequence.call(path, value) : write_value.call(path, value)
      end
      data.fetch('checks', {}).each { |key, value| write_value.call("#{fixture_dir}/checks/#{key}", value) }
      env = { 'PATH' => "#{dir}:#{ENV.fetch('PATH')}", 'FIXTURE' => fixture_dir,
              'CALLS' => "#{dir}/calls", 'SLEEPS' => "#{dir}/sleeps", 'TOKENS' => "#{dir}/tokens",
              'REPO' => 'org/repo', 'BASE_BRANCH' => 'production', 'REQUIRED_CHECKS' => required,
              'REQUIRED_CHECK_APP_ID' => REQUIRED_APP_ID.to_s, 'PROTECTED_HEAD_REFS' => PROTECTED_REFS,
              'GH_WRITE_TOKEN' => write_token ? 'fake-write-token' : nil,
              'GH_TOKEN' => read_token ? 'fake-read-token' : nil }
      out, err, status = Open3.capture3(env, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', script)
      calls = File.exist?("#{dir}/calls") ? File.binread("#{dir}/calls").split("\0\0").map { |call| call.split("\0") } : []
      sleeps = File.exist?("#{dir}/sleeps") ? File.readlines("#{dir}/sleeps", chomp: true) : []
      tokens = File.exist?("#{dir}/tokens") ? File.readlines("#{dir}/tokens", chomp: true) : []
      [out, err, status, calls, sleeps, tokens]
    end
  end

  def mutations(calls)
    calls.select { |call| call[0, 2] == %w[api graphql] }
  end

  def assert_success(result)
    assert result[2].success?, "stdout: #{result[0]}\nstderr: #{result[1]}"
  end

  def assert_candidate(result, number)
    assert_success(result)
    calls = mutations(result[3])
    assert_equal 1, calls.length
    assert_includes calls.first.join(' '), 'updateMethod: REBASE'
    assert_includes calls.first, "id=NODE#{number}"
    assert_includes calls.first, "expectedHeadOid=sha#{number}"
  end

  def green_fixture(state = 'clean', checks = [check])
    data = fixture(pr(1), pr(2, state))
    data['compare'] = { 'sha2' => { 'behind_by' => 0 } }
    data['checks'] = { 'sha2' => [{ 'check_runs' => checks }] }
    data
  end

  def test_first_line_is_generated_header
    assert_match(/\A# Generated by homelab-ops ci-templates\/merge-serializer \(template sha256 [0-9a-f]{64}\)\. Do not edit\.\z/, rendered_header)
    assert_equal 1, File.readlines(WORKFLOW).count { |line| line.start_with?('# Generated by') }
  end

  def test_workflow_contract
    text = File.read(WORKFLOW)
    doc = workflow
    events = doc.fetch(true)
    assert_equal %w[pull_request_target push workflow_dispatch workflow_run], events.keys.sort
    assert_equal({ 'branches' => ['production'] }, events.fetch('push'))
    assert_equal({ 'workflows' => ['CI'], 'types' => ['completed'] }, events.fetch('workflow_run'))
    target = events.fetch('pull_request_target')
    assert_equal ['production'], target.fetch('branches')
    assert_equal %w[auto_merge_disabled auto_merge_enabled closed converted_to_draft edited ready_for_review reopened], target.fetch('types').sort
    assert_equal({}, doc.fetch('permissions'))
    assert_equal({ 'group' => 'merge-serializer-production', 'cancel-in-progress' => false }, doc.fetch('concurrency'))
    env = doc.fetch('env')
    assert_equal 'production', env.fetch('BASE_BRANCH')
    assert_equal "gate\n", env.fetch('REQUIRED_CHECKS')
    assert_equal '15368', env.fetch('REQUIRED_CHECK_APP_ID')
    assert_equal ['production', 'staging', 'main', 'beta'], JSON.parse(env.fetch('PROTECTED_HEAD_REFS'))
    job = doc.fetch('jobs').fetch('advance-queue')
    assert_equal 'ubuntu-latest', job.fetch('runs-on')
    assert_equal 5, job.fetch('timeout-minutes')
    assert_equal({ 'checks' => 'read', 'contents' => 'read', 'pull-requests' => 'read' }, job.fetch('permissions'))
    step_env = job.fetch('steps').first.fetch('env')
    assert_equal '${{ github.token }}', step_env.fetch('GH_TOKEN')
    assert_equal '${{ secrets.PEPPY_AUTOMATION_TOKEN }}', step_env.fetch('GH_WRITE_TOKEN')
    refute_includes text, 'github.ref'
    assert_includes text, 'zizmor: ignore[dangerous-triggers]'
    %w[checkout download-artifact actions/cache upload-artifact].each { |item| refute_includes text.downcase, item }
    ['npm install', 'pip install'].each { |item| refute_includes text.downcase, item }
  end

  def test_missing_tokens_and_empty_queue
    result = run_workflow({}, write_token: false)
    refute result[2].success?
    assert_includes result[1], 'PEPPY_AUTOMATION_TOKEN is required'
    assert_empty result[3]
    result = run_workflow({}, read_token: false)
    refute result[2].success?
    assert_includes result[1], 'GH_TOKEN (workflow token) is required'
    assert_empty result[3]
    result = run_workflow({})
    assert_success(result)
    assert_empty mutations(result[3])
    assert_equal ['api', '--paginate', '--slurp', '/repos/org/repo/pulls?base=production&state=open&sort=created&direction=asc&per_page=100'], result[3].first
  end

  def test_reads_use_workflow_token_and_only_graphql_uses_write_token
    result = run_workflow(fixture(pr(1)))
    assert_candidate(result, 1)
    graphql, reads = result[5].partition { |line| line.include?(' api graphql ') }
    refute_empty graphql
    refute_empty reads
    assert(graphql.all? { |line| line.start_with?('fake-write-token ') })
    assert(reads.all? { |line| line.start_with?('fake-read-token ') })
  end

  def test_filters_pagination_and_oldest_tiebreak
    ignored = (1..9).map { |n| pr(n) }
    ignored[0]['auto_merge'] = nil
    ignored[1]['draft'] = true
    ignored[2]['head']['repo']['full_name'] = 'fork/repo'
    ignored[3]['head']['repo'] = nil
    %w[production staging main beta].each_with_index { |ref, i| ignored[i + 4]['head']['ref'] = ref }
    ignored[8]['base']['ref'] = 'other'
    first, second = pr(10), pr(11)
    second['created_at'] = first['created_at']
    data = fixture(first, second)
    data['pages'] = [ignored + [second], [first]]
    result = run_workflow(data)
    assert_candidate(result, 10)
    assert_empty result[4]
    assert_equal 1, result[3].count { |call| call.any? { |arg| arg.include?('/pulls?') } }
  end

  def test_required_check_hold_and_skip_decisions
    cases = [
      ['missing', [], 'clean', true, 'checks in flight'],
      ['in progress', [check(status: 'in_progress', conclusion: nil)], 'clean', true, 'checks in flight'],
      ['green', [check], 'clean', true, 'ready for auto-merge'],
      ['failed', [check(conclusion: 'failure')], 'clean', false, 'required check failed'],
      ['blocked', [check], 'blocked', false, 'blocked (state=blocked)'],
      ['unrelated running', [check(conclusion: 'failure'), check(id: 2, name: 'other', status: 'in_progress', conclusion: nil)], 'clean', false, 'required check failed']
    ]
    cases.each do |label, checks, state, hold, message|
      result = run_workflow(green_fixture(state, checks))
      assert_success(result)
      assert_includes result[0], message, label
      if hold
        assert_empty mutations(result[3]), label
      else
        assert_candidate(result, 1)
      end
    end
  end

  def test_same_name_check_from_other_app_is_ignored
    # A competing 'gate' from another app must not affect the decision, in either direction.
    rogue_failure = check(id: 9, app: 999, conclusion: 'failure')
    rogue_running = check(id: 10, app: 999, status: 'in_progress', conclusion: nil)
    result = run_workflow(green_fixture('clean', [check, rogue_failure, rogue_running]))
    assert_success(result)
    assert_includes result[0], 'ready for auto-merge'
    assert_empty mutations(result[3])

    result = run_workflow(green_fixture('clean', [rogue_failure]))
    assert_success(result)
    assert_includes result[0], 'checks in flight'
    assert_empty mutations(result[3])
  end

  def test_latest_required_check_wins_across_pages
    [true, false].each do |latest_success|
      data = fixture(pr(1), pr(2, 'clean'))
      data['compare'] = { 'sha2' => { 'behind_by' => 0 } }
      data['checks'] = { 'sha2' => [
        { 'check_runs' => [check(id: 1, conclusion: latest_success ? 'failure' : 'success')] },
        { 'check_runs' => [check(id: 9, conclusion: latest_success ? 'success' : 'failure')] }
      ] }
      result = run_workflow(data)
      assert_success(result)
      latest_success ? assert_empty(mutations(result[3])) : assert_candidate(result, 1)
    end
  end

  def test_newline_separated_required_checks_and_successful_conclusions
    data = nil
    %w[success neutral skipped].each do |conclusion|
      data = fixture(pr(1), pr(2, 'clean'))
      data['compare'] = { 'sha2' => { 'behind_by' => 0 } }
      data['checks'] = { 'sha2' => [{ 'check_runs' => [check(conclusion: conclusion), check(id: 2, name: 'second')] }] }
      result = run_workflow(data, required: "gate\nsecond")
      assert_success(result)
      assert_empty mutations(result[3])
      assert_includes result[0], 'ready for auto-merge'
    end
    data['checks']['sha2'][0]['check_runs'].pop
    result = run_workflow(data, required: "gate\nsecond")
    assert_success(result)
    assert_includes result[0], 'checks in flight'
    assert_empty mutations(result[3])
  end

  def test_dirty_behind_skips_to_next
    result = run_workflow(fixture(pr(1, 'dirty'), pr(2)))
    assert_includes result[0], 'merge conflicts — skipping'
    assert_candidate(result, 2)
  end

  def test_api_failures_and_malformed_data_fail_closed
    %w[list branch compare detail checks].each do |boundary|
      data = fixture(pr(1))
      data['compare'] = { 'sha1' => { 'behind_by' => 0 } } if boundary == 'checks'
      data['fail'] = [boundary]
      result = run_workflow(data)
      refute result[2].success?, boundary
      assert_empty mutations(result[3]), boundary
    end
    [
      ['list', { 'pages' => [[pr(1)], {}] }],
      ['branch', { 'branch' => {} }],
      ['compare', { 'compare' => { 'sha1' => {} } }],
      ['detail', { 'details' => { '1' => [{}] } }],
      ['checks page', { 'compare' => { 'sha1' => { 'behind_by' => 0 } }, 'checks' => { 'sha1' => [{ 'check_runs' => [] }, {}] } }],
      ['check run', { 'compare' => { 'sha1' => { 'behind_by' => 0 } }, 'checks' => { 'sha1' => [{ 'check_runs' => [{}] }] } }]
    ].each do |label, overrides|
      result = run_workflow(fixture(pr(1)).merge(overrides))
      refute result[2].success?, label
      assert_empty mutations(result[3]), label
    end
  end

  def test_invalid_pr_number_and_empty_required_checks_fail_closed
    invalid = pr(1)
    invalid['number'] = 1.5
    result = run_workflow(fixture(invalid))
    refute result[2].success?, 'fractional PR numbers must be rejected'
    assert_empty mutations(result[3])

    data = fixture(pr(1, 'clean'))
    data['compare'] = { 'sha1' => { 'behind_by' => 0 } }
    result = run_workflow(data, required: '')
    refute result[2].success?, 'empty required checks must fail closed'
    assert_empty mutations(result[3])
  end

  def test_persistent_unknown_holds_the_queue
    # Unknown after bounded retries holds even when a later PR is otherwise a valid candidate.
    result = run_workflow(fixture(pr(1, 'unknown'), pr(2)))
    assert_success(result)
    assert_includes result[0], 'merge state unknown — holding queue'
    assert_empty mutations(result[3])
    assert_equal %w[2 2], result[4]
    assert_equal 3, result[3].count { |call| call.include?('/repos/org/repo/pulls/1') }
  end

  def test_candidate_revalidation
    %w[head eligibility ancestry].each do |change|
      original = pr(1)
      changed = pr(1)
      changed['head']['sha'] = 'newsha' if change == 'head'
      changed['auto_merge'] = nil if change == 'eligibility'
      data = fixture(original, pr(2))
      data['details']['1'] = [original, changed]
      data['compare'] = { 'sha1' => [{ 'behind_by' => 1 }, { 'behind_by' => 0 }] } if change == 'ancestry'
      result = run_workflow(data)
      assert_success(result)
      assert_empty mutations(result[3]), change
    end
  end

  def test_dirty_or_unknown_at_revalidation_is_never_updated
    %w[dirty unknown].each do |state|
      original = pr(1)
      changed = pr(1, state)
      data = fixture(original, pr(2))
      data['details']['1'] = [original, changed, changed, changed]
      result = run_workflow(data)
      assert_success(result)
      assert_includes result[0], "merge state #{state} before update — no-op", state
      assert_empty mutations(result[3]), state
    end
  end

  def test_graphql_errors_or_http_failure_never_try_another_candidate
    [{ 'mutation' => { 'errors' => [{ 'message' => 'failure' }] } }, { 'fail' => ['graphql'] }].each do |override|
      result = run_workflow(fixture(pr(1), pr(2)).merge(override))
      refute result[2].success?
      assert_equal 1, mutations(result[3]).length
    end
  end

  def test_unknown_retries_are_bounded_and_success_does_not_sleep
    unknown = pr(1, 'unknown')
    data = fixture(unknown)
    data['compare'] = { 'sha1' => { 'behind_by' => 0 } }
    result = run_workflow(data)
    assert_success(result)
    assert_equal %w[2 2], result[4]
    assert_empty mutations(result[3])
    assert_equal 3, result[3].count { |call| call.include?('/repos/org/repo/pulls/1') }
    assert_includes result[1], 'retrying'
    refute_includes result[0], 'retrying'
    result = run_workflow(fixture(pr(1)))
    assert_candidate(result, 1)
    assert_empty result[4]
  end
end

#!/usr/bin/env ruby
# frozen_string_literal: true

# Every workflow job that compiles a crate depending on peppy-plugin-runtime (the workspace,
# apps/desktop/src-tauri, or a Tauri bundle build) must install the wasm32-wasip1 target and fetch
# the plugin guest sources before its first such step. build.rs builds the guest with --offline,
# so a job without the fetch fails.

require 'optparse'
require 'yaml'

REPO_ROOT = File.expand_path('../..', __dir__)
TARGET = 'wasm32-wasip1'
FETCH = 'cargo fetch --locked --manifest-path crates/plugin-runtime/guest/Cargo.toml'
COMPILE_SUBCOMMANDS = %w[build check test clippy run nextest archive doc bench].freeze
TAURI_PATTERN = /build-desktop-bundles\.sh|\btauri\s+(?:build|bundle)\b/
# Manifests whose crates depend on peppy-plugin-runtime, relative to the repository root.
DEPENDENT_MANIFESTS = ['crates/plugin-runtime/Cargo.toml', 'apps/desktop/src-tauri/Cargo.toml'].freeze
# Workspace-wide cargo commands build every root member, including peppy-plugin-runtime.
WORKSPACE_MANIFESTS = ['Cargo.toml'].freeze

def parse_options(argv)
  options = { workflows: File.join(REPO_ROOT, '.github/workflows'), root: REPO_ROOT }
  OptionParser.new do |parser|
    parser.on('--workflows DIR') { |value| options[:workflows] = value }
    parser.on('--root DIR') { |value| options[:root] = value }
  end.parse!(argv)
  options
end

# Package names of the dependent manifests, read from their [package] tables.
def dependent_package_names(root)
  DEPENDENT_MANIFESTS.map do |manifest|
    text = File.read(File.join(root, manifest))
    text[/^\[package\]\s*\n(?:[^\[]*?\n)?name\s*=\s*"([^"]+)"/m, 1]
  end.compact
end

# True when one cargo invocation (the text after `cargo <subcommand>`) builds a dependent crate.
def dependent_invocation?(arguments, root_package_names)
  manifest = arguments[/--manifest-path[= ]([^\s]+)/, 1]
  if manifest
    relative = manifest.delete_prefix('./')
    return DEPENDENT_MANIFESTS.include?(relative) || WORKSPACE_MANIFESTS.include?(relative)
  end
  packages = arguments.scan(/(?:-p|--package)[= ]([^\s]+)/).flatten
  return packages.any? { |name| root_package_names.include?(name) } unless packages.empty?
  # No package selector and no manifest: the root workspace, which includes peppy-plugin-runtime.
  true
end

# Each cargo command in a run script that compiles, with the arguments that follow it on its line.
def compile_invocations(run)
  run.scan(/\bcargo\s+(?:\+\S+\s+)?(#{COMPILE_SUBCOMMANDS.join('|')})\b([^\n;&|]*)/).map { |_sub, args| args }
end

def compiles_dependent_crate?(run, root_package_names)
  return true if run.match?(TAURI_PATTERN)

  compile_invocations(run).any? { |arguments| dependent_invocation?(arguments, root_package_names) }
end

def target_step?(step)
  return false unless step.is_a?(Hash)

  run = step['run'].to_s
  return true if run.include?("rustup target add #{TARGET}") || run.include?("rustup target add #{TARGET} ")

  with = step['with'].is_a?(Hash) ? step['with'] : {}
  step['uses'].to_s.start_with?('dtolnay/rust-toolchain@') && with['targets'].to_s.split(/[\s,]+/).include?(TARGET)
end

def fetch_step?(step)
  step.is_a?(Hash) && step['run'].to_s.lines.any? { |line| line.strip == FETCH }
end

def job_violations(name, job, root_package_names)
  steps = Array(job['steps'])
  first_compile = steps.index { |step| step.is_a?(Hash) && compiles_dependent_crate?(step['run'].to_s, root_package_names) }
  return [] unless first_compile

  missing = []
  target_index = steps.index { |step| target_step?(step) }
  fetch_index = steps.index { |step| fetch_step?(step) }
  missing << "#{name}: no step installs #{TARGET} before its first plugin-dependent build" unless target_index && target_index < first_compile
  missing << "#{name}: no step runs `#{FETCH}` before its first plugin-dependent build" unless fetch_index && fetch_index < first_compile
  missing
end

def check(workflows_dir, root)
  root_package_names = dependent_package_names(root)
  raise 'no plugin-dependent packages found in the manifests' if root_package_names.empty?

  checked = 0
  violations = []
  Dir.glob(File.join(workflows_dir, '*.yml')).sort.each do |path|
    workflow = YAML.safe_load(File.read(path), aliases: true) || {}
    (workflow['jobs'] || {}).each do |name, job|
      next unless job.is_a?(Hash)

      label = "#{File.basename(path)}:#{name}"
      steps = Array(job['steps'])
      next unless steps.any? { |step| step.is_a?(Hash) && compiles_dependent_crate?(step['run'].to_s, root_package_names) }

      checked += 1
      violations.concat(job_violations(label, job, root_package_names))
    end
  end
  [checked, violations]
end

if $PROGRAM_NAME == __FILE__
  options = parse_options(ARGV)
  checked, violations = check(options[:workflows], options[:root])
  unless violations.empty?
    warn violations.map { |line| "check-plugin-guest-prereqs: #{line}" }.join("\n")
    exit 1
  end
  puts "plugin guest prerequisite checks passed for #{checked} plugin-dependent jobs"
end

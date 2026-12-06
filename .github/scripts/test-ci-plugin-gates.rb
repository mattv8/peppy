#!/usr/bin/env ruby
# frozen_string_literal: true

require 'yaml'

root = File.expand_path('../..', __dir__)
workflow = YAML.safe_load(File.read(File.join(root, '.github/workflows/ci.yml')), aliases: true)
filters = YAML.safe_load(File.read(File.join(root, '.github/ci-paths-filter.yml')))
jobs = workflow.fetch('jobs')
commands = ->(job) { jobs.fetch(job).fetch('steps').map { |step| step['run'] }.compact }
sdk_config = File.read(File.join(root, 'packages/plugin-sdk/vitest.config.ts'))
abort 'SDK test discovery must fail when no tests match' if sdk_config.match?(/\bpassWithNoTests\s*:\s*true\b/)
generator = 'cargo run --locked -p peppy-plugin-api --bin generate-plugin-contracts -- --check'
abort 'plugin generator missing from rust gate' unless commands.call('rust').include?(generator)
%w[build typecheck test].each do |command|
  abort "SDK #{command} missing from frontend gate" unless commands.call('frontend').include?("pnpm --filter @peppy/plugin-sdk #{command}")
end
%w[rust_desktop desktop].each do |category|
  abort "SDK path missing from #{category}" unless filters.fetch(category).include?('packages/plugin-sdk/**')
end
local = File.read(File.join(root, 'infra/dev/ci-test.sh'))
main = local.split("main() {", 2).last
compile = main.index('cargo clippy --workspace')
['rustup target add wasm32-wasip1', 'cargo fetch --locked --manifest-path crates/plugin-runtime/guest/Cargo.toml'].each do |command|
  abort "#{command} must precede local compilation" unless main.index(command) && main.index(command) < compile
end
abort 'local guest audit missing' unless main.include?('cargo deny --manifest-path crates/plugin-runtime/guest/Cargo.toml --config deny.toml check licenses bans sources advisories')
abort 'local plugin generator missing' unless main.include?(generator)
%w[build typecheck test].each do |command|
  abort "local SDK #{command} missing" unless main.include?("pnpm --filter @peppy/plugin-sdk #{command}")
end
puts 'CI plugin gate checks passed'

# Infrastructure and release boundaries

Agent reference for public Peppy build, release, and native-artifact constraints.
Paths prefixed with `peppy-platform/` belong to a separate private repository
that is not in this checkout. Its inventory, hosts, credentials, runbooks, and
deployment state are private; do not infer them from this checkout. Changes
listed under [Platform companion pull requests](#platform-companion-pull-requests)
still require a companion pull request there.

## Ownership and signing authority

- This repository owns shared server and contracts, native clients, and public
  images. Public images stay self-hostable without hosted credentials.
- The private platform repository owns identity, billing, policy, hosted web,
  deployment, and hosted images. Hosted artifacts are not public library images.
- Signing authority is per repository. Public `COSIGN_PRIVATE_KEY` and
  `COSIGN_PUBLIC_KEY` cover public images; the private hosted publisher has its
  own key and verifier. Same-named secrets or variables across repositories do
  not imply the same signing authority. Do not move keys between them.
- Hosted publication binds two commits: the private release SHA and the exact
  public revision pinned in the private source-pin file. A matching branch name
  or a locally edited sibling checkout is not enough. The private pipeline
  consumes the signed public relay at that pinned revision; it does not rebuild
  or re-sign the relay with the hosted key.

## Platform companion pull requests

`peppy-platform` builds `peppy-server`, `peppy-hosted-api`, and `peppy-crypto`
as path dependencies, runs this repository's server migrations, and applies its
own runtime and maintenance grants, validators, and test fixtures. Public CI
never builds it. Public row-security tests use this repository's grant
functions, not the platform's. A green public pull request is not evidence that
hosted still builds or starts.

- You must open a companion `peppy-platform` pull request when a public change
  touches any of these:
  - [`services/server/migrations/`](../services/server/migrations/): tables,
    functions, triggers, or grants;
  - [`services/server/src/rls.rs`](../services/server/src/rls.rs): table
    lists, resolvers, or grant and validate functions;
  - startup checks or row-security behavior in `ServerBuilder::build`
    ([server assembly](../services/server/src/lib.rs));
  - added, removed, or changed public items of `peppy_server`,
    `peppy_hosted_api`, or `peppy_crypto`, including new
    `peppy_server::config::Config` fields;
  - `[patch.crates-io]` entries or vendored crates the server needs, because
    this workspace's patches do not apply to the platform build;
  - new or changed collected, stored, retained, or shared data that the hosted
    privacy policy (`peppy-platform/web/privacy.html`) must describe.

  Changes limited to tests, docs, or private items need no companion.
- The `platform-companion` public workflow runs on `pull_request_target` for
  pull requests into `production`. It sends only the pull request number to the
  private `companion-sync` workflow, which reconciles every open public pull
  request. It maintains one companion per relevant public pull request on
  `automation/public-pr-<N>`: a draft whose
  `peppy-platform/docker/source-pins.json` pins the public head commit. The
  companion is repinned on every public push and to the merge commit after the
  public pull request merges, then marked ready for review. Its grants,
  validators, fixtures, and policy text must pass private CI on both PostgreSQL
  versions, including
  `docker/scripts/source_compatibility.py --require-session-renewal`.
- Relevance defaults to relevant. Exclusion globs live in private
  `peppy-platform/docker/companion-paths.json`. The trigger list above still
  defines when a companion is required: a waived or excluded pull request that
  actually hits a trigger needs the `platform-companion` label. That label
  forces relevance; `no-platform-companion` waives it. Labels never approve a
  companion.
- The advisory public commit status `hosted-compatibility` reports the
  companion's private CI result. It is not a required public check. The private
  required check `companion-guard` blocks stale, unpublished, or regressing
  production pins and companion merges before the public merge commit is pinned.
- Fixes to a companion are pushed to its bot branch. The bot never force-pushes
  a branch that has human commits.
- For a fork pull request, the bot posts an `error` status. A maintainer creates
  the companion manually, through the pin-bump flow or a manual branch.
- Recovery: if public `platform-companion` ends with `startup_failure` before
  creating any jobs, check for a later successful `notify` job and matching
  private `companion-sync` run. If the handoff is still missing, manually
  dispatch private `companion-sync` with no input. Verify the resulting
  companion pin and private CI; a successful dispatch only proves handoff.
  Missed events also heal on the next event. There is no scheduler.
- Tokens: configure the same `PEPPY_AUTOMATION_TOKEN` repository secret value in
  both repositories. Public production notifiers inject it only as `GH_TOKEN`
  and can dispatch private workflows, including `build-publish`; the private
  companion notifier uses its own same-named secret for public status writes.
  GitHub does not share repository secrets, so migration requires configuring
  the secret in each repository; do not infer equality from the shared name.
- Merging stays manual. For local runs, check the platform out so that
  `../peppy` points at this checkout (symlink it if the directory name differs).
  For the platform's hosted-web guide checks, set `PEPPY_PUBLIC_SOURCE` to
  the public checkout being checked; it is separate from the Rust dependency path.
  Once the public pull request has merged and the companion is repinned to its
  merge commit and green, merge the companion, then follow platform
  `build-publish` through rehearsal and deployment.
- Without an explicit revision, platform `build-publish` resolves the newest
  published public release, so an incompatible release breaks the next hosted
  build until the repinned companion merges. Do not merge the public pull
  request without a companion that passes private CI.
- A companion merge also starts `build-publish` on push, and that run resolves
  the newest published public release, not the pin. If public production CI
  has not yet published the merge commit, the run fails to compile and deploys
  nothing; the public notifier's later run builds the pinned revision.
- If you cannot reach the private repository, state that in the public pull
  request and stop before merging. "Private" or "out of scope" never waives the
  companion.
- Reviewers of these changes record whether the companion exists, its private
  CI result, and the public commit it pins.

## Hosted deployment verification

- Before promotion, require public validation for the exact public candidate,
  private CI against that revision, and independent review of changes to trust,
  migrations, or recovery. Follow private `build-publish` through preflight,
  build, same-run rehearsal proof, and `deploy-production`. Inspect the run's
  `release-manifest.json` for `release_sha`, `source_revision`, and the
  signed image digests. A compatible public release can trigger a new build
  without changing the private SHA or its committed source-pin file; use the
  deployed run's manifest to identify the public code.
- After promotion, check both the Hosted site and app origins: `/__release`
  must return the expected private revision and `/readyz` must succeed.
  Confirm the private controller's per-replica rollout and smoke results;
  public endpoints behind a load balancer cannot establish replica coverage.
  Keep the workflow and manifest evidence with the release. If the job and
  live checks disagree, leave verification open and use the private recovery
  runbook.
- Hosted readiness does not prove a connector or browser plugin is enabled.
  Before advertising Hosted WhatsApp, verify physical separation, independent
  execution, provider-egress and storage fencing, and enough measured capacity
  to lose one node. Landlock remains mandatory for the bridge. In a separately
  approved drill, recover the same provider session without rescanning a QR
  code and compare durably accepted message IDs with projected IDs for loss or
  duplicates. Keep the connector reconnecting when ownership is uncertain.
  Publish the whole-vault custody disclosure, privacy policy, and terms before
  enabling enrollment.
- Verify signed packages in their shipped desktop and browser entry points.
  A successful worker or archive test does not establish browser app support.
  Keep public release-asset delivery separate from the scoped plugin HTTPS
  relay. Prove downloaded-plugin exclusion on the signed Mac App Store
  bundle before claiming it.
- Retiring a legacy connector image is separate from deployment. Correct the
  live setup guide first; verify the exact digest, its remaining references,
  retention requirements, and recoverable archive before requesting approval
  to delete it. Preserve source offers, licenses, and unrelated tags and images.

## Diagnostics ingest

Diagnostic logs stay on the device unless the user presses **Send report** or
turns on Hosted **Auto-share**. Remote sharing exists only in builds or servers
configured with an ingest origin; without one, the UI hides both controls.

- `PEPPY_DIAGNOSTICS_INGEST_URL` is the HTTPS origin of the operator's
  collector. Desktop reads it at compile time
  ([`build.rs`](../apps/desktop/src-tauri/build.rs),
  [`upload.rs`](../apps/desktop/src-tauri/src/diagnostics/upload.rs); debug
  builds also accept it at runtime). Android reads the Gradle property
  `peppyDiagnosticsIngestUrl` or the environment variable
  ([`build.gradle.kts`](../apps/android/app/build.gradle.kts)). iOS reads it
  from the Info.plist value set by
  [`build-ios-artifacts.sh`](../infra/build/build-ios-artifacts.sh). The web
  client gets it from the server's runtime
  [`config.rs`](../services/server/src/config.rs), which also adds the origin
  to the web CSP. Never commit a real origin; official builds inject it.
- Each client accepts only a DNS hostname or IPv4 host, with no query,
  userinfo, IPv6 literal, or underscore; an optional path prefix is kept. It
  rejects a grant whose `ingest_url` has a different origin from its
  configured one, so Hosted's `PEPPY_HOSTED_DIAGNOSTICS_INGEST_URL`, which is
  origin-only, must use the same origin as the build value.
- **Send report** posts gzipped OTLP/HTTP JSON to `/report/v1/logs` without
  credentials. **Auto-share** posts to `/v1/logs` with a 7-day grant from
  `POST /hosted/v1/diagnostics/grant`. The public server owns that route: it
  authenticates the enrolled device bearer, caps the body at 1 KiB, and
  delegates to `AccessPolicy::device_diagnostics_grant`. Community servers
  answer 501; Hosted signs ES256 grants and publishes discovery and JWKS under
  `/hosted/v1/diagnostics/oidc`. Hosted settings and key rotation are in
  `peppy-platform/docker/diagnostics.md`. Clients wipe the grant and spool on
  401 or 403.
- The self-hosted collector is the single-LXC SigNoz stack in
  [`infra/observability/signoz`](../infra/observability/signoz/README.md).
  HAProxy enforces Host, body caps, CORS, and per-grant and anonymous byte
  budgets. `otelcol-edge` verifies grants against the Hosted issuer with
  audience `peppy-diagnostics` and drops every attribute outside the
  allowlist. Run `validate-config.sh` after any change; keep `.env` and the
  rendered `haproxy.cfg` outside the checkout.
- `otelcol-edge` starts without the Hosted issuer and resolves it on first use,
  so the anonymous report path works before Hosted serves discovery. Until
  then every authenticated upload gets 401.
- Published ports must accept only the edge's source address. Docker bypasses
  the host `INPUT` chain for published ports, so filter in `DOCKER-USER`,
  matching the original destination port with conntrack.
- The SigNoz UI may share the ingest hostname behind an authenticating edge
  proxy. Exempt only the four POST paths from sign-in, and route everything
  under `/v1/` and `/report/` to HAProxy, so a path that skips sign-in can
  never reach the UI.
- The central SigNoz copy keeps logs for 30 days through a shared TTL on
  `signoz_logs.logs_v2` and `signoz_logs.logs_v2_resource` (the resource table adds
  1800 s). [`ensure-log-retention.sh`](../infra/observability/signoz/ensure-log-retention.sh)
  sets it after the migrators finish and is safe to repeat. SigNoz's default is 15 days, and a
  rebuilt ClickHouse volume reverts to it, so reapply after any rebuild. The expiry is logical:
  rows become eligible at 30 days, and merges remove them without a physical deadline. It does
  not reach host journals, container logs, backups, or UI exports. The Hosted privacy policy must
  state the configured retention; change both together.
- Pin the SigNoz collector and both schema migrators to the versions the SigNoz
  release ships with, and run the async migrator. An older migrator leaves the
  metrics schema behind what the UI queries, and a database that skipped async
  migrations fails a later sync migration with `UNKNOWN_TABLE`.
- The Bitnami-based ZooKeeper image needs `ALLOW_ANONYMOUS_LOGIN` and a heap
  (`ZOO_HEAP_SIZE`) below its `mem_limit`; its 1 GiB default gets it killed
  during schema migration, which then fails with ZooKeeper connection loss.
- A host search domain with a wildcard DNS record resolves unqualified names
  such as `clickhouse` to that record. Containers inherit it, so a stopped
  compose service can send traffic to the wildcard target. The validator
  passes `--dns-search .`; prefer a collector host without such a search
  domain.
- The optional [private ingest](../infra/observability/signoz/README.md#private-mtls-ingest)
  accepts logs and metrics separately from public diagnostics. HAProxy authenticates
  client certificate CNs against the operator's `identities.map`, maps each to a
  tenant profile, and strips and sets `X-Ingest-*` headers. The internal
  `PRIVATE_INGEST_HOP_TOKEN` is shared only by HAProxy and the edge, never by
  shippers. Restrict the published port in `DOCKER-USER`; never expose it on the
  public front door.
- Peppy server logs are one tenant profile, with certificate CNs `replica-a` and
  `replica-b`. The edge stamps the replica and keeps the unchanged stored fields
  and exact event contract in the [README](../infra/observability/signoz/README.md#peppy-profile).
- The shipper selects Hosted services started with `--log-driver journald`
  and an exact `peppy:<service>:<revision>:<slot>` tag. API and relay use the
  Hosted release SHA; the singleton MCP worker uses the public source revision.
  The log shipper reads only the native journal, not Docker or json-file logs.
- The host agent ships `system.*` and `container.*` metrics; it reaches Docker
  only through the GET-only socket proxy, which also denies HEAD, `..`, `%`,
  and upgrade requests. Any member of the `otelcol-docker` group can read every
  container's inspect output, including environment and mounts, so treat each
  member as a production-secret reader. The group must contain only the metrics
  service account; before starting the unit, check both supplementary (`getent group`) and primary-GID
  membership against the socket's actual GID, and record the operator's acceptance of that secret-read access.
- Private host metrics take the `:4327` path: `clickhousemetricswrite/private_metrics`
  in `otelcol-signoz.yaml` is the only exporter with `resource_to_telemetry_conversion`,
  which turns `host.name` and `os.type` into the labels the Hosts view needs
  (`host_name`, `os_type`). Keep that exporter in the private pipeline, or the
  Hosts view is empty. The default exporter has no conversion. Public authenticated
  metrics cannot use `system.*` or `container.*` names or host identity datapoint
  keys; the edge drops them.
- Central server logs expire after 30 days: the
  [`ensure-log-retention.sh`](../infra/observability/signoz/ensure-log-retention.sh)
  hook sets the log TTL. The `signoz_metrics` TTL was observed at 2592000 s on the
  operator LXC, the SigNoz default, but the hook does not enforce it; changing it
  is a separate manual step. Expiry is logical.
  The journald drop-in caps host journals at 2 GiB and 14 days; backups and UI
  exports have separate retention. Adding fields or tenants carrying Hosted data,
  or changing retention, needs the Hosted privacy policy update through a
  [platform companion pull request](#platform-companion-pull-requests). The
  companion for this change is `peppy-platform` branch `feat/journald-release-logging`.
- Diagnostics changes that alter collected or shared data need the Hosted
  privacy policy update through a
  [platform companion pull request](#platform-companion-pull-requests).

## Public image lanes and release

- [`publish-community-image.yml`](../.github/workflows/publish-community-image.yml)
  accepts `edge` for a `production` branch push or a semver tag from protected
  stable dispatch. Publication also writes immutable `sha-<commit>` tags.
- A production push publishes `:edge` and its immutable SHA tag, not a stable
  version. Stable publication through the separate Release workflow requires a
  successful CI push run's `gate` job for the same commit. See
  [release channels](../README.md#release-channels).
- [`publish-image.sh`](../infra/release/publish-image.sh) keeps the library
  namespace and checks `sha-<commit>` before building. If an existing immutable
  tag inspects successfully, it verifies that digest's signature with the public
  key and promotes it; it never rebuilds or overwrites that tag. It builds only
  when inspection reports a missing manifest, then signs the digest produced by
  its own push. Aliases are created from the digest with `imagetools create`.
- The public script lacks the private publisher's metadata-file and error
  classification flow; a live sign/verify cycle is still needed to claim
  registry compatibility.

### Release streams and assets

- A passing `staging` push publishes app prereleases as `vX.Y.Z-staging.N`, calculated from Conventional Commits and commits since the stable tag. WiX retains a monotonic prerelease version-code sequence. Keep the newest 10 prereleases per stream. It does not publish Community images.
- A passing `production` push can create the next stable `v*` release after gate and both edge-image publishers succeed. Promote immutable images as `X.Y.Z`, `X.Y`, `latest`, and `X` from `1.0.0`; do not rebuild them. Conventional Commits select major, minor, or patch, with a patch fallback. Missing stable-signing inputs skip automatic release with a warning; partial inputs fail. Stable release requires a successful push-run `gate` job for the exact production commit.
- The Release workflow runs from `production` with `bump` (`auto`, `patch`, `minor`, `major`), optional `version` (`X.Y.Z`), and `dry_run`. CI and stable-release concurrency retain one pending run, so a burst can cancel an intermediate run.
- Android uses independent `android-v*` tags and versions, beginning at `v0.17.1`. A staging push publishes `android-vX.Y.Z-staging.N`; a stable release publishes `android-vX.Y.Z`. It publishes when Android-relevant paths changed since its previous tag or after 500 commits. Its scope is `infra/release/components/android.paths`. Android releases are never GitHub latest and do not update `latest.json`.
- Pull-request CI runs affected jobs only; desktop macOS and Windows jobs run for desktop or shared-Rust changes. A `production` push reruns validation unless verified reuse applies; see [CI timing](../CONTRIBUTING.md#ci-timing). Other pushes run full validation.
- Desktop `v*` assets include Linux AppImage, deb, and stable-only rpm; macOS DMG and archive; Windows MSI and NSIS; `latest.json`; `SHA256SUMS`; and generated notes. Android assets include a certificate-verified APK and AAB, GPG-signed checksums, and generated notes. The APK supports direct sideloading; the AAB is not installable. iOS remains unpublished CI output.

### Signing and release checks

- Trusted desktop releases include Tauri updater signatures, GPG-signed checksums, and GPG-signed RPM packages. macOS uses strict `developer-id` by default or explicit `adhoc`; Windows uses strict `authenticode` by default or explicit `none`. Strict modes fail closed. Ad-hoc macOS builds are not notarized; Windows `none` has no publisher signature.
- Android release assets require the protected-environment keystore, access inputs, and pinned SHA-256 certificate fingerprint. The iOS archive remains unsigned. Keep signing credentials only in protected CI environment secrets.
- Play upload (`.github/workflows/play-publish.yml`) runs only in the protected `play-store` environment, from a `production` dispatch, and needs the secret `PLAY_SERVICE_ACCOUNT_JSON`. That secret belongs to a release-only service account with Release manager on the Peppy app alone. It is separate from the billing Developer API service account (`PEPPY_HOSTED_PLAY_SERVICE_ACCOUNT_JSON`). See [Google Play distribution](ops/play-store.md#play-release-upload).
- Harbor publication requires a protected `production` environment with `HARBOR_USERNAME`, `HARBOR_PASSWORD`, `COSIGN_PRIVATE_KEY`, and `COSIGN_PASSWORD`. Public images contain no billing capability.
- Use `just version --channel prerelease` to preview a version. After changing `infra/release/` or release workflows, run `just release-test`. It requires git-cliff 2.14.2 on `PATH` (install with `infra/release/install-git-cliff.sh <dir>`), JDK 17 in `JAVA_HOME`, and an Android SDK at `ANDROID_HOME` or `ANDROID_SDK_ROOT` with build-tools `35.0.0` and `platforms/android-35`.
- See [release-update guidance](ops/release-updates.md) for provisioning, key rotation, rescue bootstrap, Linux package mapping, and Android keystore backup, key continuity, and OAuth certificate registration.

## Harbor's unsigned-manifest trap

- Harbor project policy that requires Cosign can reject **manifest reads** with
  HTTP 412 after a push already succeeded. That failure does not prove the tag
  is absent or that the build failed.
- The public publisher reads the new manifest before signing, so that policy
  can block it at digest discovery. It does not use the private publisher's
  build-metadata digest flow. A 412 is not a missing-manifest response; rerunning
  or disabling signature policy does not establish safe immutable-tag repair.

## Community setup, state, and proxies

- With `PEPPY_SETUP_TOKEN` absent or empty, community first claim needs no token
  but is open only for 60 minutes after each server process start, measured by a
  monotonic clock held in `ApiState`. Afterward a fresh claim returns
  `setup_window_closed` until the process restarts. Each replica has an
  independent window, and a restart reopens it. No environment variable changes
  this window. A nonempty value must contain at least 32 UTF-8 bytes; it protects
  first claim and has no time window. Protected retries and already-claimed
  responses do not depend on the window. Hosted row-security mode never offers
  community setup. The window limits how long an unclaimed token-free install
  stays exposed. It does not authenticate the operator and does not stop an
  attacker who claims during an open window. Configure the same token on every
  replica when protection is required, and never generate or log a fallback.
  Unclaimed installs upgraded without the setting become open for a window after
  their next start, so set the token before upgrading when protection is
  required. The setup code, admin password, and vault shared secret remain
  distinct. Setup and recovery detail
  is canonical in [first-run setup](../README.md#first-run-setup-and-device-connections),
  [unwanted first claim](../README.md#recover-from-an-unwanted-first-claim), and
  [hosted enrollment](AGENTS.md#hosted-enrollment-and-pairing).
- Root Compose sets `name: peppy`, so Docker prefixes its named volumes
  `postgres-data`, `seaweed-volume-data`, and `seaweed-filer-data`. Inspect the
  exact prefixed names before removing any volume. Never delete a shared
  database or object store. Integration fixtures are fail-fast and disposable;
  they are not the persistent development volumes ([CONTRIBUTING](../CONTRIBUTING.md)).
- Rate limits use the real socket peer. Forwarding headers count only when that
  peer matches explicit `TRUSTED_PROXY_CIDRS`; parse the chain right to left and
  fall back to the socket peer on malformed input. Never trust a bare forwarded
  header or the whole container subnet. Without the setting, proxied clients
  share the proxy's bucket. See [server assembly](../services/server/src/lib.rs)
  and [request authorization](../services/server/src/api.rs).
- A reverse proxy in front of a Peppy server can answer with its own status.
  Observed: a Pangolin/Traefik auth middleware answered `POST /v1/events` with
  a bodiless 403 after a ~10 s upstream timeout; the request never reached the
  server. In a Traefik access log such a response has no `ServiceName`, a
  `DownstreamContentSize` of 0, and a `Duration` near the timeout. Peppy
  server rejections always carry a JSON `code`, so a code-less 4xx is proxy
  or network evidence, never a server decision; clients treat it as
  retryable (see [domain guidance](AGENTS.md#android-carrier-companion)).
  Check the proxy's access log before changing the server.
- Public core migrations live in [`services/server/migrations`](../services/server/migrations/).
  They are not evidence of a hosted migration history, upgrade path, or deployed
  schema; hosted role, source-pin, and ordering details are private. A change
  here still requires a
  [platform companion pull request](#platform-companion-pull-requests).

## Native artifact traps

- Regenerating UniFFI bindings does not update packaged JNI or static libraries.
  A missing new symbol at iOS link time can mean stale libraries rather than an
  invalid Swift API. Use `just android-build` or `just android-test`, which run
  [`verify-android-native.sh`](../infra/compose/verify-android-native.sh) before
  Gradle. A bare `./gradlew` assemble packages whatever is in `src/main/jniLibs`,
  which can fail at runtime with `UnsatisfiedLinkError` for new symbols.
- The Android script defaults to `PEPPY_ANDROID_NATIVE_PROFILE=debug`; the
  [artifact workflow](../.github/workflows/build-artifacts.yml) sets `release`.
  Bindgen uses the host debug library in both cases. Gradle `assembleRelease`
  does not optimize prebuilt JNI libraries.
- The iOS build script [`build-ios-artifacts.sh`](../infra/build/build-ios-artifacts.sh)
  checks Swift bindings against fresh UniFFI output and builds matching device
  and simulator libraries.
  Its `.xcarchive` is intentionally unsigned, not an installable IPA. Host Swift
  tests, simulator builds, and signed device installation are separate evidence;
  see [iOS limits](AGENTS.md#ios-limits).
- The browser core must be built with [`build-browser-core.sh`](../infra/build/build-browser-core.sh)
  for `wasm32-unknown-emscripten`. The script enforces a pinned Emscripten
  version and the `rust-toolchain.toml` channel. Its output is a generated ES
  module plus a normalized `.wasm` sidecar that the module references by name;
  keep the pair together. A generic wasm build is not a substitute.
- Google client IDs and callback schemes are public bundled configuration, not
  OAuth secrets. Changing them requires rebuilding the mobile app. Changing the
  server audience allowlist does not rewrite bundled configuration. See
  [Android setup](apps/android.md) and [iOS setup](apps/ios.md).
- An installed desktop app and the checkout are separate evidence. Before
  comparing them, record the executable path, bundle version, and available build
  provenance of the installed binary. An equal version string does not prove that
  a newer checkout is installed.
- Desktop updater endpoint, channel, and public key are compiled into the artifact
  by [`build-desktop-bundles.sh`](../infra/release/build-desktop-bundles.sh). A
  checkout fix cannot repair an already-installed binary. It needs an update from a
  build that contains the fix, or a manual replacement.
- Peppy's update feed ([`feed.rs`](../apps/desktop/src-tauri/src/updates/feed.rs))
  fetches the stable manifest itself. Tauri's updater builder also needs a
  configured endpoint. If it has none, `build()` returns `EmptyEndpoints` before the
  manifest is checked. [`updates/mod.rs`](../apps/desktop/src-tauri/src/updates/mod.rs)
  reports that failure as the generic `update-feed` "could not be verified" message.
  That message does not prove a bad signature or manifest. Check the builder error
  first.
- The endpoint and public-key overlay are asserted by
  [`test-desktop-bundles.sh`](../infra/release/test-desktop-bundles.sh). Run it after
  changing the overlay.
- A build that lacks the endpoint cannot update itself. Recover it with a manual
  install of a post-fix release over the existing app. Preserve user data; do not
  reset application state.

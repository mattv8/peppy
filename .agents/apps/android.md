# Android client reference

This reference covers Android implementation, build, and verification work. For repository-wide workflow, see [CONTRIBUTING.md](../../CONTRIBUTING.md). User installation, permissions, and capability limits are in the [Android guide](https://peppy.pro/docs/android).

## Hosted sign-in configuration

Hosted builds require `peppyGoogleServerClientId` or `PEPPY_GOOGLE_NATIVE_SERVER_CLIENT_ID`. Register an Android OAuth client for `dev.peppy.mobile` and the installed build's signing certificate. The backend native Google audience allowlist must include that native-backend client ID, separately from the browser OAuth client. Missing configuration leaves hosted sign-in unavailable and never selects a simulated provider. Rebuild after changing the OAuth ID. Native Apple authentication is not advertised.

Prepared vault material, retry grants, credentials, and verified key caches use Android Keystore. Durable gateway policy lives in the shared Rust core through generated bindings. Android supplies transient permission, notification-listener, Wi-Fi-transport, and silent-notification facts; do not add a second policy store.

For verified `https://peppy.pro` enrollment, background-update registration is automatic only when the hosted server advertises FCM support. Firebase auto-init is disabled. Acquire a token only in eligible reconciliation work or for an explicitly enabled custom relay. Builds without Firebase configuration report unavailable. Registration and cleanup use network-constrained WorkManager reconciliation. A wake may use the gateway reconnect seam before expedited bounded sync with quota fallback; it never authorizes carrier work. Do not claim a live signed FCM delivery path.

## SMS capture timing and diagnostics

SMS provider changes use a one-second quiet period, capped at three seconds awake per notification burst. Observer work has no extra initial delay. Foreground and gateway follow-up scans retain a 15-second delay. Unique-work coalescing, retries, and Android scheduling still apply; do not add expedited uploads, polling loops, or a persistent service for the observer path.

Diagnostics are off by default. **Settings → Advanced → Diagnostics** records bounded numeric timing and counter records locally. **Share log** creates a bounded private snapshot. Neither logcat collection nor a Gradle property enables recording. For an already configured HTTPS local development stack, the native development helper sets the local CA automatically. Before invoking Gradle directly from `apps/android`, set this from the repository root:

```sh
export DEBUG=true
export PEPPY_DEV_TLS_CERT="$(python3 infra/dev/dev_tls.py ca-path)"
```

These settings only configure debug loopback trust. A direct Gradle build without them does not trust the local development CA.

Compare isolated messages and bursts with settled history, then test backfill separately. Cover foreground/background, screen on/off, and Wi-Fi/cellular on the same phone, server, permissions, and workload. Record diagnostics state and native build profile. Server acknowledgement and appearance on another client are different endpoints. For battery comparisons, use matched unplugged idle-baseline and workload runs with Android CPU, wake-lock, and network measurements. Logcat is not an energy meter. Physical-phone latency and energy are unestablished; emulators and APK builds do not establish them.

### Trace reference and limits

The line format is `event=<code> session=<process-token> timestamp_ms=<elapsed> trace=<scoped-trace> <field-code>=<value>...`. For example, `event=4 session=9 timestamp_ms=1234 trace=12 5=0 4=37` shows capture start, attempt zero, and a 37 ms queue wait; it is a format example, not a recorded result.

Event and field codes are in [`SyncDiagnostics.kt`](../../apps/android/app/src/main/java/dev/peppy/mobile/diagnostics/SyncDiagnostics.kt). Stable gateway phase codes are in [`GatewayWork.kt`](../../apps/android/app/src/main/java/dev/peppy/mobile/GatewayWork.kt). `SOURCE` is event-specific:

- Failed `GATEWAY_PHASE` records carry `CORE_ERROR` as the fixed `gateway_phase_core_error` kind from the diagnostics export header; it never carries exception text.

| Event | Source values |
| --- | --- |
| Capture enqueue/start | 0 default, 1 observer, 2 continuation, 3 unknown |
| Capture plan | 0 live, 1 history, 2 reconciliation |
| Gateway enqueue | 0 normal unique-work path, 1 appended to an active pass |

`GATEWAY_ENQUEUE` also carries `REASON`, the trigger of that enqueue (`GatewayEnqueueCause`; the export header lists the codes under `gateway_enqueue_causes`). The cause is a required parameter of every enqueue entry point and of the shared seams (`GatewayScheduler.schedule`, `RemoteMessagingService.resumeOrEnqueue`). Give a new trigger its own appended code; do not reuse one or add a default.

- Timestamps use elapsed real time; CPU deltas cover the executing thread. The observer uses uptime, so sleep can extend apparent elapsed wait.
- Queue metadata is valid only in the enqueuing process session. Missing, mismatched, or future metadata emits `UNAVAILABLE=1` and omits the delay. Join trace numbers with the session token, never across sessions. Gateway-start `TRACE_ID` identifies the enqueue request; the line's `trace` identifies execution.
- `CAPTURE_END` and `GATEWAY_END` outcomes are 1 success, 2 retry, 3 failure, and 4 throw. `SUCCESS=1` is a successful worker result, not upload proof. `OUTBOX_ACK` follows successful local acknowledgement of the server response.
- HTTP `SUCCESS=1` means a response completed, including 4xx/5xx; inspect `STATUS`. Byte fields cover application payloads, not wire, TLS, or radio bytes. Transport failures can leave incomplete accounting. Route categories include attachments and exclude dynamic identifiers and queries; the export header lists the route codes under `http_routes`.
- `NATIVE_OPEN` is recorded only for a cold open or a failed one. A cached open that returned a client is not recorded: on the evidence device these were 26,003 records in 3.8 hours and rotated the rest out of the 4 MiB log. `SUCCESS=1` means a non-null client returned. `COLD=1` means no cached client at entry, not that the call initialized it; duration can include lock contention.
- `RCS_SWEEP` (event 28) is one record per receive sweep: `ROWS` chats considered, `COUNT` skipped (idle or unchanged), `PROCESSED` recoveries completed, `PENDING` incomplete, `UNAVAILABLE` aborted, `PAGE_QUERIES` history pages requested, and `DURATION_MS`. See [receive sweep](../ops/google-messages-link-triage.md#receive-sweep).
- `MMS_CAPTURE_PASS` (event 25) carries `PAUSE`, the pause the core reported for the pass (the export header lists the codes under `mms_pause`). 0 means no pause, or a pass that reached no plan. At the history limit (1, `absolute_recovery_capacity`) live MMS and mirrored RCS rows are still captured and live rechecks still run; only older-history import, provider rescan and rechecks of imported rows wait. Only local capacity (3) stops live capture.
- `LIVE_TYPING` (event 29) carries `REASON`, the typing core cause code, and `COUNT`, the increase since the previous read of that cause. The export header lists the names under `live_typing_causes`. Reads happen only while Diagnostics is on. The first read after the typing bridge is created, or after a read while Diagnostics was off, sets a baseline. See [typing indicators](../ops/google-messages-link-triage.md#event-29-typing-cause-counters).
- Logs exclude SMS bodies, phone/provider IDs, URLs, credentials, response bodies, and exception text. Coalesced hints, process death, retry/backoff, and Doze prevent exact per-message attribution.

- Schema 3 (`schema=3` in the export header) keeps two retention classes. Detail records (every event except 31 to 33) go to `current.log` and `previous.log`, 1792 KiB each. Summary records (`SESSION_START`, `ROLLUP_SAMPLE`, `ROLLUP_COUNT`) go to `summary-current.log` and `summary-previous.log`, 256 KiB each. Total retention is 4 MiB, and an export keeps the same 4 MiB cap. An export writes the retained summary records first, oldest first, then the newest detail records that fit. A summary record can therefore carry a later `timestamp_ms` than a detail record that precedes it in the file. `clear()` deletes both classes. The code is in [DiagnosticsLog.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/diagnostics/DiagnosticsLog.kt).
- `SESSION_START` (31) carries `VERSION_CODE` (68), `SOURCE_COMMIT_PREFIX` (69, the first 12 hex digits of the source commit as a decimal number, 0 when not hex), `SOURCE_DIRTY` (70, 0 clean, 1 dirty, 2 unknown), `DISTRIBUTION` (71, 0 other, 1 direct, 2 play), `NATIVE_PROFILE` (72, 0 other, 1 debug, 2 release), `LINK_INCLUDED` (73, 1 when the real libgm engine is packaged), `WALL_CLOCK_MS` (74, `System.currentTimeMillis()`), and `UPTIME_MS` (75). It is written when recording turns on (each enable call writes one), after `clear()`, and as the first record of each new `summary-current.log`, so a rotated summary file keeps its build identity. A session record whose write is refused stays pending until the writer writes it. Summary rows whose session token has no `SESSION_START` in the file, for example after a repair dropped a damaged one, are left in place and are unattributed. The export header describes the build that exported the file. Each session record describes the build that wrote that session. Join the records of one session by the `session=` token, not by position in the file, because a session can span an app update.
- `ROLLUP_SAMPLE` (32) carries `WINDOW_MS` (78, elapsed realtime since the window's start: the baseline or the previous sample), `AWAKE_MS` (79, uptime delta), `PROCESS_CPU_MS` (80), `UID_RX_BYTES` and `UID_TX_BYTES` (81 and 82, `TrafficStats` deltas for the app UID, -1 when unsupported or unreadable), `RECORDS_ACCEPTED` (89, records successfully admitted to the log queue, not attempts), and `DROPPED` (34, records refused by a full queue). `AWAKE_MS` against `WINDOW_MS` gives the sleep share of a window.
- `ROLLUP_COUNT` (33) carries `KIND` (90), `KEY` (91), and the fields for its kind. The kinds are: 1 `enqueue_cause` and 3 `gm_link_reason`, `COUNT` (19); 2 `http_route`, `COUNT`, `REQUEST_BYTES` (24), and `RESPONSE_BYTES` (25); 4 `gateway_phase`, `COUNT`, `DURATION_MS` (6), and `CPU_MS` (7); 5 `thread_group`, `CPU_MS` as the window's delta. Keys are closed numeric codes. `gm_link_reason` counts every registered reason number, so `send_work/wake` (reason 200) appears there. `SyncDiagnostics.record` only counts; the queue and the writer are not touched on the caller's thread. A key outside a kind's range, including an unregistered gm_link code, goes to one overflow slot, emitted as `KEY=-1`. One line is written per non-zero key. A record in flight during a drain can have its count and its sums land in adjacent windows; totals across windows are exact. The code is in [DiagnosticsRollup.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/diagnostics/DiagnosticsRollup.kt).
- Thread groups (kind 5) come from `/proc/self/task/*/stat`, matched by thread name prefix: `main` is the thread whose id equals the process id; the others are `kotlin_default_dispatcher`, `notification_listener`, `okhttp`, `executor_pool`, `unnamed_native` (which includes Go runtime threads), `runtime`, `binder`, `work_manager`, and `other`. A thread that exits between two samples loses its last delta. A thread that is new since the previous sample counts from its full tick total.
- Samples have no timer, alarm, wakelock, or service. The log's writer thread decides each window inside its existing drain: when at least 30 minutes have passed since the window's start, that drain writes one sample. So a sample comes at the first drain after the 30 minutes, and a quiet process can sample late, or not at all until it records again. The baseline is taken on the writer when recording starts, with the `SESSION_START` record. Export forces a sample. `clear()` and disabling reset the counters and the baseline. Limits: a process that dies before its next sample loses that window.
- `LINK_READINESS` (34) is one detail record per Google Messages readiness pass. It carries `TRIGGER` (93, 1 link_event, 2 retry_timer, 3 other), `INDEX_OUTCOME` (94, 0 unknown, 1 reused, 2 adopted, 3 scanned, 4 failed), `DURATION_MS`, and `SUCCESS`.
- `RCS_SWEEP` (28) gains `RPC_ENTERED` (92) when it is non-zero: the page attempts that reached libgm's `FetchMessages` call. Kotlin counts every `ok` page as having reached it. Refused pages are counted per sweep under gm_link codes 392 to 402; owned indexed and unindexed counts use 413 and 414. See [receive sweep](../ops/google-messages-link-triage.md#receive-sweep).
- `GATEWAY_END` carries `PROGRESS` (95), 1 when the pass received, applied, uploaded, or transferred media (uploads or downloads) anything. The field is absent when the pass returned before its sync ran (for example, a device that is not enrolled), and 0 when the sync ran and nothing moved.
- `CONTACT_PROGRESS` (21) gains `PROVIDER_READS` (40) and `PROVIDER_DURATION_MS` (43) when non-zero. They count the contact provider reads of the pass (scans, deleted-since reads, and photo reads) and their duration, measured only while Diagnostics is on.
- Fields added to existing records are written only when non-zero, so records from before this change keep their shape.
- Not recorded, on purpose: device state (battery level, charging, interactive, device idle, power save, transport), the previous process exit reason, and the SDK level. The settings copy says the log holds "sync timing, counters, and build information only", and recording device state would make that false. Codes 76, 77, and 83 to 88 are reserved and never emitted. Device state comes from `dumpsys` instead; see the runbook below.

The five-second acknowledgement target applies only to a healthy network, live process, settled history, and no delayed/retry/recovery work. It is not a delivery guarantee. The observer path does not expedite uploads, keep the process alive, or change periodic fallback.

### Battery investigation runbook

These commands worked on 2026-12-01 on one Play-signed Pixel 7. Each answers one question; none measures energy directly.

```sh
adb shell dumpsys batterystats --charged dev.peppy.mobile
adb shell dumpsys batterystats --history
adb shell dumpsys netstats detail
adb shell cat /proc/<pid>/task/*/stat
adb shell dumpsys activity exit-info dev.peppy.mobile
```

- `batterystats --charged` shows wakelocks, jobs, and CPU since the last full charge. It mixes builds when the app was updated in that period.
- `batterystats --history` shows absolute-time job starts per hour, across builds.
- `netstats detail`, filtered to the app's UID, shows received and sent bytes in 2-hour buckets.
- `/proc/<pid>/task/*/stat` gives per-thread CPU ticks, the same source as the rollup's thread groups. Use the pid of the current process, because it changes on every install.
- `activity exit-info` shows process boundaries, so a gap in the trace can be matched to a process that ended.

To place a trace record in wall-clock time, take `WALL_CLOCK_MS` (74) from the `SESSION_START` of its session and add the difference between the record's `timestamp_ms` and the session record's `timestamp_ms`. `timestamp_ms` is elapsed realtime, which includes sleep, so the mapping drifts only if the wall clock changes during the session.

A Play-signed install cannot take a sideloaded instrumented build over it. Uninstalling first removes the app's data, including the retained diagnostics log, so export the log before uninstalling.

## Gateway bootstrap

- Snapshot staging and the drain of a published snapshot each run for up to 20 seconds per pass (`SNAPSHOT_STAGE_BUDGET_MS`, `SNAPSHOT_DRAIN_BUDGET_MS`), checking cancellation between requests. Ordinary live replay keeps its budget: `RECEIVE_PAGES` (4 pages) and 4 apply batches of 50. A pass that runs out of snapshot budget returns `more`, and the next pass resumes from durable progress.
- While the phase is `BOOTSTRAP` or `BOOTSTRAP_DRAINING`, the gateway reports `{"sims":[],"setup":{"state":"importing"}}` and no SIM routes. A `LIVE` report carries `"setup":{"state":"ready"}` and publishes the routes in the pass that becomes `LIVE`. RCS eligibility and the send-cancellation capability are not gated by phase; their outbox events cannot upload before `LIVE`.
- `SnapshotTooLarge` is not a transient failure. The phone stores a too-large marker with its timestamp in `GatewayStateStore`, and the pass ends without a failure. A begin rejection is rechecked after 6 hours. A rejection at the byte cap, after a large download, is rechecked after 7 days. An app version change allows one attempt at once.
- Each `LIVE` pass runs gateway phase `RETIRE_SWALLOWED` (code 24) after send cancellations and before dispatch. It retires at most 200 swallowed commands per pass and requests another pass after a full batch. A failure is recorded like any phase failure and does not block dispatch.
- Known cost: when a 7-day byte-cap recheck is allowed during bootstrap, the phone clears the marker at begin and shows "Setting up" for the whole re-download before the refusal returns. A `LIVE` resync or repair retry shows no setup card.

## Advanced features (GitHub release APK)

The GitHub release APK's **Advanced features** card enables two optional Android settings for Peppy itself. It uses one ADB session over Wireless debugging, with no computer. Play and debug builds have no on-phone setup path; their `RestrictedSetupEntry` stubs render nothing. The Play build never shows adb instructions or Restricted message access UI in Sync details. Sideload and debug builds keep the copied adb command. The transport, [AdbRestrictedSetupTransport.kt](../../apps/android/app/src/sideload/java/dev/peppy/mobile/restrictedsetup/AdbRestrictedSetupTransport.kt), runs these fixed shell commands in order, with the package name validated:

```sh
appops set dev.peppy.mobile READ_RESTRICTED_MESSAGES allow
appops set dev.peppy.mobile WRITE_SMS allow
settings put global adb_wifi_enabled 0
```

After the connected grant/readback flow, Peppy attempts to turn Wireless debugging off whether or not the grants verified; there is no option to skip that attempt. Cancellation, timeout, or transport failure can leave it on, so the user may need to check Developer options. Readback reports each capability as Allowed, Not allowed, Unsupported, or Unknown. Setup completes only when every supported capability is Allowed; an unsupported capability is skipped. `WRITE_SMS` is an AppOp only: the manifest never declares it. [SystemBlocklist.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/messagingapp/SystemBlocklist.kt) needs the AppOp to read blocked numbers and to unblock one. [ProviderArchiveReader.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/messagingapp/ProviderArchiveReader.kt) reads archive state with `READ_SMS` alone. [MessagingAppSync.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/messagingapp/MessagingAppSync.kt) runs both in the `MESSAGING_APP` gateway phase before upload: blocklist, then unblock requests, then archive, each isolated so one failure never skips the others or the upload. Without the AppOp the last list is kept and published as not unblockable; an interrupted unblock is reconciled with `isBlocked`, never repeated.

Evidence boundary: a Pixel 7 on Android 17 with Google Messages 20261020 showed archive toggles reflected in `threads.archived` within seconds, and blocking a number added it to `com.android.blockednumber` and set the thread `archived=1`. The emulator instrumentation test covers only the AppOp path, and `just android-smoke` excludes it, so it runs only when started by hand on a suitable emulator. Carrier and other-OEM behavior is unestablished.

## Plugin rules

Desktop plugins configure a fixed rule vocabulary. The phone never installs or runs plugin code. The Rust core in [`crates/client-core/src/phone_rules/`](../../crates/client-core/src/phone_rules/) is the only evaluator. The vocabulary, validator and matcher are in [`crates/phone-rules`](../../crates/phone-rules/), which the desktop shares. The desktop side is in [desktop.md](desktop.md#desktop-plugins).

Trust:

- Any vault device can write a rule set. The phone cannot tell a plugin's rule set from one another vault device wrote. Do not describe a rule set as authenticated to a plugin.
- The desktop broker is the plugin boundary. The phone's protections are the fixed vocabulary, no sends by rule, local switches that no record can turn back on, and the on-phone list.
- A newer revision of a switched-off entry stays off. Core cannot detect a database rollback, so a rolled-back phone forgets a switch-off.

Gateway pass:

- The phase `PHONE_RULES` (gateway phase 27) runs only in a LIVE pass with no outbox rejection, after `MESSAGING_APP` and before `UPLOAD`. It is optional. An ordinary exception from it is recorded as the phase's own record with a fixed numeric code, and it neither fails the pass nor asks for another. Cancellation is rethrown without a phase record. A JVM `Error` is not caught.
- The phase asks for another pass only when the core reports durable progress and more work remains.
- A pass reads the device roster (`GET /v1/devices`) at most once. The rules phase and dispatch share that read, and the phase reads it only when the phone has at least one plugin rule entry. When the roster lists revoked devices, their never-attempted commands are retired and their rule sets are forgotten before the core's rules pass. When the roster cannot be read, the core's rules pass does not run in that pass, and the phase is recorded with code 10. Dispatch retires nothing and proceeds when the roster cannot be read.

Held commands:

- A held command waits. It is never a refusal, failure, retry, wake, budget spend or progress. SMS and MMS begin-attempt results report `NativePermitState.RULE_HELD`. The native RCS send, RCS media upload, group create and group carrier-route verification throw the bindings error `RuleHeld`, mapped from the core's one held-reason constant (`PHONE_RULE_HELD_REASON`). A new send-path binding call needs the same handling.
- Diagnostics: wait reason 29, link reasons 464 (`group_send/rule_held`) and 465 (`direct_send/rule_held`), and phase 27. These are fixed numbers and carry no plugin, rule or message data.
- RCS media is gated in the core before upload authority is given. The next-attachment read returns nothing for a held command, the Pending-to-Uploading step returns the hold, and a `failed` outcome for an attachment that was never authorized is held. An upload authorized before the rule arrived is not recalled, and its later send is still fenced.

Message pass:

- Each matched candidate is applied in one transaction that re-checks that its rule entry is still the active winning record, applies the effects, records the outcome and advances the cursor.
- A message with a detected one-time code is skipped by every rule.
- `archive` acts only on a conversation in Inbox.
- A candidate is an incoming message captured by this device, not `imported`, and within 24 hours of the pass time. A pass handles at most 20 candidates and reports whether more remain.

Send rules:

- A send rule gives one read-only verdict: Proceed, Hold or Refuse, with Refuse winning. Every admission site that checks `cancellation_fenced` also checks the verdict and admits nothing unless it is Proceed. A new admission site or listing needs the same check.
- The pending-command listings (`pending_commands`, `pending_native_rcs_commands`, `pending_rcs_media_commands`) leave out commands whose verdict is not Proceed. Nothing downstream treats a held command as work to retry.
- A refusal retires a never-attempted command as `FailedBeforeSubmission`. There is no new `SendRefusalReason`, because older clients cannot decode an unknown reason. The explanation is in the `phone_rule_match` record.
- Settlement retires only a command with no attempt row, no admitted or attempted RCS media row, that is not historical, is in the active epoch and is not restore-guarded.
- Hold windows are capped at 300 minutes, because `CARRIER_LATE_SEND_LIMIT_MS` (6 hours) still fails late carrier commands. A held text goes out on the first gateway pass after its window ends, up to about 15 minutes later. Nothing new is scheduled for it.
- When the gateway drops commands from revoked producers, it also drops the rule sets those producers wrote.

Battery and scheduling:

- No new worker, service, receiver, alarm, wakelock, periodic work or enqueue cause. Switching an entry in the UI enqueues no pass.
- The phase asks for another pass only when it made durable progress.
- The capability is published when none exists for the active key epoch, and otherwise at most once per 24 hours (`PHONE_RULES_REPUBLISH_FLOOR_MS`). The state record follows the same floor while the phone has an entry. Both come from an existing pass, never from a timer of their own.

Compatibility:

- Four new `PrivatePayload` kinds: `phone_rules_capability`, `phone_rule_set`, `phone_rule_state` and `phone_rule_match`. They use Event purpose.
- Phone rules did not bump `DECODER_REVISION`. A device that updates later relies on the 24-hour republish. Desktops write a rule set only for a gateway whose capability they hold.
- Status and outcome values are plain strings, and the rule set is untyped JSON on the wire.
- No compaction keys yet. Volume is bounded at the source: a state record only on change or at the 24-hour floor, and at most 200 match records for each (plugin, writer) per UTC day. Each (gateway, plugin, writer) keeps its newest 500 match records. These records stay in the vault's replay and snapshot set.

UI:

- One page from the Account tab's App group, shown as "Plugin rules" when any exist. It lists rules and switches. It cannot edit a rule.
- Turning a switch on needs device authentication ([DeviceAuthGate](../../apps/android/app/src/main/java/dev/peppy/mobile/security/DeviceAuthGate.kt)). Turning one off needs none.
- The notification appears once per entry, when the core first reports that the entry can hold or refuse texts. It carries no plugin-supplied text.
- Every sentence comes from the catalog. The plugin supplies only its name and literal condition values, shown as plain text.
- Diagnostics record fixed numeric counters only. No plugin id, name, rule id, address or text reaches a diagnostics record or log line.

Rules for editing these pages:

- An over-limit entry still shows its rules: `isReadable` is true for every status except invalid.
- The entry title keeps the last known plugin name and wraps it with `BidiFormatter.unicodeWrap`.
- Strings are looked up through the compile-time key map in `AndroidPluginRuleCopy`, not `getIdentifier`. A test requires every `KEY_*` constant to resolve to a non-empty string.
- A rule row is a `TextRow`: the label and the info button share one row, and the summary sits below. The label and summary are one TalkBack stop. The info button is its own stop, and its 48dp target stays inside the row.
- `LOCK_REQUIRED` clears at `ON_STOP`, not on resume, so the message stays through the resume that follows the failed attempt.
- `markOpened` runs only for a powered, unopened entry, keyed on that state. An archive-only entry is never marked, and an entry that gains the power while the page is open is marked once.
- The notification tap is delivered only through the non-exported `PluginRulesNotificationEntry` activity-alias. The exported launcher ignores the entry extra. Each entry's `PendingIntent` has its own identity, a data URI built from the entry key.

iOS stores and merges the records through the shared core. It has no plugin-rules UI, and no iOS code calls the capability publication. Its generated Swift has not been compiled for this change.

Evidence boundary: the Rust core's phone-rules modules and the `phone_rules_records`, `phone_rules_sends` and `phone_rules_gateway` integration tests, the mobile bindings, and the desktop Tauri crate's plugin tests ran. JVM and Robolectric tests ran for the gateway phase, the SMS and MMS dispatchers, the Google Messages link, the Plugin rules pages, the notifier and its tap routing. Lint and a debug build passed. Not run: the Rust-native verifier (`infra/compose/verify-android-native.sh`) and the Swift compile. Nothing ran on a real phone, carrier or app store, so the notification tap and alias launch, carrier hold timing, and roster behaviour on a live server are unverified on a device.

## Google Messages link (GitHub release APK)

The Google Messages link runs libgm in the native Android host on the gateway phone. The GitHub release APK and the Play build both carry it. Trusted CI builds the GitHub release APK with `-PpeppyDistribution=direct -PpeppyGoogleMessagesLink=true` and `verifySideloadGoogleMessagesLink`, and the Play bundle with `-PpeppyDistribution=play -PpeppyGoogleMessagesLink=true` and `verifyReleaseGoogleMessagesLink` (`build-artifacts.yml`). CI development builds exclude it. Owner-approved 2026-11-09: `NATIVE_RCS_ENABLED` gates the native send executor, eligibility publication, and the receive coordinator together. Tests can force it with `nativeRcsSendExecutorEnabledForTest`. The link's UI is the "Google Messages (RCS)" card at the top of the SMS tab, with a "Google Messages" details page opened by "Manage link", not Sync details or Advanced features. It supports one-to-one and group text send and receive, group creation from Peppy, and typing indicators in one-to-one chats and groups, both directions (implemented, not verified on a phone). M5 media work is in progress; do not describe it as released, phone-verified, or a complete receive lifecycle.

Limits to keep in user-facing copy and docs: Only one-to-one chats and groups that already exist in Google Messages use RCS; a new contact with no such chat stays SMS. A Peppy group sends RCS only when its member set exactly matches a Google group, and it sends as group MMS until then. A send composed against an older member list returns `members_changed` and is not sent. Group creation from Peppy never retries an unknown outcome. Only the user's explicit "Create it again" action may repeat it, and that can create a duplicate group. Google-side name and member changes are ingested. Renaming stays in Google Messages on the phone, since the link has no rename call. Member changes can be requested from Peppy for a live RCS group that the gateway phone owns: the link calls `AddParticipantToRCSGroup` and `RemoveParticipantFromRCSGroup` through a patched allowlist, and never `LeaveRCSGroup`. See [native RCS implementation traps](#native-rcs-implementation-traps). Unmapped RCS capture requires `READ_RESTRICTED_MESSAGES`. On-phone restricted-message setup (Advanced features) is in the GitHub release APK only. Sideload and debug builds keep the copied adb command (MMS → Sync details). Play shows no Restricted message access UI in Sync details, adb instructions, or on-phone setup. Play users link or manage Google Messages from the **Google Messages (RCS)** card at the top of the SMS tab. Capture-path AppOp checks are unchanged. Recovery after an outage back-dates at most 15 minutes, so a message whose Google timestamp is further behind can be missed. Edits and deletes are not reflected after ingest. Unlinking switches chats back to SMS and may show a cutover notice. Typing indicators are implemented for one-to-one chats and groups but are not verified on a phone; diagnostics and recovery are in the [typing indicators notes](../ops/google-messages-link-triage.md#typing-indicators). Unlinking also returns groups to MMS. Read status uses the existing **Sync read status with phone** toggle, which also needs SMS sync, so RCS-only users cannot enable it. While it is on and the link is linked, it works both ways for RCS chats: a chat read in Google Messages is marked read in Peppy, and a chat read or marked read in Peppy can be marked read in Google Messages, which can send a read receipt. The whole chat is marked only when Peppy shows nothing unread in it. It is best effort. Reads made before the toggle was on never send a receipt, and a read whose result is unknown is not sent again. Inbound catch-up is different: a marker kept for a chat is applied to that chat's messages when they arrive or are swept later. It has not been seen on a phone; see [read status](../ops/google-messages-link-triage.md#read-status).

M5's intended RCS media behavior supports photos, video, audio, and files up to 32 MiB per attachment in mapped one-to-one chats and matching RCS groups. A single Peppy message with N attachments becomes N media-only RCS sends in attachment order, followed by a separate single-part text send for any non-empty caption with its own distinct `tmp_id` (media first, then caption, avoiding Google Messages' `messages.draft_id` UNIQUE collision on dual-part sends). The caption is sent only after every attachment is terminal and at least one was accepted, gets one attempt, and an unknown caption outcome is never resent and stays unconfirmed. Gateway admission decides the route. A media RCS send uses one attempt; an unknown outcome does not resend. Before its send permit, an upload can retry at most three times. HEIC and HEIF sends are refused with conversion-to-JPEG copy and no automatic transcoding. The receive path accepts unknown MIME types as files and uses eager download with missing, too-large, quota-full, failed, and expired placeholders. Google’s real size and format limits, video behavior, and reference expiry remain unverified until phone testing.

Play coverage limits: without the `READ_RESTRICTED_MESSAGES` AppOp, Play users get RCS through the link only for conversations matched to Google Messages. Unmatched conversations, outages longer than 15 minutes, history before linking, restricted media rows, and blocklist sync (`WRITE_SMS`) are not covered.

The Android host keeps Google media IDs, keys, and upload URLs in encrypted gateway-local SQLCipher storage; it does not sync, log, or render them. It uses app-private `files/rcs-media-tmp/`, under `noBackupFilesDir` when available, for plaintext temporary media. It cleans those files on each exit path and service startup, unlink, and stop. The host checks advisory account capacity before download. That check is not a hosted reservation. The incoming-media ciphertext budget is 128 MiB across in-flight commitments and retained pending objects per gateway. After encryption, it uses the existing attachment reserve, upload, finalize, and retention APIs; a hosted-quota retry reuses the encrypted file. Devices that lack the optional restricted-media provider columns keep the text-only mirror rule and can show duplicates for restricted media rows. No provider-parts payload is added to the router.

Owner-device observations found stable conversation IDs across reconnects and temporary-message echoes in projected events with the same upstream libgm version. They do not establish behavior on other devices, carriers, or contacts.

`peppyGoogleMessagesLink` defaults to `false` for every distribution. A local direct or Play build can opt in with `-PpeppyGoogleMessagesLink=true` after building the AAR. Debug builds and flag-off builds exclude libgm, `libgojni.so`, and link notices. Trusted release builds always create the AAR and pass that flag to both the direct APK and the Play bundle, so both include libgm; `verifySideloadGoogleMessagesLink` and `verifyReleaseGoogleMessagesLink` expect it present. CI development builds leave the flag off.

Link code sits in four source sets. Restricted setup stays in `src/sideload` and the release and debug `RestrictedSetupEntry` stubs.

- `src/gmlink`: link service, sign-in activity, restart receiver, UI, resources, and the three link manifest components (`src/gmlink/AndroidManifest.xml`). Sideload always includes it; release includes it when the flag is true.
- `src/gmlinkOn`: the real libgm engine (`GoLinkEngine`) and the link notices in `assets/third_party`. Sideload and release include it when the flag is true.
- `src/gmlinkOff`: the `GoLinkEngine` stub. Sideload uses it when the flag is false, so flag-off sideload still compiles the link code without libgm.
- `src/gmlinkStub`: the no-op `GoogleMessagesLink` entry. Debug always uses it; release uses it when the flag is false.

Link unit tests stay in `src/testSideload`. `verifyReleaseGoogleMessagesLink` checks the release APK and AAB for libgm, `libgojni.so` alignment, and the link notices when the flag is true, and expects none of them when it is false.

### Native RCS implementation traps

- The distribution gate is not the activation constant. `peppyGoogleMessagesLink=true` includes libgm. `NATIVE_RCS_ENABLED` is a `true` constant that gates the native send executor and the receive coordinator's default `enabled`. `GoogleMessagesLinkService.nativeRcsSendExecutorEnabledForTest` still takes precedence when a test sets it. A flag-off sideload build uses the unavailable engine, so the constant has no effect there. Test overrides are not activation evidence. See [GoogleMessagesLinkService.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/GoogleMessagesLinkService.kt) and [RcsReceiveCoordinator.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/RcsReceiveCoordinator.kt).
- Route-only observation intentionally yields `GoogleConversationAmbiguous`. Expect `Mapped` only after the target is classified and bound. See [RcsNativeSendCoordinator.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/RcsNativeSendCoordinator.kt).
- Use captured link and core leases. Keep the route-change ticket revoker registered until final cleanup. Revalidate the exact route identity and evidence no older than 30 seconds before commit. A submitted or transport acknowledgement is not delivery, and an unknown outcome cannot authorize a blind resend.
- Typing runs in one-to-one chats and RCS groups. Inbound group typing is attributed to the Google-reported participant and shown only for current members of a matched group; unknown or removed participants are ignored. Outbound group typing is sent by conversation ID. Production path: `GoogleMessagesLinkService` holds the `/v1/live` socket while the link is linked, running, and has gateway credentials, and closes it once the main socket has reported no other non-Android device of the vault for 60 seconds (`RemoteMessagingRuntime.peersPresent() == false`); it reopens as soon as one connects, so the first typing indicators after a desktop connects can be lost while the socket reopens. A device that answers a session challenge re-sends its still-active starts within bounds. A protocol fuse restarts the host after a cooldown that grows up to a cap; authentication failure and membership revocation stay terminal until the gateway session changes or the bridge restarts. A failed enable is retried on membership renewal, at a bounded rate. Diagnostics, bounds, and values are in the [typing indicators notes](../ops/google-messages-link-triage.md#typing-indicators). An unknown peer state (older server, main socket off) keeps the socket open. Membership (roster, role, revocation, lease renewal) arrives in-band through `LiveScaffold`, not from a separate device list. Incoming typing from Google is sealed to the vault and sent on the live socket, and it displays on other devices whatever the sender's sharing setting. Outbound typing from other devices is opened, ordered, and forwarded to `LinkRuntime.setTyping` as admitted `STARTED` effects with validity capped at 5 seconds. Sharing is enforced at the origin device's seal: with sharing off, no typing frame is sealed, and the gateway does not re-check peer frames. See [LinkRuntime.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/LinkRuntime.kt) and [LiveScaffold.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/live/LiveScaffold.kt).

- Group member changes run in [RcsGroupMemberChangeCoordinator](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/RcsGroupMemberChangeCoordinator.kt), which `GoogleMessagesLinkService` starts. Each job runs core `begin`, then Go prepare, then Go commit, then one recorded outcome. Only the commit reaches Google. An outcome is `Unknown` only once the commit call was entered on the captured lease; a lease lost before that is `NotDone` with `LinkUnavailable`. Codes 419 to 442 and the status mapping are in the [triage notes](../ops/google-messages-link-triage.md#group-member-changes).
- A fence is released only by a full index scan that returns `scanned` with an ingested snapshot. Each process forces at most one such scan to release a surviving fence; later releases come from the ordinary readiness scan.
- The capability is published only for a receive run whose own index read succeeded, and is withdrawn when that run fails or stops. Member work has no timer: it starts at service start, after receive, and on a send wake that reports command progress.
- Evidence: Robolectric tests against the host core library and fake Go handles, as of 2026-12-08. Nothing has run on a phone or emulator. The Groups verification flag is not in the status JSON, so the capability can be advertised before Go can prepare; the prepare then replies `rejected`, which the phone records as not done.

### Build and check commands

Use Go `1.27.3` (the module declares `go 1.26.0` and `toolchain go1.27.3`), JDK 17, Android SDK API 37/build-tools 36.0.0, and NDK `27.2.12479018`. Pins are libgm `v0.2611.0` and gomobile/gobind `v0.0.0-20261011034528-197770444867`. The private safety patch SHA-256 is recorded in `upstream-safety.patch.sha256`; `prepare-libgm.sh` checks it, copies the pinned upstream into ignored `build/third_party`, applies it, and verifies the resulting tree. From the repository root:

```sh
cd apps/android/googlemessages
./prepare-libgm.sh
go test -race ./...
go vet ./...
test -z "$(gofmt -l .)"
```

CI builds the AAR, runs `check-licenses.sh` and `check-licenses-test.sh`, and packages a flag-on sideload artifact. For a local sideload artifact, set `JAVA_HOME` to JDK 17 and `ANDROID_HOME` to the SDK, then run from the repository root:

```sh
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"
(cd apps/android/googlemessages && ./build-aar.sh)
cd apps/android
./gradlew --console=plain --dependency-verification=strict -PpeppyGoogleMessagesLink=true :app:assembleSideload
```

Run the Rust-native verifier described below before Gradle if the packaged Rust JNI libraries are not current. `build-aar.sh` prepares libgm, runs vet/tests, installs the pinned mobile tools, and binds `./gmlink` with `-target=android/arm64,android/amd64 -androidapi 26 -javapkg dev.peppy.gmlink -ldflags='-extldflags=-Wl,-z,max-page-size=16384'`. Its output is `apps/android/googlemessages/build/gmlink.aar`; it requires exactly the arm64-v8a and x86_64 `libgojni.so` entries and verifies every ELF LOAD alignment is at least `0x4000` (16 KiB). Artifact checks do not prove real-account pairing or carrier behavior.

The native RCS contract job in `.github/workflows/test-android.yml` checks the Go-to-Rust boundary for groups as well as one-to-one chats. It runs these steps in order:

- Go exports one-to-one observation and receive fixtures, plus group receive records (`TestNativeRcsExport`). The job fails if any export file is empty.
- Rust ingests the group receive records into a live group (`go_exported_group_receive_records_ingest_into_a_live_group`). The three `go_exported_*` Rust tests are `#[ignore]` by default; the job runs them with `--ignored`, and each fails when its fixture path variable (`PEPPY_RCS_GO_RECEIVE_RECORD_PATH`, `PEPPY_RCS_GO_MEDIA_RECEIVE_RECORDS_PATH`, `PEPPY_RCS_GO_GROUP_RECEIVE_RECORDS_PATH`) is unset.
- Rust verifies and classifies the Go observations (`actual_go_observations_verify_classify_and_begin`), then Go checks the Rust commit fixture (`TestNativeRcsContractRustFixture`).
- The live-ticket tests run one-to-one and group tickets against real Rust facts and commit. A group ticket whose roster changed must refuse before dispatch (`same_live_go_group_ticket_refuses_a_changed_roster_before_dispatch`).

These checks use fixtures. They do not prove group behavior in Google Messages or on a carrier.

M5 requires actual-media Go and Rust cross-language tests in this contract lane. Run those tests and confirm that each executes at least one test before treating the media contract as verified. Fixture results do not establish Google Messages media limits, video handling, expiry, or full receive-lifecycle behavior.

### Credentials and owner gates

The native host owns the Google session and keeps it Keystore-sealed and local to the phone. Google cookies and credentials must never enter shared DTOs, Rust durable state, the vault, logs, diagnostics, process arguments, Intent extras, saved instance state, or Peppy's server. No message plaintext or raw Google objects/errors go to logs or the server; diagnostics use opt-in fixed numeric codes only. The link does not request the default-SMS role, declare `WRITE_SMS`, or use hidden APIs.

Before linking Peppy on an account, unpair any other Messages for Web client (including the retired `dev.peppy.gmtest`) under Google Messages → Device pairing. A second web client takes over the active session. Never touch the `dev.peppy.gmtest` app or its durability evidence. Ask the owner before every real-account link. Real sends to third parties, phone-setting changes, and server deployment remain separately owner-gated. M1 documentation and CI checks authorize none of those actions.

## Play Billing (Play build)

The billing UI is [PlayBilling.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/billing/PlayBilling.kt) and [PlaySubscriptionPanel.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/billing/PlaySubscriptionPanel.kt), with ports in `PlayBillingPorts.kt`. The hosted server implements [PLAY_BILLING.md](../../crates/hosted-api/PLAY_BILLING.md) in the private platform. Entitlement comes only from the server's link result, not from the client. The client ignores offers that carry an `offerId`; v1 sells no trials or intro offers. Store subscriptions are managed and canceled in Google Play. See [Play store reference](../ops/play-store.md).

## Build configuration

`PEPPY_ANDROID_NATIVE_PROFILE` selects `debug` (default) or `release` for Rust-native bindings. Artifact workflows select `release`; local developer and smoke tests default to `debug`. This does not change runtime security gates or debug-origin checks.

Run `just android-build` from the repository root. With `PEPPY_ANDROID_BUILD_BACKEND` unset, empty, or `auto`, it builds natively on macOS and uses Docker on Linux or Windows through WSL. Set `native` or `docker` to select a backend. Native builds run only on macOS and fail with setup guidance elsewhere.

The macOS route needs JDK 17, the pinned Rust toolchain with `aarch64-linux-android` and `x86_64-linux-android`, `pkg-config`, host `libsodium`, and Android command-line tools with compile SDK 37.1, build-tools 36.0.0, platform-tools, and NDK 27.2.12479018. It resolves the SDK from `ANDROID_SDK_ROOT`, `ANDROID_HOME`, or `~/Library/Android/sdk`. Native helpers discover existing JDK 17 and Cargo/Rustup shims; see [JDK 17 discovery](../../CONTRIBUTING.md#jdk-17-discovery) and [Cargo and Rustup shims](../../CONTRIBUTING.md#cargo-and-rustup-shims). See [Android build backends](../../CONTRIBUTING.md#android-build-backends) for setup commands and the license gate. Native builds need neither Docker nor `.env`; `just android-run` starts `just dev-up` and needs both. `just` reads optional backend, artifact, profile, and license settings from ignored `.opencode/dev/android.env`; direct `bash infra/dev/android.sh ...` calls need shell exports.

`just android-build` writes `app-debug.apk`. `just android-test` uses the same backend selector, runs the native verifier and five Gradle tasks, and writes debug and instrumentation APKs. Artifacts default to `.opencode/dev/artifacts/android/` and respect `PEPPY_ANDROID_ARTIFACTS`. Native builds use the checkout `target` cache and regenerate tracked Rust-owned Kotlin plus ignored JNI libraries; inspect generated diffs. Docker generates in a private workspace. Native host tooling avoids Linux QEMU, though some NDK tools still need Rosetta.

## Generate and verify

Generated Kotlin under `app/src/main/java` is Rust-owned; do not edit it manually. Install `pkg-config` and system `libsodium` first: Ubuntu `apt install pkg-config libsodium-dev`; macOS `brew install pkg-config libsodium`. From the repository root:

```sh
cargo build --locked -p peppy-mobile-bindings
cargo run --locked -p peppy-mobile-bindings --features cli --bin uniffi-bindgen -- generate --library target/debug/libpeppy_mobile_bindings.dylib --language kotlin --out-dir apps/android/app/src/main/java

export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"
infra/compose/verify-android-native.sh
cd apps/android
./gradlew :jvm-smoke:run :app:testDebugUnitTest :app:lintDebug :app:assembleDebug :app:assembleDebugAndroidTest
```

Set `JAVA_HOME` and `ANDROID_HOME` or `ANDROID_SDK_ROOT`. The build needs JDK 17, command-line tools, `platform-tools`, `platforms;android-37.1`, `build-tools;36.0.0`, and `ndk;27.2.12479018`. The native verifier checks `arm64-v8a` and `x86_64` libraries and crypto symbols. `just android-smoke` also needs a selected emulator; it revokes `READ_SMS` from the installed app, prints the tests it excludes by name, and fails when any instrumentation test is skipped or ignored, or when none runs. Neither it nor host checks prove carrier, FCM, store, or physical-network behavior.

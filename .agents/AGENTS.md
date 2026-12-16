# Peppy domain guidance

This reference records non-obvious Peppy domain constraints.

## Reference index

- [Domain guidance](AGENTS.md): cross-cutting security, protocol, host, and verification constraints.
- [Android app guidance](apps/android.md), [desktop app guidance](apps/desktop.md), [iOS app guidance](apps/ios.md), and [web app guidance](apps/web.md): application-specific implementation constraints.
- [Browser bindings](crates/browser-bindings.md), [mobile bindings](crates/mobile-bindings.md), and [tester cryptography](crates/tester-crypto.md): Rust binding and cryptography boundaries.
- [Browser runtime](packages/browser-runtime.md) and [push relay](services/push-relay.md): package and service runtime behavior.
- [Backup and restore](ops/backup-restore.md), [release updates](ops/release-updates.md), [Linux repository](ops/linux-repository.md), [release keys](ops/release-keys.md), [packaging assets](ops/packaging-assets.md), and [Google Play distribution](ops/play-store.md): operational and release procedures.
- [SMS/MMS send-failure triage](ops/sms-mms-send-triage.md) and [Google Messages link field notes](ops/google-messages-link-triage.md): on-phone triage for carrier sends and for RCS through the link.
- [Infrastructure and release boundaries](infra.md), [data, trust, and recovery boundaries](data-boundaries.md), [hosted platform security](platform-security.md), [desktop frontend](frontend-style-guide.md), and [native mobile](mobile-style-guide.md): shared implementation guidance.

## Ownership boundaries

- Server, hosted-api, crypto, migration, row-security, startup-check,
  vendored-dependency, or privacy-policy-relevant changes require a companion
  `peppy-platform` pull request that passes private CI against the public
  branch head before the public pull request merges. See
  [platform companion pull requests](infra.md#platform-companion-pull-requests).
- Rust core is the sole owner of local SQLite/SQLCipher and durable
  domain/protocol state. Native hosts own transport, OS scheduling, secure
  storage, cancellation, and carrier effects. Shared React views receive
  sanitized DTOs, never passphrases, device credentials, database keys, or
  encryption keys. Browser secret forms and private worker RPC are separate
  from those DTOs, but remain accessible to same-origin JavaScript.
  See [client core](../crates/client-core/src/lib.rs) and
  [desktop sessions](../apps/desktop/src-tauri/src/session.rs).
- Enrollment can transfer a root only through a context-authenticated
  `VerifiedHandoff`, or admit a device that proves the existing vault shared
  secret. It does not make a QR code, server-held invitation value, or account
  session into a vault secret. Carrier SMS/MMS remains outside the application's
  encryption boundary. Do not claim forward secrecy. See
  [enrollment client](../crates/hosted-client/src/newenrollment.rs)
  and [handoff import](../crates/client-core/src/lib.rs).
- A protected native key cache may restore an already verified, unlocked epoch,
  but cannot pin a profile, change the active epoch, or establish enrollment
  bindings. Manual passphrase/header verification and `VerifiedHandoff` import
  are explicit verified key-installation paths; a handoff also binds the
  enrollment context and recipient identity before pinning its profile and
  epoch. Import initializes an absent active epoch; it is not an implicit
  cutover from an already-active epoch. On browser, a verified handoff import
  also grants a one-shot core `LocalWrap` capability (`seal_local_identity`) that
  seals the same encrypted identity checkpoint format. It creates no independent
  persistent plaintext key. Browser restart requires the vault passphrase
  (`open_identity`) unless the user explicitly chose **Remember on this browser**
  during a later manual unlock. That separate opt-in stores a recoverable encrypted
  phrase and its wrapping CryptoKey in the browser profile, with no account
  session check; same-origin code or profile access can decrypt it. Lock,
  sign-out, and observed device revocation attempt local cleanup, not deletion
  from offline or copied profiles. Enrollment and handoff do not opt in; do not
  describe the handoff path as restart recovery. See
  [key lifecycle](../crates/client-core/src/lib.rs) and
  [browser identity](../crates/browser-bindings/src/local_identity.rs).
- Phone transfer approval on desktop and browser uses the active Rust client's
  verified root handoff capability, without collecting an approval passphrase.
  Passphrase/header unlock and owner-role `VerifiedHandoff` import establish it;
  native purpose-key caches cannot recreate it. Desktop may recover an unavailable
  capability using only the matching protected binding secret; missing or
  unreadable stored secrets fail closed, without a prompt. Profile or
  cryptographic failures do not authorize that fallback. Seal only locally
  authenticated enrollment contexts, not raw renderer or server input. Mobile
  approval still uses the stored secret or a verified native fallback prompt.
  See [shared approval](../crates/hosted-client/src/newenrollment.rs),
  [desktop approval](../apps/desktop/src-tauri/src/enrollment.rs), and
  [browser approval](../crates/browser-bindings/src/newenrollment.rs).
- A published attachment is a separately supplied plaintext derivative, not a
  publication of the encrypted original. The client supplies the image bytes;
  the server does not decrypt or re-encode the original. Public copies have
  their own expiry and revocation lifecycle and can outlive private-object
  deletion. See
  [attachment API](../services/server/src/api/attachments.rs).

## Commands, delivery, and recovery

- Keep local durable receipt, transport acknowledgement, application state,
  carrier submission, and delivery evidence distinct. `SendState` defines
  which states may retry transport or carrier work; `OutcomeUnknown` requires
  reconciliation and must not be automatically resent. See
  [send states](../crates/domain/src/command.rs).
- A gateway receives a durable, one-use carrier permit only for a command in
  its received-command ledger. An unfinished attempt reopens as
  `OutcomeUnknown`, never with a second permit. See
  [client-core contract](../crates/client-core/src/lib.rs).
- Epoch activation is an explicit cutover, not a side effect of unlocking newer
  keys. Old epochs become decrypt-only; never-attempted older-epoch commands
  retire as `FailedBeforeSubmission`, while attempted commands keep their
  recorded outcomes. See [cutover tests](../crates/client-core/tests/c3_additions.rs).
- A gateway retires commands it received only as snapshot history, never
  attempted, and never reported on as `FailedBeforeSubmission`, in bounded
  batches, outside the restore guard and outside an import. Send again is an
  explicit user action that creates a new command with its own ids; the link
  to the original is local to the device that sent it. Hosts offer it only for
  a carrier message that was not sent or whose target gateway is revoked, never
  for RCS, and never send it automatically. See
  [stranded command tests](../crates/client-core/tests/stranded_commands.rs).
- Core cannot detect a database rollback. If restore recovers an outbox envelope
  ID with conflicting bytes, quarantine the conflict rather than resealing or
  uploading it; preserve the local capture. See
  [restore conflict tests](../crates/client-core/tests/c5_snapshot.rs).
- The receive cursor is the highest contiguous journaled cursor; quarantine
  malformed records rather than wedging the stream. Snapshot import is staged
  and monotonic. Snapshot commands are historical and never authorize carrier
  work. A restore guard persists before import validation, so do not claim a
  rejected restore leaves all state unchanged.
- Server replay is retained transport history. Its floor advances to the lowest
  cursor the vault's counted devices reported (`device_cursors`, written from
  `after=` on `GET /v1/events` and `resume_cursor` in the hello), or by age
  (`PEPPY_REPLAY_RETENTION_DAYS`), whichever is further. A device counts while it
  is not revoked and reported within the retention. Only a real sync may call
  `GET /v1/events`: its `after` is recorded as the device's position, and a lower
  value overwrites a higher one. Snapshot ciphertext rows are not
  updated in place; eligible superseded records can be pruned through compaction.
  A snapshot generation fences that changing retained set. Never equate a replay
  cursor with a snapshot generation. See [sync API](../services/server/src/api/sync.rs).
- A device whose cursor expired resyncs through the snapshot manifest
  (`GET /v1/snapshot/manifest`) when the server advertises it: it stages its own
  journal copy of each record whose digest matches and downloads the rest, so the
  staged generation equals a full import's. The digest covers AAD and ciphertext
  only. A record that carries `compaction` or `origin_tag` on either side is never
  verified; it is downloaded and byte-compared. Decide any new top-level envelope
  field against that rule (the protocol contract test pins the field set). Restore
  imports never use the manifest. See
  [manifest tests](../crates/client-core/tests/snapshot_manifest.rs).
- Attachment release requires the current nonzero compaction generation, a
  cutoff no later than the replay floor, and proof that every registered
  reference was compacted. Empty reference sets, elapsed time, or private-object
  deletion alone do not establish release authority. See
  [release proof tests](../services/server/tests/attachments.rs).
- Reaction requests are Event-purpose payloads aimed at one gateway, not
  commands, and never enter the received-command ledger. A device seals one
  only for a gateway whose latest `ReactionCapability` is `supported: true`.
  The gateway attempts a request once (`begin_reaction_attempt`); an
  unfinished attempt becomes unknown and is never retried. Snapshot- or
  restore-learned, retired-epoch and expired (ten minutes plus skew) requests
  never authorize an attempt. A `MessageReactions` set from a producer not yet
  proven to own the conversation's link is staged, not quarantined. SMS/MMS
  reactions are ordinary outgoing texts, never sent to groups. See
  [reactions](../crates/client-core/src/reactions.rs).
- Group member changes are Event-purpose requests aimed at the one gateway that owns a live RCS group, not commands. The gateway runs each request once (`begin_group_member_change_attempt`); a snapshot-learned, retired-epoch or expired request never authorizes an attempt, and an attempt cut off by a restart settles as unknown, never retried. The roster changes only when a snapshot is ingested, and a post-attempt fence holds sends to that group until a full refresh that started after the attempt is ingested. See [group member changes](ops/google-messages-link-triage.md#group-member-changes).
- A phone rule may hold or refuse a never-attempted command before any permit.
  It never creates a command, attempt or permit. A command with an attempt or
  admitted media is past gating. See [plugin rules](apps/android.md#plugin-rules).

## Protocol contracts

- Rust is the source of shared wire contracts. Generate bindings and schemas
  from it rather than maintaining equivalent hand-written platform models.
  [Protocol generation](../crates/protocol/src/generate.rs) covers envelope
  contracts; enrollment REST DTOs are canonical in
  [hosted-api enrollment](../crates/hosted-api/src/enrollment.rs), not an old
  pairing schema or platform copy.
- Preserve distinct identity roles: envelope, command, device, vault, event,
  message, and source sequence are not interchangeable. See
  [domain IDs](../crates/domain/src/ids.rs) and
  [envelope headers](../crates/protocol/src/envelope.rs).
- `Cursor` and `SourceSequence` serialize as canonical unsigned decimal
  strings, not JSON numbers or padded strings. Envelope header/ciphertext
  validation is a contract boundary.

## Hosted enrollment and pairing

- A hosted account session and an enrolled device credential are separate
  authorities. Expiring or signing out of the account session must not erase
  device credentials or stop device-authenticated sync. Native sign-in does not
  create a browser cookie; website billing can require another sign-in to the
  same account. See the native account clients for
  [Android](../apps/android/app/src/main/java/dev/peppy/mobile/account/HostedAccountClient.kt)
  and [iOS](../apps/ios/PeppyNative/HostedAccountClient.swift).
- Hosted billing uses Stripe on Peppy's website, the Apple App Store in Apple
  builds, and Google Play Billing in the Play build. One paid provider is active
  per account, and store subscriptions are managed and canceled in that store.
  Subscription lapse means
  indefinite read-only retention, not scheduled account deletion. Read-only
  policy still permits reads, sync, export, revocation, and attachment deletion;
  explicit account deletion owns billing and vault cleanup. See
  `peppy-platform/src/policy.rs` and `src/deletion.rs` in the private repository.
- Provisioning retries reuse the protected checkpoint's operation, vault,
  device, encryption material, and grant. Cancellation or a lost completion
  response can occur after the server commits. Keep the checkpoint through
  session expiry and sign-out; acknowledge it only after importing the matching
  device identity. The account response's `operation_id` does not identify a
  unique pending operation: the hosted query can select among several. A
  differing value alone is not grounds to discard the local checkpoint. See
  [mobile provisioning](../crates/mobile-bindings/src/hosted.rs); the account
  selection query is in `peppy-platform/src/service.rs`.
- Generated vault shared secrets require either an explicit save
  acknowledgement (browser) or protected native secure storage bound to the
  vault and device with a native-only reveal path (desktop, Android, iOS).
  Copying a secret never counts as acknowledgement. Native hosts write the
  pending secret to secure storage before the owner or vault-request
  checkpoint; a failed pending write aborts creation, and an existing non-empty
  pending secret is reused rather than replaced. Desktop and Android resume an
  interrupted owner claim or vault creation from their protected checkpoint,
  read the pending secret first, and prompt only when it is missing. iOS resumes
  vault creation the same way but has no owner-claim checkpoint: an interrupted
  iOS claim can only be retried through shared-secret admission, which uses the
  stored pending secret for that origin when none is entered. After verified
  activation hosts store the secret actually used under the device binding,
  including a user-entered secret from shared-secret admission or a
  mobile phone-approval fallback prompt that passed the vault-header check. A
  failed write there does not undo enrollment, and a non-empty stored value is never
  overwritten. After a successful binding write, remove the matching pending
  secret so a later vault on the same origin cannot reuse it. A storage read
  error fails closed rather than prompting. Mobile reveal is gated by device authentication
  in the UI; the stored item is not bound to user authentication because
  approval reads it silently. iOS uses the shared Keychain store
  (`AfterFirstUnlockThisDeviceOnly`, not synchronized); Android uses the
  Keystore-wrapped store excluded from backup and device transfer.
  Stored binding secrets are not yet removed on revocation, and only iOS
  removes its binding after a confirmed vault deletion.
  Preserve an in-progress secret in transient private state across same-page
  retries; do not put it in logs, process arguments, Tauri IPC, Android saved
  state, or browser local/session storage. Recover protected prepared material
  after a restart using the saved secret, not a silently regenerated phrase.
- Phone admission uses the `connect_phone` QR, shown by the existing owner and
  scanned by the new phone: version, purpose, canonical origin, invitation
  secret, and transfer public key. The invitation secret stays on
  the two clients: the claimant supplies an HMAC-bound claim, the owner checks
  it locally, both compare the derived SAS, and the owner explicitly approves.
  The approved result is a `VerifiedHandoff` for transfer or a local shared-
  secret proof for manual admission. See [QR DTO](../crates/hosted-api/src/enrollment.rs),
  [claim authenticator](../crates/crypto/src/enrollment.rs), and
  [enrollment state machine](../crates/hosted-client/src/newenrollment.rs).
- The recipient must pin the owner's transfer public key to the scanned QR
  before accepting any server claim or transcript. Matching a server-supplied
  key to a server-supplied transcript is not authentication. A short SAS does
  not replace either endpoint's out-of-band key/claim verification.
- Computer admission uses a separate `connect_computer` QR, shown by the new
  unconnected desktop or browser recipient and scanned by an existing owner
  phone. The recipient generates its invitation secret, transfer key, and
  identity commitment before any network request, and renders them in the QR
  payload (`ComputerPairingQr`). That rendered payload necessarily includes the
  invitation secret, so do not claim the secret never reaches the renderer's QR
  DTO. The owner's create request carries the claim-token digest, never the QR
  secret or claim token. The owner
  response is authenticated by `computer_owner_proof`, a MAC keyed from the
  QR-only secret (`computer_enrollment_owner_proof_key`, distinct from the
  server claim token). It covers the full transcript, the owner device ID,
  granted role, transfer nonce, and ciphertext hash. The recipient verifies it
  with `verify_computer_owner_proof` before accepting the owner key or opening
  the handoff, and only then signs confirmation. The owner must send its actual
  enrolled device ID (`configure_computer_owner_device`), which the server
  authorizes. A gateway device never becomes owner through this flow. The
  granted role is `device`; the recipient gets no owner or gateway authority
  from it. Transfer private keys and the root stay in Rust and are not rendered.
- Owner-instance claim retries and phone-invitation claim retries differ. An
  owner claim can replay the same protected operation and request after password
  verification; repeating a phone invitation claim cannot recover a lost claim
  secret (`claim_secret_not_replayable`). Consumed phone confirmation can replay,
  but still checks the original proofs/transcript, current vault epoch and
  fingerprint, and non-revoked owner. See
  [instance claims](../services/server/src/api.rs) and
  [phone invitations](../services/server/src/enrollment/invitations.rs).
- On an unclaimed community instance, the setup code authorizes claiming; the
  admin password authorizes server management; and the generated or existing
  vault shared secret authorizes vault admission. Keep all three distinct.
  Claim retry is protected and idempotent. Browser, desktop, or phone can be the
  first owner. A first phone is an `owner`; a later
  phone normally has `gateway` role, while execution capability remains a
  separate registration. Execution capability grants no owner authority and
  must not permit consuming another gateway's work. See
  [claim API](../crates/hosted-api/src/enrollment.rs),
  [instance routes](../services/server/src/api.rs), and
  [gateway work filtering](../services/server/src/api/sync.rs).
- Community setup policy is server-advertised: absent or empty
  `PEPPY_SETUP_TOKEN` permits open first claim for 60 minutes after each server
  process start (then `setup_window_closed` until a restart), while a nonempty
  token requires at least 32 UTF-8 bytes and protects first claim with no time
  limit. UI must visibly distinguish these modes and request a code only when
  the server requires one. No token is generated or logged as a fallback.
  Configure the same token on every replica. Existing unclaimed installations
  upgraded without the setting become open; operators who require protection
  must configure it before upgrade.
- Community admin password and generated vault secret are separate secrets with
  separate checks. `validate_password` in
  [instance policy](../services/server/src/instance.rs) accepts 12–1024 UTF-8
  bytes for the admin password. Generated vault secrets are six EFF words from
  [passphrase generation](../crates/crypto/src/passphrase.rs); the shared
  `passphrase_acceptable` check (at least four words and 24 characters) applies to
  that secret. The 24-character check is not a password requirement for users. Do
  not apply vault-secret rules to the admin password, and do not require users to
  create vault passphrases to satisfy them. A "weak secret" error on a user-supplied
  password means the value reached the wrong check: trace the actual hosted or
  community command before changing either validator. The intended contract is
  that the admin password goes only to instance validation and never becomes vault
  encryption input; a regression test should assert the command's input routing.
  Do not claim a legacy path is fixed without that test. Hosted provider sign-in
  has no community admin-password bootstrap, and instance management is
  self-hosted only. App lock is a separate local gate.
- A stranger's completed first claim has no automatic reclaim or password
  recovery path. Recovery requires stopping the affected deployment and removing
  only its dedicated PostgreSQL and attachment state. For root Compose, inspect
  the project-prefixed `postgres-data`, `seaweed-volume-data`, and
  `seaweed-filer-data` volumes before destructive removal. Never blanket-delete
  another project, shared database, bucket, or object store. See the root
  [recovery procedure](../README.md#recover-from-an-unwanted-first-claim).
- Hosted browser authorization uses a bounded PKCE code handoff with separate
  account and app-session audiences. Initialize enrollment identity with the
  canonical API origin, but fetch through the same-app-origin proxy; browser
  origin is transport authorization, not enrollment context. See
  [browser sign-in client](../apps/web/src/newhosted-app-auth.ts) and
  [app-host routing](../services/server/src/web_client.rs). Private
  `peppy-platform/src/web_auth.rs` and `src/enrollment_policy.rs` own session
  audiences and hosted account admission. Instance management is available
  only for self-hosted community servers, not the hosted service.
- Account authentication and owner-device authentication can both be required
  for hosted enrollment. Native `Peppy-Account-Session` is not the device's
  Authorization bearer. Browser app cookies do not authorize account billing.
  Authenticate the account and bind its vault before scoped database reads;
  a valid device bearer alone must not bypass hosted enrollment policy.
- First setup uses `/v1/instance/*`; device admission uses `/v1/enrollment/*`.
  The old `/v1/pairing` routes and `create-owner` CLI are removed. Each
  enrollment screen shows one QR for its own flow: `connect_phone` in onboarding
  or the main Add phone flow, and `connect_computer` on the unconnected
  computer's setup. Never show either QR in Settings, and do not add a Save QR
  action. Owner phones
  (desktop, Android, iOS) share the Rust owner view in
  [hosted-client enrollment](../crates/hosted-client/src/newenrollment.rs)
  (`owner_phone_view`): it validates status against the active invitation,
  derives the SAS locally, and returns a transcript-pinned claim digest. Hosts
  compare invitation id and that digest before and after any awaited secret
  prompt and require the owner's explicit codes-match confirmation. Rotate a
  waiting invitation only near expiry or when the requested method changes;
  **Enter Vault key phrase on phone** switches a waiting invitation to the
  shared-secret method before revealing the secret. Once the invitation is
  approved, stop treating it as rotatable: the server can report an approved
  invitation as expired before the phone confirms, and that must not offer
  **Start again** or create a replacement.
- Device credentials may be serialized only for protected native secure storage.
  Do not add credential-file onboarding or export UI.
- Server-advertised providers and platform configuration both gate native
  sign-in. Mobile Google SDKs use the server's nonce; browser OAuth clients and
  native token audiences stay separate. Configuring an Apple audience alone
  does not make native Apple usable: its authorization-code exchange and
  revocation path must exist before it is advertised. Provider setup belongs
  to the private platform; public self-hosting must remain usable without it.

## Notifications

- While vault keys are locked, notification plaintext is dropped: there is no
  plaintext locked queue. SMS capture has different durable locked handling;
  do not generalize notification behavior to it. See
  [notification capture](../crates/client-core/src/notifications.rs) and
  [client-core contract](../crates/client-core/src/lib.rs).
- Notification identity includes source device, notification key, and lifetime;
  a current OS instance tracks updates/removals. Android guards removal with
  the same key and `postTime` instance, not the key alone.
- Push relay wakes carry content-free opaque hints. Jobs coalesce and delivery
  is best-effort; a wake is neither message content nor delivery evidence. See
  [relay](../services/push-relay/src/lib.rs).

## Android carrier companion

- Android is a companion to the default messaging app: do not request the
  default-SMS role or declare `WRITE_SMS`, use hidden APIs, or imply general
  RCS support. Default-app status alone does not grant RCS access. The sideload
  Advanced features setup may set the `WRITE_SMS` AppOp through its fixed
  Wireless-debugging shell commands, solely to read `BlockedNumberContract` and
  to remove a number after the user confirms Unblock; it never writes the
  SMS/MMS provider. See [Android limits](apps/android.md).
- Google Messages' archive state is read from `threads.archived` through
  `content://mms-sms/conversations?simple=true` with `READ_SMS` only. It does
  not distinguish archived from blocked or spam threads; when the blocklist is
  allowed, it classifies blocked threads. The gateway mirrors both as ordinary
  `conversation_folder` events on observed edges and only reverts folder
  states it wrote itself (`provider_folder_writes`), so a user's own folder
  choice is never undone. Blocklists sync per phone; an unblock request runs
  only on the listing phone, behind a one-use permit, and snapshot-learned
  requests never authorize it. See
  [sender blocklist core](../crates/client-core/src/sender_blocklist.rs).
- MMS capture reconciles content already downloaded by the default messaging
  app's provider; it does not make Peppy the carrier/default app. Provider
  acquisition is offline reconciliation, separate from gateway upload. See
  [MMS capture](../apps/android/app/src/main/java/dev/peppy/mobile/MmsCaptureWork.kt).
- A SIM route is the exact current default-SMS subscription route, not a
  physical-SIM identity. Commands for an old or missing route remain pending;
  never redirect them to another SIM. See
  [SIM routes](../apps/android/app/src/main/java/dev/peppy/mobile/telephony/SimRoutes.kt).
- `Client` is one `Mutex<Store>`; every binding call takes it, and a gateway
  pass can hold it for seconds (a slow core query, a large outbox). Compose
  code therefore never calls `NativeGateway`, `GatewayPolicyHost`,
  `GatewayAccountHost`, or `NotificationMirrorPreferences` on the main
  thread: read in `LaunchedEffect` under `Dispatchers.IO`, keep the value
  nullable, disable the control until it loads, and write with
  `scope.launch { withContext(Dispatchers.IO) { write; read back } }`.
  An ANR whose `main` stack shows `Mutex::lock_contended` under
  `peppy_client_core::Client` is this; the holder is the other thread in the
  trace inside `peppy_client_core::Client>::<method>`. Pull traces with
  `adb bugreport` (`FS/data/anr/`), and `dumpsys activity exit-info
  dev.peppy.mobile` lists the exits. See
  [main screen](../apps/android/app/src/main/java/dev/peppy/mobile/MainActivity.kt)
  and [MMS settings](../apps/android/app/src/main/java/dev/peppy/mobile/mms/MmsSettings.kt).
- Outbox rejection policy: a 4xx on `POST /v1/events` that carries a server
  `code` is a permanent decision (`rejectOutbox`, re-pair required), except a
  coded `operation_not_permitted` 403 (an account policy pause that keeps
  envelopes pending), 401 (an auth failure), a 409 `idempotency_conflict`
  (producer-conflict recovery), and 408 or 429 (transient). A 4xx
  with no code is a `SoftRejection`: retried one head envelope per pass with
  bounded fuses, never acked, and it blocks only the contact-photo phases.
  Every Peppy server 403 is an `ApiError` with a JSON `code`; a bodiless 403
  comes from a reverse proxy (see [infra](infra.md#community-setup-state-and-proxies))
  and must not halt the outbox. See
  [gateway state](../apps/android/app/src/main/java/dev/peppy/mobile/gateway/GatewayState.kt)
  and [gateway pass](../apps/android/app/src/main/java/dev/peppy/mobile/GatewayWork.kt).
- The pass order is receive/apply, notification work and read sync, contacts,
  media, contact photos, messaging app (blocklist, unblock requests, archive),
  plugin rules, upload, dispatch. The RCS read phase (`RCS_READS`, 28) only
  wakes the link service's read work after the host gate passes; it never
  fails or repeats the pass. The contact-photo phase asks the core which tracked photos an
  unsealed outbox row still references (`outbox_contact_photos`, filled at
  enqueue from the same slots `resolve_payload` seals). Never reintroduce a
  text scan of `outbox.plain` for that question; with a multi-day backlog it
  held the lock for seconds per pass. Keep `payload_photo_ids` and
  `resolve_payload` enumerating the same slots. See
  [contact media](../crates/client-core/src/contact_media.rs).
- Battery and timing rules for the Android host: the 15-minute periodic
  work, observer debounce, and zero-delay observer capture are delivery
  timing and stay fixed; reduce cost by removing duplicate scheduling and
  repeated work, not by delaying. The socket keepalive follows the server
  (see the keepalive rule below): 20 s while another non-Android device of
  the vault is connected, 50 s when the phone is alone. Do not slow it
  while such a device is connected. Known fixed causes: a relay
  reconnect that double-scheduled the gateway, a capture→gateway→capture
  loop now gated by a durable `CAPTURE_HINT_PENDING` flag, MMS deferred
  previews re-copied every pass (now re-settled only when the quota has
  512 KiB headroom, with `OVERSIZE_PREVIEW` as a permanent outcome), and
  `SmsCaptureWorker` ANRs from an unindexed pending-acquisition scan
  (`sms_acquisitions_pending_order`). Measure with
  `dumpsys batterystats`, `dumpsys jobscheduler`, and the Diagnostics trace
  (Settings → Advanced → Diagnostics); logcat on the phone rotates within
  about a minute, so it is not a timing source. See
  [gateway scheduling](../apps/android/app/src/main/java/dev/peppy/mobile/GatewayWork.kt),
  [MMS capture](../apps/android/app/src/main/java/dev/peppy/mobile/MmsCaptureWork.kt),
  and [MMS previews](../apps/android/app/src/main/java/dev/peppy/mobile/mms/MmsMediaPreview.kt).
- A step that makes no durable progress must not schedule its own successor.
  The 0.56.1 loop ran a gateway pass every 2 to 3 seconds for about 5 hours,
  about 110 MB of Wi-Fi per hour, measured on one Pixel 7 on 2026-12-01. A
  proof-blocked text send woke media receive on every pass; media receive
  re-marked unchanged `failed` and `quota_full` attachments; core wrote a
  checkpoint for each mark; and each mark enqueued the next pass. Commits
  `0ef9d336` (core: gate unprepared media receive retries and skip duplicate
  checkpoints) and `2a5bd8af` (Android: keep proof-only send wakes and unchanged
  media marks off the receive loop) removed it. The 0.56.2 trace recorded zero
  `rcs_media` enqueues in 5.4 hours. See
  [send wakeups](ops/google-messages-link-triage.md#sending-while-linked).
- Idle loops removed from a linked gateway phone; do not reintroduce them.
  The server replays every committed event to its producer's socket, so an
  own-producer `event` frame does not schedule a pass
  (`RemoteMessagingProtocol.isOwnEvent`). Own events still arrive through
  HTTP replay, and a frame over 64 KiB still schedules a pass. One pass
  receives up to four replay pages (`RECEIVE_PAGES`), which equals its apply
  budget. Snapshot staging and the drain of a published snapshot are the
  exception: each runs for a 20 second time budget per pass (see
  [gateway bootstrap](apps/android.md#gateway-bootstrap)). An unchanged RCS eligibility is republished at most once per
  `RCS_ELIGIBILITY_REPUBLISH_FLOOR_MS` (24 hours): peers keep an eligibility
  current from the gateway status heartbeat and the linked-since fence, so
  never add a reader that expires an eligibility by its own `observed_at_ms`.
  The Go link revalidates its conversation index with one inbox page after a
  stream reopen instead of listing every conversation; see
  [index revalidation](ops/google-messages-link-triage.md#conversation-index-revalidation)
  for its rules and its accepted routing risk. The loops were measured on
  one Pixel 7 on 2026-11-14 (3,322 gateway enqueues, 3,030 single-envelope
  uploads, and 623 conversation list requests in 6.5 idle hours). A second
  measurement on 2026-11-16 (0.34.3) showed those three down to 8 enqueues,
  7 uploads, and 16 list requests per hour, and found the next loop: the
  receive sweep re-fetched history after every reopen (1,607 message list
  requests in 3 h 41 min). The sweep now ends a walk at the first page whose
  newest message of any kind is below the recovery floor, and skips a chat
  whose index activity equals the value at its last completed sweep; see
  [receive sweep](ops/google-messages-link-triage.md#receive-sweep) for its
  rules and its accepted risk. The effect of the sweep change on a device
  is not established. See
  [socket service](../apps/android/app/src/main/java/dev/peppy/mobile/RemoteMessagingService.kt),
  [eligibility constants](../crates/client-core/src/rcs_capability.rs),
  [conversation index](../apps/android/googlemessages/gmlink/conversations.go),
  and [receive coordinator](../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/RcsReceiveCoordinator.kt).
- Work gates accepted by the owner on 2026-12-01. Each one is limited to its
  stated condition and removes only work that makes no durable progress. Notification removal: the
  notification-removed gateway pass is scheduled only when core enqueued a
  removal for the key. The one exception is a default-SMS notification with a
  pending phone-read hint, which still schedules the phone-read pass when core
  enqueued nothing. A removal for a key core does not hold no longer retries an
  upload left by an earlier failed pass; that upload waits for the next pass
  from another cause.
- Contact photos: the contact-photo run continues only after durable progress
  in that run: a registration acknowledged, a reclaim acknowledged, or a
  storage-policy removal reported.
- MMS fit: fit-budget exhaustion continues the dispatch only when the dispatch
  submitted or refused a command, or when it prepared and saved a new fit for
  the next pass. The save happens before the final PDU write, so a fit counts
  as progress even if that write then fails.
- Duplicate-active outbound media restarts media send discovery only and
  enqueues no gateway pass. A real settlement still runs the full status change.
- Media-receive wake: the receive worker is woken only when core reports that
  it wrote the download state and enqueued a checkpoint.
- The superseded index refresh that re-requests readiness at once is
  deliberately not gated; diagnostics code 391 counts it. The proof-only send
  wake on every pass is deliberately not gated either: a dropped wake can delay
  a refused text until the 15 to 120 second `BlockedSendRetry` timer, and a
  refusal for one command would suppress the wake for another. It is visible
  as `send_work/wake` (reason 200) in the trace and in the rollup's gm_link
  counts.
- The effect of these changes on a device is not established.
- Socket keepalive on `/v1/ws` is negotiated. A client that sends
  `"keepalive":"adaptive"` in its hello (only Android does) gets
  `keepalive: {interval_ms, peers}` in the ready frame and a `keepalive`
  text frame after every server Ping and whenever `peers` changes. `peers`
  is true while another device of the vault that is not revoked and not
  `android` has a responsive socket. With peers the server pings every 20 s
  and renews a 60 s presence lease; without, every 50 s with a 120 s lease.
  The 50 s interval is used only while the socket's lease was written at
  120 s (`heartbeat_delay`): a lone socket is pinged at once after ready,
  again 20 s later, then every 50 s, and one 20 s interval follows a peer
  leaving. The presence row starts with a 60 s lease, any later `open`
  deletes expired rows, and a renew never re-inserts one, so an interval
  longer than the lease in force can hide a live socket until it
  reconnects. A keepalive frame never reports an interval shorter than the
  time to the next frame; the phone's dead-socket limit depends on it. A
  socket that does not ask is unchanged. 50 s stays under the 60 s idle timeout of
  a default nginx in front of a self-hosted server. On a server that
  supports this, the phone sends no ping of its own (in either mode) and
  reconnects after `2 * interval + 10 s` without an inbound text frame,
  checked on a `delay` timer and on every wake through
  `RemoteMessagingService.startIfEligible`; never replace that timer with an
  alarm or a wakelock. After 60 s without peers the phone closes its
  `/v1/live` typing socket, and reopens it at once when a peer connects.
  The peer rule relies on Android having no typing display or origin of its
  own; revisit it if that changes. The keepalive wakeups were measured on
  one Pixel 7 on 2026-11-16 (1,956 Wi-Fi wakeups in 24 h, median 16.6 s
  apart, from two sockets). The effect of the change on a device is not
  established. See
  [socket session](../services/server/src/api.rs) (`ws_session_inner`,
  `KeepaliveMode`), [presence](../services/server/src/presence.rs)
  (`peer_connected`), and
  [socket service](../apps/android/app/src/main/java/dev/peppy/mobile/RemoteMessagingService.kt).
- Encrypted media is published with an atomic no-replace rename first;
  SELinux denies `hard_link` for app data on current Android, so the link
  path is a fallback, not the primary. See
  [crypto filesystem](../crates/crypto/src/filesystem.rs).
- After a prior link, only the durable explicit owner-unlink completion
  (`gateway_record_rcs_explicit_unlink_completed`) restores carrier authority.
  Observed `Unlinked`, `SignedOut`, and `NeedsRelink` invalidate send mappings
  and grant no carrier fallback. See [native RCS binding](../crates/mobile-bindings/src/rcs_native.rs).
- Typing sharing gates only the user's vault-device-origin frames; it does not
  gate Google-contact display frames. After the off transition commits, it seals
  no typing frame. See [typing admission](../crates/client-core/src/ephemeral_v2.rs).
- Typing seal and receive share one eligibility check (`typing_eligible` in
  [ephemeral_v2.rs](../crates/client-core/src/ephemeral_v2.rs)). A device that
  holds the group mapping requires it to be Live and owned by that gateway; any
  other device requires the gateway's published eligibility.
- Typing frames share the server's 120-frames-per-minute limit per device on
  `/v1/live`. The sender's per-generation sum is 119: 50 starts and stops, 40
  acks, 20 challenges, 6 re-sends, and 3 phone membership challenges. The
  re-send budget constant and the test that sums the budgets live in
  [ephemeral_v2_control.rs](../crates/client-core/src/ephemeral_v2_control.rs).
  Any new frame source on `/v1/live` must be added to that sum. Re-enabling
  resets the budgets, so several re-enables in one minute can exceed the limit;
  this is a known gap.
- Receiver admission (session confirmation, sequence floor, lease) must not be
  loosened to recover lost first frames. The sender re-sends its active starts
  after a challenge for that case.
- Google conversation scans report incomplete when records lack IDs or contain
  conflicting duplicates. See [conversation scans](../apps/android/googlemessages/gmlink/conversations.go).

## iOS limits

- This build has no carrier executor or notification listener and reports carrier
  messaging unavailable; it never calls `begin_send_attempt` on iOS. Foreground sync is bounded and
  cancelled on leaving foreground. Contacts may also use explicitly scheduled,
  bounded background passes with expiration cancellation and durable progress;
  do not introduce a long-lived background WebSocket. Background execution is
  discretionary and must not promise immediate remote edits. See
  [iOS behavior](apps/ios.md) and
  [telephony eligibility](../apps/ios/PeppyNative/TelephonyEligibility.swift).
- A host Swift package build is not evidence of an iOS SDK build, carrier
  eligibility, or carrier capability.
- Xcode 27 replaces `$DEVELOPER_DIR/Applications/Simulator.app` with
  `$DEVELOPER_DIR/../Applications/DeviceHub.app`; missing Simulator.app alone
  does not mean Xcode is incomplete. See [iOS helper](../infra/dev/ios.sh).
- Rust's Intel iOS Simulator target is `x86_64-apple-ios` (`target_env="sim"`);
  only the ARM64 simulator target uses the `-sim` suffix: `aarch64-apple-ios-sim`.

## Mobile gateway parity

- Android and iOS own native enrollment and pairing UI; hosted billing opens
  Peppy's website. Passphrase entry and generation stay native. Follow the
  [mobile style guide](mobile-style-guide.md) for shared generated tokens and copy.
- Rust owns shared mobile domain and policy. Generate bindings, tokens, and copy
  from their shared sources rather than duplicating platform models or catalogs.
- When an affected mobile feature changes, update and test both native hosts and
  shared contracts, stating explicit capability gates for exceptions. Native hosts
  own OS facts and effects; do not make meaningless edits to unrelated surfaces.

## Contacts

- Each phone owns its OS address book. Other vault devices request changes;
  they do not directly replace another phone's book. Source identity checks
  enforce protocol consistency, not cryptographic isolation between passphrase
  holders. The vault's equal-authority trust model still applies.
- Rust owns contact state, scan checkpoints, revisions, source mappings, edit
  ledgers and photo references. Native hosts own provider access, scheduling,
  permission checks and OS effects. Provider IDs and provenance stay local and
  do not enter shared contact projections. Capture requires unlocked active-epoch
  keys; contacts have no plaintext locked backlog, so providers retry after unlock.
  See [contact core](../crates/client-core/src/contacts.rs).
- Snapshot or historical edit requests never authorize OS writes. A durable
  one-use permit precedes each write; interrupted writes require reconciliation,
  never blind retry. An ambiguous create must not create a duplicate.
- Partial scans, limited contact access, permission revocation and unavailable
  providers never imply contact deletion. Require authoritative complete scope
  at the current book generation, fence revisions changed since scan start,
  and apply the deletion policy before publishing removals. Expired or cancelled
  background scans preserve progress without authorizing deletion.
- A re-enrolled phone's own earlier book is retired by core, without the
  deletion policy's approval, once the inherited book's takeover scan
  completes. It is then terminal on every device and never regains contacts.
  See [contact book supersession](../crates/client-core/src/contact_book_supersession.rs).
- A re-enrolled phone has no source mapping for the book it inherits, so it
  recognises its predecessor's contacts by content. While the takeover is open,
  an observed provider contact adopts the identity of the matching predecessor
  contact. The first complete authoritative scan then removes each predecessor
  copy that an observed contact covers and links it to that contact, without
  the deletion policy's approval: nothing the phone holds disappears, and the
  linked copy is never offered for restore. A copy with content the phone
  lacks is not merged and follows the deletion policy. Adoption keeps the
  predecessor's identity; the merge keeps the identity the phone already maps.
  See [contact takeover](../crates/client-core/src/contact_takeover.rs).
- Contact photo objects are private encrypted attachments. Retain restore data
  and referenced photos for their promised lifetime; a timer alone does not
  establish that every replay or restore reference has been released.
- Compaction must preserve semantic state under delayed and multiwriter updates.
  A grouping key or newest server cursor is not sufficient deletion authority.
  Changing the retained snapshot set must force an affected import to restart;
  it must not silently merge stale non-owner contact caches into a restored book.
- Authoritative compaction imports retain the visible view until authenticated
  promotion. Partial import, reopen, or authentication failure must not clear it;
  legacy snapshots without a compaction generation merge rather than remove
  contacts. See [projection tests](../crates/client-core/tests/snapshot_projection.rs).

## Desktop native boundary

- A missing protected database key must fail closed when the local database
  already exists; never reset or replace that database. Database keys are bound
  to a vault/device identity and generated only for an absent database. See
  [credential handling](../apps/desktop/src-tauri/src/credentials.rs).
- Desktop secure storage fails closed when unavailable. The bundled macOS
  secure-store record preserves compatible legacy entries and rejects malformed
  records or conflicting database keys rather than replacing them. See
  [secure store](../apps/desktop/src-tauri/src/secure_store.rs).
- Keep passphrases in reviewed native secure controls, outside the webview,
  Tauri IPC, and process argv. The desktop dialog implementation covers macOS,
  Windows, and Linux native paths. See
  [native dialogs](../apps/desktop/src-tauri/src/dialogs.rs).
- Windows uses a nonpersisting native CredUI prompt. Linux tries `zenity`, then
  `kdialog`, through `Command` without a shell; absent helpers fail closed with
  no webview fallback.
- Native floating-head click-through needs real input-region/focus evidence;
  CSS rounding or webview hit testing does not establish it. Preserve a usable
  main-window/composer fallback. The head typing pill needs the same native
  runtime evidence; none is recorded for macOS or Windows.

## Browser runtime boundary

- The browser host requires SharedWorker, WebAssembly, IndexedDB, Web Locks,
  and same-origin HTTPS. It is not a native capability fallback. See
  [web host](apps/web.md).
- Worker ownership uses an exclusive, non-stealable Web Lock. An older or
  suspended worker retains ownership; uncertain teardown keeps the lock until
  worker termination. Do not start a competing sender to recover. See
  [ownership](../packages/browser-runtime/src/owner.ts).
- Mutation acknowledgement requires an encrypted IndexedDB checkpoint commit,
  including handled Rust rejections that changed state. Checkpoint/core failures
  poison the session and block queued work; recover a fresh worker from the last
  committed generation without automatically retrying the mutation. Missing or
  malformed data in an existing checkpoint does not authorize resetting the
  vault. Browser storage retention remains platform-dependent. See
  [checkpoint contract](packages/browser-runtime.md#checkpoints).
- Checkpoints contain SQLCipher state, referenced attachment ciphertext and
  opaque wrapped identity, not plaintext SQLite or live journals. Rust
  authenticates restored data; capture checks are not authentication. Lazy
  attachment hydration must use the matching committed generation. See
  [filesystem adapter](../packages/browser-runtime/src/filesystem.ts).
- Renderer RPC exposes an explicit DTO command allowlist, not generic Rust
  dispatch or worker transport credentials. Approved secret inputs can cross
  private worker RPC; same-origin JavaScript can access browser secret forms.
  Do not describe this as the native secure-control boundary. See
  [worker host](../packages/browser-runtime/src/host.ts).
- Typing core commands (`_worker_typing_*`) run on the serialized read path
  (`session.query`), which does not checkpoint. They must stay read-only on
  SQLite. The typing trust context (roster, gateway, per-conversation target) is
  derived in Rust from the verified server context (`_worker_apply_server_context`).
  The worker passes none, and no renderer-reachable command can set it. See
  [typing controller](packages/browser-runtime.md#typing-controller).

## Workspace and evidence boundaries

- The root Rust workspace excludes `apps/desktop/src-tauri`; treat its build
  and dependency graph as separate. See [root Cargo workspace](../Cargo.toml).
- Contract coverage and integration fixtures are documented in
  [CONTRIBUTING.md](../CONTRIBUTING.md): generated contracts do not cover every
  REST adapter, and database/S3 integration fixtures are fail-fast and distinct
  from persistent development volumes.
- Keep simulator, native-build, real-carrier, store-distributable, and
  production-readiness evidence separate. Android carrier and iOS capability
  claims require the applicable evidence, not a fixture or host build.

## Rust build outputs and verification

- Reuse each checkout's own default `target/` for the root workspace and for
  `apps/desktop/src-tauri`; these are independent manifests with independent
  outputs. Lane scripts that set an established target directory default remain
  supported. Do not set per-task or per-command `CARGO_TARGET_DIR` values, and do
  not create disposable checkout copies or other per-task or per-command target
  trees. Verify in the working checkout or an existing linked worktree. Do not
  create another artifact tree to get around a build lock; wait for the lock
  holder or coordinate with it.
- Keep `incremental = false` and `debug = "line-tables-only"` in the `[profile.dev]`
  of both manifests. Do not override them through `RUSTFLAGS`, `CARGO_INCREMENTAL`,
  or other environment variables in routine commands. A debugger session that
  needs full debug information may use a deliberate override, and it must
  restore the defaults afterward. Keep distinct lanes for toolchains and target
  triples that cannot share outputs (for example `wasm32-unknown-emscripten`,
  Android, iOS, and release bundles), and do not merge them into host lanes.
- Before committing or pushing, run focused tests, lint, formatting, and
  contract checks for the affected code. Include relevant regression, security,
  and integration tests. Reuse fresh passing results for unchanged code.
  Use `cargo test -p <package> --lib` or `--test <name>` and
  `cargo clippy -p <package> --all-targets`. For desktop Rust, specify
  `--manifest-path apps/desktop/src-tauri/Cargo.toml`.
- Leave full workspace, desktop, and cross-platform suites to PR CI by default.
  Run broader checks locally when explicitly requested, when investigating a
  failure, when changing foundational shared behavior, or when CI does not
  cover the affected paths.
- Worker sessions run focused checks only. The coordinating session chooses
  local coverage and monitors CI after pushing. Confirm the applicable jobs
  ran or reused valid results, and resolve failures caused by the change
  before declaring the PR ready to merge.
- Before a large build (a workspace gate, a release bundle, or the first build after
  a profile change), measure the target directory and free space with `du -sk`
  and `df -h`. If free space is insufficient for the planned command, stop and
  report the numbers instead of building until the disk fills.
- Remove generated output only after every build writer for that checkout has
  stopped. Prefer named obsolete generated outputs over whole target trees. For
  host debug output, use `cargo clean --profile dev --manifest-path <manifest>`;
  for a cross-target lane, use `cargo clean --manifest-path <manifest> --target
  <triple> --profile dev`. Keep release outputs and release bundles. Remove a whole
  `target/` directory only for an obsolete disposable checkout whose contents you
  have verified as generated. Never remove source or user data. Record the size
  before and after. Do not forge `CACHEDIR.TAG` files to get past Cargo's safety
  checks; if Cargo refuses to clean a directory, report it and leave the output in
  place. Cargo's global cache cleanup does not cover `target/`.
- No disk quota or size budget is installed. Do not state a hard upper bound. A
  profile change does not delete old artifacts; expect one rebuild and no
  automatic shrink.

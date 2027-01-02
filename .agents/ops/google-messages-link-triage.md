# Google Messages link (RCS) field notes

Notes for debugging RCS through the Google Messages link on an Android gateway phone: a message that will not send, a message that appears twice, or one that never arrives. They record what is not visible from the code alone. For the build layout and credential rules see [Android app guidance](../apps/android.md#google-messages-link-github-release-apk); for carrier SMS/MMS failures and how to reach the phone see [SMS/MMS send-failure triage](sms-mms-send-triage.md). The ground rules there apply here too: never resend, never project message bodies, keep pulled logs in `.opencode/sessions/<task>/`.

## Two sources deliver every RCS message

Google Messages copies each RCS message, incoming and outgoing, into the phone's MMS provider. On a linked phone Peppy can therefore learn of one RCS message twice:

- from the link (libgm), as a record with Google's message ID, stored with transport `Rcs`;
- from the provider capture, as an MMS-shaped row, stored with transport `Mms`.

Most RCS bugs in this area come from the two sources disagreeing or from code treating the provider copy as carrier history.

### What the provider rows look like

Observed with `content query` on the evidence device. Query IDs, dates, boxes, and address types only.

| Row | `restricted` | `text_only` | `tr_id` | Addresses |
| --- | --- | --- | --- | --- |
| Mirrored RCS text | 1 | 1 | `proto:<base64>`; protobuf path 1 → {1: `com.google.android.apps.messaging.`, 2 → 2 → 5: 24-character ID starting `Mx`} | Incoming: participant twice (types 130 and 137) and the phone's own E.164 number (151). Outgoing: own number (137), participant (151). |
| Genuine carrier MMS | 0 | 0 | Also `proto:<base64>` with the same package string, but the ID sits at path 1 → 2 → 3 → 1 | As sent by the carrier |
| Peppy carrier MMS | not observed | not observed | `peppy-<command UUID>` according to `mms.rs`; no such row was seen in the provider | not observed |

The mirrored RCS **group** text row differs from the one-to-one row above. Observed on 2026-12-03 (see [the dated entry](#observed-on-2026-12-03-on-one-pixel-7-running-0590-play)): `restricted` is 0, `text_only` is 1, and `tr_id` is `proto:<base64>` of 382 bytes. The ID sits at the same path as in one-to-one rows (1 → 2 → 2 → 5), but it is 36 characters long, not 24. A sibling message sits at 1 → 2 → 2 → 2 with three fields: 36 characters, 8 bytes, and 110 characters. The addresses are one type-130 row per other member (eleven on that thread), the sender again as type 137, and the phone's own number as type 151. Across the whole provider there are 8,412 MMS rows; 957 have a `tr_id` over 256 bytes, and the longest is 482 bytes. Group rows were unrestricted on that Play build, where `READ_RESTRICTED_MESSAGES` is `ignore`, so the capture can read them. One-to-one mirrored rows (`restricted` 1) stay invisible to it there.

- A `proto:` prefix and the Google package string do not identify a mirrored RCS row. Only the inner path does. `rcs_mirror::mirrored_message_id` reads the RCS path and returns `None` for the carrier shape; keep it that way.
- A thread on the phone holds SMS rows, real MMS rows, and mirrored RCS rows for the same contact. One provider thread maps to one Peppy conversation (`mms_thread_conversations`), so no stored-data merge is needed to put them together.
- Reading restricted rows needs `READ_RESTRICTED_MESSAGES`. `SmsCaptureWork` never passes `restricted=true`, so SMS rows are always provider-owned.

## Rules that follow

- **Do not decide identity or routing from stored message history.** Mirrored rows are captured MMS that name the chat participant and the phone's own number. A history scan sees them as "an MMS involving this contact" and concludes the contact is uncertain or has two threads. Two shipped bugs had this cause: a send refused forever with `peppy_conversation_uncertain` (222), and every mirrored row captured as a duplicate. Use the number index (`addresses`, read through `rcs_mapping::indexed_conversation`), the proven mapping, and group rosters. A captured MMS never writes the number index, and a group never holds an index entry (`index_address`).
- **Bootstrap resolution and receive verification allow one national-anchoring exception (`resolve_identity_conversation`).** An `Unanchored` thread (where `addresses` holds an inferred E.164 alias and no non-MMS message names the `+` number) resolves as one-to-one only when all six conditions hold:
  1. the identity is canonical E.164 (not `raw:`);
  2. `rcs_target::resolved_region` returns one unique contact-book region;
  3. `conversation_counterpart_region:<id>` equals that region (absent, `""`, and `"*"` refuse);
  4. `conversation_exclusively_matches_participant` passes for that region;
  5. at least one non-MMS message in the thread names the number in national form (`indexed_thread` reports `Unanchored { national_sms }`); and
  6. at verify time, `observation.identity_region` equals that region and the verified own E.164 number re-canonicalizes from national form back to itself under that region.

  The two send-path `indexed_thread` callers keep requiring `IndexedThread::OneToOne`.
- **Link ownership of a chat is not delivery of a message.** The provider-row router (`route_rcs_provider_row_result`) returning `DetectorRecorded` makes the capture skip the row for good. Review found that nothing re-offers a skipped row and that detectors do not drive recovery. Skip a row only when Peppy already holds that message. Skipping on ownership alone turns a duplicate into a missing message whenever the link misses an event.
- **Match the two copies only through `rcs_mirror`.** IDs are scoped to one Peppy conversation and one source (`link` or `capture`), matched across sources only, and only for text. Each source records every ID it sees before any lookup, under its own identity for the message, so an ID reported for two messages becomes untrusted for both sources. Any attachment on either copy keeps both: the copies can hold different media. Removing any of these scopes reintroduces a wrong merge that review found.
- **The core cannot delete or retract a message.** A duplicate that is already stored stays, and a late second copy cannot be merged afterwards. Prevent duplicates at ingest; do not plan on cleanup.
- **A link identity with no message is deliberate.** When the capture already holds a text, the link records `rcs_message_identities.message_id = NULL`. Go reports a delivery status inside each record, and the binding applies it right after the record. A rejected status makes history recovery abort the page (`RcsReceiveCoordinator.ingestAborts`), and every retry repeats it. Any new "duplicate" outcome must leave its status applicable or explicitly ignored.
- **Stamp link-received one-to-one messages with the proven participant.** A reply takes its recipients from the newest message in the conversation, so an RCS message stored without the counterpart's address breaks the next reply.
- **Compare the phone's own number exactly when a match withholds a row.** `conversation_match::confirmed_own_address` also accepts a number that only ends like the own number. That is acceptable for reply recipients and wrong for proof matching: it let a group row pass as a one-to-one mirror.
- **Composed text is `Sms` for one recipient whatever the thread last carried** (`compose_transport`). The gateway picks RCS or carrier at send time. Before this rule, a text reply in a thread whose newest message was a mirrored row was queued as MMS and then fit neither the text nor the media send path.
- **Place a mirrored group row by roster, not by provider thread.** When a row has a mirror id, and its addresses minus the vault's own numbers name two or more participants that equal exactly one receivable group's roster, the capture stores the row in that group's conversation (`mms.rs`, new-acquisition path of `begin`). The roster match places the row only. A thread that is already mapped keeps its mapping, and an unmapped thread is linked to the row's conversation as before. Zero or several matches use the previous resolution: the thread's mapping if it has one, then participants, then a new conversation. For a one-to-one carrier row, the existing counterpart override (the number index) still takes precedence over the thread mapping. Otherwise a non-mirrored row resolves through its thread first.
- **A row rejected by input normalization must not bind its thread.** A row reduced to `provider metadata unavailable` names no participants. If its unmapped thread were bound to the fresh conversation the capture gives that row, every later row in the thread would land in an empty conversation. The capture now leaves such a thread unmapped. Before this change, the evidence phone's group thread was bound this way, because every row in it exceeded the old 256-byte bound (`MAX_PROVIDER_ID_BYTES`).
- **The MMS transaction id has its own bound.** `MAX_MMS_TRANSACTION_ID_BYTES` is 1024 bytes, and `normalize_pending_input` checks the transaction id against it. The id is local-only. The synced `provider_message_id` is a SHA-256 over a source identity that includes the transaction id; the transaction id is not hashed on its own.
- **A linked group is addressed by its roster.** A composer reply uses the synced roster and the member revision the user saw. A draft whose recipients differ from the roster is refused before it is saved: a reply gets the members-changed review, and a new message keeps `invalid-recipient`. A new message first matches by message history. Only when no history matches does it match a linked group by its exact roster, including a group with no messages yet; when several groups share that roster, the smallest conversation ID wins.
- **Only the link owner sends into a linked group.** The owner is the gateway that holds the local group mapping. Without a mapping, it is the writer of the synced link. If the two disagree, the owner is unknown, and sends are refused or held until the disagreement is reconciled. The composer refuses a send routed to another phone with `group-route-not-owner`, and the local queue repeats the check. On the gateway, `link_held_elsewhere` is the one authority check: when the synced link is active and this gateway did not write it, or holds no mapping, carrier sends into the conversation are held, including a former owner's intentional-unlink exception. Native group sends get no permit and are not listed, group media is not listed or materialized, and media upload authorization is held (`GROUP_LINK_HELD_REASON`, which the Android media coordinator treats like a phone-rule hold). An upload authorized before ownership moved is not recalled. Native group reactions get no begin permit (checked on the conversation of the local message identity that supplies the Google target), so a reaction that passed the other begin checks stays pending on that phone until it expires. The typing frame handler drops a vault device's `GatewayIntent` for the group; inbound Google typing and receive are unchanged. These checks apply once the gateway has replayed the new owner's link; a permit already issued or a typing action already admitted is not recalled. A synced link in any state but unlinked gives no create permit. On a gateway that still holds a withdrawn or unlinked mapping while another gateway's link is active, the composer and the local queue treat the owner as unknown and refuse every route.
- **Only the writer, or a fresh link, changes an active link.** A gateway claims link authority only when it newly links a group, never during periodic reconciliation. An active synced link changes only through its writer while that writer still holds the mapping. A gateway without a mapping never changes the synced link state, whatever the state: it may publish only create-state changes, so a withdrawal survives a restore. A former owner's mapping stays dormant while another gateway's link is active: snapshot discovery and send-time reproof leave its roster, state and proof unchanged (the receive path can still pause it for safety). A gateway that lost its mapping re-links only when discovery finds an exact roster match for the intended conversation, that conversation wins discovery's activity and ID tie-break, and no incompatible local mapping, owner claim or active create stands in the way. Pending commands, reactions and typing stay on the phone they were routed to, with no automatic reroute or successor; a held command can be cancelled through the existing cancellation flow. The advisory eligibility list can still route new ones to a former owner, which then holds or drops them.
- **A new split send is never planned into an active linked group,** because a split cannot carry the group's member revision. Split plans accepted earlier are immutable and are not revalidated.

## Sending while linked

- With the link on, a carrier send to an unmapped one-to-one conversation is blocked until a carrier-only proof exists for it (`rcs_send::carrier_admission_unmapped`). Only the native text send flow makes proofs, by classifying the number as having no RCS chat.
- A proof is valid for 30 seconds and only against the current link context. The next native attempt in the same batch advances the context and stales it. `RcsNativeSendWork` therefore ends the batch after a carrier-only result (`carrierHandoffRequested`) and the gateway pass sends one carrier message. For a one-to-one proof, expect one carrier message per pass. Group texts follow a different rule (next bullet).
- A text to a group that Google answered `not_rcs` for is sent as carrier MMS after a route-only step. Core lists such commands as probes for the SIM the phone currently routes SMS on, one per conversation, oldest first, with no limit. A group command on another SIM is neither listed nor counted, and with no current route nothing is listed. Core is asked only when a pending command is an MMS to two or more recipients. The native send batch runs the route-only step for one probe last; core confirms in one transaction that the step made it admissible, and only then does the phone request an urgent gateway pass.
- The step's prepare needs a complete conversation index for the current generation and stream, current settings, and exactly one usable RCS-enabled SIM. Go refuses it otherwise, with a reason such as `index_incomplete`, `settings_stale` or `sim_unavailable`. One successful route refresh can make several otherwise eligible groups on that SIM admissible, because route currency is kept per SIM.
- Each command starts with three probe credits. The budget is held in memory by each service instance, so a service restart gives every command three credits again. A command with no credit left regains one after a proof-blocked dispatch, but not sooner than ten minutes after its last probe. If every handoff misses the 30 second window, real proof-blocked dispatches can therefore fund one more probe every ten minutes: the retries are rate-bounded, not lifetime-bounded. The window can also be missed when a gateway pass is already running.
- The first message to a new group waits for the index rescan that follows the create. A pending group text on the current SIM that passes every other probe check, but whose create state is none or linked (not `not_rcs`), is never listed and is counted as `send_pending/group_unproven` (404). A carrier message held more than six hours is failed before submission when its permit is requested. That guard runs only after admission passes, so a command that never reaches a permit, or always misses route freshness, can stay pending beyond six hours; no timer expires it. The six hours run from when this phone first stored the command, under metadata key `carrier_gateway_receipt_at_ms_v1/<command ID>`; that key is written once and survives later status changes. A command stored before the key existed falls back to this phone's `persisted_gateway` ("received by phone") status time, while that status still holds. With neither, the guard does not apply.
- A one-recipient message that is not plain text (attachment or subject) and has no live mapping is listed as a text candidate for the route decision only (`unattempted_route_probe_message`). It can never be sent as text: prepare and admission still use the strict text loader.
- `verifySendMapping` is called by both the text and the media coordinator. Its loader must accept any unattempted command (`pending_command_message`). A text-only loader there strands every picture to a mapped chat behind a live mapping, where the carrier is blocked as well.
- The send needs a complete conversation index, and prepares are refused while a scan runs (124). A full scan took about 45 seconds and 46 requests on the evidence device on 2026-11-11, and about 70 seconds and 24 requests on 2026-11-14. Do not add callers that rescan on every readiness pass. See [Conversation index revalidation](#conversation-index-revalidation).
- A carrier-only proof is decided from the index alone. Only an RCS send fetches its target conversation again before committing (`BindNativeRcsTarget`, `CommitNativeRcs`). An index that is wrong about a chat being absent or unsupported therefore produces an SMS, not a refusal.
- A subject-only MMS to a number that has an RCS chat has no send path. It is neither text nor media, and the live mapping blocks the carrier.
- The route-only observation before classification records `211` (`mapping_refusal/google_conversation_ambiguous`). It appears on both successful and failed sends, so it does not by itself prove that the phone accepted its SIM or settings route.
- One chat in the link index that cannot be classified blocks SMS fallback (`0 if has_unknown`). Provably non-phone active one-to-one RCS chats do not block it: they are classified as `Unsupported` when their `IdentifierType` is a known non-phone type (`BOT`, `PENPAL_BOT`, `EMAIL`, `ALPHA_SHORT_*`, etc.) and none of their raw, canonical, or formatted addresses is phone-shaped or a valid E.164 number. Any phone-shaped numeric RCS peer or malformed phone string stays unknown (ordinary SMS short codes are already `Unsupported` by conversation type).
- A live routing-relevant conversation update emits `conversation/updated` (36) when any candidate field changes other than `LastMessageMS`. That wakes pending sends without rescanning the index. `BlockedSendRetry` retries a blocked send on a bounded `15s → 30s → 60s → 120s` schedule, logged as `363` (`readiness/retry_timer`). `nativeRcsSendWork` starts before the periodic background receive-bootstrap, so a send does not wait for it.
- A proof-only send wake, one where no command progressed, still starts the native text send worker on every pass. It is deliberately not gated: a dropped wake can delay a refused text until the 15 to 120 second `BlockedSendRetry` timer, and a refusal for one command would suppress the wake for another. Each such wake is visible as `send_work/wake` (reason 200) in the trace and in the rollup's gm_link counts. Duplicate-active outbound media restarts media send discovery only and enqueues no gateway pass; a real settlement still runs the full status change. A media-receive mark wakes the receive worker only when core reports that it wrote the state and enqueued a checkpoint. The owner accepted these gates on 2026-12-01. The effect on a device is not established.

## Reactions

Native RCS reactions are always on. The phone advertises support (`publishReactionCapability`) while the link is linked and running, and runs reaction jobs whenever native RCS is enabled. The phone publishes on every status change, and core skips an unchanged value per key epoch, so a new epoch is advertised again. A desktop shows "Update Peppy on your phone to react in this chat." for an eligible RCS chat whose phone has no capability record for the active epoch, which means a build older than the reactions feature. A phone on the earlier dark-launch build published `supported: false`, so its chats show no control until it updates. Without an active epoch, desktops report no reaction support rather than the update prompt.

- `SendReaction` is the libgm call the reaction feature added to `allowedLibgmCalls` (`gmlink/source_test.go`). Group member changes added two more, `AddParticipantToRCSGroup` and `RemoveParticipantFromRCSGroup`; see [group member changes](#group-member-changes). Do not allowlist another call to work around a reaction or group problem.
- The send mirrors the text send: `PrepareReaction` makes no request; `CommitPreparedReaction` consumes the ticket, re-validates it after the conversation lookup and again at transport admission, then calls `SendReaction` once. A transport error, a nil response or `success: false` is `outcome_unknown` and is never retried. The SIM payload comes from the conversation's `DefaultOutgoingID`, as for text.
- Core grants one attempt per request (`begin_reaction_attempt`); an attempt left unfinished becomes unknown. Requests learned from a snapshot or restore, from a retired key epoch, or older than ten minutes plus skew are never attempted. Requests are sealed only for a phone that advertised support, so an older phone sees them only as unknown events.
- The Google message ID comes from `rcs_message_identities` by Peppy message ID. A message with no identity row, or with any `rcs_mirror_ids` entry marked conflicted, is refused as `message_unavailable`.
- Received reactions ride on the projected record's `reactions` field. A set that breaks the limits (32 reactions, 100 actors, 32-byte emoji, the shared emoji contract in `packages/contracts/fixtures/reaction-emoji.json`) is omitted whole, with diagnostic 287; the rest of the record, including group sender facts, is unchanged. Google sends most emoji, including 🙏 and anything from the picker, as `CUSTOM` with Unicode set; those are kept.
- Reaction diagnostics are 287 (`receive/reaction_projection_unverified`) and 288 to 306 (`reaction/*`); none carries an emoji or message text.

What is not established: whether a reaction change on an existing message reaches the link as an update event, whether the receive sweep recovers one missed during a reopen (a reaction does not move a chat's last activity, so the memo can skip it, like a status change), and whether Google accepts the message ID for add, switch and remove on both received and sent messages. Start here when a reaction is missing, stuck as sending, or refused as `message_unavailable`.

## Group member changes

Adding or removing one member of a live RCS group is a request to the gateway phone that owns the group's link mapping. The phone makes the libgm call, and Peppy's roster follows only when a group snapshot is ingested.

The link calls two libgm RPCs, `AddParticipantToRCSGroup` and `RemoveParticipantFromRCSGroup`. The owner approved adding them to `allowedLibgmCalls` (`gmlink/source_test.go`) on 2026-12-08. Their code is backported from upstream commit `fd59202d5b5c`, which is newer than the pinned `v0.2611.0`. It is added as new files in `upstream-safety.patch` (`pkg/libgm/gmproto/rcsgroup.proto`, `rcsgroup.pb.go`, `pkg/libgm/rcsgroup.go`, `rcsgroup_test.go`), so the pin does not move. `LeaveRCSGroup` stays forbidden (`forbiddenRPCNames`).

- **One attempt.** The gateway runs a request once (`begin_group_member_change_attempt`). A snapshot-learned, retired-epoch or expired request never authorizes an attempt, and nothing retries an attempt that did not finish. An attempt cut off by a restart settles as `unknown` at the next start.
- **Roster.** A result never writes the roster. Membership changes only through the ordinary group snapshot ingest.
- **Status mapping.** Prepare sends no Google call. `prepared` continues. `busy` refuses as `busy`. `members_changed`, `already_member` and `not_member` refuse with their own reasons. Any other reply, including `invalid_request` and `rejected`, refuses as `rejected`. Commit: `done` is `done`. `not_done` (Google `FAILURE`, add only) and `rejected` are `not_done`. `expired` is `not_done` with `expired`. `outcome_unknown`, an RPC error, a nil reply, the 20-second timeout, or an exception after the call was entered are `unknown`.
- **Fence.** A `done`, `unknown` or `commit_failed` outcome fences its group. While it is fenced, another member change returns `busy`, and sends to that group (native text, native media, and MMS to a mapped group) are held, not sent. A `not_done` outcome leaves no fence. The fence clears when a full index refresh that began after the attempt returns `scanned`, its snapshot is ingested, and that snapshot still proves the group, or the group is no longer Live. An attempt that a dead process left unfinished fences its group until the next process starts. That start settles it as unknown, and a later full refresh releases it.
- **Capability.** The gateway publishes `supported` per key epoch, only on a receive run whose own index read succeeded, with the link linked and running on the real engine. It withdraws the value when that run fails or stops. Requesters show member controls only for `canChangeMembers`.
- **When a group stays held.** The codes carry no conversation or request ID, so read the sequence. A commit (430 to 435) with no 440 (`fences_released`) after it means no full scan has released the fence yet. Then check:
  1. `LINK_READINESS` (event 34) records after the commit. A full scan has `INDEX_OUTCOME` 3 (`scanned`). `reused` (1) and `adopted` (2) never release.
  2. 438 (`refresh_marker_failed`) or 439 (`release_failed`): the core refused the refresh marker or the release.
  3. 422 or 429 (`owner_not_current`, `owner_changed`): the link lease moved. Neither makes a commit.
  4. The group's mapping on the gateway. A group that is no longer Live releases on the next full scan.

What is not established: the real RPCs' status codes, timing, and the roster snapshot they leave behind. No member change has been made on a real account. As of 2026-12-08 nothing in this change has run on a phone or emulator, or against Google. Coverage is the core ledger tests, Go `go test` with fake RPCs (`group_members_test.go`), and Robolectric tests of the Android coordinator.

## Read status

Read status syncs in both directions for RCS chats while the link is linked. It uses the existing **Sync read status with phone** setting, which also needs SMS sync. The owner approved the `MarkRead` libgm call on 2026-12-15: one supported RCS conversation per call, and only after a fresh unread and latest-message check. The call is in `allowedLibgmCalls` (`gmlink/source_test.go`), `gmlink/read.go` is its only call site, and a source test enforces that. The method exists in the pinned libgm, so `upstream-safety.patch` does not change.

Outbound (Peppy to Google Messages): a user read of an incoming RCS message, or a user mark as read, queues a row in `rcs_read_effects` for its chat, tied to the Google chat, its Peppy lane conversation and the lane's ownership generation. A rule mark never queues one. The host calls `MarkConversationRead` with the Google IDs of the chat's newest message, and each attempt reserves the row with its own token. Opening the database finds reservations still held from an interrupted attempt and drops those reads. The codes are:

- `marked`: the `MarkRead` call returned success. The row is removed.
- `already_read`: Google already reports the chat as read. No call is made, and the row is removed.
- `not_latest`: the newest message in Google is not among the IDs Peppy sent, for example a newer capture-first copy, which never supplies an ID. No call is made, and the row is removed.
- `not_latest_from_me`: the newest message is a reply from this phone whose ID is not recorded yet. No call is made. The row stays and the attempt counts.
- `busy`: another link operation held the link, so no call was dispatched. The row stays, the attempt is returned, and the row moves behind other pending chats.
- `unavailable`: the link is not running, not current, or no longer owns the lane. The row stays, the attempt is returned, and the row moves behind other pending chats.
- `rejected`: the request, or the chat it names, is not an eligible RCS chat, or the ID does not match. The row is removed.
- `outcome_unknown`: the call was entered and then failed, or its reply could not be read, so `MarkRead` may have been sent. The row is removed and the read is never sent again; only a newer user read queues a new one.

Inbound (Google Messages to Peppy): the link records a chat that Google reports as read, RCS, active, with a latest message ID and no unread messages. When its latest time is newer than the last one reported or pending, the link emits `read/markers`. Each link event (`read/markers`, `conn/ready`, `conn/recovered`) makes the host run one core apply, even when the link has no markers, for at most five pages. The host reads a page of pending markers, which carries the link's owner generation, applies it in Rust core (`apply_rcs_read_markers`), and then confirms the accepted markers with that generation. The link answers a confirmation with a stale generation `unavailable` and moves nothing; a confirmation without a generation is `rejected`. Core keeps, per Google chat, the Peppy lane conversation, the ownership generation and one read-through watermark. A watermark is clean, queued or parked. A newer marker that arrives while the chat's lane is unusable parks that chat, even if it had been fully swept, and the sweep resumes once the lane is usable again. One apply call rechecks at most 20 parked chats, examines at most 100 queued chats and marks at most 100 messages. `more` is true only when the message budget was hit or another queued chat is waiting. A parked chat (temporarily unowned, or held elsewhere) resumes at the same watermark on a later link event. A marker for a chat with no usable lane is kept as an unclaimed entry (at most 256; the oldest is evicted). A parked entry, claimed or unclaimed, that is 24 hours old or more is deleted before any use: by a recheck, by ingest-time adoption, or by storing a new marker. Clean and queued entries do not expire. It is applied when the chat is claimed, to the messages that are ingested or swept later, and an unclaimed entry never keeps the sweep alive. A watermark whose lane or generation is obsolete is deleted. A gateway pass only continues a sweep that the previous run capped. A message that arrives later under an existing watermark is marked seen when it is stored.

Gates shared by both directions, checked before any core call: the toggle is on, SMS sync is on, `READ_SMS` is granted, and the link is current and running. Notification access and Android 9 are not required for RCS.

Outbound-only fences, checked per attempt: the chat's lane is owned by the link at the current ownership generation; Peppy shows nothing unseen in that chat; the chat's read position allows it (a newer message already seen in Peppy drops an older queued read). Go then makes its own fresh check before any call: the chat must still be unread in Google (otherwise `already_read`), and its newest message must be among the IDs Peppy recorded for the request (otherwise `not_latest` or `not_latest_from_me`).

Never done: no retry. A `busy` or `unavailable` attempt waits for a later trigger, and an unknown or interrupted attempt is not sent again; a batch stops on the first `busy`, `unavailable` or `outcome_unknown`. No polling, timers, alarms or wakelocks. A rule mark never triggers an outbound read. Turning the toggle on does not send reads made earlier (no outbound backfill). After the toggle is turned off and on, catch-up for already-read chats waits for the next link run.

Local tables: `rcs_read::initialize` creates `rcs_read_effects` and `rcs_read_watermarks`, with their small indexes, at open on every device, the same way as the mirror initializer described below. The schema version stays 70. The four read indexes on `messages` and `rcs_message_identities` are created only while Sync read status with phone is on: at open if it is already on, or when it is saved on. On a database with 200,000 messages and 200,000 identities, that build took about 1.2 s on a development Mac. It is a one-time cost on the gateway phone, and it has not been measured on a phone. Turning the toggle off clears both tables. A terminal link transition (signed out, needs relink, or unlinked) clears them too, in the same transaction as the mapping invalidation; a non-terminal change does not. A database trigger, `rcs_read_retire_on_disable`, does the same for an older build's opt-out, so that build clears them too. The trigger references `gateway_settings.phone_read_enabled`, so a migration that drops or renames that column must drop the trigger first; SQLite refuses the change otherwise. Each row records the key epoch it was written under. Opening the database drops rows whose epoch differs from the active one, and drops every row while a restore guard is set. In this build, epoch activation, snapshot begin and restore also clear both tables.

Diagnostics are content-free and use kind `read`. Gateway phase 28 is `RCS_READS`, named in the export header as `gateway_phases=28:rcs_reads`, and its enqueue cause is `32:rcs_read` in `gateway_enqueue_causes`. The phase checks the same shared gate before any core call, and without an active link service the gate is closed, so it makes no core call and no wake.

| Code | Name | Meaning |
| --- | --- | --- |
| 466 | `marked` | The `MarkRead` call returned success. |
| 467 | `already_read` | Google reported the chat as read before any call; no call was made. |
| 468 | `not_latest` | The newest message in Google is not among the IDs Peppy sent; no call was made. |
| 469 | `not_latest_from_me` | The newest message in Google is this phone's own reply with no recorded ID yet; no call was made. |
| 470 | `busy` | Another link operation held the link, so no call was dispatched. |
| 471 | `unavailable` | The link could not start the read: it was not running, not current, or no longer owned the lane. Also recorded when an inbound marker page was not `ok`, and when an inbound marker run failed in the host. |
| 472 | `rejected` | Go rejected the request or chat: not an eligible RCS chat, or the ID does not match. Also recorded for a malformed inbound marker page; that page applies no markers. |
| 473 | `outcome_unknown` | The call was entered and then failed, or its reply could not be read, so `MarkRead` may have been sent. The read is not sent again. |
| 474 | `dropped` | Core dropped a queued read at begin: it was missing, expired, over the attempt limit, or its lane is no longer link-owned. |
| 475 | `markers` | The link emitted `read/markers`, so read markers are pending. |
| 476 | `markers_taken` | A marker run read a non-empty page of pending markers from the link. |
| 477 | `markers_applied` | A marker run's core apply marked at least one message. The marks may come from a stored watermark, not from that run's Go page. |

Known gaps and what has not been seen:

- Device behaviour is not verified. Read receipts, whether reactions, system notices or SMS fallbacks change `LatestMessageID`, and whether Google accepts the ID in `MarkRead` as a whole-chat mark have not been seen on a phone. The `not_latest` and `not_latest_from_me` counts are the first measure of the second point.
- Google's `MarkRead` waits for the phone, so a slow phone gives `outcome_unknown` although the mark probably landed. That attempt is terminal: the read is not sent again until the user reads a newer message in the chat.
- The first run after update catches up: unseen RCS messages in chats Google reports as read are marked seen, at most 100 per apply call and five apply calls per link event.
- Inbound assumes the conversation's last-message time equals its newest message's time, and that `Unread == false` is authoritative.
- A message Peppy sends may turn Google's `Unread` off, which marks older unseen RCS messages of that chat seen in Peppy.
- A chat left unread in Google by something Peppy never records is not cleared in Peppy.
- Capture-first copies (a provider copy stored before the link recorded the message's identity) stay on the existing MMS read path. They never supply an ID to an outbound permit, and a newer one makes the Go side answer `not_latest`. They create no RCS read effect and receive no inbound mark.
- A live remote read counts as a rule mark (no read receipt is queued) when its producer has a link-status projection or a published phone-rules capability. Any other producer counts as a user read. This is a documented heuristic: core has no complete registry of gateway phones.
- RCS-only users (SMS sync off) cannot enable the toggle.
- Existing users with the toggle on start sending read receipts after the update.
- An older build that begins a snapshot does not clear the read tables. This build clears them only at open, when the key epoch changed or a restore guard is set.
- An older build that unlinks and then relinks after a rollback, within 24 hours, does not clear the read tables, so retained state can survive that relink.
- The 256-entry cap on unclaimed markers can evict a retained marker before its chat is claimed; that chat then gets no inbound catch-up from it.

## Replies

A native RCS reply sends the Google ID of the message it quotes. Core resolves it when the send is admitted: the target's identity row must exist in the permit's Google conversation, with one row and no conflicted mirror entry. The commit JSON then carries `reply_to_google_message_id`, and Go sets the send's `Reply`. An unresolved target omits the key and records diagnostic 340 (metadata `rcs_native_reply_diagnostic_v1/<conversation>`). The send is never refused for it. Legacy and reaction tickets never carry a reply.

The ID rule is one rule on both sides: a Google message ID is non-empty, at most 512 bytes, valid UTF-8, and contains no control characters (Unicode Cc). Go applies it in `validGoogleMessageID`, and core applies it in `valid_google_message_id`.

Received replies arrive as `reply_to_google_message_id` on the record. Go drops an invalid value and emits 341 (`receive/reply_id_invalid`); the record still ingests. Core links the reply only when it inserts a new message, and only to a target identity in the same Google conversation that passes the ID rule. A duplicate keeps the reply it stored. An unresolved target leaves the reply unlinked and increments the metadata counter `rcs_reply_unresolved_count` (339). No diagnostic event is emitted yet, and nothing reads the counter.

A native reply whose stored target identity breaks the ID rule is unresolved like a missing one: the commit omits the key and records 340. A reaction to such a message is refused with `message_unavailable` before any attempt is recorded.

A reply sent over the carrier quotes the target's excerpt in the wire text only. Storage keeps the clean body. The phone reads that text with `carrier_send_body` before admission and refuses a permit whose body differs (FAILED_BEFORE_SUBMISSION). A reply sent unquoted (missing target, empty excerpt, or over the body limit) increments the metadata counter `rcs_carrier_reply_unquoted_count`. A quoted SMS records a fingerprint (SHA-256) of the exact text handed to the carrier, and its provider row matches only that fingerprint, so a quoted reply and a plain message with the same text each match their own row. A plain SMS matches its stored body. A quoted MMS writes no fingerprint and matches by transaction id. Diagnostics 339 and 340 are stored values. The Android registry lists them for when a reader exists.

Recovery walks each page newest first and ingests as it goes. A reply whose target is ingested later, on the same page or in a later walk, stays unlinked. Neither case is repaired yet (the receive sweep is unchanged).

What is not established: whether Google accepts `Reply` for a received, sent or group message (a real-phone check is needed), and how often a reply stays unlinked because its target is ingested later.

## Conversation index revalidation

libgm reopens its long-poll stream about every 16 minutes on the evidence device, and the safety patch retires the stream on every reopen, including a clean one. The link used to discard the index on each reopen and at ten minutes of age (`conversationIndexMaxAge`), then list every conversation again. It now keeps a copy of a complete index, the probe basis, and checks it against one page.

- `EnsureConversationIndex` fetches the first inbox page (25 conversations) and adopts the basis when every returned conversation matches it in the fields the index serves to the core (`conversationCandidateRecordFor`). The fresh records replace the kept ones for the returned IDs. Adoption emits 282; a difference or a request error emits 283 and runs the full scan.
- The basis is captured before the index is invalidated by a clean `StreamRetired`, by `ActiveSessionSet`, by settings that carry SIM cards, and by the ten-minute age limit. `ActiveSessionSet` and the settings follow every reopen as the answer to the link's own session request (`sessionEvidenceRequestLocked`), so they keep an existing basis. Dropping it there would stop every probe.
- Everything else drops the basis: `ContinuityLost`, a reopen more than 15 seconds after the retire (`conversationProbeMaxGap`), any conversation event, `PhoneNotResponding`, a temporary listen error, `NoDataReceived`, `StreamGap`, old or SIM-less settings, a failed health check, a new run, revoke, and the start of any full scan.
- `RefreshConversationIndex` always scans. Group creation uses it to see the new group.
- A full scan runs at least every two hours (`conversationFullScanMaxAge`). An adopted index does not reset that clock.
- A probe whose page matched but whose result could not be published, because the stream epoch moved during the request, returns the stale code and keeps the basis. The settings event that lands about two seconds after a reopen does this. The event's own `index/stale` starts the next readiness pass, which probes again.

When a probe misses, the link records why. One sub-reason is emitted before the existing `probe_missed` (283); code 390 follows it when it applies. All are `conversation_refresh` codes. They are diagnostic-only: they do not signal the link panel or the Android service, and they are not posted at all when recording is off. The basis rules above are unchanged; these codes only describe a miss. Rows 383 to 388 name the first failing row in page order.

| Code | Name | Meaning |
| --- | --- | --- |
| 381 | `probe_miss_load_failed` | The probe's page did not load. |
| 382 | `probe_miss_empty_page` | The page was empty while the basis held conversations. |
| 383 | `probe_miss_identified_missing` | A row with a conversation ID that the basis does not hold. |
| 384 | `probe_miss_identified_last_message` | The row differs only in its last-message time. |
| 385 | `probe_miss_identified_participants` | The participant list or member digest differs, with or without the time. |
| 386 | `probe_miss_identified_other` | Another served field differs. |
| 387 | `probe_miss_unidentified_missing` | A row without a conversation ID has no equal basis projection. |
| 388 | `probe_miss_unidentified_multiplicity` | A row without a conversation ID matches a basis projection that an earlier row already used. |
| 389 | `probe_miss_ceiling_expired` | The page matched, but the two-hour ceiling expired before the result was published. |
| 390 | `probe_dedup_would_match` | The page would match if exact duplicate rows without IDs were collapsed the way the full scan collapses them. It is emitted in addition to a miss. |
| 391 | `superseded_retry` | Immediately before the `index/stale` that Go emits itself after a refresh was superseded, either when its attempts ran out or when waiting for the events to apply failed. |

The order on a miss is fixed: one of 381 to 389, then 390 when it applies, then 283.

Full scans record `conversation_scan/identified` (411) and `unidentified` (412) as levels. The unidentified count follows exact duplicate collapse. The rollup sums these levels over its window. Divided by `conversation_refresh/refreshed` (162, the number of scans), each sum gives the average row count per scan, not a count of scans.

Observed on 2026-12-01 on one Pixel 7 running 0.56.2: 21 of 22 probes missed. After the basis had been cleared, the fallback full scan was refused for a stale epoch, so every reopen listed every conversation: about 100 list requests per hour, against 16 per hour in the 2026-11-16 measurement. The cause of the mismatch is not established. The strongest candidate from the code alone is exact duplicate rows without a conversation ID: the full scan collapses them, while the probe compares each row, so 390 is the code to read first.

What the probe cannot see: a change to a conversation outside the first inbox page that happened during a reopen and that Google did not redeliver. Such a record can be stale for up to two hours. While it is, a message to a chat that only just became RCS-capable can go out as SMS, outbound typing can use the chat's previous SIM (`typing.go` reads the cached `DefaultOutgoingID`), and group reconcile and eligibility for that chat can be late. The owner accepted this on 2026-11-15. A fresh fetch before a carrier-only decision would remove the SMS case and is not built.

## Receive sweep

After every readiness pass (so after every stream reopen, about every 16 minutes on the evidence device) `RcsReceiveCoordinator.resume` recovers history for the chats the link owns. It used to walk the same chats again each time: 1,607 message list requests in 3 hours 41 minutes on 2026-11-16, in bursts of 86 to 131 after each reopen. Two causes, both fixed:

- A walk ended only on the last page or on a page whose projected records were all below the floor (`watermark - 15 min`). Go reports `has_more` for every non-empty page and drops messages it does not project, so a chat with no projectable record near the top (carrier messages in a chat that Google also offers over RCS) was walked to the end of its history, or to the 32-page cap, where it wrote no state and repeated. A walk now also ends at the first page whose newest message of any kind is below the floor (`newest_ms` in the page JSON, computed over every message on the page).
- A completed recovery sets the watermark to the newest projected record, so a chat with any message since then is never idle. The coordinator now keeps an in-memory memo of each chat's index last-activity at its last completed sweep and skips a chat whose activity is unchanged.

Rules for the memo:

- It is skipped only when the stored activity equals the current one, the entry is under two hours old (`SWEEP_MEMO_MAX_AGE_MS`), and the chat has no resume hint and is not incomplete. Activity of zero or unknown is always swept.
- Only a completed walk that started at the newest page stores an entry. A walk resumed from a hint covers the older tail only and stores nothing.
- A full index scan clears it: `GoogleMessagesLinkService.conversationIndexReady` calls `invalidateSweepMemo` for every successful index result that is not `"index":"reused"` or `"index":"adopted"`, including a result with no `index` field. A sweep that was running across the clear stores nothing (`memoGeneration`).
- A targeted recovery after a claim ignores the memo and removes that chat's entry. The live receive path never reads it.
- It is never persisted. The coordinator is created per opened link handle, so a new handle or a process restart starts empty.

What the memo cannot see: a delivery or read status that changed during a reopen and that Google did not redeliver. Status does not move a chat's last activity, so such a mark can lag until the next full scan or the two-hour age, whichever is first. A missed message either moves the first inbox page (the probe misses, a full scan runs, the memo is cleared) or sits in a chat outside that page, which is the exposure described under index revalidation. The owner accepted this on 2026-11-16.

Not fixed: the watermark advances only to a projected record. A chat whose new traffic is never projectable keeps its watermark, so each new message there costs one walk from the newest page down to it, and the walk grows. Past 3,200 such messages it would reach the page cap on every sweep again. Advancing the watermark after a walk with no projected record would change what recovery may skip for messages that become projectable later (`status_unproven`, `message_unproven`), so it needs a core decision first.

A page entirely below the floor is still offered to `core.invalidate` for protocol-switch signals before the walk ends; deeper pages no longer are. The 1,081 signals the measured walks offered were all older than 24 hours and all skipped.

Refused pages are explained in the diagnostics. A non-`ok` gap page carries `refusal`, a reason word, and `rpc_entered: true` when the attempt reached libgm's `FetchMessages`. An `ok` page carries neither field and is unchanged. Each sweep counts its refusals by reason and records one `sweep_refusal` code per distinct reason, with its occurrence count:

| Code | Reason | Code | Reason |
| --- | --- | --- | --- |
| 392 | `runtime_unavailable` | 398 | `conversation_unsupported_type` |
| 393 | `rpc_busy` | 399 | `token_invalid` |
| 394 | `verification_unavailable` | 400 | `rpc_failed` |
| 395 | `index_incomplete` | 401 | `bridge_failed` |
| 396 | `pending_events` | 402 | `other` |
| 397 | `conversation_missing` | | |

Go never emits `token_invalid`: the pinned libgm exposes no typed error for an invalid token, so a fetch error stays `rpc_failed`. `bridge_failed` is Kotlin's reason for a thrown call or an unparseable response, and an absent or unknown `refusal` counts as `other`. The page result is still `page_failed`; what the sweep attempts is unchanged. Kotlin counts every `ok` page as having reached the RPC, so `RPC_ENTERED` (92) on `RCS_SWEEP` includes those pages.

For complete activity lookups, `sweep/owned_indexed` (413) and `owned_unindexed` (414) record levels once per sweep, including zero. The rollup sums the levels over its window. Event 28 counts sweep attempts, including those with an incomplete lookup, so a sum divided by event 28 is a per-attempt figure. Incomplete lookups lower that figure and add no levels.

The same 2026-12-01 observation recorded 47 sweeps in 5.36 hours, each over 25 chats. None completed, and every page was refused locally in about 41 ms. The cause is not established. Once the refusal is fixed, each reopen may issue real history requests, which the sweep does not issue today.

## Typing indicators

A contact's typing arrives as a Google typing record. The link projects it ([typing.go](../../apps/android/googlemessages/gmlink/typing.go)) and attaches a participant only for a group; a one-to-one record carries an empty participant string, because the core accepts a participant only for a roster member of a Live group. The core seals the record to the vault, and the phone sends it on its `/v1/live` socket ([TypingBridge.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/TypingBridge.kt)). Typing from a computer arrives on that socket. The core opens and admits it, and the host forwards each admitted start to Google Messages ([LiveTypingAdapter.kt](../../apps/android/app/src/gmlink/java/dev/peppy/mobile/googlemessages/LiveTypingAdapter.kt)).

A receiver shows a peer's typing only from a session it has confirmed. It challenges the peer, and the peer's SessionAck confirms the session. Frames from an unconfirmed session trigger a challenge and are dropped. To recover the first frames, the device that answers a challenge re-sends its still-active typing starts as ordinary frames after the ack. The bounds are two re-sends per ack, no re-send of the same start within 3 seconds, no re-send of a start with under 1 second left, and six re-sends per minute per device ([ephemeral_v2.rs](../../crates/client-core/src/ephemeral_v2.rs), [MAX_REPLAYS_PER_MINUTE](../../crates/client-core/src/ephemeral_v2_control.rs)). A re-send keeps the original expiry, so it never extends typing. Contact starts re-send to any challenger. A vault-device start re-sends only to its gateway, and sharing off suppresses those.

Still lost:

- A start whose Challenge or SessionAck is lost. After three unanswered challenges to one peer, the next challenge waits 60 seconds ([ephemeral_v2_session.rs](../../crates/client-core/src/ephemeral_v2_session.rs)).
- Typing that happens while the phone's `/v1/live` socket is closed. The phone closes it 60 seconds after no other non-Android device of the vault is connected.
- A contact burst longer than 15 seconds when Google sends only one start. The dots drop at 15 seconds.

Recovery:

- After a protocol fuse (`PROTOCOL_ERROR`), the bridge restarts the live host on the next service update once a cooldown has passed. The cooldown starts at 5 minutes and doubles at each restart, up to 60 minutes. A stop or a new gateway session resets it. Reason 334 marks each restart.
- Authentication failure and membership revocation are terminal. The host does not restart until the gateway session changes or the bridge is stopped and started.
- A failed core enable is retried on a membership renewal, at most once per 60 seconds (335).

Google Messages has a setting that shows typing indicators. When the link sees its value change, it reports 312 (on) or 311 (off). The link only reports this value. It does not gate typing, and what Google does with the setting is not established.

Reading a capture, by the first boundary reached:

- Contact typing: expect 309, then 56, then 310 and 56 at the stop. 307 or 308 with no 309: the link did not project the record. 313 to 317 name the Kotlin gate that dropped it. 318 is a refused seal: the core found the contact not eligible, the participant not in a Live group's roster, or the budget spent. 319 is a thrown seal, and 320 a sealed frame dropped before sending. 321: the socket refused the frame.
- Contact typing and a computer challenge: when a computer challenges the phone, expect 338 (its re-sent starts were queued for sending, so a 321 can still follow), then 325. The re-sent frames record no 56 of their own. When a contact is typing, a 325 with no 338 means nothing was re-sent: no active start, under 1 second left, re-sent within 3 seconds, or the six-per-minute budget was spent. A 325 with no 338 is normal when the computer is the one typing.
- Typing from a computer: expect 325 (session confirmation), then 57. 336 on every frame: the core dropped each frame. 59: the adapter did not admit the intent. 280: no link-owned Google conversation. 328 to 333: the effect was refused, by cause.
- Live host: 49 or 50, then 53 or 55, with no later 52 or 54: the live host stopped (authentication or protocol). 334 shows a later restart. 52, then 322 to 324: the typing enable failed. 335 shows the retries. 54: the typing enable succeeded.

### Getting both logs

Recording is always on in both apps, so no setting needs turning on before the test. Both apps keep a retained log.

- Phone: **Settings → Advanced → Diagnostics**, reproduce the problem, then **Save log**. The save picker writes a file it suggests as `peppy-diagnostics.txt`.
- Desktop: **Settings → Diagnostics**, reproduce the problem, then **Save log** and save the `peppy-diagnostics-YYYYMMDDTHHMMSSZ.log.txt` file. Paths and limits are in [desktop diagnostics](../apps/desktop.md#diagnostics).

Both apps read the typing core counters at the typing events below. On the phone, the first read after the typing bridge is created sets a baseline. On the desktop, the first read after a session starts does the same. A baseline records nothing, so a cause that rose before it is absent from the log. The phone reads after enable, open, and seal. The desktop reads at a typing send, a live-typing context change (enable or disable), and an inbound typing frame, so a rise appears at the next of those reads.

### Event 29: typing cause counters

Each app writes event 29 when a typing cause counter rises: `event=29`, field `29` is the cause code, and field `19` is the increase since the previous record for that cause. It is not the total. The counters belong to the typing core, count from the start of the core client, live in memory only, and never count errors. The header of each export lists the names in `live_typing_causes=<code>:<name>,...`. The phone omits that table when the binding cannot be read.

On the phone, a count that drops below its last read means the core client was replaced. The phone counts the new value from zero, so the whole value is new. On the desktop a typing actor keeps one core client for its whole life, so a count cannot drop. A new session starts a new actor, and its first read sets a new baseline, so a cause counted before that read is absent.

Cause codes, from `LiveTypingCause` in [ephemeral_v2.rs](../../crates/client-core/src/ephemeral_v2.rs). Seal causes (1 to 6, 35) count on the device that seals a typing frame. Decode and receive causes (10 to 20) count on the device that opens one.

| Code | Name | Meaning |
| --- | --- | --- |
| 1 | `seal_started` | A Started frame was sealed, including a re-send |
| 2 | `seal_stopped` | A Stopped frame was sealed |
| 3 | `seal_sharing_off` | Not sealed: outbound vault typing sharing is off |
| 4 | `seal_participant_not_member` | Not sealed: the group participant is not confirmed in the roster |
| 5 | `seal_not_eligible` | Not sealed: the conversation or gateway is not eligible |
| 6 | `seal_budget` | Not sealed: the sender's budget is spent |
| 10 | `frame_received` | An inbound frame reached the core's receive path. It rises together with the cause that says what became of the frame, so 10 alone does not mean the frame opened |
| 11 | `ingress_refused` | An inbound frame was refused by the ingress budget before decoding |
| 12 | `decode_malformed` | The roster, header, envelope, plaintext, or JSON was malformed, or the JSON frame was oversize |
| 13 | `decode_expired` | The frame expired at or before the effective time |
| 14 | `decode_future` | The sent time is beyond the future tolerance |
| 15 | `decode_unknown_sender` | The sender is this device or is not in the roster |
| 16 | `decode_key_unavailable` | The epoch key is not available |
| 17 | `decode_crypto` | Authenticated decryption failed |
| 18 | `decode_not_addressed` | The authenticated destination or session does not match |
| 19 | `origin_ignored` | The authenticated origin is not routed locally |
| 20 | `not_eligible` | The receiving conversation or gateway is not eligible |
| 21 | `session_challenged` | An unconfirmed session was challenged |
| 22 | `session_challenge_suppressed` | A challenge was blocked by the session or control budget |
| 23 | `sequence_stale` | The sequence is at or below the accepted floor |
| 24 | `start_suppressed` | A start was prevented by the receiver quota or record capacity |
| 25 | `stop_without_active` | A stop had no live display, or no record capacity |
| 26 | `display` | A display action was emitted |
| 27 | `gateway_intent` | A gateway intent was emitted |
| 28 | `challenge_answered` | A session acknowledgement was sealed |
| 29 | `challenge_answer_refused` | The control budget refused the acknowledgement |
| 30 | `ack_accepted` | An acknowledgement installed or renewed the session |
| 31 | `ack_ignored` | No pending acknowledgement matched |
| 32 | `resend_sent` | A follow-up start was sealed after an acknowledgement |
| 33 | `resend_skipped` | A candidate follow-up was filtered out, refused by the replay budget, or sealed to nothing |
| 34 | `renewal_challenged` | A session renewal challenge was sealed |
| 35 | `seal_expired` | The replay expiry cap elapsed before the seal |

Session causes (21 to 34) count on the challenger (21, 22, 30, 31, 34) or on the device that answers (28, 29, 32, 33). Causes 23 to 27 count on the device that receives the frame.

### Symptoms and the causes to check

These pairings come from the count sites in the core and the desktop record sites. None has been observed on a phone or a rendered desktop app. Use them to choose what to check, not as a diagnosis.

| Symptom | Check first |
| --- | --- |
| Contact typing never shows on the desktop | On the phone, 1 or 2 should rise after the contact types. If 4 to 6 or 35 rise instead, the phone did not seal the frame. On the desktop, 10 should rise when the frame arrives. 11 to 18 and 20 name why it was not accepted. 24 shows a suppressed start and 25 a stop with no active display. Desktop event 30 (reason 2 or 5) shows the socket state, and event 32 (outcome 5 or 6) shows an inbound frame with nothing displayed. |
| Desktop typing never reaches Google Messages | Desktop event 31: outcome 1 means sealed, and 2 to 5 name the refusal. On the phone, 12 to 18 and 20 show whether the frame was opened. The Google-side reasons 59, 280, and 328 to 333 are in the table above. |
| The first typing after a cold start, or after the socket reopens, is lost | 21 counts challenges this device sent, and 22 a challenge the budget held back. 30 and 31 count acknowledgements received for its challenges: 30 when one installed a session, 31 when none matched. 28 counts acknowledgements the device sent and 29 one the control budget refused. After the device sends an acknowledgement, its 32 counts the re-sent starts and its 33 the ones not sent. Desktop event 30 shows the connecting and hello sequence. The existing re-send bounds are in the notes above. |
| Typing stops after a while | 23 counts stale sequences, 24 starts suppressed by the receiver quota or capacity, 25 stops with no active display, and 34 renewal challenges. Desktop event 30 (reason 5 `closed` or 11 `suspend_detected`) shows socket drops and sleep, and event 31 outcome 5 shows a send that was no longer current. The 15-second contact burst limit and the phone's 60-second socket close are not counted here. They are in the notes above. |

## Reading the link's diagnostics

On the phone, diagnostics are always on and written to the export file, not logcat. Event 29 and the desktop events are in the [typing indicators](#typing-indicators) section. Each link event also goes to logcat as `PeppyRcsDiagnostics: reason=<n>` in debug builds, with `n` from the append-only table in [GoogleMessagesLinkDiagnostics.kt](../../apps/android/app/src/main/java/dev/peppy/mobile/diagnostics/GoogleMessagesLinkDiagnostics.kt). Other diagnostic events, including provider-capture reasons from `SyncDiagnosticReason`, appear only in the exported file.

| Pattern | Meaning |
| --- | --- |
| 204 with 206, 207, or 208 on every pass | A command is waiting that no send path lists (`pending_without_candidates` plus its shape). This is a routing gap, not a carrier failure. 209 is a plain text and should become a candidate. |
| 135, 140, 211, then 79 | A normal RCS text send. 211 (`google_conversation_ambiguous`) at the route step is expected. |
| 135, 140, 211, then 80 | The number has no RCS chat. A carrier-only proof was written; the carrier send follows on the next gateway pass. |
| 84, 94, 97 before a 79 | Transient refusals (begin, facts, target binding). `BlockedSendRetry` retries with backoff. Persistent repeats are a bug. |
| 93 with a code from 210–224 | The core refused to bind the Google chat to the Peppy conversation; the second code is the reason. For a send, 217 means the number index has no entry for the recipient, 218 that the entry is another conversation, and 224 that the command's recipient is not the chat's participant. 222 comes from the receive-side thread guard (the indexed thread also carries someone else). |
| 124 | The conversation index is incomplete or being rescanned. |
| 155 with 372–378 | `conversation_refresh/missing_id` accompanies a shape code: 372 `missing_id_empty_proto`, 373 `missing_id_sms`, 374 `missing_id_inactive`, 375 `missing_id_non_phone`, 376 `missing_id_unknown_sender`, 377 `missing_id_group_id_present`, or 378 `missing_id_active_rcs`. The scan retains unidentified records in `unidentified_conversations` rather than aborting. |
| 379, 380 | Core target classification: 379 `target/unidentified_record` blocks complete absence; 380 `target/unidentified_match` can block both a target match and complete absence. |
| 342 to 353 | Core target classification refusal subreasons (`target/*`). 342 `route_unavailable`, 343 `snapshot_malformed`, 344 `snapshot_binding`, 345 `region_unavailable`, 346 `recipient_invalid`, 347 `recipient_not_indexed`, 348 `record_invalid`, 349 `record_unknown`, 350 `record_target_capable_unknown`, 351 `ambiguous`, 352 `unsupported_short_code`, 353 `unsupported_own_number`. Content-free: each names why the target was not classified, and no number or message text is recorded. |
| 354 to 360 | Core target record refusal subreasons (`target_record/*`). 354 `facts_inconsistent`, 355 `go_unknown`, 356 `type_unknown`, 357 `status_unknown`, 358 `self_unconfirmed`, 359 `peer_count_mismatch`, 360 `eligible_not_phone`. Content-free. |
| 361, 362 | Android adapter refusals. 361 `target/go_refused`: Go refused the target lookup or the link operation was unavailable. 362 `target/classifier_failed`: the classifier threw. |
| 363 | `readiness/retry_timer`: a `BlockedSendRetry` timer woke a blocked send. Timers follow the bounded `15s → 30s → 60s → 120s` schedule. Repeats with no 79 or 80 mean the send is still blocked. |
| 364, 365 | Go conversation index absence hints. 364 `index/absence_blocked` and 365 `index/absence_clear` track Go's local complete-absence checks, including `unidentified_conversations`: 364 when blocking starts, 365 when it clears. An active RCS unidentified record with a `self` participant remains conservatively blocking because only Rust can confirm that identity. These are Go-index hints only, not full Rust send eligibility. A malformed phone peer can be Go-`eligible` while Rust still returns `Unknown` and logs `342–360`. Both are content-free. |
| 282 after 26, 48, 199, 33 | A stream reopen followed by a one-page probe that adopted the kept index. Expect one or two list requests (178) per reopen. |
| 283, then many 168 and 171 and a final 169 to 173 | The probe found a difference or failed, and a full scan ran (every inbox page, then archive and spam). A probe on its own shows one 168 and one 171. On every reopen it means the first inbox page never matches the kept index. See the evidence boundary. |
| 161 between a probe's list request and a later 282 | The probe matched but the stream epoch moved during the request. The next readiness pass probes again. |
| 381 to 390 | Why a probe missed, one sub-reason per miss, and 390 when a duplicate collapse would have matched. See [conversation index revalidation](#conversation-index-revalidation). |
| 391 | A refresh was superseded; the `index/stale` event that Go emits right after it follows. |
| 392 to 402 | Receive-sweep refusals, counted once per sweep and reason. See [receive sweep](#receive-sweep). |
| 406 | `receive/live_dropped_conversation_missing`: live message event not projected because the conversation was missing. |
| 407 | `receive/live_dropped_unsupported_type`: live message event not projected for an unsupported type. This includes every carrier chat, so it says little about RCS. |
| 408 | `receive/live_dropped_verification_unavailable`: live message event not projected because verification was unavailable. |
| 409 | `receive/live_dropped_index_incomplete`: live message event not projected because the index was incomplete. |
| 410 | `receive/live_dropped_pending_events`: live message event not projected because events were pending. |
| 411, 412 | `conversation_scan/identified` and `unidentified`: scan levels. See [conversation index revalidation](#conversation-index-revalidation). |
| 413, 414 | `sweep/owned_indexed` and `owned_unindexed`: sweep levels. See [receive sweep](#receive-sweep). |
| 415 | `bootstrap/no_candidates`: untargeted run found no eligible candidates. |
| 416 | `bootstrap/stopped`: untargeted run stopped. |
| 417 | `bootstrap/all_owned`: untargeted run found candidates, all already owned. |
| 234 | `bootstrap/unresolved_missing`: no indexed Peppy thread for the candidate. |
| 478 | `bootstrap/unresolved_unanchored`: `addresses` holds a thread via an inferred regional alias without third parties, but no non-MMS message names `+` E.164 and the national-anchoring gate refused. Verify refusal stays `247` (`bootstrap_refusal/peppy_conversation_missing`). |
| 235 to 238 | Other per-candidate `bootstrap/*` resolution outcomes: `235` `unresolved_ambiguous`, `236` `unresolved_uncertain` (indexed thread also holds a group or third party), `237` `unresolved_invalid_identity`, `238` `unresolved_mapped_elsewhere` (Peppy conversation already mapped to another Google chat). |
| 239 | `bootstrap/claimed`: bootstrap resolved, verified, and claimed ownership of the Google chat, then ran targeted receive recovery. |
| 240 to 254 | `bootstrap_refusal/*`: verify-step refusals matching `210`–`224` (`240` `stale_observation` through `254` `recipient_mismatch`, including `247` `peppy_conversation_missing`), followed by `196` (`bootstrap/not_mapped`). |
| 480 | `bootstrap/unresolved_deferred`: a candidate eligible for a new 1:1 conversation could not be decided yet (the link has not replayed enough history, or a create-and-claim returned `not_ready`); the host retries after the link catches up. |
| 481 | `bootstrap/unresolved_dormant`: the candidate's newest activity is at or below the recovery floor, so it is too old to create a conversation for. |
| 482 | `bootstrap/create_no_recent_records`: a bounded history probe found no projectable recent records before core create-and-claim ran (it may save a continuation cursor when more pages remain within the age window, so it does not prove history is exhausted). |
| 483 | `bootstrap/created`: create-and-claim created a new 1:1 conversation for the candidate, followed by `239` (`bootstrap/claimed`); a targeted receive sweep runs only when `needsMoreRecovery` or probe signals require it. |
| 418 | `receive/live_dropped_conversation_id_empty`: live message event not projected because its conversation ID was empty. |
| 479 | `receive/upgrade_tombstone_ignored`: an RCS upgrade tombstone was ignored. It carries no message text and is not counted as a dropped message. |
| 419 to 422 | `group_member/pending_failed`, `begin_failed`, `refused`, `owner_not_current`: the pending list or the attempt could not be read, core refused the attempt before any Google call, or the link's owner was not current. See [group member changes](#group-member-changes). |
| 423 to 429 | Refusals before any Google call. `prepare_failed` (threw), `prepare_busy`, `prepare_members_changed`, `prepare_already_member`, `prepare_not_member`, `prepare_refused` (any other prepare reply), and `owner_changed` (the lease moved after prepare). |
| 430 to 435 | Commit. `commit_failed` (threw after the call was entered, so `unknown`), `done`, `commit_not_done` (Google `FAILURE`), `commit_rejected` and `commit_expired` (refused before the call), and `outcome_unknown` (an unclear reply). `done`, `commit_failed` and `outcome_unknown` fence the group. |
| 436 to 439 | Local faults. `attempt_failed` (no commit reached), `record_failed` (core did not record the outcome, so the attempt stays unfinished and fences the group; the next process settles it as unknown), `refresh_marker_failed`, and `release_failed`. |
| 440 | `fences_released`: a full scan released at least one fence. |
| 441 | `capability_failed`: publishing the member-change capability failed. |
| 442 | `commit_not_entered`: the link lease was lost before the Google call. Recorded as `not_done` with `link_unavailable`; it never fences. |
| 45 with 284 on every sweep | A recovery reached the 32-page cap (`recovery_incomplete/page_cap`). The chat has more unprojectable history above its watermark than one walk covers. See [Receive sweep](#receive-sweep). |
| 45 with 285 or 286 | A history page failed to load (285), or its cursor was missing or repeated (286). The hint is cleared and the next sweep starts at the newest page. |
| Event 28 with `PAGE_QUERIES` near zero after a 282 | The expected idle sweep: the probe adopted the index and unchanged chats were skipped. A sweep that fetches after a 283 is expected too, because the full scan cleared the memo. |
| 226 | A mirrored text row was skipped because the link already delivered it. |
| 231 on every mirrored text | The link did not deliver, or its IDs do not match the row's ID. See the evidence boundary. |
| 230 | A mirrored row is waiting one capture pass for the link. |
| 233 | A mirrored row with an attachment; always captured, so the picture appears twice. |
| 227, 228 | The row predates the receive claim (claim time minus 15 minutes) or falls in the 120-second guard band after it; the capture takes it. |
| 190 in bulk | Bootstrap could not bind a chat for receive (older combined code; current builds split resolution into `234`–`238` and `478`, and verify refusals into `240`–`254` before `196`), for example no recorded own number for the SIM or a thread that also holds a group. Provider capture receives those chats only when `READ_RESTRICTED_MESSAGES` is allowed (or for unrestricted group rows). On Play (`READ_RESTRICTED_MESSAGES` is `ignore`), one-to-one mirrored RCS rows have `restricted=1` and stay invisible to capture, so an unowned one-to-one RCS chat does not arrive in Peppy at all. |
| 44, 45 | History recovery aborted or incomplete for a chat. |
| 309 and 310 | Google delivered a typing start or stop for a burst, and the link projected it. This is not host acceptance: 56 records that. |
| 307 and 308 | 307: the record was ignored (unknown typing type, no sender number, or a sender who is not a visible participant). 308: the conversation is unknown or its ID is empty. With no 307, 308, or 309, the link dropped the event silently (closed, stale stream, or no receive verification). |
| 311 and 312 | Google Messages' typing indicators setting went off (311) or on (312). Reported when the value changes. The link only reports this value. It does not gate typing, and what Google does with the setting is not established. |
| 313 to 317 | Contact typing dropped before it was sealed. 313: LinkRuntime rejected the callback (handle, generation, revision, or stream epoch). 314: no typing sink. 315: native client or local device ID missing. 316: record unparsable, no Google ID, or unknown state. 317: no receive context, or the conversation is not link-owned. |
| 318 to 320 | Contact typing could not be sealed or queued. 318: the core refused the seal (not eligible, participant not in a Live group's roster, or budget). 319: the seal threw. 320: the sealed frame was not sent because generation, incarnation, or publication moved. |
| 56 | The host queued a contact's sealed typing frame for sending. This is not socket acceptance: a later 321 can still refuse it. |
| 321 | The host could not hand a frame to the socket: no socket, oversize, stale publication, or the socket refused the enqueue. |
| 325 on a desktop start, with no 57 | Expected during session confirmation: the phone answered with only a handshake reply or session update. |
| 338 | The phone answered a peer's session challenge and queued at least one re-sent typing start for sending after the ack. Recorded once per frame, before that frame's 325. A refused or stale send in the same batch also records 321 or 327. No 338 follows a reply that was refused or stale when it was queued. It shows the re-sends were queued, not that the socket accepted them or the peer displayed them. |
| 336 on every frame | The core dropped each peer frame: not addressed to this device, not eligible, over budget, or malformed. Ordinary on the vault fan-out. Check eligibility and addressing for a computer that types. A frame with a future timestamp can also produce this. |
| 59 | The adapter did not admit a typing intent: wrong session, sequence not newer than the last one, not a start, or past its deadline. Also fires when an admitted intent is no longer current, or is past its deadline, when it is published. Expected at every stop from a computer. 59 on a start with no 57 is the failure signal. |
| 58 | A start was not forwarded because the last forwarded start for that conversation is still valid. |
| 57 | A desktop typing start was forwarded to Google Messages. |
| 280 | The intent's conversation has no link-owned Google conversation ID, or the lookup threw. Nothing was forwarded. |
| 328 to 333 | The typing effect was refused or failed before or at the Google call, by cause. 328: unavailable. 329: stale. 330: expired or deadline. 331: failed or cancelled. 332: invalid or stopped. 333: no usable conversation (unknown, not one-to-one, no SIM payload, or a group chat without group verification). The Google call itself can fail as 331 (error or cancelled) or as a deadline in 330. 331 can also be a native-call exception in LinkRuntime. 328, 332, and 333 are refusals before the call. 329 is usually a refusal before the call, but Go also returns it after a completed Google call when the typing intent is no longer current. |
| 281 | An unrecognized setTyping result. Known results use 328 to 333. |
| 322 to 324 | Typing enable failed. 322: native client unavailable. 323: core enable threw. 324: sharing reapply failed. |
| 335 | A failed enable was retried on membership renewal, at most once per 60 seconds. |
| 334 | The bridge restarted the live host after a protocol-fuse cooldown. |
| 326, 327, 337 | 326: core open threw, or client missing. 327: a reply or re-sent frame was not sent because authority moved. 337: an opened outcome belonged to an older generation or incarnation. |
| 49, 50, 52, 53 | Live host state. 49: authentication refused. 50: protocol fatal. 52: live host enabled. 53: live host disabled. |
| 54, 55 | Typing state. 54: typing enabled. 55: typing disabled. |
| 403 | `group_send/carrier_route`: the route-only step verified the group command, so the phone requests an urgent gateway pass. A refused step records `group_send/<stage>` for the stage it stopped at, for example `route_not_current` (a SIM mismatch, or a verification that returned false), `prepare_failed`, `lease_refused` or `mapping_failed`. |
| 404 | `send_pending/group_unproven`: on the current SIM, commands that pass every other probe check but whose create state is none or linked, not `not_rcs`. They are not listed. Recorded once per native text send batch whose listing has unproven commands, with the count. |
| 405 | `group_send/carrier_route_budget`: requires at least one probe in the listing and no probe admitted by the budget. Recorded once per native text send batch that makes such a listing. |

`create/begin_failed` (60) no longer repeats for a group whose create state was read successfully as `not_rcs` or linked, because the create does not begin then. A failed state read still falls through to begin, so 60 can still record.

## Phone access traps

- After a reboot the Pixel's logcat buffers were 256 KiB and held about 40 seconds of history. Raise them before a test with `adb logcat -G 16M`; the setting does not survive a reboot. Evidence older than the buffer is gone, so capture at the time of the event.
- Capture with `logcat -d -v time --pid=<peppy pid>` into the session folder and filter locally. The pid changes on every install.
- Over Wireless debugging, run `adb -P <port> connect <ip>:<port>` and use `<ip>:<port>` as the serial. When USB debugging was turned off, the phone disappeared from all three `adb` servers and Wireless debugging still worked.
- Each MMS capture pass, except a manual recheck, starts 15 seconds after it is requested, so the link's live event normally arrives before the capture reads the mirrored row. The duplicate rules still have to hold in both orders.
- `adb install -r` over an installed release needs an APK signed with the same certificate and a version code no lower than the installed one. `assembleSideload` produces an unsigned APK.
- Do not run a manual MMS recheck to recover rows rejected before the bound change. A reopened row keeps the orphan conversation it was first given. The recheck reopens every other terminal row of the generation as non-imported, and it can raise old notifications. A provider rescan or checkpoint rewind quarantines those rows instead of capturing them.
- An outgoing mirrored group row captured before the link's echo arrives is stored as a second copy, because unrestricted rows get no echo grace. The capture pass normally starts 15 seconds after the provider change, so the echo usually wins.
- Groups with more than 20 recipients, counting the own number and the sender, are still rejected.
- Several `adb` servers can run at once, and the phone may be attached to one that is not the default. List the devices on a given server with `adb -P <port> devices`.
- Two Google chats with the same members cannot be told apart by the capture. If only one of them is linked, a mirrored row from the other is stored in the linked group's conversation. A candidate follow-up is to carry a group identity from the row's transaction id, at path 1 → 2 → 2 → 2, in the mapping. That identity is not verified.
- A second provider row reaches mirror recording as a different message in the same conversation under the same mirror ID. That marks the ID conflicted in the mirror table. A different provider row ID alone does not do that. From then on, a copy from the other source cannot be matched to it, so both copies can be kept. The conflict does not bring back a copy that was already skipped.
- A row whose acquisition began before its group was linked keeps the conversation it was first given.

## Build and test traps

- Several RCS suites are separate test targets, not modules of `integration`: `rcs_receive`, `rcs_receive_regressions`, `rcs_status`, `rcs_group_receive`, `rcs_group_create`, `rcs_group_e2e`, `rcs_media_replication`, `rcs_target`, `rcs_carrier_regressions`. A filter such as `--test integration -- rcs_` skips all of them. The full `integration` target takes more than an hour locally; filter it.
- After changing a core signature or a public struct, run `cargo check --workspace --tests --locked`. `services/mcp`, `browser-bindings`, and `desktop-api` construct core records in their tests and are easy to miss.
- `cargo test -p peppy-mcp` includes `server_mcp`, which needs `TEST_DATABASE_URL`. Use `--lib` locally.
- Gradle's file watcher missed a source edit in this checkout and ran stale classes. Pass `--no-watch-fs`.
- CI runs `gofmt -l .` in `apps/android/googlemessages` after `prepare-libgm.sh`, so it checks the patched libgm tree under `build/third_party`. Code added by `upstream-safety.patch` must be gofmt-clean, and every patch edit needs `shasum -a 256 upstream-safety.patch > upstream-safety.patch.sha256`.
- A Go change to `gmlink` needs `./build-aar.sh` before the Android build picks it up. A change to a binding type needs the Swift bindings regenerated with `--no-format`, as in [CONTRIBUTING.md](../../CONTRIBUTING.md), and the Kotlin bindings regenerated the same way with `--language kotlin --out-dir apps/android/app/src/main/java`, as in `.github/workflows/ci.yml`; CI fails on any diff.
- Go JSON read by the core is parsed with `deny_unknown_fields`. Add the Rust field in the same change as the Go field. The AAR and the native library ship in one APK, so no mixed deployment exists.
- Router and claim tests use the wall clock: a claim sets its proof time to now minus 15 minutes, and rows inside the 120-second guard band are never skipped. Fixed timestamps such as `1_000` route as pre-proof.
- To land a mirrored MMS acquisition in an existing conversation in a core test, record the SIM's own number (`set_mms_own_address`) and tie the provider thread to the conversation first, for example with an SMS acquisition that carries the same `provider_thread_id`. Otherwise the acquisition opens a new conversation and cross-source matching never applies.
- A gateway test fixture holds an attachment only after `install_downloaded_attachment`; until then the media send path does not materialize the command.
- A local table that needs no data migration can be created by an initializer called at open, without a schema version bump (`rcs_mirror::initialize`, like `mms_backfill::initialize`). `rcs_read::initialize` does the same for the read-status tables in [read status](#read-status).

## Observed on 2026-12-03 on one Pixel 7 running 0.59.0 (Play)

An incoming RCS group message reached Google Messages and no other device. The same thing happened on 2026-12-02 in the same thread. The desktop was connected and healthy. The counts below come from 21 hours of the phone's log.

- Link path: at the moment of the message the link logged one typing record, 308 (`typing/conversation_unknown`), for a conversation the index did not hold. That record is not the reason the message was dropped, and no ingest followed. The log holds 186 receive sweeps and 4,629 chat walks. Every walk was refused locally as 397 (`conversation_missing`), and none completed.
- Index probes: 89 of 89 missed. 73 missed with 388 and 390, and 16 missed with 387.
- Full scans: 92 of 92 reported 155 with 377 (`missing_id_group_id_present`) and no other shape.
- Bootstrap: no bootstrap event (codes 186 to 198 or 234 to 254) appears anywhere in the log.
- Capture path: the MMS capture processed the one new provider row about 30 seconds later, as `rows=1 captured=0 unavailable=1`. It advanced its checkpoint and made no gateway upload. The row was unavailable because its transaction ID was over the old 256-byte bound.

What that log already implies, with a caveat: the untargeted bootstrap ran before the sweep in each readiness pass, and no bootstrap attempt was logged. Every lookup the sweeps attempted missed, at most 25 chats per sweep. That supports blank conversation IDs over changed IDs for one-to-one chats. It assumes each pass reached candidate enumeration with a complete snapshot and stayed current through its attempts. It does not establish that no unowned eligible chat existed. It says nothing about groups, which are never bootstrap candidates.

What is not established: why the index lacks the IDs; whether the group row's 36-character ID equals any ID the link reports for the same message (if it does not, a group text delivered by both paths is stored twice); and how the capture fallback behaves on a phone.

The first of these was established on 2026-12-05; see the next entry.

What to read in the next log:

- 411 against 412 per full scan.
- 413 against 414 per sweep.
- 406 or 418 at the time of a group message.
- 415 to 417 per bootstrap run.
- For the ID question, a controlled observation, not the capture record: send one incoming group message while both paths complete, then count the copies of that message on another device. A `captured=0` or `captured=1` line does not show whether the IDs matched. Kotlin reports `captured=1` on any successful completion, including one that core resolves to the link's existing message, and `captured=0` has several other causes.

## Observed on 2026-12-05 on the same Pixel 7 running 0.60.0 (Play)

Incoming messages in a one-to-one RCS chat reached Google Messages and no other device. It looked like a regression from the 0.60.0 capture change. It was not.

What the 0.60.0 log (17.6 hours) showed:

- All 72 full scans reported 411 = 0 and 412 = 526, with 377 (`missing_id_group_id_present`) as the only shape.
- Each of the 30 most recent incoming messages in that chat coincided with a 418.
- All 145 sweeps reported 413 = 0 and 414 = 118.
- 72 untargeted bootstrap runs reported 415.
- The MMS capture saw no row for the chat. One-to-one mirrored rows are restricted, and `READ_RESTRICTED_MESSAGES` is `ignore` on the Play build.
- The phone queued no RCS upload.

When it started: the 0.55.1 log, ending 2026-11-28, shows 97 of 98 probes adopted, 127 completed chat walks, and no blank-ID scan report. The 0.56.2 log, ending 2026-12-01, shows 0 of 21 probes adopted, 0 of 1,110 walks completed, and blank-ID reports on every scan. The libgm pin did not change in that period.

Cause: on this account, Google Messages now serves conversations and messages with the top-level conversation ID blank and the ID in the nested `someKindOfGroupID.conversationID`. The pinned libgm (upstream commit of 2026-11-03) did not read it. Upstream added the fallback on 2026-11-12 (`b580a1a1`, "fall back to nested IDs when conversations and messages arrive without them"). The pin moved to the tagged release `v0.2611.0`, which contains it. This answers the open question in the 2026-12-03 entry about why the index lacks the IDs.

Not established: whether the nested ID equals the ID Peppy stored for chats it already owns, and how the link behaves on a phone after the bump.

What to read in the next log after the bump:

- 411 near the full row count and 412 near 0.
- 413 rising and 414 falling. This happens only if the nested IDs equal the stored ones. 377 shows the nested field is filled, not that it matches an owned chat. If 411 recovers and 414 stays high, the IDs differ.
- No 418 for events that carry a nested conversation ID. An event with neither ID still records 418.
- No 156 (`conflicting_duplicate`). Rows that were unidentified can now normalize to one ID with different content, and the scan then fails closed.
- Sweeps completing walks again (event 28 `processed`), and 282 against 283.
- Once the link ingests again, sweeps issue real history requests. Group messages may then arrive by both the link and the capture; verify it with the controlled duplicate check in the 2026-12-03 entry.
- libgm also fills a blank message ID from the nested one. The link identifies its own observations by the primary ID. Whether Google presents one message under two different primary IDs is not established; watch history walks for repeated messages.

Lesson: a rising 155 with 377 as the only shape means the IDs are in the nested field. Check upstream libgm commits newer than the pin before changing index logic.

## Observed on 2026-12-16 on the same Pixel 7 running 0.68.0 (Play)

Five messages in an active 1:1 RCS chat (with typing bursts logging `317` `typing/inbound_not_owned`) reached Google Messages and never arrived in Peppy. Provider metadata on the phone showed five mirrored 1:1 RCS text rows (`restricted=1`, `text_only=1`, 24-char `Mx…` ID at path 1 → 2 → 2 → 5), invisible to capture on Play (`READ_RESTRICTED_MESSAGES: ignore`), while 2023 SMS history (`creator=com.textra`) on that thread stored a national 10-digit SMS address without `+1`.

What `PEPPY-WQ8RYCTG` (3,500 records, detail window 14:19–16:07 MST, commit `fa189877ddf8`) showed:

- Targeted bootstrap after in-window messages logged `234` (`bootstrap/unresolved_missing`) and then `42` (`link/rcs_bootstrap_failed`).
- Across the window, `234` fired 323 times, with 121 of 530 Google chats owned and every untargeted batch of 40 failing resolution.

Root cause and fix: because the 2023 SMS rows stored a national 10-digit address without `+1`, `index_address` wrote the inferred `+1` alias into `addresses`. `indexed_conversation` found that entry, and `indexed_thread` returned `Unanchored` because no stored non-MMS message named the `+` number. `resolve_identity_conversation` previously mapped `Unanchored` to `234` (`Missing`), leaving the chat unowned where Play capture cannot read restricted mirrored rows. The national-anchoring fix (the six-part rule under [Rules that follow](#rules-that-follow)) lets eligible national-only threads resolve for receive and splits refused `Unanchored` threads into `478` (`bootstrap/unresolved_unanchored`), while keeping verify refusals as `247` (`bootstrap_refusal/peppy_conversation_missing`).

Not established: the phone's encrypted Peppy database was unreadable, so whether the affected thread passes the single-region (`rcs_target::resolved_region`) and `conversation_counterpart_region` checks is not established.

What to read and expect after the update:

- The affected chat will appear in the next Play-track report as `239` (`bootstrap/claimed`) if it passes the region checks, or `478` (`bootstrap/unresolved_unanchored`) if the national-anchoring gate refuses it.
- Messages older than 15 minutes before claim are not backfilled (a claim sets its proof time to `now minus 15 minutes`).
- Newly resolvable threads can produce a one-time claim burst (up to 40 per untargeted run); check `239` alongside `413` (`sweep/owned_indexed`) and `414` (`sweep/owned_unindexed`).
- Contacts with no Peppy thread stay `234` (`bootstrap/unresolved_missing`), whose count sizes the deferred 1:1 conversation-creation follow-up.

## Evidence boundary

Observed on 2026-11-11 on one Pixel 7 on Verizon with Google Messages as the default app, on builds `0.30.1-rcs-debug.13` through `.16`.

Established on that device: the one-to-one provider row shapes in the table above (the group row shape is in the 2026-12-03 entry), RCS text sends submitted through the link (79), the carrier handoff after a carrier-only proof (80), and index reuse.

Not established:

- Which libgm field equals the ID in a mirrored row: `messageID`, `anotherMessageID.messageID`, or `anotherMessageID.anotherID`. Go reports all three and the core matches any. If none matches, texts in a link-owned chat are still captured twice (231, never 226). Once a device shows which field matches, report only that one.
- The route probe and the media verification fix on a device. Both are covered by tests only.
- Group RCS on a device.
- Whether the group row's 36-character ID equals any ID the link reports for the same message. If it does not, a group text delivered by both paths is stored twice, permanently.
- How the capture fallback for group rows behaves on a device.
- The group carrier route step, its per-command budget, and the six-hour late-send guard. Unit and integration tests cover the logic only; none is verified on a phone.
- How often the one-page probe adopts on a device (282 against 283). It depends on Google Messages returning the same served fields for an unchanged conversation in two list calls. Tests cover the logic only.
- Whether Google redelivers a conversation event sent during a reopen of a few seconds.
- Row shapes on other devices, Android versions, carriers, or Google Messages versions.
- Why pictures that had been waiting for hours left the queue after a reboot with no outgoing row in the provider. The log for that period was lost.
- Typing, end to end. Nothing in the typing path was observed on a phone, in a browser, or in a running desktop floating head. The Windows head drawing has not been compiled or run. Unit and integration tests cover the logic only.
- Whether a re-send after a challenge recovers the first typing frame on a device. 338 records that the re-sends were queued, not that they were sent or displayed.
- Whether Google sends one STARTED per typing burst or repeats it. Reasons 309 and 310 exist to measure it.
- Whether the confirm-then-resend bounds, the 60-second peer close, and the fuse cooldowns behave as written on a device.
- Whether Google Messages reports the typing indicators setting (311 and 312) on a device.
- Whether the nested conversation ID that libgm now falls back to equals the ID stored for chats owned before 2026-11-28.
- Whether the owner fence and the roster rules behave as designed on a phone. Tests cover the logic only.
- How a held wrong-owner command is resolved. It stays pending until ownership changes or the user cancels it.
- Behaviour of gateways older than this change, and of gateways that have not yet replayed the synced link. They are outside the owner fence.
- Recall after a real permit. An ownership change after a gateway issued a permit does not recall that send.

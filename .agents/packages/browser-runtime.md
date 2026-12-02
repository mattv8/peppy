# Browser runtime primitives

For coding agents: use this reference when changing browser-worker ownership, checkpoints, RPC, or recovery behavior.

Worker-side adapters for the Rust core, bundled with SharedWorker coordination, port/session routing, enrollment orchestration, and sync scheduling.

## Worker ownership

`acquireWorkerOwner()` holds an exclusive Web Lock for the runtime's lifetime.
It fails immediately if another worker holds that lock; it never steals from
an older build or suspended worker. Startup cancellation does not publish a
late-starting owner. Release completes only after teardown and lock release.

If teardown fails, the lease rejects release but retains the lock. Terminate
that worker before attempting to create another sender. The SharedWorker host
connects this lease to its ports and session lifecycle.

## Core

`BrowserCore` loads one Emscripten module and owns request/response buffer
cleanup for the fixed Rust ABI. `CoreRejectedError` means Rust returned a
handled rejection with a well-formed error code. Malformed replies, traps, and
`core-poisoned` mean the module cannot safely continue. The renderer boundary
maps unknown valid rejection codes to a generic error and preserves canonical
revision metadata.

## Checkpoints

`IndexedDbCheckpointStore` stores one generation containing:

- `client.db`, produced by SQLCipher;
- `client.db.media/cipher/<uuid>.ppss` ciphertext files;
- opaque, authenticated wrapped credentials produced by Rust.

It rejects plaintext SQLite headers and non-allowlisted paths. These checks do
not authenticate ciphertext; Rust must verify the identity and media when
opening them.

`commit()` uses a strict-durability IndexedDB transaction with a generation
compare-and-swap. It resolves on transaction completion. Browser durability
and origin-storage retention still depend on the browser platform.

Provide `retainedCipherPaths` for committed media that has not been loaded into
the worker. Such paths must already belong to the previous generation; the
store retains their bytes without loading them. Omitted old paths are deleted
in the same transaction. The database is copied in full for each checkpoint;
batch domain operations before committing large imports.

`load()` returns the encrypted database and a generation-bound lazy media
reader. After a successful new commit, use `readCipher(path, generation)` with
the newly committed generation. Missing or malformed data in an existing
checkpoint is an error, not permission to reset the vault.

## Mutation fence

`SerializedRuntime.mutate()` serializes the core operation, file capture, and
checkpoint commit. Its result contains the committed generation. Capture must
run while core filesystem mutation is quiescent and must exclude journals,
plaintext, staging inputs, and temporary exports.

A handled core rejection is returned only after checkpointing its state.
Traps and unexpected failures terminate the owner without a checkpoint.
Checkpoint failures also terminate the owner and prevent queued operations
from running. The caller must construct a new worker from the last committed
generation; no automatic mutation retry occurs.

## Transport

`OriginTransport` is worker-only, origin-bound HTTP with header authentication,
redirect refusal, bounded response streams, and cancellation. It does not own
device-token persistence or decide which messages may be retried. Do not expose
it or its token-provider closure to renderer ports.

## SharedWorker host and RPC

`BrowserWorkerHost` coordinates port attachment, session lifecycle, and RPC dispatch
in the SharedWorker. It enforces port message allowlists and validates command origins,
rejecting raw core operations like unlock/open when invoked through renderer ports.

`BrowserSession` manages the core instance, checkpoint lifecycle, and state
serialization. Mutations serialize core operations, file capture, and checkpoint
commits atomically; checkpoint failures terminate the session without automatic retry.

## Remembered browser unlock

Selecting "Remember on this browser" during a manual phrase unlock opts this
browser into remembering an encrypted recovery record for the current
checkpoint. Unlocking without that explicit choice never creates a record;
enrollment also never creates one. Rotation re-keys an existing opted-in record
but does not create one. Remembering needs no hosted app session and makes no
network request, so it works for hosted and self-hosted origins alike.

The record is bound to the worker/app origin, the vault id, and the digest of
the wrapped identity. It stores no plaintext passphrase, root or database key,
and no OAuth token; OAuth does not cryptographically encrypt the vault.
Recovery discovery is best effort and is bounded to three seconds at boot, so
unavailable or evicted browser storage falls back to the ordinary locked state.
Once recovery returns a phrase before that deadline, Rust verification,
checkpoint commit, and transport-token loading finish before boot reports the
session ready. Recovery itself contacts no server, but boot loads the origin
configuration first, so an offline cold start fails before it reaches recovery.

Records from an earlier record format are deleted rather than migrated or used.
The IndexedDB database version is unchanged, so an older worker can still open
the database and forget the record.

This is a browser-profile trust choice. Anyone who can run same-origin code in,
or access, that browser profile can decrypt the remembered record. Explicit Lock
and in-app sign-out attempt to forget recovery before stopping or completing.
Device revocation attempts to forget it when this browser observes revocation,
including a revoked poll or a rejected credential for this device, and a
remembered phrase that no longer unlocks is forgotten as well; these are cleanup
hygiene only. If storage cleanup fails, Lock still locks and reports that
forgetting was not durable. Sign-out still reaches the server when cleanup
fails, then reports that cleanup failure. None of these actions erase the
independent checkpoint or device token, and device sync continues after an
in-app sign-out. None of them protect an offline or copied browser profile.

Ending the hosted account session, or signing a different Peppy account into the
same browser profile, does not forget the record; the previous vault's enrolled
device still opens. Revocation is observed only on the next server contact.
Computer handoff has no phrase to cache, so a later manual unlock is required
once before that browser can use remembered recovery.

`BrowserScheduler` coordinates network activity, enrollment, and polling with
backoff. Device tokens and network state remain worker-private.

Phone-approval status is locally validated by Rust as an owner view. The worker
pins the first displayed claim digest for an invitation and requires that same
digest again before approval. A changed claim returns the existing restartable
invitation state; stopping a worker aborts local requests and does not cancel
an invitation remotely.

Nonsecret notification display preferences use a separate `IndexedDbNotificationSettings`
record and are persisted to encrypted IndexedDB before success is reported; encrypted
message/domain state remains Rust-owned.

## Typing controller

`TypingController` ([typing-controller.ts](../../packages/browser-runtime/src/typing-controller.ts)) runs live typing in the SharedWorker. The worker has one controller, one `/v1/live` socket, and one engine. The socket retries with backoff from 1 second to 30 seconds. Until its first successful connection, the cap is 5 minutes.

Lifecycle:

- It starts with the network.
- It stops on lock, observed revocation, fatal error, owner release, and teardown. Account sign-out does not stop it.
- The engine enables when the core reports a typing context key (`_worker_typing_context_key`). It re-enables only when the key changes. Epoch unlock and a poll status that is not revoked refresh the key.

Read path: typing core commands (`_worker_typing_*`) go through `session.query`, the serialized read path. It does not checkpoint, so a frame does not commit the database. Those commands must stay read-only on SQLite. The core derives the typing context in Rust from the verified server context, and the worker passes none. Typing failures use hyphenated codes, so the worker treats them as handled rejections.

Renderer RPCs: `send_typing` (`conversationId`, `state` of `started` or `stopped`) and `set_typing_sharing` (`enabled`) are host-handled and validated in [host.ts](../../packages/browser-runtime/src/host.ts). The worker posts `{ event: "typing", signal }` to every attached tab. A signal carries `conversationId`, `state`, `expiresAtMs` for a start, and `participant` in groups.

With several tabs, a stop is forwarded only when no other tab is still typing in that conversation.

Not verified in a real browser: socket start, worker reloads, and the multi-tab stop rule. The TypeScript tests use a fake core and supervisor.

## Failure modes and recovery

Worker poisoning occurs on WASM traps, malformed responses, or `core-poisoned`
status. These failures terminate the owner without a checkpoint and require
restoring from the last committed generation and creating a new worker.

Handled core rejections checkpoint state before returning rejection; integrators
must commit those changes before acknowledging mutations.

Worker terminal protocol broadcasts `{event:'stopped',reason:<code>}` before closing
ports. All tabs clear plaintext presentation and reject pending requests. Drain
checkpoint work before releasing ownership.

## Checks

```sh
pnpm --filter @peppy/browser-runtime test
pnpm --filter @peppy/browser-runtime typecheck
```

Tests use `fake-indexeddb` as a development dependency. Real browser checks are
also required for worker loading, IndexedDB durability behavior, and reloads.

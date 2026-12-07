# @peppy/plugin-sdk

Build plugins for the Peppy desktop app. A plugin adds interface to Peppy (a navigation view, a conversation tab, message actions, composer actions and a settings section) and reads your vault only through permissions the person grants.

This package gives you:

- `peppy-plugin check` and `peppy-plugin pack`: validate a plugin folder and build its installable ZIP.
- A Node test harness that runs `main.js` against a fake host.
- Types for the `peppy` global and every contract type (`types/peppy.d.ts`).
- Node builders for UI trees (`@peppy/plugin-sdk/ui`).

The package has no runtime dependencies. It is private to this repository for now.

## Quick start

```sh
pnpm --filter @peppy/plugin-sdk build
node packages/plugin-sdk/bin/peppy-plugin.mjs check packages/plugin-sdk/examples/hello
node packages/plugin-sdk/bin/peppy-plugin.mjs pack packages/plugin-sdk/examples/hello --out /tmp/hello.zip
```

Then install `/tmp/hello.zip` in Peppy (see [Install in Peppy](#install-in-peppy)).

## Package layout

```
my-plugin/
  peppy-plugin.json   manifest (required, at the root)
  main.js             plugin code (the manifest's "main")
  assets/icon.png     optional icon and images (.png, .jpg, .jpeg, .webp)
  README.md           optional
  LICENSE             optional
```

Packing includes every regular file in the folder except `.git`, `node_modules` and `.DS_Store`. Symbolic links and special files are refused.

## The manifest

`peppy-plugin.json`:

```json
{
  "id": "com.example.notes",
  "name": "Conversation notes",
  "version": "1.0.0",
  "apiVersion": 1,
  "description": "Keep private notes per conversation.",
  "author": "Example",
  "main": "main.js",
  "icon": "assets/icon.png",
  "permissions": ["messages:read:open", "storage"],
  "origins": ["https://api.example.com"],
  "contributes": {
    "views": [{ "id": "inbox", "title": "Inbox", "icon": "inbox" }],
    "conversationTabs": [{ "id": "notes", "title": "Notes" }],
    "messageActions": [{ "id": "translate", "title": "Translate" }],
    "composerActions": [{ "id": "templates", "title": "Templates", "icon": "file-text" }],
    "settings": { "title": "Conversation notes" }
  }
}
```

| Field | Rule |
|---|---|
| `id` | Reverse-DNS, 3–100 characters, at least two labels of `a-z`, `0-9` and `-`. |
| `name` | 1–48 characters. |
| `version` | Semver without build metadata (`+…` is refused). |
| `apiVersion` | Must be `1`. |
| `description` | ≤ 280 characters. |
| `author` | ≤ 80 characters. |
| `homepage` | `https://` URL, ≤ 200 characters. |
| `main` | Relative path to a `.js` file in the package. |
| `icon` | Relative `.png`, `.jpg`, `.jpeg` or `.webp` in the package, ≤ 256 KiB. Unknown Lucide names fall back to the puzzle icon. |
| `permissions` | Unique values from the list below. |
| `origins` | At most 8. Each is `https://host` or `https://host:port`, lowercase, with no path, query, user info or IP address. |
| `contributes` | At least one contribution must be declared. |

Unknown fields are refused everywhere.

### Contributions

| Kind | Limit | Title | Icon |
|---|---|---|---|
| `views` | 3 | ≤ 32 | optional |
| `conversationTabs` | 3 | ≤ 24 | not allowed |
| `messageActions` | 5 | ≤ 40 | optional |
| `composerActions` | 5 | ≤ 40 | optional |
| `settings` | one object | ≤ 48 | not allowed |

Conversation tabs may specify `networks`, an array of 1–8 unique network ids
matching `^[a-z][a-z0-9-]{0,31}$`. The tab appears only in those conversation
kinds. Omit it to show the tab in every conversation. IDs match the conversation
source network (for example `whatsapp`); the reserved `phone` id covers carrier
SMS, MMS and RCS conversations, which have no source.

Each id matches `^[a-z][a-z0-9-]{0,31}$` and is unique within its kind. Icon names: `puzzle`, `inbox`, `message-circle`, `file-text`, `languages`, `sparkles`, `bookmark`, `star`, `tag`, `calendar`, `clock`, `search`, `list`, `bell`, `user`, `users`, `phone`, `link`, `image`, `notebook-pen`.

## Permissions

| Permission | Gives |
|---|---|
| `conversations:list` | `conversations.list`: id, title, unread count, group flag, last activity, network source. No message text. |
| `messages:read:open` | `messages.page` for the conversation the person has open, while a plugin surface for it is showing. |
| `messages:read:all` | `messages.page` for any conversation. Shows a warning at install. |
| `contacts:read` | `contacts.search`. Shows a warning at install. |
| `media:read` | `media.read` for raster attachments up to 1 MiB decoded. Shows a warning at install. |
| `storage` | `peppy.storage` (encrypted per plugin, 5 MiB total, values up to 64 KiB). |
| `phone:rules` | `phone.*` host methods for the gateway phone's rules. Shows a warning at install. See [Phone rules](#phone-rules). |
| `phone:sends` | Rules that hold or refuse texts before they are sent. Requires `phone:rules`. Shows a warning at install. |

`origins` lets `peppy.fetch` call those hosts over HTTPS. Install shows a network warning, because a plugin can send what it reads to a declared address.

Plugins cannot send messages, reactions, drafts or read receipts. Clicking a message action passes that one message without any read permission. One-time codes and mirrored phone-notification content are never given to plugins.

Where a one-time code appears in a message body, every copy of it is replaced with `[code hidden]` before any plugin sees the message: in `messages.page`, in a message action's context and in a render context. Nothing else in the body changes.

## Surfaces and handlers

`main.js` calls `peppy.register` exactly once, synchronously, with the handler ids from the manifest:

```js
peppy.register({
  views:            { inbox: { render(ctx) {}, action(ctx, event) {} } },
  conversationTabs: { notes: { render(ctx) {}, action(ctx, event) {} } },
  messageActions:   { translate: { run(ctx) {} } },
  composerActions:  { templates: { render(ctx) {}, action(ctx, event) {} } },
  settings:         { render(ctx) {}, action(ctx, event) {} },
});
```

| Surface | Handlers | Notes |
|---|---|---|
| `view` | `render`, `action` | A navigation view. |
| `conversationTab` | `render`, `action` | `ctx.conversationId` is set. |
| `messageAction` | `run` | `ctx.message` is the one clicked message. A `render` result shows in a popover; later events call `action` on the same message action. |
| `composerAction` | `render`, `action` | `render` opens the popover. An `insert` or `attach` result closes it and goes to the composer. |
| `settings` | `render`, `action` | Settings section, id `settings`. |

`render` returns a UI tree. `action` returns an action result. Handlers are synchronous. A handler that returns a promise is an error.

### Context

`ctx` is `{ surface, conversationId?, messageId?, message?, locale, theme }`. `locale` is the renderer's `navigator.language` (1–35 characters of letters, digits and `-`). `theme` is `"light"` or `"dark"`, the app's resolved theme. `message` is present only for a message action.

### Events

- `{ type: "click", id, itemId? }`: a button click, or a list item (`id` is the item's `actionId`, `itemId` is the item id).
- `{ type: "change", id, value }`: a switch or select changed outside a form. Text inputs outside a form send nothing.
- `{ type: "submit", id, values }`: a form was submitted, with every input in it.

### Results

| Result | Meaning |
|---|---|
| `{ kind: "none" }` | Nothing to do. |
| `{ kind: "render", tree }` | Show a tree in a message action popover. |
| `{ kind: "insert", text }` | Composer action only. Adds text to the composer. Never sends. Works in network conversations too. |
| `{ kind: "attach", name, mediaType, bytesBase64 }` | Composer action only. Adds an image (PNG, JPEG or WebP, ≤ 1 MiB decoded). Refused in network conversations. |
| `{ kind: "notice", tone, text }` | A short message (`info`, `warning` or `error`, ≤ 280 characters). |
| `{ kind: "copy", text }` | Copies text with the native clipboard. |
| `{ kind: "open", conversationId }` | Opens a conversation. Only an id the plugin received from the host is honoured. |

## UI trees

A tree is `{ version: 1, root }`. Build nodes with `ui` from `@peppy/plugin-sdk/ui`, or write plain JSON.

Nodes: `stack`, `row`, `heading` (level 2 or 3), `text`, `list`, `table`, `keyValue`, `badge`, `button`, `link` (https only), `textInput`, `select`, `switch`, `form`, `divider`, `empty` and `image` (a package path, which the app turns into an inline `data:` URL).

Text is always text. There is no HTML and no way to draw outside the host frame.

The host frame already shows the plugin name and the surface title, so do not repeat that title as the first heading; start with the content or a short muted line instead.

```js
peppy.ui.tree(
  peppy.ui.stack([
    peppy.ui.heading(2, "Recent"),
    peppy.ui.list([{ id: "c1", title: "Alex", actionId: "open-conversation" }]),
    peppy.ui.button("refresh", "Refresh", { variant: "secondary" }),
  ]),
);
```

Ids (`button`, `textInput`, `select`, `switch`, `form`) match `^[A-Za-z0-9_-]{1,64}$` and are unique in the tree. A list's `actionId` must not equal any other node id. Forms do not nest.

## Host methods

`peppy.host.call(method, args)` is synchronous and returns the result. A refusal throws `PeppyHostError` with `code` and `message`.

| Method | Permission | Arguments | Returns |
|---|---|---|---|
| `context.current` | none | `{}` | `{ surface, conversationId?, messageId? }` |
| `conversations.list` | `conversations:list` | `{ limit?: 1–100 (default 50), cursor? }` | `{ items, nextCursor? }`. Network conversations carry `source` (`kind`, `network`, `accountId`, `label`). Carrier ones have none. |
| `messages.page` | `messages:read:all`, or `messages:read:open` for the open conversation | `{ conversationId, before?, limit?: 1–100 (default 50) }` | `{ items (newest last), nextBefore? }`. Messages in network conversations carry `source`. |
| `contacts.search` | `contacts:read` | `{ query: 1–100 characters, limit?: 1–50 (default 20) }` | `{ items }` |
| `media.read` | `media:read` | `{ attachmentId }` | `{ attachmentId, mediaType, byteSize, bytesBase64 }` |
| `storage.get` | `storage` | `{ key }` | `{ value }` |
| `storage.set` | `storage` | `{ key, value }` | `{}` |
| `storage.remove` | `storage` | `{ key }` | `{}` |
| `storage.keys` | `storage` | `{}` | `{ keys }` |
| `fetch.request` | the URL's origin is in `origins` | `{ url, method?, headers?, body? }` | `{ status, headers, bodyText }` |
| `phone.gateways` | `phone:rules` | `{}` | `{ items: [{ gatewayId, label? }] }` |
| `phone.rules.get` | `phone:rules` | `{ gatewayId }` | `{ rules?, status?, phoneEnabled? }`. `rules` is absent when this computer has no rule set on that phone, including after a withdrawal. |
| `phone.rules.set` | `phone:rules`, plus `phone:sends` or `messages:read:all` when the rules need them | `{ gatewayId, rules }` | `{ changed }`. Refused during `render`. |
| `phone.rules.clear` | `phone:rules` | `{ gatewayId }` | `{ changed }`. Refused during `render`. |
| `phone.matches.page` | `phone:rules` and `messages:read:all` | `{ gatewayId, before?, limit?: 1–100 (default 50) }` | `{ items, nextBefore? }`. Each item has `ruleId`, `trigger`, `outcomes`, `atMs` and optional `messageId` and `commandId`. |

Shortcuts: `peppy.storage.get/set/remove/keys` and `peppy.fetch(url, { method, headers, body })`.

## Phone rules

Phone rules let a plugin sort incoming texts on a gateway phone. They can also hold or refuse texts that the phone is about to send. The phone runs the rules. Plugin code never runs on the phone.

Rules are fixed JSON, not code. The phone checks each rule set against the limits below. A set it rejects is reported as invalid, and it runs nothing.

### What the phone does and does not do

- It never runs plugin code.
- It never sends a text. A rule can hold or refuse a send, but it cannot start one.
- It never acts on a text that carries a one-time code.
- It never moves a conversation out of Spam or Archived.
- A hold window lasts at most 5 hours (300 minutes).
- A held text goes out on the phone's first sync after its window ends. That can take up to about 15 minutes.
- A carrier text that is still unsent 6 hours after the gateway received it fails as late, as it would without a rule.

### Permissions

- `phone:rules` lets the plugin write rule sets. On its own, it gives the plugin nothing derived from messages.
- `phone:sends` lets a rule hold or refuse texts. It requires `phone:rules`.
- A rule set also needs `messages:read:all` when a rule has an `address` or `bodyContains` condition, or the `recordMatch` action. `phone.matches.page` needs `messages:read:all` too. The phone writes a match record only for a rule that has `recordMatch`.

The harness applies the same permission checks, so a test shows the refusals that these permissions cause.

### Rule JSON

A rule set is an object with a `rules` array. Each rule has an `id`, a `trigger`, one to four `conditions` (at most one of each type) and one to four distinct `actions`. A `transport` condition (`sms`, `mms` or `rcs`) is allowed only on a `sendDispatch` rule.

A `messageReceived` rule runs when an incoming text arrives. It can use `archive`, `pin`, `markSeen` and `recordMatch`:

```json
{
  "id": "bank-statements",
  "trigger": "messageReceived",
  "conditions": [
    { "type": "address", "anyOf": ["My Bank"] },
    { "type": "bodyContains", "anyOf": ["statement ready"] }
  ],
  "actions": ["archive", "markSeen", "recordMatch"]
}
```

A `sendDispatch` rule runs before a text is sent. It must use exactly one of `holdSend` or `refuseSend`, and a `holdSend` rule needs a `timeWindow` of 1 to 300 minutes:

```json
{
  "id": "hold-early-weekend",
  "trigger": "sendDispatch",
  "conditions": [
    { "type": "timeWindow", "startMinute": 0, "endMinute": 300, "weekdays": ["sat", "sun"] },
    { "type": "transport", "anyOf": ["sms", "mms"] }
  ],
  "actions": ["holdSend"]
}
```

Times are minutes after local midnight, so `480` is 08:00. A window may cross midnight. An empty `weekdays` list means every day.

### Limits

| What | Limit |
|---|---|
| Rules in one rule set | 32 |
| Conditions in one rule | 4, at most one of each type |
| Actions in one rule | 4 |
| Entries in an `address` condition | 200, each up to 64 characters |
| Phrases in a `bodyContains` condition | 16, each 2 to 120 characters |
| Serialized rule set | 32 KiB (32,768 bytes) |
| Hold window | 1 to 300 minutes |
| Body text that `bodyContains` checks | the first 4,000 characters |
| Rule writes | 10 per minute for each plugin |
| Rule sets a phone runs | 16. Any others report `over_limit`. |
| Match records kept | 500 for each plugin, gateway and writing computer |

### Ownership and switches

- Each computer keeps its own rule sets. `phone.rules.get` returns only the rules this computer wrote.
- An unchanged rule set writes nothing.
- The host withdraws the rule sets this computer wrote for a plugin when the plugin is disabled or removed, when it is no longer approved, when an update or grant change leaves it without a permission its rule set needs, and when this computer can no longer read a rule set it wrote. Such a set is kept only while the plugin holds `phone:rules`, `phone:sends` and `messages:read:all`.
- After a withdrawal, `phone.rules.get` returns no `rules`. The plugin should set its rules again when it is ready.
- The phone lists each plugin's rules as one entry for each computer that wrote them, and its owner can switch an entry off. A switched-off entry stays off when a newer rule set is written, until someone switches it on at the phone.
- A write does not change the phone's master switch. `phone.rules.get` reports that switch as `phoneEnabled`.

```js
const result = peppy.host.call("phone.rules.set", { gatewayId, rules });
```

Error codes: `permission_denied`, `invalid_args`, `not_found`, `stale`, `limit_exceeded`, `unavailable`.

## Limits

| What | Limit |
|---|---|
| Package, packed | 20 MiB |
| Package, unpacked | 40 MiB |
| Files | 500 |
| One file | 4 MiB |
| `main.js` | 1 MiB |
| Icon | 256 KiB |
| UI tree | 2,000 nodes, depth 12, 256 KiB serialized |
| Text strings | 4,000 characters unless a field says otherwise |
| One `render` or `action` call | 2 s wall time |
| `action` or `run` result | 1.5 MiB serialized |
| `attach` bytes and `media.read` | 1 MiB decoded |
| Image in a tree | ≤ 512 KiB after the app turns it into a `data:` URL; the whole tree ≤ 4 MiB after that rewrite |
| Labels and titles | 120 characters |
| Memory per plugin | 64 MiB |
| Storage | 5 MiB per plugin; each value ≤ 64 KiB; keys match `^[A-Za-z0-9._:-]{1,128}$` |
| `fetch` | HTTPS to declared origins; response ≤ 1 MiB; within the call's remaining time (≤ 2 s) |

If a plugin traps, runs out of time three times in 60 s, or exceeds its memory, Peppy stops it and shows "Stopped" with a Reload button.

## Check and pack

```sh
peppy-plugin check <dir>                    # validate the manifest, limits and handler ids
peppy-plugin pack <dir> --out <file.zip>    # write a deterministic ZIP
```

- `check` exits `0` when the package is valid, `1` when it is not (each problem is printed), and `2` for usage errors. It loads `main.js` in the harness and compares the handler ids with the manifest.
- `pack` runs the same checks and refuses to write a ZIP for an invalid package. The ZIP has `peppy-plugin.json` at its root, entries sorted by name, fixed timestamps (1980-01-01) and deflate compression. Packing the same folder twice gives the same bytes. The ZIP must be written outside the plugin folder.
- Keep tests and other development files out of the plugin folder: `pack` takes every regular file in it.

**Trusted input only.** `check`, `pack` and the harness run `main.js` in Node on your machine.
Run them on code you trust, in a directory whose contents and parent directories you control.
The packer checks file types, links, and size limits and uses the same bytes for validation and
the archive. Its path checks do not protect against another process replacing a parent directory
during collection.

## Test harness

`@peppy/plugin-sdk/harness` runs `main.js` in a `node:vm` context that has only the `peppy` global:

```ts
import { readFileSync } from "node:fs";
import { createHarness, HostCallError } from "@peppy/plugin-sdk/harness";

const harness = createHarness({
  manifest,                       // the parsed peppy-plugin.json
  source: readFileSync("main.js", "utf8"),
  host(method, args) {            // answers host.call, storage and fetch
    if (method === "conversations.list") return { items: [] };
    throw new HostCallError("not_found", `no fake for ${method}`);
  },
});

const tree = harness.render({ kind: "view", id: "inbox" });
const result = harness.action({ kind: "view", id: "inbox" }, { type: "click", id: "open-conversation", itemId: "c1" });
const note = harness.run({ kind: "messageAction", id: "translate" }, { message: sampleMessage });
```

- `createHarness` throws `PluginHarnessError` if `register` is missing or called twice, or if its ids differ from the manifest.
- Results are validated with the same rules as `check`. Invalid output throws `PluginHarnessError` with code `invalid_output`.
- The harness refuses host calls that the manifest does not grant (`permission_denied`) and `fetch` to undeclared origins. It does not hold data: your `host` function does.
- A handler that runs past `timeoutMs` (default 2000) throws with `stopReason: "timeout"`.
- A message action's `run` returning `render` opens its popover. Later `action` calls for that message are allowed while it is open. Any other `run` or `action` result closes it, and events sent to a closed popover throw `invalid_request`.

The harness is a test convenience, not the security boundary, and it runs trusted local source only. The desktop app runs plugins in a stricter sandbox with its own engine, memory and CPU limits, and no host realm. Do not rely on the harness to keep untrusted code contained.

See `test/hello.test.ts` for tests that use the fake host.

## Install in Peppy

1. Open **Settings → Plugins** and choose **Add plugin**.
2. Pick the plugin folder or its ZIP.
3. Read the review. It lists what the plugin can read, what it can connect to and what it adds. Packages are not signed.
4. Approve it. A new plugin always needs approval. An update that adds permissions or origins asks again. A lower version is refused.

Plugins are unavailable in the browser app and in the Mac App Store build.

## Types

`types/peppy.d.ts` holds the contract types (copied from `packages/generated/src/plugins.ts`) and the `peppy` global. Reference it from your plugin's `tsconfig.json`:

```json
{ "compilerOptions": { "types": ["@peppy/plugin-sdk/types"] } }
```

Refresh the copy after the contracts change:

```sh
pnpm --filter @peppy/plugin-sdk sync-types
```

The test `test/types.test.ts` checks the copy against the generated file.

## Development

```sh
pnpm --filter @peppy/plugin-sdk build       # compile src/ to dist/ (also runs on pack)
pnpm --filter @peppy/plugin-sdk test
pnpm --filter @peppy/plugin-sdk typecheck
```

Tests live in `src/` and `test/`. The CLI runs from `dist/`, so build first.

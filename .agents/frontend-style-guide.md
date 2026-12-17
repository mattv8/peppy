# Peppy desktop and account website frontend style guide

Reference for the Tauri desktop UI: a dense, bounded workbench in the VS Code
Modern palette, with a coral accent and locally bundled Droid Sans. Ragtime is
visual intent only; do not import from it. Keep the compact 4px rhythm.
Security, data, and evidence rules live in [domain guidance](AGENTS.md).

Use semantic elements and layout to separate values rather than concatenated
dot, bullet, pipe, or dash separators. Use a `dl` for term/value pairs, a `ul`
for lists, and spaced spans or badges for inline facts. Plain-text-only
labels, options, and notifications use prose or commas.

## Progressive disclosure and plain language

Applies to all Peppy screens: desktop, browser, account website, Android and iOS,
not just Settings.

- Show primary actions, current status and everyday choices first. Put secondary
  controls, detailed diagnostics and uncommon options on clearly named details
  pages or behind disclosure.
- Put an (i) immediately after the relevant label for optional help. Clicking or
  tapping opens a titled modal dialog, scrollable if needed, with explicit
  dismissal. Do not substitute long inline helper paragraphs or hover-only
  tooltips. Preserve an accessible contextual name, keyboard, TalkBack and
  VoiceOver access, and platform touch targets.
- Write for average users: use short familiar words and direct, actionable state
  messages. Prefer concrete user effects over implementation terms such as
  reconciliation, acquisition, provider scan or vault recovery capacity. Keep
  standard terms such as SMS/MMS when clearer than vague alternatives. Do not
  promise connection, progress or completion without state evidence.
- Keep urgent failures, pending approvals and needed next steps visible in root
  summaries. Keep full required permission, privacy, security and consent
  disclosures at the point of decision, not behind (i). Never obscure destructive
  consequences.

## Source ownership

| Source | Owns |
|---|---|
| `packages/desktop-ui/src/peppy-tokens.css` | `--peppy-*` tokens, local font, reduced motion |
| `packages/desktop-ui/src/styles.css` | Shared titlebar, panes, composer, resize, status styling (legacy aliases are compatibility only) |
| `packages/desktop-ui/src/index.tsx` | `AppTitlebar`, `Panel`, `StatusPopover`, `ConnectionDot`, composer, recipient panel |
| `packages/desktop-ui/src/phone.ts` | Shared phone validation and formatting |
| `apps/desktop/src/App.tsx`, `status.ts` | Shells, views, drafts, persistence, status details and severity |
| `apps/desktop/src/app.css`, `settings.css` | Desktop chrome and settings cards |
| `apps/desktop/src-tauri/src/window_chrome.rs`, `material_state.rs`, `tray.rs` | Native window geometry, deferred show, and composer lifecycle |
| `apps/desktop/src-tauri/tauri.conf.json`, `tauri.macos.conf.json` | Opaque main-window configuration |
| `peppy-platform/web/src/web.css` (private) | Account website styles; consumes `--peppy-*` tokens, adds no token values. |

## Surfaces and themes

- **Tier 1, desk:** opaque window background with a solid or subtle tonal fill.
- **Tier 2, docked:** rail, titlebar, thread list, conversation, contacts, and
  settings. Structural borders, full legibility, no blur. Settings cards are opaque.
- **Tier 3, floating:** opaque composer, recipient rail, popovers, pickers, and
  dialogs. Never blur a full scrolling list.
- **Modal backdrop exception:** an open `.peppy-modal` blocks the app, so its
  backdrop may blur the whole window, scrolling lists included. The panel stays
  opaque. The `--peppy-backdrop-*` tokens turn the blur off and make the veil
  near-opaque without backdrop-filter support, with reduced transparency, and in
  the native Linux app; forced colors use `Canvas`.

Preserve the composer's opaque gutters and fade, read-visibility geometry,
recipient-rail boundaries, pane resizing, and saved layouts when restyling.

- Use `--peppy-*` tokens for themeable values in touched styles. Read exact
  values from `peppy-tokens.css`; this guide does not copy them.
- Shells carry `theme-system`, `theme-light`, or `theme-dark`. Light values
  appear in both `.theme-light` and the system-light media rule; keep them in sync.
- Floating surfaces use opaque theme tokens. Forced colors use system colors and
  no shadows. Reduced motion disables animation, except live status indicators marked `data-motion="live"`, which slow down and never move position (mark only the smallest indicator element, slow spinners with `--peppy-motion-live-spin`, and give any other animation inside a live element its own reduced-motion `animation: none`).
- Theme overrides target the shell element carrying the theme class, not a
  descendant of it or an assumed theme on the document root.
- A fallback must stay readable and never leave a transparent, blank shell.
- Bundle fonts and assets locally. The CSP stays `default-src 'self'`; add no
  remote sources. Treat display timestamps as opaque strings.

## Conversation tone contract

- Conversation identity uses the existing normalized seed and 120-slot palette.
  Manual choices override a slot for that seed; Automatic removes the active
  override through a retained encrypted sync record. Neither choice edits a
  phone's contact book.
- Incoming 1:1 bubbles match the conversation avatar's tone. Group bubbles use
  the sender's normalized address, with the group seed as fallback. Outgoing
  bubbles use the self-bubble theme tokens, which default to the coral accent.
- `packages/desktop-ui/src/tone.tsx` owns tone resolution. Theme palettes retain
  stable slot identities and supply matching foreground colors with at least
  4.5:1 text contrast. Do not resample the existing avatar palette to add a preset.
- `--peppy-tone` and `--peppy-tone-text` are element-local base values. Derive
  bubble surface, foreground and border tokens on the colored element, where
  CSS variable references can resolve its seed-specific values. Set an explicit
  foreground on neutral attachment surfaces nested inside colored bubbles.
- The contact editor's color preference targets the saved primary number and
  saves immediately, independently of contact Save/Cancel. Unsaved number edits
  must not silently retarget the color preference. Disable the picker when no
  saved number is available.
- Color preferences are vault-scoped. Locked snapshots omit the override map;
  absence of the optional map alone is not a lock signal. Use explicit session
  and app-lock guards for mutations, and discard stale UI completion state
  when the session or target changes.

## Titlebar status and chrome

- Main `Panel.status` carries sync, carrier disclosure, and connection state.
  `StatusPopover`, opened from the rail dot, shows full wrapped details. The
  main titlebar has no status pills.
- Composer and floating-head headers show only a read-only `ConnectionDot` with
  the full `Connection: <connectionText>` label. They never show sync or carrier
  disclosures.
- These disclosure strings stay exact and untruncated: `Device sync encrypted`,
  `Device sync key mismatch`, `Device sync not unlocked`, and `Carrier SMS/MMS not
  end-to-end encrypted`.
- App-drawn platform-appropriate chrome. The one exception is the macOS main window, which
  uses native overlay traffic lights (`titleBarStyle: "Overlay"`) so the OS tile menu and
  window managers work; `AppTitlebar` reserves their 76px slot with a non-interactive spacer
  (`nativeWindowControls`). Composer windows, head panels, Windows and Linux stay app-drawn.
  Close paths use `closeAfterSave` or the native `CloseRequested` lifecycle, and a draft
  flush failure keeps the window open. A close, quit, or lock first waits up to 6
  seconds (`CLOSE_SEND_WAIT_MS`) for an in-flight send and any in-flight reactions to
  settle, under one bound; a refused send keeps the window open with only its composer
  "Not sent" notice; a refused reaction, or a send or reaction still running at the
  bound, keeps the window open with a warning banner, not a draft-save error. The webview
  answers such a request with the reason `send`, so the native "Drafts were not closed"
  dialog is not shown for a window and a quit or account switch gets its own wording. Collapsing
  a floating chat panel does not wait: it hides the panel once the send has been handed
  to the host, and the flush skips the draft held behind that send. The detached
  composer is not a second main window.

## Icons and compose

- Lucide icons only, through `desktop-ui` re-exports. No direct Lucide dependency
  in app packages. Keep each platform's window-control conventions.
- The in-place compose action is in the thread-list toolbar in side-rail mode;
  it is in the titlebar in titlebar navigation or when the list is hidden,
  collapsed, or another view is selected. With no conversation selected, a
  centered empty-state `New conversation` CTA may coexist with either and
  invokes the same in-place draft action.
- `AppTitlebar.onNewMessage` is passed only in titlebar mode or when the list is
  inaccessible; otherwise it stays `undefined`.
- In-place compose uses `MessageSquarePlus`. The separate detached action,
  labeled `New message window`, uses `SquarePen`.

## Settings

- Category navigation beside one scrolling column of cards. Scroll position
  selects the category through anchors and `aria-current`, not tabs, since several
  sections can be visible together. Omit categories without content. Keep
  `data-settings-section` values.
- Do not add settings search, settings QR, QR save, credential-file onboarding,
  credential export, or database-reset UI.
- Secondary controls sit behind disclosure. Pending drafts and in-flight actions
  survive toggles; async failures and capability states stay visible.
- On submit, reveal validation errors before focusing a hidden field. A known
  host error focuses its matching field; an ambiguous edit error reveals
  populated groups without moving focus.
- Setup follows the server-advertised deployment mode. Never route a community
  browser into hosted sign-in because an outer UI preference defaults to Hosted.

Settings controls:

- An on/off preference is a switch, never a checkbox: a `.settings-control-row`
  with the label on the left and `.settings-switch` (a checkbox with
  `role="switch"` and `aria-checked`) on the right, and any hint below it linked
  by `aria-describedby`. `#settings-view` styles every switch, so add no
  per-section switch CSS. Keep checkboxes only for acknowledgements and consent
  (enrollment codes match, MCP custody consent, delete confirmation) and for
  multi-select lists (MCP scopes).
- Two or three mutually exclusive choices are option cards: a
  `fieldset.settings-option-cards` with a legend and an optional hint, and a
  `.settings-option-card-list` of `<label>` cards that each wrap a real radio.
  Cards sit side by side and wrap to one column when narrow (`auto-fit`,
  `minmax(176px, 1fr)`). A choice's description stays visible in its card and is
  the radio's accessible description, not part of its name. Do not stack bare
  radios. A plain list of values that needs no description, such as Theme, stays
  a `select`.
- Actions size to their label and sit at the end of a `.settings-action-row`
  (`.settings-action-row-copy` on the left, `.settings-action-row-actions` on the
  right, wrapping cleanly when the card is 420px or narrower). A settings card
  stretches its children, so direct card actions get `justify-self: start` (or
  give standalone actions `justify-self: start` or put them in a row). Only
  provider sign-in buttons may span the card: they span one column when narrow
  and may sit in two columns when the card is 560px or wider.
- Pair a `.settings-control-row` with its `.settings-hint`,
  `.settings-field-hint`, or `.settings-note` inside `.settings-setting-group` so
  they stay grouped with a tight 2px gap rather than separating at the card's
  row gap.
- A section-level refresh is an icon button (`RefreshCw`) at the end of the
  section heading, with an accessible name and `aria-disabled` while loading.
- Leaving the app for Peppy's website is a link (`.link-button` with an
  `ExternalLink` icon), not a button. Its sign-in or handoff note is 12px
  secondary text below it.
- A quantity against a limit reads "X of Y used" with a decorative
  (`aria-hidden`) bar below. The bar is accent below 90%, warning from 90%, and
  error when full. It turns muted when the figures are stale, and is omitted
  when they are invalid. Show the limit once and explain how it is made up
  ("50 GB included + 20 GB add-on storage") rather than listing values derived
  from each other.
- Account deletion and other irreversible actions sit last in their card, in a
  row with a danger-tinted border: the consequence on the left, and a compact
  solid `.destructive-button` on the right that opens a confirmation dialog.
- Notes, hints, and status text inside cards use the 12px secondary size,
  including in nested subsections. Separate subsections within one card using
  `.settings-subsection` (a top-bordered section with an `<h3>`), not a nested
  card.
- Use `.settings-badge` (with optional `data-tone="success"` or
  `data-tone="accent"`) for inline status labels inside Settings cards. Never
  concatenate `·` separators in Settings cards; separate facts with layout,
  `<dl>`/`<ul>`, spaced spans, or badges.
- Scroll to a Settings section or subsection with `scrollSettingsSection`
  (`apps/desktop/src/settings/scrollToSection.ts`) so only `#settings-content`
  scrolls; never call `scrollIntoView` or `window.scrollTo` inside Settings.

## Account website admin lists

- One row per record in a table. Record identity (for example, email) sits in
  the first column, a text status badge follows, and row-scoped actions end the
  row. Badges carry text; color is never the only signal.
- Destructive row actions confirm inline in the same row, stating consequences,
  with explicit confirm and Cancel. Do not use a modal.
- One add bar sits above the table. It accepts one or many values separated by
  commas, whitespace, or newlines. Validation errors appear inline on the
  affected row where draft rows exist; otherwise in the page alert.
- Offer no reorder controls for unordered sets. Show ordering UI only when the
  server persists order.
- Secret entry (vault phrase) is a single row: one password field and its primary
  action. Secondary recovery flows, such as re-encrypt after vault rotation, sit
  behind `<details>` disclosure.
- Show capacity as `N / max` in the page header, next to the lock action.
- Dense sizing: 28px controls and about 34px rows on fine pointers.
  `@media (pointer: coarse)` restores 44px targets. Below 600px, row actions wrap
  beneath the record instead of overflowing.
- Remove retired one-time migration steps from the UI once the server no longer
  needs them. Keep no dead reconciliation sections.
- Keep the vault phrase in the page's transient secret handling: clear inputs
  and decrypted rows on lock, page exit, and session change.
- Give the page, table, rows (`<prefix>-<durable id>`), confirmation regions, and
  forms stable ids or `data-*` attributes.

## Enrollment UI

Stable stage and QR hooks live in [SetupLanding](../apps/desktop/src/setup/SetupLanding.tsx).
Protocol rules are in [domain guidance](AGENTS.md).

- Two enrollment QR purposes, each shown by one side and never in Settings.
  **`connect_phone`** is shown by the existing owner on first setup or from
  **Add phone** while the owner has no phone; the new phone scans it.
  **`connect_computer`** is shown by the unconnected desktop or browser in its
  own setup; an existing owner phone scans it, and the owner approves there.
  Neither QR has a Save action or is a credential or approval. The
  `connect_computer` payload necessarily includes its invitation secret, so do
  not describe that secret as absent from the renderer.
- For `connect_phone`, rotate only near or after expiry, or when the requested
  method changes. Never rotate while verifying a claimed phone.
- **Enter Vault key phrase on phone** switches a waiting `connect_phone`
  invitation to the shared-secret method before revealing the Vault key phrase.
  It does not apply to `connect_computer`. **Set up phone later**
  cancels only the invitation and is remembered per origin.
- After claim, show the SAS and require the owner's explicit checkbox before
  approval. After approval, never offer **Start again** or a replacement, even if
  the server reports expiry first.
- A cancellation racing a claim must preserve verification (`SetupLanding.test.tsx`).

Secret handling:

- **Native desktop:** the setup code is requested only for token-protected first
  claim, and the admin password comes from a native secure prompt. The Vault
  key phrase stays native and is shown only in a native dialog (**Copy Vault
  key phrase**). Phone approval uses the active Rust client's verified handoff
  capability without a secret prompt; recovery may use the protected binding
  secret when that capability is unavailable. Desktop computer enrollment, as
  the recipient, must not prompt for the Vault key phrase during activation.
- **Browser:** the generated Vault key phrase is shown once and needs a save
  acknowledgement. DOM prompts are reachable by same-origin JavaScript and must
  not be described as native secure. Keep values out of shared React snapshots.
  Clear secret fields after use.
  Phone approval invokes worker-private Rust capability, not a DOM secret prompt.
  Browser computer enrollment activates from the verified handoff without a
  Vault key phrase prompt. Browser restart asks for the Vault key phrase unless
  the user selected **Remember on this browser** during a manual unlock. Keep that
  checkbox unchecked by default and show the browser-profile access warning even
  when unchecked. Enrollment does not enable it. Lock and sign-out attempt to
  forget recovery; never claim they or device revocation protect an offline or
  copied browser profile.
- App-lock credentials are a separate native gate. See
  [native enrollment](../apps/desktop/src-tauri/src/enrollment.rs),
  [app lock](../apps/desktop/src-tauri/src/app_lock.rs), and
  [browser bridge](../apps/web/src/browser-bridge.ts).

Community first setup shows the server-advertised mode. Open claim shows no
setup-code input; token-protected claim shows it, citing `PEPPY_SETUP_TOKEN`.
Keep the setup code, administrator password, and Vault key phrase distinct.
Show no recovery or reset control. Web-only **Manage server** shows device status
and read-only storage, quota, and retention, with no pairing QR or database reset.

Local lock is off by default, protects local UI access only, and applies on the
next launch. Native dispatch enforces it; a React overlay is not a security gate.
It does not replace account authorization, device credentials, or the vault shared
secret. Native code sanitizes locked snapshots and suppresses plaintext in
notification previews and floating heads.

## Windows, drafts, and layout

- The main window owns rail, list, and conversation. The composer window is a
  focused conversation surface with draft recovery and close behavior of its own.
- `peppy.layout.v1` is shared by both windows. Read it defensively, clamp at
  render time, and persist only explicit resize or rail moves. Merge only changed
  keys so one window does not erase the other's settings. Never persist a
  viewport-clamped value.
- The composer overlays the conversation: `#message-list` reserves space from
  `--composer-overlay-height`. The visibility observer is rooted at the list with
  a negative bottom `rootMargin`, and is recreated on height change without
  resending seen IDs. A message is read only when actually visible.
- The composer resize handle uses `resize-handle resize-handle-vertical
  composer-resize-grip`, which replaces the default handle classes.
- Composer statuses render only in `#composer-inline-status` on the toolbar,
  after the route badges. Pass non-draft statuses to `Composer` as
  `statusItems` (`InlineStatusItem` from `@peppy/desktop-ui`) in priority order;
  `InlineStatus` truncates the first, counts the rest as `+N`, and shows full
  text, details and actions in an anchored popover. There is no status row above
  the toolbar. See the mobile style guide's composer status section.
- The remote contact's typing state is a trailing synthetic row in `#message-list-content` (`#typing-indicator`, an `aria-hidden` incoming bubble with three animated dots), after real messages and queued sends. It is never in the composer and never part of the message timeline or sender runs. One-to-one rows show no avatar, so the real message lands in the same place. Groups show the typer's avatar and tone for one typer, a neutral bubble for several, and the typing label beneath.
- The row renders only when the list ends at the live tail: not in detached history, empty threads, read-only groups, loading, or other tabs. The existing near-bottom stick reveals it above the composer overlay and never moves a reader of older history.
- Typing announcements stay in the sr-only `#typing-announcer` outside the log. The composer toolbar keeps only its spacer and the `data-typing-send` attribute for the user's own typing.
- Floating heads (macOS and Windows; Linux has no heads) show typing in the unread badge slot. A three-dot pill replaces the count while a contact types in that conversation, and the count returns afterward. Only conversations whose typing arrives through the Google Messages link show it. Groups show the pill with no typer identity. The head stays one element: its label and tooltip gain ", typing" after the name, with one wording for groups and one-to-one. Nothing is announced, and the pill is not a separate element. Reduced motion pulses opacity 0.45–0.9 over 2.4s with no movement; with Increase Contrast or High Contrast as well, the dots are static at full opacity. Timing belongs to [heads_runtime.rs](../apps/desktop/src-tauri/src/heads_runtime.rs). The head's bounce differs from the in-conversation dots, which pulse opacity only, on purpose. Unit-tested only; not seen running on macOS or Windows (see Native and fixture limits).
- A message that failed to send from a conversation shows a `!` in that head's badge slot (the count badge's red fill, white text and one-digit size) until the panel is opened. The focused main window showing that conversation also clears it for a failed message, but not for a refused send, whose "Not sent" notice lives only in the panel. It outranks the unread count but not the typing pill, and the head's label and tooltip gain ", send failed" after the name (and after ", typing") while the unread count stays in them. The marker covers a send or reaction refused while the panel was hidden, a latest outgoing message whose delivery failed or is unknown, and otherwise this device's newest not-sent or unknown reaction request when it is newer than the conversation's newest message (5 minutes of clock skew allowed). A refusal that lands while the panel's collapse is still pending counts as hidden. The acknowledged failed message is saved with the head's pin, so that marker does not return after a restart or unlock; a refusal is kept in memory only. Rules belong to [heads_runtime.rs](../apps/desktop/src-tauri/src/heads_runtime.rs). Unit-tested only; not seen running on macOS or Windows.
- On macOS the floating chat panel accepts the first click (`accept_first_mouse`), so one click on an inactive panel both activates it and acts. The main window and the separate composer window keep standard activation. A composer window later turned into a panel keeps the setting it was created with. Not seen running on macOS.
- On macOS the floating chat panel and the media viewers it opens sit at AppKit's floating window level (3), the heads' level, through [window_level.rs](../apps/desktop/src-tauri/src/window_level.rs). Tauri's always-on-top would put them at level 5, above every other app's floating window, so a browser picker such as Choosy, which opens at level 3 under the pointer, would draw behind the panel. A floating window that another app opens later shows in front of the panel. Browser windows still open behind it. Not seen running on macOS.

## Message reactions

- The reaction bar is the one hover-revealed control in the message list. Hover only reveals it: the same bar opens from the roving message tab stop (Enter or R), from a tap on a text bubble, and from a long-press on media. Nothing in it is available by hover alone. Focus that follows a mouse press or a tap, until the next non-modifier key press, never opens the bar, so a click never keeps it open. Focusing or activating a link or button inside a bubble never opens the bar, including from the keyboard or VoiceOver. Code lives in `apps/desktop/src/reactions/`.
- One `#message-reaction-layer` is portaled outside `role="log"` with `position: fixed`, so opening it never changes row height or width (read visibility and scroll anchoring depend on row geometry). A fine-pointer bar sits on the message's top edge, or else below the bubble or its chips. It overlaps only the bubble's border and padding (at most 16px), so it never covers the bubble's own text or controls; it can still reach the neighbouring row's chips and meta line. A photo or video has no padding, so its bar keeps up to 16px on the media's edge, short of any link in it and of a video's caption or buttons. When neither edge has room, a bar opened by hover stays hidden. A fine-pointer bar opened by keyboard focus, Enter or R, or the emoji field instead clamps between the list top and the composer top, over the message. Touch bars sit above the bubble and flip below; they never straddle it.
- Announcements go to the persistent `#reaction-announcer` (polite) and `#reaction-alert` (assertive) outside the log, not to live regions inside it.
- A pick shows your own chip at once as pending (native: pending chip and busy pill; text: the "sending as a text message" chip), before the call returns. A second pick on that message does nothing until it returns; a refusal removes the chip and is announced in `#reaction-alert`. A snapshot that arrives during the call is authoritative once the call returns.
- The provisional chip lives in the App-level store `apps/desktop/src/reactions/usePendingReactions.ts`, so it survives leaving the conversation.
- The quick set is fixed (👍 ❤️ 😂 😮 😢 🙏) plus More. More opens a capture field and, only on desktop and only after the field has focus, the OS emoji panel through `open_emoji_picker`. The OS panel returns nothing, so the field takes the first emoji typed into it and always shows the platform shortcut. Accept only what `packages/contracts/fixtures/reaction-emoji.json` accepts.
- Only the user's own native reaction chip is a button. Other people's chips are images with names in their accessible label; `title` is not the disclosure. Pending, removing, not sent and unknown states differ by border style and icon, not colour alone.
- SMS/MMS reactions are sent as ordinary messages that cannot be taken back; the bar omits a visible "Text" tag and conveys the route through its accessible label, the More-emoji capture hint, and screen-reader announcements.
- Reply is the first item in the bar on every route, followed by a divider and the quick emoji. It is left out when the conversation is read-only.
- Reply sets a per-conversation composer chip (`#composer-reply-chip`): a tone avatar and an inset quote, with no left border. Its ✕ and Escape cancel the reply, and both are announced. The chip lives in memory only, so it is never saved with the draft, and an accepted send clears it.
- RCS replies sent through the Google Messages link are real replies. SMS/MMS replies carry the quote as a prefix in the sent text only; a photo-only original shows "Photo" or "Attachment" in the chip and reply line, not in the sent text. Incoming replies show `[data-message-reply-context]` above the bubble, and "Original message not available" when the original is not loaded.
- Approved mockups and the full interaction spec are not in the repository; screenshot-compare any visual change against the shipped fixture states (`fixtureReactionConversations` in `apps/desktop/src/bridge/bridge.ts`).

## Conversation row actions

- Pin, Unpin, Archive, Move to Inbox, Mark as spam and Not spam live in the row menu (`#conversation-row-menu`), never as row buttons, so a stray click can't change a conversation. It opens from a right-click (Control-click on macOS), Shift+F10 or the ContextMenu key on the row, and the row's ⋯ button. A right-click never selects or opens the conversation.
- With a mouse, hovering a row shows only pop-out and a draft's delete. The ⋯ shows for keyboard focus, an open menu or confirmation, and a pending change; on coarse pointers it always shows, at 36px, or 44px at 640px wide or less. A row with no available actions (locked vault or app lock, draft-only) has no ⋯, and a right-click there is left to the platform. Pinned rows show a pin marker that isn't a control.
- Items that confirm end in "…" and open the existing confirmation, anchored to the ⋯. While an update pauses writes or another change is saving, items stay focusable with `aria-disabled` and the reason shows at the top of the menu, not in `title`.
- The menu is an opaque Tier 3 surface like `#conversation-folder-menu`. Code: `packages/desktop-ui/src/ConversationRowMenu.tsx`.

## Floating recipient rail

- For a new conversation, `RecipientPanel` is a separate overlay in
  `#conversation-stage`, not a composer child. The clipped `#recipient-rail-layer`
  ends at the composer's top edge and never covers the input. Default to the left
  edge with a gap above it. Otherwise drag freely; there are no docking grids.
- Keep the panel mounted while moving. Observe the boundary layer too, so
  composer resizing re-clamps without saving.
- Persist exact `{ x, y }` pixels from the conversation top-left as
  `recipientPosition`; accept only finite nonnegative values. Ignore
  `recipientAnchor`. Resize-only clamping and pointer cancellation never save.
- Tokens commit on Enter outside IME, delimiters, blur, and separated paste; typing
  alone does not. Trim and deduplicate in first-occurrence order.
- New entry uses the shared phone helpers: US default, E.164 IDs for new numbers,
  synced IDs unchanged. Validation checks numbering-plan structure, not
  ownership or SMS reachability. Never partially commit a mixed batch. Pending
  text blocks Send until committed or cleared. Chip removal uses stored IDs; an
  explicit empty list clears the draft's recipients.
- Established replies resolve conversation recipients at send time; the new-
  conversation rail must not replace that lookup.

- The rail on an established conversation is closable only when it holds a compose intent and the conversation has history (`composeIntent && !draftOnly`), and during an add-people session. A plain new message has no close control and no Escape-to-close.
- The close control (lucide `X`, top right in `#draft-recipients`, `data-closable="true"`) renders only when `RecipientPanel` gets `onClose`. Its label comes from `closeLabel`: "Close recipients panel", or "Cancel and go back to {name}" when an add-people session returns to its origin.
- Escape, with focus in the grip, the recipient input or the close control and no IME composition, closes suggestions first. Otherwise it closes the rail and stops the event, so the composer's and chat-head panel's Escape-to-collapse does not also run. The group-name field keeps its own Escape.
- Closing ends the compose intent on the host and keeps the composer text and attachments. In an add-people session whose destination has no history, the draft returns to the origin group with the typed text. Otherwise it stays on the conversation its chips name.
- Closing announces "Recipients panel closed.", or "Back to {name}, with your message." after a return to the origin, in `#recipient-panel-announcer`, a `role="status"` element outside the rail, which unmounts on close. The main window and the detached composer each render one. Every announcement carries its own sequence, so a repeated line is read again.
- A refused close, for example while a send is in flight, is a composer draft notice with its own kind, `close-refused`, shown in the composer's inline status. It never uses the top banner.
- `#header-add-people` (lucide `UserPlus`) sits in `#conversation-header-actions`, immediately before `#header-group-details`. It shows in the main window for a group with history that is not withdrawn and not a network conversation, RCS or MMS alike. It is absent from one-to-one, new, withdrawn and network conversations, the detached composer and the chat-head panel. Its label is "Add people".
- On a group that does not accept member changes, the button is a direct toggle. `aria-expanded` is true for the whole add-people session, with `aria-controls="draft-recipients"`, and a second click closes the session.
- App or vault locked: `disabled`. Paused writes, a paused group, or a group with no members: `aria-disabled="true"`, the reason in `title`, and `aria-describedby` pointing at the reason. Activation does nothing.
- On a group that accepts member changes (`canChangeMembers`), the button has `aria-haspopup="menu"` and opens a two-item menu, `#header-add-people-menu`, built on the shared `ActionMenu`. Its `aria-expanded` follows the menu. "Add to this group…" opens the group details dialog on its add field. "Start a new group with more people" starts the add-people session. During that session the button is the close toggle again, with no menu.
- The dialog's "Add someone" field takes one person per add. A group with 20 other people is full and takes no add. A removal must leave at least two other people, so removal is disabled with its note when only two remain. On a capable group each member row except "You" has a remove control with an inline confirmation.
- A change shows on its member's row, or as a pending row after "You" for an add not yet on the roster. Its badge reads "Adding…" or "Removing…" while sending, "Not added" or "Not removed" when it did not go through, and "Couldn't confirm" when Google's answer is unknown. A not-done or unknown entry has an "OK" link that dismisses it. Its accessible name is the same "OK", and the change's badge and detail describe it (`aria-describedby`). Entries stay visible and dismissable when the group stops accepting changes; they are hidden only while the app or vault is locked. The roster changes only when a snapshot shows the change.
- A refused add (the core answers `accepted: false` at once) shows as a local "Not added" row with its reason, and keeps its chip. A request the app could not send (the call itself fails) keeps an add's chip and shows "Peppy couldn't send this to your phone. Nothing changed. Try again." in `#group-member-add-error`; a remove whose call fails shows that same line as its local "Not removed" row.
- While this device has a change in flight for the active group, or the host reports `memberChangeSettling`, Send is held. The Send button is natively `disabled`, with "Waiting for your phone to update the group…" as its tooltip (`title`) and `unavailable-hint` as its description, and the composer shows `#composer-group-member-sending`. The guard sits at the top of `send()`, so no send path queues a message in that window. Typing and the saved draft are unaffected. The host flag is the only source; the App has no timer for the hold.
- Dialog announcements go to `#group-member-change-status` (polite, for sending and done) and `#group-member-change-alert` (assertive, for not done and unknown), inside the dialog, because the modal makes outside regions inert. Each announcement is its own keyed node, so a repeated line is announced again.

## Contacts view

- Keep each phone's contact book distinct. Never silently merge books or shared numbers.
- Edits are requests to the owning phone: show pending, conflict, approval,
  expired, and unavailable states, never an optimistic OS write. Local forget
  hides a book and never deletes OS contacts.
- Display names and photos never rewrite conversation IDs, draft recipients, or
  notification contents.

## Opaque native windows

- macOS and Windows windows are opaque. Do not enable Tauri private macOS APIs,
  native materials, vibrancy, transparent window flags, or transparent shell
  backgrounds.
- Main, composer, floating-chat-panel, and media-viewer roots use opaque
  `--peppy-surface-*` tokens for every theme. Browser and fixture hosts use the
  same surfaces.
- Main and composer windows start hidden and show after `PageLoadEvent::Finished`.
  Background starts never show explicitly; a second explicit show (tray "Open
  Peppy") during a pending load does.

## Native and fixture limits

- The browser fixture uses realistic data. A `Simulated` badge marks a simulated native
  gateway only. The fixture cannot prove banner delivery or activation, and
  preview preferences stay distinct from encrypted-sync state.
- Floating-head behavior needs native input-region and focus integration. Keep
  the main-window and composer fallbacks; do not infer native behavior from browser CSS.
- The head typing pill needs the same native runtime evidence. Its drawing is
  covered by unit tests only: the macOS drawing has not been seen running, and the
  Windows drawing has not been compiled or run on Windows.
- Browser inspection and builds cover CSS and layout only. Native window behavior
  needs macOS runtime evidence (cold start, bright and dark themes, resizing,
  and fullscreen). Report missing evidence as unverified.
- As of 2026-12-08, the add-people rail, the header button and the in-place member controls have unit tests and jsdom App tests only. Nothing in them has run in the native desktop app, with a screen reader, or against a real group. Known follow-ups: Send is natively `disabled` while held, so it cannot take focus to read its reason, and a focusable `aria-disabled` Send in the shared `Composer` is not built yet. An account with two or more distinct phones gets no link pre-check (one phone with two SIMs counts as one), because the group snapshot does not name the owning phone; a request to an unreachable owner ends as not done.

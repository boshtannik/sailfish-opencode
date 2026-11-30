# Steering: sending while the agent works

**Status:** design agreed 2026-11-19 and revised after review the same day.
Branch `feat/steering`.

## Problem

While a turn runs, the composer is locked (`ChatPage.qml`: `input`,
`attachButton` and `EnterKey` are disabled while `chatPage.busy`, and stop
replaces send). That was a deliberate choice (commit `d1677c0`), but it means
the user cannot correct the agent mid-turn; the only option is to abort.

## What the server does (opencode 2.1.4, commit `68bc26b7da`)

Paths are under `packages/` of the opencode source.

- `POST /api/session/:id/prompt` takes an optional `delivery: "steer" | "queue"`
  and an optional `prompt.id`. Delivery defaults to `"steer"`
  (`core/src/session/prompt.ts:50`, `session.ts:165`), so our client already
  sends steers; the UI just never lets it while busy. A plugin hook may
  rewrite `delivery` (`prompt.ts:50, 86`): trust the reply and events, not
  the request.
- The prompt is admitted to a per-session **inbox**, not straight into history.
  - **Steers** are promoted at the next step boundary *within* the running
    turn, all pending steers at once (`core/src/session/inbox.ts` `promote`,
    `runner/llm.ts`). A steer waits behind a retry backoff and behind an open
    permission or form request, since those hold the step.
  - **Queued** prompts are promoted one at a time at the idle boundary, plus
    any steers waiting by then. This happens **in the same drain loop**: one
    execution can hold several turns, with no `execution.succeeded` between
    them (`runner/llm.ts:108-110, 158-175`).
  - Steers are promoted in `enqueued_seq` order; a pending compaction goes
    first (`inbox.ts:395-404, 552-557`).
- The inbox holds more than user prompts: `user`, `synthetic`, `compaction`
  and `move` items (`schema/src/session-inbox.ts:37-49`). `/compact` is
  enqueued as a steer and is delivered like one.
- Events (`schema/src/session-event.ts:208-242`): `session.inbox.enqueued
  {sessionID, inboxID, item}` (the item carries base64 file data),
  `.delivered {sessionID, inboxID}`, `.cancelled`, `.delivery.changed`. On
  delivery the projector inserts the user message with `id = inboxID`
  (`core/src/session/projector.ts:640-660`). Events are durable and
  sequenced, so `delivered` never precedes `enqueued` on the stream. Our
  dispatcher currently ignores all four.
- A **revert commit** deletes inbox rows at or after its boundary and emits no
  `cancelled` event (`projector.ts:~795-808`); any prompt sent while a revert
  is staged commits it (`session.ts:175`).
- Endpoints (`protocol/src/groups/session.ts`, `server/src/handlers/session.ts`):
  - `GET /api/session/:id/inbox`: pending items in `enqueued_seq` order.
  - `DELETE /api/session/:id/inbox/:inboxID`: cancel. Returns **204 even if
    the item was already delivered** (the conflict is swallowed), so a 204
    does not prove it was cancelled.
  - `PATCH /api/session/:id/inbox/:inboxID {delivery}`: switch steer/queue.
    Returns **409** if the item is gone *or* already has that delivery
    (`inbox.ts:366-393`). Switching to steer wakes the session.
  - `POST /api/session/:id/interrupt[?resume=true]`. Plain interrupt leaves
    steers and queued items parked with nothing scheduled to deliver them;
    the next wake of any kind delivers the old steers first. `resume=true`
    also wakes the steer scope afterwards, and does so even when nothing was
    running (`core/src/session/execution.ts:150-166`); queued items stay
    parked either way. Items are also left parked after `execution.failed`.
- A resend with an existing `prompt.id` returns the existing record, even if
  already delivered (`inbox.ts:164-176`).
- The official app (`app/src/composer`, `app/src/session/composer`,
  `app/e2e/regression/session-queue.spec.ts`): a "follow-up preference"
  (steer or queue) for Enter and the other delivery on Mod+Enter; pending
  steers in the timeline; queued prompts with Undo / edit / reorder; it
  generates its own message ids; stop always sends `interrupt({resume: true})`
  without asking (`session/composer/adapter.ts:42-46`).

## Settings (Settings → Input & Voice → "While the agent works")

1. **Keep the input open**: on by default. Off restores the old locked
   composer exactly.
2. **Delivery**: Steer (default) or Queue. Disabled while (1) is off. The
   values are single words so they fit beside the label on any phone; the
   description below explains the chosen one and the long-press.

## Composer

- **Idle, or (1) off:** unchanged.
- **Busy with (1) on:** the field, paperclip and Enter stay enabled. The
  placeholder says what a send does ("Steer the agent…" / "Queue a
  follow-up…"). The single action slot right of the field shows:
  - **send** when the field has text or a sendable attachment;
  - **stop** otherwise (also in voice input mode, where the field is hidden;
    PTT sends as now).

  The slot ignores taps for ~500 ms after it flips, and the icon crossfades,
  so the double tap that follows a send cannot land on stop.
- **During a server retry** (busy with a `retry|…` status): stop is offered,
  since the turn can be abandoned; a send is allowed and shows as pending,
  with the caption saying it waits for the retry.
- **Long-press on send** (busy, (1) on only): a haptic tick via
  `app.pttHaptic()` (respects the vibration setting), then a small menu
  with the other delivery ("Queue instead" / "Steer instead") and **Stop**,
  so stopping never needs the draft cleared. When idle, steer and queue behave
  the same, so the long-press does nothing and gives no tick. The menu is a
  popup above the input panel, not a Silica ContextMenu: that opens below
  its item, which for a bottom-docked button is off screen.
- Voice/PTT sends use setting (2) too; they share the Rust send path.

## Stop: stop now, ask afterwards

Tapping stop always sends a **plain interrupt at once**: stop means stop.

If steers were pending, they are left parked and a banner appears above the
composer: "Unsent steers: N · **Send** · **Discard**".

- **Send**: `interrupt?resume=true`, which wakes the steers on the now idle
  session (to verify on the device).
- **Discard**: cancel each steer (see Cancel below for when the text returns).
- **Neither**: the steers stay as *paused* bubbles (below).

Queued prompts are not part of the banner; they stay parked and visible.

The official app instead always resumes on stop. We differ on purpose: on a
phone with voice input a misheard steer is likely, and the stop button must
never be what applies it. Also, if the user has scrolled up in the chat,
the pending bubbles at its bottom may be out of sight when stop is pressed.

The status is owned by execution events, not by the stop command: today
`Cmd::Abort` sets Idle as soon as the interrupt is acknowledged, which
with Send would flip Idle → Busy and make the slot flicker.

## Pending messages

- Pending items are **not** put in `app.messages` (mirrored to `chatModel`):
  the live answer is appended to the end of that list, so a steer placed
  there would sit above output still streaming. They live in a separate
  per-session list rendered as the chat ListView's `footer`: always after
  the live output, scrolling with the chat.
- The two places that draw a sent bubble optimistically today go away: QML's
  `send()` in `harbour-opencode.qml` and the STT path there, along with the
  `[[msgid]]` hand-off that attaches the id from the HTTP reply to "the last
  user bubble without one". Otherwise every send shows twice.
- Order follows the server (`enqueued_seq`), grouped as steers then queued.
- Look: right-aligned like a user bubble, dimmed, with a caption and small
  icon: "Steer · at the agent's next step", "Queue · when the agent
  finishes", "Paused · hold to send or cancel", or
  "Steer · waiting while the server retries / for your answer" when a retry or a permission/form
  request holds the step.
- **Delivery:** on `session.inbox.delivered` the entry leaves the footer and
  its user line is appended to `app.messages`, which is where the server put
  it. The line carries its message id at once, so revert/fork work. An idle
  send takes the same path; its pending state is a brief flicker.
- **Paused:** when a run ends (stopped, failed, or succeeded: a steer-only
  resume never promotes queued prompts) with items still pending, or a
  resync finds items while the session is not running (app restart,
  reconnect), they are captioned "Paused · hold to send or cancel" and offer **Send now** (`PATCH` to
  steer, which wakes the session; for an item that already is a steer,
  `interrupt?resume=true`, since `PATCH` would answer 409).
- **Menu** (long-press, same haptic tick): **Cancel**, and **Steer instead** /
  **Queue instead**; for a paused item **Send now** replaces the latter
  (nothing would deliver a paused item, so switching its delivery alone
  does nothing visible).
- **Cancel:** send `DELETE`, but restore the text to the composer only when
  `session.inbox.cancelled` for that id arrives. A 204 alone proves nothing:
  if the item was delivered in the race, restoring the text would invite a
  duplicate send. A resync after a reconnect or a session switch that no
  longer lists the item cannot tell a cancel from a delivery either,
  so it drops the bubble without restoring the text; if that cancel was
  real, the text is lost, which is the safe side. The periodic re-read while
  the stream is live drops nothing: its list can be newer than the events
  handled so far, and the `delivered` or `cancelled` event still on its way
  needs the entry. The re-read after `revert.committed` drops only what
  the list lacks among items whose `enqueued` came before the commit's
  event, since only rows that existed then were deleted; a prompt sent
  while the revert was staged commits it and may be delivered before that
  re-read. Only the text comes back, not the attachments (here and for Edit).
- **PATCH 409** is harmless: the item was delivered or already had that
  delivery. Reconcile from `GET …/inbox`.
- **Send failure:** the bubble turns red ("Not sent") with **Retry**, which
  resends with the **same** id (the server deduplicates), and **Edit**, which
  puts the text back in the composer; the edited send gets a **new** id,
  since reusing the old one would return the old record and drop the edit.
  Edit also cancels the old id on the server and forgets it: a send that
  failed on the way back may have arrived, and it must not be delivered
  next to the edit.
  The "session gone, resend in a new session" path also needs a new id.
- **Resync** from `GET …/inbox`: on session open, on every SSE (re)connect,
  after `revert.committed` (`revert.cleared` deletes nothing), and in the existing
  safety-net poll (which keeps what its list lacks, see Cancel). This
  covers app restart, backgrounding, server restart and the silent revert
  deletion. When the server says the session runs, paused items are pending
  again: a reconnect may have missed the `execution.started` that would
  have woken them.

### Turn boundaries

Because one execution can hold several turns, the client's turn-end work (the
answer flush, auto-TTS, clearing parts: `TurnState::finish_turn`) cannot hang
only off `execution.succeeded/interrupted`. Every delivered prompt flushes
what the turn produced so far *before* the dispatcher appends the prompt's
line, so the chat reads answer → prompt → continuation; a mid-turn steer
needs this as much as a queued prompt does. The tool feed is cleared only
when the delivery starts a new turn (`starts_turn`): a queued prompt, or any
prompt delivered after the previous turn ended. A steer into the running
turn keeps its tools. A run that starts while none of the user's prompts
is on its way (sent or pending; paused ones wait for a wake, not for a
run) was woken by something else, such as a subagent's report, a
compaction or another client, and is a
running turn too, so a steer into it keeps its tools. The old "clear the tool feed on send" is gone: on a
mid-turn send it would wipe the running turn's feed, and it raced with the
busy flag anyway.

### Keying pending items

The client sends its own `prompt.id`, so a bubble is keyed from the tap, even
if SSE events arrive before the HTTP reply. The schema accepts any `msg_`
string; we mirror the server's generator (`schema/src/identifier.ts`
`create(false)`) so ids sort correctly against server-made ones: `msg_` + 12
hex digits of the low 48 bits of `ms * 0x1000 + counter` (the counter starts
at 1 in each millisecond) + 14 random characters from `0-9A-Za-z`. The server
runs on the same phone, so the clocks agree. Every handler is idempotent and
order-independent.

## Implementation notes

- `prompt_async` gains `id` and `delivery`; the send command
  carries both from QML through the worker.
- The pending state lives in Rust (a `PendingInbox`), fed by the dispatcher's
  four `session.inbox.*` arms and by `GET …/inbox`, and is published to QML;
  QML only renders it.
- Inbox items are one exhaustive enum with a variant per item type (`user`,
  `synthetic`, `compaction`, `move`), per AGENTS.md §1–2; only `user` items
  are rendered. From `enqueued` keep the file names, not the base64 data.
- Keys and literals go through `types/v2/keys.rs` / `markers.rs` (AGENTS.md
  §6).

## Tests

Rust, in `opencode-client/tests/`, by topic and through the public interface
only (`make test-sdk`):

- id generator: format; monotonic within one millisecond and across them.
- `PendingInbox` happy paths: enqueued → pending; delivered → removed and
  placed; cancelled → removed and text restorable; delivery changed →
  relabelled.
- Races and repeats: duplicate events; the HTTP reply arriving after
  `enqueued` or after `delivered`; `DELETE` 204 after delivery restores no
  text; `PATCH` 409; Retry with the same id is idempotent, Edit uses a new
  id; stop tapped repeatedly.
- Resets: resync on reconnect replaces stale state; items removed silently by
  a revert commit disappear on resync; session switch with items pending;
  items parked after `execution.failed` become paused; session-gone resend
  mints a new id.
- Turns: two turns in one execution flush the first answer before the second
  user line; interrupt then Send gives the status sequence busy → idle →
  busy with no stale Idle from the stop command.
- Input checks: non-user item types are tracked but not rendered; unknown or
  malformed items and events for unknown ids or other sessions are logged
  and ignored.
- The prompt body carries `id` and `delivery`.
- The worker loop, driven end to end against a fake server: the order of
  answer, delivered steer and continuation; the status after a failed send
  and after a stop; Retry's id; the inbox read when a session is opened and
  sent to at once; a cancel giving the text back once.

QML has no test harness: the settings, composer slot, long-press menu, stop
banner and footer are checked by hand on the phone.

## Out of scope (v1)

Editing and reordering queued prompts.

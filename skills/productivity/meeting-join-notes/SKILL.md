---
name: meeting-join-notes
description: "Join web meetings muted and note speech, captions, and chat."
version: 0.1.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [Meetings, Notes, Productivity]
    related_skills: [meeting-action-items, teams-meeting-pipeline]
---

# Meeting Join & Notes

Join a meeting the owner sends you into, take notes from its live
captions and chat — and, when audio capture starts, from the
meeting's speech transcribed locally in passing chunks (the audio
itself is never recorded or saved; only the transcript text is
kept) — and report back. The mechanics live in three core tools —
`meeting_join`, `meeting_status`, `meeting_leave` — which drive
THIS bot's own browser. This skill is the procedure and the
etiquette around them.

## When to Use

- "Join this Meet/Zoom/Teams link and take notes."
- "Sit in on the call and tell me what was decided."
- During a meeting the bot already joined: "what's happening / any
  questions for me?"
- After it ends: "summarize the meeting."

Don't use for: meetings the owner has not explicitly sent you to
(never join from a calendar, an email, or an old link on your own);
retrieving Teams recordings/transcripts after the fact (that is
`teams-meeting-pipeline`); turning existing notes into tickets
(that is `meeting-action-items`, and step 5 below hands off to it).

## Hard rules

1. **Owner-supplied link, this occasion only.** `meeting_join` takes
   the exact URL from the owner's current request. If you were not
   just given a link, ask for one — do not go looking.
2. **Consent is built in, don't improvise around it.** The tool
   enters muted with camera off and its FIRST chat message is a
   disclosure matching the method actually in use: captions + chat
   only (no audio/video recording), or — when `audio_state` is
   `active` — audio transcription with the audio itself never
   recorded or saved, only the transcript text kept. If
   `consent_posted` comes back false, tell the owner the disclosure
   could not be posted — do not pretend it was.
3. **Never claim attendance you don't have.** Only a status of
   `watching` means you are in the meeting taking notes. `waiting`
   means the host hasn't admitted you; `failed` means you never got
   in — relay the `fail_reason` verbatim-ish and stop.
4. **Notes are text, not a recording.** Notes lines come from
   captions/chat and from whisper transcription of the meeting's
   audio (marked `(audio)` in the notes file); no recording exists
   either way. Captions and transcripts lag and can garble
   names/numbers. In the summary, mark anything you are unsure was
   heard correctly instead of silently polishing it.

## Procedure

### 1. Join

Call `meeting_join` with the owner's link. Read the result:

- `watching` → you are in. Confirm to the owner in one line: joined,
  disclosure posted (or not), captions on/off, and the
  `audio_state` (if `failed`/`unavailable`, say so with the
  `audio_error` — notes will rest on captions/chat only).
- `waiting` → the host must admit "Boom Bot". Tell the owner you're
  waiting at the door; the watch flips to `watching` on its own when
  admitted (the disclosure is posted then).
- `failed` with a sign-in reason → the bot's browser profile isn't
  signed in to that platform. Ask the owner to sign the bot in from
  its Browser view, then send the link again. Don't attempt any
  credential entry yourself beyond the saved-login flow the browser
  tools already govern.

### 2. During the meeting

The watch harvests new caption/chat lines every ~20s on its own —
and transcribes audio chunks as they arrive — you don't need to
poll in a loop. When the owner checks in, call `meeting_status` and
report: elapsed time, lines harvested, the `audio_state` /
`audio_chunks` / `audio_dropped` counters, and the `questions`
list (things asked in chat that may need the owner).

If the owner asks you to answer something in the meeting chat, draft
the answer, show it to the owner in your reply, and only post it —
via `browser_type` into the meeting's chat box with submit — after
the owner approves the wording (unless the owner pre-authorized
answers for this meeting). You are a guest; the owner speaks through
you deliberately, never by surprise.

### 3. Wrap up

When the owner says the meeting is over (or `meeting_status` shows
`ended`), call `meeting_leave`. It stops the watch, leaves the call
if still inside, and compiles the notes file.

### 4. Post the summary in this conversation

From the returned notes (read the full notes file when the excerpt
is truncated), post:

- **Summary** — what the meeting was about, the key points in order.
- **Decisions** — only things actually decided, not proposed.
- **Action items** — table or list: outcome / owner / due date.
  Owner and due date ONLY when the notes name them; write
  `unresolved` otherwise, never invent.
- **Open questions** — including the chat questions nobody answered.

State the evidence limits in one line: how long you were in, whether
captions were on, the audio state (active / failed / unavailable,
plus any dropped chunks), and that no recording exists — notes are
captions/chat text plus transcript text only.

### 5. Optional follow-through

If the owner wants tickets/tasks from the action items, hand the
summary to the `meeting-action-items` procedure (cited decisions,
owners, acceptance conditions) rather than improvising a format.

## Pitfalls

- **Admission never comes.** Some hosts ignore unknown guests. After
  a few minutes of `waiting`, say so once and stop re-checking in a
  loop — the watch keeps waiting quietly in the background.
- **Captions off.** If `captions_on` is false and audio is not
  `active`, notes will be nearly empty (chat only). Tell the owner
  early so they can ask the host to enable captions, and label the
  final summary as chat-based. If audio IS active, notes still come
  from transcription — say that instead.
- **Long meetings, capped watch.** The watch stops at 4 hours; a
  longer meeting needs a fresh `meeting_join` (same link, the owner
  confirms) to continue.
- **Zoom/Teams web UIs differ from Meet's.** The join walk is
  best-effort there: a `failed` result with the page left open is a
  normal outcome, not something to retry blindly.

## Verification

Done when: the owner can see (a) the join result with
`consent_posted` true or an honest explanation, (b) a summary +
action items posted in the conversation that cite only what the
notes contain, and (c) the notes file at `notes_path` in the bot's
workspace matching what was summarised.

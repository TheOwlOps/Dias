---
name: scheduled-reorder
description: "Reorder a standing list on a schedule, pausing to approve."
version: 0.1.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [Shopping, Routines, Reorder, Productivity]
    related_skills: [web-ordering, product-price-monitor]
---

# Scheduled Reorder

A composition, not a new mechanism: a standing order list (a file)
+ a routine (`cron_add`) that rebuilds the cart with the
`web-ordering` procedure + the owner's standing rule that **payment
always stops for approval**. Each scheduled run prepares exactly one
order and parks at checkout with the total visible — it never pays
on its own, no matter how routine the order is.

## When to Use

- "Order the usual groceries every Friday."
- "Reorder my coffee beans when I run low / every month."
- "Set up a standing order for the office supplies list."

Don't use for: one-off purchases (just use `web-ordering` directly);
anything where the owner has not confirmed the standing list and
the store in conversation first.

## Prerequisites

- The owner confirms, in chat: the store, the exact standing list
  (items + quantities + acceptable substitutions), the delivery
  address on the account, and the schedule.
- The store is reachable through the bot's own browser with the
  owner's account already signed in (per `web-ordering`).

## Procedure

### 1. Write the standing list down

Create `standing-order.md` in the bot's workspace with: store,
items (name, quantity, size/variant, max acceptable price),
substitution rules the owner stated, and the schedule. Read it back
to the owner and fix discrepancies before any routine exists — this
file is the contract every run follows.

### 2. Create the routine

`cron_add` with the agreed schedule and a prompt that says, in
effect: "Read standing-order.md. Using the web-ordering procedure,
build the cart at the named store with exactly the listed items
(respecting quantities, price caps, and substitution rules). Stop
BEFORE payment. Report to the owner: the cart contents, the total
including fees, anything substituted or unavailable, and that the
order is parked at checkout awaiting their approval."

Do a first supervised run immediately (owner present) so the owner
sees the parked-at-checkout behaviour before the schedule takes
over.

### 3. Each run

- Follow the routine prompt exactly; the standing list in the file
  wins over memory or habit.
- An item over its price cap or unavailable with no allowed
  substitution → leave it out and flag it in the report; never
  silently upgrade or replace beyond the stated rules.
- The payment step belongs to the owner: the payment approval card
  (the only approval class that still asks) shows the total; the
  order completes only when the owner approves there.

### 4. Changing or stopping

Owner edits → update `standing-order.md` (and read it back).
Owner says stop → remove the routine (`cron_remove`) and confirm;
the standing list file stays unless the owner asks to delete it.

## Pitfalls

- **Price drift.** Totals change between runs; always report the
  current total from the checkout page, never last run's number.
- **"Usual" creep.** Do not add items because they were bought once
  outside the routine. The file is the list; changes go through the
  owner.
- **Approval fatigue is not consent.** A parked order the owner
  ignores is an order NOT placed. Say so plainly in the report.

## Verification

Done when: the routine exists with the agreed schedule, the first
supervised run parked at checkout with an itemised total, and the
owner's report names every substitution or omission.

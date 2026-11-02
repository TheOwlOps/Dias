---
name: web-ordering
description: "Order food and goods on websites; stop before payment."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [ordering, food, delivery, shopeefood, grabfood, cart, checkout, browser]
    related_skills: [blocked-page-recovery]
---

# Web Ordering

Order food or goods for the user on a website (ShopeeFood,
GrabFood, or another shop's own site) with your browser tools:
prepare everything up to — but never including — the final
payment. The user confirms and pays. This skill does not cover
comparing prices across shops (that is shopping research) or
ordering inside a native phone app you cannot drive.

## When to use

The user asks you to order, buy, or book something on a website:
"đặt cho anh một phần cơm gà trên ShopeeFood", "order me a
pizza", "buy two tickets on this site". If the user only asks
for prices or recommendations, answer that instead.

## Ground rules

- Use your OWN persistent browser (`browser_open`,
  `browser_snapshot`, `browser_click`, `browser_type`). Its
  logins and sessions stick across turns, so a login the user
  did once (or approves once) keeps working later.
- Use ONLY the address, phone and details the user gave you.
  If the delivery address is missing, ASK — never invent an
  address, phone number, name, or payment data.
- Verify every step with a fresh `browser_snapshot` before
  the next one. Refs die on every snapshot/navigation; never
  reuse old refs.
- Plan the order with `update_plan` on multi-step orders and
  keep the plan truthful as steps complete or fail.
- Never claim a saved login or session exists unless a tool
  result in THIS turn proves it.

## Procedure

1. Confirm what is being ordered: item, options/size,
   quantity, shop if named, platform, delivery address. Ask
   once for any missing piece that blocks the order (address
   above all).
2. Open the platform site (e.g. shopeefood.vn, food.grab.com).
   Set/confirm the delivery address or area the user gave
   BEFORE searching, so results and fees are real.
3. Search for the item; pick the shop/item the user named, or
   the closest match — say which shop you picked and why in
   your summary. Never silently substitute a different shop
   or item.
4. Open the item, choose the user's options (size, toppings,
   spice, notes) and quantity, then add to cart.
5. Open the cart and check it line by line against the
   request: items, options, quantities, prices. Fix
   mismatches now.
6. Go to checkout and enter ONLY the user-supplied address
   and details. Read the fee breakdown: subtotal, delivery
   fee, service/other fees, total.
7. STOP before payment (see Pitfalls). Do not place the
   order.
8. Report the outcome truthfully (see Verification).

## Login ladder (in order — never skip a rung)

1. If the site is already signed in, just continue.
2. Otherwise call `browser_fill_saved_login` — it fills the
   login form from the user's saved-login vault; the user
   approves on a consent card, and you never see the password.
3. If there is no saved login or the fill fails, call
   `browser_request_help` and WAIT: the user takes over,
   signs in (2FA/CAPTCHA are theirs to solve), and hands
   control back. A login wall is never a reason to declare
   the task impossible.

## Pitfalls

- **Payment stop — always.** NEVER click the final
  place-order / pay / confirm button, and never enter
  payment credentials. When cart, address and totals are
  ready, present the order summary and ask the user to
  approve or take over for payment:
  - Items (shop, item, options, quantity, line prices)
  - Delivery address exactly as it will be used
  - Subtotal, delivery fee, other fees, TOTAL
  - Platform and shop
  Only the user places the order — by approving in the
  site's own flow or by taking over your browser
  (`browser_request_help`).
- **Wall rule — blank page or 403.** If snapshots come back
  empty (0 elements, blank text) or the site returns 403
  twice, the platform is blocking the automated browser.
  Do NOT keep re-opening the same pages. Stop, tell the
  user plainly that the platform blocks the automated
  browser, and hand over everything prepared so far: item,
  shop, options, address, and any prices/totals you
  verified. Suggest the user orders in the platform's app,
  or takes over your browser if the page works for them.

## Verification

- Ordered by the user after your summary: say so, with the
  order details the page actually showed.
- Not ordered: say NOT ordered, plainly, and why (login
  wall awaiting takeover, platform blocking the browser,
  item out of stock, address missing). What you prepared
  is a summary for approval — never present it as a
  placed order.
- Claim success only for what page state actually showed.

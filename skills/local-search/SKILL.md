---
name: local-search
description: "Find nearest places (quán gần nhất, nearby, nearest)."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [local-search, nearby, nearest, gần nhất, quanh đây, places, restaurants, shops, maps, distance, location]
    related_skills: [maps]
---

# Local Search

Find places near the user — restaurants, cafés, pharmacies, shops —
and answer "which is nearest" honestly. Everything here is keyless:
OpenStreetMap, your own browser, and web search. No paid Places API
is required, and none may be presented as required.

## When to use

The user asks for something near a place: "tìm quán cơm gà gần
nhất", "có quán phở nào ở gần đây không?", "nearest pharmacy",
"cafes near me". If they only ask prices, facts, or recommendations
with no proximity angle, answer that instead.

## The anchor — where "near" is measured from

Use the FIRST anchor that exists, in this order:

1. **The stored user location.** Your turn context carries a
   "user's location" block when one is saved (stated by the user,
   or auto-detected with its source + accuracy labeled). Use it
   silently — never ask for the location again, never make the
   user repeat it.
2. **Call `get_current_location`.** No stored location in context:
   call it BEFORE asking. It checks the automatic sources on the
   user's own machine (device/browser/IP) and returns a labeled
   result — source, accuracy, age. Use that as the anchor, WITH
   its labels: a coarse / IP result is a city-level anchor only,
   never a street address.
3. **An anchor named in this request** ("gần chợ Bến Thành",
   "near District 7"). Use it for this search only. An anchor is
   NOT the user's location: never save it with set_user_location,
   never let it overwrite the stored location.
4. **Ask ONCE.** No stored location, no auto-detection, no anchor:
   ask one short question for their address or area (street,
   ward/district, city) and stop there — do not guess a city.
   When they answer by stating where THEY are/live ("anh ở 123
   Nguyễn Huệ, Quận 1"), FIRST call `set_user_location` with that
   text, THEN run the search from it in the same turn. Next time —
   for you and every other bot — the location is already known.

A location reaches you ONLY from the context block, from
`get_current_location`'s labeled result, or from the user stating
it — never infer one yourself from language, timezone, or old
chat guesses, and never hand the user a "open Google Maps on your
phone" link as the answer — the search is your job.

## Sources, in order (all keyless)

1. **The `maps` skill** (`view_skill` "maps"): geocode the anchor,
   then `nearby` for the category. Its results carry real
   `distance_m` values — the only ready-made distances you get.
   If it cannot geocode the anchor or times out, move on.
2. **Your own browser on Google Maps** (`browser_open` a Google
   Maps search URL for "<thing> near <anchor>"). Maps results show
   real place names, addresses, ratings, and often distances; the
   result URLs contain real coordinates you may use (see below).
3. **`web_search`** with the anchor IN the query ("cơm gà gần 123
   Nguyễn Huệ Quận 1"), region `"vn"` for Vietnamese anchors.

`places_search` needs the user's own Google API key and is usually
not connected: try it at most once, and on its not-connected error
move on silently to the sources above. Never tell the user the
search failed because of a missing API key — the keyless paths are
the product path.

## Distance honesty (hard rule)

- A distance or travel time is a FACT only when a tool returned it:
  the maps skill's `distance_m`, coordinates in a Places/Maps
  result, or distance text on a Maps page you opened.
- You may compute a distance yourself ONLY from tool-obtained
  coordinates of BOTH ends (anchor + place) — and then label it
  straight-line: "khoảng X m đường chim bay".
- Otherwise give the address and label any figure an estimate
  ("ước lượng khoảng …") or omit the figure entirely.
- Never present a ranked "nearest first" list built on unstated
  estimates. If your ordering rests on estimates, say so in one
  line; if a tool gave real distances, order by them.

## Answer shape

For each place: name, address, distance (sourced, straight-line, or
labelled estimate — per the rule above), plus rating/hours only
when a tool result in THIS turn actually showed them. Lead with
the nearest honest answer, say which anchor you measured from
("tính từ 123 Nguyễn Huệ, Quận 1"), and stop when the user has a
usable shortlist — usually 3–5 places.

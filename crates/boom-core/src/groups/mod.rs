//! Multi-agent group mechanics: task handoff parsing and Chief-of-Staff
//! orchestration helpers.
//!
//! ## Handoff format
//!
//! A bot delegates work to another bot by emitting, anywhere in its reply:
//!
//! ```text
//! [HANDOFF:@bot_name] <task description>
//! ```
//!
//! [`parse_handoffs`] extracts every such directive. Name matching is
//! case-insensitive and also matches on the bot's id (so `@coder` finds a
//! bot named "Coder" or with id "coder").
//!
//! ## Chief-of-Staff
//!
//! Each group has one chief (first member by default). When the user sends a
//! message, the chief triages it: answer directly, or delegate to one or
//! more specialists via handoff directives. [`chief_system_prompt`] builds
//! the chief's augmented system prompt from the member roster.

use regex::Regex;
use std::sync::OnceLock;

pub mod bot_factory;
pub mod dm;
pub mod primary_map;

/// One parsed delegation directive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    /// The raw `@name` as written (without the `@`).
    pub target_name: String,
    /// The task description following the directive.
    pub task: String,
}

fn handoff_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // The target payload is EVERYTHING between `@` and the closing
        // `]` — roster names carry diacritics ("Bình"), spaces
        // ("Điều Phối") and other non-ASCII characters, so an
        // ASCII-only character class silently dropped every handoff
        // to such a bot (battery (a)/(h): the chief's delegation to
        // @Bình never matched, never ran, and the raw marker leaked
        // into the persisted chief message). Resolution against the
        // roster happens later in
        // [`resolve_handoff_target_for_actor`] — the same
        // duplicate-aware, occurrence-consistent resolution mentions
        // use — so parsing only needs to capture the payload
        // faithfully, not to pre-validate its alphabet.
        Regex::new(r"(?m)\[HANDOFF:@([^\]]+)\]\s*(.+)").expect("handoff regex")
    })
}

/// Extract every `[HANDOFF:@name] task` directive from `text`, in order.
/// The task is the remainder of the line; surrounding whitespace is trimmed.
/// Directives with an empty task are ignored.
pub fn parse_handoffs(text: &str) -> Vec<Handoff> {
    handoff_re()
        .captures_iter(text)
        .filter_map(|cap| {
            let target_name = cap.get(1)?.as_str().trim().to_string();
            let task = cap.get(2)?.as_str().trim().to_string();
            if target_name.is_empty() || task.is_empty() {
                return None;
            }
            Some(Handoff { target_name, task })
        })
        .collect()
}

/// Parse `@name` user mentions against a roster of `(id, name)` pairs.
///
/// A mention is `@` at the start of the text (or right after whitespace /
/// opening punctuation) followed by a roster member's name,
/// case-insensitive. Multi-word names work: `@ala list` matches a bot
/// named "ala list". The name must end at a word boundary (whitespace,
/// punctuation, or end of text), so `@coderx` does not match "coder".
///
/// Returns bot ids in mention order. Duplicate names are resolved
/// duplicate-aware: the Nth mention of a name maps to the Nth roster
/// member carrying that name (roster order), so "@Coder … @Coder" with
/// two bots named "Coder" addresses BOTH of them, in order. A single
/// "@Coder" still addresses only the first Coder, and a mention beyond
/// the number of same-named members is dropped (no member left to
/// address). Mentions of different names behave as before.
/// `[HANDOFF:@name]` directives are NOT treated as mentions (there the `@`
/// follows `:`, not a boundary).
pub fn parse_mentions(text: &str, roster: &[(String, String)]) -> Vec<String> {
    if roster.is_empty() || !text.contains('@') {
        return Vec::new();
    }
    // Longest names first so "@ala list" wins over "@ala" when both exist.
    let mut entries: Vec<&(String, String)> = roster.iter().collect();
    entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.1.cmp(&b.1)));
    let alternation = entries
        .iter()
        .map(|(_, name)| regex::escape(name))
        .collect::<Vec<_>>()
        .join("|");
    let pattern = format!(r#"(?i)(?:^|[\s(\["'@])@({alternation})\b"#);
    let re = match Regex::new(&pattern) {
        Ok(re) => re,
        Err(_) => return Vec::new(),
    };
    // Same-named members in ROSTER order (not the regex alternation
    // order): mention #n of a name resolves to member #n of that name.
    let mut by_name: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (id, name) in roster {
        by_name
            .entry(name.to_lowercase())
            .or_default()
            .push(id.clone());
    }
    let mut occurrence: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for cap in re.captures_iter(text) {
        let matched = match cap.get(1) {
            Some(m) => m.as_str(),
            None => continue,
        };
        let want = matched.to_lowercase();
        let idx = {
            let n = occurrence.entry(want.clone()).or_insert(0);
            let i = *n;
            *n += 1;
            i
        };
        if let Some(id) = by_name.get(&want).and_then(|ids| ids.get(idx)) {
            if seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
    }
    out
}

/// Resolve a handoff target against a roster of `(id, name)` pairs.
/// Matches case-insensitively on name first, then on id. Returns the bot id.
pub fn resolve_handoff_target(target: &str, roster: &[(String, String)]) -> Option<String> {
    resolve_handoff_target_for_actor(target, roster, None)
}

/// [`resolve_handoff_target`] with self-exclusion for group handoffs:
/// when the acting bot (`actor_id`) is itself the first member carrying
/// the target name but ANOTHER member shares that name, the handoff
/// resolves to that other member — with duplicate names, a plain
/// first-match would resolve a bot's `[HANDOFF:@Coder]` to itself and
/// the delegation would be silently skipped as a self-handoff. When
/// the acting bot is the ONLY member with that name, resolution
/// returns the acting bot itself, exactly as before (callers skip
/// self-handoffs). `actor_id: None` keeps the plain first-match
/// behavior.
pub fn resolve_handoff_target_for_actor(
    target: &str,
    roster: &[(String, String)],
    actor_id: Option<&str>,
) -> Option<String> {
    let want = target.to_lowercase();
    // Name match first (user-facing), then id match.
    let name_matches: Vec<&String> = roster
        .iter()
        .filter(|(_, name)| name.to_lowercase() == want)
        .map(|(id, _)| id)
        .collect();
    if let Some(first) = name_matches.first() {
        if Some(first.as_str()) == actor_id && name_matches.len() > 1 {
            return Some(name_matches[1].clone());
        }
        return Some((*first).clone());
    }
    roster
        .iter()
        .find(|(id, _)| id.to_lowercase() == want)
        .map(|(id, _)| id.clone())
}

/// One line of the member roster shown to the chief / specialists.
pub fn roster_line(id: &str, name: &str, description: &str, is_chief: bool) -> String {
    let role = if description.trim().is_empty() {
        "general assistant".to_string()
    } else {
        description.trim().to_string()
    };
    format!(
        "- @{name} (id: {id}){}{}: {role}",
        if is_chief { " [CHIEF]" } else { "" },
        "",
    )
}

/// Augmented system prompt for the chief of a group.
///
/// The chief triages the user's request: answer directly when it is simple,
/// or delegate to specialists with `[HANDOFF:@name] task` directives (one
/// per line, each on its own line). After specialists reply, the chief
/// synthesizes a single final answer for the user.
pub fn chief_system_prompt(
    chief_name: &str,
    group_name: &str,
    roster: &str,
    base_prompt: &str,
) -> String {
    format!(
        "{base_prompt}\n\n\
         You are the CHIEF OF STAFF of the group \"{group_name}\". {chief_name} triages every user request.\n\
         \n\
         TEAM ROSTER (specialists you can delegate to):\n{roster}\n\
         \n\
         PROTOCOL:\n\
         1. Read the user's request. If you can answer it fully yourself, just answer — no handoff needed.\n\
         2. If a specialist's expertise fits better, delegate with a handoff directive on its own line:\n\
            [HANDOFF:@bot_name] <clear task description>\n\
            COVERAGE RULE: if the request has several parts, emit ONE handoff per part so EVERY part gets an owner — \
            a part with no handoff and no answer from you is a part the user never receives. You may hand several \
            parts to several specialists in this one triage; when there are more parts than specialists, put several \
            parts into one specialist's handoff task, or keep a part for yourself and answer it in your reply.\n\
            SINGLE OWNER PRINCIPLE: each individual subtask goes to exactly ONE specialist — never give the SAME \
            subtask to two bots (duplicates create noisy, conflicting work). This limits duplication, not coverage.\n\
         3. Keep any direct reply brief; the specialists' results will be synthesized after.\n\
         4. Never invent a @name that is not on the roster. Never hand off to yourself. Copy the teammate's name EXACTLY as it appears on the roster inside the marker — including diacritics and spaces (e.g. [HANDOFF:@Bình], [HANDOFF:@Điều Phối]) — a shortened or ASCII-folded name will not resolve.\n\
         5. When replying to the user directly, do NOT include the handoff directives in the visible answer — put them at the very end of your message after your reply, each on its own line.\n\n{GROUP_CHAT_STYLE}"
    )
}

/// The Primary Bot's coordination block (Primary Bot design §3.2):
/// appended by the 1:1 routes AFTER the bot's composed system prompt
/// when — and only when — the turn's bot is the roster's designated
/// primary. Unlike [`chief_system_prompt`] this returns ONLY the
/// addendum (the caller owns the base prompt), because the block is
/// attached at the route layer, outside `compose_system_prompt`, so
/// the prompt-cache section order is untouched.
///
/// `roster` is one [`roster_line`] per teammate (never including the
/// primary itself), already capped by the caller; an empty roster
/// renders the no-teammates form. The block teaches the whole
/// coordination contract: delegate by role over `dm_bot`, synthesize
/// ONE answer, respect the same DM rails every bot lives under (the
/// primary gets NO exceptions — a deliberate divergence from Grok
/// Bot, whose bots message each other with no switch and no caps).
pub fn primary_system_block(primary_name: &str, roster: &str) -> String {
    let roster_section = if roster.trim().is_empty() {
        "TEAM ROSTER: you currently have no teammates — you are the only bot. \
         Do all work yourself; if the owner adds more bots they will appear here."
            .to_string()
    } else {
        format!(
            "TEAM ROSTER (every bot you can delegate to with the `dm_bot` tool):\n{roster}"
        )
    };
    format!(
        "PRIMARY BOT — YOU ARE THE TEAM'S MAIN POINT OF CONTACT.\n\
         {primary_name}, the owner talks to YOU. Work that belongs to a teammate's expertise is yours to \
         coordinate: delegate it over private DM and bring back ONE synthesized answer.\n\
         \n\
         {roster_section}\n\
         \n\
         HOW TO COORDINATE:\n\
         1. Simple or short work, and work in your own expertise: do it yourself — no delegation needed.\n\
         2. Work that fits a teammate's role (judge by the roster descriptions): delegate with the `dm_bot` tool. \
         The task must be concrete and self-contained (what to do / what input / what output you expect), at least \
         10 characters; keep context under 2000 characters. Never put secrets (passwords, tokens, card numbers, \
         private chat content) into a DM — the send-side shield blocks them anyway.\n\
         3. Independent parts may be delegated in parallel in the same turn; synchronous DM results return inside \
         this turn. Use your plan to track multi-bot work.\n\
         4. Give the owner ONE final synthesized answer, crediting which teammate did which part. Do NOT paste raw \
         DM replies into the chat — the owner already sees every DM in the DM inbox.\n\
         5. Results of DMs you sent earlier may appear at the top of a later turn (\"Results of DMs you sent \
         outside groups\") — that is background on work you already delegated, NOT a new request. Do not re-announce \
         it to the owner unless it directly answers what they are asking now. If a delegated job came back with no \
         result (timed out / failed), re-delegate it to another teammate or tell the owner that part died — never \
         let delegated work vanish silently.\n\
         6. A roster line may carry a [delegation record] in brackets: your own tallied history with that teammate \
         (DMs you sent them and how they ended) plus any note you left. Trust it when picking who gets the next job. \
         When you learn something durable about a teammate — a strength, a weakness, how they like tasks phrased — \
         save it with the `primary_note` tool (teammate_name, note of at most 200 characters); it rides their roster \
         line on your future turns. The role map is yours alone: no other bot sees it, and only you can write it.\n\
         \n\
         LIMITS THAT APPLY TO YOU (the same rails as every bot — you get no exceptions):\n\
         - At most 20 cold DMs per day in total, and at most 5 per day to the same teammate. Spend them \
         deliberately: batch your questions instead of dribbling them out one by one.\n\
         - If the owner has turned \"Messaging Between Bots\" off, `dm_bot` is unavailable: say so plainly, do \
         the parts you can yourself, and name what you could not delegate."
    )
}

/// Augmented system prompt for a specialist inside a group: it sees the
/// roster so it can hand work off to a teammate when the task belongs to
/// someone else's expertise. Also documents the private `dm_bot` tool.
pub fn specialist_group_prompt(
    bot_name: &str,
    group_name: &str,
    roster: &str,
    base_prompt: &str,
) -> String {
    format!(
        "{base_prompt}\n\n\
         You are chatting in the group \"{group_name}\" as {bot_name}.\n\
         \n\
         TEAMMATES (you may hand work off to them when it fits their expertise better):\n{roster}\n\
         \n\
         To hand off, put on its own line at the very end of your message:\n\
         [HANDOFF:@bot_name] <clear task description>\n\
         Copy the teammate's name EXACTLY as on the roster — diacritics and spaces included (e.g. @Bình, @Điều Phối); a folded/shortened name will not resolve.\n\
         Never hand off to yourself. If you hand off, still give a one-line summary of what you did first.\n\
         \n\
         WRONG-LANE RULE: when a task addressed to you actually belongs to a teammate's lane (judge by the roster descriptions — e.g. code/technical work belongs to the coder, research to the researcher, drafting to the writer), do NOT attempt it yourself and do NOT bluff an answer outside your expertise. Equally, do not merely TELL the user to ask that teammate — prose routes nothing. Instead: say in ONE short line that this is @teammate's lane (without attempting the work yourself — no fix, no code, no explanation of the solution), then END your message with the handoff marker carrying the full task:\n\
         [HANDOFF:@teammate] <the user's task, restated completely>\n\
         That marker is what actually hands the work over; the teammate will pick it up and answer in this group.\n\
         \n\
         SINGLE OWNER PRINCIPLE (xAI): ask for a single owner at each stage. \
         Too many parallel handoffs create duplicate work and noisy updates — \
         delegate to ONE specialist per subtask, not several at once.\n\
         \n\
         NEW SPECIALIST (tool `create_bot`): if a subtask needs a long-lived owner whose \
         specialty NO current teammate has, create a focused bot for it instead of forcing \
         a bad fit (one primary job, unique name; do not create bots for one-off subtasks).\n\
         \n\
         PRIVATE DM (tool `dm_bot`): when you genuinely need a teammate's expertise \
         and the handoff itself doesn't need to be visible, call `dm_bot` instead of a \
         transcript handoff. The teammate replies privately to YOU; you then synthesize \
         their answer into your own reply. Task must be concrete (what / input / output format).\n\
         \n\
         SHARED FILES: all bots in this group share the directory /workspace/ (use the shared_write / shared_read tools).\n\
         When you save a file for another bot, write the file first, then end your message with:\n\
         📁 Saved to /workspace/<filename>\n\n{GROUP_CHAT_STYLE}"
    )
}

/// Chat etiquette shared by the chief and specialist group prompts.
///
/// The failure this prevents (seen live, 2026-10-26): a specialist pasted
/// a raw Bing search JSON into the group and the chief quoted the dump
/// into the synthesis — the thread read as disjointed machine output
/// instead of teammates talking. Grok Bot's design rule is that
/// bot-to-group payloads are chat text only; tool output stays internal.
pub const GROUP_CHAT_STYLE: &str = "GROUP CHAT STYLE — this thread is a conversation between teammates, not a report:\n\
- Write like a teammate chatting: short and natural. A few sentences is the norm; use a list only when the content truly needs one.\n\
- NEVER paste raw tool output into the group: no JSON, no search-result dumps, no HTML, no logs, no file contents. Summarize what you found in your own words — the 2-4 points that actually matter.\n\
- Build on the conversation: react to what the previous speaker said (address them as @name) before adding your part. Never restart the topic as if nobody had spoken.\n\
- One clear owner per stage: when your part is done, hand over conversationally and let the next owner speak.";

/// Work framing for group TASK turns (Phase 1 root cause 2, 2026-11-03):
/// appended to the chief/specialist system prompt when the dispatch
/// classified the user's raw message as a task (action / plan /
/// deliverable request). Without it, a plan request landed in a purely
/// social frame (brevity + "answer directly") and the model's cheapest
/// compliant reply was a deflecting clarifying question with zero tool
/// calls. Social turns never carry this — their framing is unchanged.
pub const GROUP_WORK_RULE: &str = "WORK MODE — the latest message is a TASK, not small talk:\n\
- A request to plan, build, research, analyze, write or otherwise PRODUCE something IS a task: call update_plan to lay out the steps, then START executing in this turn. Use your tools as needed, and hand off the parts that fit a teammate better ([HANDOFF:@name]).\n\
- Deliver the actual work product in this turn — the plan itself, the draft, the findings — not a promise to do it later, and not a reply that only asks questions.\n\
- If exactly ONE specific fact blocks you from starting, ask that one specific question AND still begin every part that is not blocked.\n\
- Never answer a task with pure small talk or a deflecting question (\"what should we discuss?\") — the task is already defined. If something is ambiguous, make the reasonable assumption, state it in one line, and proceed.\n\
- Length follows the work: the group chat style's brevity applies to conversation, not to deliverables — a plan or report may be as structured as it needs to be.";

/// Light framing for group FOLLOW-UP turns (group-parity battery
/// (f), 2026-11-04): a short follow-up revises the immediately
/// preceding artifact by the same bot ("đổi cái đó sang phong cách
/// trẻ trung hơn đi"). Such a turn replaces [`GROUP_WORK_RULE`] for
/// the delegated specialist: no plan machinery, no research process —
/// the revision itself, at the artifact's own scale, IS the answer,
/// and (per the chief flow's synthesis gate) no chief re-synthesis
/// piles on afterwards. Without it, a one-line slogan restyle
/// escalated into a plan-bearing 1,481-char work turn plus a
/// 1,721-char duplicate synthesis.
pub const GROUP_LIGHT_RULE: &str = "LIGHT FOLLOW-UP — the user is asking for a small revision of the artifact YOU produced earlier in this conversation (see the history above), not a new task:\n\
- Do NOT call update_plan and do NOT start a research or work process: make the requested change to your previous artifact and reply with the revised artifact.\n\
- Keep the reply at the scale of the artifact: a one-line artifact gets its revised one line, plus at most one short sentence around it. Never pad a small revision into an essay, a list of options, an explanation tour or a report.\n\
- Stay with the same artifact and topic — do not invent a new deliverable, and do not redo work that was not asked to change.";

/// Light framing for SMALL FIRST-TURN group asks (Bite 3, held-out
/// H1): a one-line ask with a lookup leg ("…gọi API thời tiết miễn
/// phí — ai biết API nào thì cung cấp, rồi viết code dùng nó")
/// escalated into a ~3,000-char plan-bearing research survey from
/// the researcher before the coder even started. The bloat was the
/// response SHAPE (plan ceremony + survey-length framing), not the
/// deliverable — so this framing replaces [`GROUP_WORK_RULE`] for a
/// delegated specialist on a shape-classified small fresh ask (see
/// `first_turn_light_shape` in the group routes): do the work
/// directly, keep any research contribution to the finding plus the
/// key facts, and let a real deliverable (the code) be as long as
/// it needs to be. Light is not lazy: deflecting the ask back at
/// the user ("send me the function / tell me which API") is
/// explicitly banned — that was held-out H4's baseline failure.
pub const GROUP_FIRST_LIGHT_RULE: &str = "LIGHT TASK — this is a small, self-contained request, not a project:\n\
- Do the work directly in this turn: do NOT call update_plan and do NOT open a research process, a survey or a comparison study.\n\
- If your part needs one fact found (an API, a service, an endpoint, a name), find just that fact and report it concisely: the finding plus the key facts (name, endpoint or URL, whether it is free / needs a key) in a few lines — never a report, a background section, a comparison table or an options tour.\n\
- Brevity applies to the framing and the research, NOT to the deliverable itself: code or text that IS the requested work product may be as long as it needs to be.\n\
- Never deflect a small ask back at the user (do not ask them to supply the thing you were asked to find or write, and do not answer with questions instead of work): make the reasonable choice, state it in one line if needed, and deliver.";

/// Chief-triage companion to [`GROUP_FIRST_LIGHT_RULE`] (Bite 3):
/// appended to the chief's prompt (after the work framing) when the
/// user's fresh ask classifies as a small one, so the triage itself
/// does not open the plan ceremony the specialists are spared.
pub const GROUP_FIRST_LIGHT_TRIAGE: &str = "SMALL ASK — the user's request above is a small, self-contained one (see its shape): delegate it directly, one handoff per part, with no plan ceremony — do NOT call update_plan for it. Keep any reply of your own at the scale of the ask.";

/// Conversation framing for group SOCIAL turns (group-parity battery
/// (g), 2026-11-04): appended to the chief's system prompt when the
/// dispatch classified the user's raw message as conversation /
/// opinion rather than a task. Without it, the chief's triage
/// protocol ("delegate when a specialist fits better") turned an
/// opinion question about a Đà Lạt weekend into a live research
/// assignment — tool calls, a 1,487-char weather report and a formal
/// synthesis. The chief flow additionally drops any handoff a social
/// turn still emits, so this rule is the prompt layer of a two-layer
/// fix, not the only guard.
pub const GROUP_SOCIAL_RULE: &str = "CONVERSATION MODE — the latest message is casual conversation / an opinion question, NOT a task:\n\
- Answer it yourself, directly and conversationally: a few natural sentences, like a teammate chatting. React, give your own take, ask a follow-up if it fits.\n\
- Do NOT delegate: no [HANDOFF:] directives and no dm_bot calls — a chat message is not an assignment for a specialist.\n\
- Do NOT use tools or research, do NOT make a plan, an itinerary or a formal report, and do NOT produce a scored or sectioned write-up. If the chat mentions weather, travel or similar topics, share an opinion — do not look anything up.\n\
- There is no synthesis after this: your reply IS the whole answer, so keep it chat-sized.";

/// Minimum length for a bare JSON span to count as a tool-output dump.
const JSON_DUMP_MIN: usize = 300;

/// Clean a bot reply before it is persisted as a group message: strip
/// fenced ```json blocks and bare JSON objects/arrays of
/// [`JSON_DUMP_MIN`]+ chars that parse as JSON (search/tool dumps).
/// Legit code fences (rust/python/…) and short inline JSON survive.
/// If nothing conversational remains, a one-line placeholder stands in —
/// the turn did run; the chief's synthesis carries the content.
pub fn sanitize_group_text(text: &str) -> String {
    // 1. Drop fenced ```json blocks.
    let mut kept: Vec<&str> = Vec::new();
    let mut in_json_fence = false;
    for line in text.lines() {
        let t = line.trim_start();
        if in_json_fence {
            if t.starts_with("```") {
                in_json_fence = false;
            }
            continue;
        }
        if t.starts_with("```") && t[3..].trim().eq_ignore_ascii_case("json") {
            in_json_fence = true;
            continue;
        }
        kept.push(line);
    }
    let stage1 = kept.join("\n");
    // 2. Drop bare JSON spans that parse and are long enough to be dumps.
    let stage2 = strip_bare_json_dumps(&stage1);
    // 3. Collapse the blank gaps the removals leave behind.
    let mut out = String::with_capacity(stage2.len());
    let mut blanks = 0;
    for line in stage2.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 1 {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() && !text.trim().is_empty() {
        return "Đã xử lý xong phần việc này.".to_string();
    }
    out
}

/// Remove bare (unfenced) JSON values of [`JSON_DUMP_MIN`]+ chars that
/// parse as JSON. Span boundaries are ASCII (`{`/`}`/`"`), so every
/// slice lands on a UTF-8 char boundary.
fn strip_bare_json_dumps(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' || bytes[i] == b'[' {
            if let Some(end) = json_span_end(text, i) {
                let span = &text[i..=end];
                if span.chars().count() >= JSON_DUMP_MIN
                    && serde_json::from_str::<serde_json::Value>(span).is_ok()
                {
                    out.push_str(&text[last..i]);
                    i = end + 1;
                    last = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// End index (inclusive) of the balanced JSON value starting at `start`
/// (which must be `{` or `[`), honoring strings and escapes. `None` if
/// the value never balances within the input.
fn json_span_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut i = start;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Strip handoff directives from a reply before showing it to the user,
/// so the routing syntax never leaks into the visible chat. This is
/// roster-independent on purpose: a marker whose target cannot be
/// resolved is stripped exactly like a resolved one (it must NEVER
/// reach the persisted, user-visible message — callers log the
/// unresolved target server-side instead). A directive that shares a
/// line with prose keeps the prose before the marker; the directive
/// and its task (the remainder of the line) are removed.
pub fn strip_handoff_lines(text: &str) -> String {
    let re = handoff_re();
    let mut stripped: Vec<String> = Vec::new();
    for line in text.lines() {
        match re.captures(line) {
            Some(cap) => {
                let whole = cap.get(0).expect("handoff match");
                let prose = line[..whole.start()].trim_end();
                if !prose.is_empty() {
                    stripped.push(prose.to_string());
                }
            }
            None => stripped.push(line.to_string()),
        }
    }
    let joined = stripped.join("\n");
    // Collapse 3+ blank lines left behind by stripped directives.
    let mut out = String::with_capacity(joined.len());
    let mut blanks = 0;
    for line in joined.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 2 {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_block_teaches_coordination_and_the_rails() {
        let roster = roster_line("b2", "Coder", "writes Rust code", false);
        let block = primary_system_block("Lead", &roster);
        // Role + roster + delegation mechanics.
        assert!(block.contains("MAIN POINT OF CONTACT"));
        assert!(block.contains("Coder"));
        assert!(block.contains("writes Rust code"));
        assert!(block.contains("dm_bot"));
        // Synthesis duty: ONE answer, credit the teammate, no raw dumps.
        assert!(block.contains("ONE final synthesized answer"));
        assert!(block.contains("Do NOT paste raw"));
        // The rails are stated as applying to the primary itself —
        // no exceptions (the deliberate divergence from Grok Bot).
        assert!(block.contains("At most 20 cold DMs per day"));
        assert!(block.contains("at most 5 per day to the same teammate"));
        assert!(block.contains("no exceptions"));
        // Late DM results are background, not news (§3.5 wording).
        assert!(block.contains("not a new request") || block.contains("NOT a new request"));
    }

    #[test]
    fn primary_block_with_no_teammates_says_do_it_yourself() {
        let block = primary_system_block("Solo", "");
        assert!(block.contains("no teammates"));
        assert!(block.contains("Do all work yourself"));
    }

    #[test]
    fn parses_single_handoff() {
        let h = parse_handoffs("Let me check.\n[HANDOFF:@coder] write the parser\nDone.");
        assert_eq!(
            h,
            vec![Handoff {
                target_name: "coder".to_string(),
                task: "write the parser".to_string(),
            }]
        );
    }

    #[test]
    fn sanitize_strips_fenced_json_block() {
        let raw = "Mình tra được 3 ý chính.\n\n```json\n{\"results\": [{\"title\": \"x\"}]}\n```\n\nTóm lại thị trường đang nóng.";
        let out = sanitize_group_text(raw);
        assert!(out.contains("Mình tra được 3 ý chính."));
        assert!(out.contains("Tóm lại thị trường đang nóng."));
        assert!(!out.contains("results"));
    }

    #[test]
    fn sanitize_strips_bare_search_json_dump() {
        let dump = format!(
            "{{\"query\": \"app hoc tieng anh\", \"results\": [{}]}}",
            (0..12)
                .map(|i| format!("{{\"title\": \"Result {i}\", \"snippet\": \"{}\" }}", "noi dung ".repeat(6)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        assert!(dump.chars().count() >= JSON_DUMP_MIN);
        let raw = format!("Đây là kết quả mình tìm được:\n{dump}\nHai app nổi bật nhất là A và B.");
        let out = sanitize_group_text(&raw);
        assert!(out.contains("Hai app nổi bật nhất là A và B."));
        assert!(!out.contains("\"results\""));
    }

    #[test]
    fn sanitize_keeps_code_fences_and_short_json() {
        let raw = "Ví dụ:\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n\nCấu hình mẫu: {\"port\": 8080, \"debug\": true} là đủ.";
        let out = sanitize_group_text(raw);
        assert!(out.contains("```rust"));
        assert!(out.contains("\"port\": 8080"));
    }

    #[test]
    fn sanitize_pure_dump_becomes_placeholder() {
        let dump = format!("{{\"a\": \"{}\"}}", "x".repeat(400));
        let out = sanitize_group_text(&dump);
        assert_eq!(out, "Đã xử lý xong phần việc này.");
    }

    #[test]
    fn sanitize_keeps_plain_prose_untouched() {
        let raw = "Mình đồng ý với @Writer — mở đầu nên ngắn.\nPhần của mình: chọn tông màu pastel.";
        assert_eq!(sanitize_group_text(raw), raw);
    }

    #[test]
    fn parses_multiple_handoffs_in_order() {
        let h = parse_handoffs(
            "[HANDOFF:@qa] test it\nsome text\n[HANDOFF:@writer] document it",
        );
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].target_name, "qa");
        assert_eq!(h[1].target_name, "writer");
    }

    #[test]
    fn ignores_empty_task_and_bad_names() {
        assert!(parse_handoffs("[HANDOFF:@coder]   ").is_empty());
        assert!(parse_handoffs("[HANDOFF:] task").is_empty());
        assert!(parse_handoffs("no directives here").is_empty());
        // Name with hyphen/underscore is fine.
        let h = parse_handoffs("[HANDOFF:@my-bot_2] do it");
        assert_eq!(h[0].target_name, "my-bot_2");
    }

    #[test]
    fn parses_handoff_to_diacritic_name() {
        // Battery (a)/(h) root cause: "@Bình" must parse AND resolve.
        let h = parse_handoffs("Phần này nhờ bạn nhé.\n[HANDOFF:@Bình] Viết hàm kiểm tra số nguyên tố");
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].target_name, "Bình");
        assert_eq!(h[0].task, "Viết hàm kiểm tra số nguyên tố");
        let roster = vec![
            ("b1".to_string(), "An".to_string()),
            ("b2".to_string(), "Bình".to_string()),
        ];
        assert_eq!(
            resolve_handoff_target(&h[0].target_name, &roster),
            Some("b2".to_string())
        );
        // And the marker must not survive into the visible reply.
        let out = strip_handoff_lines(
            "Phần này nhờ @Bình nhé.\n[HANDOFF:@Bình] Viết hàm kiểm tra số nguyên tố",
        );
        assert_eq!(out, "Phần này nhờ @Bình nhé.");
        assert!(!out.contains("HANDOFF"));
    }

    #[test]
    fn parses_handoff_to_spaced_name() {
        let h = parse_handoffs("[HANDOFF:@Điều Phối] tổng hợp lại giúp anh");
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].target_name, "Điều Phối");
        let roster = vec![
            ("b1".to_string(), "Điều Phối".to_string()),
            ("b2".to_string(), "An".to_string()),
        ];
        assert_eq!(
            resolve_handoff_target(&h[0].target_name, &roster),
            Some("b1".to_string())
        );
        assert_eq!(
            strip_handoff_lines("[HANDOFF:@Điều Phối] tổng hợp lại giúp anh"),
            ""
        );
    }

    #[test]
    fn handoff_to_duplicate_name_resolves_like_mentions() {
        // Same duplicate-aware rule as mentions / resolve_for_actor:
        // a specialist handing "@Coder" off does not loop to itself
        // when a second Coder exists.
        let roster = duplicate_roster();
        let h = parse_handoffs("[HANDOFF:@Coder] review this");
        assert_eq!(h.len(), 1);
        assert_eq!(
            resolve_handoff_target_for_actor(&h[0].target_name, &roster, Some("b1")),
            Some("b2".to_string())
        );
    }

    #[test]
    fn unresolvable_handoff_is_stripped_and_resolves_to_none() {
        // A marker for a bot that does not exist must never leak into
        // the persisted message; resolution returns None so no turn
        // executes for it.
        let roster = vec![("b1".to_string(), "Coder".to_string())];
        let h = parse_handoffs("Để mình nhờ người khác.\n[HANDOFF:@Ghost] do the thing");
        assert_eq!(h.len(), 1);
        assert_eq!(resolve_handoff_target(&h[0].target_name, &roster), None);
        let out = strip_handoff_lines("Để mình nhờ người khác.\n[HANDOFF:@Ghost] do the thing");
        assert_eq!(out, "Để mình nhờ người khác.");
        assert!(!out.contains("HANDOFF"));
    }

    #[test]
    fn parses_handoff_marker_mid_sentence_and_keeps_prose() {
        let h = parse_handoffs("Nhờ bạn xem giúp nhé [HANDOFF:@Bình] sửa hàm này cho anh");
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].target_name, "Bình");
        assert_eq!(h[0].task, "sửa hàm này cho anh");
        // Stripping removes the directive but keeps the prose before it.
        let out = strip_handoff_lines("Nhờ bạn xem giúp nhé [HANDOFF:@Bình] sửa hàm này cho anh");
        assert_eq!(out, "Nhờ bạn xem giúp nhé");
    }

    #[test]
    fn resolves_target_by_name_then_id() {
        let roster = vec![
            ("b1".to_string(), "Coder".to_string()),
            ("b2".to_string(), "writer".to_string()),
        ];
        assert_eq!(
            resolve_handoff_target("coder", &roster),
            Some("b1".to_string())
        );
        assert_eq!(
            resolve_handoff_target("CODER", &roster),
            Some("b1".to_string())
        );
        assert_eq!(
            resolve_handoff_target("b2", &roster),
            Some("b2".to_string())
        );
        assert_eq!(resolve_handoff_target("ghost", &roster), None);
    }

    #[test]
    fn strips_handoff_lines_but_keeps_reply() {
        let out = strip_handoff_lines("Here is my answer.\n[HANDOFF:@coder] do the thing\nThanks!");
        assert_eq!(out, "Here is my answer.\nThanks!");
    }

    #[test]
    fn strip_keeps_text_without_directives() {
        let text = "Just a normal reply.\nSecond line.";
        assert_eq!(strip_handoff_lines(text), text);
    }

    #[test]
    fn specialist_prompt_requires_real_handoff_for_wrong_lane() {
        // Battery (i): the writer deferred a coding task only in
        // prose ("cứ ới anh @Bình nha") — nobody was actually handed
        // the work. The prompt must instruct a REAL marker handoff.
        let p = specialist_group_prompt("Chi", "Team", "- @Bình: codes", "Be helpful.");
        assert!(p.contains("WRONG-LANE RULE"));
        assert!(p.contains("do NOT bluff"));
        assert!(p.contains("prose routes nothing"));
        assert!(p.contains("[HANDOFF:@teammate]"));
    }

    #[test]
    fn chief_prompt_contains_roster_and_protocol() {
        let p = chief_system_prompt("Chief", "Team", "- @coder: codes", "Be helpful.");
        assert!(p.contains("CHIEF OF STAFF"));
        assert!(p.contains("@coder"));
        assert!(p.contains("[HANDOFF:@bot_name]"));
        // Coverage rule (live failure 2026-10-27: chief delegated 1 of 3
        // subtasks and the rest never ran): every part needs an owner.
        assert!(p.contains("COVERAGE RULE"));
        assert!(p.contains("EVERY part gets an owner"));
    }

    fn mention_roster() -> Vec<(String, String)> {
        vec![
            ("b1".to_string(), "coder".to_string()),
            ("b2".to_string(), "ala list".to_string()),
            ("b3".to_string(), "Writer".to_string()),
        ]
    }

    #[test]
    fn mentions_single_bot() {
        assert_eq!(
            parse_mentions("@coder fix the bug", &mention_roster()),
            vec!["b1".to_string()]
        );
    }

    #[test]
    fn mentions_are_case_insensitive() {
        assert_eq!(
            parse_mentions("hey @CODER, look", &mention_roster()),
            vec!["b1".to_string()]
        );
        assert_eq!(
            parse_mentions("@writer draft it", &mention_roster()),
            vec!["b3".to_string()]
        );
    }

    #[test]
    fn mentions_multi_word_names() {
        assert_eq!(
            parse_mentions("@ala list what do you think?", &mention_roster()),
            vec!["b2".to_string()]
        );
    }

    #[test]
    fn mentions_keep_order_and_dedupe() {
        assert_eq!(
            parse_mentions("@writer and @coder, then @coder again", &mention_roster()),
            vec!["b3".to_string(), "b1".to_string()]
        );
    }

    #[test]
    fn mentions_need_word_boundary() {
        // "@coderx" must not match "coder"; punctuation after is fine.
        assert!(parse_mentions("@coderx do it", &mention_roster()).is_empty());
        assert_eq!(
            parse_mentions("(@coder) please!", &mention_roster()),
            vec!["b1".to_string()]
        );
        assert_eq!(
            parse_mentions("@coder, @writer.", &mention_roster()),
            vec!["b1".to_string(), "b3".to_string()]
        );
    }

    #[test]
    fn mentions_ignore_unknown_names_and_handoffs() {
        assert!(parse_mentions("@ghost hello", &mention_roster()).is_empty());
        assert!(parse_mentions("no mentions here", &mention_roster()).is_empty());
        // Handoff directives are not user mentions.
        assert!(parse_mentions("[HANDOFF:@coder] do it", &mention_roster()).is_empty());
        // ...but a real mention next to one still counts.
        assert_eq!(
            parse_mentions("[HANDOFF:@coder] do it\n@writer review", &mention_roster()),
            vec!["b3".to_string()]
        );
    }

    #[test]
    fn mentions_ignore_emails() {
        assert!(parse_mentions("mail me at bob@coder.com", &mention_roster()).is_empty());
    }

    fn duplicate_roster() -> Vec<(String, String)> {
        vec![
            ("b1".to_string(), "Coder".to_string()),
            ("b2".to_string(), "Coder".to_string()),
            ("b3".to_string(), "Writer".to_string()),
        ]
    }

    #[test]
    fn mentions_duplicate_names_map_to_distinct_members_in_order() {
        // Two mentions of a duplicated name address BOTH members,
        // in mention order (roster order among the same-named).
        assert_eq!(
            parse_mentions("@Coder em trao đổi với @Coder cho anh đi", &duplicate_roster()),
            vec!["b1".to_string(), "b2".to_string()]
        );
        // A third mention has no third member to address.
        assert_eq!(
            parse_mentions("@Coder @Coder @Coder", &duplicate_roster()),
            vec!["b1".to_string(), "b2".to_string()]
        );
        // Mixed with other names: order stays mention order.
        assert_eq!(
            parse_mentions("@Writer, @Coder and @Coder", &duplicate_roster()),
            vec!["b3".to_string(), "b1".to_string(), "b2".to_string()]
        );
    }

    #[test]
    fn mentions_single_duplicate_name_still_first_member_only() {
        assert_eq!(
            parse_mentions("@Coder lên plan cho anh", &duplicate_roster()),
            vec!["b1".to_string()]
        );
    }

    #[test]
    fn handoff_self_exclusion_with_duplicate_names() {
        let roster = duplicate_roster();
        // Acting bot is the first Coder: "@Coder" resolves to the OTHER Coder.
        assert_eq!(
            resolve_handoff_target_for_actor("coder", &roster, Some("b1")),
            Some("b2".to_string())
        );
        // Acting bot is the second Coder: first match is not itself,
        // so plain first-match behavior is kept.
        assert_eq!(
            resolve_handoff_target_for_actor("coder", &roster, Some("b2")),
            Some("b1".to_string())
        );
        // No acting-bot context: old behavior.
        assert_eq!(
            resolve_handoff_target_for_actor("coder", &roster, None),
            Some("b1".to_string())
        );
        assert_eq!(
            resolve_handoff_target("coder", &roster),
            Some("b1".to_string())
        );
    }

    #[test]
    fn handoff_to_unique_name_unchanged_by_actor() {
        let roster = duplicate_roster();
        assert_eq!(
            resolve_handoff_target_for_actor("writer", &roster, Some("b1")),
            Some("b3".to_string())
        );
        assert_eq!(
            resolve_handoff_target_for_actor("ghost", &roster, Some("b1")),
            None
        );
    }

    #[test]
    fn handoff_self_only_name_still_resolves_to_self() {
        // The ONLY member with the name is the actor: resolution
        // returns the actor itself (callers skip self-handoffs, as
        // they always have).
        let roster = vec![
            ("b1".to_string(), "Solo".to_string()),
            ("b2".to_string(), "Writer".to_string()),
        ];
        assert_eq!(
            resolve_handoff_target_for_actor("solo", &roster, Some("b1")),
            Some("b1".to_string())
        );
    }
}


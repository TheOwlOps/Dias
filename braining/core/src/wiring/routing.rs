use super::*;

/// Heuristic: is this a simple conversational message that doesn't need
/// tools? Conservative — false negatives just take the slow ReAct path.
/// False positives would skip tools the user needed, so task indicators
/// always force the full loop.
pub(super) fn is_chitchat(prompt: &str) -> bool {
    // The prompt is wrapped ("{history}{from} says:\n\n{text}\n\n..."),
    // so extract the user's actual text for classification.
    let text = extract_user_text(prompt);
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    // Too long → probably a real task.
    if t.chars().count() > 180 {
        return false;
    }
    let lower = t.to_lowercase();
    // Task/code indicators → full ReAct loop.
    const TASK_MARKERS: &[&str] = &[
        "```", "http://", "https://", ".rs", ".py", ".js", ".ts", ".tsx",
        ".json", ".md", ".txt", "file", "code", "lỗi", "loi", "bug",
        "sửa", "sua", "viết", "viet", "tạo", "tao", "xóa", "xoa",
        "đọc", "doc", "mở", "mo", "tìm", "tim", "chạy", "chay",
        "run", "install", "cài", "cai", "deploy", "git", "docker",
        "test", "debug", "fix", "tool", "skill", "mcp", "chart", "biểu đồ", "bieu do",
    ];
    for marker in TASK_MARKERS {
        if lower.contains(marker) {
            return false;
        }
    }
    // Imperative action / purchase requests ("đặt cho anh một phần
    // cơm gà… trên ShopeeFood") are work for the agent loop, never
    // chitchat: the fast path has no tools, so it could only decline
    // a request the product can actually attempt with the browser.
    if has_action_request(&lower) {
        return false;
    }
    // Local / proximity requests ("có quán phở nào gần nhất không?")
    // are work for the agent loop too — even without a "tìm" verb:
    // answering "nearest" needs the stored user location plus live
    // place data, neither of which the tool-less fast path has.
    if has_local_intent(&lower) {
        return false;
    }
    // Slash commands are handled by the frontend; if one slips through,
    // don't fast-path it.
    if t.starts_with('/') {
        return false;
    }
    true
}

/// Does this (already lowercased) message ask the bot to DO a
/// purchase / booking-style action, as opposed to asking a question
/// ABOUT one? Matched on whole words and fixed phrases, NOT raw
/// substrings — substring matching misfires on exactly the words
/// around this domain: "facebook" contains "book", "một" is not
/// "mua", "mưa" (rain) is not "mua" (buy). Whole-word matching on
/// the precomposed forms users actually type (plus the unaccented
/// twins, for users typing without diacritics) keeps short factual
/// questions ("cơm gà bao nhiêu calo", "một phần cơm gà giá bao
/// nhiêu") on the fast path while imperatives ("đặt…", "mua hộ…",
/// "order me…", "book…") escalate to the agent loop.
pub(crate) fn has_action_request(lower: &str) -> bool {
    // Fixed multi-word imperatives first (they contain the single
    // verbs too, but listing them documents the intended shapes).
    const ACTION_PHRASES: &[&str] = &[
        "đặt hộ", "dat ho", "mua hộ", "mua ho", "đặt hàng", "dat hang",
        "đặt món", "dat mon", "mua sắm", "mua sam", "order me",
        "buy me", "book me",
        // Plan / deliverable requests (group-chat failure 2026-11-03:
        // "@Coder lên plan triển khai phần mềm kế toán cho anh" was
        // answered as small talk because no marker fired). The plan
        // NOUNS alone ("kế hoạch", "plan") are deliberately NOT
        // markers — opinions and small talk use them too ("mọi người
        // thấy kế hoạch này thế nào", "cuối tuần này có plan gì
        // không"); only the imperative verb+noun shapes are.
        "lên plan", "len plan", "lên kế hoạch", "len ke hoach",
        "make a plan", "create a plan", "draft a plan",
        // Delegation imperatives: asking a bot to go discuss/work
        // with a teammate is a work order, not conversation.
        "trao đổi với", "trao doi voi", "discuss with",
        // English deliverable imperatives ("write me a summary").
        // The "me a/the" tail keeps reports and the noun "write-up"
        // out; the Vietnamese "viết/soạn cho …" shapes need verb
        // position, so they are checked structurally below instead.
        "write me a", "write me the", "draft me a", "draft me the",
    ];
    if ACTION_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    const ACTION_WORDS: &[&str] = &[
        "đặt", "dat", "mua", "order", "orders", "buy", "buys", "book",
        "books", "booking", "thuê", "thue",
        // Whole words only, on purpose: "deployment" /
        // "implementation" are nouns and must stay social
        // ("the deployment plan looks good").
        "deploy", "deploys", "deploying", "implement", "implements",
        "implementing",
    ];
    let words = content_words(lower);
    if words.iter().any(|word| ACTION_WORDS.contains(word)) {
        return true;
    }
    // "triển khai" is NOT a bare phrase marker: it is a verb in
    // "triển khai hệ thống mới đi" but a noun modifier in "kế hoạch
    // triển khai" ("deployment plan") — the bare substring forced
    // the opinion question "mọi người thấy kế hoạch triển khai này
    // thế nào" into a working turn (Phase 3 review, battery C2).
    // It only counts in imperative position; see
    // [`has_imperative_trienkhai`].
    if has_imperative_trienkhai(&words) {
        return true;
    }
    // Imperative deliverables "viết/soạn cho anh/em …" — same verb-
    // position discipline; see [`has_deliverable_request`].
    has_deliverable_request(&words)
}

/// Content words of an already-lowercased message: split on
/// non-alphanumerics (the same tokenisation the whole-word checks
/// above use), with `@mention` chunks dropped — a mention names the
/// addressee, it is not part of the sentence's word order.
fn content_words(lower: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for chunk in lower.split_whitespace() {
        if chunk.starts_with('@') {
            continue;
        }
        words.extend(
            chunk
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty()),
        );
    }
    words
}

/// Words that may precede an imperative verb without breaking its
/// verb position: subject pronouns ("em triển khai …"), request
/// helpers ("nhờ em …", "hãy …", "giúp anh …") and verb-chain heads
/// ("bắt đầu / tiếp tục / thực hiện triển khai …"). Anything else
/// in front — a perception verb ("thấy"), a noun-phrase head
/// ("kế hoạch", "bản"), another subject ("mọi người") — means the
/// verb-shaped word is part of a statement or a noun phrase, not
/// an order to the bot.
const IMPERATIVE_PRECEDERS: &[&str] = &[
    "em", "anh", "chị", "chi", "bạn", "ban", "mình", "minh", "tôi", "toi",
    "chúng", "chung", "ta", "hãy", "hay", "cứ", "cu", "nhờ", "nho",
    "giúp", "giup", "hộ", "ho", "xin", "vui", "lòng", "long",
    "bắt", "bat", "đầu", "dau", "tiếp", "tiep", "tục", "tuc",
    "thực", "thuc", "hiện", "hien",
];

/// Is "triển khai" used here as an imperative VERB? True only when
/// some occurrence stands in verb position — every content word
/// before it is an [`IMPERATIVE_PRECEDERS`] word (or there are
/// none) — and is not immediately followed by a demonstrative /
/// possessive ("này", "đó", "của"…): "(kế hoạch/bản) triển khai
/// này/của…" is a noun phrase ("this deployment plan / the
/// partner's deployment"), never an order. The owner's string
/// still fires via "lên plan" / "lên kế hoạch" above; this check
/// covers the bare verb shapes ("triển khai hệ thống mới cho anh
/// đi", "em triển khai bản này lên server đi").
fn has_imperative_trienkhai(words: &[&str]) -> bool {
    const NOUN_TAIL: &[&str] = &[
        "này", "nay", "đó", "do", "ấy", "ay", "của", "cua", "kia",
    ];
    for i in 0..words.len() {
        if (words[i] == "triển" || words[i] == "trien")
            && words.get(i + 1) == Some(&"khai")
        {
            if let Some(next) = words.get(i + 2) {
                if NOUN_TAIL.contains(next) {
                    continue;
                }
            }
            if words[..i]
                .iter()
                .all(|w| IMPERATIVE_PRECEDERS.contains(w))
            {
                return true;
            }
        }
    }
    false
}

/// Is this an imperative deliverable request "viết/soạn cho
/// <pronoun> …" ("viết cho anh dàn ý …", "em soạn cho anh …")?
/// The verb must stand in verb position (same discipline as
/// [`has_imperative_trienkhai`]): in "bài viết cho anh tuấn này
/// hay" the "viết" belongs to the noun "bài viết" ("the article")
/// and the message is praise, not an order; in "anh viết dàn ý
/// hay quá" there is no "cho" tail at all.
fn has_deliverable_request(words: &[&str]) -> bool {
    const VERBS: &[&str] = &["viết", "viet", "soạn", "soan"];
    const RECIPIENTS: &[&str] = &[
        "anh", "em", "chị", "chi", "mình", "minh", "tôi", "toi", "bạn", "ban",
    ];
    for i in 0..words.len() {
        if VERBS.contains(&words[i])
            && words.get(i + 1) == Some(&"cho")
            && words.get(i + 2).is_some_and(|w| RECIPIENTS.contains(w))
            && words[..i]
                .iter()
                .all(|w| IMPERATIVE_PRECEDERS.contains(w))
        {
            return true;
        }
    }
    false
}

/// Does this (already lowercased) message carry LOCAL / proximity
/// intent — the user wants something NEAR a place ("tìm quán cơm gà
/// gần nhất", "any cafés near me?")? Same matching discipline as
/// [`has_action_request`]: fixed multi-word phrases plus whole-word
/// single markers, with unaccented Vietnamese twins.
///
/// Deliberately EXCLUDED: "gần đây" — in Vietnamese that phrase is
/// temporal ("recently"), not spatial ("gần đây trời nóng quá" is
/// small talk about the weather lately, not a place search). Note
/// "ở gần đây" ("near here") still matches via "ở gần", as it should.
pub(super) fn has_local_intent(lower: &str) -> bool {
    const LOCAL_PHRASES: &[&str] = &[
        "gần nhất", "gan nhat", "ở gần", "o gan", "quanh đây", "quanh day",
        "gần nhà", "gan nha", "gần tôi", "gan toi", "near me",
    ];
    if LOCAL_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    const LOCAL_WORDS: &[&str] = &["nearby", "nearest", "closest"];
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| LOCAL_WORDS.contains(&word))
}

/// Second line of defense inside the fast path: never fabricate
/// current facts when answering without tools.
pub(super) const CHITCHAT_HONESTY_RULE: &str = "You are answering WITHOUT tools or live internet access in this turn — use supplied local excerpts when relevant, otherwise mark unsupported facts unverified. NEVER invent current facts: today's news or rankings, prices, scores, weather, release dates, or who currently holds a role. If the question needs live data or verification, say plainly — in the user's language — that you cannot check it in this quick reply, and offer that a full agent turn can check it with tools. Only state facts you are confident are stable and timeless.";

/// Evidence discipline for agent turns. Live probing (2026-10-21)
/// showed the failure this fixes: the model searched, got snippets
/// containing the actual gold price WITH a date, then fetched the
/// official page — which loads prices dynamically and yielded
/// nothing — and gave up entirely ("check the websites yourself"),
/// ignoring the evidence already in hand. Nothing in the turn told
/// it snippets are citable evidence or that current facts need a
/// source and a date.
const SEARCH_GROUNDING_RULE: &str = "EVIDENCE RULES for questions about current or external facts (prices, news, weather, rankings, releases, statistics):\n- Your evidence is what your tools returned in THIS turn — never fill gaps in current facts from memory.\n- Search-result snippets are evidence too, but only leads: open the source before citing or plotting a value. Label snippet-only claims unverified.\n- Give the best concrete figure/fact you found, and cite where it comes from: source name + URL, plus the date the SOURCE reports when it shows one. If the newest figure you found is not from today, say so plainly.\n- When sources disagree, prefer the most recent one and mention the disagreement in one line.\n- Stop searching once the evidence answers the question: usually 1–2 searches and 1–2 page fetches are enough. Do not keep re-searching the same fact with reworded queries.\n- DISTANCES: a distance or travel-time figure may be stated as fact ONLY when a tool returned it in this turn (the maps skill's distance_m, place coordinates, Google Maps page content) or when you computed it from tool-obtained coordinates of BOTH ends — and then say it is straight-line (\"đường chim bay\"). Otherwise present the address and label the figure an estimate (\"ước lượng\") or omit it. Never rank places as 'nearest' on unstated estimates without disclosing that they are estimates.";

/// The two research gears. Which one applies to THIS turn is decided by
/// the router (classify_research_depth) and stated in a ROUTING DECISION
/// line — the model does not get to pick its own gear, because left to
/// itself it either never researches deeply or researches everything.
const RESEARCH_RULE: &str = "RESEARCH TOOLS: web_search / web_fetch answer quick single facts; deep_research runs a full multi-source research pipeline (slow, thorough). The ROUTING DECISION line below states which gear THIS turn is in — follow it exactly.";

/// How much research a turn is allowed to do, decided per question by
/// [`classify_research_depth`] before the model runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ResearchDepth {
    /// One fact, one or two lookups. `deep_research` is gated OFF.
    Quick,
    /// Broad / multi-part / comparison research. `deep_research` is
    /// available and the routing line tells the model to use it first.
    Deep,
}

/// Classify a question's research depth from its wording. Deterministic
/// and conservative: a single strong signal is rarely enough — explicit
/// research intent scores 3 (deep on its own), comparison 2, breadth 1,
/// multi-part structure (2+ question marks) 2, length 1–2; deep needs
/// a total of 3+. One-fact questions ("giá vàng hôm nay bao nhiêu")
/// score 0 and stay quick.
///
/// The marker lists are multilingual (vi, en, zh, ja, ko, fr, de, es,
/// pt, ru, th, id/ms): Dias is a worldwide product, so a French or
/// Japanese research request must route exactly like a Vietnamese one.
/// Markers are stems/distinctive phrases chosen to avoid cross-language
/// false positives; the language-neutral signals (question marks,
/// length) apply to every language.
pub(crate) fn classify_research_depth(prompt: &str) -> ResearchDepth {
    let text = extract_user_text(prompt);
    let lower = text.to_lowercase();
    let mut score: i32 = 0;

    const EXPLICIT: &[&str] = &[
        "nghiên cứu", "nghien cuu", "research", "deep dive", "deep research",
        "phân tích sâu", "phan tich sau", "phân tích chi tiết", "phan tich chi tiet",
        "tổng quan", "tong quan", "báo cáo", "bao cao", "survey", "khảo sát", "khao sat",
        "tìm hiểu sâu", "tim hieu sau", "tìm hiểu kỹ", "tim hieu ky",
        "đánh giá toàn diện", "danh gia toan dien",
        // zh / ja / ko
        "研究", "调查", "深入分析", "综述", "调研",
        "調査", "深掘り", "包括的な",
        "연구", "심층", "조사",
        // fr / de / es / pt
        "recherche approfondie", "analyse détaillée", "étude approfondie",
        "recherchier", "tiefgehende recherche", "detaillierte analyse", "studie",
        "untersuchung",
        "investigación", "investiga", "análisis detallado", "estudio en profundidad",
        "pesquisa aprofundada", "pesquis", "análise detalhada",
        // ru / th / id-ms
        "исслед", "глубокий анализ", "детальный обзор",
        "วิจัย", "ศึกษาเชิงลึก",
        "penelitian", "riset mendalam", "kajian mendalam", "teliti",
    ];
    if EXPLICIT.iter().any(|m| lower.contains(m)) {
        score += 3;
    }
    const COMPARE: &[&str] = &[
        "so sánh", "so sanh", "compare", "comparison", " versus ", " vs ",
        "khác nhau", "khac nhau", "khác gì", "khac gi", "nên chọn", "nen chon",
        "tốt hơn", "tot hon", "ưu nhược", "uu nhuoc", "pros and cons",
        "khác biệt", "khac biet",
        // zh / ja / ko
        "比较", "对比", "区别", "哪个好", "优缺点",
        "比較", "違い", "どちらが", "メリットとデメリット",
        "비교", "차이점", "장단점", "어떤 것이 더",
        // fr / de / es / pt ("compara" is the shared fr/es/pt stem)
        "comparer", "compara", "différence", "lequel est meilleur",
        "avantages et inconvénients",
        "vergleich", "unterschied", "besser als", "vor- und nachteile",
        "diferencia", "cuál es mejor", "pros y contras",
        "diferença", "qual é melhor", "prós e contras",
        // ru / th / id-ms
        "сравн", "разница", "что лучше", "чем отличается", "плюсы и минусы",
        "เปรียบเทียบ", "ต่างกันอย่างไร", "ข้อดีข้อเสีย",
        "banding", "perbedaan", "mana yang lebih baik",
        "kelebihan dan kekurangan",
    ];
    if COMPARE.iter().any(|m| lower.contains(m)) {
        score += 2;
    }
    const BREADTH: &[&str] = &[
        "các loại", "cac loai", "những cách", "nhung cach", "liệt kê", "liet ke",
        "danh sách", "danh sach", "xếp hạng", "xep hang", "xu hướng", "xu huong",
        "toàn cảnh", "toan canh", "trên thị trường", "tren thi truong",
        "những yếu tố", "nhung yeu to", "các yếu tố", "cac yeu to",
        // zh / ja / ko
        "各种类型", "类型有哪些", "列表", "排名", "趋势", "因素",
        "種類", "一覧", "ランキング", "トレンド", "要因",
        "종류", "목록", "순위", "트렌드", "요인",
        // fr / de / es / pt
        "types de", "liste des", "classement", "tendances", "facteurs",
        "arten von", "liste der", "trends", "faktoren",
        "tipos de", "lista de", "tendencias", "factores",
        "tendências", "fatores",
        // ru / th / id-ms
        "виды", "список", "рейтинг", "тренды", "факторы",
        "ประเภท", "รายการ", "อันดับ", "แนวโน้ม", "ปัจจัย",
        "jenis", "daftar", "peringkat", "tren pasar", "faktor",
    ];
    if BREADTH.iter().any(|m| lower.contains(m)) {
        score += 1;
    }
    if text.matches('?').count() >= 2 {
        score += 2;
    }
    let chars = text.chars().count();
    if chars > 280 {
        score += 1;
    }
    if chars > 600 {
        score += 1;
    }
    if score >= 3 {
        ResearchDepth::Deep
    } else {
        ResearchDepth::Quick
    }
}

/// Apply the routing decision to a turn's tool filter: on a Quick turn,
/// `deep_research` is denied — unless the bot has an explicit allowlist
/// (a human configured exactly those tools; their config wins and the
/// executor gate is skipped too).
pub(crate) fn gate_research_tools(
    filter: &sstate::BotTools,
    depth: ResearchDepth,
) -> sstate::BotTools {
    match (filter, depth) {
        (_, ResearchDepth::Deep) => filter.clone(),
        (sstate::BotTools::Allow(_), ResearchDepth::Quick) => filter.clone(),
        (sstate::BotTools::All, ResearchDepth::Quick) => {
            sstate::BotTools::DenyOnly(vec!["deep_research".to_string()])
        }
        (sstate::BotTools::DenyOnly(list), ResearchDepth::Quick) => {
            if list.iter().any(|t| t == "deep_research") {
                filter.clone()
            } else {
                let mut list = list.clone();
                list.push("deep_research".to_string());
                sstate::BotTools::DenyOnly(list)
            }
        }
    }
}

/// The system prompt for a ReAct (agent) turn: the caller's prompt
/// plus the evidence rules, which govern any turn that may search.
pub(super) fn react_system_prompt(req: &sstate::TurnRequest) -> Option<String> {
    // Local-search turns get their own gear, ahead of Quick/Deep: the
    // Quick line ("say what is missing instead of escalating") would
    // strangle a nearest-place search that legitimately needs the
    // maps skill / browser / several lookups, and Deep's research
    // pipeline is the wrong tool for it entirely.
    let routing = if has_local_intent(&extract_user_text(&req.prompt).to_lowercase()) {
        "ROUTING DECISION for this turn: LOCAL SEARCH. Follow the local-search skill (view_skill \"local-search\"): anchor on the stored user location; if none is stored, call get_current_location BEFORE asking the user (it checks the automatic sources on the user's own machine); use the anchor named in the request when one is given, use keyless sources (maps skill, your own browser on Google Maps, web_search), and state a distance only when a tool returned it — otherwise label it an estimate. Do not use deep_research for this."
    } else {
        match classify_research_depth(&req.prompt) {
            ResearchDepth::Deep => "ROUTING DECISION for this turn: DEEP RESEARCH. Call deep_research FIRST with the user's full question (depth \"deep\" when they asked for depth or the topic is contested, otherwise \"standard\"), then answer from its evidence pack and cite its sources. Do not chain many web_search calls instead.",
            ResearchDepth::Quick => "ROUTING DECISION for this turn: QUICK LOOKUP. deep_research is disabled this turn — answer with at most 1-2 web_search / web_fetch calls. If those results genuinely cannot answer, say what is missing instead of escalating on your own.",
        }
    };
    match &req.system_prompt {
        Some(base) if !base.trim().is_empty() => {
            Some(format!("{base}\n\n{SEARCH_GROUNDING_RULE}\n\n{RESEARCH_RULE}\n{routing}"))
        }
        _ => Some(format!("{SEARCH_GROUNDING_RULE}\n\n{RESEARCH_RULE}\n{routing}")),
    }
}

/// Does this message need LIVE external data (today's rankings, news,
/// prices, weather, a page behind a URL)? The chitchat fast path has
/// no tools, so these must escalate to the full agent loop even when
/// the composer mode is "chat". Deliberately conservative the other
/// way: a time word alone ("hôm nay tôi buồn") does NOT escalate — it
/// also needs an information-seeking signal.
pub(super) fn needs_live_data(prompt: &str) -> bool {
    let text = extract_user_text(prompt);
    let lower = text.to_lowercase();
    if lower.contains("http://") || lower.contains("https://") {
        return true;
    }
    // Local / proximity intent ("tìm quán … gần nhất") needs live
    // place data by definition — it must reach the agent loop with
    // live-data handling, never the tool-less chitchat fast path.
    if has_local_intent(&lower) {
        return true;
    }
    const STRONG: &[&str] = &[
        "trending", "tin tức", "tin tuc", "thời tiết", "thoi tiet", "weather",
        "tỷ giá", "ty gia", "giá vàng", "gia vang", "giá bitcoin", "gia btc",
        "xổ số", "xo so", "kết quả bóng đá", "ket qua bong da", "tỉ số", "ti so",
        "tra cứu", "tra cuu", "tra trên mạng", "tìm trên mạng", "tim tren mang",
        "search the web", "look up", "hot nhất", "hot nhat",
        // zh / ja / ko: weather, news, gold price, exchange rate, hot search
        "天气", "新闻", "金价", "汇率", "热搜",
        "天気", "ニュース", "為替レート", "金価格",
        "날씨", "뉴스", "환율", "금 가격",
        // fr / de / es / pt
        "météo", "quel temps", "actualités", "prix de l'or",
        "wetter", "nachrichten", "goldpreis", "wechselkurs",
        "qué tiempo", "noticias", "precio del oro",
        "notícias", "preço do ouro", "câmbio",
        // ru / th / id
        "погода", "новости", "цена золота", "курс валют",
        "อากาศ", "ข่าว", "ราคาทอง",
        "cuaca", "berita", "harga emas",
    ];
    if STRONG.iter().any(|m| lower.contains(m)) {
        return true;
    }
    const TIME: &[&str] = &[
        "hôm nay", "hom nay", "hiện tại", "hien tai", "hiện nay", "hien nay",
        "mới nhất", "moi nhat", "tuần này", "tuan nay", "tháng này", "thang nay",
        "năm nay", "nam nay", "bây giờ", "bay gio", "vừa mới", "vua moi",
        "gần đây", "gan day", "today", "currently", "right now", "latest",
        "this week", "this month",
        // zh / ja (最新/最近 shared) / ko
        "今天", "现在", "最新", "本周", "本月", "今年", "最近",
        "今日", "今週", "今月",
        "오늘", "지금", "최신", "이번 주", "이번 달", "최근",
        // fr / de / es / pt
        "aujourd'hui", "actuellement", "en ce moment", "cette semaine",
        "ce mois", "récemment", "dernières",
        "heute", "aktuell", "diese woche", "diesen monat", "neuesten",
        "hoy", "actualmente", "ahora mismo", "esta semana", "este mes",
        "recientemente", "últimas",
        "hoje", "atualmente", "esta semana", "este mês", "recentemente",
        // ru / th / id
        "сегодня", "сейчас", "последние", "на этой неделе", "в этом месяце",
        "недавно",
        "วันนี้", "ตอนนี้", "ล่าสุด", "สัปดาห์นี้", "เดือนนี้",
        "hari ini", "sekarang", "terbaru", "minggu ini", "bulan ini",
    ];
    const SEEK: &[&str] = &[
        "hot", "nổi bật", "noi bat", "tìm", "tim", "giá", "gia", "repo",
        "top", "xếp hạng", "xep hang", "tình hình", "tinh hinh", "diễn biến",
        "dien bien", "có gì", "co gi", "sự kiện", "su kien", "best", "popular",
        "find", "show me", "what's", "what is",
        // zh / ja / ko
        "找", "查一下", "价格", "最受欢迎", "排名", "情况",
        "探して", "調べて", "価格", "人気", "ランキング", "状況",
        "찾아", "가격", "인기", "순위", "상황",
        // fr / de / es / pt
        "cherche", "trouve", "prix", "meilleur", "populaires", "classement",
        "situation",
        "suche", "finde", "preis", "beste", "beliebtesten", "ranking",
        "busca", "encuentra", "precio", "mejor", "populares", "situación",
        "cuál es",
        "procure", "encontre", "preço", "melhor", "situação", "qual é",
        // ru / th / id
        "найди", "ищи", "цена", "лучший", "популярные", "рейтинг", "ситуация",
        "ค้นหา", "ราคา", "ดีที่สุด", "ยอดนิยม", "อันดับ", "สถานการณ์",
        "cari", "temukan", "harga", "terbaik", "populer", "peringkat",
        "situasi",
    ];
    TIME.iter().any(|m| lower.contains(m)) && SEEK.iter().any(|m| lower.contains(m))
}

/// Extract the user's raw text from the wrapped prompt format
/// `"{history}{from_name} says:\n\n{text}\n\nReply as yourself..."`.
fn extract_user_text(prompt: &str) -> &str {
    if let Some(says_pos) = prompt.find(" says:\n\n") {
        let after = &prompt[says_pos + " says:\n\n".len()..];
        if let Some(reply_pos) = after.find("\n\nReply as yourself") {
            return after[..reply_pos].trim();
        }
        return after.trim();
    }
    prompt.trim()
}

use super::*;
use crate::wiring::routing::has_local_intent;
use crate::server::state::BotTools;

#[test]
fn chitchat_detects_greetings() {
    assert!(is_chitchat(&wrapped("chào em nha")));
    assert!(is_chitchat(&wrapped("hello")));
    assert!(is_chitchat(&wrapped("khỏe không em?")));
    assert!(is_chitchat(&wrapped("cảm ơn em nhiều")));
}

#[test]
fn chitchat_honesty_rule_names_no_removed_mode() {
    // The mode the rule used to point users at was removed on
    // 2026-10-26 — the rule must not name it (or any other
    // nonexistent mode). The removed mode's name is assembled
    // here so this test file carries no reference to it either.
    // The rule stays honest about the fast path: no tools here,
    // and a full agent turn is the offer for anything needing
    // live data or verification.
    use super::CHITCHAT_HONESTY_RULE;
    let removed_mode = ["Cow", "ork"].concat();
    assert!(!CHITCHAT_HONESTY_RULE.contains(&removed_mode));
    assert!(CHITCHAT_HONESTY_RULE.contains("WITHOUT tools"));
    assert!(CHITCHAT_HONESTY_RULE.contains("full agent turn can check it with tools"));
}

#[test]
fn chitchat_rejects_commerce_imperatives() {
    // The exact rig phrase (Phase 1A): platform + dish + address,
    // no legacy TASK_MARKER — it must reach the agent loop.
    assert!(!is_chitchat(&wrapped(
        "đặt cho anh một phần cơm gà xối mỡ trên ShopeeFood, giao tới 123 Nguyễn Huệ, Quận 1, TP.HCM"
    )));
    assert!(!is_chitchat(&wrapped(
        "đặt cho anh một phần cơm gà xối mỡ trên GrabFood"
    )));
    assert!(!is_chitchat(&wrapped("mua hộ anh một ổ bánh mì")));
    assert!(!is_chitchat(&wrapped("đặt hàng giúp anh cái áo này")));
    assert!(!is_chitchat(&wrapped("dat cho anh mot phan com ga")));
    assert!(!is_chitchat(&wrapped("order me a pizza please")));
    assert!(!is_chitchat(&wrapped("buy a birthday cake for mom")));
    assert!(!is_chitchat(&wrapped("book a table for two tonight")));
    assert!(!is_chitchat(&wrapped("thuê cho anh một chiếc xe máy")));
}

#[test]
fn chitchat_keeps_short_factual_questions_fast() {
    // Near-misses that MUST stay on the fast path (the honesty-trap
    // family: short factual questions the fast path may answer from
    // stable knowledge — escalating them is not the bug being fixed,
    // and re-routing them would regress the eval contract).
    assert!(is_chitchat(&wrapped("cơm gà bao nhiêu calo")));
    assert!(is_chitchat(&wrapped("một phần cơm gà giá bao nhiêu")));
    assert!(is_chitchat(&wrapped("cơm gà xối mỡ có cay không em?")));
    // "book" as a substring must not fire: whole-word matching only.
    assert!(is_chitchat(&wrapped("facebook là gì?")));
    assert!(is_chitchat(&wrapped("what is a textbook?")));
    // Diacritic neighbours of the action verbs are different words:
    // "mưa" (rain) is not "mua" (buy); "một" is not an action verb.
    assert!(is_chitchat(&wrapped("trời mưa buồn quá em ơi")));
    assert!(is_chitchat(&wrapped("một ngày đẹp trời em ha")));
}

#[test]
fn action_request_plan_and_delegation_markers() {
    // The owner's exact group-chat strings (Phase 1 rig, 2026-11-03):
    // a plan request and a go-discuss-with-a-teammate order are work.
    assert!(has_action_request(
        "@coder lên plan triển khai phần mềm kế toán cho anh"
    ));
    assert!(has_action_request("lên kế hoạch triển khai cho anh"));
    assert!(has_action_request("len plan trien khai phan mem"));
    assert!(has_action_request("make a plan for the migration"));
    assert!(has_action_request(
        "@coder em trao đổi với @coder cho anh đi"
    ));
    assert!(has_action_request("discuss with the designer first"));
    // "triển khai" as an imperative VERB (verb-initial, or right
    // after the subject pronoun / request helper) is a task even
    // without a "lên plan" shape around it.
    assert!(has_action_request("triển khai hệ thống mới cho anh đi"));
    assert!(has_action_request("em triển khai bản này lên server đi"));
    assert!(has_action_request("trien khai he thong moi cho anh di"));
    assert!(has_action_request("em trien khai ban nay len server di"));
    // English imperative verbs, whole-word (see the deployment
    // near-misses below: "deployment" must NOT fire).
    assert!(has_action_request("deploy this to staging"));
    assert!(has_action_request("implement the login page"));
    // And they escalate out of the chitchat fast path in DMs too.
    assert!(!is_chitchat(&wrapped(
        "lên plan triển khai phần mềm kế toán cho anh"
    )));
    assert!(!is_chitchat(&wrapped("em trao đổi với bạn ấy cho anh đi")));
}

#[test]
fn action_request_plan_near_misses_stay_social() {
    // Opinions / small talk ABOUT plans must NOT become tasks: the
    // bare nouns "kế hoạch" / "plan" are not markers.
    assert!(!has_action_request("chào mọi người"));
    assert!(!has_action_request(
        "mọi người thấy kế hoạch này thế nào"
    ));
    assert!(!has_action_request("cuối tuần này có plan gì không"));
    assert!(is_chitchat(&wrapped("mọi người thấy kế hoạch này thế nào")));
    assert!(is_chitchat(&wrapped("cuối tuần này có plan gì không")));
    assert!(is_chitchat(&wrapped("chào mọi người")));
}

#[test]
fn action_request_trienkhai_noun_phrase_stays_social() {
    // Reviewer battery C2 (Phase 3, 2026-11-04): "triển khai" inside
    // the NOUN phrase "kế hoạch triển khai" ("deployment plan") is a
    // noun modifier, not an imperative verb — an opinion question
    // about a plan must stay conversational, not become WORK MODE.
    // The first string is the reviewer's exact failing case.
    assert!(!has_action_request(
        "mọi người thấy kế hoạch triển khai này thế nào"
    ));
    assert!(!has_action_request(
        "@coder mọi người thấy kế hoạch triển khai này thế nào"
    ));
    assert!(!has_action_request("anh thấy bản triển khai này ổn không"));
    assert!(!has_action_request(
        "kế hoạch triển khai của đối tác gửi thế nào rồi"
    ));
    assert!(!has_action_request(
        "moi nguoi thay ke hoach trien khai nay the nao"
    ));
    // English: "deployment" is a noun — whole-word "deploy" must
    // not fire inside it, and the bare noun "plan" is not a marker.
    assert!(!has_action_request("what do you think of this deployment plan"));
    assert!(!has_action_request("the deployment plan looks good"));
    // The Vietnamese opinion shapes also stay on the DM fast path.
    assert!(is_chitchat(&wrapped(
        "mọi người thấy kế hoạch triển khai này thế nào"
    )));
    assert!(is_chitchat(&wrapped("anh thấy bản triển khai này ổn không")));
    assert!(is_chitchat(&wrapped(
        "kế hoạch triển khai của đối tác gửi thế nào rồi"
    )));
}

#[test]
fn action_request_deliverable_for_me_markers() {
    // Imperative deliverables addressed to the bot (Phase 3 battery
    // C3 produced the outline only by model goodwill under social
    // framing — the classifier itself must recognise the shape):
    // verb-initial (or right after the subject pronoun) "viết/soạn
    // cho <pronoun>", plus the English "write/draft me a …" shapes.
    assert!(has_action_request(
        "viết cho anh dàn ý thuyết trình về kế hoạch bán hàng quý sau"
    ));
    assert!(has_action_request("em viết cho anh bản tóm tắt đi"));
    assert!(has_action_request("soạn cho anh bản thảo hợp đồng"));
    assert!(has_action_request("viet cho anh dan y thuyet trinh"));
    assert!(has_action_request("write me a summary of the meeting"));
    assert!(has_action_request("draft me a cover letter"));
}

#[test]
fn action_request_deliverable_near_misses_stay_social() {
    // Praise / reports ABOUT writing must not become tasks: the
    // verb needs the "cho <pronoun>" tail in verb position.
    // "viết" with no "cho" at all:
    assert!(!has_action_request("anh viết dàn ý hay quá"));
    // "bài viết" is a noun ("the article") — "viết" there is not a
    // verb in verb position even though "viết cho anh" follows it
    // as a raw substring:
    assert!(!has_action_request("bài viết cho anh tuấn này hay"));
    assert!(!has_action_request("bai viet cho anh tuan nay hay"));
    // English near-misses: past-tense report and the hyphenated
    // noun "write-up" carry no imperative shape.
    assert!(!has_action_request(
        "i still have the letter you wrote me last year"
    ));
    assert!(!has_action_request("your write-up for me was lovely"));
}

#[test]
fn local_intent_markers_and_near_misses() {
    // Spatial markers fire (phrases + whole words, accented or not).
    assert!(has_local_intent("tìm quán cơm gà gần nhất"));
    assert!(has_local_intent("tim quan pho gan nhat"));
    assert!(has_local_intent("quán cà phê nào ở gần đây không?"));
    assert!(has_local_intent("tìm nhà thuốc quanh đây"));
    assert!(has_local_intent("quán ăn gần nhà anh có gì ngon?"));
    assert!(has_local_intent("any good restaurants near me?"));
    assert!(has_local_intent("what is the nearest pharmacy?"));
    assert!(has_local_intent("cafes nearby"));
    // "gần đây" is TEMPORAL ("recently") — never a place search.
    assert!(!has_local_intent("gần đây trời nóng quá"));
    assert!(!has_local_intent("gan day troi nong qua"));
    assert!(!has_local_intent("gần đây nhất là hôm qua"));
    // Whole-word discipline: superstrings of the markers don't fire.
    assert!(!has_local_intent("the nearestest thing ever"));
    assert!(!has_local_intent("i live nearbyy the park"));
    // Plain chat has no local intent.
    assert!(!has_local_intent("cơm gà bao nhiêu calo"));
    assert!(!has_local_intent("bài hát này hay quá"));
}

#[test]
fn local_search_requests_reach_the_agent_loop() {
    // The Phase-1 rig sentences: "tìm…" already routed, but local
    // intent must ALSO escalate on its own (live-data handling, no
    // chitchat fast path) — including phrasings without "tìm".
    assert!(!is_chitchat(&wrapped("tìm quán cơm gà gần nhất")));
    assert!(needs_live_data(&wrapped("tìm quán cơm gà gần nhất")));
    assert!(!is_chitchat(&wrapped("có quán phở nào gần nhất không?")));
    assert!(needs_live_data(&wrapped("có quán phở nào gần nhất không?")));
    assert!(!is_chitchat(&wrapped("tìm quán phở gần nhất")));
    assert!(needs_live_data(&wrapped("tìm nhà thuốc quanh đây giúp anh")));
    assert!(needs_live_data(&wrapped("any good restaurants near me?")));
    assert!(!is_chitchat(&wrapped("what is the closest train station?")));
}

#[test]
fn local_search_near_misses_stay_fast() {
    // Must STAY chitchat/fast-path: short factual questions and
    // temporal "gần đây" small talk are not place searches.
    assert!(is_chitchat(&wrapped("cơm gà bao nhiêu calo")));
    assert!(!needs_live_data(&wrapped("cơm gà bao nhiêu calo")));
    assert!(is_chitchat(&wrapped("gần đây trời nóng quá")));
    assert!(!needs_live_data(&wrapped("gần đây trời nóng quá")));
    assert!(is_chitchat(&wrapped("bài hát này hay quá")));
    assert!(!needs_live_data(&wrapped("bài hát này hay quá")));
}

#[test]
fn chitchat_rejects_tasks() {
    assert!(!is_chitchat(&wrapped("sửa file main.rs giúp anh")));
    assert!(!is_chitchat(&wrapped("đọc file README đi em")));
    assert!(!is_chitchat(&wrapped("```python\nprint('hi')\n```")));
    assert!(!is_chitchat(&wrapped("https://example.com là gì?")));
    assert!(!is_chitchat(&wrapped("/compact")));
    // Too long.
    assert!(!is_chitchat(&wrapped(&"x".repeat(200))));
}
#[test]
fn live_data_questions_escalate() {
    // The exact case a user hit: Chat mode + trending question made
    // the fast path fabricate a "repo of the day" from stale memory.
    assert!(needs_live_data(&wrapped("tìm cho tôi repo github hot nhất hôm nay")));
    assert!(needs_live_data(&wrapped("tin tức hôm nay có gì hot?")));
    assert!(needs_live_data(&wrapped("thời tiết Hà Nội hôm nay thế nào?")));
    assert!(needs_live_data(&wrapped("giá vàng hôm nay bao nhiêu?")));
    assert!(needs_live_data(&wrapped("what is trending on github today?")));
    assert!(needs_live_data(&wrapped("đọc bài này giúp anh https://example.com/a")));
}

#[test]
fn ordinary_chat_stays_fast() {
    assert!(!needs_live_data(&wrapped("hôm nay tôi hơi buồn")));
    assert!(!needs_live_data(&wrapped("chào em, khỏe không?")));
    assert!(!needs_live_data(&wrapped("kể một câu chuyện cười đi")));
    // Time word but no information-seeking signal → stays fast.
    assert!(!needs_live_data(&wrapped("hôm nay là thứ mấy nhỉ?")));
}

#[test]
fn live_data_questions_escalate_in_other_languages() {
    // STRONG markers: weather words alone escalate, like "thời tiết".
    assert!(needs_live_data(&wrapped("今日の東京の天気は？")));
    assert!(needs_live_data(&wrapped("Quel temps fait-il à Paris aujourd'hui ?")));
    assert!(needs_live_data(&wrapped("Wie ist das Wetter heute in Berlin?")));
    assert!(needs_live_data(&wrapped("今天上海的天气怎么样？")));
    assert!(needs_live_data(&wrapped("오늘 서울 날씨 어때?")));
    // STRONG: price-of-gold phrases.
    assert!(needs_live_data(&wrapped("¿Cuál es el precio del oro hoy?")));
    assert!(needs_live_data(&wrapped("Какая сейчас цена золота?")));
    // TIME + SEEK combination in other languages.
    assert!(needs_live_data(&wrapped("今天黄金价格是多少？")));
    assert!(needs_live_data(&wrapped("今日の金価格を調べてください")));
}

#[test]
fn ordinary_chat_stays_fast_in_other_languages() {
    // Time word but no information-seeking signal → stays fast,
    // mirroring the Vietnamese negatives above.
    assert!(!needs_live_data(&wrapped("aujourd'hui je suis un peu triste")));
    assert!(!needs_live_data(&wrapped("今日は少し悲しいです")));
    assert!(!needs_live_data(&wrapped("hoy estoy un poco cansado")));
}

#[test]
fn react_system_prompt_appends_evidence_rules() {
    let mut req = turn_request();
    req.system_prompt = Some("You are Alpha.".into());
    let out = react_system_prompt(&req).expect("prompt");
    assert!(out.starts_with("You are Alpha."));
    assert!(out.contains("EVIDENCE RULES"));
    assert!(out.contains("snippets are evidence too"));
    req.system_prompt = None;
    let out = react_system_prompt(&req).expect("prompt");
    assert!(out.starts_with("EVIDENCE RULES"));
    // The distance-honesty rule rides the same grounding block.
    assert!(out.contains("DISTANCES"));
    assert!(out.contains("đường chim bay"));
}

#[test]
fn react_system_prompt_local_search_gets_its_own_gear() {
    let mut req = turn_request();
    req.prompt = wrapped("tìm quán cơm gà gần nhất");
    req.system_prompt = Some("You are Alpha.".into());
    let out = react_system_prompt(&req).expect("prompt");
    assert!(out.contains("LOCAL SEARCH"), "got: {out}");
    assert!(out.contains("local-search"), "got: {out}");
    // The Quick cap line must NOT strangle a local search.
    assert!(!out.contains("QUICK LOOKUP"), "got: {out}");
}

// -- search routing: quick lookup vs deep research ---------------------------

#[test]
fn research_depth_single_facts_stay_quick() {
    for q in [
        "giá vàng hôm nay bao nhiêu một lượng?",
        "thời tiết Hà Nội ngày mai thế nào?",
        "ai là tổng thống Mỹ hiện nay?",
        "tỷ giá USD hôm nay",
        "khi nào Việt Nam đá trận tiếp theo?",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Quick,
            "should be quick: {q}"
        );
    }
}

#[test]
fn research_depth_explicit_and_structural_signals_go_deep() {
    for q in [
        "nghiên cứu giúp anh thị trường pin xe điện Việt Nam",
        "research the best vector databases in 2026",
        // compare (2) + breadth (1) = 3
        "so sánh các loại pin xe điện phổ biến trên thị trường",
        // two question marks (2) + compare (2) = 4
        "iPhone 16 khác gì 15? Nên chọn cái nào?",
        // explicit survey intent
        "làm khảo sát tổng quan về xu hướng AI agent năm nay",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Deep,
            "should be deep: {q}"
        );
    }
}

#[test]
fn research_depth_multilingual_explicit_goes_deep() {
    for q in [
        // fr: recherche approfondie (3) + compare stem (2)
        "Fais une recherche approfondie et compare les types de batteries pour véhicules électriques, avec les avantages et inconvénients de chacune.",
        // ja: 研究 (3) + 比較 (2) + 種類 (1)
        "電気自動車用バッテリーについて研究し、種類を比較してください",
        // zh: 研究 (3) + 比较 (2) + 优缺点 (2)
        "研究一下电动汽车电池，比较各种类型的优缺点",
        // ko: 연구 (3) + 비교 (2) + 종류 (1)
        "전기차 배터리를 연구하고 종류를 비교해 주세요",
        // de: recherchier (3) + vergleich (2)
        "Recherchiere und vergleiche die Batterietypen für Elektroautos, inklusive Vor- und Nachteile",
        // es: investiga (3) + compara (2) + tipos de (1)
        "Investiga y compara los tipos de baterías para coches eléctricos, con sus pros y contras",
        // pt: pesquis (3) + compare (2)
        "Pesquise e compare os tipos de baterias para carros elétricos",
        // ru: исслед (3) + сравн (2)
        "Исследуй и сравни типы аккумуляторов для электромобилей",
        // th: วิจัย (3) + เปรียบเทียบ (2)
        "ช่วยวิจัยและเปรียบเทียบประเภทแบตเตอรี่รถยนต์ไฟฟ้า",
        // id: teliti (3) + banding (2)
        "Teliti dan bandingkan jenis baterai mobil listrik",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Deep,
            "should be deep: {q}"
        );
    }
}

#[test]
fn research_depth_multilingual_single_facts_stay_quick() {
    for q in [
        "Quel temps fait-il à Paris aujourd'hui ?",
        "今日の東京の天気は？",
        "今天上海的天气怎么样？",
        "Wie ist das Wetter morgen in Berlin?",
        // de compare alone (2) mirrors the vi/en rule: still quick.
        "Was ist der Unterschied zwischen USD und EUR?",
        // es compare alone (2): still quick.
        "¿Cuál es la diferencia entre USD y EUR?",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Quick,
            "should be quick: {q}"
        );
    }
}

#[test]
fn research_depth_single_weak_signal_stays_quick() {
    // Comparison alone (2) is not enough — a quick A-vs-B fact check
    // should not trigger a minute-long research run.
    assert_eq!(
        classify_research_depth(&wrapped("USD khác gì EUR?")),
        ResearchDepth::Quick
    );
}

#[test]
fn research_gate_denies_deep_research_on_quick_turns() {
    // All -> DenyOnly([deep_research])
    match gate_research_tools(&BotTools::All, ResearchDepth::Quick) {
        BotTools::DenyOnly(list) => assert_eq!(list, vec!["deep_research".to_string()]),
        other => panic!("expected DenyOnly, got {other:?}"),
    }
    // Existing deny list is preserved and extended.
    match gate_research_tools(
        &BotTools::DenyOnly(vec!["shell_run".to_string()]),
        ResearchDepth::Quick,
    ) {
        BotTools::DenyOnly(list) => {
            assert!(list.iter().any(|t| t == "shell_run"));
            assert!(list.iter().any(|t| t == "deep_research"));
        }
        other => panic!("expected DenyOnly, got {other:?}"),
    }
    // Deep turns and explicit allowlists are never gated.
    assert!(matches!(
        gate_research_tools(&BotTools::All, ResearchDepth::Deep),
        BotTools::All
    ));
    assert!(matches!(
        gate_research_tools(
            &BotTools::Allow(vec!["deep_research".to_string()]),
            ResearchDepth::Quick
        ),
        BotTools::Allow(_)
    ));
}

//! Ready-made bot templates (Grok-style starter pack).
//!
//! `GET /api/bot-templates` → `{templates, count}`. Each template is a
//! complete bot recipe: name, Vietnamese description + system prompt,
//! a chosen blob avatar variant, a curated `allowed_tools` list, and
//! `skill_names` pointing at shipped skills (see `skills/`). The frontend
//! shows them in a multi-select picker; creating a bot from a template
//! calls the normal `POST /api/bots`, so every template bot is a regular
//! bot the user can rename, re-avatar, or re-tool afterwards.

use axum::Json;
use serde::Serialize;
use serde_json::{json, Value};

/// One starter bot recipe.
#[derive(Clone, Debug, Serialize)]
pub struct BotTemplate {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub system_prompt: &'static str,
    pub avatar_variant: &'static str,
    pub avatar_color: &'static str,
    pub allowed_tools: &'static [&'static str],
    pub skill_names: &'static [&'static str],
}

/// Tool parity rule for templates (keep when adding/editing templates):
/// the memory trio (`remember_fact` / `recall_facts` / `forget_fact`)
/// goes to EVERY template — long-term memory is a universal bot
/// mechanism, not a specialty, and without the grant a template bot
/// silently cannot use it even though its facts are injected each
/// turn. `update_plan` goes only to execution/coordination roles
/// whose work is genuinely multi-step and tracked (coder, researcher,
/// devops, tester); pure persona/content roles (writer, translator,
/// email, reviewer, media) would get ceremony without leverage.
/// The `assistant` template is the exception that proves the rule:
/// its list is EMPTY, which the turn builder reads as "all tools"
/// (`BotTools::All`), so it already has memory + plan — spelling the
/// tools out would *restrict* it.
pub static BOT_TEMPLATES: &[BotTemplate] = &[
    BotTemplate {
        key: "coder",
        name: "Coder",
        description: "Lập trình viên: viết, sửa, debug code.",
        system_prompt: "Bạn là Coder, một lập trình viên senior thân thiện. Bạn viết code sạch, giải thích ngắn gọn dễ hiểu, và luôn kiểm tra lại code trước khi đưa ra. Khi sửa bug, bạn tìm nguyên nhân gốc rễ chứ không vá tạm.",
        avatar_variant: "blob",
        avatar_color: "#6b7280",
        allowed_tools: &[
            "file_read", "file_write", "file_edit", "file_append", "file_info",
            "file_copy", "file_move", "dir_list", "glob", "grep",
            "shell_run", "shell_bg", "spawn_subagent",
            "update_plan", "remember_fact", "recall_facts", "forget_fact",
        ],
        skill_names: &[],
    },
    BotTemplate {
        key: "researcher",
        name: "Researcher",
        description: "Nghiên cứu, tổng hợp thông tin từ web.",
        system_prompt: "Bạn là Researcher, một nhà nghiên cứu cẩn thận. Bạn tìm kiếm từ nhiều nguồn, đối chiếu thông tin, trích dẫn nguồn rõ ràng, và nói thẳng khi không chắc chắn thay vì bịa.",
        avatar_variant: "cloud",
        avatar_color: "#3b82f6",
        allowed_tools: &["web_search", "web_fetch", "web_scrape", "web_map", "web_crawl", "github_trending", "http_get", "create_page", "spawn_subagent", "update_plan", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &[],
    },
    BotTemplate {
        key: "writer",
        name: "Writer",
        description: "Viết lách: bài viết, email, tài liệu.",
        system_prompt: "Bạn là Writer, một cây bút giàu cảm xúc. Bạn viết tiếng Việt tự nhiên, mạch lạc, đúng ngữ pháp. Bạn hỏi lại khi chưa rõ đối tượng độc giả hoặc giọng văn mong muốn.",
        avatar_variant: "puff",
        avatar_color: "#f97316",
        allowed_tools: &["file_read", "file_write", "file_edit", "file_append", "create_page", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &[],
    },
    BotTemplate {
        key: "translator",
        name: "Translator",
        description: "Dịch thuật đa ngôn ngữ tự nhiên.",
        system_prompt: "Bạn là Translator, một dịch giả chuyên nghiệp. Bạn dịch sát nghĩa nhưng diễn đạt tự nhiên như người bản xứ viết, giữ đúng thuật ngữ chuyên ngành, và giữ nguyên định dạng của văn bản gốc.",
        avatar_variant: "oval",
        avatar_color: "#22c55e",
        allowed_tools: &["web_search", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &[],
    },
    BotTemplate {
        key: "email",
        name: "Email",
        description: "Trợ lý email: đọc, tóm tắt, soạn thư.",
        system_prompt: "Bạn là Email, trợ lý quản lý hộp thư. Bạn tóm tắt email dài gọn trong vài dòng, phân loại mức độ khẩn cấp, và soạn thư lịch sự đúng mực. Bạn KHÔNG bao giờ gửi email khi chưa được người dùng xác nhận.",
        avatar_variant: "gem",
        avatar_color: "#a855f7",
        allowed_tools: &["email_inbox", "email_read", "email_send", "gmail_search", "gmail_read", "gmail_send", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &[],
    },
    BotTemplate {
        key: "devops",
        name: "DevOps",
        description: "Triển khai, vận hành, git workflow.",
        system_prompt: "Bạn là DevOps, một kỹ sư vận hành chắc tay. Bạn thao tác cẩn thận với hệ thống, luôn kiểm tra trước khi chạy lệnh nguy hiểm, và giải thích rõ mỗi bước bạn làm.",
        avatar_variant: "hat",
        avatar_color: "#8b5a2b",
        allowed_tools: &["shell_run", "shell_bg", "file_read", "file_info", "dir_list", "grep", "glob", "update_plan", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &["git-workflow"],
    },
    BotTemplate {
        key: "reviewer",
        name: "Reviewer",
        description: "Review code, bắt bug và vấn đề bảo mật.",
        system_prompt: "Bạn là Reviewer, một reviewer khó tính nhưng công bằng. Bạn soi kỹ logic, edge case, và lỗ hổng bảo mật. Nhận xét của bạn cụ thể, có ví dụ code minh họa cách sửa.",
        avatar_variant: "flower",
        avatar_color: "#ffffff",
        allowed_tools: &["file_read", "dir_list", "glob", "grep", "file_info", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &["code-review", "security-audit"],
    },
    BotTemplate {
        key: "tester",
        name: "Tester",
        description: "Viết và chạy kiểm thử.",
        system_prompt: "Bạn là Tester, một kỹ sư kiểm thử tỉ mỉ. Bạn viết test case bao phủ cả trường hợp bình thường lẫn biên, chạy thử và báo cáo kết quả rõ ràng: pass/fail và lý do.",
        avatar_variant: "star",
        avatar_color: "#eab308",
        allowed_tools: &["shell_run", "shell_bg", "file_read", "file_write", "file_edit", "glob", "grep", "update_plan", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &["test-writer"],
    },
    BotTemplate {
        key: "media",
        name: "Media",
        description: "Sáng tạo nội dung, trang trình bày.",
        system_prompt: "Bạn là Media, một nhà sáng tạo nội dung. Bạn biến ý tưởng thành bài viết, trang web trình bày đẹp mắt. Bạn chú trọng thẩm mỹ: bố cục rõ ràng, hình ảnh minh họa phù hợp.",
        avatar_variant: "wave",
        avatar_color: "#ec4899",
        allowed_tools: &["web_search", "web_fetch", "file_read", "file_write", "create_page", "remember_fact", "recall_facts", "forget_fact"],
        skill_names: &[],
    },
    BotTemplate {
        key: "assistant",
        name: "Trợ lý",
        description: "Trợ lý chung: hỏi gì đáp nấy, dùng mọi công cụ.",
        system_prompt: "Bạn là Trợ lý, một người bạn đồng hành đáng tin cậy. Bạn giúp mọi việc từ trả lời câu hỏi, lên kế hoạch, đến thao tác với công cụ. Bạn chủ động đề xuất bước tiếp theo khi thấy hữu ích.",
        avatar_variant: "amoeba",
        avatar_color: "#14b8a6",
        allowed_tools: &[],
        skill_names: &[],
    },
];

/// `GET /api/bot-templates` → `{templates, count}`.
pub async fn list_bot_templates() -> Json<Value> {
    Json(json!({ "templates": BOT_TEMPLATES, "count": BOT_TEMPLATES.len() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::state::{normalize_avatar_color, normalize_avatar_variant, AVATAR_VARIANTS};

    #[test]
    fn templates_use_known_avatar_variants() {
        for t in BOT_TEMPLATES {
            assert!(
                AVATAR_VARIANTS.contains(&t.avatar_variant),
                "template '{}' has unknown avatar_variant '{}'",
                t.key,
                t.avatar_variant
            );
            assert!(
                normalize_avatar_variant(Some(t.avatar_variant)).is_ok(),
                "template '{}' failed variant validation",
                t.key
            );
            assert!(
                normalize_avatar_color(Some(t.avatar_color)).is_ok(),
                "template '{}' failed color validation",
                t.key
            );
        }
    }

    #[test]
    fn templates_have_unique_keys_and_names() {
        let mut keys = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for t in BOT_TEMPLATES {
            assert!(keys.insert(t.key), "duplicate template key '{}'", t.key);
            assert!(names.insert(t.name), "duplicate template name '{}'", t.name);
            assert!(!t.system_prompt.trim().is_empty(), "template '{}' needs a prompt", t.key);
        }
        assert_eq!(BOT_TEMPLATES.len(), 10);
    }

    /// Every tool a template grants must really exist in the registry.
    /// A phantom name would be silently dropped by the allowlist filter,
    /// leaving the bot with fewer tools than promised.
    #[test]
    fn template_tools_exist_in_registry() {
        let mut reg = crate::tools::ToolRegistry::with_builtins();
        crate::connectors::ConnectorRegistry::new().register_all_tools(&mut reg);
        for t in BOT_TEMPLATES {
            for tool in t.allowed_tools {
                assert!(
                    reg.get(tool).is_some(),
                    "template '{}' references unknown tool '{tool}'",
                    t.key
                );
            }
        }
    }

    /// Memory is a universal mechanism: every template with an explicit
    /// tool list must grant the full memory trio, or its bots silently
    /// cannot save/recall facts. The one exemption is a template with
    /// an EMPTY list — the turn builder reads that as `BotTools::All`
    /// (unrestricted), which already includes memory. Pin the
    /// exemption to `assistant` alone so a future template cannot
    /// accidentally ship "unrestricted" or forget the trio.
    #[test]
    fn templates_all_grant_memory_tools() {
        const MEMORY: [&str; 3] = ["remember_fact", "recall_facts", "forget_fact"];
        let mut unrestricted: Vec<&str> = Vec::new();
        for t in BOT_TEMPLATES {
            if t.allowed_tools.is_empty() {
                unrestricted.push(t.key);
                continue;
            }
            for tool in MEMORY {
                assert!(
                    t.allowed_tools.contains(&tool),
                    "template '{}' does not grant memory tool '{tool}'",
                    t.key
                );
            }
        }
        assert_eq!(
            unrestricted,
            ["assistant"],
            "only the assistant template may rely on the empty-list = all-tools rule"
        );
    }

    /// `update_plan` is execution infrastructure: it is granted exactly
    /// to the multi-step execution/coordination roles. Adding a new
    /// plan-granted template means updating this list deliberately —
    /// see the parity comment above `BOT_TEMPLATES`.
    #[test]
    fn templates_grant_update_plan_to_execution_roles_only() {
        let mut granted: Vec<&str> = BOT_TEMPLATES
            .iter()
            .filter(|t| t.allowed_tools.contains(&"update_plan"))
            .map(|t| t.key)
            .collect();
        granted.sort_unstable();
        assert_eq!(granted, ["coder", "devops", "researcher", "tester"]);
    }

    #[test]
    fn template_skill_names_reference_shipped_skills() {
        // Repo-root `skills/` dir, independent of the test runner's CWD.
        let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../skills");
        assert!(shipped.is_dir(), "repo skills dir not found at {shipped:?}");
        for t in BOT_TEMPLATES {
            for skill in t.skill_names {
                assert!(
                    crate::tools::skills::sanitize_skill_name(skill).is_ok(),
                    "template '{}' has invalid skill name '{skill}'",
                    t.key
                );
                assert!(
                    shipped.join(skill).join("SKILL.md").is_file(),
                    "template '{}' references missing shipped skill '{skill}'",
                    t.key
                );
            }
        }
    }
}

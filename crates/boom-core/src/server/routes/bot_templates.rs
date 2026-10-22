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

use super::bot_template_store::UserBotTemplate;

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
    pub author: &'static str,
    pub category: &'static str,
    pub featured: bool,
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
        author: "Boom Team",
        category: "Engineering",
        featured: true,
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
        author: "Boom Team",
        category: "Research",
        featured: true,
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
        author: "Boom Team",
        category: "Writing",
        featured: false,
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
        author: "Boom Team",
        category: "Writing",
        featured: false,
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
        author: "Boom Team",
        category: "Communication",
        featured: true,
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
        author: "Boom Team",
        category: "Operations",
        featured: false,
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
        author: "Boom Team",
        category: "Engineering",
        featured: false,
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
        author: "Boom Team",
        category: "Engineering",
        featured: false,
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
        author: "Boom Team",
        category: "Media",
        featured: false,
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
        author: "Boom Team",
        category: "Personal",
        featured: true,
    },
];

/// Unified marketplace view of a builtin template.
pub fn builtin_view(t: &BotTemplate, install_count: u64) -> Value {
    json!({
        "key": t.key,
        "name": t.name,
        "description": t.description,
        "system_prompt": t.system_prompt,
        "instructions": t.system_prompt,
        "avatar_variant": t.avatar_variant,
        "avatar_color": t.avatar_color,
        "allowed_tools": t.allowed_tools,
        "skill_names": t.skill_names,
        "author": t.author,
        "category": t.category,
        "featured": t.featured,
        "install_count": install_count,
        "source": "builtin",
    })
}

/// Unified marketplace view of a user-published template.
pub fn user_view(t: &UserBotTemplate, install_count: u64) -> Value {
    json!({
        "key": t.key,
        "name": t.name,
        "description": t.description,
        "system_prompt": t.instructions,
        "instructions": t.instructions,
        "avatar_variant": t.avatar_variant,
        "avatar_color": t.avatar_color,
        "allowed_tools": t.allowed_tools,
        "skill_names": t.skill_names,
        "author": t.author,
        "category": t.category,
        "featured": false,
        "install_count": install_count,
        "source": "user",
    })
}

/// Merge builtins (in static order) with user templates (in stored
/// order) into unified views, applying per-key install counts.
pub fn merged_template_views(
    users: Vec<UserBotTemplate>,
    counts: &std::collections::HashMap<String, u64>,
) -> Vec<Value> {
    let mut views: Vec<Value> = Vec::with_capacity(BOT_TEMPLATES.len() + users.len());
    for t in BOT_TEMPLATES {
        views.push(builtin_view(t, counts.get(t.key).copied().unwrap_or(0)));
    }
    for t in &users {
        views.push(user_view(
            t,
            counts.get(t.key.as_str()).copied().unwrap_or(0),
        ));
    }
    views
}

/// `GET /api/bot-templates` → `{templates, count}`.
pub async fn list_bot_templates() -> Json<Value> {
    let index = super::bot_template_store::load_index();
    let templates = merged_template_views(index.templates, &index.install_counts);
    let count = templates.len();
    Json(json!({ "templates": templates, "count": count }))
}

// ---------------------------------------------------------------------------
// User-published templates: publish (secret-stripped snapshot) + use
// (independent copy + install count).
//
// Publish snapshots ONLY whitelisted Bot fields — it never reads bot
// memory facts ($BOOM_HOME/bot_memory.json), chat history, or any
// channel/connector token files. Secret-bearing fields are stripped
// by construction: they are simply never copied into UserBotTemplate.
// ---------------------------------------------------------------------------

use axum::extract::{Path, State};
use axum::http::StatusCode;

use super::bot_template_store::UserBotTemplate;
use crate::server::state::{AppState, Bot, NewBot};
use crate::server::{ApiError, JsonBody, StorageError};

fn slugify_template_name(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true; // suppress a leading '-'
    for ch in name.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                slug.push(lc);
            }
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "template".to_string()
    } else {
        slug
    }
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn opt_trimmed(
    body: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, ApiError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim().to_string();
            if t.is_empty() {
                Ok(None)
            } else {
                Ok(Some(t))
            }
        }
        Some(_) => Err(ApiError::bad_request(format!("{key} must be a string"))),
    }
}

/// Pure snapshot of a bot into a user template. Whitelist ONLY:
/// `name` (passed in, already resolved), `description` (= bot.description),
/// `instructions` (= bot.system_prompt), `avatar_variant`,
/// `avatar_color`, `allowed_tools`, `skill_names`, plus the
/// caller-supplied `author` / `category` / `key` / `created_at`.
/// Stripped by construction (never copied): `channel_bindings`,
/// `provider_id`, `model`, `denied_tools`, `avatar_emoji` — and this
/// function never reads memory facts, chat history or token files.
pub fn snapshot_template(
    bot: &Bot,
    name: String,
    category: String,
    author: String,
    key: String,
    created_at: String,
) -> UserBotTemplate {
    UserBotTemplate {
        key,
        name,
        description: bot.description.clone(),
        instructions: bot.system_prompt.clone(),
        avatar_variant: bot
            .avatar_variant
            .clone()
            .unwrap_or_else(|| "blob".to_string()),
        avatar_color: bot
            .avatar_color
            .clone()
            .unwrap_or_else(|| "#6b7280".to_string()),
        allowed_tools: bot.allowed_tools.clone(),
        skill_names: bot.skill_names.clone(),
        author,
        category,
        created_at,
    }
}

/// JSON view of a user template (same shape as builtin template views,
/// plus `instructions` mirroring `system_prompt`, `source: "user"`
/// and the live `install_count`).
pub fn user_template_view(template: &UserBotTemplate, install_count: u64) -> Value {
    json!({
        "key": template.key,
        "name": template.name,
        "description": template.description,
        "system_prompt": template.instructions,
        "instructions": template.instructions,
        "avatar_variant": template.avatar_variant,
        "avatar_color": template.avatar_color,
        "allowed_tools": template.allowed_tools,
        "skill_names": template.skill_names,
        "author": template.author,
        "category": template.category,
        "featured": false,
        "install_count": install_count,
        "source": "user",
    })
}

/// A resolved template recipe, unified over builtin and user templates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateRecipe {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub avatar_variant: String,
    pub avatar_color: String,
    pub allowed_tools: Vec<String>,
    pub skill_names: Vec<String>,
}

/// Resolve a template key to its recipe: builtin `BOT_TEMPLATES`
/// first, then user-published templates; `None` when unknown.
pub fn resolve_recipe(key: &str) -> Option<TemplateRecipe> {
    if let Some(t) = BOT_TEMPLATES.iter().find(|t| t.key == key) {
        return Some(TemplateRecipe {
            name: t.name.to_string(),
            description: t.description.to_string(),
            system_prompt: t.system_prompt.to_string(),
            avatar_variant: t.avatar_variant.to_string(),
            avatar_color: t.avatar_color.to_string(),
            allowed_tools: t.allowed_tools.iter().map(|s| s.to_string()).collect(),
            skill_names: t.skill_names.iter().map(|s| s.to_string()).collect(),
        });
    }
    let t = super::bot_template_store::find_user_template(key)?;
    Some(TemplateRecipe {
        name: t.name,
        description: t.description,
        system_prompt: t.instructions,
        avatar_variant: t.avatar_variant,
        avatar_color: t.avatar_color,
        allowed_tools: t.allowed_tools,
        skill_names: t.skill_names,
    })
}

fn template_storage_error(e: StorageError) -> ApiError {
    match e {
        StorageError::NotFound(msg) => ApiError::not_found(msg),
        StorageError::Invalid(msg) => ApiError::bad_request(msg),
        StorageError::Internal(_) => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to create bot",
        ),
    }
}

/// `POST /api/bot-templates/publish` — snapshot a bot into a template.
/// Body: `{bot_id: string (required), name?, category?, author?}`.
/// Responds 201 `{ok: true, template: <view>}`.
pub async fn publish_bot_template(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let bot_id = match body.get("bot_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("bot_id is required")),
    };
    let bot = state
        .storage
        .get_bot(&bot_id)
        .ok_or_else(|| ApiError::not_found(format!("bot not found: '{bot_id}'")))?;
    let name = match opt_trimmed(&body, "name")? {
        Some(n) => n,
        None => bot.name.trim().to_string(),
    };
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    let category = opt_trimmed(&body, "category")?.unwrap_or_else(|| "Personal".to_string());
    let author = opt_trimmed(&body, "author")?.unwrap_or_else(|| "You".to_string());
    let millis = now_millis();
    let key = format!("user-{}-{}", slugify_template_name(&name), millis);
    let created_at = millis.to_string();
    let template = snapshot_template(&bot, name, category, author, key, created_at);
    super::bot_template_store::add_user_template(template.clone()).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to publish template: {e}"),
        )
    })?;
    let view = user_template_view(&template, 0);
    Ok((StatusCode::CREATED, Json(json!({ "ok": true, "template": view }))))
}

/// `POST /api/bot-templates/{key}/use` — create an independent bot
/// copy from a builtin or user template and bump its install count.
/// Responds 201 `{ok: true, bot, template_key, install_count}`.
pub async fn use_bot_template(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let recipe = resolve_recipe(&key)
        .ok_or_else(|| ApiError::not_found(format!("template not found: '{key}'")))?;
    let bot = state
        .storage
        .create_bot(NewBot {
            name: recipe.name,
            description: recipe.description,
            system_prompt: recipe.system_prompt,
            avatar_emoji: "🤖".to_string(),
            avatar_variant: Some(recipe.avatar_variant),
            avatar_color: Some(recipe.avatar_color),
            allowed_tools: Some(recipe.allowed_tools),
            denied_tools: Some(vec![]),
            channel_bindings: Some(vec![]),
            skill_names: recipe.skill_names,
            provider_id: None,
            model: None,
        })
        .map_err(template_storage_error)?;
    let install_count = super::bot_template_store::bump_install(&key);
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "bot": bot,
            "template_key": key,
            "install_count": install_count,
        })),
    ))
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

    #[test]
    fn merged_views_include_user_templates_and_counts() {
        let user = UserBotTemplate {
            key: "my-custom".to_string(),
            name: "My Custom".to_string(),
            description: "A user template".to_string(),
            instructions: "Custom instructions.".to_string(),
            avatar_variant: "blob".to_string(),
            avatar_color: "#6b7280".to_string(),
            allowed_tools: vec!["file_read".to_string()],
            skill_names: vec![],
            author: "Son".to_string(),
            category: "Personal".to_string(),
            created_at: "2026-10-23T00:00:00Z".to_string(),
        };
        let mut counts = std::collections::HashMap::new();
        counts.insert("coder".to_string(), 42u64);
        counts.insert("my-custom".to_string(), 5u64);

        let views = merged_template_views(vec![user], &counts);
        assert_eq!(views.len(), 11, "10 builtins + 1 user template");

        // Builtins keep static order.
        for (i, t) in BOT_TEMPLATES.iter().enumerate() {
            assert_eq!(views[i]["key"], t.key, "builtin order changed at {i}");
            assert_eq!(views[i]["source"], "builtin");
        }
        // A builtin's install_count comes from the map.
        assert_eq!(views[0]["key"], "coder");
        assert_eq!(views[0]["install_count"], 42);
        // Builtins without a count default to 0.
        assert_eq!(views[1]["install_count"], 0);

        // The user entry is last, marked as user source, with its count.
        let last = &views[10];
        assert_eq!(last["key"], "my-custom");
        assert_eq!(last["source"], "user");
        assert_eq!(last["install_count"], 5);
        assert_eq!(last["featured"], false);
        assert_eq!(last["system_prompt"], "Custom instructions.");
        assert_eq!(last["instructions"], "Custom instructions.");
    }
}

#[cfg(test)]
mod publish_use_tests {
    use super::*;
    use std::sync::Arc;

    /// RAII guard: point `$BOOM_HOME` at a fresh temp dir (restored
    /// on drop), serialized through the process-global env lock —
    /// same pattern as the bots.rs route tests. This makes the
    /// file-backed template store + memory store safe to exercise
    /// at handler level without ever touching the real dev home.
    struct TempHome {
        _guard: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        prev: Option<String>,
    }

    impl TempHome {
        async fn set() -> Self {
            let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let prev = std::env::var("BOOM_HOME").ok();
            std::env::set_var("BOOM_HOME", dir.path());
            Self {
                _guard: guard,
                _dir: dir,
                prev,
            }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("BOOM_HOME", v),
                None => std::env::remove_var("BOOM_HOME"),
            }
        }
    }

    fn test_state() -> AppState {
        AppState {
            harness: Arc::new(crate::server::defaults::NoHarness),
            tools: Arc::new(crate::server::defaults::EmptyToolRegistry),
            providers: Arc::new(crate::server::defaults::StaticProviderRegistry::default()),
            storage: Arc::new(crate::server::defaults::MemoryStorage::new()),
            updater: Arc::new(crate::server::defaults::GithubUpdater::new("test")),
            zalo: Arc::new(crate::server::defaults::NoZalo),
            channels: Arc::new(crate::server::channels::FileChannelRegistry::new()),
            version: "test".to_string(),
            start: std::time::Instant::now(),
            skills_dir: None,
            log: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
            turn: Arc::new(crate::server::state::TurnLocks::new()),
            daemon_wired: false,
            api_port: 18081,
            instance_id: "test-instance".to_string(),
            mcp: crate::tools::mcp::McpManager::new(),
        }
    }

    fn body_map(pairs: &[(&str, Value)]) -> JsonBody {
        let mut map = serde_json::Map::new();
        for (k, v) in pairs {
            map.insert((*k).to_string(), v.clone());
        }
        JsonBody(map)
    }

    fn secret_bot(state: &AppState) -> Bot {
        state
            .storage
            .create_bot(NewBot {
                name: "SecretBot".to_string(),
                description: "A helpful bot".to_string(),
                system_prompt: "You are SecretBot. Do helpful things.".to_string(),
                avatar_emoji: "🔐".to_string(),
                avatar_variant: Some("star".to_string()),
                avatar_color: Some("#123456".to_string()),
                allowed_tools: Some(vec!["web_search".to_string()]),
                denied_tools: Some(vec!["shell_run".to_string()]),
                channel_bindings: Some(vec!["chan-secret-binding-123".to_string()]),
                skill_names: vec!["git-workflow".to_string()],
                provider_id: Some("provider-secret-xyz".to_string()),
                model: Some("model-secret".to_string()),
            })
            .unwrap()
    }

    const FORBIDDEN_KEYS: [&str; 8] = [
        "channel_bindings",
        "provider_id",
        "model",
        "denied_tools",
        "avatar_emoji",
        "memory",
        "facts",
        "chat_history",
    ];

    fn assert_no_forbidden_keys(value: &Value) {
        let obj = value.as_object().expect("expected a JSON object");
        for key in FORBIDDEN_KEYS {
            assert!(!obj.contains_key(key), "forbidden key '{key}' present in {value}");
        }
    }

    // (a) SECRET-STRIPPING — handler + pure snapshot level.
    // A memory fact planted for the bot must never leak into the
    // published template, and neither must bindings/provider/model.
    #[tokio::test]
    async fn publish_strips_secrets_memory_and_bindings() {
        let _home = TempHome::set().await;
        let state = test_state();
        let bot = secret_bot(&state);
        // Plant a memory fact containing a unique secret, via the
        // same on-disk memory store the bots.rs memory endpoints
        // read (facts_for -> $BOOM_HOME/bot_memory.json).
        let memory_path = crate::server::state::boom_home_dir().join("bot_memory.json");
        crate::tools::memory::add_fact_at(&memory_path, &bot.id, "PLANTED-SECRET-7f3a")
            .unwrap();
        let facts = crate::tools::memory::facts_for(&bot.id);
        assert!(
            facts.iter().any(|f| f.text.contains("PLANTED-SECRET-7f3a")),
            "planted fact must be readable via facts_for, got {facts:?}"
        );

        // Pure snapshot level.
        let template = snapshot_template(
            &bot,
            bot.name.clone(),
            "Personal".to_string(),
            "You".to_string(),
            "user-test-123".to_string(),
            "123456".to_string(),
        );
        assert_eq!(template.instructions, bot.system_prompt);
        assert_eq!(template.description, "A helpful bot");
        assert_eq!(template.avatar_variant, "star");
        assert_eq!(template.avatar_color, "#123456");
        assert_eq!(template.allowed_tools, vec!["web_search".to_string()]);
        assert_eq!(template.skill_names, vec!["git-workflow".to_string()]);
        let template_json = serde_json::to_value(&template).unwrap();
        assert_no_forbidden_keys(&template_json);
        let template_str = serde_json::to_string(&template).unwrap();
        let view = user_template_view(&template, 0);
        assert_no_forbidden_keys(&view);
        let view_str = serde_json::to_string(&view).unwrap();
        for blob in [&template_str, &view_str] {
            assert!(!blob.contains("PLANTED-SECRET-7f3a"), "secret leaked: {blob}");
            assert!(!blob.contains("chan-secret-binding-123"), "binding leaked: {blob}");
            assert!(!blob.contains("provider-secret-xyz"), "provider leaked: {blob}");
            assert!(!blob.contains("model-secret"), "model leaked: {blob}");
            assert!(blob.contains("You are SecretBot"), "instructions missing: {blob}");
        }
        assert_eq!(view["system_prompt"], json!("You are SecretBot. Do helpful things."));
        assert_eq!(view["instructions"], view["system_prompt"]);
        assert_eq!(view["source"], json!("user"));
        assert_eq!(view["featured"], json!(false));
        assert_eq!(view["install_count"], json!(0));

        // Handler level: the persisted + returned template is clean too.
        let (status, Json(body)) = publish_bot_template(
            State(state.clone()),
            body_map(&[("bot_id", json!(bot.id))]),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["ok"], json!(true));
        let published = &body["template"];
        assert_no_forbidden_keys(published);
        let published_str = serde_json::to_string(published).unwrap();
        assert!(!published_str.contains("PLANTED-SECRET-7f3a"));
        assert!(!published_str.contains("chan-secret-binding-123"));
        assert_eq!(published["name"], json!("SecretBot"));
        assert_eq!(published["category"], json!("Personal"));
        assert_eq!(published["author"], json!("You"));
        let key = published["key"].as_str().unwrap().to_string();
        assert!(key.starts_with("user-secretbot-"), "key: {key}");
        // Persisted in the store, still clean, resolvable as a recipe.
        let stored = super::super::bot_template_store::find_user_template(&key)
            .expect("published template must be stored");
        assert_eq!(stored.instructions, bot.system_prompt);
        assert!(resolve_recipe(&key).is_some());
    }

    #[tokio::test]
    async fn publish_applies_name_category_author_overrides() {
        let _home = TempHome::set().await;
        let state = test_state();
        let bot = secret_bot(&state);
        let (status, Json(body)) = publish_bot_template(
            State(state.clone()),
            body_map(&[
                ("bot_id", json!(bot.id)),
                ("name", json!("  My Cool Bot!  ")),
                ("category", json!(" Work ")),
                ("author", json!(" Son ")),
            ]),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        let t = &body["template"];
        assert_eq!(t["name"], json!("My Cool Bot!"));
        assert_eq!(t["category"], json!("Work"));
        assert_eq!(t["author"], json!("Son"));
        let key = t["key"].as_str().unwrap();
        assert!(key.starts_with("user-my-cool-bot-"), "key: {key}");
    }

    // (b)+(d) Use creates an independent copy; install count 0->1->2
    // via the use handler itself (store writes land in the temp home).
    #[tokio::test]
    async fn use_builtin_creates_independent_copy_and_bumps_count() {
        let _home = TempHome::set().await;
        let state = test_state();
        assert_eq!(super::super::bot_template_store::install_count("coder"), 0);

        let (status, Json(body1)) =
            use_bot_template(State(state.clone()), Path("coder".to_string()))
                .await
                .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body1["template_key"], json!("coder"));
        assert_eq!(body1["install_count"], json!(1));
        let bot1 = &body1["bot"];
        let id1 = bot1["id"].as_str().unwrap().to_string();
        assert!(!id1.is_empty());
        assert_eq!(bot1["name"], json!("Coder"));
        assert_eq!(bot1["channel_bindings"], json!([]));
        assert_eq!(bot1["provider_id"], Value::Null);
        assert_eq!(bot1["model"], Value::Null);
        // The stored copy is independent and equally clean.
        let stored1 = state.storage.get_bot(&id1).expect("copy must be stored");
        assert!(stored1.channel_bindings.is_empty());
        assert!(stored1.provider_id.is_none());
        assert!(stored1.model.is_none());
        assert_eq!(stored1.system_prompt, BOT_TEMPLATES[0].system_prompt);

        let (_s2, Json(body2)) =
            use_bot_template(State(state.clone()), Path("coder".to_string()))
                .await
                .unwrap();
        assert_eq!(body2["install_count"], json!(2));
        let id2 = body2["bot"]["id"].as_str().unwrap().to_string();
        assert_ne!(id1, id2, "each use must create a NEW bot");
        assert_eq!(super::super::bot_template_store::install_count("coder"), 2);
    }

    #[tokio::test]
    async fn use_user_template_creates_copy() {
        let _home = TempHome::set().await;
        let state = test_state();
        super::super::bot_template_store::add_user_template(UserBotTemplate {
            key: "user-custom-999".to_string(),
            name: "Custom".to_string(),
            description: "Custom desc".to_string(),
            instructions: "You are Custom.".to_string(),
            avatar_variant: "gem".to_string(),
            avatar_color: "#a855f7".to_string(),
            allowed_tools: vec!["web_search".to_string()],
            skill_names: vec![],
            author: "You".to_string(),
            category: "Personal".to_string(),
            created_at: "999".to_string(),
        })
        .unwrap();
        let recipe = resolve_recipe("user-custom-999").expect("user recipe resolves");
        assert_eq!(recipe.system_prompt, "You are Custom.");
        let (status, Json(body)) = use_bot_template(
            State(state.clone()),
            Path("user-custom-999".to_string()),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["bot"]["name"], json!("Custom"));
        assert_eq!(body["bot"]["system_prompt"], json!("You are Custom."));
        assert_eq!(body["bot"]["channel_bindings"], json!([]));
        assert_eq!(body["install_count"], json!(1));
    }

    // (c) Unknown bot / unknown template errors — handler level.
    #[tokio::test]
    async fn publish_unknown_bot_is_404_and_missing_bot_id_is_400() {
        let _home = TempHome::set().await;
        let state = test_state();
        let err = publish_bot_template(
            State(state.clone()),
            body_map(&[("bot_id", json!("no-such-bot"))]),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), StatusCode::NOT_FOUND);
        assert!(err.message().contains("bot not found"), "msg: {}", err.message());

        let err = publish_bot_template(State(state.clone()), body_map(&[]))
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn use_unknown_template_is_404() {
        let _home = TempHome::set().await;
        let state = test_state();
        assert!(resolve_recipe("does-not-exist-xyz").is_none());
        // Builtin resolution needs no store file at all.
        let recipe = resolve_recipe("researcher").expect("builtin resolves");
        assert_eq!(recipe.name, "Researcher");
        let err = use_bot_template(
            State(state.clone()),
            Path("does-not-exist-xyz".to_string()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), StatusCode::NOT_FOUND);
        assert!(err.message().contains("template not found"));
    }

    #[test]
    fn slugify_handles_edge_cases() {
        assert_eq!(slugify_template_name("My Cool Bot!"), "my-cool-bot");
        assert_eq!(slugify_template_name("  --Hello--  "), "hello");
        assert_eq!(slugify_template_name("!!!"), "template");
        assert_eq!(slugify_template_name(""), "template");
    }

    #[test]
    fn snapshot_defaults_avatar_when_unset() {
        let bot = Bot {
            id: "bot_x".to_string(),
            name: "Plain".to_string(),
            description: String::new(),
            system_prompt: "prompt".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: vec![],
            denied_tools: vec!["shell_run".to_string()],
            channel_bindings: vec!["chan-1".to_string()],
            skill_names: vec![],
            provider_id: Some("p".to_string()),
            model: Some("m".to_string()),
            created_at: "t".to_string(),
            updated_at: "t".to_string(),
            is_active: true,
        };
        let t = snapshot_template(
            &bot,
            "Plain".to_string(),
            "Personal".to_string(),
            "You".to_string(),
            "user-plain-1".to_string(),
            "1".to_string(),
        );
        assert_eq!(t.avatar_variant, "blob");
        assert_eq!(t.avatar_color, "#6b7280");
    }
}

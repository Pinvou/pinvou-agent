use std::fs;
use std::path::Path;

use agent_client_protocol::schema::v1::{
    ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, PromptCapabilities,
    ResourceLink, TextContent, TextResourceContents,
};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde::Serialize;

use super::workspace::WorkspacePromptReference;
use crate::features::files::file_ingest::{self, IngestResult};

const EMBED_FILE_MAX_TOKENS: u32 = 8_000;
const EMBED_TOTAL_MAX_TOKENS: u32 = 16_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CodexDisplayAttachment {
    pub name: String,
    pub kind: String,
    pub size: u64,
}

pub(super) struct PreparedCodexPrompt {
    pub blocks: Vec<ContentBlock>,
    pub display_attachments: Vec<CodexDisplayAttachment>,
}

pub(super) fn prepare_codex_prompt(
    message: &str,
    attachments: &[IngestResult],
    workspace_references: &[WorkspacePromptReference],
    capabilities: &PromptCapabilities,
) -> Result<PreparedCodexPrompt> {
    let mut blocks = Vec::with_capacity(attachments.len() + workspace_references.len() + 1);
    if !message.trim().is_empty() {
        blocks.push(ContentBlock::Text(TextContent::new(message)));
    }

    let mut embedded_tokens = 0_u32;
    let mut display_attachments = Vec::with_capacity(attachments.len());
    for attachment in attachments {
        let path = file_ingest::validate_path(&attachment.path)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("读取附件 {} 失败", attachment.basename))?;
        let uri = tauri::Url::from_file_path(&path)
            .map_err(|_| anyhow::anyhow!("无法构造附件文件地址: {}", path.display()))?
            .to_string();
        display_attachments.push(CodexDisplayAttachment {
            name: attachment.basename.clone(),
            kind: attachment.kind.clone(),
            size: attachment.byte_size,
        });

        if attachment.kind == "image" {
            if !capabilities.image {
                bail!(
                    "当前 Codex ACP Agent 未声明图片输入能力: {}",
                    attachment.basename
                );
            }
            let data =
                fs::read(&path).with_context(|| format!("读取图片附件失败: {}", path.display()))?;
            blocks.push(ContentBlock::Image(
                ImageContent::new(
                    base64::engine::general_purpose::STANDARD.encode(data),
                    codex_image_mime_type(&path)?,
                )
                .uri(uri),
            ));
            continue;
        }

        // Disclose degraded extraction and warnings before BOTH embedded
        // resources and ResourceLink blocks. Markdown-less (secret/binary
        // placeholders, failed conversions), oversized, and non-embedded
        // (agent lacks embedded_context) attachments must not silently lose
        // their warning just because the body cannot be embedded.
        let disclosure = embedded_disclosure_text(attachment);
        let disclosure_tokens = disclosure_token_estimate(&disclosure);
        let can_embed = capabilities.embedded_context
            && attachment.markdown.is_some()
            && attachment.token_estimate.saturating_add(disclosure_tokens) <= EMBED_FILE_MAX_TOKENS
            && embedded_tokens
                .saturating_add(attachment.token_estimate)
                .saturating_add(disclosure_tokens)
                <= EMBED_TOTAL_MAX_TOKENS;
        if can_embed {
            embedded_tokens = embedded_tokens
                .saturating_add(attachment.token_estimate)
                .saturating_add(disclosure_tokens);
            if !disclosure.is_empty() {
                blocks.push(ContentBlock::Text(TextContent::new(disclosure)));
            }
            let resource =
                TextResourceContents::new(attachment.markdown.as_deref().unwrap_or_default(), uri)
                    .mime_type(text_mime_type(&path));
            blocks.push(ContentBlock::Resource(EmbeddedResource::new(
                EmbeddedResourceResource::TextResourceContents(resource),
            )));
        } else {
            if !disclosure.is_empty() {
                blocks.push(ContentBlock::Text(TextContent::new(disclosure)));
            }
            // Disclosure text is prompt content too: charge it so a batch of
            // warned links cannot make later attachments overrun the total.
            embedded_tokens = embedded_tokens.saturating_add(disclosure_tokens);
            let size = i64::try_from(attachment.byte_size).unwrap_or(i64::MAX);
            let resource = ResourceLink::new(&attachment.basename, uri)
                .title(&attachment.basename)
                .size(size)
                .mime_type(resource_mime_type(&path, &attachment.kind));
            blocks.push(ContentBlock::ResourceLink(resource));
        }
    }

    for reference in workspace_references {
        let uri = tauri::Url::from_file_path(&reference.absolute_path)
            .map_err(|_| {
                anyhow::anyhow!(
                    "无法构造工作区文件地址: {}",
                    reference.absolute_path.display()
                )
            })?
            .to_string();
        let name = reference
            .absolute_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(&reference.relative_path);
        let size = i64::try_from(reference.size).unwrap_or(i64::MAX);
        blocks.push(ContentBlock::ResourceLink(
            ResourceLink::new(&reference.relative_path, uri)
                .title(&reference.relative_path)
                .size(size)
                .mime_type(resource_mime_type(&reference.absolute_path, "workspace")),
        ));
        display_attachments.push(CodexDisplayAttachment {
            name: name.to_string(),
            kind: "workspace".to_string(),
            size: reference.size,
        });
    }

    if blocks.is_empty() {
        bail!("消息和附件不能同时为空");
    }
    Ok(PreparedCodexPrompt {
        blocks,
        display_attachments,
    })
}

/// Rough token estimate for disclosure text (`chars / 4`). Warnings are
/// produced by ingest (archive total up to 8,192 chars) and ride in a separate
/// Text block; counting them only against the body estimate would let many
/// warned attachments blow the ACP prompt budget.
fn disclosure_token_estimate(text: &str) -> u32 {
    (text.chars().count() as u32).div_ceil(4)
}

/// Accompanying disclosure for Codex ACP embedded resources and links: emitted
/// as a separate Text block before the corresponding Resource/ResourceLink,
/// never mixed into `TextResourceContents.text`, so the body and its declared
/// MIME type (e.g. `application/json`, `text/csv`) stay unpolluted while
/// incomplete extraction and warnings are disclosed truthfully.
///
/// The degraded banner (with its "re-read the original file" sentence) is only
/// emitted when the attachment actually CARRIES content (`markdown.is_some()`):
/// for a markdown-None attachment the banner is vacuous — nothing follows it —
/// and worse, the re-read sentence actively instructs the agent to bypass a
/// content refusal (secret placeholder) through the adjacent file://
/// ResourceLink. Markdown-None attachments disclose only the ⚠️ warning line
/// plus the identity header.
fn embedded_disclosure_text(attachment: &IngestResult) -> String {
    let mut lines: Vec<String> = Vec::new();
    if attachment.extraction_incomplete && attachment.markdown.is_some() {
        lines.push(
            "**注意:以下内容不是该文件的完整内容(抽取出现问题),仅供参考;\
             完整内容请用原始文件读取工具重新读取。**"
                .to_string(),
        );
    }
    if let Some(warning) = &attachment.warning {
        lines.push(format!("⚠️ {warning}"));
    }
    if lines.is_empty() {
        return String::new();
    }
    // Keep the attachment identity in the standalone text block even if an ACP
    // adapter regroups text blocks away from embedded resource bodies.
    format!("附件 {}：\n{}", attachment.basename, lines.join("\n"))
}

/// Codex 图片附件仅接受栅格格式：svg/bmp 虽在共享 MIME 表内（工作区预览用），
/// 附件内嵌保持既有行为显式拒绝；其余表外扩展名同样拒绝。
fn codex_image_mime_type(path: &Path) -> Result<&'static str> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    crate::platform::filesystem::image_mime_type(path)
        .filter(|mime| *mime != "image/svg+xml" && *mime != "image/bmp")
        .ok_or_else(|| anyhow!("Codex 不支持该图片格式: .{extension}"))
}

fn text_mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "md" | "markdown" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        _ => "text/plain",
    }
}

fn resource_mime_type(path: &Path, kind: &str) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        _ if kind == "text" => text_mime_type(path),
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 附件夹具目录：`prepare_codex_prompt` forces attachments to live under
    /// `$HOME` via `validate_path` (validate_upload_location). The fixture must
    /// follow suit, or the guard rejects the legitimate fixture when the tests
    /// run from a checkout outside $HOME (e.g. a /tmp worktree). 建目录 +
    /// Drop 清理脚手架复用 codex_acp 的共享 `TestDir` 实现（Drop 经 newtype
    /// 转发），本地只保留附件语义的基目录与命名前缀。
    struct TestDir(crate::features::codex_acp::TestDir);

    impl TestDir {
        fn new(label: &str) -> Self {
            Self(crate::features::codex_acp::TestDir::new(
                &crate::platform::os::user_home_dir(),
                ".pinvou3-codex-attachment-test",
                label,
            ))
        }

        fn path(&self) -> &Path {
            self.0.path()
        }
    }

    fn attachment(path: &Path, kind: &str, markdown: Option<&str>, tokens: u32) -> IngestResult {
        IngestResult {
            kind: kind.to_string(),
            basename: path.file_name().unwrap().to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
            markdown: markdown.map(str::to_string),
            token_estimate: tokens,
            byte_size: fs::metadata(path).unwrap().len(),
            warning: None,
            extraction_incomplete: false,
        }
    }

    #[test]
    fn image_uses_native_acp_content_block() {
        let dir = TestDir::new("image");
        let path = dir.path().join("image.png");
        fs::write(&path, b"png").unwrap();
        let capabilities = PromptCapabilities::new().image(true);
        let prepared = prepare_codex_prompt(
            "看图",
            &[attachment(&path, "image", None, 0)],
            &[],
            &capabilities,
        )
        .unwrap();
        assert!(matches!(prepared.blocks[0], ContentBlock::Text(_)));
        assert!(matches!(prepared.blocks[1], ContentBlock::Image(_)));
        assert_eq!(prepared.display_attachments[0].name, "image.png");
    }

    #[test]
    fn small_text_uses_embedded_resource_and_large_text_uses_link() {
        let dir = TestDir::new("text");
        let small = dir.path().join("small.md");
        let large = dir.path().join("large.md");
        fs::File::create(&small)
            .unwrap()
            .write_all(b"small")
            .unwrap();
        fs::File::create(&large)
            .unwrap()
            .write_all(b"large")
            .unwrap();
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt(
            "",
            &[
                attachment(&small, "text", Some("# small"), 10),
                attachment(&large, "text", Some("# large"), 8_001),
            ],
            &[],
            &capabilities,
        )
        .unwrap();
        assert!(matches!(prepared.blocks[0], ContentBlock::Resource(_)));
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));
    }

    #[test]
    fn image_requires_advertised_agent_capability() {
        let dir = TestDir::new("capability");
        let path = dir.path().join("image.png");
        fs::write(&path, b"png").unwrap();
        let error = prepare_codex_prompt(
            "",
            &[attachment(&path, "image", None, 0)],
            &[],
            &PromptCapabilities::default(),
        )
        .err()
        .expect("image capability must be enforced");
        assert!(error.to_string().contains("未声明图片输入能力"));
    }

    fn embedded_text_resource(block: &ContentBlock) -> &TextResourceContents {
        match block {
            ContentBlock::Resource(embedded) => match &embedded.resource {
                EmbeddedResourceResource::TextResourceContents(resource) => resource,
                other => panic!("unexpected resource: {other:?}"),
            },
            other => panic!("expected embedded resource, got {other:?}"),
        }
    }

    #[test]
    fn embedded_resource_discloses_warning_and_incomplete_extraction() {
        let dir = TestDir::new("degraded");
        let path = dir.path().join("book.xlsx");
        fs::write(&path, b"xlsx").unwrap();
        let mut attachment = attachment(&path, "xlsx", Some("partial diagnostics"), 10);
        attachment.warning = Some("部分工作表的值读取失败".into());
        attachment.extraction_incomplete = true;
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt("", &[attachment], &[], &capabilities).unwrap();

        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("不是该文件的完整内容"), "{}", text.text);
                assert!(
                    text.text.contains("部分工作表的值读取失败"),
                    "{}",
                    text.text
                );
                assert!(text.text.contains("⚠️"), "{}", text.text);
            }
            other => panic!("expected preceding disclosure text block, got {other:?}"),
        }
        let resource = embedded_text_resource(&prepared.blocks[1]);
        assert_eq!(resource.text, "partial diagnostics");
        assert_eq!(resource.mime_type.as_deref(), Some(text_mime_type(&path)));
    }

    #[test]
    fn benign_warning_keeps_json_resource_body_and_mime_intact() {
        // 良性样例用现存的 UTF-16 BOM 检出警告（完整转换、incomplete=false）：
        // GB18030 解码已改为「猜测」语义并携带不完整，不再充当良性样例。
        let dir = TestDir::new("benign-json");
        let path = dir.path().join("data.json");
        fs::write(&path, b"{}").unwrap();
        let markdown = "{\n  \"name\": \"示例\"\n}";
        let mut attachment = attachment(&path, "text", Some(markdown), 10);
        attachment.warning = Some("检测到 UTF-16 LE 编码,已转换为 UTF-8".into());
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt("", &[attachment], &[], &capabilities).unwrap();

        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("UTF-16"), "{}", text.text);
                assert!(!text.text.contains("不是该文件的完整内容"), "{}", text.text);
            }
            other => panic!("expected preceding warning text block, got {other:?}"),
        }
        let resource = embedded_text_resource(&prepared.blocks[1]);
        assert_eq!(resource.text, markdown);
        assert!(!resource.text.contains('⚠'));
        assert_eq!(resource.mime_type.as_deref(), Some("application/json"));
    }

    #[test]
    fn benign_warning_keeps_csv_resource_body_and_mime_intact() {
        let dir = TestDir::new("benign-csv");
        let path = dir.path().join("data.csv");
        fs::write(&path, b"a,b").unwrap();
        let markdown = "a,b\n1,2\n";
        let mut attachment = attachment(&path, "text", Some(markdown), 10);
        attachment.warning = Some("检测到 UTF-16 LE 编码,已转换为 UTF-8".into());
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt("", &[attachment], &[], &capabilities).unwrap();

        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => assert!(text.text.contains("UTF-16"), "{}", text.text),
            other => panic!("expected preceding warning text block, got {other:?}"),
        }
        let resource = embedded_text_resource(&prepared.blocks[1]);
        assert_eq!(resource.text, markdown);
        assert_eq!(resource.mime_type.as_deref(), Some("text/csv"));
    }

    #[test]
    fn clean_attachment_embeds_only_resource_block() {
        let dir = TestDir::new("clean-json");
        let path = dir.path().join("clean.json");
        fs::write(&path, b"{}").unwrap();
        let markdown = "{\"ok\":true}";
        let attachment = attachment(&path, "text", Some(markdown), 10);
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt("", &[attachment], &[], &capabilities).unwrap();

        assert_eq!(prepared.blocks.len(), 1, "{:?}", prepared.blocks);
        let resource = embedded_text_resource(&prepared.blocks[0]);
        assert_eq!(resource.text, markdown);
        assert_eq!(resource.mime_type.as_deref(), Some("application/json"));
    }

    #[test]
    fn non_embedded_attachment_with_markdown_still_discloses_before_resource_link() {
        let dir = TestDir::new("link-disclosure");
        let path = dir.path().join("book.xlsx");
        fs::write(&path, b"xlsx").unwrap();
        let mut degraded = attachment(&path, "xlsx", Some("partial diagnostics"), 10);
        degraded.warning = Some("部分工作表的值读取失败".into());
        degraded.extraction_incomplete = true;

        // Agent lacks `embedded_context`: markdown exists but cannot be embedded.
        let prepared =
            prepare_codex_prompt("", &[degraded.clone()], &[], &PromptCapabilities::default())
                .unwrap();
        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("不是该文件的完整内容"), "{}", text.text);
                assert!(
                    text.text.contains("部分工作表的值读取失败"),
                    "{}",
                    text.text
                );
                assert!(text.text.starts_with("附件 book.xlsx："), "{}", text.text);
            }
            other => panic!("expected disclosure text before ResourceLink, got {other:?}"),
        }
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));

        // Embedded capability is present, but the attachment exceeds the
        // per-file token cap.
        let mut large = attachment(&path, "xlsx", Some("partial diagnostics"), 8_001);
        large.warning = degraded.warning.clone();
        large.extraction_incomplete = true;
        let prepared = prepare_codex_prompt(
            "",
            &[large],
            &[],
            &PromptCapabilities::new().embedded_context(true),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        assert!(matches!(prepared.blocks[0], ContentBlock::Text(_)));
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));
    }

    #[test]
    fn markdown_less_degraded_attachment_discloses_warning_before_resource_link() {
        // markdown=None 的附件（密钥拒读占位、二进制占位）没有内容可「重读」：
        // 降级横幅是空话，而「请用读取工具重新读取」会指示代理绕过读取拒绝
        // （旁边就是 file:// ResourceLink）。只披露 ⚠️ warning 行 + 身份头。
        let dir = TestDir::new("no-markdown-disclosure");
        let path = dir.path().join("keys.pem");
        fs::write(&path, b"secret").unwrap();
        let mut secret = attachment(&path, "binary", None, 0);
        secret.warning = Some("检测到密钥/私钥文件,为防止泄露给 LLM 已拒绝读取内容".into());
        secret.extraction_incomplete = true;
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt("", &[secret], &[], &capabilities).unwrap();

        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("密钥/私钥文件"), "{}", text.text);
                assert!(text.text.contains('⚠'), "{}", text.text);
                assert!(
                    !text.text.contains("重新读取"),
                    "markdown-None 不得指示代理绕过读取拒绝: {}",
                    text.text
                );
                assert!(
                    !text.text.contains("不是该文件的完整内容"),
                    "banner 后面什么都没有，是空话: {}",
                    text.text
                );
                assert!(text.text.starts_with("附件 keys.pem："), "{}", text.text);
            }
            other => panic!("expected disclosure text before ResourceLink, got {other:?}"),
        }
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));

        let binary_path = dir.path().join("opaque.bin");
        fs::write(&binary_path, b"\x00").unwrap();
        let mut binary = attachment(&binary_path, "binary", None, 0);
        binary.warning = Some("不支持的文件类型(二进制)".into());
        binary.extraction_incomplete = true;
        let prepared = prepare_codex_prompt("", &[binary], &[], &capabilities).unwrap();
        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("不支持的文件类型"), "{}", text.text);
                assert!(!text.text.contains("重新读取"), "{}", text.text);
                assert!(!text.text.contains("不是该文件的完整内容"), "{}", text.text);
            }
            other => panic!("expected disclosure text before ResourceLink, got {other:?}"),
        }
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));
    }

    #[test]
    fn oversized_degraded_attachment_discloses_before_resource_link() {
        let dir = TestDir::new("oversized-degraded");
        let path = dir.path().join("huge.xlsx");
        fs::write(&path, b"xlsx").unwrap();
        let mut attachment = attachment(&path, "xlsx", Some("partial diagnostics"), 50_000);
        attachment.warning = Some("部分公式或结构注记未提取（2 处）；正文不是文件完整内容".into());
        attachment.extraction_incomplete = true;
        let capabilities = PromptCapabilities::new().embedded_context(true);
        let prepared = prepare_codex_prompt("", &[attachment], &[], &capabilities).unwrap();

        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        match &prepared.blocks[0] {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("不是该文件的完整内容"), "{}", text.text);
                assert!(text.text.contains("2 处"), "{}", text.text);
            }
            other => panic!("expected disclosure text before ResourceLink, got {other:?}"),
        }
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));
    }

    #[test]
    fn clean_resource_link_adds_no_extra_block() {
        let dir = TestDir::new("clean-link");
        let path = dir.path().join("clean.md");
        fs::write(&path, b"clean").unwrap();
        let clean = attachment(&path, "text", Some("# clean"), 10);

        // No embedded_context capability.
        let prepared = prepare_codex_prompt(
            "",
            std::slice::from_ref(&clean),
            &[],
            &PromptCapabilities::default(),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 1, "{:?}", prepared.blocks);
        assert!(matches!(prepared.blocks[0], ContentBlock::ResourceLink(_)));

        // Over the per-file cap.
        let large = attachment(&path, "text", Some("# clean"), 8_001);
        let prepared = prepare_codex_prompt(
            "",
            &[large],
            &[],
            &PromptCapabilities::new().embedded_context(true),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 1, "{:?}", prepared.blocks);
        assert!(matches!(prepared.blocks[0], ContentBlock::ResourceLink(_)));
    }

    #[test]
    fn disclosure_tokens_count_toward_per_file_embed_budget() {
        let dir = TestDir::new("disclosure-file-budget");
        let path = dir.path().join("big.md");
        fs::write(&path, b"big").unwrap();

        // 7,990 body tokens alone fit; a ~400-char warning adds ~105 disclosure
        // tokens and pushes the effective cost past EMBED_FILE_MAX_TOKENS.
        let mut warned = attachment(&path, "text", Some("# big"), 7_990);
        warned.warning = Some("w".repeat(400));
        let prepared = prepare_codex_prompt(
            "",
            &[warned],
            &[],
            &PromptCapabilities::new().embedded_context(true),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 2, "{:?}", prepared.blocks);
        assert!(matches!(prepared.blocks[0], ContentBlock::Text(_)));
        assert!(matches!(prepared.blocks[1], ContentBlock::ResourceLink(_)));

        let clean = attachment(&path, "text", Some("# big"), 7_990);
        let prepared = prepare_codex_prompt(
            "",
            &[clean],
            &[],
            &PromptCapabilities::new().embedded_context(true),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 1, "{:?}", prepared.blocks);
        assert!(matches!(prepared.blocks[0], ContentBlock::Resource(_)));
    }

    #[test]
    fn disclosure_tokens_count_toward_total_embed_budget() {
        let dir = TestDir::new("disclosure-total-budget");
        let path = dir.path().join("row.xlsx");
        fs::write(&path, b"xlsx").unwrap();

        // Each attachment costs 5,000 body tokens plus ~703 disclosure tokens
        // (~2,800-char warning): 5,703 * 2 fits in 16,000, the third does not.
        // Without warning accounting 3 * 5,000 = 15,000 would embed all three.
        let warned = |index: usize| {
            let mut a = attachment(&path, "xlsx", Some("row"), 5_000);
            a.basename = format!("row{index}.xlsx");
            a.warning = Some("w".repeat(2_800));
            a
        };
        let prepared = prepare_codex_prompt(
            "",
            &[warned(1), warned(2), warned(3)],
            &[],
            &PromptCapabilities::new().embedded_context(true),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 6, "{:?}", prepared.blocks);
        assert!(matches!(prepared.blocks[0], ContentBlock::Text(_)));
        assert!(matches!(prepared.blocks[1], ContentBlock::Resource(_)));
        assert!(matches!(prepared.blocks[2], ContentBlock::Text(_)));
        assert!(matches!(prepared.blocks[3], ContentBlock::Resource(_)));
        assert!(matches!(prepared.blocks[4], ContentBlock::Text(_)));
        assert!(matches!(prepared.blocks[5], ContentBlock::ResourceLink(_)));

        let clean = |index: usize| {
            let mut a = attachment(&path, "xlsx", Some("row"), 5_000);
            a.basename = format!("clean{index}.xlsx");
            a
        };
        let prepared = prepare_codex_prompt(
            "",
            &[clean(1), clean(2), clean(3)],
            &[],
            &PromptCapabilities::new().embedded_context(true),
        )
        .unwrap();
        assert_eq!(prepared.blocks.len(), 3, "{:?}", prepared.blocks);
        assert!(
            prepared
                .blocks
                .iter()
                .all(|block| matches!(block, ContentBlock::Resource(_)))
        );
    }
}

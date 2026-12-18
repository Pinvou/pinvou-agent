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

        let can_embed = capabilities.embedded_context
            && attachment.markdown.is_some()
            && attachment.token_estimate <= EMBED_FILE_MAX_TOKENS
            && embedded_tokens.saturating_add(attachment.token_estimate) <= EMBED_TOTAL_MAX_TOKENS;
        if can_embed {
            embedded_tokens = embedded_tokens.saturating_add(attachment.token_estimate);
            let resource = TextResourceContents::new(embedded_attachment_text(attachment), uri)
                .mime_type(text_mime_type(&path));
            blocks.push(ContentBlock::Resource(EmbeddedResource::new(
                EmbeddedResourceResource::TextResourceContents(resource),
            )));
        } else {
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

/// Codex ACP 嵌入资源正文：与桌面附件段保持一致，抽取不完整/警告必须随正文
/// 披露，避免退化电子表格/压缩包在该路径被当成完整文件内容。
fn embedded_attachment_text(attachment: &IngestResult) -> String {
    let mut content = String::new();
    if attachment.extraction_incomplete {
        content.push_str(
            "**注意:以下内容不是该文件的完整内容(抽取出现问题),仅供参考;\
             完整内容请用原始文件读取工具重新读取。**\n",
        );
    }
    if let Some(warning) = &attachment.warning {
        content.push_str(&format!("⚠️ {warning}\n"));
    }
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(attachment.markdown.as_deref().unwrap_or_default());
    content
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
        let text = match &prepared.blocks[0] {
            ContentBlock::Resource(embedded) => match &embedded.resource {
                EmbeddedResourceResource::TextResourceContents(resource) => &resource.text,
                other => panic!("unexpected resource: {other:?}"),
            },
            other => panic!("expected embedded resource, got {other:?}"),
        };
        assert!(text.contains("不是该文件的完整内容"), "{text}");
        assert!(text.contains("部分工作表的值读取失败"), "{text}");
        assert!(text.contains("partial diagnostics"), "{text}");
    }
}

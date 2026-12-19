//! 邮件摄入（.eml / .msg）。
//!
//! - `.eml`：python 标准库 email 模块解出收发件人/主题/日期/正文/附件名；
//! - `.msg`：Windows 走 Rust 原生（msg_parser）解析，非 Windows 保留 msgconvert 转 .eml。
//!
//! .msg 的 HTML 正文与 hex 编码 body 在此做 UTF-16 / HTML-entity 解码。

// architecture-guard: allow-target-cfg -- msg_parser compiles on Windows only (cfg(windows) dependency section in Cargo.toml); the native .msg parsing branch shares that gating, while its pure decode helpers are gated `any(target_os = "windows", test)` so the cross-platform unit tests exercise them off-Windows

use std::path::Path;

use super::IngestResult;
use super::estimate_tokens;
use super::ingest_deps::{read_capped_text, system_tools};

/// .eml 正文解析失败（未知 charset / 损坏 MIME）时的内联注记标记。单一常量
/// 同时注入内嵌 python 脚本（format! 编译期校验花括号）与 Rust 完整度检测，
/// 避免两侧文案漂移：stdout 注记供模型内联理解失败原因，stderr 同一标记供
/// Rust 判定「正文缺失」——脚本成功路径里只有失败分支会写 stderr，邮件
/// 正文/表头都不经过 stderr，不会误伤正常邮件。
const EMAIL_BODY_PARSE_FAILURE_MARK: &str = "正文解析失败";

/// 邮件（.eml / .msg）：.eml 直接用 python 标准库 email 模块解出收发件人/主题/
/// 日期/正文/附件名；.msg 在 Windows 走 Rust 原生解析，非 Windows 保留 msgconvert 转 .eml。
pub(super) fn ingest_email(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
    kind: &str,
) -> IngestResult {
    let tools = system_tools();
    let mk = |markdown: Option<String>, warning: Option<String>| {
        let token_estimate = markdown.as_deref().map(estimate_tokens).unwrap_or(0);
        let extraction_incomplete = markdown.is_none();
        IngestResult {
            kind: kind.into(),
            basename: basename.clone(),
            path: path_str.clone(),
            markdown,
            token_estimate,
            byte_size,
            warning,
            extraction_incomplete,
        }
    };

    // msg_parser compiles on Windows only (cfg(windows) dependency section in
    // Cargo.toml), equivalent to the old os::msg_native_supported() predicate
    // (constant true on Windows; the interface chain was retired with it).
    // Non-Windows takes the msgconvert → .eml branch below.
    #[cfg(target_os = "windows")]
    if kind == "msg" {
        return match parse_msg_via_msg_parser(path) {
            Ok(text) => mk(Some(text), None),
            Err(e) => mk(None, Some(e)),
        };
    }

    if !tools.python {
        return mk(None, Some("邮件解析需要可用的 Python 运行时。".into()));
    }

    let parsed = if kind == "msg" {
        if !tools.msgconvert {
            return mk(
                None,
                Some(".msg 解析需要: sudo apt install libemail-outlook-message-perl".into()),
            );
        }
        // msgconvert 把 .msg 转成 .eml（输出到 cwd），用临时目录承接再解析。
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmpdir = std::env::temp_dir().join(format!("pinvou3-msg-{ts}"));
        if let Err(e) = std::fs::create_dir_all(&tmpdir) {
            return mk(None, Some(format!("创建临时目录失败: {e}")));
        }
        // msgconvert 是 perl 脚本，网络/编码异常下会挂死，按超时 kill-tree。
        let conv = crate::platform::process::output_with_timeout_and_kill_tree(
            {
                let mut command = crate::platform::process::HiddenCommand::new("msgconvert");
                command.current_dir(&tmpdir).arg(path);
                command
            },
            std::time::Duration::from_secs(60),
        );
        let result = if matches!(&conv, Ok(o) if o.status.success()) {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("mail");
            let eml = tmpdir.join(format!("{stem}.eml"));
            parse_eml_via_python(&eml)
        } else {
            let detail = match conv {
                Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
                Err(e) => e,
            };
            Err(format!("msgconvert 转换失败: {detail}"))
        };
        let _ = std::fs::remove_dir_all(&tmpdir);
        result
    } else {
        parse_eml_via_python(path)
    };

    match parsed {
        Ok((text, body_parse_failed)) => {
            let mut result = mk(Some(text), None);
            // 正文解析失败（未知 charset / 损坏 MIME）时 python 仍以 0 退出、
            // 注记留在 markdown 里——但正文整段缺失，必须标记不完整，防止
            // 上层 prompt 把残缺正文声明成「文件完整内容」。
            result.extraction_incomplete |= body_parse_failed;
            result
        }
        Err(e) => mk(None, Some(e)),
    }
}

/// Outlook .msg 解析结果格式化为与 .eml 接近的可读邮件文本。
#[derive(Default)]
#[cfg(any(target_os = "windows", test))]
struct MsgMarkdownParts {
    sender: String,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    subject: String,
    date: String,
    body: String,
    attachments: Vec<String>,
}

/// The msg_parser-typed parsing helpers below compile on Windows only (same gating as the dependency section).
#[cfg(target_os = "windows")]
fn parse_msg_via_msg_parser(path: &Path) -> Result<String, String> {
    let outlook =
        msg_parser::Outlook::from_path(path).map_err(|e| format!(".msg 解析失败: {e}"))?;
    let body = decode_msg_body(&outlook);
    let parts = MsgMarkdownParts {
        sender: person_to_text(&outlook.sender),
        to: people_to_text(&outlook.to),
        cc: people_to_text(&outlook.cc),
        bcc: people_to_text(&outlook.bcc),
        subject: clean_msg_text(&outlook.subject),
        date: first_non_empty([
            outlook.message_delivery_time.as_str(),
            outlook.client_submit_time.as_str(),
            outlook.headers.date.as_str(),
            outlook.creation_time.as_str(),
        ]),
        body,
        attachments: outlook
            .attachments
            .iter()
            .map(attachment_to_name)
            .filter(|name| !name.is_empty())
            .collect(),
    };
    let markdown = format_msg_as_markdown(&parts);
    if markdown.trim().is_empty() {
        Err(".msg 解析失败: 未提取到邮件内容".into())
    } else {
        Ok(markdown)
    }
}

#[cfg(any(target_os = "windows", test))]
fn format_msg_as_markdown(parts: &MsgMarkdownParts) -> String {
    let mut out = String::new();
    push_mail_line(&mut out, "发件人", &parts.sender);
    push_mail_line(&mut out, "收件人", &parts.to.join(", "));
    push_mail_line(&mut out, "抄送", &parts.cc.join(", "));
    push_mail_line(&mut out, "密送", &parts.bcc.join(", "));
    push_mail_line(&mut out, "主题", &parts.subject);
    push_mail_line(&mut out, "日期", &parts.date);
    if !parts.body.trim().is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("正文:\n");
        out.push_str(parts.body.trim());
        out.push('\n');
    }
    if !parts.attachments.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("附件: ");
        out.push_str(&parts.attachments.join(", "));
    }
    out.trim_end().to_string()
}

#[cfg(any(target_os = "windows", test))]
fn push_mail_line(out: &mut String, label: &str, value: &str) {
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    out.push_str(label);
    out.push_str(": ");
    out.push_str(value);
    out.push('\n');
}

#[cfg(target_os = "windows")]
fn people_to_text(people: &[msg_parser::Person]) -> Vec<String> {
    people
        .iter()
        .map(person_to_text)
        .filter(|value| !value.is_empty())
        .collect()
}

#[cfg(target_os = "windows")]
fn person_to_text(person: &msg_parser::Person) -> String {
    clean_msg_text(&person.to_string())
}

#[cfg(target_os = "windows")]
fn attachment_to_name(attachment: &msg_parser::Attachment) -> String {
    [
        &attachment.long_file_name,
        &attachment.file_name,
        &attachment.display_name,
    ]
    .into_iter()
    .map(|value| clean_msg_text(value))
    .find(|value| !value.is_empty())
    .unwrap_or_default()
}

#[cfg(target_os = "windows")]
fn first_non_empty<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    values
        .into_iter()
        .map(clean_msg_text)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

#[cfg(target_os = "windows")]
fn decode_msg_body(outlook: &msg_parser::Outlook) -> String {
    let body = clean_msg_text(&outlook.body);
    if !body.is_empty() {
        return body;
    }

    let html = if outlook.html.trim().is_empty() {
        outlook.html_from_rtf().unwrap_or_default()
    } else {
        outlook.html.clone()
    };
    let decoded = decode_msg_html_payload(&html);
    let text = html_to_text(&decoded);
    if text.is_empty() { decoded } else { text }
}

#[cfg(any(target_os = "windows", test))]
fn clean_msg_text(value: &str) -> String {
    value
        .chars()
        .filter(|ch| *ch != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(any(target_os = "windows", test))]
fn decode_msg_html_payload(value: &str) -> String {
    let value = clean_msg_text(value);
    if value.len() < 8
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return value;
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    let raw = value.as_bytes();
    for pair in raw.chunks_exact(2) {
        let Ok(hex) = std::str::from_utf8(pair) else {
            return value;
        };
        let Ok(byte) = u8::from_str_radix(hex, 16) else {
            return value;
        };
        bytes.push(byte);
    }
    decode_msg_bytes(&bytes)
}

#[cfg(any(target_os = "windows", test))]
fn decode_msg_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], false);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], true);
    }
    if let Ok(text) = String::from_utf8(bytes.to_vec()) {
        return clean_msg_text(&text);
    }
    let nul_count = bytes.iter().filter(|byte| **byte == 0).count();
    if nul_count > bytes.len() / 4 {
        decode_utf16(bytes, false)
    } else {
        clean_msg_text(&String::from_utf8_lossy(bytes))
    }
}

#[cfg(any(target_os = "windows", test))]
fn decode_utf16(bytes: &[u8], is_big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| {
            if is_big_endian {
                u16::from_be_bytes([chunk[0], chunk[1]])
            } else {
                u16::from_le_bytes([chunk[0], chunk[1]])
            }
        })
        .collect();
    clean_msg_text(&String::from_utf16_lossy(&units))
}

#[cfg(any(target_os = "windows", test))]
fn html_to_text(html: &str) -> String {
    let html = remove_html_section(html, "script");
    let html = remove_html_section(&html, "style");
    let html = remove_html_section(&html, "head");
    let html = html
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n")
        .replace("</div>", "\n")
        .replace("</tr>", "\n")
        .replace("</li>", "\n");

    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_text(&decode_html_entities(&out))
}

#[cfg(any(target_os = "windows", test))]
fn remove_html_section(input: &str, tag: &str) -> String {
    let mut out = input.to_string();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(start) = lower.find(&open) else {
            break;
        };
        let Some(end_rel) = lower[start..].find(&close) else {
            out.truncate(start);
            break;
        };
        let end = start + end_rel + close.len();
        out.replace_range(start..end, " ");
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn decode_html_entities(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after_amp = &rest[start + 1..];
        let Some(end) = after_amp.find(';') else {
            out.push('&');
            rest = after_amp;
            continue;
        };
        let entity = &after_amp[..end];
        if let Some(decoded) = decode_html_entity(entity) {
            out.push(decoded);
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &after_amp[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(any(target_os = "windows", test))]
fn decode_html_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16)
                .ok()
                .and_then(char::from_u32)
        }
        _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
        _ => None,
    }
}

#[cfg(any(target_os = "windows", test))]
fn collapse_text(value: &str) -> String {
    let mut out = String::new();
    let mut blank_lines = 0;
    for line in value.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank_lines += 1;
            if blank_lines <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_lines = 0;
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&line);
        }
    }
    out.trim().to_string()
}

/// 用 python 标准库 email 模块把 .eml 解析成可读文本（收发件人/主题/日期/正文/
/// 附件名）。脚本走 argv[1] 取邮件路径、argv[2] 取正文落盘路径、argv[3] 取
/// 附件段落盘路径，正文优先纯文本、回退 HTML。正文单独落盘（可能涨到
/// 50 MiB 输入量级，超 4 MiB 捕获上限）；附件段也走文件而非 stdout，让
/// Rust 侧能按「表头 → 正文 → 附件」的原始顺序拼装——正文若直接拼在
/// stdout 之后，附件名单会跑到正文前面（评审 Jensen P3）。
///
/// 返回 `(markdown, body_parse_failed)`：正文解码失败（未知 charset / 损坏
/// MIME）时脚本仍退出 0、把 [`EMAIL_BODY_PARSE_FAILURE_MARK`] 注记写进
/// stdout（模型内联可见）并同步写 stderr，Rust 据此返回
/// `body_parse_failed = true`，由调用方把完整度翻转为不完整。脚本成功路径
/// 中 stderr 只有该失败分支会写，邮件正文不经过 stderr，判定不会误伤。
fn parse_eml_via_python(path: &Path) -> Result<(String, bool), String> {
    // {mark} 由 EMAIL_BODY_PARSE_FAILURE_MARK 注入；花括号由 format! 在编译
    // 期校验（脚本内不得出现未转义的字面花括号）。
    let script = format!(
        r#"
import sys, email
from email import policy
with open(sys.argv[1], 'rb') as f:
    msg = email.message_from_binary_file(f, policy=policy.default)
def h(k):
    v = msg[k]
    return str(v) if v else ''
print('发件人:', h('from'))
print('收件人:', h('to'))
if msg['cc']:
    print('抄送:', h('cc'))
print('主题:', h('subject'))
print('日期:', h('date'))
try:
    body = msg.get_body(preferencelist=('plain', 'html'))
    if body is not None:
        print('\n正文:')
        with open(sys.argv[2], 'w', encoding='utf-8') as out:
            out.write(body.get_content())
except Exception as e:
    print('\n({mark}:', e, ')')
    sys.stderr.write('{mark}: %s\n' % e)
atts = [p.get_filename() for p in msg.iter_attachments() if p.get_filename()]
if atts:
    with open(sys.argv[3], 'w', encoding='utf-8') as tail:
        tail.write('\n附件: ' + ', '.join(atts) + '\n')
"#,
        mark = EMAIL_BODY_PARSE_FAILURE_MARK,
    );
    let program = crate::platform::paths::python_command();
    // 本地纯解析脚本，正常毫秒级返回；卡死（损坏的 .eml、杀软占用）按超时
    // kill-tree，避免上传永久转圈。
    // 正文可随输入涨到 50 MiB 上限量级，超出 4 MiB 捕获上限，单独落盘回读
    // （32 MiB 上限，同 pdftotext/pandoc），不走 stdout。
    let body_dir = tempfile::tempdir().map_err(|e| format!("创建临时目录失败: {e}"))?;
    let body_path = body_dir.path().join("body.txt");
    let tail_path = body_dir.path().join("tail.txt");
    let mut command = crate::platform::process::HiddenCommand::new(&program);
    command
        .arg("-c")
        .arg(&script)
        .arg(path)
        .arg(&body_path)
        .arg(&tail_path);
    let out = crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    )
    .map_err(|e| format!("Python 调用失败({program}): {e}"))?;
    if out.status.success() {
        // 正文解析失败注记：stdout 注记随 markdown 内联返回（模型可见），
        // 完整度判定读 stderr 的同一标记。
        let body_parse_failed =
            String::from_utf8_lossy(&out.stderr).contains(EMAIL_BODY_PARSE_FAILURE_MARK);
        let mut markdown = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
        // 脚本仅在成功提取正文时写 argv[2]，仅有附件时写 argv[3]；解析
        // 失败分支只留 stdout 提示。拼装顺序 = 原始 stdout 顺序。
        if body_path.exists() {
            markdown.push('\n');
            markdown.push_str(&read_capped_text(&body_path)?);
        }
        if tail_path.exists() {
            markdown.push('\n');
            markdown.push_str(&read_capped_text(&tail_path)?);
        }
        Ok((markdown.trim_end().to_string(), body_parse_failed))
    } else {
        Err(format!(
            "邮件解析失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msg_markdown_format_includes_headers_body_and_attachments() {
        let parts = MsgMarkdownParts {
            sender: "alice@example.com".into(),
            to: vec!["bob@example.com".into()],
            cc: vec!["carol@example.com".into()],
            bcc: vec!["audit@example.com".into()],
            subject: "项目进展".into(),
            date: "2026-06-25T10:00:00Z".into(),
            body: "这是邮件正文".into(),
            attachments: vec!["report.pdf".into(), "报价.xlsx".into()],
        };

        let markdown = format_msg_as_markdown(&parts);

        assert!(markdown.contains("发件人: alice@example.com"));
        assert!(markdown.contains("收件人: bob@example.com"));
        assert!(markdown.contains("抄送: carol@example.com"));
        assert!(markdown.contains("密送: audit@example.com"));
        assert!(markdown.contains("主题: 项目进展"));
        assert!(markdown.contains("日期: 2026-06-25T10:00:00Z"));
        assert!(markdown.contains("正文:\n这是邮件正文"));
        assert!(markdown.contains("附件: report.pdf, 报价.xlsx"));
    }

    #[test]
    fn msg_text_cleanup_removes_nul_padding() {
        assert_eq!(clean_msg_text("OpenAI\0"), "OpenAI");
        assert_eq!(
            clean_msg_text("你的临时 OpenAI 登录代码\0"),
            "你的临时 OpenAI 登录代码"
        );
    }

    #[test]
    fn msg_hex_html_body_decodes_to_readable_text() {
        let html_hex = "3c68746d6c3e3c686561643e3c7374796c653e2e78207b20636f6c6f723a207265643b207d3c2f7374796c653e3c2f686561643e3c626f64793e3c703e4f70656e414920e799bbe5bd95e4bba3e7a081efbc9a203132333435363c2f703e3c703ee8afb7e58bbfe58886e4baab3c2f703e3c2f626f64793e3c2f68746d6c3e";
        let text = html_to_text(&decode_msg_html_payload(html_hex));

        assert!(text.contains("OpenAI 登录代码"));
        assert!(text.contains("123456"));
        assert!(text.contains("请勿分享"));
        assert!(!text.contains("3c68746d6c"));
        assert!(!text.contains("<html>"));
    }

    #[test]
    fn eml_regression_parses_headers_body_and_attachment_when_python_available() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }

        let dir =
            std::env::temp_dir().join(format!("pinvou3-eml-regression-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let eml = dir.join("m.eml");
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Project Update\r\n",
            "Date: Thu, 25 Jun 2026 10:00:00 +0800\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n",
            "--b\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n\r\n",
            "This is email body\r\n",
            "--b\r\n",
            "Content-Type: text/plain; name=\"note.txt\"\r\n",
            "Content-Disposition: attachment; filename=\"note.txt\"\r\n\r\n",
            "attachment\r\n",
            "--b--\r\n",
        );
        std::fs::write(&eml, raw).unwrap();

        let parsed = parse_eml_via_python(&eml).unwrap().0;

        std::fs::remove_dir_all(&dir).ok();
        assert!(parsed.contains("alice@example.com"));
        assert!(parsed.contains("bob@example.com"));
        assert!(parsed.contains("Project Update"));
        assert!(parsed.contains("Thu, 25 Jun 2026 10:00:00 +0800"));
        assert!(parsed.contains("This is email body"));
        assert!(parsed.contains("note.txt"));
        // 顺序合同：表头 → 正文 → 附件名单。正文落盘后曾把整段正文追加在
        // stdout 末尾，附件名单因此跑到正文前面（评审 Jensen P3）——拼装
        // 必须还原原始顺序。
        let label_at = parsed.find("正文:").unwrap();
        let body_at = parsed.find("This is email body").unwrap();
        let attachment_label_at = parsed.find("附件:").unwrap();
        let attachment_name_at = parsed.find("note.txt").unwrap();
        assert!(
            label_at < body_at,
            "body label must precede the body: {parsed}"
        );
        assert!(
            body_at < attachment_label_at,
            "the body must come before the attachment list: {parsed}"
        );
        assert!(
            attachment_label_at < attachment_name_at,
            "attachment names follow their label: {parsed}"
        );
    }

    #[test]
    fn eml_large_body_spills_to_file_instead_of_stdout_when_python_available() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }

        let dir = std::env::temp_dir().join(format!("pinvou3-eml-bigbody-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let eml = dir.join("big.eml");
        // ~5 MiB 纯文本正文：超过 4 MiB 捕获上限，旧实现整段走 stdout 会在
        // 平台侧溢出；现在必须经临时文件回读并完整保留。
        let line = "正文行内容用于撑大体积 0123456789\n";
        let body = line.repeat(5 * 1024 * 1024 / line.len() + 1);
        let raw = format!(
            "From: alice@example.com\r\nTo: bob@example.com\r\nSubject: big body\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}",
            body
        );
        std::fs::write(&eml, raw).unwrap();

        let parsed = parse_eml_via_python(&eml).unwrap().0;

        std::fs::remove_dir_all(&dir).ok();
        assert!(parsed.contains("正文:"), "{parsed:.200}");
        assert!(!parsed.contains("output exceeded"), "{parsed:.200}");
        let marker = line.trim_end();
        assert!(parsed.contains(marker), "{parsed:.200}");
    }

    /// 正文解码失败（未知 charset）：脚本仍退出 0、注记留在 stdout，旧行为把
    /// 这种「表头看似成功、正文整段缺失」的邮件声明成完整内容——必须标记
    /// 不完整，同时保留表头与内联失败注记。
    #[test]
    fn eml_undecodable_body_marks_extraction_incomplete_when_python_available() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }

        let dir = std::env::temp_dir().join(format!("pinvou3-eml-badbody-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let eml = dir.join("bad.eml");
        // 未知 charset 使 get_content() 抛 LookupError，确定性地命中脚本失败
        // 分支（stdout 注记 + stderr 标记，退出码仍为 0）。
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: charset broken\r\n",
            "Date: Thu, 25 Jun 2026 10:00:00 +0800\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: text/plain; charset=\"x-undecodable-charset\"\r\n\r\n",
            "body should not decode\r\n",
        );
        std::fs::write(&eml, raw).unwrap();

        let result = ingest_email(
            &eml,
            "bad.eml".into(),
            eml.to_string_lossy().into_owned(),
            std::fs::metadata(&eml).unwrap().len(),
            "eml",
        );

        std::fs::remove_dir_all(&dir).ok();
        assert!(
            result.extraction_incomplete,
            "正文解析失败必须标记不完整: warning={:?}",
            result.warning
        );
        let markdown = result.markdown.expect("失败注记应随 markdown 内联返回");
        assert!(
            markdown.contains("alice@example.com") && markdown.contains("charset broken"),
            "表头必须保留: {markdown}"
        );
        assert!(
            markdown.contains(EMAIL_BODY_PARSE_FAILURE_MARK),
            "内联失败注记必须保留: {markdown}"
        );
    }
}

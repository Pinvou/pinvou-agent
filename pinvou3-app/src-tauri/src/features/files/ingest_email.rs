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
        let tmpdir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(e) => return mk(None, Some(format!("创建临时目录失败: {e}"))),
        };
        // msgconvert 是 perl 脚本，网络/编码异常下会挂死，按超时 kill-tree。
        let conv = crate::platform::process::output_with_timeout_and_kill_tree(
            {
                let mut command = crate::platform::process::HiddenCommand::new("msgconvert");
                command.current_dir(tmpdir.path()).arg(path);
                command
            },
            std::time::Duration::from_secs(60),
        );
        if matches!(&conv, Ok(o) if o.status.success()) {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("mail");
            let eml = tmpdir.path().join(format!("{stem}.eml"));
            parse_eml_via_python(&eml)
        } else {
            let detail = match conv {
                Ok(o) => summarize_stderr_detail(&String::from_utf8_lossy(&o.stderr)),
                Err(e) => e,
            };
            Err(format!("msgconvert 转换失败: {detail}"))
        }
    } else {
        parse_eml_via_python(path)
    };

    match parsed {
        Ok((text, body_error)) => match body_error {
            Some(err) => {
                let mut result = mk(Some(text), Some(format!("邮件正文解析失败: {err}")));
                result.extraction_incomplete = true;
                result
            }
            None => mk(Some(text), None),
        },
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
/// attachment names), returning `(markdown, body parse failure detail)`. The
/// script takes the mail path from argv[1], the body output path from argv[2],
/// the attachments section output path from argv[3], and the body error detail
/// output path from argv[4]; body prefers plain text and falls back to HTML.
/// The body is written to a separate file (it can grow to 50 MiB of input,
/// beyond the 4 MiB capture cap); the attachments section also goes through a
/// file rather than stdout so the Rust side can assemble in the original
/// "headers → body → attachments" order — appending the body directly after
/// stdout would put the attachment list before the body (Jensen P3 review).
/// A body decode failure does not block returning headers and the attachment
/// list, but the detail must be propagated explicitly via argv[4] so callers
/// can mark warning and extraction_incomplete.
fn parse_eml_via_python(path: &Path) -> Result<(String, Option<String>), String> {
    const SCRIPT: &str = r#"
import sys, email
from email import policy
from email.errors import (
    InvalidBase64PaddingDefect,
    InvalidBase64CharactersDefect,
    InvalidBase64LengthDefect,
)
B64_DEFECTS = (
    InvalidBase64PaddingDefect,
    InvalidBase64CharactersDefect,
    InvalidBase64LengthDefect,
)
with open(sys.argv[1], 'rb') as f:
    msg = email.message_from_binary_file(f, policy=policy.default)
def h(k):
    v = msg[k]
    return str(v) if v else ''
def safe_h(k):
    try:
        return h(k)
    except Exception:
        for hk, hv in msg.raw_items():
            if hk.lower() == k:
                return hv
        return ''
print('发件人:', safe_h('from'))
print('收件人:', safe_h('to'))
cc = safe_h('cc')
if cc:
    print('抄送:', cc)
print('主题:', safe_h('subject'))
print('日期:', safe_h('date'))
def decode_body_part(part):
    before = len(msg.defects)
    raw = part.get_payload(decode=True)
    defects = list(part.defects) + list(msg.defects[before:])
    bad_b64 = next((d for d in defects if isinstance(d, B64_DEFECTS)), None)
    if bad_b64 is not None:
        raise ValueError('invalid base64 body: ' + type(bad_b64).__name__)
    if raw is None:
        raw = b''
    charset = part.get_param('charset', 'ASCII')
    return raw.decode(charset, errors='strict')
candidates = []
for preferred in ('plain', 'html'):
    part = msg.get_body(preferencelist=(preferred,))
    if part is not None and all(part is not seen for seen in candidates):
        candidates.append(part)
content = None
errors = []
for candidate in candidates:
    try:
        content = decode_body_part(candidate)
        break
    except Exception as e:
        errors.append(str(e).strip() or type(e).__name__)
if content is not None:
    print('\n正文:')
    with open(sys.argv[2], 'w', encoding='utf-8') as out:
        out.write(content)
elif errors:
    with open(sys.argv[4], 'w', encoding='utf-8') as err_out:
        err_out.write('; '.join(errors))
atts = [p.get_filename() for p in msg.iter_attachments() if p.get_filename()]
if atts:
    with open(sys.argv[3], 'w', encoding='utf-8') as tail:
        tail.write('\n附件: ' + ', '.join(atts) + '\n')
"#;
    let program = crate::platform::paths::python_command();
    // 本地纯解析脚本，正常毫秒级返回；卡死（损坏的 .eml、杀软占用）按超时
    // kill-tree，避免上传永久转圈。
    // 正文可随输入涨到 50 MiB 上限量级，超出 4 MiB 捕获上限，单独落盘回读
    // （32 MiB 上限，同 pdftotext/pandoc），不走 stdout。
    let body_dir = tempfile::tempdir().map_err(|e| format!("创建临时目录失败: {e}"))?;
    let body_path = body_dir.path().join("body.txt");
    let tail_path = body_dir.path().join("tail.txt");
    let body_error_path = body_dir.path().join("body_error.txt");
    let mut command = crate::platform::process::HiddenCommand::new(&program);
    command
        .arg("-c")
        .arg(SCRIPT)
        .arg(path)
        .arg(&body_path)
        .arg(&tail_path)
        .arg(&body_error_path);
    let out = crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    )
    .map_err(|e| format!("Python 调用失败({program}): {e}"))?;
    if out.status.success() {
        let mut markdown = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
        // The script decodes the body first, then prints the body label and
        // writes the argv[2] file; on body decode failure argv[2] does not
        // exist and argv[4] records the reason. Assembly order = original order
        // (headers → body → attachments).
        if body_path.exists() {
            markdown.push('\n');
            markdown.push_str(&read_capped_text(&body_path)?);
        }
        if tail_path.exists() {
            markdown.push('\n');
            markdown.push_str(&read_capped_text(&tail_path)?);
        }
        let body_error = if body_error_path.exists() {
            let raw = read_capped_text(&body_error_path)?;
            let trimmed = raw.trim();
            Some(if trimmed.is_empty() {
                "未知解析错误".to_string()
            } else {
                trimmed.chars().take(500).collect()
            })
        } else {
            None
        };
        Ok((markdown.trim_end().to_string(), body_error))
    } else {
        Err(format!(
            "邮件解析失败: {}",
            summarize_stderr_detail(&String::from_utf8_lossy(&out.stderr))
        ))
    }
}

/// Keep stderr diagnostics short and avoid leaking raw Python tracebacks with
/// local framework paths into model-facing warnings.
fn summarize_stderr_detail(stderr: &str) -> String {
    let summary = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .next_back()
        .unwrap_or("未知错误");
    summary.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_summary_keeps_last_line_and_caps_length() {
        let traceback = "Traceback (most recent call last):\n  File \"/usr/lib/python3/email.py\", line 1\nValueError: bad header value";
        assert_eq!(
            summarize_stderr_detail(traceback),
            "ValueError: bad header value"
        );
        let long = "e".repeat(800);
        assert_eq!(summarize_stderr_detail(&long).chars().count(), 500);
        assert_eq!(summarize_stderr_detail("   \n"), "未知错误");
    }

    #[test]
    fn eml_malformed_date_header_does_not_drop_body_or_leak_traceback() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Bad Date\r\nDate: (\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBODY_SURVIVES_BAD_DATE\r\n";
        let result = ingest_eml_for_test(raw, "bad-date.eml");
        let warning = result.warning.unwrap_or_default();
        assert!(!warning.contains("Traceback"), "{warning}");
        if let Some(markdown) = &result.markdown {
            assert!(markdown.contains("BODY_SURVIVES_BAD_DATE"), "{markdown}");
        } else {
            panic!("malformed Date header should not discard body; warning={warning}");
        }
    }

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

        let (parsed, body_error) = parse_eml_via_python(&eml).unwrap();

        std::fs::remove_dir_all(&dir).ok();
        assert!(body_error.is_none(), "{body_error:?}");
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

        let (parsed, body_error) = parse_eml_via_python(&eml).unwrap();

        std::fs::remove_dir_all(&dir).ok();
        assert!(body_error.is_none(), "{body_error:?}");
        assert!(parsed.contains("正文:"), "{parsed:.200}");
        assert!(!parsed.contains("output exceeded"), "{parsed:.200}");
        let marker = line.trim_end();
        assert!(parsed.contains(marker), "{parsed:.200}");
    }

    fn ingest_eml_for_test(raw: &[u8], name: &str) -> IngestResult {
        let dir = tempfile::tempdir().unwrap();
        let eml = dir.path().join(name);
        std::fs::write(&eml, raw).unwrap();
        ingest_email(
            &eml,
            name.into(),
            eml.to_string_lossy().into_owned(),
            raw.len() as u64,
            "eml",
        )
    }

    #[test]
    fn eml_body_charset_decode_failure_flags_incomplete_and_keeps_headers_and_attachments() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Body Decode Failure Subject\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n",
            "--b\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "FAILED_BODY_MARKER_987\r\n",
            "--b\r\n",
            "Content-Type: text/plain; name=\"note.txt\"\r\n",
            "Content-Disposition: attachment; filename=\"note.txt\"\r\n\r\n",
            "attachment\r\n",
            "--b--\r\n",
        );

        let result = ingest_eml_for_test(raw.as_bytes(), "bad-body.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("正文解码失败必须产生 warning");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("unknown encoding"), "{warning}");
        let markdown = result.markdown.expect("表头和附件名仍应保留");
        assert!(
            markdown.contains("Body Decode Failure Subject"),
            "{markdown}"
        );
        assert!(markdown.contains("alice@example.com"), "{markdown}");
        assert!(markdown.contains("note.txt"), "{markdown}");
        assert!(!markdown.contains("FAILED_BODY_MARKER_987"), "{markdown}");
    }

    #[test]
    fn eml_invalid_utf8_body_flags_incomplete_and_keeps_headers_and_attachments() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let mut raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Bad UTF8 Body\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n".to_vec();
        raw.extend_from_slice(&[0xE4, 0xB8, 0xFF, 0xF0, 0x28]);
        raw.extend_from_slice(b"\r\n--b\r\nContent-Type: text/plain; name=\"note.txt\"\r\nContent-Disposition: attachment; filename=\"note.txt\"\r\n\r\nattachment\r\n--b--\r\n");

        let result = ingest_eml_for_test(&raw, "bad-utf8.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("invalid UTF-8 must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        let markdown = result.markdown.expect("headers and attachments survive");
        assert!(markdown.contains("Bad UTF8 Body"), "{markdown}");
        assert!(markdown.contains("note.txt"), "{markdown}");
    }

    #[test]
    fn eml_bad_base64_padding_flags_incomplete_and_keeps_headers() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Bad Base64 Body\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\n",
            "aGVsbG8\r\n",
        );

        let result = ingest_eml_for_test(raw.as_bytes(), "bad-base64.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("bad base64 must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("InvalidBase64"), "{warning}");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("Bad Base64 Body"), "{markdown}");
        assert!(!markdown.contains("hello"), "{markdown}");
    }

    #[test]
    fn eml_broken_plain_alternative_falls_back_to_clean_html_body() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let mut raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Multipart Alternative\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n".to_vec();
        raw.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
        raw.extend_from_slice(b"\r\n--alt\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n<p>HTML_FALLBACK_BODY</p>\r\n--alt--\r\n");

        let result = ingest_eml_for_test(&raw, "alt.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("HTML_FALLBACK_BODY"), "{markdown}");
    }

    #[test]
    fn eml_clean_utf8_body_keeps_complete_flag_and_no_warning() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Clean UTF8\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n\r\n",
            "完整正文内容\r\n",
        );

        let result = ingest_eml_for_test(raw.as_bytes(), "clean.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None);
        assert!(result.markdown.unwrap().contains("完整正文内容"));
    }

    #[test]
    fn eml_attachment_only_without_body_is_not_marked_failed() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Attachment only\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n",
            "--b\r\n",
            "Content-Type: text/plain\r\n",
            "Content-Disposition: attachment; filename=\"note.txt\"\r\n\r\n",
            "attachment\r\n",
            "--b--\r\n",
        );

        let result = ingest_eml_for_test(raw.as_bytes(), "att-only.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None);
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("note.txt"), "{markdown}");
        assert!(!markdown.contains("正文:"), "{markdown}");
    }
}

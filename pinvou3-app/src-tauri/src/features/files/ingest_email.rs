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
use super::is_invisible_format_char;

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
                Err(e) => summarize_stderr_detail(&e),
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

/// Inline pure-parse script for `.eml` (python stdlib only; see
/// [`parse_eml_via_python`] for the argv contract).
const EML_PARSE_SCRIPT: &str = r#"
import sys, email, base64, unicodedata
from email import policy
from html.parser import HTMLParser
from email.errors import (
    StartBoundaryNotFoundDefect,
    MultipartInvariantViolationDefect,
    CloseBoundaryNotFoundDefect,
    FirstHeaderLineIsContinuationDefect,
)
def detail(exc):
    text = str(exc).strip()
    return text or type(exc).__name__
def sanitize_text(value):
    if not isinstance(value, str):
        value = str(value)
    value = value.replace('\r\n', ' ').replace('\r', ' ').replace('\n', ' ')
    out = []
    for ch in value:
        cp = ord(ch)
        if 0xD800 <= cp <= 0xDFFF:
            out.append('\ufffd')
        elif cp < 0x20 or 0x7F <= cp <= 0x9F:
            out.append(' ')
        elif (0x202A <= cp <= 0x202E or 0x200B <= cp <= 0x200F
                or 0x2060 <= cp <= 0x206F
                or cp in (0xFEFF, 0x061C, 0x180E)):
            out.append(' ')
        else:
            out.append(ch)
    return ''.join(out).strip()
def emit(line):
    try:
        data = (line + '\n').encode('utf-8', 'replace')
        stream = getattr(sys.stdout, 'buffer', None)
        if stream is not None:
            stream.write(data)
            stream.flush()
        else:
            sys.stdout.write(data.decode('utf-8'))
            sys.stdout.flush()
    except Exception:
        pass
with open(sys.argv[1], 'rb') as f:
    msg = email.message_from_binary_file(f, policy=policy.default)
def raw_header(k):
    try:
        for hk, hv in msg.raw_items():
            if str(hk).lower() == k:
                return hv
    except Exception:
        pass
    return ''
def safe_h(k):
    try:
        v = msg[k]
        return sanitize_text(str(v)) if v else ''
    except Exception:
        return sanitize_text(raw_header(k))
emit('发件人: ' + safe_h('from'))
emit('收件人: ' + safe_h('to'))
cc = safe_h('cc')
if cc:
    emit('抄送: ' + cc)
emit('主题: ' + safe_h('subject'))
emit('日期: ' + safe_h('date'))
def normalize_base64(part):
    try:
        payload = part.get_payload()
    except Exception as e:
        raise ValueError('invalid base64 body: ' + detail(e))
    if isinstance(payload, list):
        raise ValueError('invalid base64 body: unexpected multipart payload')
    if not isinstance(payload, str):
        payload = str(payload)
    if any(ord(ch) > 127 for ch in payload):
        raise ValueError('invalid base64 body: non-ASCII characters')
    cleaned = ''.join(ch for ch in payload if ch not in ' \t\r\n\f\v')
    body = cleaned.rstrip('=')
    pad = len(cleaned) - len(body)
    if pad > 2:
        raise ValueError('invalid base64 body: excessive padding')
    alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
    if any(ch not in alphabet for ch in body):
        raise ValueError('invalid base64 body: invalid characters')
    rem = len(body) % 4
    if rem == 1:
        raise ValueError('invalid base64 body: invalid length')
    expected_pad = 0 if rem == 0 else (4 - rem)
    if pad > expected_pad:
        raise ValueError('invalid base64 body: invalid padding')
    try:
        return base64.b64decode(body + '=' * expected_pad, validate=True)
    except Exception:
        raise ValueError('invalid base64 body: invalid padding')
def decode_text_bytes(raw, part):
    errors = []
    charset = ''
    try:
        charset = part.get_param('charset') or ''
    except Exception as e:
        errors.append('charset parameter error: ' + detail(e))
        charset = ''
    charset = str(charset).strip()
    if not charset:
        try:
            return raw.decode('utf-8'), errors
        except UnicodeDecodeError:
            pass
        try:
            text = raw.decode('gb18030')
        except UnicodeDecodeError as e:
            errors.append('missing charset; invalid UTF-8/GB18030 bytes: ' + detail(e))
            return raw.decode('utf-8', errors='replace'), errors
        errors.append('正文未声明编码，已按 GB18030 猜测解码；若原编码并非 GB18030，内容可能有误')
        return text, errors
    try:
        return raw.decode(charset, errors='strict'), errors
    except LookupError:
        errors.append('unknown encoding: ' + charset)
        return raw.decode('utf-8', errors='replace'), errors
    except UnicodeDecodeError as e:
        errors.append(detail(e))
        try:
            return raw.decode(charset, errors='replace'), errors
        except LookupError:
            errors.append('unknown encoding: ' + charset)
            return raw.decode('utf-8', errors='replace'), errors
def decode_body_part(part):
    cte = ''
    try:
        cte_value = part.get('content-transfer-encoding', '')
        cte = str(cte_value).strip().lower() if cte_value else ''
    except Exception:
        cte = ''
    cte_errors = []
    if cte and cte not in ('7bit', '8bit', 'binary', 'base64', 'quoted-printable'):
        cte_errors.append('未处理的传输编码 ' + cte + '，正文按原始负载展示')
    if cte == 'base64':
        raw = normalize_base64(part)
    else:
        raw = part.get_payload(decode=True)
        if raw is None:
            raw = b''
        elif isinstance(raw, str):
            raw = raw.encode('utf-8', 'replace')
    text, errors = decode_text_bytes(raw, part)
    return text, cte_errors + errors
body_errors = []
plain_part = None
plain_text = None
plain_errors = []
try:
    plain_part = msg.get_body(preferencelist=('plain',))
except Exception as e:
    body_errors.append('plain body lookup failed: ' + detail(e))
if plain_part is not None:
    try:
        plain_text, plain_errors = decode_body_part(plain_part)
    except Exception as e:
        plain_text = None
        plain_errors = [detail(e)]
# The html part may replace a broken plain body and clear its diagnostics
# only as a substantive alternative of the same body: a text/html part that
# decodes cleanly, carries visible body text when parsed separately from the
# original markup (ignoring comments, script/style/template bodies, explicit
# and implicit head metadata, and whitespace/formatting-only characters), and
# lives under the same multipart/alternative container as the plain part (or
# is the only body when no plain part exists). A zero-length part, a blank
# part, a markup-only shell like <html><body></body></html>, a body whose
# only "content" is whitespace or invisible formatting characters (<p>&#160;</p>
# nonbreaking space, <p>&#8203;</p> zero-width space, &shy;, bidi marks,
# variation selectors, control chars), a head-metadata-only shell with either
# explicit (<head><title>...) or implicit (<html><title>Notice</title><body>)
# head tags, a decode-failed part, or an unrelated html part (e.g. a footer
# that is a sibling of the alternative inside multipart/mixed) does not
# qualify: the readable plain text stays the body and the extraction is
# reported incomplete (round-16 review P2; round-33 review P2 adds the shell
# and related-root cases; round-39 review P2 adds character-reference decoding
# and explicit head exclusion; round-45 review P2 switches to HTMLParser +
# Unicode format/control filtering so implicit head metadata and invisible
# formatting-only characters cannot mask a readable plain body).
def _strip_invisible(text):
    out = []
    for ch in text:
        cp = ord(ch)
        if ch.isspace():
            continue
        if unicodedata.category(ch) in ('Cc', 'Cf', 'Cs'):
            continue
        if (cp in (0x034F, 0x061C, 0x115F, 0x1160, 0x17B4, 0x17B5, 0x180E,
                   0x3164, 0xFEFF, 0xFFA0)
                or 0x200B <= cp <= 0x200F
                or 0x202A <= cp <= 0x202E
                or 0x2060 <= cp <= 0x206F
                or 0xFE00 <= cp <= 0xFE0F
                or 0xFFF9 <= cp <= 0xFFFB
                or 0xE0100 <= cp <= 0xE01EF
                or 0xE0000 <= cp <= 0xE007F):
            continue
        out.append(ch)
    return ''.join(out)
class _VisibleBodyTextParser(HTMLParser):
    _HEAD_METADATA_VOID = frozenset(('base', 'link', 'meta'))
    _IMPLICIT_HEAD_TAGS = frozenset((
        'html', 'head', 'base', 'link', 'meta', 'title', 'style', 'script',
        'template', 'noscript',
    ))
    _NON_VISIBLE_CONTAINERS = frozenset(('title', 'style', 'script', 'template'))

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self._in_explicit_head = False
        self._seen_body = False
        self._skip_stack = []
        self._chunks = []

    def _enter_body_if_needed(self, tag):
        if tag == 'body':
            self._in_explicit_head = False
            self._seen_body = True
            return
        if not self._seen_body:
            if tag not in self._IMPLICIT_HEAD_TAGS:
                self._in_explicit_head = False
                self._seen_body = True
        elif self._in_explicit_head and tag not in self._IMPLICIT_HEAD_TAGS:
            self._in_explicit_head = False
            self._seen_body = True

    def handle_starttag(self, tag, attrs):
        tag = tag.lower()
        if tag in self._HEAD_METADATA_VOID:
            return
        self._enter_body_if_needed(tag)
        if tag == 'head':
            if not self._seen_body:
                self._in_explicit_head = True
            return
        if tag in self._NON_VISIBLE_CONTAINERS:
            self._skip_stack.append(tag)
            return
        if tag == 'noscript' and not self._seen_body:
            self._skip_stack.append(tag)

    def handle_startendtag(self, tag, attrs):
        tag = tag.lower()
        if tag in self._HEAD_METADATA_VOID or tag in self._NON_VISIBLE_CONTAINERS:
            return
        if tag == 'noscript' and not self._seen_body:
            return
        self._enter_body_if_needed(tag)

    def handle_endtag(self, tag):
        tag = tag.lower()
        if tag == 'head':
            self._in_explicit_head = False
            return
        if tag in self._skip_stack:
            while self._skip_stack:
                if self._skip_stack.pop() == tag:
                    break

    def handle_data(self, data):
        if self._skip_stack or self._in_explicit_head:
            return
        if not self._seen_body:
            if not _strip_invisible(data):
                return
            self._seen_body = True
        self._chunks.append(data)

    def visible_text(self):
        return _strip_invisible(''.join(self._chunks))
def html_visible_text(markup):
    # Check visible body text separately from the original markup (which is
    # emitted untouched when substantive): HTMLParser parses tags before
    # decoding character references so entity-encoded words and entity-encoded
    # angle brackets stay visible while explicit/implicit head metadata,
    # script/style/template/comments, and formatting-only characters such as
    # U+200B (&#8203;) or U+00A0 (&#160;) yield empty text. Fail closed on
    # unexpected parser errors so an empty shell can never clear diagnostics.
    try:
        parser = _VisibleBodyTextParser()
        parser.feed(markup)
        parser.close()
        return parser.visible_text()
    except Exception:
        return ''
parents = {}
def index_parents(part, parent):
    parents[id(part)] = parent
    if part.is_multipart():
        for child in part.iter_parts():
            index_parents(child, part)
try:
    index_parents(msg, None)
except Exception:
    parents = {}
def body_level_parent(part):
    # get_body descends multipart/related to its root part, so a body part
    # at a related root has a DIRECT parent of subtype `related`; climb the
    # related ancestors up to the body-level container. Both sides of the
    # same-body comparison need the climb: when the FIRST alternative
    # branch is a multipart/related whose PLAIN root is broken, the plain
    # part is that related root (round-39 review P2: comparing its direct
    # related parent against the html candidate's alternative parent
    # rejected the clean html alternative and lost the meeting time), and
    # when the readable html body itself is a related root the html side
    # needed the climb (round-33 review P2).
    parent = parents.get(id(part))
    while (parent is not None
           and parent.get_content_subtype().lower() == 'related'):
        parent = parents.get(id(parent))
    return parent
def is_same_body_alternative(html_candidate):
    if plain_part is None:
        return True
    html_parent = body_level_parent(html_candidate)
    plain_parent = body_level_parent(plain_part)
    return (html_parent is not None
            and html_parent is plain_parent
            and html_parent.get_content_subtype().lower() == 'alternative')
content = None
if plain_text is not None and not plain_errors:
    content = plain_text
    body_errors = []
else:
    body_errors.extend(plain_errors)
    html_part = None
    html_text = None
    html_errors = []
    try:
        html_candidate = msg.get_body(preferencelist=('html',))
    except Exception as e:
        body_errors.append('html body lookup failed: ' + detail(e))
        html_candidate = None
    if (html_candidate is not None
            and html_candidate is not plain_part
            and is_same_body_alternative(html_candidate)):
        try:
            html_text, html_errors = decode_body_part(html_candidate)
        except Exception as e:
            html_text = None
            html_errors = [detail(e)]
    if (html_text is not None and not html_errors and html_visible_text(html_text)):
        content = html_text
        body_errors = []
    elif plain_text is not None:
        content = plain_text
        body_errors.extend(html_errors)
    elif html_text is not None:
        content = html_text
        body_errors.extend(html_errors)
    else:
        body_errors.extend(html_errors)
def structural_defects():
    names = []
    def add(part):
        try:
            for d in getattr(part, 'defects', []):
                if isinstance(d, (StartBoundaryNotFoundDefect, MultipartInvariantViolationDefect,
                                  CloseBoundaryNotFoundDefect, FirstHeaderLineIsContinuationDefect)):
                    name = type(d).__name__
                    if name not in names:
                        names.append(name)
        except Exception:
            pass
    add(msg)
    try:
        for part in msg.walk():
            add(part)
    except Exception:
        pass
    return names
def has_non_whitespace_payload(part):
    try:
        payload = part.get_payload()
    except Exception:
        return False
    if isinstance(payload, list):
        return any(has_non_whitespace_payload(child) for child in payload)
    if isinstance(payload, (str, bytes)):
        return bool(payload.strip())
    return False
defects = structural_defects()
if defects and (content is not None or has_non_whitespace_payload(msg)):
    body_errors.append('MIME multipart structure error: ' + ', '.join(defects))
if content is not None:
    try:
        with open(sys.argv[2], 'w', encoding='utf-8', errors='replace') as out:
            out.write(content)
        emit('\n正文:')
    except Exception as e:
        body_errors.append('body write failed: ' + detail(e))
        content = None
atts = []
attachment_errors = []
try:
    for p in msg.iter_attachments():
        try:
            name = p.get_filename()
        except Exception as e:
            attachment_errors.append('attachment filename failed: ' + detail(e))
            continue
        if name:
            clean_name = sanitize_text(name)
            if clean_name:
                atts.append(clean_name)
except Exception as e:
    attachment_errors.append('attachment enumeration failed: ' + detail(e))
if atts:
    try:
        with open(sys.argv[3], 'w', encoding='utf-8', errors='replace') as tail:
            tail.write('\n附件: ' + ', '.join(atts) + '\n')
    except Exception as e:
        attachment_errors.append('attachment list write failed: ' + detail(e))
errors = body_errors + attachment_errors
if errors:
    diagnostics_recorded = False
    try:
        with open(sys.argv[4], 'w', encoding='utf-8', errors='replace') as err_out:
            err_out.write('; '.join(errors))
        diagnostics_recorded = True
    except Exception:
        pass
    if not diagnostics_recorded:
        # argv[4] lives in the same temporary directory as the outputs it
        # reports on: when that directory cannot host new files at all, the
        # body/tail write failures recorded here would vanish and the caller
        # would see headers with no error file — certifying a headers-only
        # mail complete. The exit code is the independent channel that still
        # works when every file creation fails.
        sys.stderr.write('parse diagnostics could not be recorded: '
                         + '; '.join(errors) + '\n')
        sys.exit(3)
"#;

/// 用 python 标准库 email 模块把 .eml 解析成可读文本（收发件人/主题/日期/正文/
/// attachment names), returning `(markdown, body parse failure detail)`. The
/// script takes the mail path from argv[1], the body output path from argv[2],
/// the attachments section output path from argv[3], and the body error detail
/// output path from argv[4]; body prefers plain text. HTML may replace a
/// broken plain body and clear its diagnostics only as a substantive
/// alternative of the same body — decoded cleanly, carrying visible body text
/// when parsed separately from the original markup (ignoring whitespace and
/// invisible formatting-only characters such as `&#160;` and `&#8203;`, plus
/// explicit and implicit head metadata like `<html><title>Notice</title><body>`,
/// while keeping entity-encoded words substantive) — and under the same
/// multipart/alternative container, where a
/// multipart/related ancestor is climbed through on BOTH the html and the
/// plain side to match how `get_body` descends to the related root
/// (round-16 review P2; round-33 review P2; round-39 review P2; round-45
/// review P2).
/// The body is written to a separate file (it can grow to 50 MiB of input,
/// beyond the 4 MiB capture cap); the attachments section also goes through a
/// file rather than stdout so the Rust side can assemble in the original
/// "headers → body → attachments" order — appending the body directly after
/// stdout would put the attachment list before the body (Jensen P3 review).
/// A body decode failure does not block returning headers and the attachment
/// list, but the detail must be propagated explicitly via argv[4] so callers
/// can mark warning and extraction_incomplete. argv[4] shares the failure
/// domain with the outputs it reports on, so when the script cannot record
/// its diagnostics there it exits with code 3 and a stderr detail instead —
/// the [`run_eml_script_with_output_paths`] error branch then fails the whole
/// parse rather than letting a headers-only mail pass as complete.
fn parse_eml_via_python(path: &Path) -> Result<(String, Option<String>), String> {
    let body_dir = tempfile::tempdir().map_err(|e| format!("创建临时目录失败: {e}"))?;
    let body_path = body_dir.path().join("body.txt");
    let tail_path = body_dir.path().join("tail.txt");
    let body_error_path = body_dir.path().join("body_error.txt");
    run_eml_script_with_output_paths(path, &body_path, &tail_path, &body_error_path)
}

/// Same invocation as [`parse_eml_via_python`] but with caller-provided
/// argv[2..4] output paths: production wraps all three in one fresh tempdir,
/// while the body-write-failure test points argv[2] into a read-only
/// directory and keeps argv[3]/argv[4] writable to exercise the real OSError
/// propagation through the argv[4] channel, and the double-failure test puts
/// argv[2]/argv[4] under a regular-file path component to exercise the
/// exit-code channel when every file creation fails.
fn run_eml_script_with_output_paths(
    path: &Path,
    body_path: &Path,
    tail_path: &Path,
    body_error_path: &Path,
) -> Result<(String, Option<String>), String> {
    let program = crate::platform::paths::python_command();
    // 本地纯解析脚本，正常毫秒级返回；卡死（损坏的 .eml、杀软占用）按超时
    // kill-tree，避免上传永久转圈。
    // 正文可随输入涨到 50 MiB 上限量级，超出 4 MiB 捕获上限，单独落盘回读
    // （32 MiB 上限，同 pdftotext/pandoc），不走 stdout。
    let mut command = crate::platform::process::HiddenCommand::new(&program);
    configure_python_utf8_env(&mut command);
    command
        .arg("-c")
        .arg(EML_PARSE_SCRIPT)
        .arg(path)
        .arg(body_path)
        .arg(tail_path)
        .arg(body_error_path);
    let out = crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    )
    .map_err(|e| {
        format!(
            "Python 调用失败({}): {}",
            program_label(&program),
            summarize_stderr_detail(&e)
        )
    })?;
    if out.status.success() {
        Ok(assemble_eml_output(
            &out.stdout,
            body_path,
            tail_path,
            body_error_path,
        ))
    } else {
        Err(format!(
            "邮件解析失败: {}",
            summarize_stderr_detail(&String::from_utf8_lossy(&out.stderr))
        ))
    }
}

/// Force UTF-8 child stdio so printing Chinese header labels (or decoding body
/// text with replacement characters) cannot fail under a legacy Windows ANSI
/// code page. The script also writes bytes through `sys.stdout.buffer`.
fn configure_python_utf8_env(command: &mut std::process::Command) {
    command.env("PYTHONIOENCODING", "utf-8");
    command.env("PYTHONUTF8", "1");
}

/// Basename of a resolved interpreter path for model-facing error text, even
/// when the platform path contains spaces (common under "Program Files").
fn program_label(program: &str) -> String {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_string()
}

/// Assemble stdout headers, body file, attachment tail, and body-error detail in
/// the original "headers → body → attachments" order. A body read failure
/// (notably the 32 MiB read-back cap for a 32–50 MiB `.eml`) must not discard
/// already-extracted headers/attachments: drop the stray body label, keep the
/// tail, and report the failure so the caller marks `extraction_incomplete`.
fn assemble_eml_output(
    stdout: &[u8],
    body_path: &Path,
    tail_path: &Path,
    body_error_path: &Path,
) -> (String, Option<String>) {
    assemble_eml_output_with(
        stdout,
        body_path,
        tail_path,
        body_error_path,
        read_capped_text,
    )
}

fn assemble_eml_output_with(
    stdout: &[u8],
    body_path: &Path,
    tail_path: &Path,
    body_error_path: &Path,
    read_text: impl Fn(&Path) -> Result<String, String>,
) -> (String, Option<String>) {
    let mut markdown = String::from_utf8_lossy(stdout).trim_end().to_string();
    let mut details: Vec<String> = Vec::new();
    // The script writes the body file, prints the body label, then appends the
    // tail; on body decode failure argv[2] is absent and argv[4] records why.
    if body_path.exists() {
        match read_text(body_path) {
            Ok(body) => {
                markdown.push('\n');
                markdown.push_str(&body);
            }
            Err(e) => {
                if let Some(stripped) = markdown
                    .strip_suffix("\n正文:")
                    .map(|value| value.to_string())
                {
                    markdown = stripped.trim_end().to_string();
                }
                details.push(format!("正文读回失败，已省略正文: {e}"));
            }
        }
    }
    if tail_path.exists() {
        match read_text(tail_path) {
            Ok(tail) => {
                markdown.push('\n');
                markdown.push_str(&tail);
            }
            Err(e) => details.push(format!("附件列表读回失败: {e}")),
        }
    }
    if body_error_path.exists() {
        match read_text(body_error_path) {
            Ok(raw) => {
                let trimmed = raw.trim();
                details.push(if trimmed.is_empty() {
                    "未知解析错误".to_string()
                } else {
                    // Python OSError details embed absolute temp paths (on
                    // Windows %TEMP% discloses the username), and the charset
                    // echo in `unknown encoding: {charset}` is attacker-
                    // controlled via RFC2231 percent-decoding: redact paths
                    // first, then fold control/invisible characters so no raw
                    // newline/ESC/bidi sequence reaches model-facing warnings.
                    sanitize_warning_detail(&redact_absolute_paths(trimmed))
                        .chars()
                        .take(500)
                        .collect()
                });
            }
            Err(e) => details.push(format!("错误详情读回失败: {e}")),
        }
    }
    let body_error = if details.is_empty() {
        None
    } else {
        Some(details.join("; ").chars().take(500).collect())
    };
    (markdown.trim_end().to_string(), body_error)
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
    redact_absolute_paths(summary).chars().take(500).collect()
}

/// Replace absolute path tokens with their basename so model-facing error
/// summaries do not disclose local directory layouts.
fn redact_absolute_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for chunk in text.split_inclusive(|ch: char| ch.is_whitespace()) {
        let token_end = chunk
            .char_indices()
            .rev()
            .find(|(_, ch)| !ch.is_whitespace())
            .map(|(idx, ch)| idx + ch.len_utf8())
            .unwrap_or(0);
        out.push_str(&redact_path_token(&chunk[..token_end]));
        out.push_str(&chunk[token_end..]);
    }
    out
}

/// Fold control and invisible-format characters in argv[4] warning details to
/// spaces (the invisible-format roster is the shared
/// `super::is_invisible_format_char` policy, also used by the archive
/// sanitizer). Newlines are folded too: details are joined into a single
/// warning line and must not be able to open new prompt lines, so the C0
/// exception set is empty here.
fn sanitize_warning_detail(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() || is_invisible_format_char(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn redact_path_token(token: &str) -> String {
    let mut start = 0;
    for (idx, ch) in token.char_indices() {
        if matches!(ch, '"' | '\'' | '(' | '[' | '{' | '<' | '=' | '`') {
            start = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let rest = &token[start..];
    let is_drive = {
        let mut chars = rest.chars();
        matches!(
            (chars.next(), chars.next(), chars.next()),
            (Some(drive), Some(':'), Some(sep))
                if drive.is_ascii_alphabetic() && (sep == '\\' || sep == '/')
        )
    };
    let starts_absolute = rest.starts_with('/') || rest.starts_with("\\\\") || is_drive;
    if !starts_absolute {
        return token.to_string();
    }
    let mut end = token.len();
    for (idx, ch) in rest.char_indices() {
        if matches!(
            ch,
            '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '>' | '<' | '`'
        ) {
            end = start + idx;
            break;
        }
        if ch == ':' && !(is_drive && idx == 1) {
            end = start + idx;
            break;
        }
    }
    let path = &token[start..end];
    let basename = path
        .rsplit(|c| c == '/' || c == '\\')
        .find(|part| !part.is_empty())
        .unwrap_or("<path>");
    format!("{}{}{}", &token[..start], basename, &token[end..])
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
    fn stderr_summary_redacts_absolute_paths_and_keeps_cap() {
        let unix = summarize_stderr_detail(
            "Traceback (most recent call last):\n  File \"/home/alice/app.py\", line 2\nValueError: cannot read /home/alice/private/body.txt",
        );
        assert_eq!(unix, "ValueError: cannot read body.txt");

        let quoted = summarize_stderr_detail("Error reading \"/tmp/private/data.json\", retry");
        assert!(quoted.contains("data.json"), "{quoted}");
        assert!(!quoted.contains("/tmp/private"), "{quoted}");

        let windows = summarize_stderr_detail(
            "OSError: [Errno 2] No such file: C:\\Users\\alice\\secret\\mail.eml",
        );
        assert!(windows.contains("mail.eml"), "{windows}");
        assert!(!windows.contains("C:\\Users"), "{windows}");

        let long_path = format!(
            "Err {} {}",
            "/very/long/secret/path".repeat(80),
            "x".repeat(700)
        );
        let redacted = summarize_stderr_detail(&long_path);
        assert_eq!(redacted.chars().count(), 500);
        assert!(!redacted.contains("/very"), "{redacted}");
    }

    #[test]
    fn python_email_invocation_forces_utf8_stdout_env() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let program = crate::platform::paths::python_command();
        let mut command = crate::platform::process::HiddenCommand::new(&program);
        // Simulate a legacy Windows code page; the helper must override it.
        command.env("PYTHONIOENCODING", "ascii");
        command.env("PYTHONUTF8", "0");
        configure_python_utf8_env(&mut command);
        command
            .arg("-c")
            .arg("import sys; sys.stdout.write('发件人: 测试\\n')");
        let out = command.output().expect("run python");
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).expect("stdout must be utf-8");
        assert_eq!(stdout.trim_end(), "发件人: 测试");
    }

    #[test]
    fn eml_body_read_cap_failure_keeps_headers_and_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let body_path = dir.path().join("body.txt");
        let tail_path = dir.path().join("tail.txt");
        let missing_error_path = dir.path().join("body_error.txt");
        std::fs::write(&body_path, "oversized body placeholder").unwrap();
        std::fs::write(&tail_path, "\n附件: report.pdf\n").unwrap();
        let stdout = "发件人: alice@example.com\n主题: Huge EML\n\n正文:\n".as_bytes();
        let (markdown, error) = assemble_eml_output_with(
            stdout,
            &body_path,
            &tail_path,
            &missing_error_path,
            |path| {
                if path == body_path.as_path() {
                    Err("抽取文本超过 32 MB 读回上限".to_string())
                } else {
                    read_capped_text(path)
                }
            },
        );
        let error = error.expect("body read cap failure must surface a warning");
        assert!(error.contains("正文读回失败"), "{error}");
        assert!(error.contains("读回上限"), "{error}");
        assert!(markdown.contains("发件人: alice@example.com"), "{markdown}");
        assert!(markdown.contains("主题: Huge EML"), "{markdown}");
        assert!(markdown.contains("附件: report.pdf"), "{markdown}");
        assert!(!markdown.contains("正文:"), "{markdown}");
    }

    #[test]
    fn eml_overflow_date_header_preserves_body_without_warning() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Overflow Date\r\nDate: Mon, 27 May 2026 10:00:00 +99999999999999999999999\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBODY_SURVIVES_OVERFLOW_DATE\r\n";
        let result = ingest_eml_for_test(raw, "overflow-date.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("body must survive overflow Date");
        assert!(
            markdown.contains("BODY_SURVIVES_OVERFLOW_DATE"),
            "{markdown}"
        );
        assert!(
            markdown.contains("Mon, 27 May 2026 10:00:00 +99999999999999999999999"),
            "raw header fallback must be present: {markdown}"
        );
    }

    #[test]
    fn eml_invalid_header_byte_and_surrogate_fallback_do_not_crash() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = b"From: alice@example.com\r\nSubject: hi \xff there\r\nDate: Mon, 27 May 2026 10:00:00 +99999999999999999999999 \xff\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBODY_SURVIVES_INVALID_HEADER\r\n";
        let result = ingest_eml_for_test(raw, "bad-header-byte.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result
            .markdown
            .expect("invalid header bytes must not discard body");
        assert!(
            markdown.contains("BODY_SURVIVES_INVALID_HEADER"),
            "{markdown}"
        );
        assert!(markdown.contains("hi \u{FFFD} there"), "{markdown}");
        assert!(
            markdown.contains("Mon, 27 May 2026 10:00:00 +99999999999999999999999 \u{FFFD}"),
            "{markdown}"
        );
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
    fn eml_body_charset_decode_failure_keeps_lossy_body_with_warning() {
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
        let warning = result.warning.expect("未知字符集必须产生 warning");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("unknown encoding"), "{warning}");
        let markdown = result.markdown.expect("正文损失字节后仍需保留");
        assert!(
            markdown.contains("Body Decode Failure Subject"),
            "{markdown}"
        );
        assert!(markdown.contains("alice@example.com"), "{markdown}");
        assert!(markdown.contains("note.txt"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(markdown.contains("FAILED_BODY_MARKER_987"), "{markdown}");
    }

    #[test]
    fn eml_blank_html_alternative_cannot_mask_broken_plain_body() {
        // Round-16 review P2: a zero-length html alternative decodes cleanly
        // ("", no errors), so the old selection handed it the body slot and
        // cleared the plain part's decode errors — the output was headers
        // only, certified complete. The readable replacement-decoded plain
        // text must stay the body and the mail must be reported incomplete.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Blank HTML Alternative\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN_FRAGMENT_123\r\n",
            "--IN\r\n",
            "Content-Type: text/html\r\n\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "blank-html-alternative.eml");
        assert!(
            result.extraction_incomplete,
            "a blank alternative must not clear the plain decode errors: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Blank HTML Alternative"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("PLAIN_FRAGMENT_123"),
            "the readable plain text must stay the body: {markdown}"
        );
    }

    #[test]
    fn eml_empty_html_shell_cannot_mask_broken_plain_body() {
        // Round-33 review P2: an html alternative holding only
        // `<html><body></body></html>` decodes cleanly and is non-blank
        // (strip() sees tag markup), so the shell replaced the broken plain
        // part and cleared its decode errors — the output was headers plus
        // markup only, certified complete. Substantive body content (visible
        // text after tags are stripped) is required before the readable
        // plain fragment and its diagnostics may be discarded.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Empty HTML Shell\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN_FRAGMENT_123\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<html><body></body></html>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "shell-html-alternative.eml");
        assert!(
            result.extraction_incomplete,
            "a markup-only html shell must not clear the plain decode errors: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Empty HTML Shell"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("PLAIN_FRAGMENT_123"),
            "the readable plain text must stay the body: {markdown}"
        );
        assert!(
            !markdown.contains("<body></body>"),
            "the empty html shell must not be promoted to the body: {markdown}"
        );
    }

    #[test]
    fn eml_numeric_entity_shell_cannot_mask_broken_plain_body() {
        // Round-39 review P2: `<p>&#160;</p>` renders a nonbreaking space,
        // but the old substantive-body check only replaced the NAMED
        // entities, so the literal 7-character reference counted as content
        // and the visually empty html alternative replaced the readable
        // (replacement-decoded) plain part and cleared its decode
        // diagnostic. Character references must be decoded before the
        // substantive test: the plain text stays the body and the
        // extraction stays incomplete.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Numeric Nbsp Shell\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN_FRAGMENT_123\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<p>&#160;</p>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "numeric-entity-shell.eml");
        assert!(
            result.extraction_incomplete,
            "a numeric-nbsp html shell must not clear the plain decode errors: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("unknown encoding"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Numeric Nbsp Shell"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("PLAIN_FRAGMENT_123"),
            "the readable plain text must stay the body: {markdown}"
        );
        assert!(
            !markdown.contains("&#160;"),
            "the whitespace-only html shell must not be promoted to the body: {markdown}"
        );
    }

    #[test]
    fn eml_head_metadata_shell_cannot_mask_broken_plain_body() {
        // Round-39 review P2: `<title>` lives in `<head>` and is not
        // rendered as body text, so a shell carrying only head metadata
        // must not replace the broken plain part either.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Head Metadata Shell\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN_FRAGMENT_123\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<html><head><title>Newsletter</title></head><body></body></html>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "head-metadata-shell.eml");
        assert!(
            result.extraction_incomplete,
            "a head-metadata-only shell must not clear the plain decode errors: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(
            markdown.contains("PLAIN_FRAGMENT_123"),
            "the readable plain text must stay the body: {markdown}"
        );
        assert!(
            !markdown.contains("Newsletter"),
            "head metadata must not be promoted to the body: {markdown}"
        );
    }

    #[test]
    fn eml_zero_width_space_html_shell_cannot_mask_broken_plain_body() {
        // Round-45 review P2: `<p>&#8203;</p>` decodes to U+200B ZERO WIDTH
        // SPACE, which survives Python's `str.strip()`. A formatting-only HTML
        // shell must not replace the readable plain body ("Report") or clear
        // its unknown-charset decode diagnostic.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Zero Width Space Shell\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "Report\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<p>&#8203;</p>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "zwsp-html-shell.eml");
        assert!(
            result.extraction_incomplete,
            "a zero-width-space html shell must not clear the plain decode errors: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("unknown encoding"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Zero Width Space Shell"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("Report"),
            "the readable plain body (Report) must survive: {markdown}"
        );
        assert!(
            !markdown.contains("&#8203;"),
            "the formatting-only html shell must not replace Report: {markdown}"
        );
    }

    #[test]
    fn eml_implicit_head_html_shell_cannot_mask_broken_plain_body() {
        // Round-45 review P2: HTML allows an implicit `<head>` without explicit
        // `<head>...</head>` tags. `<title>Notice</title>` before `<body>` is
        // still head metadata, not visible body text, so an empty body with an
        // implicit head must not replace Report or clear its diagnostic.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Implicit Head Shell\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "Report\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<html><title>Notice</title><body></body></html>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "implicit-head-shell.eml");
        assert!(
            result.extraction_incomplete,
            "an implicit-head empty-body html shell must not clear plain decode errors: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("unknown encoding"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Implicit Head Shell"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("Report"),
            "the readable plain body (Report) must survive: {markdown}"
        );
        assert!(
            !markdown.contains("Notice"),
            "implicit-head title metadata must not replace Report: {markdown}"
        );
    }

    #[test]
    fn eml_entity_encoded_words_and_tags_positive_control_clears_errors() {
        // Positive control for the round-45 P2 fix: checking visible body text
        // separately from the original markup ignores formatting-only content
        // while still recognizing entity-encoded words (including entity-encoded
        // angle brackets so tag stripping never runs after entity decoding) and
        // delivers the original HTML markup untouched.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Entity Encoded Words\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PlainFallback\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<html><title>Report Mail</title><body><p>&#82;&#101;&#112;&#111;&#114;&#116; &amp; &lt;b&gt;Q1&lt;/b&gt;</p></body></html>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "entity-encoded-words.eml");
        assert!(
            !result.extraction_incomplete,
            "entity-encoded words are substantive visible body text: {result:?}"
        );
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("html alternative body");
        assert!(
            markdown.contains("&#82;&#101;&#112;&#111;&#114;&#116; &amp; &lt;b&gt;Q1&lt;/b&gt;"),
            "the original entity-encoded HTML markup must reach the body intact: {markdown}"
        );
        assert!(
            !markdown.contains("PlainFallback"),
            "substantive HTML alternative must replace the broken plain part: {markdown}"
        );
    }

    #[test]
    fn eml_entity_encoded_substantive_html_still_clears_errors() {
        // Positive control for the round-39 fix: character references that
        // decode to real body text (PROBE) make the html alternative
        // substantive, so the legitimate fallback still clears the broken
        // plain part's diagnostics.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Entity Encoded Body\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<p>&#80;&#82;&#79;&#66;&#69;</p>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "entity-encoded-body.eml");
        assert!(
            !result.extraction_incomplete,
            "entity-encoded substantive text is a real alternative: {result:?}"
        );
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("html alternative body");
        assert!(
            markdown.contains("&#80;&#82;&#79;&#66;&#69;"),
            // The delivered body is the html markup (only the substantive
            // check decodes references), so the references must survive:
            // their presence proves the alternative replaced the broken
            // plain part.
            "the entity-encoded alternative must reach the body: {markdown}"
        );
    }

    #[test]
    fn eml_related_root_html_alternative_still_falls_back_to_clean_html_body() {
        // Round-33 review P2: put the readable html body at the root of a
        // multipart/related (inline image sibling), as the second
        // multipart/alternative branch. Python's get_body descends through
        // the related container and still finds the html part, but the
        // direct-parent same-alternative check rejected the candidate before
        // decoding — the mail reported only replacement characters and a
        // warning, losing the working fallback from 14521d7d. The related
        // root must be recognized within the same alternative while the
        // unrelated mixed-footer rejection stays.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let mut raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Related Root Body\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"OUT\"\r\n\r\n",
            "--OUT\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
        )
        .as_bytes()
        .to_vec();
        raw.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
        raw.extend_from_slice(concat!(
            "\r\n--IN\r\n",
            "Content-Type: multipart/related; boundary=\"REL\"\r\n\r\n",
            "--REL\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<p>RELATED_ROOT_BODY_999</p>\r\n",
            "--REL\r\n",
            "Content-Type: image/png\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "Content-Disposition: inline; filename=\"logo.png\"\r\n\r\n",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAyKCOQQAAAABJRU5ErkJggg==\r\n",
            "--REL--\r\n",
            "--IN--\r\n",
            "--OUT--\r\n",
        )
        .as_bytes());
        let result = ingest_eml_for_test(&raw, "related-root.eml");
        assert!(
            !result.extraction_incomplete,
            "the related-root html body is a same-body alternative: {result:?}"
        );
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("related-root html body");
        assert!(
            markdown.contains("RELATED_ROOT_BODY_999"),
            "the readable html body at the related root must be decoded: {markdown}"
        );
    }

    #[test]
    fn eml_related_plain_root_alternative_falls_back_to_clean_html_body() {
        // Round-39 review P2: the FIRST alternative branch is a
        // multipart/related whose PLAIN root is broken (invalid UTF-8) plus
        // an inline calendar sibling; the SECOND branch is clean html
        // carrying the meeting time. `get_body` descends the related
        // container for the plain side too, but the same-body comparison
        // climbed related parents only for the html candidate — the plain
        // side compared its DIRECT related parent against the html side's
        // alternative parent, the comparison rejected the clean
        // alternative, and the meeting time was lost. The body-level
        // parent must be resolved on BOTH sides while the unrelated
        // mixed-footer rejection stays.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let mut raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Related Plain Root\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: multipart/related; boundary=\"REL\"\r\n\r\n",
            "--REL\r\n",
            "Content-Type: text/plain\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
        )
        .as_bytes()
        .to_vec();
        raw.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
        raw.extend_from_slice(
            concat!(
                "\r\n--REL\r\n",
                "Content-Type: text/calendar; method=REQUEST\r\n",
                "Content-Disposition: inline; filename=\"invite.ics\"\r\n\r\n",
                "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
                "--REL--\r\n",
                "--IN\r\n",
                "Content-Type: text/html; charset=utf-8\r\n\r\n",
                "<p>MEETING_TIME_42 at 3pm</p>\r\n",
                "--IN--\r\n",
            )
            .as_bytes(),
        );
        let result = ingest_eml_for_test(&raw, "related-plain-root.eml");
        assert!(
            !result.extraction_incomplete,
            "the clean html alternative of a broken related plain root is a same-body alternative: {result:?}"
        );
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("clean html alternative body");
        assert!(
            markdown.contains("MEETING_TIME_42"),
            "the meeting time must not be lost: {markdown}"
        );
    }

    #[test]
    fn eml_unrelated_html_footer_cannot_replace_readable_body() {
        // Round-16 review P2: with the plain part inside
        // multipart/alternative and an html footer as a sibling of that
        // alternative inside multipart/mixed, `get_body(html)` found the
        // footer and its clean decode replaced the usable plain fragment and
        // cleared every error — the output was headers plus the footer,
        // certified complete. The footer is not an alternative of the same
        // body: keep the plain text and report incomplete extraction.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Unrelated HTML Footer\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"OUT\"\r\n\r\n",
            "--OUT\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN_BODY_777\r\n",
            "--IN--\r\n",
            "--OUT\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<p>UNRELATED_FOOTER_888</p>\r\n",
            "--OUT--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "footer-mixed.eml");
        assert!(
            result.extraction_incomplete,
            "an unrelated footer must not replace the plain body: {result:?}"
        );
        let warning = result.warning.expect("the broken plain body must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Unrelated HTML Footer"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("PLAIN_BODY_777"),
            "the readable plain text must stay the body: {markdown}"
        );
        assert!(
            !markdown.contains("UNRELATED_FOOTER_888"),
            "the mixed-container footer must not be promoted to the body: {markdown}"
        );
    }

    #[test]
    fn eml_substantive_same_body_html_alternative_still_clears_errors() {
        // The legitimate fallback stays: a substantive (non-blank, cleanly
        // decoded) html alternative under the same multipart/alternative
        // container replaces the broken plain part and clears its
        // diagnostics.
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Substantive Alternative\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n",
            "--IN\r\n",
            "Content-Type: text/plain; charset=x-nonexistent-charset-123\r\n",
            "Content-Transfer-Encoding: 8bit\r\n\r\n",
            "PLAIN\r\n",
            "--IN\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<p>REAL_HTML_BODY_555</p>\r\n",
            "--IN--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "substantive-alternative.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("html alternative body");
        assert!(markdown.contains("REAL_HTML_BODY_555"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
    }

    #[test]
    fn eml_invalid_utf8_body_keeps_lossy_body_with_warning() {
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
        let markdown = result.markdown.expect("headers and lossy body survive");
        assert!(markdown.contains("Bad UTF8 Body"), "{markdown}");
        assert!(markdown.contains("note.txt"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(markdown.contains('\u{FFFD}'), "{markdown}");
        assert!(markdown.contains('('), "{markdown}");
    }

    #[test]
    fn eml_recoverable_base64_decodes_complete() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        for (name, payload) in [
            ("base64-no-padding.eml", "aGVsbG8"),
            ("base64-whitespace.eml", "aGVs bG8="),
        ] {
            let raw = format!(
                "From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Recoverable Base64 Body\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{payload}\r\n"
            );
            let result = ingest_eml_for_test(raw.as_bytes(), name);
            assert!(
                !result.extraction_incomplete,
                "{name}: recoverable base64 must be complete: {result:?}"
            );
            assert_eq!(result.warning, None, "{name}: {result:?}");
            let markdown = result.markdown.expect("recovered body");
            assert!(markdown.contains("正文:"), "{name}: {markdown}");
            assert!(markdown.contains("hello"), "{name}: {markdown}");
        }
    }

    #[test]
    fn eml_truly_invalid_base64_flags_incomplete_and_keeps_headers() {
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
            "!!!not-base64!!!\r\n",
        );

        let result = ingest_eml_for_test(raw.as_bytes(), "bad-base64.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("invalid base64 must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("invalid base64 body"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Bad Base64 Body"), "{markdown}");
        assert!(!markdown.contains("正文:"), "{markdown}");
    }

    #[test]
    fn eml_charsetless_utf8_decodes_complete_and_gb18030_guess_is_flagged_incomplete() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let utf8 = "From: alice@example.com\r\nSubject: No Charset UTF8\r\nContent-Type: text/plain\r\n\r\n无字符集 UTF-8 正文\r\n";
        let result = ingest_eml_for_test(utf8.as_bytes(), "no-charset-utf8.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("charsetless utf-8 body");
        assert!(markdown.contains("无字符集 UTF-8 正文"), "{markdown}");

        // GB18030 bytes for "无字符集 GB18030 正文" (strict UTF-8 rejects them).
        // Strict GB18030 success is only a guess: keep the decoded body but
        // flag extraction_incomplete with the guessed-decode warning.
        let mut gbk = b"From: alice@example.com\r\nSubject: No Charset GB\r\nContent-Type: text/plain\r\n\r\n".to_vec();
        gbk.extend_from_slice(&[
            206, 222, 215, 214, 183, 251, 188, 175, 32, 71, 66, 49, 56, 48, 51, 48, 32, 213, 253,
            206, 196,
        ]);
        gbk.extend_from_slice(b"\r\n");
        let result = ingest_eml_for_test(&gbk, "no-charset-gb.eml");
        assert!(
            result.extraction_incomplete,
            "charsetless GB18030 guess must be marked incomplete: {result:?}"
        );
        let warning = result.warning.expect("guessed decode must warn");
        assert!(warning.contains("已按 GB18030 猜测解码"), "{warning}");
        let markdown = result.markdown.expect("charsetless gb18030 body kept");
        assert!(markdown.contains("无字符集 GB18030 正文"), "{markdown}");
    }

    #[test]
    fn eml_malformed_part_header_does_not_abort_parse() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Truncated Part Header\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n",
            "--b\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n\r\n",
            "HELLO_BODY_SURVIVES_TRUNCATED_PART\r\n",
            "--b\r\n",
            "Content-Type: text/plain\r\n",
            "Content-Disposition: inline; filename*\r\n\r\n",
            "unused sibling\r\n",
            "--b--\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "truncated-part.eml");
        let warning = result.warning.clone().unwrap_or_default();
        assert!(!warning.contains("Traceback"), "{warning}");
        assert!(!warning.contains("html body lookup"), "{warning}");
        assert!(
            warning.contains("attachment enumeration failed"),
            "{warning}"
        );
        assert!(result.extraction_incomplete, "{result:?}");
        let markdown = result
            .markdown
            .expect("malformed sibling part header must not discard clean body");
        assert!(markdown.contains("Truncated Part Header"), "{markdown}");
        assert!(
            markdown.contains("HELLO_BODY_SURVIVES_TRUNCATED_PART"),
            "{markdown}"
        );
    }

    #[test]
    fn eml_multipart_missing_boundary_flags_body_failure() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Missing Boundary\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\nBODY_WITHOUT_BOUNDARY_MARKERS\r\n";
        let result = ingest_eml_for_test(raw, "missing-boundary.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("missing boundary must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("StartBoundaryNotFoundDefect"), "{warning}");
        let markdown = result.markdown.expect("headers survive");
        assert!(markdown.contains("Missing Boundary"), "{markdown}");
        assert!(markdown.contains("alice@example.com"), "{markdown}");
        assert!(!markdown.contains("正文:"), "{markdown}");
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

    #[test]
    fn eml_truncated_close_boundary_flags_incomplete_and_keeps_body() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        // Second part cut at EOF without the closing "--b--" marker: headers,
        // the first part's body, and the attachment name must all survive
        // while CloseBoundaryNotFoundDefect marks the extraction incomplete.
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Truncated Close Boundary\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n",
            "--b\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n\r\n",
            "TRUNCATED_BODY_MARKER\r\n",
            "--b\r\n",
            "Content-Type: text/plain; name=\"note.txt\"\r\n",
            "Content-Disposition: attachment; filename=\"note.txt\"\r\n\r\n",
            "attachment\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "truncated-close.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("truncated close boundary must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(
            warning.contains("MIME multipart structure error"),
            "{warning}"
        );
        assert!(warning.contains("CloseBoundaryNotFoundDefect"), "{warning}");
        let markdown = result.markdown.expect("body must survive the truncation");
        assert!(markdown.contains("Truncated Close Boundary"), "{markdown}");
        assert!(markdown.contains("alice@example.com"), "{markdown}");
        assert!(markdown.contains("note.txt"), "{markdown}");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(markdown.contains("TRUNCATED_BODY_MARKER"), "{markdown}");
    }

    #[test]
    fn eml_unknown_transfer_encoding_flags_incomplete_and_shows_raw_payload() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = concat!(
            "From: alice@example.com\r\n",
            "To: bob@example.com\r\n",
            "Subject: Unknown Transfer Encoding\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Transfer-Encoding: uuencode-xx\r\n\r\n",
            "RAW_PAYLOAD_UNDECODED_MARKER\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "unknown-cte.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("unknown transfer encoding must warn");
        assert!(warning.contains("邮件正文解析失败"), "{warning}");
        assert!(warning.contains("未处理的传输编码"), "{warning}");
        assert!(warning.contains("uuencode-xx"), "{warning}");
        let markdown = result.markdown.expect("raw payload must be kept as body");
        assert!(markdown.contains("正文:"), "{markdown}");
        assert!(
            markdown.contains("RAW_PAYLOAD_UNDECODED_MARKER"),
            "{markdown}"
        );
    }

    #[test]
    fn eml_warning_details_strip_control_and_invisible_chars() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        // RFC2231 percent-decoded charset echo: %0A → newline, %1B → ESC,
        // %E2%80%AE → U+202E. The `unknown encoding` detail embeds the raw
        // value; the model-facing warning must carry none of these chars.
        let raw = concat!(
            "From: alice@example.com\r\n",
            "Subject: RFC2231 Charset Injection\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: text/plain; charset*=''x%0A%1B[31mFORGED%E2%80%AE\r\n\r\n",
            "RFC2231_BODY_MARKER\r\n",
        );
        let result = ingest_eml_for_test(raw.as_bytes(), "rfc2231-charset.eml");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("unknown charset must warn");
        assert!(warning.contains("unknown encoding"), "{warning}");
        assert!(
            !warning.contains('\u{1b}'),
            "ESC must be stripped from the warning: {warning:?}"
        );
        assert!(
            !warning.contains('\n'),
            "newline must be folded in the warning: {warning:?}"
        );
        assert!(
            !warning.contains('\u{202e}'),
            "bidi override must be stripped from the warning: {warning:?}"
        );
        let markdown = result.markdown.expect("body survives unknown charset");
        assert!(markdown.contains("RFC2231_BODY_MARKER"), "{markdown}");
    }

    #[test]
    fn eml_header_bidi_and_zero_width_chars_are_sanitized() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let raw = "From: alice@example.com\r\nTo: bob@example.com\r\nSubject: bidi\u{202E}zesu\u{200B}zero\u{FEFF}end\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBIDI_HEADER_BODY\r\n";
        let result = ingest_eml_for_test(raw.as_bytes(), "bidi-header.eml");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("body must survive header sanitize");
        assert!(markdown.contains("BIDI_HEADER_BODY"), "{markdown}");
        assert!(markdown.contains("bidi zesu zero end"), "{markdown}");
        assert!(!markdown.contains('\u{202e}'), "{markdown}");
        assert!(!markdown.contains('\u{200b}'), "{markdown}");
        assert!(!markdown.contains('\u{feff}'), "{markdown}");
    }

    #[test]
    #[cfg(unix)]
    fn eml_body_error_details_are_path_redacted() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // argv[3]/argv[4] stay writable in `dir`; argv[2] points into a
        // read-only subdirectory so the real body write fails with an OSError
        // that embeds the absolute temp path (root probe per test_support).
        let ro = dir.path().join("ro");
        std::fs::create_dir_all(&ro).unwrap();
        if !crate::platform::test_support::dir_read_only_or_skip(
            &ro,
            "eml_body_error_details_are_path_redacted",
        ) {
            return;
        }
        let eml = dir.path().join("ro-body.eml");
        std::fs::write(
            &eml,
            concat!(
                "From: alice@example.com\r\n",
                "Subject: Body Write Failure\r\n",
                "Content-Type: text/plain; charset=utf-8\r\n\r\n",
                "BODY_WRITE_FAILURE_MARKER\r\n",
            ),
        )
        .unwrap();
        let parsed = run_eml_script_with_output_paths(
            &eml,
            &ro.join("body.txt"),
            &dir.path().join("tail.txt"),
            &dir.path().join("body_error.txt"),
        );
        // Restore write permission so the tempdir cleanup can remove `ro`.
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755));
        }
        let (markdown, body_error) = parsed.unwrap();
        let warning = body_error.expect("body write failure must surface a warning");
        assert!(warning.contains("body write failed"), "{warning}");
        assert!(
            !warning.contains(&*dir.path().to_string_lossy()),
            "warning must not disclose the absolute temp path: {warning}"
        );
        assert!(
            warning.contains("body.txt"),
            "the basename must survive redaction: {warning}"
        );
        assert!(
            markdown.contains("Body Write Failure"),
            "headers survive a body write failure: {markdown}"
        );
    }

    /// P2 regression (round-6 review): the body-write failure detail is
    /// recorded in argv[4], a second file in the same temporary directory as
    /// the body file. When that directory cannot host new files at all, the
    /// second write fails too and the old script still exited 0 — the Rust
    /// caller saw headers with no error file and certified a headers-only
    /// mail complete after silently losing its body. The diagnostic failure
    /// must surface through the independent exit-code channel instead.
    #[test]
    fn eml_double_output_write_failure_fails_the_parse_instead_of_reporting_complete() {
        if !crate::platform::os::command_exists(&crate::platform::paths::python_command()) {
            eprintln!("skip: Python is not available");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // A regular file used as a path component: argv[2]/argv[4] beneath it
        // cannot be created on any platform (ENOTDIR), breaking both the body
        // file and the diagnostics file with one move while argv[3] stays
        // writable.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let eml = dir.path().join("double-fail.eml");
        std::fs::write(
            &eml,
            concat!(
                "From: alice@example.com\r\n",
                "Subject: Double Write Failure\r\n",
                "Content-Type: text/plain; charset=utf-8\r\n\r\n",
                "BODY_MUST_NOT_PASS_AS_COMPLETE\r\n",
            ),
        )
        .unwrap();
        let parsed = run_eml_script_with_output_paths(
            &eml,
            &blocker.join("body.txt"),
            &dir.path().join("tail.txt"),
            &blocker.join("body_error.txt"),
        );
        let error = parsed.expect_err(
            "a broken diagnostics channel must fail the parse, not report a headers-only mail \
             as complete",
        );
        assert!(error.contains("邮件解析失败"), "{error}");
        assert!(
            error.contains("body write failed"),
            "the independent channel must carry the body-write failure detail: {error}"
        );
    }
}

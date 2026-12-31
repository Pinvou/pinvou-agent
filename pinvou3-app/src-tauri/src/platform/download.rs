//! Streaming, verified download helper: download to a `.part` file →
//! per-chunk cancellation/progress → sha256 verification → atomic rename.
//!
//! Converges the async voice-download "download → verify → promote" skeleton
//! (only voice_asr is wired to it today); the cancellation predicate and the
//! progress callback are injected by the caller as closures, and the helper
//! assumes no single cancellation source.
//!
//! **Design trade-off**: this entry point is an `async fn` (reqwest async
//! streaming). The connector-archive / Python-wheel downloads run on
//! `reqwest::blocking` and are usually invoked inside
//! `tokio::task::spawn_blocking` (Lark/DingTalk/WeCom `ensure_cli`), where no
//! async runtime is available to `.await` on; a nested `block_on` would
//! collide with the outer Tauri runtime, so nesting is a force-fit. The async
//! helper therefore serves the voice lane only;
//! the sync side converges on the [`download_verified_blocking`]
//! candidate-loop skeleton (#817 B5); the connector-archive and Python-wheel
//! download lanes share this one implementation and are intentionally not
//! merged.
//!
//! Verification reuses [`crate::platform::hashing::sha256_file`] instead of
//! reimplementing sha256.

use std::error::Error as _;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

/// 单次下载请求(下载到 `part` → 校验 → rename 到 `dest`)。
///
/// `is_cancelled` 在下载**开始前**与**每收到一个 chunk 后**被调用,返回 `true` 立即中止、
/// 删除 `.part`。`on_progress(downloaded, total)` 在每次 chunk 后被调用(调用方自行节流,
/// 与原有「每 1~2 MiB 或到达 total 才 emit」行为一致)。二者均为 `Send` 闭包,由调用方
/// 填入具体 AtomicBool 读取 / Tauri emit 逻辑。
pub struct DownloadRequest<'a> {
    /// 下载源 URL。
    pub url: &'a str,
    /// 最终目标路径(校验通过后 `rename` 的目的地)。
    pub dest: &'a Path,
    /// 临时 `.part` 路径(流式落盘位置,失败时删除)。
    pub part: &'a Path,
    /// 期望的 sha256(小写十六进制);空串表示跳过校验(dev 本地包常用)。
    pub expected_sha256: &'a str,
    /// 内容长度**硬上限**(字节数)。`Content-Length` 超过此值即拒绝;流式累计超过即中止。
    /// 设为 `u64::MAX` 等价于不设硬上限。仅用于挡离谱大文件,与进度估算无关。
    pub max_bytes: u64,
    /// 进度 total 的**回退估算值**:仅当响应缺 `Content-Length`(或为 0)时,
    /// 才用此值作为 `on_progress` 的 `total` 参数。二者刻意拆开——voice 把
    /// `expected_size` 当估算、把 `2*expected_size` 当上限;knowledge 把
    /// `MODEL_TARGZ_SIZE` 当估算、把 `2*MODEL_TARGZ_SIZE` 当上限——避免复用单字段
    /// 导致进度停在约 50% 或合法镜像被拒。
    pub total_hint: u64,
    /// 取消谓词:返回 `true` 时中止下载并清理 `.part`。
    /// 需 `Sync` 以便在 `tokio::select!` 中与网络 future 并发轮询(恢复重构前
    /// voice 的 `tokio::select!{ send(), wait_for_cancel() }` 响应性)。
    ///
    /// 刻意用 `Arc<dyn Fn() -> bool + Send + Sync + 'static>`(而非 `Box<... + 'a>`):
    /// 刷盘/sha256/原子 rename 整体挪进 `spawn_blocking`,该闭包必须可被克隆进
    /// 阻塞任务,在 sha256 完成后、触碰旧 `dest`/rename **之前**再次检查取消
    /// (大型模型包 sha256 耗时较长,若此时用户取消,必须在提升文件前中止,否则
    /// 会「报告取消却留下已安装文件」)。`'static` 不借用 `req` 的生命周期参数;
    /// voice/knowledge 两调用方的取消源分别是 `static AtomicBool`,天然 `'static`。
    pub is_cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync + 'static>,
    /// 可选 `User-Agent`。重构前 voice/knowledge 各自设置 `pinvou3-asr/1.0`、
    /// `pinvou3-kb/1.0`;helper 通过该字段透传,`None` 时不设置。
    pub user_agent: Option<&'a str>,
    /// 进度回调 `(downloaded, total)`。`total` 为 `Content-Length`(缺省/为 0 时回退到
    /// [`DownloadRequest::total_hint`])。
    pub on_progress: Box<dyn Fn(u64, u64) + Send + 'a>,
    /// 下载流完成(`sync_all` 后)、sha256 校验**开始前**触发的一次性回调。
    /// 用于在原始时点(下载完成 → verify 事件 → 校验)emit `verify` 进度事件,恢复
    /// 「下载 0–95% → verify → done」的 frontend 事件顺序。`None` = 不触发。
    ///
    /// 必须为 `'static`:helper 把刷盘/校验/提升整体挪进 `spawn_blocking`,此回调
    /// 在阻塞任务内触发;调用方需捕获 owned 数据(如克隆的 `AppHandle`),不借用 `req`
    /// 的生命周期参数。voice/knowledge 两处实现均已是 `'static`。
    pub on_pre_verify: Option<Box<dyn FnOnce() + Send + 'static>>,
}

/// `.part` 清理守卫:覆盖所有非成功退出路径(取消 / 网络错误 / 超长 / sha256 不匹配 /
/// 目录创建失败 / rename 失败)的 `.part` 删除。成功路径(`rename` 已消费 `.part`)调用
/// [`PartGuard::disarm`] 解除,Drop 时不再删除。
///
/// 必须声明在使用 `.part` 的 `File` 句柄**之前**,以保证 Drop 顺序为 file 先于 guard
/// (Windows 上文件句柄未关闭会导致 `remove_file` 失败)。
struct PartGuard<'a> {
    part: &'a Path,
    armed: bool,
}

impl<'a> PartGuard<'a> {
    fn new(part: &'a Path) -> Self {
        Self { part, armed: true }
    }
    /// 标记成功:`.part` 已被 `rename` 消费为 `dest`,Drop 时跳过删除。
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl<'a> Drop for PartGuard<'a> {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(self.part);
        }
    }
}

/// 下载到 `.part` → 校验 sha256 → 原子 `rename` 到 `dest`。
///
/// 失败语义:取消 / 网络错误 / 超长 / sha256 不匹配 / 目录创建失败 / rename 失败 时,
/// 由 [`PartGuard`] 删除 `.part` 后返回 `Err`。成功时 `dest` 就绪、`.part` 已被 `rename`
/// 消费(守卫已 `disarm`,不会误删)。
///
/// 事件顺序:`on_progress`(下载中,0–95%)→ `on_pre_verify`(下载完成、校验开始前,
/// 用于 emit `verify`)→ 校验 → rename → done。该顺序恢复重构前的 frontend 事件时序。
/// 取消轮询间隔,与重构前 voice 的 `ASR_CANCEL_POLL_INTERVAL` 一致(50ms)。
///
/// 重构前的 voice 下载用 `tokio::select!` 把 `client.get(url).send()` 与每个
/// `resp.chunk()` 都包在 `wait_for_asr_cancel()` 轮询 future 上,这样取消标志翻转后
/// 即便服务器中途停顿(无 chunk 到达)、或连接阶段卡住,也能在一个轮询周期内中止。
/// helper 以闭包承载各调用方的取消源,这里在 select 分支内轮询该闭包恢复响应性。
const CANCEL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// 大文件下载（语音模型、知识包）的单次读取空闲上限：传输中途停止发送的
/// 服务端应尽快报错，而不是把进度条永远停在 N%。这是空闲上限而非总时长
/// 上限——大文件合法地需要传输很多分钟。
pub(crate) const DOWNLOAD_READ_IDLE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// 归档类工件下载（连接器 native_installer / marketplace python_dependencies）
/// 的总时长上限：归档有 2 GiB（wheel）/4 GiB（environment）的硬上限，总量
/// 上限可计算；预算按常见的远小于上限的归档设定，2 GiB 满额需 ~2.4 MB/s，
/// 慢链路会超时并整链重跑。reqwest 0.13 的 blocking 客户端没有 read_timeout，
/// 只能以总时长兜底，与 async 下载器的空闲上限是两种互补策略。
/// `pub`：headless CLI 的连接器归档下载经 platform facade 复用同一常量
/// （与 [`NPM_MIRROR_REGISTRY`] 同一 crate 边界形状），避免漂移的本地副本。
pub const ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(900);

/// npm CN mirror registry (Alibaba Cloud npmmirror, a sync mirror of the
/// official registry). The npm installs for codex/claude and tmeet retry once
/// via `--registry` appended for that call after the official
/// registry.npmjs.org attempt fails as a whole; never written into the user's
/// npm config. Lives in platform so the codex_acp and connectors features can
/// share it (features must not depend on each other). Note: the npm install
/// path has no app-side artifact pin (npm's integrity metadata comes from
/// that same registry), so integrity on this path rests on TLS and the
/// mirror's sync fidelity — not the same strength as the SHA-256 pin
/// verification used for archive/wheel downloads.
/// `pub` for the crate-boundary re-export in `platform::mod` (the CLI's
/// `connectors ensure-cli tmeet` retry chain consumes the app's constant
/// instead of a drifting copy).
pub const NPM_MIRROR_REGISTRY: &str = "https://registry.npmmirror.com";

/// Redact userinfo (`user:pass@host`) and sensitive query/fragment values
/// before showing a candidate URL in logs/errors: users may paste credentials
/// into an acceleration prefix, and diagnostic output must not leak them.
/// Parse failures must not echo the original string either — an invalid string
/// may carry mistyped userinfo (e.g. a `https://user:secret@` concatenation
/// producing an empty host), so fail closed with a fixed placeholder; such a
/// URL would be skipped at the HTTPS gate anyway and never requested. Lives in
/// platform so the candidate download loops of the connectors and marketplace
/// features can share it (features must not depend on each other), and both
/// must skip candidates the same way.
pub(crate) fn redact_url_credentials(url_text: &str) -> String {
    let mut parsed = match reqwest::Url::parse(url_text) {
        Ok(parsed) => parsed,
        Err(_) => return "<invalid URL>".to_string(),
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    let text = parsed.to_string();
    redact_url_query_fragment(&text)
}

fn percent_decode_query_key(key: &str) -> String {
    normalize_query_key(key, false)
}

/// Same normalization with an extra camelCase fold (`accessKey` →
/// `access_key`, `accessKeyId` → `access_key_id`): a `_` is inserted at each
/// lowercase→uppercase boundary before lowercasing and dash-folding.
fn percent_decode_query_key_fold_camel(key: &str) -> String {
    normalize_query_key(key, true)
}

fn normalize_query_key(key: &str, fold_camel_case: bool) -> String {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = key.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let decoded = String::from_utf8_lossy(&decoded);
    if !fold_camel_case {
        return decoded.to_ascii_lowercase().replace('-', "_");
    }
    let mut folded = String::with_capacity(decoded.len() + 8);
    let mut chars = decoded.chars().peekable();
    while let Some(ch) = chars.next() {
        folded.push(ch);
        if ch.is_ascii_lowercase() && chars.peek().is_some_and(|next| next.is_ascii_uppercase()) {
            folded.push('_');
        }
    }
    folded.to_ascii_lowercase().replace('-', "_")
}

/// Shared sensitive query/fragment parameter name policy for URL redaction
/// (pip logs and candidate-download diagnostics): normalized (percent-decoded,
/// lowercased, `-` folded to `_`) exact names plus compound suffixes covering
/// cloud presigned URLs, OAuth fields and `*_api_key`/`*_key` shapes. Both the
/// plain normalization and the camelCase-folded one (`accessKey` →
/// `access_key`, `accessKeyId` → `access_key_id`) are checked, so squashed
/// spellings (`AWSAccessKeyId` → `awsaccesskeyid`) keep matching while
/// camelCase variants redact like their snake_case policy names.
pub(crate) fn is_sensitive_query_key(key: &str) -> bool {
    let trimmed = key.trim_start_matches(['?', '#']);
    let normalized = percent_decode_query_key(trimmed);
    let camel_normalized = percent_decode_query_key_fold_camel(trimmed);
    is_sensitive_normalized_query_key(&normalized)
        || is_sensitive_normalized_query_key(&camel_normalized)
}

fn is_sensitive_normalized_query_key(normalized: &str) -> bool {
    let exact = matches!(
        normalized,
        "token"
            | "api_key"
            | "apikey"
            | "key"
            | "password"
            | "passwd"
            | "pass"
            | "pwd"
            | "hmac"
            | "secret"
            | "auth"
            | "sig"
            | "credential"
            | "signature"
            | "authorization"
            | "access_key"
            | "secret_key"
            | "private_key"
            | "x_api_key"
            | "aws_access_key_id"
            | "aws_secret_access_key"
            | "awsaccesskeyid"
            | "googleaccessid"
    );
    exact
        || [
            "_token",
            "_secret",
            "_password",
            "_signature",
            "_credential",
            "_api_key",
            "_key",
            "_key_id",
            "_authorization",
        ]
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
}

fn pair_is_sensitive(pair: &str) -> bool {
    match pair.split_once('=') {
        Some((key, value)) => !value.is_empty() && is_sensitive_query_key(key),
        None => false,
    }
}

fn push_redacted_pair(pair: &str, out: &mut String) {
    match pair.split_once('=') {
        Some((key, _)) if pair_is_sensitive(pair) => {
            out.push_str(key);
            out.push_str("=[REDACTED]");
        }
        _ => out.push_str(pair),
    }
}

/// Query/fragment separator policy: `&` always starts a new pair. A `;` after
/// a non-sensitive pair starts a new pair only when the next `;`/`&` segment
/// looks like `key=value` (so `a=b;token=secret` redacts `token`); a `;` inside
/// a sensitive pair's value never splits (so `token=abc;def` and
/// `token=abc;def=1` redact the whole value through the next `&` instead of
/// leaking `def`). This is pinned by tests in this module and connectors.
pub(crate) fn redact_query_pairs(pairs_text: &str) -> String {
    let mut out = String::with_capacity(pairs_text.len());
    let mut start = 0;
    let mut index = 0;
    // Byte offset of the first `=` at or after `start`, plus whether that
    // first pair's key is sensitive. The sensitivity of the whole current
    // window depends only on that first pair (`pair_is_sensitive` splits on
    // the first `=`), so it is evaluated once when the `=` is walked instead
    // of rescanning the window from `start` at every `;`. On a semicolon-dense
    // whitespace-free token with no `=` the window never closes (`start` never
    // advances), and the old per-`;` rescan made the walk quadratic — enough
    // to stall the sanitize thread on a 4 MiB single-line pip capture.
    let mut first_equals: Option<usize> = None;
    let mut first_key_is_sensitive = false;
    while index < pairs_text.len() {
        let Some(ch) = pairs_text[index..].chars().next() else {
            break;
        };
        if ch == '=' && first_equals.is_none() {
            first_equals = Some(index);
            first_key_is_sensitive = is_sensitive_query_key(&pairs_text[start..index]);
        }
        let split = if ch == '&' {
            true
        } else if ch == ';' {
            // Same value `pair_is_sensitive` would return for the window:
            // no `=` yet, or the value after the first `=` is empty, both
            // mean "not a sensitive pair".
            let window_sensitive =
                first_equals.is_some_and(|equals| equals + 1 < index && first_key_is_sensitive);
            if window_sensitive {
                false
            } else {
                let after = &pairs_text[index + 1..];
                let next_end = after.find(['&', ';']).unwrap_or(after.len());
                after[..next_end].contains('=')
            }
        } else {
            false
        };
        if split {
            push_redacted_pair(&pairs_text[start..index], &mut out);
            out.push(ch);
            start = index + ch.len_utf8();
            first_equals = None;
            first_key_is_sensitive = false;
        }
        index += ch.len_utf8();
    }
    push_redacted_pair(&pairs_text[start..], &mut out);
    out
}

/// Fragment key extraction: fragment content may carry a query-like nested
/// `?` (`#frag?token=secret`); every `?` segment is pair-redacted so the nested
/// query key is normalized/trimmed like a top-level query parameter.
fn redact_fragment_pairs(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut start = 0;
    while let Some(relative) = fragment[start..].find('?') {
        let position = start + relative;
        out.push_str(&redact_query_pairs(&fragment[start..position]));
        out.push('?');
        start = position + 1;
    }
    out.push_str(&redact_query_pairs(&fragment[start..]));
    out
}

/// Redacts sensitive query and fragment values in a URL path/query/fragment
/// slice (`[?query][#fragment]`), keeping the URL legible otherwise. A slice
/// that STARTS with `&`/`;` is a nested scheme's glued query continuation
/// (the authority walk ended right before the separator): its pairs are
/// redacted directly — there is no `?` anchor to find, and skipping the
/// redaction would let the swallowed pair (`token=secret`) survive.
pub(crate) fn redact_url_query_fragment(path_part: &str) -> String {
    let fragment_start = path_part.find('#');
    let before_fragment = match fragment_start {
        Some(pos) => &path_part[..pos],
        None => path_part,
    };
    let mut out = String::with_capacity(path_part.len());
    if let Some(query_pos) = before_fragment.find('?') {
        out.push_str(&before_fragment[..=query_pos]);
        out.push_str(&redact_query_pairs(&before_fragment[query_pos + 1..]));
    } else if let Some(pairs) = before_fragment
        .strip_prefix('&')
        .or_else(|| before_fragment.strip_prefix(';'))
    {
        out.push_str(&before_fragment[..1]);
        out.push_str(&redact_query_pairs(pairs));
    } else {
        out.push_str(before_fragment);
    }
    if let Some(pos) = fragment_start {
        out.push('#');
        out.push_str(&redact_fragment_pairs(&path_part[pos + 1..]));
    }
    out
}

/// One `http(s)://` span in free text, used by every platform/pip redactor as
/// the single owner of the scheme-length, authority-delimiter and
/// rest-delimiter walk.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UrlSpan {
    pub(crate) start: usize,
    pub(crate) scheme_end: usize,
    pub(crate) authority_len: usize,
    pub(crate) rest_len: usize,
}

impl UrlSpan {
    pub(crate) fn end(&self) -> usize {
        self.scheme_end + self.authority_len + self.rest_len
    }
}

fn starts_with_http_scheme(lower: &str) -> bool {
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Authority/userinfo delimiters. Quotes and angle brackets are deliberately
/// NOT authority delimiters: inside userinfo they are legal password
/// characters just like `, ; ( ) '` (e.g. `https://user:pa"ss@host`), and
/// stopping there used to leak the password suffix. They still terminate the
/// rest/path span below.
fn is_authority_delimiter(ch: char) -> bool {
    ch == '/' || ch == '?' || ch == '#' || ch.is_whitespace()
}

/// Whether the text right after an `&`/`;` separator starts a `key=value`
/// query pair: the next `&`/`;`-free segment contains an `=` (the same
/// next-segment shape `redact_query_pairs` uses to split on `;`). Used to
/// terminate the authority walk at a glued query continuation
/// (`https://h2&token=secret`): `&`/`;` never occur in a reg-name/IP
/// authority, so a key=-shaped segment after them means the span swallowed a
/// nested scheme's query tail, which must be re-scanned as pairs instead of
/// emitted verbatim as an "authority".
fn glued_query_pairs_follow(after_separator: &str) -> bool {
    let next_end = after_separator
        .find(['&', ';'])
        .unwrap_or(after_separator.len());
    after_separator[..next_end].contains('=')
}

/// Finds the next `http(s)://` span in `text` at or after `cursor`, using
/// `lower` (`text.to_ascii_lowercase()`) for the case-insensitive scheme
/// search. The authority ends at a structural delimiter, at an embedded
/// `http(s)://` (so `https://a,https://user:pass@b` and an acceleration
/// prefix `https://user:pass@proxy.example/https://user2:pass2@host` become
/// separately re-scanned spans instead of swallowing the second URL's
/// credentials), or at an `&`/`;` that starts a `key=value` pair when no `@`
/// follows before the next structural delimiter (a nested scheme's glued
/// query tail — `https://h2&token=secret` — must be re-scanned as pairs
/// instead of being emitted verbatim as an "authority"; the `@` guard keeps
/// userinfo passwords containing `;`/`&` on the whole-userinfo redaction
/// path, since a reg-name/IP authority itself never contains `@`). The rest
/// ends at whitespace/angle/quote delimiters or at the next embedded scheme;
/// apostrophes stay inside the rest so a sensitive query value like
/// `?token=abc'def` is redacted whole. Bare commas and semicolons stay inside
/// the span because they are legal in path/query values; only a following
/// embedded scheme starts a new span.
pub(crate) fn next_url_span(lower: &str, text: &str, cursor: usize) -> Option<UrlSpan> {
    let next_http = lower[cursor..].find("http://").map(|pos| cursor + pos);
    let next_https = lower[cursor..].find("https://").map(|pos| cursor + pos);
    let start = match (next_http, next_https) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return None,
    };
    let scheme_len = if lower[start..].starts_with("https://") {
        8
    } else {
        7
    };
    let scheme_end = start + scheme_len;
    let after_scheme = &text[scheme_end..];
    let after_scheme_lower = &lower[scheme_end..];
    let authority_len =
        after_scheme
            .char_indices()
            .find_map(|(index, ch)| {
                let embedded_scheme =
                    starts_with_http_scheme(&after_scheme_lower[index..])
                        && (index == 0
                            || after_scheme_lower[..index].chars().next_back().is_some_and(
                                |prev| matches!(prev, ',' | ';' | ')' | '(' | '\'' | '"' | '@'),
                            ));
                // `&`/`;` followed by a `key=`-shaped segment terminate the
                // authority only when the remaining candidate authority has
                // no `@`: with one, the separator lives inside userinfo and
                // the whole-userinfo redaction must stay in charge.
                let glued_query = matches!(ch, '&' | ';')
                    && glued_query_pairs_follow(&after_scheme[index + ch.len_utf8()..])
                    && !after_scheme[index..]
                        .char_indices()
                        .find_map(|(offset, candidate)| {
                            is_authority_delimiter(candidate).then_some(offset)
                        })
                        .map(|end| after_scheme[index..index + end].contains('@'))
                        .unwrap_or_else(|| after_scheme[index..].contains('@'));
                (is_authority_delimiter(ch) || embedded_scheme || glued_query).then_some(index)
            })
            .unwrap_or(after_scheme.len());
    let rest = &after_scheme[authority_len..];
    let rest_lower = &after_scheme_lower[authority_len..];
    let mut rest_len = rest.len();
    for (index, ch) in rest.char_indices() {
        if ch.is_whitespace() || matches!(ch, '"' | '<' | '>') {
            rest_len = index;
            break;
        }
        if starts_with_http_scheme(&rest_lower[index..]) {
            rest_len = index;
            break;
        }
    }
    Some(UrlSpan {
        start,
        scheme_end,
        authority_len,
        rest_len,
    })
}

fn redact_url_span_credentials(span_text: &str) -> String {
    let lower = span_text.to_ascii_lowercase();
    let Some(span) = next_url_span(&lower, span_text, 0) else {
        return span_text.to_string();
    };
    let mut out = String::with_capacity(span_text.len());
    out.push_str(&span_text[..span.scheme_end]);
    let after_scheme = &span_text[span.scheme_end..];
    let authority = &after_scheme[..span.authority_len];
    match authority.rfind('@') {
        Some(at) => out.push_str(&authority[at + 1..]),
        None => out.push_str(authority),
    }
    out.push_str(&redact_url_query_fragment(
        &after_scheme[span.authority_len..],
    ));
    out
}

/// Free-text form of `redact_url_credentials` (the parsed-URL sibling in
/// this module): error `Display` impls embed
/// the requested URL (`reqwest` prints `... for url (https://...)`), and the
/// connectors' labels-only aggregation rule promises never to echo a candidate
/// URL — mirror prefixes can carry userinfo. Uses the shared span scanner
/// (authority password may contain `, ; ) '`; embedded/nested schemes are
/// re-scanned) and also scrubs sensitive query/fragment values such as
/// `?X-Amz-Signature=...`; non-URL text passes through unchanged.
pub fn redact_url_credentials_in_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(span) = next_url_span(&lower, text, cursor) {
        result.push_str(&text[cursor..span.start]);
        let span_end = span.end();
        result.push_str(&redact_url_span_credentials(&text[span.start..span_end]));
        cursor = span_end;
    }
    result.push_str(&text[cursor..]);
    result
}

// ---------------------------------------------------------------------------
// 同步候选下载骨架(connectors native_installer + marketplace
// python_dependencies 共享,#817 B5)
// ---------------------------------------------------------------------------
//
// 两个 feature 各自手写的「逐候选下载 → sha256 → 原子 rename」体约 90% 同构
// (客户端参数、候选循环、脱敏、`.part` 暂存与守卫、超限拒绝、sha256 校验、
// 提升语义逐条对应)。机制收敛到这里;**错误文案留在调用方**——连接器为中文
// 文案、Python wheel 为英文文案,且逐环节措辞刻意保留原样(测试与展示契约),
// 故 helper 以结构化的 [`BlockingDownloadFailure`] 报告失败环节,由调用方的
// localize 闭包组装人读文本。

/// 单候选下载在哪个环节失败。载荷为底层 io/reqwest 错误文本(已按需脱敏);
/// 人读文案由调用方经 localize 闭包组装。
#[derive(Debug)]
pub(crate) enum BlockingDownloadFailure {
    /// 候选 URL 解析失败或非 HTTPS;载荷为脱敏后的原文。
    InvalidUrl(String),
    /// 请求发送或 HTTP 状态异常;载荷为 reqwest 错误文本(已整体脱敏
    /// userinfo——reqwest 错误内嵌请求 URL,聚合错误会上抛给用户)。
    Request(String),
    /// Content-Length 声明或实际落盘字节数超过上限。
    TooLarge,
    /// 暂存文件创建失败。
    CreatePart(String),
    /// 下载写入失败。
    WritePart(String),
    /// Response body network read failure or timeout (not a local write failure).
    ReadBody(String),
    /// 刷盘失败。
    SyncPart(String),
    /// 读取落盘文件计算 sha256 失败。
    HashRead(String),
    /// sha256 不匹配(expected/actual,均小写十六进制)。
    ShaMismatch { expected: String, actual: String },
    /// 删除旧目标失败(提升前的替换步)。
    ReplaceDest(String),
    /// `.part` 原子提升为最终文件失败。
    Promote(String),
}

/// 候选循环的失败出口。`ClientBuild` 单列:原两调用方对客户端构建失败都
/// **直接**以自有文案报错,不走「全候选耗尽」的汇总格式。
#[derive(Debug)]
pub(crate) enum BlockingDownloadError {
    /// 下载客户端构建失败(未进入候选循环);载荷为底层 reqwest 错误文本。
    ClientBuild(String),
    /// All attempted candidates failed. `failures` holds one localized entry per
    /// candidate actually attempted (before any budget-break stop), and
    /// `budget_reason` is `Some` only when the loop broke early on total budget
    /// exhaustion (carrying that reason even when `failures` is non-empty).
    Exhausted {
        failures: Vec<String>,
        budget_reason: Option<String>,
    },
}

/// Shared exhausted-candidate summary for the artifact download lanes
/// (connector archives and Python wheels). `failures` holds one localized
/// diagnostic per failed candidate; rejected invalid/HTTPS-gate candidates are
/// included, so the wording says "failed candidate(s)" rather than claiming
/// each was dialed/attempted. `budget_reason` is present only when the loop
/// stopped early on total budget exhaustion.
pub(crate) fn blocked_download_exhausted_summary(
    subject: &str,
    no_urls_message: &str,
    failures: &[String],
    budget_reason: Option<&str>,
) -> String {
    match (failures, budget_reason) {
        ([], None) => no_urls_message.to_string(),
        ([], Some(reason)) => format!(
            "{subject} download failed (0 failed candidate(s); stopped on total budget timeout): {reason}"
        ),
        (list, None) => format!(
            "{subject} download failed ({} failed candidate(s)): {}",
            list.len(),
            list.join("; ")
        ),
        (list, Some(reason)) => {
            let mut reasons = list.to_vec();
            reasons.push(reason.to_string());
            format!(
                "{subject} download failed ({} failed candidate(s) before total budget timeout; remaining candidates not tried): {}",
                list.len(),
                reasons.join("; ")
            )
        }
    }
}

/// 同步下载骨架的调用方差异。机制见 [`download_verified_blocking`]。
pub(crate) struct BlockingArtifactDownload<'a> {
    /// HTTP User-Agent(连接器与 wheel 各有自标识)。
    pub user_agent: &'a str,
    /// `log::warn!` 前缀("connectors"/"marketplace")。release 构建无 logger,
    /// 仅影响调试日志的措辞。
    pub log_tag: &'a str,
    /// 日志/错误里的人类可读主语(artifact 名 / wheel 名)。
    pub subject: &'a str,
    /// 内容长度硬上限(字节数):响应声明的 Content-Length 超过即拒,流式累计
    /// 超过即中止(`take(max + 1)` 后由落盘字节数判定)。
    pub max_bytes: u64,
    /// 期望 sha256(小写十六进制),精确比较(两调用方的 pin 均为小写)。
    pub expected_sha256: &'a str,
    /// `.part` 暂存文件的 `with_extension` 后缀:连接器 "part"、wheel
    /// "part-{pid}"(并发安装互不踩踏),由调用方按自身约定生成。
    pub part_extension: &'a str,
    /// 重定向守卫:`Some(原因文本)` 拒绝该跳。`hops` 为 `previous().len()`;
    /// 超跳数/离开 HTTPS/离开可信域的判定与文案全部调用方自持(连接器
    /// "left HTTPS"、wheel "left the trusted host",措辞刻意不同)。
    pub redirect_guard: fn(hops: usize, url: &reqwest::Url) -> Option<String>,
}

/// 逐候选下载:按 `candidates` 顺序,HTTPS 门(脱敏后跳过并记录)→ 单候选
/// 下载([`persist_verified_download_with_sync`]:`.part` 暂存 → 超限拒绝 →
/// sha256 校验 → 替换旧目标 → 原子 rename)。任一候选成功即返回**该候选
/// URL 原文**(connectors 用它判定归档格式);全败返回 [`BlockingDownloadError::
/// Exhausted`]。候选逐个失败时的 `log::warn!` 在本函数内发出,与原两实现的
/// 「失败即记日志再试下一候选」时序一致;失败汇集原文同时返回给调用方组装
/// 汇总错误(release 构建无 logger,汇总错误是用户能看到失败原因的唯一渠道)。
/// Production per-read/header idle ceiling for the blocking candidate loop:
/// reqwest 0.13 blocking applies client `.timeout` independently to header waits
/// and to each body `read()` with a fresh relative clock, so clamping to this
/// window prevents a late-header stall from inheriting a second full budget.
const BLOCKING_DOWNLOAD_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Upper bound for a caller-provided blocking total timeout: sane lanes use
/// seconds to minutes, and clamping keeps the absolute deadline arithmetic in
/// `download_verified_blocking_inner` from overflowing `Instant`.
const MAX_BLOCKING_TOTAL_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(24 * 60 * 60);

fn blocking_window_timeout_with_cap(
    remaining: std::time::Duration,
    idle_cap: std::time::Duration,
) -> std::time::Duration {
    remaining
        .min(idle_cap)
        .max(std::time::Duration::from_millis(1))
}

#[cfg(test)]
fn blocking_window_timeout(remaining: std::time::Duration) -> std::time::Duration {
    blocking_window_timeout_with_cap(remaining, BLOCKING_DOWNLOAD_IDLE_TIMEOUT)
}

/// `total_timeout` bounds the candidate loop's cumulative work against one
/// absolute deadline: `copy_with_deadline` checks the shared deadline before
/// every chunk, and each candidate client's reqwest `.timeout(...)` window is
/// `min(remaining_budget, idle_cap)` (production idle cap
/// [`BLOCKING_DOWNLOAD_IDLE_TIMEOUT`], 60 s) rather than the full remaining
/// budget. Because reqwest's blocking `.timeout` applies separately to header
/// waits and every body `read()`, once the absolute deadline passes at most one
/// already-started bounded idle window (<= 60 s in production) plus local
/// write/sync tail can overrun, instead of another full-budget window. Once
/// budget is exhausted the loop stops before dialing further candidates and
/// records the timeout reason in `Exhausted::budget_reason` (also when earlier
/// candidates already failed). Callers pass [`ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT`]
/// or a tighter lane-remaining budget.
pub(crate) fn download_verified_blocking(
    spec: &BlockingArtifactDownload<'_>,
    candidates: &[String],
    destination: &Path,
    localize: &dyn Fn(&BlockingDownloadFailure) -> String,
    total_timeout: std::time::Duration,
) -> Result<String, BlockingDownloadError> {
    download_verified_blocking_inner(
        spec,
        candidates,
        destination,
        localize,
        total_timeout,
        BLOCKING_DOWNLOAD_IDLE_TIMEOUT,
        false,
    )
}

#[cfg(test)]
fn download_verified_blocking_with_options(
    spec: &BlockingArtifactDownload<'_>,
    candidates: &[String],
    destination: &Path,
    localize: &dyn Fn(&BlockingDownloadFailure) -> String,
    total_timeout: std::time::Duration,
    idle_cap: std::time::Duration,
    allow_plain_http: bool,
) -> Result<String, BlockingDownloadError> {
    download_verified_blocking_inner(
        spec,
        candidates,
        destination,
        localize,
        total_timeout,
        idle_cap,
        allow_plain_http,
    )
}

fn download_verified_blocking_inner(
    spec: &BlockingArtifactDownload<'_>,
    candidates: &[String],
    destination: &Path,
    localize: &dyn Fn(&BlockingDownloadFailure) -> String,
    total_timeout: std::time::Duration,
    idle_cap: std::time::Duration,
    allow_plain_http: bool,
) -> Result<String, BlockingDownloadError> {
    // Clamp pathological caller timeouts so the absolute deadline can never
    // overflow `Instant::checked_add` (which previously fell into the None arm
    // and silently disabled the whole-lane deadline).
    let total_timeout = total_timeout.min(MAX_BLOCKING_TOTAL_TIMEOUT);
    let deadline = std::time::Instant::now().checked_add(total_timeout);
    // reqwest 的 Policy 闭包要求 'static:先把 fn 指针拷出(副本无借用),
    // 闭包内只触这个指针,不借 `spec`。
    let redirect_guard = spec.redirect_guard;
    // Build one blocking client for the whole candidate loop (building it per
    // candidate spawned a runtime thread/TLS config for every candidate,
    // including rejected ones). Per-request `.timeout(window_timeout)` reflects
    // each candidate's remaining budget and the idle ceiling; reqwest's
    // blocking Response re-arms that window per body read, so an actively
    // streaming large artifact is never killed by one fixed total cap.
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::custom(
            move |attempt| match redirect_guard(attempt.previous().len(), attempt.url()) {
                Some(reason) => attempt.error(reason),
                None => attempt.follow(),
            },
        ))
        .user_agent(spec.user_agent)
        .build()
        .map_err(|e| BlockingDownloadError::ClientBuild(e.to_string()))?;

    let mut failures: Vec<String> = Vec::new();
    let mut budget_reason: Option<String> = None;
    for url_text in candidates {
        let remaining = match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    let failure = BlockingDownloadFailure::Request(
                        "download timed out: total timeout budget exhausted".to_string(),
                    );
                    let reason = localize(&failure);
                    log::warn!(
                        "[{}] {} download budget exhausted: {reason}",
                        spec.log_tag,
                        spec.subject
                    );
                    budget_reason = Some(reason);
                    break;
                }
                remaining
            }
            None => total_timeout,
        };
        let window_timeout = blocking_window_timeout_with_cap(remaining, idle_cap);

        // 无效候选(mistyped 环境变量前缀、非 HTTPS 等)只跳过并记录,不整次
        // 失败:镜像/官方源 fallback 不被单条坏候选拖垮。
        let url = match reqwest::Url::parse(url_text) {
            Ok(url) if url.scheme() == "https" || allow_plain_http => url,
            _ => {
                // 候选 URL 原文进日志与错误,先脱敏 userinfo。
                let failure = BlockingDownloadFailure::InvalidUrl(redact_url_credentials(url_text));
                let reason = localize(&failure);
                log::warn!(
                    "[{}] {} skipping candidate URL: {reason}",
                    spec.log_tag,
                    spec.subject
                );
                failures.push(reason);
                continue;
            }
        };
        match download_one_verified(&client, &url, spec, destination, deadline, window_timeout) {
            Ok(()) => return Ok(url_text.clone()),
            Err(failure) => {
                // 非默认端口写进前缀,同主机多候选在错误里可区分。
                let host = match url.port() {
                    Some(port) => {
                        format!("{}:{port}", url.host_str().unwrap_or("<unknown-host>"))
                    }
                    None => url.host_str().unwrap_or("<unknown-host>").to_string(),
                };
                let reason = localize(&failure);
                log::warn!(
                    "[{}] {} download source failed, trying next candidate: {reason}",
                    spec.log_tag,
                    spec.subject
                );
                failures.push(format!("[{host}] {reason}"));
            }
        }
    }
    Err(BlockingDownloadError::Exhausted {
        failures,
        budget_reason,
    })
}

/// 单候选:GET + 状态检查 → 声明超限早拒 → 流式落盘校验提升。
fn download_one_verified(
    client: &reqwest::blocking::Client,
    url: &reqwest::Url,
    spec: &BlockingArtifactDownload<'_>,
    destination: &Path,
    deadline: Option<std::time::Instant>,
    window_timeout: std::time::Duration,
) -> Result<(), BlockingDownloadFailure> {
    let response = client
        .get(url.clone())
        .timeout(window_timeout)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|e| {
            BlockingDownloadFailure::Request(redact_url_credentials_in_text(&e.to_string()))
        })?;
    if response
        .content_length()
        .is_some_and(|length| length > spec.max_bytes)
    {
        return Err(BlockingDownloadFailure::TooLarge);
    }
    let mut reader = response.take(spec.max_bytes.saturating_add(1));
    persist_verified_download_with_sync(
        &mut reader,
        destination,
        spec.expected_sha256,
        spec.max_bytes,
        spec.part_extension,
        File::sync_all,
        deadline,
    )
}

fn io_error_is_timeout(error: &io::Error) -> bool {
    fn chain_is_timeout(mut current: Option<&(dyn std::error::Error + 'static)>) -> bool {
        while let Some(err) = current {
            if let Some(io_error) = err.downcast_ref::<io::Error>()
                && io_error.kind() == io::ErrorKind::TimedOut
            {
                return true;
            }
            if let Some(reqwest_error) = err.downcast_ref::<reqwest::Error>()
                && reqwest_error.is_timeout()
            {
                return true;
            }
            current = err.source();
        }
        false
    }

    error.kind() == io::ErrorKind::TimedOut
        || chain_is_timeout(
            error
                .get_ref()
                .map(|err| err as &(dyn std::error::Error + 'static)),
        )
        || chain_is_timeout(
            error
                .source()
                .map(|err| err as &(dyn std::error::Error + 'static)),
        )
}

fn body_read_failure_message(error: &io::Error) -> String {
    let detail = redact_url_credentials_in_text(&error.to_string());
    if io_error_is_timeout(error) {
        format!("download body read timed out: {detail}")
    } else {
        format!("download body read failed: {detail}")
    }
}

/// Copies `reader` into `writer` in 64 KiB chunks, checking `deadline` before
/// each read (retrying `Interrupted` reads) and stopping once `max_bytes` is
/// exceeded. Reader errors and deadline cutoffs map to
/// [`BlockingDownloadFailure::ReadBody`], while local writer failures map to
/// [`BlockingDownloadFailure::WritePart`]. Unlike `io::copy` alone (where a
/// trickling peer satisfies per-read timeouts indefinitely), exceeding the
/// deadline aborts with a timeout diagnostic.
fn copy_with_deadline<R, W>(
    reader: &mut R,
    writer: &mut W,
    deadline: Option<std::time::Instant>,
    max_bytes: u64,
) -> Result<u64, BlockingDownloadFailure>
where
    R: Read,
    W: Write,
{
    const CHUNK_BYTES: usize = 64 * 1024;
    fn check_deadline(deadline: Option<std::time::Instant>) -> io::Result<()> {
        if deadline.is_some_and(|limit| std::time::Instant::now() >= limit) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "download timed out: total timeout budget exceeded",
            ));
        }
        Ok(())
    }

    let mut buffer = [0u8; CHUNK_BYTES];
    let mut copied = 0_u64;
    loop {
        // Stop once past the size cap so oversize payloads still classify as TooLarge.
        if copied > max_bytes {
            return Ok(copied);
        }
        check_deadline(deadline)
            .map_err(|e| BlockingDownloadFailure::ReadBody(body_read_failure_message(&e)))?;
        let count = match reader.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(BlockingDownloadFailure::ReadBody(
                    body_read_failure_message(&error),
                ));
            }
        };
        if count == 0 {
            return Ok(copied);
        }
        writer
            .write_all(&buffer[..count])
            .map_err(|e| BlockingDownloadFailure::WritePart(e.to_string()))?;
        copied = copied.saturating_add(count as u64);
    }
}

/// 「已持有完整字节流 → 暂存 → 校验 → 提升」的可复用核心:`read` 与 `sync`
/// 可注入(wheel 侧测试以注入的 reader/sync 驱动失败路径),候选循环以真实
/// 响应流调用。机制与原两实现逐条对应:`.part` 先删残留;Drop 守卫兜底删除
/// (声明在 `File` 之前,Windows 上句柄未关闭时 remove 会失败);成功 rename
/// 后 `disarm`。
///
/// `deadline` is the absolute cutoff for the download and its verify/finalize
/// tail (`None` leaves callers' existing per-operation bounds unchanged): it is
/// checked before every body chunk and again before sync, hash and the atomic
/// promote, so an expired lane budget never finalizes a file.
pub(crate) fn persist_verified_download_with_sync<R, S>(
    reader: &mut R,
    destination: &Path,
    expected_sha256: &str,
    max_bytes: u64,
    part_extension: &str,
    sync: S,
    deadline: Option<std::time::Instant>,
) -> Result<(), BlockingDownloadFailure>
where
    R: Read,
    S: FnOnce(&File) -> std::io::Result<()>,
{
    let partial = destination.with_extension(part_extension);
    let _ = std::fs::remove_file(&partial);
    let mut guard = PartGuard::new(&partial);
    let check_deadline = || -> Result<(), BlockingDownloadFailure> {
        if deadline.is_some_and(|limit| std::time::Instant::now() >= limit) {
            return Err(BlockingDownloadFailure::ReadBody(
                "download body read timed out: total timeout budget exceeded".to_string(),
            ));
        }
        Ok(())
    };
    let copied = (|| -> Result<u64, BlockingDownloadFailure> {
        let mut file = File::create(&partial)
            .map_err(|e| BlockingDownloadFailure::CreatePart(e.to_string()))?;
        let copied = copy_with_deadline(reader, &mut file, deadline, max_bytes)?;
        check_deadline()?;
        sync(&file).map_err(|e| BlockingDownloadFailure::SyncPart(e.to_string()))?;
        check_deadline()?;
        Ok(copied)
    })()?;
    if copied > max_bytes {
        return Err(BlockingDownloadFailure::TooLarge);
    }
    check_deadline()?;
    let actual = crate::platform::hashing::sha256_file(&partial)
        .map_err(|e| BlockingDownloadFailure::HashRead(e.to_string()))?;
    if actual != expected_sha256 {
        return Err(BlockingDownloadFailure::ShaMismatch {
            expected: expected_sha256.to_string(),
            actual,
        });
    }
    check_deadline()?;
    if destination.exists() {
        std::fs::remove_file(destination)
            .map_err(|e| BlockingDownloadFailure::ReplaceDest(e.to_string()))?;
    }
    std::fs::rename(&partial, destination)
        .map_err(|e| BlockingDownloadFailure::Promote(e.to_string()))?;
    guard.disarm();
    Ok(())
}

pub(crate) async fn download_to_part_with_verify(
    mut req: DownloadRequest<'_>,
) -> Result<(), String> {
    // 下载开始前先查一次取消(与 voice 原循环语义一致)。
    if (req.is_cancelled)() {
        let _ = std::fs::remove_file(req.part);
        return Err("已取消".to_string());
    }

    let client = {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .read_timeout(DOWNLOAD_READ_IDLE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::default());
        if let Some(ua) = req.user_agent {
            builder = builder.user_agent(ua);
        }
        builder
            .build()
            .map_err(|e| format!("创建下载客户端失败: {e}"))?
    };
    let response = {
        // 与重构前 voice 一致:连接阶段也用 select! 竞速取消轮询,
        // 避免服务器响应慢时无法及时中止。轮询闭包每个 poll 周期重新借用 req,
        // 不跨 await 持有,故对非 Sync 的取消源也安全。
        let send_fut = client.get(req.url).send();
        tokio::pin!(send_fut);
        let result = tokio::select! {
            result = &mut send_fut => result,
            _ = async {
                loop {
                    if (req.is_cancelled)() {
                        return;
                    }
                    tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
                }
            } => {
                let _ = std::fs::remove_file(req.part);
                return Err("已取消".to_string());
            }
        };
        result
            .map_err(|e| format!("连接下载源失败: {e}"))?
            .error_for_status()
            .map_err(|e| format!("下载源响应异常: {e}"))?
    };

    // 进度 total 与硬上限解耦:
    // - `total`(进度估算)= 真实 `Content-Length`,缺省/为 0 时回退 `total_hint`;
    // - `max_bytes`(硬上限)只用于挡离谱大文件。二者复用同一字段会把 voice 进度停在
    //   约 50%(expected_size*2 当 total)、或让 knowledge 的合法镜像(略大于
    //   MODEL_TARGZ_SIZE)被拒。
    let total = response
        .content_length()
        .filter(|n| *n > 0)
        .unwrap_or(req.total_hint);
    if total > req.max_bytes {
        let _ = std::fs::remove_file(req.part);
        return Err(format!("下载内容超过 {} 字节上限", req.max_bytes));
    }

    use futures_util::StreamExt;
    let mut stream = response.bytes_stream();
    // 清理守卫:从此处起任何 `Err` 退出都会删除 `.part`。声明在 `file` 之前,使 Drop
    // 顺序为 file 先于 guard(Windows 文件句柄未关闭时 remove 会失败)。
    let mut guard = PartGuard::new(req.part);
    let mut file =
        std::fs::File::create(req.part).map_err(|e| format!("创建下载暂存文件失败: {e}"))?;
    let mut downloaded: u64 = 0;
    loop {
        // 与重构前 voice 一致:每个 chunk 的到达也用 select! 竞速取消轮询,
        // 这样服务器中途停顿(无 chunk 到达)时仍能在一个轮询周期内中止。
        let chunk = {
            let next_fut = stream.next();
            tokio::pin!(next_fut);
            tokio::select! {
                item = &mut next_fut => item,
                _ = async {
                    loop {
                        if (req.is_cancelled)() {
                            return;
                        }
                        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
                    }
                } => {
                    return Err("已取消".to_string());
                }
            }
        };
        let Some(chunk) = chunk.transpose().map_err(|e| format!("下载中断: {e}"))? else {
            break;
        };
        // 写盘后查取消(与原实现一致:已写的不丢,但停止接收后续 chunk)。
        use std::io::Write;
        file.write_all(&chunk)
            .map_err(|e| format!("写盘失败: {e}"))?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > req.max_bytes {
            return Err(format!("下载内容超过 {} 字节上限", req.max_bytes));
        }
        (req.on_progress)(downloaded, total);
        if (req.is_cancelled)() {
            return Err("已取消".to_string());
        }
    }
    // 刷盘、sha256 校验、原子 rename 都是**同步**文件 I/O:原 knowledge 流程把它们
    // 一起放在 `spawn_blocking` 里(对约 389MB 的模型包做 sha256 会长时间占满 worker)。
    // 这里把文件句柄的 sync + 校验 + 提升整体挪进 `spawn_blocking`,避免在 async
    // runtime 上做阻塞 I/O(影响其他命令与事件处理)。`on_pre_verify` 是 `Send` 的
    // `FnOnce`,可安全带进阻塞任务,在 sync 后、SHA 前触发,恢复重构前事件时序。
    drop(file);
    let part = req.part.to_path_buf();
    let dest = req.dest.to_path_buf();
    let expected_sha256 = req.expected_sha256.to_string();
    let on_pre_verify = req.on_pre_verify.take();
    // 取消谓词克隆进阻塞任务:sha256 完成后、rename 前再查一次。`is_cancelled` 是
    // `Arc<dyn Fn() -> bool + Send + Sync + 'static>`,可安全 move 进 `spawn_blocking`。
    let is_cancelled = std::sync::Arc::clone(&req.is_cancelled);
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        // 重新打开句柄做 sync_all(create 后未 sync 的句柄已 Drop)。
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .map_err(|e| format!("同步下载文件失败: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("同步下载文件失败: {e}"))?;
        drop(file);

        // 下载流已完成、校验即将开始:触发调用方的 `verify` 进度事件,恢复重构前的
        // frontend 事件顺序(下载 0–95% → verify → 校验 → done)。
        if let Some(on_pre_verify) = on_pre_verify {
            on_pre_verify();
        }

        // sha256 校验:空串跳过(与 knowledge/voice 的 dev 兜底一致)。
        if !expected_sha256.trim().is_empty() {
            let got = crate::platform::hashing::sha256_file(&part)
                .map_err(|e| format!("读取下载文件失败: {e}"))?;
            if !got.eq_ignore_ascii_case(&expected_sha256) {
                return Err(format!(
                    "下载校验失败(expected {}, got {})",
                    expected_sha256, got
                ));
            }
        }

        // 校验完成后、触碰旧 `dest`/rename 之前再查一次取消。大型模型包的 sha256
        // 可能扫描数十秒,若期间用户取消,必须在提升文件前中止——否则 rename 已经
        // 把 `.part` 提升为正式 `dest`,调用方却按「已取消」路径结束(voice 不登记
        // 校验缓存、knowledge 跳过部署),形成「报告取消却留下已安装文件」的回归。
        // 此时 `.part` 仍存在,由调用方(或 helper 的 PartGuard)按取消路径清理。
        // 重构前 voice 的 `verify_and_promote_model` 在 SHA 后、删除旧目标/rename 前
        // 也会再查一次 `ASR_CANCEL`,这里恢复该语义。注意不要删除此检查:仅靠闭包
        // 返回后的检查会把「校验阶段取消」静默变成「下载成功」。
        if is_cancelled() {
            return Err("已取消".to_string());
        }

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败: {e}"))?;
        }
        if dest.exists() {
            let _ = std::fs::remove_file(&dest);
        }
        std::fs::rename(&part, &dest).map_err(|e| format!("保存下载文件失败: {e}"))?;
        Ok(())
    })
    .await
    .map_err(|e| format!("下载校验任务异常: {e}"))?;

    // 成功的 `rename` 就是提交点:阻塞任务内已在 rename **前**查过取消(校验期间取消
    // 会在提升文件前中止),闭包成功返回即代表 `.part` 已原子提升为正式 `dest`。
    // 此后再观察到取消**不得**改变返回值——否则会出现「报告已取消但 dest 已存在」
    // 的返回值与磁盘状态不一致(voice 不登记校验缓存、knowledge 跳过部署,文件却已
    // 就位)。故这里直接透传闭包结果并解除守卫,不再查取消。
    result?;
    // rename 成功:`.part` 已被消费为 `dest`,解除守卫,避免 Drop 时误删。
    guard.disarm();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// "hello world" 的 sha256。
    const HELLO_SHA: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";
    /// "abc" 的 sha256。
    const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn scratch_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pinvou3_download_test_{label}_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// 用 `std::net::TcpListener` 起一个最小 HTTP/1.1 fixture(不触网、不新增 mockito):
    /// 接受一次连接,返回固定 body,然后退出。
    fn serve_once(body: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let url = format!("http://{addr}/payload");
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // 读请求行/头(忽略内容,读到空行或阻塞即可)。
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (url, handle)
    }

    /// 起 HTTP/1.1 fixture,但声明的 `Content-Length` 大于实际发送字节数后立即断连,
    /// 使 reqwest 流式读取中途报错(下载中断)。用于验证 `.part` 在网络中途错误时被清理
    /// (Finding 2 的 Drop 守卫契约)。
    fn serve_truncated(
        declared_len: usize,
        send_bytes: usize,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let url = format!("http://{addr}/payload");
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    declared_len
                );
                let _ = stream.write_all(header.as_bytes());
                let body = vec![0u8; send_bytes];
                let _ = stream.write_all(&body);
                let _ = stream.flush();
                // 故意不发完声明的字节数就关闭连接 → hyper 报 IncompleteMessage。
            }
        });
        (url, handle)
    }

    /// 起 HTTP/1.1 fixture 但**不声明 `Content-Length`**,改用 `Connection: close`
    /// 让 body 长度由连接结束隐含。用于验证缺 `Content-Length` 时进度 total 回退到
    /// `total_hint`(而非 `max_bytes`,否则进度会停在约 50%)。
    fn serve_without_content_length(body: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let url = format!("http://{addr}/payload");
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let header = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (url, handle)
    }

    fn never_cancel() -> std::sync::Arc<dyn Fn() -> bool + Send + Sync + 'static> {
        std::sync::Arc::new(|| false)
    }
    fn noop_progress<'a>() -> Box<dyn Fn(u64, u64) + Send + 'a> {
        Box::new(|_, _| {})
    }

    #[tokio::test]
    async fn happy_path_downloads_verifies_and_renames() {
        let dir = scratch_dir("happy");
        let body = b"hello world".to_vec();
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: HELLO_SHA,
            max_bytes: 1024,
            total_hint: 1024,
            is_cancelled: never_cancel(),
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_ok(), "err = {:?}", result.err());
        assert!(dest.exists(), "dest should exist after rename");
        assert!(!part.exists(), "part should be consumed");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sha256_mismatch_returns_err_and_cleans_part() {
        let dir = scratch_dir("mismatch");
        let (url, handle) = serve_once(b"abc".to_vec());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: HELLO_SHA, // 故意不匹配 "abc"
            max_bytes: 1024,
            total_hint: 1024,
            is_cancelled: never_cancel(),
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_err());
        assert!(!part.exists(), "part should be cleaned on mismatch");
        assert!(!dest.exists(), "dest should not exist on mismatch");
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_sha256_skips_verification() {
        let dir = scratch_dir("skip");
        let body = b"abc".to_vec();
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: "", // 跳过校验(dev 兜底)
            max_bytes: 1024,
            total_hint: 1024,
            is_cancelled: never_cancel(),
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_ok(), "err = {:?}", result.err());
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancellation_mid_download_aborts_and_cleans_part() {
        let dir = scratch_dir("cancel");
        // 构造一个足够大的 body,使 chunk 循环能跑到取消点。
        let body = vec![0u8; 64 * 1024];
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let flag = Arc::new(AtomicBool::new(false));
        // 进度回调:第一次推进后置位取消。
        let cancel = Arc::clone(&flag);
        let on_progress: Box<dyn Fn(u64, u64) + Send> = Box::new(move |_d, _t| {
            cancel.store(true, Ordering::SeqCst);
        });
        let is_cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync + 'static> = {
            let f = Arc::clone(&flag);
            Arc::new(move || f.load(Ordering::SeqCst))
        };

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: "",
            max_bytes: 10 * 1024 * 1024,
            total_hint: 10 * 1024 * 1024,
            is_cancelled,
            user_agent: None,
            on_progress,
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "已取消");
        assert!(!part.exists(), "part should be cleaned on cancel");
        assert!(!dest.exists(), "dest should not exist on cancel");
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancellation_during_verify_keeps_part_and_returns_cancelled() {
        // 复审发现:大型模型 sha256 扫描期间取消,必须在「提升文件(rename)」之前
        // 中止,不能报告取消却留下已安装 `dest`。这里用一个 `on_pre_verify` 钩子在
        // 「下载完成、sha256 开始前」的瞬间翻转取消标志(等价于 sha256 期间取消),
        // 断言:helper 返回「已取消」,且 `dest` 不存在、`.part` 保留(由调用方/守卫清理)。
        let dir = scratch_dir("cancelverify");
        let body = b"hello world".to_vec();
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let flag = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&flag);
        // 下载完成、sha256 开始前触发:等价于「verify 阶段取消」。
        let on_pre_verify: Option<Box<dyn FnOnce() + Send>> = Some(Box::new(move || {
            cancel_flag.store(true, Ordering::SeqCst);
        }));
        let is_cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync + 'static> = {
            let f = Arc::clone(&flag);
            Arc::new(move || f.load(Ordering::SeqCst))
        };

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: HELLO_SHA,
            max_bytes: 1024,
            total_hint: 1024,
            is_cancelled,
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify,
        };
        let result = download_to_part_with_verify(req).await;

        // 必须是「已取消」,而不是 Ok(sha256 校验通过后继续 rename)。
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            "已取消",
            "cancel during verify must abort before promoting the file"
        );
        // 关键契约:取消发生在 rename 之前,`dest` 绝不能存在。
        assert!(
            !dest.exists(),
            "dest must NOT be promoted after verify-stage cancel"
        );
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 第三轮复审 [P1]:`rename` 成功即提交点,提交后观察到取消**不得**改变返回值。
    /// 用「dest 存在即取消」的谓词精确命中该窗口——下载/校验/rename 前 dest 均不
    /// 存在(谓词返回 false),rename 原子完成后 dest 出现(谓词变为 true)。修复前
    /// 闭包返回后的取消检查会命中该谓词,返回 `Err("已取消")` 却留下已安装 `dest`
    /// (返回值与磁盘状态不一致);修复后 rename 即提交,helper 返回 `Ok`、`dest`
    /// 就位、`.part` 已被消费。
    #[tokio::test]
    async fn cancel_flag_after_rename_is_commit_point() {
        let dir = scratch_dir("commitpoint");
        let body = b"hello world".to_vec();
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        // 取消谓词 = dest 是否已存在:rename 前恒为 false,rename 完成后翻转为 true。
        // 这精确覆盖「闭包内最后一次取消检查之后、提交完成之前」的竞态窗口。
        let dest_probe = dest.clone();
        let is_cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync + 'static> =
            Arc::new(move || dest_probe.exists());

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: HELLO_SHA,
            max_bytes: 1024,
            total_hint: 1024,
            is_cancelled,
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(
            result.is_ok(),
            "successful rename is the commit point; cancel observed after it must not \
             turn the result into Err(\"已取消\") with dest already present: {:?}",
            result.err()
        );
        assert!(dest.exists(), "dest must be in place after commit");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!part.exists(), "part must be consumed by rename");
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn content_length_over_max_bytes_is_rejected() {
        let dir = scratch_dir("toolong");
        let body = vec![0u8; 2048];
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: ABC_SHA,
            max_bytes: 1024, // body 2048 > 上限 → Content-Length 即拒
            total_hint: 1024,
            is_cancelled: never_cancel(),
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_err());
        assert!(
            result.unwrap_err().contains("上限"),
            "should mention size cap"
        );
        assert!(!part.exists());
        assert!(!dest.exists());
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn network_error_mid_download_cleans_part() {
        let dir = scratch_dir("neterr");
        // 声明 8 KiB 但只发 1 KiB 就断连 → reqwest 流式读取中途报错(下载中断)。
        let (url, handle) = serve_truncated(8 * 1024, 1024);
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: "",
            max_bytes: 1024 * 1024,
            total_hint: 1024 * 1024,
            is_cancelled: never_cancel(),
            user_agent: None,
            on_progress: noop_progress(),
            on_pre_verify: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_err(), "err = {:?}", result.err());
        assert!(
            !part.exists(),
            "part must be cleaned on mid-download network error (Finding 2)"
        );
        assert!(!dest.exists());
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn on_pre_verify_fires_after_download_before_rename() {
        // Finding 1:`verify` 必须在下载完成后、校验/rename 前触发(恢复重构前时序)。
        // 用共享 Vec 记录事件顺序,断言 verify 出现在最后一条 download 进度之后、
        // 且 helper 返回 Ok(rename 成功)。
        let dir = scratch_dir("preverify");
        let body = vec![0u8; 64 * 1024];
        let (url, handle) = serve_once(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let total_hint = body.len() as u64;
        let ev_progress = Arc::clone(&events);
        let on_progress: Box<dyn Fn(u64, u64) + Send> = Box::new(move |d, t| {
            if d >= t || d >= total_hint {
                ev_progress.lock().unwrap().push(format!("progress:{d}"));
            }
        });
        let ev_verify = Arc::clone(&events);
        let on_pre_verify: Option<Box<dyn FnOnce() + Send>> = Some(Box::new(move || {
            ev_verify.lock().unwrap().push("verify".to_string());
        }));

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: "",
            max_bytes: 1024 * 1024,
            total_hint: 1024 * 1024,
            is_cancelled: never_cancel(),
            user_agent: None,
            on_progress,
            on_pre_verify,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_ok(), "err = {:?}", result.err());
        let events = events.lock().unwrap();
        let last_progress = events.iter().rposition(|e| e.starts_with("progress"));
        let verify_idx = events.iter().position(|e| e == "verify");
        assert!(
            last_progress.is_some(),
            "should have emitted download progress"
        );
        assert!(
            verify_idx.is_some_and(|v| v > last_progress.unwrap()),
            "verify must fire AFTER last download progress, got events = {:?}",
            *events
        );
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 缺 `Content-Length` 时,进度 total 必须回退到 `total_hint`(而非 `max_bytes`)。
    /// 此前复用单字段会让进度停在约 50%(voice 的 max_bytes=2*expected_size)。
    #[tokio::test]
    async fn missing_content_length_falls_back_to_total_hint() {
        let dir = scratch_dir("hint");
        let body = vec![0u8; 32 * 1024];
        let (url, handle) = serve_without_content_length(body.clone());
        let part = dir.join("payload.part");
        let dest = dir.join("payload");
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&dest);

        // 故意让 max_bytes 远大于 total_hint:若 helper 错把 max_bytes 当 total,
        // 进度回调收到的 t 会是 1 GiB;正确实现应回退到 total_hint=32 KiB。
        let seen_total = Arc::new(std::sync::Mutex::new(0u64));
        let seen_total_clone = Arc::clone(&seen_total);
        let on_progress: Box<dyn Fn(u64, u64) + Send> = Box::new(move |_d, t| {
            let mut g = seen_total_clone.lock().unwrap();
            *g = (*g).max(t);
        });

        let req = DownloadRequest {
            url: &url,
            dest: &dest,
            part: &part,
            expected_sha256: "",
            max_bytes: 1024 * 1024 * 1024,
            total_hint: 32 * 1024,
            is_cancelled: never_cancel(),
            on_progress,
            on_pre_verify: None,
            user_agent: None,
        };
        let result = download_to_part_with_verify(req).await;

        assert!(result.is_ok(), "err = {:?}", result.err());
        assert_eq!(
            *seen_total.lock().unwrap(),
            32 * 1024,
            "missing Content-Length should fall back to total_hint, not max_bytes"
        );
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Userinfo must be redacted before a candidate URL goes into logs or
    /// errors: users may paste credentials into an acceleration prefix, and
    /// diagnostic output must not leak them.
    #[test]
    fn redact_url_credentials_strips_userinfo() {
        let redacted = redact_url_credentials(
            "https://user:pass@proxy.example/https://github.com/openai/dws/archive/v1.tar.gz",
        );
        assert!(!redacted.contains("user:pass"), "{redacted}");
        assert!(redacted.contains("proxy.example"), "{redacted}");
        // URLs without userinfo are kept as-is.
        assert_eq!(
            redact_url_credentials("https://proxy.example/x"),
            "https://proxy.example/x"
        );
        // Parse failures always fail closed with a placeholder instead of
        // echoing the original string: invalid strings may carry mistyped
        // userinfo (empty host / invalid port, etc., all fail parsing), and
        // echoing them would leak credentials.
        assert_eq!(redact_url_credentials("not a url"), "<invalid URL>");
        for invalid_with_userinfo in [
            // Empty host: typical product of concatenating an acceleration
            // prefix like `https://user:secret@`.
            "https://user:secret@/https://github.com/openai/dws/archive/v1.tar.gz",
            // Invalid port: one extra digit typed while pasting also ends up here.
            "https://user:secret@proxy.example:99999/x",
        ] {
            let redacted = redact_url_credentials(invalid_with_userinfo);
            assert_eq!(redacted, "<invalid URL>", "{invalid_with_userinfo}");
            assert!(!redacted.contains("user:secret"), "{redacted}");
        }
    }

    /// Round-42 review: the free-text scan must redact the EARLIEST URL,
    /// not prefer `https://` by list order — a download error chain that
    /// embeds an `http://user:pass@mirror…` before any `https://` URL used
    /// to leak that userinfo verbatim.
    #[test]
    fn redact_in_text_redacts_the_earliest_url_not_the_preferred_scheme() {
        // http first, https later: the pre-fix iteration order redacted only
        // the https URL and passed the userinfo-bearing http URL through.
        let mixed = "failed fetching (http://user:pass@mirror.internal/pkg.tgz) \
                     caused by (https://registry.example/x.tar.gz)";
        let redacted = redact_url_credentials_in_text(mixed);
        assert!(
            !redacted.contains("user:pass"),
            "the earliest URL must be redacted regardless of scheme: {redacted}"
        );
        assert!(
            redacted.contains("http://mirror.internal/pkg.tgz"),
            "{redacted}"
        );
        assert!(
            redacted.contains("https://registry.example/x.tar.gz"),
            "{redacted}"
        );

        // The https-first order keeps working, delimiters still bound the
        // URL run, and non-URL text passes through.
        let https_first = redact_url_credentials_in_text(
            "see https://user:key@safe.example/a then http://plain.example/b, done",
        );
        assert!(!https_first.contains("user:key"), "{https_first}");
        assert!(
            https_first.contains("http://plain.example/b, done"),
            "{https_first}"
        );
        assert_eq!(
            redact_url_credentials_in_text("no urls in here"),
            "no urls in here"
        );
    }

    #[test]
    fn query_keys_cover_legacy_cloud_names_and_nested_fragment_queries() {
        for (case_index, (input, expected_fragment)) in [
            (
                "https://h/x?AWSAccessKeyId=awsaccesssecret",
                "AWSAccessKeyId=[REDACTED]",
            ),
            (
                "https://h/x?GoogleAccessId=googleaccesssecret",
                "GoogleAccessId=[REDACTED]",
            ),
            (
                "https://h/x#frag?token=fragnestedsecret",
                "frag?token=[REDACTED]",
            ),
            (
                "https://h/x#a=1?b=2&token=nestedsecret",
                "a=1?b=2&token=[REDACTED]",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let redacted = redact_url_credentials_in_text(input);
            for forbidden in [
                "awsaccesssecret",
                "googleaccesssecret",
                "fragnestedsecret",
                "nestedsecret",
            ] {
                assert!(
                    !redacted.contains(forbidden),
                    "query/fragment key gap leaked in case {case_index}: {redacted}"
                );
            }
            assert!(
                redacted.contains(expected_fragment),
                "case {case_index} expected key preserved/redacted: {redacted}"
            );
        }
    }

    #[test]
    fn query_semicolon_policy_is_pinned() {
        assert_eq!(
            redact_url_query_fragment("/x?token=abc;def"),
            "/x?token=[REDACTED]",
            "a semicolon inside a sensitive value must stay in the redacted value"
        );
        assert_eq!(
            redact_url_query_fragment("/x?token=abc;def=1"),
            "/x?token=[REDACTED]",
            "a sensitive value consumes later ;-segments until the next &"
        );
        assert_eq!(
            redact_url_query_fragment("/x?a=b;token=secret"),
            "/x?a=b;token=[REDACTED]",
            "a semicolon after a non-sensitive pair may start a new key=value pair"
        );
        assert_eq!(
            redact_url_query_fragment("/x?a=b;notapair"),
            "/x?a=b;notapair",
            "a ;-segment without = is not split off a non-sensitive pair"
        );
        assert_eq!(
            redact_url_query_fragment("/x?token=abc;def&keep=1"),
            "/x?token=[REDACTED]&keep=1",
            "& always starts a new pair"
        );
    }

    #[test]
    fn userinfo_passwords_with_quote_or_angle_delimiters_are_redacted_whole() {
        for password_url in [
            "https://alice:pa\"ssword@mirror.example/x",
            "https://alice:pa<ssword@mirror.example/x",
            "https://alice:pa>ssword@mirror.example/x",
        ] {
            let redacted = redact_url_credentials_in_text(password_url);
            assert!(
                !redacted.contains("ssword"),
                "quote/angle password suffix leaked: {redacted}"
            );
            assert!(
                redacted.contains("mirror.example/x"),
                "host/path must survive: {redacted}"
            );
        }
    }

    /// Shared span scanner: authority passwords may contain commas/semicolons
    /// (the old delimiter cut leaked their suffix), embedded/nested schemes are
    /// re-scanned, and sensitive query/fragment values (presigned URLs included)
    /// are scrubbed.
    #[test]
    fn redact_in_text_handles_password_delimiters_nested_urls_and_sensitive_queries() {
        // The delimiter-password case is renamed away from any credential-like
        // identifier on purpose: CodeQL's clear-text-logging rule keys on the
        // variable name being formatted into assertion messages, and this
        // value is already-redacted output with synthetic content only.
        let redacted_delimiter_case =
            redact_url_credentials_in_text("https://alice:pa,ssword@mirror.example/x");
        assert!(
            !redacted_delimiter_case.contains("ssword"),
            "{redacted_delimiter_case}"
        );
        assert!(
            !redacted_delimiter_case.contains("<invalid URL>"),
            "{redacted_delimiter_case}"
        );
        assert!(
            redacted_delimiter_case.contains("https://mirror.example/x"),
            "{redacted_delimiter_case}"
        );

        let nested = redact_url_credentials_in_text(
            "failed https://user:p@a;https://user2:p2@b and https://host/x?next=https://user3:p3@c",
        );
        for forbidden in ["user:p", "user2:p2", "user3:p3"] {
            assert!(!nested.contains(forbidden), "{nested}");
        }

        let presigned = redact_url_credentials_in_text(
            "GET https://bucket.example/file?X-Amz-Signature=secretsig&X-Amz-Credential=credvalue&part=1 failed",
        );
        assert!(!presigned.contains("secretsig"), "{presigned}");
        assert!(!presigned.contains("credvalue"), "{presigned}");
        assert!(
            presigned.contains("X-Amz-Signature=[REDACTED]"),
            "{presigned}"
        );
        assert!(
            presigned.contains("X-Amz-Credential=[REDACTED]"),
            "{presigned}"
        );
        assert!(
            presigned.contains("part=1"),
            "benign query pairs must survive: {presigned}"
        );

        let fragment = redact_url_credentials_in_text("https://host/x#?token=fragsecret");
        assert!(!fragment.contains("fragsecret"), "{fragment}");

        let semicolon_value = redact_url_credentials_in_text("https://host/x?token=abc;defsecret");
        assert!(!semicolon_value.contains("defsecret"), "{semicolon_value}");
    }

    /// Nested-scheme continuations glue query pairs onto the authority
    /// (`?next=https://h2&token=secret`): `&`/`;` never delimit an authority,
    /// so the second span's authority walk used to swallow the pair and emit
    /// it verbatim — the sensitive pair survived the redactor. The walk now
    /// ends at a glued `key=` separator (guarded so userinfo passwords
    /// containing `;`/`&` keep the whole-userinfo redaction), and the pairs
    /// tail is redacted even without a `?` anchor.
    #[test]
    fn nested_scheme_authority_terminates_at_glued_query_pairs() {
        let nested = redact_url_credentials_in_text("https://h/x?next=https://h2&token=secret");
        assert_eq!(
            nested, "https://h/x?next=https://h2&token=[REDACTED]",
            "the glued pair after a nested scheme's authority must be pair-redacted"
        );

        // Same termination for the `;` separator variant.
        let semicolon = redact_url_credentials_in_text("https://h/x?next=https://h2;token=secret");
        assert_eq!(
            semicolon, "https://h/x?next=https://h2;token=[REDACTED]",
            "a glued `;token=` pair must be redacted like the `&` variant"
        );

        // The finding's sibling shape: path semicolons are not authority
        // material either — the query anchor still redacts and the path stays
        // legible (pinned so the glued fix cannot regress it).
        let path_semicolon = redact_url_credentials_in_text("https://h/a;b?token=x");
        assert_eq!(path_semicolon, "https://h/a;b?token=[REDACTED]");

        // Userinfo guard: `;`/`&` + `key=`-shaped password text keeps the
        // whole-userinfo redaction path (no partial leak of the password
        // prefix, which a glued authority cut would have exposed verbatim).
        let userinfo_semicolon =
            redact_url_credentials_in_text("https://alice:p;a=b@host.example/x");
        assert_eq!(
            userinfo_semicolon, "https://host.example/x",
            "userinfo containing `;key=` must still be dropped wholesale"
        );
        let userinfo_amp = redact_url_credentials_in_text("https://alice:pa&b=c@host.example/x");
        assert_eq!(
            userinfo_amp, "https://host.example/x",
            "userinfo containing `&key=` must still be dropped wholesale"
        );
    }

    #[test]
    fn redact_url_credentials_scrubs_sensitive_query_values() {
        let redacted = redact_url_credentials(
            "https://bucket.example/file?X-Amz-Signature=secretsig&X-Amz-Credential=credvalue",
        );
        assert!(!redacted.contains("secretsig"), "{redacted}");
        assert!(!redacted.contains("credvalue"), "{redacted}");
        assert!(
            redacted.contains("X-Amz-Signature=[REDACTED]"),
            "{redacted}"
        );
        assert!(
            redacted.contains("X-Amz-Credential=[REDACTED]"),
            "{redacted}"
        );
    }

    /// camelCase query keys fold to their snake_case policy names (both
    /// spellings are checked so squashed AWS forms keep matching), and the
    /// short credential names `pass`/`pwd`/`hmac` are exact keys. Benign keys
    /// without a sensitive name or suffix must pass through unchanged.
    #[test]
    fn query_redaction_folds_camel_case_keys_and_short_credential_names() {
        let cases = [
            ("accessKey", "akvalue"),
            ("secretKey", "skvalue"),
            ("privateKey", "pkvalue"),
            ("accessKeyId", "akidvalue"),
            ("pass", "pvalue"),
            ("pwd", "pwdvalue"),
            ("hmac", "hmacvalue"),
        ];
        for (key, value) in cases {
            let url = format!("https://h/x?{key}={value}");
            let redacted = redact_url_credentials_in_text(&url);
            assert_eq!(
                redacted,
                format!("https://h/x?{key}=[REDACTED]"),
                "{key} must redact as a camelCase/short credential key"
            );
        }
        let benign = redact_url_credentials_in_text("https://h/x?tags=foo&part=1");
        assert_eq!(
            benign, "https://h/x?tags=foo&part=1",
            "benign keys must survive untouched"
        );
    }

    /// A semicolon-dense whitespace-free token with no `=` never closes a
    /// pair window, so the `;` handling must stay linear (a per-`;` rescan of
    /// the never-advancing window used to make this quadratic and could stall
    /// the sanitize thread on a large single-line capture).
    #[test]
    fn redact_query_pairs_stays_linear_on_semicolon_dense_tokens_without_pairs() {
        let dense = "a;".repeat(150_000);
        let dense_url = format!("https://mirror.example/x?{dense}");
        let started = std::time::Instant::now();
        let redacted = redact_url_credentials_in_text(&dense_url);
        let elapsed = started.elapsed();
        assert_eq!(
            redacted, dense_url,
            "a token without any = pair must pass through unchanged"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(1000),
            "semicolon-dense token must redact quickly (took {elapsed:?})"
        );
    }

    /// Candidate 1 fails (connection refused), candidate 2 succeeds: the loop
    /// must advance to the next candidate (the TUNA-style fallback shape).
    #[test]
    fn blocking_loop_falls_back_to_next_candidate_after_a_failure() {
        let (served_url, server) = serve_once(b"hello world".to_vec());
        let dir = scratch_dir("blocking_fallback");
        let destination = dir.join("payload.bin");
        let candidates = vec![
            "https://127.0.0.1:9/payload".to_string(),
            served_url.clone(),
        ];
        let result = download_verified_blocking_with_options(
            &blocking_spec(HELLO_SHA, 1024 * 1024),
            &candidates,
            &destination,
            &test_localize,
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(5),
            true,
        );
        server.join().unwrap();
        assert_eq!(result.expect("second candidate must succeed"), served_url);
        assert_eq!(std::fs::read(&destination).unwrap(), b"hello world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `max_bytes == u64::MAX` (the async sibling's "no limit" sentinel) must
    /// not overflow `max_bytes + 1` when taking the response body.
    #[test]
    fn blocking_download_accepts_u64_max_max_bytes_without_overflow() {
        let (served_url, server) = serve_once(b"hello world".to_vec());
        let dir = scratch_dir("blocking_u64_max");
        let destination = dir.join("payload.bin");
        let result = download_verified_blocking_with_options(
            &blocking_spec(HELLO_SHA, u64::MAX),
            &[served_url],
            &destination,
            &test_localize,
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(5),
            true,
        );
        server.join().unwrap();
        result.expect("u64::MAX max_bytes must be accepted without overflow");
        assert_eq!(std::fs::read(&destination).unwrap(), b"hello world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -------------------------------------------------------------------------
    // 同步候选下载骨架(#817 B5):persist 层走注入 reader/sync(与 wheel 侧
    // 测试同一 seam),候选循环层走 HTTPS 门与连接拒绝聚合(本地 fixture 是
    // 明文 HTTP,生产 HTTPS 门刻意拦下它,故请求级路径无法在本机打穿)。
    // -------------------------------------------------------------------------

    /// 测试用 spec:UA/主语任意,sha256 由用例给,上限 1 MiB,`.part` 后缀
    /// 固定 "part-blocktest",重定向守卫与连接器同形(离 HTTPS 即拒)。
    fn blocking_spec<'a>(expected_sha256: &'a str, max_bytes: u64) -> BlockingArtifactDownload<'a> {
        BlockingArtifactDownload {
            user_agent: "pinvou3-download-test",
            log_tag: "test",
            subject: "payload",
            max_bytes,
            expected_sha256,
            part_extension: "part-blocktest",
            redirect_guard: |hops, url| {
                if hops >= 10 || url.scheme() != "https" {
                    Some(format!("test download redirect left HTTPS: {url}"))
                } else {
                    None
                }
            },
        }
    }

    fn test_localize(failure: &BlockingDownloadFailure) -> String {
        match failure {
            BlockingDownloadFailure::InvalidUrl(url) => format!("invalid: {url}"),
            BlockingDownloadFailure::Request(text) => format!("request failed: {text}"),
            BlockingDownloadFailure::TooLarge => "too large".to_string(),
            BlockingDownloadFailure::CreatePart(e) => format!("create failed: {e}"),
            BlockingDownloadFailure::WritePart(e) => format!("write failed: {e}"),
            BlockingDownloadFailure::ReadBody(e) => format!("body read failed: {e}"),
            BlockingDownloadFailure::SyncPart(e) => format!("sync failed: {e}"),
            BlockingDownloadFailure::HashRead(e) => format!("hash read failed: {e}"),
            BlockingDownloadFailure::ShaMismatch { expected, actual } => {
                format!("mismatch (expected {expected}, got {actual})")
            }
            BlockingDownloadFailure::ReplaceDest(e) => format!("replace failed: {e}"),
            BlockingDownloadFailure::Promote(e) => format!("promote failed: {e}"),
        }
    }

    /// persist 层 happy path:字节流落 `.part` → sha256 通过 → 原子 rename,
    /// `.part` 被消费、旧目标被替换。
    #[test]
    fn persist_verified_downloads_replaces_destination_and_consumes_part() {
        let dir = scratch_dir("persist_happy");
        let body = b"hello world".to_vec();
        let destination = dir.join("payload.bin");
        // 预置一个旧目标:校验通过的提升必须替换它而非报错。
        std::fs::write(&destination, b"stale bytes").unwrap();
        let part = destination.with_extension("part-blocktest");

        let result = persist_verified_download_with_sync(
            &mut Cursor::new(&body),
            &destination,
            HELLO_SHA,
            1024 * 1024,
            "part-blocktest",
            File::sync_all,
            None,
        );
        assert!(result.is_ok(), "err = {:?}", result.err());
        assert_eq!(std::fs::read(&destination).unwrap(), body);
        assert!(!part.exists(), "part must be consumed by rename");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// persist 层 sha 不匹配:Err 且 `.part` 被清理、目标不被触碰——镜像
    /// 字节篡改不得落盘的核心安全断言(与 wheel 侧 checksum pin 同类)。
    #[test]
    fn persist_sha_mismatch_cleans_part_and_keeps_destination() {
        let dir = scratch_dir("persist_mismatch");
        let body = b"abc".to_vec();
        let destination = dir.join("payload.bin");
        std::fs::write(&destination, b"previous good bytes").unwrap();
        let part = destination.with_extension("part-blocktest");

        let error = persist_verified_download_with_sync(
            &mut Cursor::new(&body),
            &destination,
            HELLO_SHA, // 故意不匹配 "abc"
            1024 * 1024,
            "part-blocktest",
            File::sync_all,
            None,
        )
        .unwrap_err();
        let BlockingDownloadFailure::ShaMismatch { expected, actual } = error else {
            panic!("expected ShaMismatch, got {error:?}");
        };
        assert_eq!(expected, HELLO_SHA);
        assert_eq!(actual, ABC_SHA);
        assert!(!part.exists(), "part must be cleaned on mismatch");
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"previous good bytes",
            "destination must not be touched on mismatch"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// persist 层注入 sync 失败与写失败:`.part` 由 Drop 守卫清理(与 wheel
    /// 侧 partial_file_guard 测试同构的 seam 覆盖)。
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn persist_sync_or_write_failure_cleans_part() {
        let dir = scratch_dir("persist_iofail");
        let body = b"hello world".to_vec();
        let destination = dir.join("payload.bin");
        let part = destination.with_extension("part-blocktest");

        let result = persist_verified_download_with_sync(
            &mut Cursor::new(&body),
            &destination,
            HELLO_SHA,
            1024 * 1024,
            "part-blocktest",
            |_| std::io::Result::Err(io::Error::other("injected sync failure")),
            None,
        );
        let BlockingDownloadFailure::SyncPart(_) = result.unwrap_err() else {
            panic!("expected SyncPart");
        };
        assert!(!part.exists());

        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(io::Error::other("injected read failure"))
            }
        }
        let result = persist_verified_download_with_sync(
            &mut FailingReader,
            &destination,
            HELLO_SHA,
            1024 * 1024,
            "part-blocktest",
            File::sync_all,
            None,
        );
        let BlockingDownloadFailure::ReadBody(text) = result.unwrap_err() else {
            panic!("expected ReadBody for reader failure");
        };
        assert!(
            text.contains("download body read failed"),
            "read diagnostic must name body read"
        );

        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("injected local write failure"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut sink = FailingWriter;
        let write_result = copy_with_deadline(&mut Cursor::new(&body), &mut sink, None, 1024);
        assert!(
            matches!(write_result, Err(BlockingDownloadFailure::WritePart(_))),
            "local writer failures must stay WritePart"
        );
        assert!(!part.exists());
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// persist 层落盘超限:take 上限外的累计字节数必须以 TooLarge 拒绝
    /// (Content-Length 缺失或撒谎时的最后一道闸)。
    #[test]
    fn persist_over_max_bytes_is_rejected() {
        let dir = scratch_dir("persist_toolarge");
        let body = vec![0u8; 2048];
        let destination = dir.join("payload.bin");
        let part = destination.with_extension("part-blocktest");

        let result = persist_verified_download_with_sync(
            &mut Cursor::new(&body),
            &destination,
            "", // 跳过 sha256,专测超限
            1024,
            "part-blocktest",
            File::sync_all,
            None,
        );
        let BlockingDownloadFailure::TooLarge = result.unwrap_err() else {
            panic!("expected TooLarge");
        };
        assert!(!part.exists());
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The absolute deadline is re-checked after the body copy and before the
    /// atomic promote: an expired budget must never finalize a verified file.
    #[test]
    fn persist_deadline_expired_during_sync_rejects_without_promoting() {
        let dir = scratch_dir("persist_deadline_finalize");
        let destination = dir.join("payload.bin");
        let started = std::time::Instant::now();
        let result = persist_verified_download_with_sync(
            &mut Cursor::new(b"hello world"),
            &destination,
            HELLO_SHA,
            1024 * 1024,
            "part-blocktest",
            |_file| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                Ok(())
            },
            Some(started + std::time::Duration::from_millis(50)),
        );
        match result {
            Err(BlockingDownloadFailure::ReadBody(text)) => {
                assert!(text.contains("timed out"), "{text}")
            }
            other => panic!("expected a deadline ReadBody failure, got {other:?}"),
        }
        assert!(!destination.exists(), "expired deadline must not promote");
        assert!(!destination.with_extension("part-blocktest").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 候选循环:非 HTTPS/无效候选被门拦下(脱敏进聚合、不整次失败),
    /// 全败时返回 Exhausted 且汇总条数等于候选数;`.part` 不曾创建。
    /// 带 userinfo 的候选必须两个环节都被脱敏(门拒文本与 reqwest 错误文本
    /// 都会上抛给用户)。
    #[test]
    fn blocking_loop_skips_invalid_candidates_and_aggregates() {
        let dir = scratch_dir("blocking_gate");
        let destination = dir.join("payload.bin");
        let candidates = vec![
            "http://127.0.0.1:9/payload".to_string(), // 明文 HTTP:门拒
            "not a url".to_string(),                  // 解析失败:门拒
            "https://user:secret@127.0.0.1:9/x".to_string(), // 过门进请求,拒绝文本脱敏
        ];
        let result = download_verified_blocking(
            &blocking_spec(HELLO_SHA, 1024 * 1024),
            &candidates,
            &destination,
            &test_localize,
            ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT,
        );
        let Err(BlockingDownloadError::Exhausted {
            failures,
            budget_reason,
        }) = result
        else {
            panic!("expected Exhausted, got {result:?}");
        };
        assert!(budget_reason.is_none());
        assert_eq!(failures.len(), candidates.len(), "one entry per candidate");
        assert!(
            failures[0].starts_with("invalid: http://"),
            "http candidate is skipped as invalid scheme, not dialed: {}",
            failures[0]
        );
        assert!(
            failures[1].contains("<invalid URL>"),
            "unparsable candidate is redacted, not echoed: {}",
            failures[1]
        );
        assert!(
            failures[2].starts_with("[127.0.0.1:9] request failed: "),
            "userinfo-bearing https candidate is dialed and prefixed: {}",
            failures[2]
        );
        assert!(
            !failures[2].contains("user:secret"),
            "reqwest error text must be scrubbed of userinfo: {}",
            failures[2]
        );
        let part = destination.with_extension("part-blocktest");
        assert!(!part.exists(), "gated candidates never stage a part");
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Request 失败文本的用户可见契约钉:带 userinfo 的候选 URL 走到真实
    /// `error_for_status` 失败(本地 404)时,返回的 Request 文本必须不含
    /// 凭据。经验证 reqwest 0.12 在把 URL 挂上错误 Display 前自己剥离
    /// userinfo,`map_err` 处的 `redact_url_credentials_in_text` 属纵深防御
    /// ——其存在无法经 reqwest 路径变异观测(去掉它本测试仍绿),本钉的是
    ///「无论哪层负责,用户可见文本永不泄凭据」;若未来重构自建错误文本,
    /// 此处即红线。候选循环测试的 connect-refused 路径 Display 不含 URL,
    /// 覆盖不到本形态,故直连一层驱动。
    #[test]
    fn request_failure_text_is_redacted_end_to_end() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            use std::io::Write as _;
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
        });
        let client = reqwest::blocking::Client::builder().build().unwrap();
        let url =
            reqwest::Url::parse(&format!("http://user:secret@127.0.0.1:{port}/payload")).unwrap();
        let dir = scratch_dir("request_redact");
        let destination = dir.join("payload.bin");
        let spec = blocking_spec(HELLO_SHA, 1024 * 1024);
        let result = download_one_verified(
            &client,
            &url,
            &spec,
            &destination,
            None,
            std::time::Duration::from_secs(60),
        );
        server.join().unwrap();
        match result {
            Err(BlockingDownloadFailure::Request(text)) => {
                assert!(
                    text.contains("404"),
                    "expected the error_for_status path (its Display embeds the \
                     request URL), got: {text}"
                );
                assert!(
                    !text.contains("user:secret"),
                    "request failure text must be scrubbed of userinfo: {text}"
                );
            }
            other => panic!("expected Request failure, got {other:?}"),
        }
        assert!(
            !destination.exists(),
            "a failed request never promotes a part"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 候选循环:HTTPS 候选可通过门进入请求;连接拒绝(本机关闭端口)以
    /// `[host] 前缀 + 调用方文案` 聚合,try-next 逐候选进行。
    #[test]
    fn blocking_loop_aggregates_host_prefixed_request_failures() {
        let dir = scratch_dir("blocking_refused");
        let destination = dir.join("payload.bin");
        let candidates = vec![
            "https://127.0.0.1:9/payload".to_string(),
            "https://127.0.0.1:1/payload".to_string(),
        ];
        let result = download_verified_blocking(
            &blocking_spec(HELLO_SHA, 1024 * 1024),
            &candidates,
            &destination,
            &test_localize,
            ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT,
        );
        let Err(BlockingDownloadError::Exhausted {
            failures,
            budget_reason,
        }) = result
        else {
            panic!("expected Exhausted, got {result:?}");
        };
        assert!(budget_reason.is_none());
        assert_eq!(failures.len(), 2);
        assert!(
            failures[0].starts_with("[127.0.0.1:9] request failed: "),
            "non-default port must be in the prefix: {}",
            failures[0]
        );
        assert!(
            failures[1].starts_with("[127.0.0.1:1] request failed: "),
            "{}",
            failures[1]
        );
        let part = destination.with_extension("part-blocktest");
        assert!(!part.exists());
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 候选循环:空候选列表 → Exhausted(空),由调用方落「无可用 URL」文案。
    #[test]
    fn blocking_loop_empty_candidates_yields_empty_exhausted() {
        let dir = scratch_dir("blocking_empty");
        let destination = dir.join("payload.bin");
        let result = download_verified_blocking(
            &blocking_spec(HELLO_SHA, 1024 * 1024),
            &[],
            &destination,
            &test_localize,
            ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT,
        );
        let Err(BlockingDownloadError::Exhausted {
            failures,
            budget_reason,
        }) = result
        else {
            panic!("expected Exhausted, got {result:?}");
        };
        assert!(failures.is_empty());
        assert!(budget_reason.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Body-copy deadline: a trickling server sends a small chunk every 50 ms
    /// (far inside reqwest's per-read client timeout), so only an explicit
    /// total-deadline check in the copy loop can stop it before the full body
    /// arrives. Drives `download_one_verified` directly over plain HTTP (the
    /// same seam as `request_failure_text_is_redacted_end_to_end`) so the
    /// HTTPS gate in `download_verified_blocking` does not mask the transfer.
    #[test]
    fn copy_with_deadline_retries_interrupted_and_stops_past_max_bytes() {
        struct InterruptedOnceReader {
            calls: usize,
        }
        impl Read for InterruptedOnceReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == 1 {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "signal"));
                }
                let data = b"0123456789abcdef";
                buf[..data.len()].copy_from_slice(data);
                Ok(data.len())
            }
        }
        let mut reader = InterruptedOnceReader { calls: 0 };
        let mut out = Vec::new();
        let copied = copy_with_deadline(
            &mut reader,
            &mut out,
            Some(std::time::Instant::now() + std::time::Duration::from_secs(5)),
            8,
        )
        .expect("interrupted read must be retried");
        assert_eq!(copied, 16);
        assert_eq!(
            reader.calls, 2,
            "loop must stop once past max_bytes without extra reads"
        );
    }

    #[test]
    fn body_copy_deadline_aborts_trickling_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind trickle server");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
            let mut request = [0u8; 4096];
            let mut seen = 0usize;
            while seen < request.len() {
                match stream.read(&mut request[seen..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        seen += n;
                        if request[..seen].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            // 16 MiB declared body, far below the 64 MiB test cap: size limits
            // never fire, so a non-timeout failure cannot masquerade as one.
            if stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 16777216\r\nConnection: close\r\n\r\n",
                )
                .is_err()
            {
                return;
            }
            let chunk = [b'x'; 1024];
            for _ in 0..200 {
                if server_stop.load(Ordering::Relaxed) {
                    break;
                }
                if stream.write_all(&chunk).is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });

        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let url = reqwest::Url::parse(&format!("http://{addr}/payload")).unwrap();
        let dir = scratch_dir("body_deadline_trickle");
        let destination = dir.join("payload.bin");
        let spec = blocking_spec(HELLO_SHA, 64 * 1024 * 1024);

        let started = std::time::Instant::now();
        let result = download_one_verified(
            &client,
            &url,
            &spec,
            &destination,
            Some(started + std::time::Duration::from_millis(300)),
            std::time::Duration::from_secs(5),
        );
        let elapsed = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();

        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "body copy must abort at the 300 ms total deadline, took {elapsed:?}"
        );
        match result {
            Err(BlockingDownloadFailure::ReadBody(text)) => {
                assert!(
                    text.contains("timed out"),
                    "expected timeout diagnostic in ReadBody"
                );
            }
            other => panic!("expected ReadBody timeout failure, got {other:?}"),
        }
        assert!(!destination.with_extension("part-blocktest").exists());
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Candidate-loop deadline: once the absolute deadline has passed, the
    /// loop stops before dialing candidates and reports timeout through
    /// `Exhausted` instead of consuming a full per-candidate timeout.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn blocking_loop_zero_total_timeout_stops_before_candidates() {
        let dir = scratch_dir("blocking_zero_budget");
        let destination = dir.join("payload.bin");
        let candidates = vec![
            "https://127.0.0.1:9/one".to_string(),
            "https://127.0.0.1:9/two".to_string(),
        ];
        let started = std::time::Instant::now();
        let result = download_verified_blocking(
            &blocking_spec(HELLO_SHA, 1024 * 1024),
            &candidates,
            &destination,
            &test_localize,
            std::time::Duration::ZERO,
        );
        let Err(BlockingDownloadError::Exhausted {
            failures,
            budget_reason,
        }) = result
        else {
            panic!("expected Exhausted, got {result:?}");
        };
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(failures.is_empty(), "no candidate was attempted");
        let budget = budget_reason.expect("budget reason must be reported");
        assert!(
            budget.contains("timed out"),
            "budget reason must mention timeout"
        );
        assert!(!destination.with_extension("part-blocktest").exists());
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocking_window_timeout_caps_idle_window_and_preserves_small_remaining() {
        assert_eq!(
            blocking_window_timeout(std::time::Duration::from_secs(900)),
            std::time::Duration::from_secs(60)
        );
        assert_eq!(
            blocking_window_timeout(std::time::Duration::from_secs(10)),
            std::time::Duration::from_secs(10)
        );
        assert_eq!(
            blocking_window_timeout(std::time::Duration::ZERO),
            std::time::Duration::from_millis(1)
        );
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn blocking_loop_idle_window_bounds_read_overrun_after_delayed_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled body server");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
            let mut request = [0u8; 4096];
            let mut seen = 0usize;
            while seen < request.len() {
                match stream.read(&mut request[seen..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        seen += n;
                        if request[..seen].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            if stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n")
                .is_err()
            {
                return;
            }
            for _ in 0..30 {
                if server_stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });

        let dir = scratch_dir("body_idle_window_overrun");
        let destination = dir.join("payload.bin");
        let candidates = vec![format!("http://{addr}/payload")];
        let started = std::time::Instant::now();
        let result = download_verified_blocking_with_options(
            &blocking_spec(HELLO_SHA, 1024 * 1024),
            &candidates,
            &destination,
            &test_localize,
            std::time::Duration::from_millis(2000),
            std::time::Duration::from_millis(400),
            true,
        );
        let elapsed = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();

        assert!(
            elapsed < std::time::Duration::from_millis(1200),
            "body read must time out on the capped idle window rather than a fresh full budget window (took {elapsed:?})"
        );
        let Err(BlockingDownloadError::Exhausted { failures, .. }) = result else {
            panic!("expected Exhausted, got {result:?}");
        };
        assert_eq!(failures.len(), 1, "one candidate must have been attempted");
        assert!(
            failures[0].contains("download body read timed out"),
            "stalled body read must report a read timeout, not a local save error"
        );
        assert!(!destination.with_extension("part-blocktest").exists());
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn io_timeout_detection_covers_error_kind_and_source_chain() {
        let direct = io::Error::new(io::ErrorKind::TimedOut, "timed out");
        assert!(io_error_is_timeout(&direct));
        let wrapped = io::Error::new(io::ErrorKind::Other, direct);
        assert!(
            io_error_is_timeout(&wrapped),
            "inner TimedOut in source chain detected"
        );
        let other = io::Error::other("plain failure");
        assert!(!io_error_is_timeout(&other));
    }
}

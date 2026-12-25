//! 纯文本摄入与字节内容嗅探 / 解码。
//!
//! 负责 `ingest` 中「text」分类（已知文本扩展名）与未知扩展名 / 无扩展名的
//! 内容嗅探兜底：NUL/控制字符判定为二进制、UTF-16(BOM 与无 BOM 强信号)
//! 与 GB18030/GBK 解码、私钥内容侧拦截。解码产物 + 警告交回 facade 的
//! [`IngestResult`]。
//!
//! [`IngestResult`]: super::IngestResult

use std::path::Path;

use super::{IngestResult, binary_placeholder, estimate_tokens, redacted_secret_placeholder};

/// 已知文本扩展名（txt/md/json/csv/...）的摄入：读字节 → 私钥内容兜底 → 统一解码。
pub(super) fn ingest_text(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
) -> IngestResult {
    // 先读字节:严格 UTF-8 直接用;非法 UTF-8(如 GBK 中文 .txt)lossy 还原并标 warning,
    // 而非返回空 markdown —— 中文用户常有非 UTF-8 文本文件,lossy 能保住大部分可读内容。
    // 读字节本身失败才回「读取失败」。
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            return IngestResult::warning(
                "text",
                &basename,
                path,
                byte_size,
                format!("读取失败(可能不是文本): {e}"),
            );
        }
    };
    // 内容侧安全兜底:已知文本扩展名也可能被塞了私钥(如把 id_rsa 改名 id_rsa.txt),
    // 这种情况按 secret 拒绝读取,不进 markdown。
    if pinvou_knowledge::looks_like_secret_material(&bytes) {
        return redacted_secret_placeholder(basename, path_str, byte_size);
    }
    let (content, warning, extraction_incomplete) = decode_text_bytes(&bytes);
    let tokens = content.as_ref().map(|c| estimate_tokens(c)).unwrap_or(0);
    IngestResult {
        kind: "text".into(),
        basename,
        path: path_str,
        markdown: content,
        token_estimate: tokens,
        byte_size,
        warning,
        extraction_incomplete,
    }
}

/// 未知扩展名 / 无扩展名文件的兜底:先嗅探,是文本就当文本读(让模型看到内容),
/// 真二进制才回 binary_placeholder。
///
/// 非 UTF-8 文本优先按 GB18030(兼容 GBK)解码；只有 GB18030 也不合法时才 lossy。
pub(super) fn sniff_text_or_binary(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
) -> IngestResult {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        // 读失败(权限/TOCTOU 等)如实上报,不要误报成「不支持的二进制类型」。
        Err(e) => {
            return IngestResult::warning(
                "binary",
                &basename,
                path,
                byte_size,
                format!("文件读取失败: {e}"),
            );
        }
    };
    // 内容侧安全兜底:无扩展名 / 改名的私钥(id_rsa、server-key 等)在此拦截。
    if pinvou_knowledge::looks_like_secret_material(&bytes) {
        return redacted_secret_placeholder(basename, path_str, byte_size);
    }
    // UTF-16 无 BOM 的 ASCII/混合文本含大量 NUL，本来会被二进制嗅探拒绝；先识别
    // 奇偶字节 NUL 分布的强信号，确认不是 UTF-16 后再执行二进制降级。
    if detect_utf16(&bytes).is_none() && looks_like_binary_sample(&bytes) {
        return binary_placeholder(basename, path_str, byte_size);
    }
    // 判定为文本:统一解码(UTF-8 / UTF-16 / GB18030 / 最终 lossy 兜底)。
    let (content, encoding_warning, extraction_incomplete) = decode_text_bytes(&bytes);
    let tokens = content.as_ref().map(|c| estimate_tokens(c)).unwrap_or(0);
    IngestResult {
        kind: "text".into(),
        basename,
        path: path_str,
        markdown: content,
        token_estimate: tokens,
        byte_size,
        warning: encoding_warning,
        extraction_incomplete,
    }
}

/// 对字节内容做嗅探,判定是文本还是二进制。只看前 `SNIFF_BYTES` 字节即可下结论
/// (NUL / 控制字符都在头部就能判定),**但调用方仍会 `std::fs::read` 整个文件** ——
/// 因为判定为文本时还需要全部字节做解码。`ingest` 入口已用 MAX_FILE_BYTES(50MiB)
/// 挡住超大文件,故整文件读取的内存上界就是 50MiB(解码产物是第二份缓冲,严格
/// UTF-8 峰值约 2 倍;lossy 路径峰值约 7 倍 —— 原始字节 1 倍 + 拥有型替换产物 ≤3 倍
/// + 收尾对该产物再整拷一次 ≤3 倍;UTF-16 约 4-6 倍,峰值仍与该上限同阶有界),安全。
///
/// 算法(业界标准,`file` / `grep -I` / vim 同源):
/// 1. 含 NUL 字节(0x00)→ 二进制(确定性最强,文本文件几乎不会含 NUL);
/// 2. 控制字符(除 `\t \n \r \f`)占比 > 30% → 二进制;
/// 3. 否则 → 文本。
pub(super) fn looks_like_binary_sample(bytes: &[u8]) -> bool {
    const SNIFF_BYTES: usize = 8192;
    let sample = if bytes.len() > SNIFF_BYTES {
        &bytes[..SNIFF_BYTES]
    } else {
        bytes
    };
    if sample.is_empty() {
        return false; // 空文件不当二进制(此处的 sample.is_empty() 判定兜底)
    }
    // NUL 字节 → 二进制(强信号)。
    if sample.contains(&0u8) {
        return true;
    }
    // 控制字符占比:除 \t(0x09) \n(0x0A) \r(0x0D) \f(0x0C) 外的 0x01..=0x1F。
    // > 30% 视为二进制(纯文本通常 < 5%,二进制常 > 50%)。
    let ctrl = sample
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, 0x09 | 0x0A | 0x0D | 0x0C))
        .count();
    ctrl * 10 > sample.len() * 3 // ctrl/sample > 0.3,用整数乘法避浮点
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Utf16Endian {
    Little,
    Big,
}

/// 识别 UTF-16 编码并返回 `(字节序, BOM 长度)`。
///
/// 有 BOM 时是确定性判断；无 BOM 时只接受强信号：至少两个 code unit 的同一侧为 NUL、
/// 覆盖至少一半采样对，且另一侧 NUL 数不到其四分之一。这能接住常见 ASCII/中文混合
/// UTF-16，同时避免仅凭单个 NUL 把普通二进制误判成文本。
///
/// 采样长度按偶数对齐后计算 NUL 分布，但不要求整段字节为偶数长度：奇数长度的
/// 强 UTF-16 信号也要先被识别出来，再由 [`decode_utf16`] 以「字节数不完整」拒绝，
/// 而不是掉进 UTF-8 路径把 NUL 夹杂字节当作完整内容。
fn detect_utf16(bytes: &[u8]) -> Option<(Utf16Endian, usize)> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some((Utf16Endian::Little, 2));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some((Utf16Endian::Big, 2));
    }
    if bytes.len() < 4 {
        return None;
    }

    let sample_len = bytes.len().min(8192) & !1;
    let sample = &bytes[..sample_len];
    let pairs = sample.len() / 2;
    let even_nuls = sample.iter().step_by(2).filter(|&&b| b == 0).count();
    let odd_nuls = sample
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|&&b| b == 0)
        .count();
    let strong = |dominant: usize, other: usize| {
        dominant >= 2 && dominant * 2 >= pairs && dominant > other.saturating_mul(4)
    };

    if strong(odd_nuls, even_nuls) {
        Some((Utf16Endian::Little, 0))
    } else if strong(even_nuls, odd_nuls) {
        Some((Utf16Endian::Big, 0))
    } else {
        None
    }
}

fn decode_utf16(
    bytes: &[u8],
    endian: Utf16Endian,
    bom_len: usize,
) -> (Option<String>, Option<String>, bool) {
    let payload = &bytes[bom_len..];
    let label = match endian {
        Utf16Endian::Little => "UTF-16 LE",
        Utf16Endian::Big => "UTF-16 BE",
    };
    if !payload.len().is_multiple_of(2) {
        return (
            None,
            Some(format!("检测到 {label} 编码,但文件字节数不完整,未读取内容")),
            true,
        );
    }
    let units: Vec<u16> = payload
        .chunks_exact(2)
        .map(|pair| match endian {
            Utf16Endian::Little => u16::from_le_bytes([pair[0], pair[1]]),
            Utf16Endian::Big => u16::from_be_bytes([pair[0], pair[1]]),
        })
        .collect();
    match String::from_utf16(&units) {
        Ok(text) => {
            let bom = if bom_len == 0 { "无 BOM " } else { "" };
            (
                Some(text.trim_start_matches('\u{feff}').to_string()),
                Some(format!("检测到 {bom}{label} 编码,已转换为 UTF-8")),
                false,
            )
        }
        Err(_) => (
            None,
            Some(format!("检测到 {label} 编码,但内容损坏,未读取内容")),
            true,
        ),
    }
}

/// Whether a lossy UTF-8 reading looks like an otherwise-valid UTF-8 stream
/// with one truncated/corrupted sequence, rather than genuine GBK bytes.
///
/// GB18030 accepts most even-length byte streams, so blindly decoding a
/// truncated/corrupted UTF-8 CJK file as GB18030 yields complete-looking
/// mojibake (e.g. UTF-8 "你好" cut to four bytes decodes as "浣犲"). When the
/// lossy UTF-8 reading has at most one U+FFFD replacement and at least two
/// decoded characters, prefer the lossy UTF-8 reading and mark it incomplete.
/// Genuine GBK text (e.g. "中文测试"/"中文编码") yields many replacements and
/// stays on the lossless GB18030 path.
///
/// Residual ambiguity (documented, accepted): genuine GB18030 bytes that
/// happen to form near-valid UTF-8 — a lone 2-byte GBK character such as
/// `B0 41`, or GBK pairs that are themselves valid UTF-8 and therefore pass
/// the strict UTF-8 path — cannot be distinguished from corrupted UTF-8
/// without external metadata. Near-valid cases conservatively report
/// incomplete.
fn looks_like_corrupt_utf8(lossy: &str) -> bool {
    let replacements = lossy.chars().filter(|&c| c == '\u{fffd}').count();
    replacements <= 1 && lossy.chars().count() >= 2
}

/// Decodes read bytes into text content, shared by `ingest_text` and
/// `sniff_text_or_binary`.
/// Returns `(content, warning, extraction_incomplete)`:
/// - **UTF-16 LE / BE**: BOM determines recognition; without a BOM only a
///   strong NUL-distribution signal is used and converted to UTF-8 (lossless,
///   benign warning, incomplete=false; corrupt/truncated yields no content and
///   incomplete=true);
/// - **UTF-8 BOM** (`EF BB BF` → U+FEFF): strips the leading BOM, matching
///   `ingest_office_text`'s `s.trim_start_matches('\u{feff}')`, so the body
///   start is not polluted.
/// - **strict UTF-8**: used directly, no warning.
/// - **GB18030 / GBK**: strictly decoded to Unicode, keeping the content but
///   marked incomplete with an explicit guess warning — a merely-valid
///   GB18030 stream does not prove the source encoding when no charset was
///   declared — unless the lossy UTF-8 reading is near-valid (isolated
///   truncated/corrupt sequence), in which case the lossy UTF-8 reading is
///   kept and marked incomplete;
/// - **other non-UTF-8**: last resort `from_utf8_lossy`, with an explicit note
///   that replacement characters may appear (characters lost, incomplete=true).
pub(super) fn decode_text_bytes(bytes: &[u8]) -> (Option<String>, Option<String>, bool) {
    // UTF-16 detection (BOM or strong NUL-parity evidence) stays a complete,
    // benign conversion: the parity evidence is conclusive, unlike a
    // mere-valid GB18030 decode which is a guess (see below). The residual —
    // BOM-less NUL-less UTF-16 CJK — is documented in `detect_utf16`.
    if let Some((endian, bom_len)) = detect_utf16(bytes) {
        return decode_utf16(bytes, endian, bom_len);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => {
            let s = s.strip_prefix('\u{feff}').unwrap_or(s);
            (Some(s.to_string()), None, false)
        }
        Err(_) => {
            let lossy = String::from_utf8_lossy(bytes);
            let decoded = if looks_like_corrupt_utf8(&lossy) {
                None
            } else {
                encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(bytes)
            };
            if let Some(decoded) = decoded {
                return (
                    Some(decoded.into_owned()),
                    Some(
                        "文件非 UTF-8 编码，已按 GB18030/GBK 猜测转换为 UTF-8；源编码未声明，若原编码并非 GB18030/GBK，内容可能有误"
                            .into(),
                    ),
                    true,
                );
            }
            let s = lossy.strip_prefix('\u{feff}').unwrap_or(&lossy);
            // A replacement character means characters were genuinely lost:
            // mark incomplete. The GB18030 branch above is likewise a guess
            // (strict GB18030 validity over un-declared-charset bytes proves
            // nothing about the true encoding) and is marked incomplete too;
            // UTF-16 stays complete because its NUL-parity evidence is
            // conclusive (see the comment at the top of this function).
            (
                Some(s.to_string()),
                Some("文件非 UTF-8 编码,已尽力还原(部分字符可能为替换符)".into()),
                true,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_like_binary_detects_nul_and_control_chars() {
        // NUL 字节 → 二进制(强信号)。
        assert!(looks_like_binary_sample(b"abc\x00def"));
        // 纯文本(含 UTF-8 多字节中文)→ 非二进制。
        assert!(!looks_like_binary_sample(
            "hello world\n中文测试".as_bytes()
        ));
        // 大量控制字符 → 二进制。
        let mut ctrl = vec![0x01u8; 1000];
        ctrl.extend_from_slice(b"text");
        assert!(looks_like_binary_sample(&ctrl));
        // 正常含 \t \n \r → 非二进制。
        assert!(!looks_like_binary_sample(b"col1\tcol2\nrow1\r\nrow2"));
        // 空文件 → 非二进制(上层 byte_size==0 已挡)。
        assert!(!looks_like_binary_sample(b""));
    }

    #[test]
    fn corrupt_utf16_odd_byte_and_unpaired_surrogate_are_incomplete_without_text() {
        for bytes in [
            [0xFF, 0xFE, 0x68].as_slice(),
            [0xFF, 0xFE, 0x00, 0xD8].as_slice(),
        ] {
            let (markdown, warning, extraction_incomplete) = decode_text_bytes(bytes);
            assert!(markdown.is_none(), "{markdown:?}");
            assert!(warning.is_some(), "corrupt UTF-16 should explain failure");
            assert!(extraction_incomplete, "corrupt UTF-16 must be incomplete");
        }
    }

    #[test]
    fn no_bom_odd_utf16_is_detected_then_rejected_as_corrupt() {
        // "hello" UTF-16LE/BE without BOM, missing the final byte. Detection
        // must use the aligned NUL-distribution sample even though the total
        // length is odd, then decode_utf16 rejects the truncated payload.
        let little = [0x68, 0x00, 0x65, 0x00, 0x6c, 0x00, 0x6c, 0x00, 0x6f];
        let big = [0x00, 0x68, 0x00, 0x65, 0x00, 0x6c, 0x00, 0x6c, 0x00];
        assert_eq!(detect_utf16(&little), Some((Utf16Endian::Little, 0)));
        assert_eq!(detect_utf16(&big), Some((Utf16Endian::Big, 0)));
        for bytes in [little.as_slice(), big.as_slice()] {
            let (markdown, warning, extraction_incomplete) = decode_text_bytes(bytes);
            assert!(
                markdown.is_none(),
                "odd-length UTF-16 must yield no content: {markdown:?}"
            );
            let warning = warning.expect("corrupt UTF-16 should explain failure");
            assert!(warning.contains("字节数不完整"), "{warning}");
            assert!(extraction_incomplete);
        }
    }

    #[test]
    fn near_valid_utf8_is_incomplete_instead_of_complete_gb18030() {
        // UTF-8 "你好" truncated after four bytes: E4 BD A0 E5. A blind
        // GB18030 decode would report complete "浣犲"; prefer lossy UTF-8.
        let truncated = [0xE4, 0xBD, 0xA0, 0xE5];
        let (markdown, warning, extraction_incomplete) = decode_text_bytes(&truncated);
        let markdown = markdown.expect("lossy UTF-8 still yields partial text");
        assert_eq!(markdown, "你\u{fffd}");
        assert!(
            !markdown.contains('浣'),
            "must not decode as GB18030 mojibake"
        );
        let warning = warning.expect("lossy decode must warn");
        assert!(warning.contains("替换符"), "{warning}");
        assert!(extraction_incomplete);

        // UTF-8 "你好世界" with one corrupted byte replacing the final
        // continuation: E4 BD A0 E5 A5 BD E4 B8 96 E7 95 41.
        let corrupted = [
            0xE4, 0xBD, 0xA0, 0xE5, 0xA5, 0xBD, 0xE4, 0xB8, 0x96, 0xE7, 0x95, 0x41,
        ];
        let (markdown, warning, extraction_incomplete) = decode_text_bytes(&corrupted);
        let markdown = markdown.expect("lossy UTF-8 still yields partial text");
        assert!(markdown.contains("你好世"), "{markdown}");
        assert!(markdown.contains('\u{fffd}'), "{markdown}");
        assert!(markdown.ends_with('A'), "{markdown}");
        assert!(warning.expect("lossy decode must warn").contains("替换符"));
        assert!(extraction_incomplete);

        // UTF-16LE no-BOM "中文" (2D 4E 87 65) has no NULs, so the UTF-16
        // signal misses it; a blind GB18030 decode would certify "-N噀"
        // complete. The lossy UTF-8 reading has one replacement and is kept
        // as incomplete partial text.
        let utf16_cjk = [0x2D, 0x4E, 0x87, 0x65];
        let (markdown, warning, extraction_incomplete) = decode_text_bytes(&utf16_cjk);
        assert_eq!(markdown.as_deref(), Some("-N\u{fffd}e"));
        assert!(warning.expect("lossy decode must warn").contains("替换符"));
        assert!(extraction_incomplete);
    }

    #[test]
    fn genuine_gbk_guess_keeps_content_but_is_marked_incomplete() {
        for (bytes, expected) in [
            (
                b"GBK-tail: \xD6\xD0\xCE\xC4\xB2\xE2\xCA\xD4".as_slice(),
                "GBK-tail: 中文测试",
            ),
            (b"\xD6\xD0\xCE\xC4\xB1\xE0\xC2\xEB".as_slice(), "中文编码"),
        ] {
            let (markdown, warning, extraction_incomplete) = decode_text_bytes(bytes);
            assert_eq!(
                markdown.as_deref(),
                Some(expected),
                "the guessed GB18030 decode must keep the content"
            );
            let warning = warning.expect("GB18030 guess should warn");
            assert!(warning.contains("GB18030/GBK"), "{warning}");
            assert!(
                warning.contains("猜测"),
                "the warning must say the decode is a guess: {warning}"
            );
            assert!(
                extraction_incomplete,
                "GB18030 validity without a declared charset is a guess; must be incomplete"
            );
        }
    }

    #[test]
    fn looks_like_binary_30_percent_boundary() {
        // 控制字符占比阈值:严格 > 30% 才判二进制(ctrl*10 > len*3)。
        // 30/100 = 30% → 非二进制(边界外);31/100 > 30% → 二进制。
        let text_byte = b'x';
        let ctrl_byte = 0x01u8;
        let make = |ctrl: usize, total: usize| {
            let mut v = vec![text_byte; total];
            for b in v.iter_mut().take(ctrl) {
                *b = ctrl_byte;
            }
            v
        };
        assert!(
            !looks_like_binary_sample(&make(30, 100)),
            "恰好 30% 控制字符应为文本(严格大于才判二进制)"
        );
        assert!(
            looks_like_binary_sample(&make(31, 100)),
            "31% 控制字符应为二进制"
        );
        // 8192 采样边界:8192 全采,8193 截断到 8192 —— 只要前 8192 判定一致即可。
        let mut big_text = vec![text_byte; 8193];
        big_text[0] = 0x00; // 头部一个 NUL → 二进制(采样必命中)
        assert!(looks_like_binary_sample(&big_text));
    }
}

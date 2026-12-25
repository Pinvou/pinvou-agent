//! 可视化预览与 OCR：产物图片内联、office/PDF 逐页 PNG、扫描件 OCR 兜底。
//!
//! 对外暴露的 pub 面（供 `commands::artifacts` 渲染产物可视化复用）：
//! [`image_file_to_data_uri`] / [`libreoffice_to_inline_html`] /
//! [`office_to_png_data_uris`] / [`pdf_to_png_data_uris`] / [`ocr_image_for_kb`]。
//!
//! 对 facade 暴露 [`ingest_image`]（图片元数据登记）与 [`ocr_pdf`]（被
//! [`super::ingest_pdf`] 在无文字层时调用）。

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;

use super::IngestResult;
use super::ingest_deps::{
    EXTRACTED_TEXT_READ_CAP, add_ocr_tessdata_arg, ocr_lang_arg, ocr_tool_command,
    pdf_tool_command, read_capped_text_with, system_tools,
};
use crate::features::files::platform::archive_entry::is_link_or_reparse_point;
use crate::features::files::platform::preview_sidecar::open_direct_child;

// ============== 产物可视化预览助手（commands::render_artifact_visual 复用）==============

/// 单张预览图片的大小预检上限：本函数产出的 data URI 会整段塞进 IPC 帧与
/// iframe `srcDoc`，读取前先显式拒绝异常大的文件，避免超大文件整个读进
/// 内存再 base64（约 1.33×）后进 IPC。正常输入（soffice/pdftoppm 生成的
/// 页图、≤20 MiB 上传产物图）远低于此线；触线即报错——唯一吞掉该错误的
/// 是 `inline_html_images` 的 office-HTML 内联兜底（清空该 src，iframe 加载
/// 不到），直连调用方一律向上报错。
const MAX_PREVIEW_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Aggregate budget for one preview result (all inlined sidecars or all
/// rendered page data URIs combined). The per-image cap alone still lets a
/// crafted office/PDF artifact grow the IPC payload and iframe `srcDoc` to
/// hundreds of MiB. Shared with the visual result cache budget in
/// `commands::artifacts` so one preview payload and one cached result stay
/// within the same 96 MiB bound.
pub const MAX_PREVIEW_TOTAL_BYTES: usize = 96 * 1024 * 1024;

/// Machine-readable prefix on every preview size-cap error; `commands::artifacts`
/// maps it to the dedicated `previewTooLarge` warning code instead of the
/// generic conversion-failed/install-dependency card. Matching a prefix tag
/// keeps classification stable across wording changes.
const PREVIEW_TOO_LARGE_TAG: &str = "preview_too_large:";

fn preview_too_large_error(detail: impl AsRef<str>) -> String {
    format!("{PREVIEW_TOO_LARGE_TAG} {}", detail.as_ref())
}

/// Whether a preview error is a size-budget refusal (not a missing converter
/// or a malformed document).
pub fn preview_error_is_too_large(error: &str) -> bool {
    error.contains(PREVIEW_TOO_LARGE_TAG)
}

/// metadata 预检只是建议性快筛；读取侧同样限长（Take = 上限 + 1）：预检与
/// 读取之间存在 TOCTOU 窗口（并发写可让文件在预检后长大），读侧超限按同
/// 样的「超限」错误报出，绝不整读超限文件进内存（镜像 read_artifact_text
/// 的同型读界；r4 review）。
fn read_image_capped(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("读图失败: {e}"))?;
    read_image_capped_from_file(file, path)
}

/// Read a bounded preview image from an already-opened handle, so callers that
/// validated the opened file's identity/fstat never reopen it by path.
fn read_image_capped_from_file(file: File, label: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(MAX_PREVIEW_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读图失败: {e}"))?;
    if bytes.len() as u64 > MAX_PREVIEW_IMAGE_BYTES {
        return Err(preview_too_large_error(format!(
            "图片文件超过 {} MiB 预览上限（{} 字节），已拒绝内联: {}",
            MAX_PREVIEW_IMAGE_BYTES / (1024 * 1024),
            bytes.len(),
            label.display()
        )));
    }
    Ok(bytes)
}

fn encode_data_uri(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        mime,
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// Exact encoded data-URI length for `byte_len` bytes, used to refuse an
/// over-budget sidecar before reading or base64-encoding it.
fn data_uri_len_for(mime: &str, byte_len: u64) -> usize {
    let prefix = "data:".len() + mime.len() + ";base64,".len();
    let encoded = byte_len.div_ceil(3).saturating_mul(4);
    prefix.saturating_add(usize::try_from(encoded).unwrap_or(usize::MAX))
}

/// 单个图片文件 → `data:image/...;base64,...`。
pub fn image_file_to_data_uri(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("读图失败: {e}"))?
        .len();
    if size > MAX_PREVIEW_IMAGE_BYTES {
        return Err(preview_too_large_error(format!(
            "图片文件超过 {} MiB 预览上限（{size} 字节），已拒绝内联: {}",
            MAX_PREVIEW_IMAGE_BYTES / (1024 * 1024),
            path.display()
        )));
    }
    let bytes = read_image_capped(path)?;
    let mime =
        crate::platform::filesystem::image_mime_type(path).unwrap_or("application/octet-stream");
    Ok(encode_data_uri(mime, &bytes))
}

/// Parse a sidecar `src` into a single direct child name inside the conversion
/// tempdir. Anything absolute, parent-relative, scheme-bearing, encoded to
/// change its meaning, or multi-component is rejected; callers treat `None`
/// (and any failed/unsafe open) as a cleared `src`.
fn sidecar_name(value: &str) -> Option<&str> {
    let raw = value.trim();
    if raw.is_empty() {
        return None;
    }
    // Reject URL/URI schemes (`file:`, `http:`, Windows drive paths, ...).
    if let Some((scheme, _)) = raw.split_once(':') {
        if scheme.len() > 1
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
    }
    let rel = raw.strip_prefix("./").unwrap_or(raw);
    let path = Path::new(rel);
    if path.is_absolute() {
        return None;
    }
    let mut components = path.components();
    let Component::Normal(name) = components.next()? else {
        return None;
    };
    if components.next().is_some() {
        return None;
    }
    name.to_str()
}

fn preview_total_too_large_error(total_limit: usize) -> String {
    preview_too_large_error(format!(
        "读取转换 HTML 失败: 预览总大小超过上限（{total_limit} 字节）"
    ))
}

/// Resolve, read, and encode one sidecar `src` from an opened direct-child
/// handle, enforcing the aggregate budget before encoding and reusing the
/// cached URI on repeated references. Any unsafe, missing, non-image,
/// symlinked, or over-cap sidecar leaves `out` untouched (src cleared).
fn inline_sidecar_value(
    value: &str,
    dir_canonical: &Path,
    total_limit: usize,
    total_inline: &mut usize,
    cache: &mut HashMap<PathBuf, String>,
    out: &mut String,
) -> Result<(), String> {
    let Some(name) = sidecar_name(value) else {
        return Ok(());
    };
    let path = Path::new(name);
    let Some(mime) = crate::platform::filesystem::image_mime_type(path) else {
        return Ok(());
    };
    let Ok(Some(file)) = open_direct_child(dir_canonical, OsStr::new(name)) else {
        return Ok(());
    };
    let Ok(meta) = file.metadata() else {
        return Ok(());
    };
    if !meta.is_file() || is_link_or_reparse_point(&meta) || meta.len() > MAX_PREVIEW_IMAGE_BYTES {
        return Ok(());
    }
    let key = PathBuf::from(name);
    if let Some(cached) = cache.get(&key) {
        let next_total = (*total_inline).saturating_add(cached.len());
        if next_total > total_limit {
            return Err(preview_total_too_large_error(total_limit));
        }
        *total_inline = next_total;
        out.push_str(cached);
        return Ok(());
    }
    if (*total_inline).saturating_add(data_uri_len_for(mime, meta.len())) > total_limit {
        return Err(preview_total_too_large_error(total_limit));
    }
    let Ok(bytes) = read_image_capped_from_file(file, &key) else {
        return Ok(());
    };
    let uri = encode_data_uri(mime, &bytes);
    let next_total = (*total_inline).saturating_add(uri.len());
    if next_total > total_limit {
        return Err(preview_total_too_large_error(total_limit));
    }
    *total_inline = next_total;
    out.push_str(&uri);
    cache.insert(key, uri);
    Ok(())
}

/// Find the next `src="`/`src='` value start whose attribute name begins at a
/// token boundary, tolerating whitespace around `=`. `data-src=`, `xsrc=` and
/// `xlink:src=` stay untouched; malformed adjacency such as `alt="x"src=` is
/// still recognized so its value cannot bypass sanitization.
fn find_src_attribute(haystack: &str, quote: char, from: usize) -> Option<usize> {
    let mut cursor = from;
    while let Some(rel) = haystack[cursor..].find("src") {
        let start = cursor + rel;
        let boundary = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')));
        if !boundary {
            cursor = start + 3;
            continue;
        }
        let rest = &haystack[start + 3..];
        let trimmed = rest.trim_start();
        let ws_before_eq = rest.len() - trimmed.len();
        if let Some(after_eq) = trimmed.strip_prefix('=') {
            let after_eq_trimmed = after_eq.trim_start();
            let ws_after_eq = after_eq.len() - after_eq_trimmed.len();
            if after_eq_trimmed.starts_with(quote) {
                return Some(start + 3 + ws_before_eq + 1 + ws_after_eq + quote.len_utf8());
            }
        }
        cursor = start + 3;
    }
    None
}

/// 把 HTML 里指向本地旁置图片的 `src` 引用 base64 内联,产出自包含 HTML。
/// soffice 导出的 HTML 把图片写成 `<stem>_html_xxx.png` 同目录文件,iframe `srcDoc`
/// 加载不到这些相对路径 → 全部内联。已是 data: 的保留；其余 `src` 只在能作为
/// 临时目录内直接子项的普通非符号链接图片文件安全打开时内联，否则一律清空
/// （远程/越界/符号链接/实体编码/缺失都清空，既不读本地任意文件也不触发远程
/// 请求）。双引号、单引号都处理。
fn inline_html_images_with_limit(
    html: &str,
    dir: &Path,
    total_limit: usize,
) -> Result<String, String> {
    if html.len() > total_limit {
        return Err(preview_too_large_error(format!(
            "读取转换 HTML 失败: 预览大小超过上限（{} 字节 > {} 字节）",
            html.len(),
            total_limit
        )));
    }
    let dir_canonical = dir
        .canonicalize()
        .map_err(|e| format!("读取转换 HTML 失败: 无法定位临时目录: {e}"))?;
    let mut cache: HashMap<PathBuf, String> = HashMap::new();
    let mut result = html.to_string();
    let mut total_inline = 0usize;
    for quote in ['"', '\''] {
        let mut rebuilt = String::with_capacity(result.len());
        let mut from = 0;
        loop {
            match find_src_attribute(&result, quote, from) {
                Some(val_start) => {
                    match result[val_start..].find(quote) {
                        Some(endrel) => {
                            let val_end = val_start + endrel;
                            let val = &result[val_start..val_end];
                            rebuilt.push_str(&result[from..val_start]); // 含 src="
                            if val.starts_with("data:") || val.is_empty() {
                                rebuilt.push_str(val);
                            } else {
                                inline_sidecar_value(
                                    val,
                                    &dir_canonical,
                                    total_limit,
                                    &mut total_inline,
                                    &mut cache,
                                    &mut rebuilt,
                                )?;
                            }
                            from = val_end; // 闭合引号留给下一轮拼接
                        }
                        None => {
                            rebuilt.push_str(&result[from..]);
                            break;
                        }
                    }
                }
                None => {
                    rebuilt.push_str(&result[from..]);
                    break;
                }
            }
        }
        if rebuilt.len() > total_limit {
            return Err(preview_total_too_large_error(total_limit));
        }
        result = rebuilt;
    }
    Ok(result)
}

fn inline_html_images(html: &str, dir: &Path) -> Result<String, String> {
    inline_html_images_with_limit(html, dir, MAX_PREVIEW_TOTAL_BYTES)
}

/// Read the soffice-converted HTML and inline its sidecar images.
///
/// The converted HTML is soffice output whose size is bounded only by the
/// conversion's kill-tree window, so it goes through the module's capped text
/// read — the same bound every other soffice/pdftotext product read-back uses
/// — instead of an unbounded `read_to_string`: an over-cap product is refused
/// with this lane's error shape, never truncated. The post-decode check keeps
/// the lossy-decode amplification (`from_utf8_lossy` turns each invalid byte
/// into a 3-byte U+FFFD) under the same cap.
fn read_converted_html(pick: &Path, tmpdir: &Path) -> Result<String, String> {
    let html = read_capped_text_with(pick, |cap| {
        preview_too_large_error(format!("抽取文本超过 {} MB 读回上限", cap / (1024 * 1024)))
    })
    .map_err(|e| format!("读取转换 HTML 失败: {e}"))?;
    if html.len() as u64 > EXTRACTED_TEXT_READ_CAP {
        return Err(preview_too_large_error(format!(
            "读取转换 HTML 失败: 解码后超过 {} MB 读回上限",
            EXTRACTED_TEXT_READ_CAP / (1024 * 1024)
        )));
    }
    inline_html_images(&html, tmpdir)
}

/// office 文档 → 可视化 HTML（版式/图片还原）。soffice `--convert-to html`,旁置图片
/// inlined into a self-contained HTML returned to the frontend, which feeds it directly to iframe srcDoc. Reuses the dedicated UserInstallation profile
/// + temp-dir conventions (see `ingest_deps::run_libreoffice_convert`).
pub fn libreoffice_to_inline_html(path: &Path) -> Result<String, String> {
    if !system_tools().libreoffice {
        return Err(crate::platform::os::libreoffice_missing_message().into());
    }
    // Do not hardcode `html:HTML` (that filter is Writer-specific; applying it to Calc/Impress produces no output).
    // Pass only `html` → LibreOffice automatically picks the matching HTML export filter by document type.
    super::ingest_deps::run_libreoffice_convert(
        path,
        "html",
        "pinvou3-lo-html",
        "LibreOffice 转换失败",
        |tmpdir| {
            // Do not assume the output is named `<stem>.html` (different filters / special characters in file names can both change it) —
            // scan the temp dir for the produced .html (prefer a stem match, otherwise take the first one).
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let htmls: Vec<PathBuf> = std::fs::read_dir(tmpdir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| {
                            matches!(
                                p.extension().and_then(|e| e.to_str()),
                                Some("html") | Some("htm")
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let pick = htmls
                .iter()
                .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(stem))
                .or_else(|| htmls.first())
                .ok_or_else(|| "LibreOffice 未产出 HTML".to_string())?;
            read_converted_html(pick, tmpdir)
        },
    )
}

/// 演示稿(pptx/ppt/odp)→ 先转 PDF 再逐页转 PNG。Impress 的 HTML 导出会拆成一堆
/// 文件且版式失真,转 PDF→PNG 更可靠:每页 = 一张幻灯片。复用 110 dpi。
pub fn office_to_png_data_uris(path: &Path, max_pages: u32) -> Result<(Vec<String>, bool), String> {
    let tools = system_tools();
    if !tools.libreoffice {
        return Err(crate::platform::os::libreoffice_missing_message().into());
    }
    if !tools.pdftoppm {
        return Err(crate::platform::os::pdf_render_missing_message().into());
    }
    // office → PDF → PNG pages share one temp dir (render pages in place once the PDF lands, avoiding another directory).
    super::ingest_deps::run_libreoffice_convert(
        path,
        "pdf",
        "pinvou3-office-png",
        "LibreOffice 转 PDF 失败",
        |tmpdir| {
            // Locate the produced PDF (scan the directory; do not assume a file name).
            let pdf = std::fs::read_dir(tmpdir)
                .ok()
                .and_then(|rd| {
                    rd.filter_map(|e| e.ok().map(|e| e.path()))
                        .find(|p| p.extension().and_then(|e| e.to_str()) == Some("pdf"))
                })
                .ok_or_else(|| "LibreOffice 未产出 PDF".to_string())?;

            let pages = render_pdf_pages(&pdf, tmpdir, 110, max_pages.saturating_add(1))?;
            pages_to_data_uris(&pages, max_pages, "未产出可渲染幻灯片页")
        },
    )
}

/// Visible page window and truncation flag for a page-capped conversion: an
/// exactly-at-cap document is not truncated, only one page past the cap is.
fn page_cap_window(total: usize, max_pages: u32) -> (usize, bool) {
    let max = max_pages as usize;
    (total.min(max), total > max)
}

/// Shared tail of the office/PDF preview lanes: empty-page guard (with the
/// lane's own empty label), truncation flag at the page cap, then per-page
/// PNG → data-URI conversion.
fn pages_to_data_uris(
    pages: &[PathBuf],
    max_pages: u32,
    empty_label: &str,
) -> Result<(Vec<String>, bool), String> {
    pages_to_data_uris_with_limit(pages, max_pages, empty_label, MAX_PREVIEW_TOTAL_BYTES)
}

fn pages_to_data_uris_with_limit(
    pages: &[PathBuf],
    max_pages: u32,
    empty_label: &str,
    total_limit: usize,
) -> Result<(Vec<String>, bool), String> {
    if pages.is_empty() {
        return Err(empty_label.to_string());
    }
    let (visible_count, truncated) = page_cap_window(pages.len(), max_pages);
    let visible = &pages[..visible_count];
    let mut uris = Vec::with_capacity(visible.len());
    let mut total = 0usize;
    for p in visible {
        let uri = image_file_to_data_uri(p)?;
        total = total.saturating_add(uri.len());
        if total > total_limit {
            return Err(preview_too_large_error(format!(
                "预览总大小超过上限（{total_limit} 字节）"
            )));
        }
        uris.push(uri);
    }
    Ok((uris, truncated))
}

/// Shared pdftoppm rendering core: renders `pdf` into `dir` at `dpi` (`page-<n>.png`,
/// capped at `max_pages` pages), returning page paths sorted by file name. The exit/spawn-failure message strings
/// are the historical wording shared by all three callers.
fn render_pdf_pages(
    pdf: &Path,
    dir: &Path,
    dpi: u32,
    max_pages: u32,
) -> Result<Vec<PathBuf>, String> {
    let prefix = dir.join("page");
    // pdftoppm -png -r <dpi> -l <max> <pdf> <prefix> → page-1.png, page-2.png ...
    // A hung pdftoppm is killed via the timeout kill-tree (120s, same budget as the #532 inline conversion points).
    let convert = crate::platform::process::output_with_timeout_and_kill_tree(
        {
            let mut command = pdf_tool_command("pdftoppm");
            command
                .arg("-png")
                .arg("-r")
                .arg(dpi.to_string())
                .arg("-l")
                .arg(max_pages.to_string())
                .arg(pdf)
                .arg(&prefix);
            command
        },
        std::time::Duration::from_secs(120),
    );
    match convert {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            return Err(format!(
                "pdftoppm 转图失败: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        Err(e) => return Err(format!("pdftoppm 调用失败: {e}")),
    }
    // Collect the generated pngs, sorted by file name to guarantee page order.
    let mut pages: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.extension().and_then(|e| e.to_str()) == Some("png")
                        && p.file_stem()
                            .and_then(|s| s.to_str())
                            .map(|s| s.starts_with("page"))
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    pages.sort();
    Ok(pages)
}

/// PDF → list of per-page PNG data URIs (visual preview). Reuses the `render_pdf_pages`
/// pdftoppm invocation boilerplate, but at 110 dpi (clear enough for preview without overly large data URIs). Returns (data_uris, whether truncated at the cap).
pub fn pdf_to_png_data_uris(path: &Path, max_pages: u32) -> Result<(Vec<String>, bool), String> {
    if !system_tools().pdftoppm {
        return Err(crate::platform::os::pdf_render_missing_message().into());
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmpdir = std::env::temp_dir().join(format!("pinvou3-pdfpreview-{ts}"));
    std::fs::create_dir_all(&tmpdir).map_err(|e| format!("创建临时目录失败: {e}"))?;

    let result = (|| -> Result<(Vec<String>, bool), String> {
        let pages = render_pdf_pages(path, &tmpdir, 110, max_pages.saturating_add(1))?;
        pages_to_data_uris(&pages, max_pages, "PDF 未产出可渲染页")
    })();
    let _ = std::fs::remove_dir_all(&tmpdir);
    result
}

// ============== 图片摄入 + OCR 兜底 ==============

/// 图片：Qwen3.6 有视觉能力(2026-05-28 实证),不再跑 OCR 降级。这里只登记元
/// 数据,真正"看图"由 LLM 在对话里调 `image_analyze` 完成——commands.rs 发消息时
/// 会把图拷进 session workspace 的 `attachments/` 并给出相对路径引导。
/// markdown 留空(不预解析像素),token_estimate=0(视觉 token 量取决于分辨率,
/// 不在此处解码估算,UI 计数会略低,属已知局限)。
pub(super) fn ingest_image(
    _path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
) -> IngestResult {
    IngestResult::placeholder("image", &basename, Path::new(&path_str), byte_size)
}

/// 对单张图片跑 tesseract，识别文字到 stdout。`tesseract <img> - -l <langs>`。
/// 单页识别是秒级操作，60s 兜底 + kill-tree：挂死的 tesseract 不得拖死整条
/// OCR 链（页数封顶见 [`ocr_pdf`]）。
fn ocr_image(path: &Path) -> Result<String, String> {
    let lang = ocr_lang_arg();
    let mut command = ocr_tool_command();
    command.arg(path).arg("-").arg("-l").arg(&lang);
    add_ocr_tessdata_arg(&mut command);
    let out = crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    )
    .map_err(|e| format!("tesseract 调用失败: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        Err(format!(
            "tesseract 退出码 {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// 扫描件 PDF OCR 兜底：pdftoppm 逐页转 PNG（150 dpi），每页跑 tesseract，拼接。
/// 页数封顶 PDF_OCR_MAX_PAGES，超出截断并在末尾标注，避免几十页扫描件把上下文撑爆。
/// 知识库专用：对图片做 OCR 取文字。**只在 KB 入库调**——对话附件图仍走视觉(image_analyze)，
/// `ingest_image` 不在这里 OCR（保留 2026-05-28「图片不预解析、交给视觉」的对话侧设计）。
/// 没装 tesseract / OCR 失败 / 识别为空 → None（调用方落 skipped）。
pub fn ocr_image_for_kb(path: &Path) -> Option<String> {
    if !system_tools().tesseract {
        return None;
    }
    match ocr_image(path) {
        Ok(t) if !t.trim().is_empty() => Some(t),
        _ => None,
    }
}

const PDF_OCR_MAX_PAGES: u32 = 30;
const PDF_OCR_DPI: u32 = 150;

struct OcrPdfAssembly {
    content: String,
    extracted_pages: usize,
    failed_pages: usize,
    truncated: bool,
}

impl OcrPdfAssembly {
    fn extraction_incomplete(&self) -> bool {
        self.truncated || self.failed_pages > 0
    }
}

/// Aggregates per-page OCR results and annotates truncation/failure notes
/// (pure function, unit-testable).
fn assemble_ocr_pdf_content(
    page_results: &[Result<String, String>],
    truncated: bool,
) -> OcrPdfAssembly {
    let mut parts = Vec::new();
    // OCR failures (including tesseract killed on timeout) must be
    // distinguished from "blank page": silently dropping pages makes users and
    // the model believe the content is complete.
    let mut failed_pages = 0usize;
    let mut extracted_pages = 0usize;
    for (index, page) in page_results.iter().enumerate() {
        match page {
            Ok(text) if !text.trim().is_empty() => {
                extracted_pages += 1;
                parts.push(format!("## 第 {} 页\n\n{}", index + 1, text.trim()));
            }
            Ok(_) => {}
            Err(_) => failed_pages += 1,
        }
    }
    let mut content = parts.join("\n\n");
    if truncated {
        content.push_str(&format!(
            "\n\n> ⚠️ 扫描件页数较多，OCR 仅处理前 {PDF_OCR_MAX_PAGES} 页"
        ));
    }
    // Annotate in the body only when "partially succeeded + partially failed";
    // when all pages fail the body has no valid pages and falls through to the
    // "no text recognized" warning below, so the failure note never acts as
    // body content.
    if failed_pages > 0 && extracted_pages > 0 {
        content.push_str(&format!(
            "\n\n> ⚠️ 有 {failed_pages} 页 OCR 处理失败（可能超时），内容可能不完整"
        ));
    }
    OcrPdfAssembly {
        content,
        extracted_pages,
        failed_pages,
        truncated,
    }
}

/// Builds the `IngestResult` for already-windowed OCR page results (pure
/// mapper, unit-testable without external tools or source-text pins).
fn build_ocr_ingest_result(
    basename: &str,
    result_path: &Path,
    path_str: &str,
    byte_size: u64,
    page_results: &[Result<String, String>],
    truncated: bool,
) -> IngestResult {
    let assembly = assemble_ocr_pdf_content(page_results, truncated);
    if assembly.extracted_pages == 0 {
        // No page produced text: keep the failure/truncation detail in the
        // warning instead of collapsing every cause to "no text recognized".
        let mut warning = "扫描件 OCR 未识别到文字".to_string();
        if assembly.failed_pages > 0 {
            warning.push_str(&format!(
                "；有 {} 页 OCR 处理失败（可能超时）",
                assembly.failed_pages
            ));
        }
        if assembly.truncated {
            warning.push_str(&format!("；页数较多，仅处理前 {PDF_OCR_MAX_PAGES} 页"));
        }
        return IngestResult::warning("pdf", basename, result_path, byte_size, warning);
    }
    let extraction_incomplete = assembly.extraction_incomplete();
    let tokens = super::estimate_tokens(&assembly.content);
    // Partial path (content delivered but truncated pages or failed pages):
    // the detail also rides in the structured `warning`, not only as body
    // annotations — the all-failed path above already does this, and the
    // annotation can fall outside an attachment preview window while the
    // structured warning reaches both inline and on-disk consumers.
    let mut warning = "扫描件 PDF，内容由 OCR 提取，可能有识别误差".to_string();
    if assembly.truncated {
        warning.push_str(&format!("；页数较多，仅处理前 {PDF_OCR_MAX_PAGES} 页"));
    }
    if assembly.failed_pages > 0 {
        warning.push_str(&format!(
            "；有 {} 页 OCR 处理失败（可能超时）",
            assembly.failed_pages
        ));
    }
    IngestResult {
        kind: "pdf".into(),
        basename: basename.to_string(),
        path: path_str.to_string(),
        markdown: Some(assembly.content),
        token_estimate: tokens,
        byte_size,
        warning: Some(warning),
        extraction_incomplete,
    }
}

/// Maps already-rendered page paths to an `IngestResult`: caps the visible
/// window at `PDF_OCR_MAX_PAGES`, OCRs each visible page through `ocr_page`,
/// and delegates result mapping/truncation propagation to
/// [`build_ocr_ingest_result`]. Kept separate from [`ocr_pdf`] so tests can
/// drive the page-window/truncation wiring without pdftoppm/tesseract.
fn ocr_pdf_from_pages(
    basename: &str,
    result_path: &Path,
    path_str: &str,
    byte_size: u64,
    pages: &[PathBuf],
    ocr_page: impl Fn(&Path) -> Result<String, String>,
) -> IngestResult {
    if pages.is_empty() {
        return IngestResult::warning(
            "pdf",
            basename,
            result_path,
            byte_size,
            "PDF 无文字层，且 pdftoppm 未产出可识别页",
        );
    }
    let (visible_count, truncated) = page_cap_window(pages.len(), PDF_OCR_MAX_PAGES);
    let page_results: Vec<Result<String, String>> = pages
        .iter()
        .take(visible_count)
        .map(|page| ocr_page(page))
        .collect();
    build_ocr_ingest_result(
        basename,
        result_path,
        path_str,
        byte_size,
        &page_results,
        truncated,
    )
}

/// 扫描件 PDF OCR 兜底（被 [`super::ingest_pdf`] 在 pdftotext 空白时调用）。
/// pdftoppm 逐页转 PNG（150 dpi），每页跑 tesseract，拼接。
pub(super) fn ocr_pdf(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
) -> IngestResult {
    let tools = system_tools();
    // 构造器从 &Path 还原 path 字符串；path_str 来自上游 path.to_string_lossy()，
    // 用 Path::new(&path_str) 复用同一字符串视图，保证 path 字段逐字节一致。
    let result_path = Path::new(&path_str);
    if !tools.tesseract || !tools.pdftoppm {
        return IngestResult::warning(
            "pdf",
            &basename,
            result_path,
            byte_size,
            crate::platform::os::pdf_ocr_missing_message(),
        );
    }

    let tmpdir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(e) => {
            return IngestResult::warning(
                "pdf",
                &basename,
                result_path,
                byte_size,
                format!("创建临时目录失败: {e}"),
            );
        }
    };

    let rendered = render_pdf_pages(
        path,
        tmpdir.path(),
        PDF_OCR_DPI,
        PDF_OCR_MAX_PAGES.saturating_add(1),
    );
    match rendered {
        Ok(pages) => ocr_pdf_from_pages(
            &basename,
            result_path,
            &path_str,
            byte_size,
            &pages,
            ocr_image,
        ),
        Err(message) => IngestResult::warning("pdf", &basename, result_path, byte_size, message),
    }
}

#[cfg(test)]
mod tests {
    use super::super::ingest_deps::EXTRACTED_TEXT_READ_CAP;
    use super::*;

    /// Value pin: the behavioural tests below take the constant as input, so
    /// nothing else would catch a silent resize of the audited per-image
    /// preview bound.
    #[test]
    fn preview_image_byte_cap_stays_at_64_mib() {
        assert_eq!(MAX_PREVIEW_IMAGE_BYTES, 64 * 1024 * 1024);
    }

    /// Wiring pin complementing the byte-count test below: the `Take` is the
    /// mechanism that bounds the read, and this source pin survives an
    /// error-wording change that would break the byte-count assertion. Same
    /// shape as the artifacts.rs / review-ledger Take pins. Scanned over the
    /// production region only, so the needle cannot self-match.
    #[test]
    fn read_image_capped_take_limited_read_stays_wired() {
        let source = include_str!("visual_preview.rs");
        let prod_end = source.find("#[cfg(test)]").expect("tests module present");
        assert!(
            source[..prod_end].contains("file.take(MAX_PREVIEW_IMAGE_BYTES + 1)"),
            "read_image_capped must keep its Take-limited read; dropping it \
             re-opens the pre-check→read TOCTOU the r4 wave closed"
        );
    }

    /// The read side must refuse an over-cap file on its own: the metadata
    /// pre-check is advisory only (TOCTOU), so restoring a fully unbounded
    /// `std::fs::read` (no `Take`, no post-read length check) must turn this
    /// red even while the pre-check stays. Dropping only the `Take` while
    /// keeping the check is caught by the byte-count test below. The fixture
    /// is sparse (`set_len`), so it costs no real disk blocks.
    #[test]
    fn read_image_capped_refuses_over_cap_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("over-cap.png");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_PREVIEW_IMAGE_BYTES + 1)
            .unwrap();
        let error = read_image_capped(&path).unwrap_err();
        assert!(error.contains("预览上限"), "{error}");
    }

    /// Behavioural pin for the read-side bound's byte count: the over-cap
    /// error embeds the buffered byte count, so with the `Take` a file
    /// larger than the cap still reports exactly `cap + 1` bytes read — a
    /// mutant that drops the `Take` but keeps the post-read length check
    /// buffers the whole file and reports its full size instead, turning
    /// this red. The fixture is sparse (`set_len`), so it costs no real
    /// disk blocks.
    #[test]
    fn read_image_capped_reports_the_take_capped_byte_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("over-cap-larger.png");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_PREVIEW_IMAGE_BYTES + 4096)
            .unwrap();
        let error = read_image_capped(&path).unwrap_err();
        assert!(
            error.contains(&(MAX_PREVIEW_IMAGE_BYTES + 1).to_string()),
            "{error}"
        );
    }

    /// Exactly at the cap is allowed; only "cap or more" is refused.
    #[test]
    fn read_image_capped_accepts_exactly_at_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("at-cap.png");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_PREVIEW_IMAGE_BYTES)
            .unwrap();
        let bytes = read_image_capped(&path).unwrap();
        assert_eq!(bytes.len() as u64, MAX_PREVIEW_IMAGE_BYTES);
    }

    /// The metadata pre-check rejects before any byte is read, and reports the
    /// real file size; the Take arm can only ever report `cap + 1`, so the
    /// size assertion is what distinguishes the two arms.
    #[test]
    fn image_file_to_data_uri_rejects_over_cap_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("over-cap.png");
        let size = MAX_PREVIEW_IMAGE_BYTES + 4096;
        std::fs::File::create(&path).unwrap().set_len(size).unwrap();
        let error = image_file_to_data_uri(&path).unwrap_err();
        assert!(error.contains("预览上限"), "{error}");
        assert!(error.contains(&size.to_string()), "{error}");
        assert!(preview_error_is_too_large(&error), "{error}");
    }

    #[test]
    fn image_file_to_data_uri_inlines_small_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("small.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let uri = image_file_to_data_uri(&path).unwrap();
        assert!(uri.starts_with("data:image/png;base64,"), "{uri}");
    }

    /// The converted HTML is soffice output bounded only by the conversion
    /// window, so it is read through the module's capped text read: an
    /// over-cap product is refused, never truncated.
    #[test]
    fn read_converted_html_refuses_over_cap_product() {
        let dir = tempfile::tempdir().unwrap();
        let pick = dir.path().join("converted.html");
        std::fs::File::create(&pick)
            .unwrap()
            .set_len(EXTRACTED_TEXT_READ_CAP + 1)
            .unwrap();
        let error = read_converted_html(&pick, dir.path()).unwrap_err();
        assert!(error.contains("读取转换 HTML 失败"), "{error}");
        assert!(error.contains("读回上限"), "{error}");
        assert!(preview_error_is_too_large(&error), "{error}");
    }

    /// `from_utf8_lossy` amplifies (each invalid byte decodes to a 3-byte
    /// U+FFFD), so a raw product at the cap can decode to ~3x; the decoded
    /// HTML is held to the same cap instead of handing the amplifier through.
    #[test]
    fn read_converted_html_refuses_amplified_decode() {
        let dir = tempfile::tempdir().unwrap();
        let pick = dir.path().join("converted.html");
        // More than cap/3 invalid bytes decode past the cap; well under the
        // raw-read cap, so only the post-decode check can refuse this.
        std::fs::write(
            &pick,
            vec![0xff_u8; EXTRACTED_TEXT_READ_CAP as usize / 3 + 1],
        )
        .unwrap();
        let error = read_converted_html(&pick, dir.path()).unwrap_err();
        assert!(error.contains("读取转换 HTML 失败"), "{error}");
        assert!(error.contains("解码后超过"), "{error}");
        assert!(preview_error_is_too_large(&error), "{error}");
    }

    #[test]
    fn read_converted_html_inlines_sidecar_images() {
        let dir = tempfile::tempdir().unwrap();
        let pick = dir.path().join("converted.html");
        std::fs::write(&pick, "<img src=\"side.png\">").unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        let html = read_converted_html(&pick, dir.path()).unwrap();
        assert!(html.contains("data:image/png;base64,"), "{html}");
    }

    #[test]
    fn inline_html_images_clears_remote_absolute_and_parent_sources() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.png");
        std::fs::write(&secret, b"not-a-preview-image").unwrap();
        let html = format!(
            "<img src=\"http://evil.example/a.png\"><img src=\"/etc/passwd\"><img src=\"../{}/secret.png\"><img src=\"file:///etc/passwd\"><img src=\"missing.png\"><img src=\"&#92;&#92;evil.example\"><img src=\"&#47;&#47;evil.example\"><img src = \"http://spaced.example/a.png\"><img alt=\"x\"src=\"http://adjacent.example/a.png\">",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        let out = inline_html_images(&html, dir.path()).unwrap();
        assert!(!out.contains("data:image"), "{out}");
        assert!(!out.contains("evil.example"), "{out}");
        assert!(!out.contains("spaced.example"), "{out}");
        assert!(!out.contains("adjacent.example"), "{out}");
        assert!(!out.contains("&#92;"), "{out}");
        assert!(!out.contains("&#47;"), "{out}");
        assert!(!out.contains("/etc/passwd"), "{out}");
        assert!(!out.contains("secret.png"), "{out}");
        assert!(!out.contains("missing.png"), "{out}");
    }

    #[test]
    fn inline_html_images_clears_symlink_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.png");
        std::fs::write(&secret, b"secret-bytes").unwrap();
        crate::features::files::platform::archive_entry::create_file_link(
            &secret,
            &dir.path().join("side.png"),
        )
        .unwrap();
        let out = inline_html_images("<img src=\"side.png\">", dir.path()).unwrap();
        assert!(!out.contains("data:image"), "{out}");
        assert!(!out.contains("side.png"), "{out}");
    }

    #[test]
    fn inline_html_images_ignores_data_src_and_partial_src_tokens() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        let html = "<img data-src=\"side.png\"><img xsrc=\"side.png\">";
        let out = inline_html_images(html, dir.path()).unwrap();
        assert_eq!(out, html);
        assert!(!out.contains("data:image"), "{out}");
    }

    #[test]
    fn inline_html_images_allows_under_budget_and_inlines_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        let out = inline_html_images_with_limit("<img src=\"side.png\">", dir.path(), 100).unwrap();
        assert!(out.contains("data:image/png;base64,"), "{out}");
        assert!(!out.contains("side.png"), "{out}");
    }

    #[test]
    fn inline_html_images_enforces_aggregate_budget_before_encoding() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        // HTML (20 bytes) fits, its encoded data URI (34 bytes) does not.
        let err =
            inline_html_images_with_limit("<img src=\"side.png\">", dir.path(), 30).unwrap_err();
        assert!(err.contains("预览总大小超过上限"), "{err}");
        assert!(preview_error_is_too_large(&err), "{err}");
    }

    #[test]
    fn inline_html_images_post_pass_budget_catches_html_plus_inline_growth() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        // Padding + URI sum stays under the limit, but the rewritten HTML
        // itself is over it; only the post-pass check catches this shape.
        let html = "<p>xxxxxxxxxxxxxxxx</p><img src=\"side.png\">";
        let err = inline_html_images_with_limit(html, dir.path(), 50).unwrap_err();
        assert!(err.contains("预览总大小超过上限"), "{err}");
        assert!(preview_error_is_too_large(&err), "{err}");
    }

    #[test]
    fn inline_html_images_dedupes_repeated_sidecar_but_counts_each_uri() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        let html = "<img src=\"side.png\"><img src=\"side.png\">";
        // Repeated reference: cache hit, each emitted copy still counts.
        let err = inline_html_images_with_limit(html, dir.path(), 40).unwrap_err();
        assert!(err.contains("预览总大小超过上限"), "{err}");
        let out = inline_html_images_with_limit(html, dir.path(), 100).unwrap();
        assert_eq!(out.matches("data:image/png;base64,").count(), 2, "{out}");
    }

    #[test]
    fn inline_html_images_keeps_data_uris() {
        let dir = tempfile::tempdir().unwrap();
        let html = "<img src=\"data:image/png;base64,AAAA\">";
        assert_eq!(inline_html_images(html, dir.path()).unwrap(), html);
    }

    #[test]
    fn preview_size_errors_use_the_stable_tag_contract() {
        // Arbitrary prose without the machine tag must not be classified as a
        // size refusal; wording changes cannot silently downgrade the card.
        assert!(!preview_error_is_too_large("LibreOffice 转换失败"));
        assert!(!preview_error_is_too_large("预览大小超过上限（无标记）"));
        assert!(!preview_error_is_too_large("读回上限"));

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        let err =
            inline_html_images_with_limit("<img src=\"side.png\">", dir.path(), 30).unwrap_err();
        assert!(err.contains(PREVIEW_TOO_LARGE_TAG), "{err}");
    }

    #[test]
    fn pages_to_data_uris_marks_truncated_only_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..=3 {
            std::fs::write(dir.path().join(format!("page-{i}.png")), b"png").unwrap();
        }
        let exact: Vec<PathBuf> = (0..3)
            .map(|i| dir.path().join(format!("page-{i}.png")))
            .collect();
        let (uris, truncated) = pages_to_data_uris(&exact, 3, "none").unwrap();
        assert_eq!(uris.len(), 3);
        assert!(!truncated, "exactly max_pages must not report truncation");

        let over: Vec<PathBuf> = (0..4)
            .map(|i| dir.path().join(format!("page-{i}.png")))
            .collect();
        let (uris, truncated) = pages_to_data_uris(&over, 3, "none").unwrap();
        assert_eq!(uris.len(), 3);
        assert!(truncated, "an extra page must report truncation");
    }

    #[test]
    fn pages_to_data_uris_enforces_aggregate_budget() {
        let dir = tempfile::tempdir().unwrap();
        let pages: Vec<PathBuf> = (0..2)
            .map(|i| {
                let path = dir.path().join(format!("page-{i}.png"));
                std::fs::write(&path, b"png").unwrap();
                path
            })
            .collect();
        // Each page URI is 26 bytes.
        let err = pages_to_data_uris_with_limit(&pages, 3, "none", 30).unwrap_err();
        assert!(err.contains("预览总大小超过上限"), "{err}");
        assert!(preview_error_is_too_large(&err), "{err}");

        let (uris, truncated) = pages_to_data_uris_with_limit(&pages, 3, "none", 60).unwrap();
        assert_eq!(uris.len(), 2);
        assert!(!truncated);
    }

    #[test]
    fn ocr_page_cap_flags_truncation_only_past_the_cap() {
        assert_eq!(page_cap_window(30, 30), (30, false));
        assert_eq!(page_cap_window(31, 30), (30, true));
        assert_eq!(page_cap_window(0, 30), (0, false));
    }

    /// Slice one production function out of this source file, stopping at its
    /// top-level closing brace (`\n}\n`), so source pins match the real call
    /// sites and never the doc comments, definitions, or tests.
    fn production_fn<'a>(source: &'a str, name: &str) -> &'a str {
        let prod_end = source.find("#[cfg(test)]").expect("tests module present");
        let production = &source[..prod_end];
        let signature = format!("fn {name}(");
        let start = production
            .find(&signature)
            .unwrap_or_else(|| panic!("production fn {name} present"));
        let end = production[start..]
            .find("\n}\n")
            .map(|offset| start + offset + 3)
            .expect("function closing brace");
        &production[start..end]
    }

    /// Remove all whitespace so call-site pins match regardless of rustfmt
    /// line wrapping.
    fn squash_ws(text: &str) -> String {
        text.split_whitespace().collect::<String>()
    }

    #[test]
    fn ocr_and_preview_render_one_extra_page_to_detect_truncation() {
        let source = include_str!("visual_preview.rs");
        assert_eq!(PDF_OCR_DPI, 150, "OCR DPI value pin");
        assert_eq!(PDF_OCR_MAX_PAGES, 30, "OCR page cap value pin");

        let ocr_pdf = squash_ws(production_fn(source, "ocr_pdf"));
        assert!(
            ocr_pdf.contains(
                "render_pdf_pages(path,tmpdir.path(),PDF_OCR_DPI,PDF_OCR_MAX_PAGES.saturating_add(1)"
            ),
            "ocr_pdf must render at PDF_OCR_DPI and one page past the cap: {ocr_pdf}"
        );
        assert!(
            !ocr_pdf.contains("render_pdf_pages(path,tmpdir.path(),150"),
            "OCR DPI must come from PDF_OCR_DPI, not a bare literal: {ocr_pdf}"
        );
        assert!(
            ocr_pdf.contains(
                "ocr_pdf_from_pages(&basename,result_path,&path_str,byte_size,&pages,ocr_image"
            ),
            "ocr_pdf must route rendered pages through the shared mapper: {ocr_pdf}"
        );

        let mapper = squash_ws(production_fn(source, "ocr_pdf_from_pages"));
        assert!(
            mapper.contains("page_cap_window(pages.len(),PDF_OCR_MAX_PAGES)"),
            "mapper must window pages at the OCR cap: {mapper}"
        );
        assert!(
            mapper.contains(".take(visible_count)"),
            "mapper must OCR only visible_count pages: {mapper}"
        );
        assert!(
            mapper.contains(
                "build_ocr_ingest_result(basename,result_path,path_str,byte_size,&page_results,truncated"
            ),
            "mapper must pass the detected truncated flag into result mapping: {mapper}"
        );
        assert!(
            !mapper.contains("&page_results,false"),
            "truncated flag must not be hard-coded false: {mapper}"
        );

        let builder = squash_ws(production_fn(source, "build_ocr_ingest_result"));
        assert!(
            builder.contains("assemble_ocr_pdf_content(page_results,truncated"),
            "build_ocr_ingest_result must forward truncated into assembly: {builder}"
        );
        assert!(
            builder.contains("assembly.extraction_incomplete()"),
            "build_ocr_ingest_result must propagate assembly incompleteness: {builder}"
        );

        let prod_end = source.find("#[cfg(test)]").expect("tests module present");
        let production = &source[..prod_end];
        assert!(
            production.contains("render_pdf_pages(&pdf, tmpdir, 110, max_pages.saturating_add(1))")
        );
        assert!(
            production
                .contains("render_pdf_pages(path, &tmpdir, 110, max_pages.saturating_add(1))")
        );
    }

    #[test]
    fn ocr_pdf_from_pages_windows_pages_and_propagates_truncation() {
        let pages: Vec<PathBuf> = (0..PDF_OCR_MAX_PAGES as usize + 1)
            .map(|index| PathBuf::from(format!("/tmp/page-{index}.png")))
            .collect();
        let calls = std::cell::Cell::new(0usize);
        let truncated = ocr_pdf_from_pages(
            "scan.pdf",
            Path::new("/tmp/scan.pdf"),
            "/tmp/scan.pdf",
            100,
            &pages,
            |page| {
                calls.set(calls.get() + 1);
                Ok(format!(
                    "text {}",
                    page.file_name().unwrap().to_string_lossy()
                ))
            },
        );
        assert_eq!(
            calls.get(),
            PDF_OCR_MAX_PAGES as usize,
            "the extra rendered page must not be OCR'd"
        );
        assert!(
            truncated.extraction_incomplete,
            "more than {PDF_OCR_MAX_PAGES} pages must be incomplete: {truncated:?}"
        );
        let markdown = truncated
            .markdown
            .expect("visible pages still produce OCR text");
        assert!(markdown.contains("仅处理前 30 页"), "{markdown}");
        assert!(
            !markdown.contains("page-30"),
            "page beyond the cap must not appear: {markdown}"
        );

        let calls_at_cap = std::cell::Cell::new(0usize);
        let at_cap = ocr_pdf_from_pages(
            "scan.pdf",
            Path::new("/tmp/scan.pdf"),
            "/tmp/scan.pdf",
            100,
            &pages[..PDF_OCR_MAX_PAGES as usize],
            |_| {
                calls_at_cap.set(calls_at_cap.get() + 1);
                Ok("text".to_string())
            },
        );
        assert_eq!(calls_at_cap.get(), PDF_OCR_MAX_PAGES as usize);
        assert!(
            !at_cap.extraction_incomplete,
            "exactly the cap is not truncated: {at_cap:?}"
        );
        assert!(
            !at_cap
                .markdown
                .expect("at-cap pages produce text")
                .contains("仅处理前")
        );
    }

    #[test]
    fn ocr_pdf_from_pages_zero_extracted_keeps_failure_and_truncation_detail() {
        let pages: Vec<PathBuf> = (0..PDF_OCR_MAX_PAGES as usize + 1)
            .map(|index| PathBuf::from(format!("/tmp/page-{index}.png")))
            .collect();
        let failed = ocr_pdf_from_pages(
            "scan.pdf",
            Path::new("/tmp/scan.pdf"),
            "/tmp/scan.pdf",
            100,
            &pages,
            |_| Err("tesseract timeout".to_string()),
        );
        assert!(failed.markdown.is_none());
        assert!(failed.extraction_incomplete);
        let warning = failed.warning.expect("all-failed OCR must warn");
        assert!(warning.contains("扫描件 OCR 未识别到文字"), "{warning}");
        assert!(warning.contains("有 30 页 OCR 处理失败"), "{warning}");
        assert!(warning.contains("仅处理前 30 页"), "{warning}");

        let blank = build_ocr_ingest_result(
            "scan.pdf",
            Path::new("/tmp/scan.pdf"),
            "/tmp/scan.pdf",
            100,
            &[Ok(String::new()), Ok(" \n".into())],
            false,
        );
        assert!(blank.markdown.is_none());
        assert_eq!(blank.warning.as_deref(), Some("扫描件 OCR 未识别到文字"));
        assert!(blank.extraction_incomplete);
    }

    #[test]
    fn build_ocr_ingest_result_flags_incomplete_states_behaviorally() {
        let result_path = Path::new("/tmp/scan.pdf");
        let clean = build_ocr_ingest_result(
            "scan.pdf",
            result_path,
            "/tmp/scan.pdf",
            100,
            &[Ok("page one".into()), Ok("page two".into())],
            false,
        );
        assert!(clean.markdown.is_some());
        assert!(!clean.extraction_incomplete, "{clean:?}");
        assert!(clean.warning.is_some(), "benign OCR tolerance warning kept");

        let truncated = build_ocr_ingest_result(
            "scan.pdf",
            result_path,
            "/tmp/scan.pdf",
            100,
            &[Ok("page one".into())],
            true,
        );
        assert!(truncated.extraction_incomplete, "{truncated:?}");
        assert!(
            truncated
                .markdown
                .as_deref()
                .unwrap_or_default()
                .contains("仅处理前 30 页")
        );
        // 截断细节也要进结构化 warning（正文注记可能落在附件预览窗口外）。
        let truncated_warning = truncated.warning.expect("truncated OCR must warn");
        assert!(
            truncated_warning.contains("仅处理前 30 页"),
            "{truncated_warning}"
        );

        let partial_failed = build_ocr_ingest_result(
            "scan.pdf",
            result_path,
            "/tmp/scan.pdf",
            100,
            &[Ok("page one".into()), Err("tesseract timeout".into())],
            false,
        );
        assert!(partial_failed.extraction_incomplete, "{partial_failed:?}");
        assert!(
            partial_failed
                .markdown
                .as_deref()
                .unwrap_or_default()
                .contains("1 页 OCR 处理失败")
        );
        // 失败页数同样进结构化 warning。
        let partial_warning = partial_failed.warning.expect("partial OCR must warn");
        assert!(
            partial_warning.contains("有 1 页 OCR 处理失败"),
            "{partial_warning}"
        );
        assert!(
            partial_warning.contains("内容由 OCR 提取"),
            "the benign tolerance copy stays as the warning head: {partial_warning}"
        );

        let all_failed = build_ocr_ingest_result(
            "scan.pdf",
            result_path,
            "/tmp/scan.pdf",
            100,
            &[Err("boom".into()), Ok(String::new())],
            false,
        );
        assert!(all_failed.extraction_incomplete);
        assert!(all_failed.markdown.is_none());
        let warning = all_failed.warning.expect("all-failed OCR must warn");
        assert!(warning.contains("扫描件 OCR 未识别到文字"), "{warning}");
        assert!(warning.contains("有 1 页 OCR 处理失败"), "{warning}");
    }

    #[test]
    fn complete_ocr_assembly_stays_benign() {
        let assembly = assemble_ocr_pdf_content(
            &[
                Ok::<String, String>("第一页".into()),
                Ok::<String, String>("第二页".into()),
            ],
            false,
        );
        assert_eq!(assembly.extracted_pages, 2);
        assert_eq!(assembly.failed_pages, 0);
        assert!(!assembly.truncated);
        assert!(!assembly.extraction_incomplete());
        assert!(assembly.content.contains("## 第 1 页"));
        assert!(assembly.content.contains("## 第 2 页"));
        assert!(!assembly.content.contains("OCR 处理失败"));
    }

    #[test]
    fn partial_ocr_failure_marks_assembly_incomplete() {
        let assembly = assemble_ocr_pdf_content(
            &[
                Ok::<String, String>("第一页".into()),
                Err::<String, String>("timeout".into()),
            ],
            false,
        );
        assert_eq!(assembly.extracted_pages, 1);
        assert_eq!(assembly.failed_pages, 1);
        assert!(assembly.extraction_incomplete());
        assert!(assembly.content.contains("有 1 页 OCR 处理失败"));
    }

    #[test]
    fn truncated_ocr_pages_mark_assembly_incomplete() {
        let pages: Vec<Result<String, String>> =
            vec![Ok("页".to_string()); PDF_OCR_MAX_PAGES as usize];
        let assembly = assemble_ocr_pdf_content(&pages, true);
        assert!(assembly.truncated);
        assert!(assembly.extraction_incomplete());
        assert!(
            assembly
                .content
                .contains(&format!("仅处理前 {PDF_OCR_MAX_PAGES} 页"))
        );
    }

    #[test]
    fn all_failed_ocr_pages_produce_no_extracted_page() {
        let assembly = assemble_ocr_pdf_content(
            &[Err::<String, String>("fail-1".into()), Err("fail-2".into())],
            false,
        );
        assert_eq!(assembly.extracted_pages, 0);
        assert!(assembly.extraction_incomplete());
        assert!(!assembly.content.contains("OCR 处理失败"));
    }
}

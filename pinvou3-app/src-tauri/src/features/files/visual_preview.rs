//! 可视化预览与 OCR：产物图片内联、office/PDF 逐页 PNG、扫描件 OCR 兜底。
//!
//! 对外暴露的 pub 面（供 `commands::artifacts` 渲染产物可视化复用）：
//! [`image_file_to_data_uri`] / [`libreoffice_to_inline_html`] /
//! [`office_to_png_data_uris`] / [`pdf_to_png_data_uris`] / [`ocr_image_for_kb`]。
//!
//! 对 facade 暴露 [`ingest_image`]（图片元数据登记）与 [`ocr_pdf`]（被
//! [`super::ingest_pdf`] 在无文字层时调用）。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;

use super::IngestResult;
use super::ingest_deps::{
    EXTRACTED_TEXT_READ_CAP, add_ocr_tessdata_arg, ocr_lang_arg, ocr_tool_command,
    pdf_tool_command, read_capped_text, system_tools,
};

// ============== 产物可视化预览助手（commands::render_artifact_visual 复用）==============

/// 单张预览图片的大小预检上限：本函数产出的 data URI 会整段塞进 IPC 帧与
/// iframe `srcDoc`，读取前先显式拒绝异常大的文件，避免超大文件整个读进
/// 内存再 base64（约 1.33×）后进 IPC。正常输入（soffice/pdftoppm 生成的
/// 页图、≤20 MiB 上传产物图）远低于此线；触线即报错——唯一吞掉该错误的
/// 是 `inline_html_images` 的 office-HTML 内联兜底（保留未内联的原 src，
/// iframe 加载不到，与历史行为一致），直连调用方一律向上报错。
const MAX_PREVIEW_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Aggregate budget for one preview result (all inlined sidecars or all
/// rendered page data URIs combined). The per-image cap alone still lets a
/// crafted office/PDF artifact grow the IPC payload and iframe `srcDoc` to
/// hundreds of MiB; keep one result within the same 96 MiB budget the visual
/// cache uses.
const MAX_PREVIEW_TOTAL_BYTES: usize = 96 * 1024 * 1024;

/// Stable phrase used by every preview size-cap error; `commands::artifacts`
/// maps it to the dedicated `previewTooLarge` warning code instead of the
/// generic conversion-failed/install-dependency card.
const PREVIEW_TOO_LARGE_PHRASE: &str = "预览大小超过上限";

/// Whether a preview error is a size-budget refusal (not a missing converter
/// or a malformed document).
pub fn preview_error_is_too_large(error: &str) -> bool {
    error.contains(PREVIEW_TOO_LARGE_PHRASE)
        || error.contains("预览上限")
        || error.contains("读回上限")
        || error.contains("预览总大小")
}

/// metadata 预检只是建议性快筛；读取侧同样限长（Take = 上限 + 1）：预检与
/// 读取之间存在 TOCTOU 窗口（并发写可让文件在预检后长大），读侧超限按同
/// 样的「超限」错误报出，绝不整读超限文件进内存（镜像 read_artifact_text
/// 的同型读界；r4 review）。
fn read_image_capped(path: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("读图失败: {e}"))?;
    let mut bytes = Vec::new();
    {
        use std::io::Read;
        file.take(MAX_PREVIEW_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("读图失败: {e}"))?;
    }
    if bytes.len() as u64 > MAX_PREVIEW_IMAGE_BYTES {
        return Err(format!(
            "图片文件超过 {} MiB 预览上限（{} 字节），已拒绝内联: {}",
            MAX_PREVIEW_IMAGE_BYTES / (1024 * 1024),
            bytes.len(),
            path.display()
        ));
    }
    Ok(bytes)
}

/// 单个图片文件 → `data:image/...;base64,...`。
pub fn image_file_to_data_uri(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("读图失败: {e}"))?
        .len();
    if size > MAX_PREVIEW_IMAGE_BYTES {
        return Err(format!(
            "图片文件超过 {} MiB 预览上限（{size} 字节），已拒绝内联: {}",
            MAX_PREVIEW_IMAGE_BYTES / (1024 * 1024),
            path.display()
        ));
    }
    let bytes = read_image_capped(path)?;
    let mime =
        crate::platform::filesystem::image_mime_type(path).unwrap_or("application/octet-stream");
    Ok(format!(
        "data:{};base64,{}",
        mime,
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

enum SidecarResolution {
    Safe(PathBuf),
    Missing,
    Unsafe,
}

/// Resolve a sidecar `src` to a direct, regular, non-symlink image file inside
/// the conversion tempdir. Anything absolute, parent-relative, scheme-bearing,
/// symlinked, or outside the tempdir is rejected: a crafted office document
/// must not be able to make the preview read arbitrary local files.
fn resolve_sidecar_path(dir_canonical: &Path, value: &str) -> SidecarResolution {
    let raw = value.trim();
    if raw.is_empty() {
        return SidecarResolution::Missing;
    }
    // Reject URL/URI schemes (`file:`, `http:`, Windows drive paths, ...).
    if let Some((scheme, _)) = raw.split_once(':') {
        if scheme.len() > 1
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return SidecarResolution::Unsafe;
        }
    }
    let rel = raw.strip_prefix("./").unwrap_or(raw);
    let path = Path::new(rel);
    if path.is_absolute() {
        return SidecarResolution::Unsafe;
    }
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normal.push(part),
            _ => return SidecarResolution::Unsafe,
        }
    }
    if normal.components().count() != 1 {
        return SidecarResolution::Unsafe;
    }
    let candidate = dir_canonical.join(&normal);
    let meta = match std::fs::symlink_metadata(&candidate) {
        Ok(meta) => meta,
        Err(_) => return SidecarResolution::Missing,
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return SidecarResolution::Unsafe;
    }
    if crate::platform::filesystem::image_mime_type(&candidate).is_none() {
        return SidecarResolution::Unsafe;
    }
    let canonical = match candidate.canonicalize() {
        Ok(path) => path,
        Err(_) => return SidecarResolution::Missing,
    };
    if canonical.parent() != Some(dir_canonical) {
        return SidecarResolution::Unsafe;
    }
    SidecarResolution::Safe(canonical)
}

/// Find the next `src=` attribute whose name starts at a token boundary, so
/// `data-src=` or already-rewritten values are not treated as `src=`.
fn find_src_attribute(haystack: &str, quote: char, from: usize) -> Option<usize> {
    let needle = format!("src={quote}");
    let mut cursor = from;
    while let Some(rel) = haystack[cursor..].find(&needle) {
        let start = cursor + rel;
        let boundary = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '<' || c == '/');
        if boundary {
            return Some(start);
        }
        cursor = start + needle.len();
    }
    None
}

/// 把 HTML 里指向本地旁置图片的 `src` 引用 base64 内联,产出自包含 HTML。
/// soffice 导出的 HTML 把图片写成 `<stem>_html_xxx.png` 同目录文件,iframe `srcDoc`
/// 加载不到这些相对路径 → 全部内联。已是 data: 的保留；远程/越界路径清空，
/// 本地缺失保留原值（浏览器加载不到，与历史行为一致）。双引号、单引号都处理。
fn inline_html_images_with_limit(
    html: &str,
    dir: &Path,
    total_limit: usize,
) -> Result<String, String> {
    if html.len() > total_limit {
        return Err(format!(
            "读取转换 HTML 失败: 预览大小超过上限（{} 字节 > {} 字节）",
            html.len(),
            total_limit
        ));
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
                Some(attr_start) => {
                    let val_start = attr_start + 4 + quote.len_utf8();
                    match result[val_start..].find(quote) {
                        Some(endrel) => {
                            let val_end = val_start + endrel;
                            let val = &result[val_start..val_end];
                            rebuilt.push_str(&result[from..val_start]); // 含 src="
                            if val.starts_with("data:") || val.is_empty() {
                                rebuilt.push_str(val);
                            } else {
                                match resolve_sidecar_path(&dir_canonical, val) {
                                    SidecarResolution::Safe(path) => {
                                        let uri = if let Some(cached) = cache.get(&path) {
                                            cached.clone()
                                        } else {
                                            match image_file_to_data_uri(&path) {
                                                Ok(uri) => {
                                                    cache.insert(path, uri.clone());
                                                    uri
                                                }
                                                Err(_) => String::new(),
                                            }
                                        };
                                        total_inline = total_inline.saturating_add(uri.len());
                                        if total_inline > total_limit {
                                            return Err(format!(
                                                "读取转换 HTML 失败: 预览总大小超过上限（{} 字节）",
                                                total_limit
                                            ));
                                        }
                                        rebuilt.push_str(&uri);
                                    }
                                    SidecarResolution::Missing => rebuilt.push_str(val),
                                    // Remote URLs, `file:`, absolute/`..` paths and
                                    // symlinks are cleared so the iframe neither
                                    // reads local files nor fetches remote beacons.
                                    SidecarResolution::Unsafe => {}
                                }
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
            return Err(format!(
                "读取转换 HTML 失败: 预览总大小超过上限（{} 字节）",
                total_limit
            ));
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
    let html = read_capped_text(pick).map_err(|e| format!("读取转换 HTML 失败: {e}"))?;
    if html.len() as u64 > EXTRACTED_TEXT_READ_CAP {
        return Err(format!(
            "读取转换 HTML 失败: 解码后超过 {} MB 读回上限",
            EXTRACTED_TEXT_READ_CAP / (1024 * 1024)
        ));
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

/// Shared tail of the office/PDF preview lanes: empty-page guard (with the
/// lane's own empty label), truncation flag at the page cap, then per-page
/// PNG → data-URI conversion.
fn pages_to_data_uris(
    pages: &[PathBuf],
    max_pages: u32,
    empty_label: &str,
) -> Result<(Vec<String>, bool), String> {
    if pages.is_empty() {
        return Err(empty_label.to_string());
    }
    let truncated = pages.len() > max_pages as usize;
    let visible = &pages[..pages.len().min(max_pages as usize)];
    let mut uris = Vec::with_capacity(visible.len());
    let mut total = 0usize;
    for p in visible {
        let uri = image_file_to_data_uri(p)?;
        total = total.saturating_add(uri.len());
        if total > MAX_PREVIEW_TOTAL_BYTES {
            return Err(format!(
                "预览总大小超过上限（{} 字节）",
                MAX_PREVIEW_TOTAL_BYTES
            ));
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

/// 扫描件 PDF OCR 兜底（被 [`super::ingest_pdf`] 在 pdftotext 空白时调用）。
/// pdftoppm 逐页转 PNG（150 dpi），每页跑 tesseract，拼接。
pub(super) fn ocr_pdf(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
) -> IngestResult {
    const PDF_OCR_MAX_PAGES: u32 = 30;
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

    // 临时目录：每次唯一，避免并发冲突。
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmpdir = std::env::temp_dir().join(format!("pinvou3-pdfocr-{ts}"));
    if let Err(e) = std::fs::create_dir_all(&tmpdir) {
        return IngestResult::warning(
            "pdf",
            &basename,
            result_path,
            byte_size,
            format!("创建临时目录失败: {e}"),
        );
    }

    let rendered = render_pdf_pages(path, &tmpdir, 150, PDF_OCR_MAX_PAGES.saturating_add(1));
    let result = match rendered {
        Ok(pages) => {
            if pages.is_empty() {
                IngestResult::warning(
                    "pdf",
                    &basename,
                    result_path,
                    byte_size,
                    "PDF 无文字层，且 pdftoppm 未产出可识别页",
                )
            } else {
                let mut parts = Vec::new();
                // OCR 失败（含 tesseract 超时被 kill）必须与「空白页」区分：
                // 部分页静默丢失会让用户/模型误以为内容完整。
                let mut failed_pages = 0usize;
                let truncated = pages.len() > PDF_OCR_MAX_PAGES as usize;
                for (idx, page) in pages.iter().take(PDF_OCR_MAX_PAGES as usize).enumerate() {
                    match ocr_image(page) {
                        Ok(text) if !text.trim().is_empty() => {
                            parts.push(format!("## 第 {} 页\n\n{}", idx + 1, text.trim()));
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
                // 仅「部分成功 + 部分失败」时在正文里注记；全部失败时 parts
                // 为空，走下方「未识别到文字」警告，失败注记不充当正文。
                if failed_pages > 0 && !parts.is_empty() {
                    content.push_str(&format!(
                        "\n\n> ⚠️ 有 {failed_pages} 页 OCR 处理失败（可能超时），内容可能不完整"
                    ));
                }
                if content.trim().is_empty() {
                    IngestResult::warning(
                        "pdf",
                        &basename,
                        result_path,
                        byte_size,
                        "扫描件 OCR 未识别到文字",
                    )
                } else {
                    // 同时带 markdown 与 warning（OCR 误差提示），不符合任何构造器，
                    // 保留字面量 —— 这是「正文 + 告警」的特例。
                    let tokens = super::estimate_tokens(&content);
                    IngestResult {
                        kind: "pdf".into(),
                        basename,
                        path: path_str.clone(),
                        markdown: Some(content),
                        token_estimate: tokens,
                        byte_size,
                        warning: Some("扫描件 PDF，内容由 OCR 提取，可能有识别误差".into()),
                    }
                }
            }
        }
        Err(message) => IngestResult::warning("pdf", &basename, result_path, byte_size, message),
    };

    let _ = std::fs::remove_dir_all(&tmpdir);
    result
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
            "<img src=\"http://evil.example/a.png\"><img src=\"/etc/passwd\"><img src=\"../{}/secret.png\"><img src=\"file:///etc/passwd\">",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        let out = inline_html_images(&html, dir.path()).unwrap();
        assert!(!out.contains("data:image"), "{out}");
        assert!(!out.contains("evil.example"), "{out}");
        assert!(!out.contains("/etc/passwd"), "{out}");
        assert!(!out.contains("secret.png"), "{out}");
    }

    #[test]
    fn inline_html_images_enforces_aggregate_budget() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("side.png"), b"png-bytes").unwrap();
        let err = inline_html_images_with_limit("<img src=\"side.png\">", dir.path(), 8).unwrap_err();
        assert!(preview_error_is_too_large(&err), "{err}");
    }

    #[test]
    fn inline_html_images_keeps_data_uris() {
        let dir = tempfile::tempdir().unwrap();
        let html = "<img src=\"data:image/png;base64,AAAA\">";
        assert_eq!(inline_html_images(html, dir.path()).unwrap(), html);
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
}

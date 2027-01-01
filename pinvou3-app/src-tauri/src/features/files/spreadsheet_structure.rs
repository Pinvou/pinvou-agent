//! XLSX-only structural metadata extraction.
//!
//! Calamine intentionally exposes cell values rather than presentation styles.
//! Some spreadsheets encode essential meaning in fill colors or merged
//! regions, so retain those OOXML facts as compact text annotations. Formula
//! extraction stays on calamine so shared formulas are expanded correctly.

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read, Seek};

const MAX_STYLE_CELLS: usize = 4_096;
const MAX_MERGED_RANGES: usize = 1_024;
const MAX_XML_ENTRY_BYTES: u64 = 32 * 1024 * 1024;

/// 上限单个工作表公式格张成面积。calamine 的 `worksheet_formula` 会按公式格
/// 位置把 `Range<String>` 物化成稠密网格（`Range::from_sparse`）：0.39 对
/// 越过 1e8 格的跨度返回干净错误，但在上限以内会按极值做一次
/// `vec![String::default(); len]` 分配（本守卫的 4M 格约 96 MB，calamine
/// 自身最坏可达 ~2.4 GB，内存受限主机仍可被 OOM 杀死）。必须在调用前按
/// 内容预扫跨度，把物化上限压回本仓库的策略值。
pub(super) const MAX_FORMULA_SPAN_CELLS: u64 = 4 * 1024 * 1024;

/// 值路径（`worksheet_range`）的同一策略上限（round-12 M-B）：公式格与
/// 全格共用 4M 格量程——值路径此前完全没有量程，两个对角格就能让 reader
/// 物化 ~99.6M 格（~3GB DataRef + ~4GB Range 转换，calamine 自身 1e8 上限
/// 只把最坏情形挡在 1e8 以上）。
pub(super) const MAX_VALUES_SPAN_CELLS: u64 = MAX_FORMULA_SPAN_CELLS;

/// 守卫侧同时追踪的数组公式区间上限。合法工作表的数组锚点以个位数计；超出
/// 即视为攻击者形状（守卫的区间×单元格成员判定成本必须自封顶），整表按
/// 未知跨度 fail closed。
const MAX_ARRAY_FORMULA_RANGES: usize = 256;

/// round-13 F-35：zip 单条目声明未压缩尺寸帽。calamine 在 open 时整读
/// sharedStrings/styles/theme/worksheets/content.xml，守卫的读取帽管不到
/// 它；以中央目录声明尺寸（零解压）拒绝炸弹条目。合法单条目实测
/// <100MiB。
const MAX_OOXML_ENTRY_BYTES: u64 = 128 * 1024 * 1024;

/// round-13 F-35：zip 全包声明未压缩总量帽——限制任意一次 ingest 的
/// 解压工作量上界（守卫两遍 + calamine open 共 ~3 遍同帽读取）。
const MAX_OOXML_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// round-13 F-70：单个 workbook.xml 里的 `<sheet>` 声明数上限。合法工作
/// 簿以十位/百位计；超出即攻击者形状（百万声明 × 重复 rel id 曾让每次
/// ingest 对同一条目做百万次解压）。配合守卫侧的每路径读取备忘录
/// （同路径只解压一次），声明数不再放大解压量；超帽整文件拒绝
/// （fail-closed，先于 open）。
const MAX_SHEET_DECLARATIONS: usize = 4096;

/// calamine `get_row_column` 的网格界（xlsx/mod.rs `MAX_ROWS`/`MAX_COLUMNS`，
/// 1 基）折算的 0 基上界；越界引用在 reader 里是解析错误（中止整表公式
/// 读取），守卫按同方向处理。
const GRID_MAX_ROW: u64 = 1_048_575;
const GRID_MAX_COLUMN: u64 = 16_383;

#[cfg(test)]
mod spreadsheet_span_security_tests {
    //! Born-RED security regressions for spreadsheet span-guard bypasses (PR #940 P1-1).
    //!
    //! Each fixture drives the guard with a small OOXML/ODS archive while calamine's
    //! real cell-reader iterators walk positions whose bounding box far exceeds the
    //! 4 MiB span policy yet stays below calamine's 100M `MAX_CELLS` ceiling. Tests
    //! measure calamine's extent via `worksheet_cells_reader` (never dense
    //! `Range` materialization) so a RED run cannot OOM the test process.

    use super::{
        FormulaSpanLimits, MAX_FORMULA_SPAN_CELLS, MAX_VALUES_SPAN_CELLS,
        formula_extraction_allowed, values_extraction_allowed, xlsx_formula_span_limits,
    };
    use std::io::Cursor;
    use std::sync::OnceLock;

    const TEST_CONTENT_TYPES: &str = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;
    const ROOT_RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    const WORKBOOK_ONE_SHEET: &str = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    const STANDARD_RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    const HUGE_SHEET: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576"><c r="CQ1048576"><f>SUM(2)</f><v>7</v></c></row></sheetData></worksheet>"#;
    const TINY_SHEET: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row></sheetData></worksheet>"#;
    const ODS_MIMETYPE: &str = "application/vnd.oasis.opendocument.spreadsheet";

    fn crc32_table() -> &'static [u32; 256] {
        static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
        TABLE.get_or_init(|| {
            let mut table = [0u32; 256];
            for (i, entry) in table.iter_mut().enumerate() {
                let mut crc = i as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
                *entry = crc;
            }
            table
        })
    }

    fn crc32(data: &[u8]) -> u32 {
        let table = crc32_table();
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc = (crc >> 8) ^ table[((crc ^ u32::from(byte)) & 0xFF) as usize];
        }
        crc ^ 0xFFFF_FFFF
    }

    /// Minimal stored ZIP with exact raw filename bytes and matching local headers.
    fn raw_stored_zip(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (raw_name, data) in entries {
            let crc = crc32(data);
            let size = u32::try_from(data.len()).unwrap();
            let name_len = u16::try_from(raw_name.len()).unwrap();
            let offset = u32::try_from(out.len()).unwrap();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(raw_name);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(raw_name);
        }
        let cd_size = u32::try_from(central.len()).unwrap();
        let cd_offset = u32::try_from(out.len()).unwrap();
        let count = u16::try_from(entries.len()).unwrap();
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn xlsx_entries(sheet_xml: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
        vec![
            (
                b"[Content_Types].xml".to_vec(),
                TEST_CONTENT_TYPES.as_bytes().to_vec(),
            ),
            (b"_rels/.rels".to_vec(), ROOT_RELS.as_bytes().to_vec()),
            (
                b"xl/workbook.xml".to_vec(),
                WORKBOOK_ONE_SHEET.as_bytes().to_vec(),
            ),
            (
                b"xl/_rels/workbook.xml.rels".to_vec(),
                STANDARD_RELS.as_bytes().to_vec(),
            ),
            (
                b"xl/worksheets/sheet1.xml".to_vec(),
                sheet_xml.as_bytes().to_vec(),
            ),
        ]
    }

    fn replace_entry(entries: &mut Vec<(Vec<u8>, Vec<u8>)>, name: &[u8], data: Vec<u8>) {
        if let Some(entry) = entries.iter_mut().find(|(n, _)| n == name) {
            entry.1 = data;
        } else {
            entries.push((name.to_vec(), data));
        }
    }

    fn assert_neither_allowed(limits: &FormulaSpanLimits, sheet: &str, context: &str) {
        assert!(
            !values_extraction_allowed(limits, sheet),
            "{context}: values_extraction_allowed must be false for {sheet}; limits={limits:?}"
        );
        assert!(
            !formula_extraction_allowed(limits, sheet),
            "{context}: formula_extraction_allowed must be false for {sheet}; limits={limits:?}"
        );
    }

    /// Calamine's real formula-reader pushed positions' origin-anchored extent
    /// `(max_row + 1, max_col + 1)`, measured without dense `Range` allocation.
    fn calamine_formula_extent(bytes: &[u8], sheet: &str) -> (u64, u64) {
        let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
            .expect("calamine opens the PoC workbook");
        assert!(
            matches!(wb, calamine::Sheets::Xlsx(_)),
            "PoC must route to calamine Xlsx (Xlsx precedes Xlsb/Ods)"
        );
        let calamine::Sheets::Xlsx(xlsx) = &mut wb else {
            unreachable!()
        };
        let mut reader = xlsx
            .worksheet_cells_reader(sheet)
            .expect("worksheet_cells_reader opens first matching sheet");
        let mut max_row = 0u64;
        let mut max_col = 0u64;
        while let Some(cell) = reader.next_formula().expect("next_formula walks stream") {
            if cell.get_value().is_empty() {
                continue;
            }
            let (row, col) = cell.get_position();
            max_row = max_row.max(u64::from(row) + 1);
            max_col = max_col.max(u64::from(col) + 1);
        }
        (max_row, max_col)
    }

    fn calamine_values_extent(bytes: &[u8], sheet: &str) -> (u64, u64) {
        let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
            .expect("calamine opens the PoC workbook");
        let calamine::Sheets::Xlsx(xlsx) = &mut wb else {
            panic!("PoC must route to calamine Xlsx");
        };
        let mut reader = xlsx
            .worksheet_cells_reader(sheet)
            .expect("worksheet_cells_reader opens");
        let mut max_row = 0u64;
        let mut max_col = 0u64;
        while let Some(cell) = reader.next_cell().expect("next_cell walks stream") {
            if matches!(cell.get_value(), calamine::DataRef::Empty) {
                continue;
            }
            let (row, col) = cell.get_position();
            max_row = max_row.max(u64::from(row) + 1);
            max_col = max_col.max(u64::from(col) + 1);
        }
        (max_row, max_col)
    }

    #[test]
    fn root_rels_over_32mib_cap_fails_closed_for_xlsx() {
        let mut root_rels = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            " ".repeat(32 * 1024 * 1024 + 65_536)
        );
        assert!(root_rels.len() as u64 > 32 * 1024 * 1024);
        let mut entries = xlsx_entries(HUGE_SHEET);
        replace_entry(&mut entries, b"_rels/.rels", root_rels.as_bytes().to_vec());
        root_rels.clear();
        let bytes = raw_stored_zip(&entries);

        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            !matches!(limits, FormulaSpanLimits::NotApplicable),
            "guard 32 MiB cap on root rels must not become NotApplicable (values/formulas allowed): {limits:?}"
        );
        assert_neither_allowed(&limits, "Map", "root rels >32 MiB");
        assert!(
            matches!(limits, FormulaSpanLimits::OverBound),
            "unmeasurable root rels on an Xlsx package must refuse pre-open via OverBound: {limits:?}"
        );
        assert!(
            super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, false).is_err(),
            "ingest pre-open gate must refuse before calamine worksheet_range/worksheet_formula"
        );

        let (rows, cols) = calamine_formula_extent(&bytes, "Map");
        assert_eq!((rows, cols), (1_048_576, 95));
        assert!(rows * cols < 100_000_000 && rows * cols > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn workbook_xml_mismatched_end_tag_keeps_spans_guarded() {
        let workbook = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><extra></mismatch><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let mut entries = xlsx_entries(HUGE_SHEET);
        replace_entry(
            &mut entries,
            b"xl/workbook.xml",
            workbook.as_bytes().to_vec(),
        );
        let bytes = raw_stored_zip(&entries);

        let limits = xlsx_formula_span_limits(&bytes);
        assert_neither_allowed(&limits, "Map", "mismatched end tag tolerated by calamine");
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if map.values.get("Map") == Some(&(1_048_576, 95))),
            "guard must tolerate the mismatched tag like calamine and compute real spans: {limits:?}"
        );

        let (rows, cols) = calamine_values_extent(&bytes, "Map");
        assert_eq!((rows, cols), (1_048_576, 95));
    }

    #[test]
    fn dummy_workbook_bin_does_not_short_circuit_xlsx_values_guard() {
        let mut entries = xlsx_entries(HUGE_SHEET);
        entries.push((b"xl/workbook.bin".to_vec(), b"\x00\x01binjunk".to_vec()));
        let bytes = raw_stored_zip(&entries);

        let limits = xlsx_formula_span_limits(&bytes);
        assert_neither_allowed(&limits, "Map", "dummy xl/workbook.bin on Xlsx");
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if map.values.get("Map") == Some(&(1_048_576, 95))),
            "dummy workbook.bin must not skip Xlsx span computation: {limits:?}"
        );

        let (body, values_sheets, unavailable) =
            super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, false).expect(
                "per-sheet guard skip keeps ingest in calamine without dense materialization",
            );
        assert!(!values_sheets && unavailable == 1, "{body}");
        assert!(body.contains("values unavailable"), "{body}");
        assert!(!body.contains("SUM("), "{body}");

        let (rows, cols) = calamine_values_extent(&bytes, "Map");
        assert_eq!((rows, cols), (1_048_576, 95));
    }

    #[test]
    fn dummy_workbook_bin_never_skips_polyglot_ods_overbound_prescan() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
    <office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0">
    <office:body><office:spreadsheet>
    <table:table table:name="Huge">
    <table:table-row>
    <table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell>
    </table:table-row>
    <table:table-row table:number-rows-repeated="6000">
    <table:table-cell table:number-columns-repeated="16000"/>
    <table:table-cell office:value-type="string"><text:p>b</text:p></table:table-cell>
    </table:table-row>
    </table:table>
    </office:spreadsheet></office:body>
    </office:document-content>"#;
        let manifest = r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#;
        let bytes = raw_stored_zip(&[
            (b"mimetype".to_vec(), ODS_MIMETYPE.as_bytes().to_vec()),
            (
                b"META-INF/manifest.xml".to_vec(),
                manifest.as_bytes().to_vec(),
            ),
            (b"content.xml".to_vec(), content.as_bytes().to_vec()),
            (b"xl/workbook.bin".to_vec(), b"\x00\x01binjunk".to_vec()),
        ]);

        // Assert pre-open refusal BEFORE calling ingest/open so a RED run never
        // enters Ods::new open-time materialization.
        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            matches!(limits, FormulaSpanLimits::OverBound),
            "ODS content.xml OverBound prescan must precede xl/workbook.bin short-circuit: {limits:?}"
        );
        assert_neither_allowed(&limits, "Huge", "polyglot ODS with dummy workbook.bin");
        let error = super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, false)
            .expect_err("polyglot hostile ODS must be refused before Ods::new");
        assert!(error.contains("值量程策略"), "{error}");
    }

    #[test]
    fn benign_polyglot_ods_with_workbook_bin_still_ingests() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
    <office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
    <office:body><office:spreadsheet>
    <table:table table:name="Data">
    <table:table-row><table:table-cell office:value-type="string"><text:p>hello</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="42"><text:p>42</text:p></table:table-cell></table:table-row>
    </table:table>
    </office:spreadsheet></office:body>
    </office:document-content>"#;
        let manifest = r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#;
        let bytes = raw_stored_zip(&[
            (b"mimetype".to_vec(), ODS_MIMETYPE.as_bytes().to_vec()),
            (
                b"META-INF/manifest.xml".to_vec(),
                manifest.as_bytes().to_vec(),
            ),
            (b"content.xml".to_vec(), content.as_bytes().to_vec()),
            (b"xl/workbook.bin".to_vec(), b"\x00\x01binjunk".to_vec()),
        ]);
        let wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.clone())).unwrap();
        assert!(
            matches!(wb, calamine::Sheets::Ods(_)),
            "expected Ods fallback"
        );
        let (body, values_sheets, unavailable) =
            super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, false)
                .expect("benign ODS polyglot should ingest via Ods");
        assert!(values_sheets && unavailable == 0, "{body}");
        assert!(body.contains("hello") && body.contains("42"), "{body}");
    }

    #[test]
    fn zip_raw_key_collision_matches_calamine_zip_path_cache() {
        // Three distinct raw names:
        // A (#0) raw UTF-8 lowercase path -> tiny sheet
        // B (#1) raw UTF-8 uppercase `XL/` path -> huge sheet; raw-byte normalization
        //     makes A and B collide in calamine's ZipPathCache, last (#1 = B) wins.
        // C (#2) raw CP437 byte 0x82 name -> decodes to the same Rust `&str` as A
        //     (`é`), so the legacy decoded-name `paths` map let C overwrite the name
        //     string while `by_name` still found raw UTF-8 A (#0).
        let a_name = b"xl/worksheets/\xc3\xa9.xml".to_vec();
        let b_name = b"XL/worksheets/\xc3\xa9.xml".to_vec();
        let c_name = b"xl/worksheets/\x82.xml".to_vec();
        assert_ne!(a_name, b_name);
        assert_ne!(a_name, c_name);
        assert_ne!(b_name, c_name);

        let mut entries = xlsx_entries(HUGE_SHEET);
        entries.retain(|(name, _)| name != b"xl/worksheets/sheet1.xml");
        let workbook_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/é.xml"/></Relationships>"#;
        replace_entry(
            &mut entries,
            b"xl/_rels/workbook.xml.rels",
            workbook_rels.as_bytes().to_vec(),
        );
        entries.push((a_name, TINY_SHEET.as_bytes().to_vec()));
        entries.push((b_name, HUGE_SHEET.as_bytes().to_vec()));
        entries.push((c_name, TINY_SHEET.as_bytes().to_vec()));
        let bytes = raw_stored_zip(&entries);

        let limits = xlsx_formula_span_limits(&bytes);
        assert_neither_allowed(&limits, "Map", "3-key raw zip collision");
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if map.values.get("Map") == Some(&(1_048_576, 95))),
            "guard must measure the same zip entry index as calamine's ZipPathCache: {limits:?}"
        );

        let (f_rows, f_cols) = calamine_formula_extent(&bytes, "Map");
        assert_eq!((f_rows, f_cols), (1_048_576, 95));
        let (v_rows, v_cols) = calamine_values_extent(&bytes, "Map");
        assert_eq!((v_rows, v_cols), (1_048_576, 95));
    }

    #[test]
    fn qname_v_swallow_mismatch_blocks_real_values_and_formula_extent() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x="urn:x"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c><c r="B1"><v><x:v></v></c><c r="CQ1048576"><f>SUM(2)</f><v>7</v></c></row></sheetData></worksheet>"#;
        let bytes = raw_stored_zip(&xlsx_entries(worksheet));

        // Check gates first so a RED run fails before any calamine allocation.
        let limits = xlsx_formula_span_limits(&bytes);
        assert_neither_allowed(&limits, "Map", "prefixed <x:v> QName swallow differential");
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map))
                if map.formulas.get("Map") == Some(&(1_048_576, 95))
                    && map.values.get("Map") == Some(&(1_048_576, 95))),
            "guard formula and value spans must both reach the distant cell: {limits:?}"
        );

        let (f_rows, f_cols) = calamine_formula_extent(&bytes, "Map");
        assert_eq!((f_rows, f_cols), (1_048_576, 95));
        assert!(f_rows * f_cols < 100_000_000);
        let (v_rows, v_cols) = calamine_values_extent(&bytes, "Map");
        assert_eq!((v_rows, v_cols), (1_048_576, 95));
    }

    #[test]
    fn qname_f_close_tag_mismatch_blocks_real_array_formula_extent() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x="urn:x"><sheetData><row r="1"><c r="A1"><f t="array" ref="A1:ALP50000"></x:f>SUM(1)</f></c><row r="50000"><c r="ALP50000" r="A1"><v>1</v></c></row></sheetData></worksheet>"#;
        let bytes = raw_stored_zip(&xlsx_entries(worksheet));

        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            !formula_extraction_allowed(&limits, "Map"),
            "guard must match </f> by full QName: {limits:?}"
        );
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if map.formulas.get("Map") == Some(&(50_000, 1_004))),
            "formula span must cover array ref anchor and walked placeholder: {limits:?}"
        );

        let (f_rows, f_cols) = calamine_formula_extent(&bytes, "Map");
        assert_eq!((f_rows, f_cols), (50_000, 1_004));
        assert!(f_rows * f_cols < 100_000_000 && f_rows * f_cols > MAX_FORMULA_SPAN_CELLS);

        // Values stay tiny in calamine (last r="A1" lands at A1), so ingest runs the
        // value path safely and must skip only formula annotations.
        let (body, values_sheets, _) =
            super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, false)
                .expect("bounded values range ingests safely");
        assert!(values_sheets, "{body}");
        assert!(!body.contains("### 工作表公式"), "{body}");
        assert!(!body.contains("=SUM(1)"), "{body}");
    }

    #[test]
    fn sheet_name_prefixed_alias_cannot_steal_tiny_span_for_huge_sheet() {
        // Variant 1: x:name="Map" on first <sheet> makes legacy guard key tiny under
        // "Map", while calamine names sheet 1 "Other" and sheet 2 "Map" (huge).
        let workbook = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:x="urn:x"><sheets><sheet name="Other" x:name="Map" sheetId="1" r:id="rIdTiny"/><sheet name="Map" sheetId="2" r:id="rIdHuge"/></sheets></workbook>"#;
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdTiny" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/tiny.xml"/><Relationship Id="rIdHuge" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/huge.xml"/></Relationships>"#;
        for (label, workbook) in [
            ("x:name aliases huge onto tiny name", workbook.to_string()),
            (
                "x:name decoy renames first Map to Decoy",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:x="urn:x"><sheets><sheet name="Map" x:name="Decoy" sheetId="1" r:id="rIdHuge"/><sheet name="Map" sheetId="2" r:id="rIdTiny"/></sheets></workbook>"#.to_string(),
            ),
        ] {
            let mut entries = xlsx_entries(TINY_SHEET);
            replace_entry(&mut entries, b"xl/workbook.xml", workbook.into_bytes());
            replace_entry(&mut entries, b"xl/_rels/workbook.xml.rels", rels.as_bytes().to_vec());
            entries.push((b"xl/worksheets/tiny.xml".to_vec(), TINY_SHEET.as_bytes().to_vec()));
            entries.push((b"xl/worksheets/huge.xml".to_vec(), HUGE_SHEET.as_bytes().to_vec()));
            let bytes = raw_stored_zip(&entries);

            let limits = xlsx_formula_span_limits(&bytes);
            assert_neither_allowed(&limits, "Map", label);

            let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes.clone())).unwrap();
            use calamine::Reader as _;
            let names = wb.sheet_names();
            assert!(names.iter().any(|n| n == "Map"), "{label}: {names:?}");
            let calamine::Sheets::Xlsx(xlsx) = &mut wb else {
                panic!("expected Xlsx for {label}");
            };
            let mut reader = xlsx.worksheet_cells_reader("Map").unwrap();
            let mut max_row = 0u64;
            let mut max_col = 0u64;
            while let Some(cell) = reader.next_formula().unwrap() {
                if cell.get_value().is_empty() {
                    continue;
                }
                let (r, c) = cell.get_position();
                max_row = max_row.max(u64::from(r) + 1);
                max_col = max_col.max(u64::from(c) + 1);
            }
            assert_eq!((max_row, max_col), (1_048_576, 95), "{label}: calamine .find must open huge sheet");
        }
    }

    #[test]
    fn oversized_first_duplicate_sheet_name_keeps_name_claimed() {
        let mut huge_padded = HUGE_SHEET.replacen("</worksheet>", "", 1);
        huge_padded.push_str(&format!("<!--{}-->", " ".repeat(32 * 1024 * 1024 + 65_536)));
        assert!(huge_padded.len() as u64 > 32 * 1024 * 1024);
        assert!(huge_padded.len() as u64 <= 128 * 1024 * 1024);

        let workbook = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/><sheet name="Map" sheetId="2" r:id="rId2"/></sheets></workbook>"#;
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/big.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/tiny.xml"/></Relationships>"#;
        let mut entries = xlsx_entries(TINY_SHEET);
        replace_entry(
            &mut entries,
            b"xl/workbook.xml",
            workbook.as_bytes().to_vec(),
        );
        replace_entry(
            &mut entries,
            b"xl/_rels/workbook.xml.rels",
            rels.as_bytes().to_vec(),
        );
        entries.push((b"xl/worksheets/big.xml".to_vec(), huge_padded.into_bytes()));
        entries.push((
            b"xl/worksheets/tiny.xml".to_vec(),
            TINY_SHEET.as_bytes().to_vec(),
        ));
        let bytes = raw_stored_zip(&entries);

        let limits = xlsx_formula_span_limits(&bytes);
        assert_neither_allowed(&limits, "Map", ">32 MiB first duplicate Map");
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if !map.values.contains_key("Map") && !map.formulas.contains_key("Map")),
            "unmeasured first duplicate must own the name and leave it absent: {limits:?}"
        );

        // Calamine opens Xlsx without reading worksheet bodies at open, resolves
        // "Map" to the first (huge) sheet via .find, and streams distant positions.
        let (rows, cols) = calamine_values_extent(&bytes, "Map");
        assert_eq!((rows, cols), (1_048_576, 95));
        assert!(rows * cols < 100_000_000 && rows * cols > MAX_VALUES_SPAN_CELLS);
    }

    #[test]
    fn workbook_and_workbook_rels_over_32mib_fail_closed() {
        for entry_name in [
            b"xl/workbook.xml".as_slice(),
            b"xl/_rels/workbook.xml.rels".as_slice(),
        ] {
            let mut xml = String::from(r#"<?xml version="1.0"?>"#);
            xml.push_str(&" ".repeat(32 * 1024 * 1024 + 65_536));
            xml.push_str(if entry_name == b"xl/workbook.xml" {
                WORKBOOK_ONE_SHEET.trim_start_matches("<?xml version=\"1.0\"?>")
            } else {
                STANDARD_RELS.trim_start_matches("<?xml version=\"1.0\"?>")
            });
            let mut entries = xlsx_entries(HUGE_SHEET);
            replace_entry(&mut entries, entry_name, xml.into_bytes());
            let bytes = raw_stored_zip(&entries);
            let limits = xlsx_formula_span_limits(&bytes);
            assert_neither_allowed(&limits, "Map", "workbook/rels >32 MiB");
            assert!(
                matches!(limits, FormulaSpanLimits::OverBound),
                "Xlsx metadata >32 MiB must fail closed via OverBound: {limits:?}"
            );
        }
    }

    #[test]
    fn genuine_xlsb_limits_variant_allows_only_values_and_xlsx_never_uses_it() {
        // Limits(None) is the binary XLSB residual (values allowed under calamine
        // 1e8 MAX_CELLS + F-35 declared-size caps; formulas blocked).
        assert!(values_extraction_allowed(
            &FormulaSpanLimits::Limits(None),
            "Sheet1"
        ));
        assert!(!formula_extraction_allowed(
            &FormulaSpanLimits::Limits(None),
            "Sheet1"
        ));

        // Non-zip bytes stay NotApplicable (OLE2 XLS bounded at open).
        assert!(matches!(
            xlsx_formula_span_limits(b"not a zip"),
            FormulaSpanLimits::NotApplicable
        ));
    }

    fn worksheet_xml(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">{body}</worksheet>"#
        )
    }

    fn limits_and_bytes(sheet_xml: &str) -> (Vec<u8>, FormulaSpanLimits) {
        let bytes = raw_stored_zip(&xlsx_entries(sheet_xml));
        let limits = xlsx_formula_span_limits(&bytes);
        (bytes, limits)
    }

    #[test]
    fn stray_sheet_data_end_before_real_sheet_data_blocks_both_spans() {
        for preamble in [
            r#"<dimension ref="A1:CQ1048576"/><row r="1"><c r="A1"><f>SUM(0)</f><v>1</v></c></row></sheetData>"#,
            r#"</sheetData><row r="1"><c r="A1"><f>SUM(0)</f><v>1</v></c></row>"#,
            r#"<extLst></sheetData>"#,
        ] {
            let xml = worksheet_xml(&format!(
                "{preamble}<sheetData><row r=\"1\"><c r=\"A1\"><f>SUM(1)</f><v>1</v></c></row><row r=\"1048576\"><c r=\"CQ1048576\"><f>SUM(2)</f><v>7</v></c></row></sheetData>"
            ));
            let (bytes, limits) = limits_and_bytes(&xml);
            assert_neither_allowed(&limits, "Map", "stray </sheetData> in preamble");

            let formula_extent = calamine_formula_extent(&bytes, "Map");
            let value_extent = calamine_values_extent(&bytes, "Map");
            assert_eq!(formula_extent, (1_048_576, 95));
            assert_eq!(value_extent, (1_048_576, 95));
            let cells = formula_extent.0 * formula_extent.1;
            assert!(cells > MAX_FORMULA_SPAN_CELLS && cells < 100_000_000);
        }
    }

    #[test]
    fn stray_sheet_data_end_with_small_valid_sheet_still_allowed() {
        let xml = worksheet_xml(
            r#"<dimension ref="A1:B2"/><row r="1048576"><c r="XFD1048576"><f>SUM(9)</f><v>9</v></c></row></sheetData><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="2"><c r="B2"><f>SUM(2)</f><v>2</v></c></row></sheetData>"#,
        );
        let (bytes, limits) = limits_and_bytes(&xml);
        assert!(
            values_extraction_allowed(&limits, "Map") && formula_extraction_allowed(&limits, "Map"),
            "stray End and preamble decoy row must not block a small real sheet: {limits:?}"
        );
        assert_eq!(
            calamine_formula_extent(&bytes, "Map"),
            (2, 2),
            "calamine skips preamble decoy row and walks real sheetData"
        );
        assert_eq!(calamine_values_extent(&bytes, "Map"), (2, 2));

        let (body, has_values, unavailable) =
            super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, false)
                .expect("small valid sheet must ingest");
        assert!(has_values && unavailable == 0, "{body}");
        assert!(body.contains("=SUM(1)"), "{body}");
    }

    #[test]
    fn preamble_noise_dimension_and_self_closing_match_calamine() {
        let xml = worksheet_xml(
            r#"<!-- </sheetData><row r="1048576"> --><?pi </sheetData>?><dimension ref="A1:XFD1048576"/><dimension ref="B2:A1"/></dimension><extLst><ext uri="x"><sheetDataExtra/></ext></extLst><row r="not-a-row"/><c r="not-a-cell"/><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="2"><c r="B2"><f>SUM(2)</f><v>2</v></c></row></sheetData>"#,
        );
        let (bytes, limits) = limits_and_bytes(&xml);
        assert!(
            values_extraction_allowed(&limits, "Map") && formula_extraction_allowed(&limits, "Map"),
            "preamble noise must be skipped like calamine XlsxCellReader::new: {limits:?}"
        );
        assert_eq!(calamine_formula_extent(&bytes, "Map"), (2, 2));
        assert_eq!(calamine_values_extent(&bytes, "Map"), (2, 2));
    }

    #[test]
    fn invalid_dimension_in_preamble_fails_closed_like_calamine() {
        for preamble in [
            r#"<dimension/>"#,
            r#"<dimension ref="A0"/>"#,
            r#"<dimension ref="A1:B2:C3"/>"#,
            r#"<dimension ref="XFE1"/>"#,
            r#"<dimension ref="A1:A1048577"/>"#,
            r#"<dimension ref="A1&amp;"/>"#,
            r#"<dimension bad/>"#,
            r#"<dimension ref=A1/>"#,
        ] {
            let xml = worksheet_xml(&format!(
                "{preamble}<sheetData><row r=\"1\"><c r=\"A1\"><f>SUM(1)</f><v>1</v></c></row></sheetData>"
            ));
            let (bytes, limits) = limits_and_bytes(&xml);
            assert_neither_allowed(&limits, "Map", "invalid preamble dimension");

            let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap();
            let calamine::Sheets::Xlsx(xlsx) = &mut wb else {
                panic!("expected Xlsx");
            };
            assert!(
                xlsx.worksheet_cells_reader("Map").is_err(),
                "calamine XlsxCellReader::new must also reject dimension: {preamble}"
            );
        }
    }

    #[test]
    fn eof_before_sheet_data_fails_closed_without_panic() {
        for xml in [
            worksheet_xml(""),
            worksheet_xml(r#"<dimension ref="A1:A1"/>"#),
            worksheet_xml(r#"<row r="1"><c r="A1"><v>1</v></c></row>"#),
            worksheet_xml(r#"<dimension ref="A1:A1"/><sheetData>"#),
            worksheet_xml(r#"<worksheet><broken"#),
        ] {
            let (bytes, limits) = limits_and_bytes(&xml);
            assert_neither_allowed(&limits, "Map", "Eof before sheetData");

            let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap();
            let calamine::Sheets::Xlsx(xlsx) = &mut wb else {
                panic!("expected Xlsx");
            };
            if let Ok(mut reader) = xlsx.worksheet_cells_reader("Map") {
                assert!(
                    reader.next_cell().is_err(),
                    "calamine cell walk must fail after premature Eof: {xml}"
                );
            }
        }
    }
}

#[derive(Debug, Default)]
struct Fill {
    pattern: Option<String>,
    foreground: Option<String>,
    background: Option<String>,
}

impl Fill {
    fn label(&self) -> Option<String> {
        let pattern = self.pattern.as_deref().unwrap_or("none");
        if pattern == "none" {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(color) = &self.foreground {
            parts.push(format!("fill {color}"));
        } else if let Some(color) = &self.background {
            parts.push(format!("background {color}"));
        } else {
            parts.push(format!("fill pattern {pattern}"));
        }
        if pattern != "none" && pattern != "solid" {
            parts.push(format!("pattern {pattern}"));
        }
        Some(flatten_text(&parts.join(", ")))
    }
}

#[derive(Debug, Default)]
struct SheetAnnotations {
    fills: BTreeMap<String, Vec<String>>,
    merged_ranges: Vec<String>,
    style_cells_truncated: bool,
    merges_truncated: bool,
}

pub(super) fn xlsx_structure_annotations(bytes: &[u8]) -> Result<Option<String>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("打开 XLSX 结构失败: {error}"))?;
    let style_fills = read_zip_text(&mut archive, "xl/styles.xml")?
        .map(|styles| parse_style_fills(&styles))
        .transpose()?
        .unwrap_or_default();

    let workbook = read_zip_text(&mut archive, "xl/workbook.xml")?
        .ok_or_else(|| "XLSX 缺少 workbook.xml".to_string())?;
    let relationships = read_zip_text(&mut archive, "xl/_rels/workbook.xml.rels")?
        .ok_or_else(|| "XLSX 缺少 workbook relationships".to_string())?;
    let relationship_targets = parse_relationship_targets(&relationships)?;
    let sheets = parse_sheets(&workbook)?;

    let mut rendered = String::new();
    for (sheet_name, relationship_id) in sheets {
        let Some(target) = relationship_targets.get(&relationship_id) else {
            continue;
        };
        let Some(path) = normalized_sheet_path(target) else {
            continue;
        };
        let Some(xml) = read_zip_text(&mut archive, &path)? else {
            continue;
        };
        let annotations = parse_sheet_annotations(&xml, &style_fills)?;
        if annotations.fills.is_empty() && annotations.merged_ranges.is_empty() {
            continue;
        }
        rendered.push_str("### 工作表结构：");
        rendered.push_str(&flatten_text(&sheet_name));
        rendered.push('\n');
        for (fill, cells) in annotations.fills {
            rendered.push_str("- ");
            rendered.push_str(&fill);
            rendered.push_str(": ");
            rendered.push_str(&cells.join(", "));
            rendered.push('\n');
        }
        if annotations.style_cells_truncated {
            rendered.push_str("- 填充单元格过多，以上列表已截断\n");
        }
        if !annotations.merged_ranges.is_empty() {
            rendered.push_str("- 合并区域: ");
            rendered.push_str(&annotations.merged_ranges.join(", "));
            rendered.push('\n');
        }
        if annotations.merges_truncated {
            rendered.push_str("- 合并区域过多，以上列表已截断\n");
        }
        rendered.push('\n');
    }

    Ok((!rendered.is_empty()).then_some(rendered))
}

/// Spreadsheet span-guard applicability plus the per-sheet spans.
///
/// Applicability mirrors `open_workbook_auto_from_rs` for zip readers: calamine
/// tries `Xls` (OLE2 only) then `Xlsx`, then `Xlsb`, then `Ods` (ignoring file
/// extension). Only an opened `Xlsx` reader needs per-sheet XML span maps; ODS
/// materializes at open time and is bounded pre-open by the `content.xml`
/// prescan (`OverBound`), while XLS is prebuilt on a bounded CFB grid. Binary
/// XLSB (`Limits(None)`) is the sole values-only residual, and callers in
/// `ingest_office` additionally verify the concrete opened `Sheets` variant so
/// a misclassified XLSX can never run `worksheet_range`/`worksheet_formula`
/// without a `Limits(Some)` entry.
#[derive(Debug)]
pub(super) enum FormulaSpanLimits {
    /// Calamine cannot open this package as `Xlsx`, and either it is not a zip
    /// (OLE2 `.xls` or non-workbook bytes), or `workbook_location` cleanly
    /// walked `_rels/.rels` without an `officeDocument` relationship and the
    /// zip carries no `xl/workbook.bin` XLSB entry (any `content.xml` has
    /// already passed the ODS `OverBound` prescan).
    NotApplicable,
    /// Per-sheet formula and value spans computed with calamine-matched zip
    /// entry resolution and XML reader settings. `None` (`Limits(None)`) is
    /// reserved exclusively for binary XLSB fallback candidates (`xl/workbook.bin`
    /// reachable in calamine's `ZipPathCache` and either no root officeDocument
    /// or a `workbook.bin` officeDocument target whose body is not XML).
    Limits(Option<FormulaSheetLimits>),
    /// Package is refused before calamine open (declared zip size caps,
    /// >`MAX_VALUES_SPAN_CELLS` or unreadable ODS `content.xml`, too many sheet
    /// declarations, or an officeDocument/XLSX root-rels/workbook/rels read or
    /// parse failure the guard cannot bound — including exceeding the guard's
    /// 32 MiB read cap where calamine streams uncapped). In `ingest_office`
    /// this maps to the documented F-36 refusal + LibreOffice CSV fallback
    /// policy (Calc's own open-time parsing of such files is residual P3).
    OverBound,
}

#[derive(Debug)]
pub(super) struct FormulaSheetLimits {
    pub formulas: HashMap<String, (u64, u64)>,
    pub values: HashMap<String, (u64, u64)>,
}

/// Normalize a zip entry name or part path exactly like calamine's
/// `normalize_zip_path` (`utils.rs:538`): `\` -> `/` and ASCII lowercase on
/// raw bytes (non-ASCII bytes untouched).
fn normalize_zip_path(path: &[u8]) -> Vec<u8> {
    path.iter()
        .map(|&byte| match byte {
            b'\\' => b'/',
            _ => byte.to_ascii_lowercase(),
        })
        .collect()
}

/// Build calamine's `ZipPathCache` equivalent (`utils.rs:509-517`): map
/// normalized **raw** entry-name bytes to the entry index in `archive`'s
/// deduplicated table, last entry winning. Raw bytes never fail UTF-8 decoding,
/// and non-UTF-8 names simply occupy their own keys without colliding with
/// UTF-8 XML part paths. Open entries by `index` with
/// `enforce_header_consistency(true)` exactly like calamine's `zip_entry_by_index`.
type RawZipPathCache = HashMap<Vec<u8>, usize>;

fn zip_path_cache<R: Read + Seek>(archive: &zip::ZipArchive<R>) -> RawZipPathCache {
    archive
        .file_names_raw()
        .enumerate()
        .map(|(index, name)| (normalize_zip_path(name), index))
        .collect()
}

/// Per-sheet formula-cell span `(rows, cols)` (by sheet name) for an OOXML
/// package. Worksheet and relationship resolution uses calamine's raw-byte
/// `ZipPathCache` semantics so the guard inspects the exact entry calamine opens.
pub(super) fn xlsx_formula_span_limits(bytes: &[u8]) -> FormulaSpanLimits {
    let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) else {
        return FormulaSpanLimits::NotApplicable;
    };
    // round-13 F-35：中央目录声明尺寸门（先于一切内容读取/形态判定）。
    let mut total_declared: u64 = 0;
    for index in 0..archive.len() {
        let Ok(file) = archive.by_index_raw(index) else {
            return FormulaSpanLimits::OverBound;
        };
        let declared = file.size();
        if declared > MAX_OOXML_ENTRY_BYTES {
            return FormulaSpanLimits::OverBound;
        }
        total_declared = total_declared.saturating_add(declared);
        if total_declared > MAX_OOXML_TOTAL_BYTES {
            return FormulaSpanLimits::OverBound;
        }
    }

    // ODS `content.xml` 预扫必须先于一切 `xl/workbook.bin` / 根 rels 分支：
    // ODS+复合包（含 dummy workbook.bin）在 Xlsx/Xlsb 失败后落到 `Ods::new`，
    // 后者在 open 内稠密物化。读取条目与 `Ods::new` 的 `zip_entry_by_name`
    // 完全一致（`index_for_name` raw 优先 + header consistency）。
    match read_ods_content_xml(&mut archive) {
        Ok(Some(content)) => {
            if ods_materialization_bound(&content)
                .map_or(true, |bound| bound > MAX_VALUES_SPAN_CELLS)
            {
                return FormulaSpanLimits::OverBound;
            }
        }
        Ok(None) => {}
        Err(_) => return FormulaSpanLimits::OverBound,
    }

    let cache = zip_path_cache(&archive);
    let has_workbook_bin = cache.contains_key(&normalize_zip_path(b"xl/workbook.bin"));

    let (base, name) = match workbook_location(&mut archive, &cache) {
        Ok(Some(location)) => location,
        Ok(None) => {
            // 根 rels 干净走完 `</Relationships>` 且无 officeDocument：
            // calamine `read_package_relationships` 必返回 RelationshipNotFound，
            // `Xlsx::new` 不可能成功。有 `xl/workbook.bin` 才允许落入二进制
            // XLSB 值残差（公式仍封锁），否则 Ods（已预扫有界）/失败打开。
            return if has_workbook_bin {
                FormulaSpanLimits::Limits(None)
            } else {
                FormulaSpanLimits::NotApplicable
            };
        }
        // 根 rels 存在但守卫读不出（>32 MiB 帽、header 不一致、XML/属性解析
        // 失败）：calamine 流式读取可能照常打开 Xlsx——预开拒绝（fail-closed）。
        Err(_) => return FormulaSpanLimits::OverBound,
    };

    match compute_xlsx_sheet_limits(&mut archive, &cache, &base, &name) {
        Ok(limits) => FormulaSpanLimits::Limits(Some(limits)),
        // officeDocument Target 指向二进制 `workbook.bin`（真实 .xlsb 布局），
        // 二进制体不能按 XML 工作簿解析时交给 XLSB 分支；值/公式仍由
        // `ingest_office` 按实际打开的 `Sheets` 变体收口。
        Err(_) if name == "workbook.bin" && has_workbook_bin => FormulaSpanLimits::Limits(None),
        // Xlsx 的 workbook / workbook.rels 读取、32 MiB 帽、XML 或属性解析
        // 失败一律预开 fail-closed，绝不返回值放行的 Limits(None)/NotApplicable。
        Err(_) => FormulaSpanLimits::OverBound,
    }
}

fn compute_xlsx_sheet_limits<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    cache: &RawZipPathCache,
    base: &str,
    name: &str,
) -> Result<FormulaSheetLimits, String> {
    let relationships_xml =
        read_formula_zip_text(archive, cache, &format!("{base}_rels/{name}.rels"))?
            .ok_or("XLSX 缺少 workbook relationships")?;
    let workbook_xml = read_formula_zip_text(archive, cache, &format!("{base}{name}"))?
        .ok_or("XLSX 缺少 workbook 条目")?;
    let relationships = parse_relationships(&relationships_xml)?;
    let sheets = parse_sheets(&workbook_xml)?;
    if sheets.len() > MAX_SHEET_DECLARATIONS {
        return Err("XLSX sheet 声明数超帽".to_string());
    }
    // calamine `read_workbook` 对每个 `<sheet>` 立即校验 rel_id 存在与关系
    // Type；任一不满足则 `Xlsx::new` 失败，这里按包级失败 fail-closed。
    for (_, relationship_id) in &sheets {
        let Some((_, rel_type)) = relationships.get(relationship_id) else {
            return Err("XLSX 工作表关系缺失".to_string());
        };
        if !matches!(
            rel_type.rsplit('/').next(),
            Some("worksheet" | "chartsheet" | "dialogsheet" | "xlMacrosheet" | "xlIntlMacrosheet")
        ) {
            return Err("XLSX 工作表关系类型不支持".to_string());
        }
    }

    let mut formulas = HashMap::new();
    let mut values = HashMap::new();
    // 表名在关系查找、解压、量程计算之前先占位：首个同名 `<sheet>` 永远拥有
    // 该名字（calamine `worksheet_cells_reader` 用 `.find` 取首个），即便
    // 首个条目 >32 MiB 或量不出跨度，也不让后续同名小表顶替绑定。
    let mut seen_sheet_names: HashSet<String> = HashSet::new();
    // Decompress each zip entry index at most once (calamine's cache can map
    // multiple path keys to the same index); memoize span results by index
    // rather than full XML strings to bound decompression cost for repeated
    // rel targets without keeping every worksheet XML string resident (128 MiB
    // cap on declared entry size).
    let mut sheet_span_cache: HashMap<usize, (Option<(u64, u64)>, Option<(u64, u64)>)> =
        HashMap::new();
    for (sheet_name, relationship_id) in sheets {
        if !seen_sheet_names.insert(sheet_name.clone()) {
            continue;
        }
        let Some((target, _)) = relationships.get(&relationship_id) else {
            continue;
        };
        let path = if let Some(absolute) = target.strip_prefix('/') {
            absolute.to_string()
        } else {
            format!("{base}{target}")
        };
        let Some(&index) = cache.get(&normalize_zip_path(path.as_bytes())) else {
            // calamine `worksheet_cells_reader` 对缺失条目返回 WorksheetNotFound
            // Err（不物化）；该名字已在 seen 中占位，map 缺席即两路封锁。
            continue;
        };
        // 公式 reader（next_formula/read_formula）与值 reader（next_cell/read_value）
        // 对 `<f>`/`<v>`/`<is>` 子树消费规则不同，分别独立走查；任一侧失败只
        // 缺席对应 map（两路门对缺席键都返回 false）。
        let (formula_span, value_span) = match sheet_span_cache.get(&index) {
            Some(&spans) => spans,
            None => {
                let spans = match read_cached_entry_text_by_index(archive, index) {
                    Ok(text) => (formula_span_formulas(&text), values_span_cells(&text)),
                    Err(_) => (None, None),
                };
                sheet_span_cache.insert(index, spans);
                spans
            }
        };
        if let Some(span) = formula_span {
            formulas.insert(sheet_name.clone(), span);
        }
        if let Some(span) = value_span {
            values.insert(sheet_name, span);
        }
    }
    Ok(FormulaSheetLimits { formulas, values })
}

/// Whether `worksheet_formula` may run for `sheet_name` on an OOXML reader.
/// Fail-closed for unknown/over-limit spans; `NotApplicable` is only produced
/// for non-Xlsx bounded formats (XLS / pre-bounded ODS).
pub(super) fn formula_extraction_allowed(limits: &FormulaSpanLimits, sheet_name: &str) -> bool {
    match limits {
        FormulaSpanLimits::NotApplicable => true,
        FormulaSpanLimits::Limits(None) => false,
        FormulaSpanLimits::OverBound => false,
        FormulaSpanLimits::Limits(Some(limits)) => match limits.formulas.get(sheet_name) {
            Some(&(rows, cols)) => rows.saturating_mul(cols) <= MAX_FORMULA_SPAN_CELLS,
            None => false,
        },
    }
}

/// Whether `worksheet_range` may run for `sheet_name`.
/// - `NotApplicable`：非 XLSX 有界 reader（XLS 预建网格、经 content.xml 预扫的 ODS）→ 放行。
/// - `Limits(None)`：**仅限**二进制 XLSB 值路径残差——二进制 BIFF12 位置不做
///   XML 预扫，calamine 自身 `MAX_CELLS`（1e8 ≈ 多 GB 分配）仍是上界，另有
///   F-35 声明尺寸帽（128 MiB/条目、1 GiB/包）收口 ZIP 炸弹面；`ingest_office`
///   只对真实打开的 `Sheets::Xlsb` 放行此残差。Xlsx 包任何守卫失败都返回
///   `OverBound` 或 `Limits(Some)` 中缺席条目，绝不产生值放行的 `Limits(None)`。
/// - `Limits(Some)`：表跨度已知且 `<= MAX_VALUES_SPAN_CELLS` 才放行。
pub(super) fn values_extraction_allowed(limits: &FormulaSpanLimits, sheet_name: &str) -> bool {
    match limits {
        FormulaSpanLimits::NotApplicable => true,
        FormulaSpanLimits::Limits(None) => true,
        FormulaSpanLimits::OverBound => false,
        FormulaSpanLimits::Limits(Some(limits)) => match limits.values.get(sheet_name) {
            Some(&(rows, cols)) => rows.saturating_mul(cols) <= MAX_VALUES_SPAN_CELLS,
            None => false,
        },
    }
}

fn read_formula_zip_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    cache: &RawZipPathCache,
    path: &str,
) -> Result<Option<String>, String> {
    let Some(&index) = cache.get(&normalize_zip_path(path.as_bytes())) else {
        return Ok(None);
    };
    read_cached_entry_text_by_index(archive, index).map(Some)
}

fn read_cached_entry_text_by_index<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
) -> Result<String, String> {
    // calamine `zip_entry_by_index` / `xml_reader` 同样开启 header consistency；
    // 精确重复 raw 名或本地头不一致时 reader 也报错（不物化），守卫返回 Err。
    let file = archive
        .by_index_with_options(
            index,
            zip::read::ZipReadOptions::new().enforce_header_consistency(true),
        )
        .map_err(|error| format!("读取 XLSX 条目失败: {error}"))?;
    read_capped_xml_string(file)
}

fn read_ods_content_xml<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<Option<String>, String> {
    // Ods::parse_content 用 `zip_entry_by_name(zip, "content.xml")`（`index_for_name`
    // 先精确 raw 字节再回退解码名，开 header consistency），不走 ZipPathCache。
    let Some(index) = archive.index_for_name("content.xml") else {
        return Ok(None);
    };
    let file = archive
        .by_index_with_options(
            index,
            zip::read::ZipReadOptions::new().enforce_header_consistency(true),
        )
        .map_err(|error| format!("读取 ODS content.xml 失败: {error}"))?;
    read_capped_xml_string(file).map(Some)
}

/// 镜像 calamine `Xlsx::read_package_relationships`（`xlsx/mod.rs:331-384`）：
/// `Ok(None)` 仅在 `_rels/.rels` 于 `ZipPathCache` 缺失、或干净走到首个
/// `</Relationships>` 且确无 officeDocument 关系时返回（calamine 同点必返回
/// `FileNotFound`/`RelationshipNotFound`）。其余读取/解析失败一律 `Err`。
fn workbook_location<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    cache: &RawZipPathCache,
) -> Result<Option<(String, String)>, String> {
    let Some(root_rels) = read_formula_zip_text(archive, cache, "_rels/.rels")? else {
        return Ok(None);
    };
    let mut reader = Reader::from_str(&root_rels);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX 根 relationships 缺少起始标签".to_string()),
            Err(error) => return Err(format!("解析 XLSX 根 relationships 失败: {error}")),
            _ => {}
        }
    }
    let mut target = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationship" => {
                // calamine `get_attrs!(e, "Type" => rel_type, "Target" => target)?`
                // 使用 RawAttrIter 精确键、found 计数早退，Type/Target 不预解码；
                // 仅命中 officeDocument 的 Target 经 `decode_attr` unescape。
                let [rel_type, rel_target] = attrs_last(&element, ["Type", "Target"])
                    .map_err(|()| "解析 XLSX 根关系属性失败".to_string())?;
                let is_office_doc = rel_type
                    .as_deref()
                    .is_some_and(|value| value.ends_with("/relationships/officeDocument"));
                if is_office_doc {
                    if let Some(raw_target) = rel_target {
                        let decoded = quick_xml::escape::unescape(&raw_target)
                            .map_err(|error| format!("解析 XLSX 根主文档路径失败: {error}"))?
                            .into_owned();
                        target = Some(decoded);
                    }
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX 根 relationships 未闭合".to_string()),
            Err(error) => return Err(format!("解析 XLSX 根 relationships 失败: {error}")),
            _ => {}
        }
    }
    let Some(target) = target else {
        return Ok(None);
    };
    let (directory, name) = target
        .rfind('/')
        .map_or(("", target.as_str()), |end| target.split_at(end + 1));
    Ok(Some((
        directory.strip_prefix('/').unwrap_or(directory).to_string(),
        if name.is_empty() {
            "workbook.xml".to_string()
        } else {
            name.to_string()
        },
    )))
}

/// Pre-scanned spans for one worksheet: `formulas` is an upper bound on the
/// bounding box of the set pushed by `worksheet_formula`, and `values` is an
/// upper bound on the bounding box of cells walked by `worksheet_range`. Two
/// independent passes first mirror the `XlsxCellReader::new` preamble up to the
/// first `Start` `sheetData`, then mirror calamine's `next_formula`
/// (`read_formula`/`read_formula_record`) and `next_cell` (`read_value`) event
/// by event respectively: closing tags always match the full `e.name()` QName
/// (never `local_name()`), while outer `row`/`c`/`sheetData` state transitions
/// use `local_name` consistent with the reader's outer loop. XML reader config
/// matches calamine's `xml_reader` exactly (`check_end_names=false`,
/// `expand_empty_elements=true`, `trim_text=false`, `check_comments=false`).
/// Attribute reading mirrors calamine's `RawAttrIter` (first-match
/// `raw_attr("r")` and `get_attrs!` last-match + found-count early exit are kept
/// separate). Any parse error, early `Eof`, or out-of-bounds/malformed reference
/// returns `None` for the corresponding span (missing map entry -> blocked);
/// partial spans are never used.
#[derive(Clone, Copy, Debug)]
pub(super) struct SheetCellSpans {
    pub formulas: (u64, u64),
    pub values: (u64, u64),
}

/// Combined test-side view; production stores each reader's span map entry
/// independently so an unmeasurable formula span never drops a bounded value
/// span and vice versa.
#[cfg(test)]
fn formula_cell_span(xml: &str) -> Option<SheetCellSpans> {
    Some(SheetCellSpans {
        formulas: formula_span_formulas(xml)?,
        values: values_span_cells(xml)?,
    })
}

fn calamine_xml_reader(xml: &str) -> Reader<&[u8]> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    reader
}

/// Mirror the preamble of calamine `XlsxCellReader::new` (`cells_reader.rs:201-248`):
/// ignore all events until the first `Event::Start` with local name `sheetData`
/// (including stray `</sheetData>` End tags and unknown Start tags/attributes).
/// `<dimension>` must carry an exact `ref` attribute whose value satisfies the
/// `get_dimension` grid range, otherwise the reader returns `Err` before
/// materializing cells. `Eof` (`NotAWorksheet`/`XmlEof`: calamine errors on an
/// empty or whole sheet without materializing cells) or an XML parse error also
/// returns `false` (never entering the sheetData walk; both gates fail closed on
/// a missing map key).
fn consume_to_sheet_data(reader: &mut Reader<&[u8]>) -> bool {
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                "dimension" => match attr_raw_first(&element, "ref") {
                    Ok(Some(range)) if parse_dimension_range(&range).is_some() => {}
                    _ => return false,
                },
                "sheetData" => return true,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => return false,
            _ => {}
        }
    }
}

/// quick-xml `read_to_end_into`（`read_to_end!` 宏）：以完整 QName `open_name`
/// 计同名嵌套深度，在配对的完整 QName End 返回，`Eof`/解析错为 `Err`。
fn read_to_end_qname(reader: &mut Reader<&[u8]>, open_name: &[u8]) -> Result<(), ()> {
    let mut depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.name().0.as_bytes() == open_name => depth += 1,
            Ok(Event::End(e)) if e.name().0.as_bytes() == open_name => {
                if depth == 0 {
                    return Ok(());
                }
                depth -= 1;
            }
            Ok(Event::Eof) => return Err(()),
            Err(_) => return Err(()),
            _ => {}
        }
    }
}

/// 镜像 calamine `unescape_entity_to_buffer`（`utils.rs:356-380`）：预定义 XML
/// 实体或合法字符引用可展开（至少 1 字符），其余报 `Err`。
fn validate_entity_ref(entity: &quick_xml::events::BytesRef<'_>) -> Result<(), ()> {
    let decoded = entity.as_ref();
    if quick_xml::escape::resolve_xml_entity(decoded).is_some() {
        return Ok(());
    }
    match entity.resolve_char_ref() {
        Ok(Some(_)) => Ok(()),
        _ => Err(()),
    }
}

/// 镜像 calamine `read_formula`（`cells_reader.rs:881-906`）：`v`/`is` 按完整
/// QName `read_to_end_into` 吞掉并返回 `Ok(None)`；`f` 累积文本直到第一个
/// **完整 QName** 等于开标签名的 End（嵌套 `<f>` 的 Start 不重置、`<x:f>` 的
/// 闭标签不收束），返回 `Ok(Some(text_nonempty))`；其他元素 `UnexpectedNode`
/// → `Err`。用 `text_nonempty` 代替整串可省分配且与 `!cell.val.is_empty()`
/// 判定等价（合法实体展开必非空）。
fn read_formula_mirror(
    reader: &mut Reader<&[u8]>,
    element: &BytesStart<'_>,
) -> Result<Option<bool>, ()> {
    match element.local_name().as_ref() {
        "is" | "v" => {
            read_to_end_qname(reader, element.name().0.as_bytes())?;
            Ok(None)
        }
        "f" => {
            let open_name = element.name().0.as_bytes();
            let mut saw_text = false;
            loop {
                match reader.read_event() {
                    Ok(Event::Text(t)) => {
                        if !t.xml10_content().is_empty() {
                            saw_text = true;
                        }
                    }
                    Ok(Event::GeneralRef(reference)) => {
                        validate_entity_ref(&reference)?;
                        saw_text = true;
                    }
                    Ok(Event::End(end)) if end.name().0.as_bytes() == open_name => break,
                    Ok(Event::Eof) => return Err(()),
                    Err(_) => return Err(()),
                    _ => {}
                }
            }
            Ok(Some(saw_text))
        }
        _ => Err(()),
    }
}

/// 镜像 `read_formula_record`（`expand_shared_derived = true`）在 `next_formula`
/// 下的公式文本非空投影。外层 `Option` 的 `None` 表示 reader 同点 `Err`（整表
/// `worksheet_formula` 失败、无物化）；内层 `Option` 的 `None` 表示该子元素不
/// 产生公式文本（reader 保留先前 `value`）。
fn read_formula_record_mirror(
    reader: &mut Reader<&[u8]>,
    element: &BytesStart<'_>,
    array_formulas: &mut Vec<((u64, u64), (u64, u64), bool)>,
) -> Option<Option<bool>> {
    let formula_nonempty = read_formula_mirror(reader, element).ok()?;
    let [t_attr, si_attr, ref_attr] = attrs_last(element, ["t", "si", "ref"]).ok()?;
    if t_attr.as_deref() == Some("shared") {
        let valid_si = si_attr
            .as_deref()
            .is_some_and(|s| s.parse::<usize>().is_ok());
        if !valid_si {
            return None;
        }
        return match ref_attr {
            Some(range) => {
                parse_dimension_range(&range)?;
                Some(Some(formula_nonempty.unwrap_or(false)))
            }
            // SharedDerived：平移后的公式文本保守按非空处理（高估只收紧量程）。
            None => Some(Some(true)),
        };
    }
    if t_attr.as_deref() == Some("array") {
        if let (Some(range), Some(nonempty)) = (ref_attr, formula_nonempty) {
            if array_formulas.len() >= MAX_ARRAY_FORMULA_RANGES {
                return None;
            }
            let (start, end) = parse_dimension_range(&range)?;
            array_formulas.push((start, end, nonempty));
        }
    }
    Some(formula_nonempty)
}

fn array_formula_at_mirror(
    array_formulas: &mut Vec<((u64, u64), (u64, u64), bool)>,
    pos: (u64, u64),
) -> Option<bool> {
    if array_formulas.is_empty() {
        return None;
    }
    array_formulas.retain(|&(_, end, _)| end.0 >= pos.0);
    array_formulas
        .iter()
        .find(|&&(start, end, _)| {
            pos.0 >= start.0 && pos.0 <= end.0 && pos.1 >= start.1 && pos.1 <= end.1
        })
        .map(|&(_, _, nonempty)| nonempty)
}

/// 镜像 `XlsxCellReader::next_formula` 外层/内层循环与 `worksheet_formula` 的
/// `!cell.val.is_empty()` 推送过滤。返回的 `(max_row+1, max_col+1)` 是包含全部
/// 实际推送公式格位置的原点锚定包围盒上界。
fn formula_span_formulas(xml: &str) -> Option<(u64, u64)> {
    let mut reader = calamine_xml_reader(xml);
    if !consume_to_sheet_data(&mut reader) {
        return None;
    }
    let mut max_row = 0u64;
    let mut max_col = 0u64;
    let mut running_row = 0u64;
    let mut running_col = 0u64;
    let mut array_formulas: Vec<((u64, u64), (u64, u64), bool)> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(row_element)) if row_element.local_name().as_ref() == "row" => {
                match attr_raw_first(&row_element, "r") {
                    Err(()) => return None,
                    Ok(Some(value)) => running_row = parse_row_number(&value)?,
                    Ok(None) => {}
                }
            }
            Ok(Event::End(row_element)) if row_element.local_name().as_ref() == "row" => {
                running_row += 1;
                running_col = 0;
            }
            Ok(Event::Start(c_element)) if c_element.local_name().as_ref() == "c" => {
                let pos = match attr_raw_first(&c_element, "r") {
                    Err(()) => return None,
                    Ok(Some(raw)) => {
                        let (row, col) = parse_cell_reference(&raw)?;
                        running_col = col;
                        (row, col)
                    }
                    Ok(None) => (running_row, running_col),
                };
                let mut cell_value: Option<bool> = None;
                loop {
                    match reader.read_event() {
                        Ok(Event::Start(e)) => {
                            if let Some(nonempty) =
                                read_formula_record_mirror(&mut reader, &e, &mut array_formulas)?
                            {
                                cell_value = Some(nonempty);
                            }
                        }
                        Ok(Event::End(e)) if e.local_name().as_ref() == "c" => break,
                        Ok(Event::Eof) => return None,
                        Err(_) => return None,
                        _ => {}
                    }
                }
                let effective = match cell_value {
                    Some(nonempty) => Some(nonempty),
                    None => array_formula_at_mirror(&mut array_formulas, pos),
                };
                if effective == Some(true) {
                    max_row = max_row.max(pos.0);
                    max_col = max_col.max(pos.1);
                }
                running_col += 1;
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "sheetData" => break,
            Ok(Event::Eof) => return None,
            Err(_) => return None,
            _ => {}
        }
    }
    Some((max_row.saturating_add(1), max_col.saturating_add(1)))
}

/// 镜像 calamine `read_string_with_bufs`（`xlsx/mod.rs:3207-3269`）的事件消费
/// 边界（`closing_name` 为 `<is>` 开标签完整 QName）。
fn read_inline_string_mirror(reader: &mut Reader<&[u8]>, closing_name: &[u8]) -> Result<(), ()> {
    let mut is_phonetic_text = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == "r" => {}
            Ok(Event::Start(e)) if e.local_name().as_ref() == "rPh" => {
                is_phonetic_text = true;
            }
            Ok(Event::End(e)) if e.name().0.as_bytes() == closing_name => return Ok(()),
            Ok(Event::End(e)) if e.local_name().as_ref() == "rPh" => {
                is_phonetic_text = false;
            }
            Ok(Event::Start(e)) if e.local_name().as_ref() == "t" && !is_phonetic_text => {
                attr_raw_first(&e, "xml:space")?;
                let t_name = e.name().0.as_bytes();
                loop {
                    match reader.read_event() {
                        Ok(Event::GeneralRef(reference)) => validate_entity_ref(&reference)?,
                        Ok(Event::End(end)) if end.name().0.as_bytes() == t_name => break,
                        Ok(Event::Eof) => return Err(()),
                        Err(_) => return Err(()),
                        _ => {}
                    }
                }
            }
            Ok(Event::Eof) => return Err(()),
            Err(_) => return Err(()),
            _ => {}
        }
    }
}

/// 镜像 `XlsxCellReader::next_cell` 的 `<c>` 子元素消费（`read_value`，
/// `cells_reader.rs:753-834`）并累加所有被走查的格位（calamine
/// `worksheet_range_ref` 仅推送 `val != DataRef::Empty` 的格，故被走查格位的
/// 集合是推送集合的超集，其 `(max+1, max+1)` 上界不小于实际稠密物化尺寸）。
fn values_span_cells(xml: &str) -> Option<(u64, u64)> {
    let mut reader = calamine_xml_reader(xml);
    if !consume_to_sheet_data(&mut reader) {
        return None;
    }
    let mut max_row = 0u64;
    let mut max_col = 0u64;
    let mut running_row = 0u64;
    let mut running_col = 0u64;

    loop {
        match reader.read_event() {
            Ok(Event::Start(row_element)) if row_element.local_name().as_ref() == "row" => {
                match attr_raw_first(&row_element, "r") {
                    Err(()) => return None,
                    Ok(Some(value)) => running_row = parse_row_number(&value)?,
                    Ok(None) => {}
                }
            }
            Ok(Event::End(row_element)) if row_element.local_name().as_ref() == "row" => {
                running_row += 1;
                running_col = 0;
            }
            Ok(Event::Start(c_element)) if c_element.local_name().as_ref() == "c" => {
                let [r_attr, _s_attr, t_attr] = attrs_last(&c_element, ["r", "s", "t"]).ok()?;
                let pos = match r_attr {
                    Some(range) => {
                        let (row, col) = parse_cell_reference(&range)?;
                        running_col = col;
                        (row, col)
                    }
                    None => (running_row, running_col),
                };
                loop {
                    match reader.read_event() {
                        Ok(Event::Start(e)) => {
                            let local = e.local_name();
                            match local.as_ref() {
                                "is" => {
                                    read_inline_string_mirror(&mut reader, e.name().0.as_bytes())
                                        .ok()?;
                                }
                                "v" if matches!(
                                    t_attr.as_deref(),
                                    Some("inlineStr") | Some("is")
                                ) =>
                                {
                                    read_to_end_qname(&mut reader, e.name().0.as_bytes()).ok()?;
                                }
                                "v" if matches!(
                                    t_attr.as_deref(),
                                    Some("n") | Some("s") | Some("b") | None
                                ) =>
                                {
                                    // read_value 单事件前瞻：若前瞻已是匹配完整 QName
                                    // 的 `</v>` 则立即返回 Empty（不再 read_to_end），
                                    // 否则在任意其他事件后按完整 QName read_to_end。
                                    match reader.read_event() {
                                        Ok(Event::End(end))
                                            if end.name().0.as_bytes() == e.name().0.as_bytes() => {
                                        }
                                        Ok(Event::Eof) => return None,
                                        Err(_) => return None,
                                        Ok(_) => {
                                            read_to_end_qname(&mut reader, e.name().0.as_bytes())
                                                .ok()?;
                                        }
                                    }
                                }
                                "v" => {
                                    // `str`/`d`/`e` 等分支：不计深度，到首个完整 QName
                                    // 匹配的 `</v>` 为止（中间 Start 不另作子树消费）。
                                    loop {
                                        match reader.read_event() {
                                            Ok(Event::End(end))
                                                if end.name().0.as_bytes()
                                                    == e.name().0.as_bytes() =>
                                            {
                                                break;
                                            }
                                            Ok(Event::Eof) => return None,
                                            Err(_) => return None,
                                            _ => {}
                                        }
                                    }
                                }
                                "f" => {
                                    read_to_end_qname(&mut reader, e.name().0.as_bytes()).ok()?;
                                }
                                // read_value 对未知子元素报 UnexpectedNode → 整表
                                // `worksheet_range` Err（无物化）→ 守卫拒绝该表。
                                _ => return None,
                            }
                        }
                        Ok(Event::End(e)) if e.local_name().as_ref() == "c" => break,
                        Ok(Event::Eof) => return None,
                        Err(_) => return None,
                        _ => {}
                    }
                }
                max_row = max_row.max(pos.0);
                max_col = max_col.max(pos.1);
                running_col += 1;
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "sheetData" => break,
            Ok(Event::Eof) => return None,
            Err(_) => return None,
            _ => {}
        }
    }
    Some((max_row.saturating_add(1), max_col.saturating_add(1)))
}

/// A1 风格引用 → 零基 `(row, col)`，逐分支镜像 calamine
/// `get_row_and_optional_column`/`get_row_column`（xlsx/mod.rs:3175 起，
/// round-12 M-A）：字母列 base-26 逐字符累计并**逐字符**检查列界 16384
/// （`ColumnNumberOverflow`），首个数字转入行循环、其后必须全为数字
/// （否则 `Alphanumeric` 错），行号逐字符检查行界 1048576
/// （`RowNumberOverflow`），末尾 `checked_sub(1)` 产出 0 基行/列——行号为
/// 0 报 `RangeWithoutRowComponent`，无列成分报
/// `RangeWithoutColumnComponent`。`None` = reader 同点会 Err 中止整表
/// 公式读取（无产出），调用方必须 fail-closed。
fn parse_cell_reference(reference: &str) -> Option<(u64, u64)> {
    const CALAMINE_MAX_ROWS_1BASED: u64 = 1_048_576;
    const CALAMINE_MAX_COLUMNS_1BASED: u64 = 16_384;
    let bytes = reference.as_bytes();
    let mut index = 0usize;
    let mut column: u64 = 0;
    let mut row: u64 = 0;
    while index < bytes.len() {
        match bytes[index] {
            letter @ (b'A'..=b'Z' | b'a'..=b'z') => {
                column = column
                    .checked_mul(26)?
                    .checked_add(u64::from(letter.to_ascii_uppercase() - b'A') + 1)?;
            }
            digit @ b'0'..=b'9' => {
                row = u64::from(digit - b'0');
                index += 1;
                break;
            }
            _ => return None,
        }
        if column > CALAMINE_MAX_COLUMNS_1BASED {
            return None;
        }
        index += 1;
    }
    while index < bytes.len() {
        match bytes[index] {
            digit @ b'0'..=b'9' => {
                row = row.checked_mul(10)?.checked_add(u64::from(digit - b'0'))?;
            }
            _ => return None,
        }
        if row > CALAMINE_MAX_ROWS_1BASED {
            return None;
        }
        index += 1;
    }
    if column == 0 {
        // 纯数字引用（如 `r="1048576"`）：reader 报
        // RangeWithoutColumnComponent 中止整表。
        return None;
    }
    Some((row.checked_sub(1)?, column.checked_sub(1)?))
}

/// `<row r>` 行号解析，逐分支镜像 calamine `get_row`（xlsx/mod.rs:3146 起
/// 经 `get_row_and_optional_column`）：字母列前缀按 base-26 累计（累计值
/// 超过列界 16384 即报错）、首个数字起 1 基行号、其后必须全为数字（否则
/// `Alphanumeric` 错）、行号超过行界 1048576 即报错、末尾 `checked_sub(1)`
/// 产出 0 基行（纯字母输入行号为 0，同样报 `RangeWithoutRowComponent`）。
/// `None` = reader 同点会 Err 中止整表公式读取（无产出）——调用方必须
/// fail-closed，不得沿用上一行号（round-11 审 B：`r="A1048576"` 会让
/// reader 跳到 1048575 行，纯数字解析则原地不动）。
fn parse_row_number(value: &str) -> Option<u64> {
    const CALAMINE_MAX_ROWS_1BASED: u64 = 1_048_576;
    const CALAMINE_MAX_COLUMNS_1BASED: u64 = 16_384;
    let bytes = value.as_bytes();
    let mut index = 0usize;
    let mut column: u64 = 0;
    let mut row: u64 = 0;
    while index < bytes.len() {
        match bytes[index] {
            letter @ (b'A'..=b'Z' | b'a'..=b'z') => {
                column = column
                    .checked_mul(26)?
                    .checked_add(u64::from(letter.to_ascii_uppercase() - b'A') + 1)?;
            }
            digit @ b'0'..=b'9' => {
                row = u64::from(digit - b'0');
                index += 1;
                break;
            }
            _ => return None,
        }
        if column > CALAMINE_MAX_COLUMNS_1BASED {
            return None;
        }
        index += 1;
    }
    while index < bytes.len() {
        match bytes[index] {
            digit @ b'0'..=b'9' => {
                row = row.checked_mul(10)?.checked_add(u64::from(digit - b'0'))?;
            }
            _ => return None,
        }
        if row > CALAMINE_MAX_ROWS_1BASED {
            return None;
        }
        index += 1;
    }
    row.checked_sub(1)
}

/// 镜像 calamine `get_row_column`（含网格界）：解析单个 A1 角点为 0 基
/// 坐标，越界/畸形返回 `None`（reader 同点报错）。
fn parse_grid_cell(reference: &str) -> Option<(u64, u64)> {
    let (row, column) = parse_cell_reference(reference)?;
    (row <= GRID_MAX_ROW && column <= GRID_MAX_COLUMN).then_some((row, column))
}

/// 镜像 calamine `get_dimension`：`:` 分隔的 1-2 个角点，`Dimensions::new`
/// 逐轴取 min/max 归一化（reversed `C5:A1` 合法）。
fn parse_dimension_range(range: &str) -> Option<((u64, u64), (u64, u64))> {
    let corners = range
        .split(':')
        .map(parse_grid_cell)
        .collect::<Option<Vec<_>>>()?;
    match corners.len() {
        0 => None,
        1 => Some((corners[0], corners[0])),
        2 => {
            let start = corners[0];
            let end = corners[1];
            Some((
                (start.0.min(end.0), start.1.min(end.1)),
                (start.0.max(end.0), start.1.max(end.1)),
            ))
        }
        _ => None,
    }
}

/// 注记文本会拼进 ingest 正文「一行 = 一条记录」的行网格，控制空白必须与值
/// 路径同样折叠，防止用字符引用（如 `&#10;`）伪造 `###` 节结构。
pub(super) fn flatten_text(value: &str) -> String {
    value.replace(['\n', '\r', '\t'], " ")
}

/// round-12 M-C / round-13 F-33+F-34：ODS content.xml 的稠密物化上界
/// （格数）。`Ods::new` 打开时全表预构建：读循环按
/// `table:number-columns-repeated`（帽 16384/行）推进格、
/// `table:number-rows-repeated` 解码后累计，随后 `get_range` 对 cells 和
/// formulas **两个**向量分别展开（F-34：公式-only 格进 formulas 向量，
/// 物化不可见于此前的 office:* 内容判定），[首非空行, 末非空行] 内的全部
/// 行（含空行 repeat）× 非空包围盒宽度展开，累计超过 MAX_CELLS(1e8) 才
/// 报错——两个远角非空格 + 一条大 row repeat 即可从 <1KB 文件触发
/// ~3-4GB 分配。本走查按 reader 的语义计算
/// Σ(行 repeat) × (全局非空列最大值 + 1) ≥ 实际物化格数（不小于实物的
/// 上界），超过 [`MAX_VALUES_SPAN_CELLS`] 时整文件拒绝。
///
/// round-13 F-33：行/列 repeat 的读取与解析失败一律 `Err`（reader 同点
/// 要么物化要么中止打开——拒绝两个方向都安全；fail-open 的
/// `unwrap_or(1)` 是实体编码/畸形前导属性两条旁路的根源，见行分支注释）。
///
/// 走查刻意偏松（宁可高估）：reader 用完整 QName 匹配 `table:` 前缀、
/// 外层循环对未知元素报 Mismatch——本走查用 local-name 匹配、任何属性/
/// 文本都记为内容，歧义一律向上界方向。reader 在同类歧义点会中止打开
/// （无物化），高估只影响合法文件的放行裕度，不影响敌意文件的拦截。
/// round-13 F-33：`Err` = 走查无法给出可靠上界（行/列 repeat 属性读不出
/// 或解析失败）——reader 同点要么物化（实体解码后可解析、畸形前导属性被
/// RawAttrIter 跳过后仍可读）要么中止打开；两种情况「拒绝」都安全，宁拒
/// 不放。此前 `unwrap_or(1)`/`Err(()) => 1` 的 fail-open 正是 F-33 两条
/// 旁路的根源。
fn ods_materialization_bound(content_xml: &str) -> Result<u64, ()> {
    const ODS_MAX_COLUMNS: u64 = 16_384; // ods.rs:40 `const MAX_COLUMNS: u32 = 16_384`
    let mut reader = Reader::from_str(content_xml);
    let config = reader.config_mut();
    // 镜像 Ods::new 的读配置（ods.rs:338-341）：自闭合格展开为 Start+End、
    // 不查名配对、文本不裁剪。
    config.expand_empty_elements = true;
    config.check_end_names = false;
    config.trim_text(false);

    // 每行状态（镜像读循环）：position = 已落位的非空格列数（空 repeat
    // 只在非空格到来时按帽冲销推进），pending_empty = 待冲销的空 repeat。
    let mut position: u64 = 0;
    let mut pending_empty: u64 = 0;
    // 格栈（嵌套格非法但敌意输入可能存在；栈式处理使嵌套格被重复计数
    // ——上界方向）。
    let mut cell_stack: Vec<(u64, bool)> = Vec::new();
    let mut col_max_global: Option<u64> = None;
    // 行 repeat 累计（u64 溢出即饱和——reader 的 usize 解析对同样超长
    // 数字会 Err 中止打开，饱和只影响放行裕度）。
    let mut row_repeats: Vec<u64> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                // local_name() 的借用链经临时值（quick-xml 0.42 的
                // LocalName 缓冲），绑定会悬垂——在比较点内联使用。
                if element.local_name().as_ref() == "table-row" {
                    // round-13 F-33：reader 的行 repeat 读取是
                    // `decode_attr(v)?.parse()?`（ods.rs:468-471）——先 XML
                    // 解码再解析、失败中止打开。守卫逐分支镜像：原始值需
                    // unescape 后解析（`&#54;000` 实体编码在 reader 眼里是
                    // 6000，此前 unwrap_or(1) 让走查只记 1——绕过预扫）；
                    // 解析失败/属性项畸形（quick-xml ExpectedEq，reader 的
                    // RawAttrIter 会跳过 `junk key` 后仍读到 6000 物化）
                    // → `Err` 拒绝，绝不回退 1。
                    let repeats = match attr_raw_first(&element, "table:number-rows-repeated") {
                        Ok(Some(raw)) => {
                            let decoded = quick_xml::escape::unescape(raw.trim())
                                .map_err(|_| ())?
                                .into_owned();
                            decoded.parse::<u64>().map_err(|_| ())?
                        }
                        Ok(None) => 1,
                        Err(()) => return Err(()),
                    };
                    row_repeats.push(repeats.max(1));
                    position = 0;
                    pending_empty = 0;
                    continue;
                }
                let local = element.local_name();
                let name = local.as_ref();
                if name == "table-cell" || name == "covered-table-cell" {
                    // 列 repeat：reader 原样解析（ods.rs:644-647 `v.parse()?`，
                    // 不解码）——原始值解析失败 → `Err`（reader 同点中止
                    // 打开，拒绝方向一致）；属性项畸形 → `Err`（reader 的
                    // raw_attr 会跳过畸形前导仍读到真值物化——必须拒）。
                    let repeats = match attr_raw_first(&element, "table:number-columns-repeated") {
                        Ok(Some(raw)) => raw.trim().parse::<u64>().map_err(|_| ())?,
                        Ok(None) => 1,
                        Err(()) => return Err(()),
                    }
                    .max(1);
                    let capped = repeats.min(ODS_MAX_COLUMNS.saturating_sub(position));
                    // 内容判定偏松：任何 office:* 属性都算内容（office:
                    // value-type/value/string-value/date-value/time-value/
                    // boolean-value/currency… 中 reader 只认其中一部分，
                    // 多记只抬高上界）。round-13 F-34：`table:formula` 也算
                    // 内容——round-12 的「公式格是 Data::Empty、不进包围盒」
                    // 前提是错的：read_table 把公式格同时推入 formulas 向量
                    // 并对**两个**向量调 get_range（ods.rs:500-503，
                    // ods.rs:675-684），公式-only 格的 Range<String> 照样在
                    // Ods::new 打开时稠密物化（~2.4GB 类，F-34 攻击形状）。
                    let saw_content = element.attributes().with_checks(false).any(|attribute| {
                        attribute
                            .map(|attribute| {
                                let key = attribute.key.as_ref();
                                key.starts_with("office:") || key == "table:formula"
                            })
                            .unwrap_or(false)
                    });
                    cell_stack.push((capped, saw_content));
                    continue;
                }
            }
            Ok(Event::End(element)) => {
                let name = element.local_name();
                if name.as_ref() == "table-cell" || name.as_ref() == "covered-table-cell" {
                    let Some((capped, saw_content)) = cell_stack.pop() else {
                        // 杂散闭标签：reader 的行循环同点报 Mismatch 中止
                        // 打开（无物化）——忽略同向安全。
                        continue;
                    };
                    if saw_content {
                        // 冲销待定的空 repeat（reader 在非空格落位前以帽
                        // 冲销空 repeat，它们占真实列位、推进包围盒）。
                        let capped_empty =
                            pending_empty.min(ODS_MAX_COLUMNS.saturating_sub(position));
                        position += capped_empty;
                        pending_empty = 0;
                        position += capped;
                        col_max_global = Some(col_max_global.unwrap_or(0).max(position - 1));
                    } else {
                        // 空 repeat 延期冲销（reader：empty_col_repeats
                        // 累计，尾随空格永不落位——LibreOffice 的常规
                        // 行尾 16384 空格 repeat 不进包围盒）。
                        pending_empty = pending_empty.saturating_add(capped);
                    }
                }
            }
            Ok(Event::Text(text)) => {
                // 内容判定偏松：格内任何文本（含纯空白——string 类型格里
                // 空白是真实内容）都算内容。reader 对行循环里的纯空白
                // 文本跳过，但格内文本由 get_datatype 消费；歧义向上界。
                if !cell_stack.is_empty() && !text.xml10_content().trim().is_empty() {
                    if let Some(entry) = cell_stack.last_mut() {
                        entry.1 = true;
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                // 预扫解析失败：reader 读同一 XML 同点也会 Err 中止打开
                // （无物化）——放行同向安全。保守仍按已收集部分计算
                // （已见内容不因中途放弃而消失）。
                break;
            }
            _ => {}
        }
    }
    let Some(col_width) = col_max_global.map(|col_max| col_max.saturating_add(1)) else {
        // 无任何非空格：get_range 走 row_min=None → Range::default()，
        // 物化为空。空 repeat 不得进入求和。
        return Ok(0);
    };
    Ok(row_repeats.iter().fold(0u64, |total, repeats| {
        total.saturating_add(repeats.saturating_mul(col_width))
    }))
}

fn read_zip_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    path: &str,
) -> Result<Option<String>, String> {
    let file = match archive.by_name(path) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(format!("读取 XLSX 条目失败: {error}")),
    };
    read_capped_xml_string(file).map(Some)
}

fn read_capped_xml_string<R: Read>(file: R) -> Result<String, String> {
    let mut text = String::new();
    file.take(MAX_XML_ENTRY_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("读取 XLSX XML 失败: {error}"))?;
    if text.len() as u64 > MAX_XML_ENTRY_BYTES {
        return Err(format!(
            "XLSX XML 条目超过 {} MiB 限制",
            MAX_XML_ENTRY_BYTES / 1024 / 1024
        ));
    }
    Ok(text)
}

fn attr(element: &BytesStart<'_>, key: &str) -> Option<String> {
    element
        .attributes()
        .with_checks(false)
        .flatten()
        .find(|attribute| attribute.key.local_name().as_ref() == key)
        .and_then(|attribute| {
            attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned())
        })
}

/// 精确复刻 calamine `RawAttrIter`（`attrs.rs:27-96`）对 `attributes_raw()`
/// 的扫描：key 扫到下一个 `=` 为止（两端 trim ASCII 空白仅去尾部），因此
/// `Junk Type="..."` 被视为键 `Junk Type` 而非 `ExpectedEq` 错误；真正无 `=`
/// 或值无引号才产生 `Err` 并停走。calamine 的 `get_attrs!`/`raw_attr`/`iter_raw_attrs`
/// 全部走这条迭代器，镜像它可避免 quick-xml `Attributes` 在畸形属性上的分歧。
struct RawAttrIter<'a> {
    raw: &'a str,
    pos: usize,
}

impl<'a> Iterator for RawAttrIter<'a> {
    type Item = Result<(&'a str, &'a str), ()>;

    fn next(&mut self) -> Option<Self::Item> {
        let raw = self.raw;
        let bytes = raw.as_bytes();
        let len = bytes.len();
        let mut pos = self.pos;
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            self.pos = pos;
            return None;
        }
        let key_start = pos;
        while pos < len && bytes[pos] != b'=' {
            pos += 1;
        }
        if pos >= len {
            self.pos = len;
            return Some(Err(()));
        }
        let key = raw[key_start..pos].trim_ascii_end();
        pos += 1;
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let Some(quote) = bytes
            .get(pos)
            .copied()
            .filter(|q| *q == b'"' || *q == b'\'')
        else {
            self.pos = len;
            return Some(Err(()));
        };
        pos += 1;
        let val_start = pos;
        while pos < len && bytes[pos] != quote {
            pos += 1;
        }
        let val = &raw[val_start..pos];
        if pos < len {
            pos += 1;
        }
        self.pos = pos;
        Some(Ok((key, val)))
    }
}

fn raw_attributes<'a>(element: &'a BytesStart<'_>) -> RawAttrIter<'a> {
    RawAttrIter {
        raw: element.attributes_raw(),
        pos: 0,
    }
}

/// calamine `local_name_matches`（`attrs.rs:102-108`）：精确键或 `<prefix>:<local>`。
fn local_name_matches(key: &str, local: &str) -> bool {
    key == local
        || key
            .strip_suffix(local)
            .is_some_and(|prefix| prefix.as_bytes().last() == Some(&b':'))
}

/// 精确镜像 calamine `get_attrs!`（`attrs.rs:153-177`）：基于 `RawAttrIter`
/// 原始未解码值、完整键名相等匹配、末匹配覆写、`found` 计数（重复键也计数）
/// 凑齐 N 项立即早退；任一属性项 `Err` 即整体 `Err`。
fn attrs_last<const N: usize>(
    element: &BytesStart<'_>,
    keys: [&str; N],
) -> Result<[Option<String>; N], ()> {
    let mut values: [Option<String>; N] = std::array::from_fn(|_| None);
    let mut found = 0usize;
    for attribute in raw_attributes(element) {
        let (key, value) = attribute?;
        if let Some(slot) = keys.iter().position(|candidate| *candidate == key) {
            values[slot] = Some(value.to_string());
            found += 1;
            if found == N {
                break;
            }
        }
    }
    Ok(values)
}

/// 精确镜像 calamine `RawAttributes::raw_attr`（`attrs.rs:118-130`）：raw 完整
/// 键名、首匹配即返回，扫描途中遇畸形属性项报 `Err`。
fn attr_raw_first(element: &BytesStart<'_>, key: &str) -> Result<Option<String>, ()> {
    for attribute in raw_attributes(element) {
        let (k, v) = attribute?;
        if k == key {
            return Ok(Some(v.to_string()));
        }
    }
    Ok(None)
}

fn color(element: &BytesStart<'_>) -> Option<String> {
    if let Some(rgb) = attr(element, "rgb") {
        return normalized_rgb(&rgb);
    }
    for (key, label) in [("indexed", "indexed"), ("theme", "theme"), ("auto", "auto")] {
        if let Some(value) = attr(element, key) {
            return Some(format!("{label}:{value}"));
        }
    }
    None
}

fn normalized_rgb(value: &str) -> Option<String> {
    let normalized = value.trim_start_matches('#');
    if !matches!(normalized.len(), 6 | 8)
        || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let visible = if normalized.len() == 8 {
        normalized.get(2..)?
    } else {
        normalized
    };
    Some(format!("#{}", visible.to_ascii_uppercase()))
}

/// fill 子元素（patternFill/fgColor/bgColor）应用到当前 fill；不在 `<fill>`
/// 内部时静默忽略（如 dxfs 里的同名词素），无 panic 路径。
fn apply_fill_element(current_fill: &mut Option<Fill>, element: &BytesStart<'_>) {
    let Some(fill) = current_fill.as_mut() else {
        return;
    };
    match element.local_name().as_ref() {
        "patternFill" => fill.pattern = attr(element, "patternType"),
        "fgColor" => fill.foreground = color(element),
        "bgColor" => fill.background = color(element),
        _ => {}
    }
}

fn parse_style_fills(xml: &str) -> Result<Vec<Option<String>>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut fills = Vec::new();
    let mut cell_fill_ids = Vec::new();
    let mut current_fill: Option<Fill> = None;
    let mut in_fills = false;
    let mut in_cell_xfs = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                "fills" => in_fills = true,
                "fill" if in_fills => current_fill = Some(Fill::default()),
                "patternFill" | "fgColor" | "bgColor" => {
                    apply_fill_element(&mut current_fill, &element);
                }
                "cellXfs" => in_cell_xfs = true,
                "xf" if in_cell_xfs => {
                    cell_fill_ids.push(
                        attr(&element, "fillId")
                            .and_then(|value| value.parse::<usize>().ok())
                            .unwrap_or(0),
                    );
                }
                _ => {}
            },
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                // `<fill/>`（空填充）是合法 OOXML：跳过入列会让后续 fillId
                // 整体错位，静默产出错误的填充标注。
                "fill" if in_fills => fills.push(current_fill.take().unwrap_or_default()),
                "patternFill" | "fgColor" | "bgColor" => {
                    apply_fill_element(&mut current_fill, &element);
                }
                "xf" if in_cell_xfs => {
                    cell_fill_ids.push(
                        attr(&element, "fillId")
                            .and_then(|value| value.parse::<usize>().ok())
                            .unwrap_or(0),
                    );
                }
                _ => {}
            },
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                "fill" if in_fills => fills.push(current_fill.take().unwrap_or_default()),
                "fills" => in_fills = false,
                "cellXfs" => in_cell_xfs = false,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("解析 XLSX 样式失败: {error}")),
            _ => {}
        }
    }

    Ok(cell_fill_ids
        .into_iter()
        .map(|fill_id| fills.get(fill_id).and_then(Fill::label))
        .collect())
}

fn parse_relationship_targets(xml: &str) -> Result<HashMap<String, String>, String> {
    Ok(parse_relationships(xml)?
        .into_iter()
        .map(|(id, (target, _))| (id, target))
        .collect())
}

/// 镜像 calamine `Xlsx::read_relationships`（`xlsx/mod.rs:809-837`）与
/// `xml_reader` 配置：从文件头起按 `Start` local_name `Relationship` 读取，
/// 在首个 `End` local_name `Relationships` 收束，`Eof`/解析错/属性错为 `Err`；
/// `Id`/`Type`/`Target` 用 `get_attrs!` raw 语义（不 unescape、不空白归一化）。
/// 返回 `id -> (target, rel_type)`。
fn parse_relationships(xml: &str) -> Result<HashMap<String, (String, String)>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    let mut relationships = HashMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationship" => {
                let [id, rel_type, target] = attrs_last(&element, ["Id", "Type", "Target"])
                    .map_err(|()| "解析 XLSX relationships 属性失败".to_string())?;
                if let Some(id) = id {
                    relationships.insert(
                        id,
                        (target.unwrap_or_default(), rel_type.unwrap_or_default()),
                    );
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX relationships 在闭合前结束".to_string()),
            Err(error) => return Err(format!("解析 XLSX relationships 失败: {error}")),
            _ => {}
        }
    }
    Ok(relationships)
}

/// 镜像 calamine `Xlsx::read_workbook`（`xlsx/mod.rs:631-739`）的 `<sheet>` 解析：
/// `xml_reader` 配置（`check_end_names=false`、`expand_empty_elements=true`、
/// `trim_text=false`、`check_comments=false`）；元素匹配用 `local_name` `sheet`；
/// 单趟 `iter_raw_attrs` 循环中 `name` 用**精确全键** `"name"`（`x:name` 不匹配，
/// 重复精确 `name` 末值覆写）+ `decode_attr` unescape，`id` 用
/// `local_name_matches(key, "id")` 末匹配，`state` 精确键校验可见性字面值，
/// 缺失属性保持 `name=""`/`rel_id=""` 默认；`definedName` 内层消费至同名
/// 完整 QName 的 `</definedName>`（其内嵌套 `<sheet>` 不进列表）；在
/// `End` local_name `workbook` 收束，`Eof`/XML 错/实体错返回 `Err`。
fn parse_sheets(xml: &str) -> Result<Vec<(String, String)>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    let mut sheets = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "sheet" => {
                let mut name = String::new();
                let mut rel_id = String::new();
                for item in raw_attributes(&element) {
                    let (key, val) = item.map_err(|()| "解析 XLSX 工作表属性失败".to_string())?;
                    match key {
                        "name" => {
                            name = quick_xml::escape::unescape(val)
                                .map_err(|error| format!("解析 XLSX 工作表名失败: {error}"))?
                                .into_owned();
                        }
                        "state" => {
                            if !matches!(val, "visible" | "hidden" | "veryHidden") {
                                return Err(format!("未知 XLSX sheet state: {val}"));
                            }
                        }
                        key if local_name_matches(key, "id") => {
                            rel_id = val.to_string();
                        }
                        _ => {}
                    }
                }
                sheets.push((name, rel_id));
            }
            Ok(Event::Start(element)) if element.local_name().as_ref() == "definedName" => {
                if attr_raw_first(&element, "name")
                    .map_err(|()| "definedName name 属性畸形".to_string())?
                    .is_some()
                {
                    let open_name = element.name().0.as_bytes();
                    loop {
                        match reader.read_event() {
                            Ok(Event::GeneralRef(reference)) => {
                                validate_entity_ref(&reference)
                                    .map_err(|()| "definedName 实体解码失败".to_string())?;
                            }
                            Ok(Event::End(end)) if end.name().0.as_bytes() == open_name => break,
                            Ok(Event::Eof) => return Err("XLSX definedName 未闭合".to_string()),
                            Err(error) => {
                                return Err(format!("解析 XLSX definedName 失败: {error}"));
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Start(element)) if element.local_name().as_ref() == "workbookPr" => {
                attr_raw_first(&element, "date1904")
                    .map_err(|()| "workbookPr 属性畸形".to_string())?;
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "workbook" => break,
            Ok(Event::Eof) => return Err("XLSX workbook 在闭合前结束".to_string()),
            Err(error) => return Err(format!("解析 XLSX 工作表失败: {error}")),
            _ => {}
        }
    }
    Ok(sheets)
}

fn normalized_sheet_path(target: &str) -> Option<String> {
    let target = target.trim_start_matches('/');
    let candidate = if target.starts_with("xl/") {
        target.to_string()
    } else {
        format!("xl/{target}")
    };
    (!candidate.split('/').any(|part| part == "..") && candidate.starts_with("xl/"))
        .then_some(candidate)
}

fn parse_sheet_annotations(
    xml: &str,
    style_fills: &[Option<String>],
) -> Result<SheetAnnotations, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut annotations = SheetAnnotations::default();
    let mut style_cell_count = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "c" => {
                if let (Some(cell), Some(style_id)) = (
                    attr(&element, "r"),
                    attr(&element, "s").and_then(|value| value.parse::<usize>().ok()),
                ) {
                    if let Some(Some(fill)) = style_fills.get(style_id) {
                        if style_cell_count < MAX_STYLE_CELLS {
                            annotations
                                .fills
                                .entry(fill.clone())
                                .or_default()
                                .push(flatten_text(&cell));
                            style_cell_count += 1;
                        } else {
                            annotations.style_cells_truncated = true;
                        }
                    }
                }
            }
            Ok(Event::Empty(element)) if element.local_name().as_ref() == "c" => {
                if let (Some(cell), Some(style_id)) = (
                    attr(&element, "r"),
                    attr(&element, "s").and_then(|value| value.parse::<usize>().ok()),
                ) {
                    if let Some(Some(fill)) = style_fills.get(style_id) {
                        if style_cell_count < MAX_STYLE_CELLS {
                            annotations
                                .fills
                                .entry(fill.clone())
                                .or_default()
                                .push(flatten_text(&cell));
                            style_cell_count += 1;
                        } else {
                            annotations.style_cells_truncated = true;
                        }
                    }
                }
            }
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "mergeCell" =>
            {
                if let Some(range) = attr(&element, "ref") {
                    if annotations.merged_ranges.len() < MAX_MERGED_RANGES {
                        annotations.merged_ranges.push(flatten_text(&range));
                    } else {
                        annotations.merges_truncated = true;
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("解析 XLSX 工作表结构失败: {error}")),
            _ => {}
        }
    }
    Ok(annotations)
}

#[cfg(test)]
pub(super) fn synthetic_xlsx_fixture() -> Vec<u8> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let mut bytes = Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut bytes);
        let options = SimpleFileOptions::default();
        let files = [
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="3"><fill><patternFill patternType="none"><fgColor rgb="FFFF0000"/></patternFill></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/><bgColor indexed="64"/></patternFill></fill></fills><cellXfs count="2"><xf numFmtId="0" fillId="0"/><xf numFmtId="0" fillId="2" applyFill="1"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:D4"/><sheetData><row r="1"><c r="A1" s="1" t="inlineStr"><is><t>START</t></is></c></row><row r="2"><c r="C2" s="1"/></row><row r="3"><c r="D3"><f t="shared" ref="D3:D4" si="0">SUM(A1:B1)</f><v>3</v></c></row><row r="4"><c r="D4"><f t="shared" si="0"/><v>5</v></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#,
            ),
        ];
        for (path, content) in files {
            zip.start_file(path, options).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }
    bytes.into_inner()
}

/// Test-side extractor: the Limits(Some(map)) arm of the guard, panicking on
/// anything else so fixture intent stays loud.
#[cfg(test)]
fn xlsx_formula_span_map(bytes: &[u8]) -> HashMap<String, (u64, u64)> {
    match xlsx_formula_span_limits(bytes) {
        FormulaSpanLimits::Limits(Some(limits)) => limits.formulas,
        other => panic!("expected per-sheet limits, got {other:?}"),
    }
}

/// round-12 M-B：值路径量程的测试侧读取入口（与公式图同一形状）。
#[cfg(test)]
fn xlsx_values_span_map(bytes: &[u8]) -> HashMap<String, (u64, u64)> {
    match xlsx_formula_span_limits(bytes) {
        FormulaSpanLimits::Limits(Some(limits)) => limits.values,
        other => panic!("expected per-sheet limits, got {other:?}"),
    }
}

#[cfg(test)]
fn xlsx_fixture(files: &[(&str, &str)]) -> Vec<u8> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let mut bytes = Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut bytes);
        let options = SimpleFileOptions::default();
        for (path, content) in files {
            zip.start_file(path, options).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }
    bytes.into_inner()
}

const TEST_CONTENT_TYPES: &str = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;

#[cfg(test)]
pub(super) fn distant_formula_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        // 值全部聚在 A1，对角公式格把公式格张成撑到 XLSX 规范上限
        // （row 1048576 × col XFD = 16384 → 1.7e10 格 ≫ 4 MiB 跨度帽）：
        // 必须被守卫拦截。calamine 0.39 起自带 1e8 格上限把公式物化
        // fail-closed（Err 而非 0.38 的稠密分配），但守卫仍先行拦截——
        // 不依赖上游限额的存在与松紧（round-4 fixwave：0.38→0.39 随
        // RUSTSEC-2026-0628 bump；越规行号 2^32-1 在 0.39 会让整张表的
        // 值路径一起 Err "row number overflow"，故钉固定在规范内）。
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
pub(super) fn overspec_row_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        // 行号越出 XLSX 规范上限（2^32-1）：calamine 0.39 对整张表的
        // 值与公式路径都 fail-closed（"row number overflow"），抽取器
        // 必须跳过该表并继续（never drop silently → warn 日志），
        // 绝不 panic。
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="4294967295"><c r="XFD4294967295"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// 混合工作簿：工作表 `Data` 读出真实值，工作表 `Map` 是规范外 u32::MAX
/// 行（calamine 0.39 整表值读取溢出，仅余值不可用注记）。这是「有值但
/// 不完整」的复审 P2 形状——attachment 消费者不得把部分证据当完整内容。
#[cfg(test)]
pub(super) fn mixed_values_and_overflow_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Map" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>host</t></is></c><c r="B1" t="inlineStr"><is><t>temp</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>cpu-a</t></is></c><c r="B2"><v>83.6</v></c></row></sheetData></worksheet>"#,
        ),
        // 与 row_overflow_formula_fixture 同形状：u32::MAX 行使整表值读取溢出。
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="4294967295"><c r="XFD4294967295"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
pub(super) fn folded_formula_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Fold&#10;X" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)&#10;+ 2</f><v>3</v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_fills_and_merged_ranges() {
        let rendered = xlsx_structure_annotations(&synthetic_xlsx_fixture())
            .unwrap()
            .unwrap();
        assert!(rendered.contains("### 工作表结构：Map"));
        assert!(rendered.contains("fill #00FF00: A1, C2"));
        assert!(rendered.contains("合并区域: A1:B1"));
        assert!(!rendered.contains("#FF0000"));
    }

    #[test]
    fn rejects_relationship_path_traversal() {
        assert_eq!(normalized_sheet_path("../secrets.xml"), None);
        assert_eq!(
            normalized_sheet_path("worksheets/sheet1.xml").as_deref(),
            Some("xl/worksheets/sheet1.xml")
        );
    }

    #[test]
    fn preserves_merges_when_styles_are_absent() {
        let annotations = parse_sheet_annotations(
            r#"<worksheet><sheetData><row><c r="B2"><f>A1&amp;"x"</f></c></row></sheetData><mergeCells><mergeCell ref="C3:D4"/></mergeCells></worksheet>"#,
            &[],
        )
        .unwrap();

        assert_eq!(annotations.merged_ranges, vec!["C3:D4"]);
    }

    #[test]
    fn rejects_non_ascii_or_malformed_rgb_without_panicking() {
        assert_eq!(normalized_rgb("FéFF00F"), None);
        assert_eq!(normalized_rgb("GG00FF00"), None);
        assert_eq!(normalized_rgb("FF00ff00").as_deref(), Some("#00FF00"));
    }

    #[test]
    fn none_pattern_ignores_decorative_color_attributes() {
        assert_eq!(
            Fill {
                pattern: Some("none".into()),
                foreground: Some("#FF0000".into()),
                background: None,
            }
            .label(),
            None
        );
    }

    #[test]
    fn formula_span_limits_track_formula_cells_only() {
        let limits = xlsx_formula_span_map(&synthetic_xlsx_fixture());
        // 只有 D3/D4 带公式；值格 A1/C2 不参与张成。
        assert_eq!(limits.get("Map"), Some(&(4, 4)));
    }

    #[test]
    fn formula_span_limits_preserve_reader_sheet_names() {
        use calamine::Reader;

        let bytes = folded_formula_fixture();
        let limits = xlsx_formula_span_map(&bytes);
        let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap();
        let name = workbook.sheet_names()[0].clone();
        assert_eq!(name, "Fold\nX");
        assert_eq!(limits.get(&name), Some(&(1, 1)));
        let values = workbook.worksheet_range(&name).unwrap();
        assert!(!values.is_empty());
        assert_eq!(values.get_value((0, 0)).unwrap().to_string(), "3");
        let formulas = workbook.worksheet_formula(&name).unwrap();
        assert_eq!(
            formulas.get_value((0, 0)).map(String::as_str),
            Some("SUM(1)\n+ 2")
        );
    }

    #[test]
    fn formula_guard_follows_reader_zip_path_cache() {
        use calamine::Reader;

        for layout in [
            "uppercase",
            "backslashes",
            "uppercase_backslashes",
            "duplicate",
        ] {
            let mut archive = zip::ZipArchive::new(Cursor::new(folded_formula_fixture())).unwrap();
            let mut entries = Vec::new();
            for index in 0..archive.len() {
                let mut file = archive.by_index(index).unwrap();
                let mut name = file.name().unwrap().into_owned();
                if matches!(layout, "uppercase" | "uppercase_backslashes") {
                    name = name.to_ascii_uppercase();
                }
                if matches!(layout, "backslashes" | "uppercase_backslashes") {
                    name = name.replace('/', "\\");
                }
                let mut xml = String::new();
                file.read_to_string(&mut xml).unwrap();
                entries.push((name, xml));
            }
            if layout == "duplicate" {
                let xml = entries.last().unwrap().1.replace("r=\"1\"", "r=\"2\"");
                let xml = xml.replace("r=\"A1\"", "r=\"B2\"");
                entries.push(("XL/WORKSHEETS/SHEET1.XML".to_string(), xml));
            }
            let files: Vec<_> = entries
                .iter()
                .map(|(name, xml)| (name.as_str(), xml.as_str()))
                .collect();
            let bytes = xlsx_fixture(&files);
            let limits = xlsx_formula_span_map(&bytes);
            let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap();
            let name = workbook.sheet_names()[0].clone();
            let position = if layout == "duplicate" {
                (1, 1)
            } else {
                (0, 0)
            };
            let span = (u64::from(position.0 + 1), u64::from(position.1 + 1));
            assert_eq!(limits.get(&name), Some(&span));
            let values = workbook.worksheet_range(&name).unwrap();
            assert!(!values.is_empty());
            assert_eq!(values.get_value(position).unwrap().to_string(), "3");
            let formulas = workbook.worksheet_formula(&name).unwrap();
            assert_eq!(
                formulas.get_value(position).map(String::as_str),
                Some("SUM(1)\n+ 2")
            );
        }
    }

    #[test]
    fn formula_guard_matches_reader_office_document_type() {
        use calamine::Reader;

        let mut archive = zip::ZipArchive::new(Cursor::new(folded_formula_fixture())).unwrap();
        let mut entries = Vec::new();
        for index in 0..archive.len() {
            let mut file = archive.by_index(index).unwrap();
            let name = file.name().unwrap().into_owned();
            let mut xml = String::new();
            file.read_to_string(&mut xml).unwrap();
            if name == "_rels/.rels" {
                xml = xml.replace(
                    "</Relationships>",
                    r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/fakeofficeDocument" Target="xl/other.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument"/></Relationships>"#,
                );
            }
            entries.push((name, xml));
        }
        let files: Vec<_> = entries
            .iter()
            .map(|(name, xml)| (name.as_str(), xml.as_str()))
            .collect();
        let bytes = xlsx_fixture(&files);
        let limits = xlsx_formula_span_map(&bytes);
        let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap();
        let name = workbook.sheet_names()[0].clone();
        assert_eq!(limits.get(&name), Some(&(1, 1)));
        let values = workbook.worksheet_range(&name).unwrap();
        assert!(!values.is_empty());
        assert_eq!(values.get_value((0, 0)).unwrap().to_string(), "3");
        let formulas = workbook.worksheet_formula(&name).unwrap();
        assert_eq!(
            formulas.get_value((0, 0)).map(String::as_str),
            Some("SUM(1)\n+ 2")
        );
    }

    #[test]
    fn formula_guard_uses_the_readers_package_relationship() {
        assert_package_relationship_keeps_distant_span(|xml| {
            xml.push_str(r#"<Relationship Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/other.xml"/>"#);
        });
        assert_package_relationship_keeps_distant_span(|xml| {
            assert!(xml.contains(r#"Target="xl/workbook.xml""#));
            *xml = xml.replace(
                r#"Target="xl/workbook.xml""#,
                r#"xmlns:extra="urn:extra" extra:Target="xl/other.xml" Target="xl/workbook&#46;xml""#,
            );
        });
        assert_package_relationship_keeps_distant_span(|xml| {
            assert!(xml.contains("</Relationships>"));
            *xml = xml.replace(
                "</Relationships>",
                r#"<Relationship Junk Type="urn:ignored" Target="xl/other.xml"/></Relationships>"#,
            );
        });
    }

    fn assert_package_relationship_keeps_distant_span(change_root: impl Fn(&mut String)) {
        let mut archive = zip::ZipArchive::new(Cursor::new(distant_formula_fixture())).unwrap();
        let mut entries = Vec::new();
        for index in 0..archive.len() {
            let mut file = archive.by_index(index).unwrap();
            let name = file.name().unwrap().into_owned();
            let mut xml = String::new();
            file.read_to_string(&mut xml).unwrap();
            if name == "_rels/.rels" {
                change_root(&mut xml);
            }
            entries.push((name, xml));
        }
        let files: Vec<_> = entries
            .iter()
            .map(|(name, xml)| (name.as_str(), xml.as_str()))
            .collect();
        let bytes = xlsx_fixture(&files);
        let limits = xlsx_formula_span_map(&bytes);
        let (rows, cols) = limits["Map"];
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);

        let calamine::Sheets::Xlsx(mut workbook) =
            calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap()
        else {
            panic!("expected XLSX");
        };
        let mut cells = workbook.worksheet_cells_reader("Map").unwrap();
        assert_eq!(
            cells.next_formula().unwrap().unwrap().get_position(),
            (0, 0)
        );
        // calamine 0.39(RUSTSEC-2026-0628 修复版)对本 fixture 的对角格
        // 照常产出:该格在真实行号 (1048575,16383),处于 0.39 的读取域内,
        // 第二次 next_formula 取到的就是这一格本身——三种恶意 .rels 变体
        // 下取点一致,证明变体没有改变读取器解析的工作簿,守卫与读取器的
        // 镜像关系保持成立。RowNumberOverflow 的整表拒读契约针对的是
        // 读取域之外的行号(u32::MAX 行),由 overflow_row_fixture 一族
        // 固定(含 ingest_office 的
        // overspec_row_sheet_is_skipped_not_crashing),与本 fixture 的
        // 读取域内角格是两条独立语义,不得混用。
        let corner = cells
            .next_formula()
            .expect("0.39 应继续产出余下公式")
            .expect("读取域内的对角格应可读");
        assert_eq!(
            corner.get_position(),
            (1_048_575, 16_383),
            "恶意 .rels 变体不得改变读取器解析的工作簿"
        );
    }

    #[test]
    fn non_ooxml_bytes_have_no_formula_span_limits() {
        // "not a zip" bytes cannot reach calamine's Xlsx reader at all (OLE2/garbage
        // → bounded readers only), so the guard is not applicable, not blocking.
        assert!(matches!(
            xlsx_formula_span_limits(b"not a zip"),
            FormulaSpanLimits::NotApplicable
        ));
        assert!(formula_extraction_allowed(
            &xlsx_formula_span_limits(b"not a zip"),
            "any sheet"
        ));
    }

    #[test]
    fn distant_formula_cells_exceed_span_limit() {
        // fixture 钉在 XLSX 规范上限（row 1048576 × XFD）：跨度 1.7e10 格
        // 远超 4 MiB 帽，守卫算术必须触发。
        let limits = xlsx_formula_span_map(&distant_formula_fixture());
        let &(rows, cols) = limits.get("Map").expect("恶意 fixture 应解析出 Map");
        assert_eq!((rows, cols), (1_048_576, 16_384));
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);
    }

    /// 一个 ~4KB 的数组公式锚点（`<f t="array" ref="A1:ALP100000">`）+ 一行
    /// 无 `<f>` 的占位格：reader（calamine cells_reader.rs:489-501）给 ref
    /// 区间内每个被走到的单元格产出公式文本并推入 `worksheet_formula`，稠密
    /// 物化按推送集的包围盒分配——守卫若只数带 `<f>` 的锚点（跨度 (1,1)），
    /// 物化按 (100000, 1000) ≈ 1e8 格 ≈ 2.4 GB 逃出预扫。修复后守卫把
    /// 「区间 ∩ 被走到的占位格」折进跨度，必须拦截。
    #[test]
    fn array_formula_ref_extends_the_reader_span() {
        let placeholders = "<c/>".repeat(1000);
        let worksheet = format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="array" ref="A1:ALP100000">SUM(1)</f><v>1</v></c></row><row r="100000">{placeholders}</row></sheetData></worksheet>"#
        );
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", &worksheet),
        ]);
        let limits = xlsx_formula_span_limits(&bytes);
        let FormulaSpanLimits::Limits(Some(map)) = &limits else {
            panic!("OOXML fixture 应产出 Limits(Some(_))");
        };
        let &(rows, cols) = map.formulas.get("Map").expect("锚点与占位格都应计入跨度");
        assert_eq!(
            (rows, cols),
            (100_000, 1_000),
            "ref 区间内被走到的占位格必须折进跨度（reader 同样会推送它们）"
        );
        assert!(!formula_extraction_allowed(&limits, "Map"));
    }

    /// 精确镜像（而非无条件折叠）：ref 终点在 XML 里没有对应行时，reader
    /// 走不到那些格子、推送集仍只有锚点——守卫必须放行（区间外的格子不存在）。
    #[test]
    fn array_ref_beyond_walked_extent_stays_exact() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="array" ref="A1:XFD1048576">SUM(1)</f><v>1</v></c></row></sheetData></worksheet>"#;
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", worksheet),
        ]);
        let limits = xlsx_formula_span_map(&bytes);
        assert_eq!(
            limits.get("Map"),
            Some(&(1, 1)),
            "走不到的区间角落不能凭空折进跨度（reader 推送集只有锚点）"
        );
    }

    /// 纯空白锚点文本：reader 的 `read_formula` 未裁剪累积（trim_text=false），
    /// `Some(" ")` 仍会让区间内占位格拿到非空公式文本并被推送；守卫的文本
    /// 判空必须同口径（trim 后会漏掉整个区间）。
    #[test]
    fn whitespace_array_anchor_still_propagates() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="array" ref="B2:C3"> </f><v>1</v></c></row><row r="2"><c/><c/></row></sheetData></worksheet>"#;
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", worksheet),
        ]);
        // 无 r 占位格落在 (1,0)/(1,1)，其中 (1,1)=B2 在 ref 区间内。
        let limits = xlsx_formula_span_map(&bytes);
        assert_eq!(
            limits.get("Map"),
            Some(&(2, 2)),
            "空白锚点仍传播区间：B2 占位格必须计入跨度"
        );
    }

    /// 关系表 Id 解码碰撞：reader 以 raw 值为键（`get_attrs!` →
    /// `iter_raw_attrs`，不展开 `&#49;`），守卫若用 `normalized_value` 解码
    /// 则两条 Id 折叠到同一个键、后写者胜——守卫去量 tiny.xml 而 reader 打开
    /// huge.xml，物化逃出预扫。修复后守卫与 reader 同键（raw），必须拦下
    /// reader 实际打开的 huge 工作表。
    #[test]
    fn relationship_id_entity_collision_pins_the_readers_sheet() {
        let huge_worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let tiny_worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/huge.xml"/><Relationship Id="rId&#49;" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/tiny.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/huge.xml", huge_worksheet),
            ("xl/worksheets/tiny.xml", tiny_worksheet),
        ]);
        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            !formula_extraction_allowed(&limits, "Map"),
            "sheet r:id=\"rId1\" 的 raw 键必须解析到 huge.xml（reader 同键）"
        );
    }

    /// 空白归一化碰撞变体：`normalized_value` 把属性里的制表符归一成空格，
    /// reader 的 raw 键不作归一化——守卫若走归一化值，两条 raw 互异的 Id 在
    /// 守卫侧折叠、后写者胜。修复后同 raw 键。
    #[test]
    fn relationship_id_whitespace_collision_pins_the_readers_sheet() {
        let huge_worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let tiny_worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId&#32;1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId&#32;1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/huge.xml"/><Relationship Id="rId	1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/tiny.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/huge.xml", huge_worksheet),
            ("xl/worksheets/tiny.xml", tiny_worksheet),
        ]);
        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            !formula_extraction_allowed(&limits, "Map"),
            "raw 键 `rId&#32;1` 必须解析到 huge.xml（reader 同键，未经空白归一化）"
        );
    }

    /// 最小受守卫工作簿：sheet 名固定 Map / r:id=rId1，工作表关系表与
    /// 附加文件由用例给足，便于逐洞构造敌意包。
    #[cfg(test)]
    fn guarded_package(workbook_rels: &str, extra_files: &[(&str, &str)]) -> Vec<u8> {
        let mut files = vec![
            ("[Content_Types].xml", TEST_CONTENT_TYPES.to_string()),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_string(),
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#.to_string(),
            ),
            ("xl/_rels/workbook.xml.rels", workbook_rels.to_string()),
        ];
        files.extend(
            extra_files
                .iter()
                .map(|(path, content)| (*path, content.to_string())),
        );
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, content)| (*path, content.as_str()))
            .collect();
        xlsx_fixture(&refs)
    }

    /// 远端公式格把张成撑到 (100000, 1004) ≈ 1.004 亿格（> 4M 预扫帽）。
    #[cfg(test)]
    const HUGE_WORKSHEET: &str = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="100000"><c r="ALP100000"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;

    #[cfg(test)]
    const TINY_WORKSHEET: &str = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;

    #[cfg(test)]
    const STANDARD_WORKBOOK_RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;

    /// round-12 M-C：ODS 形包（content.xml + 无根 officeDocument rels +
    /// 无 workbook.bin）的物化上界预扫。敌意形状：首尾两个非空格定出
    /// 全局列宽，中间一条 `table:number-rows-repeated` 大行 repeat——
    /// `Ods::new` 的 get_range 会在打开时把它展开到 MAX_CELLS(1e8) 量级
    /// （~3-4GB），守卫必须在 open 前拒绝整文件。
    #[test]
    fn hostile_ods_row_repeats_are_refused_before_open() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0">
<office:body><office:spreadsheet>
<table:table table:name="Huge">
<table:table-row>
<table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell>
</table:table-row>
<table:table-row table:number-rows-repeated="9000000">
<table:table-cell table:number-columns-repeated="16000"/>
<table:table-cell office:value-type="string"><text:p>b</text:p></table:table-cell>
</table:table-row>
<table:table-row>
<table:table-cell table:number-columns-repeated="100"/>
<table:table-cell office:value-type="string"><text:p>c</text:p></table:table-cell>
</table:table-row>
</table:table>
</office:spreadsheet></office:body>
</office:document-content>"#;
        let bytes = xlsx_fixture(&[
            ("content.xml", content),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#,
            ),
        ]);
        // 非空格最大列位：16000 个空 repeat 冲销后落位在 16000（0 基
        // 16000）→ 全局列宽 16001；行 repeat 9000000 × 16001 ≈ 1.44e11
        // ≫ 4M 策略 → OverBound。
        assert!(matches!(
            xlsx_formula_span_limits(&bytes),
            FormulaSpanLimits::OverBound
        ));
        // 单测直接喂 ingest 核心：open 之前必须响亮拒绝，绝不进入
        // Ods::new 的物化。
        let error = super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, true)
            .expect_err("超界 ODS 必须在 open 前拒绝");
        assert!(
            error.contains("值量程策略"),
            "拒绝错误必须说明量程策略: {error}"
        );
    }

    /// round-12 M-C：常规 ODS（LibreOffice 行尾大段空 repeat 是标准输出）
    /// 不得误伤——空 repeat 不进非空包围盒，上界仍远低于策略。
    #[test]
    fn ordinary_ods_trailing_empty_repeats_stay_allowed() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0">
<office:body><office:spreadsheet>
<table:table table:name="Data">
<table:table-row>
<table:table-cell office:value-type="string"><text:p>name</text:p></table:table-cell>
<table:table-cell office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell>
<table:table-cell table:number-columns-repeated="16380"/>
</table:table-row>
<table:table-row table:number-rows-repeated="4000">
<table:table-cell table:number-columns-repeated="2"/>
</table:table-row>
</table:table>
</office:spreadsheet></office:body>
</office:document-content>"#;
        let bytes = xlsx_fixture(&[
            ("content.xml", content),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#,
            ),
        ]);
        // 非空格止于第 2 列（0 基 1）→ 列宽 2；行 repeat 4000 × 2 + 首行
        // 1 × 2 = 8002 ≤ 4M → NotApplicable 放行（值与公式都不受影响）。
        assert!(matches!(
            xlsx_formula_span_limits(&bytes),
            FormulaSpanLimits::NotApplicable
        ));
    }

    /// round-13 F-16：ODS+OOXML 复合包——根 rels 有效（守卫的 Xlsx 形态
    /// 判定成功）、workbook.xml 让 `Xlsx::new` 在未识别的 `<sheet state>`
    /// 上失败、敌意 content.xml。calamine 的探测链会落到 `Ods::new` 并在
    /// open 时稠密物化；round-12 只在无根 rels 分支预扫，复合包由此逃逸。
    /// 预扫提升后必须在 open 前整文件拒绝。
    #[test]
    fn hybrid_ods_ooxml_package_with_root_rels_is_refused_before_open() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
<office:body><office:spreadsheet>
<table:table table:name="Huge">
<table:table-row>
<table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell>
</table:table-row>
<table:table-row table:number-rows-repeated="9000000">
<table:table-cell table:number-columns-repeated="16000"/>
<table:table-cell office:value-type="string"><text:p>b</text:p></table:table-cell>
</table:table-row>
</table:table>
</office:spreadsheet></office:body>
</office:document-content>"#;
        let bytes = xlsx_fixture(&[
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="S" r:id="rId1" state="weird"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#,
            ),
            ("content.xml", content),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#,
            ),
        ]);
        // 根 rels 有效、workbook.xml 畸形（Xlsx::new 失败）：没有预扫提升
        // 时守卫走 Xlsx 形态返回 Limits，值/公式对 sheet "S" 的门取决于
        // sheet1.xml 的小 span——敌意 content.xml 逃逸到 Ods::new。
        assert!(
            matches!(
                xlsx_formula_span_limits(&bytes),
                FormulaSpanLimits::OverBound
            ),
            "复合包必须在 open 前按 content.xml 预扫拒绝"
        );
        let error = super::super::ingest_office::spreadsheet_text_from_bytes(&bytes, true)
            .expect_err("复合包必须在 open 前拒绝");
        assert!(
            error.contains("值量程策略"),
            "拒绝错误必须说明量程策略: {error}"
        );
    }

    /// round-13 F-33（向量 a）：行 repeat 实体编码——reader 先
    /// `decode_attr` 再 parse（`&#57;000000` = 9000000，物化巨大）；
    /// 此前走查的 `unwrap_or(1)` 把原始串解析失败当成 1，敌意文件绕过
    /// 预扫。守卫必须解码后计数并拒绝。
    #[test]
    fn entity_encoded_row_repeat_is_refused() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
<office:body><office:spreadsheet>
<table:table table:name="Huge">
<table:table-row>
<table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell>
</table:table-row>
<table:table-row table:number-rows-repeated="&#57;000000">
<table:table-cell table:number-columns-repeated="16000"/>
<table:table-cell office:value-type="string"><text:p>b</text:p></table:table-cell>
</table:table-row>
</table:table>
</office:spreadsheet></office:body>
</office:document-content>"#;
        let bytes = xlsx_fixture(&[
            ("content.xml", content),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#,
            ),
        ]);
        assert!(matches!(
            xlsx_formula_span_limits(&bytes),
            FormulaSpanLimits::OverBound
        ));
    }

    /// round-13 F-33（向量 b）：repeat 属性前带畸形属性项（`junk key`，
    /// quick-xml `Attributes` 报 ExpectedEq）。reader 的 `RawAttrIter`
    /// 跳过畸形项后仍读到真值 9000000 并物化；走查此前的 `Err(()) => 1`
    /// fail-open 放行整文件。现在读不出/解析不出一律拒绝。
    #[test]
    fn malformed_preceding_attr_repeat_is_refused() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
<office:body><office:spreadsheet>
<table:table table:name="Huge">
<table:table-row>
<table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell>
</table:table-row>
<table:table-row junk key="1" table:number-rows-repeated="9000000">
<table:table-cell table:number-columns-repeated="16000"/>
<table:table-cell office:value-type="string"><text:p>b</text:p></table:table-cell>
</table:table-row>
</table:table>
</office:spreadsheet></office:body>
</office:document-content>"#;
        let bytes = xlsx_fixture(&[
            ("content.xml", content),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#,
            ),
        ]);
        assert!(matches!(
            xlsx_formula_span_limits(&bytes),
            FormulaSpanLimits::OverBound
        ));
    }

    /// round-13 F-34：公式-only 格（`table:formula` 无 office:* 值）进
    /// formulas 向量并被 `get_range` 物化——round-12 的内容判定只认
    /// office:* 属性，公式-only 文件的包围盒为 0、预扫放行，`Ods::new`
    /// 在打开时物化 ~98M Strings 后 `worksheet_formula` 再克隆一份。
    /// 公式格必须计入内容。
    #[test]
    fn formula_only_cells_count_toward_the_ods_bound() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0">
<office:body><office:spreadsheet>
<table:table table:name="Formulas">
<table:table-row>
<table:table-cell table:number-columns-repeated="16383"/>
<table:table-cell table:formula="=1"/>
</table:table-row>
<table:table-row table:number-rows-repeated="600">
<table:table-cell table:number-columns-repeated="2"/>
</table:table-row>
<table:table-row>
<table:table-cell table:formula="=2"/>
</table:table-row>
</table:table>
</office:spreadsheet></office:body>
</office:document-content>"#;
        let bytes = xlsx_fixture(&[
            ("content.xml", content),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/"/></manifest:manifest>"#,
            ),
        ]);
        // 公式格落位 0 基 16383 → 列宽 16384；Σ repeats = 602 × 16384
        // ≈ 9.9M ≫ 4M → OverBound（修复前 bound 0 → NotApplicable 放行）。
        assert!(matches!(
            xlsx_formula_span_limits(&bytes),
            FormulaSpanLimits::OverBound
        ));
    }

    /// round-12 M-C：走查上界的构成单元——空 repeat 冲销进列位、尾随空
    /// repeat 不进包围盒、行 repeat 与全局列宽相乘。
    #[test]
    fn ods_materialization_bound_mirror_units() {
        // 两非空格 + 中间空 repeat 2 定列宽 4：首格 0 基 0，空 repeat 占
        // 0 基 1-2，第二非空格在 0 基 3 → col_max=3，列宽 4。
        let content = r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:body><office:spreadsheet><table:table>
<table:table-row><table:table-cell office:value-type="string"/><table:table-cell table:number-columns-repeated="2"/><table:table-cell office:value-type="string"/></table:table-row>
<table:table-row table:number-rows-repeated="1000"><table:table-cell table:number-columns-repeated="3"/></table:table-row>
<table:table-row><table:table-cell table:number-columns-repeated="2"/><table:table-cell office:value-type="string"/></table:table-row>
</table:table></office:spreadsheet></office:body></office:document-content>"#;
        // 末行：空 repeat 2 冲销占 0 基 0-1，非空格在 0 基 2 ≤ col_max。
        // Σ repeats = 1 + 1000 + 1 = 1002 → 1002 × 4 = 4008。
        assert_eq!(ods_materialization_bound(content).unwrap(), 4008);
        // 无任何非空格：物化为空（Range::default()），上界 0。
        let empty = r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:body><office:spreadsheet><table:table>
<table:table-row table:number-rows-repeated="999999"><table:table-cell table:number-columns-repeated="16384"/></table:table-row>
</table:table></office:spreadsheet></office:body></office:document-content>"#;
        assert_eq!(ods_materialization_bound(empty).unwrap(), 0);
    }

    /// `get_attrs!` 末匹配镜像（`<f>` 的重复 `ref`）：reader 的 3 键读取对
    /// 每个键的每次出现都覆盖前值（attrs.rs:153-182 的 `get_attrs!` 宏），
    /// 重复 `ref` 时取最后一个——首匹配会把守卫钉在小区间上，而 reader
    /// 会推送大区间内被走查的格。
    #[test]
    fn duplicate_f_ref_takes_the_readers_last() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="array" ref="B2:C3" ref="A2:ALP100000">1</f><v>1</v></c></row><row r="100000"><c r="ALP100000"/></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(100_000, 1_004)),
            "末匹配 ref=A2:ALP100000：走到的远端格必须折进跨度"
        );
        assert!(!formula_extraction_allowed(&limits, "Map"));
    }

    /// round-12 M-A（reader 镜像回归钉，双向）：`worksheet_formula` 的格位
    /// 来自 `raw_attr("r")`（cells_reader.rs:638，attrs.rs:120 起命中即返回）
    /// ——重复 `r` 属性时 reader 取**首个**。round-10 曾镜像成值迭代的
    /// `get_attrs!` 末匹配：把远端位置放在首个 `r` 时（攻击形状），守卫把
    /// 格位留在原地放行、reader 却物化到远端（~2.4GB 稠密分配可达）。
    /// 两个方向都必须钉住：近端首个 → 守卫量近端；远端首个 → 守卫必须
    /// 量到远端（拒绝）。
    #[test]
    fn duplicate_cell_r_takes_the_readers_first() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" r="ALP100000"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(1, 1)),
            "首匹配 r=A1：公式格必须落在 reader 实际推送的位置"
        );
        let worksheet_reversed = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="ALP100000" r="A1"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let reversed_bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet_reversed)],
        );
        let limits = xlsx_formula_span_limits(&reversed_bytes);
        assert_eq!(
            xlsx_formula_span_map(&reversed_bytes).get("Map"),
            Some(&(100_000, 1_004)),
            "首匹配 r=ALP100000：守卫必须量到 reader 实际物化的远端位置"
        );
        assert!(!formula_extraction_allowed(&limits, "Map"));
    }

    /// round-12 M-A（get_row_column 中止镜像）：畸形/越界的 `<c r>` 引用
    /// 会让 reader 的 `get_row_column` 报错中止整表公式读取（无产出）——
    /// 守卫必须 fail-closed 整表未知跨度，不得沿用运行位继续测量
    /// （round-10/11 的回退是 fail-open 方向的镜像缺口）。
    #[test]
    fn malformed_cell_r_reference_aborts_the_whole_sheet() {
        for (label, reference) in [
            ("pure digit (no column)", "1048576"),
            ("row zero (A0)", "A0"),
            ("column overflow (XFE1)", "XFE1"),
            ("row overflow (A1048577)", "A1048577"),
            ("mixed junk (A1B2)", "A1B2"),
        ] {
            let worksheet = format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f></c><c r="{reference}"><f>SUM(2)</f></c></row></sheetData></worksheet>"#
            );
            let bytes = guarded_package(
                STANDARD_WORKBOOK_RELS,
                &[("xl/worksheets/sheet1.xml", worksheet.as_str())],
            );
            let limits = xlsx_formula_span_limits(&bytes);
            assert!(
                !formula_extraction_allowed(&limits, "Map"),
                "{label}: 畸形/越界引用必须 fail-closed 拒绝公式抽取"
            );
            assert!(
                matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if !map.formulas.contains_key("Map")),
                "{label}: 整表未知跨度（span 缺席）而不是带量拒绝"
            );
        }
    }

    /// round-12 M-B：值路径量程——两个对角值格让全格包围盒达到
    /// 1048576×95（≈99.6M 格，`worksheet_range` 会稠密物化 ~3GB DataRef +
    /// ~4GB Range 转换），必须被 `values_extraction_allowed` 拒绝；同一表
    /// 无公式，公式 span 保持 (1,1) 放行（值降级不连带公式降级，反之亦然）。
    #[test]
    fn distant_value_cells_exceed_the_values_span_policy() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="2"><c r="CQ1048576"><v>1</v></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(1, 1)),
            "无公式：公式 span 保持 (1,1)"
        );
        assert!(formula_extraction_allowed(&limits, "Map"));
        assert_eq!(
            xlsx_values_span_map(&bytes).get("Map"),
            Some(&(1048576, 95)),
            "全格包围盒必须按 reader 的无条件推进计算到远端角点"
        );
        assert!(
            !values_extraction_allowed(&limits, "Map"),
            "超过值策略上限的表必须拒绝值物化"
        );
    }

    /// round-13 F-15：重复 `r` 时值包围盒必须取 `next_cell` 的
    /// `get_attrs!` 末匹配格位——round-12 把公式路径的首匹配格位同时喂给
    /// 值包围盒，`r="B2" r="CQ1048576"` 的远端末格逃出值量程门（M-B 的
    /// ~1KB→GB 形状原样穿透）。
    #[test]
    fn values_bbox_takes_the_values_readers_last_r() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="2"><c r="B2" r="CQ1048576"><v>1</v></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        assert_eq!(
            xlsx_values_span_map(&bytes).get("Map"),
            Some(&(1048576, 95)),
            "值包围盒必须按值 reader 的末匹配格位推进到远端末格"
        );
        assert!(
            !values_extraction_allowed(&xlsx_formula_span_limits(&bytes), "Map"),
            "重复 r 的远端末格撑破值量程门，必须拒绝值物化"
        );
    }

    /// round-13 F-15：`get_attrs!` 集齐即早退——`r` 在 `s`/`t` 集齐三键
    /// 之后重现不生效（末匹配被早退截断），reader 落在首个 `r`；守卫的
    /// 值路径镜像必须复刻同一条款，否则反向（首/末互换）的合法文件会被
    /// 过度拒绝、敌意文件会被放行。
    #[test]
    fn values_bbox_stops_at_the_get_attrs_early_exit() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="B2" s="1" t="n" r="CQ1048576"><v>1</v></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        assert_eq!(
            xlsx_values_span_map(&bytes).get("Map"),
            Some(&(2, 2)),
            "s/t 集齐三键后 get_attrs! 早退，末个 r 不生效——reader 落在 B2"
        );
    }

    /// round-13 F-15：首/末互换的合法形态——首格远、末格近，reader 物化
    /// 在近端末格；守卫值包围盒同向（此前首匹配会把远端首格记进值包围
    /// 盒，只造成过严，不构成旁路；此处钉住语义不再回摆）。
    #[test]
    fn values_bbox_takes_the_last_r_when_order_is_reversed() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="CQ1048576" r="B2"><v>1</v></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        assert_eq!(
            xlsx_values_span_map(&bytes).get("Map"),
            Some(&(2, 2)),
            "末匹配胜出：值包围盒停在近端末格 B2"
        );
    }

    /// round-12 M-B：值 bbox 必须计入 r-less 运行格与自闭合空格——
    /// `worksheet_range` 对走查的每个 `<c>`（含 `<c/>`，展开后同样推进
    /// sparse）无条件 `Cell::new`，守卫在 `</c>` 收束点用同一格位更新。
    #[test]
    fn values_span_tracks_running_and_self_closing_cells() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><v>1</v></c><c/><c><v>2</v></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        // 行 2 起、三个连续格（B2 显式 + 两个运行位 C2/D2）→ 全格包围盒
        // 2 行 × 3 列（从 A1 起算的 1 基 span）。
        assert_eq!(
            xlsx_values_span_map(&bytes).get("Map"),
            Some(&(2, 4)),
            "运行位与自闭合格都必须进值包围盒"
        );
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(1, 1)),
            "无 <f>：公式 span 停在基线 (1,1)（该表公式放行，量程不放大）"
        );
    }

    /// round-12 M-B：常规小表两个 span 都在策略内——值量程不误伤合法
    /// 工作表。
    #[test]
    fn ordinary_sheet_values_span_stays_allowed() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c></row><row r="2"><c r="A2"><v>3</v></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert_eq!(xlsx_values_span_map(&bytes).get("Map"), Some(&(2, 2)));
        assert!(values_extraction_allowed(&limits, "Map"));
        assert!(formula_extraction_allowed(&limits, "Map"));
    }

    /// 关系表只在第一个 `</Relationships>` 块内读取（xlsx/mod.rs:831 同款
    /// 收束）：其后第二个块对同 id 的重定义到不了 reader——守卫若读到
    /// Eof，重定义会把守卫引向 tiny 而 reader 打开 huge。
    #[test]
    fn second_relationships_block_never_reaches_the_guard() {
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/huge.xml"/></Relationships><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/tiny.xml"/></Relationships>"#;
        let bytes = guarded_package(
            rels,
            &[
                ("xl/worksheets/huge.xml", HUGE_WORKSHEET),
                ("xl/worksheets/tiny.xml", TINY_WORKSHEET),
            ],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            !formula_extraction_allowed(&limits, "Map"),
            "rId1 必须解析到第一块的 huge.xml（reader 同款收束）"
        );
    }

    /// 区间 retain 惰性镜像：reader 只在真正走查到无自有公式的格时
    /// （`array_formula_at(pos)`，cells_reader.rs:493-501）以该格行为键做
    /// retain——空 `<row r="..."/>` 行不触发格走查，区间必须存活到远端
    /// 格。放在 `</row>`（按运行行）会把区间提前丢弃。
    #[test]
    fn empty_row_does_not_retire_array_ranges() {
        // round-11 审 B 后夹具对齐 reader：空行的行号取网格内最大行
        // （1048576）——越界行号（如 5000000）会让 reader 以 RowNumberOverflow
        // 中止整表读取，夹具本就到不了要验证的「空行不退役」分支。
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="array" ref="A2:ALP100000">1</f><v>1</v></c></row><row r="1048576"/><row r="100000"><c r="ALP100000"/></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(100_000, 1_004)),
            "远端走查格落在区间内且区间未被空行提前丢弃，必须折进跨度"
        );
        assert!(!formula_extraction_allowed(&limits, "Map"));
    }

    /// 嵌套 `<f>` 不重读属性：reader 的 `read_formula` 忽略嵌套 Start、在
    /// 第一个 `</f>` 处收束并沿用外层元素的 t/ref（cells_reader.rs:886-903）
    /// ——守卫若在嵌套 `<f>` 处重置区间，reader 仍会推送的外层 ref 就逃出
    /// 预扫。
    #[test]
    fn nested_f_keeps_the_outer_array_range() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="array" ref="A2:ALP100000"><f>x</f></f><v>1</v></c></row><row r="100000"><c r="ALP100000"/></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(100_000, 1_004)),
            "外层 ref 区间与嵌套文本（saw_text）都必须存活到远端格"
        );
        assert!(!formula_extraction_allowed(&limits, "Map"));
    }

    /// `<v>`/`<is>` 子树被 reader 的 `read_to_end_into` 整体吞掉
    /// （cells_reader.rs:877-885）——其内部嵌套的 `<c r="A1"/>` 到不了
    /// 单元格循环；守卫若据其重锚当前格，外层远端格位就永远折不进跨度。
    #[test]
    fn value_subtree_hides_nested_cells() {
        let worksheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="100000"><c r="ALP100000"><v><c r="A1"/></v><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        let bytes = guarded_package(
            STANDARD_WORKBOOK_RELS,
            &[("xl/worksheets/sheet1.xml", worksheet)],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert_eq!(
            xlsx_formula_span_map(&bytes).get("Map"),
            Some(&(100_000, 1_004)),
            "外层格位 (99999,1003) 必须折进跨度（嵌套 <c> 在 reader 眼里不存在）"
        );
        assert!(!formula_extraction_allowed(&limits, "Map"));
    }

    /// 关系表元素的重复 `Target` 属性：`get_attrs!` 对每个键的每次出现都
    /// 覆盖（attrs.rs:153-182），无 `Type` 时 found 计数靠 Target 自身凑
    /// 齐 3——reader 取停走前的最后一个 Target。首匹配会把守卫引向 tiny。
    #[test]
    fn duplicate_relationship_target_takes_the_readers_last() {
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/tiny.xml" Target="worksheets/huge.xml"/></Relationships>"#;
        let bytes = guarded_package(
            rels,
            &[
                ("xl/worksheets/huge.xml", HUGE_WORKSHEET),
                ("xl/worksheets/tiny.xml", TINY_WORKSHEET),
            ],
        );
        let limits = xlsx_formula_span_limits(&bytes);
        assert!(
            !formula_extraction_allowed(&limits, "Map"),
            "末匹配 Target=huge.xml：守卫必须量 reader 实际打开的工作表"
        );
    }

    #[test]
    fn overspec_rows_are_detected_by_the_prescan_too() {
        // 越规行号（2^32-1）的表同样进预扫描：0.39 起读取域排不下的行号
        // 算不出量程，span 无法计算的工作表按 unknown-span 缺席处理——
        // 缺席即封锁，双路径对未知表 fail-closed，拦截发生在读取之前
        // （calamine 0.40 读取层面的 fail-closed 是第二道防线）。
        let limits = xlsx_formula_span_limits(&overspec_row_fixture());
        assert!(
            !formula_extraction_allowed(&limits, "Map"),
            "unknown-span 的工作表必须被封锁，不能等到读取层 fail-closed"
        );
        assert!(
            !values_extraction_allowed(&limits, "Map"),
            "round-12 M-B：值路径与公式路径同受量程约束"
        );
        let FormulaSpanLimits::Limits(Some(map)) = &limits else {
            panic!("越规 fixture 应保留包级判定: {limits:?}");
        };
        assert!(
            map.formulas.get("Map").is_none() && map.values.get("Map").is_none(),
            "越规行号的表算不出量程：必须以 unknown-span 缺席，不得写入放行 span: formulas={:?} values={:?}",
            map.formulas,
            map.values
        );
    }

    #[test]
    fn guard_resolves_nonstandard_base_folder() {
        assert_workbook_location("deep/workbook.xml");
    }

    #[test]
    fn guard_follows_workbook_filename_from_package_relationship() {
        for target in ["deep/book.xml", "/deep/book.xml", "book.xml"] {
            assert_workbook_location(target);
        }
    }

    fn assert_workbook_location(target: &str) {
        let workbook = target.strip_prefix('/').unwrap_or(target);
        let (base, name) = workbook
            .rfind('/')
            .map_or(("", workbook), |end| workbook.split_at(end + 1));
        let root_relationships = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{target}"/></Relationships>"#
        );
        let relationships = format!("{base}_rels/{name}.rels");
        let sheet = format!("{base}worksheets/sheet1.xml");
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", &root_relationships),
            (
                workbook,
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Base" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                &relationships,
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                &sheet,
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><f>A1</f></c></row></sheetData></worksheet>"#,
            ),
        ]);
        let limits = xlsx_formula_span_map(&bytes);
        assert_eq!(limits.get("Base"), Some(&(2, 2)));
        let mut workbook = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).unwrap();
        let formulas = calamine::Reader::worksheet_formula(&mut workbook, "Base").unwrap();
        assert_eq!(formulas.get_value((1, 1)).map(String::as_str), Some("A1"));
    }

    #[test]
    fn self_closing_fill_keeps_style_indices() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="2"><fill/><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="1"><xf numFmtId="0" fillId="1" applyFill="1"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2" s="0"/></row></sheetData></worksheet>"#,
            ),
        ]);
        let rendered = xlsx_structure_annotations(&bytes).unwrap().unwrap();
        // `<fill/>` 占据 fillId 0：跳过它会让 fillId=1 越界、注记整个丢失。
        assert!(rendered.contains("fill #00FF00: B2"), "{rendered}");
    }

    #[test]
    fn annotation_output_folds_control_whitespace() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Bad&#10;### 工作表结构：X" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="1"><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="1"><xf numFmtId="0" fillId="0" applyFill="1"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A&#10;1" s="0"/></row></sheetData><mergeCells count="1"><mergeCell ref="C&#10;3:D4"/></mergeCells></worksheet>"#,
            ),
        ]);
        let rendered = xlsx_structure_annotations(&bytes).unwrap().unwrap();
        assert!(
            rendered.contains("### 工作表结构：Bad ### 工作表结构：X"),
            "{rendered}"
        );
        assert!(rendered.contains("fill #00FF00: A 1"), "{rendered}");
        assert!(rendered.contains("合并区域: C 3:D4"), "{rendered}");
        // 折叠后只允许出现一个节头，伪造的 `###` 标题必须消失。
        assert_eq!(
            rendered
                .lines()
                .filter(|line| line.starts_with("### 工作表结构"))
                .count(),
            1
        );
    }

    /// 反斜杠 rels Target：查询键与缓存键必须同样做 `\`→`/` 归一化，
    /// 否则守卫查不到工作表条目、把该表当成无公式跨度放行。
    #[test]
    fn guard_resolves_backslash_relationship_target() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets\sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><f>A1</f></c></row></sheetData></worksheet>"#,
            ),
        ]);
        let limits = xlsx_formula_span_map(&bytes);
        assert_eq!(limits.get("Map"), Some(&(2, 2)));
    }

    /// 提取判定必须 fail-closed：OOXML 包的守卫整体失败（`Limits(None)`）
    /// 与单表跨度未知（map 缺表名——超限条目、非 UTF-8 名、镜像严格属性
    /// 都会走到这里）都要拦下 `worksheet_formula`，只有"算出了跨度且不超
    /// 限"才放行；`NotApplicable`（非 OOXML 字节）例外放行。
    #[test]
    fn formula_extraction_is_fail_closed_on_unknown_spans() {
        let limits = FormulaSpanLimits::Limits(Some(FormulaSheetLimits {
            formulas: HashMap::from([
                ("ok".to_string(), (10u64, 10u64)),
                ("huge".to_string(), (4_294_967_295u64, 16_384u64)),
                // Boundary stays exactly on the existing consumer contract
                // (`<=`): 256 rows × 16384 cols == MAX_FORMULA_SPAN_CELLS is
                // allowed, one more row is not.
                ("at_limit".to_string(), (256u64, 16_384u64)),
                ("past_limit".to_string(), (257u64, 16_384u64)),
            ]),
            values: HashMap::new(),
        }));
        assert!(formula_extraction_allowed(&limits, "ok"));
        assert!(formula_extraction_allowed(&limits, "at_limit"));
        assert!(!formula_extraction_allowed(&limits, "past_limit"));
        assert!(!formula_extraction_allowed(&limits, "huge"));
        // Sheet present but its span unknown → blocked, not unlocked.
        assert!(!formula_extraction_allowed(&limits, "dropped_entry"));
        // Whole-guard failure (>32 MiB entry, non-UTF-8 zip name,
        // unparseable workbook XML) → blocked for every sheet.
        assert!(!formula_extraction_allowed(
            &FormulaSpanLimits::Limits(None),
            "ok"
        ));
        // Non-OOXML bytes (OLE2 XLS, ODS package) are exempt: calamine's
        // formula ranges for those readers are prebuilt and grid-bounded.
        assert!(formula_extraction_allowed(
            &FormulaSpanLimits::NotApplicable,
            "ok"
        ));
    }

    /// 无 `r` 属性的公式格必须按 calamine 的运行位置递推定位：单个
    /// `<row r="…">` 属性即可把后续所有无 `r` 单元格搬到极远行，旧口径
    /// （只看显式 `r` 极值）会把真实跨度低估成 (1, 95) 并放行稠密物化。
    #[test]
    fn r_less_formula_cells_follow_the_reader_position_recurrence() {
        // Recurrence basics: an explicit `r` sets the running column, every
        // cell-end advances it once, an r-less cell sits at (running row,
        // running column), and `</row>` bumps the row and resets the column.
        let basics = "<worksheet><sheetData>\
            <row r=\"2\"><c r=\"A1\"><f>1</f></c><c><f>1</f></c></row>\
            <row><c><f>1</f></c></row>\
            </sheetData></worksheet>";
        // A1=(0,0) sets running col 0 → advance to 1; r-less cell at (1,1)
        // (the running row mirrors the reader's 0-based `get_row("2") = 1`);
        // `</row>` → row 2, col 0; next r-less cell at (2,0). The explicit-r
        // max is (0,0) but the recurrence places the last cell at (2,0) —
        // the exact reader span (from_sparse bounds (0,0)-(2,1) → (3, 2));
        // the old (4, 2) pin carried a one-row drift from keeping the
        // `<row r>` attribute 1-based.
        assert_eq!(
            formula_cell_span(basics).map(|spans| spans.formulas),
            Some((3, 2))
        );

        // Self-closing cells also advance the running column (the reader
        // config expands empty elements), so a run of `<c/>` placeholders
        // shifts every later r-less formula cell.
        let placeholders = "<worksheet><sheetData>\
            <row><c r=\"A1\"/><c/><c/><c><f>1</f></c></row>\
            </sheetData></worksheet>";
        // A1 sets col 0 → advance 1; two bare `<c/>` advance to 3; the
        // formula cell sits at (0,3) → span (1, 4).
        assert_eq!(
            formula_cell_span(placeholders).map(|spans| spans.formulas),
            Some((1, 4))
        );

        // The attack shape: one cheap `<row r="1048576">` attribute moves
        // 95 r-less formula cells to row 1048576 — well under calamine's
        // own 1e8-cell ceiling but far past this guard's 4M-cell policy.
        // The old explicit-r-only span saw (1, 1) and allowed the sheet.
        let mut attack = String::from(
            "<worksheet><sheetData><row r=\"1\"><c r=\"A1\"><f>1</f></c></row>\
             <row r=\"1048576\">",
        );
        for _ in 0..95 {
            attack.push_str("<c><f>1</f></c>");
        }
        attack.push_str("</row></sheetData></worksheet>");
        let spans = formula_cell_span(&attack).expect("attack sheet XML must parse");
        assert_eq!(spans.formulas, (1048576, 95));
        assert!(spans.formulas.0.saturating_mul(spans.formulas.1) > MAX_FORMULA_SPAN_CELLS);

        // Through the real fixture path the sheet is recorded with the
        // mirrored span and blocked by the policy limit.
        let workbook_xml = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Attack" sheetId="1" r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></sheets></workbook>"#;
        let attack_fixture = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            ("xl/workbook.xml", workbook_xml),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", &attack),
        ]);
        let limits = xlsx_formula_span_limits(&attack_fixture);
        let FormulaSpanLimits::Limits(Some(map)) = &limits else {
            panic!("OOXML fixture must produce a span map");
        };
        assert_eq!(map.formulas.get("Attack"), Some(&(1048576, 95)));
        assert!(!formula_extraction_allowed(&limits, "Attack"));
    }

    /// round-11 审 B：`<row r>` 的读取是 `raw_attr("r")`（raw 完整键名、
    /// 首匹配），解析走 `get_row`——字母列前缀（`r="A1048576"` → 1048575
    /// 行）与 `xml:r` 前缀键都会让旧守卫（local-name 匹配 + 纯数字解析、
    /// 失败原地不动）把量程低估一整个数量级，2.4GB 密集物化在放行下可达。
    #[test]
    fn letter_prefixed_and_prefixed_key_row_attrs_mirror_get_row() {
        // get_row 分支镜像（0 基产出）：
        assert_eq!(parse_row_number("2"), Some(1));
        assert_eq!(parse_row_number("1048576"), Some(1_048_575));
        assert_eq!(parse_row_number("A1048576"), Some(1_048_575));
        // 网格界与畸形输入 = reader 同点 Err 中止（None）：
        assert_eq!(parse_row_number("1048577"), None, "RowNumberOverflow");
        assert_eq!(parse_row_number("A"), None, "RangeWithoutRowComponent");
        assert_eq!(parse_row_number("A1X"), None, "Alphanumeric");
        assert_eq!(parse_row_number("XFE1"), None, "ColumnNumberOverflow");
        assert_eq!(parse_row_number(""), None);

        // 走查级：字母前缀行号曾被旧守卫原地跳过，量程 (2, 95) 放行；
        // 新镜像把运行行推到 reader 同款 1048575，量程 (1048576, 94) 拦截
        // （CO = 0 基 92，r-less 落位 93）。
        let attack = "<worksheet><sheetData>\
            <row r=\"1\"><c r=\"A1\"><f>1</f></c></row>\
            <row r=\"A1048576\"><c r=\"CO1\"><f>1</f></c><c><f>1</f></c></row>\
            </sheetData></worksheet>";
        assert_eq!(
            formula_cell_span(attack).map(|spans| spans.formulas),
            Some((1_048_576, 94))
        );

        // `xml:r` 前缀键：reader 的 raw 全键匹配不认它——纯数字的真 `r`
        // 必须胜出；旧 local-name 匹配会让 `xml:r="1"` 首位命中、把行号
        // 钉在 0。观察点用 r-less 格（显式 `c r` 会覆盖运行行，量不到
        // 行号本身）。
        let decoy = "<worksheet><sheetData>\
            <row xml:r=\"1\" r=\"1048576\"><c><f>1</f></c></row>\
            </sheetData></worksheet>";
        assert_eq!(
            formula_cell_span(decoy).map(|spans| spans.formulas),
            Some((1_048_576, 1))
        );
    }

    /// reader 对解析失败的 `<row r>` 以 `get_row(r)?` 中止整表公式读取
    /// （无产出）；守卫必须同向 fail-closed 放弃量程，不得沿用上一行号
    /// 继续——「继续」会让后续 r-less 格全部钉在错误行上。
    #[test]
    fn unparseable_row_attr_aborts_the_guard_like_the_reader() {
        let aborted = "<worksheet><sheetData>\
            <row r=\"1\"><c r=\"A1\"><f>1</f></c></row>\
            <row r=\"B2X\"><c><f>1</f></c><c><f>1</f></c></row>\
            </sheetData></worksheet>";
        assert_eq!(
            formula_cell_span(aborted).map(|spans| spans.formulas),
            None,
            "reader 同点中止的输入守卫必须放弃量程"
        );
    }

    /// round-11 审 B2：携带 `xl/workbook.bin` 的复合包在 `Xlsx::new` 于守卫
    /// 未读表面失败后（sheet state、关系 Type、sharedStrings、EncryptedPackage
    /// 复合……）会落到只需 zip + 该入口的 `Xlsb::new`，密集物化按攻击者
    /// 控制的二进制记录位置展开——守卫的 Xlsx 量程必须整体失效
    /// （unknown-span 拦截），与根 rels 是否可解析无关。
    #[test]
    fn workbook_bin_polyglot_package_is_blocked() {
        let workbook_xml = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Map" sheetId="1" r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></sheets></workbook>"#;
        let polyglot = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            ("xl/workbook.xml", workbook_xml),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                "<worksheet><sheetData><row r=\"1\"><c r=\"A1\"><f>SUM(1)</f></c></row></sheetData></worksheet>",
            ),
            // Xlsb 半区：Xlsx::new 一旦在守卫未读表面失败，探测链就靠这个
            // 入口打开密集读取器。
            ("xl/workbook.bin", "\x00\x01binjunk"),
        ]);
        // calamine `Xlsx` 分支在 `Xlsb` 之前且忽略 workbook.bin：该 polyglot 的
        // workbook.xml/rels/sheet1.xml 全是合法 Xlsx，`Xlsx::new` 直接成功，
        // dummy `workbook.bin` 不再把守卫短路到 Limits(None)。守卫按真实 Xlsx
        // 工作表量程记录 (1,1)，放行且有界；远端大格情形由
        // `dummy_workbook_bin_does_not_short_circuit_xlsx_values_guard` 钉住。
        let limits = xlsx_formula_span_limits(&polyglot);
        assert!(
            matches!(&limits, FormulaSpanLimits::Limits(Some(map)) if map.values.get("Map") == Some(&(1, 1))),
            "携带 dummy workbook.bin 的可打开 Xlsx 必须按真实 Xlsx 量程守卫: {limits:?}"
        );
        assert!(formula_extraction_allowed(&limits, "Map"));
        assert!(values_extraction_allowed(&limits, "Map"));
    }

    /// `<sheet>` 的关系 id 采用 calamine 的"最后一个同名属性获胜"口径：
    /// `<sheet name="A" id="rIdSmall" r:id="rIdHuge"/>` 是合法 XML，
    /// 守卫若取首个 id 会给 rIdHuge 指向的大表钉上 rIdSmall 的小跨度。
    #[test]
    fn duplicate_sheet_id_attributes_take_the_last_one() {
        let xml = "<workbook><sheet name=\"A\" id=\"rIdSmall\" r:id=\"rIdHuge\"/></workbook>";
        assert_eq!(
            parse_sheets(xml),
            Ok(vec![("A".to_string(), "rIdHuge".to_string())])
        );
        // Reversed order mirrors the same rule.
        let reversed = "<workbook><sheet name=\"A\" r:id=\"rIdHuge\" id=\"rIdSmall\"/></workbook>";
        assert_eq!(
            parse_sheets(reversed),
            Ok(vec![("A".to_string(), "rIdSmall".to_string())])
        );
    }

    /// 适用性判定：非 zip 字节（OLE2 `.xls`）与含 `content.xml`、无根
    /// officeDocument 的 zip（`.ods` 形态）都必须落到 `NotApplicable`，
    /// 公式注释照常提取；而带合法根 `_rels/.rels` 的包即使 workbook 条目
    /// 缺失/损坏也必须整包拦截。
    #[test]
    fn formula_guard_scope_matches_calamine_auto_detection() {
        // OLE2 compound-file magic: calamine opens this through the Xls
        // reader (prebuilt bounded ranges), never the dense Xlsx path.
        let mut ole2 = vec![0xD0u8, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole2.extend(std::iter::repeat_n(0u8, 512 - ole2.len()));
        assert!(matches!(
            xlsx_formula_span_limits(&ole2),
            FormulaSpanLimits::NotApplicable
        ));

        // ODS shape: a zip with `content.xml` and a mimetype entry but no
        // root `_rels/.rels` — `Xlsx::new` fails on the missing root
        // relationships, leaving the bounded Ods reader.
        let ods = xlsx_fixture(&[("content.xml", "<office:document-content/>")]);
        assert!(matches!(
            xlsx_formula_span_limits(&ods),
            FormulaSpanLimits::NotApplicable
        ));

        // Xlsb shape: a zip whose only workbook entry is the hardcoded
        // `xl/workbook.bin` and which carries no root `_rels/.rels`.
        // `Xlsx::new` fails exactly like the ODS shape, but calamine's
        // detection chain continues into `Xlsb` — a dense reader that never
        // consults the root relationships — so the guard must fail closed
        // instead of exempting.
        let xlsb = xlsx_fixture(&[("xl/workbook.bin", "not-a-real-biff12-payload")]);
        assert!(matches!(
            xlsx_formula_span_limits(&xlsb),
            FormulaSpanLimits::Limits(None)
        ));
        assert!(!formula_extraction_allowed(
            &xlsx_formula_span_limits(&xlsb),
            "any sheet"
        ));

        // OOXML shape with a missing workbook entry: root rels resolve, so
        // the dense Xlsx path is reachable — whole-map failure blocks all.
        let broken = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
        ]);
        assert!(matches!(
            xlsx_formula_span_limits(&broken),
            FormulaSpanLimits::OverBound
        ));
        assert!(!formula_extraction_allowed(
            &xlsx_formula_span_limits(&broken),
            "any sheet"
        ));
        assert!(!values_extraction_allowed(
            &xlsx_formula_span_limits(&broken),
            "any sheet"
        ));
    }

    /// 错配的结束标签（远端公式格之前的尾部残缺）：calamine 的读取配置
    /// 关闭了 `check_end_names`，守卫必须镜像同一配置，并把任何解析失败
    /// 落为未知跨度（`None`，整表拦截），而不是带着残缺的部分跨度放行。
    /// 本 fixture 钉住的是"解析失败 → 未知跨度"这一 fail-closed 方向；
    /// 守卫整体的存在性由单元测试（span map / fail-closed 表）钉住。
    #[test]
    fn mismatched_end_tag_does_not_bypass_span_guard() {
        // Huge-span sheet whose XML carries a mismatched end tag before the
        // distant formula cells: the reader (calamine) tolerates it, so the
        // guard must too — and must still see the distant cell.
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Trap" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData></sheetMismatch><row r="300"><c r="B300"><f>A1</f></c></row></sheetData></worksheet>"#,
            ),
        ]);
        // `</sheetMismatch>` 在 quick-xml `check_end_names=false` 下弹栈并产生
        // 普通 End 事件，calamine `next_formula` 的外层循环只认 local_name 为
        // `sheetData` 的 End 才收束，因此仍走到后面的 `<c r="B300">` 并在
        // `</sheetData>` 正常结束。守卫镜像同一事件消费，记录与 reader 相同
        // 的真实小跨度 (300, 2)（B300 即 0 基 (299,1)），放行且有界。
        let limits = xlsx_formula_span_limits(&bytes);
        let FormulaSpanLimits::Limits(Some(sheet_limits)) = &limits else {
            panic!("per-sheet map expected for mismatch-tolerant reader");
        };
        assert_eq!(sheet_limits.formulas.get("Trap"), Some(&(300, 2)));
        assert!(formula_extraction_allowed(&limits, "Trap"));
    }

    /// 截断的工作表 XML：quick-xml 对截断按 Eof 结束（非 Err），守卫记录
    /// 的跨度恰好是前缀单元格的跨度。这不是绕过——读取器在同一前缀上同
    /// 样停止，不存在"守卫少看而读取器多看"的材料化窗口；真正的攻击形
    /// 态（错配结束标签把守卫提前打断）由 mismatched_end_tag 用例拦截。
    #[test]
    fn truncated_worksheet_xml_stays_on_the_reader_prefix() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Cut" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><f>A1"#,
            ),
        ]);
        // calamine 的 `next_formula`/`next_cell` 在未闭合 `<c>` 处遇 Eof 返回
        // `Err(XmlEof)`，`worksheet_formula`/`worksheet_range` 整表报错不物化；
        // 守卫同样按未知跨度处理，整表从两张 map 缺席并封锁。
        assert_eq!(xlsx_formula_span_map(&bytes).get("Cut"), None);
        let raw_limits = xlsx_formula_span_limits(&bytes);
        assert!(!formula_extraction_allowed(&raw_limits, "Cut"));
        assert!(!values_extraction_allowed(&raw_limits, "Cut"));
    }

    /// 重复的 `<sheet name="X">` 声明：calamine 按首个匹配解析，守卫必须
    /// 同样记录首个条目的跨度——后一条目的小跨度不能给前一条目的大跨度
    /// 放行。
    #[test]
    fn duplicate_sheet_names_record_the_first_entry() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Dup" sheetId="1" r:id="rId1"/><sheet name="Dup" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/huge.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/tiny.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/huge.xml",
                // round-11 审 B 后行号取网格内最大行（1048576）：越界行号
                // 会让 reader 以 RowNumberOverflow 中止整表读取；列取 ALP
                // （0 基 1003）让记录的量程仍越过 4M 格策略线。
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1048576"><c r="ALP1048576"><f>A1</f></c></row></sheetData></worksheet>"#,
            ),
            (
                "xl/worksheets/tiny.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><f>A1</f></c></row></sheetData></worksheet>"#,
            ),
        ]);
        let limits = xlsx_formula_span_limits(&bytes);
        let FormulaSpanLimits::Limits(Some(sheet_limits)) = &limits else {
            panic!("per-sheet map expected");
        };
        // First workbook entry wins: the over-cap span (cell ALP1048576 →
        // 1048576×1004 cells > MAX_FORMULA_SPAN_CELLS) is recorded, never the
        // tiny one from the second declaration.
        assert_eq!(sheet_limits.formulas.get("Dup"), Some(&(1_048_576, 1_004)));
        assert!(!formula_extraction_allowed(&limits, "Dup"));
    }

    /// 反斜杠 rels Target 不能绕过跨度守卫：对角公式格必须仍被计入跨度。
    #[test]
    fn backslash_relationship_target_does_not_bypass_span_guard() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets\sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                // round-11 审 B 后行号取网格内最大行（1048576）：越界行号
                // 会让 reader 以 RowNumberOverflow 中止整表读取，夹具到不了
                // 「反斜杠 Target 不绕过守卫」要验证的量程分支。
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
            ),
        ]);
        let limits = xlsx_formula_span_map(&bytes);
        let &(rows, cols) = limits
            .get("Map")
            .expect("反斜杠 Target 下守卫仍须解析出 Map");
        assert_eq!((rows, cols), (1_048_576, 16_384));
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn fill_label_folds_control_whitespace() {
        let label = Fill {
            pattern: Some("solid".into()),
            foreground: None,
            background: Some("indexed:6\n4".into()),
        }
        .label()
        .unwrap();
        assert_eq!(label, "background indexed:6 4");
    }
}

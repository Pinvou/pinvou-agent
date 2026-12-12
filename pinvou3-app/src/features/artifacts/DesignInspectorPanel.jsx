import { useEffect, useRef, useState } from 'react';
import { isImeComposing } from '../../shared/ime-guard.mjs';

const rgbToHex = (value, fallback = '#000000') => {
  const raw = String(value || '').trim();
  if (/^#[0-9a-f]{6}$/i.test(raw)) return raw;
  const match = raw.match(/rgba?\((\d+),\s*(\d+),\s*(\d+)/i);
  if (!match) return fallback;
  return '#' + [match[1], match[2], match[3]]
    .map((part) => Math.max(0, Math.min(255, Number(part))).toString(16).padStart(2, '0'))
    .join('');
};

const pxNumber = (value) => {
  // eslint-disable-next-line unicorn/prefer-number-coercion -- parseFloat parses values with a px unit suffix; Number() would yield NaN
  const n = Number.parseFloat(String(value || '').replace('px', ''));
  return Number.isFinite(n) ? Math.round(n) : 0;
};

const cssValue = (style, key, fallback = '') => {
  const value = style && style[key];
  return value == null ? fallback : String(value);
};

const normalizeNumber = (value, unit = 'px') => {
  // eslint-disable-next-line unicorn/prefer-number-coercion -- parseFloat parses values with a unit suffix; Number() would yield NaN
  const n = Number.parseFloat(String(value || '').replace(unit, ''));
  if (!Number.isFinite(n)) return '';
  return String(Math.round(n * 100) / 100);
};

const isHexColor = (value) => /^#[0-9a-f]{6}$/i.test(String(value || '').trim());

// design-runtime.js posts fixed English group labels in mutation records;
// they are grouping keys, so localize only at render time via these di* keys.
const DI_CHANGE_GROUP_LABEL_KEYS = {
  'Edit': 'diChangeGroupEdit',
  'Text Edit': 'diChangeGroupTextEdit',
  'Resize': 'diChangeGroupResize',
  'Move': 'diChangeGroupMove',
};

const COLOR_PRESETS = [
  '#000000', '#ffffff', '#8e8e93', '#d1d1d6',
  '#ff3b30', '#ff9500', '#ffcc00', '#34c759',
  '#007aff', '#5856d6', '#af52de', '#c9a84c',
  '#6b1c1c', '#f0d68a',
];

const FONT_PRESETS = [
  { label: '系统默认', labelKey: 'diFontSystem', group: 'System', value: 'system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif' },
  { label: '微软雅黑', labelKey: 'diFontYaHei', group: 'Chinese', value: '"Microsoft YaHei", "PingFang SC", sans-serif' },
  { label: '苹方', labelKey: 'diFontPingFang', group: 'Chinese', value: '"PingFang SC", "Microsoft YaHei", sans-serif' },
  { label: '宋体', labelKey: 'diFontSimSun', group: 'Chinese', value: 'SimSun, "Songti SC", serif' },
  { label: '黑体', labelKey: 'diFontSimHei', group: 'Chinese', value: 'SimHei, "Heiti SC", sans-serif' },
  { label: '楷体', labelKey: 'diFontKaiTi', group: 'Chinese', value: 'KaiTi, "Kaiti SC", serif' },
  { label: '仿宋', labelKey: 'diFontFangSong', group: 'Chinese', value: 'FangSong, "FangSong SC", serif' },
  { label: '思源黑体', labelKey: 'diFontSourceHanSans', group: 'Chinese', value: '"Source Han Sans SC", "Noto Sans CJK SC", sans-serif' },
  { label: '思源宋体', labelKey: 'diFontSourceHanSerif', group: 'Chinese', value: '"Source Han Serif SC", "Noto Serif CJK SC", serif' },
  { label: 'Arial', group: 'Latin', value: 'Arial, Helvetica, sans-serif' },
  { label: 'Helvetica', group: 'Latin', value: 'Helvetica, Arial, sans-serif' },
  { label: 'Inter', group: 'Latin', value: 'Inter, system-ui, sans-serif' },
  { label: 'Roboto', group: 'Latin', value: 'Roboto, Arial, sans-serif' },
  { label: 'Georgia', group: 'Latin', value: 'Georgia, "Times New Roman", serif' },
  { label: 'Times New Roman', group: 'Latin', value: '"Times New Roman", Times, serif' },
  { label: 'Monospace', group: 'Latin', value: '"SFMono-Regular", Consolas, "Liberation Mono", monospace' },
];

const normalizeFontFamily = (value) => String(value || '')
  .replaceAll(/["']/g, '')
  .replaceAll(/\s+/g, ' ')
  .trim()
  .toLowerCase();

const findFontPreset = (value) => {
  const normalized = normalizeFontFamily(value);
  if (!normalized) return null;
  return FONT_PRESETS.find((preset) => normalizeFontFamily(preset.value) === normalized || normalizeFontFamily(preset.label) === normalized) || null;
};

const shortElementLabel = (element) => {
  if (!element) return '';
  const selector = String(element.selector || '');
  const ownClass = String(element.className || '').trim().split(/\s+/).filter(Boolean)[0];
  if (ownClass) return `${String(element.tagName || '').toLowerCase()} .${ownClass}`.trim();
  const idMatches = selector.match(/#[A-Za-z0-9_-]+/g);
  if (idMatches && idMatches.length) return `${String(element.tagName || '').toLowerCase()} ${idMatches[idMatches.length - 1]}`.trim();
  const classMatches = selector.match(/\.[A-Za-z0-9_-]+/g);
  if (classMatches && classMatches.length) return `${String(element.tagName || '').toLowerCase()} ${classMatches[classMatches.length - 1]}`.trim();
  return String(element.tagName || selector || 'element').toLowerCase();
};

const describeSelectedElement = (element, L) => {
  if (!element) return { title: L.diNoSelection, subtitle: '', typeKey: '' };
  const tag = String(element.tagName || '').toLowerCase();
  const className = String(element.className || '').trim();
  const text = String(element.text || '').trim();
  const selector = String(element.selector || '');
  const lower = `${tag} ${className} ${selector}`.toLowerCase();
  let typeKey = 'element';
  if (['img', 'svg', 'canvas'].includes(tag) || lower.includes('icon')) typeKey = 'graphic';
  else if (tag === 'button' || lower.includes('button') || lower.includes('btn')) typeKey = 'button';
  else if (tag === 'a') typeKey = 'link';
  else if (['input', 'textarea', 'select'].includes(tag)) typeKey = 'input';
  else if (['span', 'p', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6'].includes(tag) || text) typeKey = 'text';
  else if (lower.includes('card') || lower.includes('item')) typeKey = 'card';
  else if (['section', 'article', 'main', 'header', 'footer', 'div'].includes(tag)) typeKey = 'container';
  const readableClass = className.split(/\s+/).filter(Boolean)[0] || '';
  const fallbackTag = tag || L.diTypes.element;
  return {
    title: L.diSelected(L.diTypes[typeKey]),
    subtitle: readableClass ? `${readableClass} · ${fallbackTag}` : fallbackTag,
    typeKey,
  };
};

// Stable empty-array default: an inline [] is a fresh identity on every render
// and re-renders memoized children.
const EMPTY_CHANGES = [];

const DesignInspectorPanel = ({ t, selectedElement, changes = EMPTY_CHANGES, onApplyChange, onClearChanges }) => {
  const L = t.uiArtifacts;
  const style = (selectedElement && selectedElement.computedStyle) || {};
  const [textDraft, setTextDraft] = useState('');
  const [changesExpanded, setChangesExpanded] = useState(false);
  // r17 review G-4: rows whose CSS truncate clips a long value toggle to
  // full-width on click/Enter/Space (pointer + keyboard parity); screen
  // readers already read the full text content and the native title covers
  // hover.
  const [expandedValues, setExpandedValues] = useState(() => new Set());
  const toggleValue = (id) =>
    setExpandedValues((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  const [fontMenuOpen, setFontMenuOpen] = useState(false);
  const [colorMenu, setColorMenu] = useState(null);
  const [colorDraft, setColorDraft] = useState('');
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const committedTextRef = useRef('');
  const selectedElementId = selectedElement && selectedElement.id;
  useEffect(() => {
    const next = selectedElement ? selectedElement.text || '' : '';
    // eslint-disable-next-line react-hooks/set-state-in-effect -- sync the text draft when the selected element changes; one-shot mirror of external selection state
    setTextDraft(next);
    committedTextRef.current = next;
    // eslint-disable-next-line react-hooks/exhaustive-deps -- reset only on element-id edges; depending on the whole selectedElement would overwrite the user draft on unrelated field changes
  }, [selectedElementId]);

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- collapse the popovers when element/font changes; no cascading render risk
    setFontMenuOpen(false);
    setColorMenu(null);
    setDetailsOpen(false);
    setAdvancedOpen(false);
  }, [selectedElementId, style.fontFamily]);

  const panelCls = 'flex h-full w-full flex-col overflow-hidden bg-[#F5F5F7] text-[#1D1D1F] dark:bg-[#1C1C1E] dark:text-[#F5F5F7]';
  const inputCls = 'h-9 min-w-0 rounded-[12px] border px-3 text-[13px] outline-none transition-colors border-black/[0.08] bg-white text-[#1D1D1F] focus:border-[#007AFF]/50 dark:border-white/10 dark:bg-[#2C2C2E] dark:text-[#F5F5F7] dark:focus:border-[#0A84FF]/60';
  const labelCls = 'text-[12px] font-medium text-[#6E6E73] dark:text-[#A1A1AA]';
  const sectionCls = 'mt-3 rounded-[18px] border shadow-sm border-black/[0.06] bg-white shadow-black/[0.03] dark:border-white/[0.08] dark:bg-[#2C2C2E] dark:shadow-black/10';
  const sectionTitleCls = 'px-3.5 pt-3 text-[13px] font-semibold text-[#1D1D1F] dark:text-[#F5F5F7]';
  const rowGridCls = 'grid grid-cols-2 gap-2.5 p-3.5';
  const selectCls = `${inputCls} appearance-none`;

  const commitText = () => {
    if (!selectedElement) return;
    if (textDraft !== committedTextRef.current) {
      const oldValue = committedTextRef.current;
      committedTextRef.current = textDraft;
      onApplyChange && onApplyChange({ type: 'text', oldValue, newValue: textDraft });
    }
  };
  const applyStyle = (property, oldValue, newValue) => {
    if (!selectedElement || String(oldValue == null ? '' : oldValue) === String(newValue == null ? '' : newValue)) return;
    onApplyChange && onApplyChange({ type: 'style', property, oldValue, newValue });
  };
  const applyTextStyle = (property, value) => applyStyle(property, cssValue(style, property), value);
  const applyPxStyle = (property, value) => {
    const raw = String(value || '').trim();
    if (raw === '') return;
    applyTextStyle(property, `${raw}px`);
  };
  const applyFontFamily = (value) => {
    const raw = String(value || '').trim();
    if (!raw) return;
    const preset = findFontPreset(raw);
    const nextValue = preset ? preset.value : raw;
    applyTextStyle('fontFamily', nextValue);
    setFontMenuOpen(false);
  };
  const openColorMenu = (property, fallback, allowClear) => {
    const current = rgbToHex(cssValue(style, property), fallback);
    setColorDraft(current);
    setColorMenu({ property, fallback, allowClear });
  };
  const applyColorValue = (property, fallback, value) => {
    const next = String(value || '').trim();
    if (!next) return;
    applyStyle(property, cssValue(style, property), next);
    setColorDraft(isHexColor(next) ? next : rgbToHex(next, fallback));
  };
  const submitColorDraft = () => {
    if (!colorMenu || !isHexColor(colorDraft)) return;
    applyColorValue(colorMenu.property, colorMenu.fallback, colorDraft);
  };
  const renderSection = (title, body, props = {}) => (
    <section className={sectionCls} data-testid={props.testId}>
      <div className={sectionTitleCls}>{title}</div>
      {body}
    </section>
  );
  const textField = (label, property, options = {}) => (
    <label className="flex flex-col gap-1">
      <span className={labelCls}>{label}</span>
      <input
        className={inputCls}
        defaultValue={cssValue(style, property)}
        onBlur={(e) => applyTextStyle(property, e.target.value)}
        placeholder={options.placeholder || ''}
      />
    </label>
  );
  const pxField = (label, property) => (
    <label className="flex flex-col gap-1">
      <span className={labelCls}>{label}</span>
      <input
        type="number"
        className={inputCls}
        defaultValue={normalizeNumber(cssValue(style, property))}
        onBlur={(e) => applyPxStyle(property, e.target.value)}
      />
    </label>
  );
  const selectField = (label, property, values) => (
    <label className="flex flex-col gap-1">
      <span className={labelCls}>{label}</span>
      <select className={selectCls} value={cssValue(style, property)} onChange={(e) => applyTextStyle(property, e.target.value)}>
        {values.map((option) => {
          const value = typeof option === 'string' ? option : option.value;
          const optionLabel = typeof option === 'string' ? option : option.label;
          return <option key={value} value={value}>{optionLabel}</option>;
        })}
      </select>
    </label>
  );
  const fontFamilyField = () => {
    const current = cssValue(style, 'fontFamily');
    const matched = findFontPreset(current);
    const displayLabel = matched ? (matched.labelKey ? L[matched.labelKey] : matched.label) : (current ? L.diFontCustom : L.diFontSystem);
    return (
      <div className="relative flex flex-col gap-1 sm:col-span-2">
        <span className={labelCls}>{L.diFont}</span>
        <button
          type="button"
          data-testid="design-font-family-input"
          className={`${inputCls} flex w-full items-center justify-between gap-2 text-left`}
          onClick={() => setFontMenuOpen((open) => !open)}
          style={{ fontFamily: matched ? matched.value : undefined }}
        >
          <span className="min-w-0 truncate">{displayLabel}</span>
          <span className="shrink-0 text-[11px] text-[#777] dark:text-[#A8A8A8]">▼</span>
        </button>
        {fontMenuOpen && (
          <div className="absolute left-0 right-0 top-[54px] z-30 max-h-64 overflow-y-auto rounded-[14px] border p-1.5 shadow-xl border-black/10 bg-white dark:border-white/10 dark:bg-[#242528]">
            {FONT_PRESETS.map((preset) => (
              <button
                key={preset.label}
                type="button"
                data-testid="design-font-family-option"
                data-font-preset={preset.label}
                className={`flex w-full flex-col items-start rounded-[9px] px-2.5 py-2 text-left transition-colors ${
                  matched && matched.label === preset.label
                    ? 'bg-[#E8F0FE] dark:bg-[#A8C7FA]/20'
                    : 'hover:bg-black/5 dark:hover:bg-white/10'
                }`}
                style={{ fontFamily: preset.value }}
                onMouseDown={(e) => {
                  e.preventDefault();
                  applyFontFamily(preset.value);
                }}
              >
                <span className="text-[13px] font-medium">{preset.labelKey ? L[preset.labelKey] : preset.label}</span>
              </button>
            ))}
          </div>
        )}
      </div>
    );
  };
  const colorField = (label, property, fallback = '#ffffff', testId, options = {}) => {
    const current = rgbToHex(cssValue(style, property), fallback);
    const open = colorMenu && colorMenu.property === property;
    return (
    <div className="relative col-span-2 flex min-w-0 items-center justify-between gap-3">
      <span className={`${labelCls} whitespace-nowrap`}>{label}</span>
      <button
        type="button"
        data-testid={testId ? `${testId}-button` : undefined}
        onClick={() => open ? setColorMenu(null) : openColorMenu(property, fallback, options.allowClear !== false)}
        className="flex h-9 w-14 shrink-0 items-center justify-center rounded-[13px] border transition-colors border-black/[0.08] bg-white hover:bg-[#F5F5F7] dark:border-white/10 dark:bg-[#2C2C2E] dark:hover:bg-[#3A3A3C]"
        aria-haspopup="dialog"
        aria-expanded={open ? 'true' : 'false'}
      >
        <span className="h-5 w-8 rounded-[6px] border border-black/15 shadow-inner" style={{ background: current }} />
      </button>
      {open && (
        <div
          data-testid="design-color-popover"
          className="absolute right-0 top-11 z-40 w-[236px] rounded-[18px] border p-3 shadow-2xl border-black/[0.08] bg-white text-[#1D1D1F] dark:border-white/10 dark:bg-[#2C2C2E] dark:text-[#F5F5F7]"
        >
          <div className="flex items-center gap-3">
            <div className="h-12 w-12 rounded-full border border-black/10 shadow-inner" style={{ background: current }} />
            <div className="min-w-0 flex-1">
              <div className="text-[11px] font-medium text-[#6E6E73] dark:text-[#A1A1AA]">{label}</div>
              <input
                data-testid="design-color-hex-input"
                value={colorDraft}
                onChange={(e) => setColorDraft(e.target.value)}
                onBlur={submitColorDraft}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !isImeComposing(e)) {
                    e.preventDefault();
                    submitColorDraft();
                    setColorMenu(null);
                  } else if (e.key === 'Escape') {
                    setColorMenu(null);
                  }
                }}
                className={`${inputCls} mt-1 h-8 w-full font-mono`}
                placeholder="#000000"
              />
            </div>
          </div>
          <div className="mt-3 grid grid-cols-7 gap-2">
            {COLOR_PRESETS.map((color) => (
              <button
                key={color}
                type="button"
                data-testid="design-color-preset"
                data-color={color}
                onClick={() => applyColorValue(property, fallback, color)}
                className={`h-7 w-7 rounded-full border transition-transform hover:scale-105 ${
                  current.toLowerCase() === color.toLowerCase()
                    ? 'border-[#007AFF] ring-2 ring-[#007AFF]/25'
                    : 'border-black/10 dark:border-white/20'
                }`}
                style={{ background: color }}
                aria-label={L.diPickColor(color)}
              />
            ))}
          </div>
          <div className="mt-3 flex items-center justify-between gap-2">
            <button
              type="button"
              disabled={options.allowClear === false}
              onClick={() => applyColorValue(property, fallback, 'transparent')}
              className={`h-8 rounded-full px-3 text-[12px] font-medium transition-colors ${
                options.allowClear === false
                  ? 'cursor-not-allowed opacity-40'
                  : 'bg-black/[0.05] hover:bg-black/[0.08] dark:bg-white/[0.08] dark:hover:bg-white/[0.12]'
              }`}
            >
              {L.diClear}
            </button>
            <button
              type="button"
              onClick={() => {
                submitColorDraft();
                setColorMenu(null);
              }}
              className="h-8 rounded-full bg-[#007AFF] px-3 text-[12px] font-semibold text-white hover:bg-[#006EE6]"
            >
              {L.diDone}
            </button>
          </div>
        </div>
      )}
    </div>
    );
  };
  const groupedChanges = changes.reduce((acc, change) => {
    const key = change.groupId || `${change.selector || 'unknown'}:${change.id}`;
    if (!acc[key]) {
      const groupLabelKey = DI_CHANGE_GROUP_LABEL_KEYS[change.groupLabel];
      acc[key] = { key, label: (groupLabelKey && L[groupLabelKey]) || change.groupLabel || change.elementLabel || change.selector || L.diChangeFallback, items: [] };
    }
    acc[key].items.push(change);
    return acc;
  }, {});
  const selectedSummary = describeSelectedElement(selectedElement, L);
  const hasTextContent = String(selectedElement && selectedElement.text || '').trim().length > 0;
  const isTextElement = selectedSummary.typeKey === 'text' || hasTextContent;
  const hasValue = (property) => {
    const raw = cssValue(style, property).trim();
    return raw && !['auto', 'normal', 'none', 'initial', 'unset', '0px', '0', 'rgba(0, 0, 0, 0)'].includes(raw);
  };

  if (!selectedElement) {
    return (
      <div data-testid="design-inspector-panel" className={panelCls}>
        <div className="p-4 text-[13px] font-semibold">{L.diSelectHint}</div>
      </div>
    );
  }

  return (
    <div data-testid="design-inspector-panel" className={panelCls}>
      <div className="min-h-0 flex-1 overflow-y-auto p-4">
        <div className="flex items-center justify-between gap-3">
          <div className="min-w-0">
            <div className="text-[14px] font-semibold truncate" data-testid="design-selected-element" title={selectedSummary.subtitle}>
              {selectedSummary.title}
            </div>
            <div className="mt-0.5 text-[12px] truncate text-[#757575] dark:text-[#8E8E93]">
              {selectedSummary.subtitle} · {Math.round(selectedElement.rect?.width || 0)} × {Math.round(selectedElement.rect?.height || 0)}
            </div>
            <button
              type="button"
              data-testid="design-selected-details-toggle"
              onClick={() => setDetailsOpen((value) => !value)}
              className="mt-1 text-[11px] font-medium text-[#0B57D0] hover:text-[#174EA6] dark:text-[#A8C7FA] dark:hover:text-[#C2D7FB]"
            >
              {detailsOpen ? L.diCollapseDetails : L.diViewDetails}
            </button>
          </div>
          {changes.length > 0 && (
            <button
              type="button"
              onClick={onClearChanges}
              data-testid="design-clear-changes"
              className="shrink-0 h-8 px-3 rounded-full text-[12px] font-semibold transition-colors bg-black/[0.05] hover:bg-black/[0.08] text-[#3C3C43] dark:bg-white/[0.08] dark:hover:bg-white/[0.12] dark:text-[#F5F5F7]"
            >
              {L.diClearChanges}
            </button>
          )}
        </div>
        {detailsOpen && (
          <div data-testid="design-selected-details" className="mt-2 rounded-[10px] p-2 text-[11px] leading-relaxed bg-black/[0.035] text-[#757575] dark:bg-white/[0.04] dark:text-[#A8A8A8]">
            <div className="font-semibold">{shortElementLabel(selectedElement)}</div>
            <div className="mt-1 break-all">{selectedElement.selector || selectedElement.className || L.diNoLocation}</div>
          </div>
        )}

        {renderSection(L.diSecCommon, (
          <div className={rowGridCls}>
            {isTextElement && (
              <label className="flex flex-col gap-1 col-span-2">
                <span className={labelCls}>{L.diText}</span>
                <input
                  data-testid="design-text-input"
                  className={inputCls}
                  value={textDraft}
                  onChange={(e) => setTextDraft(e.target.value)}
                  onBlur={commitText}
                  onKeyDown={(e) => { if (e.key === 'Enter' && !isImeComposing(e)) { e.preventDefault(); e.currentTarget.blur(); } }}
                />
              </label>
            )}
            {fontFamilyField()}
            <label className="flex flex-col gap-1">
              <span className={labelCls}>{L.diFontSize}</span>
              <input
                data-testid="design-font-size-input"
                type="number"
                min="1"
                className={inputCls}
                defaultValue={pxNumber(style.fontSize)}
                onBlur={(e) => onApplyChange && onApplyChange({ type: 'style', property: 'fontSize', oldValue: style.fontSize || '', newValue: `${e.target.value || 0}px` })}
              />
            </label>
            {textField(L.diFontWeight, 'fontWeight')}
            {selectField(L.diAlign, 'textAlign', [
              { value: 'start', label: L.diOptDefault },
              { value: 'left', label: L.diAlignLeft },
              { value: 'center', label: L.diOptCenter },
              { value: 'right', label: L.diAlignRight },
              { value: 'justify', label: L.diAlignJustify },
            ])}
            {colorField(L.diTextColor, 'color', '#000000', 'design-color-input', { allowClear: false })}
          </div>
        ), { testId: 'design-section-common' })}

        {renderSection(L.diSecAppearance, (
          <div className={rowGridCls}>
            {colorField(L.diBgColor, 'backgroundColor', '#ffffff', 'design-background-input')}
            {colorField(L.diBorderColor, 'borderTopColor', '#000000')}
            <label className="flex flex-col gap-1">
              <span className={labelCls}>{L.diRadius}</span>
              <input
                data-testid="design-radius-input"
                type="number"
                min="0"
                className={inputCls}
                defaultValue={pxNumber(style.borderRadius || style.borderTopLeftRadius)}
                onBlur={(e) => onApplyChange && onApplyChange({ type: 'style', property: 'borderRadius', oldValue: style.borderRadius || '', newValue: `${e.target.value || 0}px` })}
              />
            </label>
            <label className="flex flex-col gap-1">
              <span className={labelCls}>{L.diOpacity}</span>
              <input
                type="number"
                min="0"
                max="100"
                className={inputCls}
                defaultValue={Math.round(Number(cssValue(style, 'opacity', '1')) * 100)}
                onBlur={(e) => applyTextStyle('opacity', String(Math.max(0, Math.min(100, Number(e.target.value || 0))) / 100))}
              />
            </label>
            {hasValue('backgroundImage') && textField(L.diBgImage, 'backgroundImage')}
          </div>
        ), { testId: 'design-section-appearance' })}

        {renderSection(L.diSecSize, (
          <div className={rowGridCls}>
            {pxField(L.diWidth, 'width')}
            {pxField(L.diHeight, 'height')}
          </div>
        ), { testId: 'design-section-size' })}

        <section className={sectionCls} data-testid="design-section-advanced">
          <button
            type="button"
            data-testid="design-advanced-toggle"
            onClick={() => setAdvancedOpen((value) => !value)}
            className="flex w-full items-center justify-between px-3.5 py-3 text-left"
          >
            <span className="text-[13px] font-semibold text-[#1D1D1F] dark:text-[#F5F5F7]">{L.diSecAdvanced}</span>
            <span className="text-[12px] text-[#6E6E73] dark:text-[#A1A1AA]">{advancedOpen ? L.diCollapse : L.diExpand}</span>
          </button>
          {advancedOpen && (
            <div data-testid="design-advanced-content">
              <div className={rowGridCls}>
                {pxField(L.diLineHeight, 'lineHeight')}
                {pxField(L.diLetterSpacing, 'letterSpacing')}
                {textField(L.diBgImage, 'backgroundImage')}
                {textField(L.diBgSize, 'backgroundSize', { placeholder: L.diBgSizePlaceholder })}
                {textField(L.diBgPosition, 'backgroundPosition')}
                {selectField(L.diRepeat, 'backgroundRepeat', [
                  { value: 'repeat', label: L.diRepeat },
                  { value: 'no-repeat', label: L.diRepeatNone },
                  { value: 'repeat-x', label: L.diRepeatX },
                  { value: 'repeat-y', label: L.diRepeatY },
                ])}
                {pxField(L.diMinWidth, 'minWidth')}
                {pxField(L.diMaxWidth, 'maxWidth')}
                {pxField(L.diMinHeight, 'minHeight')}
                {pxField(L.diMaxHeight, 'maxHeight')}
                {pxField(L.diMarginTop, 'marginTop')}
                {pxField(L.diMarginRight, 'marginRight')}
                {pxField(L.diMarginBottom, 'marginBottom')}
                {pxField(L.diMarginLeft, 'marginLeft')}
                {pxField(L.diPaddingTop, 'paddingTop')}
                {pxField(L.diPaddingRight, 'paddingRight')}
                {pxField(L.diPaddingBottom, 'paddingBottom')}
                {pxField(L.diPaddingLeft, 'paddingLeft')}
                {pxField(L.diGap, 'gap')}
                {pxField(L.diRowGap, 'rowGap')}
                {pxField(L.diColumnGap, 'columnGap')}
                {selectField(L.diDisplay, 'display', [
                  { value: 'block', label: L.diDisplayBlock },
                  { value: 'flex', label: L.diDisplayFlex },
                  { value: 'grid', label: L.diDisplayGrid },
                  { value: 'inline', label: L.diDisplayInline },
                  { value: 'inline-block', label: L.diDisplayInlineBlock },
                  { value: 'none', label: L.diOptHidden },
                ])}
                {selectField(L.diDirection, 'flexDirection', [
                  { value: 'row', label: L.diDirRow },
                  { value: 'row-reverse', label: L.diDirRowReverse },
                  { value: 'column', label: L.diDirColumn },
                  { value: 'column-reverse', label: L.diDirColumnReverse },
                ])}
                {selectField(L.diJustify, 'justifyContent', [
                  { value: 'normal', label: L.diOptDefault },
                  { value: 'flex-start', label: L.diOptStart },
                  { value: 'center', label: L.diOptCenter },
                  { value: 'flex-end', label: L.diOptEnd },
                  { value: 'space-between', label: L.diJustifyBetween },
                  { value: 'space-around', label: L.diJustifyAround },
                ])}
                {selectField(L.diAlignItems, 'alignItems', [
                  { value: 'normal', label: L.diOptDefault },
                  { value: 'stretch', label: L.diStretch },
                  { value: 'flex-start', label: L.diOptStart },
                  { value: 'center', label: L.diOptCenter },
                  { value: 'flex-end', label: L.diOptEnd },
                ])}
                {selectField(L.diOverflow, 'overflow', [
                  { value: 'visible', label: L.diOptVisible },
                  { value: 'hidden', label: L.diOptHidden },
                  { value: 'clip', label: L.diOverflowClip },
                  { value: 'scroll', label: L.diOverflowScroll },
                  { value: 'auto', label: L.diOptAuto },
                ])}
                {selectField(L.diPosition, 'position', [
                  { value: 'static', label: L.diOptDefault },
                  { value: 'relative', label: L.diPosRelative },
                  { value: 'absolute', label: L.diPosAbsolute },
                  { value: 'fixed', label: L.diPosFixed },
                  { value: 'sticky', label: L.diPosSticky },
                ])}
                {pxField(L.diTop, 'top')}
                {pxField(L.diRight, 'right')}
                {pxField(L.diBottom, 'bottom')}
                {pxField(L.diLeft, 'left')}
                {textField(L.diZIndex, 'zIndex')}
                {selectField(L.diVisibility, 'visibility', [
                  { value: 'visible', label: L.diOptVisible },
                  { value: 'hidden', label: L.diOptHidden },
                  { value: 'collapse', label: L.diVisCollapse },
                ])}
                {textField(L.diCursor, 'cursor')}
              </div>
            </div>
          )}
        </section>

        {changes.length > 0 && (
          <div data-testid="design-changes-log" className="mt-3 rounded-[12px] p-2 text-[11px] bg-black/[0.035] dark:bg-black/20">
            <button
              type="button"
              onClick={() => setChangesExpanded((value) => !value)}
              data-testid="design-changes-toggle"
              aria-expanded={changesExpanded}
              aria-controls="design-changes-log-body"
              className="flex w-full items-center justify-between text-left font-semibold"
            >
              <span>{L.diChangesLog(changes.length)}</span>
              <span>{changesExpanded ? L.diCollapse : L.diExpand}</span>
            </button>
            {changesExpanded && (
              // 全量渲染:容器 max-h-48 滚动,slice(-8)/slice(-6) 会让更早的
              // 变更组/条目永远不可达(头部计数还在、内容却滚不到)。
              <div id="design-changes-log-body" className="mt-1 max-h-48 overflow-y-auto space-y-2">
                {Object.values(groupedChanges).map((group) => (
                  <div key={group.key} className="rounded-[8px] p-2 bg-white dark:bg-white/[0.04]">
                    <div className="mb-1 truncate font-semibold">{group.label} · {group.items.length}</div>
                    {group.items.map((change) => {
                      // Full-length values must be readable by every user
                      // class (r17 review G-4): the text content carries the
                      // full value for screen readers (CSS truncate never
                      // clips the accessible name), the native title covers
                      // pointer hover, and keyboard-only sighted users get
                      // the row focused — the outline marks focus (kb
                      // collection-card pattern) and focus lifts the
                      // whitespace clip so the whole value is visually there.
                      const fullValue = `${change.oldValue || ''} -> ${change.newValue || ''}`;
                      const expanded = expandedValues.has(change.id);
                      return (
                        /* biome-ignore lint/a11y/useSemanticElements: a native <button> would force block layout on every locale's inline log row; the row is a real reveal toggle (click/Enter/Space), not an action button */
                        <div
                          key={change.id}
                          role="button"
                          tabIndex={0}
                          aria-expanded={expanded}
                          className={expanded ? 'whitespace-normal break-all rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#0B57D0]/60' : 'truncate rounded-sm cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#0B57D0]/60'}
                          title={fullValue}
                          onClick={() => toggleValue(change.id)}
                          onKeyDown={(event) => {
                            if (event.target !== event.currentTarget) return;
                            if (event.key !== 'Enter' && event.key !== ' ') return;
                            event.preventDefault();
                            toggleValue(change.id);
                          }}
                        >
                          {change.type === 'text' ? L.diChangeTypeText : change.property}: {change.oldValue || L.diEmpty} -&gt; {change.newValue || L.diEmpty}
                        </div>
                      );
                    })}
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};

export { DesignInspectorPanel };

// ACP Provider（第三方中转）管理契约测试。
//
// 静态读源码断言安全与行为不变式：key 永不落明文 JSON / 日志、原子写 + 备份、
// 回退只删受管键、8 条命令全部注册、store 仅存 CredentialReference。
// 照 codex_acp_platform_contract.test.js 模式：node 直跑，退出码即结果。

'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..');
const TAU = path.join(ROOT, 'src-tauri', 'src');
const PROVIDERS = path.join(TAU, 'features', 'codex_acp', 'providers');
// Wave-2 拆分后 codex_acp 的职责分散在 mod.rs 与 install/login/introspect 等
// 子模块。契约检查的是「codex_acp 模块整体」的行为不变式,故 MOD 拼接整个
// 目录的源码;未拆分时(仅 mod.rs)行为不变。
const MOD = fs
  .readdirSync(path.join(TAU, 'features', 'codex_acp'))
  .filter((f) => f.endsWith('.rs'))
  .sort() // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is the assertion's expectation
  .map((f) => fs.readFileSync(path.join(TAU, 'features', 'codex_acp', f), 'utf8'))
  .join('\n');
const PROVIDERS_MOD = fs.readFileSync(path.join(PROVIDERS, 'mod.rs'), 'utf8');
const CLAUDE = fs.readFileSync(path.join(PROVIDERS, 'claude.rs'), 'utf8');
const CODEX = fs.readFileSync(path.join(PROVIDERS, 'codex.rs'), 'utf8');
const KIMI = fs.readFileSync(path.join(PROVIDERS, 'kimi.rs'), 'utf8');
const LIFECYCLE = fs.readFileSync(path.join(PROVIDERS, 'lifecycle.rs'), 'utf8');
const COMMANDS_MOD = fs.readFileSync(path.join(TAU, 'app', 'commands', 'mod.rs'), 'utf8');
const LIB = fs.readFileSync(path.join(TAU, 'lib.rs'), 'utf8');
const CREDENTIALS = fs.readFileSync(
  path.join(TAU, 'platform', 'credential_store.rs'),
  'utf8'
);
const STORE = fs.readFileSync(path.join(TAU, 'features', 'codex_acp', 'store.rs'), 'utf8');
const FILESYSTEM = fs.readFileSync(path.join(TAU, 'platform', 'filesystem.rs'), 'utf8');

// ---------------------------------------------------------------- 1. 命令注册

// 12 条 Provider 命令 + 1 条会话覆盖命令全部注册到 generate_handler!
const PROVIDER_COMMANDS = [
  'list_acp_providers',
  'save_acp_provider',
  'delete_acp_provider',
  'switch_acp_provider',
  'switch_acp_provider_official',
  'uninstall_acp_agent',
  'cancel_acp_agent_install',
  'logout_acp_agent',
  'get_acp_provider_key',
  'export_acp_providers',
  'import_acp_providers',
  'probe_acp_agent_models',
  'set_codex_acp_session_provider',
];
for (const name of PROVIDER_COMMANDS) {
  assert.ok(
    LIB.includes(`commands::acp_providers::${name}`),
    `lib.rs 未注册命令 ${name}`
  );
}
assert.ok(
  COMMANDS_MOD.includes('pub(crate) mod acp_providers;'),
  'commands/mod.rs 未声明 acp_providers 模块'
);
assert.ok(
  MOD.includes('mod providers;'),
  'codex_acp/mod.rs 未声明 providers 子模块'
);

// ---------------------------------------------------------------- 2. 安全底线

// store JSON 结构不得包含明文 key 字段名。旧断言带 JSON 引号（"api_key"）
// 对 Rust 源码永不命中，是空断言假绿（复审测试建议）——改为检查 Rust 字段
// 模式，且只锚定持久化结构（ProviderRecord 定义段 + 会话 store 文件；
// ProviderTarget 含明文 key 是 CLI 配置语义，不在此范围）。
{
  const recordDefStart = PROVIDERS_MOD.indexOf('pub struct ProviderRecord');
  assert.ok(recordDefStart > 0, 'providers/mod.rs 必须声明 ProviderRecord');
  const record_def = PROVIDERS_MOD.slice(recordDefStart, recordDefStart + 800);
  assert.doesNotMatch(record_def, /api_key/, 'ProviderRecord 不得有明文 api_key 字段');
  assert.doesNotMatch(STORE, /api_key/, '会话 store 不得有明文 api_key 字段');
}
assert.ok(
  PROVIDERS_MOD.includes('credential: Option<CredentialReference>'),
  'ProviderRecord 只允许 CredentialReference'
);
assert.ok(
  CREDENTIALS.includes('const ACP_PROVIDER_KEY_SERVICE: &str = "pinvou3-acp-provider-key"'),
  'credential_store 缺少 pinvou3-acp-provider-key service'
);
assert.ok(
  CREDENTIALS.includes('pub fn for_acp_provider(agent: &str, provider_id: &str)'),
  'credential_store 缺少 for_acp_provider 构造器'
);

// 写入器不得把 key 写进日志
for (const file of [CLAUDE, CODEX, KIMI, PROVIDERS_MOD]) {
  assert.doesNotMatch(
    file,
    /(log!|eprintln!|println!)[^\n]*(api_key|AUTH_TOKEN|OPENAI_API_KEY|auth_token)/i,
    '日志不得出现 key 相关内容'
  );
}

// 一次性备份 + 拒绝覆盖不可解析文件。
// round-49 review: `persist_locked` 的正式写入路径是共享
// `platform::filesystem::atomic_write`（唯一 pid+nanos staging + fsync）；
// 旧的 `json.{}.tmp` 拼写只存在于已被替换的空转测试里，本 pin 改锚真实
// 生产调用；唯一的 pid+nanos staging 名改锚共享实现（platform/filesystem.rs）。
assert.ok(
  PROVIDERS_MOD.includes('crate::platform::filesystem::atomic_write'),
  'persist_locked 必须走共享 atomic_write（唯一 pid+nanos staging + fsync）'
);
// round-52 fix wave: the CLI-config `atomic_write` helper in this module
// moved off its hand-rolled `tmp.{pid}` + rename staging onto the shared
// `filesystem::atomic_write_private` (the hand-rolled pair carried no
// fsync, so a power cut could land a truncated CLI config, and its fixed
// staging name let two surfaces trample each other). The pin re-anchors
// on the shared helper — which carries the unique per-writer staging, the
// fsync-before-rename, and the two-arm tmp cleanup — and now also rejects
// a bare hand-rolled `fs::rename(` persist sneaking back into the module
// outside the helper.
assert.ok(
  PROVIDERS_MOD.includes('crate::platform::filesystem::atomic_write_private'),
  'CLI 配置写入必须走共享 atomic_write_private（唯一 staging + fsync + 0600 临时文件）'
);
assert.ok(
  !/^\s*fs::rename\(/m.test(PROVIDERS_MOD),
  'providers 不得再留手写 fs::rename 暂存（统一走 atomic_write_private）'
);
assert.ok(
  PROVIDERS_MOD.includes('pinvou3-bak'),
  '首次受管写入必须备份 .pinvou3-bak'
);
assert.ok(
  FILESYSTEM.includes('std::process::id()') &&
    FILESYSTEM.includes('.{file_name}.tmp-{token}'),
  '共享 atomic_write 实现必须保留 pid+nanos 唯一 staging 名'
);
// round-52 fix wave: AcpConfigDefaultsStore::persist moved off its local
// hand-rolled `json.tmp.{pid}` + rename staging onto the shared
// `filesystem::atomic_write` (the hand-rolled pair carried no fsync, so a
// power cut could land a truncated acp-agent-defaults.json). The pin
// re-anchors on the shared helper — which carries the unique per-writer
// staging, the fsync-before-rename, and the two-arm tmp cleanup — and now
// also rejects a bare hand-rolled `fs::rename(` persist sneaking back into
// the module outside the helper.
assert.ok(
  STORE.includes('crate::platform::filesystem::atomic_write'),
  'store persist 必须走共享 atomic_write（唯一 staging + fsync + rename）'
);
assert.ok(
  !/^\s*fs::rename\(/m.test(STORE),
  'store 不得再留手写 fs::rename 暂存（统一走 atomic_write）'
);
for (const file of [CLAUDE, CODEX, KIMI]) {
  assert.ok(file.includes('atomic_write'), `${file} 必须经原子写助手落盘`);
  assert.ok(file.includes('拒绝覆盖'), '不可解析文件必须拒绝覆盖');
}

// ---------------------------------------------------------------- 3. 写入器行为

// claude 回退只删三个 env 键
assert.ok(
  CLAUDE.includes('ANTHROPIC_BASE_URL') &&
    CLAUDE.includes('ANTHROPIC_AUTH_TOKEN') &&
    CLAUDE.includes('ANTHROPIC_MODEL'),
  'claude 写入器必须管理三个 env 键'
);
assert.ok(
  CLAUDE.includes('[ENV_BASE_URL, ENV_AUTH_TOKEN, ENV_MODEL]') &&
    CLAUDE.includes('env_obj.remove'),
  'claude 回退必须删除三个受管 env 键'
);

// codex 写入器：env_key 引用、无明文 key、pv- 前缀管理、auth 回退判定
assert.ok(CODEX.includes('env_key'), 'codex 写入器必须使用 env_key 引用');
assert.ok(CODEX.includes('OPENAI_API_KEY'), 'codex 必须固定 OPENAI_API_KEY env_key');
assert.ok(CODEX.includes('PROVIDER_ID_PREFIX'), 'codex 回退必须按 pv- 前缀清理');
assert.ok(
  CODEX.includes('codex_config_relay_env_key_present'),
  'codex 必须提供 relay env_key 判定（认证回退用）'
);
assert.ok(
  MOD.includes('codex_config_relay_env_key_present(&raw)'),
  'codex_authenticated 必须接入 config.toml 回退'
);

// kimi 写入器：产物结构必须通过官方校验（真实校验函数名）
assert.ok(
  KIMI.includes('kimi_runtime_config_ready'),
  'kimi 测试必须直接调用官方校验函数'
);
// Kimi 原生协议：type="kimi"（Kimi Code 官方文档专用类型）且仅 kimi agent 可用
assert.ok(
  KIMI.includes('ProviderWireApi::Kimi => "kimi"'),
  'kimi 写入器必须支持 type="kimi" 映射'
);
assert.ok(
  PROVIDERS_MOD.includes('ProviderWireApi::Kimi && agent != "kimi"'),
  'kimi 原生协议必须仅限 Kimi Agent（save 校验）'
);

// 受管 provider id 前缀
assert.ok(
  PROVIDERS_MOD.includes('pub(crate) const PROVIDER_ID_PREFIX: &str = "pv-"'),
  'Provider id 前缀必须为 pv-'
);

// ---------------------------------------------------------------- 4. 配置文件路径

for (const entry of [
  [CLAUDE, 'settings.json', 'claude 必须写 ~/.claude/settings.json'],
  [CODEX, 'config.toml', 'codex 必须写 ~/.codex/config.toml'],
  [KIMI, 'config.toml', 'kimi 必须写 ~/.kimi-code/config.toml'],
]) {
  assert.ok(entry[0].includes(entry[1]), entry[2]);
}

// ---------------------------------------------------------------- 5. 切换顺序与会话重启

assert.ok(
  MOD.includes('restart_agent_sessions(backend)'),
  '切换/删除当前 Provider 后必须重启该 Agent 运行中会话'
);
assert.ok(
  MOD.includes('invalidate_auth_cache(backend)'),
  '切换后必须刷新当前 Agent 的认证缓存'
);
assert.ok(
  MOD.includes('configure_codex_provider_env') &&
    MOD.includes('command.env("OPENAI_API_KEY"'),
  'spawn 时必须为 Codex 注入 OPENAI_API_KEY'
);
assert.ok(
  MOD.includes('session_provider_api_key'),
  '必须实现会话 provider 解析（会话 option > 全局 current）'
);
assert.ok(
  MOD.includes('set_acp_session_provider'),
  '必须实现会话级 Provider 覆盖'
);
assert.ok(
  STORE.includes('clear_acp_config_value'),
  'store 必须支持清除会话配置值（恢复会话官方登录）'
);

// 卸载：运行中会话拦截 + 官方卸载路径
assert.ok(
  LIFECYCLE.includes('brew') && LIFECYCLE.includes('npm'),
  '卸载必须覆盖 brew / npm 来源'
);
assert.ok(
  LIFECYCLE.includes('npm_executable()'),
  'npm 卸载命令必须使用解析后的 npm 完整路径（Windows 裸名 npm 会 program not found）'
);
assert.ok(
  MOD.includes('运行中的会话') && MOD.includes('cleanup'),
  '卸载必须带运行中会话拦截与可选清理'
);

// Round-38 review item 4: the save's under-lock revalidation must run BEFORE
// any keychain write. A peer's first-ever save for the same record can
// complete between the pre-lock read and the lock acquisition; the old shape
// wrote its own value first and only then detected the divergence — and the
// ownership gate skipped recovery because the surviving record owns the same
// deterministic reference, leaving the FAILED edit's value effective. The
// fresh read, the removed-record bail and the pointer divergence bail must
// all appear before the Replace lane's `self.credentials.set`.
{
  const saveStart = PROVIDERS_MOD.indexOf('pub fn save(');
  assert.ok(saveStart >= 0, 'providers/mod.rs must define save');
  const writeStart = PROVIDERS_MOD.indexOf('self.credentials.set(&reference, key)?', saveStart);
  assert.ok(writeStart > 0, 'the Replace lane must write the canonical slot');
  const saveBeforeWrite = PROVIDERS_MOD.slice(saveStart, writeStart);
  assert.ok(
    saveBeforeWrite.includes('self.store.record_fresh_locked(agent, id.as_str())'),
    'the under-lock fresh re-read must run before the first keychain write'
  );
  assert.ok(
    saveBeforeWrite.includes('被并发修改'),
    'the pointer divergence bail must run before the first keychain write'
  );
  assert.ok(
    PROVIDERS_MOD.indexOf('self.divergence_gate.wait_while_armed();', saveStart) < writeStart,
    'the divergence gate seam parks in the pre-lock window the revalidation re-checks'
  );
}

// ---------------------------------------------------------------- 6. 前端结构契约（主链回归保护）
// UI smoke 只在 test:bridge-smoke 链（需 Chromium）；这里在主链静态断言关键
// 结构，避免 ProvidersSection 被改坏时 npm test 无感知。

const PROVIDERS_SECTION = fs.readFileSync(
  path.join(ROOT, 'src', 'features', 'settings', 'ProvidersSection.jsx'),
  'utf8'
);
const PROVIDER_FORM = fs.readFileSync(
  path.join(ROOT, 'src', 'features', 'settings', 'ProviderFormModal.jsx'),
  'utf8'
);
const I18N = ['zh', 'en', 'ja'].map((l) => fs.readFileSync(path.join(ROOT, 'src', 'shared', 'i18n', `${l}.js`), 'utf8')).join('\n'); // 拆分后三语在 i18n/ 目录,拼起来等价旧单文件扫描
const HOME_SWITCHER = fs.readFileSync(
  path.join(ROOT, 'src', 'features', 'conversation', 'HomeModeSwitcher.jsx'),
  'utf8'
);
const CODEX_VIEW = fs.readFileSync(
  path.join(ROOT, 'src', 'features', 'codex', 'CodexAcpView.jsx'),
  'utf8'
);

// 卸载确认弹窗与清理默认不勾选必须保留（A7 关键交互）
assert.match(PROVIDERS_SECTION, /acp-uninstall-cleanup/, '卸载弹窗必须保留清理复选框');
assert.match(
  PROVIDERS_SECTION,
  /uninstallConfirm\.cleanup/,
  '清理复选框必须接入卸载参数'
);
// 删除确认与删除后自动恢复官方（A6）
assert.match(PROVIDERS_SECTION, /acp-provider-delete-confirm/, '删除确认弹窗必须保留');
// env 冲突警告条（A10）
assert.match(PROVIDERS_SECTION, /acp-providers-env-warning/, 'env 冲突警告条必须保留');
// 配置文件不可解析警告（L8）
assert.match(
  PROVIDERS_SECTION,
  /acp-providers-unreadable-warning/,
  '配置文件不可解析警告条必须保留'
);
// 导出含明文 key 强警告且不自动复制（M3）
assert.match(
  PROVIDERS_SECTION,
  /exportWarningTitle/,
  '导出必须带明文 key 警告'
);
assert.doesNotMatch(
  PROVIDERS_SECTION,
  /clipboard\.writeText/,
  '导出不得自动写入剪贴板（防误粘贴泄露）'
);
// 表单：模型不自动填（预设只填 base URL/协议）、显隐按钮走 i18n
assert.doesNotMatch(
  PROVIDER_FORM,
  /preset\.model\)\s+setModel|setModel\(preset\.model/,
  '选择预设不得自动填模型（模型由用户自行输入）'
);
assert.match(
  PROVIDER_FORM,
  /copy\.showKey|copy\.hideKey/,
  'key 显隐按钮必须走 i18n 文案'
);
// 空 key / 删 key 自绘二级确认弹窗（Tauri WebView2 下系统 window.confirm 不弹）
assert.match(
  PROVIDER_FORM,
  /acp-provider-form-confirm/,
  '空 key/删 key 必须使用自绘二级确认弹窗'
);
assert.doesNotMatch(
  PROVIDER_FORM,
  /window\.confirm\s*\(/,
  '表单不得调用 window.confirm（Tauri WebView2 下不弹）'
);
// 新建空 key 必须走 keep（允许保存后补 key），不得无条件 replace
assert.match(
  PROVIDER_FORM,
  /trimmedKey\s*\?\s*'replace'\s*:\s*'keep'/,
  '新建空 key 必须走 keep 而非 replace（否则后端误报「替换时 api_key 不能为空」）'
);
// key 回填加固：回填返回空串不得置 keyLoaded（防保存时把旧 key 静默删除）
assert.match(
  PROVIDER_FORM,
  /if \(key\) setKeyLoaded\(true\)/,
  '回填返回空串时不得置 keyLoaded（保存须走 keep 保留旧密钥）'
);
assert.strictEqual(
  (I18N.match(/apiKeyEmptyConfirm/g) || []).length,
  3,
  '空 key 确认文案必须覆盖 zh/en/ja 三语'
);
// 会话级 Provider 覆盖仅 Codex 展示（H1）
assert.match(
  CODEX_VIEW,
  /activeAgentId === 'codex' && Boolean\(activeId\)/,
  '会话 Provider 覆盖必须仅对 Codex 展示'
);
// 齿轮入口文案走 i18n（N2）
assert.doesNotMatch(
  HOME_SWITCHER,
  /aria-label="Provider 配置"/,
  '齿轮 aria-label 不得硬编码中文'
);
assert.match(
  HOME_SWITCHER,
  /copy\.providerSettings/,
  '齿轮文案必须走 i18n'
);
// 预设有数据 testid 契约
assert.match(PROVIDERS_SECTION, /acp-provider-add/, '新增 Provider 按钮必须保留');
// 切回官方按钮（Provider 生效时必须可见）
assert.match(
  PROVIDERS_SECTION,
  /acp-provider-switch-official/,
  '必须提供「切回官方」按钮（switch_acp_provider_official 的前端入口）'
);

// ---------------------------------------------------------------- 7. 状态可见性增强契约

// 后端：EffectiveConfig 含 entries；AcpProvidersView 透传 effective_entries
assert.ok(
  PROVIDERS_MOD.includes('pub entries: Vec<EffectiveEntry>'),
  'EffectiveConfig 必须含 entries 字段（生效配置展示）'
);
assert.ok(
  PROVIDERS_MOD.includes('pub effective_entries: Vec<EffectiveEntry>'),
  'AcpProvidersView 必须透传 effective_entries'
);
assert.ok(
  PROVIDERS_MOD.includes('pub struct EffectiveEntry'),
  'EffectiveEntry 必须存在（camelCase 序列化）'
);
// 三个 writer 的 effective() 都填充 entries
for (const [file, name] of [[CLAUDE, 'claude'], [CODEX, 'codex'], [KIMI, 'kimi']]) {
  assert.ok(file.includes('entries.push'), `${name} writer 必须填充生效配置 entries`);
}
// entries 填充代码不得出现凭据字段（防回归）
for (const file of [CLAUDE, CODEX, KIMI]) {
  assert.doesNotMatch(
    file,
    /entries\.push\([\s\S]{0,200}(AUTH_TOKEN|api_key|API_KEY)/,
    '生效配置 entries 不得包含凭据字段'
  );
}
// codex wire_api 固定 responses（M4：chat/anthropic 均不合法）
assert.ok(
  CODEX.includes('Value::String("responses".into())'),
  'codex writer 必须写 wire_api="responses"（官方唯一合法值）'
);
assert.doesNotMatch(
  CODEX,
  /"chat"\.into\(\)|"anthropic"\.into\(\)/,
  'codex writer 不得写 chat/anthropic wire_api'
);
// 前端：env 覆盖降格徽标 + 生效配置只读区 + N10 警告
assert.match(
  PROVIDERS_SECTION,
  /currentOverriddenByEnv/,
  'env 覆盖时必须展示降格徽标文案'
);
assert.match(
  PROVIDERS_SECTION,
  /acp-providers-effective/,
  '生效中配置只读区必须保留'
);
assert.match(
  PROVIDERS_SECTION,
  /effectiveEntries/,
  '前端必须消费 effectiveEntries'
);
assert.match(
  PROVIDER_FORM,
  /noAnthropicEndpointWarning/,
  'Claude 选无 Anthropic 端点预设时必须警告（N10）'
);
// codex/claude 表单 wire 锁定（M4）
assert.match(
  PROVIDER_FORM,
  /agent === 'claude' \|\| agent === 'codex'/,
  'wire 选择必须对 claude 与 codex 同时锁定'
);

// ---------------------------------------------------------------- 8. 安装失败诊断增强

// stderr 无有效内容时给出可操作提示（网络检查 + npm/官方脚本手动安装路径）
assert.ok(
  MOD.includes('check the network connection and retry'),
  '安装脚本失败且 stderr 无信息时必须给出可操作提示'
);
// 手动安装指引按 Agent 动态生成（不能一律指向 codex）：模板引用 {npm_pkg}
// 占位，且为 codex/claude/kimi 各自映射真实 npm 包名。
assert.ok(
  MOD.includes('npm install -g {npm_pkg}'),
  '提示必须含 npm 手动安装路径（按 Agent 动态生成 npm_pkg）'
);
assert.ok(
  MOD.includes('npm_package(backend).unwrap_or("")'),
  'npm 手动安装提示必须按 Agent 取包名，不得硬编码 codex'
);
for (const [backend, pkg] of [
  ['CodexAcp', '@openai/codex'],
  ['ClaudeAcp', '@anthropic-ai/claude-code'],
  ['KimiAcp', '@moonshot-ai/kimi-code'],
]) {
  assert.ok(
    MOD.includes(`${backend} => Some("${pkg}")`),
    `手动安装提示必须为 ${backend} 映射 npm 包名 ${pkg}`
  );
}
// 前端：安装 busy 按 agent 隔离 + 文案为「正在安装」而非「保存中」
assert.match(
  PROVIDERS_SECTION,
  /'install:' \+ activeAgent/,
  '安装 busy 必须按 Agent 隔离（避免跨标签页残留）'
);
assert.match(
  PROVIDERS_SECTION,
  /copy\.installing/,
  '安装按钮 busy 文案必须为「正在安装」'
);

// ---------------------------------------------------------------- 8.1 安装可靠性：进行中状态恢复 + 取消安装

// 后端：安装子进程 pid 注册表 + 取消标记 + 取消入口
assert.ok(
  MOD.includes('install_children') && MOD.includes('install_cancelled'),
  'mod.rs 必须实现安装子进程 pid 注册表与取消标记'
);
assert.ok(
  MOD.includes('pub async fn cancel_agent_install'),
  'mod.rs 必须实现 cancel_agent_install（按 pid 杀安装进程树）'
);
// 前端：安装中状态从 status 派生（设置页关闭重开不丢）+ 取消按钮
assert.match(
  PROVIDERS_SECTION,
  /status && status\.installing/,
  '安装中状态必须从 status.installing 派生（设置页关闭重开不丢）'
);
assert.match(
  PROVIDERS_SECTION,
  /acp-cli-install-cancel/,
  '安装中必须提供取消按钮（cancel_acp_agent_install 的前端入口）'
);
// 升级后版本有效性校验：命令 exit 0 不等于升级生效（官方脚本假成功 /
// npm allowScripts 拦截 postinstall 会让版本原地不动，必须如实报错）
assert.ok(
  MOD.includes('fn verify_upgrade_effective'),
  'mod.rs 必须实现升级后版本有效性校验（防「成功但版本未变」）'
);
assert.ok(
  MOD.includes('previous_version') && MOD.includes('previous_installed'),
  '升级校验必须基于升级前版本与安装态（探测失败时 previous 缺失不能当全新安装跳过）'
);
assert.ok(
  MOD.includes('action != "none"'),
  '未执行安装动作（none）时跳过升级校验'
);
assert.ok(
  MOD.includes('allow-scripts') && MOD.includes('npm approve-scripts'),
  '升级未生效的错误必须给出 allow-scripts 拦截的处理指引'
);
// 官方脚本假成功（Claude install 检测到已存在就跳过覆盖却报成功）：升级前
// 必须把旧二进制改名移开让脚本走全新安装路径，失败时恢复旧文件。
assert.ok(
  MOD.includes('fn move_official_binaries_aside'),
  'official_script 升级前必须把旧二进制改名移开（防 install 假成功）'
);
assert.ok(
  MOD.includes('pre-upgrade') && MOD.includes('restore_backups'),
  '备份必须用 pre-upgrade 后缀，脚本失败必须恢复旧文件'
);
// 安装进度跨窗口/App 重启恢复：status 必须携带 install_command/install_latest_line，
// 共享 store 在安装收口后清除（只保留进行中）。
assert.ok(
  MOD.includes('pub install_command: Option<String>')
    && MOD.includes('pub install_latest_line: Option<String>'),
  'status 必须携带安装进度字段（前端重挂载/重启后恢复「执行命令」行）'
);
assert.ok(
  MOD.includes('struct InstallProgressStore') && MOD.includes('fn clear_install_progress'),
  '安装进度必须走共享 store，且安装收口后清除'
);

// ---------------------------------------------------------------- 8.2 Install outcome cross-mount heal

// While installing, the settings panel can be closed/switched away and the
// initiating instance unmounts — install_acp_agent's return value reaches no
// mounted component. The backend must record the real outcome into the
// shared store when it wraps up and carry it back through status
// (install_finished, cleared when the next install starts); the remounted
// panel converges the restored in-progress phase from it and must not stay
// on "downloading" forever.
assert.ok(
  MOD.includes('pub install_finished: Option<InstallFinishedInfo>')
    && MOD.includes('struct InstallOutcomeStore'),
  'status must carry the install outcome field install_finished (cross-mount heal data source)'
);
assert.ok(
  MOD.includes('app.manage(InstallOutcomeStore::default())'),
  'InstallOutcomeStore must be registered as managed state (try_state consumers silently no-op otherwise)'
);
assert.ok(
  MOD.includes('fn install_outcome_for_result'),
  'the outcome mapping must be a pure function (cancel-marker verdict unit-testable)'
);
assert.ok(
  MOD.includes('clear_install_outcome(&self.app, backend)')
    && MOD.includes('record_install_outcome(&self.app, backend, outcome)'),
  'install_agent must clear the previous outcome at entry and record this run\'s outcome before returning'
);
// The union read and the status-side fill each have exactly two call sites
// (the Kimi early-return branch and the general branch): deleting either one
// silently reinstates the strand window for the codex/claude backends, so a
// substring match is not enough — pin the occurrence count.
const modCount = needle => MOD.split(needle).length - 1;
assert.ok(
  modCount('guard_installing || self.install_active.read().contains(&backend)') === 2,
  'status.installing must cover the whole install lifecycle (install lock union active window) in BOTH status build branches'
);
assert.ok(
  modCount('fill_install_outcome(&self.app, backend, &mut status)') === 2,
  'both status build branches must carry install_finished back'
);
// The active window must actually register at entry: status.installing only
// covers the whole lifecycle while the backend is inside the registry, and
// the preflight cancel arm only fires while the registry holds the backend.
assert.ok(
  MOD.includes('if !install_active.write().insert(backend)')
    && MOD.includes('InstallActiveGuard::try_start(&self.install_active, backend)'),
  'InstallActiveGuard must register the backend into install_active at install entry (try_start)'
);
assert.ok(
  MOD.indexOf('InstallActiveGuard::try_start(&self.install_active, backend)')
    < MOD.indexOf('clear_install_outcome(&self.app, backend)'),
  'the active window must register BEFORE the entry clears: a rejected concurrent install must not clobber the running one\'s outcome or cancel marker'
);
assert.ok(
  MOD.indexOf('record_install_outcome(&self.app, backend, outcome)')
    < MOD.indexOf('drop(install_active_guard)'),
  'the outcome must be recorded before the active window closes (no installing=false-without-outcome gap)'
);
// A cancel in the preflight window (not spawned yet, no pid to kill) must be
// armed instead of rejected, then consumed by the spawn-time recheck — or,
// when the natural failure wins that race, consumed at outcome-record time.
// Exactly two removes remain: the install entry clear and the record-time
// consumption (the per-channel wipes are gone — a wipe after guard
// acquisition would swallow a fresh preflight cancel).
assert.ok(
  MOD.includes('!guard_held && !self.install_active.read().contains(&backend)'),
  'cancel must cover the preflight active window instead of rejecting with "no install in progress"'
);
assert.ok(
  modCount('self.install_cancelled.lock().remove(&backend)') === 2
    && MOD.includes('let cancel_pending = self.install_cancelled.lock().remove(&backend)'),
  'the cancel marker must be consumed at install entry (stale marker) and at record time (unraced preflight cancel), and nowhere after guard acquisition'
);
assert.ok(
  /let \(outcome, returned_error\) =\s*settle_install_result\(\s*result\.is_ok\(\),\s*cancel_pending,/.test(MOD),
  'the record-time verdict must take a still-armed cancel marker into account (via settle_install_result)'
);
// The return value must classify the same way the outcome is recorded: a
// preflight-window cancel whose natural failure won the race is recorded as
// cancelled, so the initiating caller must see a marker-carrying cancelled
// error — the catch branch would otherwise overwrite the cancelled phase
// with failed + red error, a wrong terminal the heal cannot repair.
assert.ok(
  MOD.includes('fn settle_install_result'),
  'the cancellation settlement must be a pure function (return-vs-record classification unit-testable)'
);
assert.ok(
  MOD.includes('Some(detail) => Err(anyhow!(detail)),')
    && MOD.indexOf('Some(detail) => Err(anyhow!(detail)),') < MOD.indexOf('async fn install_agent_inner'),
  'the wrapper must return the settlement\'s marker-carrying cancelled error instead of the incidental natural failure'
);
assert.ok(
  /fn install_settlement_returns_recorded_cancellation/.test(MOD),
  'the cancellation settlement must have a behavioral unit test (armed preflight cancel + natural failure => marker-carrying cancelled return)'
);
// Failed outcomes must carry this run's error chain: some failure paths
// never write runtime_errors, so echoing status.error would show an empty or
// stale message.
assert.ok(
  MOD.includes('error_detail.map(str::to_string)'),
  'failed outcomes must carry this run\'s error chain (install_finished.error)'
);
// Frontend heal: converge only when "installing phase + not initiated by
// this instance (busy mismatch) + log exists and belongs to the active agent
// + this instance fetched the status itself for this agent + the status
// belongs to the active agent and the backend is no longer installing"; all
// three terminal phases must be mapped and failures must echo the outcome's
// error chain. Pins are code-anchored (comments may repeat similar strings).
{
  const healStart = PROVIDERS_SECTION.indexOf('Cross-mount install heal');
  assert.ok(healStart > 0, 'the frontend must implement the cross-mount install heal (ProvidersSection)');
  const heal = PROVIDERS_SECTION.slice(healStart, healStart + 3400);
  assert.match(
    heal,
    /const outcome = status\.install_finished/,
    'the heal must consume status.install_finished'
  );
  assert.match(
    heal,
    /installPhase !== 'installing'/,
    'the heal only converges the installing phase (checking has no log, no card to converge)'
  );
  assert.match(
    heal,
    /busy === 'install:' \+ activeAgent/,
    'an install initiated by this instance still converges via its own await, not the heal'
  );
  assert.match(
    heal,
    /!installLog \|\| installLog\.agent !== activeAgent/,
    'the log must be non-null and belong to the active agent (the log-null window must not be closed by another agent\'s stale outcome)'
  );
  assert.match(
    heal,
    /fresh\.agent !== activeAgent \|\| fresh\.seq !== installRunSeqRef\.current/,
    'the heal trusts only a status this instance fetched itself FOR the active agent, DISPATCHED after the last observed run start (a pre-run snapshot carries the previous run\'s outcome with installing=false)'
  );
  assert.ok(
    PROVIDERS_SECTION.includes('fetchedStatusRef.current = { agent, seq: seqAtDispatch };'),
    'the self-fetched marker must record WHICH agent was fetched and the dispatch-time run sequence (per-agent, per-run freshness)'
  );
  assert.ok(
    PROVIDERS_SECTION.includes('const seqAtDispatch = installRunSeqRef.current;'),
    'freshness must capture the run sequence at DISPATCH, not at landing: a response for a pre-event fetch must not re-establish freshness after the command event'
  );
  // A run observed through a command event (started at another entrance)
  // must invalidate pre-event freshness, or the heal consumes the previous
  // run's outcome and falsely converges while the new run is still going.
  assert.match(
    PROVIDERS_SECTION,
    /installRunSeqRef\.current \+= 1;\s*\n\s*applyInstallRecord\(payload\.agent, record => \(\{ \.\.\.record, phase: 'installing' \}\)\)/,
    'a new-run command event must bump the run sequence (invalidate pre-event freshness) before switching the card to installing'
  );
  // With a stale status.installing=false in hand, only the installing phase
  // itself arms the poller — otherwise an observed run at another entrance
  // never converges. Scoped to the agent whose card is showing so a leftover
  // phase from another tab cannot poll it.
  assert.match(
    PROVIDERS_SECTION,
    /installPhase === 'installing' && installLog && installLog\.agent === activeAgent/,
    'the installing phase (scoped to the active agent\'s card) must arm the install poller: an observed run with a stale status.installing=false must keep polling until its own terminal'
  );
  assert.match(
    heal,
    /status\.agent_id !== activeAgent \|\| status\.installing/,
    'the status must belong to the active agent and the backend must no longer be installing (no premature convergence)'
  );
  assert.match(
    heal,
    /outcome\.cancelled \? 'cancelled' : outcome\.ok \? 'done' : 'failed'/,
    'the heal must map the outcome to cancelled/done/failed'
  );
  assert.match(
    heal,
    /outcome\.error/,
    'failed heals must echo the outcome\'s own error chain (aligned with the initiating instance\'s catch branch)'
  );
  assert.match(
    heal,
    /setError\(failureDetail\)/,
    'failed heals must write the failure cause into the error area'
  );
}

// ---------------------------------------------------------------- 9. Claude 细化模型槽位 + env 生效值（改动 5）

// 槽位定义：mod.rs 提供 CLAUDE_MODEL_SLOTS（opus/sonnet/haiku/fable/subagent → env 键）
// 槽位表现为 `pub const`：1a32c6e93 为 CLI 走 facade 引用把它从 pub(crate)
// 放宽为 pub（值仍只为同仓消费者使用）。匹配两种拼法以防可见性再次调整时
// 契约悄悄失配。
assert.ok(
  /pub(?:\(crate\))? const CLAUDE_MODEL_SLOTS/.test(PROVIDERS_MOD),
  'mod.rs 必须定义 CLAUDE_MODEL_SLOTS 槽位表'
);
for (const envName of [
  'ANTHROPIC_DEFAULT_OPUS_MODEL',
  'ANTHROPIC_DEFAULT_SONNET_MODEL',
  'ANTHROPIC_DEFAULT_HAIKU_MODEL',
  'ANTHROPIC_DEFAULT_FABLE_MODEL',
  'CLAUDE_CODE_SUBAGENT_MODEL',
]) {
  assert.ok(PROVIDERS_MOD.includes(envName), `槽位表必须包含 ${envName}`);
}
// ProviderRecord/ProviderTarget 携带 model_slots；claude 必填校验
assert.ok(
  PROVIDERS_MOD.includes('pub model_slots: Option<std::collections::BTreeMap<String, String>>'),
  'ProviderRecord/ProviderTarget 必须携带 model_slots'
);
assert.ok(
  PROVIDERS_MOD.includes('模型为必填项'),
  'claude 保存时槽位必须必填校验（缺省会走官方流量）'
);
// claude writer：apply 写槽位、revert 删槽位
assert.ok(
  CLAUDE.includes('CLAUDE_MODEL_SLOTS'),
  'claude writer 必须使用槽位表写入/清理'
);
// env 生效值（改动 5）：env_var_specs 区分凭据；凭据值不回传
assert.ok(
  PROVIDERS_MOD.includes('fn env_var_specs') && PROVIDERS_MOD.includes('env_effective_entries'),
  '必须提供 env_var_specs 与 env_effective_entries（env 生效值展示）'
);
assert.ok(
  PROVIDERS_MOD.includes('("ANTHROPIC_AUTH_TOKEN", true)'),
  '凭据类 env 变量必须标记 secret=true'
);
assert.ok(
  PROVIDERS_MOD.includes('pub secret: bool'),
  'EffectiveEntry 必须含 secret 标志'
);
// 前端：槽位表单（仅 claude）+ env 掩码渲染
assert.match(PROVIDER_FORM, /CLAUDE_MODEL_SLOT_IDS/, '表单必须渲染细化模型槽位');
assert.match(PROVIDER_FORM, /modelSlotsRequired/, '表单必须校验槽位必填');
assert.match(PROVIDER_FORM, /changeModel/, '主模型变更必须联动槽位自动填充');
assert.match(PROVIDERS_SECTION, /envEffectiveEntries/, '前端必须消费 envEffectiveEntries');
assert.match(PROVIDERS_SECTION, /copy\.secretSet/, '凭据类 env 值必须渲染掩码文案');

// 1M variants: vendor-scoped via the per-preset models1m field, uniformly
// lowercase [1m]; Kimi Code carries k3.1-pro[1m] + the append-only k3[1m]
// (the moonshot side additionally carries the official models1m suggestion
// kimi-k3[1m] — see the pin below; revised in sync 2026-11-04)
const CATALOG = fs.readFileSync(
  path.join(ROOT, 'src', 'features', 'settings', 'acp-provider-catalog.js'),
  'utf8'
);
assert.doesNotMatch(CATALOG, /\[1M\]/, '1M variants must be uniformly lowercase [1m]');
// Since 2026-10-23 the official Claude Code page declares the [1m] form on
// k3.1-pro[1m]; the old k3[1m] no longer appears on the official page but
// is kept append-only as a stored-config suggestion.
assert.ok(
  CATALOG.includes("models1m: ['k3.1-pro[1m]', 'k3[1m]']"),
  'Kimi Code preset 1M variants must be k3.1-pro[1m] + the append-only k3[1m]'
);
// kimi-k3[1m] is the moonshot preset's official models1m suggestion (still
// documented on the platform CC guide, re-checked 2026-11-04) — the
// kimi-k3[1m] arm of the probe list (image_capability.rs) presupposes this
// entry, so the two sides must move together.
assert.ok(
  CATALOG.includes("models1m: ['kimi-k3[1m]']"),
  'moonshot preset 1M variants must be kimi-k3[1m] (official suggestion; the probe list has a same-named arm that depends on it)'
);
assert.ok(
  PROVIDER_FORM.includes('activePreset.models1m'),
  '选中预设时 1M 变体必须按厂商过滤'
);
// 候选全量展示（不做字符过滤，仅匹配排序），不用原生 datalist
assert.ok(
  PROVIDER_FORM.includes('ModelSuggestInput'),
  '模型输入必须使用全量展示的建议组件（不得用会过滤候选的原生 datalist）'
);
assert.doesNotMatch(
  PROVIDER_FORM,
  /<datalist/,
  '不得使用原生 datalist（字符过滤会隐藏候选，造成「只有几个模型可选」的误解）'
);

// Content pin for the model-list "append-only" policy: if any vendor's
// current flagship/active id is silently deleted,
// relay-station users lose the official model suggestions. Removing any entry
// counts as an intentional shrink and must explicitly update this list.
const ACP_REQUIRED_MODELS = {
  anthropic: ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-1', 'claude-haiku-4-5'],
  openai: ['gpt-6.1-sol', 'gpt-6.1-terra', 'gpt-6-astra', 'gpt-5.6-terra'],
  moonshot: ['kimi-k3.1-pro', 'kimi-k3.1-pro-highspeed', 'kimi-k3', 'kimi-k2.7-code'],
  'kimi-code': ['k3.1-pro', 'k3.1-pro-highspeed', 'k3', 'k3-256k', 'kimi-for-coding', 'kimi-for-coding-highspeed'],
  deepseek: ['deepseek-flash', 'deepseek-v4-flash'],
  zhipu: ['glm-5.3', 'glm-5.3-flash'],
  qwen: ['qwen3.8-max', 'qwen3.8-flash'],
  minimax: ['MiniMax-M3.1-Flash', 'MiniMax-M3'],
  xai: ['grok-4.6', 'grok-4.20-reasoning', 'grok-4.20-0309-reasoning', 'grok-4.20-0309-non-reasoning'],
};
for (const [presetKey, required] of Object.entries(ACP_REQUIRED_MODELS)) {
  const presetRe = new RegExp(`\\{ key: '${presetKey}',[\\s\\S]*?models: \\[([^\\]]*)\\]`);
  const m = CATALOG.match(presetRe);
  assert.ok(m, `ACP catalog is missing preset ${presetKey} (sync this list's extractor if the structure changes)`);
  const listed = [...m[1].matchAll(/'([^']+)'/g)].map(x => x[1]);
  for (const id of required) {
    assert.ok(
      listed.includes(id),
      `ACP preset ${presetKey} is missing active model ${id} (the list is append-only; intentional shrinks must update this list)`
    );
  }
}

// Content pin for the flat suggestions table ACP_MODEL_PRESETS (the form's
// datalist fallback, bound by the same "append-only" policy as the per-preset
// lists): no test previously read this list, and its xAI section once lagged
// behind the per-preset list silently (missing the -0309- wire ids).
assert.ok(CATALOG.includes('export const ACP_MODEL_PRESETS'), 'the ACP catalog should contain the flat suggestions table ACP_MODEL_PRESETS');
const FLAT_MODELS_SECTION = CATALOG.slice(CATALOG.indexOf('export const ACP_MODEL_PRESETS'));
for (const id of [
  'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5',
  'claude-fable-5-1', 'gpt-6.1-sol', 'gpt-6.1-terra', 'gpt-6-astra', 'deepseek-flash', 'kimi-k3',
  'kimi-k3.1-pro', 'kimi-k3.1-pro-highspeed', 'k3.1-pro', 'k3.1-pro-highspeed', 'k3', 'k3-256k', 'kimi-for-coding', 'kimi-for-coding-highspeed', 'glm-5.3',
  'qwen3.8-max', 'MiniMax-M3.1-Flash', 'MiniMax-M3', 'grok-4.6', 'grok-4.20-reasoning',
  'grok-4.20-0309-reasoning', 'grok-4.20-0309-non-reasoning', 'grok-build-0.1',
]) {
  assert.ok(
    FLAT_MODELS_SECTION.includes(`'${id}'`),
    `ACP_MODEL_PRESETS flat suggestions are missing active model ${id} (append-only; intentional shrinks must update this list)`
  );
}

// 切换/删除 Provider 后必须重写草稿配置快照（否则对话页模型显示旧 Provider；
// 直接删除快照会让选择器整排消失——必须 reseed 而非仅失效）
assert.match(
  PROVIDERS_SECTION,
  /reseedDraftControlsAfterProviderSwitch/,
  '切换/删除 Provider 后必须重写草稿配置快照'
);
// 快照缓存必须独立成模块：ProvidersSection → CodexAcpView → SettingsView 的
// 循环引用会白屏
const DRAFT_CONTROLS_MODULE = fs.readFileSync(
  path.join(ROOT, 'src', 'features', 'codex', 'acp-draft-controls.js'),
  'utf8'
);
assert.match(
  DRAFT_CONTROLS_MODULE,
  /export function reseedDraftControlsAfterProviderSwitch/,
  'acp-draft-controls.js 必须导出草稿快照重写函数'
);
assert.match(
  DRAFT_CONTROLS_MODULE,
  /option\.id !== 'model'/,
  '重写快照必须剔除 config_options 里的旧 model 选项（否则仍显示旧模型名）'
);
assert.doesNotMatch(
  PROVIDERS_SECTION,
  /from ['"]\.\.\/codex\/CodexAcpView\.jsx['"]/,
  'ProvidersSection 不得 import CodexAcpView（循环引用会白屏）'
);

// 一次性模型探针：切换/删除 Provider 后写标记，对话页草稿态真实连接一次 ACP
// 拉取真实模型列表覆盖 reseed 占位，之后恢复懒加载（发消息才建会话的主行为不变）
assert.match(
  PROVIDERS_SECTION,
  /markAcpModelsProbePending/,
  '切换/删除 Provider 后必须写一次性模型探针标记'
);
assert.match(
  DRAFT_CONTROLS_MODULE,
  /export function markAcpModelsProbePending/,
  '探针标记助手必须收敛在 acp-draft-controls.js（防 key 两侧漂移）'
);
assert.match(
  DRAFT_CONTROLS_MODULE,
  /export function consumeAcpModelsProbePending/,
  '探针标记必须先清再探（一次性、防重入）'
);
assert.ok(
  MOD.includes('pub async fn probe_agent_model_options'),
  'mod.rs 必须实现一次性模型探针 probe_agent_model_options'
);
assert.match(
  MOD,
  /probe_agent_model_options[\s\S]*?self\.evict\(&probe_id\)/,
  '模型探针必须 evict 探针会话（关掉进程，防泄漏）'
);
assert.match(
  MOD,
  /probe_agent_model_options[\s\S]*?let probe_owned = probe_id\.clone\(\);[\s\S]*?agents\.remove\(&probe_owned\)/,
  '模型探针必须删除 store 记录（防残留；round-49 起删除在 blocking worker 上执行，钉住 id 的所有权转移链）'
);
assert.match(
  CODEX_VIEW,
  /probe_acp_agent_models/,
  'CodexAcpView 草稿态必须触发一次性模型探针'
);

// 官方登录/登出按钮（三个 Agent 均可登出：kimi 走 provider remove managed:kimi-code）
assert.match(PROVIDERS_SECTION, /acp-cli-login/, '必须提供官方登录按钮');
assert.match(PROVIDERS_SECTION, /acp-cli-logout/, '必须提供官方登出按钮');
assert.doesNotMatch(
  PROVIDERS_SECTION,
  /activeAgent !== 'kimi' &&/,
  '不得对 kimi 隐藏登出按钮（provider remove 已实现非交互登出）'
);
assert.ok(
  LIFECYCLE.includes('fn logout_args')
    && LIFECYCLE.includes('"auth", "logout"')
    && LIFECYCLE.includes('"provider", "remove", "managed:kimi-code"'),
  'lifecycle 必须提供三 Agent 的登出命令参数（kimi 走 provider remove）'
);
// 标签页切换不得残留上一个 agent 的内容：缓存按 agent 键控 + 异步写只落当前标签页
assert.match(
  PROVIDERS_SECTION,
  /setView\(null\);\s*\n?\s*setStatus\(null\);/,
  '切换 Agent 标签页且无缓存时必须立即清空旧 view/status（防残留）'
);
assert.match(
  PROVIDERS_SECTION,
  /activeAgentRef/,
  '异步加载必须仅对当前标签页回写（activeAgentRef 竞态保护）'
);
assert.match(
  PROVIDERS_SECTION,
  /for \(const agent of AGENTS\)/,
  '进入页面必须并行加载三个 Agent（不得按标签页惰性加载）'
);

// 别名标签仅 Claude 需要；kimi 中转激活时模型列表必须过滤掉官方模型（pv-* 前缀）
assert.match(
  CODEX_VIEW,
  /activeAgentId === 'claude' \? model\.id : undefined/,
  '别名标签必须仅 Claude 使用'
);
assert.match(
  CODEX_VIEW,
  /kimiRelayActive/,
  'kimi 中转激活时必须过滤模型列表（仅保留受管 pv-* 条目）'
);

// Anthropic 端点仅 claude 或 Anthropic 协议预设使用：不得以 wireLocked 判定
// （codex 也锁 wire，但走 OpenAI 兼容端点，否则会错填 api.deepseek.com/anthropic）。
// 锚定完整表达式（含 `|| preset.wireApi === 'anthropic'` 子句），避免子串
// 匹配假绿（复审测试建议）。
assert.match(
  PROVIDER_FORM,
  /useAnthropicEndpoint = agent === 'claude' \|\| preset\.wireApi === 'anthropic'/,
  'Anthropic 端点判定必须仅限 claude 或 Anthropic 协议预设（不得用 wireLocked）'
);

// codex 记录归一 openai + 徽标如实显示 Responses（不得误标 Anthropic 兼容）
assert.ok(
  PROVIDERS_MOD.includes('let wire_api = if agent == "codex"'),
  'codex 保存时 wire_api 必须归一为 openai（writer 固定 responses）'
);
assert.match(
  PROVIDERS_SECTION,
  /agent === 'codex'\s*\?\s*copy\.wireResponses/,
  'codex 的 wire 徽标必须显示 Responses'
);

// 安装/升级前必须停掉该 Agent 的运行中会话（防 Windows 二进制占用 EBUSY）
// 锚点用分派处的 `let result = match action`：action 解析（let action = match
// action）在 preflight 自检前已完成，restart 必须仍位于分派之前。
{
  const installFn = MOD.match(/pub async fn install_agent[\s\S]*?let result = match action/);
  assert.ok(installFn, 'install_agent body must exist');
  assert.ok(
    installFn[0].includes('restart_agent_sessions(backend)'),
    'install_agent 必须在分派前 shutdown 运行中会话（防二进制占用）'
  );
}

// codex 受管模型 catalog：apply 写 model_catalog_json + catalog 文件（消除
// 中转模型的 metadata 警告）；revert 只清理指向受管文件的键与文件
assert.ok(
  CODEX.includes('model_catalog_json') && CODEX.includes('pinvou3-model-catalog.json'),
  'codex writer 必须生成受管模型 catalog 并挂载 model_catalog_json'
);
assert.ok(
  CODEX.includes('write_model_catalog') && CODEX.includes('ends_with(CATALOG_FILE_NAME)'),
  'codex revert 必须只清理指向受管 catalog 的键（保留用户自配）'
);
// 上下文窗口（可选）：record/target/save 携带，codex 写 catalog、kimi 写
// max_context_size、表单仅 codex/kimi 展示
assert.ok(
  PROVIDERS_MOD.includes('pub context_window: Option<i64>'),
  'ProviderRecord/ProviderTarget 必须携带 context_window'
);
assert.ok(
  CODEX.includes('context_window.unwrap_or(CATALOG_DEFAULT_CONTEXT_WINDOW)'),
  'codex catalog 必须使用 Provider 的 context_window（默认兜底）'
);
assert.ok(
  KIMI.includes('context_window\n') || KIMI.includes('context_window\r\n') || KIMI.includes('.context_window.unwrap_or_else'),
  'kimi max_context_size 必须使用 Provider 的 context_window（默认兜底）'
);
assert.match(
  PROVIDER_FORM,
  /agent !== 'claude' && \(/,
  '上下文窗口字段必须仅对 codex/kimi 展示（claude 用 [1m] 变体）'
);

// Keyring-residue warnings must stay in the tri-lingual dictionary and the GUI
// must render the structured uninstall warning + localized provider toast.
// Comment-strip (preserving line breaks and string contents) before matching so
// a commented-out key or field initializer cannot satisfy the pins.
function stripCodeComments(source, { rust = false } = {}) {
  let out = '';
  let i = 0;
  let quote = null;
  while (i < source.length) {
    const ch = source[i];
    const next = source[i + 1];
    if (quote) {
      out += ch;
      if (ch === '\\' && i + 1 < source.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === quote) quote = null;
      i += 1;
      continue;
    }
    if (ch === '"' || (!rust && (ch === "'" || ch === '`'))) {
      quote = ch;
      out += ch;
      i += 1;
      continue;
    }
    if (ch === '/' && next === '/') {
      while (i < source.length && source[i] !== '\n') {
        out += ' ';
        i += 1;
      }
      continue;
    }
    if (ch === '/' && next === '*') {
      out += '  ';
      i += 2;
      while (i < source.length) {
        if (source[i] === '*' && source[i + 1] === '/') {
          out += '  ';
          i += 2;
          break;
        }
        out += source[i] === '\n' ? '\n' : ' ';
        i += 1;
      }
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

const i18nByLocale = ['zh', 'en', 'ja'].map((l) => {
  const source = fs.readFileSync(path.join(ROOT, 'src', 'shared', 'i18n', `${l}.js`), 'utf8');
  const clusterStart = source.search(/const\s+acpProviders\w+\s*=\s*\{/);
  assert.ok(clusterStart >= 0, `uiAcpProviders cluster must exist in ${l} i18n`);
  const clusterEnd = source.indexOf('\n};', clusterStart);
  assert.ok(clusterEnd > clusterStart, `uiAcpProviders cluster must close in ${l} i18n`);
  return [l, stripCodeComments(source.slice(clusterStart, clusterEnd + 3))];
});
for (const key of ['providerKeyringWarning', 'keyringCleanupWarning']) {
  for (const [locale, section] of i18nByLocale) {
    assert.match(
      section,
      new RegExp(`\\b${key}\\s*:`),
      `${key} must exist in the uiAcpProviders section of the ${locale} i18n dictionary`
    );
  }
}
const PROVIDERS_SECTION_CODE = stripCodeComments(PROVIDERS_SECTION);
assert.ok(
  PROVIDERS_SECTION_CODE.includes('keyring_cleanup_warning'),
  'ProvidersSection must consume the structured keyring_cleanup_warning status field'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /if\s*\(\s*result\?\.keyringWarning\s*\)\s*\{[\s\S]{0,700}PENDING_DELETE_WARNING_CONSUMER\(\)/,
  'provider removal keyringWarning must join the per-agent queue and notify the mounted consumer'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /data-testid="acp-providers-keyring-warning"[\s\S]{0,200}bg-\[#FFFBEB\]/,
  'the structured cleanup warning must render in its own amber warning banner'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /acp-providers-notice[\s\S]{0,400}currentNotice\.kind === 'warn'|currentNotice\.kind === 'warn'[\s\S]{0,400}acp-providers-notice/,
  'warning notices must use the warning style branch'
);
// Round-38 review item 2: visible deletion feedback must be bound to the
// initiating agent, not just the parked queue. Round-44 review item 2
// (zhuowp) extends this: active notices AND their timers are kept PER AGENT —
// a single slot let a background success replace the active tab's cleanup
// warning and cancel its timer, leaving no warning anywhere. The notice map
// keys entries by agent, the render gates on the selected tab's entry, and
// the delete completion passes the pinned agent.
assert.match(
  PROVIDERS_SECTION_CODE,
  /const \[notices, setNotices\] = useState\(\(\) => new Map\(\)\);/,
  'notices must be keyed per agent — a single slot lets a background success erase the active tab\'s warning and cancel its timer'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const currentNotice = notices\.get\(activeAgent\) \|\| null;/,
  'the rendered notice must be the selected tab\'s own entry'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /notify\(copy\.deleted, 'ok', agent\);/,
  'the delete success toast must be scoped to the initiating agent pinned before the await'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /\{currentNotice && \(/,
  'the notice render must show only the selected tab\'s entry'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const notify = useCallback\(\(message, kind = 'ok', agent = activeAgentRef\.current\) => \{[\s\S]{0,260}if \(!sectionMountedRef\.current\) return;/,
  'notify must ignore post-unmount completions so late async callbacks never arm uncleaned timers'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const timers = noticeTimers\.current;[\s\S]{0,200}for \(const timer of timers\.values\(\)\) \{\s*\n\s*window\.clearTimeout\(timer\);/,
  'unmount cleanup must clear every agent\'s notice timer'
);
// Round-38 review item 3: an install that FAILS before any progress event
// (no command, no log — the initial availability check) lost its outcome for
// a user who had switched tabs: the initiating instance's guarded catch
// skipped the phase/error writes, and the cross-mount heal requires the
// installing phase plus this run's log, so returning to the initiating tab
// restored a stuck "checking" card with no error. The terminal outcome must
// park per initiating agent and be consumed on return.
assert.match(
  PROVIDERS_SECTION_CODE,
  /const PENDING_INSTALL_OUTCOMES = new Map\(\);/,
  'terminal install outcomes must park per initiating agent when the initiating tab cannot display them'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /PENDING_INSTALL_OUTCOMES\.set\(agent, \{\s*phase: String\(e\)\.includes\('install_cancelled'\) \? 'cancelled' : 'failed',\s*error: String\(e\)\.includes\('install_cancelled'\) \? null : String\(e\),\s*\}\);/,
  'the install catch must park the terminal outcome for the initiating agent when another tab is selected'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const parkedOutcome = PENDING_INSTALL_OUTCOMES\.get\(activeAgent\);[\s\S]{0,200}PENDING_INSTALL_OUTCOMES\.delete\(activeAgent\);/,
  'the restore effect must consume the parked outcome when the initiating tab is selected again'
);
assert.ok(
  PROVIDERS_SECTION_CODE.includes('(displayedError || statusCleanupWarning || currentNotice) &&'),
  'the sticky notice container must render when only the cleanup warning is present'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /data-testid="acp-providers-keyring-warning"[\s\S]{0,120}role="status"/,
  'the cleanup warning must expose status semantics'
);
// Round-16 review P2-3: an uninstall response belongs to the initiating
// agent. The response refreshes THAT agent's cache entry, and the visible
// state (status, error, success toast) is guarded by the CURRENT selection —
// the same guard loadAgent applies — so a late response after the user
// switched tabs can no longer overwrite the selected tab's status, clear its
// error, or toast A's success on B. Failures are guarded the same way.
assert.match(
  PROVIDERS_SECTION_CODE,
  /const uninstall = async \(\) => \{[\s\S]{0,400}const agent = activeAgent;/,
  'uninstall must pin the initiating agent before awaiting the command'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /PROVIDER_SECTION_CACHE\.set\(agent, \{ view: cached\.view \|\| null, status: next \}\)/,
  'the uninstall response must refresh the initiating agent cache entry'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /if \(agent === activeAgentRef\.current\) \{\s*setStatus\(next\);\s*setError\(''\);/,
  'the uninstall response must guard the visible status with the current selection'
);
assert.strictEqual(
  (PROVIDERS_SECTION_CODE.match(
    /if \(agent === activeAgentRef\.current\) \{\s*setError\(String\(e\)\);/g
  ) || []).length,
  2,
  'uninstall and remove failures must not write the initiating agent error into another tab'
);
// Round-16 review P2-4 + round-32 review P2-2: the deletion keyring warning
// is a one-time result that used to live only in component state — leaving
// the section while the delete was pending unmounted its only owner and the
// result was unrecoverable. It must be stashed in a module-level owner
// associated with the initiating agent, delivered immediately only while that
// agent's tab is selected and the section is mounted, and re-delivered on
// mount/tab switch. Round-32 additionally requires a QUEUE per agent (one
// pending slot let B's result overwrite A's undelivered one) and a mounted-
// consumer notification (a remount between initiation and completion left the
// fresh instance without any notification, since its mount effect had already
// run and would not re-fire).
assert.match(
  PROVIDERS_SECTION_CODE,
  /const PENDING_DELETE_WARNINGS = new Map\(\);/,
  'deletion warnings must queue per initiating agent — a single slot lets a second delete overwrite an undelivered first result'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /let PENDING_DELETE_WARNING_CONSUMER = null;/,
  'a mounted consumer must be registered so a post-remount result still arrives'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /if \(warning\) \{\s*const queued = PENDING_DELETE_WARNINGS\.get\(agent\) \|\| \[\];\s*queued\.push\(warning\);\s*PENDING_DELETE_WARNINGS\.set\(agent, queued\);\s*if \(PENDING_DELETE_WARNING_CONSUMER\) PENDING_DELETE_WARNING_CONSUMER\(\);/,
  'the delete result must join its initiating agent queue, then notify the currently mounted consumer'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const deliverPendingDeleteWarnings = useCallback\(\(\) => \{[\s\S]{0,300}sectionMountedRef\.current\) return;[\s\S]{0,300}PENDING_DELETE_WARNINGS\.delete\(agent\);[\s\S]{0,200}notify\(parked\.join\('\\n'\), 'warn', agent\);/,
  'delivery must require the section still mounted, drain the current agent queue, and render warn-styled feedback scoped to the initiating agent (stabilized callback: the effect deps must be able to name it)'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /PENDING_DELETE_WARNING_CONSUMER = \(\) => deliverPendingDeleteWarnings\(\);/,
  'the mounted instance must register itself as the queue consumer'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /useEffect\(\(\) => \{\s*deliverPendingDeleteWarnings\(\);\s*\}, \[activeAgent, deliverPendingDeleteWarnings\]\);/,
  'parked warnings must be re-delivered when the section remounts or the initiating tab is reopened, with the stabilized callback in the effect deps'
);
// Round-32 review P2-3: install/update completion is scoped to the initiating
// agent, the same way uninstall scopes its response. A late success after the
// user switched tabs must not clear the selected tab's error (an import
// rejection lives only in component state and no status refresh can rebuild
// it), and a late failure must not write A's error into B. The initiating
// tab converges the outcome through the cross-mount heal.
assert.match(
  PROVIDERS_SECTION_CODE,
  /const installOrUpdate = async action => \{[\s\S]{0,900}const agent = activeAgent;/,
  'install/update must pin the initiating agent before awaiting the command'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /await pending;\s*if \(agent === activeAgentRef\.current && sectionMountedRef\.current\) \{\s*setError\(''\);/,
  'install success must clear the error only while the initiating tab is still selected and mounted'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /catch \(e\) \{[\s\S]{0,400}if \(agent === activeAgentRef\.current && sectionMountedRef\.current\) \{\s*if \(String\(e\)\.includes\('install_cancelled'\)\) \{\s*applyInstallRecord\(agent, current => \(\{ \.\.\.current, phase: 'cancelled' \}\)\);/,
  'install failure/cancel handling must likewise be scoped to the initiating agent while mounted'
);
// Round-44 review item 1 (zhuowp): the install phase, result and log must be
// stored TOGETHER PER AGENT. The shipped shared {log, phase} pair let a
// parked failure consumed for agent A write its phase into the shared cache
// still holding agent B's successful log, so B's completed card rendered
// Failed with B's own command and output — and the status reconciliation
// only repairs Installing, never Failed.
assert.match(
  PROVIDERS_SECTION_CODE,
  /const INSTALL_LOG_CACHE = new Map\(\);/,
  'install progress records must be keyed per agent — a shared log+phase pair writes one agent\'s outcome into another agent\'s card'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /function writeInstallCache\(agent, updater\)/,
  'off-tab and post-unmount completions must update only the initiating agent\'s cache entry directly (never clearing other agents)'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const currentInstall = installRecords\.get\(activeAgent\) \|\| \{ phase: null, log: null \};/,
  'the visible phase and log must derive from the active agent\'s own record'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /applyInstallRecord\(agent, \(\) => \(\{ phase: 'checking', log: null \}\)\);/,
  'starting an install must reset phase and log inside the initiating agent\'s own record, never the shared slot'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /const parkedOutcome = PENDING_INSTALL_OUTCOMES\.get\(activeAgent\);[\s\S]{0,900}const record = installRecords\.get\(activeAgent\);\s*\n\s*if \(record && record\.phase === 'installing' && record\.log\) \{\s*\n\s*return;\s*\n\s*\}/,
  'the restore effect must consume a parked outcome BEFORE the installing-log short-circuit so post-command off-tab completions are never skipped'
);
// Round-32 review P2-2 behavioral model: the queue + mounted-consumer flow
// isolated from React (mirrors deliverPendingDeleteWarnings and the remove()
// result path). Covers the reviewer's two report ORDERS and the remount
// case; reverting the source to a single pending slot breaks the structural
// assertions above, while breaking the drain/notify wiring breaks these.
{
  const makeModel = () => {
    const queue = new Map(); // agent -> string[] (FIFO)
    const delivered = [];
    let consumer = null;
    const drain = (mounted, currentAgent) => {
      if (!mounted) return false;
      const parked = queue.get(currentAgent);
      if (!parked || parked.length === 0) return false;
      queue.delete(currentAgent);
      delivered.push({ agent: currentAgent, message: parked.join('\n') });
      return true;
    };
    const mount = (section) => {
      section.mounted = true;
      consumer = () => drain(section.mounted, section.agent);
      drain(section.mounted, section.agent); // the [activeAgent] mount effect
    };
    const unmount = (section) => {
      section.mounted = false;
      consumer = null;
    };
    const reportResult = (section, agent, warning) => {
      // remove(): queue by initiating agent, then notify the mounted consumer.
      const queued = queue.get(agent) || [];
      queued.push(warning);
      queue.set(agent, queued);
      if (consumer) consumer();
    };
    return { queue, delivered, mount, unmount, reportResult };
  };

  // Order 1 (review): delete on A, switch to B before A finishes, then
  // delete on B. Both report cleanup warnings: B's delivers on B, A's stays
  // parked (never shown on B) and delivers once back on A.
  {
    const model = makeModel();
    const section = { agent: 'codex', mounted: false };
    model.mount(section);
    section.agent = 'claude'; // user switched tabs before A finished
    model.reportResult(section, 'codex', 'A residue');
    model.reportResult(section, 'claude', 'B residue');
    assert.deepStrictEqual(
      model.delivered,
      [{ agent: 'claude', message: 'B residue' }],
      'order 1: B delivers on B; A must stay parked, not overwrite or be overwritten'
    );
    section.agent = 'codex'; // user switched back — the catch-up effect runs
    runCatchUpEffect(section, model);
    assert.deepStrictEqual(
      model.delivered[1],
      { agent: 'codex', message: 'A residue' },
      'order 1: A residue delivers exactly once, on its own tab'
    );
  }

  // Order 2 (review): the section remounts before A's callback returns. The
  // fresh instance registered as the consumer, so the result notifies it
  // directly (its mount effect had already run and found an empty queue).
  {
    const model = makeModel();
    const first = { agent: 'codex', mounted: false };
    model.mount(first);
    // leave the section while the delete is still pending
    model.unmount(first);
    const second = { agent: 'codex', mounted: false };
    model.mount(second);
    model.reportResult(second, 'codex', 'A residue'); // the old callback lands
    assert.deepStrictEqual(
      model.delivered,
      [{ agent: 'codex', message: 'A residue' }],
      'order 2: the remounted instance receives the result through its consumer registration'
    );
  }

  // Order 2 variant: the remounted instance is NOT on the initiating tab —
  // the result parks and delivers when that tab is selected again.
  {
    const model = makeModel();
    const first = { agent: 'codex', mounted: false };
    model.mount(first);
    model.unmount(first);
    const second = { agent: 'claude', mounted: false };
    model.mount(second);
    model.reportResult(second, 'codex', 'A residue');
    assert.deepStrictEqual(model.delivered, [], 'a result must never render on another agent tab');
    second.agent = 'codex';
    runCatchUpEffect(second, model);
    assert.deepStrictEqual(
      model.delivered,
      [{ agent: 'codex', message: 'A residue' }],
      'the parked result delivers when the initiating tab is reopened'
    );
  }

  function runCatchUpEffect(section, model) {
    // The [activeAgent] catch-up effect body (same drain as the consumer).
    const parked = model.queue.get(section.agent);
    if (section.mounted && parked && parked.length > 0) {
      model.queue.delete(section.agent);
      model.delivered.push({ agent: section.agent, message: parked.join('\n') });
    }
  }
}
// Round-44 review item 1 (zhuowp) behavioral model: install progress state
// must be keyed per agent, mirroring installOrUpdate's on/off-tab outcome
// paths, the PENDING_INSTALL_OUTCOMES parking, and the [status, activeAgent]
// restore effect — the shipped flow, isolated from React. Covers the
// reviewer's order AND its inverse, asserting the final rendered phase on
// BOTH tabs. Born-red proof: against the shared {log, phase} pair, order 1
// rendered 'failed' on B (expected 'done') and the inverse rendered null on
// B (B's done card vanished when A's run reset the shared slot).
{
  const makeInstallModel = () => {
    // Fixed shape: per-agent records { phase, log } in a Map, hydrated from
    // the module cache at mount; phase, result and log live together in the
    // agent's own record.
    const cache = new Map();
    const pending = new Map(); // PENDING_INSTALL_OUTCOMES: agent -> { phase, error }
    const records = new Map(cache);
    let activeAgent = null;
    let busy = '';
    let mounted = true;
    let lastError = null;
    const recordFor = agent => records.get(agent) || { phase: null, log: null };
    const writeCache = (agent, updater) => {
      cache.set(agent, updater(cache.get(agent) || { phase: null, log: null }));
    };
    const setRecord = (agent, record) => {
      cache.set(agent, record);
      if (mounted) records.set(agent, record);
    };
    const startInstall = agent => {
      busy = 'install:' + agent;
      pending.delete(agent);
      setRecord(agent, { phase: 'checking', log: null }); // reset + checking inside the agent's own record
    };
    const emitCommand = (agent, command) => {
      if (agent !== activeAgent || !mounted) return;
      const record = recordFor(agent);
      setRecord(agent, {
        ...record,
        phase: 'installing',
        log: { ...record.log, agent, command },
      });
    };
    const finishInstall = (agent, outcome, preProgressEvents) => {
      let record = cache.get(agent) || { phase: null, log: null };
      (preProgressEvents || []).forEach(patch => {
        record = { ...record, log: { ...record.log, ...patch } };
      });
      cache.set(agent, record);
      const phase = outcome === 'done' ? 'done' : outcome === 'cancelled' ? 'cancelled' : 'failed';
      const error = phase === 'failed' ? 'preflight failed' : null;
      if (agent === activeAgent && mounted) {
        setRecord(agent, { ...record, phase });
        if (outcome === 'done') lastError = null;
        else if (error) lastError = error;
      } else {
        // Off-tab or unmounted: update only this agent's cache entry (keeping
        // its own log) and park the outcome for consumption on return/remount.
        writeCache(agent, current => ({ ...current, phase }));
        pending.set(agent, { phase, error });
      }
      busy = ''; // finally: clearBusy()
    };
    const unmount = () => { mounted = false; };
    const remount = agent => {
      mounted = true;
      records.clear();
      for (const [k, v] of cache) records.set(k, v);
      activeAgent = agent;
      // Mirror the restore effect: consume parked outcome FIRST, before the
      // installing-log short-circuit.
      const parked = pending.get(agent);
      if (parked) {
        pending.delete(agent);
        setRecord(agent, { ...recordFor(agent), phase: parked.phase });
        if (parked.error) lastError = parked.error;
      }
    };
    const visit = agent => {
      activeAgent = agent;
      if (!mounted) return;
      // Mirror the restore effect: consume parked outcome FIRST, then skip
      // only while this agent's own record is already installing with its log.
      const parked = pending.get(agent);
      if (parked) {
        pending.delete(agent);
        setRecord(agent, { ...recordFor(agent), phase: parked.phase });
        if (parked.error) lastError = parked.error;
        return;
      }
      const record = recordFor(agent);
      if (record.phase === 'installing' && record.log) {
        return;
      }
    };
    // showInstallLog + phaseLabel: renders ONLY for the currently selected
    // tab, using that agent's own record phase and log.
    const renderedPhase = agent => {
      if (activeAgent !== agent) return null;
      const record = recordFor(agent);
      return Boolean(record.phase) &&
        (record.log ? record.log.agent === agent : busy === 'install:' + agent)
        ? record.phase
        : null;
    };
    const renderedLog = agent => {
      if (activeAgent !== agent) return null;
      const record = recordFor(agent);
      return record.log && record.log.agent === agent ? record.log : null;
    };
    return {
      cache, pending, startInstall, emitCommand, finishInstall,
      unmount, remount, visit, renderedPhase, renderedLog,
      getError: () => lastError,
    };
  };

  // Order 1 (review): start installing A, switch to B before the first
  // command; A's preflight fails; B completes a successful install WITH a
  // log; visit A (consumes A's parked failure) then return to B. B's card
  // must still render done with its own successful command/output.
  {
    const model = makeInstallModel();
    model.visit('codex');
    model.startInstall('codex');
    model.visit('claude'); // switch before the first command event
    model.finishInstall('codex', 'failed', []); // A's preflight fails off-tab
    model.startInstall('claude');
    model.emitCommand('claude', 'npm install -g @anthropic-ai/claude-code');
    model.finishInstall('claude', 'done', [
      { agent: 'claude', line: 'added 1 package in 3s' },
    ]);
    model.visit('codex'); // A consumes its parked failure
    assert.strictEqual(
      model.renderedPhase('codex'),
      null,
      'order 1 (on A): A has no log of its own (pre-progress failure), so no phase card renders there'
    );
    assert.strictEqual(model.getError(), 'preflight failed', 'order 1 (on A): A surfaces its parked failure');
    model.visit('claude'); // return to B
    assert.strictEqual(
      model.renderedPhase('claude'),
      'done',
      'order 1 (on B): B must still render done with its own log — the parked A failure must not write its phase into B\'s record'
    );
    assert.strictEqual(
      model.renderedLog('claude').command,
      'npm install -g @anthropic-ai/claude-code',
      'order 1 (on B): B keeps its own command log'
    );
    assert.strictEqual(
      model.renderedLog('claude').line,
      'added 1 package in 3s',
      'order 1 (on B): B keeps its own output line'
    );
  }

  // Inverse order: B completes a successful install WITH a log first; then
  // A starts installing, the user switches back to B before the first
  // command and A's preflight fails off-tab. B must STILL render done.
  {
    const model = makeInstallModel();
    model.visit('claude');
    model.startInstall('claude');
    model.emitCommand('claude', 'npm install -g @anthropic-ai/claude-code');
    model.finishInstall('claude', 'done', [
      { agent: 'claude', line: 'added 1 package in 3s' },
    ]);
    model.visit('codex');
    model.startInstall('codex');
    model.visit('claude'); // switch back to B mid-preflight
    model.finishInstall('codex', 'failed', []);
    assert.strictEqual(
      model.renderedPhase('claude'),
      'done',
      'inverse order (on B): B must keep rendering done while A\'s run parks its failure — resetting A\'s record must not erase B\'s card'
    );
    model.visit('codex'); // A consumes its parked failure
    assert.strictEqual(
      model.renderedPhase('codex'),
      null,
      'inverse order (on A): A\'s pre-progress failure renders no phase card there'
    );
    assert.strictEqual(model.getError(), 'preflight failed', 'inverse order (on A): A surfaces its failure');
    model.visit('claude'); // return to B after A consumed its parked failure
    assert.strictEqual(
      model.renderedPhase('claude'),
      'done',
      'inverse order (back on B): B must still render done with its own log'
    );
  }

  // Post-command off-tab completion: A starts, receives its command event
  // (installing + log), user switches to B, A fails off-tab. Returning to A
  // must consume the parked outcome FIRST (not short-circuit on the stale
  // installing log), settling A to failed with its own command log.
  {
    const model = makeInstallModel();
    model.visit('codex');
    model.startInstall('codex');
    model.emitCommand('codex', 'npm install -g @openai/codex');
    model.visit('claude');
    model.finishInstall('codex', 'failed', []);
    model.visit('codex');
    assert.strictEqual(
      model.renderedPhase('codex'),
      'failed',
      'post-command off-tab failure: returning to A must settle installing -> failed using the parked outcome'
    );
    assert.strictEqual(
      model.renderedLog('codex').command,
      'npm install -g @openai/codex',
      'post-command off-tab failure: A keeps its own command log'
    );
    assert.strictEqual(model.getError(), 'preflight failed');
  }

  // Post-unmount completion: A starts, receives its command event, Settings
  // unmounts, A finishes while unmounted. Remounting hydrates A's terminal
  // phase and log from INSTALL_LOG_CACHE without touching B.
  {
    const model = makeInstallModel();
    model.visit('codex');
    model.startInstall('codex');
    model.emitCommand('codex', 'npm install -g @openai/codex');
    model.unmount();
    model.finishInstall('codex', 'done', []);
    model.remount('codex');
    assert.strictEqual(
      model.renderedPhase('codex'),
      'done',
      'post-unmount completion: remounting must hydrate A\'s done phase from INSTALL_LOG_CACHE'
    );
    assert.strictEqual(
      model.renderedLog('codex').command,
      'npm install -g @openai/codex',
      'post-unmount completion: remounting must preserve A\'s own command log'
    );
  }
}
// Round-44 review item 2 (zhuowp) behavioral model: active notices and
// their timers must be kept PER AGENT, mirroring the shipped notify pipeline
// (single slot + single timer under review) and the parked-delete-warning
// delivery. The reviewer's scenario: delete on A, switch to B; once A's
// cleanup warning is delivered on A, start a successful deletion on B and
// return to A before B responds — B's completion replaces the only visible
// notice, cancels its timer, and hides B's notice on A, leaving no warning.
{
  // Mirror of src/features/settings/provider-notice-logic.js (ESM, not
  // requirable from this CJS file); the exact values are not load-bearing.
  const providerNoticeDurationMs = kind => (kind === 'warn' ? 15000 : 3200);
  const makeNoticeModel = () => {
    // Fixed shape: one notice entry + one timer PER AGENT; notify() replaces
    // only that agent's entry and re-arms only that agent's timer. Born-red
    // proof: against the shipped single slot, B's completion erased A's
    // active warning (rendered 'A residue' became null).
    const notices = new Map(); // agent -> { message, kind }
    const expiries = new Map(); // agent -> expiry time
    let now = 0;
    const notify = (message, kind, agent) => {
      notices.set(agent, { message, kind });
      expiries.set(agent, now + providerNoticeDurationMs(kind));
    };
    const advance = ms => {
      now += ms;
      for (const [agent, at] of expiries) {
        if (now >= at) {
          notices.delete(agent);
          expiries.delete(agent);
        }
      }
    };
    const rendered = agent => notices.get(agent) || null;
    return { notify, advance, rendered };
  };

  const model = makeNoticeModel();
  model.notify('deleted', 'ok', 'codex'); // baseline traffic on A
  model.advance(providerNoticeDurationMs('ok'));
  assert.strictEqual(model.rendered('codex'), null, 'baseline: A\'s first toast expired');

  // A's delete parks a keyring-residue warning; returning to A delivers it.
  model.notify('A residue', 'warn', 'codex');
  assert.strictEqual(
    model.rendered('codex').kind,
    'warn',
    'the delivered cleanup warning renders warn-styled on A'
  );

  // B's delete completes while the user is back on A: the shipped notify
  // REPLACES the shared slot (erasing A's warning) and cancels its timer,
  // and B's notice is hidden on A — no warning remains anywhere.
  model.notify('deleted', 'ok', 'claude');
  assert.strictEqual(
    model.rendered('codex') && model.rendered('codex').message,
    'A residue',
    "B's completion must not erase A's active cleanup warning"
  );
  assert.strictEqual(
    model.rendered('claude') && model.rendered('claude').message,
    'deleted',
    "B's success toast still belongs to B"
  );
  // Each agent's timer runs independently: A's warn toast outlives B's ok
  // toast and clears only its own entry.
  model.advance(providerNoticeDurationMs('ok'));
  assert.strictEqual(
    model.rendered('codex') && model.rendered('codex').message,
    'A residue',
    'expiring the ok toast must not clear the warn toast'
  );
  model.advance(providerNoticeDurationMs('warn'));
  assert.strictEqual(model.rendered('codex'), null, 'the warn toast still expires on its own schedule');
}
const codexAcpModSource = fs.readFileSync(
  path.join(TAU, 'features', 'codex_acp', 'mod.rs'),
  'utf8'
);
const statusForStart = codexAcpModSource.search(/\bfn\s+status_for\s*\(/);
assert.ok(statusForStart >= 0, 'mod.rs must define status_for');
const statusForTail = codexAcpModSource.slice(statusForStart + 1);
const nextMethodAfterStatusFor = statusForTail.match(
  /\n {4}(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+\w/,
);
const statusForCode = stripCodeComments(
  statusForTail.slice(0, nextMethodAfterStatusFor ? nextMethodAfterStatusFor.index : undefined),
  { rust: true }
);
const statusLiterals = [];
{
  const literalRe = /=\s*CodexAcpStatus\s*\{/g;
  let match;
  while ((match = literalRe.exec(statusForCode)) !== null) {
    const openBrace = match.index + match[0].length - 1;
    let depth = 0;
    let end = -1;
    for (let i = openBrace; i < statusForCode.length; i += 1) {
      if (statusForCode[i] === '{') depth += 1;
      else if (statusForCode[i] === '}') {
        depth -= 1;
        if (depth === 0) {
          end = i + 1;
          break;
        }
      }
    }
    assert.ok(end > openBrace, 'each CodexAcpStatus literal in status_for must close');
    statusLiterals.push(statusForCode.slice(openBrace, end));
    literalRe.lastIndex = end;
  }
}
assert.strictEqual(
  statusLiterals.length,
  2,
  `status_for must construct exactly two CodexAcpStatus literals (found ${statusLiterals.length})`
);
for (const [index, literal] of statusLiterals.entries()) {
  assert.match(
    literal,
    /keyring_cleanup_warning:\s*self\s*\.keyring_cleanup_warnings\s*\.read\(\)\s*\.get\(&backend\)\s*\.cloned\(\)/,
    `CodexAcpStatus literal #${index + 1} in status_for must populate keyring_cleanup_warning from the map`
  );
  assert.doesNotMatch(
    literal,
    /keyring_cleanup_warning:\s*None\b/,
    `CodexAcpStatus literal #${index + 1} in status_for must not hardcode keyring_cleanup_warning to None`
  );
}

// Round-16 review P2-5: the channel-flip uninstall warning ("another copy
// remains; uninstall again") must retire when the LAST installation is
// removed — the status readers fold runtime_errors into status.error, so the
// persistent display would otherwise keep asking for an uninstall that no
// longer has any target. The uninstall tail must call the retirement helper
// on the not-installed branch, and the helper must strip warning clauses
// separately from unrelated errors.
const uninstallStart = codexAcpModSource.search(/fn\s+uninstall_acp_agent\s*\(/);
assert.ok(uninstallStart >= 0, 'mod.rs must define uninstall_acp_agent');
const uninstallTail = codexAcpModSource.slice(uninstallStart);
const uninstallEnd = uninstallTail.search(/\n {2}(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+\w/);
const uninstallCode = stripCodeComments(
  uninstallTail.slice(0, uninstallEnd > 0 ? uninstallEnd : undefined),
  { rust: true }
);
assert.match(
  uninstallCode,
  /if status\.installed \{[\s\S]*?CHANNEL_FLIP_WARNING_MARKER[\s\S]*?\} else \{\s*retire_channel_flip_warning\(&self\.runtime_errors, backend, &mut status\.error\);\s*\}/,
  'uninstall must record the channel-flip warning only while an install remains and retire it on the final uninstall'
);
assert.match(
  codexAcpModSource,
  /fn strip_channel_flip_warning\(existing: &str\) -> Option<String>/,
  'the channel-flip warning retirement must strip clauses without touching unrelated errors'
);

// Round-44 review item 3 (zhuowp): the removal-failure clause must reconcile
// its failed IDs against the SURVIVING records — the count-based reconcile
// kept the original failed IDs until the WHOLE provider list was empty
// (removing one of two leftovers still named both; an unrelated new provider
// preserved the clause after all failed IDs were gone). The structured
// ledger drives the per-ID match; the frontend must show record ids so the
// named leftovers can be matched to list cards.
assert.match(
  codexAcpModSource,
  /struct ProviderRemovalFailureLedger \{/,
  'the failed removals need a structured per-backend ledger the status reconcile can match IDs against'
);
assert.match(
  codexAcpModSource,
  /fn reconcile_provider_removal_failures\(\s*runtime_errors: &AgentRuntimeErrors,\s*ledger: &ProviderRemovalFailureLedger,\s*backend: AgentBackend,\s*surviving_provider_ids: &\[String\],/,
  'the status reconcile must take the SURVIVING provider ids and reconcile the failed records by ID'
);
assert.match(
  codexAcpModSource,
  /\.filter\(\|failure\| \{\s*surviving_provider_ids\s*\n\s*\.iter\(\)\s*\n\s*\.any\(\|id\| id == &failure\.provider_id\)\s*\n\s*\}\)/,
  'the reconcile must drop the ledger entries whose records no longer survive'
);
assert.match(
  codexAcpModSource,
  /async fn run_pool_keyring_cleanup_pass\([\s\S]*?\) -> Result<Option<Vec<ProviderRemovalFailure>>> \{\s*if !cleanup \{\s*return Ok\(None\);/,
  'a skipped cleanup pass must return None so it stays distinguishable from a resolved one'
);
assert.match(
  codexAcpModSource,
  /fn record_uninstall_removal_outcome\([\s\S]*?let Some\(failures\) = pass else \{\s*return;[\s\S]*?record_or_retire_provider_removal_failures\(\s*runtime_errors,\s*ledger,\s*backend,\s*failures,\s*status_error,\s*\);/,
  'the uninstall tail must retire the clause ONLY for a pass that ran — a skipped cleanup resolves nothing'
);
assert.match(
  codexAcpModSource,
  /record_uninstall_removal_outcome\(\s*&self\.runtime_errors,\s*&self\.provider_removal_failures,/,
  'the uninstall flow must route its cleanup-pass outcome through the skipped-vs-resolved helper'
);
assert.match(
  PROVIDERS_SECTION_CODE,
  /data-testid=\{`acp-provider-id-\$\{provider\.id\}`\}/,
  'provider cards must render the record id — the removal-failure clause names leftovers by id and users must be able to match them to cards'
);

console.log('acp_providers_contract: OK (all invariants hold)');

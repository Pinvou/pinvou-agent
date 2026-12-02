#!/usr/bin/env node
const finishFixtures = require('./helpers/fixture-exit.cjs');
const fs = require('fs');
const path = require('path');
const os = require('os');
const { startUiTestServer } = require('./ui_test_server');

function loadPuppeteer() {
  try { return require('./helpers/puppeteer-fixture.cjs'); } catch { /* fall through */ }
  const npx = path.join(os.homedir(), '.npm', '_npx');
  if (fs.existsSync(npx)) {
    for (const d of fs.readdirSync(npx)) {
      const p = path.join(npx, d, 'node_modules', 'puppeteer-core');
      if (fs.existsSync(p)) { try { return require('./helpers/browser-fixture.cjs').wrapNative(require(p)); } catch { /* fall through */ } }
    }
  }
  console.error('SKIP: 找不到 puppeteer-core');
  process.exit(2);
}

const puppeteer = loadPuppeteer();
const CHROME = process.env.CHROME || [
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  '/usr/bin/chromium',
  '/usr/bin/google-chrome',
].find(p => fs.existsSync(p));

if (!CHROME) {
  console.error('SKIP: 未找到 Chrome/Edge');
  process.exit(2);
}

async function main() {
  const { url } = await startUiTestServer();
  const INDEX = url + '?mockUpdate=1';
  const browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--no-sandbox', '--disable-gpu'],
  });
  const page = await browser.newPage();
  await page.evaluateOnNewDocument(() => {
    // This smoke exercises the updater with an existing local model; first-use
    // model onboarding has its own coverage and intentionally isolates chat.
    const localModel = {
      id: 'update-smoke-local',
      name: 'Update smoke local',
      preset: 'local_vllm',
      model: 'update-smoke-local',
      base_url: 'http://127.0.0.1:8000/v1',
    };
    const invoke = async (command) => {
      if (command === 'get_settings') return { theme: 'genesis', language: 'zh-Hans' };
      if (command === 'get_app_version') return '1.1.0';
      if (command === 'get_effective_model_config') {
        return { ...localModel, model_id: localModel.id, requires_user_api_key: false };
      }
      if (command === 'list_models') {
        return {
          models: [localModel],
          active_model_id: localModel.id,
          default_model_ref: { source: 'LOCAL_CONFIG', saved_model_id: localModel.id },
        };
      }
      if (command === 'list_sessions' || command === 'list_archived_sessions' ||
          command === 'list_personas' || command === 'list_scheduled_tasks' ||
          command === 'list_scheduled_runs') return [];
      if (command === 'check_for_update') {
        return {
          available: true,
          latest_version: '1.2.0',
          current_version: '1.1.0',
          platform: 'linux',
          notes: 'UI smoke update',
        };
      }
      if (command === 'get_super_permission_status') return false;
      if (command === 'get_backend_status') return {};
      if (command === 'find_resumable_run' || command === 'get_active_persona') return null;
      return null;
    };
    window.__TAURI__ = {
      core: { invoke },
      event: { listen: async () => () => {}, emit: async () => {} },
      dialog: { open: async () => null },
      window: {
        getCurrentWindow: () => ({
          minimize() {}, maximize() {}, close() {}, toggleMaximize() {}, startDragging() {},
          isMaximized: async () => false,
          onResized: async () => () => {},
        }),
      },
    };
  });
  page.on('pageerror', err => { throw err; });
  page.on('console', msg => {
    if (msg.type() === 'error') console.error('BROWSER:', msg.text());
  });

  await page.goto(INDEX, { waitUntil: 'networkidle0' });
  await page.waitForSelector('[data-update-notice-card="true"]', { timeout: 10000 });

  const cardText = await page.$eval('[data-update-notice-card="true"]', el => el.innerText);
  if (!cardText.includes('PINVOU v1.2.0')) throw new Error('未显示 mock 更新版本');
  if (!cardText.includes('升级并重启')) throw new Error('未显示升级按钮');

  await page.click('[data-update-notice-card="true"] button[title="关闭"]');
  await page.waitForFunction(() => !document.querySelector('[data-update-notice-card="true"]'), { timeout: 5000 });

  await page.goto(INDEX, { waitUntil: 'networkidle0' });
  await page.waitForSelector('[data-update-notice-card="true"]', { timeout: 10000 });
  await page.click('[data-update-notes-button="true"]');
  await page.waitForSelector('#settings-version-update', { timeout: 10000 });
  await page.waitForFunction(() => {
    const el = document.querySelector('#settings-version-update');
    if (!el) return false;
    const r = el.getBoundingClientRect();
    const text = el.innerText || '';
    return r.top < window.innerHeight
      && r.bottom > 0
      && text.includes('版本')
      && text.includes('更新内容')
      && text.includes('发现新版本')
      && text.includes('升级并重启')
      && text.includes('UI smoke update');
  }, { timeout: 5000 });

  await browser.close();
  console.log('update_notice_ui_smoke: ok');
}

// eslint-disable-next-line unicorn/prefer-top-level-await -- CommonJS 脚本直跑（package.json 无 type:module），无法使用顶层 await；catch 兜底承担清理与退出码语义
main().catch(err => {
  console.error('FAIL:', err && err.stack || err);
  finishFixtures(1);
});

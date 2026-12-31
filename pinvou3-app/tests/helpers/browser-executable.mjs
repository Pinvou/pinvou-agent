import fs from 'node:fs';
import path from 'node:path';

// Shared smoke discovery. An explicit executable remains authoritative: a bad
// override must fail at launch rather than silently exercising another browser.
const posixCandidates = [
  '/snap/bin/chromium', '/usr/bin/chromium', '/usr/bin/chromium-browser',
  '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
  '/Applications/Chromium.app/Contents/MacOS/Chromium',
];

const windowsBrowsers = [
  ['Google', 'Chrome', 'Application', 'chrome.exe'],
  ['Microsoft', 'Edge', 'Application', 'msedge.exe'],
];

// Windows install roots are environment-driven so a per-user install
// (%LOCALAPPDATA%) or a relocated %ProgramFiles% is still discovered; the
// literals only keep the machine-wide defaults when the variable is unset.
// path.win32 keeps the separators stable when this runs on a POSIX host.
function windowsCandidates(env) {
  const roots = [
    env.ProgramFiles || 'C:\\Program Files',
    env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)',
  ];
  if (env.LOCALAPPDATA) roots.push(env.LOCALAPPDATA);
  return roots.flatMap((root) => windowsBrowsers.map((parts) => path.win32.join(root, ...parts)));
}

export function findBrowserExecutable({ env = process.env, exists = fs.existsSync } = {}) {
  return env.CHROME || env.CHROMIUM || env.PUPPETEER_EXECUTABLE_PATH
    || [...windowsCandidates(env), ...posixCandidates].find(exists);
}

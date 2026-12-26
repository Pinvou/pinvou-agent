import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const overlaySource = await readFile(
  new URL('../src/features/attachments/AttachmentDropOverlay.jsx', import.meta.url),
  'utf8',
);
const chatViewSource = await readFile(
  new URL('../src/features/chat/ChatView.jsx', import.meta.url),
  'utf8',
);
const codexViewSource = await readFile(
  new URL('../src/features/codex/CodexAcpView.jsx', import.meta.url),
  'utf8',
);
const dropHookSource = await readFile(
  new URL('../src/features/attachments/useAttachmentDrop.js', import.meta.url),
  'utf8',
);
const composerDropOverlaySource = await readFile(
  new URL('../src/features/attachments/ComposerAttachmentDropOverlay.jsx', import.meta.url),
  'utf8',
);
const tauriBridgeSource = await readFile(
  new URL('../src/platform/tauri/bridge.js', import.meta.url),
  'utf8',
);
const tauriAttachmentBridgeSource = await readFile(
  new URL('../src/platform/tauri/bridge/artifacts.js', import.meta.url),
  'utf8',
);
const tauriChatBridgeSource = await readFile(
  new URL('../src/platform/tauri/bridge/chat.js', import.meta.url),
  'utf8',
);
const webDomainAdapterSource = await readFile(
  new URL('../src/platform/web/bridge/domain-adapter.js', import.meta.url),
  'utf8',
);
const tauriConfigSource = await readFile(
  new URL('../src-tauri/tauri.conf.json', import.meta.url),
  'utf8',
);
const desktopUploadSource = await readFile(
  new URL('../src-tauri/src/features/files/attachment_upload.rs', import.meta.url),
  'utf8',
);
const dropControllerSource = await readFile(
  new URL('../src/features/attachments/attachment-drop-controller.js', import.meta.url),
  'utf8',
);
assert.doesNotMatch(
  overlaySource,
  /desktop-dragged-file-icon|DesktopDraggedFileIcon/,
  'desktop must preserve the native operating-system drag image',
);
assert.match(overlaySource, /data-variant="desktop"/);
assert.match(overlaySource, /data-variant="web"/);
assert.match(
  overlaySource,
  /createPortal\(overlay, document\.body\)/,
  'Web drop feedback must escape ChatView stacking contexts and cover the viewport',
);
assert.match(chatViewSource, /ComposerAttachmentDropOverlay/);
assert.match(codexViewSource, /ComposerAttachmentDropOverlay/);
assert.match(dropHookSource, /PinvouAttachmentDropController/);
assert.match(composerDropOverlaySource, /useAttachmentDrop\(\{ enabled, onFiles \}\)/);
assert.doesNotMatch(chatViewSource, /bs\.attachmentDragActive/);
assert.equal(
  JSON.parse(tauriConfigSource).app.windows[0].dragDropEnabled,
  false,
  'Windows WebView2 default drag feedback requires the Tauri file-drop interceptor to be disabled',
);
assert.match(dropControllerSource, /dataTransfer\.dropEffect = "copy"/);
assert.match(tauriAttachmentBridgeSource, /ingest_draft_file_chunk/);
assert.match(tauriAttachmentBridgeSource, /adopt_draft_attachment/);
assert.match(tauriAttachmentBridgeSource, /cancel_draft_file_upload/);
assert.match(
  tauriChatBridgeSource,
  /function abandonPreparedAttachments\(\)[\s\S]*?discardManagedAttachment\(attachment\.result\)/,
  'switching sessions during draft adoption must release attachments already moved into the old session',
);
assert.equal(
  (tauriChatBridgeSource.match(
    /if \(composerSource\.deleted \|\| state\.activeSessionId !== sid\) \{\s*return abandonToOwnSession\(\);/g,
  ) || []).length,
  4,
  'every navigation-interrupted send branch must release attachments and route its return on the restore verdict (#406; round-8 M1 — refs-only resolves false so the caller keeps the chips armed), leaving no stale chip for the next session',
);
assert.equal(
  (tauriChatBridgeSource.match(/return abandonToOwnSession\(\);/g) || []).length,
  5,
  'all four navigation guards and the post-admission rejection branch must use the cleanup/restore helper',
);
assert.match(desktopUploadSource, /workspace\.join\("attachments"\)/);
assert.match(desktopUploadSource, /draft_attachment_workspace/);
assert.match(desktopUploadSource, /adopt_draft_upload/);
assert.doesNotMatch(
  tauriAttachmentBridgeSource,
  /onDragDropEvent/,
  'desktop must not reinstall the native Tauri handler that blocks WebView2 drag feedback',
);
for (const [name, bridgeSource] of [
  ['Tauri', tauriBridgeSource],
  ['Web', webDomainAdapterSource],
]) {
  assert.doesNotMatch(
    bridgeSource,
    /chat: \[[^\]]*"attachmentDragActive"/,
    `${name} chat state slice must not publish the dead attachmentDragActive flag`,
  );
}

console.log('attachment drop overlay contract tests passed');

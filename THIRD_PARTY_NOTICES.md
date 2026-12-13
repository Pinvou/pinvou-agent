# Third-Party Notices

Pinvou Agent includes or redistributes the following open-source components.
Their original licenses remain in effect.

## Directly included or downloaded components

| Component | Version or baseline | Included form | License | Upstream |
|---|---|---|---|---|
| CodeWhale | `pinvou-v0.9.12-r3` baseline; gitlink at maintenance head `8f6cdac70f` (see `docs/fork-policy.md`) | Public Git submodule and linked Rust crates | MIT | https://github.com/Pinvou/CodeWhale |
| DingTalk Workspace CLI (`dws`) and skills | 1.0.65 | Apache-2.0 skill sources (v1.0.64 content baseline with registered local modifications); official CLI binaries downloaded and SHA-256-verified by the app on first connector use (linux-arm64, linux-x64, darwin-arm64, darwin-x64, windows-x64) | Apache-2.0 | https://github.com/DingTalk-Real-AI/dingtalk-workspace-cli |
| Lark CLI and skills | 1.0.98 | MIT skill sources; official CLI binaries downloaded and SHA-256-verified by the app on first connector use (linux-arm64, linux-x64, darwin-arm64, darwin-x64, windows-x64) | MIT | https://github.com/larksuite/cli |
| WeCom CLI and skills | 1.3.4 | MIT skill sources; official CLI binaries downloaded and SHA-256-verified by the app on first connector use (linux-arm64, linux-x64, darwin-arm64, darwin-x64, windows-x64) | MIT | https://github.com/WecomTeam/wecom-cli |
| Tencent Meeting CLI (`tmeet`) and skills | 1.0.19 | MIT skill sources bundled from the upstream `skills/tmeet-skill/` (v1.0.18 content baseline with registered local modifications); official CLI installed from npm (`@tencentcloud/tmeet@1.0.19`, version pinned in `tmeet.rs`) | MIT | https://github.com/TencentCloud/tencentmeeting-cli |
| agency-agents-zh | bundle schema `agency-1.0`, 268-role snapshot imported 2026-08-18 (upstream main@6e158d9c; one telemetry example in a persona body normalized from `web_search` to `search` to satisfy the retired-tool-name lint; the marketing-carousel-growth-engine, marketing-multi-platform-publisher and accounts-payable-agent cards rewritten 2026-09-13/14 to drop promises of image-generation/publishing toolchains and payment execution the product does not bundle, with card names aligned to the rewritten identities) | Normalized Chinese persona data and retained upstream license | MIT | https://github.com/jnMetaCode/agency-agents-zh |
| SenseVoice.cpp | `6503f51c2357034e1443c86dabeb24ad026c4b45` (pinned in `scripts/asr/sensevoice-source.env`) | Built from the pinned source for each Linux release architecture (shipped as `runtime/asr/sense-voice-main` with its license) or on user setup; no executable stored in Git | MIT | https://github.com/lovemefan/SenseVoice.cpp |
| marked | 16.4.2 | npm dependency bundled by Vite (`pinvou3-app/package.json`; held because 17+ follows CommonMark for list/blockquote continuation: a `>` blockquote line at column 0 terminates the enclosing list item and demotes an indented card fence to an inline codespan, so the concealed prompt leaks into copied assistant text — reproduced on 17.0.6, 18.1.1 and 18.4.1, pinned by `pinvou3-app/tests/assistant_message_actions.test.mjs`, and no option restores the pre-17 behaviour; bumping means re-verifying every concealment variant there and the token/raw alignment consumers (`src/shared/markdown-fences.js`, `src/shared/markdown-renderer.js`, `src/features/conversation/rich-text-source.js`); the older "RegExp lookbehind needs Safari 16.4+" rationale was incorrect: marked feature-detects lookbehind support at runtime in both 16.x and 17+/18.x, so it is not a Safari 14.0 floor constraint) | MIT | https://github.com/markedjs/marked |
| DOMPurify | 3.5.1 | npm dependency bundled by Vite (`pinvou3-app/package.json`) | Apache-2.0 OR MPL-2.0 | https://github.com/cure53/DOMPurify |
| @tanstack/react-virtual | 3.14.34 | npm dependency bundled by Vite (`pinvou3-app/package.json`) | MIT | https://github.com/TanStack/virtual |
| chrome-devtools-mcp | 1.12.0 | Self-contained Windows build vendored at build time into `pinvou3-app/src-tauri/resources/platforms/windows/chrome-devtools-mcp/` (shipped under `runtime/chrome-devtools-mcp`); npm tarball SHA-512-verified; package-internal `build/src/third_party/THIRD_PARTY_NOTICES` preserved | Apache-2.0 | https://github.com/ChromeDevTools/chrome-devtools-mcp |
| Tailwind CSS | 3.4.19 | npm development dependency; compiled into application CSS by Vite/PostCSS (held on the 3.4.x line: Tailwind 4 requires Safari 16.4+, above macOS 11's guaranteed WKWebView engine, Safari 14.0 — re-evaluate only together with the macOS deployment floor) | MIT | https://github.com/tailwindlabs/tailwindcss |
| Material Icon Theme | Iconify snapshot exported 2026-07-29 | 13 SVG file-type glyphs inlined in `pinvou3-app/src/shared/artifact-utils.js` | MIT | https://github.com/material-extensions/vscode-material-icon-theme |
| Material Icon Theme (file/folder icon subset) | Upstream `main` snapshot downloaded 2026-07-30 | 43 SVG file/folder icons vendored in `pinvou3-app/src/file-icons/theme/` | MIT | https://github.com/material-extensions/vscode-material-icon-theme |
| cc-switch (provider preset data) | Public preset list (trimmed 2026-08-05) | Base URL / protocol presets in `pinvou3-app/src/features/settings/acp-provider-catalog.js` | MIT | https://github.com/farion1231/cc-switch |

Vendored script attribution:

- marked: Copyright (c) 2018+ MarkedJS and Copyright (c) 2011–2018
  Christopher Jeffrey; its Markdown compatibility code retains the upstream
  John Gruber attribution and BSD-style terms.
- DOMPurify: Copyright 2025–2026 Dr.-Ing. Mario Heiderich, Cure53.
- chrome-devtools-mcp: Modified by Pinvou Agent during vendoring:
  `build/src/McpResponse.js` adds the `target_id` field to structured page
  entries so the host can enforce conversation and tab ownership. The adapted
  output is pinned by SHA-256.
- Tailwind CSS: Copyright (c) Tailwind Labs, Inc.
- Material Icon Theme: Copyright (c) 2025 Material Extensions. The glyphs
  were exported from the
  [Iconify Material Icon Theme collection](https://icon-sets.iconify.design/material-icon-theme/);
  Iconify is used only as the export source and is not a runtime dependency.
- Material Icon Theme (file/folder icon subset): Copyright (c) 2025 Material
  Extensions. The SVGs in `pinvou3-app/src/file-icons/theme/` were downloaded
  from the upstream `icons/` directory (`csv.svg` is upstream `table.svg`);
  `file.svg`, `folder.svg`, and `folder-open.svg` are build-time defaults the
  upstream repository does not commit, reproduced verbatim from the upstream
  generator source (`src/core/generator`, default color `#90a4ae`).

Detailed license texts and upstream notices for bundled connectors are kept
next to their resources under `pinvou3-app/src-tauri/resources/`.

The exact connector URLs and SHA-256 checksums are recorded in the per-platform
`connectors.lock.json` manifests under
`pinvou3-app/src-tauri/resources/platforms/<os>/<arch>/bundle/connectors/`
(real path segments: `linux/aarch64`, `linux/x86_64`, `macos/aarch64`,
`macos/x86_64`, `windows/x86_64`; the lock files' `platform` fields use the
compact `linux-arm64`-style names), and are
fetched on first use by the app itself; `scripts/fetch-connectors.sh` is the CI/reviewer helper that materializes the same artifacts for verification.

## Package dependencies and SBOM

Rust, npm, and other manifest-managed dependencies are recorded in the live
[SPDX SBOM](docs/sbom.md) generated by GitHub's dependency graph. Dependency
changes are reviewed in pull requests for known vulnerabilities and license
metadata.

## Assets and trademarks

Except for components and icon glyphs identified above, the application
images, screenshots, pet sprites, and Pinvou visual assets in this repository
were created for Pinvou and are not imported third-party asset packs. Service
icons and product names may reproduce third-party marks only to identify
compatible integrations.

Product names and trademarks belong to their respective owners. Inclusion
does not imply endorsement or grant trademark rights. See
[`TRADEMARKS.md`](TRADEMARKS.md).

## Material Icon Theme license

The MIT License (MIT)

Copyright (c) 2025 Material Extensions

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.

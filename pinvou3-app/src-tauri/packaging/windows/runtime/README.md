# Windows 独立运行时

Windows 大型运行时存放在独立的公开仓库，不直接提交到主仓库的 `resources/` 或 `packaging/`。主仓库只保留：

- `../../../config/platforms/windows/runtime/x86_64.lock.json`：锁定 runtime submodule commit 和 manifest SHA-256；
- `scripts/resolve-runtime.ps1`：校验 submodule、manifest、ZIP 内部清单，原子 staging 并生成 runtime descriptor；
- `scripts/stage-runtime.ps1`：供构建入口调用的轻量包装；
- `scripts/init-submodule.ps1`：初始化 runtime submodule checkout，并下载固定 Release 附件；
- `scripts/release-assets.ps1`：校验 manifest 和附件 SHA256，复用或修复独立内容缓存；
- `scripts/stage-onnx-runtime.ps1`：为开发启动展开 ONNX Runtime 组件；
- `scripts/test-onnx-runtime.ps1`：验证 ONNX Runtime staging 产物。

发布机构建前执行：

```powershell
npm run runtime:windows:init
npm run runtime:windows:validate
npm run runtime:windows:stage
npm run test:windows-runtime-manifest
```

Windows desktop development requires a one-time `npm run runtime:windows:init:onnx`.
It initializes the pinned runtime checkout but downloads only the ONNX Runtime
Release asset. `npm run dev` then verifies and expands only that component into
`target/windows-runtime/<commit>-<manifest-sha>-onnx-dev/` and reuses the
fingerprinted result on later starts.

`runtime:windows:init` 只在当前 checkout 与主仓库 gitlink 不一致时更新 runtime submodule；gitlink 未变化时直接复用。
submodule checkout 显式禁用 LFS smudge，只取得被锁定的 Git 元数据和 manifest。
脚本先校验 manifest SHA256，再从同仓库的 `runtime-<完整 commit>` Release 下载对应附件；
不使用 `latest`，不调用 `git lfs pull`。每个附件必须同时匹配 manifest 的大小和 SHA256，
同名附件被替换或下载不完整都会失败，已验证文件会保留。归档版本和 gitlink 保持不变。
缓存位于 `target/windows-runtime/release-assets/<sha256>`，命中时重新核对内容；损坏缓存会重新下载。
下载器显式遵循 `HTTPS_PROXY` 和 `NO_PROXY`，兼容不会自动采用这些环境变量的 .NET Framework。
代理仅改变网络路由，目标与重定向仍须为批准的 GitHub HTTPS 端点，附件大小和 SHA256 校验保持不变。
`HTTPS_PROXY` 为 `http://` 时直接走 `HttpClient`；为 `https://` 时，Windows PowerShell 5.1（.NET Framework）
因不支持 `https://` 代理而使用内置手动 CONNECT 隧道（仅支持 Basic 代理认证；遇到 Digest/Negotiate 等非 Basic
挑战会在 407 错误中列出 scheme 并失败，不回显 realm 或凭据），PowerShell 7+（pwsh）则由原生 `HttpClient`
处理 `https://` 代理。崩溃残留的 `.download-*` 临时文件按最后写入时间超过 24 小时由下次同步在缓存根目录非递归清理
（不跟随 reparse point，清理失败不阻塞同步）。下载或校验中途失败会删除未完成的临时/目标残留文件。
`-ForceDownload` 强制重新下载，旧参数 `-ForceLfsPull` 作为兼容别名保留。
不得把 `.git/modules/private-runtimes/windows/lfs/objects` 作为独立缓存路径。
Jenkins 只恢复 `pinvou3-app/src-tauri/target/windows-runtime`，不恢复部分 submodule gitdir。
脚本输出 `pinvou3-windows-runtime-v6-<commit>-<lock-sha-prefix>` 形式的缓存键。

校验内容包括 submodule commit、gitlink、origin URL、工作树状态、manifest SHA-256、文件大小与 SHA-256，以及受管理 ZIP 解压后的逐文件清单。`stagedFiles` 对应 payload 已复制、各组件已展开且按需分发的 ASR 主模型已移除，派生文件尚未生成且 payload 尚未清理的生命周期快照；缺失或多余文件都会导致校验失败。完整 staging 还会自动枚举所有声明 Windows Python 依赖的内置 MCP，核对暂存基础 Python ABI、target 绑定的锁 hash 及每个 wheel 的 PEP 425 标签（不预装第三方包），避免升级 Python 后沿用不兼容 wheel 锁。

首次完整校验后，脚本会在 `target/windows-runtime/.verified-lock` 记录 runtime commit、manifest SHA-256、lock 文件
SHA-256、目标平台和 resolver schema，作为 submodule 源校验的元数据缓存：Stage 模式命中时只按 lock 复核源文件大小，
跳过逐文件 SHA-256；Validate 模式仍对全部锁定源文件重新哈希；lock 文件或 submodule 身份变化都会使该缓存失效。
staging 同时生成包含全部暂存文件路径、大小和 SHA-256 的 `.stage-manifest.json`，其摘要绑定到 staging marker。
Windows PowerShell 5.1 的 `ConvertTo-Json`/`ConvertFrom-Json` 会把 `JavaScriptSerializer.MaxJsonLength` 提高到
`Int32.MaxValue`，不存在固定 ~2 MB 的 JSON cmdlet 上限（当前锁定 `stagedFiles` 为 2,145 个文件，序列化后约
0.43-0.62 MB）。复用判定由 `Test-StageManifest` 按 schema 版本、源身份（commit/manifest/lock/target）及逐文件
path/bytes/sha256 一致性比较决定，不按清单文件字节大小拒绝复用，因此清单超过 2 MB 时也不会陷入每次全量重建。
后续构建必须按主仓库 lock 锁定的 runtime manifest
`stagedFiles` 重新校验完整文件集合与内容哈希，并校验 runtime descriptor 和 overlay；全部一致时才跳过重复展开与复制。
任一输入或暂存产物变化、使用 `-Force`，都会重新执行源文件 SHA-256 校验并原子重建 staging。runtime descriptor、
Tauri overlay 和 ONNX 开发 descriptor 以临时文件加原子替换写入，避免并发或中断留下半写文件；同一工作区的 resolver
调用通过 `target/windows-runtime/.resolver.lock` 串行化（等待方最多阻塞 120 秒，超时失败重试即可），避免并发覆盖缓存。

ASR 安装资源只内置 `fsmn-vad.gguf`、wrapper 和 SenseVoice backend；`sensevoice-small-*` 识别模型由应用按需下载，不进入安装包。

验证后的运行时写入：

```text
src-tauri/target/windows-runtime/<commit>-<manifest-sha>/
```

生成的 Tauri overlay 位于 `src-tauri/target/windows-runtime/tauri.generated.conf.json`，构建工具路径和安装器输入由同目录的
`runtime-descriptor.json` 描述。ASR 主模型采用首次启用时下载策略，不进入安装资源映射；descriptor 将 VC Runtime 指向
已验证的 stage payload，再由 NSIS installer adapter 按目标原子复制。公共 `tauri.conf.json` 不引用大型运行时资源，因此未初始化 runtime submodule 时仍可执行 `cargo check`。

`PINVOU3_WINDOWS_RUNTIME_ROOT` 只用于本地迁移或故障排查，且目标仓库的 commit 必须与 lock 完全一致；正式 CI 和发布始终使用 submodule 默认路径。

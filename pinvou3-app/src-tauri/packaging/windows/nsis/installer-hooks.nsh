!define PINVOU_VC_REDIST_MIN_MAJOR 14
!define PINVOU_VC_REDIST_MIN_MINOR 51
!define PINVOU_VC_REDIST_MIN_BUILD 36247
!define PINVOU_VC_REDIST_MIN_REVISION 0

; ${__FILEDIR__} inside !macro bodies keeps the insertion-site value (the
; bundler renders installer.nsi under the cargo target dir's nsis/<arch>), so
; anchor this hooks directory once at file level, where ${__FILEDIR__} is
; still this file's directory. Both the committed base hooks
; (packaging/windows/nsis) and the staged generated copy
; (target/release/nsis-stage) sit exactly three directories below src-tauri,
; so ${PINVOU_HOOKS_DIR}\..\..\.. always resolves to src-tauri.
!define PINVOU_HOOKS_DIR "${__FILEDIR__}"

!macro NSIS_HOOK_PREINSTALL
  ; This leg runs the admin-requiring machine preflight and the VC++ install
  ; and is intentionally unconditional: tauri.conf.json pins installMode to
  ; perMachine. Flipping installMode to currentUser/both without gating this
  ; leg (same hazard documented at the runtime-environment guard below) would
  ; abort non-elevated installs at the preflight.
  DetailPrint "Checking Microsoft Visual C++ Redistributable 2015-2022 (x64)..."

  SetRegView 64
  ClearErrors
  ReadRegDWORD $0 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Installed"
  IfErrors pinvou_vc_redist_install
  IntCmp $0 1 pinvou_vc_redist_check_major pinvou_vc_redist_install pinvou_vc_redist_install

pinvou_vc_redist_check_major:
  ClearErrors
  ReadRegDWORD $1 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Major"
  IfErrors pinvou_vc_redist_install
  IntCmpU $1 ${PINVOU_VC_REDIST_MIN_MAJOR} pinvou_vc_redist_check_minor pinvou_vc_redist_install pinvou_vc_redist_ready

pinvou_vc_redist_check_minor:
  ClearErrors
  ReadRegDWORD $2 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Minor"
  IfErrors pinvou_vc_redist_install
  IntCmpU $2 ${PINVOU_VC_REDIST_MIN_MINOR} pinvou_vc_redist_check_build pinvou_vc_redist_install pinvou_vc_redist_ready

pinvou_vc_redist_check_build:
  ClearErrors
  ReadRegDWORD $3 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Bld"
  IfErrors pinvou_vc_redist_install
  IntCmpU $3 ${PINVOU_VC_REDIST_MIN_BUILD} pinvou_vc_redist_check_revision pinvou_vc_redist_install pinvou_vc_redist_ready

pinvou_vc_redist_check_revision:
  ClearErrors
  ReadRegDWORD $4 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Rbld"
  IfErrors pinvou_vc_redist_install
  IntCmpU $4 ${PINVOU_VC_REDIST_MIN_REVISION} pinvou_vc_redist_ready pinvou_vc_redist_install pinvou_vc_redist_ready

pinvou_vc_redist_install:
  DetailPrint "Installing Microsoft Visual C++ Redistributable 2015-2022 (x64)..."
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=$PLUGINSDIR\VC_redist.x64.exe" "${PINVOU_HOOKS_DIR}\..\..\..\target\windows-runtime\nsis\vc_redist\VC_redist.x64.exe"
  File "/oname=$PLUGINSDIR\pinvou-vcredist-temp-preflight.ps1" "${PINVOU_HOOKS_DIR}\..\..\..\packaging\windows\nsis\vcredist-temp-preflight.ps1"
  nsExec::ExecToStack 'powershell -NoProfile -ExecutionPolicy Bypass -File "$PLUGINSDIR\pinvou-vcredist-temp-preflight.ps1"'
  Pop $6
  Pop $7
  ${If} $6 != 0
    SetRegView lastused
    DetailPrint "VC++ prerequisite temp preflight failed: $7"
    MessageBox MB_ICONSTOP|MB_OK "无法修复 Microsoft Visual C++ 运行库所需的系统临时目录。请确认以管理员身份安装，并检查安全策略或杀毒软件是否阻止了安装程序脚本。$\r$\nFailed to repair the Windows Installer temporary directories: $7. Verify the install is elevated and that security policy or antivirus is not blocking installer scripts.$\r$\nMicrosoft Visual C++ ランタイムに必要なシステム一時ディレクトリを修復できませんでした。管理者としてインストールされているか確認し、セキュリティポリシーやウイルス対策ソフトがインストーラースクリプトをブロックしていないか確認してください（詳細: $7）。" /SD IDOK
    Abort
  ${EndIf}
  DetailPrint "$7"
  System::Call 'Kernel32::SetEnvironmentVariableW(w "TEMP", w "$WINDIR\Temp") i.r8'
  System::Call 'Kernel32::SetEnvironmentVariableW(w "TMP", w "$WINDIR\Temp") i.r8'
  SetOutPath "$INSTDIR"
  ClearErrors
  ExecWait '"$PLUGINSDIR\VC_redist.x64.exe" /install /quiet /norestart /log "$WINDIR\Temp\Pinvou3-vcredist.log"' $5
  IfErrors pinvou_vc_redist_exec_failed

  IntCmp $5 0 pinvou_vc_redist_ready 0 0
  IntCmp $5 3010 pinvou_vc_redist_reboot 0 0
  ; 1638 = ERROR_PRODUCT_VERSION ("another version of this product is
  ; already installed"): for the VC++ redistributable this fires when a
  ; newer runtime is present, so continue without touching it. This
  ; outcome is reachable when the registry version values above are stale
  ; or missing while a newer runtime is actually installed - aborting here
  ; would leave the machine un-installable despite an adequate runtime.
  IntCmp $5 1638 pinvou_vc_redist_ready 0 0
  IntCmp $5 1632 pinvou_vc_redist_temp_failed 0 0
  IntCmp $5 -2147023264 pinvou_vc_redist_temp_failed 0 0
  IntCmp $5 1641 pinvou_vc_redist_reboot pinvou_vc_redist_exit_failed pinvou_vc_redist_exit_failed

pinvou_vc_redist_exec_failed:
  SetRegView lastused
  DetailPrint "Microsoft Visual C++ Redistributable installer could not be started."
  MessageBox MB_ICONSTOP|MB_OK "无法启动 Microsoft Visual C++ Redistributable 安装程序。$\r$\nMicrosoft Visual C++ Redistributable installer could not be started.$\r$\nMicrosoft Visual C++ Redistributable のインストーラーを起動できませんでした。" /SD IDOK
  Abort

pinvou_vc_redist_temp_failed:
  SetRegView lastused
  DetailPrint "Microsoft Visual C++ Redistributable still cannot access Windows Installer temporary directories (exit code: $5; 1632 / 0x80070660)."
  MessageBox MB_ICONSTOP|MB_OK "Windows Installer 仍无法访问系统临时目录（错误 1632 / 0x80070660）。请释放系统盘空间，检查系统临时目录权限，重启 Windows 后重试。日志：$WINDIR\Temp\Pinvou3-vcredist.log$\r$\nWindows Installer cannot access its temporary directories. Free space on the system drive, check temporary-directory permissions, restart Windows, and retry. Log: $WINDIR\Temp\Pinvou3-vcredist.log$\r$\nWindows Installer がシステム一時ディレクトリにアクセスできません（エラー 1632 / 0x80070660）。システムドライブの空き容量を確保し、一時ディレクトリのアクセス権限を確認したうえで Windows を再起動してから再試行してください。ログ: $WINDIR\Temp\Pinvou3-vcredist.log" /SD IDOK
  Abort

pinvou_vc_redist_exit_failed:
  SetRegView lastused
  DetailPrint "Microsoft Visual C++ Redistributable installation failed. Exit code: $5"
  MessageBox MB_ICONSTOP|MB_OK "Microsoft Visual C++ Redistributable 安装失败。退出代码：$5$\r$\nMicrosoft Visual C++ Redistributable installation failed. Exit code: $5$\r$\nMicrosoft Visual C++ Redistributable のインストールに失敗しました。終了コード: $5" /SD IDOK
  Abort

pinvou_vc_redist_reboot:
  DetailPrint "Microsoft Visual C++ Redistributable requested a reboot."
  SetRebootFlag true

pinvou_vc_redist_ready:
  SetRegView lastused
  DetailPrint "Microsoft Visual C++ Redistributable 2015-2022 (x64) is ready."
!macroend

; Configure the machine-wide bundled-runtime environment after install and
; remove it on uninstall, mirroring wix/python-node-path.wxs for the MSI
; target (same variable, value, and machine scope). Failure contracts differ
; by leg: install aborts (MSI Environment writes roll back), uninstall warns
; and continues (MSI would roll the whole uninstall back) so one stale
; registry value can never strand a user or block removal; runtime-env.ps1
; additionally only clears the value while it points at this install.
!macro PinvouRunRuntimeEnv Mode FailHard
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=$PLUGINSDIR\pinvou-runtime-env.ps1" "${PINVOU_HOOKS_DIR}\..\..\..\packaging\windows\nsis\runtime-env.ps1"
  ; Hand $INSTDIR to the script through the environment instead of the
  ; command line: a quoted argument whose value ends in a backslash
  ; (drive-root installs) swallows the closing quote during Windows
  ; argument parsing, so PowerShell would bind a corrupted path.
  System::Call 'Kernel32::SetEnvironmentVariableW(w "PINVOU_INSTALL_DIR", w "$INSTDIR") i.r8'
  nsExec::ExecToStack 'powershell -NoProfile -ExecutionPolicy Bypass -File "$PLUGINSDIR\pinvou-runtime-env.ps1" -Mode ${Mode}'
  Pop $6
  Pop $7
  ${If} $6 != 0
    DetailPrint "Bundled runtime environment update failed: $7"
    MessageBox MB_ICONSTOP|MB_OK "无法更新内置运行时环境（PINVOU3_PYTHON）：$7。请确认安装脚本未被安全软件阻止。$\r$\nFailed to update the bundled runtime environment (PINVOU3_PYTHON): $7. Verify that security software is not blocking installer scripts.$\r$\n組み込みランタイム環境（PINVOU3_PYTHON）を更新できませんでした：$7。セキュリティソフトによってインストールスクリプトがブロックされていないか確認してください。" /SD IDOK
    !if "${FailHard}" == "true"
      Abort
    !endif
  ${EndIf}
  DetailPrint "$7"
  ; Deliberately no SetOutPath "$INSTDIR" here: on the uninstall leg the
  ; template has already removed $INSTDIR, and SetOutPath would recreate it.
!macroend

; Both hooks are perMachine-only; config/platforms/windows/tauri.conf.json
; pins installMode to perMachine. If "both" is ever enabled, a user-chosen
; per-machine install (HKLM) would silently skip the env configuration.
!macro NSIS_HOOK_POSTINSTALL
  !if "${INSTALLMODE}" == "perMachine"
    DetailPrint "Configuring the bundled runtime environment (PINVOU3_PYTHON)..."
    !insertmacro PinvouRunRuntimeEnv Install true
  !endif
!macroend

; Remove the prompting user's application data behind the delete-app-data
; checkbox. The uninstaller runs elevated, and under over-the-shoulder
; elevation (a standard user supplies different admin credentials) the
; shell constants - $PROFILE, $APPDATA, $LOCALAPPDATA, like
; SetShellVarContext current - resolve against the elevation token's
; account, so deleting through them could wipe the admin's data instead of
; the prompting user's (the MSI custom action runs Impersonate="yes" and
; stays correct). Resolve the interactive session owner's profile through
; pinvou-user-profile.ps1 (session-scoped, SID-matched, fail-closed) and
; derive every deletion target from the resolved path, and fail safe: when
; the owner cannot be determined unambiguously, keep the data and tell the
; user how to remove it manually instead of guessing a profile to wipe.
!macro PinvouDeleteInteractiveUserData
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=$PLUGINSDIR\pinvou-user-profile.ps1" "${PINVOU_HOOKS_DIR}\..\..\..\packaging\windows\nsis\pinvou-user-profile.ps1"
  ; Transport contract: the resolver prints ONLY ASCII - the resolved path
  ; encoded as lowercase hex of its UTF-16LE code units (four digits per
  ; unit) - so the exchange is lossless under every OEM code page (ASCII is
  ; a fixed point of all of them, including 65001) and no consumer-side
  ; text decoding is trusted. /OEM stays: on an ASCII payload it is an
  ; identity transform, and the separate-argument form is still required by
  ; the nsExec switch parser. On spawn failure nsExec pushes the literal
  ; "error", and LogicLib "=" is numeric ("error" parses as 0), so the
  ; guard must string-compare ("==").
  nsExec::ExecToStack /OEM 'powershell -NoProfile -ExecutionPolicy Bypass -File "$PLUGINSDIR\pinvou-user-profile.ps1"'
  Pop $8
  Pop $9
  ; Positional decode with per-unit validation: every four-digit unit is
  ; hex-parsed, re-encoded canonically with %04x, and compared back to its
  ; source before acceptance - an uppercase digit, a non-hex character, or
  ; an odd trailing length fails the round-trip. A decoded zero unit is
  ; rejected EXPLICITLY (U+0000 cannot appear in a Win32 path and would
  ; terminate the accumulator string; the canonical round-trip alone would
  ; not reject it - "0000" re-encodes to "0000" and the %c append silently
  ; contributes nothing, letting a spliced path pass). All malformed shapes
  ; land in the keep-data branch. Surrogate pairs for non-BMP characters
  ; (emoji) ride through as two ordinary units.
  StrCpy $R2 ""
  StrCpy $R6 0
  ${If} $8 == 0
  ${AndIf} $9 != ""
    StrLen $R0 $9
    IntOp $R1 $R0 % 4
    ${If} $R1 == 0
      StrCpy $R3 0
      ${While} $R3 < $R0
        StrCpy $R4 "$9" 4 $R3
        IntOp $R1 "0x$R4" + 0
        IntFmt $R5 "%04x" $R1
        ${If} $R5 != $R4
          ${ExitWhile}
        ${EndIf}
        ${If} $R1 == 0
          ${ExitWhile}
        ${EndIf}
        IntFmt $R5 "%c" $R1
        StrCpy $R2 "$R2$R5"
        IntOp $R3 $R3 + 4
      ${EndWhile}
      ${If} $R3 == $R0
      ${AndIf} $R2 != ""
        StrCpy $R6 1
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ${If} $R6 == 1
    ; Every target derives from the resolved profile: the two bundle-id
    ; app-data folders carry user data (the WebView2 profile with its
    ; localStorage/IndexedDB/cookies plus logs), not just caches, so they
    ; follow the resolved user - never the elevation token.
    RmDir /r "$R2\AppData\Roaming\${BUNDLEID}"
    RmDir /r "$R2\AppData\Local\${BUNDLEID}"
    RmDir /r "$R2\.pinvou3"
  ${Else}
    DetailPrint "Could not identify the interactive user's profile; their app data was kept (resolver: $8)."
    MessageBox MB_ICONEXCLAMATION|MB_OK "无法确认当前交互用户的用户目录，已保留其应用数据（~/.pinvou3 与应用数据目录）；如需删除请在您自己的账户下手动移除这些目录。$\r$\nCould not identify the interactive user's profile, so their application data (~/.pinvou3 and the app data folders) has been kept. To delete it, remove those folders manually under your own account.$\r$\n現在の対話ユーザーのプロファイルを特定できなかったため、そのアプリデータ（~/.pinvou3 とアプリデータフォルダー）は残しています。削除する場合はご自身のアカウントで手動で削除してください。" /SD IDOK
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !if "${INSTALLMODE}" == "perMachine"
    DetailPrint "Removing the bundled runtime environment (PINVOU3_PYTHON)..."
    !insertmacro PinvouRunRuntimeEnv Uninstall false
  !endif

  ; 社区 #873 回流后,opt-in delete-app-data 的全部目录删除统一由
  ; PinvouDeleteInteractiveUserData 宏承担(模板 checkbox 分支调用):
  ; over-the-shoulder 提权下 shell 常量跟随提权 token,必须经
  ; pinvou-user-profile.ps1 解析交互会话属主后按解析路径删除;本 hook
  ; 不再用 shell 常量删除。checkbox 条件仍与 MSI PINVOU_REMOVE_USER_DATA
  ; opt-in 契约一致。
!macroend

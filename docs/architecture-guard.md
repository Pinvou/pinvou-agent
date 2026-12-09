# 架构门禁

`scripts/architecture-guard.py` 检查 Rust、前端和平台适配边界。它只使用 Python
标准库，可在本地和 CI 中运行：

```bash
python scripts/architecture-guard.py
```

## 强制规则

- 前端 feature 不得 import `src/app`。
- `window.__TAURI__` / `globalThis.__TAURI__` 只能出现在 `src/platform`。
- 禁止通过 `navigator.userAgent`、`navigator.userAgentData` 或
  `navigator.platform` 判断平台。
- Rust feature 不得反向依赖 `app`。
- Rust `platform` 不得反向依赖 `app` 或 `features`。
- Rust feature 不得新增或扩大循环依赖，也不得增加现有循环内部的依赖边和引用。
- crate 根的 glob 导入（`use crate::x::*;` 形态）、crate 根别名的歧义
  跨文件解析、以及无法唯一归账的模块路径声明（`#[path]`/内联 `mod` 的
  歧义组合）逐一计数（`rust_crate_root_glob_imports` /
  `rust_crate_root_alias_ambiguous` / `rust_module_path_ambiguous`）：
  它们是词法解析器的可计数不确定性，登记上限内允许存量、新增即红
  （2026-12 随开放树重推导增补，扫描器换成逐词法解析器后可见）。
- 平台 `target_os` 分支应位于 platform adapter 或组合根；PowerShell、注册表、
  `xdg-open` 等实现细节应位于 platform adapter。合理例外按下文显式登记。
- `#[tauri::command]` 必须位于 `app/commands/` 路径下，`generate_handler!` 条目以
  `commands::`（或 `crate::app::commands::`）前缀引用。
- `resources/common` 不得混入 PE、ELF 等平台专属二进制。
- `pinvou-cli` crate 不得在代码中直接引用 `deepseek_tui::` 或 `tauri::`（注释文档
  除外；`use tauri as x`/glob 导入等别名形态同样被 `use` 语句规则拦截）：CLI 一律
  经由 `pinvou3_lib`（`features`/`platform` 公共面）触达 app，防止无头构建悄悄耦合
  GUI 栈或绕过 app 自身的分层（2026-09-13 随 PR #478 增补）。扫描范围是
  `pinvou-cli/crates/`（源码面；这是 tripwire 级规则，极端混淆形态不在其覆盖内）。
- **禁止 spawn 外部 `kill` 可执行文件执行进程组/进程树终止**（`Command::new("kill")`、
  `Path::new("kill")`、`connector_cli_command(_, "kill")` 等形态），组杀一律通过
  `libc::kill(2)` 直调（`platform::process::kill_process_tree` /
  `platform::os::kill_pid_tree`）。背景：procps-ng 4.0.4 会把 `kill -9 -<pgid>` 的
  合法负 pid 错解析成 `kill(-1)`，杀光当前用户全部进程（2026-09-04 实际事故）。
  此规则对所有 Rust 文件生效、无文件级例外：`kill_pid_tree` 的 Unix 实现收敛在
  `platform/os/posix.rs`（macOS 经 `unsupported.rs` 的 `cfg(unix)` re-export 使用），
  不得因「合约存根」豁免整个文件。

门禁只约束可以稳定、客观检测的架构边界，不以文件行数或仓库总代码量作为模块化
合规条件。模块是否需要拆分，应依据职责、依赖、状态耦合和独立测试能力，遵循根目录
`AGENTS.md` 的模块化开发公约进行评审。

## 显式例外

平台条件编译和平台实现细节规则允许少量、可评审的文件级例外。确有合理场景时，在
文件前 20 行内分别使用以下注释，并在 `--` 后写明具体理由：

```rust
// architecture-guard: allow-target-cfg -- 第三方类型仅在 Windows 目标存在
// architecture-guard: allow-platform-detail -- 此处只负责解析外部平台标识
```

例外必须保持最小范围并补充覆盖该场景的测试；缺少理由、位于文件头之外或仅为绕过
模块迁移而添加的标记不会被接受。`include!` 和 `#[path]` 本身不再作为架构违规；是否
合理由实际职责、依赖方向和生成代码边界判断。

## 历史基线

`scripts/architecture-baseline.json` 记录启用门禁时已经存在的架构债务。门禁不允许：

- 在新文件或新依赖边中出现同类违规；
- 增加现有违规数量；
- 新建或扩大 feature 依赖环。

修复历史债务后，必须在同一变更中下调或删除对应基线；否则门禁会报告基线过期并
失败。这使基线成为严格棘轮，已经删除的违规不能在后续变更中恢复。

PR CI 还会通过 `--base-ref` 对比目标分支中的基线。与旧实现只读目标分支的基线文件
不同，现在目标分支会由**本 PR 的扫描器**重新测量（`state_from_git`）：每条额度的
上限是目标分支在本扫描器下真实携带的债务。因此记录"本扫描器新可见但目标分支早已
存在"的债务可以通过；允许超过目标分支真实携带量的额度会失败；扫描器看不见的基线
条目也会 fail closed。移动或重命名基线文件不能绕过该棘轮——目标分支在默认路径仍
有基线时，门禁会拒绝把移动当作"首次引入基线"。首次在目标分支无任何基线时引入，
脚本会明确报告初始化并允许通过。

## 检测规则退役

检测规则不能静默删除：删除规则（连同其基线条目）在两种对比模式下都不会留下痕迹，
会让基线合法化的债务失去监控（round-4 审阅 MAJOR-1）。退役必须：

1. 在同一变更中把规则名加入 `scripts/architecture-guard.py` 的
   `RETIRED_DETECTION_RULES`（改名同样走退役路径：退役旧名，新名通过常规测量
   上限路径合法化）；
2. 在追加式台账 `scripts/architecture-retirements.json` 中登记该规则及其最后
   记录的债务计数。

门禁对退役状态做全方向校验：仍在实现的规则被列入退役会失败；退役没有台账记录
会失败；台账记录的规则被扫描器重新实现会失败；台账记录的规则在扫描器中缺席且
退役标记被移除（静默取消退役）也会失败。台账为追加式：规则的退役记录永久保留。

此外，套件中的规则普查测试
（`test_detection_rule_census_locks_scanner_and_baseline`）把扫描器规则注册表与
基线规则键同时锁死到一份受审阅的名册（测试文件中的 `CENSUS_DETECTION_RULES`）：
从扫描器、从基线、或从两者同时删除规则，都必须在同一受审变更中修改该名册。
边界说明：不带 `--base-ref` 的本地检查模式只对比本地基线，其"规则被删除"保护仅在
基线仍记录该规则时成立；CI 恒以 `--base-ref` 运行棘轮模式，对目标分支已记录的
规则兜底；本分支新增的规则在合并前由普查名册锚定，合并后由棘轮锚定。

查看当前扫描结果：

```bash
python scripts/architecture-guard.py --print-current
```

不要直接用该输出覆盖基线来绕过失败。清债时只能下调相关条目。若确需改变门禁政策，
必须作为独立架构决策修改规则和文档；单纯提高基线会被 CI 拒绝。

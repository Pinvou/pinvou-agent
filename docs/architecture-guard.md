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
  `use crate::app as host`、`use crate::features as domains` 等根模块别名
  （含分组、`self` / `super` 别名链和 `extern crate self`）按原始层级解析；
  crate 根真实顶层的私有或公开 `use`（含无 `crate::` 前缀）及
  `extern crate self as ...` 导出的别名也会跨文件追踪；函数、内联模块和
  未调用的宏定义体不作为根别名，无法静态展开的根宏调用会明确报不确定项。
  raw identifier 也归一到同一模块名；`self` / `super` 按真实模块路径
  （`mod.rs`、普通 `.rs`、`#[path] mod` 与内联模块）解析，`as _` 仍计入
  导入路径的依赖。仅导入 `app` / `features` 等根模块本身也算依赖；
  feature 根模块导入和解析到 crate 层级根的 glob 导入因无法静态确定具体依赖而拒绝，
  普通测试子模块的 `use super::*` 不在此列。`cfg_attr` 中所有可能的 `path`
  分支均检查；无法唯一定位的内联 `#[path]`、动态或扫描树外的 `include!` / `path`
  会按不确定模块路径报错，不会退回到磁盘目录猜测。经 `include!` / `#[path]`
  映射的文件按声明所在的模块归属计算依赖边，而非按其磁盘父目录。
  修正导入解析后识别出的既有环按引用次数登记；测试源码依赖也纳入图，
  增加同一依赖的引用或扩大环会失败，等价移动导入不改变架构债计数。
- `features/*/application/**/*.rs` 会被递归枚举；其中的用例签名和实现不得
  导入或调用 Tauri API，也不得直接依赖具体 `platform::app_events` 实现。
  宿主通知必须通过所属 feature 定义的窄端口由组合根注入。
- 整个 `features/remote_control/**/*.rs` 禁止新增直接 Tauri API 或宿主事件调用。
  `scripts/architecture-baseline.json` 按文件、调用模式和数量记录已有依赖，
  新文件与现有文件的增长均失败；宿主根路径别名、glob 导入及泛型 `emit` 调用
  也计入守卫。清除旧调用时须同步下调基线。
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
  `platform/os/unsupported.rs`（`cfg(unix)` 分支直调 `kill(2)`，macOS 走该实现）与
  `platform/os/linux/linux_path.rs`（Linux 独立实现），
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

crate/layer root 的 use 别名按真实词法块隔离：块内 item use 不依赖声明顺序，
普通块可继承所属模块的导入，子模块不能用裸名继承父模块导入；显式 self/super
按模块解析。父、子、兄弟块同名别名互不覆盖；同一作用域冲突或别名循环按
rust_crate_root_alias_ambiguous 失败关闭，不允许用后置测试模块隐去 feature → app 引用。
根 extern crate self 别名单独作为 extern prelude 解析，不与普通 use 的可见性混用。
具体模块/条目别名的成员引用由原始 import 记录依赖，不重复增加调用计数；
cfg 选出的多个具体模块若属于同一门禁目的地（同一 layer/feature），仅按该目的地
归类，不替代 Rust 编译器的名字解析或条件互斥检查。跨目的地冲突仍失败关闭。

`scripts/architecture-baseline.json` 记录启用门禁时已经存在的架构债务。门禁不允许：

- 在新文件或新依赖边中出现同类违规；
- 增加现有违规数量；
- 新建或扩大 feature 依赖环。

修复历史债务后，必须在同一变更中下调或删除对应基线；否则门禁会报告基线过期并
失败。这使基线成为严格棘轮，已经删除的违规不能在后续变更中恢复。

PR CI 还会通过 `--base-ref` 对比目标分支中的基线。当前分支不能增加目标分支已有的
额度、增加新条目或扩大依赖环，因此同时修改当前基线不能绕过门禁。首次引入基线时，
目标分支尚无该文件，脚本会明确报告初始化并允许通过。

查看当前扫描结果：

```bash
python scripts/architecture-guard.py --print-current
```

不要直接用该输出覆盖基线来绕过失败。清债时只能下调相关条目。若确需改变门禁政策，
必须作为独立架构决策修改规则和文档；单纯提高基线会被 CI 拒绝。

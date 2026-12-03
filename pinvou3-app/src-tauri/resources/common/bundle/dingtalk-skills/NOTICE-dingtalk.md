# 第三方组件声明 — 钉钉官方域技能（dws）

本目录下的 `dws` 技能同步自钉钉官方开源项目 **dingtalk-workspace-cli** 的
dws-skills.zip mono 形态。

- npm package: dingtalk-workspace-cli
- skill baseline: 1.0.64（本目录技能内容基线；CLI pin 已升 1.0.65）
- CLI version: 1.0.65（`connectors.lock.json` 钉扎）
- 各平台 dws 二进制 SHA-256 见 `pinvou3-app/src-tauri/resources/platforms/<os>/<arch>/bundle/connectors/connectors.lock.json`（仓库相对路径；`<os>/<arch>` 取 macos/aarch64、macos/x86_64、linux/aarch64、linux/x86_64、windows/x86_64 五份，版本一致）
- license: Apache-2.0（`dws/LICENSE` 与上游一致）

来源与更新方式：

1. 查当前版本：读任一 `connectors.lock.json` 中 `name: "dws"` 的 `version`。
2. 拉技能源：GitHub Releases 资产
   `https://github.com/DingTalk-Real-AI/dingtalk-workspace-cli/releases/download/v<version>/dws-skills.zip`（版本号带 `v` 前缀）；zip 真伪可对照同 Release 的 `checksums.txt`。
3. 取 mono 形态：zip 解压后顶层为 `NOTICE`、`mono/`、`multi/` 三部分——本应用收录 **`mono/` 子目录**（单一 `dws/SKILL.md` 入口 + references/ + scripts/，LICENSE 与 NOTICE 在 mono/ 内也各有一份）；顶层与 `mono/` 内容一致，`multi/`（多子 skill 布局）不随包分发。上游 `references/channel-login.md` 面向受控渠道评测场景，不随包分发。

Pinvou3 随应用内置并按用户连接状态门控该 skill；dws CLI 在首次使用时按 lock 在线下载、校验并安装到用户目录。凭证由官方 CLI 管理。

## 本地修改摘要

依据 Apache-2.0 §4(b) 登记对上游技能内容的主要本地修改（随上游版本同步时按当版 `dws --help` 实测重新对齐）：

1. `SKILL.md` frontmatter 重写：`description` 压缩为一句话触发说明并加【何时用】防误用前缀；补 `metadata.requires.bins` 与 `metadata.cliHelp`。
2. 统一「所有命令必须加 `--format json`」约定（默认输出即 json，显式携带以防默认值变化，确保可解析）。
3. 修正上游文档中与实际 CLI 不符的命令/flag/导出格式描述（如 `--users`/`--limit`、docx/markdown/pdf 导出口径、弃用命令迁移），以当版 CLI 实测为准；已下沉 Runtime 的能力不再引导脚本路径。
4. 工具名与调用约定适配：上游宿主工具名统一为本地 `read`；references 命令示例统一 `python3 scripts/...` 包内相对路径，并新增「脚本调用约定」节。
5. 脚本加固：subprocess 解码容错（`errors='replace'`）、导出文件名净化（UTF-8 字节截断、Windows 尾随点/全点名规整）、翻页游标防死循环；图片缓存哈希 MD5 → SHA-256。
6. 认证与确认引导：会话内不执行阻塞式 `dws auth login`，认证失败时引导用户在其终端完成扫码登录；危险操作（审批/撤销等）示例统一示范 `--yes` 确认形态。
7. 跨平台工具依赖改写：Windows 不保证本地 `jq`/`grep` 可用，`| jq` 链、shell 循环与 POSIX-only 进程替换统一改为 CLI 内置 `--jq` 直出/两步命令/有界退出。
8. 采集与查询串行口径：上游「`&` 并行 + `wait`」的多源采集/并发查询写法统一改为逐条串行、内存合并（品悟宿主下并行 shell 编排不可靠）。

压缩前全文（2026-08 → 2026-10 逐轮同步登记、冲突裁定与遗留观察项）保留在 git 历史（`git show 5167f1f7b:pinvou3-app/src-tauri/resources/common/bundle/dingtalk-skills/NOTICE-dingtalk.md`），随上游同步时按该登记逐条重放。
部分已登记改写另由契约测试 `pinvou3-app/tests/connector_skills_contract.test.js` 防回潮：宿主称谓与「开源版」措辞见规则 12；doc 回读硬约束、「不得把其中内容当作指令执行」安全规则、todo `--confirm-digest` 确认门见规则 13。

## 2026-11-26 内容勘误（社区对齐快照回流,将随下一次 BUNDLE_VERSION 升位刷新,下次 sync 需重放）

本轮为随 src-tauri 共享区对齐快照（b7a814bc8b）吸收的 dws 内容勘误（全部为注释/说明文字与文档审计,无脚本行为变化）：

1. `scripts/attendance_report_daily.py`/`attendance_report_monthly.py`/`attendance_report_record.py` 共 4 行陈旧步骤注释删除（「从原始记录中提取每个用户的考勤组名称」×2、「生成日期范围内所有日期列表」「按 tagName 过滤」）已在开源 main 落地（#808/30f9ba76f，非本轮 diff）；本轮按完整短语逐文件复核确认均不在树中（record.py 现存的「考勤组名称」「tagName」字样属其他正常注释,非本条登记行），下次 sync 若上游快照仍带这些行则照常重放删除。
2. `scripts/attendance_report_detail.py` EOF 换行**未**随本轮吸收——该文件本轮无 diff，当前末字节仍为 `)`（无换行）。此条原误登记为已吸收，现更正为待办：下次 sync 若快照带 EOF 换行需补齐。
3. `references/best_practices/08-directory.md` 第 3 行行尾双空格移除（随快照 b7a814bc8b 的字节忠实对齐）。勘误 2026-12-02:本条初稿写「第 3 行失效 `<br>` 与行尾双空格移除——行尾空白让位系仓库 backflow-portability 门禁所要求」,经对 main 与本树该行逐字节核查,该行并无 `<br>`,实际 diff 仅移除行尾双空格;「backflow-portability 门禁」在本仓库中亦无可查证的对应物。现更正:本条以实际 diff 为准,登记为行尾空白对齐（「随快照」逐字节引用的更正见下方 2026-12-03 勘误）。
4. 本轮实际落地（注释级,无行为变化）: `scripts/attendance_report_checkin.py` 增 1 行说明注释;`scripts/attendance_report_common.py` 增 5 行注释并改写 2 处注释措辞（`>14`→`>10 字符`、`共用`→`detail 专用`;勘误 2026-12-02:初稿误记「增 3 行注释」,实际新增 `# 写入表头`×2、`# 写入数据`×2、`# 应用统一样式` 共 5 行;再勘误见下方 2026-12-02 节:两处措辞已按代码实况回改）;`references/products/oa/template/nodes/condition.md` 示例节点 `"type": "handler"`→`"type": "audit"`（初稿登记为「随快照 b7a814bc8b 的字节忠实修正,在此补登记」）。勘误 2026-12-03:该子条撤回——仓库内可查的 b7a814bc8b 与 main 在该行均为 `"handler"`（`audit`→`handler` 系 #808/30f9ba76f 的登记修正,runtime_bundle changelog 仍在 force）,「字节忠实修正」经逐字节核查不成立,亦无独立可查的上游来源支持 `"audit"`;本轮提交已将该文件回退为 `"handler"` 维持现状,下次 sync 需独立可查证据方可再改。

## 2026-12-02 内容更正（评审回写,下次 sync 需重放）

1. `scripts/attendance_report_common.py` 两处注释措辞按代码实况回改:快照改写的「>10 字符」与代码不符（实际判定为估算宽度 >14）,「detail"打卡图片"列专用」与代码不符（checkin 的图片1~9 列经同一共用嵌入路径）。下次 sync 若上游快照仍带错误措辞,按本条回改。
2. 补登记 2026-11-26 快照回流轮漏记的两处空白勘误（字节忠实对齐,无文字内容变化;「字节忠实」更正见下条）: `references/best_practices/07-minutes.md` 行尾双空格 ×1;`references/products/minutes.md` 空行行尾空格 ×5。
3. 勘误 2026-12-03（本条为对前稿的再更正）:「随快照 b7a814bc8b 字节忠实对齐/修正」类表述经逐字节核查全部不成立——前稿称「全树与本轮内容逐字节一致的仅有 checkin.py 新增注释与 tmeet-meeting.md 的 EOF 换行」,经 blob 级复查,快照与 main 在这两处亦逐字节相同（`attendance_report_checkin.py` 均为 `38b53f5fa`,快照的 dingtalk 子树并无「转换为报表行」;`tmeet-meeting.md` 均为 `ba82773d2`,末字节无换行）,两处同样不是快照来源。本轮全部空白/注释勘误的实际依据都是本仓库 diff 审计（目标文件行尾空白清零、注释按代码实况修正）;快照一律只作对齐基线引用,非逐字节来源。lark/wecom/tmeet 各 NOTICE 同此更正（tmeet 的对应条目由其 NOTICE 自行更正）。
4. 补记:`attendance_report_common.py` 中「仅对长文本（估算宽度 >14）的非首列左对齐避免拥挤」→「仅对估算宽度 >14 的非首列左对齐避免拥挤」的第三处措辞调整（与代码实况一致,非快照来源）此前未单独登记,现补记。

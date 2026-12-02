# 第三方组件声明 — 飞书官方域技能(lark-*)

本目录下的 `lark-*` 技能(SKILL.md + references/)同步自飞书官方开源仓库
**larksuite/cli**(https://github.com/larksuite/cli),按 **MIT License** 分发。

```
MIT License

Copyright (c) 2026 Lark Technologies Pte. Ltd.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

收录的域:lark-shared(鉴权总则,必备)、lark-calendar、lark-doc、lark-drive、
lark-sheets、lark-im、lark-task、lark-wiki、lark-base。

更新方式(新手操作手册):

1. 查钉扎版本:读
   `pinvou3-app/src-tauri/resources/platforms/<os>/<arch>/bundle/connectors/connectors.lock.json`
   (5 份,任一即可,版本字段一致)中 `name: "lark-cli"` 的 `version`(当前 1.0.98)。
2. 拉上游源:上游 tag 带 `v` 前缀,即
   `https://github.com/larksuite/cli/archive/refs/tags/v<version>.tar.gz`
   (上次基线 v1.0.95,本次 v1.0.98),解压后取其 `skills/<域>`(上游仓库共 28 个 lark-* 域,
   lark-meeting 等仍未收录;
   品悟只收录上述 9 域;其余域一律「未随包收录」,文档中提及须按「技能未随包
   收录 + CLI 命令直给」口径,不复制其目录)。
3. 以该 tag 为三方合并基线,按下文登记逐条重放本地修改后,保留本 NOTICE。

自研技能 `visual-design/` 已移至 `../builtin-skills/visual-design/`(能力包统一模型,
PR #302),不在本目录内,不来自 lark-cli 上游,sync 时不涉及。

(对账注 2026-08-16:本 NOTICE 内文引用上游文件时,lark-shared 域内的
`references/lark-wiki-token-routing.md` 全称为
`lark-shared/references/lark-wiki-token-routing.md`;裸写 `references/…` 的
其他条目均属各自所属域,如 lark-doc 域的 `references/lark-doc-create.md`。)

## Pinvou3 本地修改登记

以下修改为 pinvou3 在上游 skill 基础上的本地分叉。**下次上游 sync 时需逐条重放。**

### 同步记录(2026-09-15 → v1.0.95)

- 基线:v1.0.87 → v1.0.95(上游 2026-09-11 发布)。同步当日 CLI 钉扎仍为
  1.0.87(connectors.lock.json 不在该次改动范围),技能文档先行对齐;同日
  连接器升级已把 5 份 connectors.lock.json 的 lark-cli 钉扎升至 1.0.95,
  技能基线与 CLI 钉扎一致。已核对 v1.0.95
  相对 v1.0.87 的命令面变化均为文档级(shortcut 重命名别名转正、
  `--api-version v2` 大面积移除(上游仍残留 2 处,见下方「上游未解决」清单)、
  新增 +join-event / +transfer /
  +list-attendees / +messages-edit / +message-read-status 等),未见与
  钉扎 1.0.87 二进制冲突的硬性命令断言新增;个别「实测」口径(如
  `+search-event` 默认页大小 20)若与 1.0.87 二进制不符,以本地实测登记为准。
- **上游结构变化(lark-base 重构,已跟随)**:上游重写 base 域——
  `formula-field-guide.md` → `lark-base-field-formula.md`、
  `lookup-field-guide.md` → `lark-base-field-lookup.md`(纯改名)、
  `role-config.md` → `lark-base-role-config.md`(纯改名)、
  `lark-base-role-guide.md` → `lark-base-advanced-permission-and-role.md`、
  `dashboard-block-data-config.md` → `lark-base-dashboard-block-config.md`、
  `lark-base-workflow-guide.md` → `lark-base-workflow.md`、
  `lark-base-field-json.md` → `lark-base-field-schema.md`;
  `lark-base-data-analysis-{sop,cloud,pandas,python-stdlib}.md`、
  `lark-base-data-query-guide.md` 五篇合并重写为
  `lark-base-record-query-and-analysis-sop.md`;新增 `lark-base-field-extension.md`
  (字段插件)、`lark-base-template-center.md`(模板中心)、
  `lark-base-workflow.md`;lark-base/SKILL.md 全面重写(Block 资源模型,
  version 1.2.22)。
- **本地有修改、上游直接删除、无继任者的文件(保守保留,未删)**:
  `lark-base-cell-value.md`(CellValue 构造 SSOT,含本地 select 单元素数组修正)、
  `lark-base-record-batch-create.md`、`lark-base-record-upsert.md`
  (含本地 select 数组形态统一)——上游删除了这些命令的独立文档,但命令本身
  仍在(+record-batch-create 见 base SKILL.md 示例),本地文件保留作命令级
  参考,后续 sync 若上游恢复文档需对账。
- **本地有修改、上游已等价解决(无需再重放,旧登记条目自然失效)**:
  `sheets +read`/`+find` 别名(上游已全面改为 `+cells-get`/`+cells-search`,
  `+read` 旧名已删、`+find` 仅作 `+cells-search` 别名保留)、
  lark-sheets 下拉配色「必须配 --highlight=true」误述(v1.0.95 上游已改为
  「单独传即生效;--highlight=false 时被忽略」,与本地修正一致)。
- **本地有修改、上游未解决(本次已重放保留,下次 sync 逐条继续重放;
  2026-09-15 勘误:以下前两条早前被误记入「已等价解决」,经对上游
  v1.0.95 实文复核均未解决,特此移出并勘误)**:
  `--api-version v2` 残留(上游 v1.0.95 仍余 2 处:`lark-calendar/references/lark-calendar-meeting.md`
  与 `lark-drive/references/lark-drive-workflow-topic-move-collector-resolve-verify.md`,
  本地 2 处修正继续生效)、
  lark-calendar `+search-event` 默认页大小(上游 v1.0.95 仍写「默认 30」,
  本地按实测 20 的修正继续生效)、
  lark-doc 思维笔记死路路由(v1.0.95 上游仍指 lark-doc-whiteboard,
  本地修正已重放保留)、lark-drive `drive files patch` 重命名
  (上游仍用旧聚合式,本地 `drive +update-title` 修正已重放保留)。
- **lark-shared 结构变化(已跟随)**:上游把 SKILL.md 内容拆分为
  `references/lark-shared-{config-init,high-risk-approval,identity-and-permissions,
  output-contract,update-notice}.md` 五篇;本地修改随之迁移——「更新检查」
  品悟钉扎口径重写落在 `lark-shared-update-notice.md`,SKILL.md 保留本地
  description 防误用前缀 + `cliHelp` + 「临时文件写 `tmp/`」安全规则。
- **上游新增文件(已采纳,含未收录域口径处理)**:calendar 的
  `lark-calendar-{join-event,list-attendees,meeting-relation,transfer}.md`
  (meeting-relation 内 2 处 `lark-meeting` 断链接本地口径改为 CLI 直连)、
  im 的 `lark-im-{message-read-status,messages-edit}.md`、shared 五篇(见上)、
  sheets 的 `lark-sheets-legacy-command-migration.md` 与
  `scripts/lark_chart_{quality_check,size_advisor,size_rules}.py`、
  base 五篇(见上)。lark-sheets 既有 6 个 Python 脚本无变化,本地
  `lark_sheet_read_cli.py` 的 `errors='replace'` 修正原样保留。
- **重放并保留的本地修改(对照旧登记逐条核对)**:全部 9 域 SKILL.md 的
  防误用 description 前缀与 version bump、`read` 工具名(canonical `read`)、
  lark-calendar/lark-task/lark-wiki/lark-base/lark-doc 的未收录域口径
  (lark-vc/lark-note/lark-minutes/lark-meeting/lark-contact/lark-whiteboard/
  lark-slides/lark-mindnote → CLI 直连)、品悟钉扎 update 口径、
  `tmp/` 临时目录规则(lark-sheets 两处「系统临时目录」口径按本地规则改写)、
  lark-wiki obj_type 分流表、lark-base Wiki URL 直传 `+url-resolve`、
  formula/lookup 默认选型口径(旧 SKILL.md 心智模型行随上游 base 域重写
  消失,该口径现由上游 `lark-base-field-formula.md` 原生说明与本地重放的
  `lark-base-field-lookup.md` 决策树共同承载,无需单独重放)、
  bot 重试需用户明确同意(base SKILL.md 由
  上游「身份选择」节等价覆盖)、lark-base-data-query `--search-field`/
  `--field-id` 旗标写法、lark-base-app `drive +update-title`、
  filter-condition 日期操作符适用性表、workflow-schema 笔误 4 处 +
  「workflow 外层字段」表 + client_token、field-lookup 决策树修正、
  lark-sheets `+find` 隐藏别名注(search-replace.md)、
  `+history-revert` 补入 high-risk-write 清单、「无 sheet 定位」例外改
  规则式、`--styles` 的 `freeze` 补齐三处、im 权限表下快捷命令指针
  (lark-im-scopes.md 保留为本地新增文件)、mget 排障表 contact scope 删除、
  lark-doc fetch/script/update 三篇 references 级修正、
  lark-drive comment-location whiteboard 口径。
- **管道转义修复随上游文件合并迁移(2026-09-15 勘误补登记)**:2026-08-17
  登记的「表格管道转义 7 处」中 `lark-base-data-analysis-sop.md` 的 4 处,
  上游已把该篇合并重写为
  `lark-base-record-query-and-analysis-sop.md`;本次按上游原样采纳继任文件
  时漏重放该条(4 处单元格代码跨度 `string|null` / `number|null` /
  `{lng,lat,full_address}|null` 未 `\|` 转义,3 列表格渲染会列破裂),
  已补转义。下次 sync 若上游仍未修,需在新文件上继续重放本条。
- **lark-base description 压缩至 280 字符(2026-09-15 补登记)**:上游重写后
  本地合并版 description 为 305 字符,超 280 软上限;已压缩至 280(收紧
  「模板中心」「BaseApp」措辞与尾部路由短句,防误用前缀与全部命令族
  覆盖不变),connector_skills_contract 规则 6 对 lark 域的 ≤280 检查随
  binsByPack key 修正(PR#302 后 skills/lark- 失配为 lark-skills/lark-)
  重新生效,后续 sync 超限即测试失败。
- **契约测试规则 5 路径修复(2026-09-15 补登记,非技能文件)**:规则 5
  (lark 域裸 `auth login` 扫描)自 PR #302 迁移技能树后同样因旧路径
  `skills/` 失配静默失效,本次随同步修正为 `lark-skills/`,与规则 6 一并
  重新生效;规则失配期间无漏网——本次全量重同步已按登记逐文件核对。
- 全树链接校验:skill 文件间相对链接无悬空(仅本 NOTICE 自身对
  `../../lark-shared/SKILL.md` 的引用为文档性描述,非链接目标)。
- **同步后契约修正**:`lark-sheets/references/lark-sheets-chart.md` 三处
  脚本调用裸 `python` 改 `python3`(connector_skills_contract 要求:宿主
  环境无裸 python 命令;上游 v1.0.95 原文为裸 python,下次 sync 需重放)。

### 同步记录(2026-08-16 → v1.0.87)

- CLI 钉扎 1.0.65 → 1.0.87;上次导入基线实为上游 main `ba51d487`(2026-06-26,
  早于 v1.0.65 tag),本次以 v1.0.87 tag 为新基线。后续 sync 以「与 lock 钉扎同名
  tag」为基线三方合并。
- **`--api-version v2` 已在 lark-cli 1.0.87 移除**(v2 成为唯一 API,flag 仅静默
  兼容):全部文件的命令示例、参数表、CRITICAL 提示与 frontmatter cliHelp 均已
  去除该参数。
- 跟随上游结构变化删除:lark-doc/references/style/(上游并入 genres/ 体系与新
  create-workflow)、lark-calendar-agenda/freebusy.md(并入 SKILL.md)、
  lark-drive-comments-guide.md(拆分为 comment-* 七篇)、
  lark-sheets-core-operations.md(上游 2026-07-13 重构)。
  (状态注 2026-08-16:以上 4 项均为「已删,无需重放」,列出仅为解释旧登记
  条目中 style/、freebusy.md 等路径为何在本仓库不再存在。)
- 上游新增域文件(genres/ 28 篇、doc-script/xml-extended-blocks、base 的
  data-analysis/app 系列、calendar 的 meeting/recurring/schedule-* 等)已带入,
  并对其中引用未收录域处统一应用「未随包收录 + CLI 命令直给」口径。
- `--api-version v2` 之外,2026-07-25/07-26 两批登记全部在 v1.0.87 文本上重放;
  上游已等价解决的:lark-sheets 的 `set +H` 修正、lark-task 的 `+subscribe-event`
  (1.0.87 实测仍无该命令,维持删除)。lark-im/references/lark-im-scopes.md 为
  本地新增文件,保留并按 1.0.87 口径(`missing_scopes`、`files.create`)更新。

### 真实性审查补录(2026-08-16,同轮次复审)

同步后对照 lark-cli 1.0.87 二进制逐命令实测复审,除上述重放外修正:

- **lark-shared**:SKILL.md 补 frontmatter 三件套(description 防误用前缀 +
  `metadata.requires.bins` + `cliHelp`),与其余 8 域对齐;
  `references/lark-wiki-token-routing.md` 的 slides 行由「暂不支持」改为
  「技能未随包收录 + `lark-cli slides` 直给」(1.0.87 slides 域有完整编辑
  命令,mindnote 行同口径补直给)。
- **lark-calendar**:SKILL.md 4 处 lark-vc 口径由「本环境未提供/如实告知不
  支持」统一为「技能未随包收录 + `vc +search` 等直连」(实测 1.0.87 vc 域
  命令完整,原文会让模型拒绝实际可完成的请求);`+search-event` 默认页大小
  修正为 20(实测)。
- **lark-doc**:fetch.md 自指小节名与错位标题修正;4 个 media/resource 文档
  的 `../lark-shared` 链接显示文本与目标对齐。
- **lark-sheets**:SKILL.md 与 read-data.md 的 scripts 分发口径由上游的
  「只随仓库版/二进制内嵌版不含」修正为「随品悟应用内置分发」(品悟 bundle
  实际携带 scripts/ 且物化时整目录释放)。
- frontmatter 的 `requires.skills`(lark-doc)与 `siblings`(lark-sheets)键名
  不一致:引擎(CodeWhale)只消费 name/description,两者均无实际作用,保持
  上游原样,下次 sync 顺其自然。

### 提示词事实修正与去重(2026-07-25)
- **lark-shared**:description 改为中文统一风格;删除两处逐字重复(device-code 展示规则、更新提示规则);split-flow 步骤内的二维码展示规则去重;修正语病。
- **lark-base**:删除与快速路由表重复的「保留 Reference」整节(dashboard-block-get-data 链接并入路由表);删除内部重复规则 5 处(查询统计、写入前置、批量 200/1254291、form-submit)。
- **lark-doc**:description 压缩至引擎 280 字符截断上限内;消除对未收录 skill 的断链引用(lark-note → 声明妙记转写页暂不支持;lark-whiteboard → 改为 SVG/Mermaid 直插路径,references 内同步修正);`resource-*` 命令统一补 `+` 前缀;裸 `auth login` 改为按 lark-shared split-flow 处理。
- **lark-calendar**:description 压缩至 280 内;lark-vc 断链改为「本环境未提供该能力」声明;压缩与 lark-shared 重复的身份示例;删除重复日程规则重复半句。
- **lark-drive**:description 压缩至 280 内;lark-markdown 断链改为 download/本地编辑/upload 组合路径(含 references/lark-drive-upload.md);import 分流规则三处重复合并为一条映射。
- **lark-sheets**:description 压缩至 280 内;删除错误的 `set +H` 建议(Linux sh/dash 下为非法选项),改为单引号包裹方案;示例 `--sheet-name "Sheet1"` 改为占位符。
- **lark-wiki**:description 压缩至 280 内;删除与「成员管理硬限制」重复的决策条。
- **lark-im**:`Read 工具` 改为实际工具名 `read_file`;身份映射段去重;`--download-resources` 段去重;删除无对应文档的 Card Messages 孤儿段;权限表下沉至 `references/lark-im-scopes.md`(新增)。
- **lark-task**:删除 shipped lark-cli 中不存在的 `+subscribe-event` 表行及其 reference 文件(reference 文件已删,无需重放;2026-08-17 勘误:经对 v1.0.87 上游 tarball 全量 grep,上游已无 subscribe-event 字样,表行删除项同样无需重放);lark-minutes 断链改为直接写 `lark-cli minutes +todo`;时间格式改为 `YYYY-MM-DD HH:MM:SS`;补 `lark-cli whoami` 提示。
- **references 级修正**:lark-doc-whiteboard.md / lark-doc-update.md / lark-doc-xml.md / style/lark-doc-create-workflow.md / lark-drive-comment-location.md 中对未收录 lark-whiteboard 的引用全部改为「未随包收录 + CLI 命令直给」口径。
  (状态注 2026-08-16:`style/lark-doc-create-workflow.md` 及其所在
  `lark-doc/references/style/` 目录已随 v1.0.87 同步删除——上游把 style/ 并入
  genres/ 体系,本条对其无需重放;whiteboard/update 两文件仍在,有效;
  2026-08-17 勘误:lark-doc-xml.md 已与 v1.0.87 上游逐字节一致(上游自行
  移除了 whiteboard 引用),该文件无需重放。)
- **references 级修正(2026-07-25 复审补漏)**:lark-doc-create.md / lark-doc-update.md 的 `block_token` 说明、style/lark-doc-style.md 的已有画板编辑指引,lark-whiteboard 引用补「未随包收录 + CLI 直给」;lark-wiki-token-routing.md 的 slides 行改为「lark-slides 未收录,暂不支持」声明;lark-base-cell-value.md / lark-base-view-set-filter.md / lark-drive-search.md 的 lark-contact 提及补「未随包收录」声明并统一为 `lark-cli contact +search-user` 直给。
  (状态注 2026-08-16:`style/lark-doc-style.md` 已随 v1.0.87 同步删除(style/
  并入 genres/),该子项无需重放;slides 行已被 2026-08-16 真实性审查补录
  改为「技能未随包收录 + `lark-cli slides` 直给」,以补录条为准。lark-base-view-set-filter.md 一条见下方对账注。)
  (对账注 2026-08-16:经复核,v1.0.87 上游 lark-base/references/ 仍含
  lark-base-view-set-filter.md,且与品悟当前文件逐字节一致、内文已无 lark-contact
  提及——该文件的旧登记在 v1.0.87 文本上无需重放(上游重写已消化);
  cell-value 与 drive-search 两处仍有效,已在 v1.0.87 文本上重放,可对照上游
  tag diff 验证。)

- **评审修复补漏(2026-07-26)** 详目:`Read 工具` 同类残留修正见下;lark-doc description 补回 doubao 路由句等。以下为该轮明细,保留备查。

### 本地工具依赖审查补录(2026-08-16,第四轮)

品悟为三端应用(macOS/Linux/Windows),Windows 不保证本地 `jq` 可用;lark-cli 全局
`--jq` 实测对 API/shortcut 命令可用(管理命令如 `auth status` 不支持)。以下修改
改为 CLI 内置 `--jq` 或模型直接读取,下次上游 sync 需重放:

- **lark-im/references/lark-im-chat-create.md / lark-im-chat-search.md**:示例中
  `--format json | jq -r '.data...'` 命令替换链 3 处改为 `--jq` 直出 + 从输出
  读取 ID 的两步流(消除本地 jq 与 shell `$( )` 依赖)。
- **lark-im/references/lark-im-chat-list.md**:Scenario 3 的 `while`/`echo|jq -r`
  分页循环改为 `--jq '{chat_ids,has_more,page_token}'` 单次投影 + 逐页传
  `--page-token` 的说明。
- 其余命中判定不动:`lark-im-card-action-reply.md` 的 `--jq`(本就是 CLI 内置
  flag);lark-base data-analysis-sop 的本地 `jq -s`(已自带「本地 jq 不可用时改
  `--jq-records`」逃生口,分析工作流属可选重工具路径);lark-drive-status 的
  `--jq`;visual-design/lark-doc-md 的 base64 为数据编码语义非 shell 工具依赖。

### 第三轮盲区审查补录(2026-08-16,补登记)

以下第三轮(c9c6afb3)改动此前未登记,2026-08-16 NOTICE 对账补录(依据上游
v1.0.87 diff 实测,均需在下次 sync 重放):

- **lark-base/references/lark-base-workflow-schema.md** 两处笔误:operator 列表
  中 `containsAll` 前多余的斜杠(`/ /containsAll`→`containsAll`);
  `receive_scene` 枚举行 `"Chat"` 改为实际枚举值 `"chat"`。

### 第四轮 references 级补登记(2026-08-16)

第四轮(77c19912)在 SKILL.md 之外还改了以下 references,上节登记仅覆盖部分,
现补全(依据上游 v1.0.87 diff 实测):

- **裸 `auth login` 导正(7 处)**:上游 `可提示用户先完成 lark-cli auth login`
  统一改为「按 [`../../lark-shared/SKILL.md`] 的按需授权流程
  (`auth login --scope ...`)完成用户身份登录」——涉及 lark-drive 五篇
  (`lark-drive-upload.md` 的 `permission_grant status=skipped` 提示、
  `lark-drive-create-folder.md`、`lark-drive-task-result.md`、
  `lark-drive-import.md` 三篇同类提示,及 `lark-drive-search.md` 的
  `--mine` 取不到 open_id 报错提示)、lark-im/references/lark-im-chat-identity.md(owner 转移需 owner 本人 UAT 授权)、
  lark-wiki/references/lark-wiki-node-create.md(bot 建节点后授权提示)。
  (重放结果 2026-08-16 实测 + 2026-08-17 勘误:lark-drive 四篇各 1 处命中;
  search.md 一处先前注「上游重写已消化」系误判——v1.0.87 tag 的
  lark-drive-search.md L125 `--mine` 行括注仍含「提示运行 lark-cli auth
  login」裸字样,重放时照常导正,勿跳过。)
- **别名命令改写为正式名(3 处)**:lark-drive 三个 workflow 文档的
  `sheets +read`/`+find` 改为 `sheets +cells-get`/`+cells-search`——
  `lark-drive-comment-location.md` 单元格读取示例、
  `lark-drive-workflow-topic-move-collector.md` 与
  `lark-drive-workflow-topic-move-collector-resolve-verify.md` 的 CONTENT_VERIFY 命令
  族两表;resolve-verify 同步去除 `docs +fetch --api-version v2` 残留参数。
  (第七轮复核勘误:`+read`/`+find` 在 1.0.87 是**隐藏别名**,`--help` 实测存在且
  分别转发 `+cells-get`/`+cells-search`——最初判「假命令」系探测方式误报,无上游
  bug 需回馈;改写为正式名仍值得保留(别名不在 `sheets --help` 快捷方式清单中,
  可见性差),故不回滚,后续 sync 若上游原文用回别名也无需再改。
  2026-08-17 第十一轮补注:lark-sheets/SKILL.md 场景速查表「查找/替换」行的
  「❌ 不存在」列曾把 `+find` 与真不存在的 `+cells-find`/`--query` 并列——
  与本条勘误矛盾,已改为「`+find` 是隐藏别名,正式名 `+cells-search`」口径,
  下次 sync 保持。)
- **正文断言矛盾修正(2 处)**:lark-drive-files-list.md 的「不要使用不存在的
  `--folder-token` flag」改为「typed flag `--folder-token` 实际存在(--help 可
  见),本 workflow 统一用 `--params` 传参避免与 shortcut 语义混淆」,并合并
  错误用法表中重复的 `--page-all` 行;
  lark-drive-workflow-permission-governance.md 两处「Drive folder 不支持
  `+inspect`」改为「`+inspect` 支持 folder URL / `--type folder`(如
  `/drive/folder/<token>`),也可直接从 URL 路径解析」。
- **未收录域口径补漏(4 处)**:lark-calendar-meeting.md 末尾补注「vc/note/
  minutes 对应 skill 未随包收录,以上为 CLI 命令直连用法」并去
  `--api-version v2`;lark-doc/references/genres/email.md 两处 `lark-mail` 断链
  改为「`lark-cli mail` 命令直连(未随包收录,先 `lark-cli mail --help`)」;
  lark-im-card-action-reply.md 头部 `../../lark-event/SKILL.md` 断链改为
  「lark-event 未随包收录,先 `lark-cli event --help` 查真实 flags」;
  lark-drive-update-title.md 的 `lark-apps` 断链改为「`lark-cli apps` 命令处理
  (lark-apps 未随包收录)」。
- **lark-drive-upload.md 快速决策**:`lark-markdown` 断链改为「本环境无
  lark-markdown 技能;download → 本地编辑 → upload(覆盖传 `--file-token`)」
  组合路径(该文件 `permission_grant` 行的裸 auth login 修正已列上条)。

(文件路径口径注 2026-08-16:本节裸写的 lark-im-card-action-reply.md 位于
`lark-im/references/`、lark-calendar-meeting.md 位于
`lark-calendar/references/`,其余裸写文件均位于 `lark-drive/references/`;
全称即加 `lark-<域>-` 前缀的文件名。)

### 评审修复补漏(2026-07-26)

- **`Read 工具` 同类残留修正**:lark-task / lark-wiki / lark-drive / lark-sheets 的 SKILL.md 与 lark-doc 的 SKILL.md、references/lark-doc-create.md、references/lark-doc-update.md 中残留的 `Read 工具` 统一改为实际工具名 `read_file`(此前仅修了 lark-im)。

(对账注 2026-09-09:本节及 2026-07-25 各条中的 `read_file` 登记曾在 CodeWhale
v0.9.5 升级(PR #231)时记作 `File(action="read")`。当前 v0.9.12 模型可见的
canonical 写法是 `read(path=...)`；下次 sync 重放时一律使用 `read`,不要再写
`read_file` 或历史 replay alias `File(action="read")`。lark-doc-fetch.md 等文件中的
读取指引同样以 canonical `read` 为准。)
- **lark-doc**:description 补回压缩时丢失的 doubao 路由句(doubao.com 的 /docx/ 或 /wiki/ URL 也走本 skill),与 lark-sheets / lark-wiki / lark-drive 压缩版口径一致,description 仍控制在引擎 280 字符上限内。

## 第七轮脚本代码安全审计补录(2026-08-16)

对 lark-sheets/scripts/ 全部 6 个 Python 脚本做逐脚本安全审计(路径安全/注入面/
危险操作/数据外泄/异常退出码/资源/跨平台)。审计结论:全部只读封装,无文件写入、
无 shell=True、无 eval/exec/pickle、无网络直连(网络仅经 lark-cli)、错误统一
emit_error(JSON+exit 1)、无裸 except。修复 1 处,下次 sync 需重放:

- **lark-sheets/scripts/lark_sheet_read_cli.py**:`run_sheets()` 的
  `subprocess.run(..., text=True)` 补 `errors='replace'`——Windows GBK 控制台下
  lark-cli 输出含 emoji 时会抛未捕获 `UnicodeDecodeError`,导致调用方(3 个 CLI
  脚本)以 traceback 崩溃而非 emit_error 受控失败。其余 5 个脚本(lark_detect_subtables/
  lark_inspect_workbook/lark_profile_table/lark_sheet_range/sheets_df)无 subprocess
  文本解码或文件 I/O,无同类问题。(对账注 2026-10-19:`sheets_df` 已随 v1.0.98 同步
  改名 `lark_sheets_df.py`,重放本条时按新名定位,勿在树中寻找旧名。)

### 独立复审补登记(2026-08-16,PR 评审)

对照上游 v1.0.87 tag tarball 全量 diff 复审,以下既有本地分叉此前未登记,
下次 sync 需逐条重放:

- **`python` → `python3` 改写(5 处/3 文件,上游 v1.0.87 原文均为裸 `python`;
  品悟宿主环境无裸 `python`,实测 command not found;2026-08-17 计数勘误:原记
  「7 处」,实测 sop 1 + read-data 3 + write-cells 1 = 5 处)**:
  `lark-base/references/lark-base-data-analysis-sop.md`(uv run 示例 1 处)、
  `lark-sheets/references/lark-sheets-read-data.md`(3 处)、
  `lark-sheets/references/lark-sheets-write-cells.md`(1 处管道示例)。
- **lark-calendar/references/lark-calendar-create.md**:补闭合代码围栏
  ` ``` `(上游该文件仅 3 个围栏行,尾部代码块未闭合,会把后续正文吞进代码块;
  本地补成 4 个)。
- **lark-doc/SKILL.md**:复制文档路由由 `drive files copy` 改为
  `drive +copy`(并补「复制到知识库用 `wiki +node-copy`」分流)——上游命令
  实为 `+copy` 快捷方式(对照上游 Go 源 shortcuts/drive/drive_copy.go),
  `files copy` 是回退形态。同步重放本条时保留 canonical `read` 口径注。
- **lark-base/SKILL.md**:url-resolve 段补「Wiki URL(`.../wiki/<token>`)也可
  直接传给 `+url-resolve`(先解析 Wiki 节点再返回底层 base_token)」整句。
- **lark-wiki/SKILL.md**:新增「交接到底层文档/表格 Skill(obj_type 分流)」
  整节(obj_type + obj_token 解析后按 doc/sheet/bitable 分流的交接表)。
- **lark-shared/SKILL.md**:新增「临时文件一律写 `tmp/` 子目录」安全规则
  (过程文件不污染工作目录根的产出物列表)。
- **lark-contact 断链适配 3 处(PR #299 同步引入,2026-08-17 补登记)**:
  上游 v1.0.87 在 `lark-calendar/SKILL.md`(2 处,「常用其他域命令」区的
  搜索用户/通讯录行)与 `lark-task/SKILL.md`(1 处,负责人真实姓名注)原本
  指向未收录技能(`../lark-contact/SKILL.md` 断链/「详见 lark-contact」),
  本地改为「lark-contact skill 未随包收录,用 `lark-cli contact +search-user`
  直连」口径。`lark-base/references/lark-base-filter-condition.md:111` 的同类
  适配 1 处一并列入本条(filter-condition 为 v1.0.87 新文件,适配随首次同步带入)。
- **表格管道转义 7 处(第五/八轮审查引入,2026-08-17 补登记)**:
  `lark-base/references/lark-base-data-analysis-sop.md`(4 处,类型表
  `string\|null` 等;**该篇已被上游 v1.0.95 合并重写为
  `lark-base-record-query-and-analysis-sop.md`,4 处转义已迁移重放,见
  2026-09-15 同步记录勘误条**)、`lark-doc/references/lark-doc-script.md`(2 处,
  `--as user\|bot` 与 `--format` 枚举)、`lark-im/references/card/components/
  checker.md`(1 处,`pc_display_rule:"always"\|"on_hover"`)——单元格代码跨度内的 `|` 须
  `\|` 转义,否则 GFM 渲染表格列破裂。(2026-08-17 勘误:checker.md 一条示例文
  原写作 `plain_text\|"lark_md"`,经核上游 v1.0.87 该单元格本就自带转义;实际
  未转义并修复的是 `pc_display_rule:"always"\|"on_hover"` 行,计数与文件无误,
  仅示例文指错单元格。)
- **lark-sheets 临时文件口径对齐(2026-08-17 评审修正)**:SKILL.md 两处
  「临时文件放系统临时目录」(脚本配合节)与「别把临时文件写进用户项目目录」
  (stdin/@file 陷阱条)按 lark-shared 的 `tmp/` 规则改写为「写 cwd 下 `tmp/`
  子目录」——上游「系统临时目录」是绝对路径,与 `@file` 仅接受 cwd 相对路径
  的约束冲突;重放时以本条为准,不回放上游原文。

### 第十轮独立复审补登记(2026-08-17,评审勘误)

对照上游 v1.0.87 tag 全量 diff 复审,以下既有本地分叉此前未登记或登记
有误,下次 sync 逐条重放:

- **lark-shared/SKILL.md「更新检查」节重写(第四轮 f2f7dfbc 引入,此前未登记)**:
  上游「始终使用 `lark-cli update` 更新」整段改成品悟钉扎口径——品悟内
  lark-cli 由应用按 `connectors.lock.json` 钉扎分发与升级,不要执行
  `lark-cli update` 自行更新(自行更新会脱离品悟校验,下次使用时被重装回
  钉扎版本);`_notice.update` 提示改为「新版本会随品悟应用更新自动就位」。
  本条是自更新禁令的正文载体,重放时必须保留,不得回退上游原文。
- **lark-im / lark-base 的 SKILL.md description 本地重写(2026-07-25 批次沿袭,
  2026-08-17 二次勘误:同批共 3 域漏登——im/base/task;其余 6 域已登记)**:
  均为「【何时用:仅当用户明确指向
  飞书…;泛指需求默认走本地工具】」防误用前缀 + 全文重组压缩(lark-im 280
  字符压线,lark-base 277,lark-task 245)。重放时保留前缀与压缩,不回退上游直译版。
- **lark-calendar/SKILL.md bot 空日历句(同步提交 3b66f343 引入;2026-08-17
  勘误定位:实际位于 L22「按日程归属选身份」区,非「常用其他域命令」区)**:
  「`--as bot` 查用户日程会拿到空结果(bot 只能访问自己的(空)日历,原理见
  lark-shared),查用户日程必须 `--as user`」——依据为 lark-shared/SKILL.md
  上游原文第 61 行同款口径,属对上游既有事实的收录补写。同处「压缩身份示例」
  的删除侧已登记,本条补登新增侧。
- **lark-task/SKILL.md 措辞分叉(1 处,品悟基线沿袭)**:「列取任务列表」
  (上游 v1.0.87 原文)在本地为「获取任务列表」,语义等价;下次 sync 跟随
  上游即可,无需重放(登记仅为对账完备)。

### lark-base 文档审计代修(2026-08-27,第十一轮)

对照上游 v1.0.87 文本与包内 SSOT 复核的 7 条文档缺陷(3 MAJOR / 4 MINOR,
documented-behavior fixes only,不改确认门禁语义、不动有意冗余段落),全部
落在 `lark-base/`,下次 sync 逐条重放:

- **select 写入形状统一(5 处/4 文件)**:SSOT `references/lark-base-cell-value.md`
  §2.3 规定「select 统一传选项名称数组,multiple=false 时数组只能含一个元素」,
  但同文件 §4 完整示例、`lark-base-form-submit.md` --json 示例、
  `lark-base-record-upsert.md` 推荐命令+--json 示例(2 处)、
  `lark-base-record-batch-create.md` 推荐命令+对象形态示例(2 处)的单选字段
  均为裸字符串。已全部统一为单元素数组形态(与 batch-update 原示例一致)。
- **formula/lookup 默认选型口径对齐(2 处)**:guide 的 Default strategy 是
  「跨表引用/聚合/计算字段默认 formula,仅用户显式要求才 lookup」,但
  `SKILL.md` 心智模型行写成按需求特征二选一、`lookup-field-guide.md` §2
  Selection decision tree 又把「Look up/reference/aggregate」指向 Lookup 且
  末分支「Prefer Lookup」。已把 SKILL.md 该行改为「跨表默认 formula
  (formula 是 lookup 的严格超集),仅用户显式要求才 lookup」,决策树相应
  分支补「ONLY when the user explicitly requests a Lookup field」限定、
  末分支改为「Formula chain access by default」。
- **filter-condition 补日期操作符适用性**:`references/lark-base-filter-condition.md`
  原 operator 清单把 >/>=/</<= 并列且 datetime 节无限制,与 data-analysis-sop
  「日期不支持 >=」、data-query 日期仅五运算符、dashboard-block-data-config
  禁 isGreaterEqual/isLessEqual 矛盾。已在 §2 operator 表按字段类型补适用性
  (>=/<= 仅 number 类;datetime 类不支持),datetime 小节与易错点补
  「> 前一天最后一毫秒 / < 次日零点」等价写法示例。
- **+record-search 参数名口径**:`references/lark-base-data-query.md` 与记录
  读取组合节的 `search_fields`/`select_fields` 改为 CLI 旗标写法
  `--search-field`/`--field-id`(与全包其余位置一致)。
- **SKILL.md 数据分析产物机制**:「使用 `+record-list --format ndjson` 获取
  分析数据」改为「使用 `+record-list --output <path>.ndjson` 导出分析数据
  (同时生成 `<path>.manifest.json`)」,与 data-analysis-sop 的 --output+manifest
  机制一致(--format ndjson 是流式输出格式旗标,不是分析导出机制)。
- **重命名应用命令风格**:`references/lark-base-app.md` 重命名示例由旧聚合式
  `drive files patch --data '{"new_title":...}'` 改为现行 shortcut
  `drive +update-title --token <app_token> --type bitable --title ...`
  (与同文件删除节的 `drive +delete`、lark-drive SKILL.md 总则一致;
  update-title 的 --type 枚举含 bitable,base 为兼容别名)。
- **workflow-schema ChangeRecordTrigger 示例**:示例中的 `"condition": null`
  与字段表登记的 `condition_list` 不对应,示例补 `"condition_list": []`
  与字段表对齐。
- **version bump**:lark-base 1.2.6→1.2.7(纯文档修正,patch +1)。

---

### 第十二轮文档审计补登记(2026-08-27)

lark-task / lark-wiki / lark-shared 三域文档审计,以下修正下次 sync 需逐条
重放(lark-shared 本轮仅作 SSOT 对照,未改动):

- **lark-task/references 全部 17 篇的 lark-shared 前置引用路径错误**:
  前置条件行的 `` `../lark-shared/SKILL.md` `` (裸反引号非链接,且从
  references/ 目录解析指向不存在的 `lark-task/lark-shared/SKILL.md`)统一
  改为可点击链接 `` `[../../lark-shared/SKILL.md](../../lark-shared/SKILL.md)` ``
  (对齐 lark-wiki/lark-doc/lark-base/lark-im/lark-drive 家族约定;
  lark-task-create.md 文末 Related 原已是 ../../ 形式,保持一致)。
- **lark-wiki/references/lark-wiki-delete-space.md 错误名两说(2 处)**:
  参数表 L31 与风险等级 L199 的「缺 `--yes` 返回 `unsafe_operation_blocked`」
  改为 `confirmation_required`——与 lark-shared/SKILL.md 的 exit-10 审批协议
  (`error.subtype == "confirmation_required"`)及 node-copy/node-delete 文档
  统一。
- **lark-wiki/references 四篇前置链接显示文本与目标不一致**:
  delete-space/node-create/move/move-to-drive 的 L3 行,显示文本由
  `../lark-shared/SKILL.md` 对齐为 `../../lark-shared/SKILL.md`(链接目标
  本就是 ../../,仅改显示文本)。
- **lark-task/SKILL.md 获取 open_id 口径(1 处)**:「可用 `lark-cli whoami`
  获取」改为 `lark-cli auth status` 并从输出 JSON 的 `identities.user.openId`
  提取(对齐 lark-task-create.md:58 与 lark-shared 速查表;whoami 行未承诺
  输出 open_id)。
- **lark-task/SKILL.md description 删除「注销」表述(2 处)**:「注册或注销
  任务智能体」「注册注销任务智能体」删去注销侧——正文与 17 篇 references 均无
  注销/unregister 对应命令(API 清单只有 register/update/append),宣称注销
  会让模型猜测命令。
- **lark-wiki/SKILL.md obj_type 分流表补链接(1 处)**:3 行主用分流表后
  补一句,链接 lark-shared/references/lark-wiki-token-routing.md 作为完整
  6 行路由(含 slides/file/mindnote)的 SSOT(保留 3 行主用表,最小改动)。
- **version bump**:lark-task 1.0.0→1.0.1、lark-wiki 1.0.3→1.0.4(纯文档
  修正,patch +1)。

---

### lark-sheets 文档一致性审计修正(2026-08-27)

模型向文档审计发现的 lark-sheets 包内互斥断言/口径分叉,均为 documented-behavior
修正(不改确认策略语义),下次 sync 逐条重放:

- **lark-sheets/SKILL.md「high-risk-write 命令清单」补 `+history-revert`**:
  history.md 的 Shortcuts 表早标 high-risk-write(且全包其余 high-risk-write
  徽章/示例均带 `--yes`),清单漏列会让门禁清单与 reference 打架。
- **lark-sheets/SKILL.md「无 sheet 定位」例外**:由穷举式清单(漏 7 个且与
  read-data.md 的 `+table-get` 可选 `--sheet-id`/`--sheet-name` 冲突)改为
  规则式「以各 reference 徽章为准」,并单注 `+table-get` 的 sheet flag 是
  可选过滤而非公共四件套必填定位。
- **lark-sheets/references/lark-sheets-history.md**:`+history-revert` 徽章补
  `系统:--yes`、示例命令补 `--yes`、注意事项补审批协议句——与全包
  high-risk-write 口径对齐(SKILL.md 明文「仅 high-risk-write 需要 --yes」)。
- **lark-sheets/references/lark-sheets-read-data.md** `+table-get` 截断口径
  统一:使用场景表(「truncated:true 与 truncation_warning」)与 Examples 段
  (「不返回分页/截断标志,range 是唯一信号」)互斥,且 `truncation_warning`
  全仓库无第二处出现。经上游 v1.0.87 CLI 源码核验(lark_sheet_table_io.go /
  read_output.go):输出确有 `truncated` 与 `truncation_warning`(顶层与每
  子表,命中上限时同现)、无 `has_more` 分页、`--output-path` 回执以
  `complete` 标记完整性——Examples 段旧断言为误。统一口径与源码一致:
  **见任何截断标志必须先处理再用数据**。
- **lark-sheets/references/lark-sheets-workbook.md**:`+workbook-info` 使用场景
  行去掉「冻结位置」(与同文件输出契约「无 frozen_* 字段,冻结用 +sheet-info
  读取」对齐);`--styles`「至少给其一」清单两处补 `freeze`(与 schema 块及
  styles-put.md 一致)。
- **lark-sheets/references/lark-sheets-write-cells.md**:`+table-put --styles`
  的「至少给其一」清单与 Examples 枚举补 `freeze`(同上,与 schema 块一致)。
- **lark-sheets/references/lark-sheets-search-replace.md**:补 `+find` 是
  `+cells-search` 隐藏别名、正式名直给的说明(SKILL.md 速查表有此断言但
  reference 此前无支撑;`+cells-find`/`--query` 才是真不存在)。
- frontmatter `version` 未 bump:历轮纯文档修正(2026-07-25/07-26/08-16 等)
  均不动 version(3.1.2 由 #302 能力包迁移引入),本次沿用惯例。

---

### 文档缺陷审计修复(2026-08-27,lark-drive/doc/im/calendar 四域)

审计核验后修复 11 项文档缺陷(仅文档行为口径,不改任何命令实现),下次
sync 需逐条重放。四域 SKILL.md frontmatter version 1.0.0 → 1.0.1
(lark-doc 原无 version 字段,本次补齐为 1.0.1):

- **lark-drive/references/lark-drive-version-revert.md**:加 CAUTION 块
  声明「回滚以指定历史版本覆盖当前内容」。该命令在 CLI 中为 write 级、
  不设 `--yes` 审批门(同族仅 +version-delete 为 high-risk-write 需要
  `--yes`;SKILL.md 高风险三条件清单是工作流级用户确认要求,不是 CLI 旗标),
  故不添加 `--yes`;原文无覆盖风险提示属遗漏。
- **lark-doc 思维笔记新建路由改真**:SKILL.md「思维笔记」条与
  lark-doc-mindnote.md 的 IMPORTANT/推荐工作流/参考,原均指引「新建思维
  笔记走 lark-doc-whiteboard」,但该文件全文只讲画板、无 mindnote 内容
  (死路)。改为如实表述:暂无专门 docs/mindnotes 新建命令;知识库内新建
  用 `wiki +node-create --obj-type mindnote`(lark-wiki-node-create.md
  参数表实测支持该 obj_type),建后回 mindnote 链路维护;并明示思维笔记
  不是画板、不得路由到画板工作流。
- **lark-doc 预读矛盾消除(5 文件)**:media-insert/media-preview/
  media-download/resource-cover/mindnote 五篇 references 的前置块原要求
  「先阅读 ../../lark-shared/SKILL.md」,与 lark-doc SKILL.md「执行
  Shortcut 时不预读 lark-shared,仅认证/身份/scope 错误时读取」矛盾。
  五处统一改写为按需口径(遇认证/token 身份/scope 错误再读)。
- **lark-drive/SKILL.md 快速决策去重**:「检查/治理文档权限…进入
  permission_governance workflow」bullet 原逐字出现两遍(L27 与 L30),
  删除其一,保留 member-remove 与 secure-label 之间的一份。
- **lark-drive/SKILL.md +sync 行重写**:唯一无 reference 的 shortcut,
  表格描述原为一句长文。重写为:先讲双向语义(new_remote/new_local/
  modified、只同步 type=file、不删除两端多余文件、镜像删除分别走
  +pull --delete-local / +push --delete-remote),再分号分列
  `--on-conflict`(只对 modified 生效)/`--on-duplicate-remote`(只对
  远端同名冲突生效)/`--quick`(mtime 近似比较,默认 SHA-256),参数语义
  对照 lark-drive-pull.md / lark-drive-push.md 提炼,未新建文件。
- **lark-drive ↔ lark-doc 历史版本互斥声明**:两包「不在范围」节各补
  一行——lark-drive:在线文档(docx 等)历史版本走 lark-doc `+history-*`;
  lark-doc:Drive 二进制文件(type=file 附件等)历史版本走 lark-drive
  `+version-*`。消除 docx 双重身份下双方均未互斥声明的矛盾。
- **lark-calendar/SKILL.md 原生方法调用写法统一**:`events share_info`
  与 `events delete` 示例统一为 recurring.md 同款 `--params '{"calendar_id":...,
  "event_id":...,"need_notification":...}'` 写法(need_notification 只有
  JSON 形态能表达)。代码块后补注:路径/查询参数可逐个 typed flags 或统一
  `--params` 传入(是否提供以 `--help` 实际输出为准),请求体走 `--data`
  (原生方法的 path/query 参数由 paramflags 机制生成 typed flags,不得宣称
  「原生方法无 typed flags、typed flags 只在 + shortcut 上」)。
- **lark-im/references/lark-im-messages-mget.md 排障表 scope 修正**:
  「Permission denied」行原要求 `im:message:readonly` +
  `contact:user.base:readonly`,与 SKILL.md「sender 名由服务端返回,无需
  contact scope、无通讯录回退」矛盾,且同族四命令(含同为读消息的
  chat-messages-list)均无 contact 要求,全包仅此一处。判定为陈旧残留,
  删除 contact scope 要求,保留 `im:message:readonly`。
- **lark-im/SKILL.md description 去伪**:删除「(支持大文件分片下载)」
  ——references 全文无分片/chunk/续传支撑,属无据声明;description 仍
  在 280 字符上限内。
- **lark-calendar/references/lark-calendar-create.md COUNT 禁令补齐**:
  `--rrule` 行补「系统绝对不支持 COUNT,如需限制重复次数,必须转为
  UNTIL」(update.md/suggestion.md/room-find.md 三处均有,唯 create.md
  缺失;create 是 rrule 的首入口,缺失风险最高)。

### 模型向文档审计 lark 分区修复(2026-09-05,PR #439)

模型向文档全量审计的 lark 分区,21 处修复;评审中以真实 CLI 实测
(dry-run/help/schema)+上游 main 源码逐条核证,下列为留存的本地分叉,
下次 sync 需逐条重放:

- **lark-base/SKILL.md**:user 身份资源级无访问时的 bot 重试一次,补
  「经用户明确同意」前置,对齐 lark-shared「禁止仅因权限错误切换身份」
  禁令。
- **lark-base/references/lark-base-field-update.md**:无状态字段类型
  转换补「目标类型仍受下方黑名单(`any -> checkbox` / `any -> user` 等)
  约束」,消除与黑名单小节的矛盾。
- **lark-base/references/lark-base-form-detail.md**:`questions[].filter`
  注明为分享详情返回结构,写入 `visible_rule` 须按 filter-condition
  tuple 公共协议构造(两者形态不同:对象 vs tuple,operator 集合也不同)。
- **lark-base/references/lark-base-workflow-guide.md / -schema.md**:
  guide 补外层字段小节链接;schema `condition_list` 示例 `[]` → `null`
  (无条件时传 null,空数组报错,对齐 guide 排查表);新增「workflow 外层
  字段」表:`title` 建议携带(必填无据)、`client_token` 为
  `+workflow-create` 必填(缺失报 `client token is empty`,update 的
  help/排查表均未要求)、`status` 以 `+workflow-get` 返回为准且
  update 传 status 不改变启停(启停走 `+workflow-enable`/`+workflow-disable`);
  完整示例补 `client_token` 占位。
- **lark-base/references/lookup-field-guide.md**:`aggregate = null` →
  省略即默认 `raw_value`(对齐本文件参数表 default)。
- **lark-calendar/SKILL.md 与 references/lark-calendar-recurring.md**:
  删除日程补 lark-shared 安全规则确认前置(写入/删除操作前必须确认
  用户意图;该命令 CLI 风险级为 write 而非 high-risk-write,故不引
  exit 10 审批协议措辞)。
- **lark-calendar/references/lark-calendar-schedule-fuzzy-time.md**:
  多时间块展示格式大段重复收敛为引用 room-find「输出格式」节,保留
  多选项叠加三条差异要点(`[选项 N]` 递增分组、参会人均空闲标注、
  征求选项提示)。
- **lark-doc/references/lark-doc-xml.md**:whiteboard 行补「新建空白
  画板受画板工作流约束/禁止」提示(约束见 whiteboard.md,禁止新建的
  强条款在本域 SKILL.md)。
- **lark-drive/SKILL.md**:`permission.members auth` 补 manage-public
  预检说明(实测 action 枚举含 `manage_public`);`transfer_owner` 补
  高风险确认(`--yes` + permission governance EXEC_CONFIRM 流程)。
- **lark-drive/references/lark-drive-pull.md / lark-drive-push.md**:
  悬空引用「第 6 章」改为 lark-shared 安全规则口径(两命令 CLI 风险级
  为 write,`--yes` 缺失走 validation 拒绝而非 exit 10 门禁)。
- **lark-im/references/lark-im-card-action-reply.md**:`select_img`
  回调字段统一为 `options`(单选/多选一致,对齐组件 SSOT select_img.md)。
- **lark-im/references/lark-im-chat-identity.md / lark-im-chat-update.md**:
  232016/232002/232017/232024 处置补「先报告用户,经明确同意才切换
  身份」,对齐 lark-shared 身份延续禁令。
- **lark-im/references/lark-im-scopes.md**:新增「快捷命令」节(如
  `+messages-search` 需 `search:message`;`+chat-create` user 身份需
  `im:chat:create_by_user`、bot 身份需 `im:chat:create`)。`chats.create`
  行保持 `im:chat:create`(原生方法 CLI dry-run 实测拒绝 `--as user`,
  user 身份建群属 `+chat-create` 快捷命令)。
- **lark-im/SKILL.md**:`chats.create` 行(上游原文 bot-only)补
  「user 身份建群仅经 `+chat-create` 快捷命令(需
  `im:chat:create_by_user`)」,与 scopes 表、上游 +chat-create 参考
  一致(原生方法 CLI dry-run 实测拒绝 `--as user`)。
- **lark-shared/references/lark-wiki-token-routing.md**:「优先
  drive +inspect」改为按用途分工(仅解析 space_id/node_token 用
  `wiki +node-get`;底层对象路由/评论/导出用 `drive +inspect`)。
- **lark-sheets/references/lark-sheets-batch-update.md**:配色语义
  改为「默认即生效,`--highlight=false` 时忽略 `--colors`」(对齐 CLI
  help「Applies on its own」与 write-cells SSOT,原「必须配
  `--highlight=true`」有误)。
- **lark-sheets/references/lark-sheets-visual-standards.md**:图表防
  重叠补「`+chart-list` 返回 `position.row` 基准与 `+chart-create`
  入参可能不同(0/1-based),按 chart.md 口径换算」。
- **lark-task/references/lark-task-get-my-tasks.md**:路由改为列表
  场景用本命令、关键词搜索优先 `+search`(对齐 SKILL.md 搜索指导);
  用户名解析改 `lark-cli contact +search-user`(lark-contact 未随包
  收录)。

评审中否决的 PR 原稿两处(登记防回潮):chats.create 标注 user/bot
双身份(CLI 实测仅 bot,见上);lark-im/lark-drive frontmatter 增补
`skills: ["lark-shared"]`(引擎只消费 name/description,该键无实效,
按上文「保持上游原样」登记决定不加)。

## 阻断式 auth login 指引清理(2026-10-07,模型向文本审计)

lark-shared-identity-and-permissions.md 规定 agent 发起的增量授权必须走
`--no-wait --json` 两段式(发起授权轮只发链接,下一轮再 `--device-code`)。
2026-08-16 的「裸 auth login 导正」只修了不含 `--scope` 的 7 处;契约测试
规则 5 对表格行与含 `--scope` 的行双重豁免,导致以下 12 处「在表格/正文里
让模型直接跑阻塞式 `auth login --scope ...`」的指引全部漏网——模型照做
会在回合内阻塞直至超时,用户永远看不到授权 URL。本次全部改写为 lark-shared
指针形态(命令内联 `--no-wait --json` + 「勿跑阻塞式登录」),涉及:

- lark-im:lark-im-chat-update.md、lark-im-chat-search.md、
  lark-im-chat-list.md、lark-im-messages-search.md(顺带补上缺失的
  `lark-cli` 前缀)、lark-im-chat-members-list.md、
  lark-im-messages-resources-download.md、lark-im-message-enrichment.md
- lark-drive:lark-drive-push.md(错误表 user_scope_missing 行 + 文末
  「一次性补齐」提示)、lark-drive-export.md(99991679 行)
- lark-wiki:lark-wiki-delete-space.md、lark-wiki-move.md(描述句改为
  直接给出正确命令)
- 复查补漏:lark-im-flag-create.md、lark-im-feed-groups.md 两处引用 CLI
  自身提示原文的 `auth login --scope` 内联代码也改为 lark-shared 按需授权
  指针(引用的提示措辞不再保留可照抄的阻塞命令)
- 复查补漏(第 6 轮复审,6 文件 6 处):lark-wiki-node-create.md、
  lark-drive-import.md、lark-drive-upload.md、lark-drive-create-folder.md、
  lark-drive-task-result.md、lark-im-chat-identity.md 的「按 lark-shared
  按需授权流程(`auth login --scope ...`)完成登录」指针句——载体名让规则 5
  按设计放行,但句内反引号仍嵌着可照抄的阻塞命令形态;反引号片段删除,
  保留 lark-shared 指针并显式注明勿在会话内直接执行登录(登记第 1 项的
  sync 复查需覆盖这些文件,防止上游原文回潮)

合计 19 个文件 20 处,均为本地修改,下次 sync 需重放。配套把
`pinvou3-app/tests/connector_skills_contract.test.js` 规则 5 收紧:含
`--scope` 的 `auth login` 行必须同时含 `--no-wait`,或点名流程载体
(lark-shared 按需授权流程;prompt/hint/提示/surfaces 等转述词不再单独豁免,
可描述性按剥锚后的纯文本判定),含 `--scope` 的表格行不再豁免(无 `--scope`
的能力枚举行维持豁免),围栏内命令行同样扫描(围栏内无载体名豁免:任何
阻塞形态——含 `--scope`、`--domain` 或裸 `auth login`——都必须内联
`--no-wait`,`--device-code` 第二步是 lark-shared 两段式的文档化例外;
指向 lark-shared 的描述句不能替围栏里的可执行行解围;第 7 轮外部复审
补齐 blockquoted 围栏 `> ``` ` 的状态翻转与围栏分支对非 `--scope`
阻塞形态的覆盖,历史形状均已钉为必失败固定装置)。


## 2026-10-18 本地修改（模型侧文案复审,下次 sync 需重放）

1. **lark-shared/SKILL.md description「何时用」扩围**：原描述把本技能范围限为「仅在其他 lark-* 技能遇到认证/授权/身份/配置问题时,或首次使用 lark-cli 时」,但 lark-im/drive/wiki/sheets/task 五个技能正文以「CRITICAL — 开始前 MUST 先 read」要求在任何操作前前置读取本技能,`ok==true` 输出契约、`--as` 身份、exit 10 审批等规则也是每次调用都需要的。描述是触发/路由面,窄描述会诱导模型在常规操作中降权这些规则。改为「…遇到认证/授权/身份/配置问题、**被要求前置读取**,或首次使用 lark-cli 时」(272 字)。同时存在的 lark-doc「不预读」vs 其余五技能「MUST 预读」的三种前置策略分歧,属产品策略选择,本轮未统一,仅消除描述与实际用途的矛盾。
2. **lark-doc/SKILL.md description 画板句更正**：原文「内嵌表格、多维表格、画板先提取 token 再切对应 skill」承诺画板有对应技能路由,但正文（与包内事实）是 lark-whiteboard 技能未随包收录、走 CLI 直连。改为「内嵌表格、多维表格先提取 token 切对应 skill;画板无技能,CLI 直连」(280 字,符合包内描述长度约定)。

## 2026-10-30 本地修改（PR #808 文案清扫,下次 sync 需重放）

1. **lark-sheets/references/lark-sheets-workbook.md 覆盖数更正**：「本 reference 覆盖 14 个 shortcut」→「16 个」。v1.0.98 上游重写 sheets 套件新增 shortcut 后,本文件的引用清单已含 16 项而总述句仍写旧值 14,自相矛盾（逐一清点与下方列表一致）。下次 sync 需重放。（勘误 2026-12-02:本条初稿写作「新增 `+filter-view-create`/`+history-list` 等 shortcut」,系不确——workbook.md 现清单的 16 个 shortcut 并不含这两命令,把它们列为本次覆盖数更正的依据有误。同日曾更正为「两名字不在 lark-sheets」,亦不确:两命令确实随 v1.0.98 落在 lark-sheets 其他文件（`SKILL.md` 场景速查表、`references/lark-sheets-history.md`、`references/lark-sheets-filter-view.md`）,只是不在 workbook.md 的清单内。现表述为:覆盖数 14→16 系 v1.0.98 上游重写 sheets 套件所致,以 workbook.md 实际清单为准;新增命令明细以 v1.0.98 tag 的 sheets 套件（SKILL.md 与各 references）为准。）

### 同步记录(2026-10-18 → v1.0.98)

- 基线:v1.0.95 → v1.0.98。合并方法:以 v1.0.95 上游 `skills/` 为 base、当前本地为 ours、
  v1.0.98 上游为 theirs 做逐文件三方合并(git merge-file),28 个冲突文件按本节登记裁定。
- **上游结构变化(收录 9 域内)**:lark-sheets 上游大改——SKILL.md 重写为「场景 → 命令速查
  (三列精简表)+ 9 条编辑准则」新形态,新增 `+filter-view-create`/`+history-list`/
  `+history-revert`/`+range-copy`/`+cells-merge` 等命令与 AI 公式(`=AI(prompt,range)`)指引;
  `scripts/sheets_df.py` 改名 `lark_sheets_df.py`(本地跟随,`workbook.md`/
  `write-cells.md`/`read-data.md` 三个文件的脚本指针同步改名);`references/lark-sheets-legacy-command-migration.md`
  上游删除(本地与基线逐字节一致,跟随删除);新增 `references/lark-base-view.md`、
  `references/lark-task-sections.md`(任务分区)。非收录域 lark-apps 新增 export 分册,不涉及。
- **上游全量修正(147 文件)**:reference 前置条件 `../lark-shared/SKILL.md` →
  `../../lark-shared/SKILL.md`(相对路径修正)——与本地已登记的链接化/rule-5 路径修正在
  lark-task 17 个文件上正面冲突,均保留本地「[`../../lark-shared/SKILL.md`](…)」链接化形态
  (上游修正的路径语义本地早已具备)。本轮新采纳的 `lark-task-sections.md` 按同一登记
  重放为该链接化形态(lark-task 第 18 个文件)。
- 重放裁定:lark-doc 四个 media 分册保持本地「按需策略不预读 lark-shared」前置块
  (上游仅改路径,本地形态已含正确路径);lark-base `workflow-schema.md` 保持本地
  `condition_list: null`(无条件传 null,勿传空数组)修正,上游示例仍写 `[]`,继续不跟随;
  勘误(2026-10-18 复核):上游 1.0.98 已把 ChangeRecordTrigger 示例改为真实条件组
  (「预计工时」>0 的 AndCondition 数组,不再是 `[]`/null),本条「上游示例仍写 []」
  前提失效,该示例现跟随上游 1.0.98 原文(与同表「condition_list|是|不能为空」一致);
  `null` 形态仅保留于字段表标注「否」的可空示例(AddRecordTrigger),勿传空数组口径不变;
  `lark-doc/SKILL.md`/`lark-base/SKILL.md`/`lark-sheets/SKILL.md` 保持本地【何时用】description
  形态并纳入上游新增语义(doc 补「`/page/<token>` 是妙搭应用非云文档」路由并纳入 main #724 画板句更正「画板无技能,CLI 直连」,280 字符;
  sheets 补「区域复制/排序/填充、筛选视图/下拉列表、公式校验与历史回滚、本地 Excel/CSV
  导入导出」与「多维表格改用 lark-base」,271 字符;base 仅跟随上游 `version: 1.2.23`,
  description 不变),三份 description 均 ≤280(契约规则 6)。勘误(2026-10-18):doc 的
  272 字符形态合并时把 2026-07-26 登记的 doubao.com 路由锚点挤掉了,现恢复为
  「(含 doubao.com 的 /docx/、/wiki/)时按路径/token 路由」280 字符形态,仍 ≤280;
  `lark-sheets-batch-update.md`
  下拉配色「`--highlight=false` 时 `--colors` 被忽略」本地口径保持(上游同句未修复);
  `+find` 隐藏别名注、`+table-get` 可选过滤注、tmp/ 临时文件纪律(lark-shared 安全规则指针)、
  「两种图片别选错」等本地审查修正或随上游精简形态保留语义、或在新速查表行内重放。
- high-risk-write 清单随上游补 `+history-revert`(整表回滚到历史版本,异步,回滚后用
  `+history-revert-status` 轮询)——上游 1.0.98 新命令,非回潮。
- 回潮扫描:`Read 工具`/`read_file`/`File(`/裸 `python scripts/` 全部零命中;
  新脚本 `lark_sheets_df.py` 无裸 python。
- 契约:`pinvou3-app/tests/connector_skills_contract.test.js` 全量通过(含规则 5 阻断式
  auth login 扫描、规则 6 description ≤280、规则 10 participant 归一化扫描)。
- **lark-base/SKILL.md CellValue 示例 `lark-contact` 口径(2026-10-19 评审补正,下次 sync 需重放)**:
  上游 v1.0.98 原文「实际 open_id 用 lark-contact 查询」属未收录域引用,按「未随包收录 +
  CLI 命令直给」既有口径(2026-07-25 复审补漏条、lark-task-get-my-tasks.md 同款)改写为
  「实际 open_id 用 `lark-cli contact +search-user` 查询(lark-contact 未随包收录)」,
  JSON 示例其余部分保持上游原样。

## 模型向指引补缺（2026-11-02,2026-10-07 审计未交付项,下次 sync 需重放）

1. **lark-calendar/SKILL.md `+meeting` 行路由纠正**：原行末「注意: 视频会议链接获取走+get命令」把视频会议链接/产物获取路由到 `+get`，但 `+meeting` reference 的输出字段表只含 `event_id`/`meeting_id`/`meeting_note`，`+get` 不返回视频会议链接；`+create` reference 明确「自动设置 `vchat: {"vc_type": "vc"}`，默认日程包含飞书视频会议」。改为：`+meeting` 只返回三字段、视频会议由 `+create` 默认携带、纪要/妙记等会中产物凭 `meeting_id` 走 `vc +detail`（reference「下游链路」），不经 `+get`。
2. **lark-shared/SKILL.md 通用准则补第 5/6 条**：第 5 条 CLI 未安装/未登录指引——`lark-cli` 命令不存在时不要自行安装或升级（品悟应用代管，宿主 `feishu.rs` 按 lock 安装/替换锁定版本），提示用户在「插件中心 → 飞书（Lark）」卡片重新点「连接」；未登录/权限不足走 identity reference 的按需授权两段式，不因未登录断定技能不可用（对齐 wecomcli-shared「品悟代管」与 dws「未登录不断定不可用」口径）。第 6 条限流默认处理——错误命中 `rate_limit`/`99991400`/HTTP 429/`hint` 频率提示时不立即重试，按 `retry_after_seconds`/`hint` 指数退避、总尝试约 3 次内，批量/分页改小批次放慢翻页；个别接口专属口径（如 drive 导出的等待与续查）以对应 reference 为准（把此前散落在 wiki/drive/doc 各 reference 的限流句收拢为集中默认值，原 reference 细节不删；im 仅 `--page-delay` 分页节流括注，非错误处理句）。description 同步把「权限不足与 missing_scope 处理」改为「权限不足/未安装/限流默认处理」（265 字符 ≤280，契约规则 6）。规则 5 的两段式括注在 2026-11-02 复审中对齐 identity reference 口径：不在发起授权的同一轮跑阻塞式登录，后续轮按 reference 完成 `--device-code` 登录。

## 2026-12-02 补登记（下次 sync 需重放）

`lark-base/references/lark-base-workflow-schema.md` 行尾双空格 ×2 随 2026-11-26 社区对齐快照（b7a814bc8b）回流吸收（字节忠实,无文字内容变化）,前轮漏登记,现补记。勘误 2026-12-03:「字节忠实」表述撤回——逐字节核查快照 b7a814bc8b 在该两行仍带行尾双空格;本条实际依据是本仓库 diff 审计（行尾空白清零）,快照为对齐基线引用,非逐字节来源。

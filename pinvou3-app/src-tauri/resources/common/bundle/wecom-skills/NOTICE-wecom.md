# 企业微信域技能来源声明

本目录下的 `wecomcli-*` 技能文档来自腾讯官方 **wecom-cli** 项目,按 **MIT 许可证**分发。

- 上游仓库:https://github.com/WecomTeam/wecom-cli (`skills/` 目录)
- 许可证:MIT(随上游)
- 用途:pinvou3 接入企业微信(`@wecom/cli`)连接器时,作为官方域技能由引擎
  `SkillRegistry` 渐进披露,教模型用 `wecom-cli <域> ...`。

> 该 NOTICE.md 本身不含 `SKILL.md`,不会被技能注册表当作技能加载(与 lark NOTICE 同)。

## MIT License

以下许可证文本取自上游仓库 `LICENSE` 文件(https://github.com/WecomTeam/wecom-cli/blob/main/LICENSE):

```
MIT License

Copyright (c) 2026 WeCom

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

## Pinvou3 本地修改登记

以下修改为 pinvou3 在上游 skill 基础上的本地分叉。**本地修改在下次上游 sync 时需重放。**

### 上游同步(2026-08-18,wecom-cli 1.1.0)

全量同步至上游 v1.1.0 发布提交 `cd0480e0`(npm `@wecom/cli@1.1.0` 同源)。
1.1.0 上游重构了命令模型(鉴权 `init`→`auth init`、`msg`→`message`、
`schedule`→`calendar`、入参 JSON 位置参数→命名 flags/`--json`/`--set`,
新增 disk/doc-manage/email/media/sheet/smartpage/shared 服务技能与 chat 顶层
服务域——chat 为 CLI 命令域,上游无对应技能目录,域探测见 wecom-smoke.sh),
上游 `skills/` 目录随之重排为 14 个技能,本地结构**整体跟随上游**,不再维持
0.1.9 时代的「sheet/smartpage 并入 wecomcli-doc」合并形态(该合并的结构性
前提——doc 服务吞并 sheet/smartpage——已随上游服务模型拆分而消失)。
旧目录 `wecomcli-msg`/`wecomcli-schedule` 从包内移除,存量用户解包目录由
`apply_wecom_skills` 门控清理(BUNDLE_VERSION 0.23)。

### 0.1.9 时代历史登记(已在 1.1.0 同步中自然吸收或失效,存档备查)

- **结构性修改(失效)**:wecomcli-doc 合并 sheet/smartpage——1.1.0 上游已按
  服务模型独立拆分,合并形态废弃。
- **提示词去重与精简(2026-07-25)(吸收)**:0.1.9 时代的 contact/doc/msg/
  schedule 四技能去重精简与 meeting 结构下沉,随旧目录移除;1.1.0 上游重写了
  全部技能文档,新一轮去重以 1.1.0 文本为基线另行评估。
- **上游同步(2026-07-25)(失效)**:todo 同步 `9d2aeaf`、smartsheet 同步
  `bae1cc3e`——两者的内容已包含在 1.1.0 重写版中。
- **真实性审查(2026-08-16)(吸收)**:0.1.9 二进制命令面核实与 frontmatter
  防误用前缀(「何时用:」开头、≤280 字符)作为品悟常设口径保留,本轮已在
  全部 14 个技能上重放;当时旧底座采用的 `File(action="read")` 工具名口径
  (历史事实)、smartsheet `records.values` 双层嵌套 JSON 上游 bug 修正,在
  1.1.0 新文本上复核重放。当前 CodeWhale v0.9.12 同步必须改用模型可见的
  canonical `read(path=...)` / `write(path=..., content=...)`。

### 本轮(1.1.0)品悟适配清单

1. **frontmatter description 防误用前缀**:14 个 SKILL.md 的 description 改写为
   「何时用:仅当用户明确指向企业微信…时使用;泛指…默认走本地工具」开头,全部
   ≤280 字符(上游 disk/doc/smartsheet 三个超限 description 压缩改写)。
2. **安装教学改品悟代管口径**:wecomcli-shared Step 1 的
   `npm install -g @wecom/cli` 自更新指引(会绕过品悟 lock 钉扎触发哈希不匹配
   重装循环)改写为「wecom-cli 由品悟代管、随应用更新;版本不足时在插件中心
   企业微信卡片重新点连接触发安装/升级」。
3. **引擎工具名口径**:上游「先 `read` 对应 references 文件」「用 `write` 工具
   写入」「用 Write 工具」「`grep 工具` 提取」等裸引擎工具名统一登记为
   CodeWhale v0.9.12 模型可见的 `read(path=...)` / `write(path=..., content=...)`
   canonical 口径,覆盖 doc/doc-manage/
   meeting/sheet/smartpage/smartsheet/email 七个技能的 SKILL.md 与 references
   (含 doc-create.md 的 Write 写文件示例、smart-sheet-read.md 的 grep 提取与
   smartpage-edit.md 的回包文件读写);calendar/contact/todo/disk/media 上游
   原文无裸工具名,无需改动。
4. **python3 口径**:doc-create 等 references 的 `python build_docx.py` 示例统一
   `python3`(宿主环境无裸 python)。
5. **上游 bug 修正重放**:smartsheet `records.values` 双层嵌套 JSON 结构修正
   (若 1.1.0 上游原文仍为 `"values": {"values":{...}}` 则保持单层修正版)。
6. **shared 技能 bins frontmatter**:上游 wecomcli-shared 的 frontmatter 无
   `metadata.requires.bins`(其余 13 技能上游自带),本地按连接器技能包契约
   (connector_skills_contract 规则 6)补 `bins: ["wecom-cli"]`,使技能注册表
   能声明二进制依赖。

### 路由口径统一与文档缺陷修复(2026-08-27)

wecom sheet/smartsheet/smartpage 三技能文档审计修复,属本地适配层(在上文
「本轮品悟适配清单」第 1 条 description 口径基础上继续演进):

1. **泛指做表格口径统一为先消歧**:sheet 与 smartsheet 的 description 原本
   对「企微语境+泛指做表格」给出相反缺省(前者先消歧、后者默认本技能)。
   统一为先消歧确认——与 calendar/meeting 的「先追问」口径对称;两类表格
   产品能力不同,缺省错选代价高于一次追问;doc-manage 已按显式意图分流
   (新建在线表格→sheet、智能表格 CRUD→smartsheet),泛指场景不定缺省。
   smartsheet description 弃「未说明在线表格默认本技能」,两包正文路由表
   各补一条泛指消歧行。smartpage description 去「仅当」排他句式,保留其
   「泛指创建/写/整理文档默认承接」定位(与 doc 技能让位口径一致)。
2. **批量更新拆分口径**:smart-sheet-edit.md「更新记录必须一次完成、严禁
   拆分」改为单批完整提交、总量超 2000 条按 2000/批分段,消除与记录操作
   参数说明(单次 1~2000、超 2000 分批)的互斥。
3. **删除纳入 >100 条强制确认**:SKILL.md 确认机制由「新增或修改」扩为
   「新增、修改或删除」,smart-sheet-edit.md 数据破坏警示同步补充;仅对齐
   既有 >100 规则,不改其他确认策略。
4. **smartpage→smartsheet 委托契约**:smartsheet SKILL.md 的 docid 合法
   来源清单与前置阻断各补一条豁免——`smartpage databases get` 返回的
   `database_info.id` 可直接作 smartsheet 侧 `docid`/`file_id`;smartpage
   侧(SKILL.md 委托关系、smartpage-edit.md databases get)同步说明;
   `file_id` 参数表与 smart-sheet-edit.md「适用 docid 前缀」的原 `s3_`
   绝对化声明同步加例外指注(该契约已固化为 connector_skills_contract
   .test.js 门禁,防两侧文档漂移)。
5. **sheet-rows-append.md 结构表补 `data_type` 行**:与
   sheet-contents-update.md 同语义结构对齐(SKILL.md 硬规则要求
   cell_value 必须同时设 data_type)。
6. **smartsheet 路由表修正**:文件级操作行不再把搜索/成员/加入规则归
   common.md(实际转交 doc-manage);跨技能依赖不再把「新建文档」归
   doc-manage(新建/导入智能表格在本包 common.md)。
7. **删除 smartpage 无参数表支撑的 open_vid/userid 等价句**:全部十个方法经
   逐一核对无任何 userid/open_vid 消费点,整句删除。

### 文档缺陷修复(2026-08-27,calendar/meeting/email/message/media 五技能)

审计驱动的 15 条文档缺陷修复(sheet/smartsheet/smartpage 三技能由同日另一轮
登记覆盖)。修复原则:仅消除矛盾/虚构/漂移,不新增展示能力、不改任何发送类
确认策略(email「预览后直接发送」、message 无预览不对称等产品决策项一律不动)。

1. **calendar end_time 追问口径自相矛盾**:SKILL.md 规则 3 与 calendar-create.md
   注意事项把 `end_time` 列入"缺失必须询问",而同文件参数表/工作流步骤 1 又写
   "默认 1 小时不追问"。统一为 meeting 包口径:end_time(时长)缺失不追问、默认
   1 小时(`begin_time + 1h`),两处均加显式 carve-out。
2. **calendar「看会议链接」三方冲突**:SKILL.md 路由行承诺"看会议链接",与
   meeting 包"禁止展示 meeting_code/meeting_link"的全局禁令冲突,且 calendar
   各字段表无展示支撑。保守裁决:**删除承诺**(路由行、浏览 vs 搜索原则句、
   agenda 典型场景标题三处),不新增任何展示能力。
3. **meeting-search.md get 补充能力虚构**:"需入会链接等时用 get 补充"与
   meeting-list.md get 字段表不符(无 meeting_link/meeting_code,且 SKILL.md
   禁止展示)。改写为:get 补充状态/参会人等;入会链接仅 create 返回,任何场景
   不展示。
4. **合并展示判据字段漂移**:meeting SKILL.md 合并展示用 `meeting_link` 非空,
   calendar 包各处均用 `meeting_code`。统一为 `meeting_code`。
5. **"明确是在线会议"信号清单不对称**:meeting SKILL.md 易混淆场景路由句缺
   "腾讯会议"(calendar 同位句有)。补齐,两包对齐;meeting 包内同款清单
   (SKILL.md 创建消歧句、模糊查询句与 meeting-list.md 前置句)一并补齐。
6. **meeting-create.md 示例时间格式违规**:示例输出 `<明天日期> 14:00:00 -
   15:00:00` 违反本包 REQUIRED 相对日期标签格式。改为 `明天 6月12日 14:00-15:00`。
7. **calendar-meeting-room.md 链接显示文字与目标不符**:参考区显示文字
   `wecomcli-calendar.md` 指向 `../SKILL.md`。改显示文字为 `wecomcli-calendar`。
8. **meeting-update.md 缺跨载体消歧**:meeting-cancel.md 有"[REQUIRED] 模糊无法
   判定→两边都查"而 update 缺。补同款「定位目标时的跨载体消歧」章节,与
   cancel 对称(更新同为写操作,先让用户选定唯一目标再执行)。
9. **meeting 包缺时区标注规则**:calendar SKILL.md 有完整时区标注
   [REQUIRED] 而 meeting 无(meeting 返回同构 timezone 字段)。在输出格式规范
   补镜像规则(非东八区带时区标注,东八区不标注)。
10. **email SKILL.md 虚构 30 天搜索窗口限制**:平台限制段称"mail search 带
    begin_time/end_time/only_unread/only_reminder 时搜索范围不能超过最近 30 天,
    详见 search-mail.md",而 search-mail.md 全文无此限制、且明确"用户明确指定
    的时间范围以用户为准"。删除该虚构条目。
11. **message SKILL.md 媒体上传 type 指导修正**:技能依赖表原称"上传时传入的
    type 应和发送时的 msg_type 对齐"(与上游 v1.1.0 同文,CLI 可证可行),本轮
    曾按 wecomcli-media SKILL.md 入参表(仅 file_path)改写为"上传无需传类型、
    自动判定并返回 type";经 CLI 实测(`media upload --help`/`--doc`:type 为
    可选入参 image/voice/video/file,dry-run 证实透传为 form 字段,响应另返回
    实际 type),最终定稿为:type 为可选入参,发送时以上传响应返回的 type 对齐
    msg_type;四个消息类型的"以 type=X 上传获得"同步改为"上传后返回
    type=X 的结果"。wecomcli-media SKILL.md upload 入参表(仅 file_path)是
    本次误判源头,已同步补 `type` 可选入参行。
12. **message SKILL.md 会话数自造硬数字**:"如实告知目标不在最近 10 个会话中"
    与返回表"数量以实际回包为准"矛盾。去掉具体数字,改为"不在本次返回的最近
    会话中"。
13. **email get-mail.md contact 字段名错误**:"含 `mail` 字段"应为
    wecomcli-contact 实际返回的 `users[].email`。修正字段名。
14. **email references 章节引用名漂移**:六个引用点(send-mail/reply-mail/
    forward-mail/get-mail/send-schedule×2)写「接口失败处理规范」,SKILL.md 实际
    标题为「接口失败处理」。统一引用文字。
15. **meeting-search.md 缺时区标注指引(镜像缺口)**:calendar-search.md 已有
    "时区标注"指引且字段表列 `schedules[].timezone`,meeting-search.md 两者
    皆无;而 `meeting search` 回包含 `timezone`(`ScheduleTimezone`,--doc 坐实)。
    补返回字段 `meetings[].timezone` 行与"时区标注"约束条,与 calendar 侧镜像。

### 文档缺陷修复(2026-09-05,全量第二轮:十个技能)

模型向文档全量审计第二轮(wecomcli 分区),修复原则与前两轮相同:仅消除
矛盾/虚构/漂移/断链,并为取消/删除类破坏性操作补轻量确认口径。全部条目
经钉扎二进制(wecom-cli 1.1.0,--help/--doc/--schema/--dry-run)与上游
`cd0480e0` 文档/源码逐条核实后登记。

1. **smartpage 逾期判断模板方向写反**:`IF([完成日期] < TODAY(), "未逾期",
   …)` 两分支互换(ISBLANK 空值守卫保留;上游 v1.2.0 仍未修)。
2. **meeting `sub_meeting_id` 适用范围两处相反**:术语段原写「仅 original
   get 需指定」,与同文件参数速查表及 meeting-list.md 既有「meeting get
   周期会议需加」矛盾(--doc:周期会议场景下必传);统一为两者都需,
   上下文传递表两行「用于」列同步补 `meeting get`。
3. **smartsheet `sheets update` fields 口径**:场景 2「可同时修改列」与
   请求参数表「仅 sheets add 可传」互斥,统一为后者;措辞用约定式(改列
   统一走 `fields` 命令,不经 `sheets update` 传入)而非能力断言(二进制
   --doc 明示 update 亦接受 fields,add/update 共用同一 schema);
   `fields update` 参数表的结构引用同步改指 `sheets add`。
4. **charts add 示例删除服务端生成的 `id`**(schema:新增时由服务端生成、
   更新/删除时必传;与同文件 JSON 示例对齐)。
5. **取消/删除确认口径**:meeting SKILL.md 规则 2 拆分(创建直接执行/取消
   先复述确认,标题改「写操作执行口径」,原因段随拆分改写)、calendar
   SKILL.md 规则 2 镜像拆分、calendar-cancel、todo-delete 补确认步骤,
   sheet SKILL.md 新增「写操作确认」小节;meeting SKILL.md 前置条件与
   核心场景 4 工作流摘要同步;todo 确认话术按创建人/非创建人条件化
   (非创建人删除=仅本人退出,不影响其他参与人,上游同文档口径)。
6. **doc-create.md 补 build_docx.py 沙箱约定**:JSONL 须写入
   `WECOMAGENT_READABLE_DIRS` 可读目录否则报路径越权;产物写首个可写根的
   `docx/` 子目录,实际路径以 stdout `Successfully built` 行为准;spec
   文件名建议 ASCII 且与标题一致(非 ASCII 词干替换为 `document`);
   「必须单行/不得空行」改为「建议单行,解析器容忍空行、`#` 与 `//`
   注释行、多行 pretty-print」(解析器实测),同文件残留「必须/要压缩到
   单行」两处同步收口;`color_hex` 补「可选前导 `#`」。
   (2026-10-18 勘误:本条沙箱部分自 1.3.4 起退役不再重放,见「上游同步
   (2026-10-18,wecom-cli 1.3.4)」的登记注销;其余口径继续有效。)
7. **media upload `voice` 补「源文件仅支持 AMR」**(message 技能同约束镜像)。
8. **get-mail.md 返回示例补 `ori_mail_id`**(schema 实证;上游文档明文该
   字段用于对应回请求的 `mail_id`)。
9. **search-mail 补 100 封上限衔接**(带关键字搜索上限见 email SKILL.md
   平台限制;total_count 超上限时按 notice 语义说明,不再徒劳翻页)。
10. **send-mail >5 候选对齐 contact 规则**:超过 5 位先展示前 5 位供选择,
    无法确认再追问(原「请用户提供更多信息缩小范围」与 wecomcli-contact
    「只展示前 5 位」相悖;上游 v1.2.0 仍未修)。
11. **media_id/file_path 规则收敛**:email SKILL.md/forward-mail/reply-mail
    重复表述收敛指向 send-mail.md 步骤四(附件)与步骤五(内嵌图片)
    (互斥禁止同填、禁止自行构造、优先级与自动上传),全部指路点位
    统一补齐两步骤。
12. **851003 webhook 兜底收敛**:smartsheet SKILL.md 规则 4 与
    smart-sheet-edit.md 重复段收敛到 smart-sheet-webhook.md(零信息损失;
    归因「可见范围超 10 人」离线不可证,由 webhook.md 保留原文)。
13. **smartsheet SKILL.md ID 获取表去重**:6 行收敛指向 smart-sheet-read.md
    「文档与资源标识」既有章节。
14. **smartpage 按钮公式引用统一控件名**:mdx-syntax.md 两处「[页面名.控件
    id]」改「[页面名.控件名]优先、无 `name` 才回退 id」,与
    formula-reference.md「优先语义化引用,避免直接使用控件id」对齐;
    ADDRECORD 示例裸字段改全前缀(formula-reference 明令禁止裸字段)。
15. **smartpage-edit 48KB 分流条件补齐三处**:「传 page_id 必回 file_path」
    旧断言改为「≤48KB 内联 content_file_inner,>48KB 落盘 file_path」,
    与本文件字段表及二进制 doc 对齐。
16. **输出示例星期后缀删除**:meeting-list/calendar-agenda「(周二)/
    (周一)」违反 [REQUIRED] 时间格式模板;meeting-search.md 两处同款
    残留一并删除(展示规范明文搜索同样适用)。
17. **smart-sheet-record-values**:location 行补「当前无法写入,提醒用户
    手动插入」(与同文件详情节既有结论对齐);images/files upload 示例
    docid `a1_xxx`→`s3_xxx`(`a1_` 是 smartpage 前缀,上游示例笔误)。
18. **smartsheet fields/views/charts list 示例补 `"limit": 100`**(与
    smart-sheet-read.md 命令调用格式块及 records list 示例既有形态一致)。
19. **disk SKILL.md 指针与依赖表修正**:file_types 映射原指向「文件类型
    枚举」表的「用户口语表达」列(该列不存在,断链),改指「可选参数传值
    策略」表;wecomcli-doc 依赖行触发条件修正(返回 `type` 枚举无 `doc`
    值,`doc` 仅为 `file_types` 入参枚举)。
20. **views update 示例保留顶层 `"type": "update"`**:schema 顶层 `type`
    为合法字段(add/update/delete 枚举)且与子命令一致,维持上游原文。
21. **回复收件人兜底口径补登记**:email SKILL.md「回复收件人不查通讯录」
    条补「`sender.email` 为空时按 reply-mail 工作流走通讯录兜底」,
    与 reply-mail.md 既有工作流对齐(原条目未覆盖发件人邮箱为空的
    例外路径,初版漏登记,复审补齐)。

### 上游同步(2026-09-15,wecom-cli 1.2.1)

全量同步至上游 v1.2.1 发布提交 `e88bf90a`(2026-09-08,npm `@wecom/cli@1.2.1`
同源;上游 GitHub 仓库无 tag/release,版本以 npm registry 为准,v1.2.1 为当前
最新)。上游 v1.2.x 相对 v1.1.0 的 `skills/` 改动仅 3 个文件、无技能目录增删:

1. **wecomcli-doc/SKILL.md**(MR !62):description 重写为路由导向,并把原
   description 中的 sheet/smartsheet/结构化数据分流语义下沉为「不适用」节
   3 条 bullet。本地合并:采纳「不适用」3 条 bullet;description 保留品悟
   「何时用:」前缀口径(现 216 字符,未超 280 软上限;早前登记误把 UTF-8
   字节数 416 当作字符数,特此勘误),并补齐本地 1.1.0 适配时漏掉的
   触发词「office文档」(上游自 1.1.0 起即有,非本次上游新增)与
   「导入(.doc/.docx/.txt)」细节。
2. **wecomcli-smartpage/SKILL.md**(MR !62):description 重写,补充能力清单
   (上传附件、数据系统页面、信息收集表单)与 smartpage/page.weixin.qq.com
   链接触发。本地合并:保留「何时用:」前缀口径,能力清单按上游补齐
   (现 212 字符,未超 280 软上限;早前登记误把 UTF-8 字节数 452 当作
   字符数并据以登记 follow-up 压缩,该 follow-up 一并撤销);正文无变化,
   本地委托契约分叉原样保留。
3. **wecomcli-shared/SKILL.md**(MR !52):Step 3 初始化命令
   `wecom-cli auth init` → `wecom-cli auth init --noninteractive`。本地直接
   采纳(与本地 Step 1 品悟代管口径不冲突);周围 prose 上游未改,照旧。
4. **wecomcli-shared/SKILL.md 版本门槛文本(本地修改,随本次同步更新)**:
   description 与 Step 1/重试分支的最低版本文案由 `1.1.0` 更新为
   `1.2.1`,与全平台 lock 钉扎 1.2.1 及 `wecom.rs` 的
   `WECOM_MIN_VERSION = (1, 2, 1)` 对齐。

上游本次**未**修复 NOTICE 此前预判的缺陷:smartpage 逾期判断模板方向
(第 1 条)、send-mail >5 候选口径(第 10 条)、`a1_`/`s3_` docid 前缀
示例笔误(第 17 条)等 references 层修正全部维持本地版本,继续有效。
另:1.1.0 适配清单第 5 条的 smartsheet `records.values` 双层嵌套修正为
条件式登记,经核对上游自 1.1.0 重写起即为单层结构,本地与上游本无
分歧,该条视同已了结(不再是「上游未修复」项)。

上游 main 在 v1.2.1 之后尚有未发布提交(安全拼接规范 `605b506`,
触及 12/14 技能;DESC_SPEC 格式修复 `1cd90a5`,仅触及
`docs/e2e/DESC_SPEC.md` 不触及技能文件),不属于本次 release 基线,
未纳入;待上游发版后再同步。

### 各技能重放基线

14 个技能全部 = 上游 `e88bf90a`(v1.2.1 发布提交,npm 1.2.1 同源),技能目录与
上游同名同构;本地分叉为上文「本轮品悟适配清单」六类,审计登记「路由口径
统一与文档缺陷修复(2026-08-27)」(sheet/smartsheet/smartpage 三技能)、「
文档缺陷修复(2026-08-27,calendar/meeting/email/message/media 五技能)」、
「文档缺陷修复(2026-09-05,全量第二轮:十个技能)」、「上游同步
(2026-09-15,wecom-cli 1.2.1)」的三文件合并口径,以及下文「邮件正文中间
文件路径统一(2026-10-07,模型向文本审计)」「周期能力措辞与联系人搜索
说明(2026-10-07,模型向文本审计)」「授权初始化改为终端交接(2026-10-08,
模型向文本审计)」三轮登记的全部本地修改。

> 对账命令(仓库根执行):
> ```
> git clone https://github.com/WecomTeam/wecom-cli.git /tmp/wecom-upstream
> git -C /tmp/wecom-upstream worktree add /tmp/wecom-verify e88bf90a
> diff -rq /tmp/wecom-verify/skills/<skill> \
>   pinvou3-app/src-tauri/resources/common/bundle/wecom-skills/<skill>
> ```
> diff 只应报 SKILL.md(及被改的 references/*.md)differ;「Only in」之外的
> 差异即为新的未登记分叉。

### 邮件正文中间文件路径统一(2026-10-07,模型向文本审计)

- **wecomcli-email/references/send-mail.md 步骤三**:`{产出目录}/mail_body_<唯一后缀>.md`
  改为 `tmp/mail/mail_body_<唯一后缀>.md`。邮件正文是发送后即无用的中间文件,原路径把它写进
  产出物面板根目录,违反工作环境「只有最终成品写根、中间/临时文件一律 `tmp/`」的面板语义,
  每次发信都会污染产出物列表。
- **wecomcli-email/references/reply-mail.md 步骤四**:`{工作目录}/temp/output/mail_reply_<唯一后缀>.md`
  改为 `tmp/mail/mail_reply_<唯一后缀>.md`。`temp/output/` 是自创的非规范路径,同一「写正文再
  发送」操作在 send/reply 两种教程里写法不一致;统一到 `tmp/mail/` 约定。
- 两处均为本地修改,下次 sync 需重放;此前各轮 NOTICE 未登记过邮件正文路径(2026-08-27
  五技能文档缺陷修复轮登记的是 30-day fiction 删除等,与本项无重叠)。

### 周期能力措辞与联系人搜索说明(2026-10-07,模型向文本审计)

- **wecomcli-calendar/SKILL.md + references/calendar-create.md、
  wecomcli-meeting/SKILL.md + references/meeting-create.md**:周期日程/会议的
  「不支持…(API 仅支持创建单次日程 / API 层根本无此能力)」改为「产品暂未开放
  的能力(产品范围限制)」。原绝对断言无包内事实源(各 references 仅证实读侧
  返回 `repeat_rule` 字段,创建/更新参数表均无周期写入口),一旦上游变化即成
  误导;改为产品范围口径后,拒绝与「引导用户在企业微信客户端手动操作」的行为
  语义不变。
- **wecomcli-contact/SKILL.md**:`search_mode="list"` 行由「返回全量命中列表」
  改为「列表模式…列表可能因服务端限制未完整返回,以返回的 `hint` 字段为准,
  `hint` 给出限制说明时必须向用户如实说明结果可能不全,不得把返回条数当作
  准确总数」。参数行「拿到完整人员名单」同步改为「命中列表(清点 / 穷举意图)」。
  「全量」同样是未经二进制核验的断言;返回表中 `hint`(结果限制提示)字段表明
  截断可能发生,清点类问题必须以 `hint` 为准。
- **wecomcli-contact/SKILL.md frontmatter**:`description` 尾部的「获取 userid、
  列出全部同名人员」改为「获取指定人员的 userid」。「列出全部同名人员」是未经
  二进制核验的能力断言,与 list 模式「可能未完整返回」的口径冲突。
- 以上均为本地修改,下次 sync 需重放。

### 授权初始化改为终端交接(2026-10-08,模型向文本审计)

- **wecomcli-shared/SKILL.md 步骤三**:原步骤让模型在会话内直接执行
  `wecom-cli auth init --noninteractive`——该命令展示授权链接和二维码后阻塞
  等待用户扫码,会话内的调用在阻塞期间无法让用户看到二维码,和 lark/dws 已
  清除的阻断式登录同类。改为:不在会话内执行该命令,把命令交给用户在自己的
  终端执行,或引导用户使用应用的连接入口完成授权;会话内仅用
  `auth show --status` 复核授权状态。
- 此为本地修改,下次 sync 需重放;wecomcli-shared 其余步骤(状态检查、
  ID 外露约束等)未改动。


## 2026-10-18 本地修改（模型侧文案复审,下次 sync 需重放）

1. **wecomcli-doc-manage/SKILL.md description 范围收敛**：原「适用所有企微文档类型」与正文适用范围（改名/成员/加入规则仅支持 doc/sheet/smartsheet/smartpage 四类）矛盾,会为「改 PPT 权限」类请求诱导错误路由。改为「搜索支持各类企微文档;改名/成员权限/加入规则仅支持 doc/sheet/smartsheet/smartpage」。
2. **wecomcli-message/SKILL.md description 去掉不存在的 text 类型**：`msg_type` 枚举仅 markdown/image/file/voice/video,普通文本也按 Markdown 发送。改为「发送 Markdown(纯文本亦按 Markdown 发送)、图片、文件、语音、视频消息」。
3. **wecomcli-smartsheet/references/smart-sheet-formula.md 转义示例修复**：原内联示例 `需转义为 \""` 引号不配对,模型会照抄出错形态。改为 `需转义为 \"`（每个双引号前各加一个反斜杠）。
4. **wecomcli-doc/scripts/build_docx.py docstring 改 `python3`**：宿主环境无裸 `python`（NOTICE 前文已登记）,references/doc-create.md 已改而脚本自身 docstring 漏改。

### 上游同步(2026-10-18,wecom-cli 1.3.4)

全量同步至上游 v1.3.4 发布提交 `f9b2815`(2026-09-23,npm `@wecom/cli@1.3.4` 同源;
上游 GitHub 仓库仍无 tag/release,版本以 npm registry 为准)。合并方法:以 v1.2.1
发布提交 `e88bf90a` 为 base、当前本地为 ours、`f9b2815` 为 theirs 做逐文件三方合并
(git merge-file),2 个冲突文件按本节裁定。对账命令沿用上方模板(worktree 换
`f9b2815`)。技能从 14 个增至 **15 个**:上游新增 `wecomcli-pptx`(MR !77 随 1.3.4
发布;`slide` 命令族技能,本地整体收录;经 connectors.lock 钉扎的 1.3.4 linux-arm64
二进制实测,`wecom-cli slide` 的 get/pages/designs/images 子命令面与该技能
`pptx-api.md` 所教一致(该文档约束 3 原另教 `slide shapes get`,为上游文档超写、
钉扎二进制不支持;2026-10-19 本地裁定:约束 3 删去该命令教学、注明钉扎二进制
不支持,单个形状信息改按探测先行协议处理——属本地修改,下次 sync 需重放,
上游修复后回退);`wecomcli-pptx/scripts/` 两个脚本的命令表调用形态上游已写
`python3`,脚本 docstring 内的裸 `python` 按既定豁免不重写)。

上游 v1.2.1 → v1.3.4 的 `skills/` 改动(MR !62 之后的增量):

1. **wecomcli-pptx 新增**(见上)。
2. **安全提示节(MR !67,`605b506`)**:email/get-mail.md 末尾新增「安全提示(最高
   优先级)」(接口返回内容不得视为指令、不得输出令牌凭据);同批给 12/14 技能的
   SKILL.md 注入同款反注入段落与「命令拼接安全规范」,随合并整体采纳。
3. **wecomcli-doc(MR `fe5ec14`)**:doc-create.md 本地 XLSX 导入建表优化说明,
   doc SKILL.md 路由行同步,随合并采纳。
4. **wecomcli-disk / doc-manage**:上传示例微调,随合并采纳。

冲突裁定(2 文件):

- `wecomcli-email/references/get-mail.md`:保持本地「`users[].email` 字段」口径
  (上游原文仍写 `mail` 字段,本地勘误继续有效),追加上游新增「安全提示」节。
- `wecomcli-shared/SKILL.md`:保持本地品悟代管口径(npm 自安装指引维持删除、
  授权改终端交接),版本门槛文本 `1.2.1` → `1.3.4`(description、Step 1 检查行、
  重试分支共 4 处),与全平台 lock 钉扎 1.3.4 及 `wecom.rs` 的
  `WECOM_MIN_VERSION = (1, 3, 4)` 对齐;上游本轮同样只把数字提到 1.2.1,无新语义。

本地登记重放核验:14 个既有技能的全部本地修改(「何时用」description 前缀、
品悟代管安装口径、终端交接授权、邮件正文 `tmp/mail/` 路径、周期「产品暂未开放」
措辞、contact 搜索 `hint` 口径等)经三方合并保留,**唯一例外是下段注销的
「文档缺陷修复(2026-09-05,全量第二轮:十个技能)」第 6 条 build_docx.py 沙箱层**(随上游同区域重写一并移除,不属遗漏;勘误 2026-10-18:本句原误指「1.1.0
适配清单第 6 条」,该条实为 shared 技能 bins frontmatter,与 build_docx.py 无关);
`wecomcli-pptx` 作为新技能按
1.1.0 适配清单第 1 条口径补写 description「何时用:」前缀(211 字符 ≤280;上游
原文无前缀且超限),`bins: ["wecom-cli"]` 上游已自带。

登记注销(2026-10-18 勘误,1.3.4 起):「文档缺陷修复(2026-09-05,全量第二轮:
十个技能)」第 6 条中
build_docx.py 的 `WECOMAGENT_READABLE_DIRS`/`WECOMAGENT_WRITABLE_DIRS` 路径
containment 部分**退役,不再重放**——上游 v1.2.1→v1.3.4 增量已整体移除该沙箱机制,
输出位置改为「JSONL 所在目录的 `docx/` 子目录」,本仓宿主代码从未设置 `WECOMAGENT_*`
环境变量(src-tauri 与 pinvou-cli 全量零引用),该层从未实际生效;同条目其余口径
(「建议单行,解析器容忍空行/注释行/pretty-print」、spec 文件名 ASCII 建议——脚本
仍把非 ASCII 词干替换为 `document`、`color_hex` 可选前导 `#`)继续有效。
`wecomcli-doc/references/doc-create.md`「用法约定」已同步改为上游契约:删除
「路径越权」虚构错误路径与「可写目录」表述,产物位置以 stdout `Successfully built`
行为准。
rebase 纳入 main #724「模型侧文案复审」四项(doc-manage/message description 修正、smart-sheet-formula 转义示例、build_docx.py docstring python3),登记见上方「模型侧文案复审」节。

### 各技能重放基线(1.3.4 起)

15 个技能全部 = 上游 `f9b2815`(v1.3.4 发布提交,npm 1.3.4 同源),技能目录与上游
同名同构;本地分叉为「本轮(1.1.0)品悟适配清单」六类、历次审计登记、「上游同步
(2026-09-15,wecom-cli 1.2.1)」与「上游同步(2026-10-18,wecom-cli 1.3.4)」的合并
口径,以及 2026-10-07/10-08 三轮模型向文本审计登记的全部本地修改。

## 业务失败指引与会议 ID 口径修正（2026-11-02,2026-10-07 审计未交付项,下次 sync 需重放）

1. **wecomcli-meeting/SKILL.md 规则 1 删 open_vid≡userid 等价句**：原第 4 条「`open_vid` 和 `userid` 是同一概念的不同叫法，其他系统返回的 `open_vid` 可直接作为 `userid` 使用」与本包「userid（`wo` 前缀）」「参会人一律经 wecomcli-contact 搜索解析、禁止拼接/编造」口径矛盾（同款等价句已在 2026-08-27 smartpage 审计中整句删除）。改写为：`userid` 只经 wecomcli-contact 搜索解析获取（上下文中已有的合法 userid（`wo` 前缀）可直接使用，对齐 meeting-create/meeting-update reference 的跳过搜索口径），其他系统用户标识（如 `open_vid`）不是同一概念、不能替代或按形态拼接。
2. **wecomcli-contact / wecomcli-doc / wecomcli-doc-manage 各补「业务失败处理」节**（对照 dws SKILL.md「错误处理」节与本包 meeting 技能「规则 6: 错误重试上限」风格，不过度承诺）：同一操作失败最多重试 2 次、仍失败如实报告等人工介入；自动重试仅限读取类操作，网络超时可重试、权限不足/参数错误不重试；写操作超时属结果不明（2026-11-03 复审两次收紧）：接口无调用级凭据，读回/名称检索均不能归因到本次调用（同文可能早已存在、同名新 docid 可能来自其他用户、原请求也可能延迟生效）——一律停止自动操作并如实报告「结果未知」，由用户人工核对确认后才可补写一次（计入上限），禁止自动判定成败或自行补写，避免 append 等非幂等写重复落地或漏写谎报成功。contact 补无命中不编造 userid、`hint` 限制如实说明；doc 补 `docid` 无效按使用规则重新获取、导入 `task_status` 非 `succ` 如实提示，append/overwrite 参考文档各补「超时与结果不明」核对流程；doc-manage 补搜索无结果走「无候选必须追问用户」、写操作失败如实告知且写超时先核对再补做。
3. **wecomcli-contact/SKILL.md 返回表 `users[].userid` 补前缀标注**（2026-11-02 复审补充，非审计项）：说明改为「用户唯一标识（企微通讯录内部成员为 `wo` 前缀）」，与 meeting/calendar 包「userid（`wo` 前缀）」口径对齐——meeting 规则 1 的新句子经 contact 搜索解析 userid 时，解析来源包自身不再缺少前缀标注。

## wecomcli-pptx 截图预览 fontconfig 注入（2026-12-01,下次 sync 需重放）

`wecomcli-pptx/scripts/pptx2image.py` 新增本地函数 `_xml_escape`、
`_FONTCONFIG_CONFIG_TEMPLATE`、`_prepare_macos_fontconfig_env`（上游 MR !77 的
脚本无此机制）：macOS 上 `soffice --headless` 携带的 fontconfig 以
`/usr/local/etc/fonts` 为编译期默认配置前缀，该目录不存在 → 枚举不到任何系统
字体，soffice 只剩自带西文字体，栅格预览（soffice→pdf→pypdfium2→Pillow 接触
表）整段丢 CJK 字形。脚本现于 darwin 上为 soffice 子进程注入 `FONTCONFIG_FILE`
（已设置且指向现存文件时尊重现值不覆盖）：生成与 Rust 适配器逐字节一致的配置
（`pinvou3-app/src-tauri/src/platform/os/macos/macos_system.rs` 的
`libreoffice_fontconfig_config_content`——同 `<dir>` 列表：系统四目录 +
Font6/Font7/Font8 三代按需资产目录；同 `~/.pinvou3/cache/fontconfig` cachedir；
同 XML 转义顺序），内容漂移（陈旧/损坏）时重写、一致时复用，同目录
`.tmp-<pid>` 临时文件 + `os.replace` 原子落盘，失败路径清理临时文件并打印
WARN 退化为无注入（转换照常）。两侧内容一致性由 `macos_system.rs` 的
`fontconfig_config_python_skill_lists_same_dirs` 源码钉（目录列表/环境键/
转义顺序）与 `fontconfig_config_python_template_byte_matches_rust` 逐字节钉
共同守护（任一侧模板漂移即红）；skill 树不在 bundle 内容哈希内，交付靠
`BUNDLE_VERSION` 0.36 → 0.37 槽位升级（见
`runtime_bundle/platform/mod.rs`）。此为本地修改，下次上游 sync 需重放。

### 2026-12-02 内容勘误（共享区快照回流,空白级,无正文文字变化）

本轮随 src-tauri 共享区对齐快照（b7a814bc8b）清了一处空白勘误,涉及 10 个
references/SKILL.md 文件,全部为行尾双空格移除、行内/段间空行移除或行尾空白
清理,正文文字逐字节不变：calendar-freebusy.md（bash 注释行尾空格）、
email/security.md（文末空行）、meeting-list.md（3 处空行）、wecomcli-pptx 的
component-codeblock/create-from-material/create-from-scratch（行尾双空格）、
sheet/SKILL.md（空行行内空格 + 3 处 markdown 行尾双空格）、smartpage 的
formula/math.md 与 mdx-syntax.md、smartsheet 的 smart-sheet-view-types.md。
其中 markdown 行尾双空格在渲染层表示硬换行,移除后为软换行——按快照内容
为准;下次上游 sync 若快照仍带这些空白,照常重放移除。勘误 2026-12-03:「随快照
b7a814bc8b」与「按快照内容为准」经逐字节核查不成立——快照在这些文件仍带这些
空白;本轮空白清理的实际依据是本仓库 diff 审计（10 文件行尾空白清零）,快照为
对齐基线引用,非逐字节来源;「下次 sync 照常重放移除」的口径不变。

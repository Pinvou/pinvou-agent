#!/usr/bin/env node
/**
 * 工具商店真实浏览器旅程：加载 Vite dist，mock Tauri 命令/事件，但点击真实 React UI。
 * 覆盖 MCP 装卸、Obsidian 前置探测、配套技能联动、独立技能和五类授权连接器。
 */
const fs = require('fs'), path = require('path'), os = require('os');
const { startUiTestServer } = require('./ui_test_server');

function loadPuppeteer() {
  try { return require('puppeteer-core'); } catch { /* fall through */ }
  const npx = path.join(os.homedir(), '.npm', '_npx');
  if (fs.existsSync(npx)) for (const d of fs.readdirSync(npx)) {
    const p = path.join(npx, d, 'node_modules', 'puppeteer-core');
    if (fs.existsSync(p)) try { return require(p); } catch { /* next */ }
  }
  console.error('SKIP: 找不到 puppeteer-core');
  process.exit(2);
}
const puppeteer = loadPuppeteer();
const CHROME = process.env.CHROME ||
  [
    '/snap/bin/chromium',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    path.join(process.env.ProgramFiles || 'C:\\Program Files', 'Google', 'Chrome', 'Application', 'chrome.exe'),
    path.join(process.env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)', 'Google', 'Chrome', 'Application', 'chrome.exe'),
    path.join(process.env.LOCALAPPDATA || '', 'Google', 'Chrome', 'Application', 'chrome.exe'),
    path.join(process.env.ProgramFiles || 'C:\\Program Files', 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
    path.join(process.env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)', 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
  ].filter(Boolean).find(fs.existsSync);
if (!CHROME) { console.error('SKIP: 未找到 chromium/chrome'); process.exit(2); }
const PROFILE = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-tool-store-'));

function injectSource() {
  return `(function(){
    const TOOL_META={
      weather:['高德天气',[]],iwencai:['同花顺问财',[]],qcc:['企查查',[]],
      'patsnap-search':['智慧芽专利&文献融合检索',[]],
      'tencent-docs':['腾讯文档 MCP',['tencent-docs-skill']],
      'canva-mcp':['Canva 可画',[]],
      'yuandian-mcp':['华宇元典法律数据',[]],
      obsidian:['Obsidian 知识库',[]],pptx:['PPT 生成',['pptx']],gongwen:['公文写作',['government-writing']]
    };
    const OAUTH_SERVERS={'yuandian-mcp':'yuandian_mcp','canva-mcp':'canva_mcp',qcc:'qcc-company'};
    const BLOCKING_INSTALL_OAUTH_TOOLS=new Set(['yuandian-mcp','canva-mcp']);
    const state=window.__TOOL_STORE_TEST__={
      // government-writing 初始为独立已装（MCP gongwen 未装）:覆盖 G3 混合态——
      // companion 卡动作须来自技能级 readiness(卸载),首个用例卸载后回到未装态。
      installed:{},skills:{visualizer:false,'government-writing':true},connected:{feishu:false,wecom:false,dingtalk:false,tmeet:false,ima:false},imaSkillsUpdate:true,
      oauthAuth:{},oauthRequests:{},finishOAuthInstall:null,calls:[],obsidianChecks:0,composerChanged:0,failVisibility:false,failOpenExternal:false,
      hidden:{plain:[],code:[]},sessionSeq:0
    };
    window.addEventListener('pinvou:tools-changed',()=>{state.composerChanged++;});
    window.__TAURI_EVENT_HANDLERS__={};
    const tools=()=>Object.entries(TOOL_META).map(([id,[name,companions]])=>({id,name,description:'test',version:'1.0.0',icon:'',category:'test',installed:!!state.installed[id],companion_skills:companions}))
      // Builtin plugins (contract §3.1): entries with builtin===true +
      // visibility:system go to the read-only "builtin plugins" subpage, not
      // the regular card flow; the audit fields (tool list/security level/
      // data access/bundle version) ride along in list_marketplace_tools.
      .concat([{id:'session-reader',name:'会话读取',description:'只读读取本机其他会话',version:'1.0.0',icon:'',category:'test',installed:true,companion_skills:[],builtin:true,visibility:'system',security_level:'L0',data_access:['sessions.read'],mcp_tools:['mcp_session-reader_read_session','mcp_session-reader_list_sessions'],bundle_version:'8.8.8'}]);
    const skills=()=>[
      // companion 技能安装态 = 所属 MCP 已装 或 技能独立已装（G3 混合态）。
      {id:'government-writing',title:'党政机关公文写作',installed:!!(state.installed.gongwen||state.skills['government-writing']),user_uploaded:false},
      {id:'visualizer',title:'数据分析可视化',installed:!!state.skills.visualizer,user_uploaded:false},
      // pptx:真实预置技能(组合包化),卡片由后端数据合成,安装态跟随同名 MCP
      {id:'pptx',title:'PPT 生成',subtitle:'本地直出可编辑 PowerPoint',description:'本地直出可编辑 .pptx',icon:'Presentation',color:'bg-gradient-to-b from-orange-400 to-rose-500',installed:!!state.installed.pptx,user_uploaded:false},
      // tencent-docs 的 companion 预置技能(#300):统一包模型下包由该合成卡代表
      {id:'tencent-docs-skill',title:'腾讯文档 MCP',subtitle:'官方远程 MCP:在线文档/表格/幻灯片读写与协作',description:'接入腾讯文档官方远程 MCP',icon:'FileText',color:'bg-gradient-to-b from-blue-500 to-indigo-600',installed:!!state.installed['tencent-docs'],user_uploaded:false},
      // ima-skills 被连接器认领(CONNECTOR_CLAIMED_SKILLS)不单独成卡;其
      // update_available 挂在 ima 连接器卡上驱动「更新」注入(V5 认领模型)。
      {id:'ima-skills',title:'ima 技能包',installed:!!state.skills['ima-skills'],user_uploaded:false,update_available:!!state.imaSkillsUpdate},
    ];
    function record(cmd,args){state.calls.push({cmd,args:args||{}});}
    // 复刻后端 to_package_id 归一（scope.rs + bundle.rs 条件认领）：剥 skill: 前缀后，
    // companion 技能在所属 MCP 包已装时归一为包 id，未装保持技能 id 自身。
    function toPackageId(raw){
      const id=String(raw).replace(/^skill:/,'');
      if(id==='ima-skills')return 'ima';
      for(const [tid,[,companions]] of Object.entries(TOOL_META)){
        if(companions.includes(id))return state.installed[tid]?tid:id;
      }
      return id;
    }
    function invoke(cmd,args){
      record(cmd,args);
      switch(cmd){
        case 'get_settings': return Promise.resolve({theme:'liquid-light',language:'zh-Hans'});
        case 'get_selected_pet': return Promise.resolve('lingling');
        case 'get_effective_model_config': return Promise.resolve({model:'qwen36_35b_256k',base_url:'http://127.0.0.1:8000/v1',api_key_set:false});
        case 'get_app_version': return Promise.resolve('0.6.1');
        case 'list_models': return Promise.resolve({models:[],active_model_id:null});
        case 'list_scheduled_tasks': return Promise.resolve([]);
        case 'list_scheduled_task_recent_runs': return Promise.resolve([]);
        case 'list_sessions': return Promise.resolve([]);
        case 'create_session': return Promise.resolve({id:'tool-store-session-'+(++state.sessionSeq)});
        case 'get_super_permission_status': return Promise.resolve(false);
        case 'list_personas': return Promise.resolve([]);
        case 'get_backend_status': return Promise.resolve({online:true,ok:true,status:'online'});
        case 'check_for_update': return Promise.resolve({available:false});
        case 'find_resumable_run': return Promise.resolve(null);
        case 'list_workspace_files': case 'get_session_persona_events': case 'get_session_pinvou_reviews': return Promise.resolve([]);
        case 'get_mode_state': return Promise.resolve({mode:'yolo',plan_phase:'none'});
        case 'get_active_persona': return Promise.resolve(null);
        case 'list_marketplace_tools': return Promise.resolve(tools());
        case 'get_marketplace_tool_auth_status': {
          const installed=!!state.installed[args.toolId];
          return Promise.resolve(state.oauthAuth[args.toolId] || {
            installed,
            mcp_configured: installed,
            oauth_required: !!OAUTH_SERVERS[args.toolId],
            oauth_token_present: false,
            status: installed ? 'config_installed_auth_pending' : 'not_installed',
            server_name: OAUTH_SERVERS[args.toolId],
            message: installed ? '已写入 MCP 配置，但尚未完成 OAuth 授权。' : '尚未连接该工具。',
          });
        }
        case 'list_marketplace_skills': return Promise.resolve(skills());
        case 'install_marketplace_tool':
          if(BLOCKING_INSTALL_OAUTH_TOOLS.has(args.toolId)) return new Promise(resolve=>{state.finishOAuthInstall=()=>{state.installed[args.toolId]=true;state.finishOAuthInstall=null;resolve(null);};});
          state.installed[args.toolId]=true;
          // weather declares remote validation: the command's Ok value is the
          // discovered tool inventory the success card reports (round-2 P2).
          // Ten names (> the 8-name display cap) with one 76-char name in the
          // reported window and two overflow probes: the card must list 8,
          // clip the long name, and end with +2 (see the assertion below).
          if(args.toolId==='weather') return Promise.resolve(['gaode_weather_query','gaode_weather_forecast','gaode_weather_history','gaode_air_quality','gaode_poi_search','gaode_route_plan','gaode_geofence_area','gaode_'+'x'.repeat(70),'gaode_ninth_overflow_probe','gaode_tenth_overflow_probe']);
          return Promise.resolve(null);
        case 'uninstall_marketplace_tool': state.installed[args.toolId]=false; return Promise.resolve(null);
        case 'start_marketplace_tool_oauth_login': return new Promise(resolve=>{state.oauthRequests[args.requestId]={toolId:args.toolId,resolve};});
        case 'cancel_marketplace_tool_oauth_login': {
          const request=state.oauthRequests[args.requestId];
          if(request&&request.toolId===args.toolId){delete state.oauthRequests[args.requestId];request.resolve({status:'cancelled',message:'已取消等待浏览器授权',server_name:OAUTH_SERVERS[args.toolId]});}
          return Promise.resolve(true);
        }
        case 'install_marketplace_skill': state.skills[args.skillId]=true; return Promise.resolve(null);
        case 'uninstall_marketplace_skill': state.skills[args.skillId]=false; return Promise.resolve(null);
        case 'update_marketplace_skill': if(args.skillId==='ima-skills')state.imaSkillsUpdate=false; return Promise.resolve(null);
        case 'detect_obsidian': state.obsidianChecks++; return Promise.resolve(state.obsidianChecks===1?{state:'no_vault'}:{state:'ok',vault_path:'/tmp/test-vault'});
        case 'ima_connect': state.connected.ima=true;state.skills['ima-skills']=true;state.lastImaConnect=args; return Promise.resolve({ok:true,connected:true});
        case 'ima_logout': state.connected.ima=false;state.skills['ima-skills']=false; return Promise.resolve({ok:true,connected:false});
        // 统一 readiness（Phase 2 第八刀）：前端不再调逐连接器 status，改走
        // bundle_readiness；actions 按后端 actions.rs 同款规则 mock。
        case 'bundle_readiness': {
          const id=args.bundleId;
          // 刀9：bundle 功能事实随响应下发；version 用与 tsToolsData 不同的值,
          // 便于断言前端确实切到了后端源。
          const bnd=(over)=>({id,name:id,kind:'skill',mcp_servers:[],skills:[],cli:[],credentials:[],description:'后端简介',version:'',category:'collab',auth_required:true,config_fields:[],installed:false,user_uploaded:false,...over});
          const mk=(installed,ready,reason,actions,bundle)=>({bundle_id:id,installed,ready,reason,detail:null,actions,bundle:bundle||null});
          const act=(actionId,flow)=>({id:actionId,enabled:true,...(flow?{flow}:{})});
          if(['feishu','wecom','dingtalk','tmeet'].includes(id)){
            const c=!!state.connected[id];
            return Promise.resolve(mk(c,c,c?null:'not_connected',c?[act('disconnect')]:[act('connect',{kind:'cli_connect'})],
              bnd({kind:'cli',version:'9.9.9-lock'})));
          }
          if(id==='ima'){
            const c=!!state.connected.ima;
            return Promise.resolve(mk(c,c,c?null:'missing_credentials',c?[act('disconnect')]:[act('configure')],
              bnd({version:'',category:'docs',config_fields:[
                {key:'IMA_CLIENT_ID',required:true,target:'credential',secret:true},
                {key:'IMA_API_KEY',required:true,target:'credential',secret:true},
              ]})));
          }
          if(id==='ima-skills'){
            // 认领技能仍是真实包：readiness 照常下发（无独立卡消费它），
            // 与生产一致，不让批量取数落进未知包的拒绝分支。
            const c=!!state.skills['ima-skills'];
            return Promise.resolve(mk(c,true,null,c?[act('uninstall')]:[act('install')]));
          }
          if(id==='visualizer'){
            const c=!!state.skills.visualizer;
            return Promise.resolve(mk(c,true,null,c?[act('uninstall')]:[act('install')]));
          }
          // Builtin plugins: no actions (the read-only subpage does not
          // consume readiness; batch lookups must not error on it either).
          if(id==='session-reader'){
            return Promise.resolve(mk(true,true,null,[]));
          }
          if(id==='government-writing'){
            const c=!!(state.installed.gongwen||state.skills['government-writing']);
            return Promise.resolve(mk(c,true,null,c?[act('uninstall')]:[act('install')]));
          }
          if(id==='qcc'){
            // 与生产 bundle_readiness 下发同形（scripts/mcp-server-contract-smoke.py
            // 钉的是 manifest，readiness 只带功能事实、不带 label——见 backend
            // ConfigFieldSpec）：弹窗展示文案由 overlay 按 key 合并提供。
            const inst=!!state.installed[id];
            return Promise.resolve(mk(inst,true,null,inst?[act('uninstall')]:[act('connect',{kind:'oauth'})],
              bnd({config_fields:[{key:'QCC_API_KEY',required:false,target:'bearer',secret:true}]})));
          }
          if(TOOL_META[id]){
            const inst=!!state.installed[id];
            const oauth=!!OAUTH_SERVERS[id];
            const withConfig=['weather','iwencai','patsnap-search','tencent-docs'].includes(id);
            return Promise.resolve(mk(inst,true,null,inst?[act('uninstall')]:(oauth?[act('connect',{kind:'oauth'})]:(withConfig?[act('configure')]:[act('install')]))));
          }
          return Promise.reject(new Error('未知能力包 '+id));
        }
        case 'feishu_ensure_cli': case 'wecom_ensure_cli': case 'dingtalk_ensure_cli': case 'tmeet_ensure_cli': case 'feishu_connect_begin': case 'wecom_connect_begin': case 'dingtalk_connect_begin': case 'tmeet_connect_begin': return Promise.resolve(null);
        // 按会话模式的可见性读写：failVisibility 模拟读取失败（四轮评审冒烟）；
        // 写入复刻后端 save_hidden_bundles_for 归一为包 id、读回原样返回（五轮评审：
        // mock 不再 no-op，勾选往返才可测）。
        case 'get_bundle_visibility': return state.failVisibility ? Promise.reject(new Error('mock visibility read failure')) : Promise.resolve(state.hidden[args.scope]||[]);
        case 'set_bundle_visibility': state.hidden[args.scope]=(args.bundleIds||[]).map(toPackageId); return Promise.resolve(null);
        // failApplySkills simulates the skill write failing after authorization already succeeded (M1 regression).
        case 'feishu_apply_skills': case 'wecom_apply_skills': case 'dingtalk_apply_skills': case 'tmeet_apply_skills':
          return state.failApplySkills ? Promise.reject(new Error('mock apply skills failure')) : Promise.resolve(null);
        // failOpenExternal simulates an external-url allowlist rejection: the WeCom QR modal's "Open in browser" must surface a visible error.
        case 'open_external_url': return state.failOpenExternal ? Promise.reject('external-url-not-allowlisted') : Promise.resolve(null);
        default: return Promise.resolve(null);
      }
    }
    window.__emitTauri=async function(name,payload){for(const h of (window.__TAURI_EVENT_HANDLERS__[name]||[])) await h({payload:payload||{}});};
    window.__TAURI__={core:{invoke},event:{emit:function(name,payload){return window.__emitTauri(name,payload);},listen(name,handler){const hs=window.__TAURI_EVENT_HANDLERS__[name]||(window.__TAURI_EVENT_HANDLERS__[name]=[]);hs.push(handler);return Promise.resolve(()=>{const i=hs.indexOf(handler);if(i>=0)hs.splice(i,1);});}},
      window:{getCurrentWindow(){return {minimize(){},maximize(){},close(){},toggleMaximize(){},isMaximized(){return Promise.resolve(false);},onResized(){return Promise.resolve(()=>{});},startDragging(){}};}},dialog:{open(){return Promise.resolve(null);}}};
  })();`;
}

const sleep = ms => new Promise(r => { setTimeout(r, ms); });
const TOOL_STORE_SEARCH_SELECTOR = '[data-testid="tool-store-search"], input[placeholder="搜索连接器、skill、插件等"], input[placeholder="搜索 MCP、API 或工作流工具"]';
async function getToolStoreSearchInput(page) {
  const input = await page.$(TOOL_STORE_SEARCH_SELECTOR);
  if (input) return input;
  const handle = await page.evaluateHandle(() => (
    [...document.querySelectorAll('input')]
      .find(el => (el.getAttribute('placeholder') || '').includes('搜索'))
      || null
  ));
  const el = handle.asElement();
  if (!el) await handle.dispose();
  return el;
}
async function clickExact(page, text) {
  const ok = await page.evaluate(t => {
    const els = [...document.querySelectorAll('button,span,div,a')].filter(el => (el.textContent || '').trim() === t);
    const el = els[els.length - 1];
    if (!el) return false;
    el.scrollIntoView({block:'center'}); el.click(); return true;
  }, text);
  if (!ok) throw new Error(`找不到可点击文本: ${text}`);
}
async function search(page, query) {
  const input = await getToolStoreSearchInput(page);
  if (!input) throw new Error('工具商店搜索框未渲染');
  await input.click();
  // macOS 上 Ctrl+A 不触发全选,用原生 setter 清空并派发 input,保证跨平台一致
  await page.evaluate((el) => {
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set;
    setter.call(el, '');
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }, input);
  await input.type(query);
  await sleep(180);
}
async function action(page, query, label, backendId = '') {
  await search(page, query);
  const ok = await page.evaluate((query, label, backendId) => {
    const buttons=[...document.querySelectorAll('button')].filter(b=>(b.textContent||'').trim()===label && !b.disabled);
    if (backendId) {
      const exact = buttons.find(b => b.getAttribute('data-tool-id') === backendId);
      if (exact) { exact.scrollIntoView({block:'center'}); exact.click(); return true; }
    }
    const button=buttons.find(b=>{let p=b;for(let i=0;i<7&&p;i++,p=p.parentElement)if((p.textContent||'').includes(query))return true;return false;}) || (buttons.length===1?buttons[0]:null);
    if(!button)return false;button.scrollIntoView({block:'center'});button.click();return true;
  }, query, label, backendId);
  if (!ok) throw new Error(`${query} 找不到操作按钮 ${label}`);
  await sleep(220);
}
async function dismiss(page) {
  const exists = await page.evaluate(() => [...document.querySelectorAll('button')].some(b => (b.textContent || '').trim() === '知道了'));
  if (exists) { await clickExact(page, '知道了'); await sleep(80); }
}
async function closeDetail(page, title) {
  await page.evaluate(title => {
    const heading=[...document.querySelectorAll('h2')].find(h=>(h.textContent||'').trim()===title);
    if(!heading)return;
    let modal=heading;
    while(modal&&!(modal.classList.contains('fixed')&&modal.classList.contains('inset-0')))modal=modal.parentElement;
    const close=modal&&[...modal.querySelectorAll('button')].find(b=>(b.textContent||'').trim()===''&&b.querySelector('svg'));
    if(close)close.click();
  },title);
  await sleep(100);
}
// 管理可见性开关按当前文案状态切换（zh-Hans：管理可见性/完成），避免告警遮罩吞掉
// 上一次点击后盲切导致的相位错乱。
async function setManaging(page, want) {
  const on=await page.evaluate(()=>[...document.querySelectorAll('[data-testid="tool-store-manage-visibility"]')]
    .some(b=>(b.textContent||'').trim()==='完成'));
  if(on!==want){await page.click('[data-testid="tool-store-manage-visibility"]');await sleep(300);}
}
// 管理可见性编辑态下定位某卡某模式的勾选框（modeLabel 取 zh-Hans 文案，冒烟默认语言）；
// click=true 时点击（勾选态在点击后异步更新，调用方需 sleep 后重新查询）。
async function visibilityBox(page, cardText, modeLabel, click) {
  return page.evaluate((cardText, modeLabel, click) => {
    const labels=[...document.querySelectorAll('label')].filter(l=>{
      const input=l.querySelector('input[type="checkbox"]');
      const span=l.querySelector('span');
      return input&&span&&(span.textContent||'').trim()===modeLabel;
    });
    const label=labels.find(l=>{let p=l;for(let i=0;i<10&&p;i++,p=p.parentElement){if((p.textContent||'').includes(cardText))return true;}return false;});
    if(!label)return {found:false};
    const box=label.querySelector('input[type="checkbox"]');
    if(click&&!box.disabled)box.click();
    return {found:true,checked:box.checked,disabled:box.disabled};
  }, cardText, modeLabel, click);
}

(async () => {
  // The tmeet readiness failure renders the localized auth_failed connector error; read it from the dictionary so the copy can change freely.
  const { dict } = await import('./helpers/i18n-all.js');
  const tmeetAuthFailedCopy = dict.zh.uiToolStore.connectorErrors.auth_failed;
  const tmeetSkillsFailedCopy = dict.zh.uiToolStore.connectorErrors.skills_enable_failed;
  const wecomAuthFailedCopy = dict.zh.uiToolStore.connectorErrors.auth_failed;
  const { url } = await startUiTestServer();
  const browser = await puppeteer.launch({executablePath:CHROME,headless:'new',args:['--no-sandbox','--disable-gpu','--no-first-run'],userDataDir:PROFILE});
  const page = await browser.newPage();
  const errors=[]; page.on('pageerror', e=>errors.push(e.message));
  await page.evaluateOnNewDocument(injectSource());
  await page.setViewport({width:1440,height:1000});
  await page.goto(url,{waitUntil:'networkidle0'});
  await page.waitForFunction(() => window.TauriBridge && document.querySelector('[data-nav="toolstore"]'), { timeout: 20000 }).catch(() => {});
  await sleep(500);
  const results=[];
  const rec=(name,pass,detail='')=>{results.push({name,pass});console.log(`${pass?'✅':'❌'} ${name}${detail?'  '+detail:''}`);};

  const navClicked = await page.evaluate(()=>{
    const el=document.querySelector('[data-nav="toolstore"]');
    if(!el)return false;
    el.dispatchEvent(new MouseEvent('click',{bubbles:true,cancelable:true}));
    return true;
  });
  await page.waitForFunction((selector) => (
    !!document.querySelector(selector)
    || [...document.querySelectorAll('input')].some(el => (el.getAttribute('placeholder') || '').includes('搜索'))
  ), { timeout: 10000 }, TOOL_STORE_SEARCH_SELECTOR).catch(() => {});
  const toolStoreLoaded = await page.evaluate((navClicked, selector)=>navClicked&&document.body.innerText.includes('插件中心')&&(
    !!document.querySelector(selector)
    || [...document.querySelectorAll('input')].some(el => (el.getAttribute('placeholder') || '').includes('搜索'))
  ), navClicked, TOOL_STORE_SEARCH_SELECTOR);
  const navDebug = toolStoreLoaded ? '' : await page.evaluate(() => JSON.stringify({
    currentView: document.querySelector('[data-testid="app-root"]')?.getAttribute('data-current-view') || null,
    navs: [...document.querySelectorAll('[data-nav]')].map(node => ({ nav: node.getAttribute('data-nav'), text: (node.textContent || '').trim(), title: node.getAttribute('title') || '' })),
    text: document.body.innerText.slice(0, 240),
  })).then(detail => JSON.stringify({ detail: JSON.parse(detail), errors: errors.slice(0, 5) }));
  rec('工具商店真实页面加载', toolStoreLoaded, navDebug);

  // G3 混合态（评审 MAJOR1）：MCP(gongwen)未装、companion 技能(government-writing)
  // 独立已装——卡片动作须来自技能级 readiness（卸载入口），而非未装 MCP 的
  // 安装/配置；旧实现两者并存（卡片「已安装」却只剩「安装」按钮）。
  await search(page,'党政机关公文写作');
  rec('混合态 companion 卡展示技能级卸载入口',await page.evaluate(()=>{
    const btns=[...document.querySelectorAll('button')].filter(b=>b.getAttribute('data-tool-id')==='government-writing');
    return btns.some(b=>(b.textContent||'').trim()==='卸载')
      &&!btns.some(b=>['安装','配置'].includes((b.textContent||'').trim()));
  }));
  await action(page,'党政机关公文写作','卸载','government-writing'); await dismiss(page);
  rec('混合态卸载走技能级卸载命令',await page.evaluate(()=>{
    const state=window.__TOOL_STORE_TEST__;
    return state.calls.some(x=>x.cmd==='uninstall_marketplace_skill'&&x.args.skillId==='government-writing')
      &&!state.calls.some(x=>x.cmd==='uninstall_marketplace_tool'&&x.args.toolId==='gongwen')
      &&state.skills['government-writing']===false;
  }));
  await search(page,'党政机关公文写作');
  rec('混合态卸载后卡片回退包级安装入口',await page.evaluate(()=>{
    const btns=[...document.querySelectorAll('button')].filter(b=>b.getAttribute('data-tool-id')==='government-writing');
    return btns.some(b=>(b.textContent||'').trim()==='安装');
  }));

  await action(page,'高德天气','配置','weather');
  rec('高德天气安装前展示必填 Key 配置',await page.evaluate(()=>{
    const input=document.querySelector('input[type="password"][placeholder="粘贴高德 Web 服务 Key"]');
    return document.body.innerText.includes('高德天气 Key')&&!!input;
  }));
  // 回归：配置弹窗的「查看文档」按钮曾是全文件唯一不带 .catch 的 open_external_url
  // 调用点，白名单拒绝时点击无声无息（PR779 评审 m1，与 QR 弹窗同病）。钉住拒绝
  // 必须像连接流程一样冒出可见报错，而不是静默。
  await page.evaluate(() => { window.__TOOL_STORE_TEST__.failOpenExternal = true; });
  await clickExact(page, '去创建 Web 服务 Key →'); await sleep(150);
  rec('天气配置弹窗文档按钮被白名单拒绝时显示可见报错',await page.evaluate(()=>document.body.innerText.includes('未能打开浏览器')));
  await page.evaluate(() => { window.__TOOL_STORE_TEST__.failOpenExternal = false; });
  await dismiss(page);
  const weatherInput=await page.$('input[type="password"][placeholder="粘贴高德 Web 服务 Key"]');
  await weatherInput.type('amap-test-token');
  await clickExact(page,'连接'); await sleep(260);
  rec('高德天气经 Env 凭据配置连接',await page.evaluate(()=>{
    const call=[...window.__TOOL_STORE_TEST__.calls].reverse().find(x=>x.cmd==='install_marketplace_tool'&&x.args.toolId==='weather');
    return window.__TOOL_STORE_TEST__.installed.weather&&call?.args?.config?.AMAP_KEY==='amap-test-token';
  }));
  rec('安装成功卡报告校验发现的工具清单',await page.evaluate(()=>
    document.body.innerText.includes('已验证，发现工具')&&document.body.innerText.includes('gaode_weather_query')));
  // 清单远端可控，展示双重截断+溢出计数，且提示语与副标题并存（清单卡是
  // 唯一 showInstallHint 开启的卡片）。未截断/未封顶/提示语丢失任一发生即红。
  rec('成功卡清单截断:8 上限+超长名截断到 64+溢出计数+提示语并存',await page.evaluate(()=>{
    const text=document.body.innerText;
    return text.includes('gaode_weather_query')
      && text.includes('gaode_'+'x'.repeat(58))
      && !text.includes('x'.repeat(70))
      && !text.includes('gaode_ninth_overflow_probe')
      && !text.includes('gaode_tenth_overflow_probe')
      && text.includes('+2')
      && text.includes('新工具开关默认关闭');
  }));

  // 安装成功后的「新建会话」是商城数据与聊天页之间唯一的业务交叉点。
  // 真实点击这条链路，确保新会话的工具欢迎卡能加载，并继续走原聊天发送入口。
  await clickExact(page,'新建会话');
  await page.waitForFunction(() => document.body.innerText.includes('杭州今天天气'), {timeout:10000}).catch(()=>{});
  rec('安装后新会话展示工具欢迎卡',await page.evaluate(() =>
    document.body.innerText.includes('杭州今天天气')
      && document.body.innerText.includes('已安装 · 首次提问时自动开启')));
  await clickExact(page,'杭州今天天气');
  // 等两条 invoke 真实落地再断言(固定 sleep 会把慢机误报为失败)。
  await page.waitForFunction(() => {
    const calls=window.__TOOL_STORE_TEST__.calls;
    return calls.some(x=>x.cmd==='enable_marketplace_packages'&&(x.args.packageIds||[]).includes('weather')&&x.args.scope==='plain')
      &&calls.some(x=>x.cmd==='chat'&&x.args.message==='杭州今天天气');
  }, {timeout:10000}).catch(()=>{});
  rec('欢迎问题点击沿用聊天发送链路',await page.evaluate(() => {
    const calls=window.__TOOL_STORE_TEST__.calls;
    return calls.some(x=>x.cmd==='enable_marketplace_packages'&&(x.args.packageIds||[]).includes('weather')&&x.args.scope==='plain')
      &&calls.some(x=>x.cmd==='chat'&&x.args.message==='杭州今天天气');
  }));
  await page.evaluate(()=>document.querySelector('[data-nav="toolstore"]')?.dispatchEvent(new MouseEvent('click',{bubbles:true,cancelable:true})));
  await page.waitForFunction((selector) => !!document.querySelector(selector), {timeout:10000}, TOOL_STORE_SEARCH_SELECTOR).catch(()=>{});
  await dismiss(page);

  await action(page,'同花顺问财','配置','iwencai');
  rec('同花顺问财安装前展示必填 Key 配置',await page.evaluate(()=>{
    const input=document.querySelector('input[type="password"][placeholder="粘贴 IWENCAI_API_KEY"]');
    return document.body.innerText.includes('问财 Key')&&!!input;
  }));
  const iwencaiInput=await page.$('input[type="password"][placeholder="粘贴 IWENCAI_API_KEY"]');
  await iwencaiInput.type('iwencai-test-token');
  await clickExact(page,'连接'); await sleep(260); await dismiss(page);
  rec('同花顺问财经 Env 凭据配置连接',await page.evaluate(()=>{
    const call=[...window.__TOOL_STORE_TEST__.calls].reverse().find(x=>x.cmd==='install_marketplace_tool'&&x.args.toolId==='iwencai');
    return window.__TOOL_STORE_TEST__.installed.iwencai&&call?.args?.config?.IWENCAI_API_KEY==='iwencai-test-token';
  }));

  const composerChangedBeforeQcc = await page.evaluate(()=>window.__TOOL_STORE_TEST__.composerChanged);
  // qcc 新旅程（#575）：manifest 声明可选 QCC_API_KEY 后，连接先弹可选配置，
  // 空提交照常安装并进入 OAuth——与后端 bundle_readiness 下发 config_fields 的
  // 生产形态一致（mock 见 bundle_readiness 分支的 qcc 条目）。
  await action(page,'企查查','连接','qcc');
  rec('企查查连接先展示可选 Key 配置',await page.evaluate(()=>{
    const input=document.querySelector('input[type="password"]');
    return !!input&&document.body.innerText.includes('企查查 API Key（可选）');
  }));
  await clickExact(page,'连接'); await sleep(260);
  rec('企查查空提交后走 OAuth 且不再展示 Key 输入',await page.evaluate(()=>{
    const install=[...window.__TOOL_STORE_TEST__.calls].reverse().find(x=>x.cmd==='install_marketplace_tool'&&x.args.toolId==='qcc');
    return document.body.innerText.includes('正在连接「企查查」')
      &&[...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='取消')
      &&!document.querySelector('input[type="password"]')
      &&!!install&&!(install.args.config&&install.args.config.QCC_API_KEY);
  }));
  await clickExact(page,'取消'); await sleep(180);
  rec('企查查取消命令与授权请求使用同一 requestId',await page.evaluate(()=>{
    const calls=window.__TOOL_STORE_TEST__.calls;
    const start=[...calls].reverse().find(x=>x.cmd==='start_marketplace_tool_oauth_login'&&x.args.toolId==='qcc');
    const cancel=[...calls].reverse().find(x=>x.cmd==='cancel_marketplace_tool_oauth_login'&&x.args.toolId==='qcc');
    return !!start&&!!cancel&&start.args.requestId===cancel.args.requestId;
  }));
  rec('企查查取消授权后保持待授权态',await page.evaluate(()=>window.__TOOL_STORE_TEST__.installed.qcc&&[...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='重新授权')));
  rec('企查查未授权不通知 composer 刷新',await page.evaluate(before=>window.__TOOL_STORE_TEST__.composerChanged===before, composerChangedBeforeQcc));
  await dismiss(page);

  for (const [query,id,buttonId] of [['PPT 生成','pptx','pptx'],['公文写作','gongwen','government-writing']]) {
    await action(page,query,'安装',buttonId); await dismiss(page);
    const installed=await page.evaluate(id=>!!window.__TOOL_STORE_TEST__.installed[id],id);
    rec(`${query} 经 UI 安装`,installed);
  }

  await action(page,'智慧芽专利&文献','配置','patsnap-search');
  rec('智慧芽安装前展示 API Key 配置',await page.evaluate(()=>{
    const input=document.querySelector('input[type="password"][placeholder="粘贴你的智慧芽 API Key"]');
    return document.body.innerText.includes('填写智慧芽 API Key')&&!!input;
  }));
  const patsnapInput=await page.$('input[type="password"][placeholder="粘贴你的智慧芽 API Key"]');
  await patsnapInput.type('patsnap-test-token');
  await clickExact(page,'连接'); await sleep(260); await dismiss(page);
  rec('智慧芽经 Header 凭据配置连接',await page.evaluate(()=>{
    const call=[...window.__TOOL_STORE_TEST__.calls].reverse().find(x=>x.cmd==='install_marketplace_tool'&&x.args.toolId==='patsnap-search');
    return window.__TOOL_STORE_TEST__.installed['patsnap-search']&&call?.args?.config?.PATSNAP_API_KEY==='patsnap-test-token';
  }));

  await action(page,'腾讯文档 MCP','配置','tencent-docs');
  rec('腾讯文档安装前展示个人 Token 配置',await page.evaluate(()=>{
    const input=document.querySelector('input[type="password"][placeholder="粘贴腾讯文档个人 Token"]');
    return document.body.innerText.includes('连接腾讯文档')&&!!input;
  }));
  const tdocInput=await page.$('input[type="password"][placeholder="粘贴腾讯文档个人 Token"]');
  await tdocInput.type('tdoc-test-token');
  await clickExact(page,'连接'); await sleep(260); await dismiss(page);
  rec('腾讯文档经 Token 凭据配置连接',await page.evaluate(()=>{
    const call=[...window.__TOOL_STORE_TEST__.calls].reverse().find(x=>x.cmd==='install_marketplace_tool'&&x.args.toolId==='tencent-docs');
    return window.__TOOL_STORE_TEST__.installed['tencent-docs']&&call?.args?.config?.TENCENT_DOCS_TOKEN==='tdoc-test-token';
  }));

  await action(page,'腾讯 ima','配置','ima');
  rec('腾讯 ima 安装前展示 Client ID 和 API Key 配置',await page.evaluate(()=>{
    const client=document.querySelector('input[type="password"][placeholder="Client ID"]');
    const key=document.querySelector('input[type="password"][placeholder="API Key"]');
    return document.body.innerText.includes('连接腾讯 ima')&&!!client&&!!key;
  }));
  const imaClientInput=await page.$('input[type="password"][placeholder="Client ID"]');
  await imaClientInput.type('ima-client-test');
  const imaKeyInput=await page.$('input[type="password"][placeholder="API Key"]');
  await imaKeyInput.type('ima-api-test');
  await clickExact(page,'连接'); await sleep(260); await dismiss(page);
  rec('腾讯 ima 走 OpenAPI Skill 连接命令',await page.evaluate(()=>{
    const state=window.__TOOL_STORE_TEST__;
    const generic=state.calls.some(x=>x.cmd==='install_marketplace_tool'&&x.args.toolId==='ima');
    return state.connected.ima&&state.skills['ima-skills']&&state.lastImaConnect?.clientId==='ima-client-test'&&state.lastImaConnect?.apiKey==='ima-api-test'&&!generic;
  }));

  // ima 认领技能的「更新」入口只由 updateAvailable 注入（后端 actions 不含
  // update，见 TsActionBtn ima 注释）。回归：弹窗内更新成功后「更新」必须随
  // 实时 updateAvailable 即时消失——旧表现快照滞留 true，「更新」幻影滞留到
  // 重开弹窗，再点会对同版本重复走覆盖式更新（与详情弹窗按钮滞留同类）。
  await page.evaluate(() => {
    const heading=[...document.querySelectorAll('h3')].find(el => (el.textContent || '').trim()==='腾讯 ima');
    if (heading) heading.click();
  });
  await sleep(220);
  rec('ima 弹窗打开时列表与详情各有「更新」（updateAvailable 注入）',await page.evaluate(() => (
    document.querySelectorAll('button[data-testid="tool-store-update"][data-tool-id="ima"]').length === 2
  )));
  await clickExact(page, '更新'); await sleep(220);
  await clickExact(page, '更新'); await sleep(260);
  // 轮询条件必须先等 busy 结束（busy 期间动作区只剩「...」，「更新」会暂时
  // 消失）：以「断开」回到动作区且「更新」仍不在为准。
  const imaUpdateGone=await page.waitForFunction(() => {
    const actions=[...document.querySelectorAll('button[data-testid="tool-store-action"][data-tool-id="ima"]')];
    return actions.some(b => (b.textContent || '').trim()==='断开')
      && document.querySelectorAll('button[data-testid="tool-store-update"][data-tool-id="ima"]').length === 0;
  }, { timeout: 8000 }).then(() => true).catch(() => false);
  rec('ima 弹窗内更新完成后「更新」按钮即时消失',imaUpdateGone);
  await dismiss(page);
  await closeDetail(page,'腾讯 ima');

  await action(page,'Obsidian 知识库','安装','obsidian');
  rec('Obsidian 缺库时先展示引导',await page.evaluate(()=>document.body.innerText.includes('还没有笔记库')));
  await clickExact(page,'我已新建，重新检测'); await sleep(250); await dismiss(page);
  rec('Obsidian 重检成功后安装',await page.evaluate(()=>!!window.__TOOL_STORE_TEST__.installed.obsidian&&window.__TOOL_STORE_TEST__.obsidianChecks===2));

  await search(page,'党政机关公文写作');
  rec('公文配套技能与 MCP 安装态联动',await page.evaluate(()=>[...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='卸载')));
  await action(page,'数据分析可视化','安装','visualizer'); await dismiss(page);
  rec('独立可视化技能经 UI 安装',await page.evaluate(()=>window.__TOOL_STORE_TEST__.skills.visualizer));

  await action(page,'高德天气','卸载','weather'); await dismiss(page);
  rec('MCP 经 UI 卸载并刷新状态',await page.evaluate(()=>!window.__TOOL_STORE_TEST__.installed.weather));

  const composerChangedBeforeYuandian = await page.evaluate(()=>window.__TOOL_STORE_TEST__.composerChanged);
  await action(page,'华宇元典法律数据','连接','yuandian-mcp');
  rec('元典写配置阶段不可取消',await page.evaluate(()=>document.body.innerText.includes('正在写入 MCP 配置')&&![...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='取消')));
  await page.evaluate(()=>window.__TOOL_STORE_TEST__.finishOAuthInstall()); await sleep(180);
  rec('元典 OAuth loading 弹窗可取消',await page.evaluate(()=>{
    const text = document.body.innerText;
    return (text.includes('正在连接元典法律') || text.includes('正在连接「华宇元典法律数据」'))
      && [...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='取消');
  }));
  await clickExact(page,'取消'); await sleep(180);
  rec('元典取消命令与授权请求使用同一 requestId',await page.evaluate(()=>{
    const calls=window.__TOOL_STORE_TEST__.calls;
    const start=[...calls].reverse().find(x=>x.cmd==='start_marketplace_tool_oauth_login');
    const cancel=[...calls].reverse().find(x=>x.cmd==='cancel_marketplace_tool_oauth_login');
    return !!start&&!!cancel&&start.args.toolId===cancel.args.toolId&&start.args.requestId===cancel.args.requestId;
  }));
  rec('元典取消授权后不显示已连接',await page.evaluate(()=>!document.body.innerText.includes('已连接「华宇元典法律数据」')));
  rec('元典取消授权后保持待授权态',await page.evaluate(()=>window.__TOOL_STORE_TEST__.installed['yuandian-mcp']&&[...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='重新授权')));
  rec('元典未授权不通知 composer 刷新',await page.evaluate(before=>window.__TOOL_STORE_TEST__.composerChanged===before, composerChangedBeforeYuandian));
  await dismiss(page);

  const composerChangedBeforeCanva = await page.evaluate(()=>window.__TOOL_STORE_TEST__.composerChanged);
  await action(page,'Canva 可画','连接','canva-mcp');
  rec('Canva 写配置阶段使用自身名称',await page.evaluate(()=>document.body.innerText.includes('正在连接「Canva 可画」')&&document.body.innerText.includes('正在写入 MCP 配置')));
  await page.evaluate(()=>window.__TOOL_STORE_TEST__.finishOAuthInstall()); await sleep(180);
  rec('Canva OAuth loading 弹窗可取消',await page.evaluate(()=>document.body.innerText.includes('正在连接「Canva 可画」')&&[...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='取消')));
  await clickExact(page,'取消'); await sleep(180);
  rec('Canva 取消命令保持工具与 requestId 一致',await page.evaluate(()=>{
    const calls=window.__TOOL_STORE_TEST__.calls;
    const start=[...calls].reverse().find(x=>x.cmd==='start_marketplace_tool_oauth_login');
    const cancel=[...calls].reverse().find(x=>x.cmd==='cancel_marketplace_tool_oauth_login');
    return !!start&&!!cancel&&start.args.toolId==='canva-mcp'&&cancel.args.toolId==='canva-mcp'&&start.args.requestId===cancel.args.requestId;
  }));
  rec('Canva 取消授权后保持待授权态',await page.evaluate(()=>window.__TOOL_STORE_TEST__.installed['canva-mcp']&&[...document.querySelectorAll('button')].some(b=>(b.textContent||'').trim()==='重新授权')));
  rec('Canva 未授权不通知 composer 刷新',await page.evaluate(before=>window.__TOOL_STORE_TEST__.composerChanged===before, composerChangedBeforeCanva));
  await dismiss(page);

  const connectors=[
    ['飞书（Lark）','feishu','feishu:connected',['feishu_ensure_cli','feishu_connect_begin']],
    ['企业微信','wecom','wecom:connected',['wecom_ensure_cli','wecom_connect_begin']],
    ['钉钉','dingtalk','dingtalk:connected',['dingtalk_ensure_cli','dingtalk_connect_begin','dingtalk_apply_skills']],
    ['腾讯会议','tmeet','tmeet:connected',['tmeet_ensure_cli','tmeet_connect_begin','tmeet_apply_skills']],
  ];
  for(const [query,id,event,commands] of connectors){
    await action(page,query,'连接',id);
    if(id==='feishu'){
      // 刀9：版本号切后端源（mock 的 9.9.9-lock 与 tsToolsData 任何版本都不同,
      // 命中即证明渲染来自 bundle_readiness 的 bundle.version）
      rec('飞书详情版本号以后端 lock 表为准',await page.evaluate(()=>document.body.innerText.includes('v9.9.9-lock')));
    }
    if(id==='wecom'){
      // WeCom QR renders through the standalone modal, which is derived directly
      // from the connector-flow state (phase==='qr'); the factory listener is the
      // single path that invokes wecom_apply_skills per connect. Pinned behaviors
      // are unchanged: the backend-emitted qr_data_url goes straight into <img>;
      // an allowlist-rejected "Open in browser" must surface a visible error
      // (previously silent); cancel must clear the flow card — backend cancel is
      // silent, no wecom:error implicit cleanup.
      await page.evaluate(() => window.__emitTauri('wecom:qr', {
        phase: 'authorize',
        url: 'https://work.weixin.qq.com/ai/qc/gen?source=wecom_cli_external&test=1',
        qr_data_url: 'data:image/png;base64,AAAA',
      }));
      await sleep(150);
      rec('WeCom flow card renders the backend-issued QR', await page.evaluate(() => {
        const img = [...document.querySelectorAll('img')].find(i => (i.getAttribute('src') || '') === 'data:image/png;base64,AAAA');
        return !!img && document.body.innerText.includes('用企业微信 App 扫一扫');
      }));
      await page.evaluate(() => { window.__TOOL_STORE_TEST__.failOpenExternal = true; });
      await clickExact(page, '在浏览器打开 ↗'); await sleep(150);
      rec('WeCom browser-open rejection shows a visible topmost alert', await page.evaluate(() => {
        if (!document.body.innerText.includes('未能打开浏览器')) return false;
        // innerText is blind to occlusion: also verify via elementFromPoint that the alert's
        // fullscreen layer is the topmost hit at its own center, guarding against a
        // same-level body portal (e.g. the detail modal) covering it again.
        const title = [...document.querySelectorAll('div')].find(d => (d.textContent || '').trim().startsWith('未能打开浏览器'));
        let layer = title;
        while (layer && !(layer.classList.contains('fixed') && layer.classList.contains('inset-0'))) layer = layer.parentElement;
        if (!layer) return false;
        const r = layer.getBoundingClientRect();
        let top = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
        while (top && top !== layer) top = top.parentElement;
        return top === layer;
      }));
      await page.evaluate(() => { window.__TOOL_STORE_TEST__.failOpenExternal = false; });
      await dismiss(page);
      // Backend `wecom:error` events are the only ingress that carries real raw
      // backend text (the Rust json! message field); the card must render the
      // localized category message and never the raw payload or its details.
      await page.evaluate(() => window.__emitTauri('wecom:error', {
        phase: 'authorize',
        code: 'auth_failed',
        message: 'RAW后端诊断 payload secret_token=abcdef 授权流程中断',
      }));
      await sleep(150);
      rec('WeCom backend error event renders localized copy without the raw payload', await page.evaluate((authFailedCopy) => {
        const text = document.body.innerText;
        return text.includes(authFailedCopy) && !text.includes('secret_token') && !text.includes('RAW后端诊断');
      }, wecomAuthFailedCopy));
      await clickExact(page, '关闭'); await sleep(150);
      // A late backend error after the card was closed must not fabricate a
      // fresh error card (the flow store is null; the listener drops the event).
      await page.evaluate(() => window.__emitTauri('wecom:error', {
        phase: 'authorize',
        code: 'auth_failed',
        message: 'RAW后端诊断 payload secret_token=abcdef 授权流程中断',
      }));
      await sleep(150);
      rec('WeCom late backend error after close does not resurrect the card', await page.evaluate((authFailedCopy) => (
        !document.body.innerText.includes(authFailedCopy)
      ), wecomAuthFailedCopy));
      // Re-open the flow card through the real connect path first: a late QR
      // event must not fabricate a card from a closed flow (the listener drops
      // it), so the QR restore below only works on a card opened by a connect.
      await clickExact(page, '连接'); await sleep(260);
      await page.evaluate(() => window.__emitTauri('wecom:qr', {
        phase: 'authorize',
        url: 'https://work.weixin.qq.com/ai/qc/gen?source=wecom_cli_external&test=1',
        qr_data_url: 'data:image/png;base64,AAAA',
      }));
      await sleep(150);
      await clickExact(page, '取消'); await sleep(150);
      rec('WeCom flow-card cancel clears the flow card', await page.evaluate(() => {
        const qrImg = [...document.querySelectorAll('img')].some(i => (i.getAttribute('src') || '') === 'data:image/png;base64,AAAA');
        return !qrImg && !document.body.innerText.includes('用企业微信 App 扫一扫');
      }));
      // 真实用户旅程回归前置：重新走到扫码相位并停在那里（QR 在屏），让下方
      // 共享的 wecom:connected 事件落在 qr 相位上——与「扫码成功时二维码卡正
      // 开着」一致，done 转换才会触发组件级收尾（loadBackendState 刷新连接态）。
      await clickExact(page, '连接'); await sleep(260);
      await page.evaluate(() => window.__emitTauri('wecom:qr', {
        phase: 'authorize',
        url: 'https://work.weixin.qq.com/ai/qc/gen?source=wecom_cli_external&test=1',
        qr_data_url: 'data:image/png;base64,AAAA',
      }));
      await sleep(150);
      // 前置本身须验屏：下方按钮切换断言实际钉的是「connected 落在非空 flow
      // 上」，running 相位也能绿；这里钉住二维码确实在屏，旅程保真才成立。
      rec('WeCom 重入扫码相位且二维码在屏（连接完成回归前置）', await page.evaluate(() => {
        const img = [...document.querySelectorAll('img')].find(i => (i.getAttribute('src') || '') === 'data:image/png;base64,AAAA');
        return !!img && document.body.innerText.includes('用企业微信 App 扫一扫');
      }));
    }
    if(id==='tmeet'){
      await page.evaluate(() => window.__emitTauri('tmeet:qr', {
        phase: 'authorize',
        url: 'https://meeting.tencent.com/test-auth',
        qr_data_url: 'data:image/svg+xml;base64,PHN2Zy8+',
      }));
      await sleep(120);
      rec('腾讯会议收到授权 URL 后自动打开浏览器', await page.evaluate(() => {
        const call = [...window.__TOOL_STORE_TEST__.calls].reverse()
          .find(x => x.cmd === 'open_external_url');
        return call?.args?.url === 'https://meeting.tencent.com/test-auth'
          && document.body.innerText.includes('已打开浏览器登录页');
      }));
      const beforeApply = await page.evaluate(() => window.__TOOL_STORE_TEST__.calls
        .filter(x => x.cmd === 'tmeet_apply_skills').length);
      await page.evaluate(() => window.__emitTauri('tmeet:connected', {}));
      await sleep(180);
      rec('腾讯会议成功事件必须二次确认真实登录态', await page.evaluate(({ beforeApply, authFailedCopy }) => {
        const afterApply = window.__TOOL_STORE_TEST__.calls
          .filter(x => x.cmd === 'tmeet_apply_skills').length;
        return afterApply === beforeApply
          && !document.body.innerText.includes('已连接腾讯会议')
          && document.body.innerText.includes(authFailedCopy);
      }, { beforeApply, authFailedCopy: tmeetAuthFailedCopy }));
      // Regression: when the readiness re-check passes but the skill write itself throws, the card
      // must report skills_enable_failed — authorization demonstrably succeeded, so auth_failed is false.
      await page.evaluate(() => {
        window.__TOOL_STORE_TEST__.connected.tmeet = true; // readiness re-check now passes
        window.__TOOL_STORE_TEST__.failApplySkills = true;
        return window.__emitTauri('tmeet:connected', {});
      });
      await sleep(180);
      rec('腾讯会议授权成功但技能写入失败须报技能启用失败', await page.evaluate(({ skillsFailedCopy, authFailedCopy }) => (
        document.body.innerText.includes(skillsFailedCopy)
        && !document.body.innerText.includes(authFailedCopy)
        && !document.body.innerText.includes('已连接腾讯会议')
      ), { skillsFailedCopy: tmeetSkillsFailedCopy, authFailedCopy: tmeetAuthFailedCopy }));
      await page.evaluate(() => { window.__TOOL_STORE_TEST__.failApplySkills = false; });
    }
    await page.evaluate((id,event)=>{window.__TOOL_STORE_TEST__.connected[id]=true;return window.__emitTauri(event,{});},id,event);
    await sleep(180); await dismiss(page);
    const info=await page.evaluate(({commands})=>({calls:commands.every(c=>window.__TOOL_STORE_TEST__.calls.some(x=>x.cmd===c)),seen:window.__TOOL_STORE_TEST__.calls.map(x=>x.cmd)}),{commands});
    rec(`${query} 授权编排命令与成功事件`,info.calls,info.calls?'':JSON.stringify(info.seen.slice(-12)));
    if(id==='feishu'||id==='wecom'){
      // 回归（用户实机报告）：连接成功后详情弹窗还开着——动作按钮必须随
      // bundle_readiness 即时切换为「断开」、已连接横幅出现；快照滞留的旧表现
      // 是按钮停在「连接」而横幅已「已连接」，重开弹窗才恢复。横幅在 done 卡
      // 1.8s 收起后才显示，轮询等待收起计时器走完（上限 8s 防 CI 慢机 flake）。
      // 只看动作按钮（data-testid=tool-store-action）：详情页已连接卡还并列
      // 「导出」按钮（同 data-tool-id），不能进 every 判定。
      const switched = await page.waitForFunction(({id,name})=>{
        const buttons=[...document.querySelectorAll(`button[data-testid="tool-store-action"][data-tool-id="${id}"]`)];
        return buttons.length>0
          &&buttons.every(b=>(b.textContent||'').trim()==='断开')
          &&document.body.innerText.includes(`已连接${name}`);
      },{timeout:8000},{id,name:{feishu:'飞书',wecom:'企业微信'}[id]}).then(()=>true).catch(()=>false);
      rec(`${query} 连接完成后详情弹窗按钮即时切换为断开`,switched);
    }
    await closeDetail(page,query);
  }

  // 管理可见性（四轮评审）：加载成功时勾选框可用；读取失败时勾选框禁用、
  // 有错误提示且不产生静默写入。
  await search(page,'高德天气');
  await page.click('[data-testid="tool-store-manage-visibility"]');
  await sleep(300);
  rec('可见性加载成功后勾选框可交互',await page.evaluate(()=>{
    const boxes=[...document.querySelectorAll('input[type="checkbox"]')];
    return boxes.length>0&&boxes.some(b=>!b.disabled);
  }));
  await page.click('[data-testid="tool-store-manage-visibility"]');
  await page.evaluate(()=>{window.__TOOL_STORE_TEST__.failVisibility=true;});
  await sleep(80);
  await page.click('[data-testid="tool-store-manage-visibility"]');
  await sleep(300);
  rec('可见性读取失败时勾选框禁用且提示',await page.evaluate(()=>{
    const boxes=[...document.querySelectorAll('input[type="checkbox"]')];
    const noWrite=!window.__TOOL_STORE_TEST__.calls.some(x=>x.cmd==='set_bundle_visibility');
    return boxes.length>0&&boxes.every(b=>b.disabled)&&noWrite&&document.body.innerText.includes('读取可见性配置失败');
  }));
  // The failure alert overlay can swallow this close click under puppeteer 26's
  // covered-element hit-testing, so clear the alert first (the click itself
  // stays the management-state toggle).
  await dismiss(page);
  await page.click('[data-testid="tool-store-manage-visibility"]');

  // companion 卡可见性 id 往返（五轮评审）：勾选隐藏的写入须归一为所属包 id
  // （government-writing→gongwen，与安装态联动同源 skillToMcp）；mock 复刻后端归一后
  // 重进管理态读回，勾选态须保持——旧实现写技能 id、读回包 id，勾选永不命中。
  await page.evaluate(()=>{window.__TOOL_STORE_TEST__.failVisibility=false;});
  await search(page,'党政机关公文写作');
  // 上一轮读取失败的告警遮罩可能吞掉关闭点击，先按实际状态确保已退出管理态。
  await setManaging(page,false);
  await setManaging(page,true);
  const boxBefore=await visibilityBox(page,'党政机关公文写作','普通会话',false);
  rec('companion 卡可见性勾选框初始为可见',boxBefore.found&&boxBefore.checked&&!boxBefore.disabled,
    boxBefore.found?'':await page.evaluate(()=>JSON.stringify({
      boxes:[...document.querySelectorAll('input[type="checkbox"]')].length,
      labels:[...document.querySelectorAll('label')].map(l=>(l.textContent||'').trim()).slice(0,10),
      hasCard:document.body.innerText.includes('党政机关公文写作'),
      managing:[...document.querySelectorAll('[data-testid="tool-store-manage-visibility"]')].map(b=>(b.textContent||'').trim()),
    })));
  await visibilityBox(page,'党政机关公文写作','普通会话',true);
  await sleep(250);
  rec('companion 卡隐藏写入归一为所属包 id',await page.evaluate(()=>{
    const call=[...window.__TOOL_STORE_TEST__.calls].reverse().find(x=>x.cmd==='set_bundle_visibility'&&x.args.scope==='plain');
    return !!call&&call.args.bundleIds.includes('gongwen')&&!call.args.bundleIds.includes('government-writing');
  }));
  await setManaging(page,false);
  await setManaging(page,true);
  const boxAfterHide=await visibilityBox(page,'党政机关公文写作','普通会话',false);
  rec('companion 卡隐藏后重进读回仍为隐藏（往返一致）',boxAfterHide.found&&!boxAfterHide.checked);
  await visibilityBox(page,'党政机关公文写作','普通会话',true);
  await sleep(250);
  await setManaging(page,false);
  await setManaging(page,true);
  const boxAfterShow=await visibilityBox(page,'党政机关公文写作','普通会话',false);
  rec('companion 卡恢复可见后重进读回为可见',boxAfterShow.found&&boxAfterShow.checked);
  await setManaging(page,false);

  const calls=await page.evaluate(()=>window.__TOOL_STORE_TEST__.calls);
  rec('用户 Key 工具安装调用携带对应配置',calls.filter(x=>x.cmd==='install_marketplace_tool').every(x=>{
    if(x.args.toolId==='weather')return Object.keys(x.args.config||{}).join(',')==='AMAP_KEY';
    if(x.args.toolId==='iwencai')return Object.keys(x.args.config||{}).join(',')==='IWENCAI_API_KEY';
    if(x.args.toolId==='patsnap-search')return Object.keys(x.args.config||{}).join(',')==='PATSNAP_API_KEY';
    if(x.args.toolId==='tencent-docs')return Object.keys(x.args.config||{}).join(',')==='TENCENT_DOCS_TOKEN';
    if(x.args.toolId==='ima')return false;
    return x.args&&x.args.toolId&&!x.args.config;
  }));

  // Built-in plugins subpage (contract §3.1 transparency/audit window):
  // toolbar entry -> read-only card field assertions -> back to the main list.
  // session-reader comes from the mocked list_marketplace_tools
  // (builtin===true + visibility:system); the builtin skill (visual design) comes
  // from tsSkillsData static data — both land on the same subpage.
  await page.click('[data-testid="tool-store-builtin-plugins"]');
  await sleep(300);
  const builtinPage=await page.evaluate(()=>{
    const list=document.querySelector('[data-testid="builtin-plugin-list"]');
    if(!list)return {list:false};
    const cards=[...list.querySelectorAll('[data-testid="builtin-plugin-card"]')];
    const text=c=>(c&&(c.textContent||''))||'';
    const sr=cards.find(c=>c.getAttribute('data-tool-id')==='session-reader');
    return {
      list:true,
      sr:!!sr,
      badge:text(sr).includes('内置 · 始终启用'),
      tools:text(sr).includes('read_session')&&text(sr).includes('list_sessions'),
      level:text(sr).includes('L0'),
      version:text(sr).includes('v8.8.8'),
      access:text(sr).includes('本机会话存储（只读）'),
      // Read-only: the card carries no buttons at all (no uninstall/toggle/
      // configure actions).
      noAction:!!sr&&sr.querySelector('button')===null,
      skill:cards.some(c=>text(c).includes('视觉设计')),
      // The mode-controlled builtin skill must show the mode-controlled badge
      // on this audit page (agreeing with its store card), never "always on"
      // (review round-5 M3).
      skillCardText:(()=>{const c=cards.find(c=>text(c).includes('视觉设计'));return c?(c.textContent||''):null;})(),
    };
  });
  rec('builtin subpage card fields (badge/tool list/security level/version/data access/read-only without buttons)',
    builtinPage.list&&builtinPage.sr&&builtinPage.badge&&builtinPage.tools&&builtinPage.level&&builtinPage.version&&builtinPage.access&&builtinPage.noAction&&builtinPage.skill,
    builtinPage.list?'':JSON.stringify(builtinPage));
  rec('builtin subpage mode-controlled skill badge agrees with the store card',
    !!builtinPage.skillCardText&&builtinPage.skillCardText.includes('内置 · 受模式控制')&&!builtinPage.skillCardText.includes('内置 · 始终启用'),
    builtinPage.skillCardText===null?'card missing':builtinPage.skillCardText);
  await page.click('[data-testid="builtin-plugins-back"]');
  await sleep(200);
  rec('builtin subpage returns to the main list',await page.evaluate((selector)=>(
    !document.querySelector('[data-testid="builtin-plugin-list"]')
    &&(!!document.querySelector(selector)||[...document.querySelectorAll('input')].some(el=>(el.getAttribute('placeholder')||'').includes('搜索')))
  ),TOOL_STORE_SEARCH_SELECTOR));
  rec('页面无未处理 JavaScript 异常',errors.length===0,errors.slice(0,2).join(' | '));

  await browser.close();
  fs.rmSync(PROFILE,{recursive:true,force:true});
  const failed=results.filter(r=>!r.pass).length;
  console.log(failed?`\n❌ ${failed}/${results.length} FAILED`:`\n✅ ALL ${results.length} PASS`);
  const { fixtureScope } = await import('./helpers/fixture-scope.mjs');
  await fixtureScope.close();
  process.exit(failed?1:0);
// eslint-disable-next-line unicorn/prefer-top-level-await -- smoke script keeps its existing async main() structure
})().catch(async e=>{
  console.error('FATAL',e.stack||e);
  // startUiTestServer has already filed a registered http receipt into the CI
  // ledger before the browser launch could fail. Exiting without close() used
  // to leave that receipt registered, so the ledger gate failed the job even
  // when the runner's one retry released only its own receipts. Await the
  // teardown on the error path; a teardown that cannot confirm its resources
  // keeps them blocking on purpose.
  try {
    const { fixtureScope } = await import('./helpers/fixture-scope.mjs');
    await fixtureScope.close();
  } catch (teardownError) {
    console.error('fixture teardown after the failure failed; unconfirmed receipts stay blocking', teardownError);
  }
  process.exit(1);
});

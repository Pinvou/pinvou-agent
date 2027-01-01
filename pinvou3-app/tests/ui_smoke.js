#!/usr/bin/env node
/* eslint-disable no-promise-executor-return -- Browser-side waits adapt timer and animation callback APIs whose handles are intentionally ignored. */
/**
 * pinvou3 前端 UI 冒烟回归测试 — headless chromium + mock TauriBridge,加载真 src/index.html。
 * 覆盖易回归的前端通路:
 *   ① 启动保持在草稿页(activeSessionId=null)。
 *   ② 工具商店渲染出 Obsidian 与钉钉连接器卡。
 *   ③ 聊天流产物卡(artifact_card)挂出「品/悟」召唤 pinvou 按钮。
 *   ④ 记忆候选事件渲染卡片，且确认/忽略/不再提示分别调用正确后端命令。
 *   ⑤ session 内未发送的 composer 草稿在跳转其他页面后仍能恢复。
 * 依赖:puppeteer-core(自动从 node_modules / ~/.npm/_npx 发现)+ 系统 chromium(或 env CHROME 指定)。
 * 用法:node pinvou3-app/tests/ui_smoke.js   (全 PASS → exit 0,任一 FAIL → exit 1,缺依赖 → exit 2)
 * 缺依赖分支必须在 exit 2 之前打印一行以 SKIP: 开头的说明(必须在行首);
 * scripts/run-user-journey-tests.sh 只在退出码 2 且有该行时才算 skip,否则算失败。
 */
const fs = require('fs'), path = require('path'), os = require('os');
const { startUiTestServer } = require('./ui_test_server');

function loadPuppeteer() {
  try { return require('puppeteer-core'); } catch { /* fall through */ }
  const npx = path.join(os.homedir(), '.npm', '_npx');
  if (fs.existsSync(npx)) {
    for (const d of fs.readdirSync(npx)) {
      const p = path.join(npx, d, 'node_modules', 'puppeteer-core');
      if (fs.existsSync(p)) { try { return require(p); } catch { /* next */ } }
    }
  }
  console.error('SKIP: 找不到 puppeteer-core。装一个再跑:  npm i -D puppeteer-core   (或  npx -y puppeteer-core)');
  process.exit(2);
}
const puppeteer = loadPuppeteer();
const CHROME = process.env.CHROME ||
  [
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    '/snap/bin/chromium',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
  ].find(p => fs.existsSync(p));
if (!CHROME) { console.error('SKIP: 未找到 chromium/chrome,可用 env CHROME=/path/to/chromium 指定'); process.exit(2); }
const PROFILE = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-smoke-'));

// mock TauriBridge 会话同时覆盖 write_file、MCP producer 和含 path 的
// exec_shell 诊断结果，验证只有真实 producer 触发 artifact。
function injectSource() {
  return `(function(){
    // Poll a UI predicate instead of sleeping a fixed duration: fast environments
    // resolve in one tick, slow CI runners wait up to the timeout instead of
    // sampling an unfinished render (the root cause of the browser-pane flakes).
    window.__uiWait__ = (predicate, timeout) => new Promise((resolve) => {
      const deadline = Date.now() + (timeout || 2500);
      const tick = () => {
        let ok = false;
        try { ok = !!predicate(); } catch { ok = false; }
        if (ok || Date.now() >= deadline) { resolve(ok); return; }
        setTimeout(tick, 25);
      };
      tick();
    });
    // Wait until a sampled value stops changing (layout/transition settled).
    window.__uiStable__ = (getter, timeout) => {
      let prev;
      return window.__uiWait__(() => {
        let v;
        try { v = JSON.stringify(getter()); } catch { return false; }
        if (v !== undefined && v === prev) return true;
        prev = v;
        return false;
      }, timeout || 1500);
    };
    window.__TAURI_EVENT_HANDLERS__={};
    window.__TAURI_INVOKES__=[];
    window.__BROWSER_RUNNING__=false;
    window.__BROWSER_STATUS_RESOLVERS__=[];
    window.__KB_MODEL_STATUS__={installed:true,ready:true,loading:false};
    window.__KB_MODEL_DOWNLOAD_ARGS__=[];
    let SESSIONS=[
      {id:'s-pinned-old',title:'置顶旧会话',created_at:'2026-06-01T08:00:00Z',updated_at:'2026-06-01T08:00:00Z',pinned:true,pinned_at:'2026-07-20T08:00:00Z'},
      {id:'s-attachment',title:'看看这个\\n\\n📎 PINV',title_attachment_names:['PINVOU-M0-开源决策基线.md'],created_at:Date.now()-2000,updated_at:Date.now()-2000},
      {id:'s-browser-b',title:'浏览器隔离会话',created_at:Date.now()-1500,updated_at:Date.now()-1500},
      {id:'s1',title:'第三季度财报分析',created_at:Date.now()-1000,updated_at:Date.now()}
    ];
    let CODEX_SESSIONS=[{id:'codex-1',agent_id:'codex',title:'Codex回归会话',created_at:new Date(Date.now()-1000).toISOString(),updated_at:new Date().toISOString(),workspace_kind:'temporary',workspace_path:''}];
    const LONG_CODEX_COMMAND='overflow-marker-'+('x'.repeat(1200));
    let ARCHIVED_SESSIONS=[];
    let MOUNTED_COLLECTIONS=[];
    let MOUNTED_COLLECTIONS_REVISION=0;
    let BROWSER_TABS=[{target_id:'browser-tab-1',title:'Example Domain',url:'https://example.com/',active:true}];
    let BROWSER_ACTIVE='browser-tab-1';
    window.__SHELL_JOBS__=[{
      id:'task-history-done',job_id:'history-1',command:'history-shell',cwd:'C:/tmp',status:'Completed',
      exit_code:0,elapsed_ms:20,stdout_tail:'history output',stderr_tail:'',stdout_len:14,stderr_len:0,
      stdin_available:false,stale:false,linked_task_id:null,
    }];
    window.__CANCEL_SHELL_ARGS__=null;
    const CONV={s1:{metadata:{id:'s1'},artifacts:['/home/x/会议纪要.md'],messages:[
      {role:'user',content:[{type:'text',text:'整理纪要'}]},
      {role:'assistant',content:[{type:'text',text:'已生成会议纪要。'},{type:'tool_use',id:'t1',name:'write_file',input:{path:'/home/x/会议纪要.md',content:'# 会议纪要'}}]},
      {role:'user',content:[{type:'tool_result',tool_use_id:'t1',content:'written'}]},
      {role:'assistant',content:[{type:'tool_use',id:'t-shell',name:'exec_shell',input:{command:'python validator.py --json'}}]},
      {role:'user',content:[{type:'tool_result',tool_use_id:'t-shell',content:'{"ok":true,"path":"/home/x/validator-fake.html"}'}]},
      {role:'assistant',content:[{type:'tool_use',id:'t-shell-history',name:'exec_shell',input:{command:'history-shell'}}]},
      {role:'user',content:[{type:'tool_result',tool_use_id:'t-shell-history',content:'history output'}]},
      {role:'assistant',content:[{type:'tool_use',id:'t-mcp',name:'mcp_pptx_make_pptx',input:{title:'季度报告'}}]},
      {role:'user',content:[{type:'tool_result',tool_use_id:'t-mcp',content:'{"path":"/home/x/季度报告.pptx"}'}]},
      {role:'assistant',content:[{type:'text',text:'\\u0060\\u0060\\u0060json\\n{"name":"Reviewer\\'s Agent","body":"hidden-prompt","description":"It\\'s a highlighted JSON card"}\\n\\u0060\\u0060\\u0060'}]},
      {role:'assistant',content:[{type:'text',text:'\\u0060\\u0060\\u0060card-question\\n{"question":"继续执行？","options":["继续","取消"]}\\n\\u0060\\u0060\\u0060'}]}]}};
    function invoke(cmd,args){
      window.__TAURI_INVOKES__.push({cmd:cmd,args:args||{}});
      const transfer=window.__REVIEW_TRANSFER_SMOKE__;
      switch(cmd){
        case 'get_settings': return Promise.resolve({theme:'liquid-light',language:'zh-Hans'});
        // localEmbedSupported must be explicit: the desktop bridge defaults
        // the capability to false (fail-closed) until the snapshot lands, so
        // a missing key silently gates the knowledge download/repair UI.
        case 'get_platform_capabilities': return Promise.resolve({codexAcpSupported:true,browserNativeDisplay:true,localModelSetup:true,localEmbedSupported:true,dependencyInstall:true});
        case 'get_effective_model_config': return Promise.resolve({model:'qwen36_35b_256k',base_url:'http://127.0.0.1:8000/v1',api_key_set:false});
        case 'list_sessions': return Promise.resolve(SESSIONS);
        case 'list_codex_acp_sessions': return Promise.resolve(CODEX_SESSIONS);
        case 'get_acp_agent_status': return Promise.resolve({agent_id:args.agentId||'codex',installed:true,node_supported:true,authenticated:true});
        case 'get_codex_acp_session_info': return Promise.resolve({session_id:args.sessionId,models:[],current_model_id:'',modes:null,config_options:[]});
        case 'get_codex_acp_timeline':
          if(window.__ACP_TIMELINE_DEFER__) return new Promise(resolve=>{window.__ACP_TIMELINE_RESOLVE__=resolve;});
          return Promise.resolve([
          {version:1,sessionId:'codex-1',turnId:'copy-turn',seq:1,timestamp:'2026-08-04T01:00:00Z',event:{type:'user_message',data:{content:[{type:'text',text:'Test copy layout'}]}}},
          {version:1,sessionId:'codex-1',turnId:'copy-turn',seq:2,timestamp:'2026-08-04T01:00:01Z',event:{type:'turn_started',data:{status:'running'}}},
          {version:1,sessionId:'codex-1',turnId:'copy-turn',seq:3,timestamp:'2026-08-04T01:00:02Z',event:{type:'agent_message_chunk',data:{update:{content:{type:'text',text:'Codex copy layout'}}}}},
          {version:1,sessionId:'codex-1',turnId:'copy-turn',seq:4,timestamp:'2026-08-04T01:00:03Z',event:{type:'turn_completed',data:{status:'Completed',error:null}}},
          {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:10,timestamp:'2026-08-04T01:01:00Z',event:{type:'user_message',data:{content:[{type:'text',text:'Test streaming overflow'}]}}},
          {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:11,timestamp:'2026-08-04T01:01:01Z',event:{type:'turn_started',data:{status:'running'}}},
          {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:12,timestamp:'2026-08-04T01:01:02Z',event:{type:'agent_thought_chunk',data:{update:{content:{type:'text',text:'reasoning-marker-'+('r'.repeat(1200))}}}}},
          {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:13,timestamp:'2026-08-04T01:01:03Z',event:{type:'plan',data:{update:{entries:[{content:'plan-marker-'+('p'.repeat(1200)),status:'in_progress'}]}}}},
          {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:14,timestamp:'2026-08-04T01:01:04Z',event:{type:'tool_call',data:{update:{toolCallId:'overflow-tool',title:LONG_CODEX_COMMAND,kind:'execute',status:'in_progress',rawInput:{command:LONG_CODEX_COMMAND,cwd:'C:/tmp'}}}}},
        ]);
        case 'get_codex_acp_pending_permissions': return Promise.resolve([]);
        case 'get_codex_acp_pending_elicitations': return Promise.resolve([]);
        case 'list_codex_workspace': return Promise.resolve({entries:[]});
        case 'get_codex_workspace_changes': return Promise.resolve({changes:[]});
        case 'list_archived_sessions': return Promise.resolve(ARCHIVED_SESSIONS);
        case 'get_super_permission_status': return Promise.resolve(false);
        case 'list_personas': return Promise.resolve([]);
        case 'get_backend_status':
          if(window.__PAUSE_BACKEND_STATUS_POLL__) return new Promise(function(){});
          return Promise.resolve({online:true,ok:true,status:'online',model:'qwen36_35b_256k'});
        case 'get_memory_overview': return Promise.resolve({profile:null,preferences:[],work_context:[],current_focus:[],recent_activity:[],pending:[],runtime:null,snapshot_path:''});
        case 'confirm_pending_memory': return Promise.resolve({value:true});
        case 'ignore_pending_memory': return Promise.resolve({value:true});
        case 'never_pending_memory': return Promise.resolve({value:true});
        case 'check_for_update': return Promise.resolve({available:false});
        case 'check_dependencies': return Promise.resolve([]);
        case 'list_marketplace_tools': return Promise.resolve([]);
        case 'browser_status': {
          const snapshot=function(){
            const active=BROWSER_TABS.find(function(tab){return tab.target_id===BROWSER_ACTIVE;})||BROWSER_TABS[0];
            return {sessionId:args.sessionId,running:window.__BROWSER_RUNNING__,activeTab:active&&active.target_id,url:active&&active.url||'about:blank',controlOwner:'agent',controlRevision:1};
          };
          if(window.__DELAY_BROWSER_STATUS__) return new Promise(function(resolve){
            window.__BROWSER_STATUS_RESOLVERS__.push(function(){resolve(snapshot());});
            window.__RESOLVE_BROWSER_STATUS__=function(){
              window.__DELAY_BROWSER_STATUS__=false;
              const resolvers=window.__BROWSER_STATUS_RESOLVERS__.splice(0);
              window.__RESOLVE_BROWSER_STATUS__=null;
              resolvers.forEach(function(run){run();});
            };
          });
          return Promise.resolve(snapshot());
        }
        case 'browser_prepare': window.__BROWSER_RUNNING__=true; return Promise.resolve({sessionId:args.sessionId});
        case 'browser_list_tabs': return Promise.resolve(window.__BROWSER_RUNNING__?BROWSER_TABS:[]);
        case 'browser_begin_surface_generation':
          if(window.__FAIL_BROWSER_SURFACE_GENERATION__) return Promise.reject(new Error('surface generation unavailable'));
          window.__BROWSER_SURFACE_GENERATION__=(window.__BROWSER_SURFACE_GENERATION__||0)+1;
          return Promise.resolve(window.__BROWSER_SURFACE_GENERATION__);
        case 'browser_show_native_surface':
          if(window.__FAIL_BROWSER_SURFACE_SHOW__) return Promise.reject(new Error('surface show unavailable'));
          if(window.__DELAY_BROWSER_SHOW__) return new Promise(function(resolve){
            window.__RESOLVE_BROWSER_SHOW__=function(value){
              window.__DELAY_BROWSER_SHOW__=false;
              window.__RESOLVE_BROWSER_SHOW__=null;
              resolve(value !== false);
            };
          });
          return Promise.resolve(window.__BROWSER_NATIVE_RESULT__ === true);
        case 'browser_create_tab': {
          const id='browser-tab-'+(BROWSER_TABS.length+1);
          BROWSER_TABS=BROWSER_TABS.map(function(tab){return Object.assign({},tab,{active:false});});
          BROWSER_TABS.push({target_id:id,title:'新标签页',url:args.url||'about:blank',active:true});
          BROWSER_ACTIVE=id;
          return Promise.resolve(id);
        }
        case 'browser_activate_tab':
          BROWSER_ACTIVE=args.targetId;
          BROWSER_TABS=BROWSER_TABS.map(function(tab){return Object.assign({},tab,{active:tab.target_id===BROWSER_ACTIVE});});
          return Promise.resolve(null);
        case 'browser_close_tab':
          BROWSER_TABS=BROWSER_TABS.filter(function(tab){return tab.target_id!==args.targetId;});
          if(!BROWSER_TABS.some(function(tab){return tab.target_id===BROWSER_ACTIVE;})) BROWSER_ACTIVE=BROWSER_TABS[0]&&BROWSER_TABS[0].target_id;
          return Promise.resolve(null);
        case 'browser_hand_back_to_agent': return Promise.resolve({controlOwner:'agent',controlRevision:3});
        case 'browser_stop': window.__BROWSER_RUNNING__=false; return Promise.resolve(null);
        case 'browser_hide_native_surface':
          if(window.__FAIL_BROWSER_HIDE__) return Promise.reject(new Error('surface hide unavailable'));
          if(window.__DELAY_BROWSER_HIDE__) return new Promise(function(resolve){
            window.__RESOLVE_BROWSER_HIDE__=function(){
              window.__DELAY_BROWSER_HIDE__=false;
              window.__RESOLVE_BROWSER_HIDE__=null;
              resolve(null);
            };
          });
          return Promise.resolve(null);
        case 'voice_asr_status': return Promise.resolve(window.__VOICE_ASR_MISSING__
          ? {ready:false,installable:false,missing:['model'],engine:{installed:true}}
          : {ready:true,installable:true,missing:[],engine:{installed:true}});
        case 'create_session': return Promise.resolve({id:'s-new',metadata:{id:'s-new'}});
        case 'set_session_archived':
          if (args && args.archived) {
            const session = SESSIONS.find(function(s){ return s.id === args.id; }) || CODEX_SESSIONS.find(function(s){ return s.id === args.id; }) || { id: args.id, title: '第三季度财报分析', created_at: Date.now()-1000, updated_at: Date.now() };
            SESSIONS = SESSIONS.filter(function(s){ return s.id !== args.id; });
            CODEX_SESSIONS = CODEX_SESSIONS.filter(function(s){ return s.id !== args.id; });
            ARCHIVED_SESSIONS = [Object.assign({}, session, { archived_at: '2026-07-21T10:00:00Z' })].concat(ARCHIVED_SESSIONS.filter(function(s){ return s.id !== args.id; }));
          } else {
            const archived = ARCHIVED_SESSIONS.find(function(s){ return s.id === args.id; });
            ARCHIVED_SESSIONS = ARCHIVED_SESSIONS.filter(function(s){ return s.id !== args.id; });
            if (archived) SESSIONS = [archived].concat(SESSIONS);
          }
          return Promise.resolve(null);
        case 'set_plan_mode_next': return Promise.resolve({mode:'plan',plan_phase:'planning'});
        case 'exit_plan_to_yolo': return Promise.resolve({mode:'yolo',plan_phase:'none'});
        case 'get_mode_state':
          if(transfer?.mode===null) return Promise.reject('review smoke mode unavailable');
          return Promise.resolve({mode:transfer?.mode||'yolo',plan_phase:'none'});
        case 'get_active_persona': return Promise.resolve(null);
        case 'session_mounted_collections_snapshot': return Promise.resolve({revision:MOUNTED_COLLECTIONS_REVISION,collections:MOUNTED_COLLECTIONS});
        case 'session_mounted_collections': return Promise.resolve(MOUNTED_COLLECTIONS);
        case 'session_mounted_collection': return Promise.resolve(MOUNTED_COLLECTIONS.find(function(entry){ return entry.enabled; })?.collectionId || null);
        case 'session_add_mounted_collection': {
          const entry=MOUNTED_COLLECTIONS.find(function(item){return item.collectionId===args.collectionId;});
          if(entry) entry.enabled=true; else MOUNTED_COLLECTIONS.push({collectionId:args.collectionId,enabled:true});
          MOUNTED_COLLECTIONS_REVISION+=1;
          return Promise.resolve({revision:MOUNTED_COLLECTIONS_REVISION,collections:MOUNTED_COLLECTIONS});
        }
        case 'session_set_mounted_collection_enabled': {
          const entry=MOUNTED_COLLECTIONS.find(function(item){return item.collectionId===args.collectionId;});
          if(entry) entry.enabled=args.enabled!==false;
          MOUNTED_COLLECTIONS_REVISION+=1;
          return Promise.resolve({revision:MOUNTED_COLLECTIONS_REVISION,collections:MOUNTED_COLLECTIONS});
        }
        case 'session_remove_mounted_collection': MOUNTED_COLLECTIONS=MOUNTED_COLLECTIONS.filter(function(item){return item.collectionId!==args.collectionId;}); MOUNTED_COLLECTIONS_REVISION+=1; return Promise.resolve({revision:MOUNTED_COLLECTIONS_REVISION,collections:MOUNTED_COLLECTIONS});
        case 'session_unmount_collection': MOUNTED_COLLECTIONS=[]; MOUNTED_COLLECTIONS_REVISION+=1; return Promise.resolve({revision:MOUNTED_COLLECTIONS_REVISION,collections:MOUNTED_COLLECTIONS});
        case 'kb_model_status': return Promise.resolve(window.__KB_MODEL_STATUS__);
        case 'kb_model_download':
          window.__KB_MODEL_DOWNLOAD_ARGS__.push(args||{});
          if(!(args&&args.repair)) return Promise.reject(new Error('mock embedding load failed'));
          window.__KB_MODEL_STATUS__={installed:true,ready:true,loading:false,failed:false,error:null};
          return Promise.resolve(window.__KB_MODEL_STATUS__);
        case 'kb_model_cancel': return Promise.resolve();
        case 'kb_collection_list': return Promise.resolve([
          {id:7,name:'项目资料',docCount:3},
          {id:8,name:'团队规范',docCount:5},
        ]);
        case 'list_workspace_files': return Promise.resolve([]);
        case 'get_session_persona_events': return Promise.resolve([]);
        case 'get_session_pinvou_reviews': return Promise.resolve([]);
        case 'save_session_pinvou_reviews':
          if(transfer){
            transfer.saves+=1;
            if(transfer.holdSave) return new Promise(resolve=>{transfer.releaseSave=resolve;});
          }
          return Promise.resolve(null);
        case 'chat':
          if(transfer?.closing) return Promise.reject('review smoke ended');
          if(transfer) return new Promise((resolve,reject)=>{
            transfer.calls.push(args);
            transfer.rejectChat=reject;
          });
          return Promise.resolve(null);
        case 'summon_pinvou': return Promise.resolve({personas:[{id:'travel',label:'旅行规划',primary:true}],alternates:['budget'],trace:'看了下，有几点确认',recommendations:[{topic:'预算',pick:'中档',why:'稳妥'}],issues:[{severity:'high',kind:'quality',persona:'travel',text:'日期冲突',suggestion:'对齐'}],coverage:[],framework:[],risk:'medium',confidence:0.8});
        case 'load_session': return Promise.resolve(CONV[args&&args.id]||{metadata:{id:args&&args.id},messages:[],artifacts:[]});
        case 'get_session_timeline': return Promise.resolve([
          {turn_id:'copy-deepseek',event:'user_start',timestamp:1000,ui_turn_index:0},
          {turn_id:'copy-deepseek',event:'assistant_done',timestamp:3000,status:'Completed',usage:{input_tokens:12,output_tokens:4}},
        ]);
        case 'list_shell_tasks': return Promise.resolve(window.__SHELL_JOBS__);
        case 'cancel_shell_task':
          window.__CANCEL_SHELL_ARGS__=args;
          if(window.__CANCEL_SHELL_ERROR__) return Promise.reject('kill failed');
          window.__SHELL_JOBS__=window.__SHELL_JOBS__.map(function(job){
            return job.id===args.taskId ? Object.assign({},job,{status:'Killed',exit_code:130}) : job;
          });
          return Promise.resolve({task_id:args.taskId,status:'Killed',exit_code:130,stdout:'',stderr:'',duration_ms:1});
        case 'artifact_info': return Promise.resolve({exists:true,kind:'md',size:2048,modified:1});
        case 'read_artifact_text': return Promise.resolve('# 会议纪要');
        case 'render_artifact_visual': return Promise.resolve({mode:'unsupported'});
        default: return Promise.resolve(null);
      }
    }
    window.__TAURI__={core:{invoke:invoke},event:{emit:function(){return Promise.resolve();},listen:function(name,handler){
      const handlers=window.__TAURI_EVENT_HANDLERS__[name]||(window.__TAURI_EVENT_HANDLERS__[name]=[]);
      handlers.push(handler);
      return Promise.resolve(function(){const i=handlers.indexOf(handler);if(i>=0)handlers.splice(i,1);});
    }},
      window:{getCurrentWindow:function(){return {minimize(){},maximize(){},close(){},toggleMaximize(){},isMaximized(){return Promise.resolve(false);},onResized(){return Promise.resolve(function(){});},startDragging(){}};}},
      dialog:{open:function(){return Promise.resolve(null);}}};
  })();`;
}

const sleep = ms => new Promise(r => { setTimeout(r, ms); });
async function clickText(page, t) {
  return page.evaluate((t) => {
    const els = [...document.querySelectorAll('span,div,button,a')].filter(el => (el.textContent || '').trim() === t);
    const el = els[els.length - 1];
    if (el) { el.scrollIntoView({ block: 'center' }); el.click(); return true; }
    return false;
  }, t);
}
async function expand(page) {
  return page.evaluate(() => {
    const hasVisibleHistory = [...document.querySelectorAll('span')]
      .some(node => (node.textContent || '').trim() === '第三季度财报分析' && node.getBoundingClientRect().left < 330);
    if (hasVisibleHistory) return true;
    const b = document.querySelector('[data-sidebar-toggle]') || document.querySelector('[title*="侧边栏"],[title*="展开"]');
    if (b) { b.click(); return true; }
    return false;
  });
}

async function checkReviewTransferModal(page) {
  return page.evaluate(async () => {
    const bridge = window.TauriBridge;
    const sid = bridge.state.getMany(['sessions']).activeSessionId;
    const transfer = { mode: 'yolo', holdSave: true, saves: 0, calls: [] };
    const dialog = () => document.querySelector('button[title="这次不处理，整张卡跳过"]')?.closest('.ts-modal-in');
    const originalDialog = dialog();
    const ownsDialog = () => originalDialog && dialog() === originalDialog
      && bridge.state.getMany(['sessions']).activeSessionId === sid;
    const close = () => dialog()?.querySelector('button[aria-label="跳过"]');
    const send = () => [...(dialog()?.querySelectorAll('button') || [])]
      .find(button => button.textContent.trim().startsWith('交给 AI 处理'));
    const alert = () => dialog()?.querySelector('[role="alert"]');
    const showsModeRejection = () => alert()?.textContent.includes('工作模式已变更或未能确认，请确认后重新发送。');
    const shownMode = () => dialog()?.querySelector('strong')?.textContent;
    const decisionsLocked = () => {
      const buttons = [...(dialog()?.querySelectorAll('button') || [])].filter(button => button !== close());
      return buttons.length === 6 && buttons.every(button => button.disabled);
    };
    const check = (ok, reason) => { if (!ok) throw new Error(reason); };
    const clickBackdrop = async () => {
      dialog().parentElement.click();
      await new Promise(requestAnimationFrame);
    };
    window.__REVIEW_TRANSFER_SMOKE__ = transfer;
    try {
      check(sid && send() && !send().disabled, 'Expected an active review with an enabled transfer button');
      await bridge.interaction.syncModeState();
      send().click();
      check(await window.__uiWait__(decisionsLocked), 'Review controls stayed enabled during persistence');
      check(transfer.releaseSave && !close().disabled, 'Close should remain available while persisting');
      await clickBackdrop();
      check(dialog() && transfer.calls.length === 0, 'Backdrop dismissed the review or transfer started before persistence');

      transfer.holdSave = false;
      transfer.releaseSave();
      check(await window.__uiWait__(() => transfer.rejectChat && close()?.disabled), 'Close should lock during dispatch');
      check(decisionsLocked(), 'Review controls unlocked during dispatch');
      await clickBackdrop();
      check(dialog() && transfer.calls[0]?.sessionId === sid && transfer.calls[0]?.expectedMode === 'yolo',
        'Backdrop dismissed the review or the first dispatch used the wrong session or mode');

      transfer.mode = null;
      transfer.rejectChat('session_mode_changed');
      check(await window.__uiWait__(() => showsModeRejection() && shownMode() === '模式未确认' && send()?.disabled === false),
        'Mode rejection did not reopen the review with an unconfirmed-mode alert');
      send().click();
      check(await window.__uiWait__(() => transfer.saves >= 2 && send() && !send().disabled),
        'The unconfirmed retry did not settle');
      check(transfer.calls.length === 1, 'The unconfirmed retry reached native chat');

      transfer.mode = 'plan';
      await bridge.interaction.syncModeState();
      check(await window.__uiWait__(() => showsModeRejection() && shownMode() === 'Plan'),
        'The review did not reflect the confirmed Plan mode');
      transfer.mode = 'auto';
      await bridge.interaction.syncModeState();
      check(await window.__uiWait__(() => shownMode() === 'Auto'), 'The review did not reflect the confirmed Auto mode');
      transfer.holdSave = true;
      transfer.releaseSave = null;
      send().click();
      check(await window.__uiWait__(() => transfer.releaseSave), 'The confirmed retry did not wait for persistence');
      transfer.mode = 'yolo';
      await bridge.interaction.syncModeState();
      check(await window.__uiWait__(() => shownMode() === 'YOLO'), 'The visible mode did not update during the save');
      check(transfer.calls.length === 1, 'The confirmed retry dispatched before persistence settled');
      transfer.holdSave = false;
      transfer.releaseSave();
      check(await window.__uiWait__(() => transfer.calls.length === 2 && close()?.disabled),
        'The confirmed retry did not reach native chat');
      check(transfer.calls[1]?.sessionId === sid && transfer.calls[1]?.expectedMode === 'auto',
        'The retry did not carry the confirmed mode and original session');
      transfer.rejectChat('review smoke fixture rejection');
      check(await window.__uiWait__(() => alert()?.textContent.includes('指令发送未完成') && send()?.disabled === false),
        'A refused transfer did not show the retry alert');
      await clickBackdrop();
      check(await window.__uiWait__(() => !dialog()), 'Backdrop did not dismiss the settled review');
      return { pass: true };
    } catch (error) {
      return { pass: false, error: error.message };
    } finally {
      transfer.closing = true;
      transfer.holdSave = false;
      transfer.releaseSave?.();
      transfer.rejectChat?.('review smoke ended');
      await window.__uiWait__(() => !ownsDialog() || !bridge.state.get('interaction').pinvouModal?.transferDispatching);
      if (ownsDialog()) bridge.interaction.dismissPinvouReview();
      delete window.__REVIEW_TRANSFER_SMOKE__;
      await bridge.interaction.syncModeState();
    }
  });
}

(async () => {
  const { url: INDEX } = await startUiTestServer();
  const results = [];
  const rec = (name, pass, detail) => { results.push({ name, pass }); console.log(`${pass ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`); };

  const browser = await puppeteer.launch({ executablePath: CHROME, headless: 'new', args: ['--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check'], userDataDir: PROFILE });
  const page = await browser.newPage();
  const errs = [];
  page.on('pageerror', e => errs.push(e.stack || e.message));
  await page.evaluateOnNewDocument(injectSource());
  await page.setViewport({ width: 1440, height: 1000, deviceScaleFactor: 1 });
  await page.goto(INDEX, { waitUntil: 'networkidle0' });
  await page.waitForFunction(() => window.TauriBridge && document.body && document.body.innerText.includes('PINVOU'), { timeout: 20000 }).catch(() => {});
  await sleep(2000);

  // 入口能渲染 DOM 不代表样式加载成功：WebKit 若复用旧 index.html、CSS 404，
  // 所有旧 view 会以裸 DOM 一起铺开。直接检查 Tailwind 的关键计算样式。
  const visualShell = await page.evaluate(() => {
    const root = document.querySelector('[data-testid="app-root"]');
    if (!root) return { found: false };
    const style = getComputedStyle(root);
    return {
      found: true,
      display: style.display,
      height: Math.round(root.getBoundingClientRect().height),
      viewportHeight: window.innerHeight,
      overflow: style.overflow,
      backgroundColor: style.backgroundColor,
    };
  });
  rec(
    '⓪ 前端样式完整加载（非裸 HTML）',
    visualShell.found
      && visualShell.display === 'flex'
      && Math.abs(visualShell.height - visualShell.viewportHeight) <= 2
      && visualShell.overflow === 'hidden'
      && visualShell.backgroundColor !== 'rgba(0, 0, 0, 0)',
    JSON.stringify(visualShell),
  );

  const searchOverlayFirstOpen = await page.evaluate(async () => {
    const trigger = [...document.querySelectorAll('[aria-label], [title]')]
      .find(element => `${element.getAttribute('aria-label') || ''}${element.getAttribute('title') || ''}`.includes('搜索对话'));
    trigger?.click();
    const opened = await window.__uiWait__(() => !!document.querySelector('[role="dialog"][aria-modal="true"]'));
    const dialog = document.querySelector('[role="dialog"][aria-modal="true"]');
    const fixedBackdrop = dialog?.parentElement
      ? getComputedStyle(dialog.parentElement).position === 'fixed'
      : false;
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    const closed = await window.__uiWait__(() => !document.querySelector('[role="dialog"][aria-modal="true"]'));
    return { triggerFound: !!trigger, opened, fixedBackdrop, closed };
  });
  rec(
    'search overlay lazy chunk opens on first use and closes with Escape',
    searchOverlayFirstOpen.triggerFound && searchOverlayFirstOpen.opened
      && searchOverlayFirstOpen.fixedBackdrop && searchOverlayFirstOpen.closed,
    JSON.stringify(searchOverlayFirstOpen),
  );

  const artifactPresentation = await page.evaluate(async () => {
    await window.TauriBridge.sessions.switchToSession('s1');
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-scroll"]'));
    const stateArtifacts = () => window.TauriBridge.state.get('chat').artifacts;
    const artifactPath = stateArtifacts()[0]?.path;
    const countBefore = stateArtifacts().length;
    const panelVisible = () => document.querySelector('[data-testid="artifact-side-panel"]')
      ?.getAttribute('aria-hidden') === 'false';
    window.dispatchEvent(Object.assign(new Event('pinvou:present-artifact'), {
      detail: { sessionId: 's-browser-b', path: '/home/x/ignored.md', toolCallId: 'background-present' },
    }));
    // Poll a full observation window instead of a single sleep so a late misfire
    // from a lazy chunk or slow React commit cannot slip past the negative check.
    let backgroundLeaked = false;
    for (let tick = 0; tick < 20 && !backgroundLeaked; tick++) {
      await new Promise(resolve => setTimeout(resolve, 50));
      backgroundLeaked = panelVisible();
    }
    const backgroundIgnored = !backgroundLeaked;
    window.dispatchEvent(Object.assign(new Event('pinvou:present-artifact'), {
      detail: { sessionId: 's1', path: artifactPath, toolCallId: 'active-present' },
    }));
    await window.__uiWait__(panelVisible);
    const activeOpened = panelVisible();
    await window.__uiWait__(() => [...window.__TAURI_INVOKES__].some(call =>
      call.cmd === 'read_artifact_text' && call.args?.path === artifactPath));
    const previewRequested = [...window.__TAURI_INVOKES__].some(call =>
      call.cmd === 'read_artifact_text' && call.args?.path === artifactPath);
    await window.__uiWait__(() => !!document.querySelector('[data-testid="artifact-close"]'));
    document.querySelector('[data-testid="artifact-close"]')?.click();
    await window.__uiWait__(() => !panelVisible());
    return {
      backgroundIgnored,
      activeOpened,
      previewRequested,
      closed: !panelVisible(),
      countBefore,
      countAfter: stateArtifacts().length,
    };
  });
  rec(
    'artifact presentation opens the active work-chat preview without changing the artifact count',
    artifactPresentation.backgroundIgnored && artifactPresentation.activeOpened
      && artifactPresentation.previewRequested && artifactPresentation.closed
      && artifactPresentation.countBefore === artifactPresentation.countAfter,
    JSON.stringify(artifactPresentation),
  );

  // After the Agent starts the browser, desktop UI expands the owning task's side panel. The
  // native-surface command returns false in this headless mock, so the component must show an
  // explicit unavailable state and must not fall back to a screenshot stream.
  await page.setViewport({ width: 1228, height: 1000, deviceScaleFactor: 1 });
  await sleep(120);
  const browserPane = await page.evaluate(async () => {
    const wait = (ms) => new Promise(resolve => setTimeout(resolve, ms));
    document.querySelector('[data-sidebar-toggle]')?.click();
    await window.__uiWait__(() => (document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0) > 200);
    const task = [...document.querySelectorAll('[data-testid="regular-sidebar-item"]')]
      .find(node => (node.textContent || '').includes('第三季度财报分析'));
    task?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-scroll"]'));
    const sidebarOpenBeforeBrowser = (document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0) > 200;
    localStorage.removeItem('pinvou_right_dock_ratio');
    localStorage.removeItem('pinvou_browser_panel_ratio');
    localStorage.setItem('pinvou_browser_panel_width', '520');
    const handlers = window.__TAURI_EVENT_HANDLERS__['browser:activated'] || [];
    for (const handler of handlers) await handler({ payload: {} });
    await wait(60);
    const unscopedIgnored = !document.querySelector('[data-testid="browser-side-pane"]');
    const defaultDockSwitcher = document.querySelector('[data-testid="chat-right-dock-switcher"]');
    const defaultDockTrigger = document.querySelector('[data-testid="chat-right-dock-switcher-trigger"]');
    defaultDockTrigger?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-right-dock-option-browser"]'));
    const defaultBrowserOption = document.querySelector('[data-testid="chat-right-dock-option-browser"]');
    const defaultBrowserEntryVisible = !!defaultDockSwitcher && !!defaultBrowserOption;
    window.__FAIL_BROWSER_SURFACE_SHOW__ = true;
    window.__DELAY_BROWSER_STATUS__ = true;
    const nativeShowsBeforeInitialStatus = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length;
    defaultBrowserOption?.click();
    // The browser view mounts from a lazy chunk, so its first (delayed)
    // browser_status lands only after the chunk loads. Wait for the queued
    // resolver instead of sleeping a fixed 120ms: releasing the latch before
    // the view's request is queued would leave the one-shot resolver a no-op
    // and the initial status pending forever (no native surface show).
    await window.__uiWait__(() => window.__BROWSER_STATUS_RESOLVERS__.length > 0, 10000);
    const initialStatusGated = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length === nativeShowsBeforeInitialStatus;
    window.__RESOLVE_BROWSER_STATUS__?.();
    await window.__uiWait__(() => [...window.__TAURI_INVOKES__].some(call => call.cmd === 'browser_prepare'));
    const prepareCall = [...window.__TAURI_INVOKES__].reverse().find(call => call.cmd === 'browser_prepare');
    const dockSwitcher = document.querySelector('[data-testid="chat-right-dock-switcher"]');
    const dockSwitcherTrigger = document.querySelector('[data-testid="chat-right-dock-switcher-trigger"]');
    dockSwitcherTrigger?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]')
      && !!document.querySelector('[data-testid="chat-right-dock-option-browser"]'));
    const unifiedDockEntry = !!dockSwitcher
      && !document.querySelector('[data-testid="browser-pane-toggle"]')
      && !!document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]')
      && !!document.querySelector('[data-testid="chat-right-dock-option-browser"]');
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    const pane = document.querySelector('[data-testid="browser-side-pane"]');
    const dockHost = document.querySelector('[data-testid="right-dock-host"]');
    const close = pane?.querySelector('button[title="收起浏览器侧栏"]');
    const newTab = pane?.querySelector('button[title="新标签页"]');
    await window.__uiWait__(() => !!pane?.querySelector('[data-testid="browser-native-unavailable"]'));
    const generationFailureVisible = !!pane?.querySelector('[data-testid="browser-native-unavailable"]');
    window.__FAIL_BROWSER_SURFACE_SHOW__ = false;
    pane?.querySelector('[data-testid="browser-native-unavailable"] button')?.click();
    await window.__uiWait__(() => window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length >= 2);
    const generationRecovered = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length >= 2;
    // Opening the browser collapses the app sidebar with a transition. Let both
    // the narrow layout and the legacy-width ratio migration settle before
    // measuring drag geometry; otherwise a ResizeObserver render can race the
    // synthetic pointer sequence and discard the transient panel width.
    await window.__uiWait__(() =>
      (document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0) < 100
      && (document.querySelector('[data-testid="chat-composer-wrap"]')?.getBoundingClientRect().width || 0) > 300);
    await window.__uiStable__(() => {
      const host = document.querySelector('[data-testid="right-dock-host"]');
      return host ? [
        host.getBoundingClientRect().width,
        host.parentElement?.getBoundingClientRect().width || 0,
        host.dataset.preferredRatio,
        localStorage.getItem('pinvou_right_dock_ratio'),
        host.querySelector('[role="separator"]')?.getBoundingClientRect().left,
      ] : null;
    });
    const separator = dockHost?.querySelector('[role="separator"]');
    const widthBeforeResize = dockHost?.getBoundingClientRect().width || 0;
    const migratedRatio = Number.parseFloat(localStorage.getItem('pinvou_right_dock_ratio') || '0');
    const legacyMigrated = migratedRatio > 0 && migratedRatio < 1
      && localStorage.getItem('pinvou_browser_panel_width') == null;
    if (separator) {
      const rect = separator.getBoundingClientRect();
      const resizeDelta = widthBeforeResize > 500 ? 80 : -80;
      separator.dispatchEvent(new PointerEvent('pointerdown', {
        bubbles: true,
        button: 0,
        pointerId: 1,
        pointerType: 'mouse',
        isPrimary: true,
        clientX: rect.left,
        clientY: rect.top + 20,
      }));
      document.dispatchEvent(new PointerEvent('pointermove', {
        bubbles: true,
        pointerId: 1,
        pointerType: 'mouse',
        isPrimary: true,
        clientX: rect.left + resizeDelta,
        clientY: rect.top + 20,
      }));
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      document.dispatchEvent(new PointerEvent('pointerup', {
        bubbles: true,
        pointerId: 1,
        pointerType: 'mouse',
        isPrimary: true,
      }));
      await window.__uiWait__(() => {
        const widthNow = dockHost?.getBoundingClientRect().width || 0;
        return Math.abs(widthBeforeResize - widthNow) > 50;
      });
    }
    const widthAfterResize = dockHost?.getBoundingClientRect().width || 0;
    const storedRatio = Number.parseFloat(localStorage.getItem('pinvou_right_dock_ratio') || '0');
    const renderedRatio = Number.parseFloat(dockHost?.dataset.preferredRatio || '0');
    newTab?.click();
    await window.__uiWait__(() => !!pane?.querySelector('[data-testid="browser-new-tab-page"]'));
    const createCall = [...window.__TAURI_INVOKES__].reverse().find(call => call.cmd === 'browser_create_tab');
    const newTabProductState = !!pane?.querySelector('[data-testid="browser-new-tab-page"]')
      && pane?.querySelector('[data-testid="browser-url-input"]')?.value === '';
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['browser:control-changed'] || [])) {
      await handler({ payload: { sessionId: 's1', owner: 'user', revision: 2 } });
    }
    await window.__uiWait__(() => document.querySelector('[data-testid="browser-control-owner"]')?.dataset.owner === 'user');
    const ownershipBeforeHandBack = document.querySelector('[data-testid="browser-control-owner"]');
    const handBack = document.querySelector('[data-testid="browser-hand-back"]');
    const userTakeoverVisible = ownershipBeforeHandBack?.dataset.owner === 'user' && !!handBack;
    handBack?.click();
    await window.__uiWait__(() => [...window.__TAURI_INVOKES__].some(call => call.cmd === 'browser_hand_back_to_agent'));
    const handBackCall = [...window.__TAURI_INVOKES__].reverse().find(call => call.cmd === 'browser_hand_back_to_agent');
    const beforeClose = {
      pane: !!pane,
      chat: !!document.querySelector('[data-testid="chat-scroll"]'),
      view: !!document.querySelector('[data-testid="browser-view"]'),
      unscopedIgnored,
      defaultBrowserEntryVisible,
      lazyPrepared: prepareCall?.args?.sessionId === 's1',
      unifiedDockEntry,
      nativeAttempted: window.__TAURI_INVOKES__.some(call => call.cmd === 'browser_show_native_surface'),
      generationFailureVisible,
      initialStatusGated,
      generationRecovered,
      legacyMigrated,
      multiTab: pane?.querySelectorAll('[role="button"][aria-pressed]').length === 2,
      newTabProductState,
      scopedCreate: createCall?.args?.sessionId === 's1',
      userTakeoverVisible,
      explicitHandBack: handBackCall?.args?.sessionId === 's1',
      resized: Math.abs(widthBeforeResize - widthAfterResize) > 50,
      resizeStored: storedRatio > 0 && storedRatio < 1 && Math.abs(storedRatio - renderedRatio) < 0.001,
      narrowLayoutProtected: sidebarOpenBeforeBrowser
        && (document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0) < 100
        && (document.querySelector('[data-testid="chat-composer-wrap"]')?.getBoundingClientRect().width || 0) > 300,
    };
    // Later native-surface timing checks must return to a real page. By design, a new tab
    // hides the native about:blank surface and lets React render it; do not mistake that
    // security behavior for a show failure.
    const realTab = [...(pane?.querySelectorAll('[role="button"][aria-pressed]') || [])]
      .find(node => (node.textContent || '').includes('Example Domain'));
    realTab?.click();
    await window.__uiWait__(() => (realTab?.getAttribute('aria-pressed') === 'true'));
    // After the first successful show, repeated same-size ResizeObserver/window resize
    // callbacks must not keep hiding and showing the native child WebView, which would cause
    // IPC churn and visible flicker.
    await new Promise(resolve => setTimeout(resolve, 160));
    const successfulShowStart = window.__TAURI_INVOKES__.length;
    window.__BROWSER_NATIVE_RESULT__ = true;
    window.dispatchEvent(new Event('resize'));
    await new Promise(resolve => setTimeout(resolve, 80));
    for (let i = 0; i < 5; i += 1) window.dispatchEvent(new Event('resize'));
    await new Promise(resolve => setTimeout(resolve, 80));
    const successfulVisibilityCalls = window.__TAURI_INVOKES__
      .slice(successfulShowStart)
      .filter(call => call.cmd === 'browser_show_native_surface' || call.cmd === 'browser_hide_native_surface');
    const successfulBoundsKeys = [];
    let visibleBoundsKey = '';
    let duplicateBoundsDeduped = false;
    for (const call of successfulVisibilityCalls) {
      if (call.cmd === 'browser_hide_native_surface') {
        visibleBoundsKey = '';
        continue;
      }
      const key = JSON.stringify(call.args?.bounds || null);
      successfulBoundsKeys.push(key);
      if (key === visibleBoundsKey) {
        duplicateBoundsDeduped = false;
        break;
      }
      duplicateBoundsDeduped = true;
      visibleBoundsKey = key;
    }
    const dockBarrierTrigger = document.querySelector('[data-testid="chat-right-dock-switcher-trigger"]');
    dockBarrierTrigger?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]'));
    window.__DELAY_BROWSER_HIDE__ = true;
    document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]')?.click();
    await wait(80);
    const dockSwitchWithheldUntilHideAck = pane?.getAttribute('aria-hidden') === 'false'
      && document.querySelector('[data-testid="artifact-side-panel"]')
        ?.getAttribute('aria-hidden') !== 'false';
    const dockHidePending = typeof window.__RESOLVE_BROWSER_HIDE__ === 'function';
    window.__RESOLVE_BROWSER_HIDE__?.();
    await window.__uiWait__(() => pane?.getAttribute('aria-hidden') === 'true'
      && document.querySelector('[data-testid="artifact-side-panel"]')?.getAttribute('aria-hidden') === 'false');
    const dockSwitchPublishedAfterHideAck = pane?.getAttribute('aria-hidden') === 'true'
      && document.querySelector('[data-testid="artifact-side-panel"]')
        ?.getAttribute('aria-hidden') === 'false';
    // Baseline the hide count only once the previous dock switch stopped emitting:
    // the fullscreen assertion below is negative (no new hide calls), so a baseline
    // taken mid-flight would blame the fullscreen toggle for an in-flight call.
    await window.__uiStable__(() => window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_hide_native_surface').length);
    const hideCallsBeforeArtifactFullscreen = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_hide_native_surface').length;
    document.querySelector('[data-testid="artifact-fullscreen-toggle"]')?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="artifact-fullscreen-panel"]'));
    const artifactFullscreenAfterDockHide = pane?.getAttribute('aria-hidden') === 'true'
      && !!document.querySelector('[data-testid="artifact-fullscreen-panel"]')
      && window.__TAURI_INVOKES__
        .filter(call => call.cmd === 'browser_hide_native_surface').length === hideCallsBeforeArtifactFullscreen;
    document.querySelector('[data-testid="artifact-fullscreen-toggle"]')?.click();
    await wait(80);
    document.querySelector('[data-testid="chat-right-dock-switcher-trigger"]')?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-right-dock-option-browser"]'));
    document.querySelector('[data-testid="chat-right-dock-option-browser"]')?.click();
    await window.__uiWait__(() => pane?.getAttribute('aria-hidden') === 'false');
    const dockBrowserRestored = pane?.getAttribute('aria-hidden') === 'false';

    // A child occlusion layer in RightDock must receive the native hide ACK before
    // publication. Fail closed on error, and do not let a late ACK publish through a stale
    // tree that is still mounted.
    const toolMenuTrigger = document.querySelector('[data-testid="composer-tool-menu-trigger"]');
    window.__FAIL_BROWSER_HIDE__ = true;
    toolMenuTrigger?.click();
    await new Promise(resolve => setTimeout(resolve, 100));
    const composerHideFailureFailClosed = !document.querySelector('[data-testid="composer-tool-menu"]')
      && pane?.getAttribute('aria-hidden') === 'false';
    window.__FAIL_BROWSER_HIDE__ = false;
    toolMenuTrigger?.click();
    await new Promise(resolve => setTimeout(resolve, 40));
    window.__DELAY_BROWSER_HIDE__ = true;
    toolMenuTrigger?.click();
    await new Promise(resolve => setTimeout(resolve, 80));
    const composerWithheldUntilHideAck = !document.querySelector('[data-testid="composer-tool-menu"]');
    const composerHidePending = typeof window.__RESOLVE_BROWSER_HIDE__ === 'function';
    toolMenuTrigger?.click();
    window.__RESOLVE_BROWSER_HIDE__?.();
    await wait(120);
    const composerLateAckIgnored = !document.querySelector('[data-testid="composer-tool-menu"]')
      && pane?.getAttribute('aria-hidden') === 'false';
    window.__DELAY_BROWSER_HIDE__ = true;
    toolMenuTrigger?.click();
    await wait(80);
    window.__RESOLVE_BROWSER_HIDE__?.();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="composer-tool-menu"]'));
    const composerPublishedAfterHideAck = !!document.querySelector('[data-testid="composer-tool-menu"]');
    // Desktop ComposerPopover closes on document-capture pointerdown; only mobile WebUI uses
    // a portal backdrop. Click a real desktop outside target so this test does not leave the
    // menu and its native-surface occlusion lease active for later cases.
    document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
    await window.__uiWait__(() => pane?.getAttribute('aria-hidden') === 'false');
    const browserRestoredAfterComposer = pane?.getAttribute('aria-hidden') === 'false';

    window.__VOICE_ASR_MISSING__ = true;
    window.__DELAY_BROWSER_HIDE__ = true;
    document.querySelector('[data-testid="composer-voice-button"]')?.click();
    await wait(100);
    const voiceSetupWithheldUntilHideAck = !document.querySelector('[data-testid="voice-asr-setup-dialog"]');
    const voiceSetupHidePending = typeof window.__RESOLVE_BROWSER_HIDE__ === 'function';
    window.__RESOLVE_BROWSER_HIDE__?.();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="voice-asr-setup-dialog"]'));
    const voiceSetupPublishedAfterHideAck = !!document.querySelector('[data-testid="voice-asr-setup-dialog"]');
    window.TauriBridge.voice.closeVoiceAsrSetup();
    window.__VOICE_ASR_MISSING__ = false;
    await window.__uiWait__(() => pane?.getAttribute('aria-hidden') === 'false');
    const browserRestoredAfterVoiceSetup = pane?.getAttribute('aria-hidden') === 'false';

    const dragData = new DataTransfer();
    dragData.items.add(new File(['native surface gate'], 'native-surface-gate.txt', {type:'text/plain'}));
    window.__DELAY_BROWSER_HIDE__ = true;
    document.dispatchEvent(new DragEvent('dragenter', {
      bubbles: true,
      cancelable: true,
      dataTransfer: dragData,
    }));
    // Wait for a DEFINITE overlay state before reading the flag. While inactive
    // the overlay still renders (invisible, aria-hidden) — a fixed timeout here
    // raced the dragenter commit on slow runners and read the inactive-present
    // form as "not withheld" (deflake). The withheld form is the overlay being
    // removed from the DOM entirely (active committed, publication not yet
    // acked); the published form is aria-hidden=false after the ack resolves
    // below — a publication without an ack still fails the flag read.
    await window.__uiWait__(() => {
      const overlay = document.querySelector('[data-testid="attachment-drop-overlay"]');
      return !overlay || overlay.getAttribute('aria-hidden') === 'false';
    });
    const attachmentDropWithheldUntilHideAck = !document.querySelector('[data-testid="attachment-drop-overlay"]');
    const attachmentDropHidePending = typeof window.__RESOLVE_BROWSER_HIDE__ === 'function';
    window.__RESOLVE_BROWSER_HIDE__?.();
    await window.__uiWait__(() => document.querySelector('[data-testid="attachment-drop-overlay"]')
      ?.getAttribute('aria-hidden') === 'false');
    const attachmentDropPublishedAfterHideAck = document.querySelector('[data-testid="attachment-drop-overlay"]')
      ?.getAttribute('aria-hidden') === 'false';
    document.dispatchEvent(new DragEvent('dragleave', {
      bubbles: true,
      cancelable: true,
      dataTransfer: dragData,
    }));
    await window.__uiWait__(() => pane?.getAttribute('aria-hidden') === 'false');
    const browserRestoredAfterAttachmentDrop = pane?.getAttribute('aria-hidden') === 'false';

    await window.__uiStable__(() => window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_hide_native_surface').length);
    await window.__uiStable__(() => window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length);
    const hideCallsBeforeSettings = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_hide_native_surface').length;
    const showCallsBeforeSettings = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length;
    const visibilityRaceStart = window.__TAURI_INVOKES__.length;
    window.__DELAY_BROWSER_SHOW__ = true;
    const nativeHost = document.querySelector('[data-testid="browser-native-host"]');
    if (nativeHost) nativeHost.style.transform = 'translateX(1px)';
    window.dispatchEvent(new Event('resize'));
    await window.__uiWait__(() => typeof window.__RESOLVE_BROWSER_SHOW__ === 'function');
    const delayedShowPending = typeof window.__RESOLVE_BROWSER_SHOW__ === 'function';
    window.__DELAY_BROWSER_HIDE__ = true;
    document.querySelector('[data-testid="nav-settings"]')?.click();
    await new Promise(resolve => setTimeout(resolve, 80));
    const settingsWithheldUntilHideAck = !document.querySelector('[data-testid="settings-dialog"]')
      && !!document.querySelector('[data-testid="browser-side-pane"]');
    const delayedHidePending = typeof window.__RESOLVE_BROWSER_HIDE__ === 'function';
    const showsWhileHidePending = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length;
    if (nativeHost) nativeHost.style.transform = 'translateX(2px)';
    window.dispatchEvent(new Event('resize'));
    await new Promise(resolve => setTimeout(resolve, 60));
    const resizeShowBlockedWhileHidePending = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length === showsWhileHidePending;
    window.__RESOLVE_BROWSER_HIDE__?.();
    await window.__uiWait__(() => {
      const host = document.querySelector('[data-testid="right-dock-host"]');
      return !!document.querySelector('[data-testid="settings-dialog"]') && !!host
        && getComputedStyle(host).display === 'none';
    });
    const settingsDockHost = document.querySelector('[data-testid="right-dock-host"]');
    const settingsIsolated = !!document.querySelector('[data-testid="settings-dialog"]')
      && !!settingsDockHost
      && getComputedStyle(settingsDockHost).display === 'none';
    const settingsNativeHidden = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_hide_native_surface').length > hideCallsBeforeSettings;
    window.__RESOLVE_BROWSER_SHOW__?.(true);
    await new Promise(resolve => setTimeout(resolve, 100));
    const visibilityRaceCalls = window.__TAURI_INVOKES__
      .slice(visibilityRaceStart)
      .filter(call => call.cmd === 'browser_show_native_surface' || call.cmd === 'browser_hide_native_surface');
    const lateShowRehidden = delayedShowPending
      && visibilityRaceCalls.some(call => call.cmd === 'browser_show_native_surface')
      && visibilityRaceCalls.at(-1)?.cmd === 'browser_hide_native_surface';
    document.querySelector('[data-testid="settings-close"]')?.click();
    await window.__uiWait__(() => !document.querySelector('[data-testid="settings-dialog"]'));
    const restoredAfterSettings = !!document.querySelector('[data-testid="browser-side-pane"]');
    const nativeRestoredAfterSettings = window.__TAURI_INVOKES__
      .filter(call => call.cmd === 'browser_show_native_surface').length > showCallsBeforeSettings;
    const restoredPane = document.querySelector('[data-testid="browser-side-pane"]');
    const restoredClose = restoredPane?.querySelector('button[title="收起浏览器侧栏"]');
    (restoredClose || close)?.click();
    await window.__uiWait__(() => !document.querySelector('[data-testid="browser-side-pane"]'));
    if (nativeHost) nativeHost.style.transform = '';
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['browser:stopped'] || [])) {
      await handler({ payload: { sessionId: 's1' } });
    }
    return {
      ...beforeClose,
      settingsIsolated,
      settingsWithheldUntilHideAck,
      delayedHidePending,
      resizeShowBlockedWhileHidePending,
      dockSwitchWithheldUntilHideAck,
      dockHidePending,
      dockSwitchPublishedAfterHideAck,
      dockBrowserRestored,
      artifactFullscreenAfterDockHide,
      composerHideFailureFailClosed,
      composerWithheldUntilHideAck,
      composerHidePending,
      composerLateAckIgnored,
      composerPublishedAfterHideAck,
      browserRestoredAfterComposer,
      voiceSetupWithheldUntilHideAck,
      voiceSetupHidePending,
      voiceSetupPublishedAfterHideAck,
      browserRestoredAfterVoiceSetup,
      attachmentDropWithheldUntilHideAck,
      attachmentDropHidePending,
      attachmentDropPublishedAfterHideAck,
      browserRestoredAfterAttachmentDrop,
      settingsNativeHidden,
      duplicateBoundsDeduped,
      successfulBoundsKeys,
      successfulVisibilityCalls: successfulVisibilityCalls.map(call => ({ cmd: call.cmd, bounds: call.args?.bounds || null })),
      lateShowRehidden,
      restoredAfterSettings,
      nativeRestoredAfterSettings,
      collapsed: !document.querySelector('[data-testid="browser-side-pane"]'),
      nativeHidden: window.__TAURI_INVOKES__.some(call => call.cmd === 'browser_hide_native_surface'),
    };
  });
  rec(
    '⓪c Agent browser expands per task and never falls back to screenshots when native display is unavailable',
    browserPane.pane && browserPane.chat && browserPane.view && browserPane.unscopedIgnored
      && browserPane.defaultBrowserEntryVisible && browserPane.lazyPrepared
      && browserPane.unifiedDockEntry
      && browserPane.nativeAttempted && browserPane.multiTab && browserPane.scopedCreate
      && browserPane.newTabProductState
      && browserPane.generationFailureVisible && browserPane.generationRecovered
      && browserPane.initialStatusGated
      && browserPane.userTakeoverVisible && browserPane.explicitHandBack
      && browserPane.legacyMigrated && browserPane.resized && browserPane.resizeStored
      && browserPane.narrowLayoutProtected
      && browserPane.dockSwitchWithheldUntilHideAck && browserPane.dockHidePending
      && browserPane.dockSwitchPublishedAfterHideAck && browserPane.dockBrowserRestored
      && browserPane.artifactFullscreenAfterDockHide
      && browserPane.composerHideFailureFailClosed
      && browserPane.composerWithheldUntilHideAck && browserPane.composerHidePending
      && browserPane.composerLateAckIgnored
      && browserPane.composerPublishedAfterHideAck && browserPane.browserRestoredAfterComposer
      && browserPane.voiceSetupWithheldUntilHideAck && browserPane.voiceSetupHidePending
      && browserPane.voiceSetupPublishedAfterHideAck && browserPane.browserRestoredAfterVoiceSetup
      && browserPane.attachmentDropWithheldUntilHideAck && browserPane.attachmentDropHidePending
      && browserPane.attachmentDropPublishedAfterHideAck && browserPane.browserRestoredAfterAttachmentDrop
      && browserPane.settingsWithheldUntilHideAck && browserPane.delayedHidePending
      && browserPane.resizeShowBlockedWhileHidePending
      && browserPane.settingsIsolated && browserPane.settingsNativeHidden
      && browserPane.duplicateBoundsDeduped && browserPane.lateShowRehidden
      && browserPane.restoredAfterSettings && browserPane.nativeRestoredAfterSettings
      && browserPane.collapsed && browserPane.nativeHidden,
    JSON.stringify(browserPane),
  );

  const browserSessionUiIsolation = await page.evaluate(async () => {
    const selectedDockOption = async () => {
      document.querySelector('[data-testid="chat-right-dock-switcher-trigger"]')?.click();
      await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-right-dock-option-browser"]'));
      const browser = document.querySelector('[data-testid="chat-right-dock-option-browser"]');
      const artifacts = document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]');
      const result = browser?.getAttribute('aria-checked') === 'true'
        ? 'browser'
        : artifacts?.getAttribute('aria-checked') === 'true'
          ? 'artifact-preview'
          : '';
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      return result;
    };
    const browserPaneVisible = () => {
      const pane = document.querySelector('[data-testid="browser-side-pane"]');
      return !!pane && pane.getAttribute('aria-hidden') === 'false';
    };
    const artifactPanelVisible = () => document.querySelector('[data-testid="artifact-side-panel"]')
      ?.getAttribute('aria-hidden') === 'false';
    // Switching sessions swaps the right-dock selection asynchronously; wait for the
    // expected dock state instead of sampling after a fixed delay.
    const switchSession = async (sessionId, expect) => {
      await window.TauriBridge.sessions.switchToSession(sessionId);
      if (expect) {
        await window.__uiWait__(() => {
          if (expect.browser !== undefined && browserPaneVisible() !== expect.browser) return false;
          if (expect.artifact !== undefined && artifactPanelVisible() !== expect.artifact) return false;
          return true;
        });
      }
    };

    window.__BROWSER_RUNNING__ = true;
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['browser:activated'] || [])) {
      await handler({ payload: { sessionId: 's1' } });
    }
    await window.__uiWait__(() => browserPaneVisible());
    const sessionAInitial = {
      selected: await selectedDockOption(),
      browserVisible: browserPaneVisible(),
    };

    await switchSession('s-browser-b', { browser: false, artifact: true });
    document.querySelector('[data-testid="chat-right-dock-switcher-trigger"]')?.click();
    await window.__uiWait__(() => !!document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]'));
    document.querySelector('[data-testid="chat-right-dock-option-artifact-preview"]')?.click();
    await window.__uiWait__(() => artifactPanelVisible());
    const sessionBArtifact = {
      selected: await selectedDockOption(),
      browserVisible: browserPaneVisible(),
      artifactVisible: artifactPanelVisible(),
    };

    await switchSession('s1', { browser: true });
    const sessionARestored = {
      selected: await selectedDockOption(),
      browserVisible: browserPaneVisible(),
    };
    document.querySelector('[data-testid="browser-side-pane"] button[title="收起浏览器侧栏"]')?.click();
    await window.__uiWait__(() => !browserPaneVisible());

    await switchSession('s-browser-b', { browser: false, artifact: true });
    const sessionBRestored = {
      selected: await selectedDockOption(),
      browserVisible: browserPaneVisible(),
      artifactVisible: artifactPanelVisible(),
    };

    await switchSession('s1', { browser: false });
    const sessionAStayedClosed = await window.__uiWait__(
      () => !document.querySelector('[data-testid="browser-side-pane"]'),
    );
    return {
      sessionAInitial,
      sessionBArtifact,
      sessionARestored,
      sessionBRestored,
      sessionAStayedClosed,
    };
  });
  rec(
    '⓪c-1 browser side-panel expansion and Dock selection are isolated by session',
    browserSessionUiIsolation.sessionAInitial.selected === 'browser'
      && browserSessionUiIsolation.sessionAInitial.browserVisible
      && browserSessionUiIsolation.sessionBArtifact.selected === 'artifact-preview'
      && !browserSessionUiIsolation.sessionBArtifact.browserVisible
      && browserSessionUiIsolation.sessionBArtifact.artifactVisible
      && browserSessionUiIsolation.sessionARestored.selected === 'browser'
      && browserSessionUiIsolation.sessionARestored.browserVisible
      && browserSessionUiIsolation.sessionBRestored.selected === 'artifact-preview'
      && !browserSessionUiIsolation.sessionBRestored.browserVisible
      && browserSessionUiIsolation.sessionBRestored.artifactVisible
      && browserSessionUiIsolation.sessionAStayedClosed,
    JSON.stringify(browserSessionUiIsolation),
  );

  // Persist the user's side-panel ratio rather than a temporary narrow-window pixel width.
  // Verify exact restoration across wide -> single-pane -> wide, including left navigation.
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await sleep(150);
  const sidePanelCycleBefore = await page.evaluate(async () => {
    window.__BROWSER_RUNNING__ = true;
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['browser:activated'] || [])) {
      await handler({ payload: { sessionId: 's1' } });
    }
    const settled = await window.__uiWait__(() => {
      const pane = document.querySelector('[data-testid="right-dock-host"]');
      return !!pane && pane.getBoundingClientRect().width > 0 && pane.dataset.layoutMode === 'split';
    }) && await window.__uiStable__(() => {
      const pane = document.querySelector('[data-testid="right-dock-host"]');
      return pane ? [pane.getBoundingClientRect().width, pane.dataset.layoutMode,
        document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width] : null;
    });
    const pane = document.querySelector('[data-testid="right-dock-host"]');
    return {
      settled,
      width: pane?.getBoundingClientRect().width || 0,
      ratio: pane?.dataset.preferredRatio || '',
      mode: pane?.dataset.layoutMode || '',
      sidebarWidth: document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0,
    };
  });
  await page.setViewport({ width: 880, height: 800, deviceScaleFactor: 1 });
  const sidePanelCycleNarrow = await page.evaluate(async () => {
    const settled = await window.__uiWait__(() => {
      const pane = document.querySelector('[data-testid="right-dock-host"]');
      return pane?.dataset.layoutMode === 'single'
        && (document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0) < 100;
    }) && await window.__uiStable__(() => {
      const pane = document.querySelector('[data-testid="right-dock-host"]');
      return [pane?.dataset.layoutMode, pane?.dataset.preferredRatio,
        document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width];
    });
    const pane = document.querySelector('[data-testid="right-dock-host"]');
    return {
      settled,
      mode: pane?.dataset.layoutMode || '',
      ratio: pane?.dataset.preferredRatio || '',
      sidebarWidth: document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0,
    };
  });
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  const sidePanelCycleAfter = await page.evaluate(async () => {
    const settled = await window.__uiWait__(() => {
      const pane = document.querySelector('[data-testid="right-dock-host"]');
      return !!pane && pane.dataset.layoutMode === 'split'
        && pane.getBoundingClientRect().width > 0
        && (document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0) > 200;
    }) && await window.__uiStable__(() => {
      const pane = document.querySelector('[data-testid="right-dock-host"]');
      return pane ? [pane.getBoundingClientRect().width, pane.dataset.layoutMode,
        document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width] : null;
    });
    const pane = document.querySelector('[data-testid="right-dock-host"]');
    const result = {
      settled,
      width: pane?.getBoundingClientRect().width || 0,
      ratio: pane?.dataset.preferredRatio || '',
      mode: pane?.dataset.layoutMode || '',
      sidebarWidth: document.querySelector('[data-testid="app-sidebar"]')?.getBoundingClientRect().width || 0,
    };
    window.__BROWSER_RUNNING__ = false;
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['browser:stopped'] || [])) {
      await handler({ payload: { sessionId: 's1' } });
    }
    return result;
  });
  const sidePanelCycle = {
    before: sidePanelCycleBefore,
    narrow: sidePanelCycleNarrow,
    after: sidePanelCycleAfter,
  };
  rec(
    '⓪④ side panel restores its ratio after narrow single-pane mode',
    sidePanelCycleBefore.settled
      && sidePanelCycleBefore.mode === 'split'
      && sidePanelCycleBefore.width > 0
      && sidePanelCycleNarrow.settled
      && sidePanelCycleNarrow.mode === 'single'
      && sidePanelCycleNarrow.ratio === sidePanelCycleBefore.ratio
      && sidePanelCycleNarrow.sidebarWidth < 100
      && sidePanelCycleAfter.settled
      && sidePanelCycleAfter.mode === 'split'
      && sidePanelCycleAfter.ratio === sidePanelCycleBefore.ratio
      && Math.abs(sidePanelCycleAfter.width - sidePanelCycleBefore.width) <= 2
      && sidePanelCycleAfter.sidebarWidth > 200,
    JSON.stringify(sidePanelCycle),
  );
  // The browser-isolation case temporarily entered s1. Restore the draft page so later
  // startup-state regressions retain their original precondition.
  await clickText(page, '新对话');
  await sleep(250);

  // Voice entry is consolidated into the composer: no page-level floating
  // bubble even at tablet width; the mic stays next to the send button, and
  // recording feedback is carried by the in-composer pill.
  await page.setViewport({ width: 1000, height: 800, deviceScaleFactor: 1 });
  await sleep(350);
  const composerVoiceEntry = await page.evaluate(() => {
    const floatingButton = document.querySelector('[data-testid="floating-voice-button"]');
    const composerButton = document.querySelector('[data-testid="composer-voice-button"]');
    const sendButton = document.querySelector('[aria-label="发送"]') || document.querySelector('[title="发送"]');
    if (!composerButton || !sendButton) {
      return {
        floatingFound: !!floatingButton,
        composerFound: !!composerButton,
        sendFound: !!sendButton,
        composerVisible: false,
        besideSend: false,
      };
    }
    const voiceRect = composerButton.getBoundingClientRect();
    const sendRect = sendButton.getBoundingClientRect();
    return {
      floatingFound: !!floatingButton,
      composerFound: true,
      sendFound: true,
      composerVisible: voiceRect.width > 0 && voiceRect.height > 0,
      besideSend: voiceRect.right <= sendRect.left + 2 && Math.abs((voiceRect.top + voiceRect.bottom) / 2 - (sendRect.top + sendRect.bottom) / 2) <= 6,
    };
  });
  rec(
    '⓪b composer mic sits beside the send button and no floating voice bubble renders',
    !composerVoiceEntry.floatingFound
      && composerVoiceEntry.composerFound
      && composerVoiceEntry.sendFound
      && composerVoiceEntry.composerVisible
      && composerVoiceEntry.besideSend,
    JSON.stringify(composerVoiceEntry),
  );
  const composerVoiceInvoke = await page.evaluate(async () => {
    window.__TAURI_INVOKES__ = [];
    const composerButton = document.querySelector('[data-testid="composer-voice-button"]');
    if (!composerButton) return { clicked: false, invoked: false };
    composerButton.click();
    await new Promise(resolve => setTimeout(resolve, 50));
    if (window.TauriBridge && window.TauriBridge.voice && window.TauriBridge.voice.closeVoiceAsrSetup) {
      window.TauriBridge.voice.closeVoiceAsrSetup();
    }
    await new Promise(resolve => setTimeout(resolve, 120));
    // The first click opens the one-time voice intro modal (a fixed fullscreen
    // overlay). This smoke does not cover the intro interaction, but the modal
    // must be explicitly dismissed: the overlay swallows the real puppeteer
    // clicks later cases depend on (e.g. the ①a-3 task filter button).
    // Clicking the close button also writes intro-seen back to React state
    // and localStorage.
    const introClose = [...document.querySelectorAll('button')]
      .find(b => (b.getAttribute('aria-label') || '').includes('关闭语音快捷键'));
    if (introClose) {
      introClose.click();
      await new Promise(resolve => setTimeout(resolve, 120));
    }
    return {
      clicked: true,
      invoked: window.__TAURI_INVOKES__.some(call => call.cmd === 'voice_asr_status'),
      introDismissed: !document.querySelector('#voice-shortcut-intro-title'),
    };
  });
  rec(
    '⓪b-2 clicking the composer mic starts the voice capability probe',
    composerVoiceInvoke.clicked && composerVoiceInvoke.invoked && composerVoiceInvoke.introDismissed,
    JSON.stringify(composerVoiceInvoke),
  );
  await page.setViewport({ width: 1440, height: 1000, deviceScaleFactor: 1 });
  await sleep(250);

  const markdownHighlight = await page.evaluate(() => {
    const render = window.PinvouMarkdownRenderer && window.PinvouMarkdownRenderer.renderMarkdown;
    if (typeof render !== 'function') return { found: false };

    const fixture = document.createElement('section');
    fixture.style.cssText = 'position:fixed;left:-10000px;top:0;width:720px;visibility:hidden;';
    document.body.appendChild(fixture);
    const markdown = [
      '```json',
      '{"enabled": true, "message": "hello"}',
      '```',
      '',
      '```diff',
      '-oldValue',
      '+newValue',
      '```',
    ].join('\n');

    function addSample(mode, structure) {
      const wrapper = document.createElement('div');
      let content;
      if (structure === 'nested') {
        wrapper.className = `${mode}-code`;
        content = document.createElement('div');
        content.className = 'msg-md';
        wrapper.appendChild(content);
      } else if (structure === 'persona') {
        content = wrapper;
        content.className = `persona-body ${mode}-code`;
      } else {
        content = wrapper;
        content.className = `msg-md ${mode}-code`;
      }
      content.innerHTML = render(markdown);
      fixture.appendChild(wrapper);
      // 生产 CSS 自 #166 起 rescope 为 `.dark .dark-code ...`（需 .dark 祖先），
      // 与应用真实主题结构一致：暗态由 <html class="dark"> 决定（main.jsx / DetachedShell.jsx）。
      // 暗色样本必须在采样期间给 documentElement 加 .dark，亮态必须确保无 .dark，
      // 否则 computed style 会算到错的分支。采样后还原，避免污染后续检查。
      const root = document.documentElement;
      const hadDark = root.classList.contains('dark');
      if (mode === 'dark') root.classList.add('dark'); else root.classList.remove('dark');
      const pre = content.querySelector('pre[data-language-id="json"]');
      const stringToken = pre && pre.querySelector('.hljs-string');
      const attrToken = pre && pre.querySelector('.hljs-attr');
      const addition = content.querySelector('.language-diff .hljs-addition');
      const result = {
        languageId: pre && pre.dataset.languageId,
        stringColor: stringToken && getComputedStyle(stringToken).color,
        attrColor: attrToken && getComputedStyle(attrToken).color,
        preBackground: pre && getComputedStyle(pre).backgroundColor,
        label: pre && getComputedStyle(pre, '::before').content,
        diffBackground: addition && getComputedStyle(addition).backgroundColor,
      };
      if (hadDark) root.classList.add('dark'); else root.classList.remove('dark');
      return result;
    }

    const lightNested = addSample('light', 'nested');
    const lightSame = addSample('light', 'same');
    const darkNested = addSample('dark', 'nested');
    const darkSame = addSample('dark', 'same');
    const darkPersona = addSample('dark', 'persona');

    const sanitized = document.createElement('div');
    sanitized.innerHTML = render([
      '<img src="x" onerror="window.__MARKDOWN_XSS__=true">',
      '<script>window.__MARKDOWN_XSS__=true</script>',
      '',
      '```json',
      '{"safe": true}',
      '```',
    ].join('\n'));
    const sanitizedPre = sanitized.querySelector('pre[data-language-id="json"]');
    const security = {
      noScriptElement: !sanitized.querySelector('script'),
      noEventAttribute: !sanitized.querySelector('img')?.hasAttribute('onerror'),
      noExecution: window.__MARKDOWN_XSS__ !== true,
      dataAttributePreserved: sanitizedPre?.dataset.languageId === 'json',
      highlightMarkupPreserved: !!sanitizedPre?.querySelector('.hljs-attr'),
    };
    fixture.remove();
    return { found: true, lightNested, lightSame, darkNested, darkSame, darkPersona, security };
  });
  const transparent = value => !value || value === 'rgba(0, 0, 0, 0)' || value === 'transparent';
  rec(
    'Markdown highlighting uses sanitized DOM and consistent computed themes',
    markdownHighlight.found
      && Object.values(markdownHighlight.security || {}).every(Boolean)
      && markdownHighlight.lightNested.languageId === 'json'
      && markdownHighlight.lightNested.stringColor === markdownHighlight.lightSame.stringColor
      && markdownHighlight.lightNested.attrColor === markdownHighlight.lightSame.attrColor
      && markdownHighlight.darkNested.stringColor === markdownHighlight.darkSame.stringColor
      && markdownHighlight.darkNested.attrColor === markdownHighlight.darkSame.attrColor
      && markdownHighlight.darkSame.stringColor === markdownHighlight.darkPersona.stringColor
      && markdownHighlight.darkSame.attrColor === markdownHighlight.darkPersona.attrColor
      && markdownHighlight.darkSame.stringColor !== markdownHighlight.lightSame.stringColor
      && markdownHighlight.darkSame.preBackground === markdownHighlight.darkPersona.preBackground
      && !transparent(markdownHighlight.darkSame.diffBackground)
      && !transparent(markdownHighlight.lightSame.diffBackground)
      && String(markdownHighlight.darkPersona.label).includes('JSON'),
    JSON.stringify(markdownHighlight),
  );

  // ① 启动落草稿页。
  const st = await page.evaluate(() => {
    const s = window.TauriBridge.state.getMany(['chat', 'vllm']);
    return { activeSessionId: s.activeSessionId };
  });
  rec('① 启动保持草稿页', st.activeSessionId == null, JSON.stringify(st));

  await expand(page); await sleep(300);
  const sidebarTaskShell = await page.evaluate(() => ({
    hasTaskList: document.body.innerText.includes('任务列表'),
    hasPinnedGroup: document.body.innerText.includes('置顶任务'),
    hasRegularGroup: /任务 \(\d+\)/.test(document.body.innerText),
    hasFilterButton: !!document.querySelector('[data-testid="sidebar-task-filter"]'),
  }));
  rec('①a 侧边栏任务合并为单一任务列表',
    sidebarTaskShell.hasTaskList && !sidebarTaskShell.hasPinnedGroup && !sidebarTaskShell.hasRegularGroup && sidebarTaskShell.hasFilterButton,
    JSON.stringify(sidebarTaskShell));
  const pinnedSidebarState = await page.evaluate(() => {
    const visible = (node) => {
      const rect = node.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    };
    const pinnedRows = [...document.querySelectorAll('[data-testid="regular-sidebar-item"]')]
      .filter(node => (node.textContent || '').includes('置顶旧会话') && node.getBoundingClientRect().left < 330 && visible(node));
    const todayLabel = [...document.querySelectorAll('span')]
      .find(node => /^今天 \(\d+\)$/.test((node.textContent || '').trim()) && node.getBoundingClientRect().left < 330 && visible(node));
    const pinnedRow = pinnedRows[0];
    return {
      count: pinnedRows.length,
      beforeToday: !!(pinnedRow && todayLabel && pinnedRow.getBoundingClientRect().top < todayLabel.getBoundingClientRect().top),
      pinVisible: !!(pinnedRow && [...pinnedRow.querySelectorAll('svg')].some(icon => icon.classList.contains('rotate-45'))),
    };
  });
  rec('①a-1 默认置顶会话跨日期分组上浮且不重复',
    pinnedSidebarState.count === 1 && pinnedSidebarState.beforeToday && pinnedSidebarState.pinVisible,
    JSON.stringify(pinnedSidebarState));
  const attachmentSidebarState = await page.evaluate(() => {
    const row = [...document.querySelectorAll('[data-testid="regular-sidebar-item"]')]
      .find(node => (node.textContent || '').includes('PINVOU-M0-开源决策基线.md'));
    return {
      exists: !!row,
      text: row ? row.textContent || '' : '',
      hasMarkdownIcon: !!(row && row.querySelector('svg path[fill="#42a5f5"]')),
    };
  });
  rec(
    '①a-2 附件会话标题隐藏协议符号并显示对应文件图标',
    attachmentSidebarState.exists
      && !attachmentSidebarState.text.includes('📎')
      && attachmentSidebarState.hasMarkdownIcon,
    JSON.stringify(attachmentSidebarState),
  );
  await page.click('[data-testid="sidebar-task-filter"]'); await sleep(200);
  const sidebarTaskFilterMenu = await page.evaluate(() => {
    const menu = document.querySelector('[data-testid="sidebar-task-filter-menu"]');
    const text = menu ? menu.textContent || '' : '';
    return {
      exists: !!menu,
      hasAll: text.includes('全部'),
      hasPinned: text.includes('置顶'),
      hasScheduled: text.includes('定时任务'),
      hasPinnedFirst: text.includes('置顶优先'),
      hasRecent: text.includes('最近更新'),
      hasCurrentChat: text.includes('当前会话'),
      hasRegularChat: text.includes('普通会话'),
    };
  });
  rec('①a-3 任务筛选弹层只保留有效筛选与排序项',
    sidebarTaskFilterMenu.exists && sidebarTaskFilterMenu.hasAll && sidebarTaskFilterMenu.hasPinned &&
    sidebarTaskFilterMenu.hasScheduled && sidebarTaskFilterMenu.hasPinnedFirst && sidebarTaskFilterMenu.hasRecent &&
    !sidebarTaskFilterMenu.hasCurrentChat && !sidebarTaskFilterMenu.hasRegularChat,
    JSON.stringify(sidebarTaskFilterMenu));
  await page.keyboard.press('Escape'); await sleep(200);

  // ①a-3 对话管理页必须按 Codex 会话类型路由，不能误走普通聊天 switchToSession。
  // 会话行是「标题 button + 操作按钮并列」结构：点标题 button 即选择会话。
  await clickText(page, '查看全部'); await sleep(500);
  const codexManagedOpen = await page.evaluate(() => {
    const label = [...document.querySelectorAll('span')]
      .find(node => (node.textContent || '').trim() === 'Codex回归会话' && node.getBoundingClientRect().left > 300);
    const row = label && label.closest('button');
    if (!row) return { found: false };
    row.click();
    return { found: true };
  });
  await sleep(500);
  const codexManagedState = await page.evaluate(() => ({
    view: document.querySelector('[data-testid="app-root"]')?.getAttribute('data-current-view'),
    activeId: localStorage.getItem('pinvou_codex_active_session'),
  }));
  rec('①a-3 对话管理页正确打开 Codex 会话',
    codexManagedOpen.found && codexManagedState.view === 'codex' && codexManagedState.activeId === 'codex-1',
    JSON.stringify({ ...codexManagedOpen, ...codexManagedState }));

  const codexAssistantCopy = await page.evaluate(async () => {
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async text => { window.__CODEX_ASSISTANT_COPY_TEXT__ = text; } },
    });
    const turn = [...document.querySelectorAll('section')]
      .find(node => node.innerText.includes('Codex copy layout'));
    const action = turn?.querySelector('[data-testid="assistant-message-actions"]');
    const button = action?.querySelector('[data-testid="assistant-message-copy"]');
    const footer = action?.closest('[data-testid="assistant-message-footer"]');
    const children = [...(footer?.children || [])];
    if (!button || children.length < 2) return { found: false, childCount: children.length };
    button.click();
    await new Promise(resolve => { setTimeout(resolve, 50); });
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async () => { throw new Error('clipboard denied'); } },
    });
    document.execCommand = () => false;
    button.click();
    await new Promise(resolve => { setTimeout(resolve, 50); });
    const firstRect = children[0].getBoundingClientRect();
    return {
      found: true,
      copied: window.__CODEX_ASSISTANT_COPY_TEXT__ || '',
      failureFeedback: button.textContent.trim(),
      failureTitle: button.getAttribute('title') || '',
      childCount: children.length,
      sameRow: children.every(node => {
        const rect = node.getBoundingClientRect();
        return Math.abs((rect.top + rect.height / 2) - (firstRect.top + firstRect.height / 2)) < 2;
      }),
    };
  });
  rec('①a-3b Codex 复制操作与完成状态保持同一行',
    codexAssistantCopy.found && codexAssistantCopy.copied === 'Codex copy layout' &&
    codexAssistantCopy.failureFeedback === '复制失败' && codexAssistantCopy.failureTitle === '复制失败' &&
    codexAssistantCopy.sameRow,
    JSON.stringify(codexAssistantCopy));

  const codexStreamingOverflow = await page.evaluate(async () => {
    const turn = document.querySelector('[data-conversation-turn="overflow-turn"]');
    const summary = turn?.querySelector('[data-testid="conversation-tool-group-summary"]');
    const plan = turn?.querySelector('[data-testid="conversation-plan"]');
    const controlledState = (toggle) => {
      const controls = toggle?.getAttribute('aria-controls') || '';
      return {
        expanded: toggle?.getAttribute('aria-expanded') || '',
        controls,
        detailsPresent: Boolean(controls && document.getElementById(controls)),
      };
    };
    const summaryState = controlledState(summary);
    const reasoningToggle = turn?.querySelector('[data-testid="conversation-reasoning-toggle"]');
    const reasoningBefore = controlledState(reasoningToggle);
    reasoningToggle?.click();
    await new Promise(resolve => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
    const reasoningAfter = controlledState(reasoningToggle);
    const reasoning = turn?.querySelector('[data-testid="conversation-reasoning-content"]');
    const commandButton = turn?.querySelector('[data-testid="conversation-compact-item-toggle"]');
    const commandTitle = commandButton?.querySelector('span.min-w-0.flex-1 > span.truncate');
    const turnRect = turn?.getBoundingClientRect();
    const contained = [reasoning, plan, summary, commandButton].every(node => {
      if (!node || !turnRect) return false;
      const rect = node.getBoundingClientRect();
      return rect.left >= turnRect.left - 1 && rect.right <= turnRect.right + 1;
    });
    const reasoningRect = reasoning?.getBoundingClientRect();
    const planRect = plan?.getBoundingClientRect();
    const summaryRect = summary?.getBoundingClientRect();
    reasoningToggle?.click();
    await new Promise(resolve => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
    const reasoningCollapsed = controlledState(reasoningToggle);
    const commandClipped = Boolean(commandTitle && commandTitle.scrollWidth > commandTitle.clientWidth
      && commandButton.scrollWidth <= commandButton.clientWidth + 1);
    const commandBefore = controlledState(commandButton);
    commandButton?.click();
    await new Promise(resolve => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
    const commandAfter = controlledState(commandButton);
    commandButton?.click();
    await new Promise(resolve => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
    const commandCollapsed = controlledState(commandButton);
    return {
      found: Boolean(turn && reasoning && plan && summary && commandButton && commandTitle),
      turnIds: [...document.querySelectorAll('[data-conversation-turn]')]
        .map(node => node.getAttribute('data-conversation-turn')),
      hasOverflowText: document.body.innerText.includes('Test streaming overflow'),
      summaryCount: document.querySelectorAll('[data-testid="conversation-tool-group-summary"]').length,
      summary: summary?.textContent.trim() || '',
      summaryContainsRawCommand: Boolean(summary?.textContent.includes('overflow-marker-')),
      contained,
      ordered: Boolean(reasoningRect && planRect && summaryRect
        && reasoningRect.bottom <= planRect.top + 1
        && planRect.bottom <= summaryRect.top + 1),
      commandClipped,
      accessibility: {
        summaryState,
        reasoningBefore,
        reasoningAfter,
        reasoningCollapsed,
        commandBefore,
        commandAfter,
        commandCollapsed,
      },
    };
  });
  rec('①a-3c Codex 流式超长命令保持在工具卡内',
    codexStreamingOverflow.found
      && codexStreamingOverflow.summary === '正在执行 · 终端命令 · 1 项'
      && !codexStreamingOverflow.summaryContainsRawCommand
      && codexStreamingOverflow.contained
      && codexStreamingOverflow.ordered
      && codexStreamingOverflow.commandClipped,
    JSON.stringify(codexStreamingOverflow));
  const unifiedA11y = codexStreamingOverflow.accessibility || {};
  rec('①a-3c-1 统一对话详情向辅助技术同步展开状态',
    unifiedA11y.summaryState?.expanded === 'true'
      && unifiedA11y.summaryState?.detailsPresent
      && unifiedA11y.reasoningBefore?.expanded === 'false'
      && !unifiedA11y.reasoningBefore?.controls
      && !unifiedA11y.reasoningBefore?.detailsPresent
      && unifiedA11y.reasoningAfter?.expanded === 'true'
      && Boolean(unifiedA11y.reasoningAfter?.controls)
      && unifiedA11y.reasoningAfter?.detailsPresent
      && unifiedA11y.reasoningCollapsed?.expanded === 'false'
      && !unifiedA11y.reasoningCollapsed?.controls
      && !unifiedA11y.reasoningCollapsed?.detailsPresent
      && unifiedA11y.commandBefore?.expanded === 'false'
      && !unifiedA11y.commandBefore?.controls
      && !unifiedA11y.commandBefore?.detailsPresent
      && unifiedA11y.commandAfter?.expanded === 'true'
      && Boolean(unifiedA11y.commandAfter?.controls)
      && unifiedA11y.commandAfter?.detailsPresent
      && unifiedA11y.commandCollapsed?.expanded === 'false'
      && !unifiedA11y.commandCollapsed?.controls
      && !unifiedA11y.commandCollapsed?.detailsPresent,
    JSON.stringify(unifiedA11y));

  await page.evaluate(async () => {
    const events = [
      {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:15,timestamp:'2026-08-04T01:01:05Z',event:{type:'tool_call_update',data:{update:{toolCallId:'overflow-tool',status:'completed',rawOutput:{formatted_output:'ok',exit_code:0}}}}},
      {version:1,sessionId:'codex-1',turnId:'overflow-turn',seq:16,timestamp:'2026-08-04T01:01:06Z',event:{type:'turn_completed',data:{status:'Completed',error:null}}},
    ];
    for (const payload of events) {
      for (const handler of (window.__TAURI_EVENT_HANDLERS__['acp:event'] || [])) await handler({ payload });
    }
  });
  await sleep(100);
  const codexCompletedOverflow = await page.evaluate(async () => {
    const turn = document.querySelector('[data-conversation-turn="overflow-turn"]');
    const summary = turn?.querySelector('[data-testid="conversation-tool-group-summary"]');
    const turnRect = turn?.getBoundingClientRect();
    const summaryRect = summary?.getBoundingClientRect();
    const controls = summary?.getAttribute('aria-controls') || '';
    const expandedBefore = summary?.getAttribute('aria-expanded') || '';
    const detailsBefore = Boolean(controls && document.getElementById(controls));
    summary?.click();
    await new Promise(resolve => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
    return {
      summary: summary?.textContent.trim() || '',
      containsRawCommand: Boolean(summary?.textContent.includes('overflow-marker-')),
      contained: Boolean(turnRect && summaryRect && summaryRect.left >= turnRect.left - 1 && summaryRect.right <= turnRect.right + 1),
      controls,
      expandedBefore,
      detailsBefore,
      controlsAfter: summary?.getAttribute('aria-controls') || '',
      expandedAfter: summary?.getAttribute('aria-expanded') || '',
      detailsAfter: Boolean(controls && document.getElementById(controls)),
    };
  });
  rec('①a-3d Codex 工具完成后摘要保持稳定',
    codexCompletedOverflow.summary === '执行步骤 · 1 项'
      && !codexCompletedOverflow.containsRawCommand
      && codexCompletedOverflow.contained,
    JSON.stringify(codexCompletedOverflow));
  rec('①a-3d-1 统一工具组折叠状态与详情 DOM 一致',
    codexCompletedOverflow.expandedBefore === 'true'
      && Boolean(codexCompletedOverflow.controls)
      && codexCompletedOverflow.detailsBefore
      && codexCompletedOverflow.expandedAfter === 'false'
      && !codexCompletedOverflow.controlsAfter
      && !codexCompletedOverflow.detailsAfter,
    JSON.stringify(codexCompletedOverflow));

  // Refetch an authoritative snapshot after a gap while another live event
  // arrives. Snapshot duplicates win; missing history and the live tail survive.
  await page.evaluate(async () => {
    window.__ACP_TIMELINE_DEFER__ = true;
    const payload = {version:1,sessionId:'codex-1',turnId:'recovery-turn',seq:18,
      timestamp:'2026-08-04T01:02:01Z',event:{type:'agent_message_chunk',data:{content:{type:'text',text:'live-stale-marker'}}}};
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['acp:event'] || [])) await handler({ payload });
  });
  await page.waitForFunction(() => typeof window.__ACP_TIMELINE_RESOLVE__ === 'function', { timeout: 10000 });
  await page.evaluate(async () => {
    const envelope = (seq, type, data) => ({version:1,sessionId:'codex-1',turnId:'recovery-turn',seq,
      timestamp:'2026-08-04T01:02:02Z',event:{type,data}});
    const payload = envelope(19, 'agent_message_chunk', {content:{type:'text',text:'live-tail-marker'}});
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['acp:event'] || [])) await handler({ payload });
    const resolve = window.__ACP_TIMELINE_RESOLVE__;
    window.__ACP_TIMELINE_DEFER__ = false;
    window.__ACP_TIMELINE_RESOLVE__ = null;
    resolve([
      envelope(17, 'user_message', {content:[{type:'text',text:'snapshot-gap-question'}]}),
      envelope(18, 'agent_message_chunk', {content:{type:'text',text:'snapshot-authority-marker'}}),
    ]);
  });
  await page.waitForFunction(() => {
    const text = document.querySelector('[data-conversation-turn="recovery-turn"]')?.textContent || '';
    return text.includes('snapshot-authority-marker') && text.includes('live-tail-marker') && !text.includes('live-stale-marker');
  }, { timeout: 10000 });
  const recoveredSnapshot = await page.evaluate(async () => {
    const payload = {version:1,sessionId:'codex-1',turnId:'recovery-turn',seq:20,
      timestamp:'2026-08-04T01:02:03Z',event:{type:'turn_completed',data:{status:'Completed',error:null}}};
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['acp:event'] || [])) await handler({ payload });
    await new Promise(resolve => { requestAnimationFrame(() => requestAnimationFrame(resolve)); });
    const text = document.querySelector('[data-conversation-turn="recovery-turn"]')?.textContent || '';
    return { snapshotWins: text.includes('snapshot-authority-marker') && !text.includes('live-stale-marker'),
      gapHealed: text.includes('snapshot-gap-question'), tailCount: text.split('live-tail-marker').length - 1,
      oldHistory: Boolean(document.querySelector('[data-conversation-turn="copy-turn"]')),
      toolsRetained: document.querySelector('[data-conversation-turn="overflow-turn"] [data-testid="conversation-tool-group-summary"]')?.textContent.trim() === '执行步骤 · 1 项' };
  });
  rec('ACP snapshot gap recovery preserves authoritative duplicates, old history and in-flight live tail',
    recoveredSnapshot.snapshotWins && recoveredSnapshot.gapHealed && recoveredSnapshot.tailCount === 1
      && recoveredSnapshot.oldHistory && recoveredSnapshot.toolsRetained,
    JSON.stringify(recoveredSnapshot));

  await clickText(page, '查看全部'); await sleep(400);
  const managedActiveState = await page.evaluate(() => {
    const label = [...document.querySelectorAll('span')]
      .find(node => (node.textContent || '').trim() === 'Codex回归会话' && node.getBoundingClientRect().left > 300);
    // 标题 button 的父级即行容器(active 背景挂在容器上)。
    const row = label && (label.closest('button')?.parentElement || null);
    return {
      found: !!row,
      activeClass: !!(row && (row.classList.contains('bg-[#333537]') || row.classList.contains('bg-[#E1E5EA]'))),
    };
  });
  rec('①a-4 对话管理页不残留当前会话选中背景',
    managedActiveState.found && !managedActiveState.activeClass,
    JSON.stringify(managedActiveState));
  await clickText(page, '批量管理'); await sleep(200);
  await page.evaluate(() => {
    const label = [...document.querySelectorAll('span')]
      .find(node => (node.textContent || '').trim() === 'Codex回归会话' && node.getBoundingClientRect().left > 300);
    label && label.closest('div[class*="cursor-pointer"]')?.click();
  });
  await clickText(page, '收纳');
  // The archive toast is a lazy chunk (Suspense fallback=null until it
  // arrives), so poll for the toast text instead of a fixed sleep — the same
  // contract the ⑤b archive flow below pins.
  await page.evaluate(() => window.__uiWait__(() =>
    document.body.innerText.includes('已收纳到【对话管理-已收纳】')));
  const codexBatchArchive = await page.evaluate(() => ({
    invoked: window.__TAURI_INVOKES__.some(call => call.cmd === 'set_session_archived' && call.args.id === 'codex-1' && call.args.archived === true),
    archived: document.body.innerText.includes('已收纳到【对话管理-已收纳】'),
    activeId: localStorage.getItem('pinvou_codex_active_session'),
  }));
  rec('①a-5 批量收纳 Codex 会话等待后端成功并清除激活态',
    codexBatchArchive.invoked && codexBatchArchive.archived && codexBatchArchive.activeId === null,
    JSON.stringify(codexBatchArchive));
  await page.evaluate(() => document.querySelector('button[aria-label="取消"]')?.click());

  // End of the codex block: opening a code session from the chat manager page enters
  // code mode (sidebar style and New chat behavior follow the mode; the primary-nav
  // collapse does not — it is a global manual toggle now).
  // Later cases rely on the standard sidebar and chat view, so exit code mode explicitly
  // to avoid polluting downstream assertions.
  // The exit path must not open any existing normal session (case ③ relies on the first
  // entry into 「第三季度财报分析」 rehydrating the Shell history card taskId from disk;
  // pre-opening would route the second entry through the cache path): click 「新对话」
  // into the code draft page first, then switch back to work mode via the
  // HomeModeSwitcher — without touching any existing session.
  // Inside code mode the primary nav must stay expanded: the auto-collapse is
  // gone, folding is only reachable through the manual toggle.
  const codeModeNavNotCollapsed = await page.evaluate(() =>
    !document.querySelector('[data-testid="sidebar-primary-nav-expand"]')
      && [...document.querySelectorAll('span')]
        .some(node => (node.textContent || '').trim() === '定时任务' && node.getBoundingClientRect().left < 330));
  rec('①a-6a code 模式下主导航不再自动收缩', codeModeNavNotCollapsed, String(codeModeNavNotCollapsed));
  await clickText(page, '新对话'); await sleep(500);
  await page.evaluate(() => document.querySelector('[data-testid="home-mode-work"]')?.click());
  await sleep(700);
  const exitedCodeMode = await page.evaluate(() =>
    document.querySelector('[data-testid="app-root"]')?.getAttribute('data-current-view') === 'chat'
      && !document.querySelector('[data-testid="sidebar-primary-nav-expand"]'));
  rec('①a-6 HomeModeSwitcher 切回工作模式退出 code 模式', exitedCodeMode, String(exitedCodeMode));

  // The primary-nav collapse is a global manual toggle: in any mode, 收起导航
  // folds the nav to a single expand row and 展开导航 restores it; the choice
  // persists to localStorage and no mode switch resets it. freshStorageAbsent
  // first proves nothing wrote the key automatically; the case ends expanded so
  // later cases keep the default state.
  const navManualToggle = await page.evaluate(async () => {
    const settle = () => new Promise(resolve => { setTimeout(resolve, 150); });
    const expandRow = () => document.querySelector('[data-testid="sidebar-primary-nav-expand"]');
    const collapseRow = () => document.querySelector('[data-testid="sidebar-primary-nav-collapse"]');
    const scheduledNavVisible = () => [...document.querySelectorAll('span')]
      .some(node => (node.textContent || '').trim() === '定时任务' && node.getBoundingClientRect().left < 330);
    const result = { freshStorageAbsent: localStorage.getItem('pinvou_sidebar_nav_collapsed') === null };
    collapseRow()?.click();
    await settle();
    result.collapsedRowShown = !!expandRow();
    result.collapsedRowGone = !collapseRow();
    result.navItemsHidden = !scheduledNavVisible();
    result.storedCollapsed = localStorage.getItem('pinvou_sidebar_nav_collapsed') === '1';
    expandRow()?.click();
    await settle();
    result.expandedBack = !expandRow() && !!collapseRow() && scheduledNavVisible();
    result.storedExpanded = localStorage.getItem('pinvou_sidebar_nav_collapsed') === '0';
    return result;
  });
  rec('①a-6b 主导航收缩为全局手动开关且持久化',
    navManualToggle.freshStorageAbsent && navManualToggle.collapsedRowShown && navManualToggle.collapsedRowGone
      && navManualToggle.navItemsHidden && navManualToggle.storedCollapsed
      && navManualToggle.expandedBack && navManualToggle.storedExpanded,
    JSON.stringify(navManualToggle));

  // 全部/代码胶囊:三态默认(未选择时 storage 为空且普通模式按「全部」渲染)、
  // 点击即持久化并切换列表形态;一键折叠按钮聚合当前可见分组的真实状态,
  // 标签随「全部展开↔存在折叠」翻转。结束前清掉 storage,不污染后续用例。
  await expand(page); await sleep(300);
  const sidebarPillState = await page.evaluate(async () => {
    const settle = () => new Promise(resolve => { setTimeout(resolve, 150); });
    const inSidebar = (node) => {
      const rect = node.getBoundingClientRect();
      return rect.width > 0 && rect.left < 330;
    };
    const pillAll = [...document.querySelectorAll('[data-testid="sidebar-task-pill-all"]')].find(inSidebar);
    const pillCode = [...document.querySelectorAll('[data-testid="sidebar-task-pill-code"]')].find(inSidebar);
    if (!pillAll || !pillCode) return { found: false };
    const pressed = (node) => node.getAttribute('aria-pressed') === 'true';
    const todayLabelVisible = () => [...document.querySelectorAll('span')]
      .some(node => /^今天 \(\d+\)$/.test((node.textContent || '').trim()) && inSidebar(node));
    const collapseLabel = () =>
      document.querySelector('[data-testid="sidebar-collapse-all-groups"]')?.getAttribute('aria-label') || '';
    // 折叠的真实 DOM 效果:组容器(首个子元素为组头 button)折叠时不再渲染行容器
    const todayRowsRendered = () => {
      const group = [...document.querySelectorAll('div')].find(node =>
        node.children.length >= 1 && node.children[0]?.tagName === 'BUTTON'
        && /^今天 \(\d+\)$/.test((node.children[0].textContent || '').trim()) && inSidebar(node));
      return !!group && group.children.length >= 2;
    };
    const result = {
      found: true,
      freshStoredAbsent: localStorage.getItem('pinvou_sidebar_code_style') === null,
      freshAllPressed: pressed(pillAll) && !pressed(pillCode),
      freshTodayShown: todayLabelVisible(),
    };
    try {
      pillCode.click(); await settle();
      result.codeStored = localStorage.getItem('pinvou_sidebar_code_style') === 'code';
      result.codePressed = pressed(pillCode) && !pressed(pillAll);
      result.codeTodayHidden = !todayLabelVisible();
      pillAll.click(); await settle();
      result.allStored = localStorage.getItem('pinvou_sidebar_code_style') === 'normal';
      result.allPressed = pressed(pillAll) && !pressed(pillCode);
      result.allTodayShown = todayLabelVisible();
      const before = collapseLabel();
      const collapseButton = document.querySelector('[data-testid="sidebar-collapse-all-groups"]');
      result.allCollapseVisible = !!collapseButton && !!before;
      let labelFlips = false;
      let domToggles = false;
      let snapshots = '';
      if (collapseButton) {
        const snap = () => collapseLabel() + '|' + todayRowsRendered();
        const s0 = snap();
        collapseButton.click(); await settle();
        const s1 = snap();
        collapseButton.click(); await settle();
        const s2 = snap();
        snapshots = `s0=${s0} s1=${s1} s2=${s2}`;
        const lbl = (s) => s.split('|')[0];
        const rows = (s) => s.split('|')[1] === 'true';
        // 种子会话全部落在「今天」单组:初始即全展开,s0 的 label 即「全展开」基准。
        // 耦合前提:上方种子中非置顶会话全带今日时间戳、旧种子被默认「置顶优先」
        // 排序提升出日期组,故此处恰好只有一个可折叠组,label 才能充当
        // 「全展开⇔行渲染」的代理。若未来加入更早的非置顶种子,这里需改为逐组
        // 追踪渲染行,而不能继续以 s0 的 label 为基准。
        const expandedLabel = lbl(s0);
        labelFlips = !!lbl(s0) && !!lbl(s1) && lbl(s1) !== lbl(s0) && lbl(s2) === lbl(s0);
        // 每个快照里 label 聚合与行渲染必须一致(全展开⇔行渲染),且初始行确实可见
        const coherent = (s) => (lbl(s) === expandedLabel) === rows(s);
        domToggles = rows(s0) === true && coherent(s0) && coherent(s1) && coherent(s2);
      }
      result.collapseLabelFlips = labelFlips;
      result.collapseDomToggles = domToggles;
      result.snapshots = snapshots;
    } finally {
      localStorage.removeItem('pinvou_sidebar_code_style');
    }
    return result;
  });
  rec('①a-7 任务列表胶囊三态默认/持久化与一键折叠翻转',
    sidebarPillState.found
      && sidebarPillState.freshStoredAbsent && sidebarPillState.freshAllPressed && sidebarPillState.freshTodayShown
      && sidebarPillState.codeStored && sidebarPillState.codePressed && sidebarPillState.codeTodayHidden
      && sidebarPillState.allStored && sidebarPillState.allPressed && sidebarPillState.allTodayShown
      && sidebarPillState.allCollapseVisible && sidebarPillState.collapseLabelFlips
      && sidebarPillState.collapseDomToggles,
    JSON.stringify(sidebarPillState));

  // 模型表单可能包含尚未保存的名称、地址和密钥，点击遮罩层不能意外丢失草稿；
  // 只有显式点击“取消”才关闭。
  const modelModalOpened = await page.evaluate(() => {
    const nav = document.querySelector('[data-testid="nav-settings"]');
    if (!nav) return false;
    nav.click();
    return true;
  });
  await sleep(700);
  const modelModalOutsideClick = await page.evaluate(async () => {
    const settle = () => new Promise(resolve => { setTimeout(resolve, 50); });
    const modelSection = [...document.querySelectorAll('aside button')]
      .find(button => (button.textContent || '').trim() === '模型');
    if (modelSection) {
      modelSection.click();
      await settle();
    }
    const add = document.querySelector('[data-testid="settings-model-add"]');
    if (!add) return { addFound: false, opened: false, stayedOpen: false, cancelled: false };
    add.click();
    await settle();
    const backdrop = document.querySelector('[data-testid="model-form-backdrop"]');
    const opened = !!document.querySelector('[data-testid="model-form-dialog"]');
    if (backdrop) backdrop.click();
    await settle();
    const stayedOpen = !!document.querySelector('[data-testid="model-form-dialog"]');
    const cancel = document.querySelector('[data-testid="model-form-cancel"]');
    if (cancel) cancel.click();
    await settle();
    return {
      addFound: true,
      opened,
      stayedOpen,
      cancelled: !document.querySelector('[data-testid="model-form-dialog"]'),
    };
  });
  rec(
    '模型编辑弹窗点击外部不关闭且显式取消仍可关闭',
    modelModalOpened && modelModalOutsideClick.addFound && modelModalOutsideClick.opened
      && modelModalOutsideClick.stayedOpen && modelModalOutsideClick.cancelled,
    JSON.stringify(modelModalOutsideClick),
  );


  // 手机先向尚未在桌面打开的后台 session 发消息：hydration 必须先把磁盘 messages
  // 重建成 chatItems；否则桌面随后切入时只剩这条手机消息，历史和产物卡都像“丢了”。
  await page.evaluate(async () => {
    const handlers = window.__TAURI_EVENT_HANDLERS__['chat:user_message'] || [];
    for (const handler of handlers) {
      await handler({
        id: 'event-mobile-admission',
        payload: {
          session_id: 's1',
          content: '手机补充消息',
          operation: 'append',
          base_transcript_revision: 'ui-smoke-baseline',
        },
      });
    }
  });

  // ② 工具商店关键连接器卡
  await page.evaluate(() => document.querySelector('[data-nav="toolstore"]')?.click());
  await sleep(1500);
  const connectors = await page.evaluate(() => {
    const text = document.body.innerText;
    return { obsidian: text.includes('Obsidian'), dingtalk: text.includes('钉钉') };
  });
  rec('② 工具商店渲染 Obsidian 与钉钉卡', connectors.obsidian && connectors.dingtalk, JSON.stringify(connectors));

  // ③ 聊天流产物卡 品/悟 召唤按钮
  await clickText(page, '第三季度财报分析');
  await sleep(2200);
  const hit = await page.evaluate(() => [...document.querySelectorAll('button')]
    .map(b => ({ t: b.getAttribute('title') || '', x: (b.textContent || '').trim() }))
    .filter(o => o.t.includes('查错') || o.t.includes('发散') || /品|悟/.test(o.x)).length);
  const restored = await page.evaluate(() => {
    const text = document.body.innerText;
    const artifactPaths = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems
      .filter(item => item.type === 'artifact_card')
      .map(item => item.path);
    const restoredShellCards = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.filter(item =>
      item.type === 'tool' && item.name === 'exec_shell' && item.args && item.args.command === 'history-shell');
    return {
      history: text.includes('整理纪要'),
      mobile: text.includes('手机补充消息'),
      mcpArtifact: artifactPaths.some(path => String(path).includes('季度报告.pptx')),
      shellFakeArtifact: artifactPaths.some(path => String(path).includes('validator-fake.html')),
      shellHistoryCount: restoredShellCards.length,
      shellHistoryTaskId: restoredShellCards[0] && restoredShellCards[0].taskId,
      shellHistoryOutput: restoredShellCards[0] && restoredShellCards[0].output,
    };
  });
  rec('③ 后台session恢复时仅 MCP producer 结果生成产物卡、Shell 历史卡不重复',
    hit >= 2 && restored.history && restored.mobile && restored.mcpArtifact && !restored.shellFakeArtifact &&
    restored.shellHistoryCount === 1 && restored.shellHistoryTaskId === 'task-history-done' &&
    restored.shellHistoryOutput === 'history output',
    JSON.stringify({ hit, ...restored }));

  const multiKb = await page.evaluate(async () => {
    const wait = ms => new Promise(resolve => { setTimeout(resolve, ms); });
    document.querySelector('[data-testid="kb-mount-trigger"]')?.click();
    await wait(100);
    const row = name => [...document.querySelectorAll('[data-testid="kb-mount-row"]')]
      .find(node => (node.textContent || '').includes(name));
    row('项目资料')?.querySelector('[data-testid="kb-mount-toggle"]')?.click();
    await wait(100);
    row('团队规范')?.querySelector('[data-testid="kb-mount-toggle"]')?.click();
    await wait(100);
    row('项目资料')?.querySelector('[data-testid="kb-mount-toggle"]')?.click();
    await wait(100);
    row('团队规范')?.querySelector('[data-testid="kb-mount-remove"]')?.click();
    await wait(100);
    const knowledge = window.TauriBridge.state.get('knowledge');
    return {
      mountedCollections: knowledge.mountedCollections,
      mountedCollection: knowledge.mountedCollection,
      menuText: document.body.innerText,
      commands: window.__TAURI_INVOKES__
        .filter(call => /^session_(?:add|set|remove)_mounted_collection/.test(call.cmd))
        .map(call => ({ cmd: call.cmd, args: call.args })),
    };
  });
  rec('③a-1 多知识库可追加、单独停用和移除且不覆盖其他挂载项',
    multiKb.commands.length === 4 &&
    multiKb.commands[0].cmd === 'session_add_mounted_collection' &&
    multiKb.commands[1].cmd === 'session_add_mounted_collection' &&
    multiKb.commands[2].cmd === 'session_set_mounted_collection_enabled' &&
    multiKb.commands[3].cmd === 'session_remove_mounted_collection' &&
    multiKb.mountedCollections.length === 1 &&
    multiKb.mountedCollections[0].collectionId === 7 &&
    multiKb.mountedCollections[0].enabled === false &&
    multiKb.mountedCollection === null &&
    multiKb.menuText.includes('项目资料') && multiKb.menuText.includes('已停用'),
    JSON.stringify(multiKb));
  const kbRuntimeGate = await page.evaluate(async () => {
    const wait = ms => new Promise(resolve => { setTimeout(resolve, ms); });
    window.__KB_MODEL_STATUS__ = { installed: true, ready: false, loading: true };
    const trigger = document.querySelector('[data-testid="kb-mount-trigger"]');
    // 上一个场景结束时菜单仍展开：先关闭，再打开以刷新运行时状态。
    trigger?.click();
    await wait(50);
    trigger?.click();
    await wait(100);
    const row = [...document.querySelectorAll('[data-testid="kb-mount-row"]')]
      .find(node => (node.textContent || '').includes('团队规范'));
    const toggle = row?.querySelector('[data-testid="kb-mount-toggle"]');
    const before = window.__TAURI_INVOKES__.filter(call => call.cmd === 'session_add_mounted_collection').length;
    toggle?.click();
    await wait(50);
    const after = window.__TAURI_INVOKES__.filter(call => call.cmd === 'session_add_mounted_collection').length;
    return {
      disabled: Boolean(toggle && toggle.disabled),
      blockedCopy: document.body.innerText.includes('Embedding 模型正在加载或加载失败'),
      mountCallsUnchanged: before === after,
    };
  });
  rec('③a-2 模型文件已安装但运行时未就绪时不允许挂载',
    kbRuntimeGate.disabled && kbRuntimeGate.blockedCopy && kbRuntimeGate.mountCallsUnchanged,
    JSON.stringify(kbRuntimeGate));
  const kbRepairFlow = await page.evaluate(async () => {
    const wait = ms => new Promise(resolve => { setTimeout(resolve, ms); });
    window.__KB_MODEL_STATUS__ = {
      installed: true,
      ready: false,
      loading: false,
      failed: true,
      error: 'mock embedding load failed',
    };
    await window.TauriBridge.knowledge.downloadKbModel(false).catch(() => {});
    document.querySelector('[data-nav="knowledge"]')?.click();
    // 知识库视图为懒加载 chunk:等待加载失败文案出现(chunk 就绪 + 渲染完成)而非固定延时。
    for (let i = 0; i < 100 && !document.body.innerText.includes('Embedding 模型加载失败'); i++) await wait(50);
    await wait(100);
    const failedVisible = document.body.innerText.includes('Embedding 模型加载失败');
    const repairButton = [...document.querySelectorAll('button')]
      .find(button => (button.textContent || '').includes('重新下载并修复'));
    repairButton?.click();
    await wait(250);
    const calls = [...window.__KB_MODEL_DOWNLOAD_ARGS__];
    return {
      failedVisible,
      repairFound: Boolean(repairButton),
      repairRequested: calls.some(args => args && args.repair === true),
      recovered: document.body.innerText.includes('AI 知识库'),
    };
  });
  rec('③a-3 模型加载失败时可重新下载、验证并恢复知识库',
    kbRepairFlow.failedVisible && kbRepairFlow.repairFound && kbRepairFlow.repairRequested && kbRepairFlow.recovered,
    JSON.stringify(kbRepairFlow));
  await clickText(page, '第三季度财报分析');
  await sleep(300);
  const assistantCopy = await page.evaluate(async () => {
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async text => { window.__ASSISTANT_COPY_TEXT__ = text; } },
    });
    const action = [...document.querySelectorAll('[data-testid="assistant-message-actions"]')]
      .find(node => node.closest('[data-conversation-turn]')?.innerText.includes('已生成会议纪要'));
    const button = action?.querySelector('[data-testid="assistant-message-copy"]');
    if (!button) return { found: false };
    const turn = action.closest('[data-conversation-turn]');
    const footer = action.closest('[data-testid="assistant-message-footer"]');
    const footerChildren = [...(footer?.children || [])];
    button.click();
    await new Promise(resolve => { setTimeout(resolve, 50); });
    return {
      found: true,
      copied: window.__ASSISTANT_COPY_TEXT__ || '',
      renderedCard: turn?.innerText.includes("Reviewer's Agent") && turn?.innerText.includes("It's a highlighted JSON card"),
      renderedQuestion: turn?.innerText.includes('继续执行？') && turn?.innerText.includes('继续') && turn?.innerText.includes('取消'),
      hiddenPayloadAbsent: !turn?.innerText.includes('hidden-prompt') && !turn?.innerText.includes('"question"'),
      feedback: button.textContent.trim(),
      title: button.getAttribute('title') || '',
      singleAction: turn?.querySelectorAll('[data-testid="assistant-message-actions"]').length === 1,
      sharedFooter: Boolean(footer),
      footerChildCount: footerChildren.length,
      sameRow: footerChildren.length > 1 && footerChildren.every((node) => {
        const firstRect = footerChildren[0].getBoundingClientRect();
        const rect = node.getBoundingClientRect();
        return Math.abs((rect.top + rect.height / 2) - (firstRect.top + firstRect.height / 2)) < 2;
      }),
    };
  });
  rec('③a 每条完成态助手回复提供一键复制并显示成功反馈',
    assistantCopy.found && assistantCopy.copied.includes('已生成会议纪要。') &&
    assistantCopy.copied.includes("Reviewer's Agent\n\nIt's a highlighted JSON card") &&
    assistantCopy.copied.includes('继续执行？\n\n1. 继续\n2. 取消') &&
    assistantCopy.renderedCard && assistantCopy.renderedQuestion && assistantCopy.hiddenPayloadAbsent &&
    assistantCopy.feedback === '已复制' && assistantCopy.title === '已复制' &&
    assistantCopy.singleAction && assistantCopy.sharedFooter && assistantCopy.sameRow,
    JSON.stringify(assistantCopy));

  const assistantExportShare = await page.evaluate(async () => {
    const action = [...document.querySelectorAll('[data-testid="assistant-message-actions"]')]
      .find(node => node.closest('[data-conversation-turn]')?.innerText.includes('已生成会议纪要'));
    const exportButton = action?.querySelector('[data-testid="assistant-message-export"]');
    const shareButton = action?.querySelector('[data-testid="assistant-message-share"]');
    if (!exportButton || !shareButton) return { found: false };

    exportButton.click();
    await new Promise(resolve => { setTimeout(resolve, 30); });
    const exportMenu = document.querySelector('[data-testid="assistant-message-export-menu"]');
    const markdownOption = exportMenu?.querySelector('[data-testid="assistant-export-md"]');
    const htmlOption = exportMenu?.querySelector('[data-testid="assistant-export-html"]');
    const markdownDefault = (markdownOption?.querySelectorAll('svg').length || 0) === 2;
    const exportAriaLinked = exportButton.getAttribute('aria-controls') === exportMenu?.id &&
      exportMenu?.getAttribute('aria-labelledby') === exportButton.id &&
      exportButton.getAttribute('aria-haspopup') === 'menu' &&
      exportButton.getAttribute('aria-expanded') === 'true';
    const exportInitialFocus = document.activeElement === markdownOption;
    exportMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    const exportArrowDown = document.activeElement === htmlOption;
    exportMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    const exportArrowWrap = document.activeElement === markdownOption;
    exportMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
    const exportArrowUpWrap = document.activeElement === htmlOption;
    exportMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true }));
    const exportHome = document.activeElement === markdownOption;
    exportMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true }));
    const exportEnd = document.activeElement === htmlOption;
    exportMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await new Promise(resolve => { setTimeout(resolve, 30); });
    const exportEscapeRestored = !document.querySelector('[data-testid="assistant-message-export-menu"]') &&
      document.activeElement === exportButton && exportButton.getAttribute('aria-expanded') === 'false';

    exportButton.click();
    await new Promise(resolve => { setTimeout(resolve, 30); });
    document.querySelector('[data-testid="assistant-export-html"]')?.click();
    await new Promise(resolve => { setTimeout(resolve, 30); });
    const exportInvoke = [...window.__TAURI_INVOKES__]
      .reverse()
      .find(call => call.cmd === 'export_assistant_response');
    const exportSelectionRestored = document.activeElement === exportButton;

    shareButton.click();
    await new Promise(resolve => { setTimeout(resolve, 30); });
    let shareMenu = document.querySelector('[data-testid="assistant-message-share-menu"]');
    const targets = ['wechat', 'wecom', 'feishu', 'dingtalk', 'qq'];
    const allTargets = targets.every(target => shareMenu?.querySelector(`[data-testid="assistant-share-${target}"]`));
    const systemShare = shareMenu?.querySelector('[data-testid="assistant-share-system"]');
    const qqShare = shareMenu?.querySelector('[data-testid="assistant-share-qq"]');
    const shareAriaLinked = shareButton.getAttribute('aria-controls') === shareMenu?.id &&
      shareMenu?.getAttribute('aria-labelledby') === shareButton.id &&
      shareButton.getAttribute('aria-expanded') === 'true';
    const shareInitialFocus = document.activeElement === systemShare;
    const shareStructure = shareMenu?.querySelector('[role="separator"]') &&
      shareMenu?.querySelector('[role="group"][aria-labelledby]') &&
      [...shareMenu.querySelectorAll('[role="menuitem"]')].every(item => item.getAttribute('aria-label'));
    shareMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true }));
    const shareEnd = document.activeElement === qqShare;
    shareMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    const shareArrowWrap = document.activeElement === systemShare;
    shareMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
    const shareArrowUpWrap = document.activeElement === qqShare;
    shareMenu?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
    await new Promise(resolve => { setTimeout(resolve, 30); });
    const tabClosedWithoutRestore = !document.querySelector('[data-testid="assistant-message-share-menu"]') &&
      document.activeElement !== shareButton;

    shareButton.click();
    await new Promise(resolve => { setTimeout(resolve, 30); });
    shareMenu = document.querySelector('[data-testid="assistant-message-share-menu"]');
    shareMenu?.querySelector('[data-testid="assistant-share-feishu"]')?.click();
    await new Promise(resolve => { setTimeout(resolve, 30); });
    const shareInvoke = [...window.__TAURI_INVOKES__]
      .reverse()
      .find(call => call.cmd === 'open_assistant_share_target');
    return {
      found: true,
      exportMenu: Boolean(exportMenu),
      markdownDefault,
      exportAriaLinked,
      exportInitialFocus,
      exportArrowDown,
      exportArrowWrap,
      exportArrowUpWrap,
      exportHome,
      exportEnd,
      exportEscapeRestored,
      exportSelectionRestored,
      exportFormat: exportInvoke?.args?.format || '',
      exportName: exportInvoke?.args?.defaultName || '',
      htmlStandalone: exportInvoke?.args?.content?.startsWith('<!doctype html>') || false,
      htmlSafe: !/<script>/i.test(exportInvoke?.args?.content || ''),
      shareMenu: Boolean(shareMenu),
      allTargets,
      shareAriaLinked,
      shareInitialFocus,
      shareStructure: Boolean(shareStructure),
      shareEnd,
      shareArrowWrap,
      shareArrowUpWrap,
      tabClosedWithoutRestore,
      shareSelectionRestored: document.activeElement === shareButton,
      shareTarget: shareInvoke?.args?.target || '',
      shareFeedback: action.innerText,
    };
  });
  rec('③a-4 回复可默认导出 Markdown、选择 HTML，并复制后打开常见通信应用',
    assistantExportShare.found && assistantExportShare.exportMenu && assistantExportShare.markdownDefault &&
    assistantExportShare.exportAriaLinked && assistantExportShare.exportInitialFocus &&
    assistantExportShare.exportArrowDown && assistantExportShare.exportArrowWrap &&
    assistantExportShare.exportArrowUpWrap && assistantExportShare.exportHome && assistantExportShare.exportEnd &&
    assistantExportShare.exportEscapeRestored && assistantExportShare.exportSelectionRestored &&
    assistantExportShare.exportFormat === 'html' && assistantExportShare.exportName.endsWith('.html') &&
    assistantExportShare.htmlStandalone && assistantExportShare.htmlSafe && assistantExportShare.shareMenu &&
    assistantExportShare.allTargets && assistantExportShare.shareAriaLinked &&
    assistantExportShare.shareInitialFocus && assistantExportShare.shareStructure &&
    assistantExportShare.shareEnd && assistantExportShare.shareArrowWrap && assistantExportShare.shareArrowUpWrap &&
    assistantExportShare.tabClosedWithoutRestore && assistantExportShare.shareSelectionRestored &&
    assistantExportShare.shareTarget === 'feishu' &&
    assistantExportShare.shareFeedback.includes('请粘贴发送'),
    JSON.stringify(assistantExportShare));

  // 会话输入框是页面条件渲染的：跳工具商店会卸载 ChatView，返回同一 session
  // 必须恢复未发送内容，不得因组件重建清空。
  const composerDraft = '这是尚未发送的 session 草稿';
  const draftInputFound = await page.evaluate((value) => {
    const textarea = document.querySelector('[data-testid="chat-composer-input"]');
    if (!textarea) return false;
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
    setter.call(textarea, value);
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  }, composerDraft);
  await sleep(100);
  const draftEntered = await page.evaluate((value) =>
    document.querySelector('[data-testid="chat-composer-input"]')?.value === value, composerDraft);
  await page.evaluate(() => document.querySelector('[data-nav="toolstore"]')?.click());
  await sleep(700);
  const draftViewChanged = await page.evaluate(() =>
    document.querySelector('[data-testid="app-root"]')?.getAttribute('data-current-view') === 'toolStore');
  await clickText(page, '第三季度财报分析');
  await sleep(900);
  const restoredDraft = await page.evaluate(() =>
    document.querySelector('[data-testid="chat-composer-input"]')?.value || '');
  await clickText(page, '新对话');
  await sleep(300);
  const newSessionDraft = await page.evaluate(() =>
    document.querySelector('[data-testid="chat-composer-input"]')?.value || '');
  await clickText(page, '第三季度财报分析');
  await sleep(900);
  const restoredSessionDraft = await page.evaluate(() =>
    document.querySelector('[data-testid="chat-composer-input"]')?.value || '');
  rec('③e session 未发送草稿跨页面恢复',
    draftInputFound && draftEntered && draftViewChanged && restoredDraft === composerDraft &&
    newSessionDraft === '' && restoredSessionDraft === composerDraft,
    JSON.stringify({ draftInputFound, draftEntered, draftViewChanged, restoredDraft, newSessionDraft, restoredSessionDraft }));

  // 尚未物化的新对话没有 session buffer。后台已有 session 收到事件时，
  // 临时切换工作集再恢复，仍必须保住当前输入框草稿。
  await clickText(page, '新对话');
  await sleep(300);
  const pendingDraft = '后台事件期间也不能丢失的新对话草稿';
  const pendingDraftResult = await page.evaluate(async (value) => {
    const textarea = document.querySelector('[data-testid="chat-composer-input"]');
    if (!textarea) return { inputFound: false };
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
    setter.call(textarea, value);
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
    for (const handler of (window.__TAURI_EVENT_HANDLERS__['chat:usage'] || [])) {
      await handler({
        event: 'chat:usage',
        payload: { session_id: 's1', input_tokens: 42 },
      });
    }
    return {
      inputFound: true,
      activeSessionId: window.TauriBridge.state.getMany(['sessions']).activeSessionId,
      bridgeDraft: window.TauriBridge.chat.getComposerDraft(),
      visibleDraft: textarea.value,
    };
  }, pendingDraft);
  rec('③f 新对话草稿不被后台 session 事件清空',
    pendingDraftResult.inputFound &&
    pendingDraftResult.activeSessionId === null &&
    pendingDraftResult.bridgeDraft === pendingDraft &&
    pendingDraftResult.visibleDraft === pendingDraft,
    JSON.stringify(pendingDraftResult));
  await page.evaluate(() => {
    const textarea = document.querySelector('[data-testid="chat-composer-input"]');
    if (!textarea) return;
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
    setter.call(textarea, '');
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await clickText(page, '第三季度财报分析');
  await sleep(900);

  // 实时事件也必须使用同一 producer 判定：validator 的 shell JSON 不能进产物面板，
  // 真 MCP producer 返回路径仍要被跟踪。
  await page.evaluate(async () => {
    async function emit(name, payload) {
      const handlers = window.__TAURI_EVENT_HANDLERS__[name] || [];
      for (const handler of handlers) await handler({ payload });
    }
    await emit('chat:tool_start', { session_id:'s1', id:'live-shell', name:'exec_shell', args:{ command:'validator --json' } });
    await emit('chat:tool_delta', { session_id:'s1', id:'live-shell', stream:'stdout', content:'downloaded 42%\n' + Array.from({ length: 80 }, (_, i) => 'progress line ' + i).join('\n') + '\nlive progress tail' });
  });
  await sleep(200);
  const liveShell = await page.evaluate(() => {
    const item = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(item => item.toolId === 'live-shell');
    return {
      running: item && item.state === 'running',
      output: item && item.output,
      visible: document.body.innerText.includes('downloaded 42%'),
    };
  });
  rec('live exec_shell output is visible before tool_end', liveShell.running && liveShell.output.includes('downloaded 42%') && liveShell.visible, JSON.stringify(liveShell));
  await page.evaluate(async () => {
    async function emit(name, payload) {
      const handlers = window.__TAURI_EVENT_HANDLERS__[name] || [];
      for (const handler of handlers) await handler({ payload });
    }
    await emit('chat:tool_start', { session_id:'s1', id:'live-shell-wait', name:'exec_shell_wait', args:{ task_id:'shell-task-1', wait:true } });
    await emit('chat:tool_delta', { session_id:'s1', id:'live-shell-wait', stream:'stdout', content:'tick 42\n' });
  });
  await sleep(100);
  const liveShellWait = await page.evaluate(() => {
    const item = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(item => item.toolId === 'live-shell-wait');
    return {
      running: item && item.state === 'running',
      output: item && item.output,
      visible: document.body.innerText.includes('tick 42'),
    };
  });
  rec('live exec_shell_wait output is visible before tool_end', liveShellWait.running && liveShellWait.output.includes('tick 42') && liveShellWait.visible, JSON.stringify(liveShellWait));
  await page.evaluate(async () => {
    async function emit(name, payload) {
      const handlers = window.__TAURI_EVENT_HANDLERS__[name] || [];
      for (const handler of handlers) await handler({ payload });
    }
    await emit('chat:tool_start', { session_id:'s1', id:'split-terminal', name:'exec_shell', args:{ command:'split terminal frames' } });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal', stream:'stdout', content:'line one\r' });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal', stream:'stdout', content:'\nDownloading 10%\r' });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal', stream:'stdout', content:'Downloading \u001b[3' });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal', stream:'stdout', content:'2m90%\u001b[0' });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal', stream:'stdout', content:'m' });
  });
  await sleep(100);
  const splitTerminal = await page.evaluate(() => {
    const item = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(item => item.toolId === 'split-terminal');
    return item && item.output;
  });
  rec('terminal parser preserves CRLF and ANSI state across live chunks',
    splitTerminal === 'line one\nDownloading 90%' && !splitTerminal.includes('\u001b') && !splitTerminal.includes('10%'),
    JSON.stringify(splitTerminal));
  await page.evaluate(async () => {
    async function emit(name, payload) {
      const handlers = window.__TAURI_EVENT_HANDLERS__[name] || [];
      for (const handler of handlers) await handler({ payload });
    }
    await emit('chat:tool_start', { session_id:'s1', id:'split-terminal-stderr', name:'exec_shell', args:{ command:'split stderr style' } });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal-stderr', stream:'stderr', content:'\u001b[3' });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal-stderr', stream:'stderr', content:'1m错误\u001b[0' });
    await emit('chat:tool_delta', { session_id:'s1', id:'split-terminal-stderr', stream:'stderr', content:'m' });
  });
  const splitTerminalStderr = await page.evaluate(() => {
    const item = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(item => item.toolId === 'split-terminal-stderr');
    return item && item.output;
  });
  rec('terminal parser preserves stderr ANSI state across live chunks',
    splitTerminalStderr === '[STDERR] 错误' && !splitTerminalStderr.includes('\u001b'),
    JSON.stringify(splitTerminalStderr));
  await page.evaluate(async () => {
    async function emit(name, payload) {
      const handlers = window.__TAURI_EVENT_HANDLERS__[name] || [];
      for (const handler of handlers) await handler({ payload });
    }
    await emit('chat:tool_start', { session_id:'s1', id:'background-shell', name:'exec_shell', args:{ command:'winget install WPS' } });
    await emit('chat:tool_delta', { session_id:'s1', id:'background-shell', stream:'stdout', content:'\u001b[32mDownloading 10%\u001b[0m\rDownloading 90%' });
    await emit('chat:tool_end', {
      session_id:'s1', id:'background-shell', success:true, output:'Command started in background',
      metadata:{ backgrounded:true, status:'Running', task_id:'shell-bg-1' }
    });
    await emit('chat:done', { session_id:'s1', status:'Completed' });
  });
  await sleep(150);
  const backgroundShell = await page.evaluate(() => {
    const item = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(item => item.toolId === 'background-shell');
    const button = document.querySelector('[data-testid="cancel-shell-task"][data-shell-task-id="shell-bg-1"]');
    if (button) button.click();
    return {
      running: item && item.state === 'running' && item.background === true,
      taskId: item && item.taskId,
      output: item && item.output,
      button: !!button,
    };
  });
  await sleep(50);
  const backgroundCancelInvoke = await page.evaluate(() => window.__TAURI_INVOKES__.some(entry =>
    entry.cmd === 'cancel_shell_task' && entry.args.sessionId === 's1' && entry.args.taskId === 'shell-bg-1'));
  rec('background shell survives chat:done, collapses terminal progress, and cancels by task id',
    backgroundShell.running && backgroundShell.taskId === 'shell-bg-1' &&
      backgroundShell.output.includes('Downloading 90%') && !backgroundShell.output.includes('10%') &&
      backgroundShell.button && backgroundCancelInvoke,
    JSON.stringify({ backgroundShell, backgroundCancelInvoke }));
  await page.evaluate(async () => {
    const handlers = window.__TAURI_EVENT_HANDLERS__['chat:shell_task_status'] || [];
    for (const handler of handlers) await handler({ payload: {
      session_id:'s1', tool_id:'background-shell', task_id:'shell-bg-1', status:'Killed', exit_code:null,
      stdout_tail:'Downloading 90%\nDownloaded final tail',
      stderr_tail:'installer warning from final stderr'
    }});
  });
  const backgroundKilled = await page.evaluate(() => {
    const item = window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(item => item.toolId === 'background-shell');
    return {
      terminal: item && item.state === 'failed' && item.shellStatus === 'Killed' && item.background === false,
      output: item && item.output,
    };
  });
  rec('background shell terminal event reconciles final stdout and stderr tails',
    backgroundKilled.terminal &&
      backgroundKilled.output === 'Downloading 90%\nDownloaded final tail\n[STDERR] installer warning from final stderr',
    JSON.stringify(backgroundKilled));
  await page.evaluate(async () => {
    async function emit(name, payload) {
      const handlers = window.__TAURI_EVENT_HANDLERS__[name] || [];
      for (const handler of handlers) await handler({ payload });
    }
    await emit('chat:tool_end', { session_id:'s1', id:'live-shell', success:true, output:'{"ok":true,"path":"live-validator-fake.html"}' });
    await emit('chat:tool_end', { session_id:'s1', id:'live-shell-wait', success:true, output:'tick 42\ntick 100\n' });
    await emit('chat:tool_start', { session_id:'s1', id:'live-mcp', name:'mcp_gongwen_make_gongwen', args:{} });
    await emit('chat:tool_end', { session_id:'s1', id:'live-mcp', success:true, output:'{"path":"live-report.docx"}' });
  });
  const liveArtifacts = await page.evaluate(() => window.TauriBridge.state.getMany(['chat', 'vllm']).artifacts.map(item => item.path));
  rec('③b 实时 tool_end 不跟踪 shell path、保留 MCP 产物', liveArtifacts.includes('live-report.docx') && !liveArtifacts.includes('live-validator-fake.html'), JSON.stringify(liveArtifacts));

  // ④ 后端 pending 事件必须直达 React 候选卡；三个决策按钮必须调用各自命令。
  async function emitMemoryCandidate(id, text) {
    await page.evaluate(async ({ id, text }) => {
      const handlers = window.__TAURI_EVENT_HANDLERS__['chat:memory_write'] || [];
      for (const handler of handlers) {
        await handler({ payload: { session_id: 's1', events: [{ action: 'pending', kind: 'preference', id, text }] } });
      }
    }, { id, text });
    await sleep(250);
  }
  async function clickMemoryAction(id, testId) {
    return page.evaluate(({ id, testId }) => {
      const card = document.querySelector(`[data-testid="memory-candidate-card"][data-memory-id="${id}"]`);
      const button = card && card.querySelector(`[data-testid="${testId}"]`);
      if (!button) return false;
      button.click();
      return true;
    }, { id, testId });
  }
  await emitMemoryCandidate('mem-confirm', '回答默认先给结论');
  const candidateVisible = await page.evaluate(() => {
    const card = document.querySelector('[data-testid="memory-candidate-card"][data-memory-id="mem-confirm"]');
    return !!card && card.textContent.includes('记忆候选') && card.textContent.includes('回答默认先给结论');
  });
  const confirmClicked = await clickMemoryAction('mem-confirm', 'memory-candidate-confirm');
  await emitMemoryCandidate('mem-ignore', '回答尽量简洁');
  const ignoreClicked = await clickMemoryAction('mem-ignore', 'memory-candidate-ignore');
  await emitMemoryCandidate('mem-never', '不要使用过多术语');
  const neverClicked = await clickMemoryAction('mem-never', 'memory-candidate-never');
  await sleep(350);
  const memoryCommands = await page.evaluate(() => window.__TAURI_INVOKES__
    .filter(call => ['confirm_pending_memory', 'ignore_pending_memory', 'never_pending_memory'].includes(call.cmd))
    .map(call => `${call.cmd}:${call.args.id}`));
  rec('④ 记忆候选卡渲染+三个决策动作贯通', candidateVisible && confirmClicked && ignoreClicked && neverClicked &&
    memoryCommands.includes('confirm_pending_memory:mem-confirm') &&
    memoryCommands.includes('ignore_pending_memory:mem-ignore') &&
    memoryCommands.includes('never_pending_memory:mem-never'), JSON.stringify(memoryCommands));

  // ShellManager 快照轮询：按 task_id 更新同一卡片、明确标注 tail 省略、取消直达 kill，
  // 终态展示退出码且不依赖 chat:done。
  await page.evaluate(async () => {
    window.__SHELL_JOBS__=[{
      id:'task-live-1',job_id:'1',command:'long-running-test',cwd:'C:/tmp',status:'Running',
      exit_code:null,elapsed_ms:500,stdout_tail:'...tick 1\r\ntick 2\r\nprogress 10%\rprogress 80%',stderr_tail:'',
      stdout_len:4096,stderr_len:0,stdin_available:true,stale:false,linked_task_id:null,
    }];
    const handlers=window.__TAURI_EVENT_HANDLERS__['chat:tool_start']||[];
    for(const handler of handlers) await handler({payload:{session_id:'s1',id:'shell-realtime',name:'exec_shell',args:{command:'long-running-test'}}});
  });
  await sleep(700);
  const shellRunning = await page.evaluate(() => {
    const item=window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(it=>it.taskId==='task-live-1');
    return item && {state:item.state,taskId:item.taskId,output:item.output};
  });
  await page.evaluate(() => window.TauriBridge.chat.cancelShellTask('s1','task-live-1'));
  await sleep(700);
  const shellCancelled = await page.evaluate(() => {
    const item=window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems.find(it=>it.taskId==='task-live-1');
    return {item:item&&{state:item.state,exitCode:item.exitCode,output:item.output},args:window.__CANCEL_SHELL_ARGS__};
  });
  rec('③c Shell 实时 tail、省略标记、task_id 取消与退出码',
    shellRunning && shellRunning.state==='running' && shellRunning.output.includes('输出已省略') &&
    shellRunning.output.includes('tick 1') && shellRunning.output.includes('tick 2') &&
    shellRunning.output.includes('progress 80%') && !shellRunning.output.includes('progress 10%') &&
    shellCancelled.item && shellCancelled.item.state==='failed' && shellCancelled.item.exitCode===130 && shellCancelled.item.output.includes('退出码: 130') &&
    shellCancelled.args && shellCancelled.args.sessionId==='s1' && shellCancelled.args.taskId==='task-live-1',
    JSON.stringify({shellRunning,shellCancelled}));

  // 相同命令不能靠 command 字符串猜 task_id；先用 task-id 合成卡承接，
  // tool_end 暴露真实 id 后再与对应工具卡合并。首次看到已结束的 detached job 也不能丢。
  await page.evaluate(async () => {
    window.__SHELL_JOBS__=[
      {id:'task-dup-a',job_id:'2',command:'same-command',cwd:'C:/tmp',status:'Running',exit_code:null,elapsed_ms:100,stdout_tail:'A',stderr_tail:'',stdout_len:1,stderr_len:0,stdin_available:true,stale:false,linked_task_id:null},
      {id:'task-dup-b',job_id:'3',command:'same-command',cwd:'C:/tmp',status:'Running',exit_code:null,elapsed_ms:100,stdout_tail:'B',stderr_tail:'',stdout_len:1,stderr_len:0,stdin_available:true,stale:false,linked_task_id:null},
      {id:'task-detached-done',job_id:'4',command:'fast-detached',cwd:'C:/tmp',status:'Completed',exit_code:0,elapsed_ms:20,stdout_tail:'done fast',stderr_tail:'',stdout_len:9,stderr_len:0,stdin_available:false,stale:false,linked_task_id:null},
    ];
    const starts=window.__TAURI_EVENT_HANDLERS__['chat:tool_start']||[];
    for(const handler of starts) {
      await handler({payload:{session_id:'s1',id:'dup-tool-a',name:'exec_shell',args:{command:'same-command'}}});
      await handler({payload:{session_id:'s1',id:'dup-tool-b',name:'exec_shell',args:{command:'same-command'}}});
    }
  });
  await sleep(700);
  const ambiguousBeforeEnd = await page.evaluate(() => {
    const items=window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems;
    return ['dup-tool-a','dup-tool-b'].map(id => {
      const item=items.find(it=>it.toolId===id); return item && item.taskId;
    });
  });
  await page.evaluate(async () => {
    const ends=window.__TAURI_EVENT_HANDLERS__['chat:tool_end']||[];
    for(const handler of ends) {
      await handler({payload:{session_id:'s1',id:'dup-tool-a',success:true,output:'running in background',metadata:{task_id:'task-dup-a',status:'Running'}}});
      await handler({payload:{session_id:'s1',id:'dup-tool-b',success:true,output:'running in background',metadata:{task_id:'task-dup-b',status:'Running'}}});
    }
  });
  await sleep(500);
  const shellIdentity = await page.evaluate(() => {
    const items=window.TauriBridge.state.getMany(['chat', 'vllm']).chatItems;
    const a=items.filter(it=>it.taskId==='task-dup-a');
    const b=items.filter(it=>it.taskId==='task-dup-b');
    const done=items.find(it=>it.taskId==='task-detached-done');
    return {a:a.map(it=>it.toolId),b:b.map(it=>it.toolId),done:done&&{state:done.state,output:done.output}};
  });
  rec('③d Shell 同命令 task_id 不错配、已结束 detached job 不丢',
    ambiguousBeforeEnd.every(value=>value==null) &&
    shellIdentity.a.length===1 && shellIdentity.a[0]==='dup-tool-a' &&
    shellIdentity.b.length===1 && shellIdentity.b[0]==='dup-tool-b' &&
    shellIdentity.done && shellIdentity.done.state==='done' && shellIdentity.done.output.includes('done fast'),
    JSON.stringify({ambiguousBeforeEnd,shellIdentity}));

  const unchangedPollNotifications = await page.evaluate(async () => {
    window.__PAUSE_BACKEND_STATUS_POLL__=true;
    let count=0;
    const unsubscribe=window.TauriBridge.state.subscribe('chat', () => { count+=1; });
    await new Promise(resolve=> { setTimeout(resolve,650); });
    unsubscribe();
    window.__PAUSE_BACKEND_STATUS_POLL__=false;
    return count;
  });
  rec('③d-2 Shell 快照未变化时不做全量状态广播', unchangedPollNotifications===0, String(unchangedPollNotifications));

  await page.evaluate(() => {
    window.__CANCEL_SHELL_ERROR__=true;
    const button=[...document.querySelectorAll('button')].find(node=>
      node.textContent.trim()==='取消' && node.parentElement && node.parentElement.textContent.includes('same-command'));
    if(button) button.click();
  });
  await sleep(400);
  const cancelFailureState = await page.evaluate(() => {
    const button=[...document.querySelectorAll('button')].find(node=>
      node.textContent.trim()==='取消' && node.parentElement && node.parentElement.textContent.includes('same-command'));
    return {visible:document.body.innerText.includes('取消失败: kill failed'),retryable:!!button&&!button.disabled};
  });
  rec('③e Shell 取消失败有卡片提示且不产生永久取消态',
    cancelFailureState.visible && cancelFailureState.retryable, JSON.stringify(cancelFailureState));
  await page.evaluate(() => { window.__CANCEL_SHELL_ERROR__=false; });

  // ⑤ 品悟检阅 modal 本地化渲染:threading t 不报错 + 裁决标签/trace 出现(i18n 回归)
  await page.evaluate(() => window.TauriBridge.interaction.summonPinvou('/home/x/会议纪要.md'));
  await sleep(900);
  const modal = await page.evaluate(() => {
    const txt = document.body.innerText;
    return { trace: txt.includes('有几点确认'), adopt: txt.includes('采纳建议'), skip: txt.includes('跳过'), persona: txt.includes('旅行规划') };
  });
  rec('⑤ 品悟检阅卡本地化渲染(t 线程通)', modal.trace && modal.adopt && modal.skip, JSON.stringify(modal));
  const reviewTransfer = await checkReviewTransferModal(page);
  rec('⑤a Review transfer modal preserves controls and mode on retry', reviewTransfer.pass, reviewTransfer.error);

  // ⑥ composer 模式 chip:渲染 + 默认 YOLO + 下拉两项 + 点 Plan 真切到 Plan(防 setPlanModeNext 草稿态静默 return 回归)
  const chip = await page.evaluate(() => {
    // title 前缀匹配:compact 下 chip 收成图标(无可见文字),且 title 现含当前模式名 → 用 title 判模式
    const b = document.querySelector('[title^="切换工作模式"]');
    if (!b) return { found: false };
    const label = (b.getAttribute('title') || '').trim();
    b.click();
    return { found: true, label };
  });
  await sleep(300);
  const chipMenu = await page.evaluate(() => {
    const txt = document.body.innerText;
    return {
      yoloDesc: txt.includes('直接动手执行'),
      // Round-13 review: the label claimed tri-state + ask-toggle coverage
      // without asserting them — pin the Auto menu entry and the ask-toggle
      // row (rendered while the menu is open, activeMode !== 'plan').
      autoDesc: txt.includes('逐项询问确认'),
      planDesc: txt.includes('先出方案'),
      askToggle: !!document.querySelector('[data-testid="ask-on-guardrail-toggle"]'),
    };
  });
  await clickText(page, 'Plan');
  await sleep(700);
  const afterLabel = await page.evaluate(() => {
    const b = document.querySelector('[title^="切换工作模式"]');
    return b ? (b.getAttribute('title') || '').trim() : '';
  });
  rec('⑥ chip 渲染+三态下拉+ask开关+点Plan切到Plan', chip.found && /YOLO/.test(chip.label || '') && chipMenu.yoloDesc && chipMenu.autoDesc && chipMenu.planDesc && chipMenu.askToggle && /Plan/.test(afterLabel), JSON.stringify({ ...chip, ...chipMenu, afterLabel }));

  // Switching the permission mode affects subsequent turns only. The active
  // streaming turn must not be cancelled, and later deltas must remain visible.
  const modeSwitchInvokeStart = await page.evaluate(async () => {
    const handlers = window.__TAURI_EVENT_HANDLERS__['chat:turn_started'] || [];
    for (const handler of handlers) await handler({ payload: { session_id: 's1' } });
    return window.__TAURI_INVOKES__.length;
  });
  await page.evaluate(() => {
    document.querySelector('[title^="切换工作模式"]')?.click();
  });
  await sleep(150);
  await clickText(page, 'YOLO');
  await sleep(300);
  // Round-7 P2: the one-time Yolo gate is entry-scoped, so this unbound
  // session gets the confirmation card; click through it — the scenario
  // asserts the switch itself keeps the active stream running.
  await page.evaluate(() => {
    document.querySelector('[data-testid="native-yolo-confirm-ok"]')?.click();
  });
  await sleep(300);
  const modeSwitchDuringStream = await page.evaluate(async (invokeStart) => {
    const deltaHandlers = window.__TAURI_EVENT_HANDLERS__['chat:delta'] || [];
    for (const handler of deltaHandlers) {
      await handler({ payload: { session_id: 's1', text: 'mode-switch-stream-continued' } });
    }
    const recent = window.__TAURI_INVOKES__.slice(invokeStart);
    return {
      exitedPlan: recent.some(entry => entry.cmd === 'exit_plan_to_yolo' && entry.args.sessionId === 's1'),
      cancelled: recent.some(entry => entry.cmd === 'cancel_generation' && entry.args.sessionId === 's1'),
      busy: window.TauriBridge.state.get('chat').busy,
      continued: window.TauriBridge.state.get('chat').chatItems.some(item =>
        item && item.type === 'assistant' && String(item.text || '').includes('mode-switch-stream-continued')),
    };
  }, modeSwitchInvokeStart);
  rec('switching Plan to YOLO keeps the active response streaming',
    modeSwitchDuringStream.exitedPlan && !modeSwitchDuringStream.cancelled &&
      modeSwitchDuringStream.busy && modeSwitchDuringStream.continued,
    JSON.stringify(modeSwitchDuringStream));
  await page.evaluate(async () => {
    const handlers = window.__TAURI_EVENT_HANDLERS__['chat:done'] || [];
    for (const handler of handlers) {
      await handler({ payload: { session_id: 's1', status: 'Completed' } });
    }
  });

  // A background preview may be throttled, but the first published snapshot
  // after activating it must already contain the latest rendered content.
  const backgroundPreviewActivation = await page.evaluate(async () => {
    const bridge = window.TauriBridge;
    const emit = (name, payload) => {
      for (const handler of window.__TAURI_EVENT_HANDLERS__[name] || []) {
        handler({ payload: { session_id: 's1', ...payload } });
      }
    };
    await bridge.sessions.switchToSession('s-browser-b');
    emit('chat:turn_started', { status: 'Running' });
    emit('chat:delta', { text: 'background-switch-marker' });
    emit('chat:delta', { text: ' **latest**' });
    const observed = [];
    const unsubscribe = bridge.state.subscribe('chat', () => {
      const snapshot = bridge.state.getMany(['chat', 'sessions']);
      if (snapshot.activeSessionId !== 's1') return;
      const item = snapshot.chatItems.find(candidate => String(candidate.text || '').includes('background-switch-marker'));
      if (item) observed.push({ text: item.text, html: item.html });
    });
    try { await bridge.sessions.switchToSession('s1'); }
    finally { unsubscribe(); }
    emit('chat:done', { status: 'Completed' });
    return { first: observed[0], notifications: observed.length };
  });
  await page.evaluate(() => window.__uiWait__(() => document.body.innerText.includes('background-switch-marker'), 2000));
  const backgroundPreviewVisible = await page.evaluate(() => document.body.innerText.includes('background-switch-marker'));
  rec('background activation publishes the latest preview before the first subscriber snapshot',
    backgroundPreviewVisible &&
      backgroundPreviewActivation.first?.text === 'background-switch-marker **latest**' &&
      backgroundPreviewActivation.first?.html?.includes('<strong>latest</strong>'),
    JSON.stringify({ ...backgroundPreviewActivation, visible: backgroundPreviewVisible }));

  // ⑤b 收纳成功 toast 的「前往查看」必须直达对话管理页并展开「已收纳」面板，且按钮不折行。
  await expand(page); await sleep(200);
  const archiveMenuOpened = await page.evaluate(() => {
    const label = [...document.querySelectorAll('span')]
      .find(node => (node.textContent || '').trim() === '第三季度财报分析' && node.getBoundingClientRect().left < 330);
    // 在标题 button 上派发 contextmenu,事件冒泡到行容器打开右键菜单。
    const row = label && label.closest('button');
    if (!row) return false;
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(new MouseEvent('contextmenu', {
      bubbles: true,
      cancelable: true,
      clientX: rect.left + Math.min(rect.width - 12, 180),
      clientY: rect.top + rect.height / 2,
    }));
    return true;
  });
  await page.evaluate(() => window.__uiWait__(() =>
    [...document.querySelectorAll('span,div,button,a')]
      .some(node => (node.textContent || '').trim() === '收纳')));
  await clickText(page, '收纳');
  await page.evaluate(() => window.__uiWait__(() =>
    [...document.querySelectorAll('span,div,button,a')]
      .some(node => (node.textContent || '').trim() === '确认收纳')));
  await clickText(page, '确认收纳');
  await page.evaluate(() => window.__uiWait__(() =>
    [...document.querySelectorAll('button')]
      .some(node => (node.textContent || '').trim() === '前往查看')));
  const archiveToastBefore = await page.evaluate(() => {
    const button = [...document.querySelectorAll('button')].find(node => (node.textContent || '').trim() === '前往查看');
    const rect = button && button.getBoundingClientRect();
    return {
      opened: !!button,
      noWrap: !!rect && rect.width >= 74 && rect.height <= 34,
      text: document.body.innerText.includes('已收纳到【对话管理-已收纳】'),
    };
  });
  await clickText(page, '前往查看');
  await page.evaluate(() => window.__uiWait__(() =>
    document.querySelector('[data-testid="app-root"]')?.dataset.currentView === 'search'
      && document.body.innerText.includes('第三季度财报分析')));
  const archiveToastGoto = await page.evaluate(() => ({
    currentView: document.querySelector('[data-testid="app-root"]')?.getAttribute('data-current-view'),
    archivedTabVisible: document.body.innerText.includes('已收纳'),
    archivedVisible: document.body.innerText.includes('第三季度财报分析'),
    noSettingsError: !document.body.innerText.includes('设置页加载失败'),
  }));
  rec('⑤b 收纳 toast 前往查看直达对话管理-已收纳且按钮不折行',
    archiveMenuOpened && archiveToastBefore.opened && archiveToastBefore.noWrap && archiveToastBefore.text &&
    archiveToastGoto.currentView === 'search' && archiveToastGoto.archivedTabVisible && archiveToastGoto.archivedVisible && archiveToastGoto.noSettingsError,
    JSON.stringify({ archiveMenuOpened, archiveToastBefore, archiveToastGoto }));

  // ⑩c Keyboard operability of the sidebar resize handle (WAI-ARIA Window
  // Splitter): focusable, arrow-key stepping, Home/End land on the clamped
  // bounds, aria-valuenow tracks the width, persistence matches the pointer path.
  await page.setViewport({ width: 1440, height: 1000, deviceScaleFactor: 1 });
  await sleep(250);
  const sidebarWidthOf = () => page.evaluate(() => {
    const sidebar = document.querySelector('[data-testid="app-sidebar"]');
    return sidebar ? Math.round(sidebar.getBoundingClientRect().width) : -1;
  });
  const pressHandle = (key, shift = false) => page.evaluate((k, withShift) => {
    const handle = document.querySelector('[data-testid="sidebar-resize-handle"]');
    if (!handle) throw new Error('sidebar-resize-handle not found');
    handle.dispatchEvent(new KeyboardEvent('keydown', {
      key: k, bubbles: true, cancelable: true, shiftKey: withShift,
    }));
  }, key, shift);
  const handleState = await page.evaluate(() => {
    const handle = document.querySelector('[data-testid="sidebar-resize-handle"]');
    if (!handle) return null;
    return {
      focusable: handle.tabIndex === 0,
      role: handle.tagName === 'HR' ? 'separator(hr)' : handle.getAttribute('role'),
      ariaValueNow: Number(handle.getAttribute('aria-valuenow')),
      ariaValueMin: Number(handle.getAttribute('aria-valuemin')),
      ariaValueMax: Number(handle.getAttribute('aria-valuemax')),
      hasAriaLabel: handle.hasAttribute('aria-label'),
      ariaControls: handle.getAttribute('aria-controls'),
      controlsExist: !!document.getElementById(handle.getAttribute('aria-controls') || ''),
    };
  });
  const initialWidth = await sidebarWidthOf();
  const ariaWidth = () => page.evaluate(() => {
    const handle = document.querySelector('[data-testid="sidebar-resize-handle"]');
    return handle ? Number(handle.getAttribute('aria-valuenow')) : -1;
  });
  await pressHandle('ArrowRight');
  await sleep(60);
  const afterGrow = await ariaWidth();
  await pressHandle('ArrowLeft', true);
  await sleep(60);
  const afterShrink = await ariaWidth();
  await pressHandle('Home');
  await sleep(60);
  const atMin = await ariaWidth();
  await pressHandle('ArrowLeft');
  await sleep(60);
  const clampedBelow = await ariaWidth();
  await pressHandle('End');
  await sleep(60);
  const atMax = await ariaWidth();
  await pressHandle('ArrowRight');
  await sleep(60);
  const clampedAbove = await ariaWidth();
  const persistedAtMax = await page.evaluate(() => window.localStorage.getItem('pinvou_sidebar_width'));
  const ariaAtMax = await ariaWidth();
  // After the CSS transition (300ms) settles, the real layout width must equal
  // the aria state — keyboard and pointer paths share the same width source.
  await sleep(450);
  const settledWidth = await sidebarWidthOf();
  rec('⑩c sidebar splitter keyboard resize (arrows/Home/End + boundary clamping + persistence)',
    !!handleState
      && handleState.focusable
      && handleState.role === 'separator(hr)'
      && handleState.ariaValueMin === 220 && handleState.ariaValueMax === 480
      && handleState.hasAriaLabel
      && handleState.ariaControls === 'app-sidebar' && handleState.controlsExist
      && initialWidth === 280
      && afterGrow === initialWidth + 24
      // 304 - 96 = 208 is below the floor; one Shift+Left bottoms out and clamps to 220 (same path as Home).
      && afterShrink === 220
      && atMin === 220 && clampedBelow === 220
      && atMax === 480 && clampedAbove === 480
      && persistedAtMax === '480'
      && ariaAtMax === 480
      && settledWidth === 480,
    JSON.stringify({ handleState, initialWidth, afterGrow, afterShrink, atMin, clampedBelow, atMax, clampedAbove, persistedAtMax, ariaAtMax, settledWidth }));

  // ⑩d Pointer operability of the same handle. ⑩c only drives KeyboardEvent
  // dispatch, which works even when the handle is a 6×0 sliver: Tailwind
  // preflight pins <hr> to height:0 and absolute top-0/bottom-0 cannot stretch
  // a non-auto height — exactly how pointer resize shipped broken. Assert the
  // strip is really hit-testable, then drag with trusted CDP mouse input.
  // Earlier steps leave view/modal state behind (search view, guidance
  // dialogs); pointer gestures unlike dispatched KeyboardEvents actually
  // hit-test, so normalize to the plain draft view first. The structural nav
  // selector beats exact-text matching: it cannot be shadowed by a future
  // same-text node elsewhere in the DOM. Assert the view actually flipped so
  // the precondition is self-verifying instead of resting on fixed sleeps.
  await page.keyboard.press('Escape');
  await sleep(150);
  await page.keyboard.press('Escape');
  await sleep(150);
  await page.click('[data-testid="sidebar-primary-nav"] > div:first-child');
  const onDraftView = await page.evaluate(() => window.__uiWait__(
    () => document.querySelector('[data-testid="app-root"]')?.getAttribute('data-current-view') === 'chat',
    3000,
  ));
  await sleep(400);
  const handleGeometry = await page.evaluate(() => {
    const handle = document.querySelector('[data-testid="sidebar-resize-handle"]');
    if (!handle) return null;
    const rect = handle.getBoundingClientRect();
    const center = { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
    const top = document.elementFromPoint(center.x, center.y);
    const sidebarRect = document.querySelector('[data-testid="app-sidebar"]').getBoundingClientRect();
    return {
      height: Math.round(rect.height),
      // Zero-area elements never win hit-testing: with the height bug the top
      // element at the strip's center is the sidebar list, not the handle.
      hit: top === handle,
      // The strip must ride the sidebar's right edge: a mis-anchored or
      // partially stretched handle would be hit-testable yet undraggable
      // where it matters. subpixel rounding tolerated within 1px.
      edgeAligned: Math.abs(rect.right - sidebarRect.right) <= 1,
      coverClass: top && top !== handle && typeof top.className === 'string' ? top.className.slice(0, 60) : null,
    };
  });
  const handleCenter = () => page.evaluate(() => {
    const handle = document.querySelector('[data-testid="sidebar-resize-handle"]');
    if (!handle) throw new Error('sidebar-resize-handle not found');
    const rect = handle.getBoundingClientRect();
    return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
  });
  // Re-read the center before every gesture: the strip rides the sidebar edge,
  // so coordinates captured before a resize are stale by the next drag.
  const dragHandleBy = async (dx) => {
    const center = await handleCenter();
    await page.mouse.move(center.x, center.y);
    await page.mouse.down();
    for (let step = 1; step <= 12; step++) {
      await page.mouse.move(center.x + (dx / 12) * step, center.y);
      await sleep(20);
    }
    await page.mouse.up();
    await sleep(120);
  };
  await dragHandleBy(-100);
  const pointerDragWidth = await sidebarWidthOf();
  const pointerDragPersisted = await page.evaluate(() => window.localStorage.getItem('pinvou_sidebar_width'));
  // Pin the round-2 focus regression: the canceled compatibility mousedown
  // must leave focus wherever it was — never on the strip (a focused strip
  // hijacks later arrow keys into keyboardSidebarResize).
  const focusAfterDrag = await page.evaluate(() => ({
    isHandle: document.activeElement === document.querySelector('[data-testid="sidebar-resize-handle"]'),
    active: document.activeElement && (document.activeElement.tagName + (document.activeElement.getAttribute('data-testid') ? '#' + document.activeElement.getAttribute('data-testid') : '')),
  }));
  // Pin the primary-button guard: a middle-press drag must not start a resize
  // (the window listeners never attach, so the width cannot move).
  {
    const center = await handleCenter();
    await page.mouse.move(center.x, center.y);
    await page.mouse.down({ button: 'middle' });
    for (let step = 1; step <= 12; step++) {
      await page.mouse.move(center.x - (200 / 12) * step, center.y);
      await sleep(20);
    }
    await page.mouse.up({ button: 'middle' });
    await sleep(120);
  }
  const middlePressWidth = await sidebarWidthOf();
  await dragHandleBy(-2000);
  const pointerClampWidth = await sidebarWidthOf();
  const pointerClampPersisted = await page.evaluate(() => window.localStorage.getItem('pinvou_sidebar_width'));
  // Double-click reset through the real input pipeline: press(1)/release(1)
  // then press(2)/release(2) is the CDP shape of a genuine double-click.
  // Whether that synthesizes a trusted native dblclick is transport- and
  // build-dependent, not a version cliff — observed firing on one reviewer's
  // Chrome 154 and not firing on local Chrome 153 nor on Chrome for Testing
  // 155 in CI — so a dispatched-event fallback keeps the onDoubleClick wiring
  // covered on every runner. Either path exercises the same
  // resetSidebarWidth handler; the check guards that wiring, not the
  // pointerdown preventDefault (the spec forbids the cancel from suppressing
  // click/dblclick, and that held in every probe above).
  let dblclickResetWidth = await (async () => {
    const center = await handleCenter();
    await page.mouse.click(center.x, center.y);
    await page.mouse.click(center.x, center.y, { clickCount: 2 });
    // Wait for the width to actually reach the reset target rather than for
    // "stability": right after the React commit and before the transition's
    // first frame, consecutive samples both read the old width and would
    // falsely count as settled.
    await page.evaluate(() => window.__uiWait__(
      () => Math.round(document.querySelector('[data-testid="app-sidebar"]').getBoundingClientRect().width) === 280,
      1200,
    ));
    return sidebarWidthOf();
  })();
  // True only when the native input path both dispatched a dblclick AND the
  // app handled it — i.e. "native double click worked end to end".
  const dblclickViaNative = dblclickResetWidth === 280;
  if (!dblclickViaNative) {
    await page.evaluate(() => {
      const handle = document.querySelector('[data-testid="sidebar-resize-handle"]');
      if (!handle) throw new Error('sidebar-resize-handle not found');
      handle.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
    });
    await page.evaluate(() => window.__uiWait__(
      () => Math.round(document.querySelector('[data-testid="app-sidebar"]').getBoundingClientRect().width) === 280,
      1500,
    ));
    dblclickResetWidth = await sidebarWidthOf();
  }
  const dblclickResetPersisted = await page.evaluate(() => window.localStorage.getItem('pinvou_sidebar_width'));
  rec('⑩d sidebar splitter pointer drag (hit-test + drag + clamp + dblclick reset + persistence)',
    !!handleGeometry
      // >100 rather than >0: a degenerate partial-height strip (e.g. 2px) is
      // technically hit-testable at its center yet still broken as a grip.
      && handleGeometry.height > 100
      && handleGeometry.hit
      && handleGeometry.edgeAligned
      && onDraftView
      && pointerDragWidth === 480 - 100
      && pointerDragPersisted === '380'
      && !focusAfterDrag.isHandle
      && middlePressWidth === 480 - 100
      && pointerClampWidth === 220
      && pointerClampPersisted === '220'
      && dblclickResetWidth === 280
      && dblclickResetPersisted === '280',
    JSON.stringify({ handleGeometry, onDraftView, pointerDragWidth, pointerDragPersisted, focusAfterDrag, middlePressWidth, pointerClampWidth, pointerClampPersisted, dblclickViaNative, dblclickResetWidth, dblclickResetPersisted }));

  if (errs.length) console.log('⚠️ PAGEERRORS:', errs.slice(0, 3).join(' | '));
  await browser.close();

  const failed = results.filter(r => !r.pass).length;
  console.log(failed ? `\n❌ ${failed}/${results.length} FAILED` : `\n✅ ALL ${results.length} PASS`);
  process.exit(failed ? 1 : 0);
// eslint-disable-next-line unicorn/prefer-top-level-await -- existing async main() structure of the smoke script
})().catch(e => { console.error('FATAL', e.message); process.exit(1); });

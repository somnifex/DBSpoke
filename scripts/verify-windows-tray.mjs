// 仅用于内嵌前端的 Windows 调试版。工作区、模拟 Run 项、WebView2 数据均按轮次隔离。
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdtempSync, readFileSync, writeFileSync, unlinkSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const {chromium} = createRequire(import.meta.url)(process.env.DBSPOKE_TEST_PLAYWRIGHT || 'playwright');
const program = resolve('target/debug/dbspoke.exe');
assert.equal(process.platform,'win32');
const binary = readFileSync(program);
for (const marker of ['DBSPOKE_TEST_WORKSPACE_DIR','startup.disabled','startup.run','/assets/index-']) {
  assert(binary.includes(Buffer.from(marker)), '请先构建支持隔离启动项的调试版');
}
const rounds = Number(process.env.DBSPOKE_TEST_TRAY_ROUNDS ?? '1');
assert(Number.isSafeInteger(rounds) && rounds >= 1 && rounds <= 30, '多窗口复验轮数须为 1 至 30');
const root = mkdtempSync(resolve('target/tray-'));
const workspace = join(root,'work');
const run = join(workspace,'startup.run');
const disabled = join(workspace,'startup.disabled');
console.log(root);
const children = new Set();
let index = 0;
function launch(automatic = false) {
  const webview = join(root,`webview-${++index}`);
  const app = spawn(program, automatic ? ['--autostart'] : [], {windowsHide:true,stdio:'inherit',env:{
    ...process.env, DBSPOKE_TEST_WORKSPACE_DIR:workspace, WEBVIEW2_USER_DATA_FOLDER:webview,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS:'--remote-debugging-address=127.0.0.1 --remote-debugging-port=0',
  }});
  children.add(app);
  app.once('exit',()=>children.delete(app));
  return {app,webview};
}
async function wait(fn, label) {
  const until = Date.now()+15000;
  do { const result = await fn(); if (result) return result; await delay(100); } while (Date.now()<until);
  throw Error('超时：'+label);
}
async function exited({app}) {
  if (app.exitCode === null) await once(app,'exit',{signal:AbortSignal.timeout(10000)});
  assert.equal(app.exitCode,0);
}
async function connect({app,webview}) {
  const file = join(webview,'EBWebView','DevToolsActivePort');
  await wait(()=>{assert.equal(app.exitCode,null);return existsSync(file);},'WebView2');
  const [port,endpoint] = readFileSync(file,'utf8').trim().split(/\r?\n/);
  assert(/^\d+$/.test(port) && /^\/devtools\/browser\/[a-f0-9-]+$/i.test(endpoint));
  const browser = await chromium.connectOverCDP(`ws://127.0.0.1:${port}${endpoint}`);
  const page = await wait(()=>browser.contexts().flatMap(c=>c.pages()).find(p=>p.url().includes('tauri.localhost')), '主窗口');
  page.setDefaultTimeout(8000);
  await page.locator('[aria-label="设置"]').first().waitFor({state:'attached'});
  return page;
}
// 只向本次启动进程的主窗口、tray-icon 0.27 的回调窗口发送本机 UI 消息。
function native({app},action) {
  assert(children.has(app) && app.exitCode===null);
  return execFileSync('python',['-I','-c',String.raw`
import sys,time,win32gui as g,win32con as c,win32process as p,ctypes
pid=int(sys.argv[1]); action=sys.argv[2]
def windows():
    own=[]
    def add(h,_):
        if p.GetWindowThreadProcessId(h)[1]==pid: own.append(h)
    g.EnumWindows(add,None)
    return own
main=next(h for h in windows() if g.GetClassName(h)=='Tauri Window' and g.GetWindowText(h)=='DBSpoke')
if action=='state': print('hidden' if not g.IsWindowVisible(main) else 'minimized' if g.IsIconic(main) else 'visible')
elif action=='close': g.PostMessage(main,c.WM_CLOSE,0,0)
elif action=='post-minimize': g.PostMessage(main,c.WM_SYSCOMMAND,c.SC_MINIMIZE,0)
elif action=='minimize':
    # 只投递一次，等窗口过程返回，区分系统未最小化和应用未转入托盘。
    g.SendMessageTimeout(main,c.WM_SYSCOMMAND,c.SC_MINIMIZE,0,c.SMTO_ABORTIFHUNG,4000)
    print('hidden' if not g.IsWindowVisible(main) else 'minimized' if g.IsIconic(main) else 'visible')
else:
    tray=next(h for h in windows() if g.GetClassName(h)=='tray_icon_app')
    if action=='restore': g.PostMessage(tray,6002,0,c.WM_LBUTTONUP)
    else:
        g.PostMessage(tray,6002,0,c.WM_RBUTTONUP)
        for i in range(60):
            popup=next((h for h in windows() if g.GetClassName(h)=='#32768'),None)
            if popup: break
            time.sleep(.05)
        assert popup,'未弹出托盘菜单'
        menu=g.SendMessage(popup,0x1e1,0,0) # MN_GETHMENU
        try:
            for i in range(g.GetMenuItemCount(menu)):
                buf=ctypes.create_unicode_buffer(128)
                ctypes.windll.user32.GetMenuStringW(ctypes.c_void_p(menu),i,buf,128,c.MF_BYPOSITION)
                if buf.value.startswith(action):
                    command=g.GetMenuItemID(menu,i);break
            else: raise AssertionError(action)
        finally: g.PostMessage(tray,c.WM_CANCELMODE,0,0)
        g.PostMessage(tray,c.WM_COMMAND,command,0)
`,String(app.pid),action],{encoding:'utf8',timeout:7500,windowsHide:true}).trim();
}
const state = (child,name) => wait(()=>native(child,'state')===name,name);
try {
  const first=launch();
  const page=await connect(first);
  const setting=key=>page.locator('#pref-'+key);
  const settings=async()=>{await page.locator('[aria-label="设置"]').first().click();await setting('autoStart').waitFor();};
  const done=async()=>{await page.locator('.settings .dialog-footer .primary').click();};
  await settings();
  assert.equal(await setting('closeBehavior').inputValue(),'exit');
  assert(await setting('silentAutoStart').isDisabled());
  await page.screenshot({path:join(root,'settings.png')});
  await page.emulateMedia({colorScheme:'dark'});
  await page.screenshot({path:join(root,'settings-dark.png')});
  await page.emulateMedia({colorScheme:'light'});
  await setting('autoStart').click();
  await wait(()=>setting('autoStart').isChecked(),'系统状态回读');
  await wait(()=>existsSync(run),'模拟启动项');
  assert.equal(readFileSync(run,'utf8').toLowerCase(),`"${program}" --autostart`.toLowerCase());
  await setting('silentAutoStart').check();
  await setting('closeBehavior').selectOption('ask');
  await setting('minimizeToTray').check();
  await setting('alwaysShowTrayIcon').check();
  await done();
  writeFileSync(disabled,''); await settings();
  await page.getByText(/Windows 已禁用/).waitFor();
  assert(await setting('autoStart').isDisabled() && !await setting('autoStart').isChecked());
  await done(); unlinkSync(disabled);
  console.log('PASS 默认、注册、静默设置、系统禁用状态');
  native(first,'close'); await page.locator('#close-title').waitFor();
  assert.equal(await page.evaluate(()=>document.activeElement.textContent),'取消');
  await page.keyboard.press('Escape'); await page.locator('#close-title').waitFor({state:'detached'});
  native(first,'close'); await page.locator('.confirm-action input').check();
  await page.locator('.confirm-action [value=tray]').click(); await state(first,'hidden');
  await exited(launch(true)); assert.equal(native(first,'state'),'hidden');
  await exited(launch()); await state(first,'visible');
  console.log('PASS 关闭询问、取消和记住、自动去重、手动唤醒');
  for (let round=1; round<=rounds; round++) {
    const peer=launch(); await connect(peer); await state(peer,'visible');
    native(peer,'退出 DBSpoke'); await exited(peer);
    await state(first,'visible');
    const action = process.env.DBSPOKE_TEST_TRAY_ASYNC === '1' ? 'post-minimize' : 'minimize';
    console.log('最小化请求',round,action,native(first,action));
    try { await state(first,'hidden'); }
    catch (error) {
      console.error('最小化后',native(first,'state'),await page.locator('.workspace-notice,dialog[open]').allTextContents());
      throw error;
    }
    native(first,'restore'); await state(first,'visible');
    console.log('PASS 前台多开、退出第二窗口、最小化和托盘恢复',round);
  }
  native(first,'设置'); await setting('closeBehavior').waitFor();
  assert.equal(await setting('closeBehavior').inputValue(),'tray');
  await setting('alwaysShowTrayIcon').uncheck(); await done();
  native(first,'close'); await state(first,'hidden');
  native(first,'待确认写入'); await state(first,'visible');
  await page.locator('.mc-content h2').filter({hasText:'审批'}).first().waitFor();
  native(first,'close'); await state(first,'hidden');
  native(first,'MCP HTTP'); await state(first,'visible');
  await page.locator('.mcp-switch[aria-checked=false]').click();
  await page.locator('.mcp-switch[aria-checked=true]').waitFor();
  const endpoint = await page.locator('[aria-label="接入接口"]').inputValue();
  assert.match(endpoint,/^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
  async function listening() {
    try { return (await fetch(endpoint,{method:'POST',redirect:'error',signal:AbortSignal.timeout(1500)})).status === 401; }
    catch {return false;}
  }
  native(first,'close'); await state(first,'hidden');
  assert(await listening(), '窗口隐藏后本机服务没有保持鉴权');
  native(first,'退出 DBSpoke'); await exited(first);
  assert(!await listening());
  console.log('PASS 最小化、托盘单击、设置、审批、后台 HTTP 鉴权、完全退出');
  const login=launch(true); await connect(login); await state(login,'hidden');
  assert(await listening(), '静默启动没有恢复已开启的服务');
  native(login,'退出 DBSpoke'); await exited(login);
  const manual=launch(); const visible=await connect(manual); await state(manual,'visible');
  native(manual,'close'); await visible.locator('.confirm-action').waitFor();
  await visible.locator('.confirm-action button.danger').click(); await state(manual,'hidden');
  native(manual,'退出 DBSpoke'); await exited(manual);
  console.log('PASS 静默登录、手动启动、首次后台提示');
} finally {
  for (const app of children) if (app.exitCode===null) app.kill();
}

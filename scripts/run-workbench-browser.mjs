import { build } from 'esbuild';
import { execFileSync, spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync, copyFileSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { pathToFileURL } from 'node:url';

const browser = process.env.DBSPOKE_TEST_BROWSER || ({
  win32: 'C:/Program Files/Google/Chrome/Application/chrome.exe',
  darwin: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
})[process.platform] || 'chromium';
const temp = realpathSync(tmpdir());
const dir = mkdtempSync(join(temp, 'dbspoke-workbench-'));
const screenshots = process.env.DBSPOKE_LAYOUT_SCREENSHOTS === '1' ? resolve(process.env.DBSPOKE_LAYOUT_DIR || 'target/layout') : undefined;
if (screenshots) mkdirSync(screenshots, {recursive:true});
const failures = [];
const layoutStages = {
  'message-layout': ['pending', 'detail', 'fields'],
  'category-layout': ['search-error', 'vector', 'redis-empty', 'redis-error', 'redis-read', 'redis-list'],
};
// 使用单独的临时浏览器配置。真实帧模式只提供本轮构建的固定页面和资源。
async function runRealtime(size, query='', scale=1) {
  const files = new Map(['test.html','test.js','test.css','dbspoke.svg','dbspoke-dark.svg','dbspoke-full.svg']
    .map(name => ['/'+name,readFileSync(join(dir,name))]));
  const types = {html:'text/html',js:'text/javascript',css:'text/css',svg:'image/svg+xml'};
  const server = createServer((request,response) => {
    const path = request.url.split('?')[0];
    if (path === '/result' && request.method === 'POST') {
      let body = '';
      request.setEncoding('utf8').on('data', chunk => { if (body.length < 2000) body += chunk; });
      request.on('end', () => { response.end(); server.emit('finished',body); });
    } else if (files.has(path)) {
      response.writeHead(200,{'Content-Type':types[path.split('.').at(-1)]+'; charset=utf-8'});
      response.end(files.get(path));
    } else response.writeHead(404).end();
  });
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  const processDone = once(server,'finished', {signal:AbortSignal.timeout(40000)});
  const child = spawn(browser,['--headless','--no-first-run','--no-default-browser-check', '--window-size='+size,
    ...(new URLSearchParams(query).get('stage') === 'sql-catalog' ? ['--enable-precise-memory-info', '--js-flags=--expose-gc'] : []),
    '--force-device-scale-factor='+scale,'--user-data-dir='+join(dir,'realtime-'+size+'-'+scale),`http://127.0.0.1:${server.address().port}/test.html?realtime${query}`],
  {windowsHide:true,stdio:'ignore'});
  const exited = once(child,'exit');
  try {
    const [result] = await Promise.race([processDone,exited.then(() => ['浏览器提前退出'])]);
    console.log(result);
    if (!result.startsWith('PASS ')) failures.push(`${size} ${result}`);
  } finally {
    server.close(); server.closeAllConnections();
    if (child.exitCode === null) child.kill();
    await exited;
  }
}
function run(page, size, screenshot, scale = 1) {
  const flags = ['--headless', '--no-first-run', '--no-default-browser-check', '--user-data-dir=' + join(dir, 'profile'),
    '--window-size=' + size, '--virtual-time-budget=15000', '--force-device-scale-factor=' + scale,
    '--enable-precise-memory-info', '--js-flags=--expose-gc'];
  const options = {windowsHide:true, encoding:'utf8', timeout:60000, maxBuffer: 4 * 1024 * 1024, stdio:['ignore','pipe','pipe']};
  const html = execFileSync(browser, [...flags, '--dump-dom', pathToFileURL(page).href], options);
  const result = html.match(/<output id="result">([^<]*)<\/output>/)?.[1];
  if (!result?.startsWith('PASS ')) failures.push(`${size} ${result || '未取得工作台测试结果'}`);
  console.log(result);
  if (screenshot && screenshots) execFileSync(browser, [...flags, '--screenshot=' + join(screenshots, screenshot + '.png'), pathToFileURL(page).href], options);
}
try {
  const page = join(dir, 'test.html');
  for (const asset of ['dbspoke.svg','dbspoke-dark.svg','dbspoke-full.svg']) copyFileSync(join('public',asset), join(dir,asset));
  const entries = process.env.DBSPOKE_WORKSPACE_LAYOUT_ONLY === '1' || process.env.DBSPOKE_AGENT_LAYOUT_ONLY === '1' ? []
    : [['workbench-browser', ['1100,780']], ['app-browser', ['740,480', '1280,820']],
      ['message-layout', ['740,480','1280,820']], ['category-layout', ['740,480','1280,820']]];
  writeFileSync(page, '<!doctype html><meta charset="utf-8"><style>output#result{display:none}</style><link rel="stylesheet" href="test.css"><output id="result">PENDING</output><div id="root"></div><script src="test.js"></script>');
  const only = process.env.DBSPOKE_WORKBENCH_ENTRY;
  if (only && !entries.some(([entry]) => entry === only)) throw Error('未找到工作台场景：' + only);
  for (const [entry, sizes] of entries) {
    if (only && entry !== only) continue;
    await build({
      entryPoints: [`scripts/${entry}.jsx`], outfile: join(dir, 'test.js'),
      bundle: true, jsx: 'automatic', define: { 'process.env.NODE_ENV': '"production"' },
    });
    for (const size of sizes) {
      if (!layoutStages[entry]) {
        run(page,size);
        if (entry === 'app-browser' && process.env.DBSPOKE_REALTIME === '1') await runRealtime(size);
        continue;
      }
      const [w,h] = size.split(',').map(Number);
      const frame = join(dir,'frame.html');
      for (const theme of ['light','dark']) for (const stage of layoutStages[entry]) {
        writeFileSync(frame, `<!doctype html><meta charset="utf-8"><style>output{display:none}body{margin:0;overflow:hidden}iframe{border:0}</style>
          <output id="result">PENDING</output><script>onmessage=e=>{if(e.source===frames[0])document.querySelector('output').textContent=e.data}</script>
          <iframe width="${w}" height="${h}" src="test.html?w=${w}&h=${h}&theme=${theme}&stage=${stage}"></iframe>`);
        const prefix = entry === 'message-layout' ? 'rocket' : 'category';
        run(frame, size, `${prefix}-${w}-${theme}-${stage}`);
      }
    }
  }
  if (process.env.DBSPOKE_AGENT_LAYOUT === '1') {
    await build({entryPoints:['scripts/agent-browser.jsx'],outfile:join(dir,'test.js'),bundle:true,jsx:'automatic',define:{'process.env.NODE_ENV':'"production"'}});
    for(const [size,n,theme,scale] of [['740,480',500,'light',1.25],['1280,820',1000,'dark',2],['740,480',1000,'dark',1.5],['1280,820',500,'light',1]]){
      await runRealtime(size,`&count=${n}&theme=${theme}`,scale);
    }
  }
  if (process.env.DBSPOKE_WORKSPACE_LAYOUT === '1') {
    await build({entryPoints:['scripts/workspace-layout.jsx'],outfile:join(dir,'test.js'),
      bundle:true,jsx:'automatic',define:{'process.env.NODE_ENV':'"production"'}});
    const large = process.env.DBSPOKE_WORKSPACE_4K === '1';
    const allStages = ['sql','settings','connection','agent','agent-key','agent-drafts','agent-groups','agent-access','agent-preview','agent-write','agent-write-scope','welcome','sources','export','quick'];
    allStages.push('agent-directory-retry','sql-catalog','sql-session');
    if (process.env.DBSPOKE_WORKSPACE_LIMITS === '1') allStages.push('agent-limits','agent-audit');
    const selectedStages = process.env.DBSPOKE_WORKSPACE_STAGES?.split(',').map(stage => stage.trim()).filter(Boolean);
    const unknownStages = selectedStages?.filter(stage => !allStages.includes(stage));
    if (unknownStages?.length) throw new Error('未知的工作台测试阶段 ' + unknownStages.join(', '));
    const stages = selectedStages?.length ? allStages.filter(stage => selectedStages.includes(stage)) : allStages;
    for (const [w,h] of large ? [[3840,2160]] : [[740,480],[1280,820]]) {
      const frame = join(dir,'frame.html');
      if (process.env.DBSPOKE_WORKSPACE_LAYOUT_STRESS_ONLY !== '1') {
      for (const theme of ['light','dark']) for (const stage of stages) {
        // 目录释放与长文档恢复都依赖浏览器的实际帧调度。
        if (stage === 'sql-session' || stage === 'sql-catalog') {
          await runRealtime(w+','+h,'&stage='+stage+'&theme='+theme,w===740 ? 1.5 : 1);
          continue;
        }
        writeFileSync(frame, '<!doctype html><meta charset="utf-8"><style>output{display:none}body{margin:0;overflow:hidden}iframe{border:0}</style>'
          + '<output id="result">PENDING</output><script>onmessage=e=>{if(e.source===frames[0])document.querySelector("output").textContent=e.data}</script>'
          + '<iframe width="'+w+'" height="'+h+'" src="test.html?w='+w+'&h='+h+'&theme='+theme+'&stage='+stage+'"></iframe>');
        run(frame,w+','+h,'workspace-'+w+'-'+theme+'-'+stage,w===740 ? 1.5 : 1);
      }
      }
      if (!large && process.env.DBSPOKE_WORKSPACE_LAYOUT_SKIP_STRESS !== '1') {
      writeFileSync(frame,'<!doctype html><meta charset="utf-8"><style>output{display:none}body{margin:0;overflow:hidden}iframe{border:0}</style>'
        + '<output id="result">PENDING</output><script>onmessage=e=>{if(e.source===frames[0])document.querySelector("output").textContent=e.data}</script>'
        + '<iframe width="'+w+'" height="'+h+'" src="test.html?stage=stress"></iframe>');
      run(frame,w+','+h);
      }
    }
  }
  if (failures.length) throw new Error(failures.join('\n'));
} finally {
  if (dirname(realpathSync(dir)) === temp && realpathSync(dir) === dir) {
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  }
}

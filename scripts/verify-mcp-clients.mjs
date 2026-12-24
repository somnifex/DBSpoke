// 由 external_sqlite_clients 在临时工作区启动。标准输出只传递测试阶段，不打印配置或响应。
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, realpathSync, unlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { createInterface } from 'node:readline';

const input = createInterface({input:process.stdin})[Symbol.asyncIterator]();
const [codexPath, inspectorPath] = process.argv.slice(2);
// Windows 临时目录可能使用 8.3 短路径，Codex 返回规范化后的完整路径。
const dir = realpathSync.native(process.cwd());
const home = join(dir, 'home');
const project = join(dir, 'project');
const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
  /^(Path|SystemRoot|ComSpec|Pathext|windir|temp|tmp|tmpdir|lang)$/i.test(key)));
Object.assign(env, { HOME:home, USERPROFILE:home, CODEX_HOME:join(home,'.codex'),
  XDG_CONFIG_HOME:join(home,'.config'), XDG_DATA_HOME:join(home,'.local'),
  APPDATA:join(home,'roaming'), LOCALAPPDATA:join(home,'local'), MCP_INSPECTOR_SECRET_STORE:'memory' });
for (const path of [env.CODEX_HOME, env.APPDATA, env.LOCALAPPDATA]) mkdirSync(path, {recursive:true});
const names = [
  'cancel_write_request',
  'describe_object',
  'list_connections',
  'list_namespaces',
  'list_objects',
  'read_records',
  'write_records',
  'write_request_status',
];
let stage = '初始化';

async function checkpoint(name) {
  stage = name;
  console.log(name);
  assert.equal((await input.next()).value, 'done');
}

function connectCodex(command, args, variables, server, endpoint) {
  const key = 'mcp_servers.' + server;
  const options = endpoint ? ['-c',key+'.url='+JSON.stringify(endpoint),'-c',key+'.bearer_token_env_var="DBSPOKE_AGENT_TOKEN"']
    : ['-c', key+'.command='+JSON.stringify(command), '-c',key+'.args='+JSON.stringify(args),'-c',key+'.env_vars='+JSON.stringify(Object.keys(variables))];
  // npm 的 JS 入口直接交给当前 Node，Windows 上无需通过 cmd 启动。
  const viaNode = /\.[cm]?js$/i.test(codexPath);
  const commandArgs = [...options, 'app-server', '--stdio'];
  if (viaNode) commandArgs.unshift(codexPath);
  const child = spawn(viaNode ? process.execPath : codexPath, commandArgs,
  {cwd:project, windowsHide:true, env:{...env,...variables}, stdio:['pipe','pipe','ignore']});
  const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]();
  let id = 0;
  // 每次仅发送一个请求，忽略通知。
  async function request(method, params) {
    const timeout = setTimeout(() => child.kill(), 25000);
    try {
      child.stdin.write(JSON.stringify({id:++id,method,params})+'\n');
      while (true) {
        const line = await lines.next();
        assert.ok(!line.done);
        const reply = JSON.parse(line.value);
        if (reply.id === id) return reply;
      }
    } finally { clearTimeout(timeout); }
  }
  return {child, async start(skillPath) {
    const init = await request('initialize',{clientInfo:{name:'dbspoke-local-test',version:'1.0'},capabilities:{experimentalApi:true}});
    assert.ok(init.result);
    child.stdin.write(JSON.stringify({method:'initialized',params:{}})+'\n');
    const {result} = await request('thread/start',{cwd:project, ephemeral:true});
    const threadId = result.thread.id;
    const skills = await request('skills/list',{cwds:[project],forceReload:true});
    assert.ok(skills.result.data.flatMap(x=>x.skills).some(x =>
      x.name === 'dbspoke-read' && realpathSync.native(x.path) === realpathSync.native(skillPath)));
    const status = await request('mcpServerStatus/list',{threadId,serverName:server,detail:'toolsAndAuthOnly'});
    assert.deepEqual(Object.keys(status.result.data.find(s => s.name === server).tools).sort(), names);
    return async (tool, args, deny = false) => {
      const reply = await request('mcpServer/tool/call',{threadId,server,tool,arguments:args});
      if (deny) {
        assert.ok(reply.error || reply.result?.isError);
        assert.match(JSON.stringify(reply), endpoint ? /授权范围|授权已撤销|游标|请求编号已使用|401|Unauthorized|Auth required|authentication required/i : /授权范围|授权已撤销|游标|请求编号已使用/);
      } else return content(reply.result);
    };
  }};
}

function content(result) {
  assert.ok(result && !result.isError, JSON.stringify({isError:result?.isError, message:result?.content?.[0]?.text}));
  return result.structuredContent ?? JSON.parse(result.content[0].text);
}

async function withInspector(server, options, verify) {
  const config = join(dir,'inspector.json');
  const flags = {env, windowsHide:true, encoding:'utf8',timeout:20000};
  const setup = spawnSync(process.execPath,[inspectorPath,'private'],flags);
  assert.equal(setup.status,0);
  for (const line of setup.stdout.split(/\r?\n/)) {
    const match = /^export (MCP_INSPECTOR_DAEMON_(?:DIR|TOKEN))='([^']+)'$/.exec(line);
    if (match) env[match[1]] = match[2];
  }
  assert.ok(env.MCP_INSPECTOR_DAEMON_DIR && env.MCP_INSPECTOR_DAEMON_TOKEN);
  const run = (...args) => spawnSync(process.execPath,[inspectorPath,'--format','json','--config',config,...args],flags);
  writeFileSync(config,JSON.stringify({mcpServers:{[server]:options}}),{flag:'wx',mode:0o600});
  try {
    assert.equal(run('connect',server).status,0);
    const tools = run('tools/list','--connection',server);
    assert.ok(tools.status === 0 && names.every(name => tools.stdout.includes(name)));
    await verify((name, args, deny = false) => {
      const reply = run('tools/call','--connection',server,name,'--tool-args-json',JSON.stringify(args));
      if (deny) {
        assert.ok(!reply.error && Number.isInteger(reply.status));
        assert.match(reply.stdout + reply.stderr,options.url ? /授权范围|授权已撤销|游标|请求编号已使用|401|Unauthorized|authentication required/i : /授权范围|授权已撤销|游标|请求编号已使用/);
      } else {
        assert.equal(reply.status,0);
        const result = JSON.parse(reply.stdout);
        return content(result.result ?? result);
      }
    });
  } finally {
    const stopped = run('daemon','stop');
    unlinkSync(config);
    assert.equal(stopped.status,0);
  }
}

async function verify() {
  const {command, skill, workspace, client, token, first, second, writable, testWorkspace, xdgData, endpoint} = JSON.parse((await input.next()).value);
  const server = 'dbspoke-' + client;
  const args = testWorkspace || xdgData ? [] : [workspace,client];
  const variables = {DBSPOKE_AGENT_TOKEN:token};
  if (testWorkspace) variables.DBSPOKE_TEST_WORKSPACE_DIR = dirname(workspace);
  if (xdgData) {
    assert.equal(workspace, join(xdgData,'com.dbspoke.desktop','v1','workspace.sqlite3'));
    variables.XDG_DATA_HOME = xdgData;
  }
  const skills = join(project,'.agents','skills','dbspoke-read');
  mkdirSync(skills,{recursive:true});
  const installed = join(skills,'SKILL.md');
  copyFileSync(skill,installed);
  stage = 'Codex 工具与 Skill';
  const codex = connectCodex(command,args,variables,server,endpoint);
  try {
    const call = await codex.start(installed);
    stage = 'Inspector 工具';
    const options = endpoint ? {url:endpoint,type:'http',headers:{Authorization:'Bearer '+token}} : {command,args,env:variables};
    await withInspector(server, options, async inspector => {
      const clients = [call,inspector];
      const query = {connection:first, object:'items',fields:['id'],limit:1};
      const cursors = [];
      for (const read of clients) {
        stage = read === call ? 'Codex 结构与分页' : 'Inspector 结构与分页';
        assert.deepEqual((await read('list_connections',{})).connections.map(x=>x.id),[first]);
        assert.deepEqual((await read('list_objects',{connection:first})).objects.map(x=>x.name),['items']);
        const visibleFields = await read('describe_object',{connection:first,object:'items'});
        assert.deepEqual(visibleFields.fields.map(x=>x.name),['id']);
        const page = await read('read_records',query);
        assert.equal(page.rows[0][0].value,'1');
        assert.ok(page.nextCursor);
        const next = await read('read_records',{...query,cursor:page.nextCursor});
        assert.equal(next.rows[0][0].value,'2');
        assert.equal(next.nextCursor,null);
        await read('read_records',{...query,fields:['note']},true);
        await read('read_records',{...query,connection:second},true);
      }
      if (writable) {
        stage = 'Agent 写入初始权限';
        for (const read of clients) {
          await read('write_records',{
            requestId:crypto.randomUUID(), connection:writable, object:'items', action:'update',
            key:[{field:'id',value:{type:'integer',value:'1'}}],
            values:[{field:'note',value:{type:'text',value:'must-not-write'}}],
            expected:[{field:'note',value:{type:'text',value:'data'}}],
          },true);
        }
      }
      await checkpoint('add');
      for (const read of clients) {
        assert.deepEqual((await read('list_connections',{})).connections.map(x=>x.id).sort(),[first,second].sort());
        cursors.push((await read('read_records',{...query,connection:second})).nextCursor);
      }
      const requests = [];
      if (writable) {
        stage = 'Agent 写入等待确认';
        const desired = ['written-by-codex','written-by-inspector'];
        for (const [index,read] of clients.entries()) {
          stage = index === 0 ? 'Codex Agent 写入目标读取' : 'Inspector Agent 写入目标读取';
          const readTarget = {...query,connection:writable,fields:['id','note'],limit:10};
          const before = await read('read_records',readTarget);
          const record = before.rows.find(row => row[0].value === String(index + 1));
          assert.equal(record?.[1].value,'data');
          const request = {
            requestId:crypto.randomUUID(), connection:writable, object:'items', action:'update',
            key:[{field:'id',value:{type:'integer',value:String(index + 1)}}],
            values:[{field:'note',value:{type:'text',value:desired[index]}}],
            expected:[{field:'note',value:{type:'text',value:'data'}}],
          };
          stage = index === 0 ? 'Codex Agent 写入提交' : 'Inspector Agent 写入提交';
          const pending = await read('write_records',request);
          assert.equal(pending.state,'pending');
          assert.equal(pending.requestId,request.requestId);
          assert.equal((await read('write_request_status',{requestId:request.requestId})).state,'pending');
          const cancelRequest = {
            ...request, requestId:crypto.randomUUID(),
            key:[{field:'id',value:{type:'integer',value:String(index + 1)}}],
            values:[{field:'note',value:{type:'text',value:'must-not-write'}}],
            expected:[{field:'note',value:{type:'text',value:'data'}}],
          };
          stage = index === 0 ? 'Codex Agent 写入取消' : 'Inspector Agent 写入取消';
          const cancelPending = await read('write_records',cancelRequest);
          assert.equal(cancelPending.state,'pending');
          assert.equal((await read('cancel_write_request',{requestId:cancelRequest.requestId})).state,'canceled');
          assert.equal((await read('write_request_status',{requestId:cancelRequest.requestId})).state,'canceled');
          const afterCancel = await read('read_records',readTarget);
          const unchanged = afterCancel.rows.find(row => row[0].value === String(index + 1));
          assert.equal(unchanged?.[1].value,'data');
          requests.push(request);
        }
      }
      if (writable) {
        await checkpoint('write');
        await checkpoint('approve');
        const outcomes = [];
        const desired = ['written-by-codex','written-by-inspector'];
        for (const [index,read] of clients.entries()) {
          const receipt = await read('write_records',requests[index]);
          assert.equal(receipt.state,'succeeded');
          assert.equal(receipt.affected,1);
          assert.equal((await read('write_request_status',{requestId:requests[index].requestId})).state,'succeeded');
          const replay = await read('write_records',requests[index]);
          assert.equal(replay.state,'succeeded');
          const modifiedReplay = {...requests[index], values:[{field:'note',value:{type:'text',value:'must-not-write'}}]};
          await read('write_records',modifiedReplay,true);
          const after = await read('read_records',{...query,connection:writable,fields:['id','note'],limit:10});
          const row = after.rows.find(item => item[0].value === String(index + 1));
          assert.equal(row?.[1].value,desired[index]);
          outcomes.push(row[1].value);
        }
        assert.deepEqual(outcomes,desired);
      }
      await checkpoint('pause');
      for (const read of clients) await read('read_records',query,true);
      await checkpoint('resume');
      for (const [index,read] of clients.entries()) {
        assert.ok(cursors[index]);
        await read('read_records',{...query,connection:second,cursor:cursors[index]},true);
        assert.equal((await read('read_records',query)).rows[0][0].value,'1');
      }
      await checkpoint('revoke');
      for (const read of clients) await read('list_connections',{},true);
    });
  } finally {
    codex.child.stdin.end();
    if (codex.child.exitCode === null) codex.child.kill();
  }
}

verify().catch(error => {
  const line = error.stack?.match(/verify-mcp-clients\.mjs:(\d+)/)?.[1];
  console.error(`双客户端验证失败，${stage}，${error.name}，第 ${line} 行，${error.message?.replace(/\s+/g,' ').slice(0,300)}`);
  process.exitCode = 1;
}).finally(() => process.stdin.destroy());

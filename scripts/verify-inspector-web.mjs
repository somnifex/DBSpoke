// 仅用于独立调试工作区的合成密钥。Inspector 的目录、存储与浏览器全部临时隔离。
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createServer } from 'node:net';
import { dirname, join } from 'node:path';
import { mkdtemp, realpath, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { setTimeout as sleep } from 'node:timers/promises';

async function port() {
  const socket = createServer();
  socket.listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const { port } = socket.address();
  socket.close();
  return String(port);
}

export async function verifyInspectorWeb(chromium, entry, endpoint, token) {
  if (!/^http:\/\/127\.0\.0\.1:\d+\/mcp$/.test(endpoint) || !/^[a-f0-9]{64}$/.test(token)) throw Error('测试输入无效');
  const temp = await realpath(tmpdir());
  const dir = await mkdtemp(join(temp, 'dbspoke-inspector-'));
  const runtime = Object.fromEntries(
    Object.entries(process.env).filter(([key]) =>
      /^(Path|SystemRoot|ComSpec|Pathext|windir|temp|tmp|tmpdir|lang)$/i.test(key)
    )
  );
  const env = {
    ...runtime,
    USERPROFILE: dir,
    HOME: dir,
    APPDATA: dir,
    LOCALAPPDATA: dir,
    HOST: '127.0.0.1',
    CLIENT_PORT: await port(),
    SERVER_PORT: await port(),
    MCP_STORAGE_DIR: dir,
    MCP_INSPECTOR_SECRET_STORE: 'memory',
    MCP_INSPECTOR_PERSIST_TOKENS: 'false',
    MCP_AUTO_OPEN_ENABLED: 'false',
  };
  const runner = spawn(process.execPath, [entry, '--catalog', join(dir, 'catalog.json')], {
    cwd: dir,
    env,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'ignore'],
  });
  const exited = once(runner, 'exit');
  let browser,
    page,
    step = '启动界面';
  try {
    const url = await new Promise((resolve, reject) => {
      runner.stdout.on('data', (chunk) => {
        const found = String(chunk).match(/http:\/\/(?:127\.0\.0\.1|localhost):\d+\?[^\s]+/);
        if (found) resolve(found[0]);
      });
      runner.on('exit', reject);
      setTimeout(reject, 25000).unref();
    });
    browser = await chromium.launch({ channel: 'chrome', headless: true });
    page = await browser.newPage();
    page.setDefaultTimeout(18000);
    const button = (name) => page.getByRole('button', { name, exact: true });
    const dialog = page.getByRole('dialog');
    await page.goto(url);
    step = '添加服务器';
    await button('Add Servers').click();
    await page.getByRole('menuitem', { name: /Add manually/ }).click();
    await dialog.getByPlaceholder('my-server').fill('dbspoke');
    await dialog.getByRole('textbox', { name: 'Transport' }).click();
    await page.getByRole('option', { name: 'streamable-http', exact: true }).click();
    await dialog.getByPlaceholder('https://example.com/mcp').fill(endpoint);
    await button('Add').click();
    await dialog.waitFor({ state: 'hidden' });
    step = '填写认证信息';
    await page.getByText('Streamable HTTP', { exact: true }).first().waitFor();
    await button('Settings').last().click();
    await button('Expand all').click();
    await button('+ Add Header').click();
    await dialog.getByPlaceholder('Key', { exact: true }).fill('Authorization');
    await dialog.getByPlaceholder('Value', { exact: true }).fill('Bearer ' + token);
    await page.keyboard.press('Tab');
    await sleep(800);
    if ((await dialog.getByPlaceholder('Key', { exact: true }).inputValue()) !== 'Authorization') throw Error();
    if ((await dialog.getByPlaceholder('Value', { exact: true }).inputValue()) !== 'Bearer ' + token) throw Error();
    await button('Close').click();
    await dialog.waitFor({ state: 'hidden' });
    step = '切换本机 HTTP 连接';
    const toggle = page.getByLabel('Connect or disconnect "dbspoke"', { exact: true });
    await toggle.waitFor({ state: 'attached' });
    if (!(await toggle.isChecked())) await toggle.press('Space');
    step = '等待握手';
    await page
      .getByText(/^Connected(?: \(\d+ms\))?$/)
      .first()
      .waitFor();
    if (!(await toggle.isChecked())) throw Error();
    console.log('PASS MCP Inspector Web 添加本机 HTTP 地址、认证请求头和握手');
    step = '检查工具';
    await page.getByText('Tools', { exact: true }).first().click();
    const tools = ['list_connections', 'list_namespaces', 'list_objects', 'describe_object', 'read_records',
      'write_records', 'write_request_status', 'cancel_write_request'];
    for (const name of tools) {
      await page.getByText(name, { exact: true }).first().waitFor();
    }
    console.log('PASS MCP Inspector Web 发现五个读取工具及三个写入和请求管理工具');
    step = '核对可见连接';
    await page.getByText('list_connections', { exact: true }).first().click();
    await button('Execute Tool').click();
    await page.getByText(/DemoA/).first().waitFor();
    if (await page.getByText(/DemoB/).count()) throw Error();
    console.log('PASS MCP Inspector Web 只列出已授权的 DemoA');
  } catch {
    if (page && !page.isClosed()) {
      const indicators = await page
        .evaluate(() => {
          const text = document.body.innerText;
          return [
            'Connected',
            'Disconnected',
            'Failed',
            'Error',
            'Unauthorized',
            '401',
            '403',
            'Failed to fetch',
            'timed out',
            'closed',
            'SSE',
            'OAuth',
            'protocol version',
            'MCP error',
            'fetch failed',
            'connect ECONNREFUSED',
            'Authorization',
            'transport',
            'JSON',
            'initialize',
            'Invalid',
            'Tools',
            'list_connections',
            'read_records',
          ].filter((label) => text.includes(label));
        })
        .catch(() => []);
      console.log('可见状态', indicators);
    }
    throw Error(`Inspector Web 检查失败，步骤为「${step}」`);
  } finally {
    await browser?.close().catch(() => {});
    if (runner.exitCode === null) runner.kill();
    await exited;
    if (dirname(dir) === temp && (await realpath(dir)) === dir)
      await rm(dir, { recursive: true, force: true, maxRetries: 4 });
  }
}

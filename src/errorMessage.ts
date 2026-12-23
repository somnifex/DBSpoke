export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function connectionHint(message: string) {
  if (/证书|certificate|tls|ssl/i.test(message)) return '请核对主机名、证书有效期和受信任的 CA 文件。';
  if (/密码|认证|authentication|access denied|登录失败/i.test(message)) return '请核对用户名、凭据和此账号的访问范围。';
  if (/timeout|timed out|refused|超时|拒绝连接|无法连接/i.test(message)) return '请核对服务地址、端口和网络连接，并确认服务正在运行。';
  if (/文件|directory|permission denied|path/i.test(message)) return '请检查本地路径及文件和目录的访问权限。';
  return '';
}

import { usesMysql, usesOracle, type Driver, type FileDriver, type Profile } from './api';

export const identifierQuote = (driver: Driver | FileDriver) => usesMysql(driver) || driver === 'hive' ? String.fromCharCode(96) : '"';

export function objectPreviewSql(profile: Profile, schema: string | null, table: string) {
  const driver = profile.network?.driver ?? profile.fileDriver;
  if (driver === 'iotdb') {
    const delimiter = String.fromCharCode(96);
    const path = table.split('.').map((node, index) => index === 0 ? node : delimiter + node + delimiter).join('.');
    return 'SELECT * FROM ' + path + ' ORDER BY TIME DESC LIMIT 100';
  }
  if (driver === 'influxdb') {
    const version = profile.network?.influx?.version;
    if (version === '2') {
      // 与 Rust 的 flux_string 一致，按字面量引用带有 ${…} 的名称。
      const literal = (value: string) => JSON.stringify(value).replaceAll('$', '\\x24');
      return 'from(bucket: ' + literal(profile.network?.database ?? '') + ')\n'
        + '  |> range(start: -30d)\n  |> filter(fn: (r) => r._measurement == ' + literal(table) + ')\n'
        + '  |> limit(n: 100)';
    }
    const measurement = version === '1' ? table.replaceAll('\\', '\\\\').replaceAll('"', '\\"') : table.replaceAll('"', '""');
    return 'SELECT * FROM "' + measurement + '" ORDER BY time DESC LIMIT 100';
  }
  const quote = identifierQuote(driver);
  if (driver === 'sqlserver') {
    const relation = [schema ?? 'dbo', table].map((name) => '[' + name.replaceAll(']', ']]') + ']').join('.');
    return 'SELECT TOP (100) * FROM ' + relation + ';';
  }
  if (driver === 'firebird') return 'SELECT FIRST 100 * FROM "' + table.replaceAll('"', '""') + '";';
  if (driver === 'iris' || driver === 'cache') {
    const relation = [schema ?? 'SQLUser', table].map((name) => /^[%A-Za-z_][%A-Za-z_0-9]*$/.test(name) ? name : '"' + name.replaceAll('"', '""') + '"').join('.');
    return 'SELECT TOP 100 * FROM ' + relation + ';';
  }
  const names = driver === 'sphinx' || driver === 'questdb' ? [table] : [schema ?? 'main', table];
  const relation = names.map((name) => quote + name.replaceAll(quote, quote + quote) + quote).join('.');
  const limit = usesOracle(driver) ? 'FETCH FIRST 100 ROWS ONLY' : 'LIMIT 100';
  return `SELECT * FROM ${relation} ${limit};`;
}

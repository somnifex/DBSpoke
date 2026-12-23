# 针对已验包的 Windows 解包目录预检，指定单一来源并显式选择执行时才会在独立测试库建表。
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageRoot,
    [Parameter(Mandatory)][string]$TestBinary,
    [Parameter(Mandatory)][ValidateSet('iris','gbase8s','oracle')][string]$Source,
    [switch]$RunFixture
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath $PackageRoot).Path
$runner = (Resolve-Path -LiteralPath $TestBinary).Path
$worker, $case, $required = switch ($Source) {
    'iris'    { 'gaussdb', 'native_scope_iris_over_stdio', 'DBSPOKE_TEST_IRIS_URI' }
    'gbase8s' { 'gbase8s', 'native_scope_gbase8s_over_stdio', 'DBSPOKE_TEST_GBASE8S_URI' }
    'oracle'  { 'oracle', 'reads_oracle_records_over_stdio', 'DBSPOKE_ORACLE_PASSWORD' }
}
$mcp = Join-Path $root 'dbspoke-mcp.exe'
$driver = Join-Path $root "$worker/dbspoke-$worker.exe"
if ($worker -eq 'oracle' -and !(Test-Path -LiteralPath (Join-Path $root 'oracle/_internal') -PathType Container)) {
    throw '缺少 Oracle 运行库'
}
foreach ($path in $mcp, $driver, $runner) {
    $item = Get-Item -LiteralPath $path
    if ($item.PSIsContainer -or !$item.Length) { throw '缺少有效的可执行文件' }
    Write-Output "$($item.Name) $((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash)"
}
# 测试和 MCP 均按程序目录查找驱动。将测试程序放在隔离目录，避免旧构建里的驱动参与。
$work = [IO.Directory]::CreateTempSubdirectory('dbspoke-scope-').FullName
$exe = Join-Path $work 'stdio_workflow.exe'
$link = Join-Path $work $worker
$target = (Get-Item -LiteralPath (Join-Path $root $worker)).FullName
$previousMcp = $env:DBSPOKE_TEST_PACKAGED_MCP
$previousStack = $env:RUST_MIN_STACK
try {
    Copy-Item -LiteralPath $runner -Destination $exe
    $null = New-Item -ItemType Junction -Path $link -Target $target
    if ((Get-FileHash -LiteralPath $exe).Hash -ne (Get-FileHash -LiteralPath $runner).Hash -or
        (Get-Item -LiteralPath $link).Target -ne $target) { throw '测试程序或驱动路径不一致' }
    $cases = & $exe --list --ignored
    if ($LASTEXITCODE -ne 0 -or $cases -notcontains "$($case): test") { throw "缺少测试 $case" }
    Write-Output "已核对 $Source 驱动路径和用例 $case"
    if (!$RunFixture) { return }
    if ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($required))) {
        throw "请为独立测试库设置 $required"
    }
    $env:DBSPOKE_TEST_PACKAGED_MCP = $mcp
    $env:RUST_MIN_STACK = '16777216'
    $result = & $exe --exact --ignored --test-threads=1 --format=pretty $case
    $testExit = $LASTEXITCODE
    if ($testExit -ne 0 -or $result -notcontains "test $case ... ok" -or
        !($result -match '1 passed; 0 failed')) {
        # 仅保留断言位置和错误类型，避免将连接参数或返回的数据写入日志。
        foreach ($line in $result) {
            if ($line -match 'panicked at .*?(stdio_workflow\.rs:\d+:\d+)') {
                Write-Output "失败位置 $($Matches[1])"
            }
            if ($line -match 'on an .Err. value: ([A-Za-z][A-Za-z0-9_]{0,48})\b') {
                Write-Output "错误类型 $($Matches[1])"
            }
        }
        throw "$case 未通过，退出码 $testExit"
    }
    Write-Output $result
} finally {
    $env:DBSPOKE_TEST_PACKAGED_MCP = $previousMcp
    $env:RUST_MIN_STACK = $previousStack
    if (Test-Path -LiteralPath $link) {
        $junction = Get-Item -LiteralPath $link
        if ($junction.LinkType -ne 'Junction' -or $junction.Target -ne $target) { throw '临时链接发生变化' }
        $junction.Delete()
    }
    if (Test-Path -LiteralPath $exe) { Remove-Item -LiteralPath $exe }
    [IO.Directory]::Delete($work)
}

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'go-license-modules.ps1')

$linked = @('example.com/alpha@v1.2.3', 'example.com/beta@v2.0.0')
$available = @(
    'example.com/alpha@v1.2.3|C:/modules/alpha',
    'example.com/beta@v2.0.0|C:/modules/beta',
    'example.com/build-only@v0.4.0|C:/modules/build-only'
)
$selected = @(Select-LinkedGoLicenseModules -LinkedModules $linked -SourceModules $available)
if ($selected.Count -ne 2 -or $selected -match 'build-only') {
    throw '构建标签排除的模块不应进入许可证清单'
}

$rejectedMissing = $false
try {
    Select-LinkedGoLicenseModules -LinkedModules @('example.com/alpha@v1.2.3', 'example.com/missing@v1.0.0') -SourceModules $available | Out-Null
} catch {
    if ($_.Exception.Message -match 'example.com/missing@v1.0.0') { $rejectedMissing = $true } else { throw }
}
if (!$rejectedMissing) { throw '缺少源码映射的链接依赖未被拒绝' }

$rejectedCaseMismatch = $false
try {
    Select-LinkedGoLicenseModules -LinkedModules @('Example.com/alpha@v1.2.3') -SourceModules @('example.com/alpha@v1.2.3|C:/modules/alpha') | Out-Null
} catch {
    if ($_.Exception.Message -match 'Example.com/alpha@v1.2.3') { $rejectedCaseMismatch = $true } else { throw }
}
if (!$rejectedCaseMismatch) { throw '大小写不同的模块来源被错误接受' }

Write-Output 'Go 许可证模块筛选测试通过。'

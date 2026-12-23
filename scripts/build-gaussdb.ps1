param([ValidateSet('debug', 'release')][string]$Profile = 'debug')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'go-license-modules.ps1')
Push-Location (Join-Path $root 'drivers/gaussdb')
$previousCgo = $env:CGO_ENABLED
try {
    $env:CGO_ENABLED = '0'
    $go = go env -json GOOS GOARCH GOHOSTOS GOHOSTARCH GOROOT | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw '无法确定 Go 构建目标' }
    # 跨平台构建的驱动和许可一起转交，避免借用宿主机的许可目录。
    $target = Join-Path $root 'target'
    if ($go.GOOS -ne $go.GOHOSTOS -or $go.GOARCH -ne $go.GOHOSTARCH) {
        $target = Join-Path $target "$($go.GOOS)-$($go.GOARCH)"
    }
    $output = Join-Path $target "$Profile/gaussdb"
    $licenses = Join-Path $output 'licenses'
    $fileName = if ($go.GOOS -eq 'windows') { 'dbspoke-gaussdb.exe' } else { 'dbspoke-gaussdb' }
    $binary = Join-Path $output $fileName
    New-Item -ItemType Directory -Path $licenses -Force | Out-Null
    go build -mod=readonly -trimpath -o $binary .
    if ($LASTEXITCODE -ne 0) { throw 'GaussDB 驱动构建失败' }

    $info = go version -m -json $binary | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$info.Deps) { throw '无法读取 Go 驱动实际依赖' }
    $linked = $info.Deps | ForEach-Object { "$($_.Path)@$($_.Version)" }
    $modules = go list -mod=readonly -deps -f '{{with .Module}}{{if not .Main}}{{.Path}}@{{.Version}}|{{.Dir}}{{end}}{{end}}' .
    if ($LASTEXITCODE -ne 0) { throw '无法读取 GaussDB 驱动依赖' }
    $modules = $modules | Where-Object { $_ } | Sort-Object -Unique
    $modules = @(Select-LinkedGoLicenseModules -LinkedModules $linked -SourceModules $modules)
    $sources = @{'Go-LICENSE' = Join-Path $go.GOROOT 'LICENSE'; 'Go-PATENTS' = Join-Path $go.GOROOT 'PATENTS'}
    foreach ($module in $modules) {
        $id, $directory = $module -split '\|', 2
        $name = $id.Replace('/', '_')
        $files = @(Get-ChildItem -LiteralPath $directory -File | Where-Object Name -Match '^(LICEN[CS]E|NOTICE|COPYING|PATENTS|GoNavi-LICENSE)([._-]|$)')
        if (!($files.Name -match '^(LICEN[CS]E|COPYING|GoNavi-LICENSE)([._-]|$)')) { throw "找不到 $id 的许可证" }
        foreach ($file in $files) {
            $sources.Add("$name-$($file.Name)", $file.FullName)
        }
    }
    # 增量构建可能留有旧模块的许可。只归档先前生成的文件，保留其他文件供验包时提示。
    $obsolete = @(Get-ChildItem -LiteralPath $licenses -File | Where-Object {
        $_.Name -match '@v.+-(LICEN[CS]E|NOTICE|COPYING|PATENTS|GoNavi-LICENSE)' -and !$sources.ContainsKey($_.Name)
    })
    if ($obsolete.Count) {
        $archive = New-Item -ItemType Directory -Path (Join-Path $output ('previous-' + [guid]::NewGuid()))
        foreach ($item in $obsolete) {
            Move-Item -LiteralPath $item.FullName -Destination $archive.FullName -Force
        }
    }
    $hashes = [ordered]@{}
    foreach ($name in ($sources.Keys | Sort-Object)) {
        $hashes[$name] = (Get-FileHash -LiteralPath $sources[$name] -Algorithm SHA256).Hash.ToLowerInvariant()
        Copy-Item -Force -LiteralPath $sources[$name] -Destination (Join-Path $licenses $name)
    }
    # 清单留在构建目录，验包时独立核对二进制和包内全部许可。
    $record = [ordered]@{
        os = $go.GOOS
        arch = $go.GOARCH
        sha256 = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
        licenses = $hashes
    }
    $record | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath (Join-Path $output 'licenses.json') -Encoding utf8
    Write-Output "$($go.GOOS)/$($go.GOARCH) · $($linked.Count) 个模块，$($hashes.Count) 份许可 · $output"
}
finally {
    $env:CGO_ENABLED = $previousCgo
    Pop-Location
}

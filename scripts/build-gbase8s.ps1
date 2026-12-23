param([ValidateSet('debug', 'release')][string]$Profile = 'debug')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$build = Join-Path $root 'target/gbase8s-native'
$source = Join-Path $root 'drivers/gbase8s'
$output = Join-Path $root "target/$Profile/gbase8s"
$configuration = if ($Profile -eq 'debug') { 'Debug' } else { 'Release' }
$binary = if ($IsWindows) { 'dbspoke-gbase8s.exe' } else { 'dbspoke-gbase8s' }

cmake -S $source -B $build "-DCMAKE_BUILD_TYPE=$configuration"
if ($LASTEXITCODE -ne 0) { throw 'GBase 8s 构建配置失败' }
cmake --build $build --config $configuration --parallel 2
if ($LASTEXITCODE -ne 0) { throw 'GBase 8s 驱动构建失败' }

$compiled = Join-Path $build "$configuration/$binary"
if (!(Test-Path -LiteralPath $compiled)) { $compiled = Join-Path $build $binary }
$licenses = Join-Path $output 'licenses'
New-Item -ItemType Directory -Path $licenses -Force | Out-Null
Copy-Item -Force -LiteralPath $compiled -Destination $output
Copy-Item -Force -LiteralPath (Join-Path $source 'third_party/informix-odbc/LICENSE') -Destination (Join-Path $licenses 'informix-odbc-Apache-2.0.txt')
Copy-Item -Force -LiteralPath (Join-Path $source 'third_party/nlohmann/LICENSE.MIT') -Destination (Join-Path $licenses 'nlohmann-json-MIT.txt')
Copy-Item -Force -LiteralPath (Join-Path $source 'README.md') -Destination $licenses

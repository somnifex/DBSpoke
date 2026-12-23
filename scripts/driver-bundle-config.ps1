param([ValidateSet('debug', 'release')][string]$Profile = 'release')

$suffix = if ($IsWindows -or $env:OS -eq 'Windows_NT') { '.exe' } else { '' }
$resources = @{}
foreach ($driver in 'gaussdb', 'gbase8s') {
    $binary = "dbspoke-$driver$suffix"
    $resources["../target/$Profile/$driver/$binary"] = "$driver/$binary"
    $resources["../target/$Profile/$driver/licenses/"] = "$driver/licenses/"
}

@{ bundle = @{ resources = $resources } } | ConvertTo-Json -Depth 5 -Compress

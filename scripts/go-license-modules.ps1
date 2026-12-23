function Select-LinkedGoLicenseModules {
    param(
        [Parameter(Mandatory)][string[]]$LinkedModules,
        [Parameter(Mandatory)][string[]]$SourceModules
    )

    $listed = $SourceModules | ForEach-Object { ($_ -split '\|', 2)[0] }
    $missing = @($LinkedModules | Where-Object { $_ -cnotin $listed })
    if ($missing.Count) {
        throw "Go 驱动中有依赖缺少许可来源：$($missing -join ', ')"
    }

    @($SourceModules | Where-Object {
        $LinkedModules -ccontains (($_ -split '\|', 2)[0])
    })
}

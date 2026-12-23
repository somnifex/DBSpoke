# 调用者负责保存完整样本，禁止记录原始命令行。
function Get-SessionMemorySnapshot($App, $Previous, [string]$Stage) {
    $retry=$null
    while ($true) {
        $App.Refresh()
        if ($App.HasExited) { throw "$Stage 桌面进程已退出" }
        $ids=@($App.Id)
        $seen=@{ ([uint32]$App.Id)=$true }
        $missing=$null
        $views=@(while ($ids.Count) {
            $filter=($ids | ForEach-Object {"ParentProcessId=$_"}) -join ' OR '
            $children=@(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe' AND ($filter)" -Property ProcessId,ParentProcessId,CommandLine,PrivatePageCount -ErrorAction Stop)
            foreach ($view in $children) {
                $id=$view.ProcessId
                $context="$Stage，WebView2 进程 $id"
                if ($id -le 0 -or $seen.ContainsKey($id) -or $ids -notcontains $view.ParentProcessId) { throw "$context 进程树异常" }
                $seen[$id]=$true
                if ($view.CommandLine -match '--remote-debugging-') { throw "$context 启用了远程调试" }
                $field=if ([string]::IsNullOrWhiteSpace($view.CommandLine)) { 'CommandLine' }
                       elseif ($view.PrivatePageCount -le 0) { 'PrivatePageCount' }
                if ($field) {
                    if ($missing -or $retry) { throw "$context 多次缺少采样字段 $field" }
                    $missing=@{id=$id;field=$field}
                    continue
                }
                $role=if ($view.CommandLine -match '--type=([a-z-]+)') { $Matches[1] } else { 'browser' }
                [pscustomobject]@{id=$id;role=$role;bytes=$view.PrivatePageCount}
            }
            $ids=@($children | ForEach-Object { $_.ProcessId })
        })
        $browser=@($views | Where-Object role -eq 'browser')
        $renderer=@($views | Where-Object role -eq 'renderer')
        if ($browser.Count -ne 1 -or $renderer.Count -ne 1) { throw "$Stage 缺少唯一的浏览器或渲染进程" }
        $identity=@{browser=$browser[0].id;renderer=$renderer[0].id}
        if ($Previous -and ($Previous.browser -ne $identity.browser -or $Previous.renderer -ne $identity.renderer)) {
            throw "$Stage 浏览器或渲染进程已更换"
        }
        if (!$missing) {
            if ($retry -and $seen.ContainsKey($retry.id)) { throw "$Stage 已退出的进程编号再次出现" }
            $App.Refresh()
            if ($App.HasExited -or $App.PrivateMemorySize64 -le 0) { throw "$Stage 桌面进程采样无效" }
            return @{identity=$identity;app=$App.PrivateMemorySize64;views=$views;retry=$retry;rendererBytes=$renderer[0].bytes}
        }
        # 只有缺失字段的子进程已退出，才丢弃整次枚举并重采一次。保留首次的浏览器和渲染进程编号。
        $context="$Stage，WebView2 进程 $($missing.id) 缺少 $($missing.field)"
        if (Get-CimInstance Win32_Process -Filter "ProcessId=$($missing.id)" -Property ProcessId -ErrorAction Stop) {
            throw "$context，进程仍存在"
        }
        Write-Warning "$context，进程已退出，重新采集完整进程树"
        $Previous=$identity
        $retry=$missing
    }
}

# Windows 本机长会话使用 UI Automation。写入审批专项单独使用隔离 WebView2 和 Playwright。
param(
    [Parameter(Mandatory)][string]$Program,
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ReleaseSha256,
    [switch]$CheckExit,
    [switch]$CheckGlobalWrite,
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ApprovalMcpSha256,
    [switch]$CheckWriteRecovery,
    [switch]$CheckPermissionConcurrency,
    [switch]$CheckPermissionRetry,
    [switch]$CheckInspectorWeb,
    [switch]$CheckSampleFiles,
    [switch]$CheckFirstUse,
    [ValidateSet('policy','reads')][string]$CheckGroupScale,
    [switch]$CheckExport,
    [switch]$CheckEveryExport,
    [switch]$TraceExport,
    [switch]$FilesOnly,
    [switch]$CancelOpen,
    [switch]$BlankOnly,
    [switch]$HandleTypes,
    [switch]$LargeCatalog,
    [switch]$ObserveRecovery,
    [switch]$CheckSqlText,
    [ValidateSet(50,5000)][int]$Rows=5000,
    [ValidateRange(0,100)][int]$Rounds=6,
    [ValidateRange(1,600)][int]$IdleSeconds=30,
    [ValidateRange(0,100)][int]$IdleEvery=0
)
$ErrorActionPreference='Stop'
if ($LargeCatalog -and (!$Rounds -or $CheckGlobalWrite -or $ApprovalMcpSha256)) {
    throw '大目录夹具需要至少一轮桌面操作'
}
if ($ObserveRecovery -and (!$Rounds -or $IdleSeconds -ne 30 -or $CheckGlobalWrite -or $ApprovalMcpSha256)) {
    throw '末轮回落检查需要至少一轮常规操作，空闲基线为 30 秒'
}
if ($TraceExport) { $CheckEveryExport=$true }
if ($CheckEveryExport) { $CheckExport=$true }
if (($CheckSampleFiles -or $CheckFirstUse) -and (($CheckSampleFiles -and $CheckFirstUse) -or !$ApprovalMcpSha256 -or $CheckInspectorWeb -or $CheckGroupScale -or $CheckWriteRecovery -or $CheckPermissionConcurrency -or $CheckPermissionRetry)) {
    throw '示例文件和首次授权专项需要双程序摘要，每次只运行一个专项'
}
if ($CheckInspectorWeb -and (!$ApprovalMcpSha256 -or $CheckGroupScale -or $CheckWriteRecovery -or $CheckPermissionConcurrency -or $CheckPermissionRetry -or
    !$env:DBSPOKE_TEST_INSPECTOR_WEB -or ![IO.Path]::IsPathFullyQualified($env:DBSPOKE_TEST_INSPECTOR_WEB) -or !(Test-Path -LiteralPath $env:DBSPOKE_TEST_INSPECTOR_WEB -PathType Leaf))) {
    throw '图形接入专项需要双程序摘要和 DBSPOKE_TEST_INSPECTOR_WEB 绝对路径，请与其他专项分开运行'
}
if ($CheckPermissionRetry -and (!$ApprovalMcpSha256 -or $CheckGroupScale -or $CheckWriteRecovery -or $CheckPermissionConcurrency)) {
    throw '权限读取重试需要双程序摘要，并与其他专项分开运行'
}
if ($CheckPermissionConcurrency -and (!$ApprovalMcpSha256 -or $CheckGroupScale -or $CheckWriteRecovery)) {
    throw '并发权限专项需要双程序摘要，并与分组和写入恢复分开运行'
}
if ($CheckGroupScale -and (!$ApprovalMcpSha256 -or $CheckWriteRecovery)) { throw '分组专项需要双程序摘要，并与写入恢复分开运行' }
if ($CheckWriteRecovery -and !$ApprovalMcpSha256) { throw '中断复验需要同时提供安装版审批专项参数' }
if ($CheckGlobalWrite -and ($Rounds -or $CheckExit -or $CheckExport -or $FilesOnly -or $BlankOnly -or $CancelOpen)) {
    throw '全局策略复验使用 -Rounds 0 -CheckGlobalWrite 单独运行'
}
if ($ApprovalMcpSha256 -and (!$ReleaseSha256 -or $Rounds -or $CheckExit -or $CheckGlobalWrite -or $CheckExport -or $FilesOnly -or $BlankOnly -or $CancelOpen)) {
    throw '审批专项需要指定桌面与 MCP 的 Release 摘要，并单独使用 -Rounds 0'
}
if (!$Rounds -and !$CheckExit -and !$CheckGlobalWrite -and !$ApprovalMcpSha256) { throw '零轮仅适用于退出保护或策略与审批专项' }
if ($BlankOnly -and ($FilesOnly -or $CancelOpen)) { throw '空白标签对照不能同时打开文件' }
if ($CancelOpen -or $BlankOnly) { $FilesOnly=$true }
if ($CheckExport -and ($FilesOnly -or !$Rounds)) { throw '导出复验需要至少一轮查询' }
if ($CheckSqlText -and ($FilesOnly -or !$Rounds -or $CheckGlobalWrite -or $ApprovalMcpSha256)) {
    throw 'SQL 全文检查需要至少一轮查询，并与文件对照和权限专项分开运行'
}
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
if ($HandleTypes) {
    if (![Environment]::Is64BitProcess) { throw '句柄分类需要 64 位 PowerShell' }
    Add-Type -Path (Join-Path $PSScriptRoot 'WindowsSessionHandles.cs')
}
$exe=(Resolve-Path -LiteralPath $Program).Path
$helper=Join-Path $PSScriptRoot 'verify-windows-files.py'
$target=[IO.Directory]::CreateDirectory((Join-Path $PSScriptRoot '../target')).FullName
$root=Join-Path $target ('windows-stress-'+[Guid]::NewGuid().ToString('N').Substring(0,12))
$null=New-Item -ItemType Directory -Path $root
Write-Output "测试目录 $root"
$work=Join-Path $root 'work'
$webview=Join-Path $root 'webview'
$clock=[Diagnostics.Stopwatch]::StartNew()
$descendants=[Windows.Automation.TreeScope]::Descendants
$app=$null
. (Join-Path $PSScriptRoot 'windows-session-memory.ps1')
$viewIdentity=$null
$mapped=$false
$round=0
$n=$null
$probeStage='准备夹具'
$fixturesReady=$false
$desktopCompleted=$false
$dataCheck=Join-Path $PSScriptRoot 'verify_session_data.py'
$dataArgs=@($root,$Rows,$Rounds)
if ($CheckSqlText) { $dataArgs+='--sql-checks' }
if ($LargeCatalog) { $dataArgs+='--large-catalog' }
if ($CheckExit) { $dataArgs+='--check-exit' }
if ($ObserveRecovery) { $dataArgs+='--observe-recovery' }
if ($TraceExport) { $dataArgs+='--trace-export' }
if ($BlankOnly) { $dataArgs+='--blank-only' }
elseif ($CancelOpen) { $dataArgs+='--cancel-open' }
elseif ($FilesOnly) { $dataArgs+='--files-only' }

function Get-DefaultState {
    $items=Get-ChildItem -LiteralPath $dataRoot -Force | Sort-Object Name
    $db=Join-Path $dataRoot 'workspace.sqlite3'
    $hash=if(Test-Path -LiteralPath $db){(Get-FileHash -LiteralPath $db).Hash}
    return ($items.Name -join '|')+'|'+$hash
}

function Get-TestMapping {
    $link=Get-Item -LiteralPath $v1 -Force
    if ($link.LinkType -ne 'Junction' -or $link.FullName -ne $v1 -or $link.LinkTarget -ne $work) {
        throw '临时映射发生变化，停止操作'
    }
    return $link
}

function Start-TestDesktop {
    if ($ReleaseSha256) {
        $null=Get-TestMapping
        if (Get-Process -Name dbspoke,dbspoke-mcp -ErrorAction SilentlyContinue) { throw '已有 DBSpoke 进程' }
        if ((Get-FileHash -LiteralPath $exe).Hash -ne $ReleaseSha256) { throw 'Release 程序摘要不符' }
    }
    $info=[Diagnostics.ProcessStartInfo]::new($exe)
    $info.UseShellExecute=$false
    $info.WindowStyle='Hidden'
    if (!$ReleaseSha256) { $info.Environment['DBSPOKE_TEST_WORKSPACE_DIR']=$work }
    $info.Environment['WEBVIEW2_USER_DATA_FOLDER']=$webview
    $info.Environment['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS']='--force-renderer-accessibility'
    $script:app=[Diagnostics.Process]::Start($info)
    for($i=0;$i -lt 120;$i++) {
        $app.Refresh()
        if($app.HasExited){throw '测试程序提前退出'}
        # 启动时 MainWindowHandle 可能先指向同进程的 Tao Thread Event Target。
        # 只在实际工作台窗口就绪后查找控件，避免一直等待空的辅助窗口。
        $handle=$app.MainWindowHandle
        if($handle -ne [IntPtr]::Zero){
            try {
                $candidate=[Windows.Automation.AutomationElement]::FromHandle($handle)
                $infoNow=$candidate.Current
                if($infoNow.ProcessId -ne $app.Id){throw '窗口归属变化'}
                if($infoNow.ClassName -eq 'Tauri Window'){
                    $script:window=$candidate
                    $null=Wait-TestControl '新建连接'
                    return
                }
            } catch [Windows.Automation.ElementNotAvailableException] {}
        }
        Start-Sleep -Milliseconds 100
    }
    throw '未找到测试窗口'
}

function Save-TestFailureState([string]$Expected, [bool]$Absent) {
    # 本入口只运行合成夹具。失败后读取当前界面，保留 SQL 与错误正文，成功阶段不额外遍历。
    # 诊断失败不能覆盖原始异常，也不自动恢复、重试或继续执行查询。
    try {
        $editorNode=$window.FindFirst($descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,'SQL 编辑器'))
        $resultNode=$window.FindFirst($descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,'查询结果'))
        $editorText=$null
        $editorValue=$null
        $patterns=@()
        if ($editorNode) {
            $patterns=@($editorNode.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName })
            $textPattern=$null
            if ($editorNode.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern,[ref]$textPattern)) {
                $editorText=$textPattern.DocumentRange.GetText(8192)
            }
            $valuePattern=$null
            if ($editorNode.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern,[ref]$valuePattern)) {
                $editorValue=$valuePattern.Current.Value
            }
        }
        $resultNames=if ($resultNode) {@($resultNode.FindAll($descendants,[Windows.Automation.Condition]::TrueCondition) |
            ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -First 100)} else {@()}
        $buttonCondition=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty,[Windows.Automation.ControlType]::Button)
        $buttons=@($window.FindAll($descendants,$buttonCondition) | ForEach-Object { $_.Current.Name })
        [ordered]@{round=$round; stage=$probeStage; expected=$Expected; absent=$Absent; fileIndex=$n;
            editorFound=[bool]$editorNode; editorText=$editorText; editorValue=$editorValue; editorPatterns=$patterns;
            resultNames=$resultNames; buttons=$buttons; elapsed=$clock.Elapsed.TotalSeconds} |
            ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $root 'control-timeout.json') -Encoding utf8NoBOM
    } catch { Write-Warning ('界面诊断失败 '+$_.Exception.GetType().Name) }
}

function Wait-TestControl([string]$Name, [switch]$Absent) {
    $condition=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,$Name)
    $isMarker=$Name -match '^Result-[0-9]+-1$'
    if ($isMarker) {
        $gridCondition=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,'查询结果表格')
    }
    $deadline=$clock.Elapsed.TotalSeconds+12
    do {
        if($app.HasExited){throw '测试中途退出'}
        try {
            $scope=if ($isMarker) { $window.FindFirst($descendants,$gridCondition) } else { $window }
            $element=if ($scope) { $scope.FindFirst($descendants,$condition) }
            if ($Absent) { if (!$element){return} }
            elseif ($element -and $element.Current.IsEnabled){return $element}
        } catch [Windows.Automation.ElementNotAvailableException] {}
        Start-Sleep -Milliseconds 60
    } while($clock.Elapsed.TotalSeconds -lt $deadline)
    Save-TestFailureState $Name ([bool]$Absent)
    $buttons=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty,[Windows.Automation.ControlType]::Button)
    if ($isMarker) {
        $aria=[Windows.Automation.AutomationProperty]::LookupById(30102)
        $active=foreach ($button in $window.FindAll($descendants,$buttons)) {
            if ($button.Current.Name -in $tabs -and $aria -and $button.GetCurrentPropertyValue($aria) -match 'current=page') { $button.Current.Name }
        }
        $windowMarker=$window.FindFirst($descendants,$condition)
        $scope=$window.FindFirst($descendants,$gridCondition)
        $diagnostic=[ordered]@{
            round=$round; expected=$Name; active=@($active); elapsed=$clock.Elapsed.TotalSeconds
            ariaAvailable=[bool]$aria; stage=$probeStage
            gridFound=[bool]$scope; windowMarkerFound=[bool]$windowMarker
            windowMarkerOffscreen=$(if ($windowMarker) { $windowMarker.Current.IsOffscreen })
            otherMarkers=@($window.FindAll($descendants,[Windows.Automation.Condition]::TrueCondition) |
                ForEach-Object { $_.Current.Name } | Where-Object { $_ -match '^Result-[0-9]+-[0-9]+$' } | Select-Object -First 5)
        }
        $diagnostic | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'timeout.json') -Encoding utf8NoBOM
        if (!$scope) { throw "等待 $Name 超时，未找到结果表格，窗口结果标记 $($diagnostic.otherMarkers)" }
        $scrollPattern=$null
        $offset=if ($scope.TryGetCurrentPattern([Windows.Automation.ScrollPattern]::Pattern,[ref]$scrollPattern)) {
            $scrollPattern.Current.VerticalScrollPercent
        } else { '不可用' }
        $gridPattern=$null
        $firstCell=if ($scope.TryGetCurrentPattern([Windows.Automation.GridPattern]::Pattern,[ref]$gridPattern)) {
            $cell=try { $gridPattern.GetItem(1,3) } catch { $null }
            if ($cell -and $cell.Current.Name -match '^Result-[0-9]+-[0-9]+$') { $cell.Current.Name } else { '未读到标记' }
        } else { '不可用' }
        $markers=$scope.FindAll($descendants,[Windows.Automation.Condition]::TrueCondition) |
            ForEach-Object { $_.Current.Name } | Where-Object { $_ -match '^Result-[0-9]+-[0-9]+$' } | Select-Object -First 5
        $diagnostic.verticalPercent=$offset
        $diagnostic.firstMarker=$firstCell
        $diagnostic.gridMarkers=@($markers)
        $diagnostic | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'timeout.json') -Encoding utf8NoBOM
        # 原始失败已记录。仅对本轮合成结果执行一次回顶诊断，仍然报告原始超时。
        if ($scrollPattern -and $offset -gt 0) {
            try {
                $scrollPattern.SetScrollPercent([Windows.Automation.ScrollPattern]::NoScroll,0)
                $probeLimit=$clock.Elapsed.TotalSeconds+2
                do {
                    Start-Sleep -Milliseconds 80
                    $topMarker=$scope.FindFirst($descendants,$condition)
                } while (!$topMarker -and $clock.Elapsed.TotalSeconds -lt $probeLimit)
                $diagnostic.afterTopPercent=$scrollPattern.Current.VerticalScrollPercent
                $diagnostic.afterTopFound=[bool]$topMarker
            } catch { $diagnostic.topProbeError=$_.Exception.GetType().Name }
            $diagnostic | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'timeout.json') -Encoding utf8NoBOM
        }
        throw "等待 $Name 超时，轮次 $round，活动标签 $active，纵向滚动百分比 $offset，首行第四列 $firstCell，结果标记 $markers"
    }
    $names=$window.FindAll($descendants,$buttons) | ForEach-Object {$_.Current.Name}
    throw "等待控件失败 $Name (消失=$Absent)。当前按钮 $names"
}

function Assert-CleanBlankTab([string]$Stage) {
    # 在同一次查询中核对两种名称，不读取编辑器内容。
    $cleanName=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,"关闭 $blank")
    $dirtyName=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,"关闭 未保存 · $blank")
    $matchesForTab=$window.FindAll($descendants,[Windows.Automation.OrCondition]::new($cleanName,$dirtyName))
    $count=$matchesForTab.Count
    if ($count -eq 1 -and $matchesForTab[0].Current.Name -ceq "关闭 $blank") { return }
    $reason=if (!$count) { '未找到空白查询' } elseif ($count -gt 1) { '空白查询匹配不唯一' } else { '空白查询出现未保存标记' }
    [ordered]@{round=$round; stage=$Stage; blank=$blank; fileIndex=$n; elapsed=$clock.Elapsed.TotalSeconds; reason=$reason; matches=$count} |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'modified-tab.json') -Encoding utf8NoBOM
    Save-TestFailureState $reason $false
    throw "$reason，阶段 $Stage，轮次 $round，文件序号 $n。停止复验。"
}

function Assert-SyntheticSql([string]$Stage) {
    # 只读核对合成 SQL，不补输或重试。开启此项会增加 UIA 读取，须与原采样分开记录。
    $node=Wait-TestControl 'SQL 编辑器'
    $pattern=$null
    if (!$node.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern,[ref]$pattern)) {
        Save-TestFailureState '编辑器缺少 ValuePattern' $false
        throw '无法核对合成 SQL 正文'
    }
    # 同一文件名会在两个连接反复打开，按唯一标记核对当前正文，另查对应标签未被修改。
    $actual=$pattern.Current.Value.Replace("`r`n","`n").Replace("`r","`n")
    $disk=[IO.File]::ReadAllText((Join-Path $root '订单.sql')).Replace("`r`n","`n")
    $expected="SELECT id,note,status,'Result-$delta-' || id AS marker FROM orders ORDER BY id;`n"
    $condition=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty,"关闭 $tab")
    $clean=$window.FindAll($descendants,$condition).Count -eq 1
    $ok=$expected.Equals($actual) -and $expected.Equals($disk) -and $clean
    [ordered]@{round=$round;fileIndex=$n;stage=$Stage;marker=$delta;sql=$actual;disk=$disk;tab=$tab;clean=$clean;
        matches=$ok;elapsed=$clock.Elapsed.TotalSeconds} |
        ConvertTo-Json -Compress | Add-Content -LiteralPath (Join-Path $root 'sql-checks.jsonl') -Encoding utf8NoBOM
    if (!$ok) {
        Save-TestFailureState 'SQL、原文件或标签保存状态不符' $false
        throw "SQL、原文件或标签保存状态不符，轮次 $round，文件 $n，阶段 $Stage"
    }
}

function Invoke-TestButton([string]$Name) {
    $element=Wait-TestControl $Name
    $pattern=$null
    if ($element.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern,[ref]$pattern)) {
        $pattern.Invoke()
    } elseif ($element.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern,[ref]$pattern)) {
        if ($pattern.Current.ToggleState -ne 'On') {$pattern.Toggle()}
    } else {throw "无法操作 $Name，控件类型 $($element.Current.ControlType.ProgrammaticName)"}
}

function Stop-TestDesktop {
    if (!$app.CloseMainWindow() -or !$app.WaitForExit(15000) -or $app.ExitCode -ne 0){throw '未正常退出'}
}

function Test-FileExport {
    $hash=(Get-FileHash -LiteralPath '订单.sql').Hash
    Invoke-TestButton '另存为 SQL 文件'
    python -X utf8 -B $helper $app.Id cancel-copy
    if ($LASTEXITCODE) { throw '取消另存为失败' }
    $null=Wait-TestControl '另存为 SQL 文件'
    if ((Get-FileHash -LiteralPath '订单.sql').Hash -ne $hash -or (Test-Path -LiteralPath '副本.sql')) { throw '取消后文件发生变化' }
    if ($TraceExport) { Save-MemorySample $round 'cancelledCopy' }
    Invoke-TestButton '导出当前结果为 CSV'
    python -X utf8 -B $helper $app.Id csv
    if ($LASTEXITCODE) { throw '导出 CSV 失败' }
    if ($TraceExport) {
        $null=Wait-TestControl '已导出当前结果'
        Save-MemorySample $round 'exportedCsv'
    }
    Invoke-TestButton '另存为 SQL 文件'
    python -X utf8 -B $helper $app.Id copy
    if ($LASTEXITCODE) { throw '另存 SQL 副本失败' }
    for ($i=0;$i -lt 100 -and !(Test-Path -LiteralPath '副本.sql');$i++) { Start-Sleep -Milliseconds 50 }
    if ((Get-FileHash -LiteralPath '订单.sql').Hash -ne $hash) { throw '原文件发生变化' }
    # 编辑器另存时将 Windows 换行转为 LF。保留末尾换行、空格和大小写检查。
    $original=[IO.File]::ReadAllText((Resolve-Path -LiteralPath '订单.sql')).Replace("`r`n","`n")
    $saved=[IO.File]::ReadAllText((Resolve-Path -LiteralPath '副本.sql')).Replace("`r`n","`n")
    if ($original -cne $saved) {
        throw '另存的 SQL 副本与原文件不符'
    }
    if ($TraceExport) {
        $null=Wait-TestControl 'DemoB · 副本.sql'
        Save-MemorySample $round 'savedCopy'
    }
    Write-Output 'PASS 取消另存、SQL 副本和原文件摘要'
}

function Save-DialogSample([string]$Phase) {
    $app.Refresh()
    if ($app.HasExited) { throw "文件窗口操作期间进程退出，退出码 $($app.ExitCode)" }
    $index=16*($round-1)+8*[int]($name -eq 'DemoB')+$n
    [ordered]@{index=$index;phase=$Phase;handles=$app.HandleCount;threads=$app.Threads.Count;elapsed=$clock.Elapsed.TotalSeconds} |
        ConvertTo-Json -Compress | Add-Content -LiteralPath (Join-Path $root 'dialogs.jsonl')
}

function Assert-ExitCancelFocus([string]$Stage) {
    $null=Wait-TestControl '确认退出'
    $cancel=Wait-TestControl '取消'
    for ($i=0;$i -lt 20 -and !$cancel.Current.HasKeyboardFocus;$i++) { Start-Sleep -Milliseconds 50 }
    if (!$cancel.Current.HasKeyboardFocus) { throw "$Stage 时未能验证取消按钮默认焦点" }
    Write-Output "PASS $Stage 时取消按钮获得键盘焦点"
}

function Get-TestWritePolicy {
    $record = @'
import sqlite3
with sqlite3.connect('file:work/workspace.sqlite3?mode=ro', uri=True) as db:
    row = db.execute("""SELECT policy_revision, json_extract(settings, '$.write'),
        (SELECT count(*) FROM agent_clients), (SELECT count(*) FROM agent_grants),
        (SELECT count(*) FROM profiles) FROM agent_policy WHERE id=1""").fetchone()
    if not row or row[2:] != (0, 0, 0):
        raise ValueError('expected an isolated empty workspace')
    print(str(row[0]) + '/' + row[1])
'@ | python -X utf8 -B -
    if ($LASTEXITCODE -or !$record) { throw '无法核对空白测试工作区' }
    return $record
}

function Assert-TestWriteMode([string]$Label, [string]$Snapshot) {
    $control=Wait-TestControl '全局 Agent 写入默认行为'
    $actual=$control.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
    if ($actual -cne $Label -or (Get-TestWritePolicy) -cne $Snapshot) { throw "全局策略或版本不符，预期 $Label，界面显示 $actual" }
}

function Select-TestWriteMode([string]$Label) {
    $control=Wait-TestControl '全局 Agent 写入默认行为'
    $control.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()
    $item=Wait-TestControl $Label
    $item.GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Select()
}

function Assert-PolicyPreview([string]$Title, [string]$Snapshot) {
    $null=Wait-TestControl $Title
    $cancel=Wait-TestControl '取消'
    for ($i=0;$i -lt 20 -and !$cancel.Current.HasKeyboardFocus;$i++) { Start-Sleep -Milliseconds 50 }
    if (!$cancel.Current.HasKeyboardFocus -or (Get-TestWritePolicy) -cne $Snapshot) { throw "$Title 焦点或预览版本不符" }
}

function Test-GlobalWritePolicy {
    $initial=Get-TestWritePolicy
    if ($initial -notmatch '^([0-9]+)/disabled$') { throw '新工作区未禁写' }
    $saved=([long]$Matches[1]+1).ToString()+'/confirm'
    Invoke-TestButton 'MCP 管理'
    $null=Wait-TestControl 'MCP 导航'
    Invoke-TestButton '设置'
    Assert-TestWriteMode '禁止 Agent 写入' $initial
    Select-TestWriteMode '每次写入前确认'
    Assert-PolicyPreview '确认权限变化' $initial
    Invoke-TestButton '确认应用'
    $null=Wait-TestControl '全局设置已保存'
    Assert-TestWriteMode '每次写入前确认' $saved
    Invoke-TestButton '返回工作台'
    Wait-TestControl '全局 Agent 写入默认行为' -Absent
    Invoke-TestButton 'MCP 管理'
    $null=Wait-TestControl 'MCP 导航'
    Invoke-TestButton '设置'
    Assert-TestWriteMode '每次写入前确认' $saved
    foreach ($stage in '禁写预览','风险提醒','免确认预览') {
        if ($stage -eq '禁写预览') {
            Select-TestWriteMode '禁止 Agent 写入'
            Assert-PolicyPreview '确认权限变化' $saved
        } else {
            Select-TestWriteMode '默认允许'
            Assert-PolicyPreview '启用全局默认允许' $saved
            if ($stage -eq '免确认预览') {
                Invoke-TestButton '启用默认允许'
                Assert-PolicyPreview '确认权限变化' $saved
            }
        }
        Invoke-TestButton '取消'
        Wait-TestControl '取消' -Absent
        Assert-TestWriteMode '每次写入前确认' $saved
        Write-Output "PASS $stage 取消后策略和版本不变"
    }
    Invoke-TestButton '返回工作台'
    Stop-TestDesktop
    Start-TestDesktop
    Invoke-TestButton 'MCP 管理'
    $null=Wait-TestControl 'MCP 导航'
    Invoke-TestButton '设置'
    Assert-TestWriteMode '每次写入前确认' $saved
    Invoke-TestButton '返回工作台'
    Stop-TestDesktop
    if ((Get-TestWritePolicy) -cne $saved) { throw '退出后策略有变化' }
    Write-Output 'PASS 重启后逐次确认，策略版本仅增加一次，无密钥、连接和授权'
}

function Test-TransactionExit {
    Invoke-TestButton 'ExitDemo'
    Invoke-TestButton '新建查询'
    Invoke-TestButton '开始事务'
    $null=Wait-TestControl '回滚事务'
    $path=Join-Path $root 'ExitDemo.db'
    if (Test-ExclusiveRead $path) {throw '事务未持有测试库'}
    if (!$app.CloseMainWindow()) {throw '未能请求关闭窗口'}
    Assert-ExitCancelFocus '首次关闭'
    if (!$app.CloseMainWindow()) {throw '未能再次请求关闭窗口'}
    Start-Sleep -Milliseconds 300
    Assert-ExitCancelFocus '重复关闭'
    Invoke-TestButton '取消'
    Wait-TestControl '确认退出' -Absent
    $null=Wait-TestControl '回滚事务'
    if (Test-ExclusiveRead $path) {throw '取消后事务已关闭'}
    Write-Output 'PASS 重复关闭和取消后事务仍在'
    Invoke-TestButton '回滚事务'
    $null=Wait-TestControl '开始事务'
    if (!(Test-ExclusiveRead $path)) {throw '回滚后测试库仍被占用'}
    # 仅在本轮新建的 ExitDemo 内验证未提交写入随窗口退出回滚。
    Set-Content -LiteralPath '订单.sql' -Encoding utf8NoBOM -Value "INSERT INTO exit_probe VALUES(1) RETURNING 'ExitProbeInserted' AS marker;"
    Invoke-TestButton '打开 SQL 文件'
    python -X utf8 -B $helper $app.Id open
    if ($LASTEXITCODE) {throw '打开退出验证脚本失败'}
    $null=Wait-TestControl 'ExitDemo · 订单.sql'
    Invoke-TestButton '开始事务'
    $null=Wait-TestControl '回滚事务'
    Invoke-TestButton '运行全部'
    $null=Wait-TestControl 'ExitProbeInserted'
    $null=Wait-TestControl '回滚事务'
    if (!$app.CloseMainWindow()) {throw '未能请求带写入的事务退出'}
    Assert-ExitCancelFocus '带未提交写入关闭'
    Invoke-TestButton '确认退出'
    if (!$app.WaitForExit(15000) -or $app.ExitCode -ne 0) {throw '事务退出异常'}
    if (!(Test-ExclusiveRead $path)) {throw '退出后未释放测试库'}
}

function Test-ExclusiveRead([string]$Path) {
    try {
        $stream=[IO.File]::Open($Path, 'Open', 'Read', 'None')
        $stream.Dispose()
        return $true
    } catch [IO.IOException] {
        # 只将 ERROR_SHARING_VIOLATION 认作已占用，缺文件等其他错误直接抛出。
        if (($_.Exception.HResult -band 65535) -ne 32) { throw }
        return $false
    }
}

function Save-MemorySample([int]$Round,[string]$Phase) {
    $snapshot=Get-SessionMemorySnapshot $app $script:viewIdentity "第 $Round 轮 $Phase"
    $script:viewIdentity=$snapshot.identity
    $total=$snapshot.app+($snapshot.views | Measure-Object bytes -Sum).Sum
    $sample=[ordered]@{round=$Round;phase=$Phase;elapsed=$clock.Elapsed.TotalSeconds;rows=$Rows;idleSeconds=$IdleSeconds;idleEvery=$IdleEvery;app=$snapshot.app;views=$snapshot.views;total=$total}
    if ($snapshot.retry) { $sample.retry=$snapshot.retry }
    $sample.handles=$app.HandleCount
    if ($ObserveRecovery -or $LargeCatalog -or $TraceExport) {
        $sample.buildProcesses=@(Get-Process -Name cargo,rustc,makensis -ErrorAction SilentlyContinue).Count
        $sample.freeKiB=(Get-CimInstance Win32_OperatingSystem -Property FreePhysicalMemory).FreePhysicalMemory
    }
    if ($HandleTypes) { $sample.handleTypes=[WindowsSessionHandles]::Count($app.Handle) }
    $sample.filesOnly=$FilesOnly.IsPresent
    $sample.cancelOpen=$CancelOpen.IsPresent
    $sample.blankOnly=$BlankOnly.IsPresent
    $sample.threads=$app.Threads.Count
    if ($Phase -ne 'ready') {
        $sample.exclusiveRead=@(foreach ($path in $fixtures) { Test-ExclusiveRead $path })
    }
    $sample | ConvertTo-Json -Compress -Depth 4 | Add-Content -LiteralPath (Join-Path $root 'memory.jsonl')
    if ($sample.exclusiveRead -contains $false) {throw "第 $Round 轮 $Phase 仍占用数据库文件"}
    Write-Output ("第 {0} 轮 {1}，总专用内存 {2:N2} MiB，渲染进程 {3:N2} MiB" -f $Round,$Phase,($total/1MB),($snapshot.rendererBytes/1MB))
}

Push-Location -LiteralPath $root
try {
    if ($ReleaseSha256) {
        if ((Get-FileHash -LiteralPath $exe).Hash -ne $ReleaseSha256) { throw 'Release 程序摘要不符' }
        if (Get-Process -Name dbspoke,dbspoke-mcp -ErrorAction SilentlyContinue) { throw '已有 DBSpoke 进程' }
        $dataRoot=Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'com.dbspoke.desktop'
        $v1=Join-Path $dataRoot 'v1'
        if (((Get-Item -LiteralPath $dataRoot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-ChildItem -LiteralPath $dataRoot -Force -Filter v1)) { throw '需要普通应用目录且 v1 不存在' }
        $before=Get-DefaultState
        $null=New-Item -ItemType Directory -Path $work
        $null=New-Item -ItemType Junction -Path $v1 -Target $work
        $mapped=$true
    } else {
        python -B -c "import mmap,sys; f=open(sys.argv[1],'rb'); m=mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ); sys.exit(int(m.find(b'DBSPOKE_TEST_WORKSPACE_DIR')<0))" $exe
        if($LASTEXITCODE){throw '需要支持隔离工作区的调试程序'}
    }
    if ($ApprovalMcpSha256) {
        $null=Get-TestMapping
        if (Get-Process -Name dbspoke,dbspoke-mcp -ErrorAction SilentlyContinue) { throw '已有 DBSpoke 进程' }
        $runner=Join-Path $PSScriptRoot 'verify-windows-workbench.mjs'
        $scenario=if ($CheckFirstUse) { '--release-first-use' } elseif ($CheckSampleFiles) { '--release-files' } elseif ($CheckInspectorWeb) { '--release-inspector' } elseif ($CheckPermissionRetry) { '--release-retry' } elseif ($CheckPermissionConcurrency) { '--release-concurrency' } elseif ($CheckGroupScale) { "--release-group-$CheckGroupScale" } elseif ($CheckWriteRecovery) { '--release-recovery' } else { '--release-approval' }
        node $runner $exe 1 $scenario $root $v1 $ReleaseSha256 $ApprovalMcpSha256
        if ($LASTEXITCODE) {throw "安装包专项失败 $scenario"}
        return
    }
    Start-TestDesktop
    if ($CheckGlobalWrite) {
        Test-GlobalWritePolicy
        return
    }
    Stop-TestDesktop
    if (!(Test-Path -LiteralPath $webview -PathType Container)) {throw '未创建独立 WebView2 目录'}
    @'
import sqlite3, sys, uuid
from pathlib import Path
workspace = sqlite3.connect('file:work/workspace.sqlite3?mode=rw', uri=True)
assert workspace.execute('SELECT count(*) FROM profiles').fetchone() == (0,)
for name in ('DemoA','DemoB'):
    path = Path(name+'.db').resolve()
    db = sqlite3.connect(path)
    db.execute('CREATE TABLE orders(id INTEGER PRIMARY KEY, note TEXT, status TEXT)')
    if sys.argv[3] == 'True':
        for table in range(100):
            columns = ','.join(f'{name}_field_{table}_{column} TEXT' for column in range(200))
            db.execute(f'CREATE TABLE extra{table}({columns})')
    db.executemany('INSERT INTO orders VALUES(?,?,?)', ((i, f'{name}/{i}/'+'测试文本'*16, '已确认' if i%3==0 else '待处理') for i in range(1,int(sys.argv[1])+1)))
    db.commit()
    db.close()
    workspace.execute('INSERT INTO profiles(id,name,path,read_only) VALUES(?,?,?,1)',(str(uuid.uuid4()),name,str(path)))
if sys.argv[2] == 'True':
    path = Path('ExitDemo.db').resolve()
    probe = sqlite3.connect(path)
    probe.execute('CREATE TABLE exit_probe(id INTEGER PRIMARY KEY)')
    probe.close()
    workspace.execute('INSERT INTO profiles(id,name,path,read_only) VALUES(?,?,?,0)',(str(uuid.uuid4()),'ExitDemo',str(path)))
workspace.commit()
'@ | python -X utf8 -B - $Rows $CheckExit.IsPresent $LargeCatalog.IsPresent
    if ($LASTEXITCODE){throw '创建夹具失败'}
    $fixturesReady=$true
    $probeStage='启动和就绪采样'
    $fixtures=@('DemoA.db','DemoB.db') | ForEach-Object {Join-Path $root $_}
    foreach ($path in $fixtures) {
        $held=[IO.File]::OpenRead($path)
        try {
            if (Test-ExclusiveRead $path) {throw '独占读取未识别已占用文件'}
        } finally { $held.Dispose() }
        if (!(Test-ExclusiveRead $path)) {throw '释放对照句柄后仍无法独占读取'}
    }
    Write-Output 'PASS 两个文件持有读句柄时独占读取均被拒绝，释放后均可读取'
    Start-TestDesktop
    $null=Wait-TestControl 'DemoA'
    Save-MemorySample 0 'ready'
    for($round=1;$round -le $Rounds;$round++){
        $tabs=@()
        foreach($name in 'DemoA','DemoB'){
            $probeStage="新建查询 $name"
            Invoke-TestButton $name
            Invoke-TestButton '新建查询'
            $blank=$name+' · SQL 查询 '+(2*($round-1)+1+[int]($name -eq 'DemoB'))
            $n=$null
            $null=Wait-TestControl $blank
            Assert-CleanBlankTab '新建后'
            for($n=1;!$BlankOnly -and $n -le 8;$n++){
                $probeStage="打开文件 $name"
                Assert-CleanBlankTab '打开前'
                if ($CancelOpen) {
                    Save-DialogSample 'before'
                    Invoke-TestButton '打开 SQL 文件'
                    python -X utf8 -B $helper $app.Id dismiss
                    if($LASTEXITCODE){throw '取消打开文件失败'}
                    $null=Wait-TestControl '打开 SQL 文件'
                    Assert-CleanBlankTab '取消打开后'
                    Save-DialogSample 'after'
                    continue
                }
                $tab=$name+' · 订单.sql'
                if($n -gt 1){$tab+=" ($n)"}
                $tabs+=$tab
                $delta=16*($round-1)+$tabs.Count
                Set-Content -LiteralPath '订单.sql' -Encoding utf8NoBOM -Value "SELECT id,note,status,'Result-$delta-' || id AS marker FROM orders ORDER BY id;"
                Invoke-TestButton '打开 SQL 文件'
                python -X utf8 -B $helper $app.Id open
                if($LASTEXITCODE){throw '文件对话框失败'}
                $null=Wait-TestControl $tab
                Assert-CleanBlankTab '打开后'
                Wait-TestControl '查询结果表格' -Absent
                if ($FilesOnly) { continue }
                $probeStage="执行查询 $name Result-$delta"
                if ($CheckSqlText) { Assert-SyntheticSql '执行前' }
                Invoke-TestButton '运行全部'
                $null=Wait-TestControl '查询结果表格'
                $probeStage="等待首行 $name Result-$delta"
                $null=Wait-TestControl "Result-$delta-1"
                if ($CheckSqlText) { Assert-SyntheticSql '结果后' }
                Assert-CleanBlankTab '查询后'
            }
            $n=$null
            $probeStage="关闭空白查询 $name"
            Assert-CleanBlankTab '关闭前'
            Invoke-TestButton "关闭 $blank"
            Wait-TestControl $blank -Absent
        }
        for($step=1;!$FilesOnly -and $step -le 48;$step++){
            $index=15-($step % 16)
            $delta=16*($round-1)+$index+1
            $probeStage="切换标签 $step Result-$delta"
            Invoke-TestButton $tabs[$index]
            $null=Wait-TestControl "Result-$delta-1"
        }
        $probeStage='加载后采样'
        Save-MemorySample $round 'loaded'
        $exportRound=$CheckEveryExport -or ($CheckExport -and $round -eq $Rounds)
        if ($exportRound) {
            $probeStage='导出文件'
            Test-FileExport
        }
        $probeStage='关闭结果标签'
        if (!$CancelOpen -and !$BlankOnly) {
            if ($FilesOnly) { Invoke-TestButton $tabs[-1] }
            Invoke-TestButton '关闭其他空闲标签'
            Wait-TestControl $tabs[0] -Absent
            if ($exportRound) { Invoke-TestButton '关闭 DemoB · 副本.sql' }
            else { Invoke-TestButton ('关闭 '+$tabs[-1]) }
        }
        Wait-TestControl '工作区标签' -Absent
        Wait-TestControl '查询结果表格' -Absent
        if ($CheckEveryExport -and $round -lt $Rounds) {
            # 保留每轮文件，下一轮仍走相同的另存路径。末轮沿用单次导出的文件名。
            foreach ($file in '副本.sql','visible.csv') {
                Rename-Item -LiteralPath (Join-Path $root $file) -NewName "$round-$file"
            }
        }
        Start-Sleep -Seconds 2
        $probeStage='关闭后与空闲采样'
        Save-MemorySample $round 'closed'
        if ($round -eq $Rounds -or ($IdleEvery -and $round % $IdleEvery -eq 0)) {
            if($IdleSeconds -gt 30){
                Start-Sleep -Seconds 30
                Save-MemorySample $round 'idle30'
                Start-Sleep -Seconds ($IdleSeconds-30)
            } else {Start-Sleep -Seconds $IdleSeconds}
            Save-MemorySample $round 'idle'
            if ($ObserveRecovery -and $round -eq $Rounds) {
                $previous = $IdleSeconds
                foreach ($seconds in 120,300,600) {
                    Start-Sleep -Seconds ($seconds - $previous)
                    Save-MemorySample $round "idle$seconds"
                    $previous = $seconds
                }
            }
        }
    }
    $round=$Rounds
    $probeStage='退出桌面'
    if ($CheckExit) { Test-TransactionExit } else { Stop-TestDesktop }
    $desktopCompleted=$true
    if ($CheckEveryExport) { $dataArgs+='--check-every-export' }
    elseif ($CheckExport) { $dataArgs+='--check-export' }
    python -X utf8 -B $dataCheck @dataArgs --memory $IdleSeconds $IdleEvery
    if ($LASTEXITCODE) { throw '长会话数据核对失败' }
} finally {
    try {
        if($app -and !$app.HasExited){$app.Kill();$app.WaitForExit()}
        if ($mapped) {
            (Get-TestMapping).Delete()
            if ((Get-DefaultState) -cne $before) {throw '默认目录或原工作区摘要发生变化'}
            Write-Output 'PASS 临时映射已移除，默认目录清单与原工作区摘要一致'
        }
        if ($fixturesReady -and !$desktopCompleted) {
            # 保留原始桌面失败。即使诊断本身失败，也不得覆盖它。
            try {
                $context=[ordered]@{round=$round; stage=$probeStage; fileIndex=$n}
                Write-Output ("中断诊断 " + ($context | ConvertTo-Json -Compress))
                python -X utf8 -B $dataCheck @dataArgs --interrupted --memory $IdleSeconds $IdleEvery
                if ($LASTEXITCODE) { Write-Warning '中断后数据核对失败，请复查测试目录' }
            } catch { Write-Warning "中断后数据核对异常，$($_.Exception.Message)" }
        }
    } finally { Pop-Location }
}

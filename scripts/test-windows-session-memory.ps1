# 模拟 CIM 进程树，不启动桌面或访问用户工作区。
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'windows-session-memory.ps1')

function New-TestView([int]$Id, [int]$Parent, [string]$Command, $Size) {
    [pscustomobject]@{ProcessId=[uint32]$Id;ParentProcessId=[uint32]$Parent;CommandLine=$Command;PrivatePageCount=$Size}
}
function Get-CimInstance($ClassName,$Filter,$Property,$ErrorAction) {
    if ($ClassName -ne 'Win32_Process' -or $ErrorAction -ne 'Stop') { throw '查询参数错误' }
    if ($Filter -eq 'ProcessId=4') {
        if ($case -eq 'live') { return @{ProcessId=4} }
        if ($case -eq 'unknown') { throw '复查失败' }
        return
    }
    if ($Filter -like '*(ParentProcessId=1)') {
        $script:attempt++
        if ($script:attempt -gt 2) { throw '超出重采次数' }
        $id=if ($case -eq 'browser' -and $script:attempt -eq 2) { 7 } else { 2 }
        New-TestView $id 1 'private' (10*$script:attempt)
    } elseif ($Filter -match '\(ParentProcessId=([27])\)$') {
        $parent=[int]$Matches[1]
        $id=if ($case -eq 'renderer' -and $script:attempt -eq 2) { 8 } else { 3 }
        if ($case -ne 'missingRenderer') { New-TestView $id $parent 'private --type=renderer' 30 }
        if ($case -eq 'normal') { return }
        if ($script:attempt -eq 1 -or $case -eq 'twice') {
            if ($case -eq 'memory') { New-TestView 4 $parent 'private --type=utility' $null }
            else { New-TestView 4 $parent '' 100 }
            if ($case -eq 'debug') { New-TestView 5 $parent 'private --remote-debugging-port=0' 50 }
            if ($case -eq 'duplicate') { New-TestView 3 $parent 'private --type=utility' 50 }
        } elseif ($case -eq 'reuse') { New-TestView 4 $parent 'private --type=utility' 40 }
        else { New-TestView 5 $parent 'private --type=utility' 50 }
    }
}
$cases=[ordered]@{normal='';command='';memory='';live='进程仍存在';unknown='复查失败';twice='多次缺少';
    browser='已更换';renderer='已更换';previous='已更换';debug='远程调试';duplicate='进程树异常';
    missingRenderer='缺少唯一';reuse='再次出现';exited='桌面进程已退出'}
foreach ($case in $cases.Keys) {
    $script:attempt=0
    $app=[pscustomobject]@{Id=1;HasExited=($case -eq 'exited');PrivateMemorySize64=60}
    $app | Add-Member ScriptMethod Refresh {}
    $previous=if ($case -eq 'previous') { @{browser=2;renderer=9} }
    $warnings=@()
    $message=''
    try {
        $output=@(Get-SessionMemorySnapshot $app $previous '第 2 轮 closed' 3>&1)
        $warnings=@($output | Where-Object { $_ -is [System.Management.Automation.WarningRecord] })
        $snapshot=$output[-1]
    } catch { $message=$_.Exception.Message }
    if ("$message $warnings" -cmatch 'private|--remote') { throw '泄露命令行' }
    if ($cases[$case]) {
        if ($message -notmatch $cases[$case]) { throw "$case 意外结果 $message" }
    } else {
        if ($message) { throw "$case $message" }
        if ($snapshot.app -ne 60 -or $snapshot.rendererBytes -ne 30) { throw '分项错误' }
        if ($case -eq 'normal') {
            if ($script:attempt -ne 1 -or $warnings.Count -or $snapshot.retry) { throw '无故重采' }
        } else {
            $field=if ($case -eq 'command') { 'CommandLine' } else { 'PrivatePageCount' }
            if ($script:attempt -ne 2 -or $warnings.Count -ne 1 -or $warnings[0] -notmatch '第 2 轮 closed' -or
                $snapshot.retry.id -ne 4 -or $snapshot.retry.field -ne $field -or $snapshot.retry.Count -ne 2 -or
                ($snapshot.views.id -join ',') -ne '2,3,5' -or ($snapshot.views.bytes -join ',') -ne '20,30,50') { throw '重采结果错误' }
        }
    }
    Write-Output "PASS $case"
}

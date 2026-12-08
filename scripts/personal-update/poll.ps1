param(
    [Parameter(Mandatory)][string]$Python,
    [Parameter(Mandatory)][string]$Repository,
    [Parameter(Mandatory)][string]$State
)
$ErrorActionPreference = 'Stop'

function Send-UpdateNotice([string]$Message) {
    Add-Type -AssemblyName System.Windows.Forms
    $icon = [System.Windows.Forms.NotifyIcon]::new()
    try {
        $icon.Icon = [System.Drawing.SystemIcons]::Information
        $icon.Visible = $true
        $icon.ShowBalloonTip(10000, 'Клава не виновата', $Message, 'Info')
        Start-Sleep -Seconds 10
    } finally {
        $icon.Dispose()
    }
}

$notice = Join-Path $State 'last-notice.txt'
$deliveryNotice = Join-Path $State 'last-download.txt'
$deliveryCode = 0
$env:PYTHONIOENCODING = 'utf-8'
try {
    $shell = New-Object -ComObject Shell.Application
    $downloads = $shell.NameSpace('shell:Downloads').Self.Path
    $folder = Join-Path $downloads 'Клава не виновата'
    $result = & $Python (Join-Path $PSScriptRoot 'deliver.py') $folder
    if ($LASTEXITCODE -ne 0) { throw 'Artifact verification failed' }
    if ($result) {
        $installer = $result | ConvertFrom-Json
        $proof = Get-Content -LiteralPath (Join-Path (Split-Path -LiteralPath $installer) 'verification.json') -Raw | ConvertFrom-Json
        $key = "$($proof.run_id)/$($proof.attempt)/$($proof.sha256)/$PSScriptRoot"
        $shortcut = Join-Path $folder "Установить Клаву $($proof.version).lnk"
        if (!(Test-Path -LiteralPath $shortcut) -or !(Test-Path -LiteralPath $deliveryNotice) -or
            (Get-Content -LiteralPath $deliveryNotice -Raw).Trim() -ne $key) {
            # WScript.Shell cannot save a .lnk under a Cyrillic path on some
            # Windows system locales. The filesystem API preserves the name.
            $tmpLink = Join-Path $State ([guid]::NewGuid().ToString() + '.lnk')
            try {
                $wsh = New-Object -ComObject WScript.Shell
                $link = $wsh.CreateShortcut($tmpLink)
                $link.TargetPath = (Get-Process -Id $PID).Path
                $argsText = '-NoProfile -File "' + (Join-Path $PSScriptRoot 'start-update.ps1') +
                    '" -Python "' + $Python + '" -RunDirectory ' + (Split-Path (Split-Path $installer) -Leaf) +
                    ' -InstallerName ' + $proof.file + ' -Digest ' + $proof.sha256 + ' -BaseVersion ' + $proof.base.Substring(1)
                $link.Arguments = $argsText
                $link.Save()
                if ($wsh.CreateShortcut($tmpLink).Arguments -ne $argsText) { throw 'Shortcut verification failed' }
                [IO.File]::Copy($tmpLink, $shortcut + '.pending', $true)
                [IO.File]::Move($shortcut + '.pending', $shortcut, $true)
            } finally {
                if ([IO.File]::Exists($tmpLink)) { [IO.File]::Delete($tmpLink) }
            }
            Send-UpdateNotice "Готова к установке версия $($proof.version). Ярлык «Установить Клаву» — в Загрузках, папка «Клава не виновата»."
            Set-Content -LiteralPath $deliveryNotice -Value $key -Encoding UTF8
        }
    }
} catch {
    $deliveryCode = 1
    Set-Content -LiteralPath (Join-Path $State 'download-error.txt') -Value (
        '{0}: {1}, line {2}' -f (Get-Date -Format o), $_.Exception.Message, $_.InvocationInfo.ScriptLineNumber)
    if (!(Test-Path -LiteralPath $deliveryNotice) -or (Get-Content -LiteralPath $deliveryNotice -Raw).Trim() -ne 'failed') {
        Send-UpdateNotice 'Доставка установщика не завершилась. Проверка повторится по расписанию.'
        Set-Content -LiteralPath $deliveryNotice -Value 'failed' -Encoding UTF8
    }
}
try {
    New-Item -ItemType Directory -Path $State -Force | Out-Null
    & $Python (Join-Path $PSScriptRoot 'watch.py') --repo $Repository --state $State --review
    if ($LASTEXITCODE -ne 0) { throw 'Review failed' }
    $status = Get-Content -LiteralPath (Join-Path $State 'status.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($status.status -eq 'already-in-release') { exit $deliveryCode }
    $key = 'review-v2/' + $status.base + '/' + $status.upstream
    if ((Test-Path -LiteralPath $notice) -and (Get-Content -LiteralPath $notice -Raw).Trim() -eq $key) { exit $deliveryCode }
    if ($status.status -eq 'needs-review') {
        Send-UpdateNotice "Handy $($status.upstream_tag): для подготовки сборки нужен разбор конфликта. $($status.report)"
    } else {
        Send-UpdateNotice "Handy $($status.upstream_tag): локальный разбор обновления готов. $($status.report)"
    }
    Set-Content -LiteralPath $notice -Value $key -Encoding UTF8
} catch {
    if (!(Test-Path -LiteralPath $notice) -or (Get-Content -LiteralPath $notice -Raw).Trim() -ne 'failed') {
        Send-UpdateNotice 'Проверка обновления не завершилась. Следующая попытка по расписанию.'
        Set-Content -LiteralPath $notice -Value 'failed' -Encoding UTF8
    }
    exit 1
}
exit $deliveryCode

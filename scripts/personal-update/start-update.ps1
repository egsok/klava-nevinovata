param(
    [Parameter(Mandatory)][string]$Python,
    [Parameter(Mandatory)][ValidatePattern('^[0-9]+-[0-9]+$')][string]$RunDirectory,
    [Parameter(Mandatory)][ValidatePattern('^klava-nevinovata_[0-9]+\.[0-9]+\.[0-9]+-[0-9]+_x64-setup\.exe$')][string]$InstallerName,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Digest,
    [Parameter(Mandatory)][string]$BaseVersion
)
$ErrorActionPreference = 'Stop'
$root = Join-Path $env:LOCALAPPDATA 'HandyUpdateMonitor'
$lock = $null
$child = $null
function Assert-Idle {
    if (Get-Process -Name handy -ErrorAction SilentlyContinue) {
        throw 'Сначала выйди из Клавы через меню в трее, затем снова открой ярлык установки.'
    }
    if (Get-Process -Name obs-ffmpeg-mux -ErrorAction SilentlyContinue) {
        throw 'Идёт запись OBS. Открой ярлык после завершения записи.'
    }
}
try {
    $downloads = (New-Object -ComObject Shell.Application).NameSpace('shell:Downloads').Self.Path
    $Installer = Join-Path $downloads 'Клава не виновата' $RunDirectory $InstallerName
    $lock = [IO.File]::Open((Join-Path $root 'manual-install.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
    Assert-Idle
    $app = Join-Path $env:LOCALAPPDATA 'klava-nevinovata'
    if ((Test-Path -LiteralPath (Join-Path $app 'portable')) -or
        (Get-Item -LiteralPath (Join-Path $app 'handy.exe')).VersionInfo.ProductVersion -ne $BaseVersion) {
        throw 'Текущая установка отличается от версии, для которой проверен этот переход.'
    }
    if ((Get-FileHash -LiteralPath $Installer).Hash -ne $Digest) { throw 'Контрольная сумма установщика изменилась.' }
    $os = Get-CimInstance Win32_OperatingSystem
    if ($os.FreePhysicalMemory/1MB -lt 8 -or $os.FreeVirtualMemory/1MB -lt 16) { throw 'Недостаточно свободной памяти для проверки резервной копии.' }
    $backups = Join-Path $root 'backups'
    New-Item -ItemType Directory -Path $backups -Force | Out-Null
    $destination = Join-Path $backups ([guid]::NewGuid().ToString())
    $profile = Join-Path $env:APPDATA 'ru.egorsokolov.klava-nevinovata'
    Write-Host 'Создаю и проверяю резервную копию настроек, истории и записей…'
    Write-Host 'Пока идёт проверка, оставьте это окно открытым. Его можно свернуть.'
    $start = [Diagnostics.ProcessStartInfo]::new($Python)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    foreach ($arg in @((Join-Path $PSScriptRoot 'backup.py'), $profile, $destination)) { $start.ArgumentList.Add($arg) }
    $child = [Diagnostics.Process]::Start($start)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!$child.WaitForExit(5000)) {
        Assert-Idle
        # Write-Progress drew Cyrillic as '????' in the console; a plain line does not.
        Write-Host -NoNewline ("`rПроверка резервной копии: прошло {0:mm\:ss}" -f $timer.Elapsed)
    }
    Write-Host ''
    if ($child.ExitCode -ne 0 -or !(Test-Path -LiteralPath (Join-Path $destination 'verified.json'))) {
        throw 'Проверка восстановления копии не прошла. Установка остановлена.'
    }
    # Old copies go only when the new verified copy holds all their history
    # and recordings (backup.py prune). A failure here never blocks the update.
    try {
        $report = & $Python (Join-Path $PSScriptRoot 'backup.py') --prune $backups | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0) { throw "код $LASTEXITCODE" }
        if ($report.deleted.Count) {
            Write-Host ("Удалено старых резервных копий: {0}, освобождено {1:N1} ГБ." -f $report.deleted.Count, ($report.freed_bytes / 1GB))
        }
        foreach ($kept in $report.kept) {
            Write-Host ("Старая копия оставлена: в новой нет записей истории — {0}, файлов записей — {1}. Папка: {2}" -f
                $kept.missing_history, $kept.missing_wav, $kept.path)
        }
    } catch {
        Write-Host "Старые резервные копии не проверены ($($_.Exception.Message)), оставлены как есть."
    }
    Assert-Idle
    Write-Host 'Резервная копия проверена. Открываю мастер установки.'
    $setup = Start-Process -FilePath $Installer -ArgumentList '/UPDATE' -PassThru
    Write-Host 'Продолжайте в окне установщика. После завершения мастера это окно можно закрыть.'
    $setup.WaitForExit()
    if ($setup.ExitCode -ne 0) { throw "Установщик завершился с кодом $($setup.ExitCode)." }
    Write-Host 'Мастер установки завершил работу. Это окно можно закрыть.'
} catch {
    if ($child -and !$child.HasExited) { $child.Kill($true); $child.WaitForExit() }
    Add-Type -AssemblyName System.Windows.Forms
    [void][System.Windows.Forms.MessageBox]::Show($_.Exception.Message, 'Обновление Клавы')
    exit 1
} finally {
    if ($lock) { $lock.Dispose() }
}

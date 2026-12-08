[CmdletBinding(SupportsShouldProcess)]
param([Parameter(Mandatory)][string]$Repository, [datetime]$At = '12:00', [switch]$Refresh)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath $Repository).Path
$python = (Get-Command python.exe -ErrorAction Stop).Source
$version = & $python --version
if ($LASTEXITCODE -ne 0 -or $version -notmatch '^Python (\d+\.\d+)' -or [version]$Matches[1] -lt [version]'3.11') { throw 'Python 3.11 or later is required' }
$taskName = 'Handy personal upstream check'
$root = Join-Path $env:LOCALAPPDATA 'HandyUpdateMonitor'
$state = Join-Path $root 'state'
$pwsh = (Get-Command pwsh.exe -ErrorAction Stop).Source
if (!$PSCmdlet.ShouldProcess($taskName, "Schedule a daily subscription-based review at $($At.ToShortTimeString())")) { return }
$existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
if ($existing -and (!$Refresh -or $existing.Actions.Count -ne 1 -or
        !$existing.Actions[0].Arguments.Contains('-File "' + $root + '\'))) { throw 'Task already exists' }
$files = 'watch.py','poll.ps1','deliver.py','collect.py','start-update.ps1','backup.py','profile_check.py'
$revision = ($files | ForEach-Object { (Get-FileHash (Join-Path $PSScriptRoot $_)).Hash.Substring(0,10) }) -join '-'
$runtime = Join-Path $root $revision
New-Item -ItemType Directory -Force -Path $runtime,$state | Out-Null
foreach ($file in $files) { Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $runtime }
$arguments = '-NoProfile -NonInteractive -WindowStyle Hidden -File "' + (Join-Path $runtime 'poll.ps1') +
    '" -Python "' + $python + '" -Repository "' + $repo + '" -State "' + $state + '"'
$action = New-ScheduledTaskAction -Execute $pwsh -Argument $arguments
$trigger = New-ScheduledTaskTrigger -Daily -At $At
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 45)
$user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force:([bool]$existing)

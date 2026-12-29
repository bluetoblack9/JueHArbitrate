param(
    [Parameter(Mandatory = $true)]
    [string] $ArbitrateExe,
    [string] $TaskName = 'arbitrate cron tick'
)

$ErrorActionPreference = 'Stop'
if ($ArbitrateExe -notmatch '^(?:[A-Za-z]:[\\/]|\\\\)' -or
    -not (Test-Path -LiteralPath $ArbitrateExe -PathType Leaf)) {
    throw 'Supply the absolute path to arbitrate.exe.'
}

$action = New-ScheduledTaskAction -Execute $ArbitrateExe -Argument 'cron tick'
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) `
    -RepetitionInterval (New-TimeSpan -Minutes 1)
$userId = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $userId -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings

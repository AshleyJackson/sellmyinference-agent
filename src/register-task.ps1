$ErrorActionPreference = 'Stop'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType S4U -RunLevel Limited
$action = New-ScheduledTaskAction -Execute $env:SMI_TASK_EXE -Argument ('service-worker "{0}"' -f $env:SMI_TASK_CONFIG)
$trigger = New-ScheduledTaskTrigger -AtStartup
$recheck = New-ScheduledTaskTrigger -Once -At ((Get-Date).AddMinutes(15)) -RepetitionInterval (New-TimeSpan -Minutes 15)
$settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1)
$name = $env:SMI_TASK_NAME
Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Trigger @($trigger,$recheck) -Settings $settings -Force | Out-Null
if ((Get-ScheduledTask -TaskName $name).State -eq 'Running') {
    Stop-ScheduledTask -TaskName $name
}
Start-ScheduledTask -TaskName $name

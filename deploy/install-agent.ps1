# Installs the rbackup agent on Windows (run elevated): the binary in Program Files, enrollment,
# and a scheduled task that runs the agent as SYSTEM from boot and starts it again when it exits
# (after a self-update, or a crash).
#   .\install-agent.ps1 -Exe .\rbackup.exe -Server http://<server>:8470 -Token <token>
# Run again with only -Exe to update the binary. Uninstall:
#   Unregister-ScheduledTask rbackup-agent -Confirm:$false; Stop-Process -Name rbackup
#   then delete "$env:ProgramFiles\rbackup" and "$env:ProgramData\rbackup"
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Server,
    [string]$Token
)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:ProgramFiles 'rbackup'
New-Item -ItemType Directory -Force $dir | Out-Null
Stop-ScheduledTask -TaskName rbackup-agent -ErrorAction SilentlyContinue
Get-Process rbackup -ErrorAction SilentlyContinue | Stop-Process -Force
Copy-Item $Exe (Join-Path $dir 'rbackup.exe') -Force
$bin = Join-Path $dir 'rbackup.exe'
# agent key and file lists: SYSTEM and Administrators only (ProgramData lets Users read)
$data = 'C:\ProgramData\rbackup'
New-Item -ItemType Directory -Force $data | Out-Null
icacls $data /inheritance:r /remove:g '*S-1-5-32-545' '*S-1-5-11' '*S-1-1-0' '*S-1-3-0' /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' /Q | Out-Null
if ($LASTEXITCODE) { throw 'setting permissions on C:\ProgramData\rbackup failed' }
# files from earlier installs inherit the new permissions
Get-ChildItem $data | ForEach-Object {
    icacls $_.FullName /reset /T /Q | Out-Null
    if ($LASTEXITCODE) { throw "resetting permissions on $($_.FullName) failed" }
}
if ($Server) {
    & $bin enroll $Server $Token
    if ($LASTEXITCODE) { throw 'enroll failed' }
}
$loop = "while (`$true) { & '$bin' agent; Start-Sleep 10 }"
$action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -Command `"$loop`""
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -Priority 7
Register-ScheduledTask -TaskName rbackup-agent -Action $action -Trigger (New-ScheduledTaskTrigger -AtStartup) `
    -Settings $settings -User 'SYSTEM' -RunLevel Highest -Force | Out-Null
Start-ScheduledTask -TaskName rbackup-agent
Write-Output "rbackup agent installed and started (scheduled task rbackup-agent)"

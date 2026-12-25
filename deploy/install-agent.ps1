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
# Owner and permissions of $path back to the default (inherited), then the same for what is inside:
# top down, so that nobody can add to a folder that is already done, and never through a link.
function Reset-Permission([string]$path, [string[]]$grant) {
    $item = Get-Item -LiteralPath $path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "$path is a link: remove it, then run this again" }
    icacls $path /setowner '*S-1-5-32-544' /Q | Out-Null
    if ($LASTEXITCODE) { throw "taking over $path failed" }
    icacls $path /reset /Q | Out-Null
    if ($LASTEXITCODE) { throw "resetting permissions on $path failed" }
    if ($grant) {
        icacls $path /inheritance:r /grant:r $grant /Q | Out-Null
        if ($LASTEXITCODE) { throw "setting permissions on $path failed" }
    }
    if ($item.PSIsContainer) { Get-ChildItem -LiteralPath $path -Force | ForEach-Object { Reset-Permission $_.FullName } }
}
# agent key and file lists: SYSTEM and Administrators only (ProgramData lets Users read, and create
# this folder before the first install)
$data = 'C:\ProgramData\rbackup'
New-Item -ItemType Directory -Force $data | Out-Null
Reset-Permission $data '*S-1-5-18:(OI)(CI)F', '*S-1-5-32-544:(OI)(CI)F'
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

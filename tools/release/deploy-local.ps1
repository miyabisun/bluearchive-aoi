# Safely replaces the local installed bluearchive-aoi.exe with a freshly built
# release binary and restarts it detached from the caller's Job Object.
param(
  [string]$SourceExe = '',
  [string]$TargetExe = '',
  [int]$McpPort = 4731,
  [int]$WaitSeconds = 15,
  [switch]$SkipMcpCheck
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if ([string]::IsNullOrWhiteSpace($SourceExe)) {
  $SourceExe = Join-Path $root 'target\release\bluearchive-aoi.exe'
}
if ([string]::IsNullOrWhiteSpace($TargetExe)) {
  $TargetExe = Join-Path $env:LOCALAPPDATA 'Programs\bluearchive-aoi\bluearchive-aoi.exe'
}

$sourceFull = [IO.Path]::GetFullPath($SourceExe)
$targetFull = [IO.Path]::GetFullPath($TargetExe)
$targetDir = Split-Path -Parent $targetFull

if (-not (Test-Path -LiteralPath $sourceFull)) {
  throw "Source executable not found: $sourceFull"
}
if (-not (Test-Path -LiteralPath $targetDir)) {
  New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
}

$sourceHash = (Get-FileHash -LiteralPath $sourceFull -Algorithm SHA256).Hash.ToLowerInvariant()

function Get-RunningTargetProcesses {
  param([string]$ExePath)
  $all = @(Get-CimInstance Win32_Process -Filter "Name='bluearchive-aoi.exe'" -ErrorAction SilentlyContinue)
  return @($all | Where-Object {
    $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath).Equals($ExePath, [StringComparison]::OrdinalIgnoreCase))
  })
}

# Stop any running instance of the target executable gracefully, then force if needed.
$running = @(Get-RunningTargetProcesses -ExePath $targetFull)
if ($running.Count -gt 0) {
  foreach ($procInfo in $running) {
    $p = Get-Process -Id $procInfo.ProcessId -ErrorAction SilentlyContinue
    if ($p -and $p.MainWindowHandle -ne [IntPtr]::Zero) {
      $null = $p.CloseMainWindow()
    }
  }
  $graceDeadline = (Get-Date).AddSeconds(5)
  while ((@(Get-RunningTargetProcesses -ExePath $targetFull)).Count -gt 0 -and (Get-Date) -lt $graceDeadline) {
    Start-Sleep -Milliseconds 200
  }
  $stillRunning = @(Get-RunningTargetProcesses -ExePath $targetFull)
  foreach ($procInfo in $stillRunning) {
    Stop-Process -Id $procInfo.ProcessId -Force -ErrorAction SilentlyContinue
  }
  $stopDeadline = (Get-Date).AddSeconds(10)
  while ((@(Get-RunningTargetProcesses -ExePath $targetFull)).Count -gt 0 -and (Get-Date) -lt $stopDeadline) {
    Start-Sleep -Milliseconds 200
  }
  if ((@(Get-RunningTargetProcesses -ExePath $targetFull)).Count -gt 0) {
    throw "Timed out waiting for existing process to exit: $targetFull"
  }
}

# Swap the executable with rollback on rename failure and remove any .old file.
$newPath = [IO.Path]::ChangeExtension($targetFull, '.new')
$oldPath = [IO.Path]::ChangeExtension($targetFull, '.old')

Remove-Item -LiteralPath $newPath -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $oldPath -Force -ErrorAction SilentlyContinue
Copy-Item -LiteralPath $sourceFull -Destination $newPath -Force

$movedOld = $false
if (Test-Path -LiteralPath $targetFull) {
  Move-Item -LiteralPath $targetFull -Destination $oldPath -Force
  $movedOld = $true
}

try {
  Move-Item -LiteralPath $newPath -Destination $targetFull -Force
} catch {
  if ($movedOld -and (Test-Path -LiteralPath $oldPath) -and -not (Test-Path -LiteralPath $targetFull)) {
    Move-Item -LiteralPath $oldPath -Destination $targetFull -Force -ErrorAction SilentlyContinue
  }
  throw
}

if (Test-Path -LiteralPath $oldPath) {
  Remove-Item -LiteralPath $oldPath -Force
}

$targetHash = (Get-FileHash -LiteralPath $targetFull -Algorithm SHA256).Hash.ToLowerInvariant()
if ($targetHash -ne $sourceHash) {
  throw "Deployed SHA-256 mismatch: expected $sourceHash, got $targetHash"
}

# Launch detached from the caller's Job Object in the interactive user session.
# Passing the exe path to explorer.exe delegates to the running desktop shell
# process (outside any terminal/agent Job Object). If that does not start the
# process (e.g., no desktop shell), fall back to a temporary interactive
# Scheduled Task, which spawns via the Task Scheduler service.
function Start-DetachedProcess {
  param([string]$ExePath, [string]$WorkingDir)
  $explorer = @(Get-Process -Name 'explorer' -ErrorAction SilentlyContinue)
  if ($explorer.Count -gt 0) {
    Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$ExePath`"" | Out-Null
    $probeDeadline = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $probeDeadline) {
      if ((@(Get-RunningTargetProcesses -ExePath $ExePath)).Count -gt 0) { return }
      Start-Sleep -Milliseconds 200
    }
  }

  $taskName = "bluearchive-aoi-launch-$([Guid]::NewGuid().ToString('N'))"
  try {
    $action = New-ScheduledTaskAction -Execute $ExePath -WorkingDirectory $WorkingDir
    $userId = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    $principal = New-ScheduledTaskPrincipal -UserId $userId -LogonType Interactive -RunLevel Limited
    Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Force | Out-Null
    Start-ScheduledTask -TaskName $taskName
    $taskDeadline = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $taskDeadline) {
      if ((@(Get-RunningTargetProcesses -ExePath $ExePath)).Count -gt 0) { break }
      Start-Sleep -Milliseconds 200
    }
  } finally {
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
  }
}

Start-DetachedProcess -ExePath $targetFull -WorkingDir $targetDir

$deadline = (Get-Date).AddSeconds($WaitSeconds)
$started = @()
while ((Get-Date) -lt $deadline) {
  $started = @(Get-RunningTargetProcesses -ExePath $targetFull)
  if ($started.Count -gt 0) { break }
  Start-Sleep -Milliseconds 250
}
if ($started.Count -eq 0) {
  throw "Deployed process did not start within ${WaitSeconds}s: $targetFull"
}

$mcpVersion = ''
if (-not $SkipMcpCheck) {
  $initBody = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"deploy-local","version":"1"}}}'
  while ((Get-Date) -lt $deadline) {
    try {
      $resp = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$McpPort/mcp" -ContentType 'application/json' -Body $initBody -TimeoutSec 2
      if ($resp -and $resp.result -and $resp.result.serverInfo -and $resp.result.serverInfo.version) {
        $mcpVersion = [string]$resp.result.serverInfo.version
        break
      }
    } catch {
      Start-Sleep -Milliseconds 300
    }
  }
  if ([string]::IsNullOrWhiteSpace($mcpVersion)) {
    throw "MCP server on 127.0.0.1:$McpPort did not respond within ${WaitSeconds}s"
  }
}

Write-Output "Deployed: $targetFull"
Write-Output "PID: $(($started | ForEach-Object { $_.ProcessId }) -join ', ')"
Write-Output "SHA-256: $targetHash"
if ($mcpVersion) {
  Write-Output "MCP serverInfo.version: $mcpVersion"
}

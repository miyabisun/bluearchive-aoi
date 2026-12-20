# Safely replaces the local installed bluearchive-aoi.exe with a freshly built
# release binary and restarts it on WinSta0\Default detached from the caller's Job Object.
param(
  [string]$SourceExe = '',
  [string]$TargetExe = '',
  [int]$McpPort = 4731,
  [int]$WaitSeconds = 15,
  [switch]$SkipMcpCheck
)

$ErrorActionPreference = 'Stop'

if (-not ('BlueArchiveAoiInteractiveLauncher' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class BlueArchiveAoiInteractiveLauncher
{
    private const uint CREATE_BREAKAWAY_FROM_JOB = 0x01000000;
    private const uint EXTENDED_STARTUPINFO_PRESENT = 0x00080000;
    private const uint PROCESS_CREATE_PROCESS = 0x0080;
    private const uint DESKTOP_READOBJECTS = 0x0001;
    private const uint DESKTOP_ENUMERATE = 0x0040;
    private const string DEFAULT_DESKTOP = "WinSta0\\Default";
    private static readonly IntPtr PROC_THREAD_ATTRIBUTE_PARENT_PROCESS = (IntPtr)0x00020000;

    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public int dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct STARTUPINFOEX
    {
        public STARTUPINFO StartupInfo;
        public IntPtr lpAttributeList;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint dwDesiredAccess, bool bInheritHandle, int dwProcessId);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(
        IntPtr lpAttributeList, int dwAttributeCount, int dwFlags, ref IntPtr lpSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(
        IntPtr lpAttributeList, uint dwFlags, IntPtr Attribute, IntPtr lpValue,
        IntPtr cbSize, IntPtr lpPreviousValue, IntPtr lpReturnSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern void DeleteProcThreadAttributeList(IntPtr lpAttributeList);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CreateProcessW(
        string lpApplicationName,
        string lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFOEX lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CreateProcessW(
        string lpApplicationName,
        string lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFO lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr OpenDesktop(string lpszDesktop, uint dwFlags, bool fInherit, uint dwDesiredAccess);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr hDesktop);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool EnumDesktopWindows(IntPtr hDesktop, EnumWindowsProc lpfn, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);

    public static int Launch(string exePath, string workingDir, int parentPid)
    {
        string cmdLine = "\"" + exePath + "\"";
        if (parentPid > 0)
        {
            int pid = TryLaunchWithParent(exePath, cmdLine, workingDir, parentPid);
            if (pid > 0)
            {
                return pid;
            }
        }
        int breakawayPid = TryLaunchSimple(exePath, cmdLine, workingDir, CREATE_BREAKAWAY_FROM_JOB);
        if (breakawayPid > 0)
        {
            return breakawayPid;
        }
        int fallbackPid = TryLaunchSimple(exePath, cmdLine, workingDir, 0);
        if (fallbackPid > 0)
        {
            return fallbackPid;
        }
        throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcessW failed for " + exePath);
    }

    public static long FindVisibleWindowOnDefaultDesktop(int[] pids)
    {
        HashSet<uint> targetPids = new HashSet<uint>();
        foreach (int p in pids)
        {
            if (p > 0)
            {
                targetPids.Add((uint)p);
            }
        }
        if (targetPids.Count == 0)
        {
            return 0;
        }
        IntPtr hDesk = OpenDesktop("Default", 0, false, DESKTOP_READOBJECTS | DESKTOP_ENUMERATE);
        if (hDesk == IntPtr.Zero)
        {
            return 0;
        }
        long found = 0;
        try
        {
            EnumDesktopWindows(hDesk, (hWnd, lParam) =>
            {
                uint pid;
                GetWindowThreadProcessId(hWnd, out pid);
                if (targetPids.Contains(pid) && IsWindowVisible(hWnd))
                {
                    found = hWnd.ToInt64();
                    return false;
                }
                return true;
            }, IntPtr.Zero);
        }
        finally
        {
            CloseDesktop(hDesk);
        }
        return found;
    }

    private static int TryLaunchWithParent(string exePath, string cmdLine, string workingDir, int parentPid)
    {
        IntPtr parentHandle = OpenProcess(PROCESS_CREATE_PROCESS, false, parentPid);
        if (parentHandle == IntPtr.Zero)
        {
            return 0;
        }
        IntPtr attrList = IntPtr.Zero;
        IntPtr parentHandlePtr = IntPtr.Zero;
        bool listInitialized = false;
        try
        {
            IntPtr size = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
            if (size == IntPtr.Zero)
            {
                return 0;
            }
            attrList = Marshal.AllocHGlobal(size);
            if (!InitializeProcThreadAttributeList(attrList, 1, 0, ref size))
            {
                return 0;
            }
            listInitialized = true;
            parentHandlePtr = Marshal.AllocHGlobal(IntPtr.Size);
            Marshal.WriteIntPtr(parentHandlePtr, parentHandle);
            if (!UpdateProcThreadAttribute(
                attrList,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
                parentHandlePtr,
                (IntPtr)IntPtr.Size,
                IntPtr.Zero,
                IntPtr.Zero))
            {
                return 0;
            }

            STARTUPINFOEX si = new STARTUPINFOEX();
            si.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
            si.StartupInfo.lpDesktop = DEFAULT_DESKTOP;
            si.lpAttributeList = attrList;
            PROCESS_INFORMATION pi;
            uint flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_BREAKAWAY_FROM_JOB;
            bool ok = CreateProcessW(exePath, cmdLine, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, workingDir, ref si, out pi);
            if (!ok)
            {
                flags = EXTENDED_STARTUPINFO_PRESENT;
                ok = CreateProcessW(exePath, cmdLine, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, workingDir, ref si, out pi);
            }
            if (!ok)
            {
                return 0;
            }
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            return pi.dwProcessId;
        }
        finally
        {
            if (listInitialized)
            {
                DeleteProcThreadAttributeList(attrList);
            }
            if (parentHandlePtr != IntPtr.Zero)
            {
                Marshal.FreeHGlobal(parentHandlePtr);
            }
            if (attrList != IntPtr.Zero)
            {
                Marshal.FreeHGlobal(attrList);
            }
            CloseHandle(parentHandle);
        }
    }

    private static int TryLaunchSimple(string exePath, string cmdLine, string workingDir, uint flags)
    {
        STARTUPINFO si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        si.lpDesktop = DEFAULT_DESKTOP;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(exePath, cmdLine, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, workingDir, ref si, out pi))
        {
            return 0;
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }
}
'@
}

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

# Explicitly target WinSta0\Default and reparent under the current session's explorer.exe
# so the window renders on the real interactive desktop (not an isolated runner desktop)
# and does not inherit the caller's Job Object.
function Start-DetachedProcess {
  param([string]$ExePath, [string]$WorkingDir)
  $currentSession = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
  $explorer = @(Get-Process -Name 'explorer' -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $currentSession }) | Select-Object -First 1
  $parentPid = if ($null -ne $explorer) { $explorer.Id } else { 0 }
  try {
    $launchedPid = [BlueArchiveAoiInteractiveLauncher]::Launch($ExePath, $WorkingDir, $parentPid)
    return "interactive-default-desktop(pid=$launchedPid)"
  } catch {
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
      return 'scheduled-task'
    } finally {
      Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
    }
  }
}

function Wait-ForDefaultDesktopWindow {
  param(
    [int[]]$ProcessIds,
    [int]$TimeoutSeconds = 5
  )
  $windowDeadline = (Get-Date).AddSeconds($TimeoutSeconds)
  while ((Get-Date) -lt $windowDeadline) {
    $hwnd = [BlueArchiveAoiInteractiveLauncher]::FindVisibleWindowOnDefaultDesktop($ProcessIds)
    if ($hwnd -ne 0) {
      return $hwnd
    }
    Start-Sleep -Milliseconds 250
  }
  return [long]0
}

$launchMode = Start-DetachedProcess -ExePath $targetFull -WorkingDir $targetDir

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

$startedIds = @($started | ForEach-Object { [int]$_.ProcessId })
$visibleHwnd = Wait-ForDefaultDesktopWindow -ProcessIds $startedIds -TimeoutSeconds 5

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
Write-Output "LaunchMode: $launchMode"
Write-Output "PID: $($startedIds -join ', ')"
if ($visibleHwnd -ne 0) {
  Write-Output ("WinSta0\Default HWND: 0x{0:X}" -f $visibleHwnd)
} else {
  Write-Warning "bluearchive-aoi started ($launchMode, PID: $($startedIds -join ', ')) but no visible window was detected on WinSta0\Default within 5s."
}
Write-Output "SHA-256: $targetHash"
if ($mcpVersion) {
  Write-Output "MCP serverInfo.version: $mcpVersion"
}

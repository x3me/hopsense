# Windows diagnostics in a fresh state directory. The installed agent's task,
# identity and processes are left alone. A fresh code consumes a device slot.
# powershell -ExecutionPolicy Bypass -File .\windows-check.ps1 -Sink https://your-sink -Code XXXX-XXXX
# Run as a normal user. Dot-source this file to load the functions for tests.
[CmdletBinding()]
param(
  [string]$Sink,
  [string]$Code,
  [string]$Exe = ".\hopsense-agent.exe",
  [ValidateRange(1, 600)][int]$RunSeconds = 150
)

function ConvertTo-CheckArgument([AllowEmptyString()][string]$Value) {
  # Windows CRT quoting, including spaces, embedded quotes and trailing slashes.
  # Start-Process -ArgumentList joins strings without preserving argv boundaries.
  '"' + ([regex]::Replace([regex]::Replace($Value, '(\\*)"', '$1$1\"'), '(\\+)$', '$1$1')) + '"'
}

function Start-CheckProcess([string]$File, [string[]]$Arguments, [switch]$Capture) {
  $info = New-Object System.Diagnostics.ProcessStartInfo
  $info.FileName = $File
  $info.Arguments = (($Arguments | ForEach-Object { ConvertTo-CheckArgument $_ }) -join ' ')
  $info.UseShellExecute = $false
  $info.CreateNoWindow = $true
  $info.RedirectStandardOutput = [bool]$Capture
  $info.RedirectStandardError = [bool]$Capture
  $process = New-Object System.Diagnostics.Process
  $process.StartInfo = $info
  try {
    if (-not $process.Start()) { throw 'Process did not start.' }
    # Retain the OS handle before any later exit. Cleanup uses this object,
    # never a process-name search or a fresh lookup of a potentially reused PID.
    $null = $process.Handle
    return $process
  } catch { $process.Dispose(); throw }
}

function Stop-CheckProcess($Process) {
  try {
    if (-not $Process.HasExited) {
      # The child can exit after HasExited and before Kill. Windows may then
      # report access denied. Confirm exit on the same retained handle before
      # treating that as successful cleanup; never hide a still-running child.
      $stopFailure = $null
      try { $Process.Kill() } catch { $stopFailure = $_ }
      if (-not $Process.WaitForExit(5000)) {
        if ($null -ne $stopFailure) { throw $stopFailure }
        throw 'Diagnostic child did not stop within five seconds.'
      }
    }
  } finally { $Process.Dispose() }
}

function Invoke-CheckCommand([string]$File, [string[]]$Arguments, [int]$TimeoutSeconds = 30) {
  $process = Start-CheckProcess $File $Arguments -Capture
  try {
  $timer = [Diagnostics.Stopwatch]::StartNew()
  $output = New-Object Text.StringBuilder
  # Drain both pipes with fixed-size buffers, a shared 64K-character cap and
  # a deadline. Neither a noisy child nor an inherited pipe can hang the check.
  $streams = @($process.StandardOutput, $process.StandardError)
  $buffers = @((New-Object char[] 4096), (New-Object char[] 4096))
  $tasks = @($streams[0].ReadAsync($buffers[0], 0, 4096), $streams[1].ReadAsync($buffers[1], 0, 4096))
    while (@($tasks | Where-Object { $null -ne $_ }).Count -gt 0) {
      $remaining = [int]($TimeoutSeconds * 1000 - $timer.ElapsedMilliseconds)
      if ($remaining -le 0) { throw 'Command timed out.' }
      $pending = [Threading.Tasks.Task[]]@($tasks | Where-Object { $null -ne $_ })
      if ([Threading.Tasks.Task]::WaitAny($pending, $remaining) -lt 0) { throw 'Command timed out.' }
      for ($i = 0; $i -lt 2; $i++) {
        if ($null -eq $tasks[$i] -or -not $tasks[$i].IsCompleted) { continue }
        $n = $tasks[$i].GetAwaiter().GetResult()
        if ($n -eq 0) { $tasks[$i] = $null; continue }
        if ($output.Length + $n -gt 65536) { throw 'Command output exceeded 64K characters.' }
        $null = $output.Append($buffers[$i], 0, $n)
        $tasks[$i] = $streams[$i].ReadAsync($buffers[$i], 0, 4096)
      }
    }
    $remaining = [Math]::Max(0, [int]($TimeoutSeconds * 1000 - $timer.ElapsedMilliseconds))
    if (-not $process.WaitForExit($remaining)) { throw 'Command timed out.' }
    return [pscustomobject]@{ ExitCode = $process.ExitCode; Output = $output.ToString().Trim() }
  } finally { Stop-CheckProcess $process }
}

function Get-CheckEnvironment {
  if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) { throw 'Run this check on Windows.' }
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  try {
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    [pscustomobject]@{
      Elevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
      Windows = (Get-CimInstance Win32_OperatingSystem -ErrorAction Stop).Caption
    }
  } finally { $identity.Dispose() }
}

function New-CheckState {
  $path = Join-Path ([IO.Path]::GetTempPath()) ('hopsense-check-' + [guid]::NewGuid().ToString('N'))
  # No -Force: an existing name is an error, never an invitation to reuse keys.
  (New-Item -ItemType Directory -Path $path -ErrorAction Stop).FullName
}

function Protect-CheckOutput([string]$Text, [string]$Secret) {
  if ($Secret) { $Text = $Text.Replace($Secret, '[redacted]') }
  [regex]::Replace($Text, '(?i)(https?://[^\s/"<>]+/(?:api/)?[de]/)[^\s"<>]+', '$1[redacted]')
}

function Write-CheckReport([string]$State, $Lines) {
  $path = Join-Path $State 'hopsense-windows-report.txt'
  $Lines -join "`r`n" | Set-Content -LiteralPath $path -Encoding UTF8 -ErrorAction Stop
  Write-Host "Report: $path"
  Write-Host 'Share only the report after reviewing it. Keep the state directory private; it contains the test device key.'
}

function Invoke-HopSenseWindowsCheck {
  param([string]$Sink, [string]$Code, [string]$Exe, [ValidateRange(1, 600)][int]$RunSeconds = 150)
  $ErrorActionPreference = 'Stop'
  $environment = Get-CheckEnvironment
  if ($environment.Elevated) { throw 'Use a normal, non-elevated PowerShell window for this check.' }
  if (-not $Sink -or -not $Code) { throw 'Supply -Sink and a fresh -Code for a disposable test device.' }
  $resolved = (Get-Item -LiteralPath $Exe -ErrorAction Stop).FullName
  if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) { throw 'The agent executable must be a file.' }
  $state = New-CheckState
  $report = New-Object 'System.Collections.Generic.List[string]'
  $child = $null
  $success = $false
  function Say([string]$Text) {
    $safe = Protect-CheckOutput $Text $Code
    Write-Host $safe
    $report.Add($safe)
  }
  function Section([string]$Text) { Say ''; Say "== $Text" }
  function Agent([string[]]$Arguments, [switch]$AllowFailure) {
    $result = Invoke-CheckCommand $resolved (@('--state-dir', $state) + $Arguments) -TimeoutSeconds 60
    Say $result.Output
    if ($result.ExitCode -ne 0 -and -not $AllowFailure) { throw "Agent command failed (exit $($result.ExitCode))." }
  }
  try {
    Section 'environment'
    Say "Windows: $($environment.Windows)"
    Say "Executable: $resolved"
    Say "Diagnostic state: $state"
    Agent @('--version')
    Section 'doctor'
    Agent @('doctor')
    Section 'enroll the disposable test device'
    Agent @('enrol', '--link', ($Sink.TrimEnd('/') + '/e/' + $Code))
    Section "headless run for $RunSeconds seconds"
    $child = Start-CheckProcess $resolved @('--state-dir', $state, 'run', '--headless')
    Say "Started diagnostic PID: $($child.Id)"
    Start-Sleep -Seconds $RunSeconds
    if ($child.HasExited) { throw "Diagnostic agent exited early (exit $($child.ExitCode))." }
    Section 'status and live snapshot'
    Agent @('status')
    Agent @('live')
    Section 'installed startup task (inspection only)'
    # State-dir does not namespace the task. Never invoke autostart install or
    # remove here, even when a query fails or no task is registered.
    Agent @('autostart', 'status') -AllowFailure
    $scheduler = Join-Path ([Environment]::SystemDirectory) 'schtasks.exe'
    $task = Invoke-CheckCommand $scheduler @('/Query', '/TN', 'HopSense Agent', '/XML')
    if ($task.ExitCode -eq 0) {
      Say 'Installed task settings:'
      foreach ($key in @('DisallowStartIfOnBatteries', 'StopIfGoingOnBatteries', 'ExecutionTimeLimit', 'Interval', 'Count', 'MultipleInstancesPolicy', 'LogonType', 'RunLevel')) {
        $match = [regex]::Match($task.Output, "<$key>(.*?)</$key>")
        $value = if ($match.Success) { $match.Groups[1].Value } else { 'absent' }
        Say "  ${key}: $value"
      }
    } else {
      Say "Task could not be inspected (exit $($task.ExitCode)); it may be absent or inaccessible. No task was changed."
    }
    Section 'diagnostic state permissions'
    $acl = Invoke-CheckCommand (Join-Path ([Environment]::SystemDirectory) 'icacls.exe') @($state)
    Say $acl.Output
    if ($acl.ExitCode -ne 0) { throw 'State permissions could not be read.' }
    Section 'checks requiring the desktop'
    Say 'In a disposable Windows account: test the installer, tray, logon, sleep/wake and upgrade.'
    Say 'On an enrolled computer: inspect the existing task in Task Scheduler; do not remove it for this diagnostic.'
    Say 'Remove the disposable device from the test household when finished; its enrollment used a device slot.'
    $success = $true
  } catch {
    Say "CHECK FAILED: $($_.Exception.Message)"
  } finally {
    if ($null -ne $child) {
      try { Stop-CheckProcess $child; Say 'Diagnostic child stopped.' }
      catch { $success = $false; Say "CLEANUP FAILED: $($_.Exception.Message)" }
    }
    Say $(if ($success) { 'Automated diagnostics completed. Desktop lifecycle checks remain.' } else { 'Diagnostics failed; see the finding above.' })
    Write-CheckReport $state $report
  }
  return $success
}

if ($MyInvocation.InvocationName -ne '.') {
  try {
    if (Invoke-HopSenseWindowsCheck -Sink $Sink -Code $Code -Exe $Exe -RunSeconds $RunSeconds) { exit 0 }
    exit 1
  } catch { Write-Error $_; exit 1 }
}

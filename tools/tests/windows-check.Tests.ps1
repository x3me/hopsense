# No Pester dependency: run under Windows PowerShell 5.1 and pwsh.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../windows-check.ps1')
function Assert($Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function Test([string]$Name, [scriptblock]$Body) {
  & $Body
  Write-Host "PASS: $Name"
}

Test 'quoting preserves empty arguments, spaces, quotes and trailing backslashes' {
  Assert ((ConvertTo-CheckArgument '') -ceq '""') 'empty argv lost'
  Assert ((ConvertTo-CheckArgument 'C:\a b\') -ceq '"C:\a b\\"') 'trailing slash consumed the closing quote'
  Assert ((ConvertTo-CheckArgument 'a"b') -ceq '"a\"b"') 'embedded quote split argv'
  Assert ((ConvertTo-CheckArgument 'a\"b') -ceq '"a\\\"b"') 'backslash before quote lost'
}

Test 'each diagnostic gets a new state directory without touching an old key' {
  $first = New-CheckState
  $second = New-CheckState
  try {
    Assert ($first -ne $second) 'reused diagnostic state'
    $key = Join-Path $first 'identity.key'
    Set-Content -LiteralPath $key 'existing-key'
    Assert ((Get-Content -LiteralPath $key) -eq 'existing-key') 'existing key changed'
    Assert (-not (Test-Path (Join-Path $second 'identity.key'))) 'new check inherited old identity'
  } finally { Remove-Item -LiteralPath $first, $second -Recurse -Force }
}

foreach ($scenario in @('existing-task', 'missing-task', 'query-failure', 'enroll-failure', 'snapshot-failure', 'early-exit', 'interrupted')) {
  Test "installed task and processes survive $scenario" {
    # Dynamic scope supplies the fakes to the real diagnostic flow.
    $calls = New-Object 'System.Collections.Generic.List[object]'
    $events = New-Object 'System.Collections.Generic.List[string]'
    $installedXML = '<Task><Enabled>true</Enabled><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Task>'
    $originalXML = $installedXML
    $installedIdentity = 'original-device-key'
    $ownedProcess = [pscustomobject]@{ Id = 431; HasExited = ($scenario -eq 'early-exit'); ExitCode = 3 }
    $saved = New-Object 'System.Collections.Generic.List[string]'
    function Get-CheckEnvironment { [pscustomobject]@{ Elevated = $false; Windows = 'test Windows' } }
    function New-CheckState { Join-Path ([IO.Path]::GetTempPath()) 'diagnostic path with spaces' }
    function Invoke-CheckCommand($File, $Arguments, $TimeoutSeconds) {
      $calls.Add([pscustomobject]@{ File = $File; Arguments = $Arguments })
      if (@($Arguments | Where-Object { $_ -in @('/Create', '/Delete', '/Run', 'install', 'remove') }).Count) {
        throw 'A diagnostic attempted to mutate startup'
      }
      if ($Arguments -contains 'enrol' -and $scenario -eq 'enroll-failure') { return [pscustomobject]@{ ExitCode = 1; Output = 'code ABCD-1234 refused' } }
      if ($Arguments -contains 'live' -and $scenario -eq 'snapshot-failure') { throw 'snapshot failed' }
      if ($Arguments -contains '/Query') {
        if ($scenario -eq 'query-failure') { throw 'query timed out' }
        return [pscustomobject]@{ ExitCode = $(if ($scenario -eq 'missing-task') { 1 } else { 0 }); Output = $installedXML }
      }
      [pscustomobject]@{ ExitCode = 0; Output = 'https://example.test/d/private-token https://example.test/e/ABCD-1234' }
    }
    function Start-CheckProcess($File, $Arguments) {
      $calls.Add([pscustomobject]@{ File = $File; Arguments = $Arguments })
      $events.Add('start')
      return $ownedProcess
    }
    function Stop-CheckProcess($Process) {
      Assert ([object]::ReferenceEquals($Process, $ownedProcess)) 'stopped an unowned process'
      $events.Add('stop')
    }
    function Start-Sleep { if ($scenario -eq 'interrupted') { throw 'interrupted' } }
    function Write-CheckReport($State, $Lines) { $saved.AddRange([string[]]$Lines) }
    # SystemDirectory is empty under Linux; use a fake Join-Path only for that
    # single platform directory. Every other path still uses the real cmdlet.
    function Join-Path($Path, $ChildPath) {
      if (-not $Path) { $Path = '/test-system' }
      Microsoft.PowerShell.Management\Join-Path $Path $ChildPath
    }
    $ok = Invoke-HopSenseWindowsCheck -Sink 'https://example.test/' -Code 'ABCD-1234' -Exe $PSCommandPath -RunSeconds 1
    Assert ($installedXML -ceq $originalXML) 'installed task changed'
    Assert ($installedIdentity -ceq 'original-device-key') 'installed identity changed'
    Assert ($events.Contains('start') -eq ($scenario -ne 'enroll-failure')) 'started despite failed enrollment'
    Assert ($events.Contains('stop') -eq $events.Contains('start')) 'failed path left the child running'
    Assert ($ok -eq ($scenario -in @('existing-task', 'missing-task'))) 'reported success for a failed diagnostic'
    foreach ($call in $calls) {
      if ($call.File -eq $PSCommandPath) {
        Assert ($call.Arguments[0] -eq '--state-dir') 'used the installed state'
        Assert ($call.Arguments[1] -like '*diagnostic path with spaces') 'split state argument'
      }
    }
    $text = $saved -join "`n"
    Assert ($text -notmatch 'ABCD-1234|private-token') 'report leaked enrollment or dashboard access'
    Assert ($saved.Count -gt 0) 'failure prevented the report being saved'
  }
}

Test 'elevation is refused before any device or startup mutation' {
  function Get-CheckEnvironment { [pscustomobject]@{ Elevated = $true; Windows = 'test' } }
  function New-CheckState { throw 'must not create state' }
  $failure = ''
  try { $null = Invoke-HopSenseWindowsCheck -Sink x -Code y -Exe $PSCommandPath }
  catch { $failure = $_.Exception.Message }
  Assert ($failure -like '*non-elevated*') 'elevated diagnostic was not refused first'
}

# Exercise the real bounded process runner and argv on this host's PowerShell.
Test 'native process arguments with spaces and trailing slashes reach the child intact' {
  $shell = (Get-Process -Id $PID).Path
  $fixture = Join-Path ([IO.Path]::GetTempPath()) ('argument-check-' + [guid]::NewGuid().ToString('N') + '.ps1')
  try {
    Set-Content -LiteralPath $fixture -Value '[Console]::Write(($args | ConvertTo-Json -Compress))' -Encoding UTF8
    $result = Invoke-CheckCommand $shell @('-NoProfile', '-File', $fixture, 'C:\state with spaces\', 'plain')
    Assert ($result.ExitCode -eq 0) "child failed: $($result.Output)"
    $parsed = $result.Output | ConvertFrom-Json
    Assert ($parsed[0] -ceq 'C:\state with spaces\') 'native child received wrong path'
    Assert ($parsed[1] -ceq 'plain') 'native argv boundaries changed'
  } finally { Remove-Item -LiteralPath $fixture -Force }
}

foreach ($scenario in @('already-exited', 'stopped', 'exit-race', 'refused', 'did-not-stop', 'wait-failed')) {
  Test "cleanup handles $scenario without losing the retained child" {
    $fake = [pscustomobject]@{
      HasExited = ($scenario -eq 'already-exited')
      Scenario = $scenario
      Events = New-Object 'System.Collections.Generic.List[string]'
    }
    $fake | Add-Member ScriptMethod Kill {
      $this.Events.Add('kill')
      if ($this.Scenario -in @('exit-race', 'refused')) {
        throw [ComponentModel.Win32Exception]::new(5, 'Access is denied')
      }
    }
    $fake | Add-Member ScriptMethod WaitForExit {
      param($Milliseconds)
      $this.Events.Add("wait:$Milliseconds")
      if ($this.Scenario -eq 'wait-failed') { throw 'Cannot establish child exit.' }
      return $this.Scenario -in @('stopped', 'exit-race')
    }
    $fake | Add-Member ScriptMethod Dispose { $this.Events.Add('dispose') }
    $failure = ''
    try { Stop-CheckProcess $fake } catch { $failure = $_.Exception.Message }
    $expected = switch ($scenario) {
      'refused' { '*Access is denied*' }
      'did-not-stop' { '*did not stop within five seconds*' }
      'wait-failed' { '*Cannot establish child exit*' }
      default { '' }
    }
    Assert ($failure -like $expected) "wrong cleanup result for ${scenario}: $failure"
    $expectedEvents = if ($scenario -eq 'already-exited') { 'dispose' } else { 'kill,wait:5000,dispose' }
    Assert (($fake.Events -join ',') -eq $expectedEvents) 'cleanup did not bound the wait and release the retained child'
  }
}

Test 'a child exit race during cleanup preserves the output-limit failure' {
  $fake = [pscustomobject]@{
    HasExited = $false
    Disposed = $false
    StandardOutput = [IO.StringReader]::new(('x' * 70000))
    StandardError = [IO.StringReader]::new('')
  }
  $fake | Add-Member ScriptMethod Kill { throw [ComponentModel.Win32Exception]::new(5, 'Access is denied') }
  $fake | Add-Member ScriptMethod WaitForExit { param($Milliseconds) return $true }
  $fake | Add-Member ScriptMethod Dispose { $this.Disposed = $true }
  function Start-CheckProcess { return $fake }
  $failure = ''
  try { $null = Invoke-CheckCommand 'fake.exe' @() } catch { $failure = $_.Exception.Message }
  Assert ($failure -like '*exceeded*') "cleanup hid the output-limit failure: $failure"
  Assert ($fake.Disposed) 'cleanup leaked the child process object'
}

Test 'oversized child output is bounded and fails the check' {
  $shell = (Get-Process -Id $PID).Path
  $failure = ''
  try { $null = Invoke-CheckCommand $shell @('-NoProfile', '-Command', '[Console]::Write(("x" * 70000))') }
  catch { $failure = $_.Exception.Message }
  Assert ($failure -like '*exceeded*') "oversized output was accepted: $failure"
}

Test 'a command timeout stops its owned child and reports failure' {
  $fake = [pscustomobject]@{
    StandardOutput = [IO.StringReader]::new('')
    StandardError = [IO.StringReader]::new('')
  }
  $fake | Add-Member ScriptMethod WaitForExit { param($Milliseconds) return $false }
  $events = New-Object 'System.Collections.Generic.List[string]'
  function Start-CheckProcess { return $fake }
  function Stop-CheckProcess($Process) {
    Assert ([object]::ReferenceEquals($Process, $fake)) 'cleaned up an unowned child'
    $events.Add('stopped')
  }
  $failure = ''
  try { $null = Invoke-CheckCommand 'fake.exe' @() }
  catch { $failure = $_.Exception.Message }
  Assert ($failure -like '*timed out*') "timeout was not reported: $failure"
  Assert ($events.Contains('stopped')) 'timed-out child was left behind'
}

# Compile the REAL installer script against an inert executable. Exercise its
# silent exit status and command order without enrolling or starting a probe.
param([string]$Compiler = 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe')
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ('hopsense-installer-test-' + [guid]::NewGuid().ToString('N'))
$scriptDir = Join-Path $root 'agent\installer'
$release = Join-Path $root 'target\release'
$panel = Join-Path $root 'panel\target\release'
New-Item -ItemType Directory -Force $scriptDir,$release,$panel | Out-Null
$brand = 'HopSense Setup Test ' + [guid]::NewGuid().ToString('N')
$taskName = "$brand Agent"
$taskCreated = $false
# Whether a log another process may still be writing says $text. Opened
# with every share mode, so a writer holding it open is no error.
function Test-LogSays([string]$path, [string]$text) {
    try {
        $stream = [IO.FileStream]::new($path, 'Open', 'Read', 'ReadWrite, Delete')
        try { return ([IO.StreamReader]::new($stream)).ReadToEnd().Contains($text) } finally { $stream.Dispose() }
    } catch { return $false }
}
try {
    Copy-Item (Join-Path $PSScriptRoot 'hopsense.iss'),(Join-Path $PSScriptRoot 'setup-flow.iss'),(Join-Path $PSScriptRoot 'privacy.txt') $scriptDir
    # The licences hopsense.iss packs beside the programs. It finds them two
    # folders up, so that is where they are staged: the real files, so one
    # that is missing or renamed fails here as it would fail the build. Each
    # is named with the name the installer gives it in the install folder.
    $probe = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
    $licences = @{ 'LICENSE-MIT' = 'LICENSE-MIT.txt'; 'LICENSE-APACHE' = 'LICENSE-APACHE.txt'; 'THIRD-PARTY-LICENSES.txt' = 'THIRD-PARTY-LICENSES.txt' }
    foreach ($name in $licences.Keys) { Copy-Item (Join-Path $probe $name) $root }
    @"
#define BrandName "$brand"
#define BrandSlug "installer-test"
#define BrandTagline "Installer regression fixture"
#define Publisher "Test"
#define AppVersion "0.0.0"
#define DefaultSink ""
#define CodeAlphabet "23456789ABCDEFGHJKMNPQRSTUVWXYZ"
#define CodeLength 8
#define AppUserModelID "io.hopsense.installer-test"
#define BrandStartUrl "https://sink.example/start"
"@ | Set-Content (Join-Path $scriptDir 'brand.iss') -Encoding ascii
    # The toasts' name, registered per user under the shortcut's ID
    # (agent\src\desktop.rs) and removed again by the uninstall.
    $appIdKey = 'HKCU:\Software\Classes\AppUserModelId\io.hopsense.installer-test'
    @'
using System;
using System.IO;
class Fixture {
    static int Main(string[] args) {
        string step = args[0] + " " + args[1];
        // Whether an enrolment entry arrived, never what it was: /ENTRY= has
        // to be proved to reach the agent, and the value is a capability.
        string entry = "";
        for (int i = 0; i + 1 < args.Length; i++) {
            if (args[i] == "--entry" && args[i + 1].Length > 0) entry += "+entry";
            if (args[i] == "--sink" && args[i + 1].Length > 0) entry += "+sink";
        }
        File.AppendAllText(Environment.GetEnvironmentVariable("HS_SETUP_TEST_CALLS"), step + entry + "\n");
        Console.WriteLine("PRIVATE-CAPABILITY-MUST-NOT-BE-LOGGED");
        Console.Error.WriteLine("PRIVATE-CODE-MUST-NOT-BE-LOGGED");
        return step == Environment.GetEnvironmentVariable("HS_SETUP_TEST_STEP")
            ? Int32.Parse(Environment.GetEnvironmentVariable("HS_SETUP_TEST_CODE")) : 0;
    }
}
'@ | Set-Content (Join-Path $root 'fixture.cs') -Encoding ascii
    & "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:exe "/out:$release\hopsense-agent.exe" (Join-Path $root 'fixture.cs')
    if ($LASTEXITCODE -ne 0) { throw 'Fixture compilation failed' }
    Copy-Item "$release\hopsense-agent.exe" "$panel\hopsense-panel.exe"
    & $Compiler /Qp (Join-Path $scriptDir 'hopsense.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Installer compilation failed' }
    $installer = (Get-ChildItem (Join-Path $scriptDir 'out') -Filter *.exe).FullName
    $principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
    $foreignAction = New-ScheduledTaskAction -Execute "$release\hopsense-agent.exe" -Argument 'run'
    Register-ScheduledTask -TaskName $taskName -Action $foreignAction -Principal $principal -Settings (New-ScheduledTaskSettingsSet -Disable) | Out-Null
    $taskCreated = $true
    $before = Export-ScheduledTask -TaskName $taskName
    $foreign = Start-Process $installer -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /DIR=`"$root\foreign install`"" -PassThru
    if (-not $foreign.WaitForExit(60000)) { $foreign.Kill(); throw 'Foreign-task refusal hung' }
    if ($foreign.ExitCode -ne 7) { throw "Foreign startup task was not refused: $($foreign.ExitCode)" }
    if ((Export-ScheduledTask -TaskName $taskName) -ne $before) { throw 'Setup changed a foreign startup task' }
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
    $taskCreated = $false
    Write-Output 'PASS: startup task for another installation is refused and left unchanged'
    # An entry Setup cannot use ends a silent run before anything is
    # installed: a non-zero exit, the reason in the log, no agent step run.
    # Never a message box: /SUPPRESSMSGBOXES does not reach a plain MsgBox,
    # so a box here would hold Setup until the limit below. The fixture's
    # default server is empty, as the HopSense pack's is, so a bare code
    # needs /SINK=.
    $refused = @(
        @{ Name='a code with a letter O'; Args='/ENTRY="ABCD-234O"' },
        @{ Name='a link with more after the code'; Args='/ENTRY="https://sink.example/e/ABCD-2345/x"' },
        @{ Name='a bare code with no server'; Args='/ENTRY="ABCD-2345"' },
        @{ Name='a server that is not a name'; Args='/ENTRY="ABCD-2345" /SINK="not_a_host"' }
    )
    $index = 0
    foreach ($case in $refused) {
        $index++
        $dest = Join-Path $root "refused $index"
        $log = Join-Path $root "refused-$index.log"
        $env:HS_SETUP_TEST_CALLS = Join-Path $root "refused-calls-$index.txt"
        $env:HS_SETUP_TEST_STEP = 'none'
        $env:HS_SETUP_TEST_CODE = '0'
        $process = Start-Process $installer -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /DIR=`"$dest`" /LOG=`"$log`" $($case.Args)" -PassThru
        if (-not $process.WaitForExit(60000)) { $process.Kill(); throw "Silent setup with $($case.Name) waited on a message box" }
        if ($process.ExitCode -eq 0) { throw "Silent setup with $($case.Name) reported success" }
        if (Test-Path $env:HS_SETUP_TEST_CALLS) { throw "Silent setup with $($case.Name) ran: $(Get-Content $env:HS_SETUP_TEST_CALLS)" }
        if (Test-Path (Join-Path $dest 'hopsense-agent.exe')) { throw "Silent setup with $($case.Name) installed the agent" }
        if (-not ((Get-Content $log -Raw) -match 'Setup: the enrolment entry cannot be used: ')) { throw "Silent setup with $($case.Name) logged no reason" }
        Write-Output "PASS: $($case.Name) -> setup exit $($process.ExitCode), nothing installed, reason logged"
    }
    $cases = @(
        @{ Step='none'; Code=0; Exit=0; Calls=@('setup enrol','autostart install','setup ready') },
        @{ Step='setup enrol'; Code=10; Exit=101; Calls=@('setup enrol') },
        @{ Step='setup enrol'; Code=11; Exit=101; Calls=@('setup enrol') },
        @{ Step='setup enrol'; Code=12; Exit=101; Calls=@('setup enrol') },
        @{ Step='setup enrol'; Code=13; Exit=101; Calls=@('setup enrol') },
        @{ Step='setup enrol'; Code=14; Exit=101; Calls=@('setup enrol') },
        @{ Step='autostart install'; Code=1; Exit=102; Calls=@('setup enrol','autostart install') },
        @{ Step='autostart install'; Code=2; Exit=102; Calls=@('setup enrol','autostart install') },
        @{ Step='setup ready'; Code=20; Exit=102; Calls=@('setup enrol','autostart install','setup ready') },
        # /ENTRY= reaches the agent without a person at the keyboard, which is
        # what a technician's one-liner and a management push both need.
        # Without it a silent install
        # is a deliberate local-only one, which the case above already covers.
        @{ Step='none'; Code=0; Exit=0; Calls=@('setup enrol+entry','autostart install','setup ready');
           Entry='https://sink.example/e/ABCD-2345' },
        # And an entry that the sink refuses still returns non-zero, so a
        # deployment tool is never told fifty machines enrolled when none did.
        @{ Step='setup enrol'; Code=10; Exit=101; Calls=@('setup enrol+entry');
           Entry='https://sink.example/e/ABCD-2345' },
        # /ENTRYFILE= reaches the agent the same way and, unlike /ENTRY=,
        # never reaches the log: Setup echoes its own command line there.
        @{ Step='none'; Code=0; Exit=0; Calls=@('setup enrol+entry','autostart install','setup ready');
           EntryFile='https://sink.example/e/WXYZ-3456' },
        # A bare code with its server, as a person types it beside the code.
        @{ Step='none'; Code=0; Exit=0; Calls=@('setup enrol+entry+sink','autostart install','setup ready');
           Entry='ABCD-2345'; Sink='sink.example' }
    )
    $index = 0
    foreach ($case in $cases) {
        $index++
        $dest = Join-Path $root "installed $index"
        $log = Join-Path $root "setup-$index.log"
        $env:HS_SETUP_TEST_CALLS = Join-Path $root "calls-$index.txt"
        $env:HS_SETUP_TEST_STEP = $case.Step
        $env:HS_SETUP_TEST_CODE = [string]$case.Code
        if ($index -eq 2) {
            # Model an enabled existing install. Failed enrollment must restore
            # its enabled state on exit; a task that was idle must stay idle.
            $action = New-ScheduledTaskAction -Execute "$dest\hopsense-agent.exe" -Argument 'run'
            Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal | Out-Null
            $taskCreated = $true
        }
        $args = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /DIR=`"$dest`" /LOG=`"$log`""
        if ($case.Entry) { $args += " /ENTRY=`"$($case.Entry)`"" }
        if ($case.Sink) { $args += " /SINK=`"$($case.Sink)`"" }
        if ($case.EntryFile) {
            $entryPath = Join-Path $root "entry-$index.txt"
            Set-Content -Path $entryPath -Value $case.EntryFile -Encoding ascii
            $args += " /ENTRYFILE=`"$entryPath`""
        }
        # The Start-menu shortcut opens the application (`open`, backlog 39).
        # The one before 2026-10-12, "<Brand> status", is left here as an
        # earlier install left it, for the upgrade to remove.
        $group = Join-Path ([Environment]::GetFolderPath('Programs')) $brand
        $link = Join-Path $group "$brand.lnk"
        $stale = Join-Path $group "$brand status.lnk"
        if ($index -eq 1) {
            New-Item -ItemType Directory -Force $group | Out-Null
            Set-Content -Path $stale -Value 'the shortcut an earlier install made' -Encoding ascii
        }
        $process = Start-Process $installer -ArgumentList $args -PassThru
        if (-not $process.WaitForExit(60000)) { $process.Kill(); throw 'Silent setup hung' }
        if ($process.ExitCode -ne $case.Exit) { throw "Case $index returned $($process.ExitCode), expected $($case.Exit)" }
        $calls = @(Get-Content $env:HS_SETUP_TEST_CALLS)
        if (($calls -join ',') -ne ($case.Calls -join ',')) { throw "Case $index ran unexpected steps: $calls" }
        $logText = Get-Content $log -Raw
        if ($logText -match 'PRIVATE-(CAPABILITY|CODE)') { throw 'Setup logged sensitive command output' }
        # /ENTRY= is echoed by Setup's own command-line line, which is why
        # /ENTRYFILE= exists; that one must never appear.
        if ($case.EntryFile -and $logText.Contains($case.EntryFile)) { throw "Case $index logged the enrolment entry" }
        if ($case.Exit -eq 0 -and (Get-ItemProperty -Path $appIdKey -Name DisplayName -ErrorAction SilentlyContinue).DisplayName -ne $brand) {
            throw "Case $index did not register the notification name"
        }
        if ($case.Exit -eq 0) {
            if (-not (Test-Path $link)) { throw "Case $index made no Start-menu shortcut" }
            $made = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
            if ($made.TargetPath -ne "$dest\hopsense-agent.exe" -or $made.Arguments -ne 'open') {
                throw "Case $index's shortcut runs '$($made.TargetPath)' '$($made.Arguments)'"
            }
            if (Test-Path $stale) { throw "Case $index left the old status shortcut" }
            # The licences travel with the copy: each is in the install
            # folder under its installed name, byte for byte.
            foreach ($name in $licences.Keys) {
                $installed = Join-Path $dest $licences[$name]
                if (-not (Test-Path $installed)) { throw "Case $index installed no $($licences[$name])" }
                if ((Get-FileHash $installed).Hash -ne (Get-FileHash (Join-Path $probe $name)).Hash) {
                    throw "Case $index installed a different $($licences[$name])"
                }
            }
        }
        if ($taskCreated) {
            $task = Get-ScheduledTask -TaskName $taskName
            if (-not $task.Settings.Enabled -or $task.State -ne 'Ready') { throw 'Failed setup did not restore idle startup task' }
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
            $taskCreated = $false
        }
        # Twice, the state folder an agent leaves. The uninstaller first
        # stops the agent (`autostart remove`, then `setup stopped` waits for
        # its lock), and a silent one never asks whether to delete the
        # history (a box nobody answers) and keeps it. In the second the
        # agent still holds its lock (`setup stopped` exits 21): the history
        # is kept for that reason.
        $stateDir = Join-Path $env:LOCALAPPDATA $brand
        $marker = Join-Path $stateDir 'history-marker.txt'
        $withState = @{
            1 = @{ Step='none'; Code='0'; Kept='Uninstall: silent, so the history in ' };
            2 = @{ Step='setup stopped'; Code='21'; Kept='Uninstall: the agent is still running, so the history in ' }
        }
        $state = $withState[$index]
        if ($state) {
            New-Item -ItemType Directory -Force $stateDir | Out-Null
            Set-Content -Path $marker -Value 'the history a silent uninstall keeps' -Encoding ascii
            $env:HS_SETUP_TEST_CALLS = Join-Path $root "uninstall-calls-$index.txt"
            $env:HS_SETUP_TEST_STEP = $state.Step
            $env:HS_SETUP_TEST_CODE = $state.Code
        }
        $uninstallLog = Join-Path $root "uninstall-$index.log"
        $uninstall = Start-Process "$dest\unins000.exe" -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=`"$uninstallLog`"" -PassThru
        if (-not $uninstall.WaitForExit(30000)) { $uninstall.Kill(); throw "Case $index's uninstall hung" }
        if ($uninstall.ExitCode -ne 0) { throw 'Fixture uninstall failed' }
        if ($state) {
            # unins000.exe exits once a copy of itself has removed the files;
            # the copy asks about the history after that, so its own log is
            # what says the question was passed.
            $deadline = (Get-Date).AddSeconds(30)
            while (-not (Test-LogSays $uninstallLog $state.Kept) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
            if (-not (Test-LogSays $uninstallLog $state.Kept)) { throw "Case $index's silent uninstall with a state folder did not pass the history question" }
            if (-not (Test-Path $marker)) { throw "Case $index's silent uninstall deleted the history" }
            $calls = @(Get-Content $env:HS_SETUP_TEST_CALLS)
            if (($calls[0..1] -join ',') -ne 'autostart remove,setup stopped') { throw "Case $index's uninstall did not stop the agent first: $calls" }
            Remove-Item $stateDir -Recurse -Force
        }
        $deadline = (Get-Date).AddSeconds(15)
        while ((Test-Path $appIdKey) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
        if (Test-Path $appIdKey) { throw "Case $index left the notification registration behind" }
        while ((Test-Path $link) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
        if (Test-Path $link) { throw "Case $index left the Start-menu shortcut behind" }
        Write-Output "PASS: $($case.Step) exit $($case.Code) -> setup exit $($case.Exit); correct command order, no sensitive output"
    }
} finally {
    if ($taskCreated) { Unregister-ScheduledTask -TaskName $taskName -Confirm:$false }
    Remove-Item Env:HS_SETUP_TEST_CALLS,Env:HS_SETUP_TEST_STEP,Env:HS_SETUP_TEST_CODE -ErrorAction SilentlyContinue
    Remove-Item 'HKCU:\Software\Classes\AppUserModelId\io.hopsense.installer-test' -Recurse -ErrorAction SilentlyContinue
    Remove-Item (Join-Path ([Environment]::GetFolderPath('Programs')) $brand) -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item (Join-Path $env:LOCALAPPDATA $brand) -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
}

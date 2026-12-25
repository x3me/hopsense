; Inno Setup script for the desktop agent. Per-user install, no
; administrator rights, into %LOCALAPPDATA%\Programs\<Brand>. The brand
; (name, slug, tagline, publisher, default sink, version) comes from
; brand.iss, written by `hopsense-agent brand --iss` from the compiled-in
; brand pack, so the installer and the binary can never disagree.
;
; UNSIGNED in this phase: SmartScreen shows "Windows protected your PC";
; the user clicks More info -> Run anyway. The code-signing certificate is
; a lead-time item, not a build step.

#include "brand.iss"

[Setup]
AppId={{7A0C3E5B-0C2B-4C7E-9D3A-HOPSENSE-{#BrandSlug}}
AppName={#BrandName}
AppVersion={#AppVersion}
AppPublisher={#Publisher}
DefaultDirName={localappdata}\Programs\{#BrandName}
DefaultGroupName={#BrandName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=out
OutputBaseFilename={#BrandName}-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayName={#BrandName}
SetupLogging=yes
; Older agents cannot finish their Restart Manager shutdown. Force is the
; bounded fallback for those builds; only installed resources are registered.
CloseApplications=force
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "..\..\target\release\hopsense-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
; The panel, beside the agent in the same per-user directory: that is where
; the tray looks for it (agent\src\tray\panel.rs resolves it next to its own
; executable, never on PATH), and finding it is what makes the tray's
; "Show details" item exist at all. Its own Cargo workspace, so build.ps1
; builds it explicitly; brand neutral, so one build ships in every brand's
; installer.
; No service, no registry, no administrator: it is a file.
Source: "..\..\panel\target\release\hopsense-panel.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "privacy.txt"; DestDir: "{app}"; Flags: ignoreversion
; The licences travel with the copy: HopSense's own two, named so that a
; double click opens them, and the notices of the third-party software it is
; built from, which every one of those licences asks for
; (tools\gen-third-party.py writes that file).
Source: "..\..\LICENSE-MIT"; DestDir: "{app}"; DestName: "LICENSE-MIT.txt"; Flags: ignoreversion
Source: "..\..\LICENSE-APACHE"; DestDir: "{app}"; DestName: "LICENSE-APACHE.txt"; Flags: ignoreversion
Source: "..\..\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

; The Start-menu shortcut opens the application: `open` starts the agent
; when Quit stopped it, through its logon task, then opens the details
; window (agent\src\launcher.rs). It
; also carries the agent's AppUserModelID: Windows shows a desktop app's
; toasts only when a Start-menu shortcut names its ID (agent\src\desktop.rs).
; The ID comes from brand.iss,
; so the shortcut and the agent cannot disagree.
[Icons]
Name: "{group}\{#BrandName}"; Filename: "{app}\hopsense-agent.exe"; Parameters: "open"; AppUserModelID: "{#AppUserModelID}"
Name: "{group}\Uninstall {#BrandName}"; Filename: "{uninstallexe}"

; Until 2026-10-12 the shortcut was "<Brand> status", which ran `status`
; in a program with no console to print in, so it showed nothing. An
; upgrade takes it away; the one above replaces it.
[InstallDelete]
Type: files; Name: "{group}\{#BrandName} status.lnk"

; The name a toast shows for that ID, per user. The agent writes it again
; at every start, with the icon beside it in its state directory; the key
; goes with the uninstall.
[Registry]
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#AppUserModelID}"; ValueType: string; ValueName: "DisplayName"; ValueData: "{#BrandName}"; Flags: uninsdeletekey

; `autostart remove` has already run by now, from CurUninstallStepChanged,
; which stops the agent before anything here: this second run finds no
; task. It stays because an earlier install's uninstall log carries it
; anyway, and so a removal whose first run failed still deletes the task.
[UninstallRun]
Filename: "{app}\hopsense-agent.exe"; Parameters: "autostart remove"; Flags: runhidden waituntilterminated; RunOnceId: "autostart-remove"
; The assistants' copies of the skill, if `skill install` wrote any: an
; assistant would load it for a program that is gone.
Filename: "{app}\hopsense-agent.exe"; Parameters: "skill remove"; Flags: runhidden waituntilterminated; RunOnceId: "skill-remove"

[Code]
var
  EnrolPage: TInputQueryWizardPage;
  PrivacyPage: TOutputMsgMemoWizardPage;
  RecoveryPage: TInputQueryWizardPage;
  LaterButton: TNewButton;
  { The page's one choice (2026-10-24): a link or code, or not now. }
  HaveEntry, LocalOnly: TNewRadioButton;
  LocalNote, SignUpLink: TNewStaticText;
  EnrolDone, SetupComplete, SetupDeferred, PostInstallReached, AlreadyEnrolled: Boolean;
  SetupFailure: Integer;
  FailureText: String;
  PausedTask: Variant;
  TaskPaused, TaskWasRunning, StartupReplaced: Boolean;
  AgentStopped: Boolean;

procedure FinishLater(Sender: TObject); forward;
procedure EnrolChoiceClick(Sender: TObject); forward;
procedure EnrolEntryChange(Sender: TObject); forward;
procedure RecoveryEntryChange(Sender: TObject); forward;
procedure SignUpClick(Sender: TObject); forward;
procedure UpdateEnrolPage; forward;

{ Whether this computer already has an enrollment the agent will keep: the
  device identity it saved names a device and a service. An upgrade then
  never shows the page asking for a code, which told enrolled people to do
  something they must not (2026-09-13). Read only, and bounded like the
  agent's own read of this file. Anything unreadable is "not known", so the
  page shows with its note, and the agent still refuses to enroll twice. }
function ExistingEnrollment(): Boolean;
var
  Path: String;
  Text: AnsiString;
begin
  Result := False;
  Path := ExpandConstant('{localappdata}\{#BrandName}\identity.json');
  if not FileExists(Path) then Exit;
  if not LoadStringFromFile(Path, Text) then Exit;
  if Length(Text) > 4096 then Exit;
  Result := (Pos('"device_id": "', Text) > 0) and (Pos('"sink_url": "', Text) > 0);
end;

function PrivacyText(): String;
var
  Lines: TArrayOfString;
  I: Integer;
  S: String;
begin
  ExtractTemporaryFile('privacy.txt');
  LoadStringsFromFile(ExpandConstant('{tmp}\privacy.txt'), Lines);
  S := '';
  for I := 0 to GetArrayLength(Lines) - 1 do
  begin
    S := S + Lines[I] + #13#10;
  end;
  { privacy.txt carries no preprocessor names: ISPP expands a name inside
    a quoted string here too, so the old swap replaced the brand with
    itself and the page showed the raw token (0.1.15, 2026-09-14). The
    file is also installed as it is, where nothing would expand it. }
  Result := S;
end;

{ The enrolment entry a deployment supplied, empty when none was.

  Two ways in, because Setup writes its own command line into the log when
  `/LOG` is used: `/ENTRY=` is the convenient one and puts the entry in that
  log, while `/ENTRYFILE=` names a file to read it from and keeps the
  promise this installer has always made. An enrolment code is single-use
  and short-lived — consumed by the very command that logged it — so the
  exposure is small either way, but a deployment that logs should use the
  file and delete it afterwards. Trimmed here so every reader sees the same
  value the page would have. }
function ParamEntry(): String;
var
  Path: String;
  Lines: TArrayOfString;
begin
  Result := Trim(ExpandConstant('{param:ENTRY|}'));
  if Result <> '' then
    Exit;
  Path := Trim(ExpandConstant('{param:ENTRYFILE|}'));
  if (Path = '') or (not FileExists(Path)) then
    Exit;
  { The first line, read as text: `LoadStringFromFile` hands back an
    AnsiString, which does not assign to a String under a Unicode Setup. }
  if LoadStringsFromFile(Path, Lines) and (GetArrayLength(Lines) > 0) then
    Result := Trim(Lines[0]);
end;

function ParamSink(): String;
begin
  Result := Trim(ExpandConstant('{param:SINK|}'));
end;

{ The choice above the fields and the way out below them, laid over the
  query page's own two rows so that Values[0] and Values[1] stay what the
  rest of the script reads. }
procedure LayOutEnrolPage;
var
  Indent, Y, I: Integer;
begin
  Indent := ScaleX(18);
  HaveEntry := TNewRadioButton.Create(EnrolPage);
  HaveEntry.Parent := EnrolPage.Surface;
  HaveEntry.Anchors := [akLeft, akTop, akRight];
  HaveEntry.Caption := 'I have a link or code';
  HaveEntry.SetBounds(0, 0, EnrolPage.SurfaceWidth, ScaleY(17));
  HaveEntry.Checked := True;
  HaveEntry.OnClick := @EnrolChoiceClick;
  Y := HaveEntry.Top + HaveEntry.Height + ScaleY(6);
  for I := 0 to 1 do
  begin
    EnrolPage.PromptLabels[I].SetBounds(Indent, Y, EnrolPage.SurfaceWidth - Indent, EnrolPage.PromptLabels[I].Height);
    EnrolPage.Edits[I].SetBounds(Indent, Y + EnrolPage.PromptLabels[I].Height + ScaleY(3),
      EnrolPage.SurfaceWidth - Indent, EnrolPage.Edits[I].Height);
    Y := EnrolPage.Edits[I].Top + EnrolPage.Edits[I].Height + ScaleY(8);
  end;
  EnrolPage.Edits[0].OnChange := @EnrolEntryChange;
  LocalOnly := TNewRadioButton.Create(EnrolPage);
  LocalOnly.Parent := EnrolPage.Surface;
  LocalOnly.Anchors := [akLeft, akTop, akRight];
  LocalOnly.Caption := 'Not now: keep the measurements on this computer';
  LocalOnly.SetBounds(0, Y + ScaleY(6), EnrolPage.SurfaceWidth, ScaleY(17));
  LocalOnly.OnClick := @EnrolChoiceClick;
  LocalNote := TNewStaticText.Create(EnrolPage);
  LocalNote.Parent := EnrolPage.Surface;
  LocalNote.Anchors := [akLeft, akTop, akRight];
  LocalNote.Caption := 'You can connect any time from the {#BrandName} window.';
  LocalNote.SetBounds(Indent, LocalOnly.Top + LocalOnly.Height + ScaleY(3), EnrolPage.SurfaceWidth - Indent, ScaleY(14));
  if '{#BrandStartUrl}' <> '' then
  begin
    SignUpLink := TNewStaticText.Create(EnrolPage);
    SignUpLink.Parent := EnrolPage.Surface;
    SignUpLink.Anchors := [akLeft, akTop, akRight];
    SignUpLink.Caption := 'No account? Get one free';
    SignUpLink.Cursor := crHand;
    SignUpLink.Font.Color := clBlue;
    SignUpLink.Font.Style := [fsUnderline];
    SignUpLink.OnClick := @SignUpClick;
    SignUpLink.SetBounds(Indent, LocalNote.Top + LocalNote.Height + ScaleY(6), EnrolPage.SurfaceWidth - Indent, ScaleY(14));
  end;
end;

procedure InitializeWizard;
begin
  PrivacyPage := CreateOutputMsgMemoPage(wpWelcome,
    'What this program sends, and what it never sends',
    '{#BrandTagline}',
    'Please read this before continuing.',
    PrivacyText());
  AlreadyEnrolled := ExistingEnrollment();
  { Skipped entirely when this computer is already enrolled (ShouldSkipPage).

    One choice first, then only the field it needs (2026-10-24): both
    fields on screen at once left a person who signed up unsure whether
    both were wanted, and one who downloaded the app with nothing in hand
    unsure that they could go on at all (2026-10-24). }
  EnrolPage := CreateInputQueryPage(PrivacyPage.ID,
    'Connect this computer',
    'Paste the link you were given, or keep the measurements on this computer',
    '');
  EnrolPage.Add('Enrolment link or code:', False);
  EnrolPage.Add('Server address (it came with the code):', False);
  EnrolPage.Values[1] := '{#DefaultSink}';
  LayOutEnrolPage;
  { `/ENTRY=` and `/SINK=` carry what the page asks for, so a machine can be
    set up without a person at the keyboard: a technician's one-liner, or a
    management tool across an office.
    The interactive wizard shows them pre-filled and still asks; a silent
    install uses them and never shows a page at all.

    Without `/ENTRY=` a silent install is still legitimate — an empty entry
    is an explicit local-only installation — so nothing here demands one.
    What must not happen is a silent install that was TOLD to enrol,
    failing, and still reporting success: `GetCustomSetupExitCode` returns
    the enrolment's own code for that, which is what a deployment tool
    reads. An entry that is not a link or a code with its server ends the
    run before anything is installed (`RefuseEntry`), and Setup itself
    exits non-zero. }
  if ParamEntry() <> '' then
    EnrolPage.Values[0] := ParamEntry();
  if ParamSink() <> '' then
    EnrolPage.Values[1] := ParamSink();
  UpdateEnrolPage;
  RecoveryPage := CreateInputQueryPage(wpInstalling,
    'Installed, but setup needs attention',
    'Correct the problem below, then click Retry',
    'Your files are installed. Enrollment and startup still need to finish.' + #13#10 +
    'Your existing device identity and history are kept.' + #13#10 + #13#10 + #13#10);
  RecoveryPage.Add('Enrolment link or code:', False);
  RecoveryPage.Add('Server address (it came with the code):', False);
  RecoveryPage.Edits[0].OnChange := @RecoveryEntryChange;
  LaterButton := TNewButton.Create(WizardForm);
  LaterButton.Parent := RecoveryPage.Surface;
  LaterButton.SetBounds(0, RecoveryPage.SurfaceHeight - ScaleY(28), ScaleX(130), ScaleY(25));
  LaterButton.Caption := 'Finish later';
  LaterButton.OnClick := @FinishLater;
end;

function IsLink(const S: String): Boolean;
begin
  Result := (Pos('https://', Lowercase(S)) = 1) or (Pos('http://', Lowercase(S)) = 1);
end;

{ Every character of the pasted value is checked against a strict set before
  it can become an argument: the code alphabet plus the separators the sink
  ignores; a link is scheme + host characters + /e/ + code. Nothing else is
  passed on, so a quote or a shell character never reaches argv.

  The alphabet and the length come from {#CodeAlphabet} and {#CodeLength},
  written into brand.iss by `hopsense-agent brand --iss` from the binary's
  own constants, which are in turn checked against the sink's by
  spec/conformance/codes.json. A wizard with its own copy of the alphabet
  would be a third opinion on what a valid code is, and that is how someone
  gets told a good code is bad. }
function AllCharsIn(const S, Allowed: String): Boolean;
var
  I: Integer;
begin
  Result := S <> '';
  for I := 1 to Length(S) do
    if Pos(S[I], Allowed) = 0 then
    begin
      Result := False;
      Exit;
    end;
end;

function IsValidCode(const S: String): Boolean;
var
  Bare: String;
  I: Integer;
begin
  { The sink ignores both the display hyphen and a space, so this does too:
    somebody who types the two groups with a space had their good code
    refused here while the sink would have taken it. }
  Bare := '';
  for I := 1 to Length(S) do
    if (S[I] <> '-') and (S[I] <> ' ') then
      Bare := Bare + Uppercase(S[I]);
  Result := (Length(Bare) = {#CodeLength}) and AllCharsIn(Bare, '{#CodeAlphabet}');
end;

function IsValidHost(const S: String): Boolean;
begin
  Result := (S <> '') and (Length(S) <= 253) and AllCharsIn(S, 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-:[]');
end;

function IsValidSink(const S: String): Boolean;
var
  Rest: String;
begin
  Result := False;
  { With or without the scheme, as a person types it beside a code; the
    agent adds https:// (enrol::with_server). }
  if Pos('https://', Lowercase(S)) = 1 then
    Rest := Copy(S, 9, Length(S))
  else if Pos('http://', Lowercase(S)) = 1 then
    Rest := Copy(S, 8, Length(S))
  else
    Rest := S;
  if (Length(Rest) > 0) and (Rest[Length(Rest)] = '/') then
    Rest := Copy(Rest, 1, Length(Rest) - 1);
  Result := IsValidHost(Rest);
end;

function IsValidLink(const S: String): Boolean;
var
  Rest, Host, Code: String;
  P: Integer;
begin
  Result := False;
  if not IsLink(S) then
    Exit;
  Rest := Copy(S, Pos('://', S) + 3, Length(S));
  P := Pos('/e/', Rest);
  if P < 2 then
    Exit;
  Host := Copy(Rest, 1, P - 1);
  Code := Copy(Rest, P + 3, Length(Rest));
  Result := IsValidHost(Host) and IsValidCode(Code);
end;

{ A link carries its server, with or without the scheme it was copied
  with; anything else typed is a code that needs one. }
function IsLinkLike(const S: String): Boolean;
begin
  Result := IsLink(S) or (Pos('/e/', S) > 0);
end;

{ The server's row only after a bare code: a link names its own. }
procedure ShowServerFor(Page: TInputQueryWizardPage; Wanted: Boolean);
var
  Entry: String;
  Shown: Boolean;
begin
  Entry := Trim(Page.Values[0]);
  Shown := Wanted and (Entry <> '') and (not IsLinkLike(Entry));
  Page.PromptLabels[1].Visible := Shown;
  Page.Edits[1].Visible := Shown;
end;

procedure UpdateEnrolPage;
begin
  EnrolPage.PromptLabels[0].Enabled := HaveEntry.Checked;
  EnrolPage.Edits[0].Enabled := HaveEntry.Checked;
  ShowServerFor(EnrolPage, HaveEntry.Checked);
end;

procedure EnrolChoiceClick(Sender: TObject);
begin
  UpdateEnrolPage;
  if HaveEntry.Checked and EnrolPage.Edits[0].Visible then
    WizardForm.ActiveControl := EnrolPage.Edits[0];
end;

procedure EnrolEntryChange(Sender: TObject);
begin
  UpdateEnrolPage;
end;

procedure RecoveryEntryChange(Sender: TObject);
begin
  ShowServerFor(RecoveryPage, True);
end;

procedure SignUpClick(Sender: TObject);
var
  ErrorCode: Integer;
begin
  ShellExec('open', '{#BrandStartUrl}', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
end;

{ Why the entry cannot be used. A plain MsgBox is shown even under
  /SUPPRESSMSGBOXES, and in a silent run nobody would ever answer it, so
  there the reason goes to the setup log instead, without the entry.
  Returning False then ends the silent run before anything is installed,
  as the page holds an interactive one, and Setup exits non-zero. }
procedure RefuseEntry(const Reason: String);
begin
  if WizardSilent then
    Log('Setup: the enrolment entry cannot be used: ' + Reason + ' Nothing was installed.')
  else
    MsgBox(Reason, mbError, MB_OK);
end;

function ValidateEntry(Page: TInputQueryWizardPage): Boolean;
var
  Entry, Sink: String;
begin
  Result := True;
  Entry := Trim(Page.Values[0]);
  Sink := Trim(Page.Values[1]);
  if Entry = '' then
    Exit;
  if IsLinkLike(Entry) then
  begin
    if not IsLink(Entry) then
      Entry := 'https://' + Entry;
    if not IsValidLink(Entry) then
    begin
      RefuseEntry('That does not look like an enrolment link: it is https://<server>/e/XXXX-XXXX with nothing else.');
      Result := False;
    end;
    Exit;
  end;
  if not IsValidCode(Entry) then
  begin
    RefuseEntry('That does not look like an enrolment code. A code is {#CodeLength} characters from {#CodeAlphabet}, shown as XXXX-XXXX.');
    Result := False;
    Exit;
  end;
  if Sink = '' then
  begin
    RefuseEntry('Type the server address that came with the code, or paste the whole link.');
    Result := False;
    Exit;
  end;
  if not IsValidSink(Sink) then
  begin
    RefuseEntry('That does not look like a server address: it is a name such as server.example, with or without https://.');
    Result := False;
  end;
end;

{ Whether the Microsoft Edge WebView2 runtime is on this PC.

  The extra window ("Show details" in the tray menu) is drawn in it.
  Windows 11 ships it; Windows 10 may not, though Windows Update has been
  delivering it for years. Microsoft's own detection is the `pv` value under
  EdgeUpdate\Clients\<the runtime GUID>, per machine or per user, where "0.0.0.0" means
  registered-but-not-installed.

  This installer does NOT install the runtime and does not refuse to install
  without it (decided 2026-09-09). It needs no network and no administrator
  today and that stays true; the agent itself measures, scores, keeps history
  and uploads with no webview involved. The panel binary is installed either
  way, and the AGENT decides whether to offer the menu item by reading these
  same keys at start — so nobody ever clicks an item that does nothing, and a
  runtime that arrives later from Windows Update simply makes the item appear
  at the next logon, with no reinstall. All this page does is say so once. }
function WebView2Present(): Boolean;
var
  Version: String;
begin
  Result := False;
  if RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version)
     or RegQueryStringValue(HKLM, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version)
     or RegQueryStringValue(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) then
    Result := (Version <> '') and (Version <> '0.0.0.0');
end;

#include "setup-flow.iss"

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  StateDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    { Stop the agent before its files go, as an upgrade stops it before
      replacing them (Restart Manager, which the uninstaller does not
      have): deleting the
      logon task leaves the program it started running, with its files,
      history.db and agent.lock open. `autostart remove` ends the task's own
      instance, never a process found by name, and deletes the task; `setup
      stopped` waits for the agent's lock to be free. An agent started some
      other way still holds it, and then nothing of the history is deleted
      under it. }
    RunAgent('autostart remove');
    AgentStopped := RunAgent('setup stopped') = 0;
    if not AgentStopped then
      Log('Uninstall: an agent still holds its lock after autostart remove.');
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    StateDir := ExpandConstant('{localappdata}\{#BrandName}');
    { A silent removal keeps the history, as `hopsense-agent uninstall
      --yes` does on Linux and macOS: deleting it is a person's choice, and
      a box shown to nobody would hold the uninstaller for ever. }
    if DirExists(StateDir) and (not AgentStopped) then
    begin
      Log('Uninstall: the agent is still running, so the history in ' + StateDir + ' is kept.');
      if not UninstallSilent then
        MsgBox('{#BrandName} is still running, so its history in ' + StateDir + ' was kept.' + #13#10 + 'Quit it from its icon in the notification area, then delete that folder if you want it gone.', mbInformation, MB_OK);
    end
    else if DirExists(StateDir) and UninstallSilent then
      Log('Uninstall: silent, so the history in ' + StateDir + ' is kept.')
    else if DirExists(StateDir) then
    begin
      if MsgBox('Delete the local measurement history and device identity in ' + StateDir + ' as well?' + #13#10 + 'Keep it if you plan to reinstall.', mbConfirmation, MB_YESNO) = IDYES then
        DelTree(StateDir, True, True, True);
    end;
  end;
end;

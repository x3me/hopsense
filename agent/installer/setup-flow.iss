{ The same flow runs interactively and silently. No enrollment entry or
  subprocess output is written to the Setup log by anything here — though
  Setup itself echoes its own command line, so `/ENTRY=` lands in the log
  when `/LOG` is used and `/ENTRYFILE=` is the form that does not.
  These commands have bounded
  network/startup waits in the agent and communicate via exit codes. }
function RunAgent(const Parameters: String): Integer;
var
  Code: Integer;
begin
  if Exec(ExpandConstant('{app}\hopsense-agent.exe'), Parameters, '',
      SW_HIDE, ewWaitUntilTerminated, Code) then
    Result := Code
  else
    Result := -1;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Scheduler, Tasks, Task: Variant;
  I: Integer;
begin
  Result := '';
  if TaskPaused then Exit;
  try
    Scheduler := CreateOleObject('Schedule.Service');
    Scheduler.Connect();
    Tasks := Scheduler.GetFolder('\').GetTasks(1);
    for I := 1 to Tasks.Count do
    begin
      Task := Tasks.Item(I);
      if CompareText(Task.Name, '{#BrandName} Agent') = 0 then
      begin
        { Refuse to replace a task that does not launch this installation. }
        if (Task.Definition.Actions.Count <> 1) or
           (CompareText(Task.Definition.Actions.Item(1).Path,
             ExpandConstant('{app}\hopsense-agent.exe')) <> 0) then
        begin
          Result := 'The {#BrandName} Agent startup task points to another installation. Use its existing install folder, or remove that task in Task Scheduler before retrying.';
          Exit;
        end;
        TaskWasRunning := Task.State = 4;
        if Task.Enabled then
        begin
          { Otherwise RestartOnFailure can relaunch the old agent while the
            installer is replacing files or waiting for an enrollment retry. }
          Task.Enabled := False;
          PausedTask := Task;
          TaskPaused := True;
        end;
        Exit;
      end;
    end;
  except
    Result := 'Windows could not prepare the startup task for this update. Check that Task Scheduler is available for your Windows account, then retry. No files have been replaced.';
  end;
end;

procedure DeinitializeSetup;
var
  RestartedTask: Variant;
begin
  if TaskPaused and (not StartupReplaced) then
  begin
    try
      PausedTask.Enabled := True;
      if TaskWasRunning then RestartedTask := PausedTask.Run(Unassigned);
    except
      Log('Could not restore the previous startup task: ' + GetExceptionMessage);
      if not WizardSilent then
        MsgBox('Windows could not restore the previous {#BrandName} startup task. Run this installer again to repair startup. Your enrollment and history are kept.', mbError, MB_OK);
    end;
  end;
end;

procedure TryCompleteSetup;
var
  Code: Integer;
  Parameters: String;
begin
  SetupComplete := False;
  SetupFailure := 101;
  if not EnrolDone then
  begin
    WizardForm.StatusLabel.Caption := 'Connecting this computer...';
    { The entry itself is never logged — an enrolment link carries a
      capability — but whether one was supplied is what tells an operator
      why a silent install produced a local-only agent. }
    if Trim(EnrolPage.Values[0]) = '' then
      Log('Setup: no enrolment entry supplied; installing local-only.')
    else
      Log('Setup: enrolment entry supplied; connecting.');
    Parameters := 'setup enrol --entry "' + Trim(EnrolPage.Values[0]) + '"';
    if (Trim(EnrolPage.Values[0]) <> '') and (not IsLinkLike(Trim(EnrolPage.Values[0]))) then
      Parameters := Parameters + ' --sink "' + Trim(EnrolPage.Values[1]) + '"';
    Code := RunAgent(Parameters);
    case Code of
      0: EnrolDone := True;
      10: FailureText := 'The server did not accept this code. It may be expired or already used. Get a new enrollment link or code, paste it below, then click Retry.';
      11: FailureText := 'The enrollment server could not be reached. Check the server address and your connection, then click Retry. You can keep the same code unless it expires.';
      13: FailureText := 'Check the enrollment link, or enter the code and server address, then click Retry.';
      14: FailureText := 'The server already knows this device key, but enrollment is missing on this computer. Ask your provider to recover the existing device, then retry. Keep your local identity and history.';
    else
      FailureText := 'Enrollment could not be saved or completed. Check free disk space and access to your local app data, then click Retry. Your existing identity is kept. If this continues, share the agent diagnostic report with support.';
    end;
    if not EnrolDone then
    begin
      Log('Setup incomplete: enrollment did not finish (exit ' + IntToStr(Code) + ').');
      Exit;
    end;
  end;

  SetupFailure := 102;
  WizardForm.StatusLabel.Caption := 'Setting up automatic startup...';
  Code := RunAgent('autostart install');
  if Code <> 0 then
  begin
    FailureText := 'Windows could not register or start the automatic startup task. Check that Task Scheduler is available and allowed for your Windows account, then click Retry. Enrollment is already complete or was skipped; no new code is needed.';
    Log('Setup incomplete: startup request failed (exit ' + IntToStr(Code) + ').');
    Exit;
  end;
  StartupReplaced := True;

  WizardForm.StatusLabel.Caption := 'Waiting for the agent to publish live status (up to one minute)...';
  Code := RunAgent('setup ready');
  if Code <> 0 then
  begin
    FailureText := 'Windows accepted the startup request, but the agent did not publish live status within one minute. Check whether Windows Security blocked it and whether local app data is writable, then click Retry. Your enrollment and history are kept; no new code is needed.';
    Log('Setup incomplete: agent readiness was not confirmed (exit ' + IntToStr(Code) + ').');
    Exit;
  end;
  SetupComplete := True;
  SetupFailure := 0;
end;

procedure RefreshRecovery;
begin
  RecoveryPage.SubCaptionLabel.Caption := FailureText;
  RecoveryPage.Values[0] := EnrolPage.Values[0];
  RecoveryPage.Values[1] := EnrolPage.Values[1];
  RecoveryPage.Edits[0].Enabled := not EnrolDone;
  RecoveryPage.Edits[1].Enabled := not EnrolDone;
  ShowServerFor(RecoveryPage, not EnrolDone);
  WizardForm.NextButton.Caption := 'Retry';
  WizardForm.BackButton.Enabled := False;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID = EnrolPage.ID then
  begin
    { "Not now" is local-only, whatever was typed before it was chosen. A
      silent install never sees the page: an empty /ENTRY= is local-only
      there, as it always was. }
    if LocalOnly.Checked then
      EnrolPage.Values[0] := ''
    else if (Trim(EnrolPage.Values[0]) = '') and (not WizardSilent) then
    begin
      MsgBox('Paste the link or code you were given, or choose "Not now".', mbError, MB_OK);
      Result := False;
      Exit;
    end;
    Result := ValidateEntry(EnrolPage);
  end
  else if (CurPageID = RecoveryPage.ID) and (not SetupDeferred) then
  begin
    if (not EnrolDone) and (not ValidateEntry(RecoveryPage)) then
    begin
      Result := False;
      Exit;
    end;
    EnrolPage.Values[0] := RecoveryPage.Values[0];
    EnrolPage.Values[1] := RecoveryPage.Values[1];
    RecoveryPage.SubCaptionLabel.Caption := 'Retrying setup. Startup verification may take up to one minute...';
    TryCompleteSetup;
    Result := SetupComplete;
    if not Result then RefreshRecovery;
  end;
end;

procedure FinishLater(Sender: TObject);
begin
  SetupDeferred := True;
  WizardForm.NextButton.OnClick(WizardForm.NextButton);
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := ((PageID = RecoveryPage.ID) and (SetupComplete or WizardSilent)) or
    ((PageID = EnrolPage.ID) and AlreadyEnrolled);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = RecoveryPage.ID then RefreshRecovery;
  if (CurPageID = wpFinished) and (not SetupComplete) then
  begin
    WizardForm.FinishedHeadingLabel.Caption := '{#BrandName} setup is incomplete';
    WizardForm.FinishedLabel.Caption := 'The application files are installed, but setup needs attention.' + #13#10 + #13#10 +
      FailureText + #13#10 + #13#10 + 'Run this installer again to finish. Your device identity and history are kept.';
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    PostInstallReached := True;
    TryCompleteSetup;
    if SetupComplete and (not WizardSilent) and (not WebView2Present()) then
      MsgBox('{#BrandName} is running.' + #13#10 + #13#10 +
        'The details window needs the Microsoft Edge WebView2 runtime, which this PC does not have. Measurement and uploads work without it. The window becomes available after the runtime is installed and the agent restarts.', mbInformation, MB_OK);
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if PostInstallReached and (not SetupComplete) then Result := SetupFailure;
end;

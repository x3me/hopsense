# Build the Windows installer for each brand named (`hopsense` unless told
# otherwise). Run from `probe/`:
#
#   pwsh agent/installer/build.ps1
#
# One script, called by both ci.yml and release.yml, because two spellings of
# the same recipe is how one of them stays broken. The release job had its own
# copy and it was wrong in three ways at once: it never generated brand.iss,
# so ISCC stopped at "File not found: brand.iss"; it collected the installers
# from `Output` while the .iss writes them to `out`; and it built the brands in
# an order that left the wrong one in target/release. Only the CI copy was ever
# exercised, so only the CI copy was ever right (found by the first release,
# 2026-09-09).
#
# Brand order matters: the LAST brand built is the one whose bare
# hopsense-agent.exe is left in target/release, and the release attaches that
# as the HopSense binary. macOS packages in the same order for the same reason.
# One brand since 2026-09-25; a white-label
# brand goes before 'hopsense' for the reason above.
param([string[]]$Brands = @('hopsense'))

$ErrorActionPreference = 'Stop'

# The panel, once, outside the brand loop.
#
# Two reasons it is not in the loop. It is its OWN Cargo workspace
# (panel/Cargo.toml declares `[workspace]`), deliberately, so that a plain
# `cargo build --release` here does not drag Tauri and a webview toolkit
# into the agent's build or its lock file — which also means nothing builds
# it unless something says so, and this is that something. And it is brand
# neutral: it takes its name and its state directory from the environment
# and the command line the tray starts it with, so one build goes into every
# brand's installer and none carries a string another should not.
cargo build --release --manifest-path panel\Cargo.toml
if ($LASTEXITCODE -ne 0) { exit 1 }
if (-not (Test-Path 'panel\target\release\hopsense-panel.exe')) {
  Write-Error 'the panel did not build; the installer would ship without "Show details"'
  exit 1
}
& "$PSScriptRoot\check-runtime.ps1" -Path 'panel\target\release\hopsense-panel.exe'

foreach ($brand in $Brands) {
  $env:HOPSENSE_BRAND = $brand
  cargo build --release
  if ($LASTEXITCODE -ne 0) { exit 1 }
  & "$PSScriptRoot\check-runtime.ps1" -Path 'target\release\hopsense-agent.exe'

  # The brand pack is compiled into the binary, so the binary is what knows
  # the installer's names and GUIDs. Ascii, because ISCC's #include does not
  # take the BOM PowerShell writes by default.
  & .\target\release\hopsense-agent.exe brand --iss | Out-File -Encoding ascii agent\installer\brand.iss
  if ($LASTEXITCODE -ne 0) { exit 1 }

  & "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" /Qp agent\installer\hopsense.iss
  if ($LASTEXITCODE -ne 0) { exit 1 }
}

Get-ChildItem agent\installer\out

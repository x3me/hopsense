# Check the built PE files, not just the compiler flags. Hosted build machines
# have the VC++ runtime installed and can otherwise hide a broken installer.
param([Parameter(Mandatory)][string[]]$Path)
$ErrorActionPreference = 'Stop'

$command = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
if ($command) {
  $dumpbin = $command.Source
} else {
  $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
  if (-not (Test-Path -LiteralPath $vswhere)) { throw 'MSVC dumpbin is required to verify Windows runtime dependencies.' }
  $candidates = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe')
  if ($LASTEXITCODE -ne 0 -or $candidates.Count -eq 0) { throw 'Could not find MSVC dumpbin.' }
  $dumpbin = $candidates[0]
}

foreach ($binary in $Path) {
  $file = (Get-Item -LiteralPath $binary -ErrorAction Stop).FullName
  $output = & $dumpbin /NOLOGO /DEPENDENTS $file 2>&1
  if ($LASTEXITCODE -ne 0) { throw "Cannot inspect runtime dependencies: $file" }
  $imports = [regex]::Matches(($output -join "`n"), '(?im)^\s*((?:vcruntime|msvcp|msvcr|concrt|vcomp)\d[\w.-]*\.dll)\s*$')
  if ($imports.Count -gt 0) {
    $names = @($imports | ForEach-Object { $_.Groups[1].Value }) -join ', '
    throw "$file requires $names. Link the C runtime statically so a clean Windows installation can run it."
  }
  Write-Host "$(Split-Path $file -Leaf): no Visual C++ runtime DLL imports."
}

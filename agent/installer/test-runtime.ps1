# Exercise the packaging gate against real static and dynamic MSVC executables.
$ErrorActionPreference = 'Stop'
$dir = Join-Path ([IO.Path]::GetTempPath()) ('hopsense-runtime-test-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $dir
try {
  $source = Join-Path $dir 'fixture.rs'
  'fn main() { println!("{}", std::env::var("OS").unwrap_or_default()); }' | Set-Content -Encoding ASCII $source
  foreach ($mode in @('static', 'dynamic')) {
    $binary = Join-Path $dir ($mode + '.exe')
    $feature = if ($mode -eq 'static') { '+crt-static' } else { '-crt-static' }
    & rustc --target x86_64-pc-windows-msvc -C "target-feature=$feature" $source -o $binary
    if ($LASTEXITCODE -ne 0) { throw "Could not build $mode runtime fixture." }
  }
  & "$PSScriptRoot\check-runtime.ps1" -Path (Join-Path $dir 'static.exe')
  $rejected = $false
  try { & "$PSScriptRoot\check-runtime.ps1" -Path (Join-Path $dir 'dynamic.exe') }
  catch {
    if ($_.Exception.Message -notmatch 'requires .*\.dll') { throw }
    $rejected = $true
  }
  if (-not $rejected) { throw 'The packaging gate accepted a binary needing the Visual C++ redistributable.' }
  Write-Host 'Runtime gate accepts static linkage and rejects a real dynamic-runtime fixture.'
} finally {
  Remove-Item -LiteralPath $dir -Recurse -Force
}

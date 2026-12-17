# The native binary set and release profile must match local packaging.
param([switch]$Wpf)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$cargo = (Get-Command cargo -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
if (-not $cargo -and (Test-Path "$env:USERPROFILE\.cargo\bin\cargo.exe")) { $cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe" }
if (-not $cargo) { throw 'cargo not found: Rust toolchain is required to build the Rust backend workspace' }
Push-Location "$repo\rust"
try {
  $buildArgs = @('build','--release','--locked','--workspace')
  if ($wpf) { $buildArgs += @('--exclude','nekodrop-desktop','--exclude','nekodrop-plugin-host') }
  else {
    $buildArgs = @('build','--release','--locked','-p','nekodrop-gpui','-p','nekodrop-mcp','-p','nekodrop-engine',
                   '-p','nekodrop-plugin-host','-p','nekodrop-huaweishare','-p','nekodrop-flclash-shim')
  }
  & $cargo @buildArgs
  if ($LASTEXITCODE -ne 0) { throw 'Rust backend workspace build failed' }
} finally { Pop-Location }

# Run from any directory on the shared development machine. Other Windows
# checkouts can provide CORE_RUST_TEST_DATABASE_URL and their own cargo on PATH.
param([switch]$Compare, [string]$DependencyRoot)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$slot = 'C:\nex-worktrees\cargo-slot.ps1'
$fixture = 'C:\nex-worktrees\pg-test.ps1'
if (-not $env:CORE_RUST_TEST_DATABASE_URL -and (Test-Path -LiteralPath $fixture)) { . $fixture }
if (-not $env:CORE_RUST_TEST_DATABASE_URL -or ([uri]$env:CORE_RUST_TEST_DATABASE_URL).AbsolutePath -notmatch 'test') {
    throw 'An empty loopback PostgreSQL test database is required.'
}
$env:CARGO_BUILD_JOBS = '2'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$stable = Join-Path $env:USERPROFILE '.rustup/toolchains/stable-x86_64-pc-windows-msvc/bin'
if (Test-Path -LiteralPath $stable) { $env:PATH = "$stable;$env:PATH" }
Remove-Item Env:HTTPS_PROXY,Env:HTTP_PROXY,Env:ALL_PROXY -ErrorAction SilentlyContinue
$flags = @('test')
if (Test-Path -LiteralPath $slot) {
    $flags += @('--config','C:/nex-worktrees/cargo-mirror.toml')
    $env:CARGO_TARGET_DIR = Join-Path 'C:\nex-worktrees' ('target-' + (Split-Path (Resolve-Path "$root/../..") -Leaf))
}
$flags += @('--locked','--all-features','-p','core-edge','-p','core-service','--lib','--','--nocapture','--test-threads=2')
if ($Compare) {
    if ($DependencyRoot) { $env:CORE_LEGACY_DEPENDENCIES = (Resolve-Path $DependencyRoot).Path }
    $flags += @('--ignored','compose::integration::compare::legacy_round_trip')
} else {
    $flags += @('compose::integration::real_listeners_and_signed_workspace_round_trip','compose::integration::active_sse_drains_on_shutdown','compose::restart::')
}
Push-Location $root
try {
    if (Test-Path -LiteralPath $slot) { & $slot @flags } else { & cargo @flags }
    if ($LASTEXITCODE -ne 0) { throw "Rust fixture failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}

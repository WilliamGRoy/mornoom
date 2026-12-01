[CmdletBinding()]
param(
    [string]$DatabaseUrl = "postgres://mornoom_dev:devpassword@127.0.0.1:5432/mornoom",
    [string]$CsrPath     = ".\dev-data\snapshots\dev\graph.csr",
    [string]$PprPath     = ".\dev-data\snapshots\dev\ppr.bin",
    [string]$ApiBindAddr = "127.0.0.1:8080",
    [string]$UiHost      = "127.0.0.1",
    [int]$UiPort         = 5173,
    [switch]$OpenBrowser,
    [switch]$SkipDocker
)

$ErrorActionPreference = "Stop"

$repoRoot = if ($PSScriptRoot) { Split-Path -Parent $PSScriptRoot } else { (Get-Location).Path }
$webDir   = Join-Path $repoRoot "web"

# Resolve snapshot paths relative to repo root
$resolvedCsr = if ([System.IO.Path]::IsPathRooted($CsrPath)) { $CsrPath } else { Join-Path $repoRoot $CsrPath }
$resolvedPpr = if ([System.IO.Path]::IsPathRooted($PprPath)) { $PprPath } else { Join-Path $repoRoot $PprPath }

if (-not (Test-Path $resolvedCsr)) {
    throw "Missing CSR snapshot at '$resolvedCsr'. Run ingest_ch first."
}
if (-not (Test-Path $resolvedPpr)) {
    throw "Missing PPR snapshot at '$resolvedPpr'. Run build_ppr first."
}
if (-not (Test-Path (Join-Path $webDir "package.json"))) {
    throw "Missing web\package.json at '$webDir'."
}

# 1. Ensure PostgreSQL 18 container is running and accepting connections
if (-not $SkipDocker) {
    $running = docker ps -q --filter "name=^mornoom-pg18$"
    if (-not $running) {
        Write-Host "Starting mornoom-pg18 container..."
        docker start mornoom-pg18 | Out-Null
    }

    $ready = $false
    for ($i = 0; $i -lt 15; $i++) {
        docker exec mornoom-pg18 pg_isready -U mornoom_dev -d mornoom *> $null
        if ($LASTEXITCODE -eq 0) {
            $ready = $true
            break
        }
        Start-Sleep -Seconds 1
    }
    if (-not $ready) {
        throw "mornoom-pg18 did not become ready within 15 seconds."
    }
    Write-Host "PostgreSQL 18 (mornoom-pg18) is ready."
}

# Pick PowerShell 7 (pwsh) if installed, otherwise Windows PowerShell
$shell = if (Get-Command pwsh -ErrorAction SilentlyContinue) { "pwsh" } else { "powershell.exe" }

function Start-DevWindow {
    param(
        [string]$Title,
        [string]$WorkingDir,
        [string]$CommandBody
    )
    $fullScript = "`$Host.UI.RawUI.WindowTitle = '$Title'`n$CommandBody"
    $encoded    = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($fullScript))
    Start-Process -FilePath $shell -WorkingDirectory $WorkingDir -ArgumentList @("-NoExit", "-EncodedCommand", $encoded) | Out-Null
}

# 2. Launch mornoom_api in its own window
$apiCommand = @"
`$env:DATABASE_URL  = '$DatabaseUrl'
`$env:CSR_PATH      = '$resolvedCsr'
`$env:PPR_PATH      = '$resolvedPpr'
`$env:API_BIND_ADDR = '$ApiBindAddr'

Write-Host "Starting mornoom_api on http://$ApiBindAddr" -ForegroundColor Cyan
Write-Host "  CSR: $resolvedCsr"
Write-Host "  PPR: $resolvedPpr"
cargo run --release --bin mornoom_api
"@

Start-DevWindow -Title "mornoom_api ($ApiBindAddr)" -WorkingDir $repoRoot -CommandBody $apiCommand

# 3. Launch Vite UI in its own window
$openFlag = if ($OpenBrowser) { " --open" } else { "" }
$uiCommand = @"
if (-not (Test-Path '.\node_modules')) {
    Write-Host "Installing npm dependencies..." -ForegroundColor Yellow
    npm install
}
Write-Host "Starting mornoom Vite UI on http://${UiHost}:${UiPort}/" -ForegroundColor Green
npm run dev -- --host $UiHost --port $UiPort --strictPort$openFlag
"@

Start-DevWindow -Title "mornoom_web (http://${UiHost}:${UiPort})" -WorkingDir $webDir -CommandBody $uiCommand

Write-Host "Launched mornoom_api (http://$ApiBindAddr) and Vite UI (http://${UiHost}:${UiPort}/)."
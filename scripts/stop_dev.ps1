[CmdletBinding()]
param(
    [int]$ApiPort = 8080,
    [int]$UiPort  = 5173,
    [switch]$KeepWindows,
    [switch]$StopDocker
)

$ErrorActionPreference = "Stop"

function Stop-ProcessTree {
    param([int]$RootPid)
    if ($RootPid -le 0 -or $RootPid -eq $PID) { return }

    $children = Get-CimInstance Win32_Process -Filter "ParentProcessId = $RootPid" -ErrorAction SilentlyContinue
    foreach ($child in $children) {
        Stop-ProcessTree -RootPid ([int]$child.ProcessId)
    }
    Stop-Process -Id $RootPid -Force -ErrorAction SilentlyContinue
}

function Stop-PortListener {
    param(
        [int]$Port,
        [string]$Label,
        [string[]]$ExpectedNames
    )
    $conns = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
    if (-not $conns) {
        Write-Host "$Label (port $Port): not running." -ForegroundColor DarkGray
        return
    }

    $pids = $conns | Select-Object -ExpandProperty OwningProcess -Unique
    foreach ($ownerPid in $pids) {
        if ($ownerPid -eq $PID) { continue }
        $proc = Get-Process -Id $ownerPid -ErrorAction SilentlyContinue
        if (-not $proc) { continue }

        if ($ExpectedNames -and ($ExpectedNames -notcontains $proc.ProcessName)) {
            Write-Warning "Skipping port $Port PID $ownerPid ($($proc.ProcessName)) — does not match expected [$($ExpectedNames -join ', ')]."
            continue
        }

        Write-Host "Stopping $Label PID $ownerPid ($($proc.ProcessName)) on port $Port..." -ForegroundColor Yellow
        Stop-ProcessTree -RootPid $ownerPid
    }
}

# 1. Stop listeners on API and Vite ports
Stop-PortListener -Port $ApiPort -Label "mornoom_api" -ExpectedNames @("mornoom_api")
Stop-PortListener -Port $UiPort  -Label "Vite UI"     -ExpectedNames @("node")

# 2. Catch any lingering mornoom_api.exe even if not yet bound to a port
Get-Process -Name "mornoom_api" -ErrorAction SilentlyContinue | ForEach-Object {
    Write-Host "Stopping remaining mornoom_api PID $($_.Id)..." -ForegroundColor Yellow
    Stop-ProcessTree -RootPid $_.Id
}

# 3. Close the titled dev PowerShell windows launched by start_dev.ps1
if (-not $KeepWindows) {
    $devShells = Get-Process -Name "pwsh", "powershell" -ErrorAction SilentlyContinue |
        Where-Object {
            $_.Id -ne $PID -and (
                $_.MainWindowTitle -like "mornoom_api (*" -or
                $_.MainWindowTitle -like "mornoom_web (*"
            )
        }

    foreach ($win in $devShells) {
        Write-Host "Closing dev window '$($win.MainWindowTitle)' (PID $($win.Id))..." -ForegroundColor Cyan
        Stop-ProcessTree -RootPid $win.Id
    }
}

# 4. Wait briefly for ports and mmap file handles to clear
foreach ($port in @($ApiPort, $UiPort)) {
    for ($i = 0; $i -lt 10; $i++) {
        $stillUp = Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue
        if (-not $stillUp) { break }
        Start-Sleep -Milliseconds 300
    }
}

# 5. Optionally stop PostgreSQL 18 container
if ($StopDocker) {
    $running = docker ps -q --filter "name=^mornoom-pg18$"
    if ($running) {
        Write-Host "Stopping mornoom-pg18 container..." -ForegroundColor Cyan
        docker stop mornoom-pg18 | Out-Null
    } else {
        Write-Host "mornoom-pg18 is already stopped." -ForegroundColor DarkGray
    }
}

Write-Host "mornoom dev services stopped." -ForegroundColor Green
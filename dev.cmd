@echo off
setlocal enabledelayedexpansion
REM ====================================================================
REM  PatientSpace Windows dev startup script (dev.cmd)
REM
REM  Starts the Rust hub + Rust core + Svelte frontend, all in the
REM  background. Logs go to %TEMP%\patientspace-logs\*.log
REM
REM  Usage:
REM    dev.cmd            Start everything (default)
REM    dev.cmd stop       Stop all services
REM    dev.cmd restart    Stop and start again
REM    dev.cmd status     Show running status
REM    dev.cmd seed       Seed 50 synthetic patients
REM    dev.cmd logs       Open log files in Notepad
REM    dev.cmd help       Show this message
REM
REM  Requirements (auto-installed if missing):
REM    - Rust (cargo)     via rustup
REM    - Bun              via PowerShell bootstrap
REM ====================================================================

REM ---- Resolve script directory ----
set "ROOT_DIR=%~dp0"
REM Strip trailing backslash
if "%ROOT_DIR:~-1%"=="\" set "ROOT_DIR=%ROOT_DIR:~0,-1%"

set "PID_DIR=%TEMP%\patientspace-pids"
set "LOG_DIR=%TEMP%\patientspace-logs"
if not exist "%PID_DIR%" mkdir "%PID_DIR%"
if not exist "%LOG_DIR%" mkdir "%LOG_DIR%"

REM ---- Colors (approximated with text since cmd doesn't support ANSI reliably) ----
set "INFO=[INFO] "
set "WARN=[WARN] "
set "ERR=[ERROR] "

REM ---- Parse command ----
set "CMD=%~1"
if "%CMD%"=="" set "CMD=start"

if /i "%CMD%"=="start"   goto cmd_start
if /i "%CMD%"=="stop"    goto cmd_stop
if /i "%CMD%"=="restart" goto cmd_restart
if /i "%CMD%"=="status"  goto cmd_status
if /i "%CMD%"=="seed"    goto cmd_seed
if /i "%CMD%"=="logs"    goto cmd_logs
if /i "%CMD%"=="reset"   goto cmd_reset
if /i "%CMD%"=="help"    goto cmd_help
if /i "%CMD%"=="/?"      goto cmd_help
echo %ERR%Unknown command: %CMD%
goto cmd_help

REM ====================================================================
REM  Helpers
REM ====================================================================

REM Check if a process is running by reading its PID file.
REM Sets %IS_RUNNING% to 1 if running, 0 otherwise.
:check_running
set "IS_RUNNING=0"
set "CR_PIDFILE=%~1"
if not exist "%CR_PIDFILE%" goto :eof
set /p CR_PID=<"%CR_PIDFILE%"
if "%CR_PID%"=="" goto :eof
REM Use tasklist to check if the PID is alive
tasklist /fi "PID eq %CR_PID%" 2>nul | find "%CR_PID%" >nul && set "IS_RUNNING=1"
goto :eof

REM Start a background process and save its PID.
REM %1 = name (hub/core/frontend), rest = command + args
:start_process
set "SP_NAME=%~1"
set "SP_PIDFILE=%PID_DIR%\%SP_NAME%.pid"
set "SP_LOGFILE=%LOG_DIR%\%SP_NAME%.log"
call :check_running "%SP_PIDFILE%"
if "!IS_RUNNING!"=="1" (
    set /p SP_PID=<"%SP_PIDFILE%"
    echo %WARN%%SP_NAME% is already running ^(PID !SP_PID!^)
    goto :eof
)
echo %INFO%Starting %SP_NAME%...

REM Build the full command line (everything after the name)
set "SP_CMD="
:sp_loop
shift
if "%~1"=="" goto sp_done
if defined SP_CMD (set "SP_CMD=!SP_CMD! %~1") else (set "SP_CMD=%~1")
goto sp_loop
:sp_done

REM Use PowerShell to start the process in the background via cmd /c,
REM redirect output to the log file, and write the PID to the pidfile.
REM We wrap in cmd /c so the full command line (cargo run -p ...) works.
powershell -NoProfile -Command ^
    "$p = Start-Process -FilePath 'cmd.exe' -ArgumentList '/c %SP_CMD%' -WindowStyle Hidden -PassThru -RedirectStandardOutput '%SP_LOGFILE%' -RedirectStandardError '%SP_LOGFILE%'; $p.Id | Out-File -Encoding ascii -NoNewline '%SP_PIDFILE%'"

REM Wait a moment for the process to stabilize
timeout /t 2 /nobreak >nul

call :check_running "%SP_PIDFILE%"
if "!IS_RUNNING!"=="1" (
    set /p SP_PID=<"%SP_PIDFILE%"
    echo %INFO%  %SP_NAME% started ^(PID !SP_PID!^)
) else (
    echo %ERR%  %SP_NAME% failed to start. Last 10 lines of log:
    powershell -NoProfile -Command "Get-Content '%SP_LOGFILE%' -Tail 10 2>$null"
)
goto :eof

REM Stop a process by PID file.
:stop_process
set "ST_NAME=%~1"
set "ST_PIDFILE=%PID_DIR%\%ST_NAME%.pid"
call :check_running "%ST_PIDFILE%"
if "!IS_RUNNING!"=="0" (
    echo %INFO%%ST_NAME% is not running
    if exist "%ST_PIDFILE%" del "%ST_PIDFILE%"
    goto :eof
)
set /p ST_PID=<"%ST_PIDFILE%"
echo %INFO%Stopping %ST_NAME% ^(PID %ST_PID%^)...
taskkill /pid %ST_PID% /f >nul 2>&1
del "%ST_PIDFILE%" 2>nul
echo %INFO%  %ST_NAME% stopped
goto :eof

REM Check health of a URL. Sets %HEALTHY% to 1 if responding.
:check_health
set "HEALTHY=0"
set "CH_URL=%~1"
powershell -NoProfile -Command ^
    "try { $r = Invoke-WebRequest -Uri '%CH_URL%' -UseBasicParsing -TimeoutSec 3 -ErrorAction Stop; if ($r.StatusCode -eq 200) { exit 0 } else { exit 1 } } catch { exit 1 }"
if !errorlevel! equ 0 set "HEALTHY=1"
goto :eof

REM ====================================================================
REM  Install helpers
REM ====================================================================

:install_rust
echo %INFO%Rust is not installed. Installing via rustup...
echo %INFO%This will download rustup-init.exe and install the stable toolchain.
echo %INFO%You may be prompted to choose installation options — accept the defaults.
REM Download rustup-init.exe
powershell -NoProfile -Command ^
    "Invoke-WebRequest -Uri 'https://win.rustup.rs/x86_64' -OutFile '%TEMP%\rustup-init.exe' -UseBasicParsing"
if not exist "%TEMP%\rustup-init.exe" (
    echo %ERR%Failed to download rustup-init.exe
    exit /b 1
)
REM Run rustup-init with default options
"%TEMP%\rustup-init.exe" -y --default-toolchain stable --profile minimal
if !errorlevel! neq 0 (
    echo %ERR%rustup installation failed
    del "%TEMP%\rustup-init.exe" 2>nul
    exit /b 1
)
del "%TEMP%\rustup-init.exe" 2>nul
REM Add cargo to PATH for this session
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
echo %INFO%Rust installed successfully.
goto :eof

:install_bun
echo %INFO%Bun is not installed. Installing via PowerShell...
powershell -NoProfile -Command ^
    "irm bun.sh/install.ps1 | iex"
if !errorlevel! neq 0 (
    echo %ERR%Bun installation failed. Please install manually from https://bun.sh
    exit /b 1
)
REM Bun installs to %USERPROFILE%\.bun\bin
set "PATH=%USERPROFILE%\.bun\bin;%PATH%"
echo %INFO%Bun installed successfully.
goto :eof

REM ====================================================================
REM  Commands
REM ====================================================================

:cmd_start
echo %INFO%=== Starting PatientSpace dev environment ===

REM ---- Check for Rust ----
where cargo >nul 2>&1
if !errorlevel! neq 0 (
    REM Check if cargo exists in default location but isn't on PATH
    if exist "%USERPROFILE%\.cargo\bin\cargo.exe" (
        set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
        echo %INFO%Found Rust in default location, added to PATH.
    ) else (
        call :install_rust
        if !errorlevel! neq 0 goto :eof
    )
)

REM ---- Check for Bun ----
where bun >nul 2>&1
if !errorlevel! neq 0 (
    if exist "%USERPROFILE%\.bun\bin\bun.exe" (
        set "PATH=%USERPROFILE%\.bun\bin;%PATH%"
        echo %INFO%Found Bun in default location, added to PATH.
    ) else (
        call :install_bun
        if !errorlevel! neq 0 goto :eof
    )
)

cd /d "%ROOT_DIR%"

REM ---- 1. Build Rust binaries ----
echo %INFO%Building Rust binaries ^(this may take a few minutes on first run^)...
cargo build -p patientspace-hub -p patientspace-core 2>&1
if !errorlevel! neq 0 (
    echo %ERR%Rust build failed. See errors above.
    goto :eof
)
echo %INFO%  Rust build complete

REM ---- 2. Start hub ----
set "PATIENTSPACE_HUB_BIND=0.0.0.0:8081"
set "PATIENTSPACE_HUB_DATABASE_URL=sqlite:%ROOT_DIR%\patientspace-hub.db?mode=rwc"
call :start_process hub cargo run -p patientspace-hub
if "!IS_RUNNING!"=="0" (
    echo %ERR%Failed to start hub. Aborting.
    goto :eof
)

REM Wait for hub to be ready (cargo run may need to compile, give 60s)
echo %INFO%Waiting for hub to be ready...
set "HUB_READY=0"
for /l %%i in (1,1,60) do (
    if "!HUB_READY!"=="0" (
        call :check_health "http://127.0.0.1:8081/health"
        if "!HEALTHY!"=="1" (
            echo %INFO%  Hub is ready
            set "HUB_READY=1"
        ) else (
            timeout /t 1 /nobreak >nul
        )
    )
)
if "!HUB_READY!"=="0" (
    echo %ERR%Hub did not become ready in 60s. Check %LOG_DIR%\hub.log
    powershell -NoProfile -Command "Get-Content '%LOG_DIR%\hub.log' -Tail 20 2>$null"
    goto :eof
)

REM ---- 3. Start core ----
echo %INFO%Starting core...
set "PATIENTSPACE_FACILITY_ID=F-DEV1"
set "PATIENTSPACE_BIND=0.0.0.0:8080"
set "PATIENTSPACE_DATABASE_URL=sqlite:%ROOT_DIR%\patientspace-dev.db?mode=rwc"
set "PATIENTSPACE_HUB_URL=http://127.0.0.1:8081"
set "RUST_LOG=info"
call :start_process core cargo run -p patientspace-core
if "!IS_RUNNING!"=="0" (
    echo %ERR%Failed to start core. Aborting.
    goto :eof
)

REM Wait for core to be ready
echo %INFO%Waiting for core to be ready...
set "CORE_READY=0"
for /l %%i in (1,1,60) do (
    if "!CORE_READY!"=="0" (
        call :check_health "http://127.0.0.1:8080/health"
        if "!HEALTHY!"=="1" (
            echo %INFO%  Core is ready
            set "CORE_READY=1"
        ) else (
            timeout /t 1 /nobreak >nul
        )
    )
)
if "!CORE_READY!"=="0" (
    echo %ERR%Core did not become ready in 60s. Check %LOG_DIR%\core.log
    powershell -NoProfile -Command "Get-Content '%LOG_DIR%\core.log' -Tail 20 2>$null"
    goto :eof
)

REM ---- 4. Install frontend deps if needed ----
if not exist "%ROOT_DIR%\frontend\node_modules" (
    echo %INFO%Installing frontend dependencies...
    cd /d "%ROOT_DIR%\frontend"
    bun install
    if !errorlevel! neq 0 (
        echo %ERR%Failed to install frontend dependencies.
        goto :eof
    )
    cd /d "%ROOT_DIR%"
)

REM ---- 5. Start frontend ----
cd /d "%ROOT_DIR%\frontend"
call :start_process frontend bun run dev -- --host 0.0.0.0
cd /d "%ROOT_DIR%"

echo.
echo %INFO%=== PatientSpace is running ===
echo.
echo    Frontend:  http://localhost:5173
echo    Core API:  http://localhost:8080/health
echo    Hub:       http://localhost:8081/health
echo.
echo    Logs:      %LOG_DIR%\{hub,core,frontend}.log
echo    Stop:      dev.cmd stop
echo    Seed data: dev.cmd seed
echo.
echo    Login:     admin / admin123
echo.
goto :eof

:cmd_stop
echo %INFO%=== Stopping PatientSpace ===
call :stop_process frontend
call :stop_process core
call :stop_process hub
echo %INFO%All stopped.
goto :eof

:cmd_restart
call :cmd_stop
echo.
call :cmd_start
goto :eof

:cmd_status
echo %INFO%=== PatientSpace status ===
call :check_running "%PID_DIR%\hub.pid"
if "!IS_RUNNING!"=="1" (
    set /p HUB_PID=<"%PID_DIR%\hub.pid"
    echo %INFO%  hub: running ^(PID !HUB_PID!^)
) else (
    echo %WARN%  hub: not running
)
call :check_running "%PID_DIR%\core.pid"
if "!IS_RUNNING!"=="1" (
    set /p CORE_PID=<"%PID_DIR%\core.pid"
    echo %INFO%  core: running ^(PID !CORE_PID!^)
    REM Check health and envelope count
    powershell -NoProfile -Command ^
        "try { $r = Invoke-WebRequest -Uri 'http://127.0.0.1:8080/health' -UseBasicParsing -TimeoutSec 3 -ErrorAction Stop; $j = $r.Content | ConvertFrom-Json; Write-Host '[INFO]  Records in core:' $j.envelope_count } catch { Write-Host '[WARN]  Core health: not responding' }"
) else (
    echo %WARN%  core: not running
)
call :check_running "%PID_DIR%\frontend.pid"
if "!IS_RUNNING!"=="1" (
    set /p FE_PID=<"%PID_DIR%\frontend.pid"
    echo %INFO%  frontend: running ^(PID !FE_PID!^)
) else (
    echo %WARN%  frontend: not running
)
echo.
goto :eof

:cmd_seed
echo %INFO%=== Seeding 50 synthetic patients ===
call :check_running "%PID_DIR%\core.pid"
if "!IS_RUNNING!"=="0" (
    echo %ERR%Core is not running. Start with: dev.cmd start
    goto :eof
)
where bun >nul 2>&1
if !errorlevel! neq 0 (
    echo %ERR%Bun is not installed. Install from https://bun.sh
    goto :eof
)
bun run "%ROOT_DIR%\scripts\seed.ts" --url http://localhost:8080
goto :eof

:cmd_logs
echo %INFO%=== Opening log files ===
echo %INFO%Log directory: %LOG_DIR%
echo.
if exist "%LOG_DIR%\hub.log" (
    start "PatientSpace Hub Log" notepad "%LOG_DIR%\hub.log"
) else (
    echo %WARN%No hub log file found.
)
if exist "%LOG_DIR%\core.log" (
    start "PatientSpace Core Log" notepad "%LOG_DIR%\core.log"
) else (
    echo %WARN%No core log file found.
)
if exist "%LOG_DIR%\frontend.log" (
    start "PatientSpace Frontend Log" notepad "%LOG_DIR%\frontend.log"
) else (
    echo %WARN%No frontend log file found.
)
echo %INFO%Opened log files in Notepad. Close this window when done.
echo.
echo To tail logs in real-time, run in PowerShell:
echo   Get-Content -Wait "%LOG_DIR%\hub.log","%LOG_DIR%\core.log","%LOG_DIR%\frontend.log"
goto :eof

:cmd_reset
echo %INFO%=== Resetting PatientSpace databases ===
call :cmd_stop
echo.
echo %INFO%Deleting SQLite databases ^(all data will be lost^)...
if exist "%ROOT_DIR%\patientspace-hub.db" del /f /q "%ROOT_DIR%\patientspace-hub.db"
if exist "%ROOT_DIR%\patientspace-hub.db-wal" del /f /q "%ROOT_DIR%\patientspace-hub.db-wal"
if exist "%ROOT_DIR%\patientspace-hub.db-shm" del /f /q "%ROOT_DIR%\patientspace-hub.db-shm"
if exist "%ROOT_DIR%\patientspace-dev.db" del /f /q "%ROOT_DIR%\patientspace-dev.db"
if exist "%ROOT_DIR%\patientspace-dev.db-wal" del /f /q "%ROOT_DIR%\patientspace-dev.db-wal"
if exist "%ROOT_DIR%\patientspace-dev.db-shm" del /f /q "%ROOT_DIR%\patientspace-dev.db-shm"
echo %INFO%Databases deleted. Run 'dev.cmd start' to recreate from scratch.
echo %INFO%Then run 'dev.cmd seed' to load synthetic data.
goto :eof

:cmd_help
echo.
echo PatientSpace dev script ^(Windows^)
echo.
echo Usage: dev.cmd {command}
echo.
echo Commands:
echo   start    Start hub + core + frontend ^(default^)
echo   stop     Stop all services
echo   restart  Stop and start again
echo   status   Show running status
echo   seed     Seed 50 synthetic patients via the API
echo   logs     Open log files in Notepad
echo   reset    Delete databases and start fresh (use when migrations change)
echo   help     Show this message
echo.
echo If Rust or Bun are not installed, they will be installed automatically.
echo.
echo Default login: admin / admin123
echo.
goto :eof

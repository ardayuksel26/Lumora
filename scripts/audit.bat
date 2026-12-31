@echo off
REM Checks Cargo.lock against the RustSec advisory database; installs cargo-audit if missing.
cd /d "%~dp0.."
cargo audit --version >nul 2>&1
if errorlevel 1 (
    echo cargo-audit kuruluyor...
    cargo install cargo-audit --locked
)
cargo audit > audit.log 2>&1
set RESULT=%errorlevel%
type audit.log
if not "%RESULT%"=="0" (echo Denetim sorun buldu ya da calisamadi, Claude audit.log dosyasini okuyacak.) else (echo Denetim tamam.)
pause
exit /b %RESULT%

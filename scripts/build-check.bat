@echo off
cd /d "%~dp0.."
echo [%date% %time%] cargo check basliyor... > build-check.log
cargo check --workspace --all-targets >> build-check.log 2>&1
if errorlevel 1 (echo CHECK_FAILED >> build-check.log & echo Derleme hatasi var, Claude log dosyasini okuyacak. & pause & exit /b 1)
echo CHECK_OK >> build-check.log
cargo clean -p ffmpeg-sys-next -p openh264 >> build-check.log 2>&1
cargo test --workspace --no-fail-fast >> build-check.log 2>&1
if errorlevel 1 (echo TEST_FAILED >> build-check.log) else (echo TEST_OK >> build-check.log)
echo Bitti. Claude a haber ver.
pause

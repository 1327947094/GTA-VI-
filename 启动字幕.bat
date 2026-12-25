@echo off
chcp 65001 >nul
setlocal
cd /d "%~dp0"
title VeyraSub 外挂字幕

set "RUNTIME_PY=%~dp0runtime\python.exe"
set "LAUNCHER=%~dp0scripts\launch.py"

if not exist "%LAUNCHER%" goto :missing_launcher
if not exist "%RUNTIME_PY%" goto :runtime_missing

rem 主路径：始终使用随包发布的内置 Python，不依赖系统里是否装了 Python。
"%RUNTIME_PY%" -B "%LAUNCHER%" %*
set "RESULT=%ERRORLEVEL%"
if "%RESULT%"=="0" exit /b 0
goto :failed

:runtime_missing
echo.
echo [VeyraSub] 未找到内置 Python 运行时：runtime\python.exe
echo [VeyraSub] 这是异常情况。正在尝试用系统 Python 显示修复指引作为兜底...
echo.
where py >nul 2>nul
if errorlevel 1 goto :fallback_python
py -3 "%LAUNCHER%" --console %*
set "RESULT=%ERRORLEVEL%"
goto :after_fallback

:fallback_python
where python >nul 2>nul
if errorlevel 1 goto :no_system_python
python "%LAUNCHER%" --console %*
set "RESULT=%ERRORLEVEL%"
goto :after_fallback

:no_system_python
echo [VeyraSub] 当前系统也没有可用的 Python。请在 VeyraSub 目录中依次执行：
echo   python scripts\setup_runtime.py
echo   powershell -ExecutionPolicy Bypass -File build.ps1
echo.
pause
exit /b 2

:after_fallback
if "%RESULT%"=="0" exit /b 0
echo.
echo [VeyraSub] 启动器报告了错误（退出码 %RESULT%），请按上面的提示处理。
echo.
pause
exit /b %RESULT%

:failed
echo.
echo [VeyraSub] 启动器未能完成启动（退出码 %RESULT%）。
echo 请查看上面的提示，或日志：logs\launcher.log 与 logs\veyrasub.log。
echo 如果提示内置 Python 无法运行，请执行：python scripts\setup_runtime.py
echo.
pause
exit /b %RESULT%

:missing_launcher
echo.
echo [VeyraSub] 未找到启动器：scripts\launch.py
echo 请确认压缩包已完整解压，或重新获取完整的 VeyraSub 目录。
echo.
pause
exit /b 2

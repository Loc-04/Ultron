@echo off
rem The one-command Windows entry point.
rem
rem `rusty-ultron` with no arguments starts the whole stack; with a known
rem sub-command it forwards to the CLI. The file is deliberately this
rem thin: Smart App Control blocks freshly compiled unsigned shims, so
rem there is no generated .exe here. The trusted Python launcher on PATH
rem is the interpreter, and every module lives next to this script.
setlocal
set "ROOT=%~dp0"
set "PY=py -3"
where py >nul 2>nul
if errorlevel 1 set "PY=python"

set "COMMAND="
if not "%~1"=="" (
    for %%N in (status doctor stop search recall pipeline export) do (
        if /i "%~1"=="%%N" set "COMMAND=%%N"
    )
)

if defined COMMAND (
    %PY% "%ROOT%scripts\ultron_cli.py" %*
) else (
    %PY% "%ROOT%scripts\ultron_launcher.py" %*
)
exit /b %ERRORLEVEL%

@echo off
rem etw_hitch.exe (the per-frame account of a hitch_bench trace, see etw_hitch.cpp) and etw_dump.exe (a wpr trace's
rem kernel events as text, see etw_dump.cpp). Run from a shell with the VS x64 tools, or let this find them.
setlocal
if not defined VSINSTALLDIR (
  for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath`) do call "%%i\VC\Auxiliary\Build\vcvars64.bat" >nul
)
cd /d "%~dp0"
set rc=0
for %%t in (etw_hitch etw_dump) do (
  cl /nologo /O2 /EHsc /W3 /std:c++17 /D_CRT_SECURE_NO_WARNINGS /DUNICODE /D_UNICODE %%t.cpp /Fe:%%t.exe /link /SUBSYSTEM:CONSOLE || set rc=1
  del /q %%t.obj 2>nul
)
exit /b %rc%

@echo off
rem image_quality.exe: two captures of a still scene compared region by region (see image_quality.cpp). Run from a
rem shell with the VS x64 tools, or let this find them.
setlocal
if not defined VSINSTALLDIR (
  for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath`) do call "%%i\VC\Auxiliary\Build\vcvars64.bat" >nul
)
cd /d "%~dp0"
cl /nologo /O2 /fp:fast /EHsc /W3 /std:c++17 /D_CRT_SECURE_NO_WARNINGS /DUNICODE /D_UNICODE image_quality.cpp /Fe:image_quality.exe /link /SUBSYSTEM:CONSOLE
set rc=%errorlevel%
del /q image_quality.obj 2>nul
exit /b %rc%

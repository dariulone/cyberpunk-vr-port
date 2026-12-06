@echo off
rem Builds weapon_shapes.exe (Visual Studio's x64 tools) beside this file.
setlocal
set HERE=%~dp0
for /f "usebackq tokens=*" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath`) do set VS=%%i
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul
if not defined CVR_JSON_INCLUDE set CVR_JSON_INCLUDE=%HERE%..\..\build\patchday\sdk25-build\_deps\nlohmann_json-src\single_include
cl /nologo /std:c++20 /O2 /EHsc /W3 /utf-8 /D_CRT_SECURE_NO_WARNINGS /I"%CVR_JSON_INCLUDE%" "%HERE%weapon_shapes.cpp" /Fo"%TEMP%\weapon_shapes.obj" /Fe"%HERE%weapon_shapes.exe"

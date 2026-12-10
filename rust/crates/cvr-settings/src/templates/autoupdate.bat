@echo off
setlocal EnableDelayedExpansion
rem CyberpunkVRPort's update, written and started by the launcher (cvr-settings updater.rs):
rem   autoupdate.bat "<game root>" "<release tag>"
rem The release's zip lies beside this file. The player's settings (the plugin's config and lua folders) are kept, the
rem installed UNINSTALL.bat runs unattended, the zip is unpacked into the game's root, the settings the release does
rem not ship itself are put back, and the game starts again (its launcher opens).
set "GAME=%~1"
set "TAG=%~2"
set "HERE=%~dp0"
set "ZIP=%HERE%CyberpunkVRPort-%TAG%.zip"
set "SAVED=%HERE%settings"
title CyberpunkVRPort update to %TAG%
echo.
echo   CyberpunkVRPort  --  updating to %TAG%
echo   ==============================================
echo.
if not exist "%GAME%\bin\x64\Cyberpunk2077.exe" goto :badroot
if not exist "%ZIP%" goto :nozip

echo   [1/5] Waiting for the game to close ...
set /a WAITED=0
:wait
tasklist /fi "imagename eq Cyberpunk2077.exe" 2>nul | "%SystemRoot%\System32\find.exe" /i "Cyberpunk2077.exe" >nul
if errorlevel 1 goto :closed
set /a WAITED+=1
if !WAITED! EQU 20 taskkill /f /im Cyberpunk2077.exe >nul 2>&1
if !WAITED! GEQ 60 goto :stillrunning
"%SystemRoot%\System32\timeout.exe" /t 1 /nobreak >nul
goto :wait
:closed

echo   [2/5] Keeping your settings ...
if exist "%SAVED%" rmdir /s /q "%SAVED%"
if exist "%GAME%\cyberpunkvrport\config\" (
  robocopy "%GAME%\cyberpunkvrport\config" "%SAVED%\config" /E /R:2 /W:1 /NFL /NDL /NJH /NJS /NP >nul
  if errorlevel 8 goto :savefailed
)
rem the settings the mechanics keep under lua (the belt, the holsters, the menu's preferences, the wrist HUD, the
rem recenter ...), and what the first start moved out of an earlier release's CET mods
if exist "%GAME%\cyberpunkvrport\lua\" (
  robocopy "%GAME%\cyberpunkvrport\lua" "%SAVED%\lua" *.cfg *.json *.ini /S /R:2 /W:1 /NFL /NDL /NJH /NJS /NP >nul
  if errorlevel 8 goto :savefailed
)
if exist "%GAME%\cyberpunkvrport\legacy\" (
  robocopy "%GAME%\cyberpunkvrport\legacy" "%SAVED%\legacy" /E /R:2 /W:1 /NFL /NDL /NJH /NJS /NP >nul
  if errorlevel 8 goto :savefailed
)

echo   [3/5] Removing the installed version ...
rem Not a ( ) block: the ""...""-quoted cmd /c line leaves %GAME% outside quotes, and the ")" of a game root under
rem "C:\Program Files (x86)\..." (Steam's default library) would close the block -- a parse error that ends this
rem script after [3/5] with nothing installed, and the launcher offers the update again.
if not exist "%GAME%\UNINSTALL.bat" goto :uninstalled
rem /auto: no questions, nothing paused; the "y" answers an older uninstaller's question
echo y>"%HERE%answer.txt"
cmd /c ""!GAME!\UNINSTALL.bat" /auto" <"%HERE%answer.txt" >"%HERE%uninstall.log" 2>&1
:uninstalled

echo   [4/5] Installing %TAG% ...
set "UNPACKED="
if exist "%SystemRoot%\System32\tar.exe" (
  "%SystemRoot%\System32\tar.exe" -xf "%ZIP%" -C "%GAME%" >"%HERE%install.log" 2>&1
  if not errorlevel 1 set "UNPACKED=1"
)
if not defined UNPACKED (
  powershell -NoProfile -ExecutionPolicy Bypass -Command "Expand-Archive -LiteralPath $env:ZIP -DestinationPath $env:GAME -Force" >>"%HERE%install.log" 2>&1
)
if not exist "%GAME%\cyberpunkvrport\cyberpunkvrport.dll" goto :installfailed

echo   [5/5] Putting your settings back ...
if exist "%SAVED%\config\" (
  rem the files the plugin writes beside its own (vrport.ini, vrport-launcher.ini, the calibration, the bindings ...),
  rem where the release has none: the top level only, never a file it ships (an old tweak or preset stays out)
  robocopy "%SAVED%\config" "%GAME%\cyberpunkvrport\config" /XC /XN /XO /XF UserSettings*.json archive.yaml /R:2 /W:1 /NFL /NDL /NJH /NJS /NP >nul
)
if exist "%SAVED%\lua\" robocopy "%SAVED%\lua" "%GAME%\cyberpunkvrport\lua" /S /XC /XN /XO /R:2 /W:1 /NFL /NDL /NJH /NJS /NP >nul
if exist "%SAVED%\legacy\" robocopy "%SAVED%\legacy" "%GAME%\cyberpunkvrport\legacy" /E /XC /XN /XO /R:2 /W:1 /NFL /NDL /NJH /NJS /NP >nul
del /q "%ZIP%" >nul 2>&1
del /q "%HERE%answer.txt" >nul 2>&1

echo.
echo   Updated to %TAG%. Starting the game ...
start "" /d "%GAME%\bin\x64" "%GAME%\bin\x64\Cyberpunk2077.exe"
"%SystemRoot%\System32\timeout.exe" /t 3 /nobreak >nul
exit /b 0

:badroot
echo   The game's folder was not found:
echo     %GAME%
goto :failed

:nozip
echo   The downloaded release is missing:
echo     %ZIP%
goto :failed

:stillrunning
echo   Cyberpunk 2077 did not close. Close it and start the game again: the launcher offers the update again.
goto :failed

:savefailed
echo   Your settings could not be copied to
echo     %SAVED%
echo   Nothing was changed.
goto :failed

:installfailed
echo   The new version could not be unpacked into
echo     %GAME%
echo   Your settings are kept in
echo     %SAVED%
echo   Unpack %ZIP% into the game's folder by hand, then copy them back into cyberpunkvrport (only the files it does not have).
echo   Details: %HERE%install.log
goto :failed

:failed
echo.
pause
exit /b 1

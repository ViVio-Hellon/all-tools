@echo off
rem  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
chcp 932 >nul 2>&1
rem ===================================================================
rem  配布用のフォルダを作る(日報複合ツール.exe が作ります)
rem
rem  ふつうは dist\VER(版)\日報複合ツール\ に出ます。版は親のフォルダの名前に入り、
rem  日報複合ツール のフォルダ名には入りません(ランチャーの決まり: 置き場所を変えない)。
rem  --zip を付けると zip も作ります。
rem ===================================================================
setlocal
set "EXE=%~dp0..\日報複合ツール.exe"
if not exist "%EXE%" set "EXE=%~dp0..\AllTools.exe"
if not exist "%EXE%" goto :noexe
start "" /b /wait "%EXE%" --make-dist %*
set "CODE=%errorlevel%"
pause
endlocal & exit /b %CODE%
:noexe
echo [エラー] 日報複合ツール.exe が見つかりません。フォルダごと写してから、もう一度押してください。
pause
endlocal & exit /b 1

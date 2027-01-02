@echo off
rem  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
chcp 932 >nul 2>&1
rem ===================================================================
rem  日報複合ツール を試しに起動する
rem
rem  zip を全部展開してから、このファイルをダブルクリックします。
rem  設定とデータは「試し用データ」フォルダに写したものだけを使います。
rem  共有フォルダと、ふだん使っているツールのデータには書き込みません。
rem ===================================================================
setlocal
title 日報複合ツール - 試しに起動
set "EXE=%~dp0日報複合ツール\日報複合ツール.exe"
if not exist "%EXE%" set "EXE=%~dp0日報複合ツール\AllTools.exe"
if not exist "%EXE%" goto :noexe
start "" /b /wait "%EXE%" --trial %*
set "CODE=%errorlevel%"
if not "%CODE%"=="0" if "%~1"=="" pause
endlocal & exit /b %CODE%
:noexe
echo [エラー] 日報複合ツール.exe が見つかりません。zip を全部展開してから、もう一度押してください。
if "%~1"=="" pause
endlocal & exit /b 1

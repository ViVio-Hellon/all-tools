@echo off
rem  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
rem  Keep everything above the chcp line ASCII; see start.bat for why.
chcp 932 >nul 2>&1
rem ===================================================================
rem  日報複合ツール 停止(窓・ブラウザ版のどちらも)
rem
rem  このアプリだけを止めます(4つのツールとも終わります)。
rem  中身は 日報複合ツール.exe --stop の呼び出しだけです。
rem
rem  戻り値:
rem      0 = 止めた・もともと動いていない
rem      3 = 処理中・保存していない入力・管理者以外停止モード中なので止めない
rem      1 = そのほかで止められない
rem  3 のときは理由を見せて「強制終了しますか」と聞きます。Y のときだけ止めます。
rem  何も選ばずに Enter なら止めません。キーを押せない状態で呼ばれたら聞かずに 3 を返します。
rem
rem  /nopause を付けるか、環境変数 STOP_NOPAUSE=1 なら、質問も最後の一時停止もしません
rem  (ランチャーは STOP_NOPAUSE=1 を付けて呼ぶ)。
rem ===================================================================
setlocal
set "NOPAUSE=0"
if "%STOP_NOPAUSE%"=="1" set "NOPAUSE=1"
for %%A in (%*) do if /i "%%~A"=="/nopause" set "NOPAUSE=1"
title 日報複合ツール - 停止
set "EXE=%~dp0日報複合ツール.exe"
if not exist "%EXE%" set "EXE=%~dp0AllTools.exe"
if not exist "%EXE%" goto :noexe

start "" /b /wait "%EXE%" --stop %*
set "CODE=%errorlevel%"
if "%CODE%"=="0" goto :end
if not "%CODE%"=="3" goto :failed
if "%NOPAUSE%"=="1" goto :end
start "" /b /wait "%EXE%" --can-ask
if errorlevel 1 goto :end

echo.
set "ANSWER="
set /p "ANSWER=強制終了しますか? 保存していない入力は消えます。 (Y/N、Enter だけなら N): "
if /i not "%ANSWER%"=="Y" goto :end
start "" /b /wait "%EXE%" --stop --force
set "CODE=%errorlevel%"
if "%CODE%"=="0" goto :end

:failed
if not "%NOPAUSE%"=="1" pause
:end
endlocal & exit /b %CODE%

:noexe
echo 日報複合ツール.exe が見つかりません: "%~dp0"
if not "%NOPAUSE%"=="1" pause
endlocal & exit /b 1

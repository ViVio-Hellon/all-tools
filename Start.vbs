' ===================================================================
'  日報複合ツール (ブラウザ版) 起動
'
'  **ブラウザで使うときは、この1つだけをダブルクリックします。**
'  中身は 日報複合ツール.exe --browser の呼び出しだけです。
'  日報・看板・カレンダー・点検表・大設定が、1つの画面のタブとして開きます。
'  起動しないときは start.bat を使うと原因が表示されます。
'  **ふだんは 日報複合ツール.exe (窓)を使います。** どちらも同時には動きません
'
'  --- keep this file in CP932 (Shift-JIS) with CRLF line endings ---
'  WSH reads a .vbs with the system ANSI code page, which is 932 on the
'  Japanese Windows this tool runs on. tests/test_launch_files.py checks it.
' ===================================================================
Option Explicit

Const APP_NAME = "日報複合ツール"

Dim shell, fso, here, exe
Set shell = CreateObject("WScript.Shell")
Set fso = CreateObject("Scripting.FileSystemObject")
here = fso.GetParentFolderName(WScript.ScriptFullName)
exe = fso.BuildPath(here, "日報複合ツール.exe")
If Not fso.FileExists(exe) Then exe = fso.BuildPath(here, "AllTools.exe")

' このファイルだけをデスクトップにコピーすると、exe が見つからない
If Not fso.FileExists(exe) Then
    MsgBox "日報複合ツール.exe が見つかりません。" & vbCrLf & vbCrLf & _
           "探した場所: " & here & vbCrLf & vbCrLf & _
           "このファイルは、アプリ一式が入ったフォルダの中から" & vbCrLf & _
           "実行してください(ショートカットを作るのは大丈夫です)。", _
           vbCritical, APP_NAME
    WScript.Quit 1
End If

' 起動できない理由(Python が無い など)は exe がブラウザの画面に出す。
' 起動したあとも動き続けるので待たない(False)
shell.Run Chr(34) & exe & Chr(34) & " --browser", 1, False

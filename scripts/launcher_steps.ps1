# ランチャーの手順(Start.vbs で起こす → launcher_check.bat が 0 → launcher_stop.bat → launcher_check.bat が 1)。Python の無い Windows で流す
param([Parameter(Mandatory)][string]$Folder)
$ErrorActionPreference = 'Stop'
$env:ALLTOOLS_QUIET = '1'
$env:LOCALAPPDATA = Join-Path $env:RUNNER_TEMP 'launcher-local'
$env:APPDATA = Join-Path $env:RUNNER_TEMP 'launcher-roaming'
$env:ALLTOOLS_SHARED_DB_DIR = Join-Path $env:RUNNER_TEMP 'launcher-share'
New-Item -ItemType Directory -Force $env:LOCALAPPDATA, $env:APPDATA, $env:ALLTOOLS_SHARED_DB_DIR | Out-Null
$exe = Join-Path $Folder '日報複合ツール.exe'
# .vbs は PC の文字コードで読まれる。英語版の Windows では日本語の名前が化けるので、次に探す英字の名前でも置く
$copy = Join-Path $Folder 'AllTools.exe'
Copy-Item -LiteralPath $exe $copy
function Ask($bat) { & (Join-Path $Folder $bat) | Out-Host; $LASTEXITCODE }
try {
    if ((Ask 'launcher_check.bat') -ne 1) { throw '起こす前は 1 のはず' }
    Start-Process wscript.exe -ArgumentList "`"$(Join-Path $Folder 'Start.vbs')`""
    $end = (Get-Date).AddSeconds(90)
    while ((Ask 'launcher_check.bat') -ne 0) { if ((Get-Date) -gt $end) { throw '90秒待っても使えるようになりません' }; Start-Sleep -Milliseconds 500 }
    $end = (Get-Date).AddSeconds(60)
    while (($code = Ask 'launcher_stop.bat') -eq 3) { if ((Get-Date) -gt $end) { throw '処理中のままです' }; Start-Sleep -Milliseconds 500 }
    if ($code -ne 0) { throw "止めると 0 のはず: $code" }
    if ((Ask 'launcher_check.bat') -ne 1) { throw '止めたあとは 1 のはず' }
} finally { Start-Sleep 2; Remove-Item -LiteralPath $copy -Force }
Write-Host 'Start.vbs → 使える → 止める → 動いていない: OK'
exit 0

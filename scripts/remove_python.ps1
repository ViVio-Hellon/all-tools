# GitHub Actions の Windows から Python を無くす(Python の無い PC の代わり。ふだんの PC では動かさない)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'GitHub Actions の中だけで使います' }
$names = 'python.exe', 'python3.exe', 'pythonw.exe', 'py.exe', 'pyw.exe'
# 道の通った所にあるものと、Actions が置いているもの。名前を変えて、起こせなくする
$found = @($names | ForEach-Object { where.exe $_ 2>$null }) + @(Get-ChildItem 'C:\hostedtoolcache\windows\Python' -Recurse -Include $names -ErrorAction SilentlyContinue | ForEach-Object FullName)
foreach ($path in ($found | Where-Object { $_ } | Sort-Object -Unique)) {
    Write-Host "無くす: $path"
    try { Rename-Item -LiteralPath $path "$(Split-Path -Leaf $path).off" } catch { Remove-Item -Force -LiteralPath $path }
}
$left = @($names | ForEach-Object { where.exe $_ 2>$null }) | Where-Object { $_ }
if ($left) { throw "まだ Python があります: $left" }
$global:LASTEXITCODE = 0
Write-Host 'この PC に、起こせる Python はありません'

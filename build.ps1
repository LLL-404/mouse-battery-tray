# Build script for the zero-dependency tray app (system csc.exe, no SDK needed).
# The source is UTF-8 with Chinese strings -> /codepage:65001 is mandatory.
$src = (Get-ChildItem -Path $PSScriptRoot -Filter '*.cs' | Select-Object -First 1).FullName
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$out = Join-Path $PSScriptRoot '鼠标电量.exe'
& $csc /nologo /target:winexe /optimize+ /codepage:65001 "/out:$out" $src `
    /r:System.dll /r:System.Core.dll /r:System.Drawing.dll /r:System.Windows.Forms.dll
if ($LASTEXITCODE -ne 0) { Write-Error 'build failed'; exit 1 }
Write-Host "Build OK: $out"
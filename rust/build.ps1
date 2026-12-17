# 构建 Rust 版鼠标电量，并把最终 exe 复制到项目根目录。
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$vcvars = 'D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat'
if (-not (Test-Path -LiteralPath $vcvars)) {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path -LiteralPath $vswhere) {
        $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($vs) {
            $candidate = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
            if (Test-Path -LiteralPath $candidate) { $vcvars = $candidate }
        }
    }
}
if (-not (Test-Path -LiteralPath $vcvars)) {
    throw "找不到 vcvars64.bat，请安装 Visual Studio BuildTools（C++ 桌面开发）"
}

$cargo = (Get-Command cargo.exe -ErrorAction SilentlyContinue).Source
if (-not $cargo) {
    $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
}
if (-not (Test-Path -LiteralPath $cargo)) {
    throw "找不到 cargo.exe，请先安装 Rust stable（MSVC 工具链）"
}

& cmd.exe /c "call `"$vcvars`" >nul && cd /d `"$PSScriptRoot`" && `"$cargo`" build --release"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot 'target\release\mouse_battery_tray.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "构建产物不存在: $exe" }
Copy-Item -LiteralPath $exe -Destination (Join-Path $root '鼠标电量.exe') -Force
Write-Host "已生成: $(Join-Path $root '鼠标电量.exe')"
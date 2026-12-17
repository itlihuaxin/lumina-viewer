<#
.SYNOPSIS
    将 Lumina Image Viewer 注册为 Windows“打开方式”与可选默认图片查看器（当前用户 HKCU，无需管理员权限）。
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\install-default-viewer.ps1
#>
param(
    [string]$ExePath = "",
    [switch]$NoOpenSettings
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $portableExe = Join-Path $repoRoot "lumina-viewer.exe"
    $releaseExe = Join-Path $repoRoot "target\release\lumina-viewer.exe"
    $debugExe = Join-Path $repoRoot "target\debug\lumina-viewer.exe"
    if (Test-Path $portableExe) {
        $ExePath = $portableExe
    } elseif (Test-Path $releaseExe) {
        $ExePath = $releaseExe
    } elseif (Test-Path $debugExe) {
        $ExePath = $debugExe
    } else {
        throw "未找到 lumina-viewer.exe，请先下载 Release 压缩包或运行 `cargo build --release`。"
    }
}

$ExePath = (Resolve-Path $ExePath).Path
$AppName = "Lumina Image Viewer"
$ExeName = Split-Path -Leaf $ExePath
$ProgId = "LuminaViewer.Image"
$CapabilitiesPath = "Software\LuminaViewer\Capabilities"

$Extensions = @(
    ".png", ".jpg", ".jpeg", ".jpe", ".jfif",
    ".webp", ".gif", ".bmp", ".dib", ".ico",
    ".tif", ".tiff", ".svg", ".tga", ".qoi",
    ".pnm", ".ppm", ".pgm", ".pbm", ".hdr", ".dds", ".exr"
)

Write-Host "正在注册 $AppName ($ExePath) ..." -ForegroundColor Cyan

# 1. 注册 ProgID
$progKey = "HKCU:\Software\Classes\$ProgId"
New-Item -Path "$progKey\DefaultIcon" -Force | Out-Null
New-Item -Path "$progKey\shell\open\command" -Force | Out-Null
Set-ItemProperty -Path $progKey -Name "(Default)" -Value "Lumina Image"
Set-ItemProperty -Path $progKey -Name "FriendlyTypeName" -Value "Lumina Image"
Set-ItemProperty -Path "$progKey\DefaultIcon" -Name "(Default)" -Value "`"$ExePath`",0"
Set-ItemProperty -Path "$progKey\shell\open" -Name "FriendlyAppName" -Value $AppName
Set-ItemProperty -Path "$progKey\shell\open\command" -Name "(Default)" -Value "`"$ExePath`" `"%1`""

# 2. 注册 Applications\<exe>（供右键“打开方式”菜单识别）
$appKey = "HKCU:\Software\Classes\Applications\$ExeName"
New-Item -Path "$appKey\shell\open\command" -Force | Out-Null
New-Item -Path "$appKey\SupportedTypes" -Force | Out-Null
Set-ItemProperty -Path $appKey -Name "FriendlyAppName" -Value $AppName
Set-ItemProperty -Path "$appKey\shell\open\command" -Name "(Default)" -Value "`"$ExePath`" `"%1`""

# 3. 注册 Capabilities 与 RegisteredApplications（供 Windows 设置 -> 默认应用识别）
$capKey = "HKCU:\$CapabilitiesPath"
$assocKey = "$capKey\FileAssociations"
New-Item -Path $assocKey -Force | Out-Null
Set-ItemProperty -Path $capKey -Name "ApplicationName" -Value $AppName
Set-ItemProperty -Path $capKey -Name "ApplicationDescription" -Value "使用 Rust + GPUI 构建的极速 GPU 加速图片查看器"

New-Item -Path "HKCU:\Software\RegisteredApplications" -Force | Out-Null
Set-ItemProperty -Path "HKCU:\Software\RegisteredApplications" -Name "LuminaViewer" -Value $CapabilitiesPath

# 4. 为每个支持的扩展名写入 FileAssociations / SupportedTypes / OpenWithProgids
foreach ($ext in $Extensions) {
    Set-ItemProperty -Path $assocKey -Name $ext -Value $ProgId
    Set-ItemProperty -Path "$appKey\SupportedTypes" -Name $ext -Value ""
    $openWithKey = "HKCU:\Software\Classes\$ext\OpenWithProgids"
    New-Item -Path $openWithKey -Force | Out-Null
    New-ItemProperty -Path $openWithKey -Name $ProgId -PropertyType Binary -Value ([byte[]]@()) -Force | Out-Null
}

# 5. 通知 Windows Shell 刷新文件关联缓存
Add-Type -Namespace Win32 -Name ShellNotify -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("shell32.dll")]
public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);
"@
[Win32.ShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)

Write-Host "注册完成！已在右键“打开方式”和 Windows“默认应用”中注册 $($Extensions.Count) 种图片格式。" -ForegroundColor Green

if (-not $NoOpenSettings) {
    Write-Host "正在打开 Windows 默认应用设置，你可以在其中搜索“Lumina Image Viewer”一键设为默认图片查看器..." -ForegroundColor Yellow
    Start-Process "ms-settings:defaultapps"
}

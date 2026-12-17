<#
.SYNOPSIS
    移除 Lumina Image Viewer 在当前用户（HKCU）下的 Windows 打开方式与默认应用注册项。
#>
$ErrorActionPreference = "SilentlyContinue"

$ProgId = "LuminaViewer.Image"
$ExeName = "lumina-viewer.exe"
$Extensions = @(
    ".png", ".jpg", ".jpeg", ".jpe", ".jfif",
    ".webp", ".gif", ".bmp", ".dib", ".ico",
    ".tif", ".tiff", ".svg", ".tga", ".qoi",
    ".pnm", ".ppm", ".pgm", ".pbm", ".hdr", ".dds", ".exr"
)

Write-Host "正在移除 Lumina Image Viewer 的 Windows 文件关联注册项..." -ForegroundColor Cyan

Remove-Item -Path "HKCU:\Software\Classes\$ProgId" -Recurse -Force
Remove-Item -Path "HKCU:\Software\Classes\Applications\$ExeName" -Recurse -Force
Remove-Item -Path "HKCU:\Software\LuminaViewer" -Recurse -Force
Remove-ItemProperty -Path "HKCU:\Software\RegisteredApplications" -Name "LuminaViewer" -Force

foreach ($ext in $Extensions) {
    Remove-ItemProperty -Path "HKCU:\Software\Classes\$ext\OpenWithProgids" -Name $ProgId -Force
}

Add-Type -Namespace Win32 -Name ShellNotify -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("shell32.dll")]
public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);
"@
[Win32.ShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)

Write-Host "已清理完毕。" -ForegroundColor Green

<#
.SYNOPSIS
    将 Lumina Image Viewer 注册为 Windows 10/11 右键「打开方式」与「默认应用」可选图片查看器（当前用户 HKCU，无需管理员权限）。
    所有注册表写入均使用 Win32 RegCreateKeyExW（CreateSubKey），并对 Applications\<exe> 执行归属冲突校验，
    绝不覆盖同名第三方程序的打开命令、属性或子键，迁移路径时自动清理旧路径的自有 MuiCache 记录。
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\install-default-viewer.ps1
#>
param(
    [string]$ExePath = "",
    [switch]$NoOpenSettings,
    [string]$RegistryRootSubPath = "",
    [switch]$SkipShellNotify
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $portableExe = Join-Path $repoRoot "lumina-viewer.exe"
    $releaseExe = Join-Path $repoRoot "target\release\lumina-viewer.exe"
    $debugExe = Join-Path $repoRoot "target\debug\lumina-viewer.exe"
    if (Test-Path -LiteralPath $portableExe) {
        $ExePath = $portableExe
    } elseif (Test-Path -LiteralPath $releaseExe) {
        $ExePath = $releaseExe
    } elseif (Test-Path -LiteralPath $debugExe) {
        $ExePath = $debugExe
    } else {
        throw "未找到 lumina-viewer.exe，请先下载 Release 压缩包或运行 cargo build --release。"
    }
}

$ExePath = (Resolve-Path -LiteralPath $ExePath).Path
$AppName = "Lumina Image Viewer"
$ExeName = Split-Path -Leaf $ExePath
$ProgId = "LuminaViewer.Image"
$CapabilitiesPath = "Software\LuminaViewer\Capabilities"
$InstallStatePath = "Software\LuminaViewer\InstallState"
$IconVal = "`"$ExePath`",0"
$OpenCmd = "`"$ExePath`" `"%1`""

$Extensions = @(
    ".png", ".jpg", ".jpeg", ".jpe", ".jfif",
    ".webp", ".gif", ".bmp", ".dib", ".ico",
    ".tif", ".tiff", ".svg", ".tga", ".qoi",
    ".pnm", ".ppm", ".pgm", ".pbm", ".hdr", ".dds", ".exr"
)

function Join-RegSubPath {
    param([string]$Prefix, [string]$SubPath)
    if ([string]::IsNullOrWhiteSpace($Prefix)) {
        return $SubPath
    }
    return ($Prefix.TrimEnd('\') + '\' + $SubPath.TrimStart('\'))
}

function Normalize-WinPathKey {
    param([string]$RawPath)
    if ([string]::IsNullOrWhiteSpace($RawPath)) {
        return ""
    }
    $p = $RawPath.Trim()
    if ($p.StartsWith("\\?\UNC\", [System.StringComparison]::OrdinalIgnoreCase)) {
        $p = "\\" + $p.Substring(8)
    } elseif ($p.StartsWith("\\?\", [System.StringComparison]::OrdinalIgnoreCase)) {
        $p = $p.Substring(4)
    }
    return $p.Replace('/', '\').TrimEnd('\').ToLowerInvariant()
}

function Test-SameWinPath {
    param([string]$A, [string]$B)
    $na = Normalize-WinPathKey $A
    $nb = Normalize-WinPathKey $B
    return (-not [string]::IsNullOrEmpty($na)) -and ($na -eq $nb)
}

function Extract-ExeFromCommand {
    param([string]$RawCmd)
    if ([string]::IsNullOrWhiteSpace($RawCmd)) {
        return ""
    }
    $trimmed = $RawCmd.Trim()
    if ($trimmed -match '^"([^"]+)"') {
        return $Matches[1]
    }
    return ($trimmed -split '\s+')[0]
}

function Get-RegStringValue {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$SubPath,
        [string]$Name
    )
    $key = $RootKey.OpenSubKey($SubPath, $false)
    if ($null -eq $key) {
        return $null
    }
    try {
        $val = $key.GetValue($Name, $null)
        if ($null -eq $val) { return $null }
        return [string]$val
    } finally {
        $key.Close()
    }
}

function Set-RegValueSafe {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$SubPath,
        [string]$Name,
        [object]$Value,
        [Microsoft.Win32.RegistryValueKind]$Kind = [Microsoft.Win32.RegistryValueKind]::String
    )
    # CreateSubKey wraps Win32 RegCreateKeyExW: opens existing key intact or creates missing segments.
    # It NEVER deletes or wipes sibling values or child subkeys.
    $key = $RootKey.CreateSubKey($SubPath, $true)
    if ($null -eq $key) {
        throw "无法打开或创建注册表键: $SubPath"
    }
    try {
        $key.SetValue($Name, $Value, $Kind)
    } finally {
        $key.Close()
    }
}

function Remove-RegValueSafe {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$SubPath,
        [string]$ValueName
    )
    $key = $RootKey.OpenSubKey($SubPath, $true)
    if ($null -eq $key) { return }
    try {
        $key.DeleteValue($ValueName, $false)
    } finally {
        $key.Close()
    }
}

function Remove-RegKeyIfEmpty {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$SubPath
    )
    $isEmpty = $false
    $key = $RootKey.OpenSubKey($SubPath, $false)
    if ($null -ne $key) {
        try {
            $isEmpty = ($key.ValueCount -eq 0) -and ($key.SubKeyCount -eq 0)
        } finally {
            $key.Close()
        }
    }
    if ($isEmpty) {
        $RootKey.DeleteSubKey($SubPath, $false)
    }
}

function Remove-OwnedApplicationsKey {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$Prefix,
        [string]$TargetExeName,
        [string]$ExpectedExePath
    )
    $appRel = Join-RegSubPath $Prefix "Software\Classes\Applications\$TargetExeName"
    $cmdRel = "$appRel\shell\open\command"
    $curCmd = Get-RegStringValue $RootKey $cmdRel ""
    $curExe = Extract-ExeFromCommand $curCmd
    if (-not (Test-SameWinPath $curExe $ExpectedExePath)) {
        return
    }

    $expectedIcon = "`"$ExpectedExePath`",0"
    Remove-RegValueSafe $RootKey $appRel "LuminaOwner"
    if ((Get-RegStringValue $RootKey $appRel "FriendlyAppName") -eq $AppName) {
        Remove-RegValueSafe $RootKey $appRel "FriendlyAppName"
    }

    $iconRel = "$appRel\DefaultIcon"
    $curIcon = Get-RegStringValue $RootKey $iconRel ""
    if (($null -ne $curIcon) -and $curIcon.Equals($expectedIcon, [System.StringComparison]::OrdinalIgnoreCase)) {
        Remove-RegValueSafe $RootKey $iconRel ""
    }

    Remove-RegValueSafe $RootKey $cmdRel ""
    $openRel = "$appRel\shell\open"
    if ((Get-RegStringValue $RootKey $openRel "FriendlyAppName") -eq $AppName) {
        Remove-RegValueSafe $RootKey $openRel "FriendlyAppName"
    }

    $supRel = "$appRel\SupportedTypes"
    foreach ($ext in $Extensions) {
        Remove-RegValueSafe $RootKey $supRel $ext
    }

    Remove-RegKeyIfEmpty $RootKey $supRel
    Remove-RegKeyIfEmpty $RootKey $iconRel
    Remove-RegKeyIfEmpty $RootKey $cmdRel
    Remove-RegKeyIfEmpty $RootKey $openRel
    Remove-RegKeyIfEmpty $RootKey "$appRel\shell"
    Remove-RegKeyIfEmpty $RootKey $appRel
}

function Test-CanClaimApplicationsKey {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$Prefix,
        [string]$TargetExeName,
        [string]$NewExePath,
        [string]$PrevExePath,
        [string]$PrevOwnedAppKey
    )
    $appRel = Join-RegSubPath $Prefix "Software\Classes\Applications\$TargetExeName"
    $appKey = $RootKey.OpenSubKey($appRel, $false)
    if ($null -eq $appKey) {
        return $true
    }
    $isEmpty = $false
    $ownerIsLumina = $false
    try {
        $isEmpty = ($appKey.ValueCount -eq 0) -and ($appKey.SubKeyCount -eq 0)
        $ownerVal = $appKey.GetValue("LuminaOwner", $null)
        $ownerIsLumina = ($null -ne $ownerVal) -and ([string]$ownerVal -eq "LuminaViewer")
    } finally {
        $appKey.Close()
    }
    if ($isEmpty) {
        return $true
    }

    $existingCmd = Get-RegStringValue $RootKey "$appRel\shell\open\command" ""
    $existingExe = Extract-ExeFromCommand $existingCmd
    if (-not [string]::IsNullOrWhiteSpace($existingExe)) {
        if (Test-SameWinPath $existingExe $NewExePath) {
            return $true
        }
        if (-not [string]::IsNullOrWhiteSpace($PrevExePath)) {
            $prevOwned = if ($PrevOwnedAppKey -eq "1") { $true } elseif ($PrevOwnedAppKey -eq "0") { $false } else { $ownerIsLumina }
            if ($prevOwned -and (Test-SameWinPath $existingExe $PrevExePath)) {
                return $true
            }
        }
        return $false
    }

    return $ownerIsLumina
}

Write-Host "正在注册 $AppName ($ExePath) ..." -ForegroundColor Cyan

$hkcu = [Microsoft.Win32.Registry]::CurrentUser
$prefix = $RegistryRootSubPath

# 读取既有安装状态（仅用于自有路径迁移清理，不触碰第三方记录）
$stateRel = Join-RegSubPath $prefix $InstallStatePath
$prevExePath = Get-RegStringValue $hkcu $stateRel "InstalledExePath"
$prevExeName = Get-RegStringValue $hkcu $stateRel "InstalledExeName"
$prevOwnedAppKey = Get-RegStringValue $hkcu $stateRel "OwnedApplicationsKey"
if ([string]::IsNullOrWhiteSpace($prevExePath)) {
    $legacyCmd = Get-RegStringValue $hkcu (Join-RegSubPath $prefix "Software\Classes\$ProgId\shell\open\command") ""
    $prevExePath = Extract-ExeFromCommand $legacyCmd
}
if ([string]::IsNullOrWhiteSpace($prevExeName) -and (-not [string]::IsNullOrWhiteSpace($prevExePath))) {
    $prevExeName = Split-Path -Leaf $prevExePath
}

$muiRel = Join-RegSubPath $prefix "Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache"
if ((-not [string]::IsNullOrWhiteSpace($prevExePath)) -and (-not (Test-SameWinPath $prevExePath $ExePath))) {
    Remove-RegValueSafe $hkcu $muiRel "$prevExePath.FriendlyAppName"
    Remove-RegValueSafe $hkcu $muiRel "$prevExePath.ApplicationCompany"
    if ((-not [string]::IsNullOrWhiteSpace($prevExeName)) -and (-not $prevExeName.Equals($ExeName, [System.StringComparison]::OrdinalIgnoreCase)) -and ($prevOwnedAppKey -ne "0")) {
        Remove-OwnedApplicationsKey $hkcu $prefix $prevExeName $prevExePath
    }
}

# 1. 注册 ProgID (含 Application 子项、DefaultIcon 与打开命令)
$progRel = Join-RegSubPath $prefix "Software\Classes\$ProgId"
Set-RegValueSafe $hkcu $progRel "" $AppName
Set-RegValueSafe $hkcu $progRel "FriendlyTypeName" "Lumina Image"
Set-RegValueSafe $hkcu "$progRel\Application" "ApplicationName" $AppName
Set-RegValueSafe $hkcu "$progRel\Application" "ApplicationIcon" $IconVal
Set-RegValueSafe $hkcu "$progRel\Application" "ApplicationDescription" "Fast GPU-accelerated image viewer"
Set-RegValueSafe $hkcu "$progRel\DefaultIcon" "" $IconVal
Set-RegValueSafe $hkcu "$progRel\shell\open" "FriendlyAppName" $AppName
Set-RegValueSafe $hkcu "$progRel\shell\open\command" "" $OpenCmd

# 2. 注册 Applications\<exe>（仅在未占用或已归属 Lumina 时写入，防止覆盖同名第三方程序）
$appRel = Join-RegSubPath $prefix "Software\Classes\Applications\$ExeName"
$claimAppKey = Test-CanClaimApplicationsKey $hkcu $prefix $ExeName $ExePath $prevExePath $prevOwnedAppKey
if ($claimAppKey) {
    Set-RegValueSafe $hkcu $appRel "LuminaOwner" "LuminaViewer"
    Set-RegValueSafe $hkcu $appRel "FriendlyAppName" $AppName
    Set-RegValueSafe $hkcu "$appRel\DefaultIcon" "" $IconVal
    Set-RegValueSafe $hkcu "$appRel\shell\open" "FriendlyAppName" $AppName
    Set-RegValueSafe $hkcu "$appRel\shell\open\command" "" $OpenCmd
} else {
    Write-Host "提示：检测到 Applications\$ExeName 已由其他程序占用，已完整保留该程序配置（Lumina 仍通过 ProgID 与 Capabilities 正常注册）。" -ForegroundColor Yellow
}

# 3. 注册 Capabilities、InstallState 与 RegisteredApplications（共享键，仅增改 LuminaViewer 值）
$capRel = Join-RegSubPath $prefix $CapabilitiesPath
$assocRel = "$capRel\FileAssociations"
Set-RegValueSafe $hkcu $capRel "ApplicationName" $AppName
Set-RegValueSafe $hkcu $capRel "ApplicationDescription" "Rust + GPUI GPU-accelerated image viewer"
Set-RegValueSafe $hkcu $capRel "ApplicationIcon" $IconVal

Set-RegValueSafe $hkcu $stateRel "InstalledExePath" $ExePath
Set-RegValueSafe $hkcu $stateRel "InstalledExeName" $ExeName
Set-RegValueSafe $hkcu $stateRel "OwnedApplicationsKey" $(if ($claimAppKey) { "1" } else { "0" })

$regAppsRel = Join-RegSubPath $prefix "Software\RegisteredApplications"
Set-RegValueSafe $hkcu $regAppsRel "LuminaViewer" $CapabilitiesPath

# 4. 写入 MuiCache 友好名称（共享键，仅增改 Lumina 自己的路径项）
Set-RegValueSafe $hkcu $muiRel "$ExePath.FriendlyAppName" $AppName
Set-RegValueSafe $hkcu $muiRel "$ExePath.ApplicationCompany" "Lumina"

# 5. 为每个支持的扩展名写入 FileAssociations、自有 SupportedTypes、Classes\OpenWithProgids
#    与 Explorer\FileExts\<ext>\OpenWithProgids（共享键，仅写入 LuminaViewer.Image）
$emptyNone = [byte[]]@()
foreach ($ext in $Extensions) {
    Set-RegValueSafe $hkcu $assocRel $ext $ProgId
    if ($claimAppKey) {
        Set-RegValueSafe $hkcu "$appRel\SupportedTypes" $ext ""
    }

    $classesOwRel = Join-RegSubPath $prefix "Software\Classes\$ext\OpenWithProgids"
    Set-RegValueSafe $hkcu $classesOwRel $ProgId $emptyNone ([Microsoft.Win32.RegistryValueKind]::None)

    $explorerOwRel = Join-RegSubPath $prefix "Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\$ext\OpenWithProgids"
    Set-RegValueSafe $hkcu $explorerOwRel $ProgId $emptyNone ([Microsoft.Win32.RegistryValueKind]::None)
}

# 6. 通知 Windows Shell 刷新文件关联缓存
if (-not $SkipShellNotify) {
    Add-Type -Namespace Win32 -Name ShellNotify -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("shell32.dll")]
public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);
"@
    [Win32.ShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)
}

Write-Host "注册完成！已在右键「打开方式」与 Windows「默认应用」中注册 $($Extensions.Count) 种图片格式。" -ForegroundColor Green

if (-not $NoOpenSettings) {
    Write-Host "正在打开 Windows 默认应用设置，你可以在其中搜索「Lumina Image Viewer」一键设为默认图片查看器..." -ForegroundColor Yellow
    Start-Process "ms-settings:defaultapps"
}

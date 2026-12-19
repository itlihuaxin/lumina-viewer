<#
.SYNOPSIS
    移除 Lumina Image Viewer 在当前用户（HKCU）下的 Windows 打开方式与默认应用注册项。
    严格依据 Lumina 自有安装记录（Software\LuminaViewer\InstallState / ProgID）核验归属后逐项清理，
    绝不递归删除非自有或已被其他程序接管的 Applications\<exe> 子树，也绝不清理第三方 MuiCache。
#>
param(
    [string]$ExePath = "",
    [string]$RegistryRootSubPath = "",
    [switch]$SkipShellNotify
)

$ErrorActionPreference = "Stop"

$AppName = "Lumina Image Viewer"
$ProgId = "LuminaViewer.Image"
$InstallStatePath = "Software\LuminaViewer\InstallState"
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

function Remove-RegValueSafe {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$SubPath,
        [string]$ValueName
    )
    $key = $RootKey.OpenSubKey($SubPath, $true)
    if ($null -eq $key) {
        return
    }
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

function Remove-RegTreeSafe {
    param(
        [Microsoft.Win32.RegistryKey]$RootKey,
        [string]$SubPath
    )
    $RootKey.DeleteSubKeyTree($SubPath, $false)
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
        # 当前打开命令不再指向 Lumina 安装路径（可能已被其他程序接管或属于第三方）-> 跳过清理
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

    # 仅自底向上删除已变空的子键，绝不递归清除第三方附加属性或子键（如 shell\edit）
    Remove-RegKeyIfEmpty $RootKey $supRel
    Remove-RegKeyIfEmpty $RootKey $iconRel
    Remove-RegKeyIfEmpty $RootKey $cmdRel
    Remove-RegKeyIfEmpty $RootKey $openRel
    Remove-RegKeyIfEmpty $RootKey "$appRel\shell"
    Remove-RegKeyIfEmpty $RootKey $appRel
}

Write-Host "正在移除 Lumina Image Viewer 的 Windows 文件关联注册项..." -ForegroundColor Cyan

$hkcu = [Microsoft.Win32.Registry]::CurrentUser
$prefix = $RegistryRootSubPath

# 严格仅从 Lumina 自有 InstallState / ProgID 读取安装归属；
# 未安装或归属不匹配时忽略误传的 -ExePath，绝不触碰第三方程序键。
$stateRel = Join-RegSubPath $prefix $InstallStatePath
$recordedExe = Get-RegStringValue $hkcu $stateRel "InstalledExePath"
$recordedName = Get-RegStringValue $hkcu $stateRel "InstalledExeName"
$ownedAppKey = Get-RegStringValue $hkcu $stateRel "OwnedApplicationsKey"

if ([string]::IsNullOrWhiteSpace($recordedExe)) {
    $progCmd = Get-RegStringValue $hkcu (Join-RegSubPath $prefix "Software\Classes\$ProgId\shell\open\command") ""
    $recordedExe = Extract-ExeFromCommand $progCmd
}
if ([string]::IsNullOrWhiteSpace($recordedName) -and (-not [string]::IsNullOrWhiteSpace($recordedExe))) {
    $recordedName = Split-Path -Leaf $recordedExe
}

# 1. 仅在确认归属后逐项清理 Applications\<exe> 与自有 MuiCache
if (-not [string]::IsNullOrWhiteSpace($recordedExe)) {
    if (($ownedAppKey -ne "0") -and (-not [string]::IsNullOrWhiteSpace($recordedName))) {
        Remove-OwnedApplicationsKey $hkcu $prefix $recordedName $recordedExe
    }
    $muiRel = Join-RegSubPath $prefix "Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache"
    Remove-RegValueSafe $hkcu $muiRel "$recordedExe.FriendlyAppName"
    Remove-RegValueSafe $hkcu $muiRel "$recordedExe.ApplicationCompany"
}

# 2. 移除 Lumina 专属键子树
Remove-RegTreeSafe $hkcu (Join-RegSubPath $prefix "Software\Classes\$ProgId")
Remove-RegTreeSafe $hkcu (Join-RegSubPath $prefix "Software\LuminaViewer")

# 3. 在共享键中仅移除 Lumina 自己的值
Remove-RegValueSafe $hkcu (Join-RegSubPath $prefix "Software\RegisteredApplications") "LuminaViewer"

foreach ($ext in $Extensions) {
    Remove-RegValueSafe $hkcu (Join-RegSubPath $prefix "Software\Classes\$ext\OpenWithProgids") $ProgId
    Remove-RegValueSafe $hkcu (Join-RegSubPath $prefix "Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\$ext\OpenWithProgids") $ProgId
}

if (-not $SkipShellNotify) {
    Add-Type -Namespace Win32 -Name ShellNotify -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("shell32.dll")]
public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);
"@
    [Win32.ShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)
}

Write-Host "已清理完毕。" -ForegroundColor Green

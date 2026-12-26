# Bật/Tắt tự khởi động Phone Connect cùng Windows 11 (Current User Registry Run)
# Ví dụ:
#   .\autostart-setup.ps1 -ExePath "C:\Program Files\Phone Connect\phone-connect-app.exe"
#   .\autostart-setup.ps1 -Disable

param(
    [string]$ExePath = "$PSScriptRoot\..\..\target\release\phone-connect-app.exe",
    [switch]$Disable
)

$ErrorActionPreference = "Stop"
$regPath = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$appName = "PhoneConnect"

if ($Disable) {
    Remove-ItemProperty -Path $regPath -Name $appName -ErrorAction SilentlyContinue
    Write-Host "Da tat tu khoi dong Phone Connect."
    exit 0
}

$resolved = (Resolve-Path $ExePath).Path
Set-ItemProperty -Path $regPath -Name $appName -Value "`"$resolved`""
Write-Host "Da bat tu khoi dong Phone Connect: $resolved"

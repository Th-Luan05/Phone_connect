# Mở các port cần thiết cho Phone Connect trên Windows Defender Firewall (Private LAN)
# Chạy bằng PowerShell với quyền Administrator:
#   powershell -ExecutionPolicy Bypass -File .\firewall-setup.ps1

$ErrorActionPreference = "Stop"

$rules = @(
    @{ Name = "PhoneConnect-Discovery-UDP"; Protocol = "UDP"; Port = 45678 },
    @{ Name = "PhoneConnect-Control-TCP";   Protocol = "TCP"; Port = 45679 },
    @{ Name = "PhoneConnect-Data-TCP";      Protocol = "TCP"; Port = 45680 },
    @{ Name = "PhoneConnect-mDNS-UDP";      Protocol = "UDP"; Port = 5353  }
)

foreach ($r in $rules) {
    $existing = Get-NetFirewallRule -DisplayName $r.Name -ErrorAction SilentlyContinue
    if ($existing) {
        Remove-NetFirewallRule -DisplayName $r.Name
    }
    New-NetFirewallRule `
        -DisplayName $r.Name `
        -Direction Inbound `
        -Action Allow `
        -Protocol $r.Protocol `
        -LocalPort $r.Port `
        -Profile Private | Out-Null
    Write-Host "Da mo $($r.Protocol) port $($r.Port) ($($r.Name))"
}

Write-Host "Hoan tat cau hinh Windows Defender Firewall cho Phone Connect."

<#
.SYNOPSIS
    M1d additive RED->GREEN regression tests for fem-multi-windows.ps1:
    - DedicatedNic mode & wire-routable IP validation (rejects 127.0.10.x & APIPA)
    - Real adapter guard (rejects KM-TEST Loopback adapters)
    - Primary management NIC DHCP preservation guard
#>

param(
    [string]$TargetScript = (Join-Path $PSScriptRoot 'fem-multi-windows.ps1')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. $TargetScript -LibraryOnly

$passed = 0
function Assert-True {
    param([bool]$Cond, [string]$Msg)
    if (-not $Cond) { throw "ASSERTION FAILED: $Msg" }
    $script:passed++
}

# 1. Wire-routable IPv4 guard rejects loopback (127.0.10.x, 127.0.0.1) and APIPA (169.254.x.x)
Assert-True (-not (Test-FemWireRoutableIp -Ip '127.0.10.1')) 'rejects 127.0.10.1 loopback'
Assert-True (-not (Test-FemWireRoutableIp -Ip '127.0.0.1')) 'rejects 127.0.0.1 loopback'
Assert-True (-not (Test-FemWireRoutableIp -Ip '169.254.10.1')) 'rejects 169.254.10.1 APIPA'
Assert-True (-not (Test-FemWireRoutableIp -Ip '0.0.0.0')) 'rejects 0.0.0.0'
Assert-True (-not (Test-FemWireRoutableIp -Ip '224.0.0.1')) 'rejects multicast'
Assert-True (Test-FemWireRoutableIp -Ip '10.77.23.11') 'accepts 10.77.23.11 wire-routable IP'
Assert-True (Test-FemWireRoutableIp -Ip '192.168.15.241') 'accepts 192.168.15.241 wire-routable IP'

# 2. Real adapter guard rejects KM-TEST Loopback and accepts hardware/virtio/Hyper-V NICs
Assert-True (-not (Test-FemRealAdapter -InterfaceDescription 'Microsoft KM-TEST Loopback Adapter' -Name 'Ethernet 5')) 'rejects KM-TEST Loopback'
Assert-True (-not (Test-FemRealAdapter -InterfaceDescription 'Software Loopback Interface 1' -Name 'Loopback Pseudo-Interface 1')) 'rejects Loopback Pseudo-Interface'
Assert-True (Test-FemRealAdapter -InterfaceDescription 'Intel(R) 82574L Gigabit Network Connection' -Name 'Ethernet 3') 'accepts Intel 82574L e1000e'
Assert-True (Test-FemRealAdapter -InterfaceDescription 'Hyper-V Virtual Ethernet Adapter #2' -Name 'vEthernet (FEM-inst-1)') 'accepts Hyper-V vNIC'

# 3. Primary NIC DHCP guard refuses mutating DHCP-enabled default-route NIC
Assert-True (-not (Test-FemDhcpGuard -DhcpEnabled $true -HasDefaultRoute $true -NetworkMode 'SecondaryIP')) 'refuses SecondaryIP on DHCP primary NIC'
Assert-True (-not (Test-FemDhcpGuard -DhcpEnabled $true -HasDefaultRoute $true -NetworkMode 'DedicatedNic')) 'refuses DedicatedNic on DHCP primary NIC'
Assert-True (Test-FemDhcpGuard -DhcpEnabled $true -HasDefaultRoute $false -NetworkMode 'DedicatedNic') 'allows DedicatedNic on non-primary NIC'
Assert-True (Test-FemDhcpGuard -DhcpEnabled $false -HasDefaultRoute $false -NetworkMode 'DedicatedNic') 'allows DedicatedNic on static secondary NIC'

# 4. DedicatedNic parameter validation exists on script
$cmd = Get-Command $TargetScript
$validSet = $cmd.Parameters['NetworkMode'].Attributes | Where-Object { $_ -is [System.Management.Automation.ValidateSetAttribute] }
Assert-True ($validSet.ValidValues -contains 'DedicatedNic') 'NetworkMode ValidateSet includes DedicatedNic'

Write-Output "PASS: fem-multi-windows-m1d.Tests.ps1 ($passed assertions passed)"

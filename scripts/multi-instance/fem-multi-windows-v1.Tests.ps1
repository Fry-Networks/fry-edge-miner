<#
.SYNOPSIS
    V1 additive RED->GREEN regression tests for fem-multi-windows.ps1:
    - APIPA (169.254.0.0/16) detection (Test-FemApipaIp)
    - APIPA cleanup candidate filtering with primary DHCP management NIC protection (Get-FemApipaCleanupCandidates)
    - Clear-FemDedicatedNicApipa helper existence and Set-FemDedicatedNic wiring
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

# 1. Test-FemApipaIp accurately identifies 169.254.0.0/16 and rejects non-APIPA / malformed IPs
Assert-True (Test-FemApipaIp -Ip '169.254.20.133') 'detects 169.254.20.133 as APIPA'
Assert-True (Test-FemApipaIp -Ip '169.254.164.76') 'detects 169.254.164.76 as APIPA'
Assert-True (Test-FemApipaIp -Ip '169.254.0.1') 'detects 169.254.0.1 as APIPA'
Assert-True (Test-FemApipaIp -Ip '169.254.255.254') 'detects 169.254.255.254 as APIPA'
Assert-True (-not (Test-FemApipaIp -Ip '10.77.23.11')) '10.77.23.11 is not APIPA'
Assert-True (-not (Test-FemApipaIp -Ip '172.30.0.2')) '172.30.0.2 is not APIPA'
Assert-True (-not (Test-FemApipaIp -Ip '169.253.1.1')) '169.253.1.1 is not APIPA'
Assert-True (-not (Test-FemApipaIp -Ip '169.255.1.1')) '169.255.1.1 is not APIPA'
Assert-True (-not (Test-FemApipaIp -Ip '127.0.0.1')) '127.0.0.1 is not APIPA'
Assert-True (-not (Test-FemApipaIp -Ip 'fe80::1')) 'IPv6 link-local is not IPv4 APIPA'
Assert-True (-not (Test-FemApipaIp -Ip '')) 'empty string is not APIPA'
Assert-True (-not (Test-FemApipaIp -Ip 'not-an-ip')) 'malformed IP is not APIPA'

# 2. Get-FemApipaCleanupCandidates selects ONLY 169.254.x.x entries on dedicated non-primary NICs
$dedicatedEntries = @(
    [pscustomobject]@{ InterfaceAlias = 'Ethernet 3'; IPAddress = '10.77.23.11'; PrefixLength = 24 },
    [pscustomobject]@{ InterfaceAlias = 'Ethernet 3'; IPAddress = '169.254.20.133'; PrefixLength = 16 }
)
$cands = @(Get-FemApipaCleanupCandidates -IpEntries $dedicatedEntries -DhcpEnabled $false -HasDefaultRoute $false)
Assert-True ($cands.Count -eq 1) "selects exactly 1 APIPA candidate on dedicated static NIC (got $($cands.Count))"
Assert-True ($cands[0].IPAddress -eq '169.254.20.133') 'selected candidate is 169.254.20.133'

# 3. Primary management NIC protection: returns 0 candidates if DhcpEnabled AND HasDefaultRoute
$primaryEntries = @(
    [pscustomobject]@{ InterfaceAlias = 'Ethernet 2'; IPAddress = '172.30.0.2'; PrefixLength = 24 },
    [pscustomobject]@{ InterfaceAlias = 'Ethernet 2'; IPAddress = '169.254.99.1'; PrefixLength = 16 }
)
$primaryCands = @(Get-FemApipaCleanupCandidates -IpEntries $primaryEntries -DhcpEnabled $true -HasDefaultRoute $true)
Assert-True ($primaryCands.Count -eq 0) 'never touches any address on DHCP primary management NIC'

# 4. Clean dedicated NIC with no APIPA returns 0 candidates
$cleanEntries = @(
    [pscustomobject]@{ InterfaceAlias = 'Ethernet 4'; IPAddress = '10.77.23.12'; PrefixLength = 24 }
)
$cleanCands = @(Get-FemApipaCleanupCandidates -IpEntries $cleanEntries -DhcpEnabled $false -HasDefaultRoute $false)
Assert-True ($cleanCands.Count -eq 0) 'returns 0 candidates when no APIPA present'

# 5. Clear-FemDedicatedNicApipa helper exists and is invoked by Set-FemDedicatedNic
Assert-True ($null -ne (Get-Command Clear-FemDedicatedNicApipa -ErrorAction SilentlyContinue)) 'Clear-FemDedicatedNicApipa function is exported'
$setFnBody = (Get-Command Set-FemDedicatedNic).ScriptBlock.ToString()
Assert-True ($setFnBody -match 'Clear-FemDedicatedNicApipa') 'Set-FemDedicatedNic invokes Clear-FemDedicatedNicApipa'

Write-Output "PASS: fem-multi-windows-v1.Tests.ps1 ($passed assertions passed)"

#!/usr/bin/env pwsh
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Cross-platform PowerShell unit tests for scripts/multi-instance/fem-multi-windows.ps1
# Runnable via `pwsh` on both Windows and Linux.

$scriptPath = Join-Path $PSScriptRoot 'fem-multi-windows.ps1'
. $scriptPath -LibraryOnly

$passed = 0
function Assert-True {
    param([bool]$Cond, [string]$Message)
    if (-not $Cond) { throw "ASSERTION FAILED: $Message" }
    $script:passed++
}

# 1. Instance ID validation
Assert-True (Test-FemInstanceId 'inst-1') 'valid inst-1'
Assert-True (Test-FemInstanceId 'node_02') 'valid node_02'
Assert-True (-not (Test-FemInstanceId '')) 'reject empty'
Assert-True (-not (Test-FemInstanceId '../escape')) 'reject path traversal'
Assert-True (-not (Test-FemInstanceId 'UPPER')) 'reject uppercase'
Assert-True (-not (Test-FemInstanceId 'default')) 'reject reserved default'

# 2. Locally-administered unicast MAC generation & Hyper-V conversion
$mac1 = New-FemLocallyAdministeredMac -Seed 'inst-1'
$mac2 = New-FemLocallyAdministeredMac -Seed 'inst-2'
Assert-True ($mac1 -ne $mac2) "MACs must differ ($mac1 vs $mac2)"
Assert-True ($mac1.StartsWith('02:')) "LAA unicast prefix 02: ($mac1)"
Assert-True ($mac2.StartsWith('02:')) "LAA unicast prefix 02: ($mac2)"
Assert-True ((ConvertTo-WindowsHyperVMac -Mac '02:46:45:4d:00:01') -eq '0246454D0001') 'Hyper-V 12-hex MAC'

$multicastRejected = $false
try { ConvertTo-CanonicalMac -Mac '01:00:5e:00:00:01' | Out-Null } catch { $multicastRejected = $true }
Assert-True $multicastRejected 'multicast MAC must be rejected'

# 3. Keychain service namespace & single-instance compatibility
Assert-True ((Get-FemKeychainService -Id '') -eq 'com.frynetworks.fem') 'single-instance keychain unchanged'
Assert-True ((Get-FemKeychainService -Id 'inst-1') -eq 'com.frynetworks.fem.inst-1') 'inst-1 keychain isolated'
Assert-True ((Get-FemKeychainService -Id 'inst-2') -eq 'com.frynetworks.fem.inst-2') 'inst-2 keychain isolated'

# 4. Isolated paths & disjoint port blocks
$tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("fem-ps-test-" + [Guid]::NewGuid().ToString('N'))
$p1 = Get-FemInstancePaths -Root $tmpRoot -Id 'inst-1'
$p2 = Get-FemInstancePaths -Root $tmpRoot -Id 'inst-2'
Assert-True ($p1.ConfigDir -ne $p2.ConfigDir) 'disjoint config dirs'
Assert-True ($p1.DataDir -ne $p2.DataDir) 'disjoint data dirs'
Assert-True ($p1.HomeDir -ne $p2.HomeDir) 'disjoint home dirs'

$singlePorts = Get-FemInstancePorts -Id ''
Assert-True ($singlePorts.DaemonHttpPort -eq 9191) 'single-instance default HTTP port 9191'
Assert-True ($singlePorts.FrynodeApiPort -eq 8088) 'single-instance default frynode API 8088'
Assert-True ($singlePorts.FrynodeWgPort -eq 51820) 'single-instance default WG 51820'

$ports1 = Get-FemInstancePorts -Id 'inst-1'
$ports2 = Get-FemInstancePorts -Id 'inst-2'
Assert-True ($ports1.DaemonHttpPort -ne $ports2.DaemonHttpPort) 'distinct HTTP ports'
Assert-True ($ports1.FrynodeApiPort -ne $ports2.FrynodeApiPort) 'distinct frynode API ports'
Assert-True ($ports1.FrynodeWgPort -ne $ports2.FrynodeWgPort) 'distinct frynode WG ports'
Assert-True ($ports1.DiiiscoPort -ne $ports2.DiiiscoPort) 'distinct Diiisco ports'
Assert-True ($ports1.StorjDashboardPort -ne $ports2.StorjDashboardPort) 'distinct Storj ports'

# 5. Launch environment isolation
$env1 = Get-FemLaunchEnvironment -Id 'inst-1' -Paths $p1 -Ports $ports1 -Mac $mac1 -BindIp '192.168.50.101' -BindInterface 'vEthernet (FEM-inst-1)' -DryRun
$env2 = Get-FemLaunchEnvironment -Id 'inst-2' -Paths $p2 -Ports $ports2 -Mac $mac2 -BindIp '192.168.50.102' -BindInterface 'vEthernet (FEM-inst-2)' -DryRun
Assert-True ($env1['FEM_BIND_IP'] -ne $env2['FEM_BIND_IP']) 'distinct bind IPs'
Assert-True ($env1['FEM_MAC_ADDRESS'] -ne $env2['FEM_MAC_ADDRESS']) 'distinct MAC addresses'
Assert-True ($env1['FEM_KEYCHAIN_SERVICE'] -ne $env2['FEM_KEYCHAIN_SERVICE']) 'distinct keychain services'
Assert-True ($env1['APPDATA'] -ne $env2['APPDATA']) 'distinct APPDATA dirs'

# 6. Docker Desktop / WSL2 fallback compose generator
New-Item -ItemType Directory -Path $tmpRoot -Force | Out-Null
$composeOut = Join-Path $tmpRoot 'docker-compose.wsl2.yml'
New-FemWsl2DockerCompose -Count 2 -Subnet '172.30.200.0/24' -Gateway '172.30.200.1' -StartIp '172.30.200.10' -OutputPath $composeOut | Out-Null
$yaml = Get-Content -Path $composeOut -Raw
Assert-True ($yaml.Contains('FEM_INSTANCE_ID=inst-1')) 'compose contains inst-1'
Assert-True ($yaml.Contains('FEM_INSTANCE_ID=inst-2')) 'compose contains inst-2'
Assert-True ($yaml.Contains('ipv4_address: 172.30.200.10')) 'compose contains IP 1'
Assert-True ($yaml.Contains('ipv4_address: 172.30.200.11')) 'compose contains IP 2'
Remove-Item -Path $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue

Write-Output "PASS: fem-multi-windows.Tests.ps1 ($passed assertions passed)"

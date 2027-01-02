<#
.SYNOPSIS
    Native Windows multi-instance orchestrator for Fry Edge Miner (ZERO VMs).

.DESCRIPTION
    Creates, starts, stops, inspects, and destroys isolated Fry Edge Miner
    instances on Windows without spinning up any virtual machines.

    Network isolation backends (selectable via -NetworkMode):
      - HyperV-vNIC (Preferred): Creates a dedicated ManagementOS virtual NIC on
        a Hyper-V External or Internal vSwitch with a unique locally-administered
        unicast MAC address (`02-46-45-4D-xx-xx`) and distinct IPv4 address
        (static or DHCP). Requires Windows Hyper-V networking feature + Admin.
      - SecondaryIP (Fallback): Adds a secondary IPv4 address on an existing
        adapter with `-SkipAsSource $true` (so default host traffic is unaffected)
        and binds FEM outbound sockets via `FEM_BIND_IP`.
      - Docker-WSL2 (Fallback): Generates a Docker Desktop / WSL2 macvlan or
        bridge multi-instance compose file for containerized instances.

    Every instance receives:
      - Isolated config/data/log/run/home directories under `<StateRoot>\instances\<id>`
      - Isolated Windows Credential Manager / keychain namespace `com.frynetworks.fem.<id>`
      - Deterministic unique synthetic device identity (machine_id, hardware_uuid, hostname, serial, MAC)
      - Non-overlapping deterministic local IPC/sidecar ports
      - Source-bound sockets via `FEM_BIND_IP`
#>

[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet('create', 'start', 'stop', 'destroy', 'status', 'list', 'compose-wsl2', 'help', '')]
    [string]$Action = '',

    [Parameter(Position = 1)]
    [string]$InstanceId = '',

    [ValidateSet('HyperV-vNIC', 'DedicatedNic', 'SecondaryIP', 'Docker-WSL2')]
    [string]$NetworkMode = 'HyperV-vNIC',

    [string]$SwitchName = 'FEM-External',
    [string]$ParentAdapter = '',
    [string]$IpAddress = '',
    [int]$PrefixLength = 24,
    [string]$Gateway = '',
    [string]$MacAddress = '',
    [string]$StateRoot = $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'FryEdgeMiner' } else { Join-Path ([System.IO.Path]::GetTempPath()) 'FryEdgeMiner' }),
    [string]$FemBinary = '',
    [switch]$DryRunPoc,
    [switch]$Purge,
    [switch]$LibraryOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:DEFAULT_KEYCHAIN_SERVICE = 'com.frynetworks.fem'
$script:RESERVED_IDS = @('default', 'shared', 'global', 'system')
$script:PORT_SLOT_MODULUS = 500

function Test-FemInstanceId {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Id)
    $trimmed = $Id.Trim()
    if ([string]::IsNullOrWhiteSpace($trimmed)) { return $false }
    if ($script:RESERVED_IDS -contains $trimmed) { return $false }
    return ($trimmed -cmatch '^[a-z0-9][a-z0-9_-]{0,31}$')
}

function ConvertTo-CanonicalMac {
    param([Parameter(Mandatory)][string]$Mac)
    $t = $Mac.Trim().ToLowerInvariant().Replace('-', ':')
    if ($t -notmatch '^([0-9a-f]{2}:){5}[0-9a-f]{2}$') {
        throw "Invalid MAC address '$Mac': expected 6 hex octets separated by ':' or '-'"
    }
    if ($t -eq '00:00:00:00:00:00' -or $t -eq 'ff:ff:ff:ff:ff:ff') {
        throw "Invalid MAC address '$Mac': zero/broadcast MAC not allowed"
    }
    $firstOctet = [Convert]::ToInt32($t.Substring(0, 2), 16)
    if (($firstOctet -band 1) -ne 0) {
        throw "Invalid MAC address '$Mac': multicast bit must be 0 (first octet must be even)"
    }
    return $t
}

function ConvertTo-WindowsHyperVMac {
    param([Parameter(Mandatory)][string]$Mac)
    $canon = ConvertTo-CanonicalMac -Mac $Mac
    return $canon.Replace(':', '').ToUpperInvariant()
}

function New-FemLocallyAdministeredMac {
    param([Parameter(Mandatory)][string]$Seed)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [System.Text.Encoding]::UTF8.GetBytes("fry-edge-miner:v1:mac:$Seed")
        $hash = $sha.ComputeHash($bytes)
        return ('02:{0:x2}:{1:x2}:{2:x2}:{3:x2}:{4:x2}' -f $hash[1], $hash[2], $hash[3], $hash[4], $hash[5])
    } finally {
        $sha.Dispose()
    }
}

function Get-FemKeychainService {
    param([string]$Id)
    if ([string]::IsNullOrWhiteSpace($Id)) {
        return $script:DEFAULT_KEYCHAIN_SERVICE
    }
    return "$($script:DEFAULT_KEYCHAIN_SERVICE).$($Id.Trim())"
}

function Get-FemInstancePaths {
    param(
        [Parameter(Mandatory)][string]$Root,
        [Parameter(Mandatory)][string]$Id
    )
    if (-not (Test-FemInstanceId -Id $Id)) {
        throw "Invalid instance ID '$Id'"
    }
    $instRoot = Join-Path (Join-Path $Root 'instances') $Id
    return [pscustomobject]@{
        RootDir    = $instRoot
        ConfigDir  = Join-Path $instRoot 'config'
        DataDir    = Join-Path $instRoot 'data'
        LogDir     = Join-Path $instRoot 'logs'
        RunDir     = Join-Path $instRoot 'run'
        HomeDir    = Join-Path $instRoot 'home'
        MetaPath   = Join-Path $instRoot 'instance.json'
        PidPath    = Join-Path (Join-Path $instRoot 'run') 'fem.pid'
    }
}

function Get-FemInstanceSlot {
    param([Parameter(Mandatory)][string]$Id)
    if ($Id -match '(\d+)$') {
        $n = [int]$Matches[1]
        if ($n -ge 1 -and $n -le $script:PORT_SLOT_MODULUS) {
            return $n
        }
    }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes("fem-slot:$Id"))
        $val = ([uint16]$hash[0] -shl 8) -bor [uint16]$hash[1]
        return ($val % $script:PORT_SLOT_MODULUS) + 1
    } finally {
        $sha.Dispose()
    }
}

function Get-FemInstancePorts {
    param([string]$Id)
    if ([string]::IsNullOrWhiteSpace($Id)) {
        return [pscustomobject]@{
            Slot               = 0
            DaemonHttpPort     = 9191
            FrynodeApiPort     = 8088
            FrynodeWgPort      = 51820
            DiiiscoPort        = 8181
            StorjDashboardPort = 14002
            SentinelApiPort    = 37729
            SentinelWgPort     = 51820
        }
    }
    $slot = Get-FemInstanceSlot -Id $Id
    return [pscustomobject]@{
        Slot               = $slot
        DaemonHttpPort     = 9191 + $slot
        FrynodeApiPort     = 18088 + $slot
        FrynodeWgPort      = 51820 + $slot
        DiiiscoPort        = 18181 + $slot
        StorjDashboardPort = 24002 + $slot
        SentinelApiPort    = 38729 + $slot
        SentinelWgPort     = 52820 + $slot
    }
}

function Get-FemLaunchEnvironment {
    param(
        [Parameter(Mandatory)][string]$Id,
        [Parameter(Mandatory)][pscustomobject]$Paths,
        [Parameter(Mandatory)][pscustomobject]$Ports,
        [Parameter(Mandatory)][string]$Mac,
        [string]$BindIp = '',
        [string]$BindInterface = '',
        [switch]$DryRun
    )
    $envMap = [ordered]@{
        FEM_INSTANCE_ID           = $Id
        FEM_KEYCHAIN_SERVICE      = (Get-FemKeychainService -Id $Id)
        FEM_CONFIG_DIR            = $Paths.ConfigDir
        FEM_DATA_DIR              = $Paths.DataDir
        FEM_MAC_ADDRESS           = $Mac
        FEM_HOSTNAME              = "fem-$Id"
        FRYNODE_API_PORT          = [string]$Ports.FrynodeApiPort
        FRYNODE_WG_PORT           = [string]$Ports.FrynodeWgPort
        DIIISCO_PORT              = [string]$Ports.DiiiscoPort
        STORJ_DASHBOARD_PORT      = [string]$Ports.StorjDashboardPort
        SENTINEL_API_PORT         = [string]$Ports.SentinelApiPort
        SENTINEL_WG_PORT          = [string]$Ports.SentinelWgPort
        APPDATA                   = (Join-Path $Paths.HomeDir 'AppData\Roaming')
        LOCALAPPDATA              = (Join-Path $Paths.HomeDir 'AppData\Local')
    }
    if (-not [string]::IsNullOrWhiteSpace($BindIp)) {
        $envMap['FEM_BIND_IP'] = $BindIp
        $envMap['FEM_EXTERNAL_IP'] = $BindIp
        $envMap['FEM_BIND_ADDR'] = "${BindIp}:$($Ports.DaemonHttpPort)"
    } else {
        $envMap['FEM_BIND_ADDR'] = "127.0.0.1:$($Ports.DaemonHttpPort)"
    }
    if (-not [string]::IsNullOrWhiteSpace($BindInterface)) {
        $envMap['FEM_BIND_INTERFACE'] = $BindInterface
    }
    if ($DryRun) {
        $envMap['FEM_DRY_RUN_POC'] = '1'
    }
    return $envMap
}

function New-FemWindowsVnic {
    param(
        [Parameter(Mandatory)][string]$Id,
        [Parameter(Mandatory)][string]$Mac,
        [Parameter(Mandatory)][string]$Switch,
        [string]$Parent = '',
        [string]$Ip = '',
        [int]$Prefix = 24,
        [string]$Gw = ''
    )
    $adapterName = "FEM-$Id"
    $hvMac = ConvertTo-WindowsHyperVMac -Mac $Mac

    if (-not (Get-Command Get-VMSwitch -ErrorAction SilentlyContinue)) {
        throw "Hyper-V PowerShell module not available. Enable Hyper-V or use -NetworkMode SecondaryIP / Docker-WSL2."
    }
    $existingSwitch = Get-VMSwitch -Name $Switch -ErrorAction SilentlyContinue
    if (-not $existingSwitch) {
        if (-not [string]::IsNullOrWhiteSpace($Parent)) {
            New-VMSwitch -Name $Switch -NetAdapterName $Parent -AllowManagementOS $true | Out-Null
        } else {
            New-VMSwitch -Name $Switch -SwitchType Internal | Out-Null
        }
    }

    $vnic = Get-VMNetworkAdapter -ManagementOS -Name $adapterName -ErrorAction SilentlyContinue
    if (-not $vnic) {
        Add-VMNetworkAdapter -ManagementOS -Name $adapterName -SwitchName $Switch -StaticMacAddress $hvMac | Out-Null
    } else {
        Set-VMNetworkAdapter -ManagementOS -Name $adapterName -StaticMacAddress $hvMac | Out-Null
    }

    $netAdapterAlias = "vEthernet ($adapterName)"
    Start-Sleep -Seconds 2
    if (-not [string]::IsNullOrWhiteSpace($Ip)) {
        $existingIp = Get-NetIPAddress -InterfaceAlias $netAdapterAlias -IPAddress $Ip -ErrorAction SilentlyContinue
        if (-not $existingIp) {
            $params = @{
                InterfaceAlias = $netAdapterAlias
                IPAddress      = $Ip
                PrefixLength   = $Prefix
                SkipAsSource   = $true
            }
            if (-not [string]::IsNullOrWhiteSpace($Gw)) {
                $params['DefaultGateway'] = $Gw
            }
            New-NetIPAddress @params | Out-Null
        }
        $vnicAdapter = Get-NetAdapter -Name $netAdapterAlias -ErrorAction SilentlyContinue
        if ($vnicAdapter) {
            $vnicGuid = if ($vnicAdapter.PSObject.Properties['InterfaceGuid'] -and $vnicAdapter.InterfaceGuid) { [string]$vnicAdapter.InterfaceGuid } else { '' }
            Clear-FemDedicatedNicApipa -InterfaceIndex $vnicAdapter.ifIndex -InterfaceGuid $vnicGuid | Out-Null
        }
    }
    return $netAdapterAlias
}

function Test-FemApipaIp {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Ip)
    if ([string]::IsNullOrWhiteSpace($Ip)) { return $false }
    $parsed = $null
    if (-not [System.Net.IPAddress]::TryParse($Ip.Trim(), [ref]$parsed)) { return $false }
    if ($parsed.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork) { return $false }
    $b = $parsed.GetAddressBytes()
    return ($b[0] -eq 169 -and $b[1] -eq 254)
}

function Get-FemApipaCleanupCandidates {
    param(
        [Parameter(Mandatory)][AllowEmptyCollection()][object[]]$IpEntries,
        [Parameter(Mandatory)][bool]$DhcpEnabled,
        [Parameter(Mandatory)][bool]$HasDefaultRoute
    )
    # Primary management NIC protection: NEVER strip addresses on a DHCP-enabled default-route NIC.
    if ($DhcpEnabled -and $HasDefaultRoute) {
        return @()
    }
    $out = [System.Collections.Generic.List[object]]::new()
    foreach ($entry in $IpEntries) {
        $addr = if ($entry -is [string]) {
            $entry
        } elseif ($null -ne $entry -and $entry.PSObject.Properties['IPAddress']) {
            [string]$entry.IPAddress
        } else {
            ''
        }
        if (Test-FemApipaIp -Ip $addr) {
            $out.Add($entry)
        }
    }
    return @($out.ToArray())
}

function Clear-FemDedicatedNicApipa {
    param(
        [Parameter(Mandatory)][int]$InterfaceIndex,
        [string]$InterfaceGuid = ''
    )
    $iface = Get-NetIPInterface -InterfaceIndex $InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue
    $dhcpOn = ($null -ne $iface -and $iface.Dhcp -eq 'Enabled')
    $hasDefault = [bool](Get-NetRoute -InterfaceIndex $InterfaceIndex -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue)
    if ($dhcpOn -and $hasDefault) {
        return @()
    }
    if (-not [string]::IsNullOrWhiteSpace($InterfaceGuid)) {
        $regPath = "HKLM:\SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\$InterfaceGuid"
        if (Test-Path $regPath) {
            try {
                New-ItemProperty -Path $regPath -Name 'IPAutoconfigurationEnabled' -PropertyType DWord -Value 0 -Force -ErrorAction SilentlyContinue | Out-Null
            } catch {
                # Non-fatal if registry path is not writable; Remove-NetIPAddress still runs below.
            }
        }
    }
    $entries = @(Get-NetIPAddress -InterfaceIndex $InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue)
    $candidates = @(Get-FemApipaCleanupCandidates -IpEntries $entries -DhcpEnabled $dhcpOn -HasDefaultRoute $hasDefault)
    $removed = [System.Collections.Generic.List[string]]::new()
    foreach ($c in $candidates) {
        $addr = [string]$c.IPAddress
        Remove-NetIPAddress -InterfaceIndex $InterfaceIndex -IPAddress $addr -Confirm:$false -ErrorAction SilentlyContinue
        $stillPresent = Get-NetIPAddress -InterfaceIndex $InterfaceIndex -IPAddress $addr -ErrorAction SilentlyContinue
        if ($stillPresent -and (Get-Command netsh -ErrorAction SilentlyContinue)) {
            & netsh interface ipv4 delete address name=$InterfaceIndex addr=$addr 2>$null | Out-Null
        }
        $removed.Add($addr)
    }
    return @($removed.ToArray())
}

function Test-FemWireRoutableIp {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Ip)
    if ([string]::IsNullOrWhiteSpace($Ip)) { return $false }
    $parsed = $null
    if (-not [System.Net.IPAddress]::TryParse($Ip.Trim(), [ref]$parsed)) { return $false }
    if ($parsed.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork) { return $false }
    $b = $parsed.GetAddressBytes()
    # Reject unspecified (0.x), loopback (127.x), APIPA/link-local (169.254.x), multicast/reserved (>=224)
    if ($b[0] -eq 0 -or $b[0] -eq 127 -or $b[0] -ge 224) { return $false }
    if ($b[0] -eq 169 -and $b[1] -eq 254) { return $false }
    return $true
}

function Test-FemRealAdapter {
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string]$InterfaceDescription,
        [string]$Name = ''
    )
    $combined = "$InterfaceDescription $Name"
    if ([string]::IsNullOrWhiteSpace($combined)) { return $false }
    if ($combined -match '(?i)KM-TEST|Loopback') { return $false }
    return $true
}

function Test-FemDhcpGuard {
    param(
        [Parameter(Mandatory)][bool]$DhcpEnabled,
        [Parameter(Mandatory)][bool]$HasDefaultRoute,
        [Parameter(Mandatory)][string]$NetworkMode
    )
    # Assigning a static IPv4 via New-NetIPAddress on a DHCP-enabled primary management NIC
    # disables DHCP and drops the management lease/SSH session. Refuse before mutating.
    if ($DhcpEnabled -and $HasDefaultRoute -and ($NetworkMode -in @('SecondaryIP', 'DedicatedNic'))) {
        return $false
    }
    return $true
}

function Set-FemDedicatedNic {
    param(
        [string]$Adapter = '',
        [string]$Mac = '',
        [Parameter(Mandatory)][string]$Ip,
        [int]$Prefix = 24
    )
    if (-not (Test-FemWireRoutableIp -Ip $Ip)) {
        throw "DedicatedNic mode requires a wire-routable IPv4 address (got '$Ip'; loopback 127.0.0.0/8 and APIPA 169.254.0.0/16 are forbidden)"
    }
    $nic = $null
    if (-not [string]::IsNullOrWhiteSpace($Adapter)) {
        $nic = Get-NetAdapter -Name $Adapter -ErrorAction SilentlyContinue
    } elseif (-not [string]::IsNullOrWhiteSpace($Mac)) {
        $want = (ConvertTo-CanonicalMac -Mac $Mac).Replace(':', '-').ToUpperInvariant()
        $nic = Get-NetAdapter | Where-Object { $_.MacAddress -eq $want } | Select-Object -First 1
    }
    if (-not $nic) {
        throw "DedicatedNic mode could not locate real network adapter (Adapter='$Adapter' Mac='$Mac')"
    }
    if (-not (Test-FemRealAdapter -InterfaceDescription $nic.InterfaceDescription -Name $nic.Name)) {
        throw "Refusing loopback/KM-TEST adapter '$($nic.Name)' ($($nic.InterfaceDescription)) -- DedicatedNic requires a real wire-routable NIC"
    }
    $iface = Get-NetIPInterface -InterfaceIndex $nic.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue
    $dhcpOn = ($null -ne $iface -and $iface.Dhcp -eq 'Enabled')
    $hasDefault = [bool](Get-NetRoute -InterfaceIndex $nic.ifIndex -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue)
    if (-not (Test-FemDhcpGuard -DhcpEnabled $dhcpOn -HasDefaultRoute $hasDefault -NetworkMode 'DedicatedNic')) {
        throw "Refusing to strip DHCP on primary management NIC '$($nic.Name)' (Dhcp=Enabled + default route present)"
    }
    if ($dhcpOn) {
        Set-NetIPInterface -InterfaceIndex $nic.ifIndex -AddressFamily IPv4 -Dhcp Disabled -ErrorAction SilentlyContinue
    }
    $nicGuid = if ($nic.PSObject.Properties['InterfaceGuid'] -and $nic.InterfaceGuid) { [string]$nic.InterfaceGuid } else { '' }
    $existing = Get-NetIPAddress -InterfaceIndex $nic.ifIndex -IPAddress $Ip -ErrorAction SilentlyContinue
    if (-not $existing) {
        New-NetIPAddress -InterfaceIndex $nic.ifIndex -IPAddress $Ip -PrefixLength $Prefix -SkipAsSource $true | Out-Null
    }
    Clear-FemDedicatedNicApipa -InterfaceIndex $nic.ifIndex -InterfaceGuid $nicGuid | Out-Null
    return [pscustomobject]@{
        InterfaceAlias = $nic.Name
        MacAddress     = (ConvertTo-CanonicalMac -Mac $nic.MacAddress)
    }
}

function Add-FemSecondaryIp {
    param(
        [Parameter(Mandatory)][string]$Adapter,
        [Parameter(Mandatory)][string]$Ip,
        [int]$Prefix = 24
    )
    if ([string]::IsNullOrWhiteSpace($Adapter) -or [string]::IsNullOrWhiteSpace($Ip)) {
        throw "SecondaryIP mode requires -ParentAdapter and -IpAddress"
    }
    if (-not (Test-FemWireRoutableIp -Ip $Ip)) {
        throw "SecondaryIP mode requires a wire-routable IPv4 address (got '$Ip'; loopback/APIPA rejected)"
    }
    $nic = Get-NetAdapter -Name $Adapter -ErrorAction SilentlyContinue
    if ($nic) {
        if (-not (Test-FemRealAdapter -InterfaceDescription $nic.InterfaceDescription -Name $nic.Name)) {
            throw "Refusing loopback/KM-TEST adapter '$Adapter'"
        }
        $iface = Get-NetIPInterface -InterfaceIndex $nic.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue
        $dhcpOn = ($null -ne $iface -and $iface.Dhcp -eq 'Enabled')
        $hasDefault = [bool](Get-NetRoute -InterfaceIndex $nic.ifIndex -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue)
        if (-not (Test-FemDhcpGuard -DhcpEnabled $dhcpOn -HasDefaultRoute $hasDefault -NetworkMode 'SecondaryIP')) {
            throw "Refusing SecondaryIP static assignment on DHCP-enabled primary NIC '$Adapter' -- use DedicatedNic or HyperV-vNIC to preserve DHCP"
        }
    }
    $existing = Get-NetIPAddress -InterfaceAlias $Adapter -IPAddress $Ip -ErrorAction SilentlyContinue
    if (-not $existing) {
        # SkipAsSource=$true prevents Windows default host traffic from using this instance's IP.
        New-NetIPAddress -InterfaceAlias $Adapter -IPAddress $Ip -PrefixLength $Prefix -SkipAsSource $true | Out-Null
    }
    return $Adapter
}

function New-FemWsl2DockerCompose {
    param(
        [Parameter(Mandatory)][int]$Count,
        [Parameter(Mandatory)][string]$Subnet,
        [Parameter(Mandatory)][string]$Gateway,
        [Parameter(Mandatory)][string]$StartIp,
        [string]$OutputPath = 'docker-compose.fem-wsl2.yml'
    )
    $ipObj = [System.Net.IPAddress]::Parse($StartIp)
    $octets = $ipObj.GetAddressBytes()
    [array]::Reverse($octets)
    $baseInt = [BitConverter]::ToUInt32($octets, 0)

    $lines = [System.Collections.Generic.List[string]]::new()
    $lines.Add("# Generated by fem-multi-windows.ps1 (Docker Desktop / WSL2 fallback)")
    $lines.Add("services:")
    for ($i = 1; $i -le $Count; $i++) {
        $id = "inst-$i"
        $mac = New-FemLocallyAdministeredMac -Seed $id
        $curInt = [uint32]($baseInt + $i - 1)
        $curBytes = [BitConverter]::GetBytes($curInt)
        [array]::Reverse($curBytes)
        $curIp = ([System.Net.IPAddress]::new($curBytes)).ToString()
        $ports = Get-FemInstancePorts -Id $id
        $lines.Add("  fem-${id}:")
        $lines.Add("    image: ghcr.io/fry-networks/fry-edge-miner:0.4.48")
        $lines.Add("    container_name: fem-${id}")
        $lines.Add("    hostname: fem-${id}")
        $lines.Add("    mac_address: `"${mac}`"")
        $lines.Add("    restart: unless-stopped")
        $lines.Add("    ports:")
        $lines.Add("      - `"127.0.0.1:$($ports.DaemonHttpPort):9191`"")
        $lines.Add("    environment:")
        $lines.Add("      - FEM_INSTANCE_ID=${id}")
        $lines.Add("      - FEM_BIND_ADDR=0.0.0.0:9191")
        $lines.Add("      - FEM_BIND_IP=${curIp}")
        $lines.Add("      - FEM_MAC_ADDRESS=${mac}")
        $lines.Add("      - FEM_HOSTNAME=fem-${id}")
        $lines.Add("    volumes:")
        $lines.Add("      - fem-state-${id}:/var/lib/fry-edge-miner")
        $lines.Add("    networks:")
        $lines.Add("      fem_wsl2_net:")
        $lines.Add("        ipv4_address: ${curIp}")
    }
    $lines.Add("")
    $lines.Add("networks:")
    $lines.Add("  fem_wsl2_net:")
    $lines.Add("    driver: bridge")
    $lines.Add("    ipam:")
    $lines.Add("      config:")
    $lines.Add("        - subnet: ${Subnet}")
    $lines.Add("          gateway: ${Gateway}")
    $lines.Add("")
    $lines.Add("volumes:")
    for ($i = 1; $i -le $Count; $i++) {
        $lines.Add("  fem-state-inst-${i}:")
    }
    Set-Content -Path $OutputPath -Value ($lines -join "`n") -Encoding UTF8
    return $OutputPath
}

if ($LibraryOnly) {
    return
}

switch ($Action) {
    'create' {
        if (-not (Test-FemInstanceId -Id $InstanceId)) {
            throw "Invalid -InstanceId '$InstanceId'"
        }
        $paths = Get-FemInstancePaths -Root $StateRoot -Id $InstanceId
        $ports = Get-FemInstancePorts -Id $InstanceId
        $mac = if ([string]::IsNullOrWhiteSpace($MacAddress)) {
            New-FemLocallyAdministeredMac -Seed $InstanceId
        } else {
            ConvertTo-CanonicalMac -Mac $MacAddress
        }
        foreach ($d in @($paths.RootDir, $paths.ConfigDir, $paths.DataDir, $paths.LogDir, $paths.RunDir, $paths.HomeDir)) {
            New-Item -ItemType Directory -Path $d -Force | Out-Null
        }

        $ifaceAlias = ''
        if ($NetworkMode -eq 'HyperV-vNIC') {
            $ifaceAlias = New-FemWindowsVnic -Id $InstanceId -Mac $mac -Switch $SwitchName -Parent $ParentAdapter -Ip $IpAddress -Prefix $PrefixLength -Gw $Gateway
        } elseif ($NetworkMode -eq 'DedicatedNic') {
            $res = Set-FemDedicatedNic -Adapter $ParentAdapter -Mac $MacAddress -Ip $IpAddress -Prefix $PrefixLength
            $ifaceAlias = $res.InterfaceAlias
            $mac = $res.MacAddress
        } elseif ($NetworkMode -eq 'SecondaryIP') {
            $ifaceAlias = Add-FemSecondaryIp -Adapter $ParentAdapter -Ip $IpAddress -Prefix $PrefixLength
        }

        $meta = [ordered]@{
            instance_id      = $InstanceId
            network_mode     = $NetworkMode
            interface_alias  = $ifaceAlias
            bind_ip          = $IpAddress
            mac_address      = $mac
            keychain_service = (Get-FemKeychainService -Id $InstanceId)
            ports            = $ports
            paths            = $paths
            created_at       = (Get-Date).ToUniversalTime().ToString('o')
        }
        $meta | ConvertTo-Json -Depth 6 | Set-Content -Path $paths.MetaPath -Encoding UTF8
        Write-Output "Created Windows FEM instance '$InstanceId' (mode=$NetworkMode iface=$ifaceAlias ip=$IpAddress mac=$mac)"
    }
    'start' {
        if (-not (Test-FemInstanceId -Id $InstanceId)) { throw "Invalid -InstanceId '$InstanceId'" }
        $paths = Get-FemInstancePaths -Root $StateRoot -Id $InstanceId
        if (-not (Test-Path $paths.MetaPath)) { throw "Instance '$InstanceId' not created yet" }
        $meta = Get-Content -Path $paths.MetaPath -Raw | ConvertFrom-Json
        $bin = if (-not [string]::IsNullOrWhiteSpace($FemBinary)) { $FemBinary } else { 'fry-edge-miner.exe' }
        $ports = Get-FemInstancePorts -Id $InstanceId
        $envMap = Get-FemLaunchEnvironment -Id $InstanceId -Paths $paths -Ports $ports -Mac $meta.mac_address -BindIp $meta.bind_ip -BindInterface $meta.interface_alias -DryRun:$DryRunPoc
        $psi = [System.Diagnostics.ProcessStartInfo]::new()
        $psi.FileName = $bin
        $psi.Arguments = "--instance $InstanceId"
        $psi.UseShellExecute = $false
        foreach ($kv in $envMap.GetEnumerator()) {
            $psi.Environment[$kv.Key] = [string]$kv.Value
        }
        $proc = [System.Diagnostics.Process]::Start($psi)
        Set-Content -Path $paths.PidPath -Value $proc.Id -Encoding ASCII
        Write-Output "Started Windows FEM instance '$InstanceId' (pid=$($proc.Id) ip=$($meta.bind_ip) mac=$($meta.mac_address))"
    }
    'stop' {
        if (-not (Test-FemInstanceId -Id $InstanceId)) { throw "Invalid -InstanceId '$InstanceId'" }
        $paths = Get-FemInstancePaths -Root $StateRoot -Id $InstanceId
        if (Test-Path $paths.PidPath) {
            $pidVal = [int](Get-Content -Path $paths.PidPath -Raw).Trim()
            Stop-Process -Id $pidVal -Force -ErrorAction SilentlyContinue
            Remove-Item -Path $paths.PidPath -Force -ErrorAction SilentlyContinue
            Write-Output "Stopped Windows FEM instance '$InstanceId' (pid=$pidVal)"
        } else {
            Write-Output "Instance '$InstanceId' is not running"
        }
    }
    'destroy' {
        if (-not (Test-FemInstanceId -Id $InstanceId)) { throw "Invalid -InstanceId '$InstanceId'" }
        $paths = Get-FemInstancePaths -Root $StateRoot -Id $InstanceId
        if (Test-Path $paths.PidPath) {
            $pidVal = [int](Get-Content -Path $paths.PidPath -Raw).Trim()
            Stop-Process -Id $pidVal -Force -ErrorAction SilentlyContinue
            Remove-Item -Path $paths.PidPath -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path $paths.MetaPath) {
            $meta = Get-Content -Path $paths.MetaPath -Raw | ConvertFrom-Json
            if ($meta.network_mode -eq 'HyperV-vNIC' -and (Get-Command Remove-VMNetworkAdapter -ErrorAction SilentlyContinue)) {
                Remove-VMNetworkAdapter -ManagementOS -Name "FEM-$InstanceId" -ErrorAction SilentlyContinue
            } elseif (($meta.network_mode -in @('SecondaryIP', 'DedicatedNic')) -and $meta.bind_ip -and (Get-Command Remove-NetIPAddress -ErrorAction SilentlyContinue)) {
                Remove-NetIPAddress -InterfaceAlias $meta.interface_alias -IPAddress $meta.bind_ip -Confirm:$false -ErrorAction SilentlyContinue
            }
        }
        if ($Purge -and (Test-Path $paths.RootDir)) {
            Remove-Item -Path $paths.RootDir -Recurse -Force
            Write-Output "Destroyed and purged Windows FEM instance '$InstanceId'"
        } else {
            Write-Output "Destroyed network binding for Windows FEM instance '$InstanceId'"
        }
    }
    'status' {
        if ([string]::IsNullOrWhiteSpace($InstanceId)) {
            $base = Join-Path $StateRoot 'instances'
            if (Test-Path $base) {
                Get-ChildItem -Path $base -Directory | ForEach-Object {
                    $m = Join-Path $_.FullName 'instance.json'
                    if (Test-Path $m) { Get-Content -Path $m -Raw }
                }
            }
        } else {
            $paths = Get-FemInstancePaths -Root $StateRoot -Id $InstanceId
            if (Test-Path $paths.MetaPath) { Get-Content -Path $paths.MetaPath -Raw } else { Write-Output "Not found: $InstanceId" }
        }
    }
    'list' {
        $base = Join-Path $StateRoot 'instances'
        if (Test-Path $base) {
            Get-ChildItem -Path $base -Directory | Select-Object -ExpandProperty Name
        }
    }
    'compose-wsl2' {
        $out = New-FemWsl2DockerCompose -Count 2 -Subnet '172.30.200.0/24' -Gateway '172.30.200.1' -StartIp '172.30.200.10'
        Write-Output "Generated Docker Desktop / WSL2 fallback compose: $out"
    }
    default {
        Write-Output "Usage: fem-multi-windows.ps1 <create|start|stop|destroy|status|list|compose-wsl2> -InstanceId <id> [-NetworkMode HyperV-vNIC|SecondaryIP|Docker-WSL2] [-IpAddress <ip>] [-MacAddress <mac>]"
    }
}

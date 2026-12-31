import { describe, it, expect } from 'vitest'
import {
  DEFAULT_KEYCHAIN_SERVICE,
  isValidInstanceId,
  isValidUnicastMac,
  keychainServiceForInstance,
  formatInstanceBadge,
  instancePortsPreview,
} from './instance'

describe('R23 multi-instance helpers', () => {
  it('validates safe instance IDs and rejects traversal or reserved names', () => {
    expect(isValidInstanceId('inst-1')).toBe(true)
    expect(isValidInstanceId('node_02')).toBe(true)
    expect(isValidInstanceId('')).toBe(false)
    expect(isValidInstanceId('../bad')).toBe(false)
    expect(isValidInstanceId('UPPER')).toBe(false)
    expect(isValidInstanceId('default')).toBe(false)
    expect(isValidInstanceId('shared')).toBe(false)
    expect(isValidInstanceId('global')).toBe(false)
  })

  it('validates unicast MAC addresses and rejects multicast/zero/broadcast', () => {
    expect(isValidUnicastMac('02:46:45:4d:00:01')).toBe(true)
    expect(isValidUnicastMac('02-46-45-4D-00-02')).toBe(true)
    expect(isValidUnicastMac('01:00:5e:00:00:01')).toBe(false)
    expect(isValidUnicastMac('ff:ff:ff:ff:ff:ff')).toBe(false)
    expect(isValidUnicastMac('00:00:00:00:00:00')).toBe(false)
    expect(isValidUnicastMac('bad')).toBe(false)
  })

  it('namespaces keychain service while preserving single-instance default', () => {
    expect(keychainServiceForInstance(null)).toBe(DEFAULT_KEYCHAIN_SERVICE)
    expect(keychainServiceForInstance(undefined)).toBe('com.frynetworks.fem')
    expect(keychainServiceForInstance('inst-1')).toBe('com.frynetworks.fem.inst-1')
    expect(keychainServiceForInstance('inst-2')).toBe('com.frynetworks.fem.inst-2')
  })

  it('formats instance badges cleanly for single and multi-instance modes', () => {
    expect(formatInstanceBadge({ instance_id: null })).toBe('Single Instance')
    expect(
      formatInstanceBadge({
        instance_id: 'inst-1',
        bind_ip: '192.168.1.201',
        mac_address: '02:46:45:4d:00:01',
      }),
    ).toBe('inst-1 · 192.168.1.201 · 02:46:45:4d:00:01')
  })

  it('allocates distinct deterministic port blocks for distinct instances', () => {
    const single = instancePortsPreview(null)
    expect(single.daemonHttpPort).toBe(9191)
    expect(single.frynodeApiPort).toBe(8088)
    expect(single.frynodeWgPort).toBe(51820)

    const p1 = instancePortsPreview('inst-1')
    const p2 = instancePortsPreview('inst-2')
    expect(p1.daemonHttpPort).not.toBe(p2.daemonHttpPort)
    expect(p1.frynodeApiPort).not.toBe(p2.frynodeApiPort)
    expect(p1.frynodeWgPort).not.toBe(p2.frynodeWgPort)
    expect(p1.diiiscoPort).not.toBe(p2.diiiscoPort)
    expect(p1.storjDashboardPort).not.toBe(p2.storjDashboardPort)
  })
})

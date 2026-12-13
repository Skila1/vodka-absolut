import type { Hardware, Package } from './types'

export function vendor(gpu?: Hardware): 'nvidia' | 'amd' | 'intel' | 'unknown' {
  switch (gpu?.vendorId) {
    case 0x10de: return 'nvidia'
    case 0x1002: return 'amd'
    case 0x8086: return 'intel'
  }
  const name = gpu?.gpu ?? ''
  if (/nvidia|geforce|rtx|gtx/i.test(name)) return 'nvidia'
  if (/amd|radeon/i.test(name)) return 'amd'
  if (/intel|\barc\b/i.test(name)) return 'intel'
  return 'unknown'
}

/**
 * NVIDIA Blackwell (GeForce RTX 50 series / RTX PRO Blackwell, PCI device IDs
 * from 0x2B00) supports DLSS Multi Frame Generation natively via Streamline and
 * does not need the legacy RTX 20/30/40 MFG-Unlocker DLL.
 */
export function hasNativeDlssMfg(gpu?: Hardware): boolean {
  if (vendor(gpu) !== 'nvidia') return false
  if (typeof gpu?.deviceId === 'number' && gpu.deviceId > 0) {
    return gpu.deviceId >= 0x2b00
  }
  const name = gpu?.gpu ?? ''
  return /\bRTX\s*50[5-9]\d\b|\bBlackwell\b/i.test(name)
}

interface Selection {
  upscaler: string
  generator: string
  generation: string
  rr: string
  int8: boolean
  unlocker: boolean
}

export function runtimePlan(packages: Package[], gpu: Hardware | undefined, selected: Selection) {
  const target = vendor(gpu)
  const rtx = target === 'nvidia'
  const nativeMfg = hasNativeDlssMfg(gpu)
  const automatic = rtx ? 'dlss' : 'fsr'
  const provider = (value: string) =>
    value === 'default' || (!rtx && value === 'dlss') ? automatic : value
  const up = provider(selected.upscaler)
  const fg = provider(selected.generator)
  const wanted = new Set(['agility', 'sdl'])
  if (up !== 'off') wanted.add(up)
  if (up === 'dlss') {
    if (selected.rr === 'on') wanted.add('dlss-rr')
    if (selected.int8) wanted.add('dlss-int8')
  }
  if (!['default', 'off'].includes(selected.generation)) {
    wanted.add(fg)
    if (fg === 'dlss') {
      wanted.add('streamline')
      if (selected.unlocker && !nativeMfg) wanted.add('mfg')
    }
  }
  const recommended = packages.filter(pkg => wanted.has(pkg.id))
  const optional = packages.filter(pkg => !wanted.has(pkg.id))
  const pending = recommended.filter(pkg => pkg.status !== 'Verified')
  return { recommended, optional, pending, verified: recommended.length - pending.length }
}

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { runtimeHighlights } from '../src/controls.ts'
import { LAUNCHER_LANGUAGES, setLanguage, t } from '../src/i18n.ts'
import { hasNativeDlssMfg, runtimePlan, vendor } from '../src/runtimePlan.ts'

registerHooks({
  resolve(specifier, context, next) {
    return next(/^(\.\/locales\/|\.\/(controls|ui|i18n)$)/.test(specifier) ? specifier + '.ts' : specifier, context)
  },
})
const { renderMods } = await import('../src/mods.ts')

function fixture() {
  return {
    folders: [{ path: 'mods', default: true }, { path: 'other', fromEnv: true }],
    mods: [
      { name: '<x>&.asi', enabled: true, path: 'mods/<x>&.asi', folder: 'mods', shadowed: true },
      { name: 'a.dll', enabled: true, path: 'other/a.dll', folder: 'other', conflict: true },
    ],
    warnings: ['<script>bad()</script>'],
    noMods: true,
    vise: { enabled: true, canToggle: false, pluginsDir: 'plugins', scriptsDir: 'scripts', watch: false,
      plugins: [{ name: 'vise-luau.asi', enabled: false }], scripts: [{ name: 'one.luau', enabled: true }] },
  }
}
const inputs = html => html.match(/<input[^>]*>/g) ?? []

test('Mods safely renders every language and keeps file actions tied to their original paths', async () => {
  globalThis.document = { documentElement: {} }
  for (const [language] of LAUNCHER_LANGUAGES.slice(1)) {
    await setLanguage(language)
    const html = renderMods(fixture(), 'other', false, false)
    assert.ok(html.includes(t('Native mods')))
    assert.ok(html.includes(t('Inactive')))
    assert.ok(html.includes(t('Live reload is off.')))
    assert.ok(html.includes('LARP_NO_MODS=1'))
    assert.doesNotMatch(html, /<x>|<script>/)
    assert.match(html, /&lt;x&gt;&amp;\.asi/)
    const switches = inputs(html)
    assert.equal(switches.length, 6)
    assert.deepEqual(switches.map(s => s.includes(' disabled')), [true, false, true, true, false, false])
    const key = switches[1].match(/data-mod="([^"]+)"/)[1]
    assert.deepEqual(JSON.parse(decodeURIComponent(key)), { kind: 'file', path: 'mods/<x>&.asi' })
  }
  await setLanguage('en')
})

test('busy state prevents changes but leaves browsing and refresh available', () => {
  const list = fixture()
  const html = renderMods(list, 'other', false, true)
  assert.ok(inputs(html).every(input => input.includes(' disabled')))
  for (const kind of ['default', 'extra', 'plugins', 'scripts']) assert.ok(html.includes('id="mods-open-' + kind + '"'))
  assert.match(html, /data-action="mods-clear" disabled/)
  assert.match(html, /data-action="mods-browse" disabled/)
  assert.match(html, /data-action="mods-refresh">/)
  assert.match(renderMods({ ...list, vise: null, mods: [] }, '', false, false), /No native mods found/)
})

const packages = ['agility', 'sdl', 'dlss', 'dlss-int8', 'dlss-rr', 'streamline', 'mfg', 'fsr', 'xess']
  .map(id => ({ id, status: 'Verified' }))
const settings = { upscaler: 'default', generator: 'default', generation: 'off', int8: false, rr: 'off', unlocker: false }
test('only recommend packages needed by the selected GPU and features', () => {
  const plan = (vendorId, overrides) => runtimePlan(packages, { vendorId }, { ...settings, ...overrides }).recommended.map(p => p.id)
  assert.deepEqual(plan(0x1002), ['agility', 'sdl', 'fsr'])
  assert.deepEqual(plan(0x1002, { upscaler: 'dlss', generator: 'dlss', generation: '2x', unlocker: true }), ['agility', 'sdl', 'fsr'])
  assert.deepEqual(plan(0x8086, { upscaler: 'xess' }), ['agility', 'sdl', 'xess'])
  assert.deepEqual(plan(0x10de, { upscaler: 'off' }), ['agility', 'sdl'])
  assert.deepEqual(plan(0x10de, { rr: 'on', int8: true, generation: '3x', unlocker: true }),
    ['agility', 'sdl', 'dlss', 'dlss-int8', 'dlss-rr', 'streamline', 'mfg'])
  assert.equal(vendor({ vendorId: 0x1002, gpu: 'NVIDIA' }), 'amd')
  assert.equal(vendor({ gpu: 'Intel Arc' }), 'intel')
  assert.equal(vendor(), 'unknown')
})
test('an installed package with a mismatched hash still needs repair', () => {
  const altered = packages.map(p => ({ ...p, status: p.id === 'fsr' ? 'Installed' : p.id === 'mfg' ? 'Missing' : p.status }))
  const plan = runtimePlan(altered, { vendorId: 0x1002 }, settings)
  assert.deepEqual(plan.pending.map(p => p.id), ['fsr'])
  assert.equal(plan.verified, 2)
})

test('hasNativeDlssMfg identifies RTX 50 / Blackwell cards without matching older RTX GPUs', () => {
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, deviceId: 0x2c05, gpu: 'NVIDIA GeForce RTX 5070 Ti' }), true)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, deviceId: 0x2b85, gpu: 'NVIDIA GeForce RTX 5090' }), true)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, gpu: 'NVIDIA GeForce RTX 5070 Ti' }), true)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, gpu: 'NVIDIA RTX PRO 6000 Blackwell' }), true)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, deviceId: 0x2684, gpu: 'NVIDIA GeForce RTX 4090' }), false)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, gpu: 'NVIDIA RTX 5000 Ada Generation' }), false)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x10de, gpu: 'NVIDIA Quadro RTX 5000' }), false)
  assert.equal(hasNativeDlssMfg({ vendorId: 0x1002, deviceId: 0x744c, gpu: 'AMD Radeon RX 7900 XTX' }), false)
  assert.equal(hasNativeDlssMfg(undefined), false)
})

test('RTX 50 omits MFG-Unlocker from recommended runtimes and suppresses combined unlock prompts when Streamline is verified', () => {
  const rtx50 = { vendorId: 0x10de, deviceId: 0x2c05, gpu: 'NVIDIA GeForce RTX 5070 Ti' }
  const rtx40 = { vendorId: 0x10de, deviceId: 0x2704, gpu: 'NVIDIA GeForce RTX 4080' }
  const withMissingMfg = packages.map(p => ({
    ...p,
    title: p.id,
    detail: p.id,
    folder: '',
    status: p.id === 'mfg' ? 'Missing' : 'Verified',
    missing: p.id === 'mfg' ? ['MFGUnlocker.dll'] : [],
    mismatched: [],
  }))
  const dlssFg = { ...settings, upscaler: 'dlss', generator: 'dlss', generation: '2x', unlocker: true }

  const rtx50Plan = runtimePlan(withMissingMfg, rtx50, dlssFg)
  assert.deepEqual(rtx50Plan.recommended.map(p => p.id), ['agility', 'sdl', 'dlss', 'streamline'])
  assert.equal(rtx50Plan.pending.length, 0)
  assert.equal(rtx50Plan.verified, 4)

  const rtx40Plan = runtimePlan(withMissingMfg, rtx40, dlssFg)
  assert.deepEqual(rtx40Plan.recommended.map(p => p.id), ['agility', 'sdl', 'dlss', 'streamline', 'mfg'])
  assert.deepEqual(rtx40Plan.pending.map(p => p.id), ['mfg'])
  assert.equal(rtx40Plan.verified, 4)

  const mainSource = readFileSync(new URL('../src/main.ts', import.meta.url), 'utf8')
  const mainFile = ts.createSourceFile('main.ts', mainSource, ts.ScriptTarget.Latest, true)
  const names = [
    'isNvidiaGpu', 'hasNativeMfgGpu', 'selectedRuntimes', 'dlssFgStackState',
    'getFieldDimState', 'renderMfgBannerOnPlay', 'renderUpscalingCallout',
    'isMfgNotNeeded', 'renderRuntimeBadgeHtml', 'renderRuntimes',
  ]
  const snippet = mainFile.statements
    .filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
    .map(node => node.getText(mainFile))
    .join('\n')
  const buildState = (hardware, pkgs) => {
    const state = {
      hardware,
      packages: pkgs,
      runtimesChecked: true,
      runtimeLoading: false,
      runtimeBusy: false,
      runtimeProgress: null,
      config: { paths: { larpExe: 'C:\\vodka\\vodka.exe' }, launch: { dsInput: 'auto', dlssInt8: 'off', useMfgUnlocker: true } },
      runtimeHighlights,
      vendor,
      hasNativeDlssMfg,
      runtimePlan,
      t,
      esc: s => String(s),
      tx: (...args) => t(...args),
      icons: { download: '', shieldCheck: '', upload: '', folder: '', refresh: '', copy: '', info: '', spark: '' },
      renderSwitch: () => '',
      larpRootDir: () => 'C:\\vodka',
      runtimeFolderFor: () => 'C:\\vodka',
      settingValue: key => ({ upscaler: 'dlss', frame_generator: 'dlss', frame_generation: '2x', ray_reconstruction: 'off' }[key] ?? 'default'),
    }
    runInNewContext(ts.transpileModule(snippet, {
      compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None },
    }).outputText, state)
    return state
  }

  // RTX 50 + Streamline verified + MFG missing: no Play banner, no Install callout, 4/4 Verified, MFG marked Not needed
  const ok50 = buildState(rtx50, withMissingMfg)
  assert.equal(ok50.renderMfgBannerOnPlay(), '')
  assert.ok(!ok50.renderUpscalingCallout().includes('install-dlss-fg'))
  assert.equal(ok50.getFieldDimState('useMfgUnlocker').disabled, true)
  const runtimes50 = ok50.renderRuntimes()
  assert.ok(runtimes50.includes('4/4 Verified'))
  assert.ok(runtimes50.includes('Not needed on this GPU'))
  assert.ok(!runtimes50.includes('Missing: MFGUnlocker.dll'))

  // RTX 50 + Streamline missing: offers Streamline separately, never MFG
  const missingStreamline = withMissingMfg.map(p =>
    p.id === 'streamline' ? { ...p, status: 'Missing', missing: ['sl.interposer.dll'] } : p,
  )
  const noSl50 = buildState(rtx50, missingStreamline)
  assert.deepEqual(Array.from(noSl50.dlssFgStackState().missingIds), ['streamline'])
  assert.ok(noSl50.renderMfgBannerOnPlay().includes('Install Streamline'))
  assert.ok(!noSl50.renderMfgBannerOnPlay().includes('Unlock Native DLSS Frame Generation'))
  assert.ok(noSl50.renderUpscalingCallout().includes('Install Streamline'))

  // RTX 40 + Streamline verified + MFG missing: keeps legacy unlock guidance intact
  const ok40 = buildState(rtx40, withMissingMfg)
  assert.deepEqual(Array.from(ok40.dlssFgStackState().missingIds), ['mfg'])
  assert.ok(ok40.renderMfgBannerOnPlay().includes('Unlock Native DLSS Frame Generation'))
  assert.ok(ok40.renderRuntimes().includes('4/5 Verified'))
})

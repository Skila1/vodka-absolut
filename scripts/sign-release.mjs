// Signs a release's SHA256SUMS.txt with Ed25519, so the launcher can tell a
// release this project made from one a compromised host served.
//
//   node scripts/sign-release.mjs --generate
//   LARP_RELEASE_SIGNING_KEY=<base64 seed> node scripts/sign-release.mjs dist/SHA256SUMS.txt
//
// The seed is 32 bytes of base64. Keep it in the release machine's environment
// or a CI secret; the public half is printed by --generate and goes into
// RELEASE_PUBLIC_KEY in launcher/src-tauri/src/updater/signature.rs.

import { createPrivateKey, createPublicKey, generateKeyPairSync, sign } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { pathToFileURL } from 'node:url'

// PKCS#8 header for an Ed25519 private key, followed by the 32-byte seed.
const PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex')

export function privateKeyFromSeed(seed) {
  if (seed.length !== 32) throw new Error('the release seed must be 32 bytes')
  return createPrivateKey({
    key: Buffer.concat([PKCS8_PREFIX, seed]),
    format: 'der',
    type: 'pkcs8',
  })
}

/** The base64 signature the launcher expects for these exact bytes. */
export function signChecksums(seed, bytes) {
  return sign(null, bytes, privateKeyFromSeed(seed)).toString('base64')
}

function generatedKeyPair() {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519')
  // The seed is the tail of the PKCS#8 encoding; the public key the tail of
  // the SPKI encoding. Both raw halves are 32 bytes.
  const seed = privateKey.export({ format: 'der', type: 'pkcs8' }).subarray(-32)
  const pub = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32)
  return { seed: seed.toString('base64'), publicKey: pub.toString('base64') }
}

function main(argv) {
  if (argv[0] === '--generate') {
    const { seed, publicKey } = generatedKeyPair()
    console.log(`LARP_RELEASE_SIGNING_KEY=${seed}\nRELEASE_PUBLIC_KEY=${publicKey}`)
    return
  }

  if (argv[0] === '--print-public-key') {
    const seed = releaseSeed()
    const publicKey = createPublicKey(privateKeyFromSeed(seed))
      .export({ format: 'der', type: 'spki' })
      .subarray(-32)
    console.log(publicKey.toString('base64'))
    return
  }

  const path = argv[0]
  if (!path) {
    console.error('usage: node scripts/sign-release.mjs <SHA256SUMS.txt> | --generate | --print-public-key')
    process.exit(1)
  }
  const seed = releaseSeed()

  const bytes = readFileSync(path)
  writeFileSync(`${path}.sig`, signChecksums(seed, bytes) + '\n')
  console.log(`Signed ${path} -> ${path}.sig`)
}

function releaseSeed() {
  const seed = Buffer.from(process.env.LARP_RELEASE_SIGNING_KEY ?? '', 'base64')
  if (seed.length !== 32) {
    console.error('LARP_RELEASE_SIGNING_KEY must be 32 bytes of base64; use --generate to make one.')
    process.exit(1)
  }
  return seed
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main(process.argv.slice(2))

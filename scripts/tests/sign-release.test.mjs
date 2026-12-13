import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, writeFileSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { signChecksums } from '../sign-release.mjs'

const script = fileURLToPath(new URL('../sign-release.mjs', import.meta.url))
const SUMS = '0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8  vodka-win64.zip\n'

// The same pair the Rust verifier asserts in
// launcher/src-tauri/src/updater/signature.rs, from a seed of 32 x 7.
const VECTOR_KEY = '6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw='
const VECTOR_SIGNATURE =
  'xCV086KB13uO8l4mg5yIClRu3RIoVK7TGr9uJDl6a231ApruhtIp20n1AZ1UaIsBlE5eJgEbvJ6Cc9CMDO9MAA=='

test('the signer and the launcher verifier agree on one vector', () => {
  const signature = signChecksums(Buffer.alloc(32, 7), Buffer.from(SUMS))
  assert.equal(signature, VECTOR_SIGNATURE)
  assert.equal(Buffer.from(signature, 'base64').length, 64)
})

test('the public key printed for a seed is the one the launcher stores', () => {
  const seed = Buffer.alloc(32, 7).toString('base64')
  const publicKey = execFileSync(process.execPath, [script, '--print-public-key'], {
    encoding: 'utf8',
    env: { ...process.env, LARP_RELEASE_SIGNING_KEY: seed },
  }).trim()
  assert.equal(publicKey, VECTOR_KEY)
})

test('a signature covers the file byte for byte', () => {
  const seed = Buffer.alloc(32, 7)
  assert.notEqual(
    signChecksums(seed, Buffer.from(SUMS)),
    signChecksums(seed, Buffer.from(SUMS.replace('\n', '\r\n'))),
  )
})

test('--generate prints a seed and its public key', () => {
  const output = execFileSync(process.execPath, [script, '--generate'], { encoding: 'utf8' })
  const fields = Object.fromEntries(
    output
      .trim()
      .split('\n')
      .map(line => {
        const at = line.indexOf('=')
        return [line.slice(0, at), line.slice(at + 1)]
      }),
  )
  assert.equal(Buffer.from(fields.LARP_RELEASE_SIGNING_KEY, 'base64').length, 32)
  assert.equal(Buffer.from(fields.RELEASE_PUBLIC_KEY, 'base64').length, 32)

  // The printed key pair must actually match.
  const publicKey = execFileSync(process.execPath, [script, '--print-public-key'], {
    encoding: 'utf8',
    env: { ...process.env, LARP_RELEASE_SIGNING_KEY: fields.LARP_RELEASE_SIGNING_KEY },
  }).trim()
  assert.equal(publicKey, fields.RELEASE_PUBLIC_KEY)
})

test('the CLI writes the signature beside the checksum file', () => {
  const dir = mkdtempSync(join(tmpdir(), 'vodka-sign-'))
  const sums = join(dir, 'SHA256SUMS.txt')
  writeFileSync(sums, SUMS)
  execFileSync(process.execPath, [script, sums], {
    encoding: 'utf8',
    env: { ...process.env, LARP_RELEASE_SIGNING_KEY: Buffer.alloc(32, 7).toString('base64') },
  })
  assert.ok(existsSync(`${sums}.sig`))
  assert.equal(readFileSync(`${sums}.sig`, 'utf8').trim(), VECTOR_SIGNATURE)
})

test('a missing or short key is refused', () => {
  const dir = mkdtempSync(join(tmpdir(), 'vodka-sign-'))
  const sums = join(dir, 'SHA256SUMS.txt')
  writeFileSync(sums, SUMS)
  for (const key of ['', Buffer.alloc(16, 1).toString('base64')]) {
    assert.throws(() =>
      execFileSync(process.execPath, [script, sums], {
        encoding: 'utf8',
        stdio: 'pipe',
        env: { ...process.env, LARP_RELEASE_SIGNING_KEY: key },
      }),
    )
    assert.ok(!existsSync(`${sums}.sig`))
  }
})

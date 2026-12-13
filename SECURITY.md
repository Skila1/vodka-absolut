# Security

## Update authenticity

Every update is checked twice before anything is installed:

1. **SHA-256** — the archive must match its line in `SHA256SUMS.txt`.
2. **Ed25519 signature** — `SHA256SUMS.txt` must carry a valid signature in
   `SHA256SUMS.txt.sig` from the release key.

The second check is what makes an update trustworthy. The checksum file and the
archive come from the same host, so anything able to rewrite one can rewrite
both; the signature is made on the release machine, and the launcher carries
only the public half. It cannot be produced by GitHub or the mirror, and it
stays valid whichever host serves the release.

`RELEASE_PUBLIC_KEY` in `launcher/src-tauri/src/updater/signature.rs` is empty
in this tree, so signature checking is inactive until a key is generated. Once
it is set, a release without a valid signature is refused, not installed.

### Setting up the release key (once)

```bash
node scripts/sign-release.mjs --generate
```

This prints two values:

- `LARP_RELEASE_SIGNING_KEY` — keep this private. Put it in the release
  machine's environment or a CI secret (`Settings → Secrets and variables →
  Actions`). Anyone holding it can sign a release.
- `RELEASE_PUBLIC_KEY` — paste this into `RELEASE_PUBLIC_KEY` in
  `launcher/src-tauri/src/updater/signature.rs` and ship it.

To confirm a stored key is the right one, without revealing it:

```bash
LARP_RELEASE_SIGNING_KEY=<value> node scripts/sign-release.mjs --print-public-key
```

### Cutting a signed release

`scripts/build-release.ps1` signs `SHA256SUMS.txt` and writes
`SHA256SUMS.txt.sig` beside it whenever `LARP_RELEASE_SIGNING_KEY` is set.
Publish both files with the archive. A release machine without the key still
builds, but its releases will be rejected by launchers that carry the public
key.

## Reporting a vulnerability

Please use GitHub's private reporting (the **Security** tab → **Report a
vulnerability**) rather than a public issue, so a fix can ship before the
details are public. Include the launcher version, what you observed, and the
smallest steps that reproduce it.

Mods are third-party code and run with your own permissions; the loader cannot
make them safe. Only load mods you trust.

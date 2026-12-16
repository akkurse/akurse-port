# Security Policy

## Verifying downloads

- Download AKURSE **only** from the official [GitHub Releases](https://github.com/akkurse/akurse-port/releases) page (or build directly from this source repository).
- Always compare the SHA-256 hash of `akurse-win64.zip` against the `SHA256SUMS.txt` file attached to the same release:
  ```powershell
  Get-FileHash -Algorithm SHA256 .\akurse-win64.zip
  Get-Content .\SHA256SUMS.txt
  ```
- Be cautious of unofficial re-uploads or clones claiming impossible FPS boosts — they frequently bundle malware. Never execute unverified binaries or third-party scripts pasted in comments or issues.
- The built-in updater only contacts GitHub release hosts over HTTPS, enforces exact tag/URL matching, checks `SHA256SUMS.txt`, and verifies that `vodka.exe` and `akurse-launcher.exe` share the same build stamp before replacing files.

## Reporting a vulnerability

If you discover a security issue in the launcher, updater, packaging scripts, or runtime:

1. **Do not** post working exploit details or sensitive logs publicly.
2. Open a [GitHub Security Advisory](https://github.com/akkurse/akurse-port/security/advisories/new) on this repository if enabled, or open a minimal issue asking for a private contact channel.
3. Redact usernames, local file paths, and tokens before sharing any diagnostic output.

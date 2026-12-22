# Security Policy

## Reporting a Vulnerability

Please report security vulnerabilities via **GitHub Private Vulnerability Reporting** (<https://github.com/websanya/tonearm/security/advisories/new>). Do **not** open public GitHub issues for security bugs.

## Scope & Operational Security Notes

- `tonearm` binds to `127.0.0.1:18102` by default and refuses non-loopback binds without `TONEARM_API_TOKEN` (unless `--allow-insecure-lan` is explicitly set for a private WireGuard/LAN segment).
- Chrome DevTools Protocol (`--remote-debugging-port`) is always bound strictly to `127.0.0.1` and must never be exposed outside loopback.
- The Chrome profile directory (`TONEARM_CHROME_PROFILE`) stores live Apple ID session cookies and is created with mode `0700`. Treat it as a credential and exclude it from unencrypted backups.
- `tonearm` never stores, bundles, or redistributes Apple Developer tokens, `Music-User-Token`s, Widevine CDM binaries, or decrypted audio files.

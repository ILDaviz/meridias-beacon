# Security Policy

## Supported Versions

Security fixes are maintained for the active development line (`0.1.x`) of `meridias-beacon` and `meridias-beacon-macros`.

| Crate | Supported Branch / Version | Status |
|---|---|---|
| `meridias-beacon` | `0.1.x` / `main` | Supported |
| `meridias-beacon-macros` | `0.1.x` / `main` | Supported |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities, exploit payloads, or unpatched bypasses.

1. Use GitHub Private Vulnerability Reporting (Security Advisories) on the repository, or contact the maintainers privately through the project's security contact channel.
2. Include:
   - Affected crate version, enabled Cargo feature flags, and configuration overrides (`BEACON_*` / `MeridiasBeaconConfig`).
   - Minimal GraphQL schema, request/query, or Rust reproduction test case.
   - Expected vs. observed behavior and security impact (auth bypass, DoS/resource exhaustion, information disclosure, injection, upload/path traversal).

## Response SLA & Disclosure Process

- **Acknowledgment**: within 3 business days.
- **Triage & severity assessment**: within 7 business days.
- **Remediation & regression test**: patches include regression tests in `crates/meridias-beacon/tests/security_verification.rs` before disclosure.
- **Coordinated disclosure**: security advisories and upgrade/mitigation notes are published once a fixed release or workaround is available.

## Scope & Shared Responsibility

`meridias-beacon` provides library-level protections (`MeridiasBeaconConfig::production()`, query/batch depth & complexity enforcement, error redaction, bounded LRU+TTL query cache, `@inject` overwrite prevention, upload validation, webhook HMAC verification, strict column identifier validation).

Host applications and ingress proxies remain responsible for TLS termination, authentication middleware/session verification, CORS and CSRF/origin enforcement, GraphQL Playground/GraphiQL gating in production, IP/user rate limiting (`@throttle` store selection), and database/object-storage least-privilege permissions. See [docs/security.md](docs/security.md) for deployment hardening guidance.

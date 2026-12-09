# Security Policy

## Supported Versions

| Version | Supported |
| ------- | --------- |
| `0.1.x` | Yes       |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately through GitHub's Private Vulnerability Reporting:

- https://github.com/uni-bit/specwatch/security/advisories/new

Please include as much of the following as possible:

- A description of the vulnerability and its potential impact
- Steps to reproduce or a minimal proof-of-concept (e.g., an OpenAPI spec, HAR fixture, or HTTP request)
- The affected `specwatch` version or commit SHA

We will acknowledge receipt and work with you to coordinate a fix and disclosure timeline.

## Security Considerations for Proxy & Reports

`specwatch` inspects HTTP requests and responses (via HAR files or the live reverse proxy):

- Avoid publishing raw HAR captures or JSON/SARIF/Markdown reports from production or sensitive environments without reviewing them for credentials, tokens, or PII.
- `specwatch` never fetches remote `$ref` URLs over the network and runs a pure-Rust runtime with zero C dependencies in release builds.

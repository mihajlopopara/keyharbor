# Security policy

KeyHarbor connects to databases with your credentials, so security reports are taken seriously.

## Reporting a vulnerability

Please **do not open a public issue**. Report it privately through GitHub:
**[Report a vulnerability](https://github.com/mihajlopopara/keyharbor/security/advisories/new)**.

Include the KeyHarbor version, your operating system, and steps to reproduce. You will get an answer within a few days, and a fix and advisory are coordinated with you before anything is made public.

## Supported versions

KeyHarbor is in beta. Security fixes go into the newest release only; please update before reporting.

## Scope

Of particular interest:

- Leaking passwords, tokens or SSH keys (to disk, logs, the activity log, exports or snapshot files).
- TLS or SSH host verification that can be bypassed.
- Writes that get past read-only mode or the production confirmations.
- Ways for a malicious server reply, key name or value to run code or reach the desktop shell (IPC, CSP).

Out of scope: the unsigned installers themselves (a known limitation of the beta), and attacks that need an already compromised computer.

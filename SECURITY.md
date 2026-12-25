# Security

Report security issues privately to the repository owner. Do not open a public issue with tokens, credentials, or exploit details that expose a live deployment.

## Token rules

- One token per device and client, with the smallest scope that works.
- Never commit servers.yaml, secrets.env, databases, private keys, or token files.
- Rotate a token immediately if it appears in chat, screenshots, logs, or a command line.
- Store host secrets outside the repository with restrictive file permissions.

See docs/DEVICE-ONBOARDING.md for device connection guidance.

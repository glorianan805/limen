# Security

Limen runs untrusted Windows software. Security-sensitive areas include the
virtual machine monitor, shared folders, graphics command processing, package
verification and desktop integration. Isolation reduces access to macOS but
does not guarantee that malicious software cannot exploit a vulnerability.

Only share folders a game needs. Prefer read-only access and keep backups.
Developer access is off by default. Do not run unfamiliar programs with access
to sensitive files.

## Reporting a vulnerability

Do not post exploit details, credentials or personal logs in a public issue.
Report vulnerabilities privately. When public hosting is available, use its
private vulnerability reporting channel if enabled. A dedicated private
reporting channel has not yet been announced; until then, do not send
sensitive evidence through public channels.

An initial report should identify the affected version, the affected component,
and a minimal reproduction. Include the expected security boundary and what
crossed it. Remove personal data from supporting files.

## Supported versions

Limen is a pre-release project. There is no long-term security support schedule.
Use the latest available release and review its release notes before updating.

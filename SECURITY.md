# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately. Use GitHub's private vulnerability
reporting on the repository `yonoteam/tunel`: open the Security tab and choose
"Report a vulnerability". Please do not open a public issue for a security
problem.

Include what you found, the steps to reproduce it, and the version or commit
you tested. You will get a reply as soon as the maintainer can send one.

## Scope

In scope: the daemons, the app, the installers and the update path in this
repository, and anything that lets someone without an enrolled device reach a
server, read its data or control a resident.

Out of scope: problems that need an attacker who already controls the server
account or an enrolled device, and weaknesses in the harnesses or other
third-party tools that Tunel only attaches to.

## More detail

`docs/security.md` describes the threat model, how keys are stored and the
dependency advisory policy, which accepts no exceptions. Please read it before
reporting.

# Security policy

Please report vulnerabilities privately, never in a public issue.

**Contact:** this repository's Security tab, "Report a vulnerability" (GitHub private
vulnerability reporting), or openhl@agentmail.to.

Include what you found, how to reproduce it, the OpenHL version (`openhl --version`), and whether
it affects the client, the server or a plugin. Do not include game files, and do not test against
servers you do not run.

## Scope

In scope:

- the server: network protocol, the auth endpoints, the persistence layer;
- the plugin sandbox: escaping the WebAssembly sandbox, reaching the network or the file system,
  reading secrets, or crashing or stalling the server from a plugin (docs/design/plugins.md §16);
- the client's handling of server data, including plugin UI;
- the voice relay: receiving or recording audio you should not be able to hear.

Out of scope:

- servers run by other people, and plugins they chose to install, except where they escape the
  sandbox;
- running with `--auth dev` on a public network (documented as unsafe);
- denial of service by flooding that needs more traffic than a normal player can send;
- problems in Hogwarts Legacy itself, or in the Unreal Engine files it ships.

## What to expect

- We aim to acknowledge reports within 7 days.
- We will tell you whether we accept the report, and keep you informed while we fix it.
- We ask you to keep the details private until a fixed release is available. We aim to publish a
  fix within 90 days of the report and will credit you if you wish.
- Only the latest release is supported with fixes.

Good-faith research that follows this policy will not be pursued by us.

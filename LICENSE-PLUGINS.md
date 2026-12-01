# Plugin licensing (additional permission under AGPL-3.0 section 7)

OpenHL's client, server and core are licensed under the GNU Affero General Public License,
version 3 or (at your option) any later version (`AGPL-3.0-or-later`, see `LICENSE`).

**Additional permission.** As copyright holders of OpenHL, we grant the following additional
permission under section 7 of the GNU AGPL version 3:

> Server plugins that interact with OpenHL only through the `openhl:plugin` WebAssembly interface
> (the WIT package in `crates/plugin-api`), and that run inside the server's WebAssembly sandbox, are
> separate and independent works. They are not derivative works of the OpenHL server. Their authors
> may license them under any terms they choose, including proprietary terms, and may distribute them
> separately or together with OpenHL. Loading such a plugin into an OpenHL server does not by itself
> subject the plugin to the AGPL.

This permission does **not** cover:

- modifications to the OpenHL server, client or core themselves;
- code copied from OpenHL into a plugin.

Both remain under the AGPL-3.0-or-later. If you run a modified server for players, AGPL section 13
asks you to offer them its source.

The interface and the plugin tooling are permissively licensed (`MIT OR Apache-2.0`), so building
a plugin never pulls AGPL code into it:

- `crates/plugin-api` (the WIT);
- `plugins/openhl-plugin-sdk` (the Rust SDK compiled into plugins);
- the plugin template and the `hello-world` example.

Contributions to OpenHL carry this same additional permission (see `CONTRIBUTING.md`, DCO
sign-off).

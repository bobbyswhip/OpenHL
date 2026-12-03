# Make your own server

**In short**

- The server is a separate download. It runs on a Windows PC with Hogwarts Legacy installed and needs no GPU.
- Change any setting in `server.toml` or live from the console, and add plugins and a content pack.
- Servers that use OpenHL accounts can be listed for everyone to find.

## Steps

1. Unzip `OpenHL-<version>-windows-x64-server.zip` and run `start-server.cmd`. To try it first, the launcher's **Host** starts a server on your own PC.
2. Open UDP and TCP port 5000 in the firewall and on the router, so others can reach it.
3. Set your rules in `server.toml` (below).
4. Put plugins in the `plugins` folder and grant them what they ask for in `server.toml`.
5. Add your server to the public list on the Play page.

## Your rules

```toml
[properties]
clock.scale = 1.0
chat.global = false
```

`/prop set <key> <value>` changes one live from the console. Every setting: [Server properties](../properties/README.md). New rules in code: [Writing plugins](../plugins/README.md).

Every detail: [Create a server](../release/README-SERVER.md) and [On the internet](../release/server-hosting.md).

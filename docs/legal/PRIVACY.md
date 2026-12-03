# Privacy Policy

Effective: 1 December 2026

OpenHL is a free, open-source game made by volunteers, "the OpenHL maintainers". This page says
what data the game, this website and the official realms handle, and who handles it.

## Who is responsible

- **The OpenHL maintainers:** this website, the official realm list, and the official realms (the
  servers at the top of the launcher's server list).
- **Community server hosts:** anyone can run an OpenHL server. Each host is responsible for the
  data on their server. The maintainers cannot see or control it; ask that server's host.
- **GitHub:** downloads, source code and issues are on GitHub, under GitHub's own privacy
  statement.

## No tracking

OpenHL has no telemetry, no analytics and no ads. Logs and crash files stay on your PC unless you
send them: OpenHL asks before it sends an error report (see Bug reports). This website sets no
cookies and stores nothing in your browser. A web host may keep ordinary access logs, such as IP addresses and pages requested.

## What leaves your PC

### Installing and updating

`OpenHL-Setup.exe` downloads OpenHL from GitHub Releases. GitHub sees your IP address and the
installer's version, as with any download. The launcher also reads the latest release's manifest
from GitHub Releases at most every 6 hours, to show **Update available**; that request carries
nothing about you. OpenHL only updates when you run the installer or press **Update**.

### The server list

- The launcher asks the official realm list, hosted with a cloud provider, which realms exist,
  and fetches the public list of community servers from the same service. Joining a sleeping
  realm asks it to wake that realm. These requests carry the realm's id and the game version,
  nothing about you, but like any internet request they reveal your IP address.
- The launcher asks each server in your list, and the servers of friends you added, for its name,
  player count and the names of players online. Those servers see your IP address. On a server's
  page it asks that server, with the sign-in you already have there, for your own characters on it.
- In the launcher, listing a server sends its address. A report sends the server, the reason and
  the details you write, and a proof from that server that you played there (whether you played and
  for how long), not your account name.
- When you confirm linking from the website, the launcher sends, for the servers you have signed in
  to, a play proof and your characters' names and stats there to the OpenHL service, which keeps
  them for 30 minutes to show them to you on the website.
- On this website, adding a server to the public server list sends its address. Reporting a server
  is possible only after linking shows you played there; it sends the server, the reason, the
  details you write and the link token. To limit abuse, the service keeps a salted hash of the
  sender's IP address for a short time, not the address itself.
- "Show my characters" on this website asks your launcher to send your characters to the OpenHL
  service, which keeps them for 30 minutes. The website keeps only a link token, in this browser
  tab's session storage, until you close the tab or press **Forget my characters**.
- To show each server's ping, the Play pages make your browser contact every listed server it
  shows. Those servers see your IP address, as when the launcher lists them.

### Your account

Your OpenHL account is held by the OpenHL service, which the maintainers run. When you create it
or sign in, the launcher sends your username and password to the service over an encrypted
connection (TLS, checked against certificate authorities). The service stores:

- your account id and username, and when the account was created;
- your password and recovery code as salted scrypt hashes, never the code or password itself;
- your email address, only if you add one and confirm it with the code sent to it;
- sign-in tokens, stored only as hashes.

Game servers never receive your password. To join one, the launcher asks the service for a join
ticket: a signed note with your account id, username, standing (whether the maintainers banned the
account, and the reason code) and your IP address, which works once, for one minute, on that one
server. The launcher sends it only to the server whose certificate it remembered. The server keeps
your account id and username with your characters there.

A server that uses its own accounts (one hosted from the launcher, or by a host who chose that)
stores your account name, your password and recovery code as salted argon2id hashes, sign-in tokens
as hashes, and when the account was created and last signed in. The launcher remembers that
server's certificate the first time and refuses to send your password if it changes.

OpenHL never asks for a real name, phone number or payment details; an email address is optional.

### Playing

The server receives and stores what the game needs: your characters (name, appearance, house),
where they are, inventory, gold, progress, quests, in-game letters and trades, and in-game records
such as house points, detentions and duel results. It keeps a record of item and gold changes to
protect the in-game economy. Other players see your character's name, appearance, position and
actions.

If a server has custom content and you choose to download it, the download comes only from that
server; nothing goes to OpenHL or anyone else. The server sees which of its files your PC asks for.

### Text chat

Chat goes to the server, which delivers it to the players it is for: those nearby, your house, a
whisper's recipient, or everyone. The server prints public chat lines (nearby, house and everyone)
with the sender's character name to its log. Whispers and study-group lines are logged only as
having been sent, without their text or recipient. Chat is not saved in the database.

### Voice chat

- Push-to-talk is the default: nothing is sent until you hold the key. You can switch to voice
  activation or turn voice chat off in Settings.
- While you are in a game with voice chat on, the game keeps your microphone open so push-to-talk
  starts at once. Audio is processed on your PC until you transmit.
- Your voice is compressed on your PC and relayed by the server to players near you. The server
  does not decode, record or store it, and nothing turns it into text.

### Server logs

The server prints a log to its console. It includes sign-ins, registrations and password changes
with the account name and IP address, public chat lines, joins and moderation actions. It never includes
passwords, tokens, join tickets or password hashes. The server writes no log file unless its host saves the
console output.

On the official realms, the log is kept on the realm's machine, rotated daily with at most 7 days
kept, and deleted when the realm shuts down.

### Moderation

Server moderators can kick, mute and ban accounts. A ban or mute records the account, the name,
the reason and the time, and is kept until it is lifted. Deleting an account removes its mutes; a
banned account keeps its name, its ban and the reports about it, locked, so the ban still holds.

## Plugins

Hosts can add plugins to their server. Plugins run in a sandbox with no network access and can only
write to their own data folder. They can see character names, the account name when you join,
positions, health, chat lines (whispers included), commands and gameplay events, and they can store
data about characters. They never see passwords, IP addresses or voice. The host chooses which
plugins run.

## What stays on your PC

Everything OpenHL writes goes to `%LOCALAPPDATA%\OpenHL`: settings, voice settings, your server and
friends lists, remembered server certificates, sign-in tokens that keep you signed in to OpenHL and
to servers (never your password; on Windows they are encrypted so only your Windows account can read
them), offline characters, the game-file cache, servers' custom content you downloaded (rebuilt by
OpenHL into its own formats, with a note of which servers sent it; **Clear downloaded content** in
Settings deletes it), logs (the newest 10) and crash files. None of it is uploaded, except an error report you agreed to
send or a report you send yourself (see Bug reports).

### Bug reports

`make-report.cmd` writes one text file that you choose whether to send. It contains your OpenHL
version, OS, CPU count, RAM, GPU, where Hogwarts Legacy is installed and its version, the cache
folders, your settings file, the newest crash files and the end of the newest logs. Your Windows
user folder is shortened to `~`. It does not include your password, sign-in token, saved characters
or certificate list. Account names, character names and server addresses in your settings and logs
are replaced with placeholders. Read the file before you send it. A report posted in a
public GitHub issue is public.

### Error reports

When OpenHL, its launcher or `OpenHL-Setup.exe` runs into a problem that is our bug (a crash, a
failed install or first-run setup, a launch that breaks, an internal error), it asks first: **Send**
or **Don't send**, with **Don't ask again** to remember the answer. Nothing is sent unless you choose
Send. Problems that are not bugs, such as no internet, a server that is offline, a wrong password or
a full disk, are never reported.

- **What is sent** to the OpenHL service: the OpenHL version and build, the Windows version, a
  one-line summary, the error with its technical details (for a crash, where in OpenHL it happened),
  your GPU's name and the last 200 lines of that session's log. These are scrubbed like the
  `make-report.cmd` file: your Windows user folder is shortened to `~`; account names, character
  names and server addresses are replaced with placeholders; no password, sign-in token, saved
  character or certificate list is included. It also carries a random id made once on your PC, so
  repeats of one problem from one PC are counted once; it is not made from your hardware or account.
- **How often:** the same problem is sent at most once a day (repeats are counted and sent with the
  next one), at most 5 reports an hour and 20 a day.
- **To turn it off or on:** Settings > Account > **Error reports**: Ask, Always send or Never. The
  choice, the random id and the counts are kept in `%LOCALAPPDATA%\OpenHL\error-reports.json`.
- **How long it is kept:** a problem's reports are deleted 90 days after it was last seen.

### Reports you send yourself

`openhl report <file>` (or dropping a file on `send-report.cmd`) sends a report you wrote to the
OpenHL service. It contains what you wrote, with your Windows user folder shortened to `~`, plus
the OpenHL version and build, the Windows version and the same random id as error reports. With
`--attach-log` it also contains the end of the newest log and your hardware summary
(`hardware.ron`), scrubbed like error reports. It is sent only when you run the command, whatever
the Error reports setting says, and kept like error reports.

## How long data is kept

- **Your OpenHL account:** until you delete it (Settings > Account in the launcher). Deleting it
  erases the account, its email address and every sign-in at once; its username stays reserved for 30
  days. Each server's data about you stays with that server.
- **Accounts on a server:** until the host deletes them. Deleting one deletes its sign-ins, characters,
  bank and the data about them; backups made before then keep it until they expire. For the official
  realms, ask us (see Your rights).
- **Characters:** until you delete them in the launcher. Item and gold records and trade records
  keep the amounts but no longer say who. Letters the character sent are deleted, except those
  not yet collected, which stay without its name or text.
- **In-game letters:** deleted 30 days after they are collected.
- **Sign-in tokens:** expire after 30 days without use (OpenHL) or after 30 days (a server), and are
  deleted after that. Join tickets last one minute.
- **Backups:** a server keeps 7 nightly backups by default. Backups of the official realms are kept
  for up to 30 days.
- **Server logs:** see Server logs.
- **Error reports:** 90 days after the problem was last seen.

## Security

- Sign-in to OpenHL uses TLS checked against certificate authorities; sign-in to a game server uses
  TLS with the certificate pinned on first use.
- Game servers get a join ticket, never your password. A ticket works once, for one minute, only on
  the server it names and only from your IP address.
- Passwords and recovery codes are hashed (scrypt by the OpenHL service, argon2id by servers with their
  own accounts). Tokens are stored as hashes.
- Sign-in requests are rate-limited per IP address, and failed sign-ins slow down.
- On account servers, game traffic is encrypted per connection.
- Plugins are sandboxed.
- The official realms' database is private and encrypted at rest.

No system is perfectly secure. Report security problems privately, as
[SECURITY.md](../../SECURITY.md) explains.

## Children

OpenHL is not made for children under 13, and we do not knowingly collect data from them. If you
think a child under 13 has an account on an official realm, tell us and we will delete it.

## Your rights

- Turn voice chat off, or play offline without an account.
- Delete your characters in the launcher.
- For an account on an official realm, you can ask for a copy of your data, a correction, or
  deletion. Email openhl@agentmail.to with the realm and account name. Never post your password or recovery code. We may ask you to show that
  the account is yours.
- For a community server, ask its host.

Depending on where you live, you may have further rights over your data, including the right to
complain to your data protection authority.

## Where data is processed

The official realm list and realms run with a cloud provider in the United States. GitHub may
process data in the United States and elsewhere. Community servers can be anywhere.

## Changes

We change this policy in the OpenHL repository, where every change is visible in its history, and
update the effective date.

## Contact

Email openhl@agentmail.to for privacy questions and requests. [GitHub issues](https://github.com/bobbyswhip/OpenHL/issues) are public.
Security problems: [SECURITY.md](../../SECURITY.md).

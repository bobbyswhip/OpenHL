OpenHL - player package
=======================

You need: Windows 10/11 x64, a DirectX 12 or Vulkan GPU, and Hogwarts Legacy
installed (Steam or Epic, any folder). Nothing else is installed or downloaded.

1. Unzip this folder anywhere (for example Documents\OpenHL). Keep the files together:
   openhl.exe needs the "assets" folder next to it, and paintings use "tools\binkhelper".
2. Double-click openhl.exe.
   - If Hogwarts Legacy is found automatically (Steam or Epic), the menu opens.
   - If not, pick your Hogwarts Legacy folder (the one with HogwartsLegacy.exe in it;
     a folder inside or above it works too). It is remembered.
3. The first launch prepares a cache from your game files (a few minutes; the
   progress bar shows it). Later launches start in seconds. If you close the game
   during preparation, the next launch just continues.

Chat and voice
- Text chat: press Enter, type, press Enter to send (Esc cancels). Players near you see it.
  A line starting with / is a command; Tab completes it.
  To talk to people anywhere on the server:
    /w <name> <message>   whisper to one player (/whisper and /msg work too; capitals
                          don't matter and the start of a name is enough)
    /r <message>          reply to the last player who whispered you
    /h <message>          talk to everyone in your house
    /g <message>          talk to everyone on the server (a server can close it)
- Voice chat uses your MICROPHONE. Hold V to talk (push-to-talk is the default, so nothing
  is sent until you press it). Your voice goes through the game server to players near you
  and only to them. It is not recorded and not turned into text.
- To change it or turn it off: press F1 (or Settings, then Voice Chat). Pick the
  microphone, change the key, use voice activation, or set Voice Chat to Off. Settings are
  saved in voice.ron in %LOCALAPPDATA%\OpenHL. Starting with --no-voicechat disables it.

Where things are kept: %LOCALAPPDATA%\OpenHL (settings, characters, cache, logs).
The cache stays small (textures stream from your install): about 3 GB after the
first launch (most of it music), about 8.5 GB in total after a long tour. It can be deleted at any time while
the game is closed; it is rebuilt from your install as needed.

Playing with friends on your own server
- Servers > Host starts a server on this PC. Give friends the address it shows (Copy);
  they type it into Servers > Join. For play over the internet, forward UDP and TCP 5000
  on your router to this PC. Stop (or quitting OpenHL) stops the server.

Problems?
- Run make-report.cmd. It writes one text file (version, PC specs, settings, the
  latest logs and crash details; no characters, passwords or keys) and opens its
  folder. Send us that file.
- Or write what happened in a text file and drop it on send-report.cmd
  (or run: openhl report <file>). It goes straight to the OpenHL team.
- Cache trouble (missing textures, a crash right after loading): close the game and
  run in this folder:   openhl prepare --repair
- "Certificate changed" in the server list (or at sign-in): the server's identity is not
  the one you trusted before, so OpenHL sends no password. Usually the host reset or moved
  the server; ask them. If you trust them, select it and press Forget certificate, check
  the fingerprint it shows with the host, and confirm. Remove server takes an entry off the
  list (add the address again to bring it back).
- Disconnected: the panel says why. Reconnect joins the same server again; Server list
  (or Esc) goes back to the menu.
- "Wrong version" in the server list: your client and that server are different
  OpenHL versions. Get the version the server's host uses.
- openhl --version prints your version.

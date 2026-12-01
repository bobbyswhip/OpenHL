@echo off
rem OpenHL server. Edit the options below; openhl-server.exe --help lists them all.
rem If Hogwarts Legacy isn't found automatically, uncomment and set:
rem set OPENHL_GAME_DIR=D:\SteamLibrary\steamapps\common\Hogwarts Legacy
"%~dp0openhl-server.exe" --bind 0.0.0.0 --port 5000
pause

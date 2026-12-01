#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# RC gate (docs/release/RELEASE.md "RC gate"): a dedicated server plus a headless --world client
# must have world collision on three scratch homes:
#   fresh    - an empty OPENHL_HOME (a first install);
#   upgraded - a hard-linked copy of a previous-format home (an OpenHL update);
#   fresh-again - a second run on the fresh home, now lazily filled by both processes: it must
#              NOT be quarantined (render-94: client + server key tables made a false positive);
#   dungeon  - on the fresh home: the client is sent into each of $GATE_DUNGEONS (default
#              "Cairn_Dungeon_2 Herbology_Forgotten_Dungeon"; Herbology's release ledge slid players
#              out of exit reach in RC4; Cairn
#              2/5/8/13 had players arriving outside or flung by a 20 km sky-sphere collider) with
#              `/dungeon send`; the server's pos samples over 60 s must stay on the floor and inside
#              (y within -10/+30 m and under 150 m from the first settled sample), the client must
#              log `dungeon-net: now in Some(Dungeon` and never "no ground";
#   broken   - the upgraded home plus a pre-broken rt_v<N>: current stamp, carried tiers, no mesh
#              keys (the RC2 failure). It must be quarantined (rt_v<N>.invalid-*) and rebuilt.
# Pass per case: the server's stats line shows colliders > 0, the client logs "local player placed"
# and never "no ground under the local player".
#
#   bash tools/release/rc-gate.sh <bundle dir with player/ and server/> <scratch dir> <old-format home>
#
# Writes only under <scratch dir>. The old-format home is copied with hard links (cp -al) and never
# modified: every cache writer replaces files by rename. Never point any argument at a real cache.
set -u
BUNDLE=$1; OUT=$2; OLD=$3
CLIENT="$BUNDLE/player/openhl.exe"; SERVER="$BUNDLE/server/openhl-server.exe"
case "$OUT" in *scratch*) ;; *) echo "refusing: $OUT is not a scratch folder"; exit 2 ;; esac
[ -e "$OUT" ] && { echo "refusing: $OUT exists (pick a new folder; nothing is overwritten)"; exit 2; }
mkdir -p "$OUT"
# The headless client needs a bot script: stand still on the spawn (the ground check is the point).
printf 'idle 30\nend\n' > "$OUT/stand.bot"
# (`return 0`: without it a match after the first wait returned the failed `[ -ge ]` test's 1.)
wait_for() { local n=0; until grep -q "$2" "$1" 2>/dev/null; do sleep 1; n=$((n+1)); [ $n -ge "$3" ] && return 1; done; return 0; }

run_case() {
  local name=$1 port=$2 H="$OUT/${3:-$1}"
  export OPENHL_HOME="$H" OPENHL_SETTINGS="$H/settings.ron" OPENHL_CHARACTERS_DIR="$H/chars" \
    OPENHL_KNOWN_SERVERS="$H/known_servers.json" OPENHL_FLOO_DISCOVERY="$H/floo.json" \
    OPENHL_COLLECT_PROGRESS="$H/collect.json" OPENHL_TEST_VOLUME=0.001
  # The server reads its commands from a fifo-like feeder: /quit once the client is done.
  ( wait_for "$H/client.done" . 900; sleep 2; echo "/quit" ) \
    | "$SERVER" --port "$port" --db "$H/gate.db" --enemies 0 --wildlife 0 --beasts 0 --crowd 0 --npcs 0 --stats 10 > "$H/server.log" 2>&1 &
  local srv=$!
  wait_for "$H/server.log" "listening\|stats:" 600 || true
  "$CLIENT" play --world --connect 127.0.0.1:"$port" --name "Gate$name" --bot "$OUT/stand.bot" --headless --exit-after 150 > "$H/client.log" 2>&1
  echo done > "$H/client.done"
  wait $srv
  rm_done() { mv "$H/client.done" "$H/client.done.$name"; }; rm_done
  for f in server client; do cp "$H/$f.log" "$H/$f.$name.log"; done
  local cols placed noground quarantined
  cols=$(grep -o "[0-9]* colliders |" "$H/server.log" | awk '{print $1}' | sort -n | tail -1)
  placed=$(grep -c "local player placed" "$H/client.log")
  noground=$(grep -c "no ground under the local player" "$H/client.log")
  quarantined=$(ls -d "$H"/cache/*/rt_v*.invalid-* 2>/dev/null | wc -l)
  local ok=PASS
  [ "${cols:-0}" -gt 0 ] && [ "$placed" -gt 0 ] && [ "$noground" -eq 0 ] || ok=FAIL
  [ "$name" = broken ] && ! grep -q "is unusable" "$H/server.log" "$H/client.log" && ok=FAIL
  [ "$name" != broken ] && grep -q "is unusable" "$H/server.log" "$H/client.log" && ok=FAIL
  echo "$name: $ok (server colliders max ${cols:-0}, placed $placed, no-ground $noground, quarantined dirs $quarantined)" | tee -a "$OUT/gate.txt"
}

run_dungeon() {
  local key=$1 port=$2 H="$OUT/fresh" name=dungeon
  export OPENHL_HOME="$H" OPENHL_SETTINGS="$H/settings.ron" OPENHL_CHARACTERS_DIR="$H/chars"     OPENHL_KNOWN_SERVERS="$H/known_servers.json" OPENHL_FLOO_DISCOVERY="$H/floo.json"     OPENHL_COLLECT_PROGRESS="$H/collect.json" OPENHL_TEST_VOLUME=0.001
  local SL="$H/server.dungeon-$key.log" CL="$H/client.dungeon-$key.log"
  ( wait_for "$SL" "Gatedungeon placed" 600 && { sleep 5; echo "/dungeon send Gatedungeon $key"; }
    sleep 70; echo "/dungeon"; wait_for "$H/client.dungeon-$key.done" . 400; sleep 2; echo "/quit" )     | "$SERVER" --port "$port" --db "$H/gate.db" --enemies 0 --wildlife 0 --beasts 0 --crowd 0 --npcs 0 --stats 5 > "$SL" 2>&1 &
  local srv=$!
  wait_for "$SL" "listening\|stats:" 600 || true
  "$CLIENT" play --world --connect 127.0.0.1:"$port" --name Gatedungeon --bot "$OUT/stand.bot" --headless --exit-after 220 > "$CL" 2>&1
  echo done > "$H/client.dungeon-$key.done"
  wait $srv
  # Settled samples: the "client Gatedungeon" pos lines from 10 s after the send.
  local verdict
  verdict=$(python - "$SL" <<'PY'
import re, sys
lines = open(sys.argv[1], encoding="utf-8", errors="replace").read().splitlines()
sent = next((i for i, l in enumerate(lines) if "sending Gatedungeon into" in l), None)
if sent is None:
    print("FAIL no '/dungeon send' confirmation"); sys.exit()
pos = [tuple(map(float, m.groups())) for l in lines[sent:] if "client Gatedungeon" in l
       for m in [re.search(r"pos \((-?[\d.]+), (-?[\d.]+), (-?[\d.]+)\)", l)] if m]
pos = pos[2:]  # skip ~10 s of arrival
if len(pos) < 6:
    print(f"FAIL only {len(pos)} settled pos samples"); sys.exit()
x0, y0, z0 = pos[0]
bad = [p for p in pos if p[1] < y0 - 10 or p[1] > y0 + 30 or ((p[0]-x0)**2 + (p[2]-z0)**2) ** 0.5 > 150]
lo, hi = min(p[1] for p in pos), max(p[1] for p in pos)
# A rescue is a fall, even when it put the player back: fall-guard / infirmary lines after the send.
rescues = sum(1 for l in lines[sent:] if "fall guard" in l or "infirmary resp" in l)
fail = bool(bad) or rescues > 0
print(("FAIL" if fail else "PASS") + f" {len(pos)} samples from ({x0:.1f}, {y0:.1f}, {z0:.1f}), y {lo:.1f}..{hi:.1f}, {len(bad)} outside, {rescues} fall rescues")
PY
)
  local inside noground ok
  inside=$(grep -c "dungeon-net: now in Some(Dungeon" "$CL")
  noground=$(grep -c "no ground under the local player" "$CL")
  ok=${verdict%% *}
  [ "$inside" -gt 0 ] && [ "$noground" -eq 0 ] || ok=FAIL
  echo "$name ($key): $ok (${verdict#* }; client in-dungeon $inside, no-ground $noground)" | tee -a "$OUT/gate.txt"
}

run_dungeons() {
  local p=54315 d
  for d in ${GATE_DUNGEONS:-${GATE_DUNGEON:-Cairn_Dungeon_2 Herbology_Forgotten_Dungeon}}; do
    run_dungeon "$d" "$p"; p=$((p+1))
  done
}

# GATE_ONLY=dungeon: just the dungeon case (on a fresh home it fills first), for harness checks.
if [ "${GATE_ONLY:-}" = dungeon ]; then
  mkdir -p "$OUT/fresh"; run_dungeons
  grep -q FAIL "$OUT/gate.txt" && { echo "RC GATE (dungeon only): FAIL"; exit 1; }
  echo "RC GATE (dungeon only): PASS"; exit 0
fi
# fresh
mkdir -p "$OUT/fresh"
run_case fresh 54311
run_case fresh-again 54314 fresh
run_dungeons
# upgraded: a hard-linked copy of the old-format home
mkdir -p "$OUT/upgraded"; cp -al "$OLD/cache" "$OUT/upgraded/cache"
run_case upgraded 54312
# broken: the old home plus an rt_v<N> with the current stamp, carried tiers and no keys
mkdir -p "$OUT/broken"; cp -al "$OLD/cache" "$OUT/broken/cache"
fmt=$("$CLIENT" --version | sed -n 's/.*cache format \([0-9]*\).*/\1/p')
fmt=${fmt:-14}
for b in "$OUT/broken/cache"/*/; do
  [ -d "$b/rt/world/regions" ] || continue
  mkdir -p "$b/rt_v$fmt/world"
  cp -al "$b/rt/world/regions" "$b/rt_v$fmt/world/regions"
  echo "$fmt" > "$b/rt_v$fmt/rt_format.txt"
done
run_case broken 54313
grep -q FAIL "$OUT/gate.txt" && { echo "RC GATE: FAIL"; exit 1; }
echo "RC GATE: PASS"

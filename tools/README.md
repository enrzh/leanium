# Tools

| Directory | What | Language | Status |
|---|---|---|---|
| `corpus/` | real pages, Leanium against Chrome | Python 3 | **authoritative** |
| `bench/` | time and memory against Chrome, scaling | Python 3 | **authoritative** |
| `ltools/` | both of the above as one program, `leanium-tools` | Blood 0.0.19 | candidate, to be compared |

`corpus/README.md` and `bench/README.md` describe the options and every number; they hold for
`leanium-tools` too. The two read and write the same files, so either can report on a run of the other.

## Commands

| Python | Blood |
|---|---|
| `python3 tools/corpus/corpus.py run …` | `leanium-tools corpus run …` |
| `python3 tools/corpus/corpus.py report DIR`, `list` | `leanium-tools corpus report DIR`, `list` |
| `python3 tools/bench/bench.py run …` | `leanium-tools bench run …` |
| `python3 tools/bench/bench.py sheet DIR`, `compare A B`, `serve DIR` | `leanium-tools bench sheet DIR`, `compare A B`, `serve DIR` |
| – | `leanium-tools bench report DIR` (rewrites the reports of a `results.json`) |
| `python3 tools/bench/bench.py snapshot`, `record`, `gen`, `js` | stays in Python |

`run` calls the Python tool by itself when a snapshot is missing. It looks for `tools/` above the
current directory and above the program.

## Build

    cd tools/ltools
    export BLOOD_HOME=/Volumes/Predator/Developer/blood PATH="$BLOOD_HOME/bin:$PATH"
    # Blood 0.0.19 puts its object cache below $HOME whatever BLOOD_CACHE_DIR says
    HOME=/Volumes/Predator/Caches/blood-home blood build -o leanium-tools
    HOME=/Volumes/Predator/Caches/blood-home blood test

`ltools/NOTES.md` says what was learnt about Blood.

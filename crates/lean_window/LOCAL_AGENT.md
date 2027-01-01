# Isolated local controls for leanium-window

Run `leanium-window --local-agent` alone with private stdin/stdout pipes.
The regular window opens without requesting activation. It ignores manual input,
uses ephemeral storage and provides no connection to an existing browser.
There is no listener. The test driver's `follow`, scripting, stand-ins and
offscreen modes stay in the separate driver. The existing default page model
applies. Cross-process agent actions remain unsupported.

Send a single JSON object per line (512 bytes including LF), then read one
reply. EOF, an incomplete line or an oversized line ends the session.
Only send invented data. The alphabet filter cannot tell a real name from a
made-up word. No field contents are returned.

* `{"op":"navigate","keys":["mark","animal","protected"]}` builds a new
  scriptless document in the current tab. `open` uses the same keys in a new
  foreground tab (six tabs maximum). Supply a nonempty ordered subset without
  duplicates. Plain text fields are `colour`, `animal`, `shape`. Checkboxes
  are `flag`, `mark`. `button` is inert. `locked` (disabled), `protected`
  (password) and `contact` (email) are always blocked. No markup, URLs,
  file paths, scripts or additional keys are accepted.
* `{"op":"snapshot"}` reports `tab` (zero based), `tabs`, scroll offset `y`
  and `controls`. It waits up to two seconds for a page that is not ready,
  then says `error: wait`: ask again. Select exactly one unblocked
  control by `key`. Copy its current `ref` into `target`. Never infer a slot.
* `{"op":"focus","target":"<ref>"}`, `{"op":"press","target":"<ref>"}`
  and `{"op":"fill","target":"<ref>","text":"Blue Fox"}` consume a snapshot
  on acceptance. Fill replaces the text with 1–32 ASCII letters and spaces,
  including at least one letter. A successful reply means accepted.
  Read fresh snapshots until `focused`, `checked` or `filled` reflects the
  expected effect. Do not retry a press on a missing response.
* `{"op":"scroll","y":320}` sets the vertical CSS offset (0–2400).
  `{"op":"switch","tab":0}` selects a tab. `{"op":"close"}` closes the
  current tab if another remains. Read again after changes. Tab round trips,
  document or tree replacements and new snapshots invalidate references.
* `{"op":"end"}` acknowledges and closes the session. Rejected requests
  return `{"ok":false,"error":"<word>"}` without echoing input.
* `{"op":"help"}` lists the version of this protocol, all operations, keys
  and limits.

| `error` | Meaning | What to do |
|---|---|---|
| `invalid` | no such operation, field or value | correct the request |
| `refused` | stale reference, blocked control or text that is not allowed | take a new snapshot, then decide |
| `limit` | six tabs are open | close one |
| `wait` | the page is not ready | ask for the snapshot again |
| `unavailable` | the tab does not show its sample page | `navigate` again |

`refused` after five seconds without an answer of the page may also follow an
action that took effect. Look at a snapshot before repeating it.

## Skills

`about:settings`, "Agent Use", imports skills: a `SKILL.md` that begins with
`name` and `description` between two lines `---`, or the folder with one. The
browser keeps the text files of it in the profile, off until the user turns
them on. It never runs them and leaves out programs and links. This channel
does not read them: the user copies these instructions together with the
skills that are on, and gives them to the agent.

## Local verification

Run these commands from the repository root in a graphical session with
Python 3 and the offline build dependencies already available. If Cargo
uses a custom target directory, set `CARGO_TARGET_DIR` to match it.

```sh
cargo test --locked --offline -p lean_window --lib --bin leanium-driver --bin leanium-window -- --test-threads=1
cargo build --locked --offline -p lean_window -p lean_decode -p lean_gpu -p lean_call --bins
target_dir="${CARGO_TARGET_DIR:-target}"
TMPDIR="${TMPDIR:-$target_dir}" python3 -B crates/lean_window/tests/local_agent.py "$target_dir/debug/leanium-window"
```

The Python client creates a temporary home, starts its own regular binary,
shuffles controls, observes state changes, checks rejections and waits for
a clean exit. The demonstration uses no external page or persistent profile.

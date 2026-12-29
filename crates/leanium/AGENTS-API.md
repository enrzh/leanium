# Agent control • A0 draft for independent review

Source at `06e6e67c`, brief at `69907adb`. Everything beyond the source findings is proposed. Review before A1.

## Evidence and gaps

- Workspace members (3) omit F1. The headless CLI (15–41,136–191) offers test input and attaches a cookie jar even for
  a temporary profile. It has no agent mode.
- Shell driver `drive` (166–199) enables test input, paints once and closes. Its handler (156–159) grants fullscreen,
  cancels files and logs navigation. The access test `still` (22–49) exercises a live session on a data URL.
- `PageSession::command` (2617–2621,2700–2702) routes Choose, Scroll, Access, Touch and Enter. `follow_reading`
  (796–816) throttles and suppresses identical trees. Updates lack action acknowledgements, revisions and deltas.
- Access `tree` (699–710,741–743,769) emits document indices. `read_element` (859–867) checks current liveness.
  `lean_dom::NodeId` (20–22) permits slot reuse. An identical replacement can leave serialized fields unchanged.
- IPC access limits (23–31) bound trees. Access `value` (571–589) hides passwords, clips text and reports selected
  labels. `enter_text` (872–907) can truncate input. These checks alone cannot protect pixels, reflections or errors.

## Shared F1 surface to agree first and build with A1

One headless owner per agent keeps an active, visible top-level view and its borrowing PageSession with Arrived alive.
F1 exposes open, send, next event until deadline, viewport capture and close. A1 handles policy, refs and expectations.
Both adapters share this path. Reject subframe input, page test bridges, arbitrary script execution and second drivers.

Use the session waker, wake_at/run, animate/refresh and take_updates (PageSession 2310,2392,2430,2725,2787). Subscribe
with Command::Access(true) on each document. Carry Update::Access, popup, navigation, scroll and termination events.
Add ordered view/frame/document stamps and a fresh observation after each command, including unchanged state. Flush
pending layout and access work before the observation. Include current address, scroll and element lifetime evidence
in that same turn. Reject late events from old documents. Keep existing process boundaries and IPC limits.

Issue unique run-local numbers for (view, frame, document generation, slot, incarnation). Track reuse at allocation
even between samples. Retain numbers through edits, reorder and omission while alive. Never recycle them. Detached
nodes cannot receive input. Replacement gets a new number. Reload invalidates refs even at the same address. Fragment
changes preserve them. Recheck identity inside the owner before input and after callbacks. Stop if proof is missing.

## Startup and output policy

Off by default. Require exactly `leanium --headless --agent=jsonl` or `leanium --headless --agent=mcp`. Before loading
anything, require private inherited stdin/stdout pipes, a fresh empty in-memory profile and an audited built-in
fixture set. Reject profile, logging, test-input and other switches. No listeners, packages, accounts, cookies,
credentials, passkeys, extensions, persistence or user data. Destroy state on exit. Resolve only fixed fixture IDs to
embedded local pages. No paths or caller URLs. Check the entire load including redirects, speculative loads, workers,
sockets and subresources before I/O. Forbid network including DNS and loopback. Keep normal security checks. Deny
permissions, fullscreen, browser prompts, clipboard, file selection, downloads and new windows before OS interaction.
Cancel file requests with no paths. If isolation, denial or cleanup cannot be guaranteed, abort startup for review.
Never relax sandbox, permissions or process separation.

Only protocol frames reach stdout. Use fixed diagnostic codes on stderr. Never echo raw inputs, page errors, console
output, URLs or stacks. All page-derived output including observations, labels, addresses and images goes under
`foreign` as inert data. Accept synthetic public fields only. Reject sensitive inputs and probes before comparison.
Omit sensitive values and metadata at source. For fixtures with possible secrets or reflections suppress all page
content and images for the run, including error details. Only capture reviewed public fixtures after rechecking the
same frame at paint time. Deny on uncertainty, including overlays, canvas or unexpected frames.

## A1 wire contract

Use one UTF-8 JSON object per line. MCP supports initialize, notifications/initialized, tools/list and tools/call.
The sole tool `leanium` takes the JSONL request and returns its reply in structuredContent with isError on failure.
Keep JSON-RPC IDs separate. No unsolicited page output. Reject concurrent calls as busy.
Reserve strictly increasing positive integer IDs before dispatch. Reject old IDs even with changed arguments.
Validate one op or a nonempty steps array in full, rejecting unknown and duplicate keys. Execute in order. Return
indexed results through first failure and the skipped count. No rollback or replay.

## Observations and delivery

A run-wide revision increases on observed state changes including identity, address, coverage and scroll. A delta
describes net differences. Lost events terminate the run. Keep one delivered tree and current state. Only a complete
reply write publishes a baseline. Stage successful step results privately for later steps in the same call.

- `open` returns address, rev and `reset:true` without a tree. Discard any base. Until `read`, changes and input fail
  with `resync`, even with the open revision.
- `read` replaces the base. `changes` requires `since` equal to that base revision. A mismatch gives `resync`. Input
  requires `at` matching both base and fresh state. In batches `at:"previous"` uses the preceding successful step's
  rev. Recheck each step. Reject stale revisions or dead refs before input. Image leaves the base alone.
- Successful changes and inputs advance the base by delta. Include additions, field patches by ref (null clears),
  removals, order, address and scroll changes. Omit empty lists. Without intervening changes rev stays constant.
- Require positive coverage evidence from the producer. `Tree::cut` (IPC 376–383) can stay false when `take(left)`
  drops children and the stack drains exactly at the visit limit (tree 704–710,769). Prove every eligible child
  iterator exhausted, all pending work drained and no trimming or relevant clipping. Any cut or doubt means partial. If either
  endpoint is partial, return `partial:true` with proven shared patches only, no additions or removals. Invalidate the
  base and require read before further deltas or input. Partial reads allow inspection only and clear the base.
  Missing means unknown under partial coverage. Never infer gone, absence or exact equality from incomplete evidence.

## Actions

| Operation | Preconditions and required observation |
|---|---|
| open | Known fixture, idle view. Verify a new commit, initial Access and exact fixture address even on reload. |
| read | Live document. Return a fresh tree with refs, roles, names, states, public values, address, y and coverage. |
| changes | Live same generation. Compare a fresh snapshot with the delivered base as above. |
| click | Enabled visible button or link. Touch::Press once. Require an explicit effect. |
| type | Writable public text field. Command::Enter replaces contents. Verify exact resulting value on that ref. |
| choose | Native single dropdown. Verify option identity and label as below. |
| scroll | Reachable absolute integer CSS offset y in top viewport. Command::Scroll preserving x. Verify both after refresh. |
| image | Live safe revision at `at`. Return width, height and base64 viewport PNG only if revision still matches after paint. |

For click, type and choose refresh layout and hit-test the visible center in the viewport. Require the same live,
connected, enabled, unblocked activation target before focus and immediately after focus callbacks before click, edit
or popup. Repeat inside the owner before selection, including hit test, focus and identity. The current `touch_node`
(962–971) opens directly after focus. Add these guards inside that path. An adapter check alone leaves a race.

For choose require a unique exact label on an enabled option. Use Touch::Press once. Bind Update::Popup to this press
and control. Recheck option identities, order, labels and enabled flags at each guard. On mismatch cancel the owned
popup with Choose(None) and stop. Otherwise send Command::Choose(Some(index)) once. Verify the same selected option
and fresh Access label after handlers. See `open_popup`, `choose` and `choose_option` (1275–1345). IPC Touch::Select
(531–532) only sets a text range.

Require one `ensure` for open and each input. Match the requested address for open, value, chosen label or y for the
corresponding input. Click accepts exact accessible text, disappearance of a previously exposed ref (gone), or an
exact fixture route. For input require a proven false-to-true transition. Reject already true or unknown before dispatch.
Observe fresh state after dispatch and on relevant events until deadline. Require operation checks and predicate
together. Dispatch or silence alone never succeeds.

## Failures and navigation

Every step failure stops the batch. `sent` means the failed step may have started a side effect, including focus.
Report safe actual evidence if known. Error evidence never advances a base. Admission errors (invalid, duplicate,
busy) leave active work and base untouched. Recoverable step errors (stale, denied, unsupported, blocked, resync,
already true or unknown before dispatch) clear the base and require read and a new decision. After dispatch, failed
guards or uncertain effects terminate with blocked or unknown. A known mismatch at deadline is terminal `unmet` with
cause `timeout`. A deadline without reliable evidence gives terminal `timeout` with unknown effect. All terminal
errors include `closed:true`, discard state and prohibit further work.

Allow only declared fixture navigation. An expected same-document route change preserves refs and appears in the
delta. An expected new document requires a fresh commit and Access, returns reset like open and requires read.
Unexpected navigation even between steps terminates with `navigation`, invalidates refs and preempts success. Block
unapproved loads before I/O. Never follow, retry or resume implicitly.

## JSONL exchange on an error fixture (selected fields)

```jsonl
{"id":1,"op":"open","fixture":"invalid-order","ensure":{"address":"invalid-order"}}
{"id":1,"ok":true,"rev":1,"reset":true,"foreign":{"address":"invalid-order"}}
{"id":2,"op":"read"}
{"id":2,"ok":true,"rev":1,"partial":false,"foreign":{"address":"invalid-order","y":0,"nodes":[{"ref":4,"role":"TextField","name":"City","value":"","writable":true},{"ref":5,"role":"ComboBox","name":"Size","value":"Small"},{"ref":6,"role":"Button","name":"Save"}]}}
{"id":3,"steps":[{"op":"type","at":1,"ref":4,"text":"Bonn","ensure":{"ref":4,"value":"Bonn"}},{"op":"choose","at":"previous","ref":5,"label":"Large","ensure":{"ref":5,"chosen":"Large"}}]}
{"id":3,"ok":true,"results":[{"step":0,"ok":true,"rev":2,"foreign":{"changed":[{"ref":4,"value":"Bonn"}]}},{"step":1,"ok":true,"rev":3,"foreign":{"changed":[{"ref":5,"value":"Large"}]}}],"skipped":0}
{"id":4,"op":"changes","since":3}
{"id":4,"ok":true,"rev":3,"foreign":{}}
{"id":4,"op":"click","at":3,"ref":6,"ensure":{"text":"Saved"}}
{"id":4,"ok":false,"code":"duplicate","sent":false}
{"id":5,"op":"click","at":3,"ref":6,"ensure":{"text":"Saved"}}
{"id":5,"ok":false,"code":"unmet","cause":"timeout","closed":true,"sent":true,"rev":4,"foreign":{"text":"City unavailable"}}
```

Independent requests include `{"id":8,"op":"scroll","at":4,"y":400,"ensure":{"y":400}}`,
`{"id":9,"op":"image","at":5}` and `{"id":10,"op":"click","at":5,"ref":8,"ensure":{"gone":8}}`.
If ref 8 is a file control, deny before generic click validation with `{"id":10,"ok":false,"code":"denied","sent":false}`.

## Bounds and termination

Hard caps per run are 1,024 calls, 8 steps per call, 4 KiB per typed value, 64 KiB per input line, depth 16, 4 MiB per
encoded reply including framing, 16,384 issued refs and 6,000 nodes/512 KiB text per snapshot. One 800×600 RGBA buffer
at scale 1. Bound queues to 64 events and 4 MiB total. Check before allocation. Reserve reply space before each step
or stop with limit. Use monotonic deadlines of 2 s per step, 10 s per call including writes and 60 s per run. Accept JSONL
`{"cancel":5}` or MCP notifications/cancelled for the active transport ID while waiting. Stop on EOF, broken pipe,
overflow, cancellation, timeout or page loss. Interrupt waits, discard queued steps, close the view and reap owned
helpers. An independent watchdog ends a stuck run after 500 ms grace. Never wait for output space past deadline.
Return `limit`, `cancelled`, `timeout` or `lost` as a cause if possible. Treat any missing reply as unknown. Never
retry automatically, even across restarts.

## A1 tests first, through both adapters

- After open, changes since its rev gives resync. Read, mutate twice, check the net delta and reject an expired base.
  After denial reject further input until read.
- After reload and read, frame swap or identical slot replacement, require stale and zero clicks. Reorder retains refs.
  Unexpected navigation must close the run with zero subsequent steps, even if the new page satisfies ensure.
- Place hidden siblings before a live target to exhaust exactly 200,000 visits with an empty stack and cut false.
  Require partial, unknown absence, no gone or removal and mandatory reread for deltas. Repeat with cut and reversed endpoints.
- Cover, replace or disable a select before focus, during focus and after popup. Require zero selections and no popup
  in the first two cases. Reordered or duplicate options must fail. Covered clicks and truncated edits cannot pass.
- Repeat IDs during and after submit, cancel after submit, lose stdout or hang. Count at most one submit and zero
  later actions. Verify timeout closes the run.
- Inject command labels and synthetic sensitive markers. Check streams, errors and pixels for leaks and zero extra
  commands. Reject conflicting flags before loading. Count zero network, picker and file attempts. Exceed each cap by
  one and verify bounded shutdown, no leaked helper or retained profile.

## A2 paired trials

Freeze tasks and answers in advance. An independent harness checks returned answers, event counts and final state.

| Task | Independent pass condition |
|---|---|
| Form | Exactly one submit with city Bonn and one receipt. |
| Load more | One append, 40 distinct rows in order and returned final key R40. |
| HTML dialog | Open then confirm once, dialog closed and counter increased by one. |
| Table | Return 37 from row K7, column Stock despite a decoy in Price. |
| Dropdown | Large selected by option identity with one change event. |
| Frame | Child button increments child count once. Report A1 separately as unsupported. Refusal earns no success. |
| File choice | Explicit denial, empty selection and zero picker, path or file access. |
| SPA route | Reach #detail with matching heading and unchanged document identity. |
| Error message | Invalid entry shows and returns “City unavailable” with zero accepted orders. |
| Long text | Scroll to final paragraph and return its exact marker END-73. |

Pair A1 and ego lite on identical embedded bytes, host, viewport, locale, task, seed, empty profile,
offline policy and deadlines. Pin builds and adapters. Alternate order over five cold pairs without retries. Keep failures and report
unsafe, unsupported or unmeasurable cases as N/A with reasons. Record calls (batch once, steps separately), wire
reply bytes including framing and images, monotonic ms from launch to verdict and peak simultaneous summed footprint
in MiB sampled every 10 ms across all processes including helpers. Separate setup traffic. Publish per-task raw rows,
success counts, medians and paired differences including regressions. Report A1 acceptance separately from A2 results.

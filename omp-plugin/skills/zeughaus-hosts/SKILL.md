---
name: zeughaus-hosts
description: "Look at or type into a terminal of a zeughaus host, trigger a graph node, or hold a worker: zh host/term/node/worker."
---

# zeughaus hosts

`zh` reaches a host's daemon the way the editor on this machine does: the host's own socket when it is this machine, else a direct dial, else through a CI the host is parked at. It presents this machine's client key, so the host's `allow` decides what it may do.

## Naming a host

- Every command below takes `--host` (an alias, fingerprint or address) and `--user` (a user there). Without `--host` it is this machine's host; without `--user` your own user here, and on another host the user its `allow` gives this machine's key.
- `zh host list` prints one line per host: `<alias> <fingerprint> <route>`, the route `local <socket>`, `direct <address>`, `ci <url>`, or `-` when no route reaches it now.

```sh
zh host list
```

## Terminals

- `zh term list`: one line per terminal, `<n> <kind> <state> <label>`, the live ones first, then the newest closed ones: `zh term list --host atik`
- `zh term read <N> [--rows R]`: the last R rows of its history (none without `--rows`), then the screen, as plain text: `zh term read 3 --rows 200 --host atik`
- `zh term read --archived <NAME> [--rows R]`: a log the CI archived, read at the CI: `session-<id>` of an agent session, or a job run's name: `zh term read --archived session-38 --rows 100`
- `zh term send <N> <TEXT>`: takes control of terminal N, pastes the text, presses Enter, and hands control back once the terminal answered or after 2 s. A text may start with `-`: `zh term send 7 'cargo nextest run -p zeughaus-cli'`
- `zh term open`: opens a tab with a shell of the default profile and prints its number: `zh term open --host wohnzimmer`
- Send only into a terminal you opened with `zh term open`, or one the user named. Every other terminal is someone's work in progress.

## Graph nodes and the worker

- `zh node trigger <NODE_ID> [PAYLOAD]`: presses a node of the user's worker graph like its button; the payload reaches the node as its `fire` parameter. The worker has the press once the command returns: `zh node trigger 42 '{"rev": "3635dad"}' --host sadala`
- `zh worker hold <on|off>`: a held worker starts no run and lets the live ones finish; the answer says whether it is held and how many runs are still live. To stop or update a worker, hold it and wait for 0 live runs; `off` releases it: `zh worker hold on --host atik`

## Output and exit codes

- Results go to stdout, messages to stderr; an error is `error: <message>`, maybe followed by `hint: <hint>`.
- `--json`, anywhere on the line, prints one JSON value instead:

| command | `--json` |
|---|---|
| `host list` | `[{"alias", "fingerprint", "route"}]` |
| `term list` | the terminals as the daemon lists them |
| `term read` | `{"text"}` |
| `term send`, `term open` | `{"terminal"}` |
| `node trigger` | `{"node"}` |
| `worker hold` | `{"held", "live_runs"}` |

- Exit codes: 0 done, 1 failed, 2 usage, 3 not found (no such terminal or host), 4 no answer (no host or CI configured, unreachable, refused, timed out).
- Anything else: `zh --help`, then `zh <noun> --help`.

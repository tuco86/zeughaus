---
name: zeughaus-secrets
description: "Use a secret (token, key, password) in a zeughaus terminal or omp session without printing it: zh secret list/exec/get/set, ${secret:NAME}."
---

# zeughaus secrets

## What a terminal has

A zeughaus terminal starts with no secret value in its environment. It gets an OpenBao token that reads its own documents and nothing else, kept in a file only your user can read (`$ZEUGHAUS_BAO_TOKEN_FILE`); `ZEUGHAUS_SECRET_DOCUMENTS` lists the documents, the first one that holds a name winning.

| terminal | documents |
|---|---|
| a pane's shell | `zeughaus/shell` |
| a project's work shell | `zeughaus/<origin>/shell`, then `zeughaus/shell` |
| an agent session (plan session, master) | `zeughaus/<origin>/omp`, then `zeughaus/omp` |

`<origin>` is `host/owner/repo`, e.g. `git.doodleshnookie.net/tuco86/zeughaus`. The token lives 7 days at most and is revoked when the terminal's program ends. Outside a zeughaus terminal, `zh secret` reads the documents of a work shell of the checkout at the working directory (else a pane's) as your user.

## The one rule

A value never reaches stdout of a command whose output you read: everything printed lands in the session's transcript, and a value that was seen has to be rotated. If one was printed anyway, tell the user which name, so they can rotate it.

## Using a secret

- `zh secret list`: the names and the document each comes from, never values.
- `zh secret exec NAME[=VAR]... -- <command>` (preferred): runs the command with each value in its environment, as `NAME`, or as `VAR` with `NAME=VAR`: `zh secret exec FORGEJO_NPM_TOKEN=NPM_TOKEN -- npm publish`
- `${secret:NAME}` in a bash command: the plugin reads the value when the command runs, so it never appears in the command text: `curl -H "Authorization: token ${secret:FORGEJO_READ_TOKEN}" https://git.doodleshnookie.net/api/v1/user`
- `"$(zh secret get NAME)"` inside the command that needs it: `cargo publish --token "$(zh secret get CARGO_REGISTRY_TOKEN)"`
- `zh secret exec --all -- <command>`: every name in the environment, for a tool that expects them the way terminals used to have them.
- The owner's omp secrets: `${secret:hannes/omp/<doc...>/<FIELD>}` in a bash command, resolved through `get-secret`.

## Storing a secret

```sh
read -rs v && printf %s "$v" | zh secret set NAME [--document D]; unset v
zh secret delete NAME [--document D]
```

The value comes from stdin, never an argument; one trailing line end is stripped. A multi-line value (a key file) is stored as `base64 -w0` of it and decoded where it is used. `--document` is one of the terminal's documents, the first by default. Writes act as your user (the AppRole files `get-secret` uses), not with the terminal's token, which only reads.

## What the plugin refuses

A bash command that would print a value is refused before it runs: `zh secret get` whose output is not captured by a `$(...)`, `get-secret <path>` (its `--fields` and `--list` are fine), `bao kv get`, `bao read`, `bao token lookup`, and anything that reads the token file or `~/.config/openbao/`. Never work around it: use the patterns above.

## Exit codes

- 3: the name is in none of the terminal's documents (`zh secret list` shows which there are).
- 4: no token or no answer; the message says why. A terminal whose token is gone (revoked, older than 7 days, or OpenBao was unreachable when it opened) needs a new terminal.
- 2: a usage error, e.g. a value piped from a terminal, a multi-line value, or a document that is not the terminal's.

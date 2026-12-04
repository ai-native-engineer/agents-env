---
name: agents-env
description: >-
  Use and manage secrets/env vars through the `agents-env` CLI WITHOUT ever
  putting the value into your own context. Use when you need to pass an API
  key, token, or secret to a command (curl, an SDK CLI, a test runner), build a
  project .env / .env.local from stored secrets, or find which env keys exist —
  without printing the value. Core verbs: run (inject into a child + mask its
  output + {{KEY}} argv substitution), copy (global store → local file,
  value never passes through you), get / ls (discovery; values hidden in agent
  mode), and generate (append a new random global key without seeing its value).
  Existing global credentials are never changed by agent commands.
metadata:
  requires:
    - tool: agents-env
      check: agents-env --version
      install: cargo install agents-env
---

# agents-env

`agents-env` lets you USE a secret without SEEING its value. The value flows
into the child process you launch; your transcript only ever holds key names and
`{{KEY}}` placeholders. Full flags: `agents-env --help`.

## Setup (run once, if `agents-env: command not found`)

Install the CLI for macOS, Linux, or WSL (Rust 1.88+), then inspect settings:

```
cargo install agents-env
# fallback if not on crates.io yet:
cargo install --git https://github.com/ai-native-engineer/agents-env

agents-env config show
agents-env config path
```

Use the effective path from `config show`; respect existing settings and XDG
resolution. A human can choose an existing store with `config set global_store`
or register externally issued credentials through `edit`. Use `generate` for
new random keys owned by your own services. Config changes are refused in agent
mode because redirecting the global store changes the write-protection boundary.
Never remove agent markers to get around this check. Then use `agents-env doctor`
to check setup and the harness deny rules. This works the same for Grok,
Codex, OpenCode, Claude Code, and AGY — only the optional plugin (`claude plugin install
agents-env@agents-env`) is Claude-specific.

## Assistant support

Agent mode is automatic from verified runtime markers and nearby Unix parent CLI names:

| Assistant | Decision |
|---|---|
| xAI Grok CLI | Auto-detect from the `grok` parent CLI. |
| Claude Code | Auto-detect from Claude markers or the `claude` parent CLI. |
| OpenAI Codex CLI | Auto-detect from `CODEX_SANDBOX` or the `codex` parent CLI, including sandbox bypass. |
| OpenCode | Auto-detect from `OPENCODE` or the `opencode` parent CLI. |
| Google Antigravity CLI | Auto-detect from `ANTIGRAVITY_CONVERSATION_ID` or the `agy` parent CLI. |
| Google Gemini CLI | Opt in with `AGENTS_ENV_AGENT_MODE=1` or a user-owned `markers=` entry. |
| Cursor CLI | Opt in; no stable child-command marker is documented. |
| GitHub Copilot CLI | Opt in; no stable child-command marker is documented. |
| Kiro CLI / Amazon Q CLI successor | Opt in; Amazon Q CLI has become Kiro CLI, and no stable marker is documented. |
| Aider | Opt in; no stable child-command marker is documented. |
| Qwen Code | Opt in; no stable child-command marker is documented. |
| Cline CLI | Opt in; no stable child-command marker is documented. |
| Windsurf/Devin | Opt in by setting the env var in the IDE/cloud-agent shell. |

For any opt-in assistant, launch the agent from a shell with:

```
export AGENTS_ENV_AGENT_MODE=1
```

Or wrap a single CLI launch:

```
AGENTS_ENV_AGENT_MODE=1 cursor-agent
AGENTS_ENV_AGENT_MODE=1 qwen
AGENTS_ENV_AGENT_MODE=1 copilot
AGENTS_ENV_AGENT_MODE=1 gemini
AGENTS_ENV_AGENT_MODE=1 kiro
AGENTS_ENV_AGENT_MODE=1 aider
AGENTS_ENV_AGENT_MODE=1 cline
```

If the harness sets its own stable marker, a human can configure it:

```
agents-env config set markers MY_AGENT_MODE
MY_AGENT_MODE=1 agents-env get TAVILY
```

## Mental model: `get` is discovery, `run` is use

The wrong instinct is `mytool --key "$(agents-env get KEY)"`. That is broken on
purpose — command substitution routes the value through the shell line into your
context, so `get` returns only metadata in agent mode (key name + length), never
the value. To actually use a secret, let `run` carry it into the child instead.
`get --value` (humans only) prints just a value for shell wrappers; it is refused
in agent mode, so never reach for it. Likewise `run --idle-flush` (a human-only
relaxation of masking for terminal programs) is refused for agents; `run --pty`
is allowed and keeps masking strict.

Masking only rewrites the **output** stream (child → you); it never touches the
**input** the program receives. So the program gets the real value and works
normally; you just can't see it echoed back.

## Core workflows

Discover keys (values stay hidden):
```
agents-env ls tavily            # key names + account tags only
agents-env get gemini           # same, with [set, N chars] metadata
agents-env get GEMINI_API_KEY@work   # one entry when a key has several accounts
```

Pass a secret to a command — two shapes:
```
# program takes it as a CLI flag → {{KEY}} placeholder (resolved at exec)
agents-env run TAVILY_API_KEY@work -- curl -H "Authorization: Bearer {{TAVILY_API_KEY}}" https://api/...

# program reads it from the environment → just inject, no placeholder
agents-env run OPENAI_API_KEY -- some-cli chat
```

Build a project env file from the global store (value never passes through you):
```
agents-env copy GEMINI_API_KEY@personal --to .env.local
agents-env set NEXT_PUBLIC_URL http://localhost:3000 --to .env.local   # non-secret literals
```

Create a random key for your own service without handling its value:
```
agents-env generate SERVICE_API_KEY
agents-env run SERVICE_API_KEY -- my-service
```

Generation appends only to the configured global store. An existing name,
including case variants or tagged duplicates, is refused rather than replaced.
Malformed input is refused before saving; do not comment out old keys or repair
real credential files to force generation through. A busy store can be retried
after the other writer finishes. Generation cannot issue external provider keys.

## Selectors and scope

- `KEY@tag` picks one account when a key has several; the tag is the inline
  `# comment`. An ambiguous selector errors and lists the tags (no values) —
  read the tags, re-run with `@tag`.
- Default scope is the global master store. `-l` / `-f <name>` reads a local
  file (`.env`, `.env.local`, …) instead.

## Rules and limits

- **Only `generate` may append a new global key.** It never accepts or prints
  a value and never changes an existing name. `set`/`copy` stay local-only;
  humans use `edit` for existing or externally issued credentials. Do not
  bypass the guards or read the store directly.
- **Masking is defense in depth, not a sandbox.** It catches verbatim values,
  not re-encoded ones (base64, splitting). Reading `.env` files directly still
  exposes secrets — that is the harness deny-rule layer's job, not this tool's.
- Run `agents-env doctor` to audit protection (file perms, gitignore, deny rules).

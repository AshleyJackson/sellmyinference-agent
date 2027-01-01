# Sell My Inference agent

The agent sells one local model slot. Run one copy per instance token, issuing
as many tokens as you need. It opens outbound connections only.
It detects Ollama and OpenAI-compatible servers such as vLLM and SGLang.
Bind your inference server to loopback, not to a public interface. No port
forwarding or inbound firewall rule is necessary. Issue an instance token in
the account console. The agent sends it only to the router, never to the local
model server.

Download a prebuilt binary from the [latest GitHub release](https://github.com/AshleyJackson/sellmyinference-agent/releases/latest), or build from source below. In the [account console](https://sellmyinference.com), issue a token under **Seller instances** and choose **Copy token**. Save it privately: the UUID next to **Revoke** is an instance ID and cannot be used to authenticate.

## Install the latest release

On Linux or macOS, install the latest matching binary into `~/.local/bin` with
one command:

```sh
curl -fsSL https://raw.githubusercontent.com/AshleyJackson/sellmyinference-agent/master/install.sh | bash
```

The script downloads the platform binary and `SHA256SUMS` from the latest
GitHub Release, verifies the checksum, and installs without `sudo`. Override
the destination with `SMI_INSTALL_DIR` or `--install-dir PATH`:

```sh
curl -fsSL https://raw.githubusercontent.com/AshleyJackson/sellmyinference-agent/master/install.sh | bash -s -- --install-dir "$HOME/bin"
```

On Windows, download and run the PowerShell installer:

```powershell
$installer = Join-Path $env:TEMP 'install-smi-agent.ps1'
try {
  Invoke-WebRequest https://raw.githubusercontent.com/AshleyJackson/sellmyinference-agent/master/install.ps1 -OutFile $installer
  & $installer
} finally {
  Remove-Item $installer -ErrorAction SilentlyContinue
}
```

It installs to `%LOCALAPPDATA%\Programs\SmiAgent`, verifies the release
checksum, and adds the directory to the current user's `PATH`. These scripts
install only the binary. To configure and start it:

```sh
smi-agent install
smi-agent test
```

On Windows, run `smi-agent install` in an elevated terminal as the same user who installed the binary. On Linux and macOS, run it as the seller, not root. Paste the **seller instance token** at the hidden prompt. Press Enter for the
suggested settings or enter your own. Setup also registers the worker to
start at boot and starts it immediately (see **Run on startup** below).
`test` checks router health and model readiness without accepting a job; it
does not authenticate the token. `smi-agent stats` shows the detected local
backend and its available model IDs without contacting the marketplace.

Your token is stored as plaintext in a per-user config file. On Unix the file
is owner-only under `$XDG_CONFIG_HOME/smi-agent/config.json` (default
`~/.config/smi-agent/config.json`); on Windows it inherits the permissions of
`%LOCALAPPDATA%\smi-agent`. Keep this directory private. Use `install --force`
to replace an existing configuration. For multiple instances, set
`SMI_CONFIG_FILE` to a distinct private path during setup and when running each
agent. For foreground runs and diagnostics, the environment variables below
override saved values; changing the saved router via environment requires
supplying its matching token too. Boot services read the registered file directly.

## Build and run

Install a current stable Rust toolchain and native build tools (Linux: C
compiler and linker; macOS: Xcode Command Line Tools; Windows: Visual Studio
Build Tools with the C++ workload and Windows SDK). From this repository root:

```sh
cargo build --release --locked
```

For a foreground-only setup, run `target/release/smi-agent install --no-service`
and then `target/release/smi-agent` (`target\release\smi-agent.exe` on Windows).
Alternatively, set the following variables in the process environment instead
of creating a config file. The agent does **not** automatically read `.env` files.

| Variable | Example | Meaning |
| --- | --- | --- |
| `SMI_ROUTER_URL` | `https://router.example.com` | Router origin, no credentials, path prefix, query or fragment. HTTP is allowed only on a literal loopback IP for development. |
| `SMI_INSTANCE_TOKEN` | *(secret)* | Per-installation bearer token from **Seller instances** in the account console. Do not use a buyer key or `CONTROL_SECRET`. |
| `SMI_WANTED_MODELS_URL` | `https://your-site.example/api/models/wanted` | Public wanted-model catalog URL. It must use HTTPS, except for literal loopback during development. |
| `SMI_MODEL` | *(optional)* | Exact wanted model to prefer. If omitted, the agent selects the first wanted model available locally. |
| `SMI_LOCAL_URL` | *(optional)* | When omitted, probes loopback ports 11434, 8000, 30000, 8080, 1234 and 5000. An explicit value accepts an HTTP(S) origin, `/v1` or `/v1/chat/completions` on literal IPv4/IPv6 loopback. `localhost` is intentionally rejected. |

For example, with Bash, set `SMI_WANTED_MODELS_URL` and
`SMI_ROUTER_URL` with `export NAME=value`. Read the token without recording it
in command history:

```bash
read -rsp 'Instance token: ' SMI_INSTANCE_TOKEN; echo
export SMI_INSTANCE_TOKEN
./target/release/smi-agent
```

### Operation

1. At startup, the agent reads the public wanted-model catalog, detects a
   local server and chooses a wanted model the local inventory can serve. The
   catalog lists canonical IDs; a local model counts as a match when its name
   equals the canonical ID, equals a provider alias the catalog declares for
   it (for example `{"ollama":"qwen4:35b-a3b"}`), or, on Ollama only, equals
   the lowercase `name:size` tag guessed from an `org/Name-Variant` ID. A
   local name that matches nothing is ignored, so a lookalike finetune never
   serves under the wanted ID. If no wanted model is loaded, a standalone run
   prints the wanted and available IDs
   with a provider-specific load command (for example `ollama pull`) and exits
   nonzero; a managed service run prints that warning once, exits cleanly, and
   the supervisor rechecks every 15 minutes, resuming on its own once a wanted
   model is loaded. The latest warning is kept in
   `CONFIG.missing-model.txt` next to the config and removed when serving
   resumes. `SMI_MODEL`, when set, must be both wanted and available.
2. Authenticated `POST /agent/poll` advertises only `{model}`. HTTP 204 means
   idle. HTTP 200 contains `{id,body}`. The next poll starts only after the job
   and its result submission finish. Router requests time out after 60 seconds.
3. Ollama is detected through `/api/tags` and receives native
   requests at `/api/chat`. vLLM, SGLang and other OpenAI-compatible servers
   are detected through `/v1/models` and receive requests at
   `/v1/chat/completions`. When the match came from an alias, the forwarded
   request carries the local name while the router still meters the canonical
   ID. The local request timeout is 50 seconds. Neither
   client follows redirects or uses proxies. The token is never sent locally.
4. For `stream:true`, the agent opens one authenticated streaming POST to
   `/agent/stream/{id}/ollama` or `/agent/stream/{id}/openai` and forwards local
   NDJSON or SSE bytes as they arrive. For non-streaming results and pre-stream
   errors, authenticated `POST /agent/result` sends `{id,status,body}`. The router
   meters usage independently of the agent. Invalid jobs
   with a usable ID get a 400 result; local failures get a bounded error object.
   Transport and router errors back off from 1 to 30 seconds. The agent does
   not rerun inference or resubmit an unacknowledged result. No jobs are
   persisted; stopping the agent can interrupt a job.

The agent's local request validator supports `model` and 1–256 text `messages` (roles: system, developer, user, assistant, tool, function; content may be a string, a text-only array of `{type:"text",text:string}` parts, or null when the message carries `tool_calls` or `function_call`). Optional fields:
`stream` (boolean; omitted means non-streaming), `stream_options` with boolean `include_usage` when streaming,
`store` (boolean), `n:1`, `temperature` (0–2), `top_p` (0–1), `max_tokens` or
`max_completion_tokens` (1–131072), `stop` (string or up to four strings),
`tools` (array of objects), `tool_choice` (string or object), `parallel_tool_calls` (boolean),
`functions` (array of objects), `function_call` (string or object), and `chat_template_kwargs` (object).
Media parts and remote URLs as content parts are rejected.
Tool-call responses from the local model are forwarded to the router in OpenAI format;
Ollama tool calls are translated.
Poll envelopes are limited to 256 KiB and non-streaming local response bodies to 1 MiB.
For streams the router accepts at most 8 MiB of framing and 1 MiB of visible text.
Configure the model server's
own context and generation limits as well. Logs omit prompts, tokens and
response bodies.

The public [router API](https://github.com/AshleyJackson/sellmyinference-router#wire-protocol) forwards accepted request bodies unchanged, including tool definitions and tool-result messages. Only successful router-metered requests count toward earnings. Your instances combine under one seller account; there is no hourly rate. See [how settlement works](https://github.com/AshleyJackson/sellmyinference-web#how-the-75-works) for eligibility, dates, and payout approval.

## Run on startup

Run `smi-agent install` from the account that owns the private config. After
validating the saved settings it registers one worker per config path, starts
it now, and enables it **at boot, before sign-in**. Leave the executable and
config in their installed locations. The registration contains their absolute
paths, not the token. The managed worker uses the saved settings, not shell
environment overrides. It may need your inference server to be configured for
boot as well.

The command prints the service name and a status command. To apply a changed
binary location or retry after a service-manager error, rerun `smi-agent install`
with the same config path. This reuses the token without prompting, and restarts
the same worker rather than creating another. `--force` replaces the saved config.
For another instance, use a different `SMI_CONFIG_FILE` and token.

- **Linux:** Uses a systemd **user** service and enables lingering for the user
  so the manager starts at boot, plus a `NAME.timer` that reruns the worker
  15 minutes after it goes inactive so a missing model is rechecked. Run setup
  as the seller, not root. If policy
  blocks lingering, ask an administrator to run `loginctl enable-linger USER`,
  then retry in the seller's login session. Use `systemctl --user status NAME`
  or `journalctl --user -u NAME` to inspect it. To remove it, run
  `systemctl --user disable --now NAME NAME.timer`, remove its `.service`
  and `.timer` files from
  `~/.config/systemd/user` (or `$XDG_CONFIG_HOME/systemd/user`), then run
  `systemctl --user daemon-reload`. Lingering is account-wide; don't disable
  it if other services rely on it.
- **macOS:** Setup requests `sudo` to register a system LaunchDaemon in
  `/Library/LaunchDaemons`; the worker runs as the invoking user and is
  relaunched every 15 minutes so a missing model is rechecked. Run setup
  without `sudo`. To remove it, run `sudo launchctl bootout system/LABEL` and
  remove `/Library/LaunchDaemons/LABEL.plist`.
- **Windows:** Run setup from an elevated terminal **as the same Windows user**.
  Task Scheduler runs the worker at system startup and every 15 minutes
  thereafter under that account with
  limited privileges, without storing a logon password. Keep the config and
  binary on a local, non-EFS-encrypted drive available before login. Inspect with
  `Get-ScheduledTaskInfo -TaskName NAME`. To remove, use
  `Stop-ScheduledTask -TaskName NAME` and `Unregister-ScheduledTask -TaskName NAME`.

Stop/remove any previously hand-configured service for this token before
enrolling it. For containers, CI, or an existing supervisor, use
`smi-agent install --no-service` to **only** save config, then run `smi-agent`
under your own supervisor. This option doesn't stop or remove an existing service.

## Development checks

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
python3 tests/smoke.py target/debug/smi-agent
```

The smoke test uses temporary loopback servers, a fake token and the built CLI.
No external router or model is required. On Linux, run
`python3 tests/service.py target/debug/smi-agent` to check boot registration,
retry, and `--no-service` without modifying host startup settings.

## Updates

Each successful CI run on `master` publishes a rolling GitHub Release marked
**Latest**, with Linux x86_64, macOS x86_64/arm64, and Windows x86_64 binaries
plus a `SHA256SUMS` manifest. Run `smi-agent update` to download the matching
binary, verify its checksum and replace the installed executable. Stop the
agent service first, then restart it after the update; the updater does not
restart services.

For a managed Linux instance, use `systemctl --user stop NAME`, update the
binary as its owner, then `systemctl --user start NAME`. On macOS use
`sudo launchctl bootout system/LABEL`; on Windows use `Stop-ScheduledTask`.
After updating, rerun `smi-agent install` for that same instance to restart it.

## Protocol and license

See the [agent protocol](PROTOCOL.md) for examples and compatibility expectations. The agent is distributed under [Apache License 2.0](LICENSE).

# Sell My Inference agent

The agent sells one local model slot. Run one copy per instance token, issuing
as many tokens as you need. It opens outbound connections only.
It detects Ollama and OpenAI-compatible servers such as vLLM and SGLang.
Bind your inference server to loopback, not to a public interface. No port
forwarding or inbound firewall rule is necessary. Issue an instance token in
the account console. The agent sends it only to the router, never to the local
model server.

Download a prebuilt binary from the [latest GitHub release](https://github.com/AshleyJackson/sellmyinference-agent/releases/latest), or build from source below.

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
smi-agent
```

Paste a **seller instance token** at the hidden prompt. Press Enter for the
public router, catalog, 1 USDC/hour rate, and automatic local model discovery,
or enter your own values. Setup does not start a background service.
`test` checks router health and model readiness without accepting a job; it
does not authenticate the token. `smi-agent stats` shows the detected local
backend and its available model IDs without contacting the marketplace.

Your token is stored as plaintext in a per-user config file. On Unix the file
is owner-only under `$XDG_CONFIG_HOME/smi-agent/config.json` (default
`~/.config/smi-agent/config.json`); on Windows it inherits the permissions of
`%LOCALAPPDATA%\smi-agent`. Keep this directory private. Use `install --force`
to replace an existing configuration. For multiple instances, set
`SMI_CONFIG_FILE` to a distinct private path during setup and when running each
agent. The environment variables below override saved values; changing the
router via environment requires supplying its matching token too.

## Build and run

Install a current stable Rust toolchain and native build tools (Linux: C
compiler and linker; macOS: Xcode Command Line Tools; Windows: Visual Studio
Build Tools with the C++ workload and Windows SDK). From this repository root:

```sh
cargo build --release --locked
```

Run `target/release/smi-agent` (`target\release\smi-agent.exe` on Windows)
in the foreground first. Set the following environment variables in that
process's environment; the agent does **not** automatically read `.env` files.

| Variable | Example | Meaning |
| --- | --- | --- |
| `SMI_ROUTER_URL` | `https://router.example.com` | Router origin, no credentials, path prefix, query or fragment. HTTP is allowed only on a literal loopback IP for development. |
| `SMI_INSTANCE_TOKEN` | *(secret)* | Per-installation bearer token from **Seller instances** in the account console. Do not use a buyer key or `CONTROL_SECRET`. |
| `SMI_WANTED_MODELS_URL` | `https://your-site.example/api/models/wanted` | Public wanted-model catalog URL. It must use HTTPS, except for literal loopback during development. |
| `SMI_MODEL` | *(optional)* | Exact wanted model to prefer. If omitted, the agent selects the first wanted model available locally. |
| `SMI_RATE` | `1000000` | Required integer micro-USDC per hour, inclusive range 1–3600000000. The example is 1 USDC/hour. |
| `SMI_LOCAL_URL` | *(optional)* | When omitted, probes loopback ports 11434, 8000, 30000, 8080, 1234 and 5000. An explicit value accepts an HTTP(S) origin, `/v1` or `/v1/chat/completions` on literal IPv4/IPv6 loopback. `localhost` is intentionally rejected. |

For example, with Bash, set `SMI_WANTED_MODELS_URL`, `SMI_RATE` and
`SMI_ROUTER_URL` with `export NAME=value`. Read the token without recording it
in command history:

```bash
read -rsp 'Instance token: ' SMI_INSTANCE_TOKEN; echo
export SMI_INSTANCE_TOKEN
./target/release/smi-agent
```

### Operation

1. Authenticated `POST /agent/poll` advertises `{model,rate}`. HTTP 204 means
   idle. HTTP 200 contains `{id,body}`. The next poll starts only after the job
   and its result submission finish. Router requests time out after 60 seconds.
2. At startup, the agent reads the public wanted-model catalog, detects a
   local server and chooses an exact model ID that appears in both lists. If no
   wanted model is loaded, it prints the wanted and available IDs and exits.
   Load one of the wanted models and restart the agent. `SMI_MODEL`, when set,
   must be both wanted and available.
3. Ollama is detected through `/api/tags` and receives native nonstreaming
   requests at `/api/chat`. vLLM, SGLang and other OpenAI-compatible servers
   are detected through `/v1/models` and receive requests at
   `/v1/chat/completions`. The local request timeout is 50 seconds. Neither
   client follows redirects or uses proxies. The token is never sent locally.
4. Authenticated `POST /agent/result` sends `{id,status,body}`. Invalid jobs
   with a usable ID get a 400 result; local failures get a bounded error object.
   Transport and router errors back off from 1 to 30 seconds. The agent does
   not rerun inference or resubmit an unacknowledged result. No jobs are
   persisted; stopping the agent can interrupt a job.

Requests support `model` and 1–256 text `messages` (only `role` and string
`content`; roles: system, developer, user, assistant). Optional fields:
`stream:false`, `n:1`, `temperature` (0–2), `top_p` (0–1), `max_tokens` or
`max_completion_tokens` (1–131072), and `stop` (string or up to four strings).
Other fields, tools, media and remote URLs as content parts are rejected.
Poll envelopes are limited to 256 KiB and local response bodies to 1 MiB,
including responses without a declared length. Configure the model server's
own context and generation limits as well. Logs omit prompts, tokens and
response bodies.

## Run on startup

Use a different instance token for every installation. Keep the binary and
configuration out of locations writable by other users. If a token is disclosed,
revoke it under **Seller instances** in the account console. Issue a new token,
replace `SMI_INSTANCE_TOKEN` in the service configuration, and restart the agent.

### Linux (systemd)

Install the executable as `/usr/local/bin/smi-agent`. As root create
`/etc/smi-agent.env` with mode `0600` **before** adding values. Use one
`NAME=value` line per setting from the table. Install this unit as
`/etc/systemd/system/smi-agent.service`:

```ini
[Unit]
Description=Sell My Inference agent
Wants=network-online.target
After=network-online.target

[Service]
DynamicUser=yes
EnvironmentFile=/etc/smi-agent.env
ExecStart=/usr/local/bin/smi-agent
Restart=on-failure
RestartSec=5
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes

[Install]
WantedBy=multi-user.target
```

Run `sudo systemctl daemon-reload` then `sudo systemctl enable --now smi-agent`.
Check `systemctl status smi-agent`. Stop with `sudo systemctl disable --now smi-agent`.

### macOS (launchd user agent)

Install the binary as `/usr/local/bin/smi-agent`. Create the following file at
`~/Library/LaunchAgents/com.sellmyinference.agent.plist` with mode `0600`
before inserting your token. Replace example values and XML-escape characters
such as `&` as `&amp;` when necessary.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>Label</key><string>com.sellmyinference.agent</string>
  <key>ProgramArguments</key><array><string>/usr/local/bin/smi-agent</string></array>
  <key>EnvironmentVariables</key><dict>
    <key>SMI_ROUTER_URL</key><string>https://router.example.com</string>
    <key>SMI_WANTED_MODELS_URL</key><string>https://your-site.example/api/models/wanted</string>
    <key>SMI_RATE</key><string>1000000</string>
    <key>SMI_INSTANCE_TOKEN</key><string>REPLACE_ME</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
</dict></plist>
```

Run `plutil -lint ~/Library/LaunchAgents/com.sellmyinference.agent.plist`
then `launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.sellmyinference.agent.plist`
from your graphical login session. Check `launchctl list | grep com.sellmyinference.agent`;
stop with `launchctl bootout "gui/$(id -u)/com.sellmyinference.agent"`.
Remove the plist to prevent startup at next login.

### Windows (Windows Service with WinSW)

The executable is a console program; `sc.exe create` alone cannot wrap it.
Use the stable WinSW service wrapper for your architecture from the
[WinSW project](https://github.com/winsw/winsw/releases). In an
administrator-managed folder such as `C:\Program Files\SmiAgent`, place
`smi-agent.exe` and the wrapper renamed to `SmiAgentService.exe`.
Restrict folder permissions to Administrators, SYSTEM and your service
account **before** creating `SmiAgentService.xml` beside the wrapper. Grant
the service account read/execute, not write. Create a separate directory
`C:\ProgramData\SmiAgent\logs` writable by the service account for wrapper
logs. Replace all examples and XML-escape attribute values as needed:

```xml
<service>
  <id>SmiAgent</id>
  <name>Sell My Inference agent</name>
  <description>Outbound inference worker</description>
  <executable>%BASE%\smi-agent.exe</executable>
  <env name="SMI_ROUTER_URL" value="https://router.example.com"/>
  <env name="SMI_WANTED_MODELS_URL" value="https://your-site.example/api/models/wanted"/>
  <env name="SMI_RATE" value="1000000"/>
  <env name="SMI_INSTANCE_TOKEN" value="REPLACE_ME"/>
  <startmode>Automatic</startmode>
  <onfailure action="restart" delay="10 sec"/>
  <logpath>%ProgramData%\SmiAgent\logs</logpath>
  <log mode="none"/>
</service>
```

In elevated PowerShell in that folder run `.\SmiAgentService.exe install`,
then set the service's **Log On** account in `services.msc` to a dedicated
unprivileged account with **Log on as a service** rights. Run
`.\SmiAgentService.exe start` and check `Get-Service SmiAgent`; use
`.\SmiAgentService.exe stop` and `.\SmiAgentService.exe uninstall` to remove it.

## Development checks

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
python3 tests/smoke.py target/debug/smi-agent
```

The smoke test uses Python's standard library, two temporary loopback ports,
a fake token and the built CLI. No external router or model is required.

## Updates

Each successful CI run on `master` publishes a rolling GitHub Release marked
**Latest**, with Linux x86_64, macOS x86_64/arm64, and Windows x86_64 binaries
plus a `SHA256SUMS` manifest. Run `smi-agent update` to download the matching
binary, verify its checksum and replace the installed executable. Stop the
agent service first, then restart it after the update; the updater does not
restart services.

For systemd, run `sudo systemctl stop smi-agent`, then
`sudo /usr/local/bin/smi-agent update`, then
`sudo systemctl start smi-agent`. For launchd or WinSW, stop the service,
run `smi-agent update` from the account that can replace the installed
binary, then start the service again.

## Protocol and license

See the [agent protocol](PROTOCOL.md) for examples and compatibility expectations. The agent is distributed under [Apache License 2.0](LICENSE).

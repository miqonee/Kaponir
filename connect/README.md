# Kaponir Connect

Pilot integrations for coding agents, MCP, ACP and browser chats. Requires
Node.js 22.13+ for the CLI. No production npm dependencies.

```sh
npm install -g ./kaponir-connect-0.5.0.tgz
kpn setup --server https://gateway.example.org --client claude
kpn check
kpn install all --dry-run
kpn status
```

For a local Community service, use its loopback URL, e.g.
`http://127.0.0.1:8787`. The selected Kaponir service receives the original
text. Enter the Kaponir API token at the hidden prompt. Provider login stays
in the client. The default credential store uses macOS Keychain, Windows DPAPI
or Linux Secret Service with `secret-tool`. A private `--key-file` also works.

For Enterprise device enrollment, open Kaponir Connect in the portal and request
a one-time device code. Enter it at the hidden HTTPS setup prompt or in the
extension settings. It expires in five minutes and is exchanged for a separate
masking credential. Never put the code in a chat, command, environment or file.
A direct browser connection lasts until restart. Native mode uses the system
credential store. Revoke old devices in the portal.

Only an enrolled Enterprise profile reports presence to its own gateway. The
portal uses the label chosen during enrollment. Reports contain the Connect
version, OS family, source and adapter states. They omit hostnames, file paths,
prompts, browsing history and hardware identifiers. Native Messaging shares
the local registration. Direct browser credentials remain session-only.

MCP, ACP and browser alarms spread startup reports over five minutes. Idle
reports follow about every 30 minutes (24–36 minutes). Browsers may defer
alarms. A real check confirms contact for its own adapter and can replace
an idle report. Short-lived hooks use this path without a background process.
Setup, installation changes, `kpn check`, faults and recovery report current
state. Senders respect server backoff and discard missed reports. Evidence
expires per adapter after 40 minutes. After 80 minutes without contact the
portal marks Connect offline. A computer can still be on during this time.

Choose `claude`, `codex`, `copilot`, `antigravity`, `opencode` or `dsh`. Restart
the client and verify hook trust. Setup selects the route locally and previews
the changes. Codex and Antigravity keep their terminal guard. With Zed, a
launcher (codex-acp or agy) and permission to use the editor, Connect also
registers a separate Kaponir agent. Select it in a new Zed chat for automatic
prompt replacement. Other editors can use `kpn config acp codex` manually. OpenCode and dsh need no plugin for calls already routed via Kaponir.
Run `kpn config mcp --root /selected/directory` for read-only text tools.

With an enrolled Enterprise device, upgrade the gateway first. Connect 0.4
sends each MCP `tools/call` and its original parameters to that gateway for a
decision before dispatch. Unavailable checks stop the call. Use
`kpn mcp --server-id git -- /absolute/path/to/trusted-server --stdio`
for a named relay. Local file tools default to `local-files`. If asked,
verify the request in your client and approve it in Connect, then repeat
the exact call in the same session within two minutes of the initial request.
Ordinary Community profiles keep result filtering without device policy.

`kpn install chromium firefox` prepares two unpacked browser extensions. Load
the chosen build in a browser and use its settings to connect. Only text
entered in the Kaponir field is covered. The adapters for ChatGPT, Qwen and
Gemini support guest chats. If Qwen prompts for age, confirm it on the site
and press Send again. Connect keeps the draft and never retries automatically.
If the editor changes, Connect blocks detected native chat
fields. Wait for the Kaponir field before typing. Check the chat before
retrying an unconfirmed send. Unsigned Firefox test builds are temporary.

Hook installation cannot guarantee full coverage. Verify the actual client
version, provider route and tool paths with synthetic data. Use `kpn remove all`
before uninstalling the CLI. Run `kpn forget` to remove its local profile.
[Installation, scope and limitations](https://github.com/miqonee/Kaponir/blob/main/docs/CONNECT.md)

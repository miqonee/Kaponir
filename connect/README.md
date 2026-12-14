# Kaponir Connect

Pilot integrations for coding agents, MCP, ACP and browser chats. Requires
Node.js 22.13+ for the CLI. No production npm dependencies.

```sh
npm install -g ./kaponir-connect-0.1.0.tgz
kpn setup --server https://gateway.example.org
kpn check
kpn install claude --dry-run
kpn install claude
kpn status
```

For a local Community service, use its loopback URL, e.g.
`http://127.0.0.1:8787`. The selected Kaponir service receives the original
text. Enter the Kaponir API token at the hidden prompt. Provider login stays
in the client. The default credential store uses macOS Keychain, Windows DPAPI
or Linux Secret Service with `secret-tool`. A private `--key-file` also works.

Choose `claude`, `codex`, `copilot`, `antigravity`, `opencode` or `dsh`. Restart
the client and verify hook trust. Native Codex and Antigravity stop sensitive
prompts. Use `kpn config acp codex` for automatic prompt replacement in an
ACP editor. OpenCode and dsh need no plugin for calls already routed via Kaponir.
Run `kpn config mcp --root /selected/directory` for read-only text tools.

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

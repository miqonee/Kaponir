# OpenAI Responses in Kaponir Community

`POST /v1/responses` and `POST /p/{connection_id}/v1/responses` forward **native Responses requests** to a configured upstream that implements Responses. They do not translate to Chat Completions. Existing Chat Completions and Anthropic endpoints remain available.

```json
{
  "model": "your-provider-model",
  "store": false,
  "instructions": "Answer briefly.",
  "input": [{"role": "user", "content": [{"type": "input_text", "text": "Check the local configuration."}]}]
}
```

- Supports text and user, assistant, system and developer messages, including ordinary replayed assistant output text, and client-executed function calls. For a tool follow-up, send the **full history** with the function call and a `function_call_output` using the same `call_id`. Preserve the first real user turn or set the same `X-Kaponir-Session`. Kaponir does not execute tools.
- Instructions, messages, function descriptions, supported JSON Schema fields, string arguments and results are masked locally. JSON and SSE restore visible text, refusal and arguments. Supported SSE fields have separate restoration buffers; an error is not turned into a completion. Unknown provider output extensions are not restored or automatically safe to replay.
- `store:false` is always sent. This flag is not a guarantee about provider logging. Provider-side history (`previous_response_id`, conversations, item references), stored/background jobs, hosted tools, remote prompts, attachments, structured text output, reasoning items and nonempty metadata are not supported. This is **not full Codex compatibility**.
- Function schemas support ordinary named properties, arrays, scalar enums/constants, basic bounds and composites. Unknown schema keywords and opaque fields are rejected before contacting the provider.
- Known protected values that still appear elsewhere cause a local error if the proxy cannot mask safely. That includes short values in numbers, keys or identifiers; a short ambiguous text match can also be refused. An incidental match wholly inside a verified substitution is allowed. Token spelling without the corresponding local edit grants no exemption.
- Ordinary identifiers are preserved. A recently issued high-entropy ID can only rely on the entropy exemption in the same local caller/session, to the effective upstream URL and credential that issued it. Safe ordinary message IDs do not prevent opt-in 429 retry; an exemption that requires the original recipient prevents retry to another key. Only bounded digests are kept in process memory. Replay after expiry, eviction or restart is not guaranteed.
- On direct routes, `OpenAI-Organization` and `OpenAI-Project` are structural routing identifiers. A conflict with protection rejects the request; those headers are never changed to masking tokens. Managed connections discard caller overrides. Refresh model catalogs separately via the control panel or models route.
- A session is for routing and continuity, not a tenant-authentication boundary. Community is a trusted-owner instance, not a shared multi-tenant vault.

Wire references: OpenAI's [Responses create API](https://developers.openai.com/api/reference/resources/responses/methods/create) and [function calling guide](https://developers.openai.com/api/docs/guides/function-calling). Tests use a loopback provider mock, not a production account.

# Session harness 126.2

The frozen Apache-2.0 Kaponir runtime is vendored in both editions because
Enterprise pins a separately released core. The two directories must match.
The Rust host owns authentication, access control, limits, HTTP and persistence.
QuickJS has no module loader for user files, operating system bindings or network.
The application evaluates only embedded code. Conversation and model data enter as JSON strings.

The input is a list of role and text pairs. A hit identifies a one-based event,
a zero-based UTF-8 byte interval with an exclusive end, and a type. Protected
context receives detector intervals. Full context does not require proposals.
The first stage can discover values independently. Only the second stage can
confirm a mask. A missing or invalid response cannot authorize disclosure.

## Offline audit

Unpack the synthetic Kaponir-v126.2-vs-main archive. Set AUDIT to its directory
and HARNESS to this directory. Use the root of either Rust workspace.

```sh
(cd "$AUDIT" && sha256sum --quiet -c LOCK.sha256)
python3 "$HARNESS/generate.py" "$AUDIT/runtime"
git diff --exit-code -- "$HARNESS/runtime.js"
export KAPONIR_V126_REPLAY="$(mktemp)"
python3 "$HARNESS/replay_inputs.py" "$AUDIT" > "$KAPONIR_V126_REPLAY"
cargo test --locked --lib harness::replay_reference -- --ignored
```

The optional test checks outgoing JSON objects, confirmed occurrence positions,
types and incomplete flags against archived replies. It never contacts a model.
It verifies the embedded protocol on the same input. It cannot establish fresh
model quality, latency, or coverage of a particular client's session capture.
Do not place model responses, test exports or credentials in the application bundle.

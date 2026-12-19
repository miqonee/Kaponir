## Community detector

Which values should be masked, and in which context? Link the proposal if available.

| Synthetic input | Expected output | Why |
|---|---|---|
| | | |
| | | |

Which similar public values should stay visible? What are the known limitations?

## Checks

- [ ] All examples are synthetic, with no production logs, real credentials or personal data.
- [ ] Tests cover expected matches, similar public values and byte-for-byte restoration.
- [ ] For Rust, I included the detector, tests, README and test module declaration in `detectors/community/mod.rs`.
- [ ] For a TOML pack, I included `detector.toml` and `tests/corpus.jsonl`.

Keep the applicable checklist items and include the commands you ran and their results.

[Rust guide](../../detectors/docs/authoring.md) · [TOML guide](../../detectors/docs/toml.md)

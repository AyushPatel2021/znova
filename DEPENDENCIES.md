# Dependencies

Every direct dependency, with why it is worth its risk. CI will diff this table against the manifests.
Verdicts: adopt, adopt-wrapped (only through the named `zn-*` crate), exception (dated, with expiry).

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| serde | crates.io | (de)serialization derive for manifests and API types | adopt | none (derive only) | MIT OR Apache-2.0 | 2026-11-19 |
| serde_json | crates.io | JSON for manifests, filters and API | adopt | none | MIT OR Apache-2.0 | 2026-11-19 |
